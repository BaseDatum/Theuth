// Design 250 §7: a `.typ` artifact as a live document — CodeMirror source on the left, the compiled pages on the right
// (thumbnail strip beside them), recompiled 150 ms after each edit. A failing compile keeps the last good pages under
// an error bar whose diagnostics jump the editor; a page click jumps to the source under it. Compact (phone, or a pane
// narrower than `COMPACT_PX`): the preview first, an Edit toggle swaps in the editor full-width.
import { AlertTriangle, Code2, Eye, FileDown, ImageDown, Loader2, Save } from 'lucide-react'
import { type ReactNode, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { saveAs } from '@/components/chat/ArtifactCard'
import { Button } from '@/components/ui/button'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { useIsMobile } from '@/hooks/use-mobile'
import { isLocal } from '@/lib/files'
import { notify as toast } from '@/lib/notify'
import { useApi } from '@/lib/rpc'
import type { Diag } from '@/lib/typst-types'
import { cn } from '@/lib/utils'
import { useEngines } from '@/link/engines'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'
import type { DocView, TypstDoc } from './doc'
import { PageStrip } from './PageStrip'
import { type ExportFormat, typstDocRpc } from './rpc'
import { TypstEditor, type TypstEditorHandle } from './TypstEditor'
import { TypstPage } from './TypstPage'
import { useTypstDoc } from './useTypstDoc'

/** Under this pane width the editor and the preview take turns. */
export const COMPACT_PX = 640

/** Diagnostics listed in the error bar before `+N more`. */
const SHOWN_DIAGS = 4

const fail = (e: unknown) => toast.error(e instanceof Error ? e.message : String(e))

/** Lane 4's slot in the toolbar (a Present button when `view.slides`). */
export type ToolbarExtra = (ctx: { view: DocView; doc: TypstDoc; current: number }) => ReactNode

type Props = {
  artifact: Artifact
  /** A tile, sheet or window body of definite height; else a capped box. */
  fill?: boolean
  toolbarExtra?: ToolbarExtra
}

/** `width < COMPACT_PX` of the element, `false` until measured. */
function useNarrow<T extends HTMLElement>(): [(el: T | null) => void, boolean] {
  const [narrow, setNarrow] = useState(false)
  const observer = useRef<ResizeObserver | null>(null)
  const ref = useCallback((el: T | null) => {
    observer.current?.disconnect()
    observer.current = null
    if (!el) return
    const ro = new ResizeObserver(([entry]) => entry && setNarrow(entry.contentRect.width > 0 && entry.contentRect.width < COMPACT_PX))
    ro.observe(el)
    observer.current = ro
  }, [])
  return [ref, narrow]
}

export function TypstDocPane({ artifact, fill = false, toolbarExtra }: Props) {
  const api = useApi()
  const active = useEngines((s) => s.active)
  const rpc = useMemo(() => typstDocRpc(api), [api])
  const { doc, view } = useTypstDoc(rpc, artifact)
  const mobile = useIsMobile()
  const [rootRef, narrow] = useNarrow<HTMLDivElement>()
  const compact = mobile || narrow
  const [mode, setMode] = useState<'preview' | 'edit'>('preview')
  const showEditor = !compact || mode === 'edit'
  const showPreview = !compact || mode === 'preview'
  const editor = useRef<TypstEditorHandle>(null)
  const scroller = useRef<HTMLDivElement>(null)
  const [current, setCurrent] = useState(0)

  // A jump asked for while the editor was hidden lands once it mounts.
  const pendingGoTo = useRef<{ line: number; col: number } | null>(null)
  const goTo = useCallback(
    (line: number, col: number) => {
      if (showEditor && editor.current) editor.current.goTo(line, col)
      else {
        pendingGoTo.current = { line, col }
        setMode('edit')
      }
    },
    [showEditor],
  )
  useLayoutEffect(() => {
    const p = pendingGoTo.current
    if (p && showEditor && editor.current) {
      pendingGoTo.current = null
      editor.current.goTo(p.line, p.col)
    }
  })

  const onPoint = useCallback(
    (page: number, xPt: number, yPt: number) => {
      doc?.jump(page, xPt, yPt).then((pos) => pos && goTo(pos.line, pos.col), fail)
    },
    [doc, goTo],
  )

  const pageCount = view?.pages.length ?? 0
  // The page whose top is above the upper third of the preview is current.
  const track = useCallback(() => {
    const s = scroller.current
    if (!s) return
    const mark = s.getBoundingClientRect().top + s.clientHeight / 3
    let at = 0
    for (const el of s.querySelectorAll<HTMLElement>('[data-page]')) {
      if (el.getBoundingClientRect().top <= mark) at = Number(el.dataset.page)
    }
    setCurrent(at)
  }, [])
  useEffect(track, [track, pageCount, showPreview])
  const scrollToPage = (i: number) => {
    scroller.current?.querySelector(`[data-page="${i}"]`)?.scrollIntoView({ block: 'start', behavior: 'smooth' })
  }

  const exportAs = async (format: ExportFormat) => {
    if (!doc) return
    const r = await doc.export(format, format === 'pdf' ? undefined : current)
    if (!r) return
    const record = await api.get_artifact(r.artifact).catch(() => null)
    if (record) await saveAs(api, record, isLocal(active))
    else toast.success(`Exported ${r.name}`)
  }

  if (!doc || !view) return <div className={cn('animate-pulse bg-layer-2', fill ? 'h-full' : 'h-[560px]')} />
  if (view.status === 'failed') {
    return (
      <div className="flex h-full flex-col items-center justify-center gap-3 p-6 text-center">
        <p className="text-sm text-danger">Could not open {artifact.name}: {view.openError}</p>
        <Button variant="outline" size="sm" onClick={() => void doc.open(artifact.call_id, artifact.version)}>
          Retry
        </Button>
      </div>
    )
  }
  const dirty = view.source !== view.base
  const errors = view.diagnostics.filter((d) => d.severity === 'error')
  const ready = view.status === 'ready'

  return (
    <div ref={rootRef} className={cn('flex min-h-0 flex-col', fill ? 'h-full' : 'h-[560px]')}>
      <div className="flex h-11 shrink-0 items-center gap-1 border-b border-border-subtle px-2">
        {compact && (
          <ToggleGroup
            type="single"
            size="sm"
            variant="outline"
            value={mode}
            onValueChange={(v) => v && setMode(v as 'preview' | 'edit')}
            aria-label="View"
          >
            <ToggleGroupItem value="preview" aria-label="Preview" className="px-2">
              <Eye className="size-4" />
            </ToggleGroupItem>
            <ToggleGroupItem value="edit" aria-label="Edit" className="px-2">
              <Code2 className="size-4" />
            </ToggleGroupItem>
          </ToggleGroup>
        )}
        <span className="flex min-w-0 items-center gap-1.5 px-1 text-xs text-fg-secondary tabular-nums" aria-live="polite">
          {view.compiling || !ready ? (
            <Loader2 className="size-3.5 animate-spin text-fg-tertiary" aria-label="Compiling" />
          ) : !view.ok || view.updateError ? (
            <AlertTriangle className="size-3.5 text-danger" aria-label="Compile failed" />
          ) : null}
          <span className="truncate">
            {pageCount} {pageCount === 1 ? 'page' : 'pages'}
            {ready && ` · ${view.millis} ms`}
            {dirty && ' · edited'}
          </span>
        </span>
        <span className="flex-1" />
        {toolbarExtra?.({ view, doc, current })}
        <ToolButton label="Save version (⌘S)" icon={Save} disabled={!dirty || view.saving || !ready} onClick={() => void doc.save().catch(fail)}>
          {!compact && 'Save version'}
        </ToolButton>
        <ToolButton label="Export PDF" icon={FileDown} disabled={!ready} onClick={() => void exportAs('pdf').catch(fail)} />
        <ToolButton label="Export page as PNG" icon={ImageDown} disabled={!ready || pageCount === 0} onClick={() => void exportAs('png').catch(fail)} />
      </div>
      {view.pending && (
        <div role="status" className="flex shrink-0 items-center gap-2 border-b border-border-subtle bg-layer-2 px-3 py-1.5 text-xs">
          <span className="min-w-0 flex-1 truncate">
            {view.pending.agent ? `Changed by agent (v${view.pending.version})` : `Version v${view.pending.version} selected`} — your edits are not saved.
          </span>
          <Button size="sm" variant="ghost" className="h-7" onClick={() => doc.dismissPending()}>
            Keep editing
          </Button>
          <Button size="sm" variant="outline" className="h-7" onClick={() => doc.reload()}>
            Reload
          </Button>
        </div>
      )}
      {(!view.ok || view.updateError) && <ErrorBar diagnostics={errors} transport={view.updateError} onJump={goTo} />}
      <div className="flex min-h-0 flex-1">
        {showEditor && (
          <div className={cn('flex min-h-0 min-w-0 flex-col', compact ? 'flex-1' : 'w-1/2 border-r border-border-subtle')}>
            <TypstEditor
              ref={editor}
              value={view.source}
              onChange={(t) => doc.edit(t)}
              onSave={() => dirty && void doc.save().catch(fail)}
              className="min-h-0 flex-1 overflow-hidden font-mono text-[13px] [&_.cm-editor]:h-full"
            />
          </div>
        )}
        {showPreview && (
          <>
            <div
              ref={scroller}
              onScroll={track}
              data-testid="typst-preview"
              className={cn('min-h-0 min-w-0 flex-1 overflow-auto bg-layer-2', !view.ok && 'opacity-90')}
            >
              <div className="flex flex-col items-center gap-4 p-4">
                {view.pages.map((p) => (
                  <TypstPage key={p.index} page={p} onPoint={onPoint} />
                ))}
                {pageCount === 0 && !ready && <div className="aspect-[1/1.414] w-full max-w-[560px] animate-pulse bg-layer-1" />}
              </div>
            </div>
            {!compact && pageCount > 1 && (
              <PageStrip pages={view.pages} current={current} onSelect={scrollToPage} className="border-l border-border-subtle" />
            )}
          </>
        )}
      </div>
    </div>
  )
}

/** The failing compile's errors (or the transport error), each a button to its line:col. */
function ErrorBar({ diagnostics, transport, onJump }: { diagnostics: Diag[]; transport: string | null; onJump: (line: number, col: number) => void }) {
  const [all, setAll] = useState(false)
  const shown = all ? diagnostics : diagnostics.slice(0, SHOWN_DIAGS)
  return (
    <div role="alert" className="max-h-40 shrink-0 overflow-auto border-b border-border-subtle bg-danger-bg px-3 py-1.5 text-xs text-danger">
      {transport && <div className="py-0.5">Compile request failed: {transport}</div>}
      {shown.map((d, i) => (
        <button
          key={`${i}:${d.line}:${d.col}`}
          type="button"
          className="block w-full truncate py-0.5 text-left font-mono hover:underline"
          title={[d.message, ...d.hints.map((h) => `hint: ${h}`)].join('\n')}
          onClick={() => !d.file && onJump(d.line, d.col)}
        >
          {d.file ? `${d.file}:` : ''}
          {d.line}:{d.col} {d.message}
        </button>
      ))}
      {diagnostics.length > shown.length && (
        <button type="button" className="py-0.5 underline" onClick={() => setAll(true)}>
          +{diagnostics.length - shown.length} more
        </button>
      )}
      {diagnostics.length > 0 && <div className="pt-0.5 text-fg-secondary">Showing the last good pages.</div>}
    </div>
  )
}

function ToolButton({
  label,
  icon: Icon,
  disabled,
  onClick,
  children,
}: {
  label: string
  icon: typeof Save
  disabled?: boolean
  onClick: () => void
  children?: ReactNode
}) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button variant="ghost" size={children ? 'sm' : 'icon-sm'} className="text-fg-secondary" aria-label={label} disabled={disabled} onClick={onClick}>
          <Icon className="size-4" />
          {children}
        </Button>
      </TooltipTrigger>
      <TooltipContent>{label}</TooltipContent>
    </Tooltip>
  )
}

export default TypstDocPane

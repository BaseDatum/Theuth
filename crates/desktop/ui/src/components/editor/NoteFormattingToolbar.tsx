import { blockHasType, filenameFromURL, isTableCellSelection } from '@blocknote/core'
import { FormattingToolbarExtension, LinkToolbarExtension, ShowSelectionExtension } from '@blocknote/core/extensions'
import {
  BlockTypeSelect,
  ColorStyleButton,
  FileCaptionButton,
  FileDeleteButton,
  FileRenameButton,
  FileReplaceButton,
  FormattingToolbar,
  ScreenReaderOnlySubmit,
  TableCellMergeButton,
  TextAlignButton,
  useBlockNoteEditor,
  useComponentsContext,
  useDictionary,
  useEditorState,
  useExtension,
  usePortalElement,
} from '@blocknote/react'
import { links } from '@theuth/documents/schema'
import {
  Bold,
  Check,
  Code,
  Copy,
  Download,
  IndentDecrease,
  IndentIncrease,
  Italic,
  Link,
  Strikethrough,
  Underline,
} from 'lucide-react'
import { type ComponentType, type KeyboardEvent as ReactKeyboardEvent, useCallback, useEffect, useState } from 'react'
import { type LinkPopoverTrigger, formatEditorShortcut } from '@/components/editor/editorShortcuts'
import { openLink } from '@/lib/open-link'
import { extFor, isLocal, peekBlob, readBytes, saveBlob, saveOrOfferShare, sharesFiles, triggerDownload } from '@/lib/files'
import { notify } from '@/lib/notify'
import { container, isMobile } from '@/lib/platform'
import { useEngines } from '@/link/engines'
import type { Api } from '@/rpc/bindings/client'
import { useConnection } from '@/store/connection'
import { isAttachmentPath } from './noteImages'

type BasicStyle = 'bold' | 'italic' | 'underline' | 'strike' | 'code'

const STYLE_META: Record<
  BasicStyle,
  { label: string; shortcut: string; Icon: ComponentType<{ className?: string }> }
> = {
  bold: { label: 'Bold', shortcut: 'Mod+B', Icon: Bold },
  italic: { label: 'Italic', shortcut: 'Mod+I', Icon: Italic },
  underline: { label: 'Underline', shortcut: 'Mod+U', Icon: Underline },
  strike: { label: 'Strikethrough', shortcut: 'Mod+Shift+X', Icon: Strikethrough },
  code: { label: 'Inline code', shortcut: 'Mod+E', Icon: Code },
}

const VALID_URL_SCHEME = /^[a-z][a-z0-9+.-]*:/i

/**
 * Normalize a user-typed link target: preserves explicit schemes (`https:`, `http:`, `theuth:`, `mailto:`, `code:`, …),
 * prefixes bare domains with `https://`, and returns `""` for whitespace-only input.
 */
export function normalizeLinkHref(raw: string): string {
  const trimmed = raw.trim()
  if (!trimmed) return ''
  if (VALID_URL_SCHEME.test(trimmed)) return links.isValidLink(trimmed) ? trimmed : ''
  return `https://${trimmed}`
}

function tooltipWithShortcut(label: string, shortcut: string): string {
  const hint = formatEditorShortcut(shortcut)
  return hint ? `${label} ${hint}` : label
}

function hasBooleanStyle(editor: ReturnType<typeof useBlockNoteEditor>, style: BasicStyle): boolean {
  const spec = editor.schema.styleSchema[style]
  return Boolean(spec && spec.type === style && spec.propSchema === 'boolean')
}

function NoteBasicTextStyleButton({ style }: { style: BasicStyle }) {
  const Components = useComponentsContext()!
  const editor = useBlockNoteEditor()
  const state = useEditorState({
    editor,
    selector: ({ editor: ed }) => {
      if (!ed.isEditable || !hasBooleanStyle(ed, style)) return undefined
      const blocks = ed.getSelection()?.blocks ?? [ed.getTextCursorPosition().block]
      if (!blocks.some((b) => b.content !== undefined)) return undefined
      return { active: style in ed.getActiveStyles() }
    },
  })

  const onClick = useCallback(() => {
    editor.focus()
    editor.toggleStyles({ [style]: true } as Record<string, boolean>)
  }, [editor, style])

  if (state === undefined) return null
  const { label, shortcut, Icon } = STYLE_META[style]
  const tip = tooltipWithShortcut(label, shortcut)

  return (
    <Components.FormattingToolbar.Button
      className="bn-button"
      data-test={style}
      onClick={onClick}
      isSelected={state.active}
      label={tip}
      mainTooltip={tip}
      icon={<Icon className="size-4" />}
    />
  )
}

function NoteNestBlockButton() {
  const Components = useComponentsContext()!
  const editor = useBlockNoteEditor()
  const visible = useEditorState({
    editor,
    selector: ({ editor: ed }) => ed.isEditable && ed.canNestBlock(),
  })

  const onClick = useCallback(() => {
    editor.focus()
    editor.nestBlock()
  }, [editor])

  if (!visible) return null
  const tip = tooltipWithShortcut('Nest block', 'Tab')

  return (
    <Components.FormattingToolbar.Button
      className="bn-button"
      data-test="nestBlock"
      onClick={onClick}
      label={tip}
      mainTooltip={tip}
      icon={<IndentIncrease className="size-4" />}
    />
  )
}

function NoteUnnestBlockButton() {
  const Components = useComponentsContext()!
  const editor = useBlockNoteEditor()
  const visible = useEditorState({
    editor,
    selector: ({ editor: ed }) => ed.isEditable && ed.canUnnestBlock(),
  })

  const onClick = useCallback(() => {
    editor.focus()
    editor.unnestBlock()
  }, [editor])

  if (!visible) return null
  const tip = tooltipWithShortcut('Unnest block', 'Shift+Tab')

  return (
    <Components.FormattingToolbar.Button
      className="bn-button"
      data-test="unnestBlock"
      onClick={onClick}
      label={tip}
      mainTooltip={tip}
      icon={<IndentDecrease className="size-4" />}
    />
  )
}

/**
 * Link button for the note formatting toolbar: opens on click or via `linkTrigger` (fired by `editorShortcutsExtension`
 * when `Mod+K` is pressed over a non-empty selection). Unlike BlockNote's default `CreateLinkButton`, this never binds
 * a raw `Cmd+K` DOM listener that would steal collapsed-cursor `Mod+K` from global Search, and accepts `theuth://` links.
 */
function NoteCreateLinkButton({ linkTrigger }: { linkTrigger?: LinkPopoverTrigger }) {
  const Components = useComponentsContext()!
  const dict = useDictionary()
  const editor = useBlockNoteEditor()
  const toolbar = useExtension(FormattingToolbarExtension)
  const linkExt = useExtension(LinkToolbarExtension)
  const { showSelection } = useExtension(ShowSelectionExtension)
  const portalElement = usePortalElement()
  const [open, setOpen] = useState(false)

  const state = useEditorState({
    editor,
    selector: ({ editor: ed }) => {
      if (!ed.isEditable) return undefined
      if (!('link' in ed.schema.inlineContentSchema) || ed.schema.inlineContentSchema.link !== 'link') return undefined
      if (isTableCellSelection(ed.prosemirrorState.selection)) return undefined
      const blocks = ed.getSelection()?.blocks ?? [ed.getTextCursorPosition().block]
      if (!blocks.some((b) => b.content !== undefined)) return undefined
      return {
        url: ed.getSelectedLinkUrl() ?? '',
        text: ed.getSelectedText(),
        from: ed.prosemirrorState.selection.from,
      }
    },
  })

  const [url, setUrl] = useState(state?.url ?? '')

  useEffect(() => {
    showSelection(open, 'createLinkButton')
    return () => showSelection(false, 'createLinkButton')
  }, [open, showSelection])

  useEffect(() => {
    setUrl(state?.url ?? '')
  }, [state?.url, open])

  useEffect(() => {
    if (!linkTrigger) return
    const check = () => {
      if (linkTrigger.consume()) setOpen(true)
    }
    check()
    return linkTrigger.subscribe(check)
  }, [linkTrigger])

  const commit = useCallback(() => {
    if (!state) return
    const href = normalizeLinkHref(url)
    if (!href) {
      if (state.url) linkExt.deleteLink(state.from)
      setOpen(false)
      toolbar.store.setState(false)
      editor.focus()
      return
    }
    linkExt.editLink(href, state.text, state.from)
    setOpen(false)
    toolbar.store.setState(false)
  }, [editor, linkExt, state, toolbar, url])

  const onKeyDown = useCallback(
    (e: ReactKeyboardEvent<HTMLInputElement>) => {
      if (e.key === 'Enter' && !e.nativeEvent.isComposing) {
        e.preventDefault()
        commit()
      } else if (e.key === 'Escape') {
        e.preventDefault()
        setOpen(false)
        editor.focus()
      }
    },
    [commit, editor],
  )

  if (state === undefined) return null
  const tip = tooltipWithShortcut(dict.formatting_toolbar.link.tooltip, 'Mod+K')

  return (
    <Components.Generic.Popover.Root open={open} onOpenChange={setOpen} portalElement={portalElement}>
      <Components.Generic.Popover.Trigger>
        <Components.FormattingToolbar.Button
          className="bn-button"
          data-test="createLink"
          label={tip}
          mainTooltip={tip}
          isSelected={Boolean(state.url)}
          icon={<Link className="size-4" />}
          onClick={() => setOpen((prev) => !prev)}
        />
      </Components.Generic.Popover.Trigger>
      <Components.Generic.Popover.Content className="bn-popover-content bn-form-popover" variant="form-popover">
        <Components.Generic.Form.Root onSubmit={commit} submitButton={<ScreenReaderOnlySubmit />}>
          <Components.Generic.Form.TextInput
            className="bn-text-input"
            name="url"
            icon={<Link className="size-3.5" />}
            autoFocus
            placeholder={dict.link_toolbar.form.url_placeholder}
            value={url}
            onChange={(e) => setUrl(e.currentTarget.value)}
            onKeyDown={onKeyDown}
          />
        </Components.Generic.Form.Root>
      </Components.Generic.Popover.Content>
    </Components.Generic.Popover.Root>
  )
}

/** Convert an arbitrary image `Blob` (JPEG/WebP/SVG/…) to `image/png` so `ClipboardItem` succeeds in WebKit/Chromium. */
export async function toPngBlob(blob: Blob): Promise<Blob> {
  if (blob.type === 'image/png') return blob
  if (typeof document === 'undefined' || typeof Image === 'undefined' || typeof URL.createObjectURL !== 'function') {
    return blob
  }
  const objectUrl = URL.createObjectURL(blob)
  try {
    const img = await new Promise<HTMLImageElement>((resolve, reject) => {
      const el = new Image()
      el.onload = () => resolve(el)
      el.onerror = () => reject(new Error('Could not decode image'))
      el.src = objectUrl
    })
    const width = img.naturalWidth || img.width
    const height = img.naturalHeight || img.height
    if (!width || !height) return blob
    const canvas = document.createElement('canvas')
    canvas.width = width
    canvas.height = height
    const ctx = canvas.getContext('2d')
    if (!ctx) return blob
    ctx.drawImage(img, 0, 0)
    const png = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, 'image/png'))
    return png ?? blob
  } finally {
    URL.revokeObjectURL(objectUrl)
  }
}

/**
 * Copy an image to the clipboard, starting `navigator.clipboard.write([new ClipboardItem({ 'image/png': promise })])`
 * synchronously inside the click gesture so WebKit / WKWebView / Safari never rejects with `NotAllowedError`.
 */
export function copyImageToClipboard(loadBlob: () => Promise<Blob>): Promise<void> {
  const { clipboard } = navigator
  if (typeof ClipboardItem === 'undefined' || !clipboard?.write) {
    return Promise.reject(new Error('Image clipboard copy is not supported in this environment'))
  }
  const pngPromise = loadBlob().then(toPngBlob)
  return clipboard.write([new ClipboardItem({ 'image/png': pngPromise })])
}

async function fetchBlockBlob({
  url,
  resolveFileUrl,
  api,
}: {
  url: string
  resolveFileUrl?: (url: string) => Promise<string>
  api: Api | null
}): Promise<Blob> {
  if (isAttachmentPath(url)) {
    if (resolveFileUrl) {
      const resolved = await resolveFileUrl(url)
      if (resolved && (resolved.startsWith('blob:') || resolved.startsWith('data:'))) {
        const res = await fetch(resolved)
        if (res.ok) return await res.blob()
      }
    }
    if (api) {
      const bytes = await readBytes(api, url)
      return new Blob([bytes])
    }
    throw new Error('Not connected — could not load attachment')
  }
  const resolved = resolveFileUrl ? await resolveFileUrl(url) : url
  if (!resolved) throw new Error('Could not resolve file URL')
  const res = await fetch(resolved)
  if (!res.ok) throw new Error(`Download failed (${res.status})`)
  return await res.blob()
}

function splitNameAndExt(name: string, fallbackExt: string): { stem: string; ext: string } {
  const dot = name.lastIndexOf('.')
  if (dot > 0 && dot < name.length - 1) {
    return { stem: name.slice(0, dot), ext: name.slice(dot + 1).toLowerCase() }
  }
  return { stem: name || 'file', ext: fallbackExt }
}

/**
 * Tauri-safe file/image download for note blocks (replaces BlockNote's `window.open(blobUrl)` which breaks in WKWebView):
 * - Desktop shell on local daemon: saves via `saveBlob` (attachment store + `revealItemInDir` + toast).
 * - Web, mobile, or remote engine: triggers `<a download>` on a blob URL (falling back to `openLink` for CORS-blocked remote URLs).
 */
export async function downloadNoteBlockFile({
  url,
  name,
  kind,
  resolveFileUrl,
  api,
  active,
}: {
  url: string
  name?: string
  kind: string
  resolveFileUrl?: (url: string) => Promise<string>
  api: Api | null
  active: string
}): Promise<void> {
  if (!url) return
  const displayName = name || filenameFromURL(url) || (kind === 'image' ? 'image.png' : 'file')
  const useDesktopSave = container() !== 'web' && !isMobile() && isLocal(active) && api !== null

  if (useDesktopSave) {
    try {
      const blob = await fetchBlockBlob({ url, resolveFileUrl, api })
      const inferredExt = extFor(Object.assign(blob, { name: displayName })) || (kind === 'image' ? 'png' : 'bin')
      const { stem, ext } = splitNameAndExt(displayName, inferredExt)
      await saveBlob(api, blob, stem, ext)
      return
    } catch (err) {
      if (!isAttachmentPath(url) && /^https?:/i.test(url)) {
        void openLink(url, { forceSystem: true })
        return
      }
      throw err
    }
  }

  // iOS: `<a download>` is ignored in WKWebView — the share sheet, in the tap's turn when the attachment is cached.
  if (sharesFiles()) {
    try {
      await saveOrOfferShare(displayName, peekBlob(url), () => fetchBlockBlob({ url, resolveFileUrl, api }))
    } catch (err) {
      if (!isAttachmentPath(url) && /^https?:/i.test(url)) {
        void openLink(url, { forceSystem: true })
        return
      }
      throw err
    }
    return
  }

  if (isAttachmentPath(url)) {
    if (!resolveFileUrl) throw new Error('Attachments cannot be downloaded in this view')
    const resolved = await resolveFileUrl(url)
    if (!resolved) throw new Error('Could not resolve attachment')
    triggerDownload(resolved, displayName)
    return
  }

  const resolved = resolveFileUrl ? await resolveFileUrl(url) : url
  if (!resolved) return
  if (resolved.startsWith('blob:') || resolved.startsWith('data:')) {
    triggerDownload(resolved, displayName)
    return
  }
  if (/^https?:/i.test(resolved)) {
    try {
      const res = await fetch(resolved)
      if (!res.ok) throw new Error(`HTTP ${res.status}`)
      const blob = await res.blob()
      const href = URL.createObjectURL(blob)
      try {
        triggerDownload(href, displayName)
      } finally {
        setTimeout(() => URL.revokeObjectURL(href), 1000)
      }
    } catch {
      void openLink(resolved, { forceSystem: true })
    }
    return
  }
  triggerDownload(resolved, displayName)
}

function NoteFileDownloadButton() {
  const Components = useComponentsContext()!
  const dict = useDictionary()
  const editor = useBlockNoteEditor()
  const api = useConnection((s) => s.api)
  const active = useEngines((s) => s.active)

  const block = useEditorState({
    editor,
    selector: ({ editor: ed }) => {
      const blocks = ed.getSelection()?.blocks ?? [ed.getTextCursorPosition().block]
      if (blocks.length !== 1) return undefined
      const b = blocks[0]!
      if (blockHasType(b, ed, b.type, { url: 'string' }) && b.props.url) return b
      return undefined
    },
  })

  const onClick = useCallback(() => {
    if (!block) return
    const name = 'name' in block.props && typeof block.props.name === 'string' ? block.props.name : undefined
    void downloadNoteBlockFile({
      url: block.props.url,
      name,
      kind: block.type,
      resolveFileUrl: editor.resolveFileUrl,
      api,
      active,
    }).catch((err: unknown) => {
      notify.error(err instanceof Error ? err.message : String(err))
    })
  }, [active, api, block, editor])

  if (!block) return null
  const label =
    dict.formatting_toolbar.file_download.tooltip[block.type] ||
    dict.formatting_toolbar.file_download.tooltip.file ||
    'Download file'

  return (
    <Components.FormattingToolbar.Button
      className="bn-button"
      data-test="downloadFile"
      label={label}
      mainTooltip={label}
      icon={<Download className="size-4" />}
      onClick={onClick}
    />
  )
}

function CopyImageButton() {
  const Components = useComponentsContext()!
  const editor = useBlockNoteEditor()
  const api = useConnection((s) => s.api)
  const [copied, setCopied] = useState(false)

  const block = useEditorState({
    editor,
    selector: ({ editor: ed }) => {
      const blocks = ed.getSelection()?.blocks ?? [ed.getTextCursorPosition().block]
      if (blocks.length !== 1) return undefined
      const b = blocks[0]!
      if (b.type === 'image' && blockHasType(b, ed, 'image', { url: 'string' }) && b.props.url) return b
      return undefined
    },
  })

  useEffect(() => {
    if (!copied) return
    const id = setTimeout(() => setCopied(false), 1500)
    return () => clearTimeout(id)
  }, [copied])

  const onClick = useCallback(() => {
    if (!block) return
    const url = block.props.url
    // Start ClipboardItem write synchronously in the click event so WebKit preserves user activation.
    void copyImageToClipboard(() => fetchBlockBlob({ url, resolveFileUrl: editor.resolveFileUrl, api }))
      .then(() => {
        setCopied(true)
        notify.message('Copied image')
      })
      .catch((err: unknown) => {
        notify.error(err instanceof Error ? err.message : String(err))
      })
  }, [api, block, editor])

  if (!block) return null
  const label = copied ? 'Copied image' : 'Copy image'

  return (
    <Components.FormattingToolbar.Button
      className="bn-button"
      data-test="copyImage"
      label={label}
      mainTooltip={label}
      icon={copied ? <Check className="size-4" /> : <Copy className="size-4" />}
      onClick={onClick}
    />
  )
}

/**
 * Custom formatting toolbar for notes: BlockNote defaults plus inline code (`Mod+E`), Tauri-safe file/image download,
 * synchronous `ClipboardItem` image copy, platform shortcut hints in tooltips, and `Mod+K` link popover coordination.
 */
export function NoteFormattingToolbar({ linkTrigger }: { linkTrigger?: LinkPopoverTrigger }) {
  return (
    <FormattingToolbar>
      <BlockTypeSelect key="blockTypeSelect" />
      <TableCellMergeButton key="tableCellMergeButton" />

      <FileCaptionButton key="fileCaptionButton" />
      <FileReplaceButton key="replaceFileButton" />
      <FileRenameButton key="fileRenameButton" />
      <FileDeleteButton key="fileDeleteButton" />
      <CopyImageButton key="copyImageButton" />
      <NoteFileDownloadButton key="fileDownloadButton" />

      <NoteBasicTextStyleButton key="boldStyleButton" style="bold" />
      <NoteBasicTextStyleButton key="italicStyleButton" style="italic" />
      <NoteBasicTextStyleButton key="underlineStyleButton" style="underline" />
      <NoteBasicTextStyleButton key="strikeStyleButton" style="strike" />
      <NoteBasicTextStyleButton key="codeStyleButton" style="code" />

      <TextAlignButton key="textAlignLeftButton" textAlignment="left" />
      <TextAlignButton key="textAlignCenterButton" textAlignment="center" />
      <TextAlignButton key="textAlignRightButton" textAlignment="right" />

      <ColorStyleButton key="colorStyleButton" />

      <NoteNestBlockButton key="nestBlockButton" />
      <NoteUnnestBlockButton key="unnestBlockButton" />

      <NoteCreateLinkButton key="createLinkButton" linkTrigger={linkTrigger} />
    </FormattingToolbar>
  )
}

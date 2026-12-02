import type { BlockNoteEditor } from '@blocknote/core'
import {
  CaseSensitive,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  Replace,
  ReplaceAll,
  Search,
  WholeWord,
  X,
} from 'lucide-react'
import { type JSX, type KeyboardEvent as ReactKeyboardEvent, useCallback, useEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { TextSelection } from 'prosemirror-state'
import { cn } from 'cn'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip'
import { type Key, isApple } from '@/lib/chord'
import { MENU_EDIT_EVENT } from '@/lib/menuEditRouter'
import type { MenuEditAction } from '@/lib/tauri'
import {
  FIND_EXTENSION_KEY,
  type FindPluginMeta,
  createFindExtension,
  findPluginKey,
  replaceActiveMatch,
  replaceAllMatches,
} from '@/components/editor/findPlugin'

const MAX_PREFILL_LENGTH = 200

export type FindShortcutAction = 'open-find' | 'open-replace' | 'next' | 'prev' | 'close'

/**
 * Pure shortcut classifier for the find bar.
 *
 * Uses `e.code` primarily (falling back to `e.key` when `e.code` is empty in synthetic events) so
 * macOS `⌘⌥F` — whose `e.key` is `'ƒ'` — still matches `KeyF`.
 */
export function classifyFindShortcut(
  e: Key,
  ctx: { open: boolean; inBar: boolean; editorFocused: boolean; editable: boolean },
  apple = isApple(),
): FindShortcutAction | null {
  const mod = apple ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey
  const code = e.code
  const key = e.key.toLowerCase()

  const isKeyF = code === 'KeyF' || (!code && key === 'f')
  const isKeyG = code === 'KeyG' || (!code && key === 'g')
  const isEscape = code === 'Escape' || e.key === 'Escape'

  // Mod+F / Mod+Alt+F open when either the editor or the find bar currently has focus.
  if (mod && isKeyF && !e.shiftKey && (ctx.editorFocused || ctx.inBar)) {
    if (e.altKey) return ctx.editable ? 'open-replace' : 'open-find'
    return 'open-find'
  }

  if (!ctx.open) return null

  // Mod+G / Mod+Shift+G cycle matches while the bar is open (from bar or editor).
  if (mod && !e.altKey && isKeyG && (ctx.inBar || ctx.editorFocused)) {
    return e.shiftKey ? 'prev' : 'next'
  }

  // Escape closes when focus is in the find bar or in the editor.
  if (isEscape && !e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey && (ctx.inBar || ctx.editorFocused)) {
    return 'close'
  }

  return null
}

/**
 * Decide how a native macOS `theuth:menu-edit` event maps to a FindBar action for one editor instance.
 *
 * - `'find'` / `'find-replace'`: opens if this bar is open, focus is in this bar/editor, OR this
 *   editor is the sole visible `.bn-editor` and focus isn't inside another editor or dialog.
 * - `'find-next'` / `'find-prev'`: steps matches only when this bar is open and focus isn't inside
 *   a different editor or modal dialog.
 */
export function classifyMenuEditForFind(
  action: MenuEditAction | string,
  ctx: {
    open: boolean
    inBar: boolean
    editorFocused: boolean
    visible: boolean
    soleVisibleEditor: boolean
    inOtherEditorOrDialog: boolean
  },
): 'open-find' | 'open-replace' | 'next' | 'prev' | null {
  if (!ctx.visible) return null
  if (action === 'find' || action === 'find-replace') {
    const claimed =
      ctx.inBar ||
      ctx.editorFocused ||
      ctx.open ||
      (ctx.soleVisibleEditor && !ctx.inOtherEditorOrDialog)
    if (!claimed) return null
    return action === 'find-replace' ? 'open-replace' : 'open-find'
  }
  if (action === 'find-next' || action === 'find-prev') {
    if (!ctx.open) return null
    if (!ctx.inBar && !ctx.editorFocused && ctx.inOtherEditorOrDialog) return null
    return action === 'find-next' ? 'next' : 'prev'
  }
  return null
}

function isElementVisible(el: HTMLElement | null | undefined): boolean {
  if (!el || !el.isConnected) return false
  for (let cur: HTMLElement | null = el; cur; cur = cur.parentElement) {
    if (cur.hidden || cur.getAttribute('aria-hidden') === 'true') return false
    if (typeof window !== 'undefined') {
      const style = window.getComputedStyle(cur)
      if (style.display === 'none' || style.visibility === 'hidden') return false
    }
  }
  return true
}

function countVisibleNoteEditors(): number {
  if (typeof document === 'undefined') return 0
  let count = 0
  for (const el of document.querySelectorAll<HTMLElement>('.bn-editor')) {
    if (isElementVisible(el)) count++
  }
  return count
}

function hasBlockingEditorOverlay(): boolean {
  if (typeof document === 'undefined') return false
  return Boolean(
    document.querySelector('[data-image-lightbox], #bn-suggestion-menu, .bn-suggestion-menu, .bn-popover-content'),
  )
}

/** Format the status label inside the find bar (`""`, `"No results"`, or `"3 of 12"`). */
export function formatMatchCount(query: string, matchCount: number, activeIndex: number): string {
  if (!query) return ''
  if (matchCount === 0) return 'No results'
  const shown = activeIndex >= 0 && activeIndex < matchCount ? activeIndex + 1 : 1
  return `${shown} of ${matchCount}`
}

/**
 * Extract a clean single-line prefill query from the editor's current selection.
 * Returns `null` for empty, whitespace-only, multi-line, or overly long selections.
 */
export function extractPrefillSelection(selectedText: string): string | null {
  if (!selectedText || selectedText.includes('\n') || selectedText.includes('\r')) return null
  if (!selectedText.trim()) return null
  if (selectedText.length > MAX_PREFILL_LENGTH) return null
  return selectedText
}

/**
 * Pick the portal host for the floating find bar:
 * - Prefer the non-scrolling wrapper around `.bn-container` when `.bn-container` scrolls, so the
 *   bar stays pinned top-right of the viewport while scrolling long notes.
 * - Otherwise fall back to the editor's direct parent element.
 */
function resolvePortalTarget(domElement: HTMLElement | undefined): HTMLElement | null {
  if (!domElement) return null
  const bnContainer = domElement.closest<HTMLElement>('.bn-container') ?? domElement.parentElement
  if (!bnContainer) return null
  const wrapper = bnContainer.parentElement
  if (wrapper && typeof window !== 'undefined') {
    const oy = window.getComputedStyle(bnContainer).overflowY
    if (oy === 'auto' || oy === 'scroll' || oy === 'overlay') {
      return wrapper
    }
  }
  return bnContainer
}

function getEditorView(editor: BlockNoteEditor<any, any, any>) {
  try {
    return editor.domElement ? editor.prosemirrorView : null
  } catch {
    return null
  }
}

/**
 * Floating Find & Replace bar for BlockNote notes.
 *
 * Self-registers its ProseMirror highlight plugin on `editor` (`note-find-match` /
 * `note-find-match-active`), portals into the editor's wrapper element top-right, and handles
 * `Mod+F`, `Mod+Alt+F`, `Mod+G` / `Mod+Shift+G`, `Enter` / `Shift+Enter`, and `Esc`.
 */
export function FindBar({ editor }: { editor: BlockNoteEditor<any, any, any> }): JSX.Element | null {
  const [open, setOpen] = useState(false)
  const [showReplace, setShowReplace] = useState(false)
  const [query, setQuery] = useState('')
  const [replacement, setReplacement] = useState('')
  const [caseSensitive, setCaseSensitive] = useState(false)
  const [wholeWord, setWholeWord] = useState(false)
  const [matchCount, setMatchCount] = useState(0)
  const [activeIndex, setActiveIndex] = useState(-1)
  const [portalTarget, setPortalTarget] = useState<HTMLElement | null>(null)
  const [editable, setEditable] = useState<boolean>(() => editor.isEditable)

  const barRef = useRef<HTMLDivElement>(null)
  const findInputRef = useRef<HTMLInputElement>(null)
  const replaceInputRef = useRef<HTMLInputElement>(null)
  const openRef = useRef(open)
  openRef.current = open
  const queryRef = useRef(query)
  queryRef.current = query

  // Sync plugin state snapshot into React state.
  const syncFromPlugin = useCallback(() => {
    const view = getEditorView(editor)
    if (!view) {
      setMatchCount(0)
      setActiveIndex(-1)
      return
    }
    const ps = findPluginKey.getState(view.state)
    setMatchCount(ps?.matches.length ?? 0)
    setActiveIndex(ps?.activeIndex ?? -1)
    setEditable(editor.isEditable)
  }, [editor])

  const dispatchMeta = useCallback(
    (meta: FindPluginMeta) => {
      const view = getEditorView(editor)
      if (!view) return
      view.dispatch(view.state.tr.setMeta(findPluginKey, meta))
      syncFromPlugin()
    },
    [editor, syncFromPlugin],
  )

  const scrollActiveIntoView = useCallback(() => {
    const dom = editor.domElement
    if (!dom) return
    requestAnimationFrame(() => {
      const activeEl = dom.querySelector<HTMLElement>('.note-find-match-active')
      if (!activeEl || !activeEl.isConnected) return
      const reduced =
        typeof window !== 'undefined' &&
        (window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ||
          document.documentElement.dataset.animations === 'off')
      activeEl.scrollIntoView({
        block: 'center',
        inline: 'nearest',
        behavior: reduced ? 'auto' : 'smooth',
      })
    })
  }, [editor])

  // Self-register the ProseMirror plugin once the editor is mounted, and resolve the portal target.
  useEffect(() => {
    let registered = false
    let positionedEl: HTMLElement | null = null
    let prevPosition = ''

    const attach = () => {
      const view = getEditorView(editor)
      if (!view) return
      if (!findPluginKey.getState(view.state)) {
        try {
          editor.registerExtension(createFindExtension())
          registered = true
        } catch {
          // Editor may be mid-unmount; ignore.
        }
      }
      const target = resolvePortalTarget(editor.domElement)
      setPortalTarget(target)
      if (target && target !== positionedEl && typeof window !== 'undefined') {
        if (positionedEl) {
          positionedEl.style.position = prevPosition
          positionedEl = null
        }
        if (window.getComputedStyle(target).position === 'static') {
          positionedEl = target
          prevPosition = target.style.position
          target.style.position = 'relative'
        }
      }
      setEditable(editor.isEditable)
    }

    attach()
    const offMount = editor.onMount(() => attach())

    return () => {
      offMount()
      if (positionedEl) {
        positionedEl.style.position = prevPosition
      }
      const view = getEditorView(editor)
      if (view && findPluginKey.getState(view.state)) {
        try {
          view.dispatch(view.state.tr.setMeta(findPluginKey, { type: 'clear' } satisfies FindPluginMeta))
        } catch {
          // Ignore if view already tore down.
        }
      }
      if (registered) {
        try {
          editor.unregisterExtension(FIND_EXTENSION_KEY)
        } catch {
          // Ignore if editor already unmounted.
        }
      }
    }
  }, [editor])

  // Keep match count fresh when the document changes while the bar is open.
  useEffect(() => {
    if (!open) return
    const offChange = editor.onChange(() => syncFromPlugin())
    return () => offChange()
  }, [editor, open, syncFromPlugin])

  // Apply search query & flags to the plugin whenever they change while open.
  useEffect(() => {
    if (!open) return
    const view = getEditorView(editor)
    const ps = view ? findPluginKey.getState(view.state) : undefined
    const currentMatch = ps && ps.activeIndex >= 0 ? ps.matches[ps.activeIndex] : undefined
    const anchorPos = currentMatch ? currentMatch.from : view ? view.state.selection.from : 0
    dispatchMeta({
      type: 'set',
      query,
      caseSensitive,
      wholeWord,
      anchorPos,
    })
    if (query) scrollActiveIntoView()
  }, [editor, open, query, caseSensitive, wholeWord, dispatchMeta, scrollActiveIntoView])

  const focusFindInput = useCallback((selectAll = true) => {
    requestAnimationFrame(() => {
      const input = findInputRef.current
      if (!input) return
      input.focus()
      if (selectAll) input.select()
    })
  }, [])

  const openFind = useCallback(
    (withReplace: boolean) => {
      const canEdit = editor.isEditable
      setEditable(canEdit)
      const prefill = extractPrefillSelection(editor.getSelectedText?.() ?? '')
      if (prefill !== null) {
        setQuery(prefill)
      }
      setOpen(true)
      if (withReplace && canEdit) {
        setShowReplace(true)
        if (openRef.current && queryRef.current && prefill === null) {
          requestAnimationFrame(() => {
            replaceInputRef.current?.focus()
            replaceInputRef.current?.select()
          })
          return
        }
      } else if (!withReplace && !openRef.current) {
        setShowReplace(false)
      }
      focusFindInput(true)
    },
    [editor, focusFindInput],
  )

  const closeFind = useCallback(() => {
    const view = getEditorView(editor)
    const activeMatch = view
      ? (() => {
          const ps = findPluginKey.getState(view.state)
          return ps && ps.activeIndex >= 0 ? ps.matches[ps.activeIndex] : undefined
        })()
      : undefined

    setOpen(false)
    if (view) {
      let tr = view.state.tr.setMeta(findPluginKey, { type: 'clear' } satisfies FindPluginMeta)
      if (activeMatch) {
        try {
          const clampedFrom = Math.max(0, Math.min(activeMatch.from, tr.doc.content.size))
          const clampedTo = Math.max(clampedFrom, Math.min(activeMatch.to, tr.doc.content.size))
          tr = tr.setSelection(TextSelection.create(tr.doc, clampedFrom, clampedTo)).scrollIntoView()
        } catch {
          // Concurrent remote edit may have invalidated the position; skip selection restore.
        }
      }
      view.dispatch(tr)
    }
    setMatchCount(0)
    setActiveIndex(-1)
    editor.focus()
  }, [editor])

  const stepMatch = useCallback(
    (dir: 'next' | 'prev') => {
      dispatchMeta({ type: dir })
      scrollActiveIntoView()
    },
    [dispatchMeta, scrollActiveIntoView],
  )

  const handleReplace = useCallback(() => {
    if (!editor.isEditable) return
    const view = getEditorView(editor)
    if (!view) return
    const tr = replaceActiveMatch(view.state, replacement)
    if (!tr) return
    view.dispatch(tr)
    syncFromPlugin()
    scrollActiveIntoView()
  }, [editor, replacement, syncFromPlugin, scrollActiveIntoView])

  const handleReplaceAll = useCallback(() => {
    if (!editor.isEditable) return
    const view = getEditorView(editor)
    if (!view) return
    const tr = replaceAllMatches(view.state, replacement)
    if (!tr) return
    view.dispatch(tr)
    syncFromPlugin()
  }, [editor, replacement, syncFromPlugin])

  // Global/container keydown listener scoped to this editor or its open find bar.
  useEffect(() => {
    const isEditorContext = (target: EventTarget | null) => {
      const el = target instanceof Node ? target : document.activeElement
      const inBar = Boolean(barRef.current && el && barRef.current.contains(el))
      const inEditorDom = Boolean(editor.domElement && el && editor.domElement.contains(el))
      const editorFocused = editor.isFocused() || inEditorDom
      const activeEl = el instanceof Element ? el : null
      const inOtherEditorOrDialog = Boolean(
        !inBar &&
          !inEditorDom &&
          activeEl &&
          activeEl.closest('.bn-editor, .ProseMirror, .cm-editor, [role="dialog"], [data-image-lightbox]'),
      )
      return { inBar, editorFocused, inOtherEditorOrDialog }
    }

    const onKeyDown = (e: KeyboardEvent) => {
      const { inBar, editorFocused, inOtherEditorOrDialog } = isEditorContext(e.target)
      if (inOtherEditorOrDialog) return
      const action = classifyFindShortcut(e, {
        open: openRef.current,
        inBar,
        editorFocused,
        editable: editor.isEditable,
      })
      if (!action) return
      // Let active overlays (image lightbox, slash/[[ suggestion menus, link popover) handle Esc first
      // when focus is in the editor rather than inside the find bar itself.
      if (action === 'close' && !inBar && hasBlockingEditorOverlay()) return
      e.preventDefault()
      e.stopPropagation()
      switch (action) {
        case 'open-find':
          openFind(false)
          break
        case 'open-replace':
          openFind(true)
          break
        case 'next':
          stepMatch('next')
          break
        case 'prev':
          stepMatch('prev')
          break
        case 'close':
          closeFind()
          break
      }
    }

    // Native macOS Edit menu bridge (`menu:edit` -> `theuth:menu-edit`).
    const onMenuEdit = (event: Event) => {
      const detail = (event as CustomEvent<string>).detail
      const { inBar, editorFocused, inOtherEditorOrDialog } = isEditorContext(document.activeElement)
      const visible = isElementVisible(editor.domElement)
      const mapped = classifyMenuEditForFind(detail, {
        open: openRef.current,
        inBar,
        editorFocused,
        visible,
        soleVisibleEditor: visible && countVisibleNoteEditors() === 1,
        inOtherEditorOrDialog,
      })
      if (!mapped) return
      event.preventDefault()
      switch (mapped) {
        case 'open-find':
          openFind(false)
          break
        case 'open-replace':
          openFind(true)
          break
        case 'next':
          stepMatch('next')
          break
        case 'prev':
          stepMatch('prev')
          break
      }
    }

    // Optional menu/command bridge events (`theuth:note-find`, `theuth:note-find-replace`).
    const onMenuFind = () => {
      const { inBar, editorFocused } = isEditorContext(document.activeElement)
      if (inBar || editorFocused || openRef.current) openFind(false)
    }
    const onMenuReplace = () => {
      const { inBar, editorFocused } = isEditorContext(document.activeElement)
      if (inBar || editorFocused || openRef.current) openFind(true)
    }

    window.addEventListener('keydown', onKeyDown, true)
    window.addEventListener(MENU_EDIT_EVENT, onMenuEdit)
    window.addEventListener('theuth:note-find', onMenuFind)
    window.addEventListener('theuth:note-find-replace', onMenuReplace)
    return () => {
      window.removeEventListener('keydown', onKeyDown, true)
      window.removeEventListener(MENU_EDIT_EVENT, onMenuEdit)
      window.removeEventListener('theuth:note-find', onMenuFind)
      window.removeEventListener('theuth:note-find-replace', onMenuReplace)
    }
  }, [editor, openFind, closeFind, stepMatch])

  const onFindInputKeyDown = (e: ReactKeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'Enter') {
      e.preventDefault()
      stepMatch(e.shiftKey ? 'prev' : 'next')
    } else if (e.key === 'Escape') {
      e.preventDefault()
      e.stopPropagation()
      closeFind()
    }
  }

  const onReplaceInputKeyDown = (e: ReactKeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'Enter') {
      e.preventDefault()
      const mod = isApple() ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey
      if (mod) {
        handleReplaceAll()
      } else {
        handleReplace()
      }
    } else if (e.key === 'Escape') {
      e.preventDefault()
      e.stopPropagation()
      closeFind()
    }
  }

  if (!open || !portalTarget) return null

  const apple = isApple()
  const countLabel = formatMatchCount(query, matchCount, activeIndex)
  const noMatches = query.length > 0 && matchCount === 0
  const hasMatches = matchCount > 0

  const bar = (
    <TooltipProvider delayDuration={400}>
      <div
        ref={barRef}
        role="search"
        aria-label="Find and replace"
        data-testid="note-find-bar"
        className={cn(
          'note-find-bar absolute top-3 right-4 z-30 flex w-[356px] max-w-[calc(100%-1.5rem)] flex-col gap-1.5',
          'rounded-xl border border-[var(--border-default)] bg-[var(--bg-elevated)]/95 p-1.5',
          'text-[var(--fg-primary)] shadow-lg backdrop-blur-sm',
          'animate-in fade-in-0 slide-in-from-top-1 duration-150 motion-reduce:animate-none',
        )}
      >
        {/* Find row */}
        <div className="flex items-center gap-1">
          {editable && (
            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-xs"
                  aria-label={showReplace ? 'Hide replace' : 'Show replace'}
                  aria-expanded={showReplace}
                  onClick={() => setShowReplace((prev) => !prev)}
                  className="text-[var(--fg-secondary)] hover:bg-[var(--bg-layer-2)] hover:text-[var(--fg-primary)]"
                >
                  <ChevronRight
                    className={cn(
                      'size-3.5 transition-transform duration-150 motion-reduce:transition-none',
                      showReplace && 'rotate-90',
                    )}
                  />
                </Button>
              </TooltipTrigger>
              <TooltipContent side="bottom">
                {showReplace ? 'Hide replace' : `Replace (${apple ? '⌘⌥F' : 'Ctrl+Alt+F'})`}
              </TooltipContent>
            </Tooltip>
          )}

          <div className="relative flex min-w-0 flex-1 items-center">
            <Search
              aria-hidden="true"
              className="pointer-events-none absolute left-2 size-3.5 text-[var(--fg-tertiary)]"
            />
            <Input
              ref={findInputRef}
              type="text"
              dictate={false}
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={onFindInputKeyDown}
              placeholder="Find…"
              aria-label="Find in note"
              aria-invalid={noMatches || undefined}
              spellCheck={false}
              autoComplete="off"
              className={cn(
                'h-7 rounded-md border-[var(--border-default)] bg-[var(--bg-layer-1)] pl-7 pr-13 text-xs',
                'text-[var(--fg-primary)] placeholder:text-[var(--fg-tertiary)]',
                'focus-visible:border-[var(--fg-accent)] focus-visible:ring-[var(--fg-accent)]/25',
                noMatches && 'border-[var(--status-danger-border)] focus-visible:border-[var(--status-danger-border)]',
              )}
            />
            <div className="absolute right-1 flex items-center gap-0.5">
              <Tooltip>
                <TooltipTrigger asChild>
                  <button
                    type="button"
                    aria-label="Match case"
                    aria-pressed={caseSensitive}
                    onClick={() => setCaseSensitive((v) => !v)}
                    className={cn(
                      'inline-flex size-5 items-center justify-center rounded text-[11px] font-medium transition-colors outline-none',
                      'focus-visible:ring-2 focus-visible:ring-[var(--fg-accent)]/50',
                      caseSensitive
                        ? 'bg-[var(--fg-accent)]/15 text-[var(--fg-accent)] ring-1 ring-inset ring-[var(--fg-accent)]/35'
                        : 'text-[var(--fg-tertiary)] hover:bg-[var(--bg-layer-2)] hover:text-[var(--fg-primary)]',
                    )}
                  >
                    <CaseSensitive className="size-3.5" />
                  </button>
                </TooltipTrigger>
                <TooltipContent side="bottom">Match case (Aa)</TooltipContent>
              </Tooltip>

              <Tooltip>
                <TooltipTrigger asChild>
                  <button
                    type="button"
                    aria-label="Match whole word"
                    aria-pressed={wholeWord}
                    onClick={() => setWholeWord((v) => !v)}
                    className={cn(
                      'inline-flex size-5 items-center justify-center rounded transition-colors outline-none',
                      'focus-visible:ring-2 focus-visible:ring-[var(--fg-accent)]/50',
                      wholeWord
                        ? 'bg-[var(--fg-accent)]/15 text-[var(--fg-accent)] ring-1 ring-inset ring-[var(--fg-accent)]/35'
                        : 'text-[var(--fg-tertiary)] hover:bg-[var(--bg-layer-2)] hover:text-[var(--fg-primary)]',
                    )}
                  >
                    <WholeWord className="size-3.5" />
                  </button>
                </TooltipTrigger>
                <TooltipContent side="bottom">Match whole word</TooltipContent>
              </Tooltip>
            </div>
          </div>

          {countLabel && (
            <span
              aria-live="polite"
              className={cn(
                'shrink-0 px-1 font-mono text-[11px] tabular-nums select-none',
                noMatches ? 'text-[var(--status-danger-fg)]' : 'text-[var(--fg-secondary)]',
              )}
            >
              {countLabel}
            </span>
          )}

          <div className="flex shrink-0 items-center gap-0.5">
            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-xs"
                  aria-label="Previous match"
                  disabled={!hasMatches}
                  onClick={() => stepMatch('prev')}
                  className="text-[var(--fg-secondary)] hover:bg-[var(--bg-layer-2)] hover:text-[var(--fg-primary)]"
                >
                  <ChevronUp className="size-3.5" />
                </Button>
              </TooltipTrigger>
              <TooltipContent side="bottom">
                Previous match ({apple ? '⇧⏎' : 'Shift+Enter'})
              </TooltipContent>
            </Tooltip>

            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-xs"
                  aria-label="Next match"
                  disabled={!hasMatches}
                  onClick={() => stepMatch('next')}
                  className="text-[var(--fg-secondary)] hover:bg-[var(--bg-layer-2)] hover:text-[var(--fg-primary)]"
                >
                  <ChevronDown className="size-3.5" />
                </Button>
              </TooltipTrigger>
              <TooltipContent side="bottom">
                Next match ({apple ? '⏎' : 'Enter'})
              </TooltipContent>
            </Tooltip>

            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-xs"
                  aria-label="Close find bar"
                  onClick={closeFind}
                  className="text-[var(--fg-secondary)] hover:bg-[var(--bg-layer-2)] hover:text-[var(--fg-primary)]"
                >
                  <X className="size-3.5" />
                </Button>
              </TooltipTrigger>
              <TooltipContent side="bottom">Close (Esc)</TooltipContent>
            </Tooltip>
          </div>
        </div>

        {/* Replace row */}
        {showReplace && editable && (
          <div className="flex items-center gap-1 pl-7">
            <Input
              ref={replaceInputRef}
              type="text"
              dictate={false}
              value={replacement}
              onChange={(e) => setReplacement(e.target.value)}
              onKeyDown={onReplaceInputKeyDown}
              placeholder="Replace…"
              aria-label="Replace with"
              spellCheck={false}
              autoComplete="off"
              className={cn(
                'h-7 min-w-0 flex-1 rounded-md border-[var(--border-default)] bg-[var(--bg-layer-1)] px-2 text-xs',
                'text-[var(--fg-primary)] placeholder:text-[var(--fg-tertiary)]',
                'focus-visible:border-[var(--fg-accent)] focus-visible:ring-[var(--fg-accent)]/25',
              )}
            />

            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  type="button"
                  variant="ghost"
                  size="xs"
                  aria-label="Replace current match"
                  disabled={!hasMatches || activeIndex < 0}
                  onClick={handleReplace}
                  className="h-7 px-2 text-[11px] text-[var(--fg-secondary)] hover:bg-[var(--bg-layer-2)] hover:text-[var(--fg-primary)]"
                >
                  <Replace className="size-3" />
                  <span>Replace</span>
                </Button>
              </TooltipTrigger>
              <TooltipContent side="bottom">
                Replace ({apple ? '⏎' : 'Enter'})
              </TooltipContent>
            </Tooltip>

            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  type="button"
                  variant="ghost"
                  size="xs"
                  aria-label="Replace all matches"
                  disabled={!hasMatches}
                  onClick={handleReplaceAll}
                  className="h-7 px-2 text-[11px] text-[var(--fg-secondary)] hover:bg-[var(--bg-layer-2)] hover:text-[var(--fg-primary)]"
                >
                  <ReplaceAll className="size-3" />
                  <span>All</span>
                </Button>
              </TooltipTrigger>
              <TooltipContent side="bottom">
                Replace all ({apple ? '⌘⏎' : 'Ctrl+Enter'})
              </TooltipContent>
            </Tooltip>
          </div>
        )}
      </div>
    </TooltipProvider>
  )

  return createPortal(bar, portalTarget)
}

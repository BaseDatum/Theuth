import { Check, Search, X } from 'lucide-react'
import { type KeyboardEvent, memo, startTransition, useEffect, useId, useMemo, useRef, useState } from 'react'
import { cn } from '@/lib/utils'
import {
  DEFAULT_LIBRARY_REGISTRY,
  extractCompletedTokenOnSpace,
  type FilterToken,
  getOmniboxSuggestions,
  type LibraryItemType,
  type LibraryRegistry,
  type OmniboxSuggestion,
  parseSingleToken,
  removeTokenAt,
  replaceTrailingFragment,
  stripTrailingFragment,
  toggleSubToken,
  toggleTypeToken,
  upsertToken,
} from './libraryFilter'

const COLON_FRAGMENT_RE = /(?:^|\s)(?:type|sub|project|updated):[^\s]*$/i

export type LibraryOmniboxProps = {
  tokens: readonly FilterToken[]
  text: string
  availableTypes: readonly LibraryItemType[]
  projects: readonly string[]
  registry?: LibraryRegistry
  onTokensChange(tokens: FilterToken[]): void
  onTextChange(text: string): void
  className?: string
}

/**
 * Design C command-style omnibox: single input accepting free text plus structured `type:`, `sub:`,
 * `project:`, and `updated:` tokens rendered as removable chips, with keyboard-navigable autocomplete
 * suggestions derived from `librarySources`.
 *
 * Input text is kept locally so keystrokes paint immediately without synchronously re-rendering
 * library sources or the full list; filter text updates are scheduled via `startTransition`.
 */
export const LibraryOmnibox = memo(function LibraryOmnibox({
  tokens,
  text,
  availableTypes,
  projects,
  registry = DEFAULT_LIBRARY_REGISTRY,
  onTokensChange,
  onTextChange,
  className,
}: LibraryOmniboxProps) {
  const listboxId = useId()
  const inputRef = useRef<HTMLInputElement | null>(null)
  const containerRef = useRef<HTMLDivElement | null>(null)
  const [localText, setLocalText] = useState(text)
  const [prevPropText, setPrevPropText] = useState(text)
  const pendingEmitsRef = useRef<string[]>([])
  const [focused, setFocused] = useState(false)
  const [dismissed, setDismissed] = useState(false)
  const [activeIndex, setActiveIndex] = useState(0)

  // Reconcile external resets (e.g. clicking Reset / Clear filters) without clobbering in-flight typing.
  if (text !== prevPropText) {
    setPrevPropText(text)
    const pendingIdx = pendingEmitsRef.current.indexOf(text)
    if (pendingIdx >= 0) {
      pendingEmitsRef.current.splice(0, pendingIdx + 1)
    } else {
      pendingEmitsRef.current.length = 0
      setLocalText(text)
    }
  }

  const commitText = (next: string, urgent = false) => {
    setLocalText(next)
    pendingEmitsRef.current.push(next)
    if (urgent) {
      onTextChange(next)
    } else {
      startTransition(() => onTextChange(next))
    }
  }

  const suggestions = useMemo(
    () =>
      getOmniboxSuggestions({
        input: localText,
        tokens,
        availableTypes,
        projects,
        registry,
      }),
    [localText, tokens, availableTypes, projects, registry],
  )

  // Open automatically when focused and typing a token key (`type:`, `sub:`, `project:`, `updated:`) or matching prefix.
  const hasColonFragment = COLON_FRAGMENT_RE.test(localText)
  const dropdownOpen =
    focused &&
    !dismissed &&
    suggestions.length > 0 &&
    (hasColonFragment || localText.trim() === '' || suggestions.some((s) => s.kind === 'prefix'))

  const clampedIndex = suggestions.length === 0 ? -1 : Math.min(activeIndex, suggestions.length - 1)

  useEffect(() => {
    setActiveIndex(0)
  }, [localText])

  const applySuggestion = (sug: OmniboxSuggestion) => {
    if (sug.kind === 'prefix') {
      const nextText = replaceTrailingFragment(localText, sug.insert)
      commitText(nextText)
      setDismissed(false)
      setActiveIndex(0)
      inputRef.current?.focus()
      return
    }

    const nextTokens =
      sug.token.kind === 'type' && sug.active
        ? toggleTypeToken(tokens, sug.token.value)
        : sug.token.kind === 'sub' && sug.active
          ? toggleSubToken(tokens, sug.token.value)
          : upsertToken(tokens, sug.token)
    onTokensChange(nextTokens)
    commitText(stripTrailingFragment(localText), true)
    setActiveIndex(0)
    setDismissed(false)
    inputRef.current?.focus()
  }

  const handleInputChange = (raw: string) => {
    setDismissed(false)
    const completed = extractCompletedTokenOnSpace(raw, registry)
    if (completed) {
      onTokensChange(upsertToken(tokens, completed.token))
      commitText(completed.remaining, true)
      return
    }
    commitText(raw)
  }

  const handleKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'ArrowDown') {
      if (suggestions.length > 0) {
        e.preventDefault()
        if (!dropdownOpen) {
          setDismissed(false)
          setActiveIndex(0)
        } else {
          setActiveIndex((i) => (i + 1) % suggestions.length)
        }
      }
      return
    }

    if (e.key === 'ArrowUp') {
      if (dropdownOpen && suggestions.length > 0) {
        e.preventDefault()
        setActiveIndex((i) => (i <= 0 ? suggestions.length - 1 : i - 1))
      }
      return
    }

    if (e.key === 'Tab') {
      if (dropdownOpen && clampedIndex >= 0 && suggestions[clampedIndex]) {
        e.preventDefault()
        applySuggestion(suggestions[clampedIndex]!)
      }
      return
    }

    if (e.key === 'Enter') {
      if (dropdownOpen && clampedIndex >= 0 && suggestions[clampedIndex]) {
        const sug = suggestions[clampedIndex]!
        // Only hijack Enter on empty input if user explicitly navigated or typed a fragment.
        if (localText.trim() !== '' || hasColonFragment) {
          e.preventDefault()
          applySuggestion(sug)
          return
        }
      }
      // Fallback: if the trailing text is a valid `key:value` token, convert it.
      const trimmed = localText.trim()
      if (trimmed) {
        const lastSpace = trimmed.lastIndexOf(' ')
        const tail = lastSpace >= 0 ? trimmed.slice(lastSpace + 1) : trimmed
        const parsed = parseSingleToken(tail, registry)
        if (parsed) {
          e.preventDefault()
          onTokensChange(upsertToken(tokens, parsed))
          commitText(lastSpace >= 0 ? trimmed.slice(0, lastSpace).trimEnd() : '', true)
          setDismissed(true)
        }
      }
      return
    }

    if (e.key === 'Backspace' && localText === '' && tokens.length > 0) {
      e.preventDefault()
      onTokensChange(removeTokenAt(tokens, tokens.length - 1))
      return
    }

    if (e.key === 'Escape') {
      if (dropdownOpen) {
        e.preventDefault()
        setDismissed(true)
      } else if (localText !== '') {
        e.preventDefault()
        commitText('')
      }
    }
  }

  const hasContent = tokens.length > 0 || localText.length > 0

  return (
    <div ref={containerRef} className={cn('relative min-w-[160px] flex-1', className)}>
      <div
        role="combobox"
        aria-expanded={dropdownOpen}
        aria-haspopup="listbox"
        aria-controls={dropdownOpen ? listboxId : undefined}
        onClick={() => inputRef.current?.focus()}
        className={cn(
          'flex min-h-9 w-full cursor-text flex-wrap items-center gap-1 rounded-[10px] border bg-layer-1 px-2.5 py-1 transition-colors',
          focused
            ? 'border-[var(--fg-accent)] ring-2 ring-[var(--fg-accent)]/15'
            : 'border-border-subtle hover:border-border-default',
        )}
      >
        <Search className="mr-0.5 size-3.5 shrink-0 text-fg-tertiary" aria-hidden />

        {tokens.map((tok, i) => (
          <span
            key={`${tok.kind}:${tok.value}:${i}`}
            data-library-token={`${tok.kind}:${tok.value}`}
            className="inline-flex h-6 items-center gap-1 rounded-md border border-[var(--fg-accent)]/30 bg-[var(--fg-accent)]/10 pl-2 pr-1 font-mono text-xs text-foreground"
          >
            <span className="text-fg-secondary">{tok.kind}:</span>
            <span className="max-w-[140px] truncate font-medium text-[var(--fg-accent)]">{tok.value}</span>
            <button
              type="button"
              aria-label={`Remove ${tok.kind}:${tok.value}`}
              onMouseDown={(e) => e.preventDefault()}
              onClick={(e) => {
                e.stopPropagation()
                onTokensChange(removeTokenAt(tokens, i))
                inputRef.current?.focus()
              }}
              className="flex size-4 items-center justify-center rounded text-fg-tertiary hover:bg-[var(--fg-accent)]/15 hover:text-foreground"
            >
              <X className="size-3" aria-hidden />
            </button>
          </span>
        ))}

        <input
          ref={inputRef}
          type="text"
          value={localText}
          aria-label="Search library"
          aria-autocomplete="list"
          aria-activedescendant={dropdownOpen && clampedIndex >= 0 ? `${listboxId}-opt-${clampedIndex}` : undefined}
          placeholder={
            tokens.length > 0 ? 'Filter title or add token…' : 'Search library or filter (type: project: updated:)…'
          }
          spellCheck={false}
          className="h-6 min-w-[110px] flex-1 bg-transparent px-1 text-[13px] text-foreground placeholder:text-fg-tertiary outline-none"
          onFocus={() => {
            setFocused(true)
            setDismissed(false)
          }}
          onBlur={(e) => {
            if (!containerRef.current?.contains(e.relatedTarget as Node | null)) {
              setFocused(false)
            }
          }}
          onChange={(e) => handleInputChange(e.target.value)}
          onKeyDown={handleKeyDown}
        />

        {hasContent && (
          <button
            type="button"
            aria-label="Clear search and filters"
            onMouseDown={(e) => e.preventDefault()}
            onClick={(e) => {
              e.stopPropagation()
              onTokensChange([])
              commitText('', true)
              inputRef.current?.focus()
            }}
            className="flex size-5 shrink-0 items-center justify-center rounded-md text-fg-tertiary hover:bg-layer-2 hover:text-foreground"
          >
            <X className="size-3.5" aria-hidden />
          </button>
        )}
      </div>

      {dropdownOpen && (
        <div
          id={listboxId}
          role="listbox"
          aria-label="Filter token suggestions"
          className="absolute top-full right-0 left-0 z-40 mt-1.5 max-h-64 overflow-y-auto rounded-xl border border-border-default bg-elevated p-1 shadow-lg"
        >
          {suggestions.map((sug, idx) => {
            const active = idx === clampedIndex
            const key = sug.kind === 'prefix' ? `p:${sug.key}` : `t:${sug.token.kind}:${sug.token.value}`
            return (
              <button
                key={key}
                id={`${listboxId}-opt-${idx}`}
                type="button"
                role="option"
                aria-selected={active}
                data-suggestion={sug.label}
                onMouseDown={(e) => e.preventDefault()}
                onMouseEnter={() => setActiveIndex(idx)}
                onClick={() => applySuggestion(sug)}
                className={cn(
                  'flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors',
                  active ? 'bg-layer-2 text-foreground' : 'text-fg-secondary hover:bg-layer-2/70',
                )}
              >
                <span className="font-mono font-medium text-foreground">{sug.label}</span>
                <span className="min-w-0 flex-1 truncate text-fg-tertiary">
                  {sug.kind === 'prefix' ? sug.hint : sug.description}
                </span>
                {sug.kind === 'token' && sug.active && (
                  <Check className="size-3.5 shrink-0 text-[var(--fg-accent)]" aria-hidden />
                )}
              </button>
            )
          })}
          <div className="mt-1 flex items-center gap-3 border-t border-border-subtle px-2.5 pt-1.5 pb-1 text-[11px] text-fg-tertiary">
            <span>↑↓ navigate</span>
            <span>Tab / Enter accept</span>
            <span>Backspace remove</span>
            <span>Esc close</span>
          </div>
        </div>
      )}
    </div>
  )
})

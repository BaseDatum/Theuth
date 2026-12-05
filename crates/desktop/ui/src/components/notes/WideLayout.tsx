import { RectangleHorizontal } from 'lucide-react'
import { useCallback, useEffect, useState } from 'react'
import { Action } from '@/components/editor/DocumentPage'
import { isApple, label as chordLabel } from '@/lib/chord'

/** Per-device, for every note (like the outline rail's `theuth:note-outline-open`). */
export const WIDE_STORAGE_KEY = 'theuth:note-wide'
/**
 * ⌘⇧U / Ctrl+Shift+U: types no character on any layout (Option+W typed `∑`), and no other binding uses it
 * (`lib/shortcuts.ts`, the editor, find bar and whiteboard chords; ⌘U alone is underline, ⌘Y the whiteboard's redo).
 * Matched on `key`, not `code`, so the key labelled U works on AZERTY and Dvorak.
 */
export const WIDE_KEY = 'u'
const wideChord = (): string => `${isApple() ? 'Super' : 'Control'}+Shift+${WIDE_KEY.toUpperCase()}`

/** Exactly the chord: Shift + (⌘ on Apple, Ctrl elsewhere), no Alt, not a repeat, not an IME composition. */
export function isWideKey(e: KeyboardEvent): boolean {
  if (e.defaultPrevented || e.repeat || e.isComposing || e.altKey || !e.shiftKey) return false
  if (e.key.toLowerCase() !== WIDE_KEY) return false
  return isApple() ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey
}

function defaultStorage(): Storage | null {
  try {
    return typeof globalThis.localStorage?.getItem === 'function' ? globalThis.localStorage : null
  } catch {
    return null
  }
}

/** Read the persisted wide-sheet preference (`false` by default). */
export function readWidePref(storage: Pick<Storage, 'getItem'> | null = defaultStorage()): boolean {
  if (!storage) return false
  try {
    return storage.getItem(WIDE_STORAGE_KEY) === 'true'
  } catch {
    return false
  }
}

/** Persist the wide-sheet preference. */
export function writeWidePref(wide: boolean, storage: Pick<Storage, 'setItem'> | null = defaultStorage()): void {
  if (!storage) return
  try {
    storage.setItem(WIDE_STORAGE_KEY, wide ? 'true' : 'false')
  } catch {
    // Ignore quota / restricted storage errors.
  }
}

/** Persisted wide/page state of the note sheet (`data-paper="wide"`). */
export function useWidePreference(): [boolean, (next: boolean | ((prev: boolean) => boolean)) => void] {
  const [wide, setWideState] = useState<boolean>(() => readWidePref())
  const setWide = useCallback((next: boolean | ((prev: boolean) => boolean)) => {
    setWideState((prev) => {
      const value = typeof next === 'function' ? next(prev) : next
      writeWidePref(value)
      return value
    })
  }, [])
  return [wide, setWide]
}

/** The header toggle next to the outline button; mounted only where the layout applies, it also owns the chord. */
export function WideLayoutAction({ wide, onToggle }: { wide: boolean; onToggle: () => void }) {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (!isWideKey(e)) return
      e.preventDefault()
      onToggle()
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [onToggle])
  const chord = wideChord()
  return <Action label="Wide layout" tip={`Wide layout (${chordLabel(chord)})`} keys={chord.replace('Super', 'Meta')} icon={RectangleHorizontal} onClick={onToggle} pressed={wide} />
}

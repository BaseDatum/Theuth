import { describe, expect, test } from 'vitest'
import type { Key } from '@/lib/chord'
import { classifyFindShortcut, extractPrefillSelection, formatMatchCount } from './FindBar'

const key = (overrides: Partial<Key>): Key => ({
  code: '',
  key: '',
  altKey: false,
  ctrlKey: false,
  shiftKey: false,
  metaKey: false,
  ...overrides,
})

describe('classifyFindShortcut', () => {
  test('macOS Mod+F opens find only when editor or bar is focused', () => {
    const cmdF = key({ code: 'KeyF', key: 'f', metaKey: true })
    expect(
      classifyFindShortcut(cmdF, { open: false, inBar: false, editorFocused: true, editable: true }, true),
    ).toBe('open-find')
    expect(
      classifyFindShortcut(cmdF, { open: true, inBar: true, editorFocused: false, editable: true }, true),
    ).toBe('open-find')
    // Neither focused -> do not hijack unrelated panes
    expect(
      classifyFindShortcut(cmdF, { open: false, inBar: false, editorFocused: false, editable: true }, true),
    ).toBeNull()
    // Ctrl+F on macOS does not trigger
    const ctrlF = key({ code: 'KeyF', key: 'f', ctrlKey: true })
    expect(
      classifyFindShortcut(ctrlF, { open: false, inBar: false, editorFocused: true, editable: true }, true),
    ).toBeNull()
  })

  test('macOS Mod+Alt+F opens replace (even when Option+F produces key="ƒ") and falls back to find when readonly', () => {
    const cmdAltF = key({ code: 'KeyF', key: 'ƒ', metaKey: true, altKey: true })
    expect(
      classifyFindShortcut(cmdAltF, { open: false, inBar: false, editorFocused: true, editable: true }, true),
    ).toBe('open-replace')
    expect(
      classifyFindShortcut(cmdAltF, { open: false, inBar: false, editorFocused: true, editable: false }, true),
    ).toBe('open-find')
  })

  test('non-Apple uses Ctrl+F and Ctrl+Alt+F', () => {
    const ctrlF = key({ code: 'KeyF', key: 'f', ctrlKey: true })
    const ctrlAltF = key({ code: 'KeyF', key: 'f', ctrlKey: true, altKey: true })
    const metaF = key({ code: 'KeyF', key: 'f', metaKey: true })
    expect(
      classifyFindShortcut(ctrlF, { open: false, inBar: false, editorFocused: true, editable: true }, false),
    ).toBe('open-find')
    expect(
      classifyFindShortcut(ctrlAltF, { open: false, inBar: false, editorFocused: true, editable: true }, false),
    ).toBe('open-replace')
    expect(
      classifyFindShortcut(metaF, { open: false, inBar: false, editorFocused: true, editable: true }, false),
    ).toBeNull()
  })

  test('Mod+Shift+F is not intercepted', () => {
    const cmdShiftF = key({ code: 'KeyF', key: 'F', metaKey: true, shiftKey: true })
    expect(
      classifyFindShortcut(cmdShiftF, { open: false, inBar: false, editorFocused: true, editable: true }, true),
    ).toBeNull()
  })

  test('Mod+G and Mod+Shift+G navigate next/prev only while bar is open', () => {
    const cmdG = key({ code: 'KeyG', key: 'g', metaKey: true })
    const cmdShiftG = key({ code: 'KeyG', key: 'G', metaKey: true, shiftKey: true })
    expect(
      classifyFindShortcut(cmdG, { open: false, inBar: false, editorFocused: true, editable: true }, true),
    ).toBeNull()
    expect(
      classifyFindShortcut(cmdG, { open: true, inBar: true, editorFocused: false, editable: true }, true),
    ).toBe('next')
    expect(
      classifyFindShortcut(cmdShiftG, { open: true, inBar: false, editorFocused: true, editable: true }, true),
    ).toBe('prev')

    const ctrlG = key({ code: 'KeyG', key: 'g', ctrlKey: true })
    expect(
      classifyFindShortcut(ctrlG, { open: true, inBar: true, editorFocused: false, editable: true }, false),
    ).toBe('next')
  })

  test('Escape closes only while bar is open and focused in bar or editor', () => {
    const esc = key({ code: 'Escape', key: 'Escape' })
    expect(
      classifyFindShortcut(esc, { open: false, inBar: false, editorFocused: true, editable: true }, true),
    ).toBeNull()
    expect(
      classifyFindShortcut(esc, { open: true, inBar: true, editorFocused: false, editable: true }, true),
    ).toBe('close')
    expect(
      classifyFindShortcut(esc, { open: true, inBar: false, editorFocused: true, editable: true }, true),
    ).toBe('close')
    expect(
      classifyFindShortcut(esc, { open: true, inBar: false, editorFocused: false, editable: true }, true),
    ).toBeNull()
  })
})

describe('formatMatchCount', () => {
  test('formats empty, zero, and 1-based match counts', () => {
    expect(formatMatchCount('', 0, -1)).toBe('')
    expect(formatMatchCount('abc', 0, -1)).toBe('No results')
    expect(formatMatchCount('abc', 12, 2)).toBe('3 of 12')
    expect(formatMatchCount('abc', 1, 0)).toBe('1 of 1')
    expect(formatMatchCount('abc', 5, -1)).toBe('1 of 5')
  })
})

describe('extractPrefillSelection', () => {
  test('accepts concise single-line text and rejects empty, whitespace, multi-line, or huge selections', () => {
    expect(extractPrefillSelection('hello world')).toBe('hello world')
    expect(extractPrefillSelection('')).toBeNull()
    expect(extractPrefillSelection('   \t ')).toBeNull()
    expect(extractPrefillSelection('line 1\nline 2')).toBeNull()
    expect(extractPrefillSelection('line 1\rline 2')).toBeNull()
    expect(extractPrefillSelection('a'.repeat(200))).toBe('a'.repeat(200))
    expect(extractPrefillSelection('a'.repeat(201))).toBeNull()
  })
})

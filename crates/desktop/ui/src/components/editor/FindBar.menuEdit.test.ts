import '@/components/settings/test-dom'
import { describe, expect, test } from 'vitest'
import { classifyMenuEditForFind } from './FindBar'

describe('classifyMenuEditForFind', () => {
  test('opens find/replace when editor or find bar is focused or already open', () => {
    expect(
      classifyMenuEditForFind('find', {
        open: false,
        inBar: false,
        editorFocused: true,
        visible: true,
        soleVisibleEditor: false,
        inOtherEditorOrDialog: false,
      }),
    ).toBe('open-find')
    expect(
      classifyMenuEditForFind('find-replace', {
        open: false,
        inBar: true,
        editorFocused: false,
        visible: true,
        soleVisibleEditor: false,
        inOtherEditorOrDialog: false,
      }),
    ).toBe('open-replace')
    expect(
      classifyMenuEditForFind('find', {
        open: true,
        inBar: false,
        editorFocused: false,
        visible: true,
        soleVisibleEditor: false,
        inOtherEditorOrDialog: false,
      }),
    ).toBe('open-find')
  })

  test('opens find when sole visible editor and focus is not in another editor or dialog', () => {
    expect(
      classifyMenuEditForFind('find', {
        open: false,
        inBar: false,
        editorFocused: false,
        visible: true,
        soleVisibleEditor: true,
        inOtherEditorOrDialog: false,
      }),
    ).toBe('open-find')
    // Do not hijack when focus is in CodeMirror or a modal dialog
    expect(
      classifyMenuEditForFind('find', {
        open: false,
        inBar: false,
        editorFocused: false,
        visible: true,
        soleVisibleEditor: true,
        inOtherEditorOrDialog: true,
      }),
    ).toBeNull()
    // Do not hijack when multiple editors are visible and this one is unfocused
    expect(
      classifyMenuEditForFind('find', {
        open: false,
        inBar: false,
        editorFocused: false,
        visible: true,
        soleVisibleEditor: false,
        inOtherEditorOrDialog: false,
      }),
    ).toBeNull()
  })

  test('ignores hidden editors', () => {
    expect(
      classifyMenuEditForFind('find', {
        open: true,
        inBar: true,
        editorFocused: true,
        visible: false,
        soleVisibleEditor: true,
        inOtherEditorOrDialog: false,
      }),
    ).toBeNull()
  })

  test('find-next and find-prev step only when open and not blocked by another editor/dialog', () => {
    expect(
      classifyMenuEditForFind('find-next', {
        open: false,
        inBar: false,
        editorFocused: true,
        visible: true,
        soleVisibleEditor: true,
        inOtherEditorOrDialog: false,
      }),
    ).toBeNull()
    expect(
      classifyMenuEditForFind('find-next', {
        open: true,
        inBar: true,
        editorFocused: false,
        visible: true,
        soleVisibleEditor: true,
        inOtherEditorOrDialog: false,
      }),
    ).toBe('next')
    expect(
      classifyMenuEditForFind('find-prev', {
        open: true,
        inBar: false,
        editorFocused: true,
        visible: true,
        soleVisibleEditor: true,
        inOtherEditorOrDialog: false,
      }),
    ).toBe('prev')
    expect(
      classifyMenuEditForFind('find-next', {
        open: true,
        inBar: false,
        editorFocused: false,
        visible: true,
        soleVisibleEditor: true,
        inOtherEditorOrDialog: true,
      }),
    ).toBeNull()
  })

  test('ignores unrelated menu:edit actions', () => {
    for (const action of ['undo', 'redo', 'paste-plain'] as const) {
      expect(
        classifyMenuEditForFind(action, {
          open: true,
          inBar: true,
          editorFocused: true,
          visible: true,
          soleVisibleEditor: true,
          inOtherEditorOrDialog: false,
        }),
      ).toBeNull()
    }
  })
})

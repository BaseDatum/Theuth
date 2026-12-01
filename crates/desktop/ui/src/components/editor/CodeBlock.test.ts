import '../settings/test-dom'
import { BlockNoteEditor } from '@blocknote/core'
import { schema } from '@theuth/documents/schema'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import { CodeBlock, codeBlock } from './CodeBlock'

const notify = vi.hoisted(() => ({ message: vi.fn(), error: vi.fn() }))
vi.mock('@/lib/notify', () => ({ notify }))

afterEach(() => {
  vi.unstubAllGlobals()
  vi.clearAllMocks()
  document.body.innerHTML = ''
})

test('meta.highlight: the shiki language BlockNote loads, cell forms through the alias map, plain text skipped', () => {
  const highlight = (language: string) => codeBlock.implementation.meta?.highlight?.({ type: 'codeBlock', props: { language } } as never)
  expect(highlight('pwsh')).toBe('powershell')
  expect(highlight('shellscript')).toBe('shellscript')
  expect(highlight('py')).toBe('python')
  expect(highlight('rust')).toBe('rust')
  expect(highlight('ansi')).toBe('text')
  expect(highlight('constructor')).toBe('constructor')
})

test('CodeBlock copy button reads live raw text, works in read-only mode, and prevents selection mousedown', async () => {
  const writeText = vi.fn().mockResolvedValue(undefined)
  vi.stubGlobal('navigator', { clipboard: { writeText } })

  const editor = BlockNoteEditor.create({ schema })
  editor.replaceBlocks(editor.document, [{ type: 'codeBlock', props: { language: 'bash' }, content: '$ initial\n' }] as never)
  editor.isEditable = false
  const initialBlock = editor.document[0]!

  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await act(async () =>
    root.render(h(CodeBlock, { block: initialBlock as never, editor: editor as never, contentRef: () => undefined })),
  )

  const controls = host.querySelector<HTMLElement>('[contenteditable="false"]')!
  const select = controls.querySelector<HTMLSelectElement>('select')!
  const copyBtn = controls.querySelector<HTMLButtonElement>('button[aria-label="Copy code"]')!
  expect(select.disabled).toBe(true)
  expect(copyBtn.disabled).toBe(false)

  // Update the block in the editor without changing the `block` prop passed to render: click must read live content.
  const updated = '$ updated line\n# keep trailing blank\n\n'
  editor.updateBlock(initialBlock.id, { content: updated } as never)

  await act(async () => {
    const down = new MouseEvent('mousedown', { bubbles: true, cancelable: true })
    copyBtn.dispatchEvent(down)
    expect(down.defaultPrevented).toBe(true)
    copyBtn.click()
    await Promise.resolve()
  })

  expect(writeText).toHaveBeenCalledWith(updated)
  await act(async () => root.unmount())
})

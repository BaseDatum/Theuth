import '../settings/test-dom'
import { BlockNoteEditor } from '@blocknote/core'
import { schema } from '@theuth/documents/schema'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import { CodeBlock, MERMAID_PARSE_DEBOUNCE_MS, getCodeBlock } from './CodeBlock'

const notify = vi.hoisted(() => ({ message: vi.fn(), error: vi.fn() }))
const mermaidParseMock = vi.hoisted(() => vi.fn(async () => true))
const loadMermaidMock = vi.hoisted(() => vi.fn(async () => ({ parse: mermaidParseMock })))
vi.mock('@/lib/notify', () => ({ notify }))
vi.mock('@/components/chat/Mermaid', () => ({
  loadMermaid: loadMermaidMock,
  MermaidFence: ({ code }: { code: string }) => h('div', { 'data-mermaid-fence': code }),
}))

afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllGlobals()
  vi.clearAllMocks()
  document.body.innerHTML = ''
})

test('meta.highlight: the shiki language BlockNote loads, cell forms through the alias map, plain text skipped', () => {
  const highlight = (language: string) => getCodeBlock().implementation.meta?.highlight?.({ type: 'codeBlock', props: { language } } as never)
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

test('plain code <pre> disables spellCheck and mermaid.parse is debounced by 200ms', async () => {
  vi.useFakeTimers()
  const editor = BlockNoteEditor.create({ schema })
  editor.replaceBlocks(editor.document, [{ type: 'codeBlock', props: { language: 'mermaid' }, content: 'flowchart LR\n  A' }] as never)

  const host = document.createElement('div')
  document.body.appendChild(host)
  const root = createRoot(host)

  const renderCurrent = () =>
    root.render(h(CodeBlock, { block: editor.document[0]! as never, editor: editor as never, contentRef: () => undefined }))

  await act(async () => renderCurrent())

  const pre = host.querySelector('pre')!
  expect(pre.getAttribute('spellcheck')).toBe('false')

  // Typing rapidly within 200ms should NOT invoke mermaid.parse yet.
  await act(async () => {
    vi.advanceTimersByTime(100)
  })
  expect(mermaidParseMock).not.toHaveBeenCalled()

  editor.updateBlock(editor.document[0]!.id, { content: 'flowchart LR\n  A --> B' } as never)
  await act(async () => renderCurrent())

  await act(async () => {
    vi.advanceTimersByTime(100)
  })
  expect(mermaidParseMock).not.toHaveBeenCalled()

  editor.updateBlock(editor.document[0]!.id, { content: 'flowchart LR\n  A --> B --> C' } as never)
  await act(async () => renderCurrent())

  // Still not called at 199ms after the final edit.
  await act(async () => {
    vi.advanceTimersByTime(MERMAID_PARSE_DEBOUNCE_MS - 1)
  })
  expect(mermaidParseMock).not.toHaveBeenCalled()

  // At 200ms after the final edit, parses ONCE with the latest source.
  await act(async () => {
    vi.advanceTimersByTime(1)
    await Promise.resolve()
    await Promise.resolve()
  })
  expect(mermaidParseMock).toHaveBeenCalledTimes(1)
  expect(mermaidParseMock).toHaveBeenCalledWith('flowchart LR\n  A --> B --> C', { suppressErrors: true })

  await act(async () => root.unmount())
})

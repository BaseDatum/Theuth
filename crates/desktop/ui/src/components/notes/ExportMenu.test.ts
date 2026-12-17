// Export ▸ Markdown / PDF / Word / PowerPoint / Bundle (.zip) / Copy Markdown: clipboard helper, menu markup, assets, and export flows.
import { createElement, type ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, expect, test, vi } from 'vitest'
import { copyMarkdown, docAssets, ExportMenu } from './ExportMenu'

const { pass, mocks } = vi.hoisted(() => ({
  pass: ({ children }: { children: ReactNode }) => children,
  mocks: {
    local: false,
    docExport: vi.fn(),
    save: vi.fn(),
    navigate: vi.fn(),
    toastSuccess: vi.fn(),
    toastWarning: vi.fn(),
    toastError: vi.fn(),
    toastMessage: vi.fn(),
    selects: new Map<string, () => void>(),
  },
}))
vi.mock('@/lib/rpc', () => ({ useApi: () => ({ doc_export: mocks.docExport }) }))
vi.mock('@/link/engines', () => ({ useEngines: () => null }))
vi.mock('@/lib/files', () => ({ isLocal: () => mocks.local }))
vi.mock('@tauri-apps/plugin-dialog', () => ({ save: (...args: unknown[]) => mocks.save(...args) }))
vi.mock('@tauri-apps/plugin-opener', () => ({ revealItemInDir: vi.fn() }))
vi.mock('@/lib/notify', () => ({
  notify: {
    success: (...args: unknown[]) => mocks.toastSuccess(...args),
    warning: (...args: unknown[]) => mocks.toastWarning(...args),
    error: (...args: unknown[]) => mocks.toastError(...args),
    message: (...args: unknown[]) => mocks.toastMessage(...args),
  },
}))
vi.mock('@tanstack/react-router', () => ({ useNavigate: () => mocks.navigate }))
vi.mock('@/components/ui/tooltip', () => ({ Tooltip: pass, TooltipTrigger: pass, TooltipContent: () => null }))
vi.mock('@/lib/diagram-theme', () => {
  const t = { background: '#fff', foreground: '#000', primary: '#000', muted: '#eee', mutedForeground: '#666', border: '#ccc', card: '#fff', accent: '#06c', success: '#080', danger: '#c00', font: 'sans-serif', series: [] }
  return { diagramTokens: () => t, lightTokens: () => t }
})
vi.mock('@/components/ui/dropdown-menu', () => ({
  DropdownMenu: pass,
  DropdownMenuTrigger: () => null,
  DropdownMenuContent: ({ children }: { children: ReactNode }) => createElement('div', { role: 'menu' }, children),
  DropdownMenuItem: ({ children, onSelect }: { children: ReactNode; onSelect?: () => void }) => {
    if (typeof children === 'string' && onSelect) mocks.selects.set(children, onSelect)
    return createElement('div', { role: 'menuitem' }, children)
  },
  DropdownMenuSeparator: () => createElement('hr'),
}))

class Item {
  constructor(readonly items: { 'text/plain': Promise<Blob> }) {}
}
/** A clipboard whose `write` resolves every promised item (or fails with `writeError`); records what landed. */
function stub({ write = true, item = true, writeError }: { write?: boolean; item?: boolean; writeError?: Error } = {}) {
  const landed: [string, string][] = []
  const clipboard = {
    writeText: async (t: string) => void landed.push(['writeText', t]),
    write: write
      ? async ([i]: [Item]) => {
          const blob = await i.items['text/plain']
          if (writeError) throw writeError
          landed.push(['write', await blob.text()])
        }
      : undefined,
  }
  vi.stubGlobal('navigator', { clipboard })
  if (item) vi.stubGlobal('ClipboardItem', Item)
  else vi.stubGlobal('ClipboardItem', undefined)
  return landed
}
afterEach(() => {
  vi.unstubAllGlobals()
  mocks.local = false
  mocks.docExport.mockReset()
  mocks.save.mockReset()
  mocks.navigate.mockReset()
  mocks.toastSuccess.mockReset()
  mocks.toastWarning.mockReset()
  mocks.toastError.mockReset()
  mocks.toastMessage.mockReset()
  mocks.selects.clear()
})

test('with ClipboardItem: one clipboard.write of the promised text/plain blob, no writeText', async () => {
  const landed = stub()
  await copyMarkdown(async () => '# Note\n')
  expect(landed).toEqual([['write', '# Note\n']])
})

test('the write starts before the markdown arrives (WebKit: inside the gesture)', () => {
  stub()
  const write = vi.spyOn(navigator.clipboard, 'write' as never)
  void copyMarkdown(() => new Promise<string>(() => {}))
  expect(write).toHaveBeenCalledOnce()
})

test('no ClipboardItem or no clipboard.write: writeText after the fetch', async () => {
  const noItem = stub({ item: false })
  await copyMarkdown(async () => 'a')
  expect(noItem).toEqual([['writeText', 'a']])
  const noWrite = stub({ write: false })
  await copyMarkdown(async () => 'b')
  expect(noWrite).toEqual([['writeText', 'b']])
})

test('write fails other than NotAllowed: writeText; NotAllowed rejects as is', async () => {
  const landed = stub({ writeError: new DOMException('type unsupported', 'DataError') })
  await copyMarkdown(async () => 'c')
  expect(landed).toEqual([['writeText', 'c']])
  const denied = stub({ writeError: new DOMException('no gesture', 'NotAllowedError') })
  await expect(copyMarkdown(async () => 'd')).rejects.toThrow('no gesture')
  expect(denied).toEqual([])
})

test('doc_markdown fails: rejects with its error on both paths, nothing copied', async () => {
  const landed = stub()
  await expect(copyMarkdown(() => Promise.reject(new Error('document not found')))).rejects.toThrow('document not found')
  stub({ item: false })
  await expect(copyMarkdown(() => Promise.reject(new Error('document not found')))).rejects.toThrow('document not found')
  expect(landed).toEqual([])
})

test('the menu: Markdown…, PDF…, Word (.docx)…, PowerPoint (.pptx)…, Bundle (.zip)…, a separator, Copy Markdown', () => {
  const html = renderToStaticMarkup(createElement(ExportMenu, { id: 'd1', title: 'Note' }))
  expect(html).toBe(
    '<div role="menu"><div role="menuitem">Markdown…</div><div role="menuitem">PDF…</div><div role="menuitem">Word (.docx)…</div><div role="menuitem">PowerPoint (.pptx)…</div><div role="menuitem">Bundle (.zip)…</div><hr/><div role="menuitem">Copy Markdown</div></div>',
  )
})

function stubDocRoot() {
  const svg = { outerHTML: '<svg viewBox="0 0 4 2"><path d="M0 0h4"/></svg>', getAttribute: (n: string) => (n === 'viewBox' ? '0 0 4 2' : null), closest: () => null, querySelector: () => null, querySelectorAll: () => [] }
  const block = (id: string) => ({
    outerHTML: '',
    getAttribute: (n: string) => (n === 'data-block' ? id : null),
    closest: () => null,
    querySelector: () => null,
    querySelectorAll: (s: string) => (s === 'svg' ? [svg] : []),
  })
  const column = { ...block(''), querySelectorAll: () => [block('g1')] }
  return { querySelector: (s: string) => (s === '[data-doc="d1"]' ? column : null), querySelectorAll: () => [block('g1'), block('other')] }
}

test('docAssets: PDF, Word, PowerPoint and Bundle take the diagrams of document `id` only, as standalone light svgs; Markdown takes none', () => {
  const root = stubDocRoot()
  for (const format of ['pdf', 'docx', 'pptx', 'bundle'] as const) {
    const assets = docAssets(format, 'd1', root)
    expect(assets.map((a) => a.id)).toEqual(['g1'])
    expect(assets[0]!.svg).toMatch(/^<svg xmlns="http:\/\/www.w3.org\/2000\/svg" viewBox="0 0 4 2" width="4" height="2"><rect /)
  }
  expect(docAssets('markdown', 'd1', root)).toEqual([])
})

test('Bundle (.zip)… local export prompts with .zip / Zip filter and calls doc_export with format "bundle" and mounted assets', async () => {
  mocks.local = true
  vi.stubGlobal('document', stubDocRoot())
  mocks.save.mockResolvedValue('/tmp/My Note.zip')
  mocks.docExport.mockResolvedValue({ path: '/tmp/My Note.zip', warnings: [] })

  renderToStaticMarkup(createElement(ExportMenu, { id: 'd1', title: 'My Note' }))
  mocks.selects.get('Bundle (.zip)…')?.()
  await vi.waitFor(() => expect(mocks.docExport).toHaveBeenCalledOnce())

  expect(mocks.save).toHaveBeenCalledWith({
    defaultPath: 'My Note.zip',
    filters: [{ name: 'Zip', extensions: ['zip'] }],
  })
  const [docId, format, dest, assets] = mocks.docExport.mock.calls[0]!
  expect(docId).toBe('d1')
  expect(format).toBe('bundle')
  expect(dest).toBe('/tmp/My Note.zip')
  expect(assets).toHaveLength(1)
  expect(assets[0].id).toBe('g1')
})

test('Bundle (.zip)… non-local export skips save dialog, sends null dest, and opens the artifact', async () => {
  mocks.local = false
  vi.stubGlobal('document', stubDocRoot())
  mocks.docExport.mockResolvedValue({ call_id: 'call-zip-1', warnings: [] })

  renderToStaticMarkup(createElement(ExportMenu, { id: 'd1', title: '' }))
  mocks.selects.get('Bundle (.zip)…')?.()
  await vi.waitFor(() => expect(mocks.navigate).toHaveBeenCalledOnce())

  expect(mocks.save).not.toHaveBeenCalled()
  expect(mocks.docExport).toHaveBeenCalledWith('d1', 'bundle', null, expect.arrayContaining([expect.objectContaining({ id: 'g1' })]))
  expect(mocks.navigate).toHaveBeenCalledWith({ to: '/artifacts/$callId', params: { callId: 'call-zip-1' } })
})

test.each([
  ['Word (.docx)…', 'docx', 'Word'],
  ['PowerPoint (.pptx)…', 'pptx', 'PowerPoint'],
] as const)('%s local export prompts with .%s and sends the mounted diagrams like PDF', async (label, ext, name) => {
  mocks.local = true
  vi.stubGlobal('document', stubDocRoot())
  mocks.save.mockResolvedValue(`/tmp/My Note.${ext}`)
  mocks.docExport.mockResolvedValue({ path: `/tmp/My Note.${ext}`, warnings: [] })

  renderToStaticMarkup(createElement(ExportMenu, { id: 'd1', title: 'My Note' }))
  mocks.selects.get(label)?.()
  await vi.waitFor(() => expect(mocks.docExport).toHaveBeenCalledOnce())

  expect(mocks.save).toHaveBeenCalledWith({ defaultPath: `My Note.${ext}`, filters: [{ name, extensions: [ext] }] })
  expect(mocks.docExport).toHaveBeenCalledWith('d1', ext, `/tmp/My Note.${ext}`, [expect.objectContaining({ id: 'g1' })])
  expect(mocks.toastSuccess).toHaveBeenCalledWith(`Saved My Note.${ext}`, expect.anything())
})

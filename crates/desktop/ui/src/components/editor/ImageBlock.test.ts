import '@/components/settings/test-dom'
import { act } from 'react'
import { afterEach, describe, expect, test, vi } from 'vitest'

const pinMock = vi.hoisted(() => vi.fn())
const unpinMock = vi.hoisted(() => vi.fn())
const triggerDownloadMock = vi.hoisted(() => vi.fn())
const saveBlobMock = vi.hoisted(() => vi.fn())
const fileSizeMock = vi.hoisted(() => vi.fn<() => number | undefined>(() => undefined))
const notifyMock = vi.hoisted(() => ({ message: vi.fn(), error: vi.fn(), success: vi.fn() }))

vi.mock('@/lib/files', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/lib/files')>()
  return {
    ...actual,
    pin: pinMock,
    unpin: unpinMock,
    triggerDownload: triggerDownloadMock,
    saveBlob: saveBlobMock,
    fileSize: fileSizeMock,
  }
})

vi.mock('@/lib/notify', () => ({ notify: notifyMock }))

import { fileBlock, fileKindOf } from './FileBlock'
import { imageBlock } from './ImageBlock'

function makeImageBlock(overrides: Partial<{ url: string; name: string; caption: string; showPreview: boolean; previewWidth: number }> = {}) {
  return {
    id: 'img-1',
    type: 'image' as const,
    props: {
      textAlignment: 'left' as const,
      backgroundColor: 'default',
      name: overrides.name ?? 'architecture.png',
      url: overrides.url ?? 'https://example.com/architecture.png',
      caption: overrides.caption ?? 'System overview',
      showPreview: overrides.showPreview ?? true,
      previewWidth: overrides.previewWidth ?? 480,
    },
    content: undefined,
    children: [],
  }
}

function makeEditor(resolveFileUrl?: (url: string) => Promise<string>) {
  return {
    resolveFileUrl,
    isEditable: true,
    onUploadStart: () => () => {},
    getExtension: () => undefined,
    dictionary: { file_blocks: { add_button_text: { image: 'Add image', file: 'Add file' } } },
  } as unknown as Parameters<typeof imageBlock.implementation.render>[1]
}

function renderImage(block = makeImageBlock(), editor = makeEditor()) {
  const view = imageBlock.implementation.render.call(
    { blockContentDOMAttributes: {}, renderType: 'dom', propSchema: imageBlock.config.propSchema } as never,
    block,
    editor,
  )
  document.body.appendChild(view.dom)
  return view
}

afterEach(async () => {
  await act(async () => {
    for (const host of Array.from(document.querySelectorAll('[data-image-lightbox-host]'))) {
      host.remove()
    }
    document.body.innerHTML = ''
  })
  vi.unstubAllGlobals()
  vi.clearAllMocks()
})

describe('ImageBlock & ImageLightbox', () => {
  test('clicking the image opens the lightbox portaled to document.body with caption, and Esc closes it', async () => {
    const view = renderImage(makeImageBlock({ name: 'diagram.png', caption: 'Core pipeline' }))
    const img = view.dom.querySelector<HTMLImageElement>('img.bn-visual-media')!
    expect(img).toBeTruthy()
    expect(img.classList.contains('bn-image-clickable')).toBe(true)

    await act(async () => {
      img.click()
    })

    const dialog = document.body.querySelector<HTMLElement>('[role="dialog"][aria-modal="true"][data-image-lightbox]')
    expect(dialog).toBeTruthy()
    expect(dialog!.querySelector<HTMLImageElement>('img')?.getAttribute('src')).toBe('https://example.com/architecture.png')
    expect(dialog!.querySelector('[data-lightbox-caption]')?.textContent).toBe('Core pipeline')

    // Esc closes the lightbox cleanly.
    await act(async () => {
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    })
    expect(document.body.querySelector('[data-image-lightbox]')).toBeNull()

    view.destroy?.()
  })

  test('clicking the hover-revealed expand button opens the lightbox and clicking the backdrop closes it', async () => {
    const view = renderImage(makeImageBlock({ caption: '' }))
    const expandBtn = view.dom.querySelector<HTMLButtonElement>('button.bn-image-expand-btn')!
    expect(expandBtn).toBeTruthy()
    expect(expandBtn.getAttribute('aria-label')).toBe('Expand image')

    await act(async () => {
      expandBtn.click()
    })

    const dialog = document.body.querySelector<HTMLElement>('[data-image-lightbox]')!
    expect(dialog).toBeTruthy()
    // No caption element when caption is empty.
    expect(dialog.querySelector('[data-lightbox-caption]')).toBeNull()

    // Click on the dimmed backdrop closes the lightbox.
    await act(async () => {
      dialog.click()
    })
    expect(document.body.querySelector('[data-image-lightbox]')).toBeNull()

    view.destroy?.()
  })

  test('zoom controls (+/- buttons and keyboard shortcuts) update zoom level and reset returns to 100%', async () => {
    const view = renderImage()
    const expandBtn = view.dom.querySelector<HTMLButtonElement>('button.bn-image-expand-btn')!

    await act(async () => {
      expandBtn.click()
    })

    const dialog = document.body.querySelector<HTMLElement>('[data-image-lightbox]')!
    const zoomInBtn = dialog.querySelector<HTMLButtonElement>('button[aria-label="Zoom in"]')!
    const zoomOutBtn = dialog.querySelector<HTMLButtonElement>('button[aria-label="Zoom out"]')!
    const resetBtn = dialog.querySelector<HTMLButtonElement>('button[aria-label="Reset zoom"]')!

    expect(resetBtn.textContent).toBe('100%')

    await act(async () => {
      zoomInBtn.click()
    })
    expect(resetBtn.textContent).toBe('125%')

    await act(async () => {
      document.dispatchEvent(new KeyboardEvent('keydown', { key: '+', bubbles: true }))
    })
    expect(resetBtn.textContent).toBe('150%')

    await act(async () => {
      zoomOutBtn.click()
    })
    expect(resetBtn.textContent).toBe('125%')

    await act(async () => {
      document.dispatchEvent(new KeyboardEvent('keydown', { key: '0', bubbles: true }))
    })
    expect(resetBtn.textContent).toBe('100%')

    await act(async () => {
      view.destroy?.()
    })
    expect(document.body.querySelector('[data-image-lightbox]')).toBeNull()
  })

  test('Copy image starts navigator.clipboard.write synchronously inside click with a ClipboardItem PNG', async () => {
    const write = vi.fn().mockResolvedValue(undefined)
    const itemsCreated: Array<Record<string, unknown>> = []
    class FakeClipboardItem {
      data: Record<string, unknown>
      constructor(data: Record<string, unknown>) {
        this.data = data
        itemsCreated.push(data)
      }
    }
    vi.stubGlobal('ClipboardItem', FakeClipboardItem)
    vi.stubGlobal('navigator', { ...navigator, clipboard: { write } })
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue({
        ok: true,
        blob: async () => new Blob([new Uint8Array([137, 80, 78, 71])], { type: 'image/png' }),
      }),
    )

    const view = renderImage(makeImageBlock({ url: 'blob:http://localhost/test-png', name: 'shot.png' }))
    await act(async () => {
      view.dom.querySelector<HTMLButtonElement>('button.bn-image-expand-btn')!.click()
    })

    const copyBtn = document.body.querySelector<HTMLButtonElement>('button[aria-label="Copy image"]')!
    // Click synchronously and assert clipboard.write was called before awaiting microtasks.
    act(() => {
      copyBtn.click()
    })
    expect(write).toHaveBeenCalledTimes(1)
    expect(itemsCreated).toHaveLength(1)
    expect(itemsCreated[0]).toHaveProperty('image/png')

    await act(async () => {
      await Promise.resolve()
      view.destroy?.()
    })
  })

  test('Download button downloads blob images via triggerDownload with the filename', async () => {
    const view = renderImage(makeImageBlock({ url: 'blob:http://localhost/photo', name: 'sunset.png' }))
    await act(async () => {
      view.dom.querySelector<HTMLButtonElement>('button.bn-image-expand-btn')!.click()
    })

    const downloadBtn = document.body.querySelector<HTMLButtonElement>('button[aria-label="Download image"]')!
    await act(async () => {
      downloadBtn.click()
      await Promise.resolve()
    })

    expect(triggerDownloadMock).toHaveBeenCalledWith('blob:http://localhost/photo', 'sunset.png')

    await act(async () => {
      view.destroy?.()
    })
  })

  test('focus trap wraps Tab within the lightbox and restores focus on close', async () => {
    const view = renderImage()
    const expandBtn = view.dom.querySelector<HTMLButtonElement>('button.bn-image-expand-btn')!
    expandBtn.focus()
    expect(document.activeElement).toBe(expandBtn)

    await act(async () => {
      expandBtn.click()
    })

    const dialog = document.body.querySelector<HTMLElement>('[data-image-lightbox]')!
    const closeBtn = dialog.querySelector<HTMLButtonElement>('button[aria-label="Close"]')!
    const zoomOutBtn = dialog.querySelector<HTMLButtonElement>('button[aria-label="Zoom out"]')!
    expect(document.activeElement).toBe(closeBtn)

    // Tab from the last focusable button wraps to the first focusable button.
    await act(async () => {
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }))
    })
    expect(document.activeElement).toBe(zoomOutBtn)

    // Shift+Tab from the first wraps back to the last (Close).
    await act(async () => {
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', shiftKey: true, bubbles: true, cancelable: true }))
    })
    expect(document.activeElement).toBe(closeBtn)

    // Closing restores focus to the trigger.
    await act(async () => {
      closeBtn.click()
    })
    expect(document.body.querySelector('[data-image-lightbox]')).toBeNull()
    expect(document.activeElement).toBe(expandBtn)

    view.destroy?.()
  })

  test('empty image placeholder has no expand button and unpins attachment on destroy', async () => {
    const emptyView = renderImage(makeImageBlock({ url: '' }))
    expect(emptyView.dom.querySelector('button.bn-image-expand-btn')).toBeNull()
    emptyView.destroy?.()

    const resolveFileUrl = vi.fn(async () => 'blob:http://localhost/pinned-img')
    const pinnedView = renderImage(makeImageBlock({ url: 'attachments/abc123.png' }), makeEditor(resolveFileUrl))
    expect(pinMock).toHaveBeenCalledWith('attachments/abc123.png')
    await act(async () => {
      pinnedView.dom.querySelector<HTMLButtonElement>('button.bn-image-expand-btn')!.click()
    })
    expect(document.body.querySelector('[data-image-lightbox]')).toBeTruthy()
    await act(async () => {
      pinnedView.destroy?.()
    })
    expect(unpinMock).toHaveBeenCalledWith('attachments/abc123.png')
    expect(document.body.querySelector('[data-image-lightbox]')).toBeNull()
  })
})

describe('FileBlock card polish', () => {
  test('fileKindOf categorises extensions for type-specific icons', () => {
    expect(fileKindOf('report.pdf')).toBe('pdf')
    expect(fileKindOf('budget.xlsx')).toBe('spreadsheet')
    expect(fileKindOf('main.rs')).toBe('code')
    expect(fileKindOf('bundle.zip')).toBe('archive')
    expect(fileKindOf('notes.md')).toBe('document')
    expect(fileKindOf('clip.mp4')).toBe('video')
    expect(fileKindOf('memo.m4a')).toBe('audio')
    expect(fileKindOf('photo.webp')).toBe('image')
    expect(fileKindOf('README')).toBe('generic')
  })

  test('fileBlock renders extension badge, size, type icon, and activates on Enter key', async () => {
    fileSizeMock.mockReturnValue(24_500)
    const resolveFileUrl = vi.fn(async () => 'blob:http://localhost/deck-zip')
    const view = fileBlock.implementation.render.call(
      { blockContentDOMAttributes: {}, renderType: 'dom', propSchema: fileBlock.config.propSchema } as never,
      {
        id: 'f-1',
        type: 'file' as const,
        props: { backgroundColor: 'default', name: 'archive.zip', url: 'attachments/f1.zip', caption: '' },
        content: undefined,
        children: [],
      },
      makeEditor(resolveFileUrl) as never,
    )
    const row = view.dom.querySelector<HTMLElement>('.bn-file-name-with-icon')!
    expect(row.getAttribute('role')).toBe('button')
    expect(row.tabIndex).toBe(0)
    expect(row.querySelector('.bn-file-icon')?.getAttribute('data-file-kind')).toBe('archive')
    expect(row.querySelector('.bn-file-ext')?.textContent).toBe('ZIP')
    expect(row.querySelector('.bn-file-size')?.textContent).toBe('25 kB')
    expect(row.querySelector('.bn-file-action')).toBeTruthy()

    row.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }))
    await vi.waitFor(() => {
      expect(triggerDownloadMock).toHaveBeenCalledWith('blob:http://localhost/deck-zip', 'archive.zip')
    })
    view.destroy?.()
  })
})

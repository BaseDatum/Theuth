import { createBlockSpec, filenameFromURL, imageRender, imageToExternalHTML } from '@blocknote/core'
import { imageConfig, parseImageBlock } from '@theuth/documents/schema'
import { openImageLightbox } from '@/components/editor/ImageLightbox'
import { isAttachmentPath } from '@/components/editor/noteImages'
import { pin, unpin } from '@/lib/files'

const rawImageRender = imageRender()

/** Lucide `Maximize2` SVG (matches the rest of the UI's lucide-react icon stroke weight). */
const EXPAND_ICON_SVG =
  '<svg xmlns="http://www.w3.org/2000/svg" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><polyline points="15 3 21 3 21 9"/><polyline points="9 21 3 21 3 15"/><line x1="21" x2="14" y1="3" y2="10"/><line x1="3" x2="10" y1="21" y2="14"/></svg>'

/**
 * The UI's `image` block spec: identical ProseMirror config and parser to `@theuth/documents/schema`,
 * wrapping BlockNote's default resizable image renderer to:
 * - pin `attachments/...` blob URLs in the 50-entry LRU (`lib/files.ts`) while the block is mounted and unpin them on destroy, and
 * - open a self-contained full-window `ImageLightbox` when the image or its hover-revealed expand button is clicked.
 */
export const imageBlock = createBlockSpec(imageConfig, {
  meta: {
    fileBlockAccept: ['image/*'],
  },
  parse: parseImageBlock,
  render: (block, editor) => {
    const url = block.props.url
    const shouldPin = isAttachmentPath(url) && editor.resolveFileUrl !== undefined
    const res = rawImageRender(block, editor)
    if (shouldPin) pin(url)

    let closeLightbox: (() => void) | null = null
    let cleanupLightbox: (() => void) | null = null

    const wrapper = url ? res.dom.querySelector<HTMLElement>('.bn-visual-media-wrapper') : null
    const img = wrapper?.querySelector<HTMLImageElement>('img.bn-visual-media') ?? null

    if (wrapper && img && url) {
      img.classList.add('bn-image-clickable')

      const open = () => {
        const currentSrc = img.getAttribute('src') || img.currentSrc || (isAttachmentPath(url) ? '' : url)
        closeLightbox = openImageLightbox({
          src: currentSrc,
          resolveSrc: editor.resolveFileUrl ? () => editor.resolveFileUrl!(url) : undefined,
          name: block.props.name || filenameFromURL(url),
          caption: block.props.caption,
        })
      }

      // Track pointer start so dragging a resize handle or selecting never accidentally pops the lightbox.
      let downAt: { x: number; y: number } | null = null
      const onImgPointerDown = (e: PointerEvent) => {
        downAt = { x: e.clientX, y: e.clientY }
      }
      const onImgClick = (e: MouseEvent) => {
        if (downAt && Math.hypot(e.clientX - downAt.x, e.clientY - downAt.y) > 5) {
          downAt = null
          return
        }
        downAt = null
        e.stopPropagation()
        open()
      }
      img.addEventListener('pointerdown', onImgPointerDown)
      img.addEventListener('click', onImgClick)

      const expandBtn = document.createElement('button')
      expandBtn.type = 'button'
      expandBtn.className = 'bn-image-expand-btn'
      expandBtn.setAttribute('aria-label', 'Expand image')
      expandBtn.title = 'Expand image'
      expandBtn.contentEditable = 'false'
      expandBtn.innerHTML = EXPAND_ICON_SVG

      const stop = (e: Event) => {
        e.stopPropagation()
      }
      const onExpandClick = (e: MouseEvent) => {
        e.preventDefault()
        e.stopPropagation()
        open()
      }
      expandBtn.addEventListener('pointerdown', stop)
      expandBtn.addEventListener('mousedown', stop)
      expandBtn.addEventListener('click', onExpandClick)
      wrapper.appendChild(expandBtn)

      cleanupLightbox = () => {
        img.removeEventListener('pointerdown', onImgPointerDown)
        img.removeEventListener('click', onImgClick)
        expandBtn.removeEventListener('pointerdown', stop)
        expandBtn.removeEventListener('mousedown', stop)
        expandBtn.removeEventListener('click', onExpandClick)
        expandBtn.remove()
        closeLightbox?.()
        closeLightbox = null
      }
    }

    if (!shouldPin && !cleanupLightbox) return res
    const prevDestroy = res.destroy
    return {
      ...res,
      destroy: () => {
        cleanupLightbox?.()
        if (shouldPin) unpin(url)
        prevDestroy?.()
      },
    }
  },
  toExternalHTML: imageToExternalHTML(),
  runsBefore: ['file'],
})()

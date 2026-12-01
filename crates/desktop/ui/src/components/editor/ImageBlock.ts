import { createBlockSpec, imageRender, imageToExternalHTML } from '@blocknote/core'
import { imageConfig, parseImageBlock } from '@theuth/documents/schema'
import { isAttachmentPath } from '@/components/editor/noteImages'
import { pin, unpin } from '@/lib/files'

const rawImageRender = imageRender()

/**
 * The UI's `image` block spec: identical ProseMirror config and parser to `@theuth/documents/schema`,
 * wrapping BlockNote's default resizable image renderer to pin `attachments/...` blob URLs in the
 * 50-entry LRU (`lib/files.ts`) while the block is mounted and unpin them on destroy.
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
    if (!shouldPin) return res
    pin(url)
    const prevDestroy = res.destroy
    return {
      ...res,
      destroy: () => {
        unpin(url)
        prevDestroy?.()
      },
    }
  },
  toExternalHTML: imageToExternalHTML(),
  runsBefore: ['file'],
})()

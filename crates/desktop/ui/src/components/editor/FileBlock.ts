import { createBlockSpec, defaultBlockSpecs, filenameFromURL } from '@blocknote/core'
import { fileConfig, fileToExternalHTML, parseFileBlock } from '@theuth/documents/schema'
import { isAttachmentPath } from '@/components/editor/noteImages'
import { fileSize, fmtBytes, pin, triggerDownload, unpin } from '@/lib/files'
import { openExternal } from '@/lib/platform'

const rawFileRender = defaultBlockSpecs.file.implementation.render

/**
 * The UI's `file` block spec: identical ProseMirror config and parser to `@theuth/documents/schema`,
 * wrapping BlockNote's default file block renderer to:
 * - pin `attachments/...` blob URLs in the 50-entry LRU (`lib/files.ts`) while mounted and unpin on destroy,
 * - display the file's size when known (from upload seeding or `get_attachment`), and
 * - open/download the file under its original `name` when clicked.
 */
export const fileBlock = createBlockSpec(fileConfig, {
  meta: {
    fileBlockAccept: ['*/*'],
  },
  parse: parseFileBlock,
  render(block, editor) {
    const url = block.props.url
    const res = rawFileRender.call(this, block, editor)
    if (!url) return res

    const displayName = block.props.name || filenameFromURL(url) || url
    const row = res.dom.querySelector<HTMLElement>('.bn-file-name-with-icon')
    const nameEl = row?.querySelector<HTMLElement>('.bn-file-name')
    if (nameEl && !nameEl.textContent) nameEl.textContent = displayName

    let sizeEl: HTMLSpanElement | null = null
    const renderSize = () => {
      if (!row) return
      const bytes = fileSize(url)
      if (bytes === undefined) return
      if (!sizeEl) {
        sizeEl = document.createElement('span')
        sizeEl.className = 'bn-file-size'
        sizeEl.style.opacity = '0.65'
        sizeEl.style.fontSize = '0.85em'
        sizeEl.style.marginLeft = '0.4em'
        sizeEl.style.alignSelf = 'center'
        row.appendChild(sizeEl)
      }
      sizeEl.textContent = fmtBytes(bytes)
    }

    const attachment = isAttachmentPath(url)
    const canResolve = attachment && editor.resolveFileUrl !== undefined
    let mounted = true
    if (canResolve) {
      // Initiate LRU entry synchronously (like ImageBlock) so `pin(url)` holds it while mounted.
      const resolvedP = editor.resolveFileUrl!(url)
      pin(url)
      renderSize()
      void resolvedP.then(() => {
        if (mounted) renderSize()
      })
    }

    const canOpen = canResolve || /^https?:/i.test(url) || url.startsWith('blob:')
    const onClick = (e: MouseEvent) => {
      if (!canOpen) return
      e.preventDefault()
      if (attachment) {
        if (!editor.resolveFileUrl) return
        void editor.resolveFileUrl(url).then((resolved) => {
          if (resolved) triggerDownload(resolved, displayName)
        })
      } else if (/^https?:/i.test(url)) {
        openExternal(url)
      } else if (url.startsWith('blob:')) {
        triggerDownload(url, displayName)
      }
    }

    if (row && canOpen) {
      row.style.cursor = 'pointer'
      row.title = displayName
      row.addEventListener('click', onClick)
    }

    const prevDestroy = res.destroy
    return {
      ...res,
      destroy: () => {
        mounted = false
        if (row && canOpen) row.removeEventListener('click', onClick)
        if (canResolve) unpin(url)
        prevDestroy?.()
      },
    }
  },
  toExternalHTML: fileToExternalHTML,
  runsBefore: ['paragraph'],
})()

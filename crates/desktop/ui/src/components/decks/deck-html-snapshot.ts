/**
 * Pure, self-contained in-frame DOM snapshot helper for Deck `html` sections.
 *
 * Designed to be BOTH:
 * 1. Invoked directly in unit tests against a DOM / jsdom document, AND
 * 2. Stringified via `captureFrameSnapshotInDom.toString()` into the host-injected
 *    `deck-html-bridge.ts` `<script>` inside `<iframe sandbox="allow-scripts">`.
 *
 * IMPORTANT: `captureFrameSnapshotInDom` MUST remain 100% self-contained with zero
 * references to module-level variables, imports, or sibling helpers so its `.toString()`
 * representation executes cleanly inside an isolated opaque-origin iframe.
 */

export const MAX_SNAPSHOT_PNG_BASE64 = 8 * 1024 * 1024
export const TARGET_SNAPSHOT_PNG_BASE64 = 5_400_000
export const MAX_SNAPSHOT_SVG_CHARS = 8 * 1024 * 1024
export const DEFAULT_SNAPSHOT_SCALE = 1.5
export const DEFAULT_SNAPSHOT_MAX_SIDE = 8000

export type FrameSnapshotOptions = {
  width?: number
  scale?: number
  background?: string
  maxBase64Bytes?: number
  maxSide?: number
  fontsTimeoutMs?: number
  rafFallbackMs?: number
  imgTimeoutMs?: number
}

export type FrameSnapshotOutcome = {
  png_base64?: string
  svg?: string
  width: number
  height: number
  error?: string
  errors?: string[]
}

/**
 * Capture the current document inside a sandboxed Deck HTML iframe:
 * 1. Waits for `document.fonts.ready` (bounded) and two animation frames (bounded).
 * 2. Clones `document.documentElement`, inlines computed styles and pseudo-elements,
 *    replaces `<canvas>` with `<img src="data:image/png;base64,...">` (recording an error
 *    if tainted), and replaces `<video>` with its current frame or `data:` poster.
 * 3. Serializes to SVG `<foreignObject>` at `scrollWidth x scrollHeight` and rasterizes
 *    onto an in-frame `<canvas>` (downscaling to stay within the base64 PNG cap).
 * 4. If canvas rasterization fails or is tainted (e.g. WebKit `<foreignObject>` taint in
 *    an opaque origin), returns the serialized `svg` markup so the host can rasterize it
 *    through the existing `diagram-export` / `fence-snapshot` pipeline.
 */
export function captureFrameSnapshotInDom(
  opts?: FrameSnapshotOptions,
): Promise<FrameSnapshotOutcome> {
  const o = opts || {}
  const maxSide =
    typeof o.maxSide === 'number' && Number.isFinite(o.maxSide) && o.maxSide > 0
      ? Math.min(Math.round(o.maxSide), 8000)
      : 8000
  const maxBase64Bytes =
    typeof o.maxBase64Bytes === 'number' &&
    Number.isFinite(o.maxBase64Bytes) &&
    o.maxBase64Bytes > 0
      ? Math.min(Math.round(o.maxBase64Bytes), 8 * 1024 * 1024)
      : 5400000
  const fontsTimeoutMs =
    typeof o.fontsTimeoutMs === 'number' && Number.isFinite(o.fontsTimeoutMs) && o.fontsTimeoutMs >= 0
      ? o.fontsTimeoutMs
      : 800
  const rafFallbackMs =
    typeof o.rafFallbackMs === 'number' && Number.isFinite(o.rafFallbackMs) && o.rafFallbackMs >= 0
      ? o.rafFallbackMs
      : 120
  const imgTimeoutMs =
    typeof o.imgTimeoutMs === 'number' && Number.isFinite(o.imgTimeoutMs) && o.imgTimeoutMs > 0
      ? o.imgTimeoutMs
      : 2000
  const requestedScale =
    typeof o.scale === 'number' && Number.isFinite(o.scale) && o.scale > 0
      ? Math.min(3, Math.max(0.25, o.scale))
      : 1.5
  const background = typeof o.background === 'string' ? o.background.trim() : ''

  const waitMs = (ms: number): Promise<void> =>
    new Promise((resolve) => {
      setTimeout(resolve, ms)
    })

  const waitFonts = (): Promise<void> => {
    try {
      const fonts = (document as Document & { fonts?: { ready?: Promise<unknown> } }).fonts
      if (!fonts || !fonts.ready || typeof fonts.ready.then !== 'function') {
        return Promise.resolve()
      }
      return Promise.race([
        fonts.ready.then(
          () => undefined,
          () => undefined,
        ),
        waitMs(fontsTimeoutMs),
      ])
    } catch {
      return Promise.resolve()
    }
  }

  const waitTwoFrames = (): Promise<void> => {
    if (typeof window === 'undefined' || typeof window.requestAnimationFrame !== 'function') {
      return waitMs(Math.min(16, rafFallbackMs))
    }
    const rafs = new Promise<void>((resolve) => {
      window.requestAnimationFrame(() => {
        window.requestAnimationFrame(() => resolve())
      })
    })
    return Promise.race([rafs, waitMs(rafFallbackMs)])
  }

  const copyDecls = (cs: CSSStyleDeclaration): string => {
    let css = ''
    for (let i = 0; i < cs.length; i++) {
      const prop = cs[i]
      if (prop && prop.indexOf('--') !== 0) {
        css += prop + ':' + cs.getPropertyValue(prop) + ';'
      }
    }
    return css
  }

  const isTransparent = (bg: string): boolean => {
    const s = (bg || '').trim().toLowerCase()
    return !s || s === 'transparent' || s === 'rgba(0, 0, 0, 0)' || s === 'rgba(0,0,0,0)'
  }

  const buildScaleLadder = (start: number): number[] => {
    const steps = [start, 1.5, 1, 0.75, 0.5, 0.25]
    const out: number[] = []
    for (let i = 0; i < steps.length; i++) {
      const s = steps[i]!
      if (s > start + 0.001) continue
      let dup = false
      for (let j = 0; j < out.length; j++) {
        if (Math.abs(out[j]! - s) < 0.001) {
          dup = true
          break
        }
      }
      if (!dup) out.push(s)
    }
    return out.length > 0 ? out : [1]
  }

  return waitFonts()
    .then(waitTwoFrames)
    .then((): Promise<FrameSnapshotOutcome> => {
      const de = document.documentElement
      if (!de) {
        return Promise.resolve({ error: 'documentElement unavailable', width: 1, height: 1 })
      }
      const body = document.body
      const rawW = Math.max(
        de.scrollWidth || 0,
        body ? body.scrollWidth || 0 : 0,
        de.clientWidth || 0,
        body ? body.clientWidth || 0 : 0,
      )
      const rawH = Math.max(
        de.scrollHeight || 0,
        body ? body.scrollHeight || 0 : 0,
        de.clientHeight || 0,
        body ? body.clientHeight || 0 : 0,
      )
      const fallbackW =
        typeof o.width === 'number' && Number.isFinite(o.width) && o.width > 0 ? o.width : 300
      const width = Math.max(1, Math.min(maxSide, Math.ceil(rawW > 0 ? rawW : fallbackW)))
      const height = Math.max(1, Math.min(maxSide, Math.ceil(rawH > 0 ? rawH : 150)))

      const errors: string[] = []
      let pseudoCss = ''
      let pseudoIdx = 0

      const rootCs = typeof getComputedStyle === 'function' ? getComputedStyle(de) : null
      const bodyCs = body && typeof getComputedStyle === 'function' ? getComputedStyle(body) : null
      const needsRootBg =
        Boolean(background) &&
        isTransparent(rootCs ? rootCs.getPropertyValue('background-color') : '') &&
        isTransparent(bodyCs ? bodyCs.getPropertyValue('background-color') : '')

      const replaceWithImg = (
        srcEl: Element,
        dataUrl: string,
        fallbackWidth: number,
        fallbackHeight: number,
      ): HTMLImageElement => {
        const img = document.createElement('img')
        img.setAttribute('src', dataUrl)
        const cs = typeof getComputedStyle === 'function' ? getComputedStyle(srcEl) : null
        let style = cs ? copyDecls(cs) : ''
        const rect =
          typeof srcEl.getBoundingClientRect === 'function' ? srcEl.getBoundingClientRect() : null
        const cw = Math.round((rect && rect.width) || (srcEl as HTMLElement).clientWidth || fallbackWidth || 0)
        const ch = Math.round((rect && rect.height) || (srcEl as HTMLElement).clientHeight || fallbackHeight || 0)
        if (cw > 0 && !/(?:^|;)width:/.test(style)) style += 'width:' + cw + 'px;'
        if (ch > 0 && !/(?:^|;)height:/.test(style)) style += 'height:' + ch + 'px;'
        img.setAttribute('style', style || 'width:' + cw + 'px;height:' + ch + 'px;display:block;')
        if (cw > 0) img.setAttribute('width', String(cw))
        if (ch > 0) img.setAttribute('height', String(ch))
        return img
      }

      const walk = (el: Element, isRoot: boolean, inHead: boolean): Node | null => {
        const tag = (el.localName || el.tagName || '').toLowerCase()
        if (
          tag === 'script' ||
          tag === 'noscript' ||
          tag === 'meta' ||
          tag === 'link' ||
          tag === 'base' ||
          tag === 'title'
        ) {
          return null
        }

        if (tag === 'head') {
          const headClone = el.cloneNode(false) as Element
          for (let i = 0; i < el.childNodes.length; i++) {
            const child = el.childNodes[i]!
            if (child.nodeType === 1) {
              const childTag = ((child as Element).localName || (child as Element).tagName || '').toLowerCase()
              if (childTag === 'style') {
                headClone.appendChild(child.cloneNode(true))
              }
            }
          }
          return headClone.childNodes.length > 0 ? headClone : null
        }

        if (inHead) {
          return tag === 'style' ? el.cloneNode(true) : null
        }

        if (tag === 'canvas') {
          const canvasEl = el as HTMLCanvasElement
          try {
            const dataUrl = canvasEl.toDataURL('image/png')
            if (typeof dataUrl === 'string' && dataUrl.indexOf('data:') === 0) {
              return replaceWithImg(canvasEl, dataUrl, canvasEl.width || 0, canvasEl.height || 0)
            }
          } catch (err) {
            const msg =
              err && typeof (err as Error).message === 'string'
                ? (err as Error).message
                : String(err)
            errors.push('canvas snapshot failed: ' + msg)
          }
        }

        if (tag === 'video') {
          const videoEl = el as HTMLVideoElement
          let dataUrl = ''
          try {
            if (videoEl.readyState >= 2 && videoEl.videoWidth > 0 && videoEl.videoHeight > 0) {
              const vc = document.createElement('canvas')
              vc.width = videoEl.videoWidth
              vc.height = videoEl.videoHeight
              const vctx = vc.getContext('2d')
              if (vctx) {
                vctx.drawImage(videoEl, 0, 0, vc.width, vc.height)
                const candidate = vc.toDataURL('image/png')
                if (typeof candidate === 'string' && candidate.indexOf('data:') === 0) {
                  dataUrl = candidate
                }
              }
            }
          } catch {
            // Fall back to poster if live video frame cannot be read.
          }
          if (!dataUrl) {
            const poster = (videoEl.getAttribute('poster') || videoEl.poster || '').trim()
            if (poster && poster.indexOf('data:') === 0) {
              dataUrl = poster
            }
          }
          if (dataUrl) {
            return replaceWithImg(
              videoEl,
              dataUrl,
              videoEl.videoWidth || 0,
              videoEl.videoHeight || 0,
            )
          }
        }

        const out = el.cloneNode(false) as Element
        const isSvgNode = el.namespaceURI === 'http://www.w3.org/2000/svg'
        const cs = typeof getComputedStyle === 'function' ? getComputedStyle(el) : null
        let style = cs ? copyDecls(cs) : ''
        if (!isSvgNode) style += 'scrollbar-width:none;'

        const inlineStyle = (el as HTMLElement | SVGElement).style
        if (inlineStyle) {
          for (let i = 0; i < inlineStyle.length; i++) {
            const prop = inlineStyle[i]
            if (prop && prop.indexOf('--') === 0) {
              style += prop + ':' + inlineStyle.getPropertyValue(prop) + ';'
            }
          }
        }

        if (isRoot) {
          if (cs) {
            for (let i = 0; i < cs.length; i++) {
              const prop = cs[i]
              if (prop && prop.indexOf('--') === 0) {
                style += prop + ':' + cs.getPropertyValue(prop) + ';'
              }
            }
          }
          if (needsRootBg) {
            style += 'background-color:' + background + ';'
          }
          style += 'margin:0;width:' + width + 'px;height:' + height + 'px;'
        }

        if (style) {
          out.setAttribute('style', style)
        }

        if (!isSvgNode && typeof getComputedStyle === 'function') {
          const pseudos = ['::before', '::after']
          for (let p = 0; p < pseudos.length; p++) {
            const pseudo = pseudos[p]!
            let ps: CSSStyleDeclaration | null = null
            try {
              ps = getComputedStyle(el, pseudo)
            } catch {
              ps = null
            }
            if (!ps || !ps.content || ps.content === 'none' || ps.content === 'normal') continue
            const cls = 'theuth-deck-snap-p' + pseudoIdx++
            const existingCls = out.getAttribute('class') || ''
            out.setAttribute('class', (existingCls ? existingCls + ' ' : '') + cls)
            let pBody = ''
            for (let i = 0; i < ps.length; i++) {
              const prop = ps[i]
              if (prop) pBody += prop + ':' + ps.getPropertyValue(prop) + ';'
            }
            pseudoCss += '.' + cls + pseudo + '{' + pBody + '}'
          }
        }

        if (tag === 'input') {
          const inp = el as HTMLInputElement
          out.setAttribute('value', inp.value || '')
          if (inp.checked) out.setAttribute('checked', '')
          else out.removeAttribute('checked')
        } else if (tag === 'textarea') {
          out.textContent = (el as HTMLTextAreaElement).value || ''
          return out
        } else if (tag === 'option') {
          const opt = el as HTMLOptionElement
          if (opt.selected) out.setAttribute('selected', '')
          else out.removeAttribute('selected')
        } else if (tag === 'img') {
          const imgEl = el as HTMLImageElement
          const src = imgEl.getAttribute('src') || imgEl.src || ''
          if (imgEl.complete && imgEl.naturalWidth > 0 && src && src.indexOf('data:') !== 0) {
            try {
              const c = document.createElement('canvas')
              c.width = imgEl.naturalWidth
              c.height = imgEl.naturalHeight
              const ctx = c.getContext('2d')
              if (ctx) {
                ctx.drawImage(imgEl, 0, 0)
                out.setAttribute('src', c.toDataURL('image/png'))
                out.removeAttribute('srcset')
              }
            } catch {
              // Tainted image stays as-is.
            }
          }
        }

        for (let i = 0; i < el.childNodes.length; i++) {
          const child = el.childNodes[i]!
          if (child.nodeType === 1) {
            const walked = walk(child as Element, false, false)
            if (walked) out.appendChild(walked)
          } else if (child.nodeType === 3) {
            out.appendChild(child.cloneNode(false))
          }
        }
        return out
      }

      const cloned = walk(de, true, false) as Element | null
      if (!cloned) {
        return Promise.resolve({ error: 'failed to clone document', width, height })
      }
      if (!cloned.getAttribute('xmlns')) {
        cloned.setAttribute('xmlns', 'http://www.w3.org/1999/xhtml')
      }

      const withErrors = (outcome: FrameSnapshotOutcome): FrameSnapshotOutcome => {
        if (errors.length > 0) outcome.errors = errors
        return outcome
      }

      if (typeof XMLSerializer === 'undefined') {
        return Promise.resolve(
          withErrors({
            error: 'XMLSerializer unavailable',
            width,
            height,
          }),
        )
      }

      let xhtml = ''
      try {
        xhtml = new XMLSerializer().serializeToString(cloned)
      } catch (err) {
        const msg =
          err && typeof (err as Error).message === 'string' ? (err as Error).message : String(err)
        return Promise.resolve(
          withErrors({
            error: 'XMLSerializer failed: ' + msg,
            width,
            height,
          }),
        )
      }

      const styleBlock = pseudoCss
        ? '<style><![CDATA[' + pseudoCss.replace(/]]>/g, ']]&gt;') + ']]></style>'
        : ''
      const svg =
        '<svg xmlns="http://www.w3.org/2000/svg" width="' +
        width +
        '" height="' +
        height +
        '" viewBox="0 0 ' +
        width +
        ' ' +
        height +
        '">' +
        styleBlock +
        '<foreignObject x="0" y="0" width="' +
        width +
        '" height="' +
        height +
        '">' +
        xhtml +
        '</foreignObject></svg>'

      const svgFallback = (): FrameSnapshotOutcome =>
        withErrors({
          svg,
          width,
          height,
        })

      if (typeof Image === 'undefined') {
        return Promise.resolve(svgFallback())
      }

      return new Promise<FrameSnapshotOutcome>((resolve) => {
        let settled = false
        const finish = (outcome: FrameSnapshotOutcome) => {
          if (settled) return
          settled = true
          clearTimeout(timer)
          resolve(outcome)
        }

        const timer = setTimeout(() => {
          finish(svgFallback())
        }, imgTimeoutMs)

        const img = new Image()
        img.onload = () => {
          const ladder = buildScaleLadder(requestedScale)
          let sawOversize = false
          for (let i = 0; i < ladder.length; i++) {
            let s = ladder[i]!
            let cw = Math.max(1, Math.round(width * s))
            let ch = Math.max(1, Math.round(height * s))
            if (cw > maxSide || ch > maxSide) {
              if (i < ladder.length - 1) continue
              s = Math.min(maxSide / width, maxSide / height)
              cw = Math.max(1, Math.round(width * s))
              ch = Math.max(1, Math.round(height * s))
            }
            const canvas = document.createElement('canvas')
            canvas.width = cw
            canvas.height = ch
            const ctx = canvas.getContext('2d')
            if (!ctx) {
              finish(svgFallback())
              return
            }
            try {
              if (background) {
                ctx.fillStyle = background
                ctx.fillRect(0, 0, cw, ch)
              }
              ctx.drawImage(img, 0, 0, cw, ch)
            } catch {
              finish(svgFallback())
              return
            }

            let dataUrl = ''
            try {
              dataUrl = canvas.toDataURL('image/png')
            } catch {
              // Drawing SVG <foreignObject> onto canvas tainted it (e.g. WebKit opaque origin):
              // return serialized SVG so host can rasterize via its existing pipeline.
              finish(svgFallback())
              return
            }

            const prefix = 'data:image/png;base64,'
            if (typeof dataUrl !== 'string' || dataUrl.indexOf(prefix) !== 0) {
              finish(svgFallback())
              return
            }
            const b64 = dataUrl.slice(prefix.length)
            if (!b64) {
              finish(svgFallback())
              return
            }
            if (b64.length <= maxBase64Bytes) {
              finish(
                withErrors({
                  png_base64: b64,
                  width,
                  height,
                }),
              )
              return
            }
            sawOversize = true
          }

          if (sawOversize) {
            finish(
              withErrors({
                error: 'snapshot PNG exceeds size limit',
                width,
                height,
              }),
            )
            return
          }
          finish(svgFallback())
        }
        img.onerror = () => {
          finish(svgFallback())
        }
        img.src = 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(svg)
      })
    })
}

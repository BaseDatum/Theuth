// Design 250 §4/§7: a compiled page's SVG with nothing active left in it. Pages render through `<img>` (no scripts, no
// fetches, no id clashes between pages), so this is the second fence: no scripts, `foreignObject`, event handlers, or
// hrefs other than in-document `#id`s and embedded raster `data:` images.
const DROP = 'script, foreignObject, iframe, object, embed, audio, video'
const SAFE_HREF = /^(#|data:image\/(png|jpe?g|gif|webp);)/i

export function sanitizeSvg(svg: string): string {
  const doc = new DOMParser().parseFromString(svg, 'image/svg+xml')
  const root = doc.documentElement
  if (root.nodeName !== 'svg' || doc.getElementsByTagName('parsererror').length > 0) return ''
  for (const el of Array.from(root.querySelectorAll(DROP))) el.remove()
  for (const el of [root, ...Array.from(root.querySelectorAll('*'))]) {
    for (const attr of Array.from(el.attributes)) {
      const name = attr.name.toLowerCase()
      if (name.startsWith('on')) el.removeAttribute(attr.name)
      else if ((name === 'href' || name === 'xlink:href') && !SAFE_HREF.test(attr.value.trim())) el.removeAttribute(attr.name)
    }
  }
  for (const style of Array.from(root.querySelectorAll('style'))) {
    style.textContent = (style.textContent ?? '').replace(/@import[^;]*;?/gi, '').replace(/url\(\s*['"]?(?!#|data:)[^)]*\)/gi, 'none')
  }
  return new XMLSerializer().serializeToString(root)
}

/** The sanitised page as an `<img src>`; `''` when it is not an SVG. */
export function svgDataUrl(svg: string): string {
  const clean = sanitizeSvg(svg)
  return clean ? `data:image/svg+xml;charset=utf-8,${encodeURIComponent(clean)}` : ''
}

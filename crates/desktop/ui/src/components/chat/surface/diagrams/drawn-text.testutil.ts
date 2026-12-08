/** The `<tspan x y>text</tspan>` lines drawn inside the unit `<g data-unit="unit">` of a rendered diagram. */
export function drawnLines(html: string, unit: string): { x: number; y: number; text: string }[] {
  const start = html.indexOf(`data-unit="${unit}"`)
  if (start < 0) return []
  const next = html.indexOf('data-unit="', start + 1)
  const slice = html.slice(start, next < 0 ? undefined : next)
  return [...slice.matchAll(/<tspan x="([\d.]+)" y="([\d.]+)">([^<]*)<\/tspan>/g)].map((m) => ({ x: Number(m[1]), y: Number(m[2]), text: m[3]! }))
}

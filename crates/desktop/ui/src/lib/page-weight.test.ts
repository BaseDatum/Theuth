import { expect, test } from 'vitest'
import { HEAVY_BYTES, describeWeight, isHeavy, mountPolicy, pageWeight } from './page-weight'

const escape = (s: string) => s.replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
const landing = (n: number) => `<!doctype html><html><head><link href="https://fonts.googleapis.com/css2?family=Geist" rel="stylesheet"></head><body>${'<section><h2>Story</h2><p>Lorem ipsum dolor sit amet.</p></section>'.repeat(n)}</body></html>`
/** The 2026-12-05 crash page's shape: three ~25 KB landing pages in `srcdoc` frames at 1280×4800, scaled down. */
const compare = `<!doctype html><style>.vp iframe{width:1280px;height:4800px}</style><div class="grid">${[1, 2, 3]
  .map(() => `<div class="vp"><iframe sandbox="allow-scripts" srcdoc="${escape(landing(400))}"></iframe></div>`)
  .join('')}</div>`

test('the_comparison_page_that_crashed_ios_is_heavy', () => {
  const w = pageWeight(compare)
  expect(w.frames).toBe(3)
  expect(w.bytes).toBeGreaterThan(64 * 1024)
  expect(isHeavy(w)).toBe(true)
  expect(describeWeight(w)).toMatch(/^\d+ KB, 3 embedded pages$/)
})

test('ordinary_pages_are_not_heavy', () => {
  // A 66 KB chart page with no nested frame (the size of the pages that rendered fine in the same chat).
  expect(isHeavy(pageWeight(landing(1000)))).toBe(false)
  // One small embedded widget.
  expect(isHeavy(pageWeight(`<p>x</p><iframe srcdoc="&lt;b&gt;hi&lt;/b&gt;"></iframe>`))).toBe(false)
  expect(describeWeight(pageWeight('<p>x</p>'))).toBe('1 KB')
})

test('nested_frames_count_at_any_depth', () => {
  // A frame inside a frame's srcdoc is escaped once; one level deeper, twice.
  expect(pageWeight(`<iframe srcdoc="&lt;iframe srcdoc=&quot;&amp;lt;iframe&amp;gt;&quot;&gt;"></iframe>`).frames).toBe(3)
  expect(isHeavy(pageWeight(`<iframe></iframe><IFRAME></IFRAME>`))).toBe(true)
  expect(isHeavy({ bytes: HEAVY_BYTES, frames: 0 })).toBe(true)
  // A word that merely starts with "iframe" is not a frame.
  expect(pageWeight('<iframes-are-cool></iframes-are-cool>').frames).toBe(0)
})

test('mount_policy_leaves_desktop_alone_and_gates_heavy_pages_on_mobile', () => {
  for (const heavy of [true, false])
    for (const near of [true, false]) expect(mountPolicy({ constrained: false, heavy, armed: false, near })).toBe('frame')
  expect(mountPolicy({ constrained: true, heavy: true, armed: false, near: true })).toBe('gate')
  expect(mountPolicy({ constrained: true, heavy: true, armed: false, near: false })).toBe('gate')
  expect(mountPolicy({ constrained: true, heavy: true, armed: true, near: true })).toBe('frame')
  // Once loaded, a heavy page still unmounts when the reader scrolls far away.
  expect(mountPolicy({ constrained: true, heavy: true, armed: true, near: false })).toBe('defer')
  expect(mountPolicy({ constrained: true, heavy: false, armed: false, near: true })).toBe('frame')
  expect(mountPolicy({ constrained: true, heavy: false, armed: false, near: false })).toBe('defer')
})

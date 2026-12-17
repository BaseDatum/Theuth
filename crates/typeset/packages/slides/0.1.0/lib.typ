// @theuth/slides:0.1.0 — 16:9 slide decks that theuth can present.
//
//   #import "@theuth/slides:0.1.0": *
//   #show: slides.with(title: [Quarterly review], author: "Ada", date: datetime.today())
//   #title-slide()
//   #section[Results]
//   #slide(title: [Revenue])[
//     - Up 12 % on last quarter
//     #note[Mention the one-off licence deal.]
//   ]
//
// API
// - slides(title, author, date, theme: auto): the show rule. Every page is 16:9 (`presentation-16-9`).
//   theme: auto = the app palette from @theuth/theme when theuth compiles themed, the built-in light palette otherwise;
//   "light" | "dark" = the built-in palettes; a dictionary of fg/bg/accent/muted overrides those keys of auto.
// - title-slide(): title, author and date from the show rule, centred.
// - slide(title: none)[body]: one slide; with a title, a title bar with an accent rule. Footer: deck title, n / total.
// - section(title): a divider slide; its title also appears in later slides' footers.
// - note[...]: presenter notes, recorded as `metadata((text: <plain text>)) <theuth-note>` on the current page.
// - pause: accepted and ignored (one page per slide, no overlays).
// The deck emits `metadata(true) <theuth-slides>` once, so theuth knows the document is a deck.

#import "@theuth/theme:0.1.0" as host

#let _palettes = (
  light: (fg: rgb("#1f2328"), bg: rgb("#ffffff"), accent: rgb("#2563eb"), muted: rgb("#6b7280")),
  dark: (fg: rgb("#e6e8eb"), bg: rgb("#16181d"), accent: rgb("#7aa2ff"), muted: rgb("#9aa0a8")),
)

// "#rrggbb" or a colour → a colour.
#let _color(c) = if type(c) == str { rgb(c) } else { c }

#let _palette(theme) = {
  let base = if host.themed {
    (fg: host.fg, bg: host.bg, accent: host.accent, muted: host.muted).pairs().map(((k, v)) => (k, _color(v))).to-dict()
  } else { _palettes.light }
  if type(theme) == str { _palettes.at(theme) }
  else if type(theme) == dictionary { base + theme.pairs().map(((k, v)) => (k, _color(v))).to-dict() }
  else { base }
}

#let _deck = state("theuth-slides-deck", (title: none, author: none, date: none, palette: _palettes.light))
#let _section = state("theuth-slides-section", none)

#let _cat(parts) = parts.fold("", (a, b) => a + b)

// Plain text of content, for presenter notes: text, lists as "• " lines, paragraphs as newlines, math roughly linear.
#let _plain(c) = {
  if c == none { "" }
  else if type(c) == str { c }
  else if type(c) in (int, float) { str(c) }
  else if type(c) != content { "" }
  else if c.func() in (parbreak, linebreak) { "\n" }
  else if c.func() == smartquote { if c.at("double", default: true) { "\"" } else { "'" } }
  else if c.func() in (list.item, enum.item) { "\n• " + _plain(c.body) }
  else if c.func() == math.attach {
    _plain(c.base) + _cat(("b", "t").filter(k => c.has(k)).map(k => (b: "_", t: "^").at(k) + _plain(c.at(k))))
  }
  else if c.func() == math.frac { "(" + _plain(c.num) + ")/(" + _plain(c.denom) + ")" }
  else if c.has("text") { _plain(c.text) }
  else if c.has("children") { _cat(c.children.map(_plain)) }
  else if c.has("body") { _plain(c.body) }
  else if c.has("child") { _plain(c.child) }
  else if c == [ ] { " " }
  else { _cat(c.fields().values().filter(v => type(v) == content).map(_plain)) }
}

#let note(body) = {
  let t = _plain(body).replace(regex("[ \t]*\n[ \t]*"), "\n").replace(regex("\n{3,}"), "\n\n").replace(regex(" {2,}"), " ")
  [#metadata((text: t.trim())) <theuth-note>]
}

#let pause = none

// Title and section pages carry this marker; the footer stays empty on them.
#let _plain-page = [#metadata(none) <theuth-slides-plain>]

#let _date(d) = if type(d) == datetime { d.display("[month repr:long] [day], [year]") } else { d }

#let title-slide() = {
  pagebreak(weak: true)
  _plain-page
  context {
    let d = _deck.get()
    let p = d.palette
    v(1fr)
    if d.title != none { block(below: 0.5em, text(size: 2.3em, weight: "bold", bottom-edge: "descender", d.title)) }
    block(below: 0.9em, line(length: 3.2cm, stroke: 4pt + p.accent))
    set text(fill: p.muted)
    if d.author != none { block(text(size: 1.05em, d.author)) }
    if d.date != none { block(text(size: 0.85em, _date(d.date))) }
    v(1.2fr)
  }
}

#let section(title) = {
  pagebreak(weak: true)
  _plain-page
  _section.update(title)
  context {
    let p = _deck.get().palette
    v(1fr)
    block(below: 0.5em, line(length: 2cm, stroke: 4pt + p.accent))
    text(size: 1.9em, weight: "bold", title)
    v(1.2fr)
  }
}

#let slide(title: none, body) = {
  pagebreak(weak: true)
  if title != none {
    context {
      let p = _deck.get().palette
      block(below: 0.35em, text(size: 1.45em, weight: "bold", bottom-edge: "descender", title))
      block(below: 1em, line(length: 1.6cm, stroke: 3pt + p.accent))
    }
  }
  body
}

#let slides(title: none, author: none, date: none, theme: auto, body) = {
  let p = _palette(theme)
  let footer = context {
    let here-page = here().page()
    if query(<theuth-slides-plain>).any(m => m.location().page() == here-page) { return }
    set text(size: 0.5em, fill: p.muted)
    let left = (title, _section.get()).filter(x => x != none)
    grid(
      columns: (1fr, auto),
      left.join([ #h(0.4em)·#h(0.4em) ]),
      [#counter(page).display() / #counter(page).final().first()],
    )
  }
  set document(title: title) if title != none
  set page(
    paper: "presentation-16-9",
    margin: (x: 1.8cm, top: 1.4cm, bottom: 1.6cm),
    fill: p.bg,
    header: none,
    footer: footer,
    footer-descent: 35%,
  )
  set text(size: 22pt, fill: p.fg)
  set par(leading: 0.6em, justify: false)
  set list(marker: text(fill: p.accent, sym.bullet), spacing: 0.75em)
  set enum(spacing: 0.75em)
  set table(stroke: 0.6pt + p.muted, inset: (x: 0.6em, y: 0.4em))
  show table.cell.where(y: 0): strong
  show link: set text(fill: p.accent)
  show raw: set text(size: 0.8em)
  show raw.where(block: true): block.with(
    width: 100%,
    inset: 0.7em,
    radius: 6pt,
    fill: p.muted.transparentize(88%),
  )
  _deck.update((title: title, author: author, date: date, palette: p))
  [#metadata(true) <theuth-slides>]
  body
}

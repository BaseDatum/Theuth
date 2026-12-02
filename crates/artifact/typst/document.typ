// Glue around cmarker for markdown → PDF (design doc 35 §4.1): page, fonts, title block, contents.
// Not a layout engine; a second theme is a second file. `sys.inputs.meta` = {title, author, date,
// paper, toc, font, body}: front matter as parsed by pdf.rs, `body` the markdown minus the front matter.
#import "cmarker/lib.typ": render

#let meta = sys.inputs.meta

#set page(paper: meta.paper, numbering: "1 / 1", margin: 2.2cm)
#set text(font: (meta.font, "Libertinus Serif", "New Computer Modern"), size: 11pt)
#set document(title: meta.title)
#show raw: set text(font: "DejaVu Sans Mono", size: 9pt)
#show raw.where(block: true): block.with(width: 100%, fill: luma(245), inset: 7pt, radius: 2pt)
#set table(stroke: 0.5pt + luma(170), inset: 6pt)
#show table.cell.where(y: 0): strong
// Images wider than the text block shrink to it; smaller ones keep their natural size.
#show image: it => layout(size => {
  if measure(it).width > size.width { set image(width: 100%); it } else { it }
})

#if meta.title != none [
  #align(center)[
    #text(20pt, weight: "bold")[#meta.title]
    #v(2mm)
    #text(fill: luma(90))[#meta.author #h(1em) #meta.date]
  ]
  #v(8mm)
]
#if meta.toc [
  #outline(depth: 2)
  #pagebreak()
]

// BlockNote named colours → legible print palette (and valid #rgb/#rrggbb hex).
#let _bn-text-colors = (
  gray: rgb("#6b7280"),
  brown: rgb("#92400e"),
  red: rgb("#dc2626"),
  orange: rgb("#d97706"),
  yellow: rgb("#a16207"),
  green: rgb("#15803d"),
  blue: rgb("#1d4ed8"),
  purple: rgb("#7e22ce"),
  pink: rgb("#be185d"),
)
#let _bn-bg-colors = (
  gray: rgb("#f3f4f6"),
  brown: rgb("#f5ebe0"),
  red: rgb("#fee2e2"),
  orange: rgb("#ffedd5"),
  yellow: rgb("#fef9c3"),
  green: rgb("#dcfce7"),
  blue: rgb("#dbeafe"),
  purple: rgb("#f3e8ff"),
  pink: rgb("#fce7f3"),
)
#let _parse-color(val, palette) = {
  if val == none or val == "" or val == "default" { return none }
  if val in palette { return palette.at(val) }
  if val.starts-with("#") and (val.len() == 4 or val.len() == 7 or val.len() == 9) {
    let hex = val.slice(1)
    if hex.matches(regex("^[0-9a-fA-F]+$")).len() == 1 { return rgb(val) }
  }
  none
}
#let _apply-inline(attrs, body) = {
  let out = body
  let fg = _parse-color(attrs.at("data-text-color", default: none), _bn-text-colors)
  if fg != none { out = text(fill: fg, out) }
  let bg = _parse-color(attrs.at("data-background-color", default: none), _bn-bg-colors)
  if bg != none { out = highlight(fill: bg, out) }
  out
}
#let _apply-block(attrs, body) = {
  let out = _apply-inline(attrs, body)
  let al = attrs.at("data-text-alignment", default: none)
  if al == "center" { align(center, out) }
  else if al == "right" { align(right, out) }
  else if al == "justify" { par(justify: true, out) }
  else { out }
}
#let _safe-link(dest, body) = {
  if type(dest) == label { link(dest, body) }
  else if type(dest) == str and (
    dest.starts-with("http://")
      or dest.starts-with("https://")
      or dest.starts-with("mailto:")
      or dest.starts-with("tel:")
  ) { link(dest, body) }
  else { underline(body) }
}
#let _styled-heading(lvl) = (attrs, body) => _apply-block(attrs, heading(level: lvl, body))

#let _checkbox(checked) = {
  if checked {
    box(
      width: 0.75em,
      height: 0.75em,
      baseline: 0.1em,
      radius: 1.2pt,
      fill: luma(40),
      stroke: 0.6pt + luma(40),
      align(center + horizon, text(size: 0.65em, fill: white, weight: "bold")[✓]),
    )
  } else {
    box(
      width: 0.75em,
      height: 0.75em,
      baseline: 0.1em,
      radius: 1.2pt,
      stroke: 0.6pt + luma(110),
    )
  }
}

// cmarker resolves image paths relative to its own file; the `image` override moves that to the
// project root, where pdf.rs's resolver maps absolute paths to the disk and relative ones to cwd.
#render(
  meta.body,
  smart-punctuation: true,
  math: none,
  task-list-marker: checked => [#_checkbox(checked) ],
  scope: (
    image: (source, ..args) => image(source, ..args),
    link: _safe-link,
  ),
  html: (
    u: (attrs, body) => underline(body),
    span: (attrs, body) => _apply-inline(attrs, body),
    p: (attrs, body) => {
      let styled = _apply-block(attrs, body)
      if attrs.at("data-text-alignment", default: none) != none {
        block(width: 100%, above: 0.65em, below: 0.65em, styled)
      } else {
        styled
      }
    },
    h1: _styled-heading(1),
    h2: _styled-heading(2),
    h3: _styled-heading(3),
    h4: _styled-heading(4),
    h5: _styled-heading(5),
    h6: _styled-heading(6),
    blockquote: (attrs, body) => quote(block: true, _apply-inline(attrs, body)),
    details: (attrs, body) => block(
      width: 100%,
      inset: (left: 10pt, y: 4pt),
      stroke: (left: 1.5pt + luma(190)),
      _apply-block(attrs, body),
    ),
    summary: (attrs, body) => block(below: 4pt, strong[▸ #body]),
    tbody: (attrs, body) => body,
    input: ("void", attrs => [#_checkbox("checked" in attrs) ]),
    embed: ("void", attrs => []),
    a: (attrs, body) => {
      let href = attrs.at("href", default: "")
      if href.starts-with("#") { link(label(href.slice(1)), body) }
      else { _safe-link(href, body) }
    },
  ),
)

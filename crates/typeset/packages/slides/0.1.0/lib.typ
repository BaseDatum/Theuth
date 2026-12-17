// Placeholder `@theuth/slides:0.1.0` (design doc 250 §5); lane 4 replaces this file.
#import "@theuth/theme:0.1.0": fg, bg, accent, muted

#let note(body) = [#metadata((text: body)) <theuth-note>]

#let slide(title: none, body) = {
  pagebreak(weak: true)
  if title != none { heading(level: 2, title) }
  body
}

#let title-slide(title: none, subtitle: none, author: none, date: none) = {
  pagebreak(weak: true)
  align(center + horizon)[
    #text(size: 2em, weight: "bold", title)
    #if subtitle != none { linebreak(); subtitle }
    #if author != none { linebreak(); text(fill: muted, author) }
    #if date != none { linebreak(); text(fill: muted, date) }
  ]
}

#let section(title) = slide(title: none, align(center + horizon, text(size: 1.6em, fill: accent, title)))

#let slides(title: none, author: none, date: none, theme: auto, body) = {
  set page(width: 25.4cm, height: 14.29cm, margin: 1.5cm, fill: bg)
  set text(fill: fg, size: 22pt)
  [#metadata(true) <theuth-slides>]
  if title != none { title-slide(title: title, author: author, date: date) }
  body
}

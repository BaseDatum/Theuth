// Periodic report: title block, KPI tiles, a data-driven table and prose sections.
// Data: `data.json` (typst_render passes `data` as that file and as sys.inputs.data).
// Shape: see report.json next to this file. Paper: sys.inputs.paper, default "a4".

#let data = if "data" in sys.inputs { json(bytes(sys.inputs.data)) } else { json("data.json") }
#let paper = sys.inputs.at("paper", default: "a4")

#let ink = rgb("#1f2328")
#let muted = rgb("#6a737d")
#let rule = rgb("#d0d7de")
#let accent = rgb("#0b5cad")
#let good = rgb("#1a7f37")
#let bad = rgb("#c62828")

// 1234567.891 → "1,234,568" (decimals: 0) or "1,234,567.9" (decimals: 1).
#let num(x, decimals: 0) = {
  let scaled = int(calc.round(calc.abs(x) * calc.pow(10, decimals)))
  let whole = str(calc.quo(scaled, calc.pow(10, decimals)))
  let digits = whole.clusters()
  let grouped = ""
  for (i, d) in digits.enumerate() {
    if i > 0 and calc.rem(digits.len() - i, 3) == 0 { grouped += "," }
    grouped += d
  }
  let sign = if x < 0 { "−" } else { "" }
  if decimals == 0 { sign + grouped } else {
    let frac = str(calc.rem(scaled, calc.pow(10, decimals)))
    sign + grouped + "." + "0" * (decimals - frac.len()) + frac
  }
}

// "2026-07-01" → datetime
#let day(s) = {
  let (y, m, d) = s.split("-").map(int)
  datetime(year: y, month: m, day: d)
}
#let long-date(s) = day(s).display("[day padding:none] [month repr:long] [year]")

#set document(title: data.title, author: data.at("author", default: ""))
#set page(
  paper: paper,
  margin: (x: 2.2cm, top: 2.6cm, bottom: 2.4cm),
  header: context if counter(page).get().first() > 1 [
    #set text(8.5pt, fill: muted)
    #data.title #h(1fr) #data.period.label
    #v(-4pt)
    #line(length: 100%, stroke: 0.4pt + rule)
  ],
  footer: context [
    #set text(8.5pt, fill: muted)
    #data.at("organisation", default: "") #h(1fr)
    Page #counter(page).display() of #counter(page).final().first()
  ],
)
#set text(font: "Libertinus Serif", size: 10.5pt, fill: ink, lang: "en", number-type: "lining")
#set par(justify: true, leading: 0.62em, spacing: 1.1em)
#show heading.where(level: 1): it => {
  set text(13pt, weight: "bold", fill: ink)
  v(0.9em)
  it.body
  v(-0.35em)
  line(length: 100%, stroke: 0.5pt + rule)
  v(0.2em)
}

// Title block
#block(width: 100%, below: 1.4em)[
  #text(9pt, fill: accent, weight: "bold", tracking: 0.08em, upper(data.period.label))
  #v(2pt)
  #text(22pt, weight: "bold", data.title)
  #if "subtitle" in data { v(-6pt); text(11.5pt, fill: muted, data.subtitle) }
  #v(4pt)
  #text(9pt, fill: muted)[
    #long-date(data.period.start) – #long-date(data.period.end)
    #if "author" in data [ · #data.author]
  ]
]

// KPI tiles: value, then change against the previous period coloured by `better`.
#let kpi(k) = {
  let decimals = k.at("decimals", default: 0)
  let unit = k.at("unit", default: "")
  let value = (
    k.at("prefix", default: "") + num(k.value, decimals: decimals) + if unit in ("", "%") { unit } else { " " + unit }
  )
  let change = if k.at("previous", default: none) not in (none, 0) {
    (k.value - k.previous) / calc.abs(k.previous) * 100
  }
  block(
    width: 100%, inset: (x: 10pt, y: 9pt), radius: 3pt, stroke: 0.6pt + rule,
  )[
    #text(8.5pt, fill: muted, k.label)
    #v(-2pt)
    #text(17pt, weight: "bold", value)
    #if change != none {
      let improved = if k.at("better", default: "up") == "up" { change >= 0 } else { change <= 0 }
      let arrow = if change >= 0 { "▲" } else { "▼" }
      v(-4pt)
      text(8.5pt, fill: if improved { good } else { bad })[
        #arrow #num(calc.abs(change), decimals: 1) % vs previous
      ]
    }
  ]
}

#if data.at("kpis", default: ()).len() > 0 {
  let n = calc.min(data.kpis.len(), 4)
  grid(columns: (1fr,) * n, column-gutter: 8pt, row-gutter: 8pt, ..data.kpis.map(kpi))
}

// Data table: columns name keys of each row; `format` is "int", a decimal count ("1", "2") or
// text; `sum: true` columns are totalled in a last row when the table sets `total: true`.
#let fmt(v, f) = if type(v) in (int, float) and f != none {
  if f == "int" { num(v) } else { num(v, decimals: int(f)) }
} else { str(v) }

#if "table" in data {
  let t = data.table
  let cols = t.columns
  let aligns = cols.map(c => if c.at("align", default: "left") == "right" { right } else { left })
  let total = if t.at("total", default: false) {
    cols.enumerate().map(((i, c)) => {
      if i == 0 { strong[Total] } else if c.at("sum", default: false) {
        strong(fmt(t.rows.map(r => r.at(c.key, default: 0)).sum(), c.at("format", default: "int")))
      } else { [] }
    })
  }
  heading(level: 1, t.at("title", default: "Data"))
  table(
    columns: cols.map(c => if c.at("align", default: "left") == "right" { auto } else { 1fr }),
    align: (x, y) => aligns.at(x) + horizon,
    inset: (x: 7pt, y: 5.5pt),
    stroke: (x, y) => if y == 0 { (bottom: 0.7pt + ink) } else { (bottom: 0.3pt + rule) },
    fill: (x, y) => if y > 0 and y <= t.rows.len() and calc.even(y) { rgb("#f6f8fa") },
    table.header(..cols.map(c => text(9pt, weight: "bold", c.label))),
    ..t.rows.map(r => cols.map(c => fmt(r.at(c.key, default: ""), c.at("format", default: none)))).flatten(),
    ..if total != none {
      (table.hline(stroke: 0.7pt + ink), ..total)
    },
  )
}

// Prose sections
#for s in data.at("sections", default: ()) {
  heading(level: 1, s.heading)
  for p in s.at("paragraphs", default: ()) { par(p) }
  if s.at("bullets", default: ()).len() > 0 {
    list(tight: false, spacing: 0.7em, ..s.bullets)
  }
}

// Invoice: seller and buyer blocks, line items, discount, tax per rate and totals — every sum is
// computed here from `items`, never taken from the data.
// Data: `data.json` (typst_render passes `data` as that file and as sys.inputs.data).
// Shape: see invoice.json next to this file. Paper: sys.inputs.paper, default "a4".

#let data = if "data" in sys.inputs { json(bytes(sys.inputs.data)) } else { json("data.json") }
#let paper = sys.inputs.at("paper", default: "a4")

#let ink = rgb("#1f2328")
#let muted = rgb("#6a737d")
#let rule = rgb("#d0d7de")
#let accent = rgb("#0b5cad")

// Rounded to cents, grouped by thousands: 12345.5 → "€12,345.50".
#let money(x) = {
  let cents = int(calc.round(calc.abs(x) * 100))
  let digits = str(calc.quo(cents, 100)).clusters()
  let grouped = ""
  for (i, d) in digits.enumerate() {
    if i > 0 and calc.rem(digits.len() - i, 3) == 0 { grouped += "," }
    grouped += d
  }
  let frac = calc.rem(cents, 100)
  let sign = if x < 0 and cents > 0 { "−" } else { "" }
  sign + data.at("symbol", default: "") + grouped + "." + (if frac < 10 { "0" } else { "" }) + str(frac)
}
#let qty(q) = if type(q) == int or q == calc.floor(q) { str(int(q)) } else { str(q) }
#let pct(r) = qty(calc.round(r * 100, digits: 2)) + "%"

#let day(s) = {
  let (y, m, d) = s.split("-").map(int)
  datetime(year: y, month: m, day: d)
}
#let long-date(s) = day(s).display("[day padding:none] [month repr:long] [year]")

// The arithmetic: line nets, the discount spread over every line, tax grouped by rate.
#let default-rate = data.at("taxRate", default: 0)
#let lines = data.items.map(it => (
  ..it,
  net: it.quantity * it.price,
  rate: it.at("taxRate", default: default-rate),
))
#let subtotal = lines.map(l => l.net).sum(default: 0)
#let discount-rate = data.at("discount", default: (rate: 0)).rate
#let discount = subtotal * discount-rate
#let rates = lines.map(l => l.rate).dedup().sorted()
#let taxes = rates.map(r => {
  let base = lines.filter(l => l.rate == r).map(l => l.net).sum() * (1 - discount-rate)
  (rate: r, base: base, tax: base * r)
})
#let tax-total = taxes.map(t => t.tax).sum(default: 0)
#let total = subtotal - discount + tax-total

#set document(title: "Invoice " + data.number, author: data.seller.name)
#set page(
  paper: paper,
  margin: (x: 2.2cm, top: 2.2cm, bottom: 2.6cm),
  footer: context [
    #set text(8pt, fill: muted)
    #line(length: 100%, stroke: 0.4pt + rule)
    #v(-4pt)
    #data.seller.name · #data.seller.address.join(", ")
    #if "taxId" in data.seller [ · VAT #data.seller.taxId]
    #h(1fr) #counter(page).display() / #counter(page).final().first()
  ],
)
#set text(font: "Libertinus Serif", size: 10pt, fill: ink, lang: "en", number-type: "lining")
#set par(leading: 0.55em)

// Letterhead
#grid(
  columns: (1fr, auto),
  align: (left + top, right + top),
  [
    #text(16pt, weight: "bold", data.seller.name) \
    #set text(9pt, fill: muted)
    #data.seller.address.join(linebreak()) \
    #data.seller.at("email", default: "")
  ],
  [
    #text(26pt, weight: "bold", fill: accent, tracking: 0.04em)[INVOICE] \
    #v(-2pt)
    #text(10pt, fill: muted, data.number)
  ],
)

#v(1.2cm)

#let label(t) = text(7.5pt, fill: muted, weight: "bold", tracking: 0.08em, upper(t))
#grid(
  columns: (1.3fr, 1fr),
  [
    #label[Bill to] \
    #v(2pt)
    #strong(data.buyer.name) \
    #if "attention" in data.buyer [Attn. #data.buyer.attention \ ]
    #data.buyer.address.join(linebreak())
    #if "taxId" in data.buyer [ \ VAT #data.buyer.taxId]
  ],
  grid(
    columns: (auto, 1fr),
    column-gutter: 12pt,
    row-gutter: 7pt,
    align: (left + horizon, right + horizon),
    label[Invoice no.], data.number,
    label[Issued], long-date(data.issued),
    label[Due], strong(long-date(data.due)),
    label[Amount due], strong(money(total)),
  ),
)

#v(1cm)

// Line items
#table(
  columns: (1fr, auto, auto, auto, auto),
  align: (x, y) => (if x == 0 { left } else { right }) + top,
  inset: (x: 6pt, y: 6pt),
  stroke: (x, y) => if y == 0 { (bottom: 0.8pt + ink) } else { (bottom: 0.3pt + rule) },
  table.header(
    ..([Description], [Qty], [Unit price], [Tax], [Amount]).map(h => text(8.5pt, weight: "bold", h)),
  ),
  ..lines
    .map(l => (
      [
        #l.description
        #if "detail" in l { linebreak(); text(8.5pt, fill: muted, l.detail) }
      ],
      [#qty(l.quantity) #text(fill: muted, l.at("unit", default: ""))],
      money(l.price),
      pct(l.rate),
      money(l.net),
    ))
    .flatten(),
)

// Totals, right-aligned under the amount column
#let row(name, value, bold: false) = {
  let t = if bold { strong } else { x => x }
  (t(name), t(value))
}
#align(right, block(width: 55%, grid(
  columns: (1fr, auto),
  column-gutter: 12pt,
  inset: (y: 3.5pt),
  align: (left, right),
  ..row[Subtotal][#money(subtotal)],
  ..if discount != 0 {
    row(data.discount.at("label", default: "Discount") + " (" + pct(discount-rate) + ")", "−" + money(discount))
  },
  ..taxes.filter(t => t.rate != 0).map(t => row("VAT " + pct(t.rate) + " on " + money(t.base), money(t.tax))).flatten(),
  grid.hline(stroke: 0.8pt + ink),
  ..row(text(11pt)[Total #data.at("currency", default: "")], text(11pt, money(total)), bold: true),
)))

#v(1fr)

// Payment and notes
#if "payment" in data {
  let p = data.payment
  block(width: 100%, inset: 10pt, radius: 3pt, fill: rgb("#f6f8fa"))[
    #label[Payment] \
    #v(2pt)
    #p.at("terms", default: "") \
    #grid(
      columns: (auto, 1fr, auto, 1fr),
      column-gutter: 10pt,
      row-gutter: 5pt,
      text(fill: muted)[Bank], p.at("bank", default: "—"), text(fill: muted)[IBAN], raw(p.at("iban", default: "—")),
      text(fill: muted)[BIC], raw(p.at("bic", default: "—")), text(fill: muted)[Reference], strong(p.at("reference", default: data.number)),
    )
  ]
}
#if "notes" in data {
  v(6pt)
  text(9pt, fill: muted, data.notes)
}

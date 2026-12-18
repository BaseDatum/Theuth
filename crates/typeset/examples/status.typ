// Status report: an overall banner (the worst service state), counts per state, a service table
// with coloured badges and latency against each SLO, then every incident in the window.
// Data: `data.json` (typst_render passes `data` as that file and as sys.inputs.data).
// Shape: see status.json next to this file. Paper: sys.inputs.paper, default "a4".

#let data = if "data" in sys.inputs { json(bytes(sys.inputs.data)) } else { json("data.json") }
#let paper = sys.inputs.at("paper", default: "a4")

#let ink = rgb("#1f2328")
#let muted = rgb("#6a737d")
#let rule = rgb("#d0d7de")

// State → (rank, colour, label); higher rank is worse. Unknown states sort as operational.
#let states = (
  operational: (rank: 0, color: rgb("#1a7f37"), label: "Operational"),
  maintenance: (rank: 1, color: rgb("#0b5cad"), label: "Maintenance"),
  degraded: (rank: 2, color: rgb("#b35900"), label: "Degraded"),
  outage: (rank: 3, color: rgb("#c62828"), label: "Outage"),
)
#let state(s) = states.at(s, default: states.operational)
#let severities = (
  minor: rgb("#6a737d"),
  major: rgb("#b35900"),
  critical: rgb("#c62828"),
)

#let badge(label, color) = box(
  fill: color.lighten(88%),
  stroke: 0.5pt + color.lighten(30%),
  inset: (x: 5pt, y: 2.5pt),
  outset: (y: 1pt),
  radius: 2pt,
  text(7.5pt, weight: "bold", fill: color.darken(15%), tracking: 0.04em, upper(label)),
)
#let status-badge(s) = badge(state(s).label, state(s).color)

// "2026-12-16T14:20" → "16 Dec 14:20"
#let stamp(s) = {
  let (date, time) = s.split("T")
  let (y, m, d) = date.split("-").map(int)
  let (hh, mm) = time.split(":").map(int)
  datetime(year: y, month: m, day: d, hour: hh, minute: mm, second: 0).display(
    "[day padding:none] [month repr:short] [hour]:[minute]",
  )
}
#let ms(v) = if v == 0 { text(fill: muted)[—] } else [#v ms]

#let services = data.services
#let worst = services.map(s => state(s.status).rank).fold(0, calc.max)
#let overall = states.values().find(v => v.rank == worst)
#let incidents = (
  services
    .map(s => s.at("incidents", default: ()).map(i => (..i, service: s.name)))
    .flatten()
    .sorted(key: i => i.started)
    .rev()
)
#let open = incidents.filter(i => "resolved" not in i)

#set document(title: data.title)
#set page(
  paper: paper,
  margin: (x: 2cm, top: 2.2cm, bottom: 2.2cm),
  footer: context [
    #set text(8pt, fill: muted)
    #data.at("organisation", default: "") · generated #stamp(data.generated)
    #h(1fr) #counter(page).display() / #counter(page).final().first()
  ],
)
#set text(font: "Libertinus Serif", size: 10pt, fill: ink, lang: "en", number-type: "lining")
#show heading.where(level: 1): it => block(above: 1.6em, below: 0.8em, text(12.5pt, weight: "bold", it.body))

#grid(
  columns: (1fr, auto),
  align: (left + bottom, right + bottom),
  [
    #text(20pt, weight: "bold", data.title) \
    #text(9.5pt, fill: muted, data.at("window", default: ""))
  ],
  text(9pt, fill: muted)[as of #stamp(data.generated)],
)
#v(4pt)

// Overall banner
#block(
  width: 100%,
  fill: overall.color.lighten(90%),
  stroke: (left: 3pt + overall.color),
  inset: (x: 12pt, y: 10pt),
)[
  #text(13pt, weight: "bold", fill: overall.color.darken(20%))[
    #if worst == 0 [All systems operational] else [#overall.label: #services.filter(s => state(s.status).rank == worst).map(s => s.name).join(", ")]
  ]
  #h(1fr)
  #text(9pt, fill: muted)[#open.len() open #if open.len() == 1 [incident] else [incidents]]
]

// Counts per state
#v(6pt)
#grid(
  columns: (1fr,) * states.len(),
  column-gutter: 8pt,
  ..states.pairs().map(((key, v)) => {
    let n = services.filter(s => s.status == key).len()
    block(width: 100%, inset: (x: 10pt, y: 8pt), radius: 3pt, stroke: 0.6pt + rule)[
      #text(18pt, weight: "bold", fill: if n > 0 { v.color } else { muted }, str(n)) #h(4pt)
      #text(8.5pt, fill: muted, v.label)
    ]
  }),
)

= Services

#table(
  columns: (1fr, auto, auto, auto, auto, auto, auto),
  align: (x, y) => (if x in (0, 1, 2) { left } else { right }) + horizon,
  inset: (x: 6pt, y: 6pt),
  stroke: (x, y) => if y == 0 { (bottom: 0.8pt + ink) } else { (bottom: 0.3pt + rule) },
  table.header(
    ..([Service], [Owner], [Status], [p50], [p99], [Uptime], [Incidents]).map(h => text(8.5pt, weight: "bold", h)),
  ),
  ..services
    .sorted(key: s => -state(s.status).rank)
    .map(s => {
      let slo = s.at("sloMs", default: none)
      let p99 = s.latency.p99
      let breach = slo != none and p99 > slo
      let n = s.at("incidents", default: ()).len()
      (
        strong(s.name),
        text(fill: muted, s.at("owner", default: "")),
        status-badge(s.status),
        ms(s.latency.p50),
        if breach { text(fill: state("outage").color, weight: "bold")[#p99 ms] } else { ms(p99) },
        [#calc.round(s.uptime, digits: 2)%],
        if n == 0 { text(fill: muted)[0] } else { str(n) },
      )
    })
    .flatten(),
)
#text(8.5pt, fill: muted)[p99 in bold red is above the service's latency SLO. Latencies over the window; uptime is the share of successful health checks.]

= Incidents

#if incidents.len() == 0 [
  #text(fill: muted)[No incidents in this window.]
] else {
  for i in incidents {
    let color = severities.at(i.at("severity", default: "minor"), default: muted)
    block(
      width: 100%,
      breakable: false,
      inset: (left: 10pt, y: 6pt),
      stroke: (left: 2pt + color),
      below: 10pt,
    )[
      #badge(i.at("severity", default: "minor"), color)
      #h(4pt) #strong(i.title)
      #h(1fr)
      #if "resolved" in i { badge("resolved", state("operational").color) } else { badge("open", state("outage").color) }
      #linebreak()
      #text(8.5pt, fill: muted)[
        #i.id · #i.service · started #stamp(i.started)
        #if "resolved" in i [ · resolved #stamp(i.resolved)]
      ]
      #if "summary" in i { linebreak(); i.summary }
    ]
  }
}

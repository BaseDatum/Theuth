---
name: typst
description: Typeset with Typst — when a ```typst block beats json-render/openui/html/mermaid (math, typeset tables, print-quality snippets), themed inline blocks, live paged `.typ` documents (`show`), slide decks with `@theuth/slides`, data-bound templates rendered with `typst_render` (reports, invoices, status pages, routines), packages, and the Typst 0.15 mistakes that fail a compile. Load before writing any Typst.
---

# Typst: print-quality typesetting in four surfaces

Typst is a typesetting language: markup like markdown, a real scripting language behind `#`,
and layout that matches LaTeX for math and tables. theuth compiles it itself (Typst 0.15) — no
app, network or toolchain needed — so a Typst picture renders the same in the desktop and web app,
on the phone and as a PNG for Slack or Telegram.

## 1. Pick the surface

| The answer is… | Use | Not |
|---|---|---|
| a formula, a derivation, units and symbols | an inline ```` ```typst ```` block | a `Code` block of LaTeX, or `x^2` in prose |
| a typeset table: merged cells, aligned decimals, footnotes, a small schedule | an inline ```` ```typst ```` block | a json-render `Table` when the cells need layout, not status |
| a print-quality snippet: a letterhead, a label, a certificate, a page fragment | an inline ```` ```typst ```` block | an HTML page |
| a document the user will read, edit and export — a paper, a spec, a contract, a CV | a `.typ` document: `show{content, name: "x.typ"}` | a long reply; a `.pdf` the user cannot edit |
| a talk or a briefing to present | a `.typ` deck with `@theuth/slides` | an HTML slideshow |
| the same layout again with new numbers — a monthly report, an invoice, a status page | a saved template + `typst_render` | rewriting the document every time |
| a markdown write-up that should become a PDF | `show{content, name: "x.pdf"}` (the `pdf` skill) | Typst — markdown is shorter |
| boxes and arrows, a state machine, a schema, a chart, KPI tiles, a checklist | `json-render` (the `visualize` skill) | Typst — json-render draws them on every surface and boards can point at them |
| anything the reader clicks, toggles or steps through | `openui` | Typst — it is static |
| a chart library's chart, a map, 3D, an animation | an HTML page | Typst |
| an un-anchored sequence sketch, a mind map | `mermaid` | Typst |

One idea per block; a reply may hold several blocks of different kinds.

## 2. Inline ```typst blocks

````markdown
```typst
The roots of $a x^2 + b x + c = 0$ are
$ x = (-b plus.minus sqrt(b^2 - 4 a c)) / (2 a) $
```
````

- The body is a whole Typst file in **markup mode**, compiled with the chat theme injected:
  the page is sized to the content (`width: auto, height: auto`, `margin: 4pt`, no fill), the text
  takes the theme's colour and size, tables are ruled in the theme's muted colour, links in its
  accent. It is re-rendered when the user flips light/dark.
- So **do not set page size, page fill or text colour** unless the picture needs it. A fixed
  `#set page(width: 12cm)` is fine for a wide table; `fill: white` breaks dark mode.
- Colour that follows the theme comes from the theme package:
  `#import "@theuth/theme:0.1.0": *` gives `fg`, `bg`, `accent`, `muted` (colours),
  `appearance` (`"light"` or `"dark"`) and `themed` (`false` when compiled without a theme, e.g. a
  paged document — the colours are then the light defaults).
- A block that fails to compile is not shown; you get a `<surface_error>` naming `line:L:C` and the
  message, counted in the block's own lines. Reply with the corrected block only.
- The terminal shows the source (or a picture where it can); channels get a PNG through
  `render_visual{kind: "typst", source}` — rendered by theuth itself, no app needed.

A themed table:

```typst
#import "@theuth/theme:0.1.0": *
#table(
  columns: (auto, auto, auto),
  align: (left, right, right),
  stroke: (x, y) => if y == 0 { (bottom: 0.6pt + fg) } else { (bottom: 0.3pt + muted) },
  table.header[*Region*][*p50*][*p99*],
  [EU], [42 ms], [168 ms],
  [US], [51 ms], text(fill: accent, strong[412 ms]),
)
```

## 3. Documents: live paged `.typ` files

- `show{content, name: "spec.typ"}` stores the source as an artifact, compiles it as pages (no
  theme: black on white, A4 unless you set the page) and returns a picture of page 1 plus any
  diagnostics as `spec.typ:12:5: error: …`. A document with errors is still stored — fix it.
- The user opens it in a paned editor with a live paged preview, clicks a page to jump to its
  source line, and exports PDF or PNG. They may edit it too; your next edit applies to the newest
  version.
- Change it with `show{name: "spec.typ", edits: [{old, new}]}` — never resend the whole source.
- `show{path: "/abs/dir/main.typ"}` shows a file on disk and roots the document at its directory:
  `#image("fig.png")`, `#read("data.csv")`, `#include "chapter.typ"` resolve next to it (paths
  cannot leave that directory).
- Set the page yourself at the top of the file, before any content:

```typst
#set page(paper: "a4", margin: 2.2cm, numbering: "1 / 1")
#set text(font: "Libertinus Serif", size: 11pt, lang: "en")
#set par(justify: true)
#set heading(numbering: "1.1")

= Design notes
#lorem(40)
```

`.typ` vs `.pdf`: a `.pdf` name compiles once into a fixed file; a `.typ` stays an editable,
re-exportable document. For a one-off PDF from markdown use `.pdf`; for anything the user will
revise, or with layout markdown cannot express, use `.typ`.

## 4. Slides: `@theuth/slides`

A `.typ` document that imports `@theuth/slides:0.1.0` is a deck: 16:9 pages, theme-aware, with a
Present button (full screen, arrow keys, `N` toggles presenter notes).

| call | what it does |
|---|---|
| `#show: slides.with(title:, author:, date:, theme: auto)` | turns the document into a deck; `date` is a string or a `datetime`; `theme: auto` follows the app's palette, `"light"`/`"dark"` force one, a dictionary of `fg`/`bg`/`accent`/`muted` overrides those colours |
| `#title-slide()` | the title page from `title`/`author`/`date` |
| `#section[Name]` | a divider page; its name also shows in later slides' footers |
| `#slide(title: none)[…]` | one slide; `title` is the heading with an accent rule; the footer shows deck title and `n / total` |
| `#note[…]` | presenter notes for the slide it is in (never shown on the slide) |
| `#pause` | accepted and ignored: one page per slide, no step-by-step reveals |

A complete five-slide deck:

```typst
#import "@theuth/slides:0.1.0": *
#show: slides.with(title: "Q3 review", author: "Platform team", date: datetime(year: 2026, month: 10, day: 2))

#title-slide()
#note[Thirty seconds: what changed and the one ask at the end.]

#slide(title: "Revenue up 12 %")[
  - Europe West and North America lead the growth
  - Churn fell to 1.8 % — the third quarter in a row
  - Latin America is the outlier: the August payment outage
  #note[Have the outage timeline ready if asked.]
]

#slide(title: "Latency by region")[
  #table(
    columns: (1fr, auto, auto),
    align: (left, right, right),
    table.header[*Region*][*p50*][*p99*],
    [Europe West], [42 ms], [168 ms],
    [North America], [51 ms], [191 ms],
    [Latin America], [73 ms], [236 ms],
  )
]

#slide(title: "Capacity model")[
  Load per zone with $n$ zones and peak $P$:
  $ L = P / n dot (1 + h) $
  with headroom $h = 0.25$: three zones keep $L$ under 80 % through Q4.
]

#slide(title: "The ask")[
  #set text(size: 1.3em)
  Approve a third availability zone in Asia Pacific — *before 15 November*.
  #note[Cost is in the appendix; do not open it unless asked.]
]
```

Keep a slide to one idea and about six lines; put the detail in `#note[…]`.

## 5. Data-bound templates: `typst_render`

A template is a Typst file that reads its numbers from data, so the same layout renders again with
new data — by you, or by a routine on a schedule.

```
typst_render{template: "invoice", data: {…}}                                   # out defaults to "pdf"
typst_render{template: "report.typ", data: {…}, out: "png", name: "q3-report"} # a .typ artifact
typst_render{template: "#let d = json(\"data.json\")\n= #d.title", data: {title: "Hi"}}
```

- `template`: inline source (anything containing `#` or a newline), the name or id of a `.typ`
  artifact, or the name of a saved template.
- `data` (any JSON) is visible to the template two ways: the file `data.json` and the string
  `sys.inputs.data`. Read it with one line that works for both:

  ```typst
  #let data = if "data" in sys.inputs { json(bytes(sys.inputs.data)) } else { json("data.json") }
  ```
- `dataFiles: [{path: "data.csv", text: "…"}]` adds more files (`csv("data.csv")`,
  `yaml("data.yaml")`; binary as `base64`); `inputs: {paper: "us-letter"}` adds `sys.inputs` strings.
- `out`: `pdf` (default, one file) or `png` / `svg` (one file per page). The output is stored as
  an artifact and shown as a file card (`name` sets the file stem; default the template's name), and
  the result is `{artifact, paths, pages, diagnostics}` — send it on with `message_user(files=paths)`.
  When the template does not compile nothing is stored and `diagnostics` give `line:col` in the
  template: fix the template (or the data) and call again.
- Compute in the template, not in the data: totals, tax, percentages, worst status. The data stays
  what the source system says, and the numbers cannot disagree with each other.

**Saving a template.** Write it to `<data_dir>/typst/templates/<name>.typ` with `write_file`;
files next to it (a logo, a font, a CSV) are available to it by relative path. Then
`typst_render{template: "<name>", …}` finds it by name. Three starting points are installed there
on first run and can be copied or edited: `report` (title, period, KPI tiles, a data-driven
table, sections), `invoice` (seller, buyer, line items; discount, tax per rate and totals computed
in Typst) and `status` (services with status, latency against SLO, incidents; coloured badges).
Each has a sample `<name>.json` beside it showing the data it expects — read it before calling.

**In a routine.** Propose a routine (`routine_draft`, the `routines` skill) whose prompt fetches the
data and renders it, e.g. every Monday at 08:00: "Collect last week's service metrics and incidents
as the `status` template's JSON, call `typst_render{template: "status", data: …, name:
"status-<ISO week>"}`, and `message_user` the PDF with a one-line summary."

## 6. Packages

`@theuth/theme:0.1.0` and `@theuth/slides:0.1.0` are built in. A Typst Universe import
(`#import "@preview/cetz:0.4.2"`) is served from the package cache under
`<data_dir>/typst/packages` and downloaded into it once, on first use, where the engine is allowed
to fetch; offline, or where downloads are off, it fails with a diagnostic naming the package. Any
other namespace is read from that cache only, so a local package dropped at
`<data_dir>/typst/packages/local/<name>/<version>/` imports as `@local/<name>:<version>`. Prefer
writing the helper yourself — a table style, a badge, a number format is a few lines (see the
templates) — and reach for a package only for what is genuinely large (a plotting or diagram
library) and only after checking the import compiles.

## 7. Typst 0.15 mistakes that fail a compile

- **`#` switches markup to code.** In markup write `#strong(x)`, `#for …`, `#let …`; inside `{ … }`
  or a function's arguments you are already in code — no `#`. `[ … ]` goes back to markup.
- **A markup `#let` ends at the end of its line.** A method chain over several lines must be
  wrapped: `#let rows = (data.items\n  .filter(…)\n  .map(…))`. Otherwise `.filter(…)` prints as text.
- **Display math needs spaces:** `$ x^2 $` is a centred block, `$x^2$` is inline. Multi-letter
  names are functions or symbols (`sqrt(x)`, `alpha`, `dot`, `plus.minus`); `ab` is looked up as
  a variable and fails — write `a b` for a product. Text inside math is `"quoted"`.
- **Escape markup characters in text:** `\#`, `\$`, `\*`, `\_`, `\@`, `\<`, `\\`. A word-initial
  `@name` is a reference (an error when no `<name>` label exists) and `x<y` opens a label; an email
  address and `a < b` are fine. Strings from data are never parsed as markup — insert them with
  `#d.name`.
- **`table(columns: …)` takes cells flat,** row after row: `columns: 3` or `(1fr, auto, auto)`, then
  every cell as its own argument. Spread rows from data with `..rows.map(r => (r.a, r.b, r.c)).flatten()`.
  Headers go in `table.header(…)`; numbers are converted with `str(n)` or interpolated as `[#n]`.
- **Missing keys are errors:** `d.title` fails if absent; use `d.at("title", default: "")` or
  `if "title" in d`. JSON `null` is `none`; JSON numbers are `int` or `float`.
- **Strings and content do not mix with `+`:** `"Total: " + str(n)` is a string; `[Total: #n]` is
  content. `calc.round(x, digits: 2)` rounds but does not pad (`2.5` stays `2.5`) — format money
  yourself (the `invoice` template has `money()`).
- **Dates:** `datetime(year: 2026, month: 12, day: 1).display("[day] [month repr:long] [year]")`.
  Prefer a date from the data over `datetime.today()` — a template should render the same report
  twice. There is no ISO parser: split the string (`"2026-12-01".split("-").map(int)`).
- **`json()`, `csv()`, `read()`, `image()` paths** are relative to the file and cannot leave its root;
  `/x` means the root, not the disk. Data from a string is `json(bytes(s))` (`json.decode` is gone).
- **`#set page(…)` after content starts a new page.** Put `set` rules at the top.
- **Fonts:** Libertinus Serif, New Computer Modern (+ Math) and DejaVu Sans Mono are always present;
  a system font may be missing on another device (iOS has none of them), so give a fallback:
  `font: ("Inter", "Libertinus Serif")`.
- **Placeholder text** is `#lorem(40)`; a page break is `#pagebreak()`; a comment is `//` or `/* */`.

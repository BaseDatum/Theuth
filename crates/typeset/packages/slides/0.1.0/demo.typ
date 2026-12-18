#import "@theuth/slides:0.1.0": *

#show: slides.with(
  title: [Typesetting in theuth],
  author: [The theuth team],
  date: datetime(year: 2026, month: 12, day: 17),
)

#title-slide()
#note[Welcome everyone. This deck is a `.typ` artifact, compiled live.]

#slide(title: [Why Typst])[
  - Real typesetting: kerning, hyphenation, math
  - Compiles in milliseconds, so previews stay live
  - One source for chat, documents and slides
  - Data-bound templates for recurring reports
  #note[Stress the *speed*: every keystroke recompiles.]
]

#slide(title: [A formula])[
  The Gaussian integral:
  $ integral_(-oo)^oo e^(-x^2) dif x = sqrt(pi) $
  and a sum: $sum_(k=1)^n k = (n(n+1)) / 2$.
]

#slide(title: [Numbers])[
  #table(
    columns: (1fr, auto, auto),
    align: (left, right, right),
    [Surface], [Compiles], [p50 ms],
    [Inline fences], [12 408], [4],
    [Documents], [3 117], [9],
    [Slides], [482], [14],
  )
  #note[Numbers are illustrative.]
]

#slide(title: [Code])[
  ```rust
  let out = typeset::compile(&req);
  for page in &out.pages {
      println!("{}: {}x{} pt", page.index, page.width_pt, page.height_pt);
  }
  ```
]

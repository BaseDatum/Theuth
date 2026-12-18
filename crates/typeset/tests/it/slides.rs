//! `@theuth/slides:0.1.0` (design doc 250 §5) through the real engine: the bundled demo deck compiles to
//! 16:9 pages, its presenter notes land on their slides, and the document reports itself as a deck.

use typeset::{CompileOutput, CompileRequest, Layout, Note, Theme, compile};

const DEMO: &str = include_str!("../../packages/slides/0.1.0/demo.typ");

fn deck(theme: Option<Theme>) -> CompileOutput {
    let out = compile(&CompileRequest {
        source: DEMO.to_owned(),
        layout: Layout::Paged,
        theme,
        ..CompileRequest::default()
    });
    assert!(out.ok, "{:?}", out.diagnostics);
    out
}

/// The first `fill` of a page's SVG: typst paints the page background first. Present mode letterboxes with it.
fn page_fill(svg: &str) -> &str {
    let at = svg.find("fill=\"").expect("a filled shape") + 6;
    &svg[at..at + svg[at..].find('"').expect("closing quote")]
}

#[test]
fn demo_deck_is_five_16_9_slides_with_notes_on_their_pages() {
    let out = deck(None);
    assert!(out.slides, "the package marks the document as a deck");
    assert_eq!(out.pages.len(), 5);
    for page in &out.pages {
        // `presentation-16-9`: 297 mm × 167.0625 mm.
        assert!(
            (page.width_pt - 841.89).abs() < 0.01,
            "width {}",
            page.width_pt
        );
        assert!(
            (page.width_pt / page.height_pt - 16.0 / 9.0).abs() < 1e-3,
            "{}x{}",
            page.width_pt,
            page.height_pt
        );
    }
    assert_eq!(
        out.notes,
        vec![
            Note {
                page: 0,
                text: "Welcome everyone. This deck is a .typ artifact, compiled live.".into()
            },
            Note {
                page: 1,
                text: "Stress the speed: every keystroke recompiles.".into()
            },
            Note {
                page: 3,
                text: "Numbers are illustrative.".into()
            },
        ]
    );
    assert!(
        out.diagnostics.is_empty(),
        "no warnings either: {:?}",
        out.diagnostics
    );
}

#[test]
fn deck_follows_the_request_theme_and_defaults_to_light() {
    let dark = Theme::dark();
    let themed = deck(Some(dark.clone()));
    assert_eq!(
        page_fill(&themed.pages[1].svg),
        dark.bg,
        "themed page background"
    );
    assert_eq!(
        page_fill(&deck(None).pages[1].svg),
        "#ffffff",
        "unthemed decks use the light palette"
    );
}

#[test]
fn notes_flatten_markup_to_plain_text() {
    let out = compile(&CompileRequest {
        source: "#import \"@theuth/slides:0.1.0\": *\n#show: slides.with(title: [T])\n\
                 #title-slide()\n#section[Part]\n#slide[Body\n#note[Say \"hi\" to *them*:\n- one\n- two\n\nThen $x^2$.]]"
            .to_owned(),
        layout: Layout::Paged,
        ..CompileRequest::default()
    });
    assert!(out.ok, "{:?}", out.diagnostics);
    assert_eq!(out.pages.len(), 3);
    assert_eq!(
        out.notes,
        vec![Note {
            page: 2,
            text: "Say \"hi\" to them:\n• one\n• two\nThen x^2.".into()
        }]
    );
}

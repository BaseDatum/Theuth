use std::sync::Once;
use std::time::Instant;

use super::*;

/// Every test configures the process first (config is set-once): a data dir whose package cache
/// holds a fake `@preview/hello:0.1.0`; network off unless `TYPESET_TEST_NETWORK=1` (for the
/// ignored live-download test only).
fn setup() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let data = std::env::temp_dir().join(format!("typeset-tests-{}", std::process::id()));
        let pkg = data.join("typst/packages/preview/hello/0.1.0");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(
            pkg.join("typst.toml"),
            "[package]\nname = \"hello\"\nversion = \"0.1.0\"\nentrypoint = \"lib.typ\"\n",
        )
        .unwrap();
        std::fs::write(pkg.join("lib.typ"), "#let hello(who) = [Hello, #who!]\n").unwrap();
        configure(Config {
            data_dir: Some(data),
            font_dirs: Vec::new(),
            network: std::env::var_os("TYPESET_TEST_NETWORK").is_some_and(|v| v == "1"),
        });
    });
}

fn req(source: &str, layout: Layout) -> CompileRequest {
    CompileRequest {
        source: source.to_owned(),
        layout,
        ..CompileRequest::default()
    }
}

#[test]
fn inline_compiles_to_a_content_sized_svg() {
    setup();
    let out = compile(&req("$ sum_(i=1)^n i = (n(n+1))/2 $", Layout::Inline));
    assert!(out.ok, "{:?}", out.diagnostics);
    assert_eq!(out.pages.len(), 1);
    let page = &out.pages[0];
    assert!(
        page.svg.starts_with("<svg"),
        "{}",
        &page.svg[..60.min(page.svg.len())]
    );
    assert!(page.width_pt < 300.0 && page.height_pt < 100.0, "{page:?}");
    assert_eq!(page.hash.len(), 32);
}

#[test]
fn theme_font_is_a_comma_separated_fallback_list() {
    setup();
    let theme = Theme {
        font: Some("\"DejaVu Sans Mono\", Libertinus Serif".into()),
        mono_font: Some("Nope Mono, 'DejaVu Sans Mono'".into()),
        ..Theme::light()
    };
    let out = compile(&CompileRequest {
        theme: Some(theme),
        ..req("Hello `code`", Layout::Inline)
    });
    assert!(out.ok, "{:?}", out.diagnostics);
    // Each family is its own list item: only the one missing family warns.
    let unknown: Vec<_> = out
        .diagnostics
        .iter()
        .filter(|d| d.message.contains("unknown font family"))
        .collect();
    assert!(
        unknown.len() == 1 && unknown[0].message.ends_with("nope mono"),
        "{unknown:?}"
    );
}

#[test]
fn paged_defaults_to_a4_pages() {
    setup();
    let out = compile(&req("= One\n#pagebreak()\n= Two", Layout::Paged));
    assert!(out.ok, "{:?}", out.diagnostics);
    assert_eq!(out.pages.len(), 2);
    assert!(
        (out.pages[0].width_pt - 595.28).abs() < 0.1,
        "{:?}",
        out.pages[0].width_pt
    );
    assert_ne!(out.pages[0].hash, out.pages[1].hash);
}

#[test]
fn diagnostics_are_located_in_the_users_source() {
    setup();
    let themed = CompileRequest {
        theme: Some(Theme::dark()),
        ..req("Hello\n\n  #nope(1)\n", Layout::Inline)
    };
    let out = compile(&themed);
    assert!(!out.ok);
    let d = &out.diagnostics[0];
    assert_eq!(d.severity, "error");
    assert_eq!(d.file, None, "{d:?}");
    assert_eq!((d.line, d.col), (3, 4), "{d:?}");
    assert_eq!((d.end_line, d.end_col), (3, 8), "{d:?}");
    assert!(d.message.contains("nope"), "{d:?}");
}

#[test]
fn check_reports_only_errors() {
    setup();
    assert!(check("*bold* and $x^2$").is_empty());
    let errs = check("#let x = (1, 2\n");
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!(errs[0].line, 1);
    let msg = format_diags(&errs);
    assert!(msg.starts_with("1:"), "{msg}");
}

#[test]
fn theme_colours_reach_the_page_and_the_theme_package() {
    setup();
    let src = "#import \"@theuth/theme:0.1.0\": accent, appearance, themed\n\
               #appearance #themed #text(fill: accent)[link]";
    let out = compile(&CompileRequest {
        theme: Some(Theme::dark()),
        ..req(src, Layout::Inline)
    });
    assert!(out.ok, "{:?}", out.diagnostics);
    let svg = &out.pages[0].svg;
    assert!(svg.contains("#e6edf3"), "fg missing");
    assert!(svg.contains("#4493f8"), "accent missing");
    // Unthemed: plain black text, the package still resolves.
    let plain = compile(&req(src, Layout::Inline));
    assert!(plain.ok, "{:?}", plain.diagnostics);
    assert!(!plain.pages[0].svg.contains("#e6edf3"));
}

#[test]
fn slides_package_reports_deck_and_notes() {
    setup();
    let src = "#import \"@theuth/slides:0.1.0\": *\n#show: slides.with(title: \"Deck\")\n\
               #slide(title: [One])[Body #note[say hi]]\n#slide[Two]";
    let out = compile(&req(src, Layout::Paged));
    assert!(out.ok, "{:?}", out.diagnostics);
    assert!(out.slides);
    assert_eq!(
        out.pages.len(),
        2,
        "title slide only via an explicit #title-slide()"
    );
    assert_eq!(
        out.notes,
        vec![Note {
            page: 0,
            text: "say hi".into()
        }]
    );
    assert!(!compile(&req("plain", Layout::Paged)).slides);

    // A document session reports the same flags.
    let (id, doc) = sessions().open(req(src, Layout::Paged), "deck".into());
    assert!(doc.slides && doc.notes.len() == 1, "{doc:?}");
    let plain = sessions().update(&id, "plain").unwrap();
    assert!(!plain.slides && plain.notes.is_empty());
    sessions().close(&id);
}

#[test]
fn virtual_files_and_inputs_are_visible() {
    setup();
    let mut r = req(
        "#let d = json(\"data.json\")\n#d.name #sys.inputs.who",
        Layout::Inline,
    );
    r.files.push(VirtualFile {
        path: "data.json".into(),
        text: Some(r#"{"name":"Ada"}"#.into()),
        base64: None,
    });
    r.inputs.insert("who".into(), "Grace".into());
    let out = compile(&r);
    assert!(out.ok, "{:?}", out.diagnostics);
}

#[test]
fn root_dir_serves_siblings_but_not_outside() {
    setup();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("part.typ"), "#let who = \"part\"").unwrap();
    let mut r = req("#import \"part.typ\": who\n#who", Layout::Paged);
    r.root = Some(dir.path().to_owned());
    assert!(compile(&r).ok);
    r.source = "#read(\"../../etc/passwd\")".into();
    let out = compile(&r);
    assert!(!out.ok);
    // No root: a relative import is a located error, not a disk read.
    let out = compile(&req("#import \"part.typ\": who", Layout::Paged));
    assert!(!out.ok);
    assert_eq!(out.diagnostics[0].line, 1);
}

#[test]
fn preview_package_from_cache_without_network() {
    setup();
    let out = compile(&req(
        "#import \"@preview/hello:0.1.0\": hello\n#hello[world]",
        Layout::Inline,
    ));
    assert!(out.ok, "{:?}", out.diagnostics);
    let miss = compile(&req("#import \"@preview/absent:9.9.9\": x", Layout::Inline));
    assert!(!miss.ok);
    assert!(
        miss.diagnostics[0].message.contains("downloads are off"),
        "{:?}",
        miss.diagnostics
    );
}

#[test]
fn second_compile_is_a_cache_hit() {
    setup();
    let r = req("= Cached\nSome text $x^2$", Layout::Inline);
    let t0 = Instant::now();
    let cold = compile(&r);
    let cold_ms = t0.elapsed().as_secs_f64() * 1e3;
    let t1 = Instant::now();
    let warm = compile(&r);
    let warm_ms = t1.elapsed().as_secs_f64() * 1e3;
    assert!(!cold.cached && warm.cached);
    assert_eq!(cold.pages, warm.pages);
    assert_eq!(cold.key, warm.key);
    assert!(
        warm_ms < cold_ms,
        "cold {cold_ms:.2} ms, warm {warm_ms:.2} ms"
    );
    eprintln!("timing: cold {cold_ms:.2} ms, cached {warm_ms:.3} ms");
}

#[test]
fn export_formats() {
    setup();
    let r = req("= A\n#pagebreak()\n= B", Layout::Paged);
    let pdf = export(&r, ExportFormat::Pdf, 1.0).unwrap();
    assert_eq!(pdf.len(), 1);
    assert!(pdf[0].starts_with(b"%PDF"));
    let png = export(&r, ExportFormat::Png, 1.0).unwrap();
    assert_eq!(png.len(), 2);
    assert!(png[0].starts_with(b"\x89PNG"));
    let svg = export(&r, ExportFormat::Svg, 1.0).unwrap();
    assert!(svg[1].starts_with(b"<svg"));
    let err = export(&req("#nope", Layout::Paged), ExportFormat::Pdf, 1.0).unwrap_err();
    assert!(err.to_string().contains("1:2"), "{err}");
}

#[test]
fn session_update_resends_only_changed_pages_and_jumps() {
    setup();
    let three = "= One\nalpha\n#pagebreak()\n= Two\nbeta\n#pagebreak()\n= Three\ngamma";
    let s = sessions();
    let (id, first) = s.open(req(three, Layout::Paged), "art".into());
    assert!(first.ok);
    assert_eq!(first.pages.len(), 3);
    assert!(first.pages.iter().all(|p| !p.svg.is_empty()));

    let edited = three.replace("gamma", "gamma delta");
    let t = Instant::now();
    let next = s.update(&id, &edited).unwrap();
    let update_ms = t.elapsed().as_secs_f64() * 1e3;
    eprintln!("timing: 3-page doc update {update_ms:.2} ms");
    assert!(next.ok);
    assert_eq!(next.pages[0].svg, "");
    assert_eq!(next.pages[1].svg, "");
    assert!(!next.pages[2].svg.is_empty());
    assert_eq!(next.pages[0].hash, first.pages[0].hash);

    // A failing edit keeps the session usable. (Hashes include source spans, so a full reparse
    // may resend unchanged pages; an incremental edit, above, does not.)
    let broken = s.update(&id, "#nope").unwrap();
    assert!(!broken.ok);
    assert_eq!(broken.diagnostics[0].line, 1);
    let back = s.update(&id, &edited).unwrap();
    assert!(back.ok);
    assert_eq!(back.pages.len(), 3);

    // Click on page 2's body text ("beta") → line 5.
    let hit = (0..40)
        .flat_map(|y| (0..20).map(move |x| (72.0 + f64::from(x) * 6.0, 60.0 + f64::from(y) * 5.0)))
        .find_map(|(x, y)| s.jump(&id, 1, x, y).unwrap());
    let (line, _col) = hit.expect("some click lands on text");
    assert!(line == 4 || line == 5, "line {line}");

    let pdf = s.export(&id, ExportFormat::Pdf, 1.0).unwrap();
    assert!(pdf[0].starts_with(b"%PDF"));
    assert_eq!(s.snapshot(&id).unwrap().1, "art");
    s.close(&id);
    assert!(s.update(&id, "x").is_err());
}

#[test]
fn picture_paints_the_theme_background_and_preview_reports_errors() {
    setup();
    let r = CompileRequest {
        theme: Some(Theme::dark()),
        ..req("$ a^2 + b^2 = c^2 $", Layout::Inline)
    };
    let pic = picture(&r, 1.0).unwrap();
    assert!(pic.png.starts_with(b"\x89PNG"));
    assert!(pic.width > 20 && pic.width < 300, "{}", pic.width);
    assert!(pic.svg.contains("#e6edf3"));
    assert_eq!(pic.pages, 1);
    assert!(picture(&req("#nope", Layout::Inline), 1.0).is_err());

    let p = preview(&req("= A\n#pagebreak()\n= B", Layout::Paged), 400.0);
    assert_eq!(p.pages, 2);
    assert!(
        p.png
            .is_some_and(|png| u32::from_be_bytes(png[20..24].try_into().unwrap()) <= 400)
    );
    let bad = preview(&req("ok\n#nope", Layout::Paged), 400.0);
    assert_eq!((bad.pages, bad.png.is_none()), (0, true));
    assert_eq!(bad.diagnostics[0].line, 2);
}

/// Live Typst Universe fetch into the cache (network): `TYPESET_TEST_NETWORK=1 cargo test -p
/// typeset -- --ignored live_universe_download`.
#[test]
#[ignore = "network"]
fn live_universe_download() {
    setup();
    let out = compile(&req(
        "#import \"@preview/example:0.1.0\"\nimported",
        Layout::Inline,
    ));
    assert!(out.ok, "{:?}", out.diagnostics);
    let cached = config()
        .package_dir()
        .unwrap()
        .join("preview/example/0.1.0/typst.toml");
    assert!(cached.is_file(), "{}", cached.display());
}

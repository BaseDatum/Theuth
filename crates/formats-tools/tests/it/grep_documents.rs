//! `grep`'s document mode with the format families registered: spreadsheet cells, SQLite rows, subtitle cues and
//! calendar events through `RegistryText`, next to grep's own readers, at the top level and inside archives.
#![cfg(all(
    feature = "formats-office",
    feature = "formats-misc",
    feature = "formats-media"
))]

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use tools::docsearch::{Extractor, fixtures};
use tools::fs::{Documents, grep_documents};

const SRT: &str = "1\n00:00:01,000 --> 00:00:02,000\nOpening line\n\n2\n00:01:02,500 --> 00:01:04,000\nthe needle in a subtitle\n";
const ICS: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:1\r\nSUMMARY:Kickoff\r\nDTSTART:20240101T100000Z\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:2\r\nSUMMARY:Review\r\nDESCRIPTION:bring the needle\r\nDTSTART:20240102T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

fn corpus(root: &Path) {
    fixtures::corpus(root).unwrap();
    let xlsx = fixtures::xlsx(&[("Summary", "A1", "Totals"), ("Budget", "C4", "needle cell")]);
    std::fs::write(root.join("budget.xlsx"), &xlsx).unwrap();
    {
        let conn = rusqlite::Connection::open(root.join("notes.sqlite")).unwrap();
        conn.execute_batch(
            "CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT);
             INSERT INTO notes (id, body) VALUES (1, 'first row'), (2, 'the needle row');",
        )
        .unwrap();
    }
    std::fs::write(root.join("movie.srt"), SRT).unwrap();
    std::fs::write(root.join("cal.ics"), ICS).unwrap();
    std::fs::write(
        root.join("quarter.zip"),
        fixtures::zip(&[("q3/budget.xlsx", &xlsx)]),
    )
    .unwrap();
}

fn extractor(cache: Option<&Path>) -> Extractor {
    let source = formats_tools::RegistryText::new(formats_tools::registry())
        .expect("text formats registered");
    Extractor::new(vec![Arc::new(source)], cache.map(Path::to_path_buf))
}

#[test]
fn family_formats_report_their_locations() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("corpus");
    std::fs::create_dir(&root).unwrap();
    corpus(&root);
    let cache = dir.path().join("cache");

    let started = Instant::now();
    let first = extractor(Some(&cache));
    let out = grep_documents(&root, "needle", Documents::Auto, &first).unwrap();
    let cold = started.elapsed();
    eprintln!("{out}");
    assert_eq!(
        out,
        [
            "analysis.ipynb:cell 2, line 1: print('needle')",
            "analysis.ipynb:cell 2, line 2: needle",
            "book.epub:chapter 2, line 3: the needle chapter",
            "budget.xlsx:Budget!C4: needle cell",
            "bundle.zip!inner/docs.tar.gz!deep/notes.txt:2: needle in a tar",
            "bundle.zip!inner/docs.tar.gz!deep/report.pdf:page 2, line 1: Results the needle is on page two",
            "cal.ics:event 2 \"Review\", line 3: DESCRIPTION: bring the needle",
            "deck.pptx:slide 3, line 2: needle on slide three",
            "inbox.mbox:message 2 \"Second\", line 10: a needle in mail",
            "memo.docx:5: a needle in Word",
            "movie.srt:00:01:02.500: the needle in a subtitle",
            "note.eml:11: the needle ships today.",
            "notes.sqlite:table notes, row 2: id=2 | body=the needle row",
            "quarter.zip!q3/budget.xlsx:Budget!C4: needle cell",
            "readme.txt:2: plain needle line",
            "report.pdf:page 2, line 1: Results the needle is on page two",
        ]
        .join("\n")
    );

    let started = Instant::now();
    let second = extractor(Some(&cache));
    assert_eq!(
        grep_documents(&root, "needle", Documents::Auto, &second).unwrap(),
        out
    );
    let warm = started.elapsed();
    let (cold_n, warm_n) = (first.counts(), second.counts());
    eprintln!("cold {cold:?} (extracted, hits) {cold_n:?}; warm {warm:?} {warm_n:?}");
    assert_eq!(warm_n.0, 0, "the repeat search extracts nothing");
    assert_eq!(
        warm_n.1,
        cold_n.0 - 2,
        "every top-level document is a hit (members ride with their archive)"
    );
}

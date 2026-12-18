//! The sqlite store over a real roster database (migration `0010_briefings.sql`).

use briefing::ports::BriefingStore as _;
use briefing::store::SqliteStore;
use briefing::{BriefingId, BriefingLogRow, BriefingState, BriefingStatus, BriefingSurface};

fn row(seq: u32, text: &str, validator: &str) -> BriefingLogRow {
    BriefingLogRow {
        seq,
        item: Some("att_1".into()),
        text: text.into(),
        refs: vec!["att_1.title".into()],
        model: None,
        validator: validator.into(),
        at_ms: 1_000 + u64::from(seq),
    }
}

#[tokio::test]
async fn briefings_and_lines_round_trip_and_orphan_lines_are_dropped() {
    let dir =
        std::env::temp_dir().join(format!("briefing-store-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = SqliteStore::open(&dir.join("roster.db")).await.unwrap();

    let mut s = BriefingState {
        id: BriefingId::new(),
        surface: BriefingSurface::Desktop,
        status: BriefingStatus::Running,
        started_ms: 1_000,
        cursor: 0,
        items: Vec::new(),
        said: Vec::new(),
        heard: Vec::new(),
        undo_until_ms: None,
        recap: None,
        push_to_talk: false,
    };
    store.save(&s, None).await.unwrap();
    store
        .append(
            &s.id,
            &[
                row(1, "Two need you.", "template"),
                row(0, "Hi.", "template"),
            ],
        )
        .await
        .unwrap();
    s.status = BriefingStatus::Done;
    store.save(&s, Some(2_000)).await.unwrap();
    store
        .append(&s.id, &[row(2, "Done.", "rejected:invented_name")])
        .await
        .unwrap();

    let log = store.log(&s.id).await.unwrap();
    assert_eq!(
        log.iter()
            .map(|r| (r.seq, r.text.as_str()))
            .collect::<Vec<_>>(),
        vec![(0, "Hi."), (1, "Two need you."), (2, "Done.")]
    );
    assert_eq!(log[2], row(2, "Done.", "rejected:invented_name"));

    // Lines for a briefing that was never saved are not written (no orphan rows).
    let ghost = BriefingId::new();
    store
        .append(&ghost, &[row(0, "ghost", "template")])
        .await
        .unwrap();
    assert!(store.log(&ghost).await.unwrap().is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

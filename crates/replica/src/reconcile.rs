//! Range-based set reconciliation for `theuth/records/2` using Negentropy.
//!
//! Instead of replaying an outbox or shipping a whole-state snapshot when a peer
//! falls behind, both sides build a Negentropy set over their current state:
//! - every `(table, pk, column)` shadow clock in `col_clock`, and
//! - every `(table, pk)` entry in `tombstone`.
//!
//! Each item's timestamp is `hlc.wall_ms` (clamped below `u64::MAX`, which
//! Negentropy reserves for its infinity bound) and its 32-byte ID is the SHA-256
//! of a canonical length-prefixed encoding of `(kind, table, pk, [column], hlc_text)`.
//!
//! Once the initiator learns `have` (local has, peer lacks) and `need` (peer
//! has, local lacks), both sides exchange repair chunks (`TAG_REPAIR`, bounded
//! to `<= 2_000` changes and `<= 4 MiB` per frame) concurrently so small stream
//! flow-control windows never deadlock. Whenever all of a row's local columns
//! are in the diff (so the receiver may lack the whole row or hold a tombstone),
//! the entire row is emitted atomically in one chunk so `NOT NULL` inserts never
//! fail on a partial row.

use std::collections::{BTreeMap, HashMap, HashSet};

use futures::{SinkExt as _, StreamExt as _};
use negentropy::{Id, Negentropy, NegentropyStorageVector};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use sqlx::Row as _;

use crate::engine::{Engine, quote};
use crate::store;
use crate::sync::{TAG_NEED_IDS, TAG_NEG_MSG, TAG_REPAIR, TAG_REPAIR_DONE, frame};
use crate::types::{ByteStream, Change, Hlc, PeerId};
use crate::value::Val;

/// Negentropy frame size limit (~512 KiB).
pub(crate) const NEG_FRAME_LIMIT: u64 = 512 * 1024;
/// Maximum number of `Change` items packed into a single `TAG_REPAIR` frame.
pub(crate) const REPAIR_CHUNK_MAX_CHANGES: usize = 2_000;
/// Target serialized byte ceiling per `TAG_REPAIR` frame (4 MiB).
pub(crate) const REPAIR_CHUNK_MAX_BYTES: usize = 4 * 1024 * 1024;
/// Maximum 32-byte item IDs per `TAG_NEED_IDS` frame (~256 KiB).
const NEED_IDS_CHUNK_MAX: usize = 8_000;
/// Maximum primary keys fetched per batched SQL query while resolving repair IDs.
const RESOLVE_PK_BATCH: usize = 200;

const KIND_TOMBSTONE: u8 = 0x00;
const KIND_COLUMN: u8 = 0x01;

pub(crate) type FrameSink = futures::stream::SplitSink<
    tokio_util::codec::Framed<Box<dyn ByteStream>, tokio_util::codec::LengthDelimitedCodec>,
    bytes::Bytes,
>;
pub(crate) type FrameStream = futures::stream::SplitStream<
    tokio_util::codec::Framed<Box<dyn ByteStream>, tokio_util::codec::LengthDelimitedCodec>,
>;

/// Initiator → responder: IDs the initiator learned it lacks from Negentropy.
#[derive(Serialize, Deserialize)]
pub(crate) struct NeedIds {
    pub(crate) ids: Vec<[u8; 32]>,
    pub(crate) done: bool,
}

/// Either direction: a bounded chunk of repair changes (not an origin/seq batch).
#[derive(Serialize, Deserialize)]
pub(crate) struct RepairChunk {
    pub(crate) changes: Vec<Change>,
}

/// Summary of one reconciliation pass, for logging and tests.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ReconcileSummary {
    pub(crate) sent: u64,
    pub(crate) received: u64,
}

/// What a 32-byte Negentropy ID maps back to in local state.
#[derive(Clone, Debug)]
pub(crate) enum ItemRef {
    Column {
        table: String,
        pk: String,
        column: String,
    },
    Tombstone {
        table: String,
        pk: String,
    },
}

/// Snapshot of local replicated state for one reconciliation session.
pub(crate) struct ReconcileState {
    pub(crate) storage: NegentropyStorageVector,
    pub(crate) items: HashMap<[u8; 32], ItemRef>,
    /// `(table, pk)` → how many `col_clock` entries we held for that row.
    pub(crate) row_col_counts: HashMap<(String, String), usize>,
}

fn push_len_prefixed(hasher: &mut Sha256, s: &str) {
    hasher.update((s.len() as u32).to_be_bytes());
    hasher.update(s.as_bytes());
}

/// Canonical 32-byte Negentropy item ID for a `(table, pk, column, hlc)` shadow clock.
pub(crate) fn item_id_column(table: &str, pk: &str, column: &str, hlc_text: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update([KIND_COLUMN]);
    push_len_prefixed(&mut h, table);
    push_len_prefixed(&mut h, pk);
    push_len_prefixed(&mut h, column);
    push_len_prefixed(&mut h, hlc_text);
    let digest = h.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Canonical 32-byte Negentropy item ID for a `(table, pk, hlc)` tombstone.
pub(crate) fn item_id_tombstone(table: &str, pk: &str, hlc_text: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update([KIND_TOMBSTONE]);
    push_len_prefixed(&mut h, table);
    push_len_prefixed(&mut h, pk);
    push_len_prefixed(&mut h, hlc_text);
    let digest = h.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Flush pending local `_replica_log` entries for every attached table and
/// build the sealed Negentropy storage over `col_clock` + `tombstone`.
pub(crate) async fn build_state(engine: &Engine) -> anyhow::Result<ReconcileState> {
    // Drain capture logs first so local writes are reflected in col_clock/tombstone.
    let attached: Vec<(String, sqlx::SqlitePool)> = engine
        .tables
        .lock()
        .iter()
        .map(|(t, a)| (t.clone(), a.pool.clone()))
        .collect();
    for (table, pool) in attached {
        let tbl = [table];
        while engine.capture(&pool, &tbl).await?.is_some() {}
    }

    // Prune orphaned `col_clock` entries whose PK is absent from the live
    // attached table (and has no tombstone) before building the Negentropy set
    // so missing rows are detected and repaired by the peer.
    engine.prune_orphan_col_clocks_for_attached().await?;

    // 254 P5: a table still settling (`attach_deferred`) is left out like an unattached one.
    let attached_names: HashSet<String> = engine
        .tables
        .lock()
        .iter()
        .filter(|(_, a)| a.settled.load(std::sync::atomic::Ordering::Relaxed))
        .map(|(t, _)| t.clone())
        .collect();

    let mut tx = engine.store.pool().begin().await?;
    let col_rows = store::all_col_clocks(&mut tx).await?;
    let tomb_rows = store::all_tombstones(&mut tx).await?;
    tx.commit().await?;

    let cap = col_rows.len() + tomb_rows.len();
    let mut storage = NegentropyStorageVector::with_capacity(cap);
    let mut items = HashMap::with_capacity(cap);
    let mut row_col_counts: HashMap<(String, String), usize> = HashMap::new();

    for (table, pk, column, hlc_text) in col_rows {
        if !attached_names.contains(&table) {
            continue;
        }
        let Some(hlc) = Hlc::parse(&hlc_text) else {
            continue;
        };
        let canonical = hlc.to_text();
        let id = item_id_column(&table, &pk, &column, &canonical);
        let ts = hlc.wall_ms.min(u64::MAX - 1);
        storage
            .insert(ts, Id::from_byte_array(id))
            .map_err(|e| anyhow::anyhow!("negentropy insert col: {e}"))?;
        *row_col_counts
            .entry((table.clone(), pk.clone()))
            .or_insert(0) += 1;
        items.insert(id, ItemRef::Column { table, pk, column });
    }

    for (table, pk, hlc_text) in tomb_rows {
        if !attached_names.contains(&table) {
            continue;
        }
        let Some(hlc) = Hlc::parse(&hlc_text) else {
            continue;
        };
        let canonical = hlc.to_text();
        let id = item_id_tombstone(&table, &pk, &canonical);
        let ts = hlc.wall_ms.min(u64::MAX - 1);
        storage
            .insert(ts, Id::from_byte_array(id))
            .map_err(|e| anyhow::anyhow!("negentropy insert tombstone: {e}"))?;
        items.insert(id, ItemRef::Tombstone { table, pk });
    }

    storage
        .seal()
        .map_err(|e| anyhow::anyhow!("negentropy seal: {e}"))?;

    Ok(ReconcileState {
        storage,
        items,
        row_col_counts,
    })
}

/// Clocks received from the peer during this reconciliation pass, used to skip
/// sending back items we already learned the peer holds with a newer or equal clock.
#[derive(Default)]
struct ReceivedClocks {
    /// `(table, pk, column)` → newest HLC received from peer.
    cols: HashMap<(String, String, String), Hlc>,
    /// `(table, pk)` → newest live column HLC received from peer for that row.
    row_max_col: HashMap<(String, String), Hlc>,
    /// `(table, pk)` → newest tombstone HLC received from peer.
    tombs: HashMap<(String, String), Hlc>,
}

impl ReceivedClocks {
    fn record(&mut self, changes: &[Change]) {
        for c in changes {
            if c.deleted {
                self.tombs
                    .entry((c.table.clone(), c.pk.clone()))
                    .and_modify(|cur| {
                        if c.hlc > *cur {
                            *cur = c.hlc.clone();
                        }
                    })
                    .or_insert_with(|| c.hlc.clone());
            } else if let Some(col) = &c.column {
                self.cols
                    .entry((c.table.clone(), c.pk.clone(), col.clone()))
                    .and_modify(|cur| {
                        if c.hlc > *cur {
                            *cur = c.hlc.clone();
                        }
                    })
                    .or_insert_with(|| c.hlc.clone());
                self.row_max_col
                    .entry((c.table.clone(), c.pk.clone()))
                    .and_modify(|cur| {
                        if c.hlc > *cur {
                            *cur = c.hlc.clone();
                        }
                    })
                    .or_insert_with(|| c.hlc.clone());
            }
        }
    }

    fn peer_beats_tombstone(&self, table: &str, pk: &str, hlc: &Hlc) -> bool {
        let key = (table.to_owned(), pk.to_owned());
        if self.tombs.get(&key).is_some_and(|t| t >= hlc) {
            return true;
        }
        self.row_max_col.get(&key).is_some_and(|c| c > hlc)
    }

    fn peer_beats_column(&self, table: &str, pk: &str, col: &str, hlc: &Hlc) -> bool {
        if self.peer_beats_column_tombstone(table, pk, hlc) {
            return true;
        }
        self.cols
            .get(&(table.to_owned(), pk.to_owned(), col.to_owned()))
            .is_some_and(|c| c >= hlc)
    }

    fn peer_beats_column_tombstone(&self, table: &str, pk: &str, hlc: &Hlc) -> bool {
        self.tombs
            .get(&(table.to_owned(), pk.to_owned()))
            .is_some_and(|t| t >= hlc)
    }
}

/// Run one full range-based set reconciliation + bidirectional repair exchange
/// over an established `theuth/records/2` stream.
pub(crate) async fn reconcile_stream(
    engine: &Engine,
    remote: &PeerId,
    is_initiator: bool,
    sink: &mut FrameSink,
    inbound: &mut FrameStream,
) -> anyhow::Result<ReconcileSummary> {
    let state = build_state(engine).await?;
    let received_clocks = Mutex::new(ReceivedClocks::default());

    let (sent, received) = if is_initiator {
        let mut neg = Negentropy::borrowed(&state.storage, NEG_FRAME_LIMIT)
            .map_err(|e| anyhow::anyhow!("negentropy init: {e}"))?;
        let mut msg = neg
            .initiate()
            .map_err(|e| anyhow::anyhow!("negentropy initiate: {e}"))?;
        let mut have_ids: Vec<[u8; 32]> = Vec::new();
        let mut need_ids: Vec<[u8; 32]> = Vec::new();

        loop {
            sink.send(frame(TAG_NEG_MSG, &msg)).await?;
            let resp = inbound
                .next()
                .await
                .ok_or_else(|| anyhow::anyhow!("closed during negentropy"))??;
            anyhow::ensure!(
                resp.first() == Some(&TAG_NEG_MSG),
                "expected TAG_NEG_MSG during reconciliation, got {:?}",
                resp.first()
            );
            let mut round_have = Vec::new();
            let mut round_need = Vec::new();
            let next = neg
                .reconcile_with_ids(&resp[1..], &mut round_have, &mut round_need)
                .map_err(|e| anyhow::anyhow!("negentropy reconcile_with_ids: {e}"))?;
            have_ids.extend(round_have.into_iter().map(Id::to_bytes));
            need_ids.extend(round_need.into_iter().map(Id::to_bytes));
            match next {
                Some(m) => msg = m,
                None => break,
            }
        }

        // Run repair writer and reader concurrently so bidirectional transfers
        // never deadlock on small flow-control windows.
        let writer = async {
            if need_ids.is_empty() {
                let msg = NeedIds {
                    ids: Vec::new(),
                    done: true,
                };
                sink.send(frame(TAG_NEED_IDS, &postcard::to_allocvec(&msg)?))
                    .await?;
            } else {
                let total = need_ids.len().div_ceil(NEED_IDS_CHUNK_MAX);
                for (idx, chunk) in need_ids.chunks(NEED_IDS_CHUNK_MAX).enumerate() {
                    let msg = NeedIds {
                        ids: chunk.to_vec(),
                        done: idx + 1 == total,
                    };
                    sink.send(frame(TAG_NEED_IDS, &postcard::to_allocvec(&msg)?))
                        .await?;
                }
            }
            let sent =
                send_repair_for_ids(engine, &state, &have_ids, &received_clocks, sink).await?;
            sink.send(frame(TAG_REPAIR_DONE, &[])).await?;
            Ok::<u64, anyhow::Error>(sent)
        };

        let reader = async {
            let mut received = 0u64;
            while let Some(item) = inbound.next().await {
                let bytes = item?;
                match bytes.first() {
                    Some(&TAG_REPAIR) => {
                        let chunk: RepairChunk = postcard::from_bytes(&bytes[1..])?;
                        received += chunk.changes.len() as u64;
                        received_clocks.lock().record(&chunk.changes);
                        engine.count_reconciled_received(&chunk.changes);
                        engine
                            .apply_repair_from(&chunk.changes, Some(remote))
                            .await?;
                    }
                    Some(&TAG_REPAIR_DONE) => return Ok::<u64, anyhow::Error>(received),
                    other => {
                        anyhow::bail!("unexpected frame tag {other:?} during repair (initiator)")
                    }
                }
            }
            anyhow::bail!("stream closed before TAG_REPAIR_DONE")
        };

        tokio::try_join!(writer, reader)?
    } else {
        let mut neg = Negentropy::borrowed(&state.storage, NEG_FRAME_LIMIT)
            .map_err(|e| anyhow::anyhow!("negentropy init: {e}"))?;
        let first_need: NeedIds = loop {
            let req = inbound
                .next()
                .await
                .ok_or_else(|| anyhow::anyhow!("closed during negentropy"))??;
            match req.first() {
                Some(&TAG_NEG_MSG) => {
                    let resp = neg
                        .reconcile(&req[1..])
                        .map_err(|e| anyhow::anyhow!("negentropy reconcile: {e}"))?;
                    sink.send(frame(TAG_NEG_MSG, &resp)).await?;
                }
                Some(&TAG_NEED_IDS) => break postcard::from_bytes(&req[1..])?,
                other => {
                    anyhow::bail!("unexpected frame tag {other:?} during negentropy (responder)")
                }
            }
        };

        let (need_tx, need_rx) = tokio::sync::oneshot::channel::<Vec<[u8; 32]>>();
        let mut need_tx = Some(need_tx);
        let mut collected_need = first_need.ids;
        let mut need_done = first_need.done;
        if need_done && let Some(tx) = need_tx.take() {
            let _ = tx.send(std::mem::take(&mut collected_need));
        }

        let reader = async {
            let mut received = 0u64;
            let mut repair_done = false;
            while !(need_done && repair_done) {
                let bytes = inbound
                    .next()
                    .await
                    .ok_or_else(|| anyhow::anyhow!("stream closed before repair finished"))??;
                match bytes.first() {
                    Some(&TAG_NEED_IDS) => {
                        let msg: NeedIds = postcard::from_bytes(&bytes[1..])?;
                        collected_need.extend(msg.ids);
                        if msg.done {
                            need_done = true;
                            if let Some(tx) = need_tx.take() {
                                let _ = tx.send(std::mem::take(&mut collected_need));
                            }
                        }
                    }
                    Some(&TAG_REPAIR) => {
                        let chunk: RepairChunk = postcard::from_bytes(&bytes[1..])?;
                        received += chunk.changes.len() as u64;
                        received_clocks.lock().record(&chunk.changes);
                        engine.count_reconciled_received(&chunk.changes);
                        engine
                            .apply_repair_from(&chunk.changes, Some(remote))
                            .await?;
                    }
                    Some(&TAG_REPAIR_DONE) => {
                        repair_done = true;
                    }
                    other => {
                        anyhow::bail!("unexpected frame tag {other:?} during repair (responder)")
                    }
                }
            }
            Ok::<u64, anyhow::Error>(received)
        };

        let writer = async {
            let need_ids = need_rx
                .await
                .map_err(|_| anyhow::anyhow!("need_ids channel closed"))?;
            let sent =
                send_repair_for_ids(engine, &state, &need_ids, &received_clocks, sink).await?;
            sink.send(frame(TAG_REPAIR_DONE, &[])).await?;
            Ok::<u64, anyhow::Error>(sent)
        };

        let (received, sent) = tokio::try_join!(reader, writer)?;
        (sent, received)
    };

    tracing::debug!("replica: reconciled with {remote} (sent={sent}, received={received})");
    Ok(ReconcileSummary { sent, received })
}

#[derive(Default)]
struct RowRequest {
    tombstone: bool,
    columns: HashSet<String>,
}

fn estimate_change_bytes(c: &Change) -> usize {
    c.table.len()
        + c.pk.len()
        + c.column.as_ref().map_or(0, String::len)
        + c.value.as_ref().map_or(0, Vec::len)
        + c.hlc.origin.0.len()
        + 48
}

/// Resolve `ids` against the current database state (current values + current
/// clocks/tombstones) and stream them as bounded `TAG_REPAIR` chunks.
async fn send_repair_for_ids(
    engine: &Engine,
    state: &ReconcileState,
    ids: &[[u8; 32]],
    received_clocks: &Mutex<ReceivedClocks>,
    sink: &mut FrameSink,
) -> anyhow::Result<u64> {
    if ids.is_empty() {
        return Ok(0);
    }

    let mut by_table: BTreeMap<String, BTreeMap<String, RowRequest>> = BTreeMap::new();
    for id in ids {
        let Some(item) = state.items.get(id) else {
            continue;
        };
        match item {
            ItemRef::Column { table, pk, column } => {
                by_table
                    .entry(table.clone())
                    .or_default()
                    .entry(pk.clone())
                    .or_default()
                    .columns
                    .insert(column.clone());
            }
            ItemRef::Tombstone { table, pk } => {
                by_table
                    .entry(table.clone())
                    .or_default()
                    .entry(pk.clone())
                    .or_default()
                    .tombstone = true;
            }
        }
    }

    let mut total_sent = 0u64;
    let mut chunk: Vec<Change> = Vec::new();
    let mut chunk_bytes = 0usize;

    let mut book_conn = engine.store.pool().acquire().await?;

    for (table, pk_map) in by_table {
        let table_merges = engine.column_merges_for(&table);
        let pks: Vec<String> = pk_map.keys().cloned().collect();
        let total_pk_batches = pks.len().div_ceil(RESOLVE_PK_BATCH);

        for (batch_idx, pk_batch) in pks.chunks(RESOLVE_PK_BATCH).enumerate() {
            let marks = vec!["?"; pk_batch.len()].join(", ");

            // 1. Current tombstones for this pk batch.
            let tomb_sql =
                format!("SELECT pk, hlc FROM tombstone WHERE table_name = ? AND pk IN ({marks})");
            let mut tomb_q = sqlx::query(sqlx::AssertSqlSafe(tomb_sql)).bind(&table);
            for pk in pk_batch {
                tomb_q = tomb_q.bind(pk);
            }
            let tomb_rows = tomb_q.fetch_all(&mut *book_conn).await?;
            let mut tombs_by_pk: HashMap<String, Hlc> = HashMap::with_capacity(tomb_rows.len());
            for r in tomb_rows {
                let pk: String = r.get(0);
                if let Some(hlc) = Hlc::parse(r.get::<&str, _>(1)) {
                    tombs_by_pk.insert(pk, hlc);
                }
            }

            // 2. Current shadow clocks for this pk batch.
            let clock_sql = format!(
                "SELECT pk, column_name, hlc FROM col_clock WHERE table_name = ? AND pk IN ({marks})"
            );
            let mut clock_q = sqlx::query(sqlx::AssertSqlSafe(clock_sql)).bind(&table);
            for pk in pk_batch {
                clock_q = clock_q.bind(pk);
            }
            let clock_rows = clock_q.fetch_all(&mut *book_conn).await?;
            let mut clocks_by_pk: HashMap<String, HashMap<String, Hlc>> =
                HashMap::with_capacity(pk_batch.len());
            for r in clock_rows {
                let pk: String = r.get(0);
                let col: String = r.get(1);
                if let Some(hlc) = Hlc::parse(r.get::<&str, _>(2)) {
                    clocks_by_pk.entry(pk).or_default().insert(col, hlc);
                }
            }

            // Emit tombstones for currently deleted rows; collect live pks to read.
            let mut live_pks: Vec<&str> = Vec::new();
            for pk in pk_batch {
                if let Some(tomb_hlc) = tombs_by_pk.get(pk) {
                    let beaten = received_clocks
                        .lock()
                        .peer_beats_tombstone(&table, pk, tomb_hlc);
                    if !beaten {
                        let row_changes = vec![Change {
                            table: table.clone(),
                            pk: pk.clone(),
                            column: None,
                            value: None,
                            hlc: tomb_hlc.clone(),
                            deleted: true,
                        }];
                        flush_if_needed(
                            engine,
                            sink,
                            &mut chunk,
                            &mut chunk_bytes,
                            &row_changes,
                            &mut total_sent,
                        )
                        .await?;
                        chunk_bytes += row_changes.iter().map(estimate_change_bytes).sum::<usize>();
                        chunk.extend(row_changes);
                    }
                } else {
                    live_pks.push(pk.as_str());
                }
            }

            // 3. Fetch live rows from the attached table pool (if attached).
            let attached = if live_pks.is_empty() {
                None
            } else {
                engine.tables.lock().get(&table).cloned()
            };
            if let Some(attached) = attached
                && !attached.info.columns.is_empty()
            {
                let live_marks = vec!["?"; live_pks.len()].join(", ");
                let pk_col = quote(&attached.info.pk);
                let tbl = quote(&table);
                let cols = attached
                    .info
                    .columns
                    .iter()
                    .map(|c| quote(c))
                    .collect::<Vec<_>>()
                    .join(", ");
                let row_sql = format!(
                    "SELECT CAST({pk_col} AS TEXT), {cols} FROM {tbl} WHERE {pk_col} IN ({live_marks})"
                );
                let mut row_q = sqlx::query(sqlx::AssertSqlSafe(row_sql));
                for pk in &live_pks {
                    row_q = row_q.bind(*pk);
                }
                let rows = row_q.fetch_all(&attached.pool).await?;
                let unclocked = Hlc::stand_in();

                for row in rows {
                    let pk: String = row.get(0);
                    let Some(req) = pk_map.get(&pk) else {
                        continue;
                    };
                    let cur_clocks = clocks_by_pk.get(&pk);
                    let total_local_cols = state
                        .row_col_counts
                        .get(&(table.clone(), pk.clone()))
                        .copied()
                        .unwrap_or(0);
                    // If every local column of this row differed (or the diff asked for a
                    // tombstone that was since resurrected), the peer may lack the whole row:
                    // emit every column of the row atomically so NOT NULL inserts succeed.
                    let send_whole_row = req.columns.len() >= total_local_cols
                        || total_local_cols == 0
                        || req.tombstone;

                    let mut row_changes = Vec::new();
                    {
                        let recv = received_clocks.lock();
                        if send_whole_row {
                            let mut any_needed = false;
                            for (i, col) in attached.info.columns.iter().enumerate() {
                                let hlc = cur_clocks
                                    .and_then(|m| m.get(col))
                                    .unwrap_or(&unclocked)
                                    .clone();
                                let beaten = if table_merges.contains_key(col) {
                                    recv.peer_beats_column_tombstone(&table, &pk, &hlc)
                                } else {
                                    recv.peer_beats_column(&table, &pk, col, &hlc)
                                };
                                if !beaten {
                                    any_needed = true;
                                }
                                let value = Val::from_row(&row, i + 1)?.encode();
                                row_changes.push(Change {
                                    table: table.clone(),
                                    pk: pk.clone(),
                                    column: Some(col.clone()),
                                    value,
                                    hlc,
                                    deleted: false,
                                });
                            }
                            if !any_needed {
                                row_changes.clear();
                            }
                        } else {
                            let mut extra_ctx: HashSet<&str> = HashSet::new();
                            for col in &req.columns {
                                if let Some(policy) = table_merges.get(col) {
                                    extra_ctx.extend(policy.context_columns().iter().copied());
                                }
                            }
                            for (i, col) in attached.info.columns.iter().enumerate() {
                                let requested = req.columns.contains(col);
                                let is_ctx = extra_ctx.contains(col.as_str());
                                if !requested && !is_ctx {
                                    continue;
                                }
                                let hlc = cur_clocks
                                    .and_then(|m| m.get(col))
                                    .unwrap_or(&unclocked)
                                    .clone();
                                let beaten = if table_merges.contains_key(col) {
                                    recv.peer_beats_column_tombstone(&table, &pk, &hlc)
                                } else if is_ctx && !requested {
                                    false
                                } else {
                                    recv.peer_beats_column(&table, &pk, col, &hlc)
                                };
                                if beaten {
                                    continue;
                                }
                                let value = Val::from_row(&row, i + 1)?.encode();
                                row_changes.push(Change {
                                    table: table.clone(),
                                    pk: pk.clone(),
                                    column: Some(col.clone()),
                                    value,
                                    hlc,
                                    deleted: false,
                                });
                            }
                        }
                    }

                    if !row_changes.is_empty() {
                        flush_if_needed(
                            engine,
                            sink,
                            &mut chunk,
                            &mut chunk_bytes,
                            &row_changes,
                            &mut total_sent,
                        )
                        .await?;
                        chunk_bytes += row_changes.iter().map(estimate_change_bytes).sum::<usize>();
                        chunk.extend(row_changes);
                    }
                }
            }

            if batch_idx + 1 < total_pk_batches {
                tokio::task::yield_now().await;
            }
        }
    }

    if !chunk.is_empty() {
        send_chunk(engine, sink, &mut chunk, &mut chunk_bytes, &mut total_sent).await?;
    }

    Ok(total_sent)
}

async fn flush_if_needed(
    engine: &Engine,
    sink: &mut FrameSink,
    chunk: &mut Vec<Change>,
    chunk_bytes: &mut usize,
    next_row: &[Change],
    total_sent: &mut u64,
) -> anyhow::Result<()> {
    if chunk.is_empty() {
        return Ok(());
    }
    let next_bytes: usize = next_row.iter().map(estimate_change_bytes).sum();
    if chunk.len() + next_row.len() > REPAIR_CHUNK_MAX_CHANGES
        || *chunk_bytes + next_bytes > REPAIR_CHUNK_MAX_BYTES
    {
        send_chunk(engine, sink, chunk, chunk_bytes, total_sent).await?;
    }
    Ok(())
}

async fn send_chunk(
    engine: &Engine,
    sink: &mut FrameSink,
    chunk: &mut Vec<Change>,
    chunk_bytes: &mut usize,
    total_sent: &mut u64,
) -> anyhow::Result<()> {
    let changes = std::mem::take(chunk);
    *chunk_bytes = 0;
    *total_sent += changes.len() as u64;
    engine.count_reconciled_sent(&changes);
    let payload = postcard::to_allocvec(&RepairChunk { changes })?;
    sink.send(frame(TAG_REPAIR, &payload)).await?;
    Ok(())
}

/// Stream an arbitrary set of repair changes over `sink` as bounded `TAG_REPAIR`
/// chunks, keeping all changes of each `(table, pk)` atomic in one chunk so
/// `NOT NULL` inserts never split across frames.
pub(crate) async fn send_repair_changes(
    engine: &Engine,
    sink: &mut FrameSink,
    changes: Vec<Change>,
) -> anyhow::Result<u64> {
    if changes.is_empty() {
        return Ok(0);
    }
    let mut by_row: BTreeMap<(String, String), Vec<Change>> = BTreeMap::new();
    for c in changes {
        by_row
            .entry((c.table.clone(), c.pk.clone()))
            .or_default()
            .push(c);
    }
    let mut chunk: Vec<Change> = Vec::new();
    let mut chunk_bytes = 0usize;
    let mut total_sent = 0u64;
    for row_changes in by_row.into_values() {
        flush_if_needed(
            engine,
            sink,
            &mut chunk,
            &mut chunk_bytes,
            &row_changes,
            &mut total_sent,
        )
        .await?;
        chunk_bytes += row_changes.iter().map(estimate_change_bytes).sum::<usize>();
        chunk.extend(row_changes);
    }
    if !chunk.is_empty() {
        send_chunk(engine, sink, &mut chunk, &mut chunk_bytes, &mut total_sent).await?;
    }
    Ok(total_sent)
}

/// Collect all live rows (with their current `col_clock` or `Hlc::stand_in()`)
/// and tombstones for `tables` so newly attached tables can be pushed as
/// `TAG_REPAIR` to already-connected `theuth/records/2` peers.
pub(crate) async fn collect_table_repair(
    engine: &Engine,
    tables: &[String],
) -> anyhow::Result<Vec<Change>> {
    let mut changes = Vec::new();
    let mut book_conn = engine.store.pool().acquire().await?;
    let unclocked = Hlc::stand_in();

    for table in tables {
        let attached = engine.tables.lock().get(table).cloned();
        let Some(attached) = attached else {
            continue;
        };
        if !attached.info.columns.is_empty() {
            let pk_col = quote(&attached.info.pk);
            let tbl = quote(table);
            let cols = attached
                .info
                .columns
                .iter()
                .map(|c| quote(c))
                .collect::<Vec<_>>()
                .join(", ");
            let pks: Vec<(String,)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT CAST({pk_col} AS TEXT) FROM {tbl}"
            )))
            .fetch_all(&attached.pool)
            .await?;
            let total_chunks = pks.len().div_ceil(RESOLVE_PK_BATCH);
            for (chunk_idx, chunk) in pks.chunks(RESOLVE_PK_BATCH).enumerate() {
                let marks = vec!["?"; chunk.len()].join(", ");
                let row_sql = format!(
                    "SELECT CAST({pk_col} AS TEXT), {cols} FROM {tbl} WHERE {pk_col} IN ({marks})"
                );
                let mut row_q = sqlx::query(sqlx::AssertSqlSafe(row_sql));
                for (pk,) in chunk {
                    row_q = row_q.bind(pk);
                }
                let rows = row_q.fetch_all(&attached.pool).await?;

                let clock_sql = format!(
                    "SELECT pk, column_name, hlc FROM col_clock WHERE table_name = ? AND pk IN ({marks})"
                );
                let mut clock_q = sqlx::query(sqlx::AssertSqlSafe(clock_sql)).bind(table);
                for (pk,) in chunk {
                    clock_q = clock_q.bind(pk);
                }
                let clock_rows = clock_q.fetch_all(&mut *book_conn).await?;
                let mut clocks_by_pk: HashMap<String, HashMap<String, Hlc>> =
                    HashMap::with_capacity(chunk.len());
                for r in clock_rows {
                    let pk: String = r.get(0);
                    let col: String = r.get(1);
                    if let Some(hlc) = Hlc::parse(r.get::<&str, _>(2)) {
                        clocks_by_pk.entry(pk).or_default().insert(col, hlc);
                    }
                }

                for row in rows {
                    let pk: String = row.get(0);
                    let clocks = clocks_by_pk.get(&pk);
                    for (i, col) in attached.info.columns.iter().enumerate() {
                        let hlc = clocks
                            .and_then(|m| m.get(col))
                            .unwrap_or(&unclocked)
                            .clone();
                        let value = Val::from_row(&row, i + 1)?.encode();
                        changes.push(Change {
                            table: table.clone(),
                            pk: pk.clone(),
                            column: Some(col.clone()),
                            value,
                            hlc,
                            deleted: false,
                        });
                    }
                }
                if chunk_idx + 1 < total_chunks {
                    tokio::task::yield_now().await;
                }
            }
        }

        let tombs: Vec<(String, String)> =
            sqlx::query_as("SELECT pk, hlc FROM tombstone WHERE table_name = ?")
                .bind(table)
                .fetch_all(&mut *book_conn)
                .await?;
        for (pk, hlc_text) in tombs {
            let Some(hlc) = Hlc::parse(&hlc_text) else {
                continue;
            };
            changes.push(Change {
                table: table.clone(),
                pk,
                column: None,
                value: None,
                hlc,
                deleted: true,
            });
        }
    }

    Ok(changes)
}

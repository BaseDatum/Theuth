//! Wire types of `theuth/sessions/1` (68 §6). Framing as the record replica:
//! `LengthDelimitedCodec` frames of one tag byte + postcard (`Msg` is the
//! postcard payload; the tag is [`Msg::tag`]). Every id is a mesh `EngineId`
//! in text form ([`PeerId`]).

use bytes::{Bytes, BytesMut};
use replica::PeerId;
use serde::{Deserialize, Serialize};

/// Largest frame either side accepts (a snapshot table or one epoch head).
pub const MAX_FRAME: usize = 64 * 1024 * 1024;

/// Maximum wire frame size when both peers advertise [`CAP_ROW_CHUNKS`]:
/// every [`Msg::Log`] batch and every [`Msg::LogChunk`] frame stays at or
/// below this bound (1 MiB) so no large changeset ever stalls a slow link or
/// starves interleaved acks.
pub const FRAME_CAP: usize = 1024 * 1024;

/// Capability bit in [`Msg::Hello::caps`]: peer understands chunked,
/// resumable snapshots ([`Msg::SnapshotChunk`] / [`Msg::SnapshotAck`]) and
/// persists resume cursors across stream drops.
pub const CAP_CHUNKED_SNAPSHOT: u32 = 1 << 0;

/// Capability bit in [`Msg::Hello::caps`]: peer caps [`Msg::Log`] batches at
/// [`FRAME_CAP`] and understands chunked log rows ([`Msg::LogChunk`]).
pub const CAP_ROW_CHUNKS: u32 = 1 << 1;

/// Durable resume position for a chunked snapshot of one `origin`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotCursor {
    /// Non-zero random identifier of this chunked snapshot run. A new
    /// `snapshot_id` tells the receiver a fresh run started so any prior
    /// fenced-session set is cleared.
    pub snapshot_id: u64,
    /// Origin's log head (`S0`) captured when this chunked snapshot began.
    /// When the final chunk applies, the receiver moves
    /// `session_cursors(origin, '')` to `max(existing, start_seq)` and the
    /// sender replays log rows after `start_seq`.
    pub start_seq: u64,
    /// Highest `main.sessions.rowid` shipped during table 0 (`sessions`).
    /// Child tables (`table_idx > 0`) filter to sessions with
    /// `rowid <= sessions_max_rowid` so sessions created after table 0 arrive
    /// in commit order via post-snapshot log replay from `start_seq`.
    pub sessions_max_rowid: i64,
    /// Next table index into `agent::store::ATTACHED` (`0..=ATTACHED.len()`).
    pub table_idx: u16,
    /// Last `rowid` already shipped in `ATTACHED[table_idx]` (`0` at table start).
    pub last_rowid: i64,
}

/// One `session_log` row as shipped: `agent::store::LogRow` without the
/// local `orphaned` flag (orphans never ship).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogRow {
    /// Origin's log position.
    pub seq: u64,
    /// Session every row of `changeset` belongs to.
    pub session_id: String,
    /// The session's epoch when written; the fence compares against it.
    pub epoch: u32,
    /// `sqlite3session` changeset.
    pub changeset: Vec<u8>,
    /// Origin's HLC ([`replica::Hlc::to_text`]).
    pub hlc: String,
}

impl From<agent::store::LogRow> for LogRow {
    fn from(r: agent::store::LogRow) -> Self {
        Self {
            seq: u64::try_from(r.seq).unwrap_or_default(),
            session_id: r.session_id,
            epoch: u32::try_from(r.epoch).unwrap_or_default(),
            changeset: r.changeset,
            hlc: r.hlc,
        }
    }
}

/// Every message on a `theuth/sessions/1` stream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Msg {
    /// First frame each way: the sender's cursors (highest seq applied per origin).
    ///
    /// 183 R1 (E-M3): `schema` is the sender's agent schema version
    /// (`Store::schema_version`), `None` from a pre-183 peer. Wire shape: it
    /// is **not** part of the serde encoding (`#[serde(skip)]`, so the
    /// postcard body is byte-identical to the pre-183 `Hello`); [`Msg::encode`]
    /// appends it as one trailing postcard `u32` and [`Msg::decode`] reads it
    /// back when there are bytes left. Old → new: no trailer, `None`. New →
    /// old: `postcard::from_bytes` stops after the last field it knows and
    /// ignores the rest of the frame (it has no end-of-input check; the
    /// codec delimits frames), so the old decoder sees the same `Hello`.
    /// `#[serde(default)]` could not do this: postcard errors at end of
    /// input instead of reporting the field missing.
    Hello {
        /// `(origin, seq)`; an origin missing here asks for a snapshot.
        cursors: Vec<(PeerId, u64)>,
        /// Sender's agent schema version; trailer, see above.
        #[serde(skip)]
        schema: Option<u32>,
        /// Protocol capability bitmask (second trailer after `schema`; `0` on
        /// pre-chunked peers).
        #[serde(skip)]
        caps: u32,
        /// Receiver's durable in-progress chunked-snapshot resume cursors
        /// (second trailer after `caps`; empty on pre-chunked peers).
        #[serde(skip)]
        snapshot_resumes: Vec<(PeerId, SnapshotCursor)>,
    },
    /// Log rows of one origin, in seq order (own or relayed).
    Log {
        /// Whose log.
        origin: PeerId,
        /// The rows.
        rows: Vec<LogRow>,
    },
    /// Retired legacy single-transaction snapshot frame (pre-v2.42.2).
    ///
    /// Kept in [`Msg`] solely to preserve postcard enum variant indices
    /// (`3..=15`) and allow decoding and refusing frames from un-upgraded peers
    /// without corrupting stream framing. Never sent by this build and never
    /// applied on receipt.
    Snapshot {
        /// Whose rows.
        origin: PeerId,
        /// The log seq these rows include.
        current_to_seq: u64,
        /// `(table, changeset of every current row)`.
        tables: Vec<(String, Vec<u8>)>,
    },
    /// Taker → owner: stop the actor, flush the log, answer [`Msg::Released`].
    /// 183 R1 (E-M3): `schema` is the taker's agent schema version, a
    /// trailer exactly as on [`Msg::Hello`]; an owner on a newer schema
    /// refuses a taker without one or with an older one.
    Release {
        /// The session.
        session: String,
        /// Taker's agent schema version; trailer, see [`Msg::Hello`].
        #[serde(skip)]
        schema: Option<u32>,
    },
    /// Owner → taker: released; the last seq written for `session`.
    Released {
        /// The session.
        session: String,
        /// Last log seq for it on the owner.
        last_seq: u64,
    },
    /// Subscriber → owner: stream live events for `session` (68 §5).
    Events {
        /// The session.
        session: String,
        /// First event seq wanted.
        from_seq: u64,
    },
    /// Owner → subscriber: one event.
    Event {
        /// The session.
        session: String,
        /// Event seq.
        seq: u64,
        /// The event, JSON-encoded `agent::AgentEvent`.
        bytes: Vec<u8>,
    },
    /// Ask the peer for everything it holds for `session` (log + snapshot rows).
    Fetch {
        /// The session.
        session: String,
    },
    /// Receiver → sender: every row of `origin` up to `seq` was applied (or
    /// known); the sender moves `session_cursors(origin, peer)`.
    Ack {
        /// Whose log.
        origin: PeerId,
        /// Highest seq applied.
        seq: u64,
    },
    /// Sender → owner (139 Revision 2): a harness-made input for a session
    /// the receiver owns — a settled job's `<job_result>`, a fired
    /// `<reminder>`, a lost child's result. Answered by [`Msg::HarnessAck`].
    Harness {
        /// The session.
        session: String,
        /// The `from` label `Agents::inject` carries (`job j3`, `reminder r1`, `session:<child>`).
        kind: String,
        /// The engine that minted the envelope.
        origin: PeerId,
        /// Sender-minted UUID; the receiver dedups on it.
        id: String,
        /// The bare body.
        text: String,
        /// The body as the model reads it.
        wrapped: String,
        /// The sender's request scope (50 §8), if the work had one.
        scope: Option<String>,
        /// Unix ms when the sender queued it.
        at: i64,
    },
    /// Owner → sender: `id` was handed to the supervisor here (or seen
    /// before); `error` when it was refused and the sender should keep it.
    HarnessAck {
        /// The envelope.
        id: String,
        /// Why it was refused, if it was.
        error: Option<String>,
    },
    /// 183 §5.1 (W-18): subscriber → owner, like [`Msg::Events`] but also
    /// asks for the session's approvals, asks, jobs and cells as
    /// [`Msg::Bus`]. An old owner cannot decode it and closes the stream;
    /// the subscriber then falls back to [`Msg::Events`].
    Watch {
        /// The session.
        session: String,
        /// First event seq wanted.
        from_seq: u64,
    },
    /// 183 §5.1 (W-18): owner → a [`Msg::Watch`] subscriber: one non-agent
    /// bus event of the session.
    Bus {
        /// The session.
        session: String,
        /// Event seq (shared with [`Msg::Event`] on the same stream).
        seq: u64,
        /// `ApprovalRequested` | `ApprovalResolved` | `ApprovalsChanged` |
        /// `AskRequested` | `AskResolved` | `JobEvent` | `CellEvent`; `Watching` (empty
        /// `bytes`, seq 0) is the owner's first frame, proof it speaks Watch.
        kind: String,
        /// The event as JSON.
        bytes: Vec<u8>,
    },
    /// Owner → taker, instead of [`Msg::Released`]: the owner keeps
    /// `session` (a contact's inbox, whose limits live only here); `why` is
    /// shown to the user. Every take reason stops on it, nothing is taken.
    Refused {
        /// The session.
        session: String,
        /// The owner's words.
        why: String,
    },
    /// Chunked, resumable snapshot chunk: extracted in one short read
    /// transaction bounded by time and row/byte budgets, applied and acked
    /// individually via [`Msg::SnapshotAck`]. Only sent to peers advertising
    /// [`CAP_CHUNKED_SNAPSHOT`].
    SnapshotChunk {
        /// Whose rows.
        origin: PeerId,
        /// Resume position *after* this chunk is durably applied.
        next_cursor: SnapshotCursor,
        /// `(table, changeset)` pairs extracted in this chunk.
        tables: Vec<(String, Vec<u8>)>,
        /// `true` on the final chunk of this snapshot run; advances
        /// `session_cursors(origin, '')` to `max(existing, next_cursor.start_seq)`.
        done: bool,
    },
    /// Receiver → sender: durable acknowledgement of one [`Msg::SnapshotChunk`].
    SnapshotAck {
        /// Whose snapshot.
        origin: PeerId,
        /// The durably committed resume cursor (echoes `next_cursor`).
        cursor: SnapshotCursor,
        /// Echoes `done` from the acknowledged chunk.
        done: bool,
    },
    /// Ordered chunk of a single [`LogRow`] streamed when both peers advertise
    /// [`CAP_ROW_CHUNKS`] so every frame stays at or below [`FRAME_CAP`].
    ///
    /// Metadata (`session_id`, `hlc`, `prev_seq`) is carried on the first chunk
    /// (`offset == 0`); continuation chunks leave `session_id`/`hlc` empty and
    /// `prev_seq` `None`. The final chunk (`offset + bytes.len() == total_len`)
    /// carries `sha256` of the complete `changeset`. The receiver reassembles
    /// at most one row in flight per stream (`total_len <= ROW_MAX`), verifies
    /// `sha256`, and applies the row like [`Msg::Log`].
    LogChunk {
        /// Whose log.
        origin: PeerId,
        /// Origin's log position (`LogRow::seq`).
        seq: u64,
        /// Preceding live seq in `origin`'s log when stepping over a hole on
        /// the direct stream (`origin == remote`); `None` on continuation
        /// chunks or when consecutive.
        prev_seq: Option<u64>,
        /// Session every row of `changeset` belongs to (first chunk only).
        session_id: String,
        /// Session epoch when written.
        epoch: u32,
        /// Origin's HLC (first chunk only).
        hlc: String,
        /// Byte offset of `bytes` within the full `changeset`.
        offset: u64,
        /// Total byte length of the full `changeset` (`<= ROW_MAX`).
        total_len: u64,
        /// SHA-256 of the complete `changeset` on the final chunk; `None` earlier.
        sha256: Option<[u8; 32]>,
        /// Slice `changeset[offset..offset + bytes.len()]`.
        bytes: Vec<u8>,
    },
}

impl Msg {
    /// Frame tag byte (stable; new variants append).
    pub fn tag(&self) -> u8 {
        match self {
            Self::Hello { .. } => 0,
            Self::Log { .. } => 1,
            Self::Snapshot { .. } => 2,
            Self::Release { .. } => 3,
            Self::Released { .. } => 4,
            Self::Events { .. } => 5,
            Self::Event { .. } => 6,
            Self::Fetch { .. } => 7,
            Self::Ack { .. } => 8,
            Self::Harness { .. } => 9,
            Self::HarnessAck { .. } => 10,
            Self::Watch { .. } => 11,
            Self::Bus { .. } => 12,
            Self::Refused { .. } => 13,
            Self::SnapshotChunk { .. } => 14,
            Self::SnapshotAck { .. } => 15,
            Self::LogChunk { .. } => 16,
        }
    }

    /// One frame body: tag + postcard (+ the trailing schema version and
    /// optional capabilities/resume cursors on [`Msg::Hello`], or schema
    /// version on [`Msg::Release`]; see [`Msg::Hello`]).
    pub fn encode(&self) -> anyhow::Result<Bytes> {
        let mut body = postcard::to_allocvec(self)?;
        match self {
            Self::Hello {
                schema: Some(v),
                caps,
                snapshot_resumes,
                ..
            } => {
                body.extend(postcard::to_allocvec(v)?);
                if *caps != 0 || !snapshot_resumes.is_empty() {
                    body.extend(postcard::to_allocvec(caps)?);
                    body.extend(postcard::to_allocvec(snapshot_resumes)?);
                }
            }
            Self::Release {
                schema: Some(v), ..
            } => {
                body.extend(postcard::to_allocvec(v)?);
            }
            _ => {}
        }
        let mut b = BytesMut::with_capacity(1 + body.len());
        b.extend_from_slice(&[self.tag()]);
        b.extend_from_slice(&body);
        Ok(b.freeze())
    }

    /// Inverse of [`Msg::encode`]; the tag must match the variant.
    pub fn decode(frame: &[u8]) -> anyhow::Result<Self> {
        let (&tag, body) = frame
            .split_first()
            .ok_or_else(|| anyhow::anyhow!("empty frame"))?;
        let (mut msg, rest): (Self, &[u8]) = postcard::take_from_bytes(body)?;
        anyhow::ensure!(msg.tag() == tag, "frame tag {tag} does not match {msg:?}");
        // A pre-183 peer's frame ends with the last serde field: `schema` stays `None`.
        if !rest.is_empty() {
            match &mut msg {
                Self::Hello {
                    schema,
                    caps,
                    snapshot_resumes,
                    ..
                } => {
                    let (v, rest): (u32, &[u8]) = postcard::take_from_bytes(rest)?;
                    *schema = Some(v);
                    if !rest.is_empty() {
                        let (c, rest): (u32, &[u8]) = postcard::take_from_bytes(rest)?;
                        *caps = c;
                        if !rest.is_empty() {
                            let (r, _): (Vec<(PeerId, SnapshotCursor)>, &[u8]) =
                                postcard::take_from_bytes(rest)?;
                            *snapshot_resumes = r;
                        }
                    }
                }
                Self::Release { schema, .. } => {
                    *schema = Some(postcard::from_bytes(rest)?);
                }
                _ => {}
            }
        }
        Ok(msg)
    }
}

/// 183 R1 (E-M3): is a peer that reported `theirs` behind an engine at
/// `ours`? A peer that reported nothing is a pre-183 one (schema ≤ 52).
pub fn schema_behind(theirs: Option<u32>, ours: u32) -> bool {
    theirs.is_none_or(|v| v < ours)
}

/// A peer's reported schema for a log line.
pub fn schema_label(theirs: Option<u32>) -> String {
    theirs.map_or_else(|| "unknown".to_owned(), |v| v.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_with_matching_tag() {
        let m = Msg::Log {
            origin: PeerId("a".into()),
            rows: vec![LogRow {
                seq: 7,
                session_id: "s".into(),
                epoch: 2,
                changeset: vec![1, 2, 3],
                hlc: "x".into(),
            }],
        };
        let f = m.encode().unwrap();
        assert_eq!(f[0], 1);
        assert_eq!(Msg::decode(&f).unwrap(), m);
        let mut bad = f.to_vec();
        bad[0] = 0;
        assert!(Msg::decode(&bad).is_err());
        let h = Msg::Harness {
            session: "s".into(),
            kind: "job j1".into(),
            origin: PeerId("a".into()),
            id: "u".into(),
            text: "done".into(),
            wrapped: "<job_result>done</job_result>".into(),
            scope: None,
            at: 7,
        };
        let f = h.encode().unwrap();
        assert_eq!(f[0], 9);
        assert_eq!(Msg::decode(&f).unwrap(), h);
        let ack = Msg::HarnessAck {
            id: "u".into(),
            error: Some("unknown session".into()),
        };
        let f = ack.encode().unwrap();
        assert_eq!(f[0], 10);
        assert_eq!(Msg::decode(&f).unwrap(), ack);
        let watch = Msg::Watch {
            session: "s".into(),
            from_seq: 3,
        };
        let f = watch.encode().unwrap();
        assert_eq!(f[0], 11);
        assert_eq!(Msg::decode(&f).unwrap(), watch);
        let bus = Msg::Bus {
            session: "s".into(),
            seq: 4,
            kind: "ApprovalRequested".into(),
            bytes: b"{}".to_vec(),
        };
        let f = bus.encode().unwrap();
        assert_eq!(f[0], 12);
        assert_eq!(Msg::decode(&f).unwrap(), bus);
    }

    /// The pre-183 `Msg` up to `Release` (variant indexes 0..=3), as that
    /// binary's derived serde impls read and write them.
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    enum Old {
        Hello { cursors: Vec<(PeerId, u64)> },
        Log {},
        Snapshot {},
        Release { session: String },
    }

    /// 183 R1 (E-M3): a pre-183 `Hello` / `Release` frame decodes with no
    /// schema, and a 183 frame decodes under the old type: the trailer is
    /// the only difference on the wire.
    #[test]
    fn schema_trailer_is_compatible_both_ways() {
        let cursors = vec![(PeerId("a".into()), 7)];
        // Bytes the pre-183 encoder writes: tag, variant, vec len, "a", 7.
        let old_hello = [0, 0, 1, 1, b'a', 7];
        assert_eq!(
            Msg::decode(&old_hello).unwrap(),
            Msg::Hello {
                cursors: cursors.clone(),
                schema: None,
                caps: 0,
                snapshot_resumes: Vec::new(),
            }
        );
        let old_release = [3, 3, 1, b's'];
        assert_eq!(
            Msg::decode(&old_release).unwrap(),
            Msg::Release {
                session: "s".into(),
                schema: None
            }
        );

        // A new frame with no caps/resumes is the old frame plus one varint, and the old type reads it.
        let hello = Msg::Hello {
            cursors: cursors.clone(),
            schema: Some(53),
            caps: 0,
            snapshot_resumes: Vec::new(),
        };
        let f = hello.encode().unwrap();
        assert_eq!(&f[..], [0, 0, 1, 1, b'a', 7, 53]);
        assert_eq!(Msg::decode(&f).unwrap(), hello);
        assert_eq!(
            postcard::from_bytes::<Old>(&f[1..]).unwrap(),
            Old::Hello {
                cursors: cursors.clone()
            }
        );
        let release = Msg::Release {
            session: "s".into(),
            schema: Some(300),
        };
        let f = release.encode().unwrap();
        assert_eq!(&f[..], [3, 3, 1, b's', 0xAC, 0x02]);
        assert_eq!(Msg::decode(&f).unwrap(), release);
        assert_eq!(
            postcard::from_bytes::<Old>(&f[1..]).unwrap(),
            Old::Release {
                session: "s".into()
            }
        );
        // The old encoder's own bytes for the same values.
        let bytes = postcard::to_allocvec(&Old::Hello { cursors }).unwrap();
        assert_eq!(bytes, old_hello[1..]);
    }

    /// A `Hello` carrying `CAP_CHUNKED_SNAPSHOT` and durable resume cursors
    /// round-trips on new peers and still decodes `cursors` + `schema` on a
    /// previous-release (schema-96, pre-chunked) decoder that only reads one
    /// trailing `u32` via `postcard::from_bytes`.
    #[test]
    fn chunked_snapshot_hello_trailer_and_frames_are_wire_compatible() {
        let cur = SnapshotCursor {
            snapshot_id: 0xdead_beef_cafe_babe,
            start_seq: 3_285_515,
            sessions_max_rowid: 42,
            table_idx: 1,
            last_rowid: 999,
        };
        let hello = Msg::Hello {
            cursors: vec![(PeerId("a".into()), 2_954_617)],
            schema: Some(96),
            caps: CAP_CHUNKED_SNAPSHOT,
            snapshot_resumes: vec![(PeerId("a".into()), cur.clone())],
        };
        let encoded = hello.encode().unwrap();
        assert_eq!(encoded[0], 0);
        assert_eq!(Msg::decode(&encoded).unwrap(), hello);

        // Simulate the previous release's decoder: take_from_bytes(Old) then
        // postcard::from_bytes::<u32>(rest) (ignores bytes after `schema`).
        let (old_msg, rest): (Old, &[u8]) = postcard::take_from_bytes(&encoded[1..]).unwrap();
        assert_eq!(
            old_msg,
            Old::Hello {
                cursors: vec![(PeerId("a".into()), 2_954_617)]
            }
        );
        let old_schema: u32 = postcard::from_bytes(rest).unwrap();
        assert_eq!(old_schema, 96);

        let chunk = Msg::SnapshotChunk {
            origin: PeerId("a".into()),
            next_cursor: cur.clone(),
            tables: vec![("messages".into(), vec![1, 2, 3])],
            done: false,
        };
        let f = chunk.encode().unwrap();
        assert_eq!(f[0], 14);
        assert_eq!(Msg::decode(&f).unwrap(), chunk);

        let ack = Msg::SnapshotAck {
            origin: PeerId("a".into()),
            cursor: cur,
            done: true,
        };
        let f = ack.encode().unwrap();
        assert_eq!(f[0], 15);
        assert_eq!(Msg::decode(&f).unwrap(), ack);

        let log_chunk = Msg::LogChunk {
            origin: PeerId("a".into()),
            seq: 42,
            prev_seq: Some(40),
            session_id: "s".into(),
            epoch: 2,
            hlc: "x".into(),
            offset: 0,
            total_len: 3,
            sha256: Some([0xab; 32]),
            bytes: vec![1, 2, 3],
        };
        let f = log_chunk.encode().unwrap();
        assert_eq!(f[0], 16);
        assert_eq!(Msg::decode(&f).unwrap(), log_chunk);

        // A Hello advertising CAP_CHUNKED_SNAPSHOT | CAP_ROW_CHUNKS still
        // decodes on 2.43.0 peers (CAP_CHUNKED_SNAPSHOT bit stays set, upper
        // capability bits are ignored by bitwise checks).
        let cap_hello = Msg::Hello {
            cursors: vec![(PeerId("a".into()), 99)],
            schema: Some(96),
            caps: CAP_CHUNKED_SNAPSHOT | CAP_ROW_CHUNKS,
            snapshot_resumes: Vec::new(),
        };
        let encoded = cap_hello.encode().unwrap();
        let decoded = Msg::decode(&encoded).unwrap();
        assert_eq!(decoded, cap_hello);
        let Msg::Hello { caps, .. } = decoded else {
            unreachable!();
        };
        assert_ne!(caps & CAP_CHUNKED_SNAPSHOT, 0);
        assert_ne!(caps & CAP_ROW_CHUNKS, 0);
    }

    #[test]
    fn schema_behind_treats_a_missing_version_as_old() {
        assert!(schema_behind(None, 53));
        assert!(schema_behind(Some(52), 53));
        assert!(!schema_behind(Some(53), 53));
        assert!(!schema_behind(Some(54), 53));
    }

    #[test]
    fn peer_sync_line_formats_snapshot_progress_and_upgrade_required() {
        let mut s = PeerSync {
            peer: "fd619de8deadbeef".into(),
            up: true,
            head: 1000,
            acked: Some(100),
            behind_out: Some(900),
            schema: Some(96),
            snapshot: Some(SnapshotProgress {
                state: SnapshotState::Running,
                chunks_acked: 12,
                rows_acked: 24_000,
                rows_total_est: Some(450_000),
                started: "2026-12-07T14:00:00Z".into(),
                last_ack: Some("2026-12-07T14:00:10Z".into()),
                rows_per_sec: Some(2400.4),
            }),
            ..Default::default()
        };
        let line = s.line();
        assert!(
            line.contains(" snapshot=24000/450000 rows (12 chunks, 2400/s)"),
            "{line}"
        );
        assert!(!line.contains("upgrade-required"), "{line}");

        // Unknown total and rate use `?`.
        s.snapshot.as_mut().unwrap().rows_total_est = None;
        s.snapshot.as_mut().unwrap().rows_per_sec = None;
        let line = s.line();
        assert!(
            line.contains(" snapshot=24000/? rows (12 chunks, ?/s)"),
            "{line}"
        );

        // Done / Failed stay on the struct but are not appended as running snapshot=…
        s.snapshot.as_mut().unwrap().state = SnapshotState::Done;
        assert!(!s.line().contains(" snapshot="));
        s.snapshot.as_mut().unwrap().state = SnapshotState::Failed;
        assert!(!s.line().contains(" snapshot="));

        // upgrade_required appends ` upgrade-required`.
        s.upgrade_required = Some(
            "peer fd619de8 does not support chunked snapshots; upgrade it to v2.42.2 or later"
                .into(),
        );
        assert!(s.line().contains(" upgrade-required"));

        // JSON wire contract check: snake_case state + fields.
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["snapshot"]["state"], "failed");
        assert_eq!(v["snapshot"]["chunks_acked"], 12);
        assert_eq!(v["snapshot"]["rows_acked"], 24_000);
        assert_eq!(
            v["upgrade_required"],
            "peer fd619de8 does not support chunked snapshots; upgrade it to v2.42.2 or later"
        );
    }
}

/// `session_owner` reply and the payload of a completed `session_take`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SessionOwner {
    /// Owner engine (mesh `EngineId` as text; `""` on a lone engine).
    pub owner: String,
    /// Current epoch.
    pub epoch: u32,
    /// The owner is this engine.
    pub here: bool,
}

/// One undelivered stretch of a session's history on this engine (68 §4.3):
/// rows this engine wrote as owner in `epoch` that a later owner superseded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SessionOrphan {
    /// The superseded epoch.
    pub epoch: u32,
    /// First orphaned log seq.
    pub from_seq: u64,
    /// Last orphaned log seq.
    pub to_seq: u64,
    /// When the first orphaned row was written (RFC 3339, from its HLC).
    pub at: String,
}

/// `sessions_status` reply (68 §10, Settings → Mesh → Sessions).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SessionsStatus {
    /// This engine's mesh `EngineId` as text; `""` on a lone engine.
    pub engine: String,
    /// Durable sessions owned here.
    pub here: u32,
    /// Durable sessions owned by another engine.
    pub elsewhere: u32,
    /// Last `session_log.seq` written by this engine (0 when the log is empty).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub log_seq: u64,
    /// Newest snapshot this engine built (RFC 3339); `None` until worker L
    /// records one.
    pub last_snapshot: Option<String>,
}

/// Lifecycle state of a chunked snapshot copy to a peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub enum SnapshotState {
    /// A chunked snapshot copy to this peer is currently in flight.
    Running,
    /// The last chunked snapshot copy completed and was acknowledged.
    Done,
    /// The last chunked snapshot copy failed or was interrupted before completion.
    Failed,
}

/// Progress of an active or most recent chunked snapshot copy to a peer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SnapshotProgress {
    /// Current state: `"running"`, `"done"`, or `"failed"`.
    pub state: SnapshotState,
    /// Number of snapshot chunks durably acknowledged by the peer.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub chunks_acked: u64,
    /// Number of rows durably acknowledged by the peer across acked chunks.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub rows_acked: u64,
    /// Cheap estimate of total rows to snapshot for this origin (computed
    /// outside chunk read transactions).
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub rows_total_est: Option<u64>,
    /// When this chunked snapshot copy started (RFC 3339).
    pub started: String,
    /// When the most recent chunk ack arrived (RFC 3339).
    pub last_ack: Option<String>,
    /// Effective throughput in rows/s since `started`.
    pub rows_per_sec: Option<f64>,
}

/// `sessions_sync` entry: this engine's `theuth/sessions/1` session-log
/// replication with one peer, from memory (no store read). Seqs are log
/// positions: ours of our own log, the peer's of its own.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct PeerSync {
    /// The peer (mesh `EngineId` as text).
    pub peer: String,
    /// A stream with the peer is up now.
    pub up: bool,
    /// When `up` last changed (RFC 3339); `None` before the first stream.
    pub since: Option<String>,
    /// When the peer's last `Hello` arrived (RFC 3339).
    pub last_hello: Option<String>,
    /// The agent schema the peer's `Hello` reported (`None`: pre-183 or no `Hello` yet).
    pub schema: Option<u32>,
    /// Our log head.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub head: u64,
    /// How far of our log the peer has acked (`None` before its first `Hello`).
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub acked: Option<u64>,
    /// Rows of ours the peer has not acked (`head - acked`), once `acked` is known.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub behind_out: Option<u64>,
    /// The peer's log head as last seen (its `Hello`, then its rows).
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub peer_head: Option<u64>,
    /// How far of the peer's log we have applied (`None`: nothing of it yet).
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub applied: Option<u64>,
    /// Rows of the peer's we have not applied, when its head is known.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub behind_in: Option<u64>,
    /// We hold our log from the peer (its agent schema is older).
    pub held: bool,
    /// The peer holds its log from us (our agent schema is older).
    pub held_by_peer: bool,
    /// The last failure with this peer, `"<phase>: <error>"`.
    pub last_error: Option<String>,
    /// When `last_error` happened (RFC 3339).
    pub last_error_at: Option<String>,
    /// Chunked snapshot copy progress (`Some` while running, and the last
    /// finished or failed copy stays visible until the next starts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub snapshot: Option<SnapshotProgress>,
    /// Set when the peer's `Hello` lacks `CAP_CHUNKED_SNAPSHOT` and it must
    /// upgrade before snapshots can be transferred.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub upgrade_required: Option<String>,
}

impl PeerSync {
    /// One line for `mesh_peers`:
    /// `sessions=up|down[ since …] out=… in=…[ held…][ snapshot=…][ upgrade-required][ last_error=…]`.
    pub fn line(&self) -> String {
        let num = |v: Option<u64>| v.map_or_else(|| "?".to_owned(), |v| v.to_string());
        let mut s = format!(
            "sessions={}{} out={} behind (acked {}/{}) in={} behind (applied {}/{}) schema={}",
            if self.up { "up" } else { "down" },
            self.since
                .as_ref()
                .map(|t| format!(" since {t}"))
                .unwrap_or_default(),
            num(self.behind_out),
            num(self.acked),
            self.head,
            num(self.behind_in),
            num(self.applied),
            num(self.peer_head),
            self.schema
                .map_or_else(|| "?".to_owned(), |v| v.to_string()),
        );
        if self.held {
            s.push_str(" held(we hold our log: its schema is older)");
        }
        if self.held_by_peer {
            s.push_str(" held_by_peer(it holds its log: our schema is older)");
        }
        if let Some(snap) = &self.snapshot
            && snap.state == SnapshotState::Running
        {
            let total = snap
                .rows_total_est
                .map_or_else(|| "?".to_owned(), |v| v.to_string());
            let rate = snap
                .rows_per_sec
                .map_or_else(|| "?".to_owned(), |r| format!("{r:.0}"));
            s.push_str(&format!(
                " snapshot={}/{} rows ({} chunks, {}/s)",
                snap.rows_acked, total, snap.chunks_acked, rate
            ));
        }
        if self.upgrade_required.is_some() {
            s.push_str(" upgrade-required");
        }
        if let (Some(e), Some(at)) = (&self.last_error, &self.last_error_at) {
            let e: String = e.chars().take(200).collect();
            s.push_str(&format!(" last_error={at} {e:?}"));
        }
        s
    }
}

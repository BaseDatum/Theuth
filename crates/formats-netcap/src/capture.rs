//! Streaming capture reading (pcap and pcapng, sniffed from the magic) and writing.

use formats::{Ctx, FmtError};
use pcap_file::pcap::{PcapHeader, PcapPacket, PcapReader, PcapTsResolution, PcapWriter};
use pcap_file::pcapng::blocks::enhanced_packet::{EnhancedPacketBlock, EnhancedPacketOption};
use pcap_file::pcapng::blocks::interface_description::{
    InterfaceDescriptionBlock, InterfaceDescriptionOption, InterfaceTsResolution,
};
use pcap_file::pcapng::blocks::interface_statistics::InterfaceStatisticsOption;
use pcap_file::pcapng::blocks::opt_common::CommonOption;
use pcap_file::pcapng::blocks::packet::PacketOption;
use pcap_file::pcapng::blocks::section_header::{SectionHeaderBlock, SectionHeaderOption};
use pcap_file::pcapng::{Block, PcapNgBlock, PcapNgReader, PcapNgWriter};
use pcap_file::{DataLink, Endianness};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read};
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Pcap,
    PcapNg,
}

impl Kind {
    pub fn id(self) -> &'static str {
        match self {
            Kind::Pcap => "pcap",
            Kind::PcapNg => "pcapng",
        }
    }
}

/// The container kind from the first bytes, if it is a capture.
pub fn sniff_kind(head: &[u8]) -> Option<Kind> {
    let m = head.get(..4)?;
    match m {
        [0xa1, 0xb2, 0xc3, 0xd4]
        | [0xd4, 0xc3, 0xb2, 0xa1]
        | [0xa1, 0xb2, 0x3c, 0x4d]
        | [0x4d, 0x3c, 0xb2, 0xa1] => Some(Kind::Pcap),
        [0x0a, 0x0d, 0x0d, 0x0a] => {
            let bom = head.get(8..12)?;
            (bom == [0x1a, 0x2b, 0x3c, 0x4d] || bom == [0x4d, 0x3c, 0x2b, 0x1a])
                .then_some(Kind::PcapNg)
        }
        _ => None,
    }
}

/// A capture interface (pcap files have exactly one).
#[derive(Debug, Clone)]
pub struct Iface {
    pub linktype: DataLink,
    pub snaplen: u32,
    pub section: u32,
    pub name: Option<String>,
    pub description: Option<String>,
    pub os: Option<String>,
    pub hardware: Option<String>,
    pub filter: Option<String>,
    pub speed: Option<u64>,
    pub comments: Vec<String>,
    /// Timestamp resolution in units like "1e-6 s".
    pub tsresol: String,
    /// Stats from an Interface Statistics Block, when present.
    pub stats: Option<Value>,
    /// The original IDB, reused when writing pcapng.
    pub idb: InterfaceDescriptionBlock<'static>,
}

#[derive(Debug, Clone, Default)]
pub struct Section {
    pub hardware: Option<String>,
    pub os: Option<String>,
    pub application: Option<String>,
    pub comments: Vec<String>,
    pub version: String,
    pub endianness: String,
}

/// Container-level facts, filled while reading.
#[derive(Debug, Clone)]
pub struct Meta {
    pub kind: Kind,
    pub pcap_header: Option<PcapHeader>,
    pub sections: Vec<Section>,
    pub first_shb: Option<SectionHeaderBlock<'static>>,
    pub interfaces: Vec<Iface>,
    /// Number of entries in Name Resolution Blocks.
    pub name_records: usize,
    pub other_blocks: usize,
    /// A read error that ended the file early (truncated file, bad block).
    pub read_error: Option<String>,
    /// Packets seen (EPB/PB/SPB or pcap records).
    pub packets: u64,
}

impl Meta {
    pub fn to_json(&self) -> Value {
        let ifaces: Vec<Value> = self
            .interfaces
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let mut o = json!({
                    "id": i,
                    "linktype": crate::decode::linktype_name(f.linktype),
                    "snaplen": f.snaplen,
                    "ts_resolution": f.tsresol,
                });
                let m = o.as_object_mut().expect("object");
                if self.kind == Kind::PcapNg {
                    m.insert("section".into(), json!(f.section));
                }
                for (k, v) in [
                    ("name", &f.name),
                    ("description", &f.description),
                    ("os", &f.os),
                    ("hardware", &f.hardware),
                    ("filter", &f.filter),
                ] {
                    if let Some(v) = v {
                        m.insert(k.into(), json!(v));
                    }
                }
                if let Some(s) = f.speed {
                    m.insert("speed_bps".into(), json!(s));
                }
                if !f.comments.is_empty() {
                    m.insert("comments".into(), json!(f.comments));
                }
                if let Some(s) = &f.stats {
                    m.insert("statistics".into(), s.clone());
                }
                o
            })
            .collect();
        let mut o = json!({ "container": self.kind.id(), "interfaces": ifaces });
        let m = o.as_object_mut().expect("object");
        if let Some(h) = &self.pcap_header {
            m.insert(
                "pcap_header".into(),
                json!({
                    "version": format!("{}.{}", h.version_major, h.version_minor),
                    "endianness": if h.endianness.is_big() { "big" } else { "little" },
                    "ts_resolution": match h.ts_resolution { PcapTsResolution::MicroSecond => "microsecond", PcapTsResolution::NanoSecond => "nanosecond" },
                    "snaplen": h.snaplen,
                }),
            );
        }
        if self.kind == Kind::PcapNg {
            let secs: Vec<Value> = self
                .sections
                .iter()
                .map(|s| {
                    let mut o = json!({"version": s.version, "endianness": s.endianness});
                    let m = o.as_object_mut().expect("object");
                    for (k, v) in [
                        ("hardware", &s.hardware),
                        ("os", &s.os),
                        ("application", &s.application),
                    ] {
                        if let Some(v) = v {
                            m.insert(k.into(), json!(v));
                        }
                    }
                    if !s.comments.is_empty() {
                        m.insert("comments".into(), json!(s.comments));
                    }
                    o
                })
                .collect();
            m.insert("sections".into(), Value::Array(secs));
            if self.name_records > 0 {
                m.insert("name_resolution_records".into(), json!(self.name_records));
            }
            if self.other_blocks > 0 {
                m.insert("other_blocks".into(), json!(self.other_blocks));
            }
        }
        if let Some(e) = &self.read_error {
            m.insert("read_error".into(), json!(e));
        }
        o
    }
}

/// One captured packet.
pub struct Frame<'a> {
    /// 0-based index in file order.
    pub index: u64,
    /// Since the Unix epoch.
    pub ts: Duration,
    /// Global interface index into `Meta::interfaces` (sections flattened).
    pub iface: u32,
    pub linktype: DataLink,
    pub orig_len: u32,
    pub data: &'a [u8],
    pub comments: Vec<String>,
}

fn res_label(r: InterfaceTsResolution) -> String {
    if r.is_bin() {
        format!("2^-{} s", r.resolution())
    } else {
        format!("1e-{} s", r.resolution())
    }
}

fn comment_of(o: &CommonOption) -> Option<String> {
    match o {
        CommonOption::Comment(c) => Some(c.to_string()),
        _ => None,
    }
}

fn iface_from_idb(idb: &InterfaceDescriptionBlock<'_>, section: u32) -> Iface {
    let mut f = Iface {
        linktype: idb.linktype,
        snaplen: idb.snaplen,
        section,
        name: None,
        description: None,
        os: None,
        hardware: None,
        filter: None,
        speed: None,
        comments: vec![],
        tsresol: res_label(idb.ts_resolution()),
        stats: None,
        idb: idb.clone().into_owned(),
    };
    for o in &idb.options {
        match o {
            InterfaceDescriptionOption::IfName(s) => f.name = Some(s.to_string()),
            InterfaceDescriptionOption::IfDescription(s) => f.description = Some(s.to_string()),
            InterfaceDescriptionOption::IfOs(s) => f.os = Some(s.to_string()),
            InterfaceDescriptionOption::IfHardware(s) => f.hardware = Some(s.to_string()),
            InterfaceDescriptionOption::IfFilter(b) => {
                f.filter = Some(String::from_utf8_lossy(b.get(1..).unwrap_or(&[])).into_owned())
            }
            InterfaceDescriptionOption::IfSpeed(s) => f.speed = Some(*s),
            InterfaceDescriptionOption::Common(c) => f.comments.extend(comment_of(c)),
            _ => {}
        }
    }
    f
}

/// Stream every packet of `path` into `f`; `f` returns `false` to stop. Stops early (recording
/// `Meta::read_error`) when the file is cut short or a block is malformed after the header.
/// (interface, timestamp, original length, data, comments) of a packet block.
type RawPkt<'a> = (u32, Duration, u32, &'a [u8], Vec<String>);

pub fn read_capture(
    path: &Path,
    ctx: Option<&Ctx>,
    mut f: impl FnMut(&Meta, &Frame) -> Result<bool, FmtError>,
) -> Result<Meta, FmtError> {
    let mut file = File::open(path)?;
    let mut head = [0u8; 12];
    let n = file.read(&mut head)?;
    let kind = sniff_kind(&head[..n]).ok_or_else(|| {
        FmtError::Parse(format!(
            "{} is not a pcap or pcapng capture (bad magic)",
            path.display()
        ))
    })?;
    drop(file);
    let rd = BufReader::with_capacity(1 << 20, File::open(path)?);
    let mut meta = Meta {
        kind,
        pcap_header: None,
        sections: vec![],
        first_shb: None,
        interfaces: vec![],
        name_records: 0,
        other_blocks: 0,
        read_error: None,
        packets: 0,
    };
    let check = |i: u64| -> Result<(), FmtError> {
        if i.is_multiple_of(4096) {
            if let Some(c) = ctx {
                c.check_deadline()?;
            }
        }
        Ok(())
    };
    match kind {
        Kind::Pcap => {
            let mut r =
                PcapReader::new(rd).map_err(|e| FmtError::Parse(format!("pcap header: {e}")))?;
            let h = r.header();
            meta.interfaces.push(Iface {
                linktype: h.datalink,
                snaplen: h.snaplen,
                section: 0,
                name: None,
                description: None,
                os: None,
                hardware: None,
                filter: None,
                speed: None,
                comments: vec![],
                tsresol: match h.ts_resolution {
                    PcapTsResolution::MicroSecond => "1e-6 s".into(),
                    PcapTsResolution::NanoSecond => "1e-9 s".into(),
                },
                stats: None,
                idb: pcapng_idb_for(&h),
            });
            meta.pcap_header = Some(h);
            let mut index = 0u64;
            while let Some(p) = r.next_packet() {
                let p = match p {
                    Ok(p) => p,
                    Err(e) => {
                        meta.read_error = Some(format!("after packet {index}: {e}"));
                        break;
                    }
                };
                check(index)?;
                let fr = Frame {
                    index,
                    ts: p.timestamp(),
                    iface: 0,
                    linktype: h.datalink,
                    orig_len: p.orig_len(),
                    data: p.data(),
                    comments: vec![],
                };
                index += 1;
                meta.packets = index;
                if !f(&meta, &fr)? {
                    break;
                }
            }
        }
        Kind::PcapNg => {
            let mut r = PcapNgReader::new(rd)
                .map_err(|e| FmtError::Parse(format!("pcapng section header: {e}")))?;
            let shb = r.section().clone();
            meta.sections.push(section_of(&shb));
            meta.first_shb = Some(shb);
            let mut base = 0u32;
            let mut first_section = true;
            let mut index = 0u64;
            while let Some(b) = r.next_block() {
                let (block, _state) = match b {
                    Ok(b) => b,
                    Err(e) => {
                        meta.read_error = Some(format!("after packet {index}: {e}"));
                        break;
                    }
                };
                let pkt: Option<RawPkt> = match &block {
                    Block::SectionHeader(s) => {
                        if !first_section {
                            meta.sections.push(section_of(s));
                        }
                        first_section = false;
                        base = meta.interfaces.len() as u32;
                        None
                    }
                    Block::InterfaceDescription(idb) => {
                        let sec = meta.sections.len().saturating_sub(1) as u32;
                        meta.interfaces.push(iface_from_idb(idb, sec));
                        None
                    }
                    Block::EnhancedPacket(e) => {
                        let comments = e
                            .options
                            .iter()
                            .filter_map(|o| match o {
                                EnhancedPacketOption::Common(c) => comment_of(c),
                                _ => None,
                            })
                            .collect();
                        Some((
                            base + e.interface_id,
                            e.timestamp,
                            e.original_len,
                            &e.data[..],
                            comments,
                        ))
                    }
                    Block::Packet(p) => {
                        let comments = p
                            .options
                            .iter()
                            .filter_map(|o| match o {
                                PacketOption::Common(c) => comment_of(c),
                                _ => None,
                            })
                            .collect();
                        Some((
                            base + u32::from(p.interface_id),
                            p.timestamp,
                            p.original_len,
                            &p.data[..],
                            comments,
                        ))
                    }
                    Block::SimplePacket(s) => {
                        Some((base, Duration::ZERO, s.original_len, &s.data[..], vec![]))
                    }
                    Block::NameResolution(n) => {
                        meta.name_records += n.records.len();
                        None
                    }
                    Block::InterfaceStatistics(s) => {
                        let mut st = serde_json::Map::new();
                        for o in &s.options {
                            let (k, v) = match o {
                                InterfaceStatisticsOption::IsbIfRecv(v) => ("received", *v),
                                InterfaceStatisticsOption::IsbIfDrop(v) => {
                                    ("dropped_by_interface", *v)
                                }
                                InterfaceStatisticsOption::IsbOsDrop(v) => ("dropped_by_os", *v),
                                InterfaceStatisticsOption::IsbFilterAccept(v) => {
                                    ("filter_accepted", *v)
                                }
                                InterfaceStatisticsOption::IsbUsrDeliv(v) => {
                                    ("delivered_to_user", *v)
                                }
                                _ => continue,
                            };
                            st.insert(k.into(), json!(v));
                        }
                        if let Some(i) = meta.interfaces.get_mut((base + s.interface_id) as usize) {
                            if !st.is_empty() {
                                i.stats = Some(Value::Object(st));
                            }
                        }
                        None
                    }
                    _ => {
                        meta.other_blocks += 1;
                        None
                    }
                };
                let Some((iface, ts, orig_len, data, comments)) = pkt else {
                    continue;
                };
                check(index)?;
                let linktype = meta
                    .interfaces
                    .get(iface as usize)
                    .map(|i| i.linktype)
                    .unwrap_or(DataLink::ETHERNET);
                let fr = Frame {
                    index,
                    ts,
                    iface,
                    linktype,
                    orig_len,
                    data,
                    comments,
                };
                index += 1;
                meta.packets = index;
                if !f(&meta, &fr)? {
                    break;
                }
            }
        }
    }
    Ok(meta)
}

fn section_of(s: &SectionHeaderBlock<'_>) -> Section {
    let mut out = Section {
        version: format!("{}.{}", s.major_version, s.minor_version),
        endianness: if s.endianness.is_big() {
            "big".into()
        } else {
            "little".into()
        },
        ..Default::default()
    };
    for o in &s.options {
        match o {
            SectionHeaderOption::Hardware(h) => out.hardware = Some(h.to_string()),
            SectionHeaderOption::OS(h) => out.os = Some(h.to_string()),
            SectionHeaderOption::UserApplication(h) => out.application = Some(h.to_string()),
            SectionHeaderOption::Common(c) => out.comments.extend(comment_of(c)),
        }
    }
    out
}

/// An IDB equivalent to a pcap global header (nanosecond resolution carried over).
fn pcapng_idb_for(h: &PcapHeader) -> InterfaceDescriptionBlock<'static> {
    let mut idb = InterfaceDescriptionBlock::new(h.datalink, h.snaplen);
    if h.ts_resolution == PcapTsResolution::NanoSecond {
        if let Ok(r) = InterfaceTsResolution::from_u8(9) {
            idb.options.push(InterfaceDescriptionOption::IfTsResol(r));
        }
    }
    idb
}

/// What a writer keeps from the source.
#[derive(Clone, Copy, Debug)]
pub struct WriteOpts {
    /// Keep comments and interface/section descriptive options (off when anonymising).
    pub keep_metadata: bool,
}

/// A pcap or pcapng writer fed with frames from `read_capture`.
pub enum CapWriter {
    Pcap {
        w: PcapWriter<BufWriter<File>>,
        linktype: DataLink,
        skipped_linktype: u64,
    },
    PcapNg {
        w: Box<PcapNgWriter<BufWriter<File>>>,
        map: Vec<Option<u32>>,
        opts: WriteOpts,
    },
}

impl CapWriter {
    /// Create `out` as `kind`; `meta` must already know the source interfaces (read lazily for pcapng).
    pub fn create(out: &Path, kind: Kind, src: &Meta, opts: WriteOpts) -> Result<Self, FmtError> {
        let file = BufWriter::new(File::create(out)?);
        Ok(match kind {
            Kind::Pcap => {
                let mut h = src.pcap_header.unwrap_or_default();
                if src.pcap_header.is_none() {
                    let first = src.interfaces.first();
                    h.datalink = first.map(|i| i.linktype).unwrap_or(DataLink::ETHERNET);
                    h.snaplen = first
                        .map(|i| i.snaplen)
                        .filter(|s| *s > 0)
                        .unwrap_or(262144);
                    let fine = first.map(|i| {
                        let r = i.idb.ts_resolution();
                        if r.is_bin() {
                            r.resolution() > 20
                        } else {
                            r.resolution() > 6
                        }
                    });
                    h.ts_resolution = if fine == Some(true) {
                        PcapTsResolution::NanoSecond
                    } else {
                        PcapTsResolution::MicroSecond
                    };
                    h.endianness = Endianness::native();
                }
                let linktype = h.datalink;
                CapWriter::Pcap {
                    w: PcapWriter::with_header(file, h)
                        .map_err(|e| FmtError::Other(format!("pcap write: {e}")))?,
                    linktype,
                    skipped_linktype: 0,
                }
            }
            Kind::PcapNg => {
                // No source section (live capture, pcap -> pcapng): host byte order like the pcap path above.
                // pcap-file's default SHB is big-endian, which Apple's tcpdump/libpcap 1.10 cannot read.
                let mut shb = src.first_shb.clone().unwrap_or_else(|| SectionHeaderBlock {
                    endianness: Endianness::native(),
                    ..Default::default()
                });
                shb.section_length = -1;
                if !opts.keep_metadata {
                    shb.options.clear();
                }
                if !shb
                    .options
                    .iter()
                    .any(|o| matches!(o, SectionHeaderOption::UserApplication(_)))
                {
                    shb.options
                        .push(SectionHeaderOption::UserApplication(Cow::Borrowed(
                            "theuth formats-netcap",
                        )));
                }
                CapWriter::PcapNg {
                    w: Box::new(
                        PcapNgWriter::with_section_header(file, shb)
                            .map_err(|e| FmtError::Other(format!("pcapng write: {e}")))?,
                    ),
                    map: vec![],
                    opts,
                }
            }
        })
    }

    /// Write a frame (possibly with modified `data`); returns false when it could not go into this container
    /// (a pcap holds one link type).
    pub fn write(&mut self, meta: &Meta, fr: &Frame, data: &[u8]) -> Result<bool, FmtError> {
        let orig_len = fr.orig_len.max(data.len() as u32);
        match self {
            CapWriter::Pcap {
                w,
                linktype,
                skipped_linktype,
            } => {
                if fr.linktype != *linktype {
                    *skipped_linktype += 1;
                    return Ok(false);
                }
                let p = PcapPacket::new(fr.ts, orig_len, data)
                    .map_err(|e| FmtError::Other(format!("pcap packet: {e}")))?;
                w.write_packet(&p)
                    .map_err(|e| FmtError::Other(format!("pcap write: {e}")))?;
            }
            CapWriter::PcapNg { w, map, opts } => {
                let gi = fr.iface as usize;
                if map.len() <= gi {
                    map.resize(gi + 1, None);
                }
                let id = match map[gi] {
                    Some(id) => id,
                    None => {
                        let src = meta
                            .interfaces
                            .get(gi)
                            .ok_or_else(|| FmtError::Parse("packet on unknown interface".into()))?;
                        let mut idb = src.idb.clone();
                        if !opts.keep_metadata {
                            idb.options.retain(|o| {
                                matches!(
                                    o,
                                    InterfaceDescriptionOption::IfTsResol(_)
                                        | InterfaceDescriptionOption::IfTsOffset(_)
                                        | InterfaceDescriptionOption::IfFcsLen(_)
                                )
                            });
                        }
                        let id = w.interfaces().len() as u32;
                        w.write_pcapng_block(idb)
                            .map_err(|e| FmtError::Other(format!("pcapng write: {e}")))?;
                        map[gi] = Some(id);
                        id
                    }
                };
                let options = if opts.keep_metadata {
                    fr.comments
                        .iter()
                        .map(|c| {
                            EnhancedPacketOption::Common(CommonOption::Comment(Cow::Owned(
                                c.clone(),
                            )))
                        })
                        .collect()
                } else {
                    vec![]
                };
                let epb = EnhancedPacketBlock {
                    interface_id: id,
                    timestamp: fr.ts,
                    original_len: orig_len,
                    data: Cow::Borrowed(data),
                    options,
                };
                w.write_block(&epb.into_block())
                    .map_err(|e| FmtError::Other(format!("pcapng write: {e}")))?;
            }
        }
        Ok(true)
    }

    /// Flush; returns how many packets were skipped for a link-type mismatch.
    pub fn finish(self) -> Result<u64, FmtError> {
        use std::io::Write;
        match self {
            CapWriter::Pcap {
                w,
                skipped_linktype,
                ..
            } => {
                w.into_inner().flush()?;
                Ok(skipped_linktype)
            }
            CapWriter::PcapNg { w, .. } => {
                w.into_inner().flush()?;
                Ok(0)
            }
        }
    }
}

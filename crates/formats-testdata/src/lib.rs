//! Test and measurement formats for the formats registry: ASAM MDF 3/4 (falcon_mdf) and NI TDMS (own reader).
//! Both are exposed as groups of channels with time bases; query, render, convert and diff are shared (`model`).
//! MDF4 bus-logging groups (CAN / CAN FD / LIN frames) read as frames, and decode into signals with a DBC (`bus`);
//! TDMS DAQmx raw data is decoded and scaled through the NI scaling chain (`daqmx`).

use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Registry};
use serde_json::{json, Value};

mod bus;
mod daqmx;
mod mdf;
mod model;
mod plot;
mod tdms;

const OPS: &[Op] = &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff];

/// Register MDF and TDMS.
pub fn register(reg: &mut Registry) {
    reg.add(Box::new(MdfFormat));
    reg.add(Box::new(TdmsFormat));
}

static MDF_INFO: FormatInfo = FormatInfo {
    id: "mdf",
    name: "ASAM MDF 3/4 (Measurement Data Format)",
    family: "test",
    extensions: &["mf4", "mdf"],
    used_for: "Automotive and test-bench measurement logs (CANape, INCA, Vector, dSPACE, CANedge): channel groups of time-stamped signals with units and conversions; CAN/CAN FD/LIN bus-logging frames, decoded to signals with a DBC",
    ops: OPS,
    convert_to: &["csv", "parquet"],
};

static TDMS_INFO: FormatInfo = FormatInfo {
    id: "tdms",
    name: "NI TDMS (Technical Data Management Streaming)",
    family: "test",
    extensions: &["tdms"],
    used_for: "LabVIEW/NI DAQ recordings: groups of waveform channels with properties (units, sample rate, start time); DAQmx raw data read as scaled values",
    ops: OPS,
    convert_to: &["csv", "parquet"],
};

fn schema(op: Op, inspect_desc: &str) -> Value {
    match op {
        Op::Inspect => json!({"type": "object", "description": inspect_desc, "properties": {}}),
        Op::Query => model::query_schema(),
        Op::Render => model::render_schema(),
        Op::Convert => model::convert_schema(),
        Op::Diff => model::diff_schema(),
        Op::Edit => json!({"type": "object"}),
    }
}

fn dbc_schema() -> Value {
    json!({"type": "string", "description": "Path to a CAN DBC database. CAN frames of the bus-logging groups are decoded into signals, which then appear as extra groups (one per message, named after it; \"CAN<bus>.<message>\" when several buses) and can be selected like any channel."})
}

/// MDF schemas: the shared ones plus `dbc` everywhere and the bus-frame mode for query/convert.
fn mdf_schema(op: Op) -> Value {
    let mut s = schema(
        op,
        "Version, header (start time, comment, author, metadata), sorted/finalized flags, channel groups (name, source, samples, time span, rate) with channels (unit, type, conversion, comment), attachments and events. Bus-logging groups (CAN / CAN FD / LIN frames) get `bus_logging`: frame counts, time span, buses, FD/extended counts and the busiest ids with period and length. With `dbc`: which messages decode, signal names, unknown ids.",
    );
    if op == Op::Edit {
        return s;
    }
    let props = s["properties"]
        .as_object_mut()
        .expect("schema has properties");
    props.insert("dbc".into(), dbc_schema());
    if matches!(op, Op::Query | Op::Convert) {
        props.insert("bus".into(), bus::frames_schema());
        bus::frame_filter_schema(props);
    }
    if op == Op::Render {
        let d = s["description"].as_str().unwrap_or_default().to_string();
        s["description"] = json!(format!(
            "{d} A pure bus log without `dbc` renders frames/s per id instead."
        ));
    }
    s
}

fn frames_mode(a: &Value) -> Result<bool, FmtError> {
    match a.get("bus").and_then(Value::as_str) {
        None => Ok(false),
        Some("frames") => Ok(true),
        Some(o) => Err(FmtError::Args(format!("bus: {o:?}; only \"frames\""))),
    }
}

fn has_selection(a: &Value) -> bool {
    ["channels", "pattern", "group"]
        .iter()
        .any(|k| a.get(*k).is_some())
}

struct MdfFormat;

impl Format for MdfFormat {
    fn info(&self) -> &'static FormatInfo {
        &MDF_INFO
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        if mdf::id_version(head).is_some() {
            100
        } else {
            0
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        mdf_schema(op)
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, a: &Value) -> Result<OpResult, FmtError> {
        let m = mdf::Mdf::open(path, a, ctx)?;
        let (summary, truncated) = m.inspect(ctx)?;
        Ok(OpResult {
            summary,
            outputs: Vec::new(),
            truncated,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, a: &Value) -> Result<OpResult, FmtError> {
        if frames_mode(a)? {
            // Frame rows decode the message name themselves; skip the signal decoding pass.
            let mut plain = a.clone();
            plain.as_object_mut().map(|o| o.remove("dbc"));
            let m = mdf::Mdf::open(path, &plain, ctx)?;
            let mdf::File::V4(f) = &m.file else {
                return Err(FmtError::Args(
                    "bus=frames: MDF 3 has no bus logging".into(),
                ));
            };
            return bus::query_frames(f, &m.bus, &m.group_names(), ctx, path, a);
        }
        model::query(&mdf::Mdf::open(path, a, ctx)?, ctx, path, a)
    }

    fn render(&self, ctx: &Ctx, path: &Path, a: &Value) -> Result<OpResult, FmtError> {
        let m = mdf::Mdf::open(path, a, ctx)?;
        if m.bus_only() && !has_selection(a) {
            if let mdf::File::V4(f) = &m.file {
                return bus::render_overview(f, &m.bus, ctx, path, a);
            }
        }
        model::render(&m, ctx, path, a)
    }

    fn convert(&self, ctx: &Ctx, path: &Path, to: &str, a: &Value) -> Result<OpResult, FmtError> {
        if frames_mode(a)? {
            if to != "csv" {
                return Err(FmtError::Unsupported(format!(
                    "bus=frames converts to csv, not {to:?}"
                )));
            }
            let mut plain = a.clone();
            plain.as_object_mut().map(|o| o.remove("dbc"));
            let m = mdf::Mdf::open(path, &plain, ctx)?;
            let mdf::File::V4(f) = &m.file else {
                return Err(FmtError::Args(
                    "bus=frames: MDF 3 has no bus logging".into(),
                ));
            };
            return bus::convert_frames(f, &m.bus, &m.group_names(), ctx, path, a);
        }
        model::convert(&mdf::Mdf::open(path, a, ctx)?, ctx, path, to, a)
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        model::diff(
            &mdf::Mdf::open(a, args, ctx)?,
            &mdf::Mdf::open(b, args, ctx)?,
            ctx,
            a,
            b,
            args,
        )
    }
}

struct TdmsFormat;

impl Format for TdmsFormat {
    fn info(&self) -> &'static FormatInfo {
        &TDMS_INFO
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        if head.starts_with(b"TDSm") {
            100
        } else {
            0
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        schema(
            op,
            "Version, segment count, file/group/channel properties, and per channel: data type, samples, unit, time base (waveform start/increment/rate, timestamp channel, or index). DAQmx raw-data channels list their raw scalers (type, buffer, offset) and the NI scaling chain applied (linear, polynomial, thermocouple, RTD, table, ...). Complex channels read as \"<name> (re)\" / \"<name> (im)\" pairs. No arguments.",
        )
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _a: &Value) -> Result<OpResult, FmtError> {
        let t = tdms::TdmsSrc::open(path, ctx.deadline)?;
        let (summary, truncated) = t.inspect(ctx);
        Ok(OpResult {
            summary,
            outputs: Vec::new(),
            truncated,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, a: &Value) -> Result<OpResult, FmtError> {
        model::query(&tdms::TdmsSrc::open(path, ctx.deadline)?, ctx, path, a)
    }

    fn render(&self, ctx: &Ctx, path: &Path, a: &Value) -> Result<OpResult, FmtError> {
        model::render(&tdms::TdmsSrc::open(path, ctx.deadline)?, ctx, path, a)
    }

    fn convert(&self, ctx: &Ctx, path: &Path, to: &str, a: &Value) -> Result<OpResult, FmtError> {
        model::convert(&tdms::TdmsSrc::open(path, ctx.deadline)?, ctx, path, to, a)
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        model::diff(
            &tdms::TdmsSrc::open(a, ctx.deadline)?,
            &tdms::TdmsSrc::open(b, ctx.deadline)?,
            ctx,
            a,
            b,
            args,
        )
    }
}

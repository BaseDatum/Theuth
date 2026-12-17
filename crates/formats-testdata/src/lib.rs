//! Test and measurement formats for the formats registry: ASAM MDF 3/4 (falcon_mdf) and NI TDMS (own reader).
//! Both are exposed as groups of channels with time bases; query, render, convert and diff are shared (`model`).

use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Registry};
use serde_json::{Value, json};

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
    used_for: "Automotive and test-bench measurement logs (CANape, INCA, Vector, dSPACE): channel groups of time-stamped signals with units and conversions",
    ops: OPS,
    convert_to: &["csv", "parquet"],
};

static TDMS_INFO: FormatInfo = FormatInfo {
    id: "tdms",
    name: "NI TDMS (Technical Data Management Streaming)",
    family: "test",
    extensions: &["tdms"],
    used_for: "LabVIEW/NI DAQ recordings: groups of waveform channels with properties (units, sample rate, start time)",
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

struct MdfFormat;

impl Format for MdfFormat {
    fn info(&self) -> &'static FormatInfo {
        &MDF_INFO
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        if mdf::id_version(head).is_some() { 100 } else { 0 }
    }

    fn args_schema(&self, op: Op) -> Value {
        schema(
            op,
            "Version, header (start time, comment, author, metadata), sorted/finalized flags, channel groups (name, source, samples, time span, rate) with channels (unit, type, conversion, comment), attachments and events. No arguments.",
        )
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _a: &Value) -> Result<OpResult, FmtError> {
        let m = mdf::Mdf::open(path)?;
        let (summary, truncated) = m.inspect(ctx)?;
        Ok(OpResult { summary, outputs: Vec::new(), truncated })
    }

    fn query(&self, ctx: &Ctx, path: &Path, a: &Value) -> Result<OpResult, FmtError> {
        model::query(&mdf::Mdf::open(path)?, ctx, path, a)
    }

    fn render(&self, ctx: &Ctx, path: &Path, a: &Value) -> Result<OpResult, FmtError> {
        model::render(&mdf::Mdf::open(path)?, ctx, path, a)
    }

    fn convert(&self, ctx: &Ctx, path: &Path, to: &str, a: &Value) -> Result<OpResult, FmtError> {
        model::convert(&mdf::Mdf::open(path)?, ctx, path, to, a)
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        model::diff(&mdf::Mdf::open(a)?, &mdf::Mdf::open(b)?, ctx, a, b, args)
    }
}

struct TdmsFormat;

impl Format for TdmsFormat {
    fn info(&self) -> &'static FormatInfo {
        &TDMS_INFO
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        if head.starts_with(b"TDSm") { 100 } else { 0 }
    }

    fn args_schema(&self, op: Op) -> Value {
        schema(
            op,
            "Version, segment count, file/group/channel properties, and per channel: data type, samples, unit, time base (waveform start/increment/rate, timestamp channel, or index). No arguments.",
        )
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _a: &Value) -> Result<OpResult, FmtError> {
        let t = tdms::TdmsSrc::open(path, ctx.deadline)?;
        let (summary, truncated) = t.inspect(ctx);
        Ok(OpResult { summary, outputs: Vec::new(), truncated })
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
        model::diff(&tdms::TdmsSrc::open(a, ctx.deadline)?, &tdms::TdmsSrc::open(b, ctx.deadline)?, ctx, a, b, args)
    }
}

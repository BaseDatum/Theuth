//! Simulation result formats: Exodus II (netCDF classic / 64-bit offset / netCDF-4), CGNS (HDF5) and OpenFOAM case
//! directories. Every reader fills one format-neutral model (`model::Sim`: mesh, blocks, sets, time steps, lazily
//! read variables) and the ops (inspect, query, render, convert, diff) run on that model.

mod cgns;
mod exodus;
mod foam;
mod model;
mod ops;

use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Registry};
use serde_json::Value;

/// Register every simulation-result format.
pub fn register(reg: &mut Registry) {
    reg.add(Box::new(ExodusFormat));
    reg.add(Box::new(CgnsFormat));
    reg.add(Box::new(FoamFormat));
}

const OPS: &[Op] = &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff];
const CONVERT: &[&str] = &["csv", "json", "vtu", "glb"];

fn schema_for(op: Op) -> Value {
    match op {
        Op::Inspect => ops::inspect_schema(),
        Op::Query => ops::query_schema(),
        Op::Render => ops::render_schema(),
        Op::Convert => ops::convert_schema(),
        Op::Diff => ops::diff_schema(),
        Op::Edit => foam::edit_schema(),
    }
}

/// Shared op plumbing for a format whose `open` builds a `Sim`.
macro_rules! sim_ops {
    ($open:path) => {
        fn args_schema(&self, op: Op) -> Value {
            if self.info().ops.contains(&op) { schema_for(op) } else { serde_json::json!({"type": "object"}) }
        }
        fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
            ops::inspect(&$open(path, ctx)?, ctx, args)
        }
        fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
            ops::query(&$open(path, ctx)?, ctx, args)
        }
        fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
            ops::render(&$open(path, ctx)?, ctx, path, args)
        }
        fn convert(&self, ctx: &Ctx, path: &Path, to: &str, args: &Value) -> Result<OpResult, FmtError> {
            ops::convert(&$open(path, ctx)?, ctx, path, &to.to_ascii_lowercase(), args)
        }
        fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
            let (sa, sb) = ($open(a, ctx)?, $open(b, ctx)?);
            ops::diff(&sa, &sb, ctx, a, b, args)
        }
    };
}

const HDF5_MAGIC: &[u8] = b"\x89HDF\r\n\x1a\n";

fn contains(head: &[u8], needle: &[u8]) -> bool {
    head.windows(needle.len()).any(|w| w == needle)
}

/// Exodus II results (netCDF classic, 64-bit offset, netCDF-4/HDF5).
pub struct ExodusFormat;

static EXODUS: FormatInfo = FormatInfo {
    id: "exodus",
    name: "Exodus II (finite-element results)",
    family: "simulation",
    extensions: &["exo", "e", "g", "ex2", "exii", "gen", "exodus"],
    used_for: "FE meshes and results (Sandia SEACAS, MOOSE, Cubit, ParaView): element blocks, node/side sets, nodal/element/global variables over time steps",
    ops: OPS,
    convert_to: CONVERT,
};

impl Format for ExodusFormat {
    fn info(&self) -> &'static FormatInfo {
        &EXODUS
    }
    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let ext = formats::ext_of(path);
        let ext_ok = EXODUS.extensions.contains(&ext.as_str());
        if head.starts_with(b"CDF\x01")
            || head.starts_with(b"CDF\x02")
            || head.starts_with(b"CDF\x05")
        {
            if contains(head, b"num_el_blk")
                || contains(head, b"num_nod_per_el")
                || contains(head, b"coordx")
                || contains(head, b"connect1")
            {
                return 95;
            }
            return if ext_ok { 50 } else { 0 };
        }
        if head.starts_with(HDF5_MAGIC) {
            if contains(head, b"num_el_blk")
                || contains(head, b"num_nod_per_el")
                || contains(head, b"connect1")
                || contains(head, b"coordx")
            {
                return 95;
            }
            return if ext_ok { 50 } else { 0 };
        }
        0
    }
    sim_ops!(exodus::open);
}

/// CGNS over HDF5.
pub struct CgnsFormat;

static CGNS: FormatInfo = FormatInfo {
    id: "cgns",
    name: "CGNS (CFD General Notation System, HDF5)",
    family: "simulation",
    extensions: &["cgns", "cgn", "hdf"],
    used_for: "CFD meshes and solutions: bases, structured/unstructured zones, element sections, boundary conditions, flow solutions (HDF5 flavour; legacy ADF files are recognised but not read)",
    ops: OPS,
    convert_to: CONVERT,
};

impl Format for CgnsFormat {
    fn info(&self) -> &'static FormatInfo {
        &CGNS
    }
    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let ext_ok = CGNS.extensions.contains(&formats::ext_of(path).as_str());
        if head.starts_with(HDF5_MAGIC) {
            if contains(head, b"CGNSLibraryVersion")
                || contains(head, b"CGNSBase_t")
                || contains(head, b" hdf5version")
            {
                return 95;
            }
            return if ext_ok { 60 } else { 0 };
        }
        if head.len() > 8 && contains(&head[..head.len().min(64)], b"ADF") && ext_ok {
            // Legacy ADF: claimed so the error says why it cannot be read.
            return 60;
        }
        0
    }
    sim_ops!(cgns::open);
}

/// OpenFOAM case directories.
pub struct FoamFormat;

static FOAM: FormatInfo = FormatInfo {
    id: "openfoam",
    name: "OpenFOAM case (polyMesh + time directories)",
    family: "simulation",
    extensions: &["foam", "openfoam"],
    used_for: "OpenFOAM CFD cases: pass the case directory, its *.foam marker, system/controlDict or any case file; polyMesh (ASCII/binary), boundary patches, volScalar/Vector/Tensor fields per time directory; edit controlDict and patch types",
    ops: &[
        Op::Inspect,
        Op::Query,
        Op::Render,
        Op::Convert,
        Op::Diff,
        Op::Edit,
    ],
    convert_to: CONVERT,
};

impl Format for FoamFormat {
    fn info(&self) -> &'static FormatInfo {
        &FOAM
    }
    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let ext = formats::ext_of(path);
        if FOAM.extensions.contains(&ext.as_str()) {
            return 90;
        }
        if path.is_dir()
            && (path.join("system/controlDict").is_file()
                || path.join("constant/polyMesh/faces").exists())
        {
            return 90;
        }
        if contains(&head[..head.len().min(2048)], b"FoamFile") {
            return if foam::case_root(path).is_some() {
                85
            } else {
                40
            };
        }
        0
    }
    sim_ops!(foam::open);
    fn edit(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        foam::edit(ctx, path, args)
    }
}

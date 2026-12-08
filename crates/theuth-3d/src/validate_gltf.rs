//! Pure-Rust glTF 2.0 binary (`.glb`) validator.
//!
//! Runs `gltf` crate parsing and `gltf::json::validation::Validate` plus
//! additional binary/semantic checks that `gltf` does not perform:
//! - GLB header and chunk length/alignment/type/padding consistency
//! - Raw JSON required-field checks (including fields defaulted by `gltf-json`)
//! - BufferView bounds against parent buffer and `byteStride` alignment/target rules
//! - Accessor `count`, `byteOffset`, `byteStride`, alignment, and buffer bounds
//! - Finite `min`/`max` arrays, finite float data, and `POSITION` min/max consistency
//! - Primitive attribute count agreement, index component/topology validity, and
//!   index range (`index < vertex_count`, excluding primitive-restart sentinels)
//! - Node hierarchy cycle detection and non-fatal warnings (unused objects, missing
//!   default scene, non-unit normals, padding/unknown chunks)

use std::collections::HashSet;

use gltf::json::accessor::{ComponentType, Type as AccessorType};
use gltf::json::buffer::Target as BufferTarget;
use gltf::json::mesh::{Mode as PrimitiveMode, Semantic};
use gltf::json::validation::{Checked, Error as GltfValError, Validate};
use serde::{Deserialize, Serialize};

const GLB_MAGIC: &[u8; 4] = b"glTF";
const GLB_VERSION_2: u32 = 2;
const GLB_HEADER_LEN: usize = 12;
const CHUNK_HEADER_LEN: usize = 8;
const CHUNK_TYPE_JSON: &[u8; 4] = b"JSON";
const CHUNK_TYPE_BIN: &[u8; 4] = b"BIN\0";

/// Severity of a glTF 2.0 validation finding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Fatal glTF 2.0 specification violation; fails the tool call.
    Error,
    /// Non-fatal issue or spec recommendation; does not fail the tool call.
    Warning,
}

/// One structured glTF 2.0 validation finding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GltfFinding {
    /// Finding severity (`error` or `warning`).
    pub severity: Severity,
    /// Stable machine-readable finding code (e.g. `ACCESSOR_OUT_OF_BOUNDS`).
    pub code: String,
    /// RFC 6901 JSON pointer or container location (e.g. `/accessors/0`, `/header/length`).
    pub pointer: String,
    /// Human-readable description of the finding.
    pub message: String,
}

/// Structured glTF 2.0 validation result returned in tool receipts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GltfValidationReport {
    /// Fatal specification errors.
    pub errors: Vec<GltfFinding>,
    /// Non-fatal warnings.
    pub warnings: Vec<GltfFinding>,
}

impl GltfValidationReport {
    /// Returns `true` if validation produced zero errors (warnings may still be present).
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }

    /// Returns `true` if validation produced neither errors nor warnings.
    pub fn is_empty(&self) -> bool {
        self.errors.is_empty() && self.warnings.is_empty()
    }

    /// Short human-readable summary line for `Receipt::notes`, e.g. `gltf: 0 errors, 2 warnings`.
    pub fn summary_line(&self) -> String {
        format!(
            "gltf: {} errors, {} warnings",
            self.errors.len(),
            self.warnings.len()
        )
    }

    /// Ordered, deduplicated list of error codes in this report.
    pub fn error_codes(&self) -> Vec<&str> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for f in &self.errors {
            if seen.insert(f.code.as_str()) {
                out.push(f.code.as_str());
            }
        }
        out
    }

    /// Concise error message for failed tool output, naming the codes and leading findings.
    pub fn format_error_summary(&self) -> String {
        let codes = self.error_codes().join(", ");
        let preview: Vec<String> = self
            .errors
            .iter()
            .take(3)
            .map(|f| {
                if f.pointer.is_empty() {
                    format!("{}: {}", f.code, f.message)
                } else {
                    format!("{} at {}: {}", f.code, f.pointer, f.message)
                }
            })
            .collect();
        let more = if self.errors.len() > 3 {
            format!(" (+{} more)", self.errors.len() - 3)
        } else {
            String::new()
        };
        format!(
            "glTF 2.0 validation failed ({} error{}, codes: [{}]): {}{}",
            self.errors.len(),
            if self.errors.len() == 1 { "" } else { "s" },
            codes,
            preview.join("; "),
            more
        )
    }

    fn error(&mut self, code: &str, pointer: impl Into<String>, message: impl Into<String>) {
        self.errors.push(GltfFinding {
            severity: Severity::Error,
            code: code.to_owned(),
            pointer: pointer.into(),
            message: message.into(),
        });
    }

    fn warn(&mut self, code: &str, pointer: impl Into<String>, message: impl Into<String>) {
        self.warnings.push(GltfFinding {
            severity: Severity::Warning,
            code: code.to_owned(),
            pointer: pointer.into(),
            message: message.into(),
        });
    }
}

/// Validate a binary glTF 2.0 (`.glb`) payload in pure Rust.
///
/// Never mutates `bytes`, never spawns external processes, and never performs I/O.
pub fn validate_glb(bytes: &[u8]) -> GltfValidationReport {
    let mut report = GltfValidationReport::default();

    // Stage A: GLB binary container header and chunk consistency.
    let Some(GlbChunks {
        json: json_chunk,
        bin: bin_chunk,
        container_clean,
    }) = validate_glb_container(bytes, &mut report)
    else {
        return report;
    };

    // Stage B: Raw JSON syntax & required-field checks (catches fields `gltf-json` defaults).
    let raw_json: serde_json::Value = match serde_json::from_slice(json_chunk) {
        Ok(v) => v,
        Err(e) => {
            report.error(
                "JSON_SYNTAX_ERROR",
                "/chunks/0",
                format!("invalid JSON chunk: {e}"),
            );
            return report;
        }
    };
    validate_raw_json(&raw_json, &mut report);

    // Stage C: `gltf` crate parsing and `gltf::json::validation::Validate`.
    // When the container passed Stage A cleanly, also exercise `gltf::Glb::from_slice`.
    let json_slice_for_gltf: &[u8] = if container_clean {
        match gltf::Glb::from_slice(bytes) {
            Ok(glb) => {
                // `glb.json` borrows directly from `bytes` (zero-copy).
                debug_assert_eq!(glb.json.as_ref(), json_chunk);
                json_chunk
            }
            Err(e) => {
                report.error(
                    "GLB_PARSE_ERROR",
                    "/header",
                    format!("gltf::Glb::from_slice rejected container: {e}"),
                );
                return report;
            }
        }
    } else {
        json_chunk
    };

    let root: gltf::json::Root = match gltf::json::deserialize::from_slice(json_slice_for_gltf) {
        Ok(r) => r,
        Err(e) => {
            let msg = e.to_string();
            let code = if msg.contains("missing field") {
                "MISSING_REQUIRED_FIELD"
            } else {
                "SCHEMA_DESERIALIZE_ERROR"
            };
            report.error(code, "", format!("glTF JSON schema error: {msg}"));
            return report;
        }
    };

    // Guard against an upstream panic in `gltf-json 1.4.1`'s `primitive_validate_hook`,
    // which indexes `root.accessors[pos_accessor_index.value()]` without bounds-checking.
    let mut oob_position = false;
    for (mi, mesh) in root.meshes.iter().enumerate() {
        for (pi, prim) in mesh.primitives.iter().enumerate() {
            if let Some(pos_idx) = prim.attributes.get(&Checked::Valid(Semantic::Positions))
                && pos_idx.value() >= root.accessors.len()
            {
                oob_position = true;
                report.error(
                    "GLTF_INDEX_OUT_OF_BOUNDS",
                    format!("/meshes/{mi}/primitives/{pi}/attributes/POSITION"),
                    format!(
                        "POSITION accessor index {} is out of bounds (accessors len {})",
                        pos_idx.value(),
                        root.accessors.len()
                    ),
                );
            }
        }
    }

    if !oob_position {
        root.validate(&root, gltf::json::Path::new, &mut |path, err| {
            let pointer = gltf_path_to_pointer(path().as_str());
            let code = match err {
                GltfValError::IndexOutOfBounds => "GLTF_INDEX_OUT_OF_BOUNDS",
                GltfValError::Invalid => "GLTF_INVALID_VALUE",
                GltfValError::Missing => "GLTF_MISSING_REQUIRED",
                GltfValError::Oversize => "GLTF_OVERSIZE",
                GltfValError::Unsupported => "GLTF_UNSUPPORTED_EXTENSION",
            };
            report.error(code, pointer, err.to_string());
        });
    }

    // Stage D: Pure-Rust buffer, bufferView, accessor, primitive, index, and graph checks.
    validate_buffers(&root, bin_chunk, &mut report);
    validate_buffer_views(&root, &mut report);
    validate_accessors(&root, bin_chunk, &mut report);
    validate_meshes_and_primitives(&root, bin_chunk, &mut report);
    validate_scene_graph_and_usage(&root, &mut report);

    report
}

struct GlbChunks<'a> {
    json: &'a [u8],
    bin: Option<&'a [u8]>,
    container_clean: bool,
}

fn validate_glb_container<'a>(
    bytes: &'a [u8],
    report: &mut GltfValidationReport,
) -> Option<GlbChunks<'a>> {
    let errors_before = report.errors.len();
    if bytes.len() < GLB_HEADER_LEN {
        report.error(
            "GLB_TOO_SHORT",
            "/header",
            format!(
                "GLB is {} bytes, shorter than the 12-byte header",
                bytes.len()
            ),
        );
        return None;
    }

    let magic = &bytes[0..4];
    if magic != GLB_MAGIC {
        report.error(
            "GLB_INVALID_MAGIC",
            "/header/magic",
            format!("invalid GLB magic {:?}, expected b\"glTF\"", magic),
        );
        return None;
    }

    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if version != GLB_VERSION_2 {
        report.error(
            "GLB_UNSUPPORTED_VERSION",
            "/header/version",
            format!("unsupported GLB version {version}, expected 2"),
        );
        return None;
    }

    let declared_len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    if declared_len < GLB_HEADER_LEN || declared_len != bytes.len() {
        report.error(
            "GLB_LENGTH_MISMATCH",
            "/header/length",
            format!(
                "GLB header length {declared_len} does not match actual byte length {}",
                bytes.len()
            ),
        );
    }
    if !declared_len.is_multiple_of(4) {
        report.error(
            "GLB_LENGTH_ALIGNMENT",
            "/header/length",
            format!("GLB header length {declared_len} is not a multiple of 4"),
        );
    }

    let mut offset = GLB_HEADER_LEN;
    if offset == bytes.len() {
        report.error(
            "GLB_MISSING_JSON_CHUNK",
            "/chunks",
            "GLB contains no chunks; a JSON chunk is required",
        );
        return None;
    }

    let mut json_chunk: Option<&'a [u8]> = None;
    let mut bin_chunk: Option<&'a [u8]> = None;
    let mut chunk_index: usize = 0;

    while offset < bytes.len() {
        let rem = bytes.len() - offset;
        if rem < CHUNK_HEADER_LEN {
            report.error(
                "GLB_CHUNK_TRUNCATED",
                format!("/chunks/{chunk_index}"),
                format!("truncated chunk header at byte {offset}: only {rem} byte(s) remaining"),
            );
            break;
        }
        let chunk_len = u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let chunk_type = &bytes[offset + 4..offset + 8];
        let data_start = offset + CHUNK_HEADER_LEN;

        if !chunk_len.is_multiple_of(4) {
            report.error(
                "GLB_CHUNK_ALIGNMENT",
                format!("/chunks/{chunk_index}/length"),
                format!("chunk {chunk_index} length {chunk_len} is not a multiple of 4"),
            );
        }

        let Some(data_end) = data_start.checked_add(chunk_len) else {
            report.error(
                "GLB_CHUNK_TRUNCATED",
                format!("/chunks/{chunk_index}/length"),
                format!("chunk {chunk_index} length {chunk_len} overflows"),
            );
            break;
        };
        if data_end > bytes.len() {
            report.error(
                "GLB_CHUNK_TRUNCATED",
                format!("/chunks/{chunk_index}/length"),
                format!(
                    "chunk {chunk_index} extends to byte {data_end}, past end of GLB ({} bytes)",
                    bytes.len()
                ),
            );
            break;
        }

        let payload = &bytes[data_start..data_end];
        if chunk_index == 0 {
            if chunk_type != CHUNK_TYPE_JSON {
                report.error(
                    "GLB_FIRST_CHUNK_NOT_JSON",
                    "/chunks/0/type",
                    format!("first GLB chunk must be JSON, found {:?}", chunk_type),
                );
                return None;
            }
            check_json_chunk_padding(payload, report);
            json_chunk = Some(payload);
        } else if chunk_type == CHUNK_TYPE_BIN {
            if bin_chunk.is_some() {
                report.error(
                    "GLB_DUPLICATE_CHUNK",
                    format!("/chunks/{chunk_index}/type"),
                    "duplicate BIN chunk in GLB",
                );
            } else {
                bin_chunk = Some(payload);
            }
        } else if chunk_type == CHUNK_TYPE_JSON {
            report.error(
                "GLB_DUPLICATE_CHUNK",
                format!("/chunks/{chunk_index}/type"),
                "duplicate JSON chunk in GLB",
            );
        } else {
            report.warn(
                "GLB_UNKNOWN_CHUNK",
                format!("/chunks/{chunk_index}/type"),
                format!(
                    "unknown GLB chunk type 0x{:08X} ({} bytes)",
                    u32::from_le_bytes([
                        chunk_type[0],
                        chunk_type[1],
                        chunk_type[2],
                        chunk_type[3],
                    ]),
                    chunk_len
                ),
            );
        }

        offset = data_end;
        chunk_index += 1;
    }

    let container_clean = report.errors.len() == errors_before;
    json_chunk.map(|json| GlbChunks {
        json,
        bin: bin_chunk,
        container_clean,
    })
}

fn check_json_chunk_padding(json_chunk: &[u8], report: &mut GltfValidationReport) {
    // Per glTF 2.0 §4.4.3.2, JSON chunk trailing alignment bytes must be ASCII space (0x20).
    let Some(last_non_ws) = json_chunk
        .iter()
        .rposition(|&b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0))
    else {
        return;
    };
    let trailing = &json_chunk[last_non_ws + 1..];
    if trailing.iter().any(|&b| b != b' ') {
        report.warn(
            "GLB_JSON_PADDING_INVALID",
            "/chunks/0",
            "JSON chunk trailing padding contains non-space (non-0x20) byte(s)",
        );
    }
}

fn validate_raw_json(raw: &serde_json::Value, report: &mut GltfValidationReport) {
    let Some(obj) = raw.as_object() else {
        report.error(
            "JSON_ROOT_NOT_OBJECT",
            "",
            "glTF JSON root must be a JSON object",
        );
        return;
    };

    match obj.get("asset").and_then(serde_json::Value::as_object) {
        None => {
            report.error(
                "MISSING_REQUIRED_FIELD",
                "/asset",
                "missing required top-level `asset` object",
            );
        }
        Some(asset) => match asset.get("version").and_then(serde_json::Value::as_str) {
            None => {
                report.error(
                    "MISSING_REQUIRED_FIELD",
                    "/asset/version",
                    "missing required `asset.version` string",
                );
            }
            Some(ver) => {
                let mut parts = ver.split('.');
                let major = parts.next().and_then(|p| p.parse::<u32>().ok());
                let minor = parts.next().and_then(|p| p.parse::<u32>().ok());
                let extra = parts.next();
                if major != Some(2) || minor.is_none() || extra.is_some() {
                    report.error(
                        "ASSET_VERSION_INVALID",
                        "/asset/version",
                        format!("unsupported glTF asset.version '{ver}', expected '2.x'"),
                    );
                }
            }
        },
    }

    // `gltf-json` marks `Buffer::byte_length` with `#[serde(default)]`, so check raw JSON
    // explicitly to ensure `byteLength` is actually present on every buffer object.
    if let Some(buffers) = obj.get("buffers").and_then(serde_json::Value::as_array) {
        for (i, buf) in buffers.iter().enumerate() {
            if let Some(bobj) = buf.as_object()
                && !bobj.contains_key("byteLength")
            {
                report.error(
                    "MISSING_REQUIRED_FIELD",
                    format!("/buffers/{i}/byteLength"),
                    "buffer object is missing required `byteLength` field",
                );
            }
        }
    }
}

fn validate_buffers(
    root: &gltf::json::Root,
    bin_chunk: Option<&[u8]>,
    report: &mut GltfValidationReport,
) {
    for (bi, buf) in root.buffers.iter().enumerate() {
        let byte_len = buf.byte_length.0;
        if byte_len == 0 {
            let already_missing = report.errors.iter().any(|f| {
                f.code == "MISSING_REQUIRED_FIELD"
                    && f.pointer == format!("/buffers/{bi}/byteLength")
            });
            if !already_missing {
                report.error(
                    "BUFFER_BYTE_LENGTH_ZERO",
                    format!("/buffers/{bi}/byteLength"),
                    "buffer byteLength must be >= 1",
                );
            }
        }

        if buf.uri.is_none() {
            if bi != 0 {
                report.error(
                    "GLB_BIN_BUFFER_INDEX_INVALID",
                    format!("/buffers/{bi}"),
                    "only buffers[0] may omit `uri` to reference the GLB BIN chunk",
                );
                continue;
            }
            match bin_chunk {
                None => {
                    if byte_len > 0 {
                        report.error(
                            "GLB_BIN_BUFFER_MISSING",
                            "/buffers/0",
                            format!(
                                "buffers[0] declares byteLength={byte_len} without a URI, but GLB has no BIN chunk"
                            ),
                        );
                    }
                }
                Some(bin) => {
                    if u128::from(byte_len) > bin.len() as u128 {
                        report.error(
                            "GLB_BIN_BUFFER_SHORT",
                            "/buffers/0/byteLength",
                            format!(
                                "buffers[0].byteLength ({byte_len}) exceeds GLB BIN chunk length ({})",
                                bin.len()
                            ),
                        );
                    } else {
                        let used = byte_len as usize;
                        let pad = &bin[used..];
                        if pad.len() > 3 {
                            report.warn(
                                "GLB_BIN_BUFFER_EXCESS_PADDING",
                                "/chunks/1",
                                format!(
                                    "BIN chunk has {} trailing bytes beyond buffers[0].byteLength (expected at most 3 alignment bytes)",
                                    pad.len()
                                ),
                            );
                        }
                        if pad.iter().any(|&b| b != 0) {
                            report.warn(
                                "GLB_BIN_PADDING_INVALID",
                                "/chunks/1",
                                "BIN chunk trailing padding contains non-zero byte(s)",
                            );
                        }
                    }
                }
            }
        } else {
            report.warn(
                "BUFFER_EXTERNAL_URI",
                format!("/buffers/{bi}/uri"),
                "GLB buffer specifies a `uri` instead of using the embedded BIN chunk",
            );
        }
    }
}

fn validate_buffer_views(root: &gltf::json::Root, report: &mut GltfValidationReport) {
    for (bvi, bv) in root.buffer_views.iter().enumerate() {
        let bv_off = u128::from(bv.byte_offset.map_or(0, |o| o.0));
        let bv_len = u128::from(bv.byte_length.0);
        if bv_len == 0 {
            report.error(
                "BUFFER_VIEW_EMPTY",
                format!("/bufferViews/{bvi}/byteLength"),
                "bufferView byteLength must be >= 1",
            );
        }

        if let Some(buf) = root.buffers.get(bv.buffer.value()) {
            let buf_len = u128::from(buf.byte_length.0);
            if bv_off + bv_len > buf_len {
                report.error(
                    "BUFFER_VIEW_OUT_OF_BOUNDS",
                    format!("/bufferViews/{bvi}"),
                    format!(
                        "bufferView range [{bv_off}..{}) exceeds buffer {} byteLength ({buf_len})",
                        bv_off + bv_len,
                        bv.buffer.value()
                    ),
                );
            }
        }

        if let Some(stride) = bv.byte_stride {
            if !stride.0.is_multiple_of(4) {
                report.error(
                    "BUFFER_VIEW_STRIDE_ALIGNMENT",
                    format!("/bufferViews/{bvi}/byteStride"),
                    format!(
                        "bufferView byteStride ({}) must be a multiple of 4",
                        stride.0
                    ),
                );
            }
            if bv.target == Some(Checked::Valid(BufferTarget::ElementArrayBuffer)) {
                report.error(
                    "BUFFER_VIEW_STRIDE_FORBIDDEN_TARGET",
                    format!("/bufferViews/{bvi}/byteStride"),
                    "bufferView with target ELEMENT_ARRAY_BUFFER must not define byteStride",
                );
            }
        }
    }
}

fn validate_accessors(
    root: &gltf::json::Root,
    bin_chunk: Option<&[u8]>,
    report: &mut GltfValidationReport,
) {
    for (ai, acc) in root.accessors.iter().enumerate() {
        let count = u128::from(acc.count.0);
        if count == 0 {
            report.error(
                "ACCESSOR_COUNT_ZERO",
                format!("/accessors/{ai}/count"),
                "accessor count must be >= 1",
            );
        }

        let (Checked::Valid(comp), Checked::Valid(acc_type)) = (acc.component_type, acc.type_)
        else {
            continue;
        };
        let comp_type = comp.0;
        let comp_size = component_byte_size(comp_type);
        let elem_size = element_byte_size(comp_type, acc_type);
        let num_comps = type_component_count(acc_type);

        // Validate min/max arrays if present (must be finite numbers of the right arity, min <= max).
        let parsed_min = acc
            .min
            .as_ref()
            .and_then(|v| validate_min_max_array(v, num_comps, ai, "min", report));
        let parsed_max = acc
            .max
            .as_ref()
            .and_then(|v| validate_min_max_array(v, num_comps, ai, "max", report));
        if let (Some(mins), Some(maxs)) = (&parsed_min, &parsed_max) {
            for k in 0..num_comps {
                if mins[k] > maxs[k] {
                    report.error(
                        "ACCESSOR_MIN_MAX_INVALID",
                        format!("/accessors/{ai}"),
                        format!(
                            "accessor min[{k}] ({}) exceeds max[{k}] ({})",
                            mins[k], maxs[k]
                        ),
                    );
                }
            }
        }

        // Validate sparse accessor bounds if present.
        if let Some(sp) = &acc.sparse {
            let sp_count = u128::from(sp.count.0);
            if sp_count == 0 || sp_count > count {
                report.error(
                    "ACCESSOR_SPARSE_COUNT_INVALID",
                    format!("/accessors/{ai}/sparse/count"),
                    format!("sparse count ({sp_count}) must be in 1..={count}"),
                );
            }
            if let (Checked::Valid(idx_ct), Some(idx_bv)) = (
                sp.indices.component_type,
                root.buffer_views.get(sp.indices.buffer_view.value()),
            ) {
                let idx_sz = component_byte_size(idx_ct.0) as u128;
                let idx_off = u128::from(sp.indices.byte_offset.0);
                if sp_count > 0 && idx_off + sp_count * idx_sz > u128::from(idx_bv.byte_length.0) {
                    report.error(
                        "ACCESSOR_OUT_OF_BOUNDS",
                        format!("/accessors/{ai}/sparse/indices"),
                        "sparse indices exceed bufferView byteLength",
                    );
                }
            }
            if let Some(val_bv) = root.buffer_views.get(sp.values.buffer_view.value()) {
                let val_off = u128::from(sp.values.byte_offset.0);
                if sp_count > 0
                    && val_off + sp_count * elem_size as u128 > u128::from(val_bv.byte_length.0)
                {
                    report.error(
                        "ACCESSOR_OUT_OF_BOUNDS",
                        format!("/accessors/{ai}/sparse/values"),
                        "sparse values exceed bufferView byteLength",
                    );
                }
            }
        }

        let Some(bv_idx) = acc.buffer_view else {
            continue;
        };
        let acc_off = u128::from(acc.byte_offset.map_or(0, |o| o.0));
        if acc_off % comp_size as u128 != 0 {
            report.error(
                "ACCESSOR_OFFSET_ALIGNMENT",
                format!("/accessors/{ai}/byteOffset"),
                format!(
                    "accessor byteOffset ({acc_off}) is not a multiple of component size ({comp_size})"
                ),
            );
        }

        let Some(bv) = root.buffer_views.get(bv_idx.value()) else {
            continue;
        };
        let bv_off = u128::from(bv.byte_offset.map_or(0, |o| o.0));
        let bv_len = u128::from(bv.byte_length.0);
        if (bv_off + acc_off) % comp_size as u128 != 0 {
            report.error(
                "ACCESSOR_OFFSET_ALIGNMENT",
                format!("/accessors/{ai}/byteOffset"),
                format!(
                    "effective byte offset (bufferView {bv_off} + accessor {acc_off}) is not a multiple of component size ({comp_size})"
                ),
            );
        }

        let effective_stride = if let Some(stride) = bv.byte_stride {
            if stride.0 < elem_size {
                report.error(
                    "ACCESSOR_STRIDE_TOO_SMALL",
                    format!("/accessors/{ai}"),
                    format!(
                        "bufferView byteStride ({}) is smaller than accessor element size ({elem_size})",
                        stride.0
                    ),
                );
                continue;
            }
            stride.0 as u128
        } else {
            elem_size as u128
        };

        if count == 0 {
            continue;
        }
        let needed = acc_off + (count - 1) * effective_stride + elem_size as u128;
        if needed > bv_len {
            report.error(
                "ACCESSOR_OUT_OF_BOUNDS",
                format!("/accessors/{ai}"),
                format!(
                    "accessor requires {needed} bytes within bufferView {} (byteLength {bv_len})",
                    bv_idx.value()
                ),
            );
            continue;
        }

        let buf_idx = bv.buffer.value();
        let Some(buf) = root.buffers.get(buf_idx) else {
            continue;
        };
        let abs_start = bv_off + acc_off;
        let abs_end = bv_off + needed;
        if abs_end > u128::from(buf.byte_length.0) {
            report.error(
                "ACCESSOR_OUT_OF_BOUNDS",
                format!("/accessors/{ai}"),
                format!(
                    "accessor byte range [{abs_start}..{abs_end}) exceeds buffer {buf_idx} byteLength ({})",
                    buf.byte_length.0
                ),
            );
            continue;
        }

        // For F32 accessors backed by the embedded BIN chunk, verify all float values are finite
        // and check declared `min`/`max` against actual data.
        if comp_type == ComponentType::F32
            && acc.sparse.is_none()
            && buf_idx == 0
            && buf.uri.is_none()
            && let Some(bin) = bin_chunk
            && abs_end <= bin.len() as u128
        {
            validate_f32_accessor_data(
                bin,
                abs_start as usize,
                count as usize,
                effective_stride as usize,
                acc_type,
                num_comps,
                parsed_min.as_deref(),
                parsed_max.as_deref(),
                ai,
                report,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_f32_accessor_data(
    bin: &[u8],
    start: usize,
    count: usize,
    stride: usize,
    acc_type: AccessorType,
    num_comps: usize,
    declared_min: Option<&[f64]>,
    declared_max: Option<&[f64]>,
    accessor_index: usize,
    report: &mut GltfValidationReport,
) {
    let mut non_finite_count: usize = 0;
    let mut first_non_finite: Option<(usize, usize, f32)> = None;
    let check_bounds = declared_min.is_some() || declared_max.is_some();
    let mut actual_min = if check_bounds {
        vec![f64::INFINITY; num_comps]
    } else {
        Vec::new()
    };
    let mut actual_max = if check_bounds {
        vec![f64::NEG_INFINITY; num_comps]
    } else {
        Vec::new()
    };

    // Fast path for non-matrix types (SCALAR, VEC2, VEC3, VEC4): components are contiguous.
    let col_info = match acc_type {
        AccessorType::Mat2 => Some((2usize, 2usize, 8usize)),
        AccessorType::Mat3 => Some((3usize, 3usize, 12usize)),
        AccessorType::Mat4 => Some((4usize, 4usize, 16usize)),
        _ => None,
    };

    for i in 0..count {
        let base = start + i * stride;
        if let Some((cols, rows, col_stride)) = col_info {
            for c in 0..cols {
                for r in 0..rows {
                    let k = c * rows + r;
                    let off = base + c * col_stride + r * 4;
                    let v =
                        f32::from_le_bytes([bin[off], bin[off + 1], bin[off + 2], bin[off + 3]]);
                    if !v.is_finite() {
                        non_finite_count += 1;
                        if first_non_finite.is_none() {
                            first_non_finite = Some((i, k, v));
                        }
                    } else if check_bounds {
                        let vf = f64::from(v);
                        if vf < actual_min[k] {
                            actual_min[k] = vf;
                        }
                        if vf > actual_max[k] {
                            actual_max[k] = vf;
                        }
                    }
                }
            }
        } else {
            for k in 0..num_comps {
                let off = base + k * 4;
                let v = f32::from_le_bytes([bin[off], bin[off + 1], bin[off + 2], bin[off + 3]]);
                if !v.is_finite() {
                    non_finite_count += 1;
                    if first_non_finite.is_none() {
                        first_non_finite = Some((i, k, v));
                    }
                } else if check_bounds {
                    let vf = f64::from(v);
                    if vf < actual_min[k] {
                        actual_min[k] = vf;
                    }
                    if vf > actual_max[k] {
                        actual_max[k] = vf;
                    }
                }
            }
        }
    }

    if let Some((elem_i, comp_k, val)) = first_non_finite {
        report.error(
            "ACCESSOR_NON_FINITE_VALUE",
            format!("/accessors/{accessor_index}"),
            format!(
                "accessor contains {non_finite_count} non-finite float value(s) (first at element {elem_i}[{comp_k}] = {val})"
            ),
        );
        return;
    }

    if let Some(dmin) = declared_min {
        for (k, (&decl, &act)) in dmin.iter().zip(actual_min.iter()).enumerate() {
            let tol = 1e-5 * act.abs().max(decl.abs()).max(1.0);
            if (decl - act).abs() > tol {
                report.error(
                    "ACCESSOR_BOUNDS_MISMATCH",
                    format!("/accessors/{accessor_index}/min"),
                    format!(
                        "declared min[{k}] ({decl}) does not match actual buffer minimum ({act})"
                    ),
                );
                break;
            }
        }
    }
    if let Some(dmax) = declared_max {
        for (k, (&decl, &act)) in dmax.iter().zip(actual_max.iter()).enumerate() {
            let tol = 1e-5 * act.abs().max(decl.abs()).max(1.0);
            if (decl - act).abs() > tol {
                report.error(
                    "ACCESSOR_BOUNDS_MISMATCH",
                    format!("/accessors/{accessor_index}/max"),
                    format!(
                        "declared max[{k}] ({decl}) does not match actual buffer maximum ({act})"
                    ),
                );
                break;
            }
        }
    }
}

fn validate_min_max_array(
    val: &serde_json::Value,
    expected_len: usize,
    accessor_index: usize,
    field: &str,
    report: &mut GltfValidationReport,
) -> Option<Vec<f64>> {
    let Some(arr) = val.as_array() else {
        report.error(
            "ACCESSOR_MIN_MAX_INVALID",
            format!("/accessors/{accessor_index}/{field}"),
            format!("accessor `{field}` must be a JSON array of {expected_len} finite numbers"),
        );
        return None;
    };
    if arr.len() != expected_len {
        report.error(
            "ACCESSOR_MIN_MAX_INVALID",
            format!("/accessors/{accessor_index}/{field}"),
            format!(
                "accessor `{field}` has {} element(s), expected {expected_len}",
                arr.len()
            ),
        );
        return None;
    }
    let mut out = Vec::with_capacity(expected_len);
    for (k, item) in arr.iter().enumerate() {
        match item.as_f64() {
            Some(v) if v.is_finite() => out.push(v),
            _ => {
                report.error(
                    "ACCESSOR_MIN_MAX_INVALID",
                    format!("/accessors/{accessor_index}/{field}/{k}"),
                    format!("accessor `{field}[{k}]` is not a finite number"),
                );
                return None;
            }
        }
    }
    Some(out)
}

fn validate_meshes_and_primitives(
    root: &gltf::json::Root,
    bin_chunk: Option<&[u8]>,
    report: &mut GltfValidationReport,
) {
    let mut checked_normal_accessors = HashSet::new();

    for (mi, mesh) in root.meshes.iter().enumerate() {
        if mesh.primitives.is_empty() {
            report.error(
                "MESH_NO_PRIMITIVES",
                format!("/meshes/{mi}/primitives"),
                "mesh must contain at least one primitive",
            );
        }

        for (pi, prim) in mesh.primitives.iter().enumerate() {
            let mut vertex_count: Option<u64> = None;
            for (sem, acc_idx) in &prim.attributes {
                let Some(acc) = root.accessors.get(acc_idx.value()) else {
                    continue;
                };
                match vertex_count {
                    None => vertex_count = Some(acc.count.0),
                    Some(expected) if acc.count.0 != expected => {
                        report.error(
                            "PRIMITIVE_ATTRIBUTE_COUNT_MISMATCH",
                            format!("/meshes/{mi}/primitives/{pi}/attributes"),
                            format!(
                                "primitive attribute accessor {} has count {}, expected {expected}",
                                acc_idx.value(),
                                acc.count.0
                            ),
                        );
                    }
                    Some(_) => {}
                }

                if *sem == Checked::Valid(Semantic::Positions) {
                    let valid_pos_type = acc.type_ == Checked::Valid(AccessorType::Vec3)
                        && matches!(
                            acc.component_type,
                            Checked::Valid(ct) if ct.0 == ComponentType::F32
                        );
                    if !valid_pos_type {
                        report.error(
                            "PRIMITIVE_POSITION_FORMAT",
                            format!("/meshes/{mi}/primitives/{pi}/attributes/POSITION"),
                            "POSITION accessor must have type VEC3 and componentType FLOAT (5126)",
                        );
                    }
                }

                if *sem == Checked::Valid(Semantic::Normals)
                    && checked_normal_accessors.insert(acc_idx.value())
                {
                    check_normals_unit_length(root, acc_idx.value(), bin_chunk, report);
                }
            }

            let Some(idx_acc_idx) = prim.indices else {
                continue;
            };
            let Some(idx_acc) = root.accessors.get(idx_acc_idx.value()) else {
                continue;
            };

            if idx_acc.type_ != Checked::Valid(AccessorType::Scalar) {
                report.error(
                    "PRIMITIVE_INDEX_TYPE",
                    format!("/meshes/{mi}/primitives/{pi}/indices"),
                    "primitive indices accessor must have type SCALAR",
                );
                continue;
            }
            let comp_type = match idx_acc.component_type {
                Checked::Valid(ct)
                    if matches!(
                        ct.0,
                        ComponentType::U8 | ComponentType::U16 | ComponentType::U32
                    ) =>
                {
                    ct.0
                }
                _ => {
                    report.error(
                        "PRIMITIVE_INDEX_COMPONENT_TYPE",
                        format!("/meshes/{mi}/primitives/{pi}/indices"),
                        "primitive indices accessor must use UNSIGNED_BYTE, UNSIGNED_SHORT, or UNSIGNED_INT",
                    );
                    continue;
                }
            };
            if idx_acc.normalized {
                report.error(
                    "PRIMITIVE_INDEX_NORMALIZED",
                    format!("/meshes/{mi}/primitives/{pi}/indices"),
                    "primitive indices accessor must not be normalized",
                );
            }

            let idx_count = idx_acc.count.0;
            if let Checked::Valid(mode) = prim.mode {
                let bad_topology = match mode {
                    PrimitiveMode::Triangles => idx_count % 3 != 0,
                    PrimitiveMode::Lines => idx_count % 2 != 0,
                    PrimitiveMode::TriangleStrip | PrimitiveMode::TriangleFan => idx_count < 3,
                    PrimitiveMode::LineStrip | PrimitiveMode::LineLoop => idx_count < 2,
                    PrimitiveMode::Points => false,
                };
                if bad_topology {
                    report.error(
                        "PRIMITIVE_INDEX_COUNT_INVALID",
                        format!("/meshes/{mi}/primitives/{pi}/indices"),
                        format!(
                            "primitive index count ({idx_count}) is incompatible with mode {mode:?}"
                        ),
                    );
                }
            }

            let Some(vcount) = vertex_count else {
                continue;
            };
            if idx_acc.sparse.is_some() {
                continue;
            }
            let Some(bv_idx) = idx_acc.buffer_view else {
                continue;
            };
            let Some(bv) = root.buffer_views.get(bv_idx.value()) else {
                continue;
            };
            if bv.buffer.value() != 0 {
                continue;
            }
            let Some(buf) = root.buffers.first() else {
                continue;
            };
            if buf.uri.is_some() {
                continue;
            }
            let Some(bin) = bin_chunk else {
                continue;
            };

            let comp_size = component_byte_size(comp_type);
            let bv_off = u128::from(bv.byte_offset.map_or(0, |o| o.0));
            let acc_off = u128::from(idx_acc.byte_offset.map_or(0, |o| o.0));
            let needed = acc_off + u128::from(idx_count) * comp_size as u128;
            if needed > u128::from(bv.byte_length.0) || bv_off + needed > bin.len() as u128 {
                continue;
            }
            let start = (bv_off + acc_off) as usize;
            let restart_sentinel: u64 = match comp_type {
                ComponentType::U8 => u64::from(u8::MAX),
                ComponentType::U16 => u64::from(u16::MAX),
                ComponentType::U32 => u64::from(u32::MAX),
                _ => unreachable!(),
            };

            let mut bad_count: usize = 0;
            let mut first_bad: Option<(u64, u64)> = None;
            let mut restart_count: usize = 0;
            let mut first_restart: Option<u64> = None;

            for i in 0..idx_count {
                let off = start + (i as usize) * comp_size;
                let idx_val: u64 = match comp_type {
                    ComponentType::U8 => u64::from(bin[off]),
                    ComponentType::U16 => u64::from(u16::from_le_bytes([bin[off], bin[off + 1]])),
                    ComponentType::U32 => u64::from(u32::from_le_bytes([
                        bin[off],
                        bin[off + 1],
                        bin[off + 2],
                        bin[off + 3],
                    ])),
                    _ => unreachable!(),
                };
                if idx_val >= vcount {
                    bad_count += 1;
                    if first_bad.is_none() {
                        first_bad = Some((i, idx_val));
                    }
                } else if idx_val == restart_sentinel {
                    restart_count += 1;
                    if first_restart.is_none() {
                        first_restart = Some(i);
                    }
                }
            }

            if let Some((pos, val)) = first_bad {
                report.error(
                    "PRIMITIVE_INDEX_OUT_OF_RANGE",
                    format!("/meshes/{mi}/primitives/{pi}/indices"),
                    format!(
                        "{bad_count} index value(s) out of range (first at indices[{pos}] = {val}, vertex count is {vcount})"
                    ),
                );
            }
            if let Some(pos) = first_restart {
                report.error(
                    "PRIMITIVE_INDEX_RESTART_VALUE",
                    format!("/meshes/{mi}/primitives/{pi}/indices"),
                    format!(
                        "{restart_count} index value(s) equal forbidden primitive restart sentinel {restart_sentinel} (first at indices[{pos}])"
                    ),
                );
            }
        }
    }
}

fn check_normals_unit_length(
    root: &gltf::json::Root,
    acc_index: usize,
    bin_chunk: Option<&[u8]>,
    report: &mut GltfValidationReport,
) {
    let Some(acc) = root.accessors.get(acc_index) else {
        return;
    };
    if acc.sparse.is_some()
        || acc.type_ != Checked::Valid(AccessorType::Vec3)
        || !matches!(acc.component_type, Checked::Valid(ct) if ct.0 == ComponentType::F32)
    {
        return;
    }
    let Some(bv_idx) = acc.buffer_view else {
        return;
    };
    let Some(bv) = root.buffer_views.get(bv_idx.value()) else {
        return;
    };
    if bv.buffer.value() != 0 || root.buffers.first().is_none_or(|b| b.uri.is_some()) {
        return;
    }
    let Some(bin) = bin_chunk else {
        return;
    };
    let stride = bv.byte_stride.map_or(12usize, |s| s.0);
    if stride < 12 {
        return;
    }
    let count = acc.count.0 as usize;
    if count == 0 {
        return;
    }
    let bv_off = u128::from(bv.byte_offset.map_or(0, |o| o.0));
    let acc_off = u128::from(acc.byte_offset.map_or(0, |o| o.0));
    let needed = acc_off + (count as u128 - 1) * stride as u128 + 12;
    if needed > u128::from(bv.byte_length.0) || bv_off + needed > bin.len() as u128 {
        return;
    }
    let start = (bv_off + acc_off) as usize;
    let mut non_unit: usize = 0;
    let mut first_bad: Option<(usize, f32)> = None;

    for i in 0..count {
        let off = start + i * stride;
        let x = f32::from_le_bytes([bin[off], bin[off + 1], bin[off + 2], bin[off + 3]]);
        let y = f32::from_le_bytes([bin[off + 4], bin[off + 5], bin[off + 6], bin[off + 7]]);
        let z = f32::from_le_bytes([bin[off + 8], bin[off + 9], bin[off + 10], bin[off + 11]]);
        if !x.is_finite() || !y.is_finite() || !z.is_finite() {
            continue;
        }
        let len = (x * x + y * y + z * z).sqrt();
        if (len - 1.0).abs() > 0.05 {
            non_unit += 1;
            if first_bad.is_none() {
                first_bad = Some((i, len));
            }
        }
    }

    if let Some((idx, len)) = first_bad {
        report.warn(
            "NON_UNIT_NORMAL",
            format!("/accessors/{acc_index}"),
            format!(
                "{non_unit} normal vector(s) are not unit length (first at [{idx}] with length {len:.4})"
            ),
        );
    }
}

fn validate_scene_graph_and_usage(root: &gltf::json::Root, report: &mut GltfValidationReport) {
    if root.scene.is_none() && !root.scenes.is_empty() {
        report.warn(
            "MISSING_DEFAULT_SCENE",
            "/scene",
            "scenes array is non-empty but root `scene` default index is omitted",
        );
    }

    // Node cycle detection via 3-color DFS across all nodes.
    let n_nodes = root.nodes.len();
    let mut color = vec![0u8; n_nodes]; // 0 = unvisited, 1 = visiting, 2 = done
    let mut cycle_reported = false;
    for start in 0..n_nodes {
        if color[start] != 0 {
            continue;
        }
        let mut stack: Vec<(usize, usize)> = vec![(start, 0)];
        color[start] = 1;
        while let Some((u, child_pos)) = stack.last_mut() {
            let children = root.nodes[*u].children.as_deref().unwrap_or(&[]);
            if *child_pos < children.len() {
                let c_idx = children[*child_pos].value();
                *child_pos += 1;
                if c_idx >= n_nodes {
                    continue;
                }
                if color[c_idx] == 1 && !cycle_reported {
                    cycle_reported = true;
                    report.error(
                        "NODE_HIERARCHY_CYCLE",
                        format!("/nodes/{u}/children"),
                        format!("cycle detected in node hierarchy involving node {c_idx}"),
                    );
                } else if color[c_idx] == 0 {
                    color[c_idx] = 1;
                    stack.push((c_idx, 0));
                }
            } else {
                color[*u] = 2;
                stack.pop();
            }
        }
    }

    // Reachability for non-fatal UNUSED_OBJECT warnings.
    let mut used_nodes = vec![false; root.nodes.len()];
    let mut node_queue: Vec<usize> = Vec::new();
    for scene in &root.scenes {
        for n in &scene.nodes {
            let idx = n.value();
            if idx < used_nodes.len() && !used_nodes[idx] {
                used_nodes[idx] = true;
                node_queue.push(idx);
            }
        }
    }
    while let Some(u) = node_queue.pop() {
        if let Some(children) = &root.nodes[u].children {
            for c in children {
                let idx = c.value();
                if idx < used_nodes.len() && !used_nodes[idx] {
                    used_nodes[idx] = true;
                    node_queue.push(idx);
                }
            }
        }
    }

    let mut used_meshes = vec![false; root.meshes.len()];
    let mut used_skins = vec![false; root.skins.len()];
    for node in &root.nodes {
        if let Some(m) = node.mesh
            && m.value() < used_meshes.len()
        {
            used_meshes[m.value()] = true;
        }
        if let Some(s) = node.skin
            && s.value() < used_skins.len()
        {
            used_skins[s.value()] = true;
        }
    }

    let mut used_materials = vec![false; root.materials.len()];
    let mut used_accessors = vec![false; root.accessors.len()];
    for mesh in &root.meshes {
        for prim in &mesh.primitives {
            if let Some(mat) = prim.material
                && mat.value() < used_materials.len()
            {
                used_materials[mat.value()] = true;
            }
            if let Some(idx) = prim.indices
                && idx.value() < used_accessors.len()
            {
                used_accessors[idx.value()] = true;
            }
            for acc in prim.attributes.values() {
                if acc.value() < used_accessors.len() {
                    used_accessors[acc.value()] = true;
                }
            }
            if let Some(targets) = &prim.targets {
                for t in targets {
                    for opt in [t.positions, t.normals, t.tangents] {
                        if let Some(a) = opt
                            && a.value() < used_accessors.len()
                        {
                            used_accessors[a.value()] = true;
                        }
                    }
                }
            }
        }
    }
    for skin in &root.skins {
        if let Some(ibm) = skin.inverse_bind_matrices
            && ibm.value() < used_accessors.len()
        {
            used_accessors[ibm.value()] = true;
        }
    }
    for anim in &root.animations {
        for sampler in &anim.samplers {
            if sampler.input.value() < used_accessors.len() {
                used_accessors[sampler.input.value()] = true;
            }
            if sampler.output.value() < used_accessors.len() {
                used_accessors[sampler.output.value()] = true;
            }
        }
    }

    let mut used_buffer_views = vec![false; root.buffer_views.len()];
    for acc in &root.accessors {
        if let Some(bv) = acc.buffer_view
            && bv.value() < used_buffer_views.len()
        {
            used_buffer_views[bv.value()] = true;
        }
        if let Some(sp) = &acc.sparse {
            if sp.indices.buffer_view.value() < used_buffer_views.len() {
                used_buffer_views[sp.indices.buffer_view.value()] = true;
            }
            if sp.values.buffer_view.value() < used_buffer_views.len() {
                used_buffer_views[sp.values.buffer_view.value()] = true;
            }
        }
    }
    for img in &root.images {
        if let Some(bv) = img.buffer_view
            && bv.value() < used_buffer_views.len()
        {
            used_buffer_views[bv.value()] = true;
        }
    }

    for (i, used) in used_nodes.iter().enumerate() {
        if !used {
            report.warn(
                "UNUSED_OBJECT",
                format!("/nodes/{i}"),
                "node is not referenced by any scene",
            );
        }
    }
    for (i, used) in used_meshes.iter().enumerate() {
        if !used {
            report.warn(
                "UNUSED_OBJECT",
                format!("/meshes/{i}"),
                "mesh is not referenced by any node",
            );
        }
    }
    for (i, used) in used_materials.iter().enumerate() {
        if !used {
            report.warn(
                "UNUSED_OBJECT",
                format!("/materials/{i}"),
                "material is not referenced by any primitive",
            );
        }
    }
    for (i, used) in used_accessors.iter().enumerate() {
        if !used {
            report.warn(
                "UNUSED_OBJECT",
                format!("/accessors/{i}"),
                "accessor is not referenced by any primitive, skin, or animation",
            );
        }
    }
    for (i, used) in used_buffer_views.iter().enumerate() {
        if !used {
            report.warn(
                "UNUSED_OBJECT",
                format!("/bufferViews/{i}"),
                "bufferView is not referenced by any accessor or image",
            );
        }
    }
}

fn component_byte_size(ct: ComponentType) -> usize {
    match ct {
        ComponentType::I8 | ComponentType::U8 => 1,
        ComponentType::I16 | ComponentType::U16 => 2,
        ComponentType::U32 | ComponentType::F32 => 4,
    }
}

fn type_component_count(ty: AccessorType) -> usize {
    match ty {
        AccessorType::Scalar => 1,
        AccessorType::Vec2 => 2,
        AccessorType::Vec3 => 3,
        AccessorType::Vec4 | AccessorType::Mat2 => 4,
        AccessorType::Mat3 => 9,
        AccessorType::Mat4 => 16,
    }
}

fn element_byte_size(ct: ComponentType, ty: AccessorType) -> usize {
    let cs = component_byte_size(ct);
    let align4 = |n: usize| (n + 3) & !3;
    match ty {
        AccessorType::Scalar => cs,
        AccessorType::Vec2 => 2 * cs,
        AccessorType::Vec3 => 3 * cs,
        AccessorType::Vec4 => 4 * cs,
        AccessorType::Mat2 => 2 * align4(2 * cs),
        AccessorType::Mat3 => 3 * align4(3 * cs),
        AccessorType::Mat4 => 4 * align4(4 * cs),
    }
}

/// Convert `gltf_json::Path` syntax (`meshes[0].primitives[0].attributes["POSITION"].min`)
/// to an RFC 6901 JSON Pointer (`/meshes/0/primitives/0/attributes/POSITION/min`).
fn gltf_path_to_pointer(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(raw.len() + 8);
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'.' => {
                i += 1;
            }
            b'[' => {
                i += 1;
                if i < bytes.len() && bytes[i] == b'"' {
                    i += 1;
                    let start = i;
                    while i < bytes.len() && bytes[i] != b'"' {
                        i += 1;
                    }
                    push_pointer_segment(&mut out, &raw[start..i]);
                    if i < bytes.len() && bytes[i] == b'"' {
                        i += 1;
                    }
                    if i < bytes.len() && bytes[i] == b']' {
                        i += 1;
                    }
                } else {
                    let start = i;
                    while i < bytes.len() && bytes[i] != b']' {
                        i += 1;
                    }
                    push_pointer_segment(&mut out, &raw[start..i]);
                    if i < bytes.len() && bytes[i] == b']' {
                        i += 1;
                    }
                }
            }
            b' ' => {
                // Stop before `gltf_json::Path::value_str` suffix (` = "..."`).
                break;
            }
            _ => {
                let start = i;
                while i < bytes.len() && !matches!(bytes[i], b'.' | b'[' | b' ') {
                    i += 1;
                }
                push_pointer_segment(&mut out, &raw[start..i]);
            }
        }
    }
    out
}

fn push_pointer_segment(out: &mut String, seg: &str) {
    out.push('/');
    for ch in seg.chars() {
        match ch {
            '~' => out.push_str("~0"),
            '/' => out.push_str("~1"),
            c => out.push(c),
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use crate::backend::{Dialect, EvalOpts, FormaKernel, Format, Kernel};

    /// Evaluate a simple forma script and export its valid GLB bytes.
    pub fn sample_valid_glb() -> Vec<u8> {
        let kernel = FormaKernel::new();
        let model = kernel
            .eval(
                "part_a = box(1, 1, 1)\npart_b = cyl(0.4, 1.2, at=(2, 0, 0))",
                Dialect::Pipe,
                &EvalOpts::default(),
            )
            .expect("eval sample");
        kernel.export(&model, Format::Glb).expect("export glb")
    }

    /// Split a valid GLB into `(json_value, bin_bytes)`.
    pub fn unpack_glb(bytes: &[u8]) -> (serde_json::Value, Vec<u8>) {
        let json_len = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
        let json_slice = &bytes[20..20 + json_len];
        let json: serde_json::Value = serde_json::from_slice(json_slice).expect("valid json");
        let bin_hdr = 20 + json_len;
        let bin = if bin_hdr + 8 <= bytes.len() {
            let bin_len = u32::from_le_bytes([
                bytes[bin_hdr],
                bytes[bin_hdr + 1],
                bytes[bin_hdr + 2],
                bytes[bin_hdr + 3],
            ]) as usize;
            bytes[bin_hdr + 8..bin_hdr + 8 + bin_len].to_vec()
        } else {
            Vec::new()
        };
        (json, bin)
    }

    /// Pack `(json_value, optional bin)` into a spec-aligned GLB container.
    pub fn pack_glb(json: &serde_json::Value, bin: Option<&[u8]>) -> Vec<u8> {
        let mut json_bytes = serde_json::to_vec(json).expect("serialize json");
        while !json_bytes.len().is_multiple_of(4) {
            json_bytes.push(b' ');
        }
        let mut bin_padded = bin.map(<[u8]>::to_vec);
        if let Some(ref mut b) = bin_padded {
            while !b.len().is_multiple_of(4) {
                b.push(0);
            }
        }
        let total_len = 12 + 8 + json_bytes.len() + bin_padded.as_ref().map_or(0, |b| 8 + b.len());
        let mut out = Vec::with_capacity(total_len);
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total_len as u32).to_le_bytes());
        out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(b"JSON");
        out.extend_from_slice(&json_bytes);
        if let Some(b) = bin_padded {
            out.extend_from_slice(&(b.len() as u32).to_le_bytes());
            out.extend_from_slice(b"BIN\0");
            out.extend_from_slice(&b);
        }
        out
    }

    /// Mutate a valid GLB's JSON chunk to push `accessors[0].count` past its bufferView.
    pub fn make_accessor_overflow_glb(valid_glb: &[u8]) -> Vec<u8> {
        let (mut json, bin) = unpack_glb(valid_glb);
        let orig = json["accessors"][0]["count"].as_u64().unwrap();
        json["accessors"][0]["count"] = serde_json::json!(orig + 100);
        pack_glb(&json, Some(&bin))
    }

    /// Mutate a valid GLB to add an unused material (valid glTF 2.0 with 1 warning, 0 errors).
    pub fn make_warning_only_glb(valid_glb: &[u8]) -> Vec<u8> {
        let (mut json, bin) = unpack_glb(valid_glb);
        let mats = json
            .as_object_mut()
            .unwrap()
            .entry("materials")
            .or_insert_with(|| serde_json::json!([]));
        mats.as_array_mut().unwrap().push(serde_json::json!({
            "name": "unused_spare",
            "pbrMetallicRoughness": {
                "baseColorFactor": [0.5, 0.5, 0.5, 1.0]
            }
        }));
        pack_glb(&json, Some(&bin))
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{
        make_accessor_overflow_glb, make_warning_only_glb, pack_glb, sample_valid_glb, unpack_glb,
    };
    use super::*;

    #[test]
    fn valid_forma_export_passes_with_zero_findings_and_bytes_unchanged() {
        let glb = sample_valid_glb();
        let before = glb.clone();
        let report = validate_glb(&glb);
        assert!(
            report.is_ok(),
            "valid forma GLB should have zero errors, got: {:?}",
            report.errors
        );
        assert!(
            report.warnings.is_empty(),
            "valid forma GLB should have zero warnings, got: {:?}",
            report.warnings
        );
        assert_eq!(glb, before, "validation must not mutate GLB bytes");
    }

    #[test]
    fn malformed_accessor_count_past_buffer_view_rejected() {
        let bad = make_accessor_overflow_glb(&sample_valid_glb());
        let report = validate_glb(&bad);
        assert!(!report.is_ok(), "overflowing accessor must fail validation");
        assert!(
            report
                .errors
                .iter()
                .any(|f| f.code == "ACCESSOR_OUT_OF_BOUNDS" && f.pointer == "/accessors/0"),
            "expected ACCESSOR_OUT_OF_BOUNDS at /accessors/0, got: {:?}",
            report.errors
        );
    }

    #[test]
    fn malformed_bad_chunk_length_rejected() {
        let mut bad = sample_valid_glb();
        // Inflate JSON chunk length past the end of the entire GLB.
        let bogus_len = ((bad.len() + 4096) & !3) as u32;
        bad[12..16].copy_from_slice(&bogus_len.to_le_bytes());

        let report = validate_glb(&bad);
        assert!(!report.is_ok(), "bad chunk length must fail validation");
        assert!(
            report
                .errors
                .iter()
                .any(|f| f.code == "GLB_CHUNK_TRUNCATED" && f.pointer == "/chunks/0/length"),
            "expected GLB_CHUNK_TRUNCATED at /chunks/0/length, got: {:?}",
            report.errors
        );

        // Unaligned chunk length (not a multiple of 4).
        let mut unaligned = sample_valid_glb();
        let orig_len =
            u32::from_le_bytes([unaligned[12], unaligned[13], unaligned[14], unaligned[15]]);
        unaligned[12..16].copy_from_slice(&(orig_len + 1).to_le_bytes());
        let report_align = validate_glb(&unaligned);
        assert!(!report_align.is_ok());
        assert!(
            report_align
                .errors
                .iter()
                .any(|f| f.code == "GLB_CHUNK_ALIGNMENT" && f.pointer == "/chunks/0/length"),
            "expected GLB_CHUNK_ALIGNMENT at /chunks/0/length, got: {:?}",
            report_align.errors
        );

        // Also verify header length < 12 does not panic (upstream gltf::Glb::from_slice underflows).
        let mut tiny_hdr = sample_valid_glb();
        tiny_hdr[8..12].copy_from_slice(&4u32.to_le_bytes());
        let report2 = validate_glb(&tiny_hdr);
        assert!(!report2.is_ok());
        assert!(
            report2
                .errors
                .iter()
                .any(|f| f.code == "GLB_LENGTH_MISMATCH" && f.pointer == "/header/length"),
            "expected GLB_LENGTH_MISMATCH, got: {:?}",
            report2.errors
        );
    }

    #[test]
    fn missing_required_fields_fail() {
        let valid = sample_valid_glb();

        // 1. Missing top-level `asset`.
        let (mut j1, bin) = unpack_glb(&valid);
        j1.as_object_mut().unwrap().remove("asset");
        let r1 = validate_glb(&pack_glb(&j1, Some(&bin)));
        assert!(!r1.is_ok());
        assert!(
            r1.errors
                .iter()
                .any(|f| f.code == "MISSING_REQUIRED_FIELD" && f.pointer == "/asset"),
            "expected MISSING_REQUIRED_FIELD at /asset, got: {:?}",
            r1.errors
        );

        // 2. Missing `buffers[0].byteLength` (defaulted by gltf-json, caught by our raw JSON check).
        let (mut j2, bin) = unpack_glb(&valid);
        j2["buffers"][0]
            .as_object_mut()
            .unwrap()
            .remove("byteLength");
        let r2 = validate_glb(&pack_glb(&j2, Some(&bin)));
        assert!(!r2.is_ok());
        assert!(
            r2.errors
                .iter()
                .any(|f| f.code == "MISSING_REQUIRED_FIELD"
                    && f.pointer == "/buffers/0/byteLength"),
            "expected MISSING_REQUIRED_FIELD at /buffers/0/byteLength, got: {:?}",
            r2.errors
        );

        // 3. Missing `accessors[0].count`.
        let (mut j3, bin) = unpack_glb(&valid);
        j3["accessors"][0].as_object_mut().unwrap().remove("count");
        let r3 = validate_glb(&pack_glb(&j3, Some(&bin)));
        assert!(!r3.is_ok());
        assert!(
            r3.errors.iter().any(|f| f.code == "MISSING_REQUIRED_FIELD"),
            "expected MISSING_REQUIRED_FIELD for missing accessor.count, got: {:?}",
            r3.errors
        );

        // 4. Missing `POSITION` `min` bound (required by glTF 2.0 §3.7.2.1).
        let (mut j4, bin) = unpack_glb(&valid);
        j4["accessors"][0].as_object_mut().unwrap().remove("min");
        let r4 = validate_glb(&pack_glb(&j4, Some(&bin)));
        assert!(!r4.is_ok());
        assert!(
            r4.errors
                .iter()
                .any(|f| f.code == "GLTF_MISSING_REQUIRED" && f.pointer.ends_with("/min")),
            "expected GLTF_MISSING_REQUIRED for missing POSITION min, got: {:?}",
            r4.errors
        );
    }

    #[test]
    fn index_out_of_vertex_range_rejected() {
        let valid = sample_valid_glb();
        let (json, mut bin) = unpack_glb(&valid);

        let pos_acc_idx = json["meshes"][0]["primitives"][0]["attributes"]["POSITION"]
            .as_u64()
            .unwrap() as usize;
        let vcount = json["accessors"][pos_acc_idx]["count"].as_u64().unwrap();
        let idx_acc_idx = json["meshes"][0]["primitives"][0]["indices"]
            .as_u64()
            .unwrap() as usize;
        let idx_bv_idx = json["accessors"][idx_acc_idx]["bufferView"]
            .as_u64()
            .unwrap() as usize;
        let idx_ct = json["accessors"][idx_acc_idx]["componentType"]
            .as_u64()
            .unwrap();
        let bv_off = json["bufferViews"][idx_bv_idx]["byteOffset"]
            .as_u64()
            .unwrap_or(0) as usize;
        let acc_off = json["accessors"][idx_acc_idx]["byteOffset"]
            .as_u64()
            .unwrap_or(0) as usize;
        let start = bv_off + acc_off;

        match idx_ct {
            5123 => {
                let bad_idx = (vcount as u16).to_le_bytes();
                bin[start..start + 2].copy_from_slice(&bad_idx);
            }
            5125 => {
                let bad_idx = (vcount as u32).to_le_bytes();
                bin[start..start + 4].copy_from_slice(&bad_idx);
            }
            other => panic!("unexpected index componentType {other}"),
        }

        let report = validate_glb(&pack_glb(&json, Some(&bin)));
        assert!(!report.is_ok());
        assert!(
            report.errors.iter().any(|f| {
                f.code == "PRIMITIVE_INDEX_OUT_OF_RANGE"
                    && f.pointer == "/meshes/0/primitives/0/indices"
            }),
            "expected PRIMITIVE_INDEX_OUT_OF_RANGE, got: {:?}",
            report.errors
        );
    }

    #[test]
    fn non_finite_vertex_and_invalid_minmax_rejected() {
        let valid = sample_valid_glb();

        // 1. NaN inside POSITION float buffer.
        let (json, mut bin) = unpack_glb(&valid);
        let pos_bv = json["accessors"][0]["bufferView"].as_u64().unwrap() as usize;
        let bv_off = json["bufferViews"][pos_bv]["byteOffset"]
            .as_u64()
            .unwrap_or(0) as usize;
        bin[bv_off..bv_off + 4].copy_from_slice(&f32::NAN.to_le_bytes());
        let r_nan = validate_glb(&pack_glb(&json, Some(&bin)));
        assert!(!r_nan.is_ok());
        assert!(
            r_nan
                .errors
                .iter()
                .any(|f| f.code == "ACCESSOR_NON_FINITE_VALUE" && f.pointer == "/accessors/0"),
            "expected ACCESSOR_NON_FINITE_VALUE, got: {:?}",
            r_nan.errors
        );

        // 2. Inverted min > max in JSON.
        let (mut j_inv, bin2) = unpack_glb(&valid);
        j_inv["accessors"][0]["min"] = serde_json::json!([10.0, 10.0, 10.0]);
        j_inv["accessors"][0]["max"] = serde_json::json!([-10.0, -10.0, -10.0]);
        let r_inv = validate_glb(&pack_glb(&j_inv, Some(&bin2)));
        assert!(!r_inv.is_ok());
        assert!(
            r_inv
                .errors
                .iter()
                .any(|f| f.code == "ACCESSOR_MIN_MAX_INVALID" && f.pointer == "/accessors/0"),
            "expected ACCESSOR_MIN_MAX_INVALID, got: {:?}",
            r_inv.errors
        );
    }

    #[test]
    fn oob_position_accessor_index_rejected_without_panic() {
        let valid = sample_valid_glb();
        let (mut json, bin) = unpack_glb(&valid);
        json["meshes"][0]["primitives"][0]["attributes"]["POSITION"] = serde_json::json!(999);
        let report = validate_glb(&pack_glb(&json, Some(&bin)));
        assert!(!report.is_ok());
        assert!(
            report.errors.iter().any(|f| {
                f.code == "GLTF_INDEX_OUT_OF_BOUNDS"
                    && f.pointer == "/meshes/0/primitives/0/attributes/POSITION"
            }),
            "expected GLTF_INDEX_OUT_OF_BOUNDS, got: {:?}",
            report.errors
        );
    }

    #[test]
    fn warning_only_glb_passes_with_warning() {
        let warn_glb = make_warning_only_glb(&sample_valid_glb());
        let report = validate_glb(&warn_glb);
        assert!(
            report.is_ok(),
            "warning-only GLB must pass with zero errors, got: {:?}",
            report.errors
        );
        assert_eq!(
            report.warnings.len(),
            1,
            "expected 1 warning, got: {:?}",
            report.warnings
        );
        assert_eq!(report.warnings[0].severity, Severity::Warning);
        assert_eq!(report.warnings[0].code, "UNUSED_OBJECT");
        assert_eq!(report.summary_line(), "gltf: 0 errors, 1 warnings");
    }

    #[test]
    fn gltf_path_to_pointer_converts_nested_paths() {
        assert_eq!(
            gltf_path_to_pointer(r#"meshes[0].primitives[1].attributes["POSITION"].min"#),
            "/meshes/0/primitives/1/attributes/POSITION/min"
        );
        assert_eq!(gltf_path_to_pointer("scene"), "/scene");
        assert_eq!(gltf_path_to_pointer(""), "");
    }
}

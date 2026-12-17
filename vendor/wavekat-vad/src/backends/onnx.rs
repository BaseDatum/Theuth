//! Shared helpers for ONNX-based VAD backends.
//!
//! theuth patch: `ort` 2.0.0-rc.14+ creates every session in an explicit [`Environment`]
//! (`Session::builder(&env)`). The helpers take one; the backends' existing constructors pass
//! [`default_environment`], and `TenVad::new_in` lets a caller pass its own.

use crate::error::VadError;
use ort::environment::Environment;
use ort::session::Session;

/// A fresh default environment (`ort::init().build()`), what `Session::builder()` used
/// implicitly before rc.14. ONNX Runtime keeps one `OrtEnv` per process, so this shares the
/// one a caller may already have built.
pub(crate) fn default_environment() -> Result<Environment, VadError> {
    ort::init()
        .build()
        .map_err(|e| VadError::BackendError(format!("failed to create ONNX Runtime environment: {e}")))
}

/// Create an ONNX Runtime session in `env` from a model file on disk.
pub(crate) fn session_from_file<P: AsRef<std::path::Path>>(
    env: &Environment,
    path: P,
) -> Result<Session, VadError> {
    Session::builder(env)
        .map_err(|e| VadError::BackendError(format!("failed to create session builder: {e}")))?
        .with_intra_threads(1)
        .map_err(|e| VadError::BackendError(format!("failed to set intra threads: {e}")))?
        .commit_from_file(path)
        .map_err(|e| VadError::BackendError(format!("failed to load ONNX model: {e}")))
}

/// Create an ONNX Runtime session in `env` from model bytes in memory.
pub(crate) fn session_from_memory(
    env: &Environment,
    model_bytes: &[u8],
) -> Result<Session, VadError> {
    Session::builder(env)
        .map_err(|e| VadError::BackendError(format!("failed to create session builder: {e}")))?
        .with_intra_threads(1)
        .map_err(|e| VadError::BackendError(format!("failed to set intra threads: {e}")))?
        .commit_from_memory(model_bytes)
        .map_err(|e| VadError::BackendError(format!("failed to load ONNX model: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> Environment {
        default_environment().unwrap()
    }

    #[test]
    fn session_from_file_nonexistent_path() {
        let result = session_from_file(&env(), "/nonexistent/path/to/model.onnx");
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(err, VadError::BackendError(_)),
            "Expected BackendError, got {err:?}"
        );
    }

    #[test]
    fn session_from_memory_invalid_bytes() {
        let result = session_from_memory(&env(), b"not a valid onnx model");
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(err, VadError::BackendError(_)),
            "Expected BackendError, got {err:?}"
        );
    }

    #[test]
    fn session_from_memory_empty_bytes() {
        let result = session_from_memory(&env(), b"");
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(err, VadError::BackendError(_)),
            "Expected BackendError, got {err:?}"
        );
    }
}

//! Match the actual selected device configuration to the sink before capture builds.

use flexaudio_core::types::{Error, Result};

/// Maximum native microphone channel count accepted from a capture device.
pub(crate) const MAX_NATIVE_CHANNELS: u16 = 32;

/// Channel count written to [`flexaudio_core::backend::RawSink`]: 1- and 2-channel
/// inputs pass through unchanged; devices with more than 2 channels are downmixed to
/// mono in the capture callback so `flexaudio-core` (which only accepts 1 or 2
/// channels) can normalize them.
pub(crate) fn sink_channels(native_channels: u16) -> u16 {
    if native_channels > 2 {
        1
    } else {
        native_channels
    }
}

/// Sink format `(rate, sink_channels)` corresponding to a device's real native format.
pub(crate) fn sink_format(native: (u32, u16)) -> (u32, u16) {
    (native.0, sink_channels(native.1))
}

pub(crate) fn discover<C>(
    query: impl FnOnce() -> Result<C>,
    native_format: impl FnOnce(&C) -> (u32, u16),
) -> Result<(u32, u16)> {
    let config = query()?;
    let actual = native_format(&config);
    validate(actual)?;
    Ok(actual)
}

pub(crate) fn checked<C>(
    discover: impl FnOnce() -> Result<C>,
    native_format: impl FnOnce(&C) -> (u32, u16),
    advertised: (u32, u16),
) -> Result<C> {
    let config = discover()?;
    let actual = native_format(&config);
    validate(actual)?;
    if actual != advertised {
        return Err(Error::NativeFormatChanged { advertised, actual });
    }
    Ok(config)
}

pub(crate) fn checked_for_sink<C>(
    discover: impl FnOnce() -> Result<C>,
    native_format: impl FnOnce(&C) -> (u32, u16),
    advertised_native: (u32, u16),
    sink: (u32, u16),
) -> Result<C> {
    let expected_sink = sink_format(advertised_native);
    if sink != expected_sink {
        return Err(Error::NativeFormatChanged {
            advertised: sink,
            actual: expected_sink,
        });
    }
    checked(discover, native_format, advertised_native)
}

fn validate(actual: (u32, u16)) -> Result<()> {
    if actual.0 == 0 || actual.1 == 0 {
        return Err(Error::InvalidArg(
            "native microphone rate and channels must be positive".into(),
        ));
    }
    if actual.1 > MAX_NATIVE_CHANNELS {
        return Err(Error::UnsupportedFormat(format!(
            "native microphone channels ({}) exceed maximum of {MAX_NATIVE_CHANNELS}",
            actual.1
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mac_policy::{preflight, PromptCoordinator, Provider, Status};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[test]
    fn invalid_or_multichannel_native_config_is_rejected_before_capture() {
        for native in [(0, 1), (48_000, 0)] {
            assert!(matches!(
                checked(|| Ok(native), |config| *config, native),
                Err(Error::InvalidArg(_))
            ));
        }
        for channels in [3, 4, 6] {
            let native = (48_000, channels);
            assert_eq!(
                checked(|| Ok(native), |config| *config, native),
                Ok(native)
            );
        }
        let over_cap = (48_000, 33);
        let err = checked(|| Ok(over_cap), |config| *config, over_cap).unwrap_err();
        assert!(
            matches!(&err, Error::UnsupportedFormat(msg) if msg.contains("33")),
            "expected UnsupportedFormat mentioning channel count 33, got {err:?}"
        );
    }

    struct PromptingProvider(AtomicBool);

    impl Provider for PromptingProvider {
        fn status(&self) -> Result<Status> {
            Ok(if self.0.load(Ordering::SeqCst) {
                Status::Authorized
            } else {
                Status::NotDetermined
            })
        }

        fn has_usage_description(&self) -> Result<bool> {
            Ok(true)
        }

        fn request_access(&self, completion: Box<dyn Fn(bool) + Send + Sync>) -> Result<()> {
            self.0.store(true, Ordering::SeqCst);
            completion(true);
            Ok(())
        }
    }

    #[test]
    fn granted_prompt_cannot_feed_real_stereo_config_into_fallback_mono_sink() {
        let provider = PromptingProvider(AtomicBool::new(false));
        preflight(
            crate::permission::Purpose::Capture,
            &provider,
            &PromptCoordinator::default(),
            Duration::ZERO,
        )
        .unwrap();
        let discover = || {
            assert_eq!(provider.status()?, Status::Authorized);
            Ok((44_100, 2))
        };
        assert_eq!(
            checked(discover, |config| *config, (48_000, 1)),
            Err(Error::NativeFormatChanged {
                advertised: (48_000, 1),
                actual: (44_100, 2),
            })
        );
        // Reconfiguring the sink/normalizer permits precisely that real config.
        assert_eq!(
            checked(discover, |config| *config, (44_100, 2)),
            Ok((44_100, 2))
        );
    }

    #[test]
    fn matching_config_is_preserved_and_query_errors_do_not_invent_a_format() {
        assert_eq!(
            checked(|| Ok((48_000, 2)), |c| *c, (48_000, 2)),
            Ok((48_000, 2))
        );
        assert_eq!(
            checked(
                || Err::<(u32, u16), _>(Error::DeviceNotFound),
                |c| *c,
                (48_000, 1)
            ),
            Err(Error::DeviceNotFound)
        );
    }
}

#[cfg(test)]
mod discovery_tests {
    use super::*;

    #[test]
    fn discovery_retains_resolution_and_configuration_errors() {
        // Device/CPAL failures require a native adapter. Inject its query result
        // into the helper shared by discovery and checked capture configuration.
        for cause in [
            Error::DeviceNotFound,
            Error::Backend("configuration unavailable; reconnect the device and retry".into()),
        ] {
            assert_eq!(
                discover(|| Err::<(u32, u16), _>(cause.clone()), |format| *format),
                Err(cause)
            );
        }
        assert_eq!(
            discover(|| Ok((44_100, 2)), |format| *format),
            Ok((44_100, 2))
        );
    }
}

/// Materialize a query failure outside callbacks; shared by native discovery callers.
pub(crate) fn query_failure(action: &'static str, error: impl std::fmt::Display) -> Error {
    Error::Backend(format!("{action} failed; reconnect the device and retry"))
        .with_diagnostic_detail(error.to_string())
        .with_context(flexaudio_core::ErrorContext::new(
            flexaudio_core::Operation::Enumerate,
        ))
}
#[cfg(test)]
mod diagnostic_tests {
    use super::*;
    #[test]
    fn native_query_detail_is_retained_without_entering_default_display() {
        // Real CPAL query failures cannot be injected portably; use their shared mapper.
        let error = query_failure(
            "query microphone input configuration",
            "synthetic private native detail",
        );
        assert!(!error.to_string().contains("synthetic private"));
        assert_eq!(
            error.diagnostic_details(),
            ["synthetic private native detail"]
        );
    }
}

#[cfg(test)]
mod inventory_format_tests {
    use super::*;
    #[test]
    fn inventory_formats_share_capture_validation() {
        for (format, kind) in [
            ((0, 1), flexaudio_core::ErrorKind::InvalidArg),
            ((48_000, 0), flexaudio_core::ErrorKind::InvalidArg),
            (
                (48_000, MAX_NATIVE_CHANNELS + 1),
                flexaudio_core::ErrorKind::UnsupportedFormat,
            ),
        ] {
            assert_eq!(discover(|| Ok(format), |f| *f).unwrap_err().kind(), kind);
            assert_eq!(
                checked(|| Ok(format), |f| *f, format).unwrap_err().kind(),
                kind
            );
        }
        assert_eq!(discover(|| Ok((44_100, 2)), |f| *f), Ok((44_100, 2)));
        assert_eq!(discover(|| Ok((48_000, 4)), |f| *f), Ok((48_000, 4)));
    }
}

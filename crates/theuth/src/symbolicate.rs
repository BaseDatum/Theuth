//! The line both panic hooks print after the standard report. Release `t` ships stripped (Cargo.toml
//! `[profile.release]`); its line tables and symbols are in the release's debug archive
//! `theuth_<version>_<platform>-debug.*` (docs/update-setup.md §10). With that archive unpacked beside
//! the binary the backtrace resolves by itself; for a report from elsewhere, the version and platform
//! name the archive and the image base turns the runtime addresses of `RUST_BACKTRACE=full` into
//! offsets that `atos` / `addr2line` / `llvm-symbolizer` resolve.

/// `t <version> <os>-<arch>, image base 0x…` plus where the debug files are.
pub(crate) fn note() -> String {
    format!(
        "t {} {}-{}, image base {:#x}: symbolicate RUST_BACKTRACE=full addresses with \
         theuth_{}_{}-{}-debug from the GitHub release (docs/update-setup.md §10)",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        image_base(),
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
    )
}

/// Load address of the image holding this code (the `t` executable): the Mach-O header on macOS, the
/// load bias of the PIE on Linux, the `HMODULE` on Windows. 0 when the loader cannot say.
#[cfg(unix)]
fn image_base() -> usize {
    let mut info = std::mem::MaybeUninit::<libc::Dl_info>::zeroed();
    // SAFETY: `dladdr` only reads the address (a function of this image) and fills `info`.
    let found = unsafe { libc::dladdr(note as *const libc::c_void, info.as_mut_ptr()) };
    if found == 0 {
        return 0;
    }
    // SAFETY: `dladdr` returned non-zero, so it initialised `info`.
    unsafe { info.assume_init() }.dli_fbase as usize
}

#[cfg(windows)]
fn image_base() -> usize {
    unsafe extern "system" {
        // kernel32, which std links on every Windows target.
        fn GetModuleHandleW(name: *const u16) -> *mut std::ffi::c_void;
    }
    // SAFETY: a null name asks for the executable's own module handle; nothing is dereferenced.
    unsafe { GetModuleHandleW(std::ptr::null()) as usize }
}

#[cfg(not(any(unix, windows)))]
fn image_base() -> usize {
    0
}

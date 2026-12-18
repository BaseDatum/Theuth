//! Builds and links the `VoiceAppleShim` SwiftPM static library (FluidAudio + Apple SpeechAnalyzer)
//! on macOS and iOS targets. On non-Apple targets (Linux/Windows) this build script is a no-op
//! and `voice-apple` compiles pure-Rust stubs with zero Swift/Xcode dependency.
//!
//! Invokes `swift build --disable-keychain --disable-netrc` directly so headless/CI/agent builds
//! never block on macOS Keychain prompts when SwiftPM fetches public GitHub binary artifacts.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=swift/Package.swift");
    println!("cargo:rerun-if-changed=swift/Package.resolved");
    println!("cargo:rerun-if-changed=swift/Sources/VoiceAppleShim/AppleSpeechEngine.swift");
    println!("cargo:rerun-if-changed=swift/Sources/VoiceAppleShim/AppleSpeechStream.swift");
    println!("cargo:rerun-if-changed=swift/Sources/VoiceAppleShim/CBridge.swift");
    println!("cargo:rerun-if-env-changed=DEVELOPER_DIR");
    println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
    println!("cargo:rerun-if-env-changed=IPHONEOS_DEPLOYMENT_TARGET");

    #[cfg(target_os = "macos")]
    apple_build::build_and_link();
}

#[cfg(target_os = "macos")]
mod apple_build {
    use std::env;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use serde::Deserialize;

    #[derive(Deserialize)]
    struct SwiftTargetInfo {
        paths: SwiftPaths,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct SwiftPaths {
        runtime_library_paths: Vec<String>,
    }

    fn xcode_major_version() -> Option<u32> {
        let out = Command::new("xcodebuild").arg("-version").output().ok()?;
        let line = String::from_utf8_lossy(&out.stdout)
            .lines()
            .next()?
            .to_owned();
        line.strip_prefix("Xcode ")?
            .split('.')
            .next()?
            .trim()
            .parse()
            .ok()
    }

    fn swift_sdk_path(sdk: &str) -> String {
        let out = Command::new("xcrun")
            .args(["--sdk", sdk, "--show-sdk-path"])
            .output()
            .expect("run xcrun --show-sdk-path");
        assert!(
            out.status.success(),
            "xcrun --sdk {sdk} --show-sdk-path failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn emit_swift_runtime_paths(triple: &str) {
        let out = Command::new("swift")
            .args(["-target", triple, "-print-target-info"])
            .output()
            .expect("run swift -print-target-info");
        if out.status.success()
            && let Ok(info) = serde_json::from_slice::<SwiftTargetInfo>(&out.stdout)
        {
            for path in info.paths.runtime_library_paths {
                println!("cargo:rustc-link-search=native={path}");
            }
        }
    }

    fn find_archive(out_path: &Path, configuration: &str, lib_file: &str) -> Option<PathBuf> {
        let candidates = [
            out_path.join(configuration),
            out_path.join("arm64-apple-macosx").join(configuration),
            out_path.join("x86_64-apple-macosx").join(configuration),
        ];
        for dir in candidates {
            if dir.join(lib_file).is_file() {
                return Some(dir);
            }
        }
        // Xcode 27 SwiftPM products layout: [out/]Products/<Config>-<platform>
        for base in [
            out_path.join("Products"),
            out_path.join("out").join("Products"),
        ] {
            let Ok(entries) = std::fs::read_dir(&base) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if name.starts_with(&configuration.to_lowercase())
                    && entry.path().join(lib_file).is_file()
                {
                    return Some(entry.path());
                }
            }
        }
        None
    }

    pub fn build_and_link() {
        let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
        if target_os != "macos" && target_os != "ios" {
            return;
        }
        let target = env::var("TARGET").unwrap_or_default();
        let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
        let swift_arch = match target_arch.as_str() {
            "aarch64" => "arm64",
            other => other,
        };
        let macos_min = env::var("MACOSX_DEPLOYMENT_TARGET")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "14.0".into());
        let ios_min = env::var("IPHONEOS_DEPLOYMENT_TARGET")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "17.4".into());

        let is_sim = target.ends_with("ios-sim")
            || (target.starts_with("x86_64") && target.ends_with("ios"));
        let (sdk, triple) = match target_os.as_str() {
            "macos" => ("macosx", format!("{swift_arch}-apple-macosx{macos_min}")),
            "ios" if is_sim => (
                "iphonesimulator",
                format!("{swift_arch}-apple-ios{ios_min}-simulator"),
            ),
            "ios" => ("iphoneos", format!("{swift_arch}-apple-ios{ios_min}")),
            _ => return,
        };

        let saved_sdkroot = env::var_os("SDKROOT");
        // SAFETY: build scripts are single-threaded.
        unsafe { env::remove_var("SDKROOT") };

        emit_swift_runtime_paths(&triple);

        let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
        let package_dir = manifest_dir.join("swift");
        let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
        let build_path = out_dir.join("swift-build").join("VoiceAppleShim");

        // Always compile the Swift staticlib in release mode (matching `screencapturekit` /
        // `apple-cf` / `apple-metal`) so debug `t` stays under Apple Silicon's 2 GiB dyld limit
        // and audio resampling runs at full speed even in dev builds.
        let configuration = "release";
        let jobs = env::var("CARGO_BUILD_JOBS")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "4".into());

        let sdk_path = swift_sdk_path(sdk);
        let xcode27 = xcode_major_version().is_some_and(|v| v >= 27);
        let cross_compiling = target_os != "macos";
        let use_triple = cross_compiling && xcode27;

        let mut cmd = Command::new("swift");
        cmd.current_dir(&package_dir)
            .arg("build")
            .args(["--disable-keychain", "--disable-netrc"])
            .args(["--sdk", &sdk_path])
            .args(["-c", configuration])
            .args(["--jobs", &jobs])
            .args(["--build-path", &build_path.display().to_string()]);

        if use_triple {
            cmd.args(["--triple", &triple]);
        } else {
            let host_arch = match std::env::consts::ARCH {
                "aarch64" => "arm64",
                other => other,
            };
            let arch = if cross_compiling {
                host_arch
            } else {
                swift_arch
            };
            cmd.args(["--arch", arch]);
            cmd.args(["-Xswiftc", "-sdk"])
                .args(["-Xswiftc", &sdk_path])
                .args(["-Xswiftc", "-target"])
                .args(["-Xswiftc", &triple]);
        }

        cmd.args(["-Xcc", &format!("--target={triple}")])
            .args(["-Xcxx", &format!("--target={triple}")]);

        let status = cmd.status().expect("spawn swift build for VoiceAppleShim");
        if let Some(root) = saved_sdkroot {
            // SAFETY: build scripts are single-threaded.
            unsafe { env::set_var("SDKROOT", root) };
        }
        assert!(
            status.success(),
            "swift build failed for VoiceAppleShim ({triple})"
        );

        let lib_file = "libVoiceAppleShim.a";
        let lib_dir = find_archive(&build_path, configuration, lib_file).unwrap_or_else(|| {
            panic!(
                "VoiceAppleShim built but {lib_file} not found under {}",
                build_path.display()
            )
        });

        println!("cargo:rustc-link-search=native={}", lib_dir.display());
        println!("cargo:rustc-link-lib=static=VoiceAppleShim");

        for fw in [
            "Speech",
            "AVFoundation",
            "CoreMedia",
            "Accelerate",
            "CoreML",
        ] {
            println!("cargo:rustc-link-lib=framework={fw}");
        }
        println!("cargo:rustc-link-lib=c++");

        if target_os == "macos" {
            // Same rpath + toolchain Swift search path as `crates/computer/build.rs` so crate tests
            // and macOS binaries locate `@rpath/libswift_Concurrency.dylib` and compatibility shims.
            println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
            if let Ok(out) = Command::new("xcrun").args(["--find", "swift"]).output()
                && out.status.success()
            {
                let swift = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
                if let Some(usr) = swift.parent().and_then(|bin| bin.parent()) {
                    let lib = usr.join("lib/swift/macosx");
                    if lib.is_dir() {
                        println!("cargo:rustc-link-search=native={}", lib.display());
                    }
                }
            }
        }
    }
}

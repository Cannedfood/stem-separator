//! Links the system libraries of the project's own ONNX Runtime (`link_system_libraries`),
//! and works around a bug of `ort-sys`.
//!
//! The bug is `ort-sys` 2.0.0-rc.15 being rebuilt on every build, and with it everything
//! that uses it.
//!
//! Its build script links the libraries of ONNX Runtime (`libwebgpu_dawn.so` and the
//! like) into three folders of the target folder, one of them `<profile>/deps`, and asks
//! cargo to rerun it when one of those links changes. Recent versions of cargo no longer
//! make a `deps` folder. The script then leaves that link out but still names it to
//! cargo, which finds the file missing on every build and runs the script again
//! (`cargo build -v` says: "Dirty ort-sys: the file `target/debug/deps/…` is missing").
//!
//! With the folder there, the script makes its link and cargo is content. So this makes
//! the folder. In a fresh target folder `ort-sys` may be built before this has run; then
//! it is built once more on the next build, and not again after that.
//!
//! Remove all but the linking once `ort-sys` no longer names links it did not make
//! (`copy_dylibs` in its `build/dynamic_link.rs`). So that this is not forgotten, the
//! build warns when `Cargo.lock` has another version of `ort-sys` than the one this was
//! written for: then look at that function again, and either remove the workaround or set
//! `CHECKED_ORT_SYS` to the new version.

use std::path::{Path, PathBuf};

/// The version of `ort-sys` that is known to need this.
const CHECKED_ORT_SYS: &str = "2.0.0-rc.15";

/// The version of `ort-sys` in the workspace's `Cargo.lock`, if it can be read.
fn locked_ort_sys(lock: &Path) -> Option<String> {
    let text = std::fs::read_to_string(lock).ok()?;
    let mut lines = text.lines();
    lines.find(|line| *line == "name = \"ort-sys\"")?;
    let version = lines.next()?.strip_prefix("version = \"")?;
    Some(version.trim_end_matches('"').to_string())
}

/// Links what the project's own ONNX Runtime (`tools/onnxruntime/build.sh`) takes from the
/// system and `ort-sys` does not know of: it expects Dawn, the GPU code, to be a shared
/// library that brings its own.
fn link_system_libraries() {
    let (kind, libraries): (_, &[&str]) = match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("macos") => (
            "framework",
            &[
                "Cocoa",
                "Foundation",
                "IOKit",
                "IOSurface",
                "Metal",
                "QuartzCore",
            ],
        ),
        Ok("windows") => ("dylib", &["advapi32", "onecore_apiset", "user32"]),
        _ => return,
    };
    for library in libraries {
        println!("cargo:rustc-link-lib={kind}={library}");
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    link_system_libraries();
    if let Some(manifest_dir) = std::env::var_os("CARGO_MANIFEST_DIR") {
        let lock = Path::new(&manifest_dir).join("../../Cargo.lock");
        println!("cargo:rerun-if-changed={}", lock.display());
        if let Some(version) = locked_ort_sys(&lock)
            && version != CHECKED_ORT_SYS
        {
            println!(
                "cargo:warning=ort-sys is now {version}: check whether crates/separator/build.rs \
                 is still needed (it works around a bug of {CHECKED_ORT_SYS}; its header says \
                 what to look for), then remove it or update CHECKED_ORT_SYS"
            );
        }
    }
    let Some(out_dir) = std::env::var_os("OUT_DIR").map(PathBuf::from) else {
        return;
    };
    // The profile's folder, found the way `ort-sys` finds it (`target_dir` in its
    // `build/vars.rs`): `<profile>/build/<package>/<hash>/out` with a recent cargo,
    // `<profile>/build/<package>-<hash>/out` before.
    let package = std::env::var("CARGO_PKG_NAME").unwrap_or_default();
    let mut ancestors = out_dir.ancestors().skip(2);
    let profile_dir = if ancestors.next().is_some_and(|dir| dir.ends_with(&package)) {
        ancestors.nth(1)
    } else {
        ancestors.next()
    };
    if let Some(profile_dir) = profile_dir {
        // Not worth failing a build over: without the folder the build is only slower.
        let _ = std::fs::create_dir_all(profile_dir.join("deps"));
    }
}

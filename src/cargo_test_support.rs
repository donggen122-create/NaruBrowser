//! Builds local executables needed by library tests.

use std::{
    path::Path,
    process::{Command, Stdio},
};

pub(crate) fn profile_dir(test_binary: &Path) -> &Path {
    // Cargo runs this library's tests from <target>/<profile>/deps.
    test_binary
        .parent()
        .and_then(Path::parent)
        .expect("the test binary is in <target>/<profile>/deps")
}

pub(crate) fn build_fixture(
    profile_dir: &Path,
    kind: &str,
    name: &str,
    expected: &Path,
) -> Result<(), String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut build = Command::new(cargo);
    build
        .args(["build", "--offline", "--locked", kind, name])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdin(Stdio::null());

    let profile = profile_dir
        .file_name()
        .expect("the test binary has a Cargo profile directory");
    build.arg("--profile");
    if profile == "debug" {
        build.arg("dev");
    } else {
        build.arg(profile);
    }
    // Work with Cargo's --target-dir flag as well as CARGO_TARGET_DIR.
    let mut target_dir = profile_dir
        .parent()
        .expect("the test binary has a Cargo target directory");
    if let Some(target) = std::env::var_os("CARGO_BUILD_TARGET") {
        if target_dir.file_name() == Some(target.as_os_str()) {
            target_dir = target_dir
                .parent()
                .expect("the Cargo target directory exists");
        }
    }
    build.arg("--target-dir").arg(target_dir);

    // Build scripts that watch Cargo's test crate variables should see the
    // same environment during this build as during a command-line build.
    for (name, _) in std::env::vars_os() {
        let text = name.to_string_lossy();
        if text.starts_with("CARGO_PKG_")
            || text.starts_with("CARGO_MANIFEST_")
            || matches!(
                &*text,
                "CARGO_CRATE_NAME"
                    | "CARGO_BIN_NAME"
                    | "CARGO_PRIMARY_PACKAGE"
                    | "CARGO_TARGET_TMPDIR"
            )
        {
            build.env_remove(&name);
        }
    }

    let output = build.output().map_err(|error| {
        format!(
            "could not run Cargo to build {name} at {} ({error})",
            expected.display()
        )
    })?;
    if output.status.success() && expected.is_file() {
        return Ok(());
    }
    Err(format!(
        "cargo build {kind} {name} returned {} and did not prepare {}\n{}{}",
        output.status,
        expected.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ))
}

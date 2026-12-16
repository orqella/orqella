use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=../.git/HEAD");
    // A shell pin can add or remove assets without changing the release
    // version. Rebuild the embedded fallback for the entire checked-out tree.
    println!("cargo:rerun-if-changed=web");
    println!("cargo:rerun-if-changed=src/assets/platform");
    println!("cargo:rerun-if-env-changed=ORQELLA_BUILD_COMMIT");
    println!("cargo:rerun-if-env-changed=ORQELLA_BUILD_TIME");
    println!("cargo:rerun-if-env-changed=ORQELLA_BUILTIN_UPDATE_PUBLIC_KEY");
    println!("cargo:rerun-if-changed=release/orqella-update.pub");

    // The release public key is public information, so every build trusts the
    // official release key unless it is explicitly overridden. This keeps
    // `orqella shell update` working out of the box: users never have to copy
    // a signing key into their config. Point a fork at its own key with
    // `[shell] public_key`, `[update] public_key`, or this build variable.
    if let Some(key) = release_public_key() {
        println!("cargo:rustc-env=ORQELLA_BUILTIN_UPDATE_PUBLIC_KEY={key}");
    }
    if std::env::var_os("ORQELLA_BUILD_COMMIT").is_none()
        && let Ok(output) = Command::new("git")
            .args(["rev-parse", "--short", "HEAD"])
            .output()
        && output.status.success()
    {
        let commit = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !commit.is_empty() {
            println!("cargo:rustc-env=ORQELLA_BUILD_COMMIT={commit}");
        }
    }

    // The embedded shell has its own semantic version (the `orqella-shell`
    // package version), independent of the daemon version.
    if let Ok(raw) = std::fs::read_to_string("web/package.json")
        && let Some(version) = raw
            .lines()
            .find_map(|line| line.trim().strip_prefix("\"version\""))
            .and_then(|rest| rest.split('"').nth(1))
        && !version.trim().is_empty()
    {
        println!("cargo:rustc-env=ORQELLA_SHELL_VERSION={}", version.trim());
    }
}

/// The committed minisign public key used for official daemon and shell
/// releases. Accept a base64 value or a `.pub` path, and return only the
/// base64 payload that `minisign_verify::PublicKey::from_base64` accepts.
fn release_public_key() -> Option<String> {
    let value = std::env::var_os("ORQELLA_BUILTIN_UPDATE_PUBLIC_KEY")
        .map(|value| value.to_string_lossy().trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "release/orqella-update.pub".into());
    let contents = if Path::new(&value).is_file() {
        std::fs::read_to_string(&value).ok()?
    } else {
        value
    };
    contents
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("untrusted comment:"))
        .map(str::to_string)
}

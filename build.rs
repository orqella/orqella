use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=../.git/HEAD");
    println!("cargo:rerun-if-changed=web/package.json");
    println!("cargo:rerun-if-env-changed=ORQELLA_BUILD_COMMIT");
    println!("cargo:rerun-if-env-changed=ORQELLA_BUILD_TIME");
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

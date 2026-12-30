//! Read-only lab adapter. No config, networking, installer or trust-store access.
use anyhow::{Context, Result, ensure};
use orqella::modules::{Manifest, package, signing};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::{Cursor, Read};

fn review(bytes: &[u8], expected: &str) -> Result<serde_json::Value> {
    // Accept only canonical, unambiguous names covered by the publisher proof.
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
    ensure!(archive.len() <= 2_000);
    let mut names = BTreeSet::new();
    for i in 0..archive.len() {
        let file = archive.by_index(i)?;
        let name = std::str::from_utf8(file.name_raw())?;
        ensure!(file.name()? == name && !name.contains('\\'));
        let path = name.strip_suffix('/').unwrap_or(name);
        ensure!(path.split('/').all(|p| !matches!(p, "" | "." | "..")));
        ensure!(file.enclosed_name().is_some() && !file.is_symlink());
        if !file.is_dir() {
            ensure!(names.insert(name.to_owned()));
        }
    }
    let dir = package::import(bytes)?;
    let root = dir.path();
    let mut covered: BTreeSet<_> = signing::distribution_files(root)?.into_iter().collect();
    covered.insert(signing::SIGNATURE_FILE.to_owned());
    ensure!(covered == names, "archive includes unsigned runtime files");
    // Verify the tree with Core. A match against a feed pin is deliberately
    // separate from (and conveys none of) a hub's installation authority.
    let report = signing::verify_tree(root, &[], false, true)?;
    ensure!(report.signed && report.fingerprint.as_deref() == Some(expected));
    let module = Manifest::load(root)?;
    Ok(serde_json::json!({
        "publisher": expected,
        "id": module.id,
        "version": module.version,
        "permissions": module.permissions,
        "backend": module.backend.kind,
        "sha256": hex::encode(Sha256::digest(bytes)),
    }))
}

fn main() -> Result<()> {
    let expected = std::env::args()
        .nth(1)
        .context("expected publisher fingerprint")?;
    const LIMIT: u64 = 64 * 1024 * 1024;
    let mut bytes = Vec::new();
    std::io::stdin().take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT);
    let report = review(&bytes, &expected).map_err(|_| anyhow::anyhow!("package refused"))?;
    println!("{report}");
    Ok(())
}

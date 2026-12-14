//! Store counts, never source, in job history. Read bounded source only on request.
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BuildProgress {
    pub phase: String,
    pub issue: String,
    pub agent: String,
    pub name: String,
    pub review: bool,
    pub changes: Option<Comparison>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Comparison {
    added: usize,
    modified: usize,
    deleted: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    files: Vec<Change>,
    truncated: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Change {
    path: String,
    kind: String,
    before: Option<String>,
    after: Option<String>,
    omitted: bool,
}

#[derive(Serialize)]
pub(super) struct File {
    #[serde(skip)]
    path: PathBuf,
    hash: String,
    mode: u32,
    size: u64,
}

type Files = BTreeMap<String, File>;

// Unlike publisher signatures this covers *all* files copied into staging.
pub(super) fn fingerprint(files: &Files) -> Result<String> {
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(files)?)))
}

pub(super) fn snapshot(root: &Path) -> Result<Files> {
    let mut files = Files::new();
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            if super::skip_editable(&entry.file_name(), dir == root) {
                continue;
            }
            let path = entry.path();
            let ty = entry.file_type()?;
            if ty.is_dir() {
                dirs.push(path);
            } else if ty.is_file() {
                let key = path
                    .strip_prefix(root)?
                    .to_str()
                    .context("non-UTF8 source path")?
                    .to_owned();
                let metadata = entry.metadata()?;
                #[cfg(unix)]
                let mode = std::os::unix::fs::PermissionsExt::mode(&metadata.permissions());
                #[cfg(not(unix))]
                let mode = u32::from(metadata.permissions().readonly());
                let mut hash = Sha256::new();
                std::io::copy(&mut std::fs::File::open(&path)?, &mut hash)?;
                files.insert(
                    key,
                    File {
                        path,
                        hash: hex::encode(hash.finalize()),
                        mode,
                        size: metadata.len(),
                    },
                );
            }
        }
    }
    Ok(files)
}

fn preview(file: Option<&File>, budget: &mut u64) -> Option<String> {
    let file = file?;
    if file.size > (*budget).min(128 * 1024) {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(&file.path)
        .ok()?
        .take(file.size + 1)
        .read_to_string(&mut text)
        .ok()?;
    if text.contains('\0') || text.len() as u64 != file.size {
        return None;
    }
    *budget -= text.len() as u64;
    Some(text)
}

pub(super) fn compare(root: Option<&Path>, after: &Files, details: bool) -> Result<Comparison> {
    let before = root.map(snapshot).transpose()?.unwrap_or_default();
    let mut result = Comparison::default();
    let mut budget = 512 * 1024;
    for path in before.keys().chain(after.keys()).collect::<BTreeSet<_>>() {
        let (old, new) = (before.get(path), after.get(path));
        let kind = match (old, new) {
            (Some(a), Some(b)) if a.hash == b.hash && a.mode == b.mode => continue,
            (None, _) => {
                result.added += 1;
                "added"
            }
            (_, None) => {
                result.deleted += 1;
                "deleted"
            }
            _ => {
                result.modified += 1;
                "modified"
            }
        };
        if !details {
            continue;
        }
        if result.files.len() == 250 {
            result.truncated = true;
            continue;
        }
        let before = preview(old, &mut budget);
        let after = preview(new, &mut budget);
        let omitted = old.is_some() != before.is_some() || new.is_some() != after.is_some();
        result.files.push(Change {
            path: path.clone(),
            kind: kind.into(),
            before,
            after,
            omitted,
        });
    }
    Ok(result)
}

#[test]
fn omitted_source_still_counts_and_invalidates_review() {
    let root = tempfile::tempdir().unwrap();
    let large = root.path().join("large");
    std::fs::write(&large, vec![b'a'; 128 * 1024 + 1]).unwrap();
    std::fs::write(root.path().join("binary"), [0, 1, 2]).unwrap();
    let files = snapshot(root.path()).unwrap();
    let result = compare(None, &files, true).unwrap();
    assert_eq!(result.added, 2);
    assert!(result.files.iter().all(|f| f.omitted && f.after.is_none()));
    std::fs::write(large, vec![b'b'; 128 * 1024 + 1]).unwrap();
    let new = snapshot(root.path()).unwrap();
    assert_ne!(fingerprint(&files).unwrap(), fingerprint(&new).unwrap());
}

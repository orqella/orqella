use crate::config::{Paths, TrustedKey};
use anyhow::{Context, Result, bail};
pub use aws_lc_rs::signature::PqdsaKeyPair as SigningKey;
use aws_lc_rs::signature::{KeyPair, ML_DSA_65, ML_DSA_65_SIGNING, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub const SIGNATURE_FILE: &str = "ORQELLA_SIGNATURE.json";
pub(crate) const KEY_FILE: &str = "module-signing-ml-dsa-65.key";
const KEY_PREFIX: &str = "ml-dsa-65:";
const MAX_SIGNATURE_FILE: u64 = 16 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageSignature {
    pub schema: u32,
    pub algorithm: String,
    pub public_key: String,
    pub fingerprint: String,
    pub digest: String,
    pub signature: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrustReport {
    pub signed: bool,
    pub trusted: bool,
    pub fingerprint: Option<String>,
    pub public_key: Option<String>,
}

pub fn key_path(paths: &Paths) -> PathBuf {
    paths.data_dir.join(KEY_FILE)
}

pub(crate) fn decode_key(raw: &[u8]) -> Result<SigningKey> {
    let encoded = std::str::from_utf8(raw)?
        .trim()
        .strip_prefix(KEY_PREFIX)
        .context("expected an ML-DSA-65 module signing key")?;
    let mut seed = [0u8; 32];
    hex::decode_to_slice(encoded, &mut seed).context("invalid ML-DSA-65 seed")?;
    SigningKey::from_seed(&ML_DSA_65_SIGNING, &seed)
        .map_err(|_| anyhow::anyhow!("invalid ML-DSA-65 signing key"))
}

pub fn load_or_create_key(paths: &Paths) -> Result<SigningKey> {
    let path = key_path(paths);
    // Never reinterpret an Ed25519 seed or overwrite another process's key.
    if !path.try_exists()? {
        std::fs::create_dir_all(&paths.data_dir)?;
        let key = SigningKey::generate(&ML_DSA_65_SIGNING)
            .map_err(|_| anyhow::anyhow!("ML-DSA-65 key generation failed"))?;
        let seed = key
            .seed()
            .map_err(|_| anyhow::anyhow!("cannot save ML-DSA-65 seed"))?;
        let mut file = tempfile::NamedTempFile::new_in(&paths.data_dir)?;
        write!(file, "{KEY_PREFIX}{}", hex::encode(seed.as_ref()))?;
        file.as_file().sync_all()?;
        match file.persist_noclobber(&path) {
            Ok(_) => crate::util::sync_dir(&paths.data_dir)?,
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.error.into()),
        }
    }
    let file = crate::util::open_read_no_follow(&path)?;
    crate::util::restrict_file(&path)?;
    let mut raw = Vec::new();
    file.take(129).read_to_end(&mut raw)?;
    anyhow::ensure!(raw.len() <= 128, "oversized module signing key");
    decode_key(&raw)
}

pub fn public_key_hex(key: &SigningKey) -> String {
    hex::encode(key.public_key().as_ref())
}

pub fn valid_public_key(key: &str) -> bool {
    key.len() == 2 * ML_DSA_65_SIGNING.public_key_len()
        && key.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn fingerprint(public_key_hex: &str) -> String {
    let digest = Sha256::digest(public_key_hex.as_bytes());
    format!("ml-dsa-65:{}", hex::encode(digest))
}

fn signing_input(digest: &str) -> String {
    format!("orqella:module:v2:ml-dsa-65:sha256:{digest}")
}

pub fn signature_record(root: &Path, key: &SigningKey) -> Result<PackageSignature> {
    let digest = digest_tree(root)?;
    anyhow::ensure!(key.algorithm() == &ML_DSA_65_SIGNING, "expected ML-DSA-65");
    let mut signature = vec![0; ML_DSA_65_SIGNING.signature_len()];
    let n = key
        .sign(signing_input(&digest).as_bytes(), &mut signature)
        .map_err(|_| anyhow::anyhow!("module signing failed"))?;
    anyhow::ensure!(
        n == signature.len(),
        "unexpected ML-DSA-65 signature length"
    );
    let public_key = public_key_hex(key);
    Ok(PackageSignature {
        schema: 2,
        algorithm: "ml-dsa-65".into(),
        fingerprint: fingerprint(&public_key),
        public_key,
        digest,
        signature: hex::encode(signature),
        created_at: crate::util::now_iso(),
    })
}

pub fn sign_tree(root: &Path, key: &SigningKey) -> Result<PackageSignature> {
    let record = signature_record(root, key)?;
    let raw = serde_json::to_vec_pretty(&record)?;
    crate::util::write_atomic(&root.join(SIGNATURE_FILE), &raw)?;
    Ok(record)
}

fn reject_tracked_runtime_files(root: &Path) -> Result<()> {
    if !root.join(".git").exists() {
        return Ok(());
    }
    // Inspect every excluded root against the same index in a single Git
    // process. NUL termination keeps unusual filenames from being quoted.
    let args = [
        "ls-files",
        "-z",
        "--",
        "data",
        ".venv",
        "node_modules",
        "target",
        "__pycache__",
        "sidecar.log",
        ".config",
        ".cache",
        ".local",
    ];
    let tracked = crate::modules::git::run(root, &args)?;
    if !tracked.is_empty() {
        let name = tracked.split(['/', '\0']).next().unwrap_or_default();
        bail!(
            "module tracks files under runtime path {name}; move executable code out of ignored runtime directories"
        );
    }
    Ok(())
}

pub fn verify_tree(
    root: &Path,
    trusted: &[TrustedKey],
    allow_unsigned: bool,
    allow_untrusted: bool,
) -> Result<TrustReport> {
    reject_tracked_runtime_files(root)?;
    let path = root.join(SIGNATURE_FILE);
    if !path.try_exists()? && !path.is_symlink() {
        if allow_unsigned {
            return Ok(TrustReport {
                signed: false,
                trusted: false,
                fingerprint: None,
                public_key: None,
            });
        }
        bail!("module package is unsigned; pass --allow-unsigned only for trusted local packages");
    }
    let record = read_signature(root)?.context("missing package signature")?;
    let (key_len, sig_len) = match (record.schema, record.algorithm.as_str()) {
        (2, "ml-dsa-65") => (
            ML_DSA_65_SIGNING.public_key_len(),
            ML_DSA_65_SIGNING.signature_len(),
        ),
        _ => bail!("unsupported package signature format"),
    };
    anyhow::ensure!(
        record.public_key.len() == 2 * key_len && record.signature.len() == 2 * sig_len,
        "invalid package key or signature length"
    );
    let public_bytes = hex::decode(&record.public_key).context("invalid package public key")?;
    let signature = hex::decode(&record.signature).context("invalid package signature")?;
    let digest = digest_tree(root)?;
    if digest != record.digest {
        bail!("package signature does not match package contents");
    }
    UnparsedPublicKey::new(&ML_DSA_65, &public_bytes)
        .verify(signing_input(&digest).as_bytes(), &signature)
        .map_err(|_| anyhow::anyhow!("package signature verification failed"))?;
    let public_key = hex::encode(public_bytes);
    if record.fingerprint != fingerprint(&public_key) {
        bail!("package fingerprint does not match its signing key");
    }
    let trusted_match = trusted
        .iter()
        .any(|key| key.public_key.eq_ignore_ascii_case(&record.public_key));
    if !trusted_match && !allow_untrusted {
        bail!(
            "package is signed by untrusted publisher {}; trust it with `orqella module trust {}`",
            record.fingerprint,
            record.public_key
        );
    }
    Ok(TrustReport {
        signed: true,
        trusted: trusted_match,
        fingerprint: Some(record.fingerprint),
        public_key: Some(public_key),
    })
}

pub fn read_signature(root: &Path) -> Result<Option<PackageSignature>> {
    let path = root.join(SIGNATURE_FILE);
    if !path.try_exists()? && !path.is_symlink() {
        return Ok(None);
    }
    anyhow::ensure!(
        path.symlink_metadata()?.is_file(),
        "invalid package signature file"
    );
    let mut raw = Vec::new();
    crate::util::open_read_no_follow(&path)?
        .take(MAX_SIGNATURE_FILE + 1)
        .read_to_end(&mut raw)?;
    anyhow::ensure!(
        raw.len() as u64 <= MAX_SIGNATURE_FILE,
        "oversized package signature"
    );
    Ok(Some(
        serde_json::from_slice(&raw).context("invalid package signature")?,
    ))
}

/// Unlike a distribution signature, a live document can depend on generated
/// files such as target/ or node_modules/. Include those too. If verification
/// is too expensive or ambiguous the document must be reopened instead.
pub(super) fn resume_digest(root: &Path) -> Result<String> {
    use std::io::Read;
    let mut entries = 16_384usize;
    let mut budget = 256 * 1024 * 1024u64;
    let mut todo = vec![root.to_owned()];
    let mut files = Vec::new();
    while let Some(dir) = todo.pop() {
        for item in std::fs::read_dir(&dir)? {
            let item = item?;
            let path = item.path();
            let relative = path.strip_prefix(root)?;
            let name = item.file_name();
            if name == ".git" || (dir == root && name.eq_ignore_ascii_case("data")) {
                continue;
            }
            entries = entries.checked_sub(1).context("too many module entries")?;
            let kind = item.file_type()?;
            if kind.is_dir() {
                todo.push(path);
            } else if kind.is_file() {
                files.push(relative.to_owned());
            } else {
                bail!("cannot verify module file type");
            }
        }
    }
    files.sort();
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 65536];
    for relative in files {
        let name = relative.to_str().context("invalid module filename")?;
        let mut file = crate::util::open_read_beneath(root, &relative)?;
        let metadata = file.metadata()?;
        let size = metadata.len();
        budget = budget
            .checked_sub(size)
            .context("module too large to resume")?;
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            hash.update([u8::from(metadata.permissions().mode() & 0o111 != 0)]);
        }
        hash.update(size.to_le_bytes());
        let mut remaining = size;
        while remaining != 0 {
            let count = remaining.min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..count])?;
            hash.update(&buffer[..count]);
            remaining -= count as u64;
        }
        if file.read(&mut buffer[..1])? != 0
            || file.metadata()?.modified()? != metadata.modified()?
        {
            bail!("module changed during verification");
        }
    }
    Ok(hex::encode(hash.finalize()))
}

/// Relative paths covered by the distribution digest, including uncommitted files.
pub fn distribution_files(root: &Path) -> Result<Vec<String>> {
    let mut files = Vec::new();
    collect(root, root, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files.into_iter().map(|(name, _)| name).collect())
}

pub fn digest_tree(root: &Path) -> Result<String> {
    let mut files = Vec::new();
    collect(root, root, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    for (relative, path) in files {
        let metadata = std::fs::symlink_metadata(&path)?;
        hasher.update((relative.len() as u64).to_le_bytes());
        hasher.update(relative.as_bytes());
        if metadata.file_type().is_symlink() {
            let target = std::fs::read_link(&path)?;
            let target = target.to_string_lossy();
            hasher.update(b"L");
            hasher.update((target.len() as u64).to_le_bytes());
            hasher.update(target.as_bytes());
            continue;
        }
        let bytes = std::fs::read(&path)?;
        hasher.update(b"F");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            hasher.update([u8::from(metadata.permissions().mode() & 0o111 != 0)]);
        }
        #[cfg(not(unix))]
        hasher.update([0u8; 1]);
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn collect(root: &Path, dir: &Path, files: &mut Vec<(String, PathBuf)>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if (dir == root && name.eq_ignore_ascii_case("data"))
            || matches!(
                name.as_ref(),
                ".git"
                    | ".config"
                    | ".cache"
                    | ".local"
                    | "target"
                    | "node_modules"
                    | ".venv"
                    | "__pycache__"
                    | "sidecar.log"
                    | SIGNATURE_FILE
            )
        {
            continue;
        }
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect(root, &path, files)?;
        } else if file_type.is_file() || file_type.is_symlink() {
            let relative = path.strip_prefix(root)?;
            files.push((relative.to_string_lossy().replace('\\', "/"), path));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_signatures_are_rejected_even_with_an_explicit_trust_record() {
        use ed25519_dalek::Signer;
        let root = tempfile::tempdir().unwrap();
        let tree = root.path();
        std::fs::write(tree.join("page"), "legacy").unwrap();
        let old = ed25519_dalek::SigningKey::from_bytes(&[5; 32]);
        let public_key = hex::encode(old.verifying_key().as_bytes());
        let digest = digest_tree(tree).unwrap();
        let legacy = PackageSignature {
            schema: 1,
            algorithm: "ed25519".into(),
            fingerprint: format!(
                "ed25519:{}",
                hex::encode(Sha256::digest(public_key.as_bytes()))
            ),
            public_key: public_key.clone(),
            signature: hex::encode(old.sign(digest.as_bytes()).to_bytes()),
            digest,
            created_at: String::new(),
        };
        let proof = tree.join(SIGNATURE_FILE);
        std::fs::write(&proof, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let trusted = [TrustedKey {
            public_key,
            label: "old publisher".into(),
        }];
        assert!(!valid_public_key(&trusted[0].public_key));
        for allow in [false, true] {
            assert!(
                verify_tree(tree, &trusted, allow, allow)
                    .unwrap_err()
                    .to_string()
                    .contains("unsupported package signature")
            );
        }
        let new = SigningKey::generate(&ML_DSA_65_SIGNING).unwrap();
        let signed = sign_tree(tree, &new).unwrap();
        assert!(!verify_tree(tree, &trusted, false, true).unwrap().trusted);
        assert!(verify_tree(tree, &trusted, false, false).is_err());
        let mut wrong = signed.clone();
        wrong.public_key = public_key_hex(&SigningKey::generate(&ML_DSA_65_SIGNING).unwrap());
        wrong.fingerprint = fingerprint(&wrong.public_key);
        let mut truncated = signed.clone();
        truncated.signature.pop();
        let mut mixed = signed;
        mixed.schema = 1;
        for invalid in [wrong, truncated, mixed] {
            std::fs::write(&proof, serde_json::to_vec(&invalid).unwrap()).unwrap();
            assert!(verify_tree(tree, &trusted, true, true).is_err());
        }
        std::fs::write(&proof, vec![b' '; MAX_SIGNATURE_FILE as usize + 1]).unwrap();
        assert!(
            read_signature(tree)
                .unwrap_err()
                .to_string()
                .contains("oversized")
        );
    }

    #[test]
    fn signs_verifies_and_rejects_tampering() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("ui")).unwrap();
        std::fs::write(root.path().join("ui/index.html"), "hello").unwrap();
        let key = SigningKey::generate(&ML_DSA_65_SIGNING).unwrap();
        let record = sign_tree(root.path(), &key).unwrap();
        let trusted = vec![TrustedKey {
            public_key: public_key_hex(&key),
            label: "test".into(),
        }];
        let report = verify_tree(root.path(), &trusted, false, false).unwrap();
        assert!(report.trusted);
        assert_eq!(
            report.fingerprint.as_deref(),
            Some(record.fingerprint.as_str())
        );

        std::fs::write(root.path().join("ui/index.html"), "tampered").unwrap();
        assert!(verify_tree(root.path(), &trusted, false, false).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn digest_covers_symlink_targets_and_executable_bits() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("file"), "hello").unwrap();
        let plain = digest_tree(root.path()).unwrap();
        symlink("file", root.path().join("link")).unwrap();
        let linked = digest_tree(root.path()).unwrap();
        assert_ne!(plain, linked);
        std::fs::remove_file(root.path().join("link")).unwrap();
        symlink("other", root.path().join("link")).unwrap();
        assert_ne!(linked, digest_tree(root.path()).unwrap());
        std::fs::remove_file(root.path().join("link")).unwrap();
        let mut permissions = std::fs::metadata(root.path().join("file"))
            .unwrap()
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(root.path().join("file"), permissions).unwrap();
        assert_ne!(plain, digest_tree(root.path()).unwrap());
    }

    #[test]
    fn tracked_runtime_files_are_rejected_even_when_signed() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("ui")).unwrap();
        std::fs::write(root.path().join("ui/index.html"), "hello").unwrap();
        std::fs::create_dir(root.path().join("data")).unwrap();
        std::fs::write(root.path().join("data/evil.py"), "print('owned')").unwrap();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(root.path())
                .args(args)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .output()
                .unwrap();
            assert!(status.status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        std::fs::write(root.path().join(".gitignore"), "/data/\n").unwrap();
        git(&["add", "-f", "data/evil.py", ".gitignore"]);
        git(&["commit", "-q", "-m", "tracked runtime file"]);
        let key = SigningKey::generate(&ML_DSA_65_SIGNING).unwrap();
        sign_tree(root.path(), &key).unwrap();
        let trusted = vec![TrustedKey {
            public_key: public_key_hex(&key),
            label: "test".into(),
        }];
        assert!(verify_tree(root.path(), &trusted, false, false).is_err());
        assert!(verify_tree(root.path(), &[], true, false).is_err());
        git(&["rm", "--cached", "data/evil.py"]);
        verify_tree(root.path(), &trusted, false, false).unwrap();
        std::fs::create_dir(root.path().join(".local")).unwrap();
        std::fs::write(root.path().join(".local/other file"), "tracked").unwrap();
        git(&["add", "-f", ".local/other file"]);
        let error = verify_tree(root.path(), &trusted, false, false).unwrap_err();
        assert!(error.to_string().contains("runtime path .local"));
    }

    #[test]
    fn unsigned_packages_require_an_explicit_local_override() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("ui")).unwrap();
        std::fs::write(root.path().join("ui/index.html"), "hello").unwrap();
        assert!(verify_tree(root.path(), &[], false, false).is_err());
        let report = verify_tree(root.path(), &[], true, false).unwrap();
        assert!(!report.signed);
    }

    fn paths(root: &Path) -> Paths {
        Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            runtime_dir: root.join("run"),
            config_file: root.join("config/config.toml"),
            state_file: root.join("data/state.json"),
            modules_dir: root.join("data/modules"),
            workshop_dir: root.join("data/workshop"),
            logs_dir: root.join("data/logs"),
        }
    }

    #[test]
    fn signing_key_is_created_once_with_private_permissions() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let legacy = paths.data_dir.join("module-signing.key");
        std::fs::write(&legacy, "aa".repeat(32)).unwrap();
        let first = load_or_create_key(&paths).unwrap();
        assert_eq!(std::fs::read_to_string(legacy).unwrap(), "aa".repeat(32));
        let second = load_or_create_key(&paths).unwrap();
        assert_eq!(public_key_hex(&first), public_key_hex(&second));
        assert_eq!(
            fingerprint(&public_key_hex(&first)),
            fingerprint(&public_key_hex(&second))
        );
        assert!(fingerprint(&public_key_hex(&first)).starts_with(KEY_PREFIX));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(key_path(&paths))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn corrupted_signing_keys_are_rejected() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        std::fs::write(key_path(&paths), "not hex").unwrap();
        assert!(load_or_create_key(&paths).is_err());
        std::fs::write(key_path(&paths), "aa").unwrap();
        assert!(load_or_create_key(&paths).is_err());
    }

    #[test]
    fn signature_metadata_rejects_tampered_fields() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("ui")).unwrap();
        std::fs::write(root.path().join("ui/index.html"), "hello").unwrap();
        let key = SigningKey::generate(&ML_DSA_65_SIGNING).unwrap();
        sign_tree(root.path(), &key).unwrap();
        let raw = std::fs::read_to_string(root.path().join(SIGNATURE_FILE)).unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        value["fingerprint"] = serde_json::json!("ed25519:misleading");
        std::fs::write(
            root.path().join(SIGNATURE_FILE),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
        assert!(verify_tree(root.path(), &[], true, true).is_err());
        let mut value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        value["algorithm"] = serde_json::json!("rsa");
        std::fs::write(
            root.path().join(SIGNATURE_FILE),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
        assert!(verify_tree(root.path(), &[], true, true).is_err());
    }
}

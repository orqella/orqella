use crate::config::{Config, Paths};
use anyhow::{Context, Result, bail};
use flate2::read::GzDecoder;
use minisign_verify::{PublicKey, Signature};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use url::Url;

pub const UPDATE_MANIFEST: &str = "ORQELLA_UPDATE.json";
pub const UPDATE_SIGNATURE: &str = "ORQELLA_UPDATE.json.minisig";
const UPDATE_MANIFEST_SCHEMA: u32 = 2;
const UPDATE_STATE_FILE: &str = "update-state.json";
const GITHUB_API: &str = "https://api.github.com";
const DEFAULT_REPOSITORY: &str = "orqella/orqella";
const MAX_RELEASES_PAGES: usize = 3;
const MAX_METADATA_BYTES: u64 = 256 * 1024;
const MAX_UPDATE_ASSET_BYTES: u64 = 512 * 1024 * 1024;
const HEALTH_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateManifest {
    pub schema: u32,
    pub archives: Vec<ArchiveHash>,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub commit: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub published_at: String,
    #[serde(default)]
    pub notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveHash {
    pub name: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AppliedUpdate {
    #[serde(default)]
    version: String,
    #[serde(default)]
    tag: String,
    #[serde(default)]
    asset: String,
    #[serde(default)]
    applied_at: String,
}

#[derive(Debug, Clone, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Debug, Clone)]
struct ReleaseCandidate {
    version: Version,
    tag: String,
    published_at: String,
    notes: String,
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Clone)]
struct ResolvedRelease {
    release: ReleaseCandidate,
    asset: GithubAsset,
    sha256: String,
    manifest_sha256: String,
    signer: String,
    platform: &'static str,
}

enum RestartMode {
    Service,
    Spawned(Child),
    Manual,
}

fn client_tls(provider: rustls::crypto::CryptoProvider) -> Result<rustls::ClientConfig> {
    use rustls_platform_verifier::BuilderVerifierExt;
    let builder = rustls::ClientConfig::builder_with_provider(provider.into())
        .with_protocol_versions(&[&rustls::version::TLS13])?;
    let verified = builder
        .clone()
        .with_platform_verifier()
        .unwrap_or_else(|error| {
            // A minimal or offline machine may have no CA bundle. Keep HTTP usable
            // for loopback, but trust no HTTPS server until the store is repaired.
            tracing::warn!(%error, "platform CA store unavailable; HTTPS disabled for this client");
            builder.with_root_certificates(rustls::RootCertStore::empty())
        });
    Ok(verified.with_no_client_auth())
}

pub(crate) fn hub_tls() -> Result<rustls::ClientConfig> {
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    provider.kx_groups = vec![rustls::crypto::aws_lc_rs::kx_group::X25519MLKEM768];
    client_tls(provider)
}

/// GitHub's release API and asset redirects do not all support ML-KEM.
/// Keep this exception on distribution clients, never hub or peer sessions.
pub(crate) fn distribution_tls() -> Result<rustls::ClientConfig> {
    client_tls(rustls::crypto::aws_lc_rs::default_provider())
}

fn github_client() -> Result<reqwest::blocking::Client> {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_str(&format!("orqella/{}", env!("CARGO_PKG_VERSION")))?,
    );
    headers.insert(
        reqwest::header::ACCEPT,
        reqwest::header::HeaderValue::from_static("application/vnd.github+json"),
    );
    headers.insert(
        "X-GitHub-Api-Version",
        reqwest::header::HeaderValue::from_static("2022-11-28"),
    );
    let mut builder = reqwest::blocking::Client::builder().https_only(true);
    if let Ok(token) = std::env::var("ORQELLA_GITHUB_TOKEN")
        && !token.trim().is_empty()
    {
        headers.insert(
            reqwest::header::AUTHORIZATION,
            reqwest::header::HeaderValue::from_str(&format!("Bearer {}", token.trim()))?,
        );
    } else {
        builder = builder.tls_backend_preconfigured(distribution_tls()?);
    }
    builder
        .default_headers(headers)
        .timeout(Duration::from_secs(20))
        .build()
        .context("could not create the GitHub API client")
}

fn download_client() -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .https_only(true)
        .tls_backend_preconfigured(distribution_tls()?)
        .user_agent(format!("orqella/{}", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(300))
        .build()
        .context("could not create the update download client")
}

fn normalize_repository(value: &str) -> Result<String> {
    let value = value.trim();
    let value = if value.is_empty() {
        DEFAULT_REPOSITORY
    } else {
        value
    };
    let value = value.trim_end_matches('/');
    let value = value.strip_suffix(".git").unwrap_or(value);
    let value = value
        .strip_prefix("https://github.com/")
        .or_else(|| value.strip_prefix("http://github.com/"))
        .unwrap_or(value);
    let mut parts = value.split('/');
    let owner = parts.next().unwrap_or_default();
    let repository = parts.next().unwrap_or_default();
    if parts.next().is_some()
        || !valid_repository_component(owner)
        || !valid_repository_component(repository)
    {
        bail!("[update] repository must be owner/repo or a GitHub repository URL");
    }
    Ok(format!("{owner}/{repository}"))
}

fn valid_repository_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 100
        && value != "."
        && value != ".."
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn fetch_releases(
    client: &reqwest::blocking::Client,
    repository: &str,
) -> Result<Vec<GithubRelease>> {
    let mut releases = Vec::new();
    for page in 1..=MAX_RELEASES_PAGES {
        let url = format!("{GITHUB_API}/repos/{repository}/releases?per_page=100&page={page}");
        let response = client
            .get(&url)
            .send()
            .with_context(|| format!("could not reach the GitHub Releases API for {repository}"))?;
        let status = response.status();
        let body = response.text().unwrap_or_default();
        if !status.is_success() {
            bail!(
                "GitHub Releases API returned {status}: {}",
                body_tail(&body)
            );
        }
        let batch: Vec<GithubRelease> = serde_json::from_str(&body)
            .context("GitHub Releases API returned an invalid release list")?;
        if batch.is_empty() {
            break;
        }
        releases.extend(batch);
    }
    Ok(releases)
}

fn tag_version(tag: &str) -> Option<Version> {
    Version::parse(tag.strip_prefix('v')?).ok()
}

fn latest_release(releases: Vec<GithubRelease>) -> Result<ReleaseCandidate> {
    let mut best: Option<ReleaseCandidate> = None;
    for release in releases {
        if release.draft || release.prerelease {
            continue;
        }
        let Some(version) = tag_version(&release.tag_name) else {
            continue;
        };
        if !version.pre.is_empty() || !version.build.is_empty() {
            continue;
        }
        let candidate = ReleaseCandidate {
            version: version.clone(),
            tag: release.tag_name,
            published_at: release.published_at.unwrap_or_default(),
            notes: truncate(release.body.unwrap_or_default(), 4_000),
            assets: release.assets,
        };
        if best
            .as_ref()
            .is_none_or(|current| candidate.version > current.version)
        {
            best = Some(candidate);
        }
    }
    best.context("no stable daemon release was found (expected a v<version> tag)")
}

fn platform() -> Result<(&'static str, &'static str)> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Ok(("linux-x86_64", ".tar.gz")),
        ("macos", "x86_64") => Ok(("macos-x86_64", ".tar.gz")),
        ("macos", "aarch64") => Ok(("macos-arm64", ".tar.gz")),
        ("windows", "x86_64") => Ok(("windows-x86_64", ".zip")),
        (os, arch) => bail!("no daemon release asset is published for {os}/{arch}"),
    }
}

fn find_asset(assets: &[GithubAsset], name: &str) -> Option<GithubAsset> {
    assets.iter().find(|asset| asset.name == name).cloned()
}

impl ResolvedRelease {
    fn review(&self, config: &Config) -> Result<String> {
        if config.machine_id.trim().is_empty() {
            bail!("missing destination machine ID");
        }
        let binding = (
            "orqella.daemon.review.v1",
            &config.machine_id,
            current_version().to_string(),
            normalize_repository(&config.update.repository)?,
            &self.release.tag,
            &self.asset.name,
            self.asset.size,
            &self.sha256,
            &self.manifest_sha256,
            &self.signer,
        );
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(&binding)?)))
    }

    fn require_review(&self, config: &Config, review: &str) -> Result<()> {
        if self.review(config)? != review {
            bail!("machine, source or release changed; run `orqella update check` again");
        }
        Ok(())
    }
}

fn resolve_release(config: &Config, release: ReleaseCandidate) -> Result<ResolvedRelease> {
    let (platform, extension) = platform()?;
    let name = format!("orqella-{}-{platform}{extension}", release.version);
    let asset = find_asset(&release.assets, &name).with_context(|| {
        format!(
            "release {} has no {platform} archive ({extension})",
            release.tag
        )
    })?;
    let metadata = |name| {
        find_asset(&release.assets, name).with_context(|| {
            format!(
                "release {} lacks {name}; wait for signed archive hashes",
                release.tag
            )
        })
    };
    let manifest_asset = metadata(UPDATE_MANIFEST)?;
    let signature_asset = metadata(UPDATE_SIGNATURE)?;
    // Release asset URLs must never receive the GitHub API token.
    let client = reqwest::blocking::Client::builder()
        .https_only(true)
        .tls_backend_preconfigured(distribution_tls()?)
        .timeout(Duration::from_secs(20))
        .build()?;
    let manifest = download_bytes(&client, &manifest_asset, MAX_METADATA_BYTES)?;
    let signature = download_bytes(&client, &signature_asset, MAX_METADATA_BYTES)?;
    let (proof, signer) = verify_release_manifest(config, &release, &manifest, &signature)?;
    let sha256 = proof.archive_hash(&name)?;
    Ok(ResolvedRelease {
        release,
        asset,
        sha256,
        manifest_sha256: hex::encode(Sha256::digest(&manifest)),
        signer,
        platform,
    })
}

fn configured_public_key(config: &Config) -> String {
    let configured = config.update.public_key.trim();
    if !configured.is_empty() {
        return configured.to_string();
    }
    if let Ok(value) = std::env::var("ORQELLA_UPDATE_PUBLIC_KEY")
        && !value.trim().is_empty()
    {
        return value.trim().to_string();
    }
    option_env!("ORQELLA_UPDATE_PUBLIC_KEY")
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            (normalize_repository(&config.update.repository)
                .as_deref()
                .ok()
                == Some(DEFAULT_REPOSITORY))
            .then_some(option_env!("ORQELLA_BUILTIN_UPDATE_PUBLIC_KEY"))
            .flatten()
        })
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn update_public_key(config: &Config) -> Result<(PublicKey, String)> {
    let value = configured_public_key(config);
    if value.is_empty() {
        bail!(
            "no update signing key is configured; set [update] public_key or build with ORQELLA_UPDATE_PUBLIC_KEY"
        );
    }
    let encoded = publisher_key(value)?;
    let key = slh_publisher(&encoded)?;
    Ok((key, hex::encode(Sha256::digest(encoded.as_bytes()))))
}

/// Minisign also recognizes classical pins. Require the SL wire tag before
/// constructing a verifier; the verifier binds signatures to the key algorithm.
pub(crate) fn slh_publisher(encoded: &str) -> Result<PublicKey> {
    use base64::Engine;
    let raw = base64::engine::general_purpose::STANDARD.decode(encoded)?;
    anyhow::ensure!(
        raw.len() == 42 && raw.starts_with(b"SL"),
        "expected a Minisign 2 SLH-DSA public key"
    );
    PublicKey::from_base64(encoded).context("invalid SLH-DSA public key")
}

/// Resolve only local configuration. Network publishers supply literal keys.
pub(crate) fn publisher_key(mut value: String) -> Result<String> {
    let path = Path::new(&value);
    if !value.starts_with("untrusted comment:")
        && (value.ends_with(".pub") || value.contains(std::path::MAIN_SEPARATOR))
        && path.is_file()
    {
        value = std::fs::read_to_string(path).context("cannot read update signing public key")?;
    }
    let encoded = if value.starts_with("untrusted comment:") {
        value.lines().nth(1).unwrap_or_default().trim()
    } else {
        value.trim()
    };
    Ok(encoded.to_string())
}

pub(crate) fn signed_version(signature: &Signature, expected: &str) -> bool {
    let mut versions = signature
        .trusted_comment()
        .split_whitespace()
        .filter_map(|word| word.strip_prefix("version:"));
    versions.next() == Some(expected) && versions.next().is_none()
}

fn verify_release_manifest(
    config: &Config,
    release: &ReleaseCandidate,
    manifest_bytes: &[u8],
    signature_bytes: &[u8],
) -> Result<(UpdateManifest, String)> {
    if manifest_bytes.len() as u64 > MAX_METADATA_BYTES {
        bail!("update manifest is too large");
    }
    let manifest: UpdateManifest = serde_json::from_slice(manifest_bytes)
        .context("a signed schema 2 manifest with archive hashes is required")?;
    if manifest.schema != UPDATE_MANIFEST_SCHEMA {
        bail!(
            "unsupported update manifest schema {}; expected {UPDATE_MANIFEST_SCHEMA}",
            manifest.schema
        );
    }
    let version = Version::parse(&manifest.version)
        .with_context(|| format!("invalid release version {:?}", manifest.version))?;
    if version != release.version {
        bail!(
            "update manifest version {version} does not match release {}",
            release.tag
        );
    }
    let signature_text =
        std::str::from_utf8(signature_bytes).context("update signature is not UTF-8")?;
    let signature =
        Signature::decode(signature_text).context("update manifest signature is malformed")?;
    if !signed_version(&signature, &manifest.version) {
        bail!("update manifest signature does not cover its version");
    }
    let (key, signer) = update_public_key(config)?;
    key.verify(manifest_bytes, &signature, false)
        .context("update manifest signature did not verify")?;
    Ok((manifest, signer))
}

impl UpdateManifest {
    fn archive_hash(&self, name: &str) -> Result<String> {
        let mut entries = self.archives.iter().filter(|a| a.name == name);
        let hash = &entries
            .next()
            .with_context(|| format!("no signed checksum for {name}"))?
            .sha256;
        if entries.next().is_some() || !valid_digest(hash) {
            bail!("invalid or duplicate signed checksum for {name}");
        }
        Ok(hash.clone())
    }
}

pub(crate) fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or_else(|_| Version::new(0, 0, 0))
}

fn applied_update(paths: &Paths) -> Option<AppliedUpdate> {
    let raw = std::fs::read_to_string(paths.data_dir.join(UPDATE_STATE_FILE)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn record_applied(paths: &Paths, state: &Value) -> Result<()> {
    let value = AppliedUpdate {
        version: state["version"]
            .as_str()
            .context("missing update version")?
            .into(),
        tag: state["tag"].as_str().context("missing update tag")?.into(),
        asset: state["asset"]
            .as_str()
            .context("missing update asset")?
            .into(),
        applied_at: crate::util::now_iso(),
    };
    let raw = serde_json::to_vec_pretty(&value)?;
    let path = paths.data_dir.join(UPDATE_STATE_FILE);
    crate::util::write_atomic(&path, &raw)?;
    let _ = crate::util::restrict_file(&path);
    Ok(())
}

fn enforce_forward_update(paths: &Paths, version: &Version) -> Result<()> {
    let current = current_version();
    if version <= &current {
        bail!("release {version} is not newer than the running version {current}");
    }
    if let Some(applied) = applied_update(paths)
        && let Ok(applied_version) = Version::parse(&applied.version)
        && version <= &applied_version
    {
        bail!(
            "release {version} is not newer than the last applied update {applied_version} (rollback refused)"
        );
    }
    Ok(())
}

pub fn check(config: &Config, paths: &Paths) -> Result<Value> {
    if let Some(pending) = confirm_pending(config, paths)? {
        return Ok(json!({
            "ok": true,
            "current": pending["previous_version"],
            "latest": pending["version"],
            "available": false,
            "status": "pending_restart",
            "message": "Restart the manually managed daemon to finish updating.",
        }));
    }
    let repository = normalize_repository(&config.update.repository)?;
    let client = github_client()?;
    let release = latest_release(fetch_releases(&client, &repository)?)?;
    let current = current_version();
    let mut value = json!({
        "ok": true,
        "repository": repository,
        "current": current.to_string(),
        "latest": release.version.to_string(),
        "latest_tag": release.tag,
        "published_at": release.published_at,
        "notes": release.notes,
        "available": false,
        "signed": false,
    });
    if release.version <= current {
        return Ok(value);
    }
    enforce_forward_update(paths, &release.version)?;
    let resolved = resolve_release(config, release)?;
    value["review"] = json!(resolved.review(config)?);
    value["machine_id"] = json!(config.machine_id);
    value["sha256"] = json!(resolved.sha256);
    value["manifest_sha256"] = json!(resolved.manifest_sha256);
    value["signer"] = json!(resolved.signer);
    value["available"] = json!(true);
    value["asset"] = json!(resolved.asset.name);
    value["asset_size"] = json!(resolved.asset.size);
    value["platform"] = json!(resolved.platform);
    value["signed"] = json!(true);
    value["release_url"] = json!(format!(
        "https://github.com/{}/releases/tag/{}",
        normalize_repository(&config.update.repository)?,
        resolved.release.tag
    ));
    Ok(value)
}

fn validate_asset_url(value: &str) -> Result<Url> {
    let url = Url::parse(value).context("update asset has an invalid download URL")?;
    if url.scheme() != "https" {
        bail!("refusing a non-HTTPS update asset URL");
    }
    Ok(url)
}

fn download_asset(
    client: &reqwest::blocking::Client,
    asset: &GithubAsset,
    destination: &Path,
    max_bytes: u64,
) -> Result<()> {
    validate_asset_url(&asset.browser_download_url)?;
    if asset.size > max_bytes {
        bail!(
            "update asset {} is larger than the {} byte limit",
            asset.name,
            max_bytes
        );
    }
    let response = client
        .get(&asset.browser_download_url)
        .send()
        .with_context(|| format!("could not download {}", asset.name))?;
    let final_url = response.url().clone();
    if final_url.scheme() != "https" {
        bail!("refusing a non-HTTPS update download from {final_url}");
    }
    let status = response.status();
    if !status.is_success() {
        let body = response.text().unwrap_or_default();
        bail!(
            "downloading {} returned {status}: {}",
            asset.name,
            body_tail(&body)
        );
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(destination)
        .with_context(|| format!("could not create {}", destination.display()))?;
    let _ = crate::util::restrict_file(destination);
    let copied = std::io::copy(&mut response.take(max_bytes.saturating_add(1)), &mut file)
        .with_context(|| format!("could not save {}", asset.name))?;
    if copied > max_bytes {
        let _ = std::fs::remove_file(destination);
        bail!("update asset {} exceeded the size limit", asset.name);
    }
    file.sync_all()?;
    Ok(())
}

fn download_bytes(
    client: &reqwest::blocking::Client,
    asset: &GithubAsset,
    max_bytes: u64,
) -> Result<Vec<u8>> {
    validate_asset_url(&asset.browser_download_url)?;
    let response = client
        .get(&asset.browser_download_url)
        .send()
        .with_context(|| format!("could not download {}", asset.name))?;
    let final_url = response.url().clone();
    if final_url.scheme() != "https" {
        bail!("refusing a non-HTTPS update download from {final_url}");
    }
    let status = response.status();
    if !status.is_success() {
        let body = response.text().unwrap_or_default();
        bail!(
            "downloading {} returned {status}: {}",
            asset.name,
            body_tail(&body)
        );
    }
    let mut bytes = Vec::new();
    response
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .with_context(|| format!("could not read {}", asset.name))?;
    if bytes.len() as u64 > max_bytes {
        bail!("update file {} exceeded the size limit", asset.name);
    }
    Ok(bytes)
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file =
        std::fs::File::open(path).with_context(|| format!("could not open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn is_binary_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "orqella" || name == "orqella.exe")
}

fn extract_binary(archive: &Path, asset_name: &str, destination: &Path) -> Result<()> {
    if asset_name.ends_with(".zip") {
        extract_zip_binary(archive, destination)
    } else {
        extract_tar_binary(archive, destination)
    }
}

fn extract_tar_binary(archive: &Path, destination: &Path) -> Result<()> {
    let file = std::fs::File::open(archive)
        .with_context(|| format!("could not open {}", archive.display()))?;
    let decoder = GzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);
    for entry in archive.entries().context("could not read update archive")? {
        let mut entry = entry.context("could not read an update archive entry")?;
        // A directory entry such as `skills/orqella/` has the same file name
        // as the binary. Only the executable regular file may be extracted.
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().context("update archive entry has no path")?;
        if !is_binary_name(&path) {
            continue;
        }
        if entry.header().size().unwrap_or(0) > MAX_UPDATE_ASSET_BYTES {
            bail!("update binary is larger than the size limit");
        }
        let mut output = std::fs::File::create(destination)
            .with_context(|| format!("could not create {}", destination.display()))?;
        std::io::copy(&mut entry, &mut output)?;
        output.sync_all()?;
        return Ok(());
    }
    bail!("update archive does not contain an orqella binary")
}

fn extract_zip_binary(archive: &Path, destination: &Path) -> Result<()> {
    let file = std::fs::File::open(archive)
        .with_context(|| format!("could not open {}", archive.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("could not read update archive")?;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .context("could not read an update archive entry")?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().context("update archive entry has no name")?;
        if !is_binary_name(Path::new(name.as_ref())) {
            continue;
        }
        if entry.size() > MAX_UPDATE_ASSET_BYTES {
            bail!("update binary is larger than the size limit");
        }
        let mut output = std::fs::File::create(destination)
            .with_context(|| format!("could not create {}", destination.display()))?;
        std::io::copy(&mut entry, &mut output)?;
        output.sync_all()?;
        return Ok(());
    }
    bail!("update archive does not contain an orqella binary")
}

fn current_exe_path() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("could not locate the running orqella binary")?;
    Ok(exe.canonicalize().unwrap_or(exe))
}

fn install_binary(new_binary: &Path, target: &Path) -> Result<PathBuf> {
    let parent = target
        .parent()
        .with_context(|| format!("{} has no parent directory", target.display()))?;
    let staging = tempfile::Builder::new()
        .prefix(".orqella-update-")
        .tempdir_in(parent)?;
    let temporary = staging.path().join("new");
    let backup = target.with_file_name(format!(".orqella-previous-{}", uuid::Uuid::new_v4()));
    std::fs::copy(new_binary, &temporary)
        .with_context(|| format!("could not stage {}", temporary.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::OpenOptions::new()
        .write(true)
        .open(&temporary)?
        .sync_all()?;

    #[cfg(windows)]
    {
        std::fs::rename(target, &backup).with_context(|| {
            format!("could not move the running binary to {}", backup.display())
        })?;
        if let Err(error) = std::fs::rename(&temporary, target) {
            std::fs::rename(&backup, target).with_context(|| {
                format!(
                    "install failed ({error}); previous executable retained at {}",
                    backup.display()
                )
            })?;
            return Err(error).with_context(|| format!("could not install {}", target.display()));
        }
    }
    #[cfg(not(windows))]
    {
        // Keep the old inode reachable without ever removing the live path.
        if std::fs::hard_link(target, &backup).is_err() {
            std::fs::copy(target, &backup)?;
            std::fs::File::open(&backup)?.sync_all()?;
        }
        if let Err(error) = std::fs::rename(&temporary, target) {
            let _ = std::fs::remove_file(&backup);
            return Err(error).with_context(|| format!("could not install {}", target.display()));
        }
    }
    Ok(backup)
}

fn restore_binary(target: &Path, backup: &Path) -> Result<()> {
    #[cfg(windows)]
    let failed = target.with_file_name(format!(".orqella-failed-{}", uuid::Uuid::new_v4()));
    #[cfg(windows)]
    std::fs::rename(target, &failed)?;
    if let Err(error) = std::fs::rename(backup, target) {
        #[cfg(windows)]
        let _ = std::fs::rename(&failed, target);
        return Err(error).with_context(|| format!("could not restore {}", backup.display()));
    }
    #[cfg(windows)]
    let _ = std::fs::remove_file(failed);
    Ok(())
}

#[cfg(target_os = "linux")]
fn restart_service() -> Result<bool> {
    let Some(config_dir) = dirs::config_dir() else {
        return Ok(false);
    };
    let unit = config_dir.join("systemd/user/orqella.service");
    if !unit.is_file() {
        return Ok(false);
    }
    let status = Command::new("systemctl")
        .args(["--user", "restart", "orqella.service"])
        .status()
        .context("could not run systemctl")?;
    if !status.success() {
        bail!("systemctl could not restart orqella.service");
    }
    Ok(true)
}

#[cfg(target_os = "macos")]
fn restart_service() -> Result<bool> {
    let Some(home) = dirs::home_dir() else {
        return Ok(false);
    };
    let plist = home.join("Library/LaunchAgents/com.orqella.daemon.plist");
    if !plist.is_file() {
        return Ok(false);
    }
    let uid = unsafe { libc::getuid() };
    let service = format!("gui/{uid}/com.orqella.daemon");
    let status = Command::new("launchctl")
        .args(["kickstart", "-k", &service])
        .status()
        .context("could not run launchctl")?;
    if !status.success() {
        bail!("launchctl could not restart com.orqella.daemon");
    }
    Ok(true)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn restart_service() -> Result<bool> {
    Ok(false)
}

fn stop_process(pid: u32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(pid as i32, libc::SIGTERM);
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn health_client() -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .tls_certs_only([])
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(2))
        .build()
        .context("could not create the health-check client")
}

#[derive(Deserialize)]
struct Health {
    ok: bool,
    name: String,
    version: String,
}

fn matches_health(body: impl Read, expected: &str) -> bool {
    let mut bytes = Vec::new();
    body.take(MAX_METADATA_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_ok()
        && (bytes.len() as u64) <= MAX_METADATA_BYTES
        && bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{')
        && serde_json::from_slice::<Health>(&bytes)
            .is_ok_and(|health| health.ok && health.name == "Orqella" && health.version == expected)
}

fn healthy(response: reqwest::blocking::Response, expected: &str) -> bool {
    response.status().is_success() && matches_health(response, expected)
}

// A concurrent fork can briefly inherit the staged executable's write handle
// until exec closes it. Retry only a busy spawn, never a started process.
fn spawn_installed(command: &mut Command) -> std::io::Result<Child> {
    for delay_ms in [5, 10, 20, 40, 80, 160, 320] {
        match command.spawn() {
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            result => return result,
        }
    }
    command.spawn()
}

fn spawn_daemon(paths: &Paths, executable: &Path) -> Result<Child> {
    let log_path = paths.logs_dir.join("daemon.log");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("could not open {}", log_path.display()))?;
    let _ = crate::util::restrict_file(&log_path);
    let log_err = log.try_clone()?;
    let mut command = Command::new(executable);
    command
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x00000008 | 0x00000200);
    }
    spawn_installed(&mut command).context("could not start the daemon")
}

fn restart_daemon(
    config: &Config,
    paths: &Paths,
    executable: &Path,
    parent_pid: Option<u32>,
) -> Result<RestartMode> {
    if restart_service()? {
        return Ok(RestartMode::Service);
    }
    let client = health_client()?;
    let url = format!("{}healthz", config.loopback_origin());
    if let Some(pid) = parent_pid {
        if pid <= 1 || pid > i32::MAX as u32 {
            bail!("invalid daemon process id");
        }
        stop_process(pid);
        let deadline = Instant::now() + Duration::from_secs(5);
        while client.get(&url).send().is_ok() {
            if Instant::now() >= deadline {
                bail!("the old daemon did not stop; restart it manually and retry");
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    } else if let Ok(response) = client.get(&url).send() {
        if !healthy(response, env!("CARGO_PKG_VERSION")) {
            bail!("unexpected daemon identity, health or version at {url}");
        }
        return Ok(RestartMode::Manual);
    }
    Ok(RestartMode::Spawned(spawn_daemon(paths, executable)?))
}

fn wait_for_health(config: &Config, expected: &str, mode: &mut RestartMode) -> Result<()> {
    let url = format!("{}healthz", config.loopback_origin());
    let client = health_client()?;
    let deadline = Instant::now() + HEALTH_TIMEOUT;
    while Instant::now() < deadline {
        if let RestartMode::Spawned(child) = mode
            && let Some(status) = child.try_wait()?
        {
            bail!("the daemon exited during startup ({status})");
        }
        if let Ok(response) = client.get(&url).send()
            && healthy(response, expected)
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    bail!("Orqella {expected} did not become healthy at {url}")
}

pub fn status(paths: &Paths) -> Value {
    let path = paths.data_dir.join("update.json");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return json!({ "status": "idle" });
    };
    serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "status": "idle" }))
}

fn write_status(paths: &Paths, value: &Value) {
    let path = paths.data_dir.join("update.json");
    if let Ok(raw) = serde_json::to_vec_pretty(value) {
        let _ = crate::util::write_atomic(&path, &raw);
    }
}

pub fn in_progress(paths: &Paths) -> bool {
    let value = status(paths);
    if !matches!(
        value.get("status").and_then(Value::as_str),
        Some("queued" | "running")
    ) {
        return false;
    }
    let Some(updated) = value
        .get("updated_at")
        .and_then(Value::as_str)
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
    else {
        return true;
    };
    (chrono::Utc::now() - updated.with_timezone(&chrono::Utc)) < chrono::Duration::hours(1)
}

pub fn mark_failed(paths: &Paths, error: &str) {
    if status(paths)["status"] == "pending_restart" {
        return;
    }
    write_status(
        paths,
        &status_value("failed", "failed", &format!("{error}\n")),
    );
}

fn status_value(status: &str, phase: &str, log: &str) -> Value {
    json!({
        "status": status,
        "phase": phase,
        "log": log,
        "updated_at": crate::util::now_iso(),
    })
}

fn log_line(paths: &Paths, value: &Value, line: &str) -> Value {
    let mut value = value.clone();
    let old = value.get("log").and_then(Value::as_str).unwrap_or("");
    value["log"] = json!(
        format!("{old}{line}\n")
            .chars()
            .rev()
            .take(30000)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>()
    );
    write_status(paths, &value);
    value
}

fn update_lock(paths: &Paths) -> Result<std::fs::File> {
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(paths.data_dir.join("update.lock"))?;
    lock.try_lock().context("another updater is running")?;
    Ok(lock)
}

fn refresh_skill(executable: &Path, dir: &Path) -> Result<()> {
    let result = spawn_installed(
        Command::new(executable)
            .args(["skill", "--install", "--dir"])
            .arg(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null()),
    )
    .with_context(|| format!("could not launch {}", executable.display()))?
    .wait()?;
    if !result.success() {
        bail!("skill installer exited with {result}");
    }
    Ok(())
}

fn finish_update(
    paths: &Paths,
    state: &mut Value,
    executable: &Path,
    backup: &Path,
    installed_skills: &[PathBuf],
) -> Result<()> {
    record_applied(paths, state)?;
    // This process still embeds the previous skill. Only run the confirmed
    // executable, and don't invalidate a healthy update on a read-only home.
    // Don't opt users into agent integrations during a core update.
    for dir in installed_skills {
        let message = match refresh_skill(executable, dir) {
            Ok(()) => "Refreshed the Orqella agent skill.".to_owned(),
            Err(error) => format!("Could not refresh the Orqella agent skill: {error:#}"),
        };
        *state = log_line(paths, state, &message);
    }
    state["status"] = json!("succeeded");
    state["phase"] = json!("complete");
    state["updated_at"] = json!(crate::util::now_iso());
    *state = log_line(
        paths,
        state,
        &format!(
            "Updated to Orqella {}.",
            state["version"].as_str().unwrap_or_default()
        ),
    );
    if let Err(error) = std::fs::remove_file(backup) {
        *state = log_line(
            paths,
            state,
            &format!("Could not remove {}: {error}", backup.display()),
        );
    } else {
        state["previous_binary"] = Value::Null;
        write_status(paths, state);
    }
    Ok(())
}

/// `update check` and `update apply` can finish a manual restart offline.
/// Never accept an old daemon's check or delete an arbitrary path from disk.
fn confirm_pending(config: &Config, paths: &Paths) -> Result<Option<Value>> {
    if status(paths)["status"] != "pending_restart" {
        return Ok(None);
    }
    let _lock = update_lock(paths)?;
    let mut state = status(paths);
    if state["status"] != "pending_restart" {
        return Ok(None);
    }
    let expected = state["version"]
        .as_str()
        .context("missing pending version")?;
    let executable = current_exe_path()?;
    if expected != env!("CARGO_PKG_VERSION") || state["executable"] != json!(executable) {
        return Ok(Some(state));
    }
    let url = format!("{}healthz", config.loopback_origin());
    if !health_client()?
        .get(url)
        .send()
        .is_ok_and(|response| healthy(response, expected))
    {
        return Ok(Some(state));
    }
    let backup = PathBuf::from(
        state["previous_binary"]
            .as_str()
            .context("missing previous executable")?,
    );
    if backup.parent() != executable.parent()
        || !backup
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix(".orqella-previous-"))
            .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
    {
        bail!("invalid previous executable path");
    }
    finish_update(
        paths,
        &mut state,
        &executable,
        &backup,
        &crate::skill::installed_dirs(),
    )?;
    Ok(None)
}

pub fn apply(
    config: &Config,
    paths: &Paths,
    parent_pid: Option<u32>,
    review: Option<&str>,
) -> Result<()> {
    if status(paths)["status"] == "pending_restart" {
        if confirm_pending(config, paths)?.is_some() {
            eprintln!(
                "Update pending: restart the manual daemon and run `orqella update apply` again."
            );
        }
        return Ok(());
    }
    let review = review
        .filter(|id| valid_digest(id))
        .context("run `orqella update check`, then `orqella update apply --review <review-id>`")?;
    let _lock = update_lock(paths)?;
    if status(paths)["status"] == "pending_restart" {
        bail!("finish the pending daemon restart first");
    }
    let mut state = status_value("running", "checking", "");
    state["review"] = json!(review);
    write_status(paths, &state);

    let result = apply_inner(config, paths, parent_pid, review, &mut state);
    match result {
        Ok(()) => {
            if state["status"] != "running" {
                return Ok(());
            }
            state["status"] = json!("succeeded");
            state["phase"] = json!("complete");
            state["updated_at"] = json!(crate::util::now_iso());
            write_status(paths, &state);
            Ok(())
        }
        Err(error) => {
            let message = format!("{error:#}");
            state = log_line(paths, &state, &message);
            state["status"] = json!("failed");
            state["phase"] = json!("failed");
            state["error"] = json!(message);
            state["updated_at"] = json!(crate::util::now_iso());
            write_status(paths, &state);
            Err(error)
        }
    }
}

fn apply_inner(
    config: &Config,
    paths: &Paths,
    parent_pid: Option<u32>,
    review: &str,
    state: &mut Value,
) -> Result<()> {
    let repository = normalize_repository(&config.update.repository)?;
    let client = github_client()?;
    *state = log_line(paths, state, &format!("Checking {repository} releases…"));
    let release = latest_release(fetch_releases(&client, &repository)?)?;
    enforce_forward_update(paths, &release.version)?;
    let resolved = resolve_release(config, release)?;
    resolved.require_review(config, review)?;
    state["phase"] = json!("downloading");
    *state = log_line(
        paths,
        state,
        &format!("Downloading {} (signed)…", resolved.release.tag),
    );

    let updates_dir = paths.data_dir.join("updates");
    std::fs::create_dir_all(&updates_dir)
        .with_context(|| format!("could not create {}", updates_dir.display()))?;
    let staging = tempfile::Builder::new()
        .prefix("release-")
        .tempdir_in(&updates_dir)
        .context("could not create the update staging directory")?;
    let download_client = download_client()?;
    let archive_path = staging.path().join(&resolved.asset.name);
    download_asset(
        &download_client,
        &resolved.asset,
        &archive_path,
        MAX_UPDATE_ASSET_BYTES,
    )?;

    state["phase"] = json!("downloaded");
    *state = log_line(paths, state, "Verifying the release checksum…");
    let expected = &resolved.sha256;
    let actual = sha256_file(&archive_path)?;
    if &actual != expected {
        bail!(
            "checksum mismatch for {}: expected {expected}, got {actual}",
            resolved.asset.name
        );
    }
    state["version"] = json!(resolved.release.version.to_string());
    state["tag"] = json!(resolved.release.tag);
    state["asset"] = json!(resolved.asset.name);
    state["signed"] = json!(true);
    state["sha256"] = json!(expected);

    *state = log_line(paths, state, "Extracting the new binary…");
    let extracted = staging.path().join("orqella-new");
    extract_binary(&archive_path, &resolved.asset.name, &extracted)?;

    // Downloads can take minutes. Re-read machine and key policy before
    // replacing anything, including a key file rotated in place.
    let live: Config = toml::from_str(&std::fs::read_to_string(&paths.config_file)?)
        .map_err(|_| anyhow::anyhow!("cannot verify current update policy"))?;
    resolved.require_review(&live, review)?;
    if update_public_key(&live)?.1 != resolved.signer {
        bail!("update signer changed; run `orqella update check` again");
    }
    state["phase"] = json!("installing");
    *state = log_line(paths, state, "Installing the new binary…");
    let executable = current_exe_path()?;
    let backup = install_binary(&extracted, &executable)?;
    state["previous_binary"] = json!(backup);
    state["previous_version"] = json!(env!("CARGO_PKG_VERSION"));
    state["executable"] = json!(executable);

    state["phase"] = json!("installed");
    *state = log_line(paths, state, "Restarting the daemon…");
    activate_binary(
        &executable,
        &backup,
        || {
            let mut mode = restart_daemon(config, paths, &executable, parent_pid)?;
            if matches!(mode, RestartMode::Manual) {
                let message = "Update pending: restart the manual daemon, then run `orqella update apply` to confirm.";
                state["status"] = json!("pending_restart");
                state["phase"] = json!("manual_restart");
                state["updated_at"] = json!(crate::util::now_iso());
                *state = log_line(paths, state, message);
                if status(paths)["previous_binary"] != state["previous_binary"]
                    || status(paths)["status"] != "pending_restart"
                {
                    bail!("could not save the pending restart");
                }
                eprintln!("{message}\nPrevious binary: {}", backup.display());
                return Ok(());
            }
            *state = log_line(paths, state, "Waiting for the updated daemon…");
            if let Err(error) =
                wait_for_health(config, &resolved.release.version.to_string(), &mut mode)
            {
                if let RestartMode::Spawned(mut child) = mode {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                return Err(error);
            }
            Ok(())
        },
        || {
            // Never re-signal the old PID. It may already have exited.
            let mut mode = restart_daemon(config, paths, &executable, None)?;
            wait_for_health(config, env!("CARGO_PKG_VERSION"), &mut mode)
        },
    )?;
    if state["status"] == "pending_restart" {
        return Ok(());
    }
    finish_update(
        paths,
        state,
        &executable,
        &backup,
        &crate::skill::installed_dirs(),
    )
}

fn activate_binary(
    executable: &Path,
    backup: &Path,
    launch: impl FnOnce() -> Result<()>,
    recover: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if let Err(error) = launch() {
        restore_binary(executable, backup).with_context(|| {
            format!(
                "update failed ({error:#}); rollback failed; previous binary: {}",
                backup.display()
            )
        })?;
        recover().with_context(|| format!(
            "update failed ({error:#}); previous binary restored, but could not confirm its restart"
        ))?;
        bail!("update failed ({error:#}); restored the previous binary and daemon");
    }
    Ok(())
}

pub fn spawn(config: &Config, paths: &Paths, parent_pid: u32, review: &str) -> Result<()> {
    if !valid_digest(review) {
        bail!("invalid daemon update review");
    }
    if status(paths)["status"] == "pending_restart" {
        bail!("restart the manual daemon and run `orqella update apply` to confirm");
    }
    let _ = normalize_repository(&config.update.repository)?;
    let mut queued = status_value("queued", "starting", "");
    queued["review"] = json!(review);
    write_status(paths, &queued);
    let exe = std::env::current_exe().context("could not locate the orqella binary")?;
    let parent = parent_pid.to_string();
    let args = [
        "update",
        "apply",
        "--parent-pid",
        &parent,
        "--review",
        review,
    ];
    #[cfg(target_os = "linux")]
    {
        if let Some(systemd_run) = std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join("systemd-run"))
                .find(|candidate| candidate.is_file())
        }) {
            let unit = format!("orqella-update-{}", parent_pid);
            let path =
                std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into());
            let mut runner = Command::new(systemd_run);
            runner
                .args(["--user", "--collect", "--quiet", "--unit", &unit])
                .arg(format!("--setenv=PATH={path}"));
            for name in [
                "ORQELLA_HOME",
                "ORQELLA_UPDATE_PUBLIC_KEY",
                "XDG_CONFIG_HOME",
                "XDG_DATA_HOME",
            ] {
                if std::env::var_os(name).is_some() {
                    runner.arg(format!("--setenv={name}"));
                }
            }
            let status = runner
                .arg(&exe)
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            if status.is_ok_and(|status| status.success()) {
                return Ok(());
            }
        }
    }
    let mut command = Command::new(exe);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x00000008 | 0x00000200);
    }
    command.spawn().context("could not start updater")?;
    Ok(())
}

fn body_tail(value: &str) -> String {
    value
        .chars()
        .rev()
        .take(500)
        .collect::<String>()
        .chars()
        .rev()
        .collect()
}

fn truncate(value: String, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value;
    }
    let mut value: String = value.chars().take(max_chars).collect();
    value.push('…');
    value
}

#[cfg(test)]
pub(crate) fn minisign2_fixture(bytes: &[u8], comment: &str) -> (String, Vec<u8>) {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("data"), bytes).unwrap();
    for args in [
        &["-G", "-W", "-s", "key", "-p", "key.pub"][..],
        &[
            "-S",
            "-s",
            "key",
            "-m",
            "data",
            "-x",
            "proof.minisig",
            "-t",
            comment,
        ],
    ] {
        let output = std::process::Command::new("minisign")
            .args(args)
            .current_dir(root.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "minisign: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let key = publisher_key(root.path().join("key.pub").to_string_lossy().into_owned()).unwrap();
    let proof = std::fs::read(root.path().join("proof.minisig")).unwrap();
    assert!(proof.len() > 10_000, "expected an SLH-DSA signature");
    (key, proof)
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use minisign::{KeyAlgorithm, KeyPair};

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

    fn sign_manifest(manifest: &[u8], key: &KeyPair, trusted: &str) -> String {
        minisign::sign(Some(&key.pk), &key.sk, manifest, Some(trusted), None)
            .unwrap()
            .to_string()
    }

    #[test]
    fn classical_publisher_is_rejected_even_with_matching_signature() {
        let old = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519).unwrap();
        let mut config = Config::default();
        config.update.public_key = old.pk.to_base64();
        let proof = sign_manifest(b"manifest", &old, "version:1");
        assert!(Signature::decode(&proof).is_ok());
        assert!(update_public_key(&config).is_err());
    }

    fn asset(name: &str) -> GithubAsset {
        GithubAsset {
            name: name.into(),
            browser_download_url: format!(
                "https://github.com/orqella/orqella/releases/download/v1/{name}"
            ),
            size: 10,
        }
    }

    fn release(tag: &str, prerelease: bool, draft: bool) -> GithubRelease {
        GithubRelease {
            tag_name: tag.into(),
            draft,
            prerelease,
            published_at: Some("2026-01-01T00:00:00Z".into()),
            body: Some("notes".into()),
            assets: vec![
                asset("orqella-9.9.9-linux-x86_64.tar.gz"),
                asset("orqella-9.9.9-windows-x86_64.zip"),
                asset("SHA256SUMS.txt"),
            ],
        }
    }

    #[test]
    fn status_defaults_to_idle_and_tolerates_corrupt_state() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        assert_eq!(status(&paths)["status"], "idle");
        std::fs::write(paths.data_dir.join("update.json"), "{not json").unwrap();
        assert_eq!(status(&paths)["status"], "idle");
    }

    #[test]
    fn in_progress_expires_stale_queued_and_running_records() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let state_file = paths.data_dir.join("update.json");
        std::fs::write(
            &state_file,
            json!({"status": "running", "updated_at": crate::util::now_iso()}).to_string(),
        )
        .unwrap();
        assert!(in_progress(&paths));
        std::fs::write(&state_file, json!({"status": "running"}).to_string()).unwrap();
        assert!(in_progress(&paths));
        std::fs::write(
            &state_file,
            json!({"status": "running", "updated_at": "2000-01-01T00:00:00Z"}).to_string(),
        )
        .unwrap();
        assert!(!in_progress(&paths));
        std::fs::write(&state_file, json!({"status": "succeeded"}).to_string()).unwrap();
        assert!(!in_progress(&paths));
    }

    #[test]
    fn mark_failed_records_a_visible_error_and_log() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        mark_failed(&paths, "download exploded");
        let value = status(&paths);
        assert_eq!(value["status"], "failed");
        assert_eq!(value["phase"], "failed");
        assert!(value["log"].as_str().unwrap().contains("download exploded"));
        assert!(value["updated_at"].as_str().is_some());
    }

    #[test]
    fn repository_accepts_owner_repo_and_github_urls() {
        assert_eq!(
            normalize_repository("orqella/orqella").unwrap(),
            "orqella/orqella"
        );
        assert_eq!(
            normalize_repository("https://github.com/orqella/orqella.git").unwrap(),
            "orqella/orqella"
        );
        assert!(normalize_repository("not-a-repo").is_err());
        assert!(normalize_repository("owner/repo/extra").is_err());
    }

    #[test]
    fn latest_release_ignores_desktop_prerelease_and_draft_tags() {
        let releases = vec![
            release("v0.4.0", false, false),
            release("desktop-v9.9.9", false, false),
            release("v0.5.0-rc.1", false, false),
            release("v0.6.0+build", false, false),
            release("v8.0.0", true, false),
            release("v7.0.0", false, true),
            release("v0.3.1", false, false),
        ];
        let latest = latest_release(releases).unwrap();
        assert_eq!(latest.version, Version::new(0, 4, 0));
        assert_eq!(latest.tag, "v0.4.0");
    }

    #[test]
    fn stable_selection_agrees_with_installer_and_website_fixtures() {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("../tests/fixtures/stable-releases.json")).unwrap();
        for case in cases {
            let releases = serde_json::from_value(case["releases"].clone()).unwrap();
            let selected = latest_release(releases).ok().map(|r| r.tag);
            assert_eq!(
                selected.as_deref(),
                case["daemon"].as_str(),
                "{}",
                case["name"]
            );
        }
    }

    #[test]
    fn no_install_without_exact_signed_archive() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let config = Config::default();
        assert!(apply(&config, &paths, None, None).is_err());
        assert!(apply(&config, &paths, None, Some("latest")).is_err());
        assert_eq!(status(&paths)["status"], "idle");
        let release = latest_release(vec![release("v9.9.9", false, false)]).unwrap();
        assert!(resolve_release(&config, release).is_err());
    }

    #[test]
    fn review_is_bound_to_machine_source_key_and_release_bytes() {
        let mut config = Config {
            machine_id: "one".into(),
            ..Config::default()
        };
        let release = latest_release(vec![release("v9.9.9", false, false)]).unwrap();
        let resolved = ResolvedRelease {
            asset: release.assets[0].clone(),
            release,
            platform: "linux-x86_64",
            sha256: "a".repeat(64),
            manifest_sha256: "b".repeat(64),
            signer: "c".repeat(64),
        };
        let review = resolved.review(&config).unwrap();
        resolved.require_review(&config, &review).unwrap();
        for changed in [
            ResolvedRelease {
                sha256: "d".repeat(64),
                ..resolved.clone()
            },
            ResolvedRelease {
                signer: "d".repeat(64),
                ..resolved.clone()
            },
            ResolvedRelease {
                manifest_sha256: "d".repeat(64),
                ..resolved.clone()
            },
        ] {
            assert!(changed.require_review(&config, &review).is_err());
        }
        let mut changed = resolved.clone();
        changed.release.tag = "v10.0.0".into();
        assert!(changed.require_review(&config, &review).is_err());
        config.machine_id = "two".into();
        assert!(resolved.require_review(&config, &review).is_err());
        config.machine_id = "one".into();
        config.update.repository = "fork/orqella".into();
        assert!(resolved.require_review(&config, &review).is_err());
    }

    #[test]
    #[ignore = "requires pinned Minisign 2 CLI"]
    fn minisign2_update_binds_publisher_version_and_hashes() {
        let release = ReleaseCandidate {
            version: Version::new(9, 9, 9),
            tag: "v9.9.9".into(),
            notes: String::new(),
            published_at: String::new(),
            assets: vec![],
        };
        let manifest = serde_json::to_vec(&json!({
            "schema":2,"version":"9.9.9","commit":"a".repeat(40),
            "archives":[{"name":"release.zip","sha256":"b".repeat(64)}]
        }))
        .unwrap();
        let (key, proof) = minisign2_fixture(&manifest, "version:9.9.9");
        let mut cfg = Config::default();
        cfg.update.public_key = key;
        let verify = |data: &[u8], sig: &[u8]| verify_release_manifest(&cfg, &release, data, sig);
        assert_eq!(
            verify(&manifest, &proof)
                .unwrap()
                .0
                .archive_hash("release.zip")
                .unwrap(),
            "b".repeat(64)
        );
        let changed = String::from_utf8(manifest.clone())
            .unwrap()
            .replace(&"b".repeat(64), &"a".repeat(64));
        assert!(verify(changed.as_bytes(), &proof).is_err());
        assert!(verify(&manifest, &proof[..100]).is_err());
        let old = sign_manifest(
            &manifest,
            &KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519).unwrap(),
            "version:9.9.9",
        );
        assert!(verify(&manifest, old.as_bytes()).is_err());
        let (key, wrong) = minisign2_fixture(&manifest, "version:9.9.9 version:9.9.8");
        cfg.update.public_key = key;
        assert!(verify_release_manifest(&cfg, &release, &manifest, &wrong).is_err());
    }

    #[test]
    fn signed_manifest_must_match_the_release_version() {
        let key = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::SlhDsa).unwrap();
        let release = ReleaseCandidate {
            version: Version::new(9, 9, 9),
            tag: "v9.9.9".into(),
            published_at: String::new(),
            notes: String::new(),
            assets: Vec::new(),
        };
        let manifest = serde_json::to_vec_pretty(&json!({
            "schema": 2,
            "version": "9.9.9",
            "commit": "a".repeat(40),
            "archives":[{"name":"release.zip","sha256":"b".repeat(64)}],
        }))
        .unwrap();
        let signature = sign_manifest(&manifest, &key, "version:9.9.9");
        let mut config = Config::default();
        config.update.public_key = key.pk.to_base64();
        let (mut proof, _) =
            verify_release_manifest(&config, &release, &manifest, signature.as_bytes()).unwrap();
        assert_eq!(proof.archive_hash("release.zip").unwrap(), "b".repeat(64));
        assert!(proof.archive_hash("other.zip").is_err());
        proof.archives.push(proof.archives[0].clone());
        assert!(proof.archive_hash("release.zip").is_err());
        let bad = String::from_utf8(manifest.clone())
            .unwrap()
            .replace(&"b".repeat(64), &"d".repeat(64));
        assert!(
            verify_release_manifest(&config, &release, bad.as_bytes(), signature.as_bytes())
                .is_err()
        );
        let old = br#"{"schema":1,"version":"9.9.9"}"#;
        let old_sig = sign_manifest(old, &key, "version:9.9.9");
        assert!(verify_release_manifest(&config, &release, old, old_sig.as_bytes()).is_err());

        let mut wrong = release.clone();
        wrong.version = Version::new(9, 9, 10);
        assert!(verify_release_manifest(&config, &wrong, &manifest, signature.as_bytes()).is_err());
    }

    #[test]
    fn rollback_protection_uses_the_high_water_mark() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        std::fs::write(
            paths.data_dir.join(UPDATE_STATE_FILE),
            json!({"version": "9.9.9", "tag": "v9.9.9", "asset": "x"}).to_string(),
        )
        .unwrap();
        assert!(enforce_forward_update(&paths, &Version::new(9, 9, 8)).is_err());
        assert!(enforce_forward_update(&paths, &Version::new(9, 9, 10)).is_ok());
    }

    #[test]
    fn tar_archive_extracts_the_orqella_binary() {
        use flate2::Compression;
        use flate2::write::GzEncoder;

        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("release.tar.gz");
        let file = std::fs::File::create(&archive).unwrap();
        let encoder = GzEncoder::new(file, Compression::default());
        let mut builder = tar::Builder::new(encoder);
        let contents = b"new binary";
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder
            .append_data(
                &mut header,
                "orqella-9.9.9-linux-x86_64/orqella",
                &contents[..],
            )
            .unwrap();
        builder.into_inner().unwrap().finish().unwrap();

        let output = root.path().join("orqella-new");
        extract_binary(&archive, "release.tar.gz", &output).unwrap();
        assert_eq!(std::fs::read(output).unwrap(), contents);
    }

    #[test]
    fn zip_archive_extracts_the_orqella_binary() {
        use zip::write::SimpleFileOptions;

        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("release.zip");
        let file = std::fs::File::create(&archive).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = SimpleFileOptions::default();
        zip.start_file("orqella-9.9.9-windows-x86_64/orqella.exe", options)
            .unwrap();
        std::io::Write::write_all(&mut zip, b"new binary").unwrap();
        zip.finish().unwrap();

        let output = root.path().join("orqella-new.exe");
        extract_binary(&archive, "release.zip", &output).unwrap();
        assert_eq!(std::fs::read(output).unwrap(), b"new binary");
    }

    #[cfg(unix)]
    #[test]
    fn tar_extraction_skips_a_directory_named_like_the_binary() {
        let root = tempfile::tempdir().unwrap();
        let skills = root.path().join("dist/skills/orqella");
        std::fs::create_dir_all(&skills).unwrap();
        std::fs::write(skills.join("SKILL.md"), b"skill").unwrap();
        let binary = root.path().join("dist/orqella");
        std::fs::write(&binary, b"real binary").unwrap();

        let archive_path = root.path().join("update.tar.gz");
        let archive = std::fs::File::create(&archive_path).unwrap();
        let encoder = flate2::write::GzEncoder::new(archive, flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        builder
            .append_dir_all("skills", root.path().join("dist/skills"))
            .unwrap();
        builder.append_path_with_name(&binary, "orqella").unwrap();
        builder.into_inner().unwrap().finish().unwrap();

        let destination = root.path().join("orqella-new");
        extract_tar_binary(&archive_path, &destination).unwrap();
        assert_eq!(std::fs::read(&destination).unwrap(), b"real binary");
    }

    #[test]
    fn zip_extraction_skips_a_directory_named_like_the_binary() {
        let root = tempfile::tempdir().unwrap();
        let archive_path = root.path().join("update.zip");
        let archive = std::fs::File::create(&archive_path).unwrap();
        let mut writer = zip::ZipWriter::new(archive);
        let options = zip::write::SimpleFileOptions::default();
        writer.add_directory("skills/orqella/", options).unwrap();
        writer.start_file("orqella.exe", options).unwrap();
        std::io::Write::write_all(&mut writer, b"real binary").unwrap();
        writer.finish().unwrap();

        let destination = root.path().join("orqella-new");
        extract_zip_binary(&archive_path, &destination).unwrap();
        assert_eq!(std::fs::read(&destination).unwrap(), b"real binary");
    }

    #[test]
    fn install_binary_replaces_the_target() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("orqella");
        std::fs::write(&target, b"old binary").unwrap();
        let new_binary = root.path().join("new");
        std::fs::write(&new_binary, b"new binary").unwrap();
        let backup = install_binary(&new_binary, &target).unwrap();
        assert_eq!(std::fs::read(backup).unwrap(), b"old binary");
        assert_eq!(std::fs::read(target).unwrap(), b"new binary");
    }

    #[test]
    fn health_requires_identity_boolean_success_and_exact_version() {
        for body in [
            "OK",
            "{}",
            r#"[true,"Orqella","1.2.3"]"#,
            r#"{"name":"Orqella","ok":true}"#,
            r#"{"name":"Orqella","ok":false,"version":"1.2.3"}"#,
            r#"{"name":"Orqella","ok":"true","version":"1.2.3"}"#,
            r#"{"name":"Orqella","ok":true,"version":"1.2.2"}"#,
            r#"{"name":"Other","ok":true,"version":"1.2.3"}"#,
            r#"{"ok":true,"version":"1.2.3"}"#,
        ] {
            assert!(!matches_health(body.as_bytes(), "1.2.3"), "{body}");
        }
        assert!(matches_health(
            &br#"{"name":"Orqella","ok":true,"version":"1.2.3","dashboard":false}"#[..],
            "1.2.3"
        ));
    }

    #[test]
    fn failed_launch_and_failed_health_restore_binary_before_restarting() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("orqella");
        let new_binary = root.path().join("new");
        std::fs::write(&target, "old").unwrap();
        std::fs::write(&new_binary, "invalid binary").unwrap();
        for failed_launch in [true, false] {
            let backup = install_binary(&new_binary, &target).unwrap();
            let result = activate_binary(
                &target,
                &backup,
                || {
                    if failed_launch {
                        Command::new(&target).status().context("launch failed")?;
                    }
                    bail!("wrong version")
                },
                || {
                    assert_eq!(std::fs::read(&target)?, b"old");
                    Ok(())
                },
            );
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("restored the previous")
            );
            assert!(!backup.exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn confirmation_runs_new_skill_and_only_then_releases_backup() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let target = root.path().join("orqella");
        let new_binary = root.path().join("new");
        std::fs::write(&target, "old").unwrap();
        std::fs::write(
            &new_binary,
            "#!/bin/sh\n[ \"$*\" = 'skill --install --dir existing' ] || exit 1\necho new-skill > \"$0.skill\"\n",
        )
        .unwrap();
        let backup = install_binary(&new_binary, &target).unwrap();
        let mut state = json!({"status":"pending_restart", "version":"9.8.7", "tag":"v9.8.7", "asset":"test", "previous_binary":backup});
        write_status(&paths, &state);
        apply(&Config::default(), &paths, None, None).unwrap();
        assert_eq!(status(&paths)["status"], "pending_restart");
        assert!(applied_update(&paths).is_none());
        assert!(backup.exists());
        // Reproduce the inherited writable descriptor from a parallel fork.
        #[cfg(target_os = "linux")]
        let writer = {
            let handle = std::fs::OpenOptions::new()
                .write(true)
                .open(&target)
                .unwrap();
            assert_eq!(
                Command::new(&target).spawn().unwrap_err().kind(),
                std::io::ErrorKind::ExecutableFileBusy
            );
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                drop(handle);
            })
        };
        finish_update(
            &paths,
            &mut state,
            &target,
            &backup,
            &[PathBuf::from("existing")],
        )
        .unwrap();
        #[cfg(target_os = "linux")]
        writer.join().unwrap();
        assert_eq!(
            std::fs::read_to_string(target.with_extension("skill"))
                .unwrap_or_else(|error| panic!("{error}; update log: {}", state["log"])),
            "new-skill\n"
        );
        assert!(!backup.exists());
        assert_eq!(applied_update(&paths).unwrap().version, "9.8.7");
    }

    #[test]
    fn log_lines_are_capped_to_the_most_recent_characters() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let value = status_value("running", "test", "");
        log_line(&paths, &value, &"x".repeat(40_000));
        let stored = status(&paths);
        assert_eq!(stored["log"].as_str().unwrap().chars().count(), 30_000);
        assert!(stored["log"].as_str().unwrap().ends_with('\n'));
    }
}

//! Dashboard shell bundles.
//!
//! The shell is compiled into the daemon as a pinned fallback. A machine may
//! additionally install a signed, versioned shell bundle under
//! `<data>/shell/bundles/<version>/`, or point at a development directory with
//! `ORQELLA_WEB_DIR` / `[server] web_dir`. The daemon always serves the shell
//! from its own origin; this module only chooses which bytes back the routes.
//!
//! See `docs/SHELL.md` for the bundle contract.

use crate::config::{Config, Paths};
use crate::modules::signing;
use anyhow::{Context, Result, bail};
use axum::http::header;
use minisign_verify::{PublicKey, Signature};
use rust_embed::RustEmbed;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// The daemon's HTTP API major. A shell bundle declares the range it supports.
pub const API_VERSION: &str = "1";
/// Oldest API major a shell bundle may target.
pub const API_MIN: &str = "1";
/// Oldest API major this daemon still serves.
pub const API_FLOOR: &str = "1";
/// Module frame postMessage protocol major.
pub const SDK_PROTOCOL: u32 = 1;
/// Isolated module-origin broker protocol major.
pub const BROKER_PROTOCOL: u32 = 1;
/// Dashboard document schema major (`SharedDashboard`/layouts).
pub const DASHBOARD_DOCUMENT_VERSION: u32 = 3;
/// Shell bundle manifest schema.
pub const BUNDLE_SCHEMA: u32 = 1;

pub const ENV_WEB_DIR: &str = "ORQELLA_WEB_DIR";

/// Embedded shell assets, pinned at build time from the `web/` submodule.
/// Test files are never served; they are filtered out in `read_asset`.
#[derive(RustEmbed)]
#[folder = "web"]
#[exclude = "tests/*"]
#[exclude = ".github/*"]
#[exclude = "package.json"]
#[exclude = "README.md"]
#[exclude = "AGENTS.md"]
#[exclude = "LICENSE"]
#[exclude = ".gitignore"]
struct WebAssets;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShellManifest {
    pub schema: u32,
    pub version: String,
    #[serde(default = "default_api_min")]
    pub api_min: String,
    #[serde(default = "default_api_max")]
    pub api_max: String,
    #[serde(default)]
    pub built_at: String,
    #[serde(default)]
    pub tree_sha256: String,
}

fn default_api_min() -> String {
    API_MIN.into()
}

fn default_api_max() -> String {
    API_VERSION.into()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ShellSource {
    Embedded,
    Directory,
    Bundle,
}

#[derive(Debug, Clone)]
pub struct ShellStatus {
    pub version: String,
    pub source: ShellSource,
    pub api_min: String,
    pub api_max: String,
    pub tree_sha256: Option<String>,
    pub bundled_version: String,
    pub compatible: bool,
    pub path: Option<PathBuf>,
    /// Filesystem root of the active shell (`web/` directory), when external.
    pub root: Option<PathBuf>,
}

impl ShellStatus {
    pub fn to_json(&self) -> Value {
        json!({
            "version": self.version,
            "source": self.source,
            "api_min": self.api_min,
            "api_max": self.api_max,
            "tree_sha256": self.tree_sha256,
            "bundled_version": self.bundled_version,
            "compatible": self.compatible,
            "path": self.path.as_ref().map(|path| path.display().to_string()),
        })
    }
}

/// The shell's own version, pinned from `orqella-shell`'s `package.json` at
/// build time. This is independent of the daemon version.
pub fn embedded_version() -> &'static str {
    option_env!("ORQELLA_SHELL_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// The daemon binary version, reported separately from the shell version.
pub fn daemon_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn embedded_status() -> ShellStatus {
    ShellStatus {
        version: embedded_version().to_string(),
        source: ShellSource::Embedded,
        api_min: API_MIN.into(),
        api_max: API_VERSION.into(),
        tree_sha256: None,
        bundled_version: embedded_version().to_string(),
        compatible: true,
        path: None,
        root: None,
    }
}

fn padded(spec: &str) -> Version {
    let mut parts = spec.trim().split('.');
    let major = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    Version::new(major, minor, patch)
}

/// Whether a bundle declaring `[api_min, api_max]` can talk to this daemon.
pub fn api_compatible(api_min: &str, api_max: &str) -> bool {
    let current = padded(API_VERSION);
    let min = padded(api_min);
    let max = padded(api_max);
    min <= current && current <= max
}

pub fn parse_version(value: &str) -> Option<Version> {
    Version::parse(value.trim().trim_start_matches('v')).ok()
}

/// Resolve the shell that should back the HTTP routes right now.
///
/// This is intentionally cheap enough to call per request: it reads a small
/// pointer file and a manifest so a CLI-installed bundle is picked up without a
/// daemon restart.
pub fn resolve(paths: &Paths, config: &Config) -> ShellStatus {
    let embedded = embedded_status();
    if let Some(status) = dev_status(paths, config) {
        return status;
    }
    if let Some(status) = bundle_status(paths, &embedded) {
        return status;
    }
    embedded
}

fn dev_dir(paths: &Paths, config: &Config) -> Option<PathBuf> {
    let configured = std::env::var_os(ENV_WEB_DIR)
        .map(PathBuf::from)
        .or_else(|| config.server.web_dir.as_ref().map(PathBuf::from))?;
    let dir = if configured.is_absolute() {
        configured
    } else {
        paths.config_dir.join(configured)
    };
    let dir = dir.canonicalize().ok()?;
    dir.join("index.html").is_file().then_some(dir)
}

fn dev_status(paths: &Paths, config: &Config) -> Option<ShellStatus> {
    let dir = dev_dir(paths, config)?;
    let manifest = read_manifest(&dir).ok();
    let (version, api_min, api_max, tree) = match manifest {
        Some(manifest) => (
            manifest.version,
            manifest.api_min,
            manifest.api_max,
            Some(manifest.tree_sha256).filter(|value| !value.is_empty()),
        ),
        None => ("dev".to_string(), API_MIN.into(), API_VERSION.into(), None),
    };
    Some(ShellStatus {
        compatible: api_compatible(&api_min, &api_max),
        version,
        source: ShellSource::Directory,
        api_min,
        api_max,
        tree_sha256: tree,
        bundled_version: embedded_version().to_string(),
        path: Some(dir.clone()),
        root: Some(dir),
    })
}

fn bundle_status(paths: &Paths, embedded: &ShellStatus) -> Option<ShellStatus> {
    let version = current_bundle_version(paths)?;
    let root = paths.shell_dir().join("bundles").join(&version);
    let manifest = read_manifest(&root).ok()?;
    if manifest.version != version {
        tracing::warn!(
            expected = %version,
            actual = %manifest.version,
            "shell bundle pointer does not match its manifest"
        );
        return None;
    }
    if !root.join("web").join("index.html").is_file() {
        tracing::warn!(%version, "shell bundle is missing web/index.html");
        return None;
    }
    if !api_compatible(&manifest.api_min, &manifest.api_max) {
        tracing::warn!(
            %version,
            api_min = %manifest.api_min,
            api_max = %manifest.api_max,
            daemon_api = API_VERSION,
            "shell bundle does not support this daemon's API; using the embedded shell"
        );
        return None;
    }
    Some(ShellStatus {
        compatible: true,
        version: manifest.version,
        source: ShellSource::Bundle,
        api_min: manifest.api_min,
        api_max: manifest.api_max,
        tree_sha256: Some(manifest.tree_sha256).filter(|value| !value.is_empty()),
        bundled_version: embedded.bundled_version.clone(),
        path: Some(root.clone()),
        root: Some(root.join("web")),
    })
}

fn read_manifest(root: &Path) -> Result<ShellManifest> {
    let raw = std::fs::read_to_string(root.join("manifest.json"))
        .with_context(|| format!("could not read {}/manifest.json", root.display()))?;
    let manifest: ShellManifest =
        serde_json::from_str(&raw).context("shell manifest is not valid JSON")?;
    if manifest.schema != BUNDLE_SCHEMA {
        bail!(
            "unsupported shell manifest schema {}; expected {BUNDLE_SCHEMA}",
            manifest.schema
        );
    }
    if parse_version(&manifest.version).is_none() {
        bail!(
            "shell manifest version {:?} is not semver",
            manifest.version
        );
    }
    Ok(manifest)
}

#[derive(Debug, Deserialize, Serialize)]
struct CurrentPointer {
    version: String,
}

pub fn current_bundle_version(paths: &Paths) -> Option<String> {
    let raw = std::fs::read_to_string(paths.shell_dir().join("current.json")).ok()?;
    let pointer: CurrentPointer = serde_json::from_str(&raw).ok()?;
    (!pointer.version.trim().is_empty()).then_some(pointer.version)
}

fn safe_asset_path(path: &str) -> bool {
    if path.is_empty() || path.ends_with('/') {
        return false;
    }
    let mut components = 0;
    for component in Path::new(path).components() {
        match component {
            Component::Normal(part) => {
                let part = part.to_string_lossy();
                if part.eq_ignore_ascii_case("tests") || part == "manifest.json" || part == "sdk.js"
                {
                    return false;
                }
                components += 1;
            }
            Component::CurDir => {}
            _ => return false,
        }
    }
    components > 0
}

/// Read a shell asset. External bundles win when present and safe; otherwise
/// the pinned embedded copy is used.
pub fn read_asset(paths: &Paths, config: &Config, path: &str) -> Option<Vec<u8>> {
    if !safe_asset_path(path) {
        return None;
    }
    let status = resolve(paths, config);
    if let Some(root) = status.root.as_ref()
        && let Some(joined) = crate::util::safe_join(root, path)
        && let Ok(bytes) = std::fs::read(&joined)
    {
        return Some(bytes);
    }
    WebAssets::get(path).map(|asset| asset.data.into_owned())
}

pub fn read_index(paths: &Paths, config: &Config) -> Option<String> {
    let bytes = read_asset(paths, config, "index.html")?;
    Some(String::from_utf8_lossy(&bytes).to_string())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShellUpdateStatus {
    #[serde(default)]
    pub checked_at: Option<String>,
    #[serde(default)]
    pub latest: Option<String>,
    #[serde(default)]
    pub update_available: bool,
    #[serde(default)]
    pub error: Option<String>,
}

pub fn read_update_status(paths: &Paths) -> ShellUpdateStatus {
    std::fs::read_to_string(paths.shell_dir().join("update-status.json"))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn write_update_status(paths: &Paths, status: &ShellUpdateStatus) -> Result<()> {
    std::fs::create_dir_all(paths.shell_dir())?;
    let path = paths.shell_dir().join("update-status.json");
    write_atomic(&path, serde_json::to_vec_pretty(status)?.as_slice())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("path has no parent")?;
    std::fs::create_dir_all(parent)?;
    let temp = parent.join(format!(
        ".{}.tmp-{}",
        path.file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "write".into()),
        std::process::id()
    ));
    {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&temp, path)?;
    Ok(())
}

/// Install a bundle from a `.tar.gz` produced by `orqella-shell`'s release
/// script. The archive expands to `manifest.json` and `web/`.
pub fn install_archive_bytes(paths: &Paths, bytes: &[u8]) -> Result<ShellManifest> {
    if bytes.len() > 64 * 1024 * 1024 {
        bail!("shell archive is too large");
    }
    let extracted =
        crate::modules::index::extract_tar_gz(bytes).context("could not extract shell archive")?;
    let root = find_bundle_root(extracted.path())?;
    install_bundle_dir(paths, &root)
}

/// Install a bundle directory laid out as `manifest.json` + `web/`.
pub fn install_bundle_dir(paths: &Paths, source: &Path) -> Result<ShellManifest> {
    let source = find_bundle_root(source)?;
    let manifest = read_manifest(&source)?;
    let web = source.join("web");
    if !web.join("index.html").is_file() {
        bail!("shell bundle is missing web/index.html");
    }
    if !api_compatible(&manifest.api_min, &manifest.api_max) {
        bail!(
            "shell {} targets API {}..{}, but this daemon serves {}",
            manifest.version,
            manifest.api_min,
            manifest.api_max,
            API_VERSION
        );
    }
    let actual = signing::digest_tree(&web)?;
    if manifest.tree_sha256.is_empty() {
        bail!("shell manifest is missing tree_sha256");
    }
    if !actual.eq_ignore_ascii_case(manifest.tree_sha256.trim()) {
        bail!("shell contents do not match the signed tree digest");
    }

    std::fs::create_dir_all(paths.shell_dir().join("bundles"))?;
    let target = paths.shell_dir().join("bundles").join(&manifest.version);
    let staging = paths.shell_dir().join("bundles").join(format!(
        ".staging-{}-{}",
        manifest.version,
        std::process::id()
    ));
    if staging.exists() {
        std::fs::remove_dir_all(&staging)?;
    }
    std::fs::create_dir_all(&staging)?;
    copy_tree(&web, &staging.join("web"))?;
    std::fs::write(
        staging.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    if target.exists() {
        std::fs::remove_dir_all(&target)?;
    }
    std::fs::rename(&staging, &target)?;
    write_atomic(
        &paths.shell_dir().join("current.json"),
        serde_json::to_vec(&CurrentPointer {
            version: manifest.version.clone(),
        })?
        .as_slice(),
    )?;
    prune_bundles(paths, &manifest.version);
    Ok(manifest)
}

fn find_bundle_root(root: &Path) -> Result<PathBuf> {
    if root.join("manifest.json").is_file() {
        return Ok(root.to_path_buf());
    }
    let mut children = std::fs::read_dir(root)?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false));
    if let Some(entry) = children.next()
        && entry.path().join("manifest.json").is_file()
        && children.next().is_none()
    {
        return Ok(entry.path());
    }
    bail!("shell bundle has no manifest.json")
}

fn copy_tree(source: &Path, destination: &Path) -> Result<()> {
    std::fs::create_dir_all(destination)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == ".git" || name == "tests" {
            continue;
        }
        let from = entry.path();
        let to = destination.join(&name);
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&from, &to)?;
        } else if kind.is_file() {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

fn prune_bundles(paths: &Paths, keep: &str) {
    let Ok(entries) = std::fs::read_dir(paths.shell_dir().join("bundles")) else {
        return;
    };
    let mut versions: Vec<Version> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().to_str().and_then(parse_version))
        .collect();
    versions.sort();
    versions.reverse();
    let keep = parse_version(keep);
    for version in versions.into_iter().skip(3) {
        if Some(&version) == keep.as_ref() {
            continue;
        }
        let _ =
            std::fs::remove_dir_all(paths.shell_dir().join("bundles").join(version.to_string()));
    }
}

// ---------------------------------------------------------------------------
// Remote distribution
// ---------------------------------------------------------------------------

const UPDATE_MANIFEST: &str = "ORQELLA_SHELL_UPDATE.json";
const UPDATE_SIGNATURE: &str = "ORQELLA_SHELL_UPDATE.json.minisig";
const MAX_METADATA_BYTES: usize = 256 * 1024;
const MAX_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;
const USER_AGENT: &str = "orqella-shell-updater";

#[derive(Clone, Debug)]
struct RemoteRelease {
    version: Version,
    tag: String,
    assets: HashMap<String, String>,
}

#[derive(Debug)]
struct Candidate {
    release: RemoteRelease,
    manifest: ShellManifest,
}

/// Resolve the minisign key that verifies shell bundles.
///
/// Explicit configuration wins, then the environment, then a key compiled
/// into the binary. The build script embeds the committed official release
/// key, so an untouched install or source build can verify official bundles
/// without the user configuring anything. A fork overrides it with
/// `[shell] public_key` or `[update] public_key`.
fn shell_public_key(config: &Config) -> String {
    let configured = config.shell.public_key.trim();
    if !configured.is_empty() {
        return configured.to_string();
    }
    let update = config.update.public_key.trim();
    if !update.is_empty() {
        return update.to_string();
    }
    if let Ok(value) = std::env::var("ORQELLA_SHELL_PUBLIC_KEY")
        && !value.trim().is_empty()
    {
        return value.trim().to_string();
    }
    if let Ok(value) = std::env::var("ORQELLA_UPDATE_PUBLIC_KEY")
        && !value.trim().is_empty()
    {
        return value.trim().to_string();
    }
    option_env!("ORQELLA_SHELL_PUBLIC_KEY")
        .or(option_env!("ORQELLA_UPDATE_PUBLIC_KEY"))
        .or(option_env!("ORQELLA_BUILTIN_UPDATE_PUBLIC_KEY"))
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// Whether this daemon has any usable shell signing key, including the
/// official key compiled into the binary.
pub(crate) fn shell_key_configured(config: &Config) -> bool {
    !shell_public_key(config).is_empty()
}

fn decode_public_key(value: &str) -> Result<PublicKey> {
    if value.starts_with("untrusted comment:") {
        return PublicKey::decode(value).context("invalid shell signing public key");
    }
    let path = Path::new(value);
    if value.contains(std::path::MAIN_SEPARATOR) && path.is_file() {
        return PublicKey::from_file(path).context("invalid shell signing public key");
    }
    PublicKey::from_base64(value.trim()).context("invalid shell signing public key")
}

async fn fetch_releases(client: &reqwest::Client, config: &Config) -> Result<Vec<RemoteRelease>> {
    let repository = config.shell.repository.trim();
    if repository.is_empty() {
        bail!("no shell repository is configured");
    }
    let url = format!("https://api.github.com/repos/{repository}/releases?per_page=30");
    let response = client
        .get(url)
        .header(header::USER_AGENT, USER_AGENT)
        .header(header::ACCEPT, "application/vnd.github+json")
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .context("could not reach the shell release index")?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        bail!("shell release index returned {status}: {body}");
    }
    let value: Value = response
        .json()
        .await
        .context("invalid shell release index")?;
    let mut releases = Vec::new();
    for release in value.as_array().cloned().unwrap_or_default() {
        if release
            .get("draft")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || release
                .get("prerelease")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        {
            continue;
        }
        let Some(tag) = release.get("tag_name").and_then(Value::as_str) else {
            continue;
        };
        let Some(version) = tag.strip_prefix("shell-v").and_then(parse_version) else {
            continue;
        };
        let mut assets = HashMap::new();
        for asset in release
            .get("assets")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            if let (Some(name), Some(url)) = (
                asset.get("name").and_then(Value::as_str),
                asset.get("browser_download_url").and_then(Value::as_str),
            ) {
                assets.insert(name.to_string(), url.to_string());
            }
        }
        releases.push(RemoteRelease {
            version,
            tag: tag.to_string(),
            assets,
        });
    }
    releases.sort_by(|a, b| b.version.cmp(&a.version));
    Ok(releases)
}

fn active_version(status: &ShellStatus) -> Option<Version> {
    parse_version(&status.version)
}

pub async fn check_remote(
    client: &reqwest::Client,
    config: &Config,
    paths: &Paths,
) -> Result<ShellUpdateStatus> {
    let mut update = ShellUpdateStatus {
        checked_at: Some(chrono::Utc::now().to_rfc3339()),
        ..Default::default()
    };
    match fetch_releases(client, config).await {
        Ok(releases) => {
            // Check and apply use the same policy. A signed bundle that apply
            // would refuse must never be advertised as an available update.
            match newest_compatible(client, config, &releases).await {
                Ok(Some(candidate)) => {
                    let active = resolve(paths, config);
                    // Compare against an installed bundle, never the daemon
                    // version. The embedded fallback is a build pin, not a
                    // release train.
                    let current = match active.source {
                        ShellSource::Bundle | ShellSource::Directory => active_version(&active),
                        ShellSource::Embedded => None,
                    };
                    update.latest = Some(candidate.manifest.version.clone());
                    update.update_available = current
                        .map(|current| candidate.release.version > current)
                        .unwrap_or(true);
                }
                Ok(None) => update.latest = None,
                Err(error) => update.error = Some(format!("{error:#}")),
            }
        }
        Err(error) => update.error = Some(format!("{error:#}")),
    }
    write_update_status(paths, &update)?;
    Ok(update)
}

fn asset_url<'a>(release: &'a RemoteRelease, name: &str) -> Result<&'a str> {
    release
        .assets
        .get(name)
        .map(String::as_str)
        .with_context(|| format!("release {} has no {name}", release.tag))
}

fn checksum_name(version: &Version) -> String {
    format!("orqella-shell-{version}.tar.gz.sha256")
}

fn archive_name(version: &Version) -> String {
    format!("orqella-shell-{version}.tar.gz")
}

async fn download(client: &reqwest::Client, url: &str, cap: usize) -> Result<Vec<u8>> {
    let response = client
        .get(url)
        .header(header::USER_AGENT, USER_AGENT)
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .with_context(|| format!("could not download {url}"))?;
    let status = response.status();
    if !status.is_success() {
        bail!("download of {url} returned {status}");
    }
    if let Some(length) = response.content_length()
        && length as usize > cap
    {
        bail!("download of {url} is larger than the {cap}-byte limit");
    }
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    use futures_util::StreamExt as _;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("shell download failed")?;
        if bytes.len() + chunk.len() > cap {
            bail!("download of {url} exceeded the {cap}-byte limit");
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn parse_manifest(manifest_bytes: &[u8], expected: &Version) -> Result<ShellManifest> {
    let manifest: ShellManifest =
        serde_json::from_slice(manifest_bytes).context("shell manifest is not valid JSON")?;
    if manifest.schema != BUNDLE_SCHEMA {
        bail!("unsupported shell manifest schema {}", manifest.schema);
    }
    if parse_version(&manifest.version).as_ref() != Some(expected) {
        bail!(
            "shell manifest version {} does not match release {expected}",
            manifest.version
        );
    }
    Ok(manifest)
}

/// Find the newest release whose manifest supports this daemon's API.
///
/// A release without a manifest is not a shell release and is skipped. A
/// bundle must be signed: a missing or invalid signature aborts the search
/// rather than silently downgrading to an older or unsigned bundle.
async fn newest_compatible(
    client: &reqwest::Client,
    config: &Config,
    releases: &[RemoteRelease],
) -> Result<Option<Candidate>> {
    for release in releases {
        if !release.assets.contains_key(UPDATE_MANIFEST) {
            continue;
        }
        let manifest_bytes = download(
            client,
            asset_url(release, UPDATE_MANIFEST)?,
            MAX_METADATA_BYTES,
        )
        .await?;
        let signature_bytes = download(
            client,
            asset_url(release, UPDATE_SIGNATURE)?,
            MAX_METADATA_BYTES,
        )
        .await?;
        let manifest =
            verify_manifest(config, &manifest_bytes, &signature_bytes, &release.version)?;
        if api_compatible(&manifest.api_min, &manifest.api_max) {
            return Ok(Some(Candidate {
                release: release.clone(),
                manifest,
            }));
        }
    }
    Ok(None)
}

fn verify_manifest(
    config: &Config,
    manifest_bytes: &[u8],
    signature_bytes: &[u8],
    expected: &Version,
) -> Result<ShellManifest> {
    let key = shell_public_key(config);
    if key.is_empty() {
        bail!(
            "no shell signing key is configured; set [shell] public_key (or [update] public_key)"
        );
    }
    let signature_text =
        std::str::from_utf8(signature_bytes).context("shell signature is not UTF-8")?;
    let signature =
        Signature::decode(signature_text).context("shell manifest signature is malformed")?;
    if !signature
        .trusted_comment()
        .contains(&format!("version:{expected}"))
    {
        bail!("shell manifest signature does not cover its version");
    }
    decode_public_key(&key)?
        .verify(manifest_bytes, &signature, false)
        .context("shell manifest signature did not verify")?;
    parse_manifest(manifest_bytes, expected)
}

pub async fn apply_remote(
    client: &reqwest::Client,
    config: &Config,
    paths: &Paths,
) -> Result<ShellManifest> {
    let releases = fetch_releases(client, config).await?;
    let Candidate { release, .. } = newest_compatible(client, config, &releases)
        .await?
        .context("the shell release index has no compatible signed shell-v* release")?;

    let checksum_text = download(
        client,
        asset_url(&release, &checksum_name(&release.version))?,
        MAX_METADATA_BYTES,
    )
    .await?;
    let checksum_text = String::from_utf8_lossy(&checksum_text);
    let expected = checksum_text
        .split_whitespace()
        .next()
        .context("shell checksum file is empty")?
        .to_ascii_lowercase();
    let archive = download(
        client,
        asset_url(&release, &archive_name(&release.version))?,
        MAX_ARCHIVE_BYTES,
    )
    .await?;
    let actual = hex::encode(Sha256::digest(&archive));
    if actual != expected {
        bail!("shell archive checksum did not match the release");
    }

    let manifest = install_archive_bytes(paths, &archive)?;
    let update = ShellUpdateStatus {
        checked_at: Some(chrono::Utc::now().to_rfc3339()),
        latest: Some(manifest.version.clone()),
        update_available: false,
        error: None,
    };
    write_update_status(paths, &update)?;
    Ok(manifest)
}

/// Background check for new shell bundles. Applies only when `auto_apply` is on.
pub fn spawn_auto_check(state: Arc<crate::state::AppState>) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(45)).await;
        loop {
            let config = state.config();
            if !config.shell.auto_check || config.shell.repository.trim().is_empty() {
                break;
            }
            let check = check_remote(&state.index_client, &config, &state.paths).await;
            if config.shell.auto_apply
                && check
                    .as_ref()
                    .map(|value| value.update_available)
                    .unwrap_or(false)
            {
                match apply_remote(&state.index_client, &config, &state.paths).await {
                    Ok(manifest) => tracing::info!(
                        version = %manifest.version,
                        "installed shell bundle from the automatic update check"
                    ),
                    Err(error) => tracing::warn!(%error, "automatic shell update failed"),
                }
            }
            tokio::time::sleep(Duration::from_secs(6 * 60 * 60)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use blake2::{Blake2b512, Digest};
    use ed25519_dalek::{Signer, SigningKey};

    const TEST_KEY_ID: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];

    fn sign_manifest(manifest: &[u8], key: &SigningKey, trusted: &str) -> String {
        let digest = Blake2b512::digest(manifest);
        let signature = key.sign(&digest);
        let mut signature_bin = vec![b'E', b'D'];
        signature_bin.extend_from_slice(&TEST_KEY_ID);
        signature_bin.extend_from_slice(&signature.to_bytes());
        let mut global_input = signature.to_bytes().to_vec();
        global_input.extend_from_slice(trusted.as_bytes());
        let global = key.sign(&global_input);
        let encoder = base64::engine::general_purpose::STANDARD;
        format!(
            "untrusted comment: test\n{}\ntrusted comment: {trusted}\n{}",
            encoder.encode(signature_bin),
            encoder.encode(global.to_bytes())
        )
    }

    fn public_key_base64(key: &SigningKey) -> String {
        let mut bin = vec![b'E', b'd'];
        bin.extend_from_slice(&TEST_KEY_ID);
        bin.extend_from_slice(key.verifying_key().as_bytes());
        base64::engine::general_purpose::STANDARD.encode(bin)
    }

    async fn serve(routes: Vec<(&'static str, String)>) -> String {
        let router = routes
            .into_iter()
            .fold(axum::Router::new(), |router, (path, body)| {
                router.route(
                    path,
                    axum::routing::get(move || {
                        let body = body.clone();
                        async move { body }
                    }),
                )
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        base
    }

    #[test]
    fn the_official_release_key_is_embedded() {
        assert!(!shell_public_key(&Config::default()).is_empty());
    }

    #[tokio::test]
    async fn newest_compatible_skips_a_newer_incompatible_release() {
        let key = SigningKey::from_bytes(&[9u8; 32]);
        let newer_manifest =
            r#"{"schema":1,"version":"0.2.0","api_min":"2","api_max":"3","tree_sha256":"x"}"#;
        let older_manifest =
            r#"{"schema":1,"version":"0.1.0","api_min":"1","api_max":"1","tree_sha256":"y"}"#;
        let base = serve(vec![
            ("/m2", newer_manifest.to_string()),
            (
                "/m2.minisig",
                sign_manifest(newer_manifest.as_bytes(), &key, "version:0.2.0"),
            ),
            ("/m1", older_manifest.to_string()),
            (
                "/m1.minisig",
                sign_manifest(older_manifest.as_bytes(), &key, "version:0.1.0"),
            ),
        ])
        .await;

        let mut newer = HashMap::new();
        newer.insert(UPDATE_MANIFEST.to_string(), format!("{base}/m2"));
        newer.insert(UPDATE_SIGNATURE.to_string(), format!("{base}/m2.minisig"));
        let mut older = HashMap::new();
        older.insert(UPDATE_MANIFEST.to_string(), format!("{base}/m1"));
        older.insert(UPDATE_SIGNATURE.to_string(), format!("{base}/m1.minisig"));
        let releases = vec![
            RemoteRelease {
                version: Version::new(0, 2, 0),
                tag: "shell-v0.2.0".into(),
                assets: newer,
            },
            RemoteRelease {
                version: Version::new(0, 1, 0),
                tag: "shell-v0.1.0".into(),
                assets: older,
            },
        ];

        let mut config = Config::default();
        config.shell.public_key = public_key_base64(&key);
        let client = reqwest::Client::new();
        let selected = newest_compatible(&client, &config, &releases)
            .await
            .unwrap()
            .expect("a compatible release");
        assert_eq!(selected.manifest.version, "0.1.0");
        assert_eq!(selected.release.version, Version::new(0, 1, 0));
    }

    #[tokio::test]
    async fn an_unsigned_release_is_refused() {
        let manifest = r#"{"schema":1,"version":"0.1.0","api_min":"1","api_max":"1"}"#;
        let base = serve(vec![("/m", manifest.to_string())]).await;
        let mut assets = HashMap::new();
        assets.insert(UPDATE_MANIFEST.to_string(), format!("{base}/m"));
        let releases = vec![RemoteRelease {
            version: Version::new(0, 1, 0),
            tag: "shell-v0.1.0".into(),
            assets,
        }];
        let key = SigningKey::from_bytes(&[9u8; 32]);
        let mut config = Config::default();
        config.shell.public_key = public_key_base64(&key);
        let error = newest_compatible(&reqwest::Client::new(), &config, &releases)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains(UPDATE_SIGNATURE));
    }

    #[tokio::test]
    async fn a_signature_from_a_different_key_is_refused() {
        let manifest = r#"{"schema":1,"version":"0.1.0","api_min":"1","api_max":"1"}"#;
        let signer = SigningKey::from_bytes(&[9u8; 32]);
        let other = SigningKey::from_bytes(&[7u8; 32]);
        let base = serve(vec![
            ("/m", manifest.to_string()),
            (
                "/m.minisig",
                sign_manifest(manifest.as_bytes(), &signer, "version:0.1.0"),
            ),
        ])
        .await;
        let mut assets = HashMap::new();
        assets.insert(UPDATE_MANIFEST.to_string(), format!("{base}/m"));
        assets.insert(UPDATE_SIGNATURE.to_string(), format!("{base}/m.minisig"));
        let releases = vec![RemoteRelease {
            version: Version::new(0, 1, 0),
            tag: "shell-v0.1.0".into(),
            assets,
        }];
        let mut config = Config::default();
        config.shell.public_key = public_key_base64(&other);
        let error = newest_compatible(&reqwest::Client::new(), &config, &releases)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("signature did not verify"));
    }

    #[test]
    fn api_ranges_cover_the_current_major() {
        assert!(api_compatible("1", "1"));
        assert!(api_compatible("1", "2"));
        assert!(api_compatible("0", "1"));
        assert!(!api_compatible("2", "3"));
        assert!(!api_compatible("0", "0"));
    }

    #[test]
    fn unsafe_asset_paths_are_rejected() {
        assert!(safe_asset_path("index.html"));
        assert!(safe_asset_path("js/app.js"));
        assert!(!safe_asset_path("../secret"));
        assert!(!safe_asset_path("/etc/passwd"));
        assert!(!safe_asset_path("tests/dom.test.mjs"));
        assert!(!safe_asset_path("sdk.js"));
        assert!(!safe_asset_path("manifest.json"));
        assert!(!safe_asset_path("js/../../etc/passwd"));
    }

    #[test]
    fn manifest_requires_a_known_schema_and_semver() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("manifest.json"),
            r#"{"schema":1,"version":"1.2.3","api_min":"1","api_max":"1","tree_sha256":"abc"}"#,
        )
        .unwrap();
        let manifest = read_manifest(dir.path()).unwrap();
        assert_eq!(manifest.version, "1.2.3");

        std::fs::write(
            dir.path().join("manifest.json"),
            r#"{"schema":9,"version":"1.2.3"}"#,
        )
        .unwrap();
        assert!(read_manifest(dir.path()).is_err());

        std::fs::write(
            dir.path().join("manifest.json"),
            r#"{"schema":1,"version":"nightly"}"#,
        )
        .unwrap();
        assert!(read_manifest(dir.path()).is_err());
    }

    fn test_paths(root: &Path) -> Paths {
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

    fn tar_gz(entries: &[(&str, &[u8])]) -> Vec<u8> {
        use flate2::Compression;
        use flate2::write::GzEncoder;
        use tar::{Builder, Header};
        let encoder = GzEncoder::new(Vec::new(), Compression::default());
        let mut builder = Builder::new(encoder);
        for (name, bytes) in entries {
            let mut header = Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, name, *bytes).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn an_installed_bundle_is_selected_and_served_from_disk() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        let staging = tempfile::tempdir().unwrap();
        let web = staging.path().join("web");
        std::fs::create_dir_all(web.join("js")).unwrap();
        std::fs::write(web.join("index.html"), "<html>new shell</html>").unwrap();
        std::fs::write(web.join("js/app.js"), "console.log('new')").unwrap();
        let digest = signing::digest_tree(&web).unwrap();
        let manifest = ShellManifest {
            schema: BUNDLE_SCHEMA,
            version: "2.0.0".into(),
            api_min: "1".into(),
            api_max: "1".into(),
            built_at: "2026-01-01T00:00:00Z".into(),
            tree_sha256: digest,
        };
        let archive = tar_gz(&[
            (
                "manifest.json",
                serde_json::to_vec(&manifest).unwrap().as_slice(),
            ),
            ("web/index.html", b"<html>new shell</html>"),
            ("web/js/app.js", b"console.log('new')"),
        ]);
        let installed = install_archive_bytes(&paths, &archive).unwrap();
        assert_eq!(installed.version, "2.0.0");

        let config = Config::default();
        let status = resolve(&paths, &config);
        assert_eq!(status.source, ShellSource::Bundle);
        assert_eq!(status.version, "2.0.0");
        let index = read_index(&paths, &config).unwrap();
        assert!(index.contains("new shell"));
        assert!(read_asset(&paths, &config, "tests/dom.test.mjs").is_none());
    }

    #[test]
    fn an_incompatible_bundle_falls_back_to_the_embedded_shell() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        let bundle = paths.shell_dir().join("bundles/9.0.0");
        std::fs::create_dir_all(bundle.join("web")).unwrap();
        std::fs::write(bundle.join("web/index.html"), "<html>future</html>").unwrap();
        let manifest = ShellManifest {
            schema: BUNDLE_SCHEMA,
            version: "9.0.0".into(),
            api_min: "2".into(),
            api_max: "3".into(),
            built_at: String::new(),
            tree_sha256: String::new(),
        };
        std::fs::write(
            bundle.join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(
            paths.shell_dir().join("current.json"),
            r#"{"version":"9.0.0"}"#,
        )
        .unwrap();
        let status = resolve(&paths, &Config::default());
        assert_eq!(status.source, ShellSource::Embedded);
        assert_eq!(status.version, embedded_version());
    }

    #[test]
    fn install_rejects_a_digest_mismatch_and_accepts_a_matching_tree() {
        let paths = crate::config::Paths {
            config_dir: tempfile::tempdir().unwrap().keep().join("config"),
            data_dir: tempfile::tempdir().unwrap().keep().join("data"),
            runtime_dir: tempfile::tempdir().unwrap().keep().join("run"),
            config_file: PathBuf::new(),
            state_file: PathBuf::new(),
            modules_dir: PathBuf::new(),
            workshop_dir: PathBuf::new(),
            logs_dir: PathBuf::new(),
        };
        let source = tempfile::tempdir().unwrap();
        let web = source.path().join("web");
        std::fs::create_dir_all(web.join("js")).unwrap();
        std::fs::write(web.join("index.html"), "<html></html>").unwrap();
        std::fs::write(web.join("js/app.js"), "console.log(1)").unwrap();
        let digest = signing::digest_tree(&web).unwrap();

        let mut manifest = ShellManifest {
            schema: BUNDLE_SCHEMA,
            version: "1.0.0".into(),
            api_min: "1".into(),
            api_max: "1".into(),
            built_at: "2026-01-01T00:00:00Z".into(),
            tree_sha256: digest,
        };
        std::fs::write(
            source.path().join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let installed = install_bundle_dir(&paths, source.path()).unwrap();
        assert_eq!(installed.version, "1.0.0");
        assert_eq!(current_bundle_version(&paths).as_deref(), Some("1.0.0"));

        manifest.version = "1.0.1".into();
        manifest.tree_sha256 = "00".repeat(32);
        let bad = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(bad.path().join("web")).unwrap();
        std::fs::write(bad.path().join("web/index.html"), "<html></html>").unwrap();
        std::fs::write(
            bad.path().join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        assert!(install_bundle_dir(&paths, bad.path()).is_err());
    }
}

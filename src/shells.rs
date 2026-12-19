//! Dashboard shell bundles.
//!
//! The shell is compiled into the daemon as a pinned fallback. A machine may
//! additionally install a signed, versioned shell bundle under
//! `<data>/shell/generations/`, or point at a development directory with
//! `ORQELLA_WEB_DIR` / `[server] web_dir`. The daemon always serves the shell
//! from its own origin; this module only chooses which bytes back the routes.
//!
//! See `docs/SHELL.md` for the bundle contract.

use crate::config::{Config, Paths};
mod dependencies;
pub mod package;
pub mod store;
use anyhow::{Context, Result, bail};
use axum::http::header;
use bytes::Bytes;
use minisign_verify::{PublicKey, Signature};
use rust_embed::RustEmbed;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// HTTP contract; 1.1 requires revision-aware writes and verified sessions.
pub const API_VERSION: &str = "1.1";
/// Oldest API supported by the embedded shell.
pub const API_MIN: &str = "1.1";
/// Oldest API major this daemon still serves.
pub const API_FLOOR: &str = "1";
/// Module frame postMessage protocol major.
pub const SDK_PROTOCOL: u32 = 1;
/// Isolated module-origin broker protocol major.
pub const BROKER_PROTOCOL: u32 = 1;
/// Dashboard document schema major (`SharedDashboard`/layouts).
pub const DASHBOARD_DOCUMENT_VERSION: u32 = 3;
/// Shell bundle manifest schema.
pub const BUNDLE_SCHEMA: u32 = 2;

pub const ENV_WEB_DIR: &str = "ORQELLA_WEB_DIR";

/// Embedded shell assets, pinned at build time from the `web/` submodule.
/// Test files are never served; they are filtered out in `read_asset`.
#[derive(RustEmbed)]
#[folder = "web"]
#[exclude = "tests/*"]
#[exclude = "dist/*"]
#[exclude = "scripts/*"]
#[exclude = "kit.lock.json"]
#[exclude = ".github/*"]
#[exclude = "package.json"]
#[exclude = "README.md"]
#[exclude = "AGENTS.md"]
#[exclude = "LICENSE"]
#[exclude = ".gitignore"]
struct WebAssets;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShellManifest {
    pub schema: u32,
    pub product: package::Product,
    pub entry: String,
    pub assets: Vec<package::Asset>,
    pub version: String,
    pub api_min: String,
    pub api_max: String,
    #[serde(default)]
    pub built_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<package::BuildInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_report: Option<package::ConnectReport>,
    #[serde(default)]
    pub tree_sha256: String,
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
    pub product: Option<package::Product>,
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
            "product": self.product,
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
        product: embedded_product(),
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

// Read the same descriptor as the independent packager. Never substitute the
// latest installed official release for the compiled recovery document.
fn embedded_product() -> Option<package::Product> {
    #[derive(Deserialize)]
    struct Package {
        orqella: package::Product,
    }
    let product = serde_json::from_str::<Package>(include_str!("../web/package.json"))
        .ok()?
        .orqella;
    product.validate().ok()?;
    Some(product)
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

/// Check the same document and file list for status and for launch.
/// Only a document request needs to capture the bytes.
pub fn resolve(paths: &Paths, config: &Config) -> ShellStatus {
    store::Registry::read(paths)
        .ok()
        .and_then(|registry| external(paths, config, &registry))
        .unwrap_or_else(embedded_status)
}

fn external(paths: &Paths, config: &Config, registry: &store::Registry) -> Option<ShellStatus> {
    development_files(paths, config, registry)
        .ok()
        .flatten()
        .map(|(dev, _)| dev)
        .or_else(|| healthy_default(paths, registry))
}

fn healthy_default(paths: &Paths, registry: &store::Registry) -> Option<ShellStatus> {
    let release = registry.active(&registry.default).ok()?;
    let status = store::status(paths, release).ok()?;
    match check_health(
        &status,
        &registry.products[&registry.default].origin,
        release,
    ) {
        Ok(_) => Some(status),
        Err(error) => {
            tracing::warn!(%error, "ignoring incomplete shell");
            None
        }
    }
}

fn bundle_status(paths: &Paths, registry: &store::Registry) -> Option<ShellStatus> {
    store::status(paths, registry.active(&registry.default).ok()?).ok()
}

fn read_manifest(root: &Path) -> Result<ShellManifest> {
    let meta = root.join("manifest.json").symlink_metadata()?;
    if !meta.is_file() || meta.len() > MAX_METADATA_BYTES as u64 {
        bail!("invalid shell manifest file");
    }
    let raw = std::fs::read_to_string(root.join("manifest.json"))
        .with_context(|| format!("could not read {}/manifest.json", root.display()))?;
    let manifest: ShellManifest =
        serde_json::from_str(&raw).context("shell manifest is not valid JSON")?;
    manifest.validate()?;
    Ok(manifest)
}

pub fn current_bundle_version(paths: &Paths) -> Option<String> {
    Some(bundle_status(paths, &store::Registry::read(paths).ok()?)?.version)
}

fn safe_asset_path(path: &str) -> bool {
    // Only canonical URL paths. In particular never expose a checkout's
    // dotfiles or paths excluded from the signed tree by signing::digest_tree.
    let first = path.split('/').next().unwrap_or_default();
    !path.contains(['\\', ':', '%', '\0'])
        && !first.eq_ignore_ascii_case("data")
        && path.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && !matches!(
                    part.to_ascii_lowercase().as_str(),
                    "tests"
                        | "manifest.json"
                        | "sdk.js"
                        | "_shell"
                        | "target"
                        | "node_modules"
                        | "__pycache__"
                        | "sidecar.log"
                        | "orqella_signature.json"
                )
        })
}

// Only advisory health checks may reuse metadata stamps. Every launch,
// selection, confirmation and rollback verifies the full release again.
#[derive(PartialEq)]
struct VerifiedTree {
    root: PathBuf,
    digest: String,
    stamps: BTreeMap<String, (u64, std::time::SystemTime)>,
}

fn check_health(
    status: &ShellStatus,
    origin: &store::Origin,
    release: &store::Release,
) -> Result<()> {
    static VERIFIED: Mutex<Option<VerifiedTree>> = Mutex::new(None);
    let root = status.root.as_deref().context("missing web directory")?;
    let parent = root.parent().context("missing bundle root")?;
    store::verify_proof(parent, origin, release)?;
    let manifest = &release.manifest;
    let mut stamps = BTreeMap::new();
    for asset in &manifest.assets {
        let metadata = root.join(&asset.path).symlink_metadata()?;
        if !metadata.is_file() || metadata.len() != asset.size as u64 {
            bail!("missing or damaged shell asset");
        }
        stamps.insert(asset.path.clone(), (metadata.len(), metadata.modified()?));
    }
    let tree = VerifiedTree {
        root: root.to_owned(),
        digest: manifest.tree_sha256.clone(),
        stamps,
    };
    if VERIFIED.lock().unwrap().as_ref() != Some(&tree) {
        manifest.verify_files(&package::collect(root, false)?)?;
        *VERIFIED.lock().unwrap() = Some(tree);
    }
    Ok(())
}

// A CLI update can replace the registry, prune old installs, or even repair
// the same version while a browser is still fetching scripts. Only hand out
// URLs for bytes we already hold. Bound history, including development edits.
struct PageAssets {
    home: PathBuf,
    id: String,
    files: BTreeMap<String, Bytes>,
    embedded_html: Option<String>,
}

static PAGES: Mutex<VecDeque<PageAssets>> = Mutex::new(VecDeque::new());
const MAX_PAGE_BYTES: usize = 32 * 1024 * 1024;

fn snapshot(paths: &Paths, mut files: package::Files, embedded: bool) -> Result<String> {
    if files.values().map(Bytes::len).sum::<usize>() > MAX_PAGE_BYTES {
        bail!("shell snapshot exceeds size limit");
    }
    let (index, references) = package::validate_index(&files)?;
    let index = index.to_owned();
    files.remove("index.html");
    let mut hasher = Sha256::new();
    // Never reuse an immutable URL from before the single-entry asset policy.
    hasher.update(b"orqella.shell.snapshot.single-entry.v1\0");
    hasher.update((index.len() as u64).to_le_bytes());
    hasher.update(index.as_bytes());
    for (path, bytes) in &files {
        hasher.update((path.len() as u64).to_le_bytes());
        hasher.update(path.as_bytes());
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    let id = hex::encode(hasher.finalize());
    let mut html = String::with_capacity(index.len());
    let mut last = 0;
    for reference in references {
        html.push_str(&index[last..reference.prefix.start]);
        html.push_str("/assets/");
        if !reference.platform {
            html.push_str("_shell/");
            html.push_str(&id);
            html.push('/');
        }
        last = reference.prefix.end;
    }
    html.push_str(&index[last..]);
    let mut pages = PAGES.lock().unwrap();
    pages.retain(|page| page.home != paths.data_dir || page.id != id);
    pages.push_front(PageAssets {
        home: paths.data_dir.clone(),
        id,
        files,
        embedded_html: (embedded && !cfg!(debug_assertions)).then(|| html.clone()),
    });
    pages.truncate(8);
    Ok(html)
}

/// Only a known page digest and an exact captured filename can return bytes.
/// Share the buffer with HTTP responses rather than copying under PAGES.
pub(crate) fn pinned_asset(paths: &Paths, path: &str) -> Option<Bytes> {
    let (id, name) = path.strip_prefix("_shell/")?.split_once('/')?;
    let pages = PAGES.lock().unwrap();
    let page = pages
        .iter()
        .find(|page| page.home == paths.data_dir && page.id == id)?;
    page.files.get(name).cloned()
}

pub fn read_asset(paths: &Paths, config: &Config, path: &str) -> Option<Vec<u8>> {
    if crate::theme::platform_path(path) {
        return crate::theme::platform_asset(path);
    }
    if path.starts_with("_shell/") {
        return pinned_asset(paths, path).map(|bytes| bytes.to_vec());
    }
    // A mutable route must never serve a packaged document outside the
    // authenticated chooser, or cross from a pinned page into a new release.
    // Retain direct asset previews only for live development directories.
    if path == "index.html" {
        return None;
    }
    let registry = store::Registry::read(paths).ok()?;
    let (_, files) = development_files(paths, config, &registry).ok()??;
    files.get(path).map(|b| b.to_vec())
}

#[cfg(test)]
pub fn read_index(paths: &Paths, config: &Config) -> Option<String> {
    let registry = store::Registry::read(paths).ok()?;
    development_index(paths, config, &registry)
        .or_else(|| {
            let revision = (registry.default != store::EMBEDDED).then_some(registry.revision);
            product_index(paths, &registry.default, false, revision, None).ok()
        })
        .map(|page| page.html)
}

/// Metadata describes these exact bytes, even if the registry is replaced
/// between capture and sending the response.
pub(crate) struct ShellPage {
    pub html: String,
    pub descriptor: Value,
    pub revision: Option<uuid::Uuid>,
    pub version: String,
    pub source: ShellSource,
    pub generation: Option<uuid::Uuid>,
    pub installation: String,
}

pub(crate) fn product_index(
    paths: &Paths,
    key: &str,
    shared_connect: bool,
    revision: Option<uuid::Uuid>,
    known_good: Option<uuid::Uuid>,
) -> Result<ShellPage> {
    if key == store::EMBEDDED {
        if known_good.is_some() || revision.is_some() {
            bail!("invalid embedded selection");
        }
        return embedded_index(paths).context("missing embedded shell");
    }
    let registry = store::Registry::read(paths)?;
    if revision.is_some_and(|expected| registry.revision != expected) {
        bail!("selection changed during launch");
    }
    if !registry.overrides && key != registry.default {
        bail!("client overrides disabled");
    }
    let head = registry.active(key)?;
    let release = if let Some(id) = known_good {
        let item = &registry.products[key];
        if revision.is_none() || item.known_good != Some(id) || head.generation == id {
            bail!("not a previous known-good generation");
        }
        item.releases
            .iter()
            .find(|r| r.generation == id && r.approved)
            .context("known-good generation requires approval")?
    } else {
        head
    };
    let product = &release.manifest.product;
    if shared_connect && !release.manifest.connect_attested() {
        bail!("shell does not support shared-origin Connect");
    }
    let files = store::launch_files(paths, &registry.products[key].origin, release)?;
    Ok(ShellPage {
        html: snapshot(paths, files, false)?,
        descriptor: json!({"product":product, "api_min":release.manifest.api_min, "api_max":release.manifest.api_max}),
        revision: Some(registry.revision),
        version: release.manifest.version.clone(),
        source: ShellSource::Bundle,
        generation: Some(release.generation),
        installation: if official_key().as_deref() == Some(key) {
            "official".into()
        } else {
            key.into()
        },
    })
}

pub(crate) fn development_files(
    paths: &Paths,
    config: &Config,
    registry: &store::Registry,
) -> Result<Option<(ShellStatus, package::Files)>> {
    if registry.suppress_development {
        return Ok(None);
    }
    let Some(configured) = std::env::var_os(ENV_WEB_DIR)
        .map(PathBuf::from)
        .or_else(|| config.server.web_dir.as_ref().map(PathBuf::from))
    else {
        return Ok(None);
    };
    let dir = paths
        .config_dir
        .join(configured)
        .canonicalize()
        .context("cannot open the configured development folder")?;
    // The init/pack layout is strict. Loose checkout previews can contain
    // repository metadata and tooling that are excluded from serving.
    let project = dir
        .parent()
        .filter(|root| dir.ends_with("web") && root.join("shell.json").exists());
    let files = package::collect(&dir, project.is_none())?;
    let manifest = if let Some(root) = project {
        Some(package::describe(root, &files)?)
    } else if dir.join("manifest.json").exists() {
        let manifest = read_manifest(&dir)?;
        manifest.verify_files(&files)?;
        Some(manifest)
    } else {
        package::validate_index(&files)?;
        dependencies::check(&files)?;
        None
    };
    if manifest.as_ref().is_some_and(|m| !m.supported()) {
        bail!("development shell requires an unsupported API or client protocol");
    }
    let status = ShellStatus {
        product: manifest.as_ref().map(|m| m.product.clone()),
        compatible: true,
        version: if project.is_some() {
            "dev".into()
        } else {
            manifest
                .as_ref()
                .map_or_else(|| "dev".into(), |m| m.version.clone())
        },
        source: ShellSource::Directory,
        api_min: manifest
            .as_ref()
            .map_or_else(|| API_MIN.into(), |m| m.api_min.clone()),
        api_max: manifest
            .as_ref()
            .map_or_else(|| API_VERSION.into(), |m| m.api_max.clone()),
        tree_sha256: manifest.map(|m| m.tree_sha256),
        bundled_version: embedded_version().to_string(),
        path: Some(dir.clone()),
        root: Some(dir),
    };
    Ok(Some((status, files)))
}

pub(crate) fn development_index(
    paths: &Paths,
    config: &Config,
    registry: &store::Registry,
) -> Option<ShellPage> {
    let (status, files) = development_files(paths, config, registry).ok()??;
    Some(ShellPage {
        html: snapshot(paths, files, false).ok()?,
        descriptor: json!({"product":status.product, "api_min":status.api_min, "api_max":status.api_max}),
        revision: None,
        version: status.version,
        source: ShellSource::Directory,
        generation: None,
        installation: "development".into(),
    })
}

pub(crate) fn embedded_index(paths: &Paths) -> Option<ShellPage> {
    Some(ShellPage {
        html: embedded_html(paths)?,
        descriptor: json!({"product":embedded_product(), "api_min":API_MIN, "api_max":API_VERSION}),
        revision: None,
        version: embedded_version().into(),
        source: ShellSource::Embedded,
        generation: None,
        installation: "official".into(),
    })
}

fn embedded_html(paths: &Paths) -> Option<String> {
    // Only the compiled-in release tree is immutable. Keep its rewritten
    // document in the same bounded history as the bytes it references.
    // Debug builds read web/ from disk and must still see live edits.
    if !cfg!(debug_assertions) {
        let mut pages = PAGES.lock().unwrap();
        if let Some(pos) = pages
            .iter()
            .position(|page| page.home == paths.data_dir && page.embedded_html.is_some())
        {
            let page = pages.remove(pos)?;
            pages.push_front(page);
            return pages.front()?.embedded_html.clone();
        }
    }
    let mut files = BTreeMap::new();
    for name in WebAssets::iter() {
        if safe_asset_path(&name)
            && !crate::theme::platform_path(&name)
            && !name.starts_with("scripts/")
        {
            let bytes = WebAssets::get(&name)?.data.into_owned();
            files.insert(name.into_owned(), Bytes::from(bytes));
        }
    }
    package::check_inventory(&package::inventory(&files)).ok()?;
    dependencies::check(&files).ok()?;
    snapshot(paths, files, true).ok()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShellUpdateStatus {
    /// Present for a forward update that remains below a prior installation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub below_previous_high: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_sha256: Option<String>,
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
    let Ok(registry) = store::Registry::read(paths) else {
        return ShellUpdateStatus::default();
    };
    update_status_for(paths, &registry, &registry.default)
}

#[derive(Serialize, Deserialize)]
struct LastCheck {
    generation: String,
    status: ShellUpdateStatus,
}

fn update_generation(registry: &store::Registry, key: &str) -> Result<String> {
    if key == store::EMBEDDED {
        return Ok(embedded_version().to_owned());
    }
    Ok(registry.active(key)?.generation.to_string())
}

fn update_status_for(paths: &Paths, registry: &store::Registry, key: &str) -> ShellUpdateStatus {
    let Ok(generation) = update_generation(registry, key) else {
        return ShellUpdateStatus::default();
    };
    std::fs::read(paths.shell_dir().join("checks").join(format!("{key}.json")))
        .ok()
        .and_then(|raw| serde_json::from_slice::<LastCheck>(&raw).ok())
        .filter(|check| check.generation == generation)
        .map(|check| check.status)
        .unwrap_or_default()
}

fn write_update_status(
    paths: &Paths,
    registry: &store::Registry,
    key: &str,
    status: &ShellUpdateStatus,
) -> Result<()> {
    let generation = update_generation(registry, key)?;
    let _lock = store::lock(paths)?;
    if store::Registry::read(paths)?.revision != registry.revision {
        bail!("shell selection changed during update check");
    }
    let path = paths.shell_dir().join("checks").join(format!("{key}.json"));
    let record = LastCheck {
        generation,
        status: status.clone(),
    };
    crate::util::write_atomic(&path, &serde_json::to_vec(&record)?)
}

#[cfg(test)]
fn install_archive(
    paths: &Paths,
    bytes: &[u8],
    signed: Option<&ShellManifest>,
) -> Result<ShellManifest> {
    if bytes.len() > 64 * 1024 * 1024 {
        bail!("shell archive is too large");
    }
    let extracted = package::unpack(bytes).context("could not extract shell archive")?;
    let root = extracted.path();
    if let Some(expected) = signed
        && &read_manifest(root)? != expected
    {
        bail!("shell archive manifest does not match the signed release");
    }
    install_bundle_dir(paths, root)
}

#[cfg(test)]
fn install_bundle_dir(paths: &Paths, source: &Path) -> Result<ShellManifest> {
    let manifest = read_manifest(source)?;
    let web = source.join("web");
    if !web.join("index.html").is_file() {
        bail!("shell bundle is missing web/index.html");
    }
    if !manifest.supported() {
        bail!(
            "shell {} targets API {}..{}, but this daemon serves {}",
            manifest.version,
            manifest.api_min,
            manifest.api_max,
            API_VERSION
        );
    }
    let files = package::collect(&web, false)?;
    store::install(
        paths,
        &manifest,
        files,
        store::Publication::local(true, None),
    )?;
    Ok(manifest)
}

// ---------------------------------------------------------------------------
// Remote distribution
// ---------------------------------------------------------------------------

const UPDATE_MANIFEST: &str = "ORQELLA_SHELL_V2.json";
const UPDATE_SIGNATURE: &str = "ORQELLA_SHELL_V2.json.minisig";
pub(crate) const MAX_METADATA_BYTES: usize = 256 * 1024;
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
    proof: store::Proof,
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

fn validate_source(repository: &str) -> Result<()> {
    if repository.starts_with("https://") {
        let url = reqwest::Url::parse(repository)?;
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.as_str() != repository
            || !repository.ends_with('/')
        {
            bail!(
                "use a canonical HTTPS feed directory ending with /, without credentials, query or fragment"
            );
        }
    } else if repository.split('/').count() != 2
        || repository.split('/').any(|part| {
            part.is_empty()
                || part.starts_with('.')
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
    {
        bail!("expected owner/repository or an HTTPS feed directory");
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Feed {
    versions: Vec<String>,
}

fn static_releases(repository: &str, bytes: &[u8]) -> Result<Vec<RemoteRelease>> {
    let Feed { versions } = serde_json::from_slice(bytes)?;
    if versions.len() > 100 {
        bail!("shell feed has more than 100 versions");
    }
    let mut versions = versions
        .iter()
        .map(|s| Version::parse(s))
        .collect::<Result<Vec<_>, _>>()?;
    versions.sort_by(|a, b| b.cmp(a));
    if versions.windows(2).any(|v| v[0] == v[1]) {
        bail!("duplicate shell release");
    }
    Ok(versions
        .into_iter()
        .filter(|v| v.pre.is_empty() && v.build.is_empty())
        .map(|version| {
            let tag = format!("shell-v{version}");
            let assets = [
                UPDATE_MANIFEST.to_string(),
                UPDATE_SIGNATURE.to_string(),
                checksum_name(&version),
                archive_name(&version),
            ]
            .into_iter()
            .map(|name| {
                let url = format!("{repository}{tag}/{name}");
                (name, url)
            })
            .collect();
            RemoteRelease {
                version,
                tag,
                assets,
            }
        })
        .collect())
}

async fn fetch_releases(client: &reqwest::Client, repository: &str) -> Result<Vec<RemoteRelease>> {
    if repository.starts_with("https://") {
        let bytes = download(
            client,
            &format!("{repository}index.json"),
            MAX_METADATA_BYTES,
        )
        .await?;
        return static_releases(repository, &bytes);
    }
    let mut releases = Vec::new();
    for page in 1..=4 {
        let url =
            format!("https://api.github.com/repos/{repository}/releases?per_page=30&page={page}");
        let data = download(client, &url, 4 * 1024 * 1024).await?;
        let values: Vec<Value> =
            serde_json::from_slice(&data).context("invalid shell release index")?;
        for release in &values {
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
            if !version.pre.is_empty()
                || !version.build.is_empty()
                || tag != format!("shell-v{version}")
            {
                continue;
            }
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
                ) && (!url.starts_with("https://github.com/")
                    || assets.insert(name.to_string(), url.to_string()).is_some())
                {
                    bail!("invalid or duplicate GitHub shell asset");
                }
            }
            releases.push(RemoteRelease {
                version,
                tag: tag.to_string(),
                assets,
            });
        }
        if values.len() < 30 {
            break;
        }
    }
    releases.sort_by(|a, b| b.version.cmp(&a.version));
    if releases.windows(2).any(|v| v[0].version == v[1].version) {
        bail!("duplicate shell release");
    }
    Ok(releases)
}

const OFFICIAL: &str = "io.orqella.shell";

pub(crate) fn official_key() -> Option<String> {
    Some(official_channel()?.target())
}

fn official_channel() -> Option<Channel> {
    Some(Channel {
        product: OFFICIAL.into(),
        repository: "orqella/orqella-shell".into(),
        key: option_env!("ORQELLA_BUILTIN_UPDATE_PUBLIC_KEY")?.into(),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    pub product: String,
    pub repository: String,
    pub key: String,
}

impl Channel {
    fn origin(&self) -> store::Origin {
        store::Origin::Publisher {
            repository: self.repository.clone(),
            key: self.key.clone(),
        }
    }

    fn target(&self) -> String {
        self.origin().identity(&self.product)
    }

    fn validate(&self) -> Result<()> {
        validate_source(&self.repository)?;
        PublicKey::from_base64(&self.key).context("expected a base64 minisign public key")?;
        package::Product::core(&self.product, "Publisher").validate()?;
        Ok(())
    }

    fn for_product(
        registry: &store::Registry,
        config: &Config,
        installation: &str,
    ) -> Result<Self> {
        registry.check_history()?;
        if installation == store::EMBEDDED {
            let channel = Self {
                product: OFFICIAL.into(),
                repository: config.shell.repository.trim().into(),
                key: crate::update::publisher_key(shell_public_key(config))?,
            };
            if Some(channel.target()) != official_key() {
                bail!("approve this publisher explicitly before updating");
            }
            if registry.requires_approval(&channel.target()) {
                bail!("approve the official shell publisher again");
            }
            if registry
                .products
                .get(&channel.target())
                .is_some_and(|item| item.revoked)
            {
                bail!("official shell publisher is revoked");
            }
            return Ok(channel);
        }
        Self::installed(registry, installation)
    }

    fn installed(registry: &store::Registry, installation: &str) -> Result<Self> {
        let release = registry.active(installation)?;
        let store::Origin::Publisher { repository, key } = &registry.products[installation].origin
        else {
            bail!("the selected local product has no signed update channel");
        };
        Ok(Self {
            product: release.manifest.product.id.clone(),
            repository: repository.clone(),
            key: key.clone(),
        })
    }

    async fn candidate(&self, paths: &Paths, client: &reqwest::Client) -> Result<Candidate> {
        self.discover(paths, client, None).await
    }

    async fn discover(
        &self,
        paths: &Paths,
        client: &reqwest::Client,
        exact: Option<&str>,
    ) -> Result<Candidate> {
        let _slot = download_slot(paths)?;
        // Bound the entire search, including pagination and every incompatible
        // version. An unresponsive publisher must not monopolize the updater.
        tokio::time::timeout(Duration::from_secs(60), async {
            self.validate()?;
            let mut releases = fetch_releases(client, &self.repository).await?;
            if let Some(version) = exact {
                releases.retain(|release| release.version.to_string() == version);
            }
            newest_compatible(client, &self.product, &self.key, &releases)
                .await?
                .context(if exact.is_some() {
                    "installed signed release unavailable for repair"
                } else {
                    "no compatible signed schema 2 release"
                })
        })
        .await
        .context("shell release discovery timed out")?
    }

    fn below_previous_high(
        &self,
        registry: &store::Registry,
        candidate: &Candidate,
    ) -> Option<String> {
        registry
            .history(&self.target())?
            .highest()
            .filter(|high| candidate.release.version < *high)
            .map(|high| high.to_string())
    }

    fn newer(
        &self,
        registry: &store::Registry,
        candidate: &Candidate,
        embedded: bool,
    ) -> Result<bool> {
        let key = self.target();
        if let Some(item) = registry.products.get(&key) {
            if item.revoked || item.pinned {
                bail!("shell is revoked or pinned");
            }
            registry
                .history(&key)
                .context("missing publisher history")?
                .verify_version(&candidate.manifest)?;
            if candidate.release.version
                <= Version::parse(&registry.active(&key)?.manifest.version)?
            {
                return Ok(false);
            }
        }
        Ok(!embedded || candidate.release.version > Version::parse(embedded_version())?)
    }
}

// Bound the CLI and running daemon together. Never take the publication
// lock while waiting for network I/O: revocation and recovery stay usable.
struct DownloadSlot(std::fs::File);

impl Drop for DownloadSlot {
    fn drop(&mut self) {
        // A concurrently forked child may still have a duplicate descriptor
        // until exec. Release explicitly before the next phase takes the slot.
        let _ = self.0.unlock();
    }
}

fn download_slot(paths: &Paths) -> Result<DownloadSlot> {
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(paths.data_dir.join("shell-download.lock"))?;
    file.try_lock()
        .context("another shell download is in progress")?;
    Ok(DownloadSlot(file))
}

/// GitHub downloads redirect to their asset hosts. A static feed must stay
/// under the exact directory approved by the user, including during staging.
pub struct FeedClients {
    github: reqwest::Client,
    direct: reqwest::Client,
}

impl FeedClients {
    pub fn new() -> Result<Self> {
        let client = || reqwest::Client::builder().connect_timeout(Duration::from_secs(10));
        Ok(Self {
            github: client()
                .redirect(reqwest::redirect::Policy::limited(5))
                .build()?,
            direct: client()
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
        })
    }

    pub(crate) fn for_hub(state: &crate::state::AppState) -> Self {
        Self {
            github: state.index_client.clone(),
            direct: state.client.clone(),
        }
    }

    fn for_channel(&self, channel: &Channel) -> &reqwest::Client {
        if channel.repository.starts_with("https://") {
            &self.direct
        } else {
            &self.github
        }
    }
}

/// No trust changes on preview. On confirmation, the binding and exact
/// release must still match the review, as must the local registry revision.
pub async fn publisher(
    feeds: &FeedClients,
    paths: &Paths,
    channel: Channel,
    approval: Option<&str>,
) -> Result<Value> {
    let registry = store::Registry::read(paths)?;
    registry.check_history()?;
    let client = feeds.for_channel(&channel);
    let candidate = channel.candidate(paths, client).await?;
    if let Some(history) = registry.history(&channel.target()) {
        history.verify_version(&candidate.manifest)?;
    }
    let review = json!({ "revision": registry.revision, "channel": channel, "manifest": candidate.manifest,
        "connect_attested": candidate.manifest.connect_attested(),
        "signer": channel.origin().signer(),
        "below_previous_high": channel.below_previous_high(&registry, &candidate) });
    let digest = hex::encode(Sha256::digest(serde_json::to_vec(&review)?));
    if let Some(approved) = approval {
        if approved != digest {
            bail!("publisher, release or registry changed; review again");
        }
        let publication = store::Publication {
            origin: channel.origin(),
            activate: false,
            expected: Some(registry.revision),
            proof: Some(candidate.proof),
            renew: true,
            repair: None,
        };
        publish_remote(
            client,
            paths,
            candidate.release,
            candidate.manifest,
            publication,
        )
        .await?;
    }
    Ok(json!({ "review": review, "digest": digest, "installed": approval.is_some() }))
}

pub(crate) async fn check_product(
    feeds: &FeedClients,
    config: &Config,
    paths: &Paths,
    registry: &store::Registry,
    key: &str,
) -> Result<ShellUpdateStatus> {
    let mut update = ShellUpdateStatus {
        checked_at: Some(chrono::Utc::now().to_rfc3339()),
        ..Default::default()
    };
    let result: Result<()> = async {
        if let Some(reason) = blocked(registry, config, key) {
            bail!("shell update unavailable: {reason}");
        }
        let channel = Channel::for_product(registry, config, key)?;
        let candidate = channel
            .candidate(paths, feeds.for_channel(&channel))
            .await?;
        update.update_available = channel.newer(registry, &candidate, key == store::EMBEDDED)?;
        if update.update_available {
            update.below_previous_high = channel.below_previous_high(registry, &candidate);
        }
        update.manifest_sha256 = Some(hex::encode(Sha256::digest(
            candidate.proof.metadata.as_bytes(),
        )));
        update.latest = Some(candidate.manifest.version);
        Ok(())
    }
    .await;
    if let Err(error) = result {
        update.error = Some(format!("{error:#}"));
    }
    write_update_status(paths, registry, key, &update)?;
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
    manifest.validate()?;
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
    product: &str,
    key: &str,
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
        let manifest = verify_signed(key, &manifest_bytes, &signature_bytes, &release.version)?;
        if manifest.product.id != product {
            bail!("publisher product ID mismatch");
        }
        if manifest.supported() {
            return Ok(Some(Candidate {
                release: release.clone(),
                manifest,
                proof: store::Proof {
                    metadata: String::from_utf8(manifest_bytes)?,
                    signature: String::from_utf8(signature_bytes)?,
                },
            }));
        }
    }
    Ok(None)
}

fn verify_signed(
    key: &str,
    manifest_bytes: &[u8],
    signature_bytes: &[u8],
    expected: &Version,
) -> Result<ShellManifest> {
    if key.is_empty() {
        bail!(
            "no shell signing key is configured; set [shell] public_key (or [update] public_key)"
        );
    }
    let signature_text =
        std::str::from_utf8(signature_bytes).context("shell signature is not UTF-8")?;
    let signature =
        Signature::decode(signature_text).context("shell manifest signature is malformed")?;
    if !crate::update::signed_version(&signature, &expected.to_string()) {
        bail!("shell manifest signature does not cover its version");
    }
    PublicKey::from_base64(key)
        .context("invalid shell signing key")?
        .verify(manifest_bytes, &signature, false)
        .context("shell manifest signature did not verify")?;
    parse_manifest(manifest_bytes, expected)
}

fn default_review(
    registry: &store::Registry,
    config: &Config,
    channel: &Channel,
    manifest: &str,
) -> Result<String> {
    if config.machine_id.trim().is_empty() {
        bail!("missing destination machine ID");
    }
    let binding = (
        "orqella.shell.review.v1",
        &config.machine_id,
        registry.revision,
        &registry.default,
        update_generation(registry, &registry.default)?,
        channel,
        manifest,
    );
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(&binding)?)))
}

pub async fn review_default(feeds: &FeedClients, config: &Config, paths: &Paths) -> Result<Value> {
    let registry = store::Registry::read(paths)?;
    let key = &registry.default;
    if let Some(reason) = blocked(&registry, config, key) {
        return Ok(json!({"ok":true, "available":false, "reason":reason}));
    }
    let channel = Channel::for_product(&registry, config, key)?;
    let current = if key == store::EMBEDDED {
        embedded_version()
    } else {
        &registry.active(key)?.manifest.version
    };
    let update = check_product(feeds, config, paths, &registry, key).await?;
    if let Some(error) = &update.error {
        bail!("{error}");
    }
    let digest = update
        .manifest_sha256
        .as_deref()
        .context("missing signed release")?;
    let review = update
        .update_available
        .then(|| default_review(&registry, config, &channel, digest))
        .transpose()?;
    Ok(
        json!({"ok":true, "machine_id":config.machine_id, "product":channel.product,
        "installation":channel.target(), "current":current, "latest":update.latest,
        "signed":true, "available":update.update_available, "review":review,
        "below_previous_high": update.below_previous_high,
        "manifest_sha256":digest, "update":update}),
    )
}

/// A skipped fleet destination is a known outcome, not a failed download.
pub async fn update_default(
    feeds: &FeedClients,
    config: &Config,
    paths: &Paths,
    review: &str,
) -> Result<Value> {
    if !crate::update::valid_digest(review) {
        bail!("use the exact review ID returned by `orqella shell check`");
    }
    let registry = store::Registry::read(paths)?;
    let key = &registry.default;
    if let Some(reason) = blocked(&registry, config, key) {
        return Ok(json!({"ok": true, "action": "skipped", "reason": reason}));
    }
    let channel = Channel::for_product(&registry, config, key)?;
    let matches = |digest: &str| -> Result<bool> {
        Ok(default_review(&registry, config, &channel, digest)? == review)
    };
    let checked = update_status_for(paths, &registry, key);
    if !checked.update_available
        || !matches(checked.manifest_sha256.as_deref().unwrap_or_default())?
    {
        return Ok(json!({"ok":true, "action":"skipped", "reason":"review_changed"}));
    }
    let client = feeds.for_channel(&channel);
    let candidate = channel.candidate(paths, client).await?;
    if !matches(&hex::encode(Sha256::digest(
        candidate.proof.metadata.as_bytes(),
    )))? {
        return Ok(json!({"ok":true, "action":"skipped", "reason":"review_changed"}));
    }
    if !channel.newer(&registry, &candidate, key == store::EMBEDDED)? {
        let status = ShellUpdateStatus {
            latest: Some(candidate.manifest.version),
            checked_at: Some(chrono::Utc::now().to_rfc3339()),
            ..Default::default()
        };
        write_update_status(paths, &registry, key, &status)?;
        return Ok(json!({"ok": true, "action": "skipped", "reason": "up_to_date"}));
    }
    let manifest = apply_candidate(client, paths, &registry, key, &channel, candidate).await?;
    // Large inventories belong to package inspection, not Fleet responses.
    Ok(json!({"ok": true, "action": "installed", "shell": {
        "product": {"id":manifest.product.id}, "version":manifest.version, "tree_sha256":manifest.tree_sha256
    }}))
}

/// Repair never chooses the newest version. The operator reviewed this exact
/// immutable generation, including the source, key and manifest in the registry.
pub async fn repair(
    feeds: &FeedClients,
    paths: &Paths,
    key: &str,
    revision: uuid::Uuid,
    generation: uuid::Uuid,
) -> Result<ShellManifest> {
    let registry = store::Registry::read(paths)?;
    registry.active(key)?;
    if registry.revision != revision {
        bail!("shell changed; review the installed generation again");
    }
    let item = &registry.products[key];
    let current = item
        .releases
        .iter()
        .find(|r| r.generation == generation && r.approved)
        .context("unknown or unapproved repair generation")?;
    if item.pinned {
        bail!("unpin the shell before repair");
    }
    let channel = Channel::installed(&registry, key)
        .context("review and reinstall the original local package to repair it")?;
    let client = feeds.for_channel(&channel);
    let candidate = channel
        .discover(paths, client, Some(&current.manifest.version))
        .await?;
    if candidate.manifest != current.manifest {
        bail!("publisher changed the installed manifest; repair refused");
    }
    publish_remote(
        client,
        paths,
        candidate.release,
        candidate.manifest,
        store::Publication {
            origin: channel.origin(),
            activate: false,
            expected: Some(revision),
            proof: Some(candidate.proof),
            renew: false,
            repair: Some(generation),
        },
    )
    .await
}

pub(crate) async fn apply_product(
    feeds: &FeedClients,
    config: &Config,
    paths: &Paths,
    registry: &store::Registry,
    key: &str,
    reviewed: &str,
) -> Result<ShellManifest> {
    let channel = Channel::for_product(registry, config, key)?;
    if registry
        .products
        .get(&channel.target())
        .is_some_and(|item| item.pinned)
    {
        bail!("unpin the shell before installing a release");
    }
    let client = feeds.for_channel(&channel);
    let candidate = channel.candidate(paths, client).await?;
    if reviewed != hex::encode(Sha256::digest(candidate.proof.metadata.as_bytes())) {
        bail!("published release changed; check again");
    }
    apply_candidate(client, paths, registry, key, &channel, candidate).await
}

async fn apply_candidate(
    client: &reqwest::Client,
    paths: &Paths,
    registry: &store::Registry,
    key: &str,
    channel: &Channel,
    candidate: Candidate,
) -> Result<ShellManifest> {
    let embedded = key == store::EMBEDDED;
    if !channel.newer(registry, &candidate, embedded)? {
        bail!("no newer shell release");
    }
    let publication = store::Publication {
        origin: channel.origin(),
        activate: embedded && registry.default == store::EMBEDDED,
        expected: Some(registry.revision),
        proof: Some(candidate.proof),
        renew: false,
        repair: None,
    };
    let manifest = publish_remote(
        client,
        paths,
        candidate.release,
        candidate.manifest,
        publication,
    )
    .await?;
    let update = ShellUpdateStatus {
        below_previous_high: None,
        manifest_sha256: None,
        checked_at: Some(chrono::Utc::now().to_rfc3339()),
        latest: Some(manifest.version.clone()),
        update_available: false,
        error: None,
    };
    // Status is advisory. A failed cache write cannot undo an installation
    // or make an already committed update appear to need retrying.
    let target = channel.target();
    if let Ok(current) = store::Registry::read(paths)
        && current
            .active(&target)
            .is_ok_and(|release| release.manifest == manifest)
        && let Err(error) = write_update_status(paths, &current, &target, &update)
    {
        tracing::warn!(%error, "could not cache installed shell status");
    }
    Ok(manifest)
}

async fn publish_remote(
    client: &reqwest::Client,
    paths: &Paths,
    release: RemoteRelease,
    signed: ShellManifest,
    publication: store::Publication,
) -> Result<ShellManifest> {
    let _slot = download_slot(paths)?;
    let current = store::Registry::read(paths)?;
    if publication.expected != Some(current.revision) {
        bail!("shell selection changed; refresh and review again");
    }
    let checksum_text = tokio::time::timeout(
        Duration::from_secs(15),
        download(
            client,
            asset_url(&release, &checksum_name(&release.version))?,
            MAX_METADATA_BYTES,
        ),
    )
    .await
    .context("shell checksum download timed out")??;
    let checksum_text = String::from_utf8_lossy(&checksum_text);
    let expected = checksum_text
        .split_whitespace()
        .next()
        .context("shell checksum file is empty")?
        .to_ascii_lowercase();
    if !crate::update::valid_digest(&expected) {
        bail!("invalid shell archive checksum");
    }
    let archive = tokio::time::timeout(
        Duration::from_secs(90),
        download(
            client,
            asset_url(&release, &archive_name(&release.version))?,
            MAX_ARCHIVE_BYTES,
        ),
    )
    .await
    .context("shell archive download timed out")??;
    let actual = hex::encode(Sha256::digest(&archive));
    if actual != expected {
        bail!("shell archive checksum did not match the release");
    }

    let root = package::unpack(&archive)?;
    if read_manifest(root.path())? != signed {
        bail!("archive does not match signed release");
    }
    let files = package::collect(&root.path().join("web"), false)?;
    store::install(paths, &signed, files, publication)?;
    Ok(signed)
}

fn background_targets(registry: &store::Registry, config: &Config) -> Vec<String> {
    if !config.shell.auto_check {
        return Vec::new();
    }
    let mut keys = Vec::new();
    let default = &registry.default;
    let official = official_key();
    // An explicit embedded reset may coexist with the installed official
    // release. Check an opted-in installation once, without reselecting it.
    let check_installed = default == store::EMBEDDED
        && official
            .as_ref()
            .and_then(|key| registry.products.get(key))
            .is_some_and(|item| item.check_when_inactive);
    if !check_installed && blocked(registry, config, default).is_none() {
        keys.push(default.clone());
    }
    for (key, item) in &registry.products {
        if key != default && item.check_when_inactive && blocked(registry, config, key).is_none() {
            keys.push(key.clone());
        }
    }
    keys
}

async fn background_update(
    feeds: &FeedClients,
    paths: &Paths,
    config: &Config,
    key: &str,
) -> Result<Option<ShellManifest>> {
    // A previous product may just have installed a new generation. Read the
    // latest revision for each operation and keep it through publication.
    let registry = store::Registry::read(paths)?;
    if !background_targets(&registry, config)
        .iter()
        .any(|k| k == key)
    {
        return Ok(None);
    }
    let mut check = check_product(feeds, config, paths, &registry, key).await?;
    if !check.update_available
        || check.below_previous_high.is_some()
        || !auto_apply(&registry, config, key)
    {
        return Ok(None);
    }
    let digest = check
        .manifest_sha256
        .as_deref()
        .context("missing signed manifest digest")?;
    match apply_product(feeds, config, paths, &registry, key, digest).await {
        Ok(manifest) => Ok(Some(manifest)),
        Err(error) => {
            check.error = Some(format!("Automatic installation failed: {error:#}"));
            write_update_status(paths, &registry, key, &check)?;
            Err(error)
        }
    }
}

/// Serialize network work per hub, releasing the slot between publishers.
pub fn spawn_auto_check(state: Arc<crate::state::AppState>) {
    tokio::spawn(async move {
        let feeds = FeedClients::for_hub(&state);
        tokio::time::sleep(Duration::from_secs(45)).await;
        loop {
            let config = state.config();
            if let Ok(registry) = store::Registry::read(&state.paths) {
                for key in background_targets(&registry, &config) {
                    let _guard = state.shell_lock.lock().await;
                    match background_update(&feeds, &state.paths, &state.config(), &key).await {
                        Ok(Some(manifest)) => state.audit(
                            "shell.update.automatic",
                            json!({"installation":key, "product":manifest.product.id, "version":manifest.version}),
                        ),
                        Ok(None) => {}
                        Err(error) => tracing::warn!(%key, %error, "automatic shell update failed"),
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(6 * 60 * 60)).await;
        }
    });
}

fn blocked(registry: &store::Registry, config: &Config, key: &str) -> Option<&'static str> {
    if registry
        .products
        .get(key)
        .is_some_and(|p| p.origin == store::Origin::Local)
    {
        return Some("unsigned_local");
    }
    if registry.check_history().is_err() {
        return Some("history_review_required");
    }
    let Ok(channel) = Channel::for_product(registry, config, key) else {
        return Some("publisher_unavailable");
    };
    registry
        .products
        .get(&channel.target())
        .is_some_and(|p| p.pinned)
        .then_some("pinned")
}

fn auto_apply(registry: &store::Registry, config: &Config, key: &str) -> bool {
    if !config.shell.auto_check || blocked(registry, config, key).is_some() {
        return false;
    }
    if key != store::EMBEDDED {
        let item = &registry.products[key];
        return item.auto_apply && (key == registry.default || item.check_when_inactive);
    }
    // An existing official installation has its own policy. Never override
    // a rollback or an explicit opt-out via the compiled fallback.
    config.shell.auto_apply
        && !registry.suppress_development
        && official_key().is_some_and(|key| !registry.products.contains_key(&key))
}

/// All fields describe the same registry revision, even during an update.
pub fn update_report(paths: &Paths, config: &Config) -> Result<Value> {
    let registry = store::Registry::read(paths)?;
    let key = &registry.default;
    let selected = registry.products.get(key).map(|p| &p.releases[0]);
    let preview = development_files(paths, config, &registry);
    let development_error = preview.as_ref().err().map(ToString::to_string);
    let active = preview
        .ok()
        .flatten()
        .map(|(status, _)| status)
        .or_else(|| healthy_default(paths, &registry))
        .unwrap_or_else(embedded_status);
    let launch = if !config.server.dashboard {
        "node_only"
    } else if active.source == ShellSource::Directory {
        "development"
    } else if selected.is_some() && active.source == ShellSource::Embedded {
        "recovery"
    } else {
        "default"
    };
    let channel = Channel::for_product(&registry, config, key).ok();
    let reason = blocked(&registry, config, key);
    Ok(json!({
        "revision": registry.revision, "bundle_schema": BUNDLE_SCHEMA,
        "default": key, "generation": update_generation(&registry, key)?,
        "configured_version": selected.map_or(embedded_version(), |r| r.manifest.version.as_str()),
        "launch": launch,
        "development_error": development_error,
        "active": active.to_json(),
        "product": selected.map(|release| &release.manifest.product),
        "update": update_status_for(paths, &registry, key),
        "config": {
            "auto_check": config.shell.auto_check && reason.is_none(),
            "auto_apply": auto_apply(&registry, config, key),
            "repository": channel.as_ref().map_or("", |c| &c.repository),
            "public_key_configured": channel.is_some(),
            "blocked": reason,
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    mod feeds;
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
        serve_bytes(
            routes
                .into_iter()
                .map(|(path, data)| (path, data.into_bytes()))
                .collect(),
        )
        .await
    }

    async fn serve_bytes(routes: Vec<(&'static str, Vec<u8>)>) -> String {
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
    #[ignore = "requires pinned Minisign 2 CLI"]
    fn minisign2_shell_checks_exact_publisher_and_version() {
        let manifest = read_manifest(bundle("0.2.0", "new", PAGE).path()).unwrap();
        let raw = serde_json::to_vec(&manifest).unwrap();
        let version = Version::new(0, 2, 0);
        let (key, signature) = crate::update::minisign2_fixture(&raw, "shell version:0.2.0");
        assert_eq!(
            verify_signed(&key, &raw, &signature, &version).unwrap(),
            manifest
        );
        assert!(verify_signed(&key, &raw, &signature, &Version::new(0, 2, 1)).is_err());
        assert!(
            verify_signed(
                &public_key_base64(&SigningKey::from_bytes(&[5; 32])),
                &raw,
                &signature,
                &version
            )
            .is_err()
        );
    }

    #[test]
    fn the_official_release_key_is_embedded() {
        assert!(!shell_public_key(&Config::default()).is_empty());
    }

    #[tokio::test]
    async fn newest_compatible_skips_a_newer_incompatible_release() {
        let key = SigningKey::from_bytes(&[9u8; 32]);
        let mut newer = read_manifest(bundle("0.2.0", "new", PAGE).path()).unwrap();
        newer.api_min = "2".into();
        newer.api_max = "3".into();
        let newer_manifest = serde_json::to_string(&newer).unwrap();
        let older_manifest =
            serde_json::to_string(&read_manifest(bundle("0.1.0", "old", PAGE).path()).unwrap())
                .unwrap();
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

        let client = reqwest::Client::new();
        let selected = newest_compatible(&client, "test", &public_key_base64(&key), &releases)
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
        let error = newest_compatible(
            &reqwest::Client::new(),
            "test",
            &public_key_base64(&key),
            &releases,
        )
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
        let error = newest_compatible(
            &reqwest::Client::new(),
            "test",
            &public_key_base64(&other),
            &releases,
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("signature did not verify"));
    }

    #[test]
    fn api_ranges_cover_the_current_major() {
        assert!(!api_compatible("1", "1"));
        assert!(api_compatible("1.1", "1.1"));
        assert!(api_compatible("1", "2"));
        assert!(!api_compatible("0", "1"));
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
        let dir = bundle("1.2.3", "ok", PAGE);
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

    fn bundle(version: &str, script: &str, index: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let web = dir.path().join("web");
        std::fs::create_dir_all(web.join("js")).unwrap();
        std::fs::write(web.join("index.html"), index).unwrap();
        std::fs::write(web.join("js/main.js"), script).unwrap();
        let files = package::collect(&web, false).unwrap();
        let manifest = json!({
            "schema": BUNDLE_SCHEMA, "version": version,
            "product": package::Product::core("test", "Test"), "entry": "index.html",
            "assets": package::inventory(&files),
            "api_min": API_MIN, "api_max": API_VERSION,
            "tree_sha256": package::digest(&files)
        });
        std::fs::write(dir.path().join("manifest.json"), manifest.to_string()).unwrap();
        dir
    }

    #[test]
    fn static_feed_resolves_only_stable_versions_under_the_approved_directory() {
        let url = "https://example.org/releases/";
        validate_source(url).unwrap();
        for invalid in [
            "http://example.org/",
            "https://example.org/releases",
            "https://user@example.org/",
            "a/../b",
            "org/repo?fork",
        ] {
            assert!(validate_source(invalid).is_err());
        }
        let feed = static_releases(url, br#"{"versions":["0.2.0","0.9.0-rc.1","0.3.0"]}"#).unwrap();
        assert_eq!(feed.len(), 2);
        assert_eq!(
            feed[0].assets[UPDATE_MANIFEST],
            "https://example.org/releases/shell-v0.3.0/ORQELLA_SHELL_V2.json"
        );
        assert!(static_releases(url, br#"{"versions":["0.2.0","0.2.0"]}"#).is_err());
    }

    // Keep HTTPS source admission intact. Substitute only the download URLs
    // after discovery; every byte goes through the normal verifier and store.
    async fn signed_candidate(
        client: &reqwest::Client,
        signer: &SigningKey,
        version: &str,
        content: &str,
        damaged: bool,
    ) -> Candidate {
        let source = bundle(version, content, PAGE);
        let metadata = std::fs::read(source.path().join("manifest.json")).unwrap();
        let signature = sign_manifest(&metadata, signer, &format!("version:{version}"));
        let archive = tar_gz(&[
            ("manifest.json", &metadata),
            ("web/index.html", PAGE.as_bytes()),
            (
                "web/js/main.js",
                if damaged { b"bad" } else { content.as_bytes() },
            ),
        ]);
        let checksum = hex::encode(Sha256::digest(&archive));
        let base = serve_bytes(vec![
            ("/manifest", metadata),
            ("/signature", signature.into_bytes()),
            ("/archive", archive),
            ("/checksum", checksum.into_bytes()),
        ])
        .await;
        let version = Version::parse(version).unwrap();
        let release = RemoteRelease {
            tag: format!("shell-v{version}"),
            assets: HashMap::from([
                (UPDATE_MANIFEST.into(), format!("{base}/manifest")),
                (UPDATE_SIGNATURE.into(), format!("{base}/signature")),
                (archive_name(&version), format!("{base}/archive")),
                (checksum_name(&version), format!("{base}/checksum")),
            ]),
            version,
        };
        newest_compatible(client, "test", &public_key_base64(signer), &[release])
            .await
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn signed_updates_remain_bound_to_the_reviewed_installation_and_pause_on_rollback() {
        use store::{Change, Registry};
        let home = tempfile::tempdir().unwrap();
        let paths = test_paths(home.path());
        paths.ensure().unwrap();
        let signer = SigningKey::from_bytes(&[11u8; 32]);
        let channel = Channel {
            product: "test".into(),
            repository: "org/test".into(),
            key: public_key_base64(&signer),
        };
        let key = channel.target();
        let client = reqwest::Client::new();
        let first = signed_candidate(&client, &signer, "1.0.0", "first", false).await;
        publish_remote(
            &client,
            &paths,
            first.release,
            first.manifest,
            store::Publication {
                origin: channel.origin(),
                activate: false,
                expected: Some(uuid::Uuid::nil()),
                proof: Some(first.proof),
                renew: true,
                repair: None,
            },
        )
        .await
        .unwrap();
        let original = Registry::read(&paths).unwrap();
        let generation = original.active(&key).unwrap().generation;
        let install =
            |state, candidate| apply_candidate(&client, &paths, state, &key, &channel, candidate);
        let next = || signed_candidate(&client, &signer, "2.0.0", "second", false);
        let damaged = signed_candidate(&client, &signer, "2.0.0", "second", true).await;
        assert!(install(&original, damaged).await.is_err());
        let reused = signed_candidate(&client, &signer, "1.0.0", "replaced", false).await;
        assert!(install(&original, reused).await.is_err());
        let pinned = store::change(
            &paths,
            original.revision,
            Change::Pin {
                key: key.clone(),
                enabled: true,
            },
        )
        .unwrap();
        assert!(install(&original, next().await).await.is_err());
        assert!(install(&pinned, next().await).await.is_err());
        let available = store::change(
            &paths,
            pinned.revision,
            Change::Pin {
                key: key.clone(),
                enabled: false,
            },
        )
        .unwrap();
        install(&available, next().await).await.unwrap();
        let updated = Registry::read(&paths).unwrap();
        assert_eq!(updated.default, store::EMBEDDED);
        assert!(read_update_status(&paths).latest.is_none());
        assert_eq!(
            update_status_for(&paths, &updated, &key).latest.as_deref(),
            Some("2.0.0")
        );
        assert!(install(&updated, next().await).await.is_err());
        let selected = store::change(
            &paths,
            updated.revision,
            Change::Select { key: key.clone() },
        )
        .unwrap();
        let automatic = store::change(
            &paths,
            selected.revision,
            Change::AutoApply {
                key: key.clone(),
                enabled: true,
            },
        )
        .unwrap();
        assert!(auto_apply(&automatic, &Config::default(), &key));
        let rolled = store::change(
            &paths,
            automatic.revision,
            Change::Rollback {
                key: key.clone(),
                generation,
            },
        )
        .unwrap();
        assert!(!auto_apply(&rolled, &Config::default(), &key));
        assert!(read_update_status(&paths).latest.is_none());
        assert!(channel.newer(&rolled, &next().await, false).unwrap());
        let config = Config {
            machine_id: "reviewed".into(),
            ..Config::default()
        };
        let digest = hex::encode(Sha256::digest(next().await.proof.metadata.as_bytes()));
        let review = default_review(&rolled, &config, &channel, &digest).unwrap();
        write_update_status(
            &paths,
            &rolled,
            &key,
            &ShellUpdateStatus {
                update_available: true,
                latest: Some("2.0.0".into()),
                manifest_sha256: Some(digest.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        for wrong in [
            default_review(
                &rolled,
                &Config {
                    machine_id: "other".into(),
                    ..config.clone()
                },
                &channel,
                &digest,
            )
            .unwrap(),
            default_review(&rolled, &config, &channel, &"0".repeat(64)).unwrap(),
            default_review(&automatic, &config, &channel, &digest).unwrap(),
        ] {
            assert_ne!(review, wrong);
            let skipped = update_default(&FeedClients::new().unwrap(), &config, &paths, &wrong)
                .await
                .unwrap();
            assert_eq!(skipped["reason"], "review_changed");
            assert_eq!(Registry::read(&paths).unwrap().revision, rolled.revision);
        }
        install(&rolled, next().await).await.unwrap();
        let manual = Registry::read(&paths).unwrap();
        assert!(!auto_apply(&manual, &Config::default(), &key));
        assert_eq!(manual.active(&key).unwrap().manifest.version, "2.0.0");
        assert_eq!(manual.products[&key].releases.len(), 2);
        assert_eq!(manual.products[&key].releases[1].generation, generation);
        assert!(!store::directory(&paths, updated.active(&key).unwrap().generation).exists());
        let resumed = store::change(
            &paths,
            manual.revision,
            Change::AutoApply {
                key: key.clone(),
                enabled: true,
            },
        )
        .unwrap();
        assert!(auto_apply(&resumed, &Config::default(), &key));
        let report = update_report(&paths, &Config::default()).unwrap();
        assert_eq!(report["config"]["repository"], "org/test");
        assert_eq!(report["config"]["auto_apply"], true);
        let revoked = store::change(
            &paths,
            resumed.revision,
            Change::Revoke { key: key.clone() },
        )
        .unwrap();
        assert!(install(&revoked, next().await).await.is_err());
    }

    #[test]
    fn connect_requires_release_scoped_evidence_and_the_manifest_signature() {
        use store::{Origin, Registry};
        let home = tempfile::tempdir().unwrap();
        let paths = test_paths(home.path());
        paths.ensure().unwrap();
        let source = bundle("1.2.3", "demo", PAGE);
        let mut manifest = read_manifest(source.path()).unwrap();
        manifest.product.clients.push("connect".into());
        manifest
            .product
            .profiles
            .push("connect-shared-origin".into());
        let metadata = serde_json::to_string_pretty(&manifest).unwrap();
        let signer = SigningKey::from_bytes(&[9; 32]);
        let origin = Origin::Publisher {
            key: public_key_base64(&signer),
            repository: "org/test".into(),
        };
        let proof = |metadata: String| store::Proof {
            signature: sign_manifest(metadata.as_bytes(), &signer, "shell version:1.2.3"),
            metadata,
        };
        let original = proof(metadata);
        original.verify(&origin, &manifest).unwrap();
        assert!(!manifest.connect_attested());
        manifest.connect_report = Some(package::ConnectReport {
            suite: 1,
            product_id: "test".into(),
            version: "1.2.3".into(),
            tree_sha256: manifest.tree_sha256.clone(),
            status: "passed".into(),
            checks: ["startup", "tab-binding", "recovery", "reconnect"]
                .map(String::from)
                .to_vec(),
        });
        assert!(manifest.connect_attested());
        assert!(original.verify(&origin, &manifest).is_err());
        for field in [
            "suite",
            "tree",
            "version",
            "id",
            "status",
            "missing",
            "duplicate",
            "client",
            "profile",
        ] {
            let mut other = manifest.clone();
            let report = other.connect_report.as_mut().unwrap();
            match field {
                "suite" => report.suite += 1,
                "tree" => report.tree_sha256 = "0".repeat(64),
                "version" => report.version = "1.2.2".into(),
                "id" => report.product_id = "other".into(),
                "status" => report.status = "failed".into(),
                "missing" => report.checks.truncate(3),
                "duplicate" => report.checks[1] = "startup".into(),
                "client" => other.product.clients.truncate(1),
                _ => other.product.profiles.truncate(1),
            }
            other.validate().unwrap();
            assert!(other.supported());
            assert!(!other.connect_attested(), "{field}");
        }
        let key = origin.identity("test");
        let files = package::collect(&source.path().join("web"), false).unwrap();
        store::install(
            &paths,
            &manifest,
            files.clone(),
            store::Publication {
                origin: origin.clone(),
                activate: true,
                expected: Some(Registry::read(&paths).unwrap().revision),
                proof: Some(proof(serde_json::to_string(&manifest).unwrap())),
                renew: true,
                repair: None,
            },
        )
        .unwrap();
        let state = Registry::read(&paths).unwrap();
        assert!(product_index(&paths, &key, true, Some(state.revision), None).is_ok());
        let generation = state.active(&key).unwrap().generation;
        let confirmed = store::change(
            &paths,
            state.revision,
            store::Change::Confirm {
                key: key.clone(),
                generation,
            },
        )
        .unwrap();
        // A valid signature over an unchanged tree with a new version does
        // not carry forward the previous generation's Connect qualification.
        manifest.version = "1.2.4".into();
        let metadata = serde_json::to_string(&manifest).unwrap();
        store::install(
            &paths,
            &manifest,
            files,
            store::Publication {
                origin,
                activate: true,
                expected: Some(confirmed.revision),
                proof: Some(store::Proof {
                    signature: sign_manifest(metadata.as_bytes(), &signer, "shell version:1.2.4"),
                    metadata,
                }),
                renew: false,
                repair: None,
            },
        )
        .unwrap();
        let updated = Registry::read(&paths).unwrap();
        assert!(product_index(&paths, &key, false, Some(updated.revision), None).is_ok());
        assert!(product_index(&paths, &key, true, Some(updated.revision), None).is_err());
        assert!(
            product_index(&paths, &key, true, Some(updated.revision), Some(generation)).is_ok()
        );
        let state = store::change(
            &paths,
            updated.revision,
            store::Change::Rollback {
                key: key.clone(),
                generation,
            },
        )
        .unwrap();
        assert!(product_index(&paths, &key, true, Some(state.revision), None).is_ok());
        let directory = store::directory(&paths, generation);
        std::fs::write(
            directory.join("proof.json"),
            serde_json::to_vec(&original).unwrap(),
        )
        .unwrap();
        assert!(product_index(&paths, &key, true, Some(state.revision), None).is_err());
    }

    #[test]
    fn unsigned_connect_review_is_explicit_on_install_and_fresh_restore() {
        use crate::backup::{create_backup, restore_backup};
        use store::{Change, Registry};
        let home = tempfile::tempdir().unwrap();
        let paths = test_paths(home.path());
        paths.ensure().unwrap();
        std::fs::write(&paths.config_file, "config_version = 3\n").unwrap();
        let source = bundle("1.0.0", "demo", PAGE);
        let mut manifest = read_manifest(source.path()).unwrap();
        manifest.product.clients.push("connect".into());
        manifest
            .product
            .profiles
            .push("connect-shared-origin".into());
        let tree = manifest.tree_sha256.clone();
        manifest.connect_report = Some(package::ConnectReport {
            suite: 1,
            product_id: "test".into(),
            version: "1.0.0".into(),
            tree_sha256: tree.clone(),
            status: "passed".into(),
            checks: ["startup", "tab-binding", "recovery", "reconnect"]
                .map(String::from)
                .to_vec(),
        });
        std::fs::write(
            source.path().join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let install = |digest, reviewed| {
            package::install_local(&paths, source.path(), None, digest, true, reviewed)
        };
        let preview = install(None, None).unwrap();
        assert!(install(Some(&preview.digest), None).is_err());
        let wrong_tree = "0".repeat(64);
        assert!(install(Some(&preview.digest), Some(&wrong_tree)).is_err());
        install(Some(&preview.digest), Some(&tree)).unwrap();
        let state = Registry::read(&paths).unwrap();
        let key = state.default.clone();
        let generation = state.active(&key).unwrap().generation;
        let backup = home.path().join("unsigned.zip");
        create_backup(&paths, &backup).unwrap();
        let fresh = tempfile::tempdir().unwrap();
        let target = test_paths(fresh.path());
        target.ensure().unwrap();
        restore_backup(&target, &backup).unwrap();
        let restored = Registry::read(&target).unwrap();
        assert!(product_index(&target, &key, true, Some(restored.revision), None).is_err());
        let approve = |reviewed_connect| {
            store::change(
                &target,
                restored.revision,
                Change::Approve {
                    key: key.clone(),
                    generation,
                    reviewed_connect,
                },
            )
        };
        assert!(approve(None).is_err());
        assert!(approve(Some("0".repeat(64))).is_err());
        let approved = approve(Some(tree)).unwrap();
        assert!(product_index(&target, &key, true, Some(approved.revision), None).is_ok());
    }

    #[test]
    fn signed_bindings_coexist_and_restore_requires_destination_trust() {
        use crate::backup::{create_backup, restore_backup};
        use store::{Change, Origin, Registry};
        let home = tempfile::tempdir().unwrap();
        let paths = test_paths(home.path());
        paths.ensure().unwrap();
        std::fs::write(
            &paths.config_file,
            "config_version = 3\n[server]\nweb_dir = 'preview'\n[shell]\nauto_apply = true\nrepository = 'other/shell'\n[update]\npublic_key = 'other-key'\n",
        )
        .unwrap();
        let source = bundle("1.2.3", "demo", PAGE);
        let manifest = read_manifest(source.path()).unwrap();
        let files = package::collect(&source.path().join("web"), false).unwrap();
        let metadata = serde_json::to_string_pretty(&manifest).unwrap();
        let mut keys = Vec::new();
        for seed in [5, 7] {
            let signer = SigningKey::from_bytes(&[seed; 32]);
            let origin = Origin::Publisher {
                key: public_key_base64(&signer),
                repository: "org/test".into(),
            };
            let signature = sign_manifest(metadata.as_bytes(), &signer, "shell version:1.2.3");
            keys.push(origin.identity("test"));
            let publication = store::Publication {
                origin,
                activate: seed == 5,
                expected: Some(Registry::read(&paths).unwrap().revision),
                proof: Some(store::Proof {
                    metadata: metadata.clone(),
                    signature,
                }),
                renew: true,
                repair: None,
            };
            store::install(&paths, &manifest, files.clone(), publication).unwrap();
        }
        let original = Registry::read(&paths).unwrap();
        assert_eq!(original.products.len(), 2);
        assert_eq!(original.default, keys[0]);
        let proof = |key: &str| {
            store::directory(&paths, original.active(key).unwrap().generation).join("proof.json")
        };
        let launch = |key: &str| product_index(&paths, key, false, Some(original.revision), None);
        let first_proof = std::fs::read(proof(&keys[0])).unwrap();
        assert!(launch(&keys[0]).is_ok());
        // Even when every file and the product version match, a different
        // installation's signature cannot authorize this launch or selection.
        std::fs::copy(proof(&keys[1]), proof(&keys[0])).unwrap();
        assert!(launch(&keys[0]).is_err());
        assert!(launch(&keys[1]).is_ok());
        assert!(
            store::change(
                &paths,
                original.revision,
                Change::Select {
                    key: keys[0].clone()
                },
            )
            .is_err()
        );
        std::fs::write(proof(&keys[0]), first_proof).unwrap();
        assert!(launch(&keys[0]).is_ok());
        let backup = home.path().join("signed.zip");
        create_backup(&paths, &backup).unwrap();
        // Rebuild valid ZIPs (including CRCs) so the shell checks themselves
        // must catch each change, including a same-size script substitution.
        use std::io::{Read, Write};
        let damaged = home.path().join("damaged.zip");
        for fault in [
            "proof.json",
            "manifest.json",
            "web/js/main.js",
            "missing",
            "extra",
            "collision",
        ] {
            let mut source_zip =
                zip::ZipArchive::new(std::fs::File::open(&backup).unwrap()).unwrap();
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&damaged).unwrap());
            let generation = original.active(&keys[0]).unwrap().generation.to_string();
            let other = original.active(&keys[1]).unwrap().generation.to_string();
            let options = zip::write::SimpleFileOptions::default();
            for i in 0..source_zip.len() {
                let mut entry = source_zip.by_index(i).unwrap();
                let mut name = entry.name().unwrap().to_string();
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes).unwrap();
                if name.ends_with("web/index.html") && fault == "missing" {
                    continue;
                }
                if fault == "collision" {
                    let swap = |s: &str| {
                        s.replace(&generation, "TEMP-ID")
                            .replace(&other, &generation)
                            .replace("TEMP-ID", &other)
                    };
                    name = swap(&name);
                    if name == "shell/registry-v2.json" {
                        bytes = swap(std::str::from_utf8(&bytes).unwrap()).into_bytes();
                    }
                } else if name.ends_with(fault) {
                    match fault {
                        "web/js/main.js" => bytes[0] ^= 1,
                        "proof.json" => {
                            let mut proof: store::Proof = serde_json::from_slice(&bytes).unwrap();
                            proof.signature = sign_manifest(
                                metadata.as_bytes(),
                                &SigningKey::from_bytes(&[17; 32]),
                                "shell version:1.2.3",
                            );
                            bytes = serde_json::to_vec(&proof).unwrap();
                        }
                        "manifest.json" => bytes = metadata.replace("1.2.3", "1.2.4").into_bytes(),
                        _ => unreachable!(),
                    }
                }
                writer.start_file(name, options).unwrap();
                writer.write_all(&bytes).unwrap();
            }
            if fault == "extra" {
                writer
                    .start_file(
                        format!("shell/generations/{generation}/web/extra.js"),
                        options,
                    )
                    .unwrap();
                writer.write_all(b"extra").unwrap();
            }
            writer.finish().unwrap();
            // A collision with a *destination* ID can only be detected at merge.
            assert_eq!(
                crate::backup::inspect_backup(&damaged).is_ok(),
                fault == "collision",
                "{fault}"
            );
            let error = restore_backup(&paths, &damaged).unwrap_err();
            if fault == "collision" {
                assert!(
                    error.to_string().contains("reuses a destination"),
                    "{error:#}"
                );
            }
            assert_eq!(Registry::read(&paths).unwrap().revision, original.revision);
            assert!(
                std::fs::read_to_string(&paths.config_file)
                    .unwrap()
                    .contains("preview")
            );
        }
        store::change(
            &paths,
            original.revision,
            Change::Revoke {
                key: keys[0].clone(),
            },
        )
        .unwrap();
        restore_backup(&paths, &backup).unwrap();
        let restored = Registry::read(&paths).unwrap();
        assert_eq!(restored.default, store::EMBEDDED);
        assert!(restored.active(&keys[0]).is_err());
        assert!(restored.active(&keys[1]).is_ok());
        let fresh = tempfile::tempdir().unwrap();
        let target = test_paths(fresh.path());
        target.ensure().unwrap();
        restore_backup(&target, &backup).unwrap();
        let config: Config =
            toml::from_str(&std::fs::read_to_string(&target.config_file).unwrap()).unwrap();
        assert!(config.server.web_dir.is_none());
        assert!(!config.shell.auto_apply);
        assert_eq!(config.shell.repository, Config::default().shell.repository);
        assert!(config.update.public_key.is_empty());
        let clean = Registry::read(&target).unwrap();
        assert!(clean.products.values().all(|p| p.revoked));
        let generation = clean.products[&keys[1]].releases[0].generation;
        std::fs::write(
            store::directory(&target, generation).join("proof.json"),
            "{}",
        )
        .unwrap();
        assert!(
            store::change(
                &target,
                clean.revision,
                Change::Approve {
                    key: keys[1].clone(),
                    generation,
                    reviewed_connect: None,
                }
            )
            .is_err()
        );
    }

    #[test]
    fn restore_preserves_pins_and_protected_copies_without_granting_local_trust() {
        use crate::backup::{create_backup, restore_backup};
        use store::{Change, Registry};
        let home = tempfile::tempdir().unwrap();
        let paths = test_paths(home.path());
        paths.ensure().unwrap();
        std::fs::write(&paths.config_file, "config_version = 3\n").unwrap();
        let empty = home.path().join("before.zip");
        create_backup(&paths, &empty).unwrap();
        let install =
            |version| install_bundle_dir(&paths, bundle(version, version, PAGE).path()).unwrap();
        install("1.0.0");
        let state = Registry::read(&paths).unwrap();
        let key = state.default.clone();
        let good = state.active(&key).unwrap().generation;
        store::change(
            &paths,
            state.revision,
            Change::Confirm {
                key: key.clone(),
                generation: good,
            },
        )
        .unwrap();
        for version in ["2.0.0", "3.0.0", "4.0.0", "5.0.0"] {
            install(version);
        }
        let latest = Registry::read(&paths).unwrap();
        let pinned = store::change(
            &paths,
            latest.revision,
            Change::Pin {
                key: key.clone(),
                enabled: true,
            },
        )
        .unwrap();
        std::fs::write(
            &paths.config_file,
            "config_version = 3\n[shell]\nauto_check = false\n",
        )
        .unwrap();
        let report = restore_backup(&paths, &empty).unwrap();
        assert!(
            report
                .shell_notes
                .iter()
                .any(|line| line.contains("(pinned)"))
        );
        let restored = Registry::read(&paths).unwrap();
        assert_eq!(restored.default, key);
        assert_eq!(
            restored.products[&key].approval,
            pinned.products[&key].approval
        );
        assert!(restored.products[&key].pinned);
        let config: Config =
            toml::from_str(&std::fs::read_to_string(&paths.config_file).unwrap()).unwrap();
        assert!(!config.shell.auto_check);

        let other = test_paths(&home.path().join("other"));
        other.ensure().unwrap();
        std::fs::write(&other.config_file, "config_version = 3\n").unwrap();
        for version in ["2.0.0", "3.0.0", "4.0.0", "6.0.0"] {
            install_bundle_dir(&other, bundle(version, version, PAGE).path()).unwrap();
        }
        let other_backup = home.path().join("other.zip");
        create_backup(&other, &other_backup).unwrap();
        restore_backup(&paths, &other_backup).unwrap();
        let merged = Registry::read(&paths).unwrap();
        let item = &merged.products[&key];
        assert_eq!(item.releases.len(), 4);
        assert!(item.pinned);
        assert_eq!(item.releases[0].manifest.version, "5.0.0");
        assert_eq!(item.releases[1].manifest.version, "6.0.0");
        assert!(!item.releases[1].approved);
        assert_eq!(item.known_good, Some(good));
        assert_eq!(
            std::fs::read_dir(paths.shell_dir().join("generations"))
                .unwrap()
                .count(),
            4
        );
        let unpinned = store::change(
            &paths,
            merged.revision,
            Change::Pin {
                key: key.clone(),
                enabled: false,
            },
        )
        .unwrap();
        assert!(
            store::change(
                &paths,
                unpinned.revision,
                Change::Rollback {
                    key: key.clone(),
                    generation: item.releases[1].generation
                }
            )
            .is_err()
        );
        let recovered = store::change(
            &paths,
            unpinned.revision,
            Change::Rollback {
                key: key.clone(),
                generation: good,
            },
        )
        .unwrap();
        assert_eq!(recovered.active(&key).unwrap().manifest.version, "1.0.0");
    }

    #[test]
    fn restore_deduplicates_identical_releases_and_keeps_destination_approval() {
        use store::{Change, Registry};
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(home.path()).unwrap();
        let copy = Paths::from_root(&home.path().join("other")).unwrap();
        let source = bundle("1.0.0", "same", PAGE);
        for target in [&paths, &copy] {
            std::fs::write(&target.config_file, "config_version = 3\n").unwrap();
            install_bundle_dir(target, source.path()).unwrap();
        }
        let initial = Registry::read(&paths).unwrap();
        let key = initial.default.clone();
        let good = initial.active(&key).unwrap().generation;
        store::change(
            &paths,
            initial.revision,
            Change::Confirm {
                key: key.clone(),
                generation: good,
            },
        )
        .unwrap();
        let archive = home.path().join("other.zip");
        crate::backup::create_backup(&copy, &archive).unwrap();
        for _ in 0..2 {
            crate::backup::restore_backup(&paths, &archive).unwrap();
            let restored = Registry::read(&paths).unwrap();
            let item = &restored.products[&key];
            assert_eq!(item.releases.len(), 1);
            assert_eq!(item.known_good, Some(good));
            assert_eq!(item.approval, initial.products[&key].approval);
            assert_eq!(restored.active(&key).unwrap().generation, good);
        }
        install_bundle_dir(&paths, source.path()).unwrap();
        let repaired = Registry::read(&paths).unwrap();
        let replacement = repaired.active(&key).unwrap().generation;
        assert_ne!(replacement, good);
        assert_eq!(repaired.products[&key].known_good, Some(replacement));
        assert_eq!(repaired.products[&key].releases.len(), 1);
    }

    #[test]
    fn interrupted_publication_recovers_only_whole_generations() {
        use store::{Registry, faults::INTERRUPT};
        const STEPS: [&str; 7] = [
            "staged",
            "asset",
            "verified",
            "renamed",
            "before-registry",
            "published",
            "durable",
        ];
        const CHILD: &str = "ORQELLA_TEST_INTERRUPT_PUBLICATION";
        if let Ok(step) = std::env::var(CHILD) {
            let paths = Paths::from_root(Path::new("hub")).unwrap();
            INTERRUPT.set(STEPS.into_iter().find(|s| *s == step).unwrap());
            install_bundle_dir(&paths, Path::new("next")).unwrap();
            panic!("missed publication interrupt");
        }
        for step in STEPS.into_iter().chain(["full", "denied"]) {
            let home = tempfile::tempdir().unwrap();
            let paths = Paths::from_root(&home.path().join("hub")).unwrap();
            for version in ["1.0.0", "2.0.0", "3.0.0"] {
                install_bundle_dir(&paths, bundle(version, version, PAGE).path()).unwrap();
            }
            let initial = Registry::read(&paths).unwrap();
            let next = bundle("4.0.0", "4.0.0", PAGE);
            if matches!(step, "full" | "denied") {
                INTERRUPT.set(step);
                let error = install_bundle_dir(&paths, next.path()).unwrap_err();
                INTERRUPT.set("");
                let expected = if step == "full" {
                    std::io::ErrorKind::StorageFull
                } else {
                    std::io::ErrorKind::PermissionDenied
                };
                assert_eq!(
                    error.downcast_ref::<std::io::Error>().unwrap().kind(),
                    expected
                );
            } else {
                // A subprocess exit skips destructors, including TempDir cleanup.
                std::fs::rename(next.path(), home.path().join("next")).unwrap();
                let result = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "shells::tests::interrupted_publication_recovers_only_whole_generations",
                    ])
                    .current_dir(home.path())
                    .env(CHILD, step)
                    .output()
                    .unwrap();
                assert_eq!(result.status.code(), Some(79), "{step}: {result:?}");
            }
            crate::backup::recover_interrupted_restore(&paths).unwrap();
            let state = Registry::read(&paths).unwrap();
            let committed = matches!(step, "published" | "durable");
            assert_eq!(state.default, initial.default);
            assert_eq!(state.revision != initial.revision, committed);
            assert_eq!(
                resolve(&paths, &Config::default()).version,
                if committed { "4.0.0" } else { "3.0.0" }
            );
            let item = &state.products[&state.default];
            assert_eq!(item.releases.len(), 3);
            assert_eq!(
                std::fs::read_dir(paths.shell_dir().join("generations"))
                    .unwrap()
                    .count(),
                3
            );
            for release in &item.releases {
                store::verify_stored(
                    &store::directory(&paths, release.generation),
                    &item.origin,
                    release,
                )
                .unwrap();
            }
        }
    }

    #[test]
    fn publication_recovery_keeps_committed_and_quarantined_trees() {
        use crate::backup::recover_interrupted_restore;
        use std::fs;
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(home.path()).unwrap();
        install_bundle_dir(&paths, bundle("1.0.0", "working", PAGE).path()).unwrap();
        let root = paths.shell_dir();
        let live = resolve(&paths, &Config::default()).root.unwrap();
        let registry = root.join("registry-v2.json");
        let revision = fs::read(&registry).unwrap();
        let staged = root.join("generations/.stage-partial");
        let orphan = store::directory(&paths, uuid::Uuid::new_v4());
        let draft = registry.with_extension(format!("tmp.{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir(&staged).unwrap();
        fs::write(staged.join("manifest.json"), "{").unwrap();
        fs::create_dir(&orphan).unwrap();
        fs::write(&draft, "not published").unwrap();
        for _ in 0..2 {
            recover_interrupted_restore(&paths).unwrap();
            assert!(!staged.exists() && !orphan.exists() && !draft.exists());
            assert_eq!(fs::read(&registry).unwrap(), revision);
            assert_eq!(fs::read(live.join("js/main.js")).unwrap(), b"working");
        }
        fs::write(&registry, "{").unwrap();
        recover_interrupted_restore(&paths).unwrap();
        assert!(live.is_dir());
        assert_eq!(
            resolve(&paths, &Config::default()).source,
            ShellSource::Embedded
        );
        let reset = store::reset(&paths).unwrap();
        recover_interrupted_restore(&paths).unwrap();
        assert!(!live.exists());
        assert!(reset.check_history().is_err());
        let quarantine = fs::read_dir(paths.data_dir.join("shell-quarantine"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let saved_script = quarantine
            .join(live.strip_prefix(&root).unwrap())
            .join("js/main.js");
        assert_eq!(fs::read(&saved_script).unwrap(), b"working");
        assert_eq!(fs::read(quarantine.join("registry-v2.json")).unwrap(), b"{");
        // Simulate interruption after the rename but before new publication.
        fs::remove_file(&registry).unwrap();
        let interrupted = store::Registry::read(&paths).unwrap();
        assert!(interrupted.check_history().is_err());
        assert!(interrupted.suppress_development && !interrupted.overrides);
        recover_interrupted_restore(&paths).unwrap();
        let recovered = store::Registry::read(&paths).unwrap();
        assert!(!recovered.revision.is_nil());
        assert_ne!(recovered.revision, reset.revision);
        assert!(recovered.check_history().is_err());
        assert_eq!(fs::read(&saved_script).unwrap(), b"working");
    }

    #[test]
    fn missing_registry_never_prunes_generations_even_after_an_earlier_reset() {
        use std::fs;
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(home.path()).unwrap();
        let file = paths.shell_dir().join("registry-v2.json");
        for _ in 0..2 {
            install_bundle_dir(&paths, bundle("1.0.0", "working", PAGE).path()).unwrap();
            let live = resolve(&paths, &Config::default()).root.unwrap();
            fs::remove_file(&file).unwrap();
            crate::backup::recover_interrupted_restore(&paths).unwrap();
            assert!(store::Registry::read(&paths).is_err());
            assert_eq!(fs::read(live.join("js/main.js")).unwrap(), b"working");
            let reset = store::reset(&paths).unwrap();
            assert!(reset.check_history().is_err());
            assert!(!live.exists());
        }
        assert_eq!(
            fs::read_dir(paths.data_dir.join("shell-quarantine"))
                .unwrap()
                .count(),
            2
        );
    }

    #[test]
    fn concurrent_installers_and_backup_share_a_single_publication_point() {
        use crate::backup::{create_backup, inspect_backup};
        use store::{Publication, Registry};
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(home.path()).unwrap();
        std::fs::write(&paths.config_file, "config_version = 3\n").unwrap();
        install_bundle_dir(&paths, bundle("1.0.0", "first", PAGE).path()).unwrap();
        let initial = Registry::read(&paths).unwrap();
        let barrier = std::sync::Barrier::new(3);
        let publish = |script| {
            let dir = bundle("2.0.0", script, PAGE);
            let manifest = read_manifest(dir.path()).unwrap();
            let files = package::collect(&dir.path().join("web"), false).unwrap();
            barrier.wait();
            store::install(
                &paths,
                &manifest,
                files,
                Publication::local(false, Some(initial.revision)),
            )
        };
        let backup = home.path().join("race.zip");
        std::thread::scope(|scope| {
            let a = scope.spawn(|| publish("a"));
            let b = scope.spawn(|| publish("b"));
            barrier.wait();
            create_backup(&paths, &backup).unwrap();
            let outcomes = [a.join().unwrap(), b.join().unwrap()];
            assert_eq!(outcomes.iter().filter(|r| r.is_ok()).count(), 1);
            assert!(
                outcomes
                    .into_iter()
                    .find_map(Result::err)
                    .unwrap()
                    .to_string()
                    .contains("selection changed")
            );
        });
        assert!(matches!(
            inspect_backup(&backup).unwrap().shell_releases,
            1 | 2
        ));
        let after = Registry::read(&paths).unwrap();
        assert_eq!(after.default, initial.default);
        assert_eq!(after.products[&after.default].releases.len(), 2);
        assert_eq!(
            after.active(&after.default).unwrap().manifest.version,
            "2.0.0"
        );
        assert_eq!(
            std::fs::read_dir(paths.shell_dir().join("generations"))
                .unwrap()
                .count(),
            2
        );
    }

    #[test]
    fn update_select_remove_and_backup_observe_one_revision() {
        use crate::backup::{create_backup, inspect_backup};
        use store::{Change, Origin, Publication, Registry};
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(home.path()).unwrap();
        std::fs::write(&paths.config_file, "config_version = 3\n").unwrap();
        install_bundle_dir(&paths, bundle("1.0.0", "primary", PAGE).path()).unwrap();
        let initial = Registry::read(&paths).unwrap();
        let primary = initial.default;
        let pinned = store::change(
            &paths,
            initial.revision,
            Change::Pin {
                key: primary.clone(),
                enabled: true,
            },
        )
        .unwrap();
        let alternative = |version| {
            let dir = bundle(version, version, PAGE);
            let mut manifest = read_manifest(dir.path()).unwrap();
            manifest.product.id = "other".into();
            let files = package::collect(&dir.path().join("web"), false).unwrap();
            (manifest, files)
        };
        let key = Origin::Local.identity("other");
        let (first, files) = alternative("1.0.0");
        store::install(
            &paths,
            &first,
            files,
            Publication::local(false, Some(pinned.revision)),
        )
        .unwrap();
        let before = Registry::read(&paths).unwrap();
        let protected = json!(pinned.products[&primary]);
        assert_eq!(before.default, primary);
        assert_eq!(json!(before.products[&primary]), protected);

        let (next, files) = alternative("2.0.0");
        let backup = home.path().join("race.zip");
        let start = std::sync::Barrier::new(4);
        let change = |action| {
            start.wait();
            store::change(&paths, before.revision, action).map(|_| ())
        };
        let results = std::thread::scope(|scope| {
            let update = scope.spawn(|| {
                start.wait();
                store::install(
                    &paths,
                    &next,
                    files,
                    Publication::local(false, Some(before.revision)),
                )
            });
            let select = scope.spawn(|| change(Change::Select { key: key.clone() }));
            let remove = scope.spawn(|| change(Change::Remove { key: key.clone() }));
            start.wait();
            create_backup(&paths, &backup).unwrap();
            [update, select, remove].map(|task| task.join().unwrap())
        });
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        for error in results.iter().filter_map(|r| r.as_ref().err()) {
            assert!(error.is::<store::StaleRevision>(), "{error}");
        }
        let [update, select, remove] = results;
        let after = Registry::read(&paths).unwrap();
        assert_eq!(json!(after.products[&primary]), protected);
        assert_eq!(&after.default, if select.is_ok() { &key } else { &primary });
        if remove.is_ok() {
            assert!(!after.products.contains_key(&key));
        } else {
            let expected = if update.is_ok() { next } else { first };
            assert_eq!(after.active(&key).unwrap().manifest, expected);
        }
        // An archive may precede or follow the winner, but must contain
        // exactly that snapshot's registry and all its verified generations.
        inspect_backup(&backup).unwrap();
        let mut zip = zip::ZipArchive::new(std::fs::File::open(backup).unwrap()).unwrap();
        let archived: Value =
            serde_json::from_reader(zip.by_name("shell/registry-v2.json").unwrap()).unwrap();
        assert!(archived == json!(before) || archived == json!(after));
    }

    #[test]
    fn rollback_protects_known_good_and_prunes_only_after_publication() {
        use store::{Change, Registry};
        let home = tempfile::tempdir().unwrap();
        let paths = test_paths(home.path());
        let install = |version| install_bundle_dir(&paths, bundle(version, version, PAGE).path());
        install("1.0.0").unwrap();
        let first = Registry::read(&paths).unwrap();
        let key = first.default.clone();
        let generation = first.active(&key).unwrap().generation;
        store::change(
            &paths,
            first.revision,
            Change::Confirm {
                key: key.clone(),
                generation,
            },
        )
        .unwrap();
        for version in ["1.1.0", "1.2.0", "1.3.0", "1.4.0"] {
            install(version).unwrap();
        }
        assert_eq!(
            std::fs::read_dir(paths.shell_dir().join("generations"))
                .unwrap()
                .count(),
            4
        );
        assert!(install("1.0.0").is_err());
        let latest = Registry::read(&paths).unwrap();
        let reverted = store::change(
            &paths,
            latest.revision,
            Change::Rollback {
                key: key.clone(),
                generation,
            },
        )
        .unwrap();
        assert_eq!(reverted.active(&key).unwrap().manifest.version, "1.0.0");
        store::change(
            &paths,
            reverted.revision,
            Change::Pin { key, enabled: true },
        )
        .unwrap();
        assert!(install("1.5.0").is_err());
    }

    #[test]
    fn legacy_import_requires_verified_staging_and_new_approval() {
        let home = tempfile::tempdir().unwrap();
        let paths = test_paths(home.path());
        let generation = uuid::Uuid::new_v4();
        let old = paths
            .shell_dir()
            .join(format!("bundles/1.0.0~{generation}"));
        let web = old.join("web");
        std::fs::create_dir_all(&web).unwrap();
        std::fs::write(web.join("theme.css"), "old").unwrap();
        std::fs::write(web.join("index.html"), "<link href='/assets/theme.css'>").unwrap();
        let metadata = json!({ "schema": 1, "version": "1.0.0", "api_min": "1.1", "api_max": "1.1",
            "tree_sha256": crate::modules::signing::digest_tree(&web).unwrap() });
        std::fs::write(old.join("manifest.json"), metadata.to_string()).unwrap();
        std::fs::write(
            paths.shell_dir().join("current.json"),
            json!({"version":"1.0.0","generation":generation}).to_string(),
        )
        .unwrap();
        assert_eq!(package::legacy_current(&paths).unwrap(), old);
        assert!(read_manifest(&old).is_err());
        let import = |approval| {
            package::install_local(&paths, &old, Some(("demo", "Demo")), approval, false, None)
        };
        let review = import(None).unwrap();
        assert!(!review.installed);
        assert!(store::Registry::read(&paths).unwrap().products.is_empty());
        let approval = review.digest.as_str();
        assert!(
            package::install_local(
                &paths,
                &old,
                Some(("demo", "Demo")),
                Some(approval),
                true,
                None
            )
            .is_err()
        );
        std::fs::write(web.join("theme.css"), "changed").unwrap();
        assert!(import(Some(approval)).is_err());
        std::fs::write(web.join("theme.css"), "old").unwrap();
        let imported = import(Some(approval)).unwrap();
        assert!(imported.installed);
        assert_eq!(imported.manifest.assets.len(), 1);
        assert!(import(Some(approval)).is_err());
        let review = import(None).unwrap();
        let second = import(Some(&review.digest)).unwrap();
        assert_eq!(second.manifest, imported.manifest);
        let key = store::Origin::Local.identity("demo");
        let current = store::Registry::read(&paths).unwrap();
        let selected = store::change(
            &paths,
            current.revision,
            store::Change::Select { key: key.clone() },
        )
        .unwrap();
        assert!(selected.active(&key).is_ok());
        let reset = store::reset(&paths).unwrap();
        let removed = store::change(&paths, reset.revision, store::Change::Remove { key }).unwrap();
        assert!(removed.products.is_empty());
        assert_eq!(package::legacy_current(&paths).unwrap(), old);
        assert_eq!(
            std::fs::read_to_string(web.join("theme.css")).unwrap(),
            "old"
        );
        assert_eq!(
            resolve(&paths, &Config::default()).source,
            ShellSource::Embedded
        );
    }

    #[test]
    fn schema_two_reproduces_archives_and_binds_public_build_inputs() {
        use std::fs;
        let home = tempfile::tempdir().unwrap();
        let build = |folder: &str, reversed: bool| {
            let root = home.path().join(folder);
            let web = root.join("web");
            fs::create_dir_all(&web).unwrap();
            let spec = json!({
                "product": package::Product::core("org.example.demo", "Demo"),
                "version": "1.2.3", "api_min": "1", "api_max": "1.1",
                "build": { "builder": "Example", "revision": "a".repeat(40), "kit": "0.1.0" }
            });
            fs::write(root.join("shell.json"), spec.to_string()).unwrap();
            let mut files = [("index.html", "OK"), ("雪 +.js", "x")];
            if reversed {
                files.reverse();
            }
            for (file, text) in files {
                fs::write(web.join(file), text).unwrap();
                if reversed {
                    fs::File::options()
                        .write(true)
                        .open(web.join(file))
                        .unwrap()
                        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000))
                        .unwrap();
                }
            }
            let dist = root.join("dist");
            let manifest = package::build(&root, Some(&dist)).unwrap();
            assert_eq!(
                manifest.tree_sha256,
                "21c2e37a163e3837f9908d60550862251dde88de83aa38e8a6a34eee9891c71e"
            );
            let archive = dist.join("orqella-shell-1.2.3.tar.gz");
            assert_eq!(package::verify(&archive).unwrap(), manifest);
            (fs::read(archive).unwrap(), manifest)
        };
        let (bytes, manifest) = build("first", false);
        // Share a byte-for-byte archive vector across native CI runners,
        // not just two builds on the same filesystem.
        assert_eq!(
            hex::encode(Sha256::digest(&bytes)),
            "ca6d2fe632d0f63f3c4a9f539c85ef090a0a8664f51171c55154beb1f7626942"
        );
        assert_eq!(build("second location", true), (bytes, manifest.clone()));
        let encoded = serde_json::to_vec(&manifest).unwrap();
        let key = SigningKey::from_bytes(&[7; 32]);
        let signature = sign_manifest(&encoded, &key, "version:1.2.3");
        let verify = |bytes: &[u8]| {
            verify_signed(
                &public_key_base64(&key),
                bytes,
                signature.as_bytes(),
                &Version::new(1, 2, 3),
            )
        };
        assert_eq!(verify(&encoded).unwrap(), manifest);
        let mut other = manifest.clone();
        other.build.as_mut().unwrap().builder = "Different".into();
        assert!(verify(&serde_json::to_vec(&other).unwrap()).is_err());
        let text = String::from_utf8(encoded).unwrap();
        for field in [
            r#""schema":2"#,
            r#""build":null"#,
            r#""requires":["unknown"]"#,
        ] {
            let bad = format!("{{{field},{}", &text[1..]);
            assert!(serde_json::from_str::<ShellManifest>(&bad).is_err());
        }
    }

    #[test]
    fn empty_oversized_and_linked_builds_are_not_publishable() {
        use std::fs;
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("example");
        package::init(&project, "example", "Example").unwrap();
        let web = project.join("web");
        let inspect = || package::build(&project, None);
        fs::write(web.join("index.html"), "  ").unwrap();
        assert!(inspect().is_err());
        fs::write(web.join("index.html"), "OK").unwrap();
        let huge = web.join("huge.bin");
        fs::File::create(&huge)
            .unwrap()
            .set_len(16 * 1024 * 1024 + 1)
            .unwrap();
        assert!(inspect().is_err());
        fs::remove_file(&huge).unwrap();
        let mut manifest = inspect().unwrap();
        manifest.assets.extend((0..1024).map(|i| package::Asset {
            path: format!("z{i:04}"),
            size: 1,
            sha256: "a".repeat(64),
        }));
        assert!(manifest.validate().is_err());
        manifest.assets.truncate(3);
        for asset in &mut manifest.assets {
            asset.size = 16 * 1024 * 1024;
        }
        assert!(manifest.validate().is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(project.join("shell.json"), web.join("leak")).unwrap();
            assert!(inspect().is_err());
        }
    }

    #[test]
    fn archive_rejects_collisions_reserved_assets_and_missing_gzip_trailer() {
        let archive = tar_gz(&[("web/index.html", b"ok")]);
        assert!(package::unpack(&archive[..archive.len() - 4]).is_err());
        for name in [
            "web/INDEX.html",
            "web/theme.css",
            "web/sub/.env",
            "web/X%2Fy",
            "web/AUX.txt",
            "web/COM¹.txt",
            "web/prn .txt",
            "other",
        ] {
            assert!(
                package::unpack(&tar_gz(&[("web/index.html", b"ok"), (name, b"bad")])).is_err()
            );
        }
        for pair in [
            ("web/A/x", "web/a/y"),
            ("web/ß", "web/SS"),
            ("web/file", "web/file/x"),
        ] {
            assert!(package::unpack(&tar_gz(&[(pair.0, b"a"), (pair.1, b"b")])).is_err());
        }
    }

    const PAGE: &str =
        r#"<link href='/assets/theme.css'><script src="/assets/js/main.js?v=7#ok"></script>"#;

    fn script_path(html: &str) -> &str {
        html.split_once("src=\"/assets/")
            .unwrap()
            .1
            .split_once('?')
            .unwrap()
            .0
    }

    #[tokio::test]
    async fn offline_revoke_and_immediate_reapproval_end_old_grants_even_without_a_request() {
        use crate::pairing::REQUEST_ACCESS;
        use store::{Change, Registry};
        let home = tempfile::tempdir().unwrap();
        let paths = test_paths(home.path());
        paths.ensure().unwrap();
        let mut config = Config::default();
        config.tailnet.enabled = false;
        let state = crate::state::AppState::new(paths.clone(), config)
            .await
            .unwrap();
        let exposed = state.issue_session(None);
        let independent = state.issue_session(None);
        let grant = |token: &str| {
            REQUEST_ACCESS.scope(state.session_grant(token), async {
                (
                    state.ws_token("video"),
                    crate::media::issue("video", 60),
                    state.pairing.start_pairing("local", "Local"),
                )
            })
        };
        let (ws, media, invite) = grant(&exposed).await;
        let (other_ws, other_media, _) = grant(&independent).await;
        assert_ne!(ws, other_ws);
        let resolve = |id| state.access_generation(id);
        let stream = crate::media::authorize(resolve, &media, "video")
            .unwrap()
            .0
            .unwrap();
        install_bundle_dir(&paths, bundle("1.0.0", "first", PAGE).path()).unwrap();
        let initial = Registry::read(&paths).unwrap();
        let key = initial.default.clone();
        assert!(Registry::still_current(&paths, initial.revision));
        assert!(state.bind_shell(&exposed, &key, initial.revision));
        let current = store::change(
            &paths,
            initial.revision,
            Change::Select {
                key: store::EMBEDDED.into(),
            },
        )
        .unwrap();
        state.refresh_shell_sessions();
        assert!(state.session_valid(&exposed));
        assert!(!state.bind_shell(&independent, &key, initial.revision));
        let generation = current.active(&key).unwrap().generation;
        let revoked = store::change(
            &paths,
            current.revision,
            Change::Revoke { key: key.clone() },
        )
        .unwrap();
        store::change(
            &paths,
            revoked.revision,
            Change::Approve {
                key,
                generation,
                reviewed_connect: None,
            },
        )
        .unwrap();
        tokio::time::timeout(Duration::from_secs(3), stream.revoked())
            .await
            .unwrap();
        assert!(!state.session_valid(&exposed));
        assert!(state.session_valid(&independent));
        let challenge = state.reconnect_challenge(&exposed).unwrap().to_string();
        assert!(state.reconnect_challenge(&independent).is_none());
        assert!(state.confirm_serve(Some(&independent), None));
        assert!(!state.confirm_serve(Some(&independent), Some(&challenge)));
        // A whois started before withdrawal has no challenge. Successful
        // verification consumes the challenge even if Set-Cookie was lost.
        assert!(!state.confirm_serve(Some(&exposed), None));
        assert!(state.confirm_serve(Some(&exposed), Some(&challenge)));
        assert!(!state.confirm_serve(Some(&exposed), Some(&challenge)));
        assert!(!state.confirm_serve(Some(&exposed), None));
        assert!(!state.session_valid(&exposed));
        assert!(state.socket_grant("video", &ws).is_none());
        assert!(state.socket_grant("video", &other_ws).is_some());
        assert!(crate::media::authorize(resolve, &media, "video").is_none());
        assert!(crate::media::authorize(resolve, &other_media, "video").is_some());
        let source = crate::pairing::PairingSource {
            machine_id: "peer".into(),
            name: "Peer".into(),
            kind: "desktop".into(),
            url: None,
            transport: "direct".into(),
        };
        assert!(
            state
                .pairing
                .claim(&invite.code, &source)
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn http_document_pins_scripts_but_keeps_platform_theme_across_activation_and_reinstall() {
        use axum::body::{Body, to_bytes};
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;

        let home = tempfile::tempdir().unwrap();
        let paths = test_paths(home.path());
        paths.ensure().unwrap();
        std::fs::write(paths.config_dir.join("theme.css"), "private override").unwrap();
        let mut config = Config::default();
        config.tailnet.enabled = false;
        let state = crate::state::AppState::new(paths.clone(), config)
            .await
            .unwrap();
        let cookie = format!("orqella_session={}", state.issue_session(None));
        let router = crate::http::router(state);
        let get = |uri: &str| {
            let mut request = Request::builder()
                .uri(uri.split('#').next().unwrap())
                .header(header::HOST, "orqella.localhost:9477");
            if uri.starts_with("/__orqella/ui/") {
                request = request.header(header::COOKIE, cookie.as_str());
            }
            let request = request.body(Body::empty()).unwrap();
            let response = router.clone().oneshot(request);
            async move {
                let response = response.await.unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let bytes = to_bytes(response.into_body(), MAX_PAGE_BYTES)
                    .await
                    .unwrap();
                String::from_utf8(bytes.to_vec()).unwrap()
            }
        };
        let install = |version, script| {
            install_bundle_dir(&paths, bundle(version, script, PAGE).path()).unwrap();
        };
        let embedded = get("/").await;
        let embedded_app = embedded
            .split('"')
            .find(|s| s.contains("/app.js?"))
            .unwrap();
        assert!(embedded_app.starts_with("/assets/_shell/"));
        install("1.0.0", "first");
        assert_eq!(
            get(embedded_app).await.as_bytes(),
            WebAssets::get("app.js").unwrap().data.as_ref()
        );
        let product = format!("/__orqella/ui/{}", store::Origin::Local.identity("test"));
        assert!(get("/").await.contains("/__orqella/control.js"));
        let first = get(&product).await;
        fn entry_script(page: &str) -> &str {
            let src = page
                .split_once("<script src=\"")
                .unwrap()
                .1
                .split_once('"')
                .unwrap()
                .0;
            assert!(src.starts_with("/assets/_shell/") && src.ends_with("/js/main.js?v=7#ok"));
            src
        }
        let script = entry_script(&first);
        let theme = first
            .split('\'')
            .find(|s| s.starts_with("/assets/"))
            .unwrap();
        install("2.0.0", "second");
        let second = get(&product).await;
        install("2.0.0", "reinstalled");
        let third = get(&product).await;
        assert_eq!(get(script).await, "first");
        assert_eq!(theme, "/assets/theme.css");
        assert_eq!(get(theme).await, include_str!("assets/platform/theme.css"));
        assert_eq!(get(entry_script(&second)).await, "second");
        assert_eq!(get(entry_script(&third)).await, "reinstalled");
    }

    #[test]
    fn package_preview_and_install_reject_missing_literal_dependencies() {
        use std::fs;
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("preview");
        package::init(&project, "example.preview", "Preview").unwrap();
        let web = project.join("web");
        fs::create_dir(web.join("js")).unwrap();
        let paths = test_paths(home.path());
        let mut config = Config::default();
        config.server.web_dir = Some(web.display().to_string());
        for (name, bytes) in [
            ("js/main.js", "import '../missing.js';"),
            ("js/main.js", "export { x } from './missing.mjs?v=2';"),
            (
                "js/main.js",
                "const x = import( /* chunk */ './missing.js' );",
            ),
            (
                "js/main.js",
                "new Worker(new URL('./missing.js', import.meta.url));",
            ),
            ("js/main.js", "import '../../missing.js';"),
            ("js/style.css", "@import '../missing.css';"),
            ("js/style.css", "@font-face { src: url(../missing.woff2) }"),
            (
                "js/style.css",
                "p { background: URL('../missing%20image.png') }",
            ),
        ] {
            fs::write(web.join(name), bytes).unwrap();
            assert!(package::build(&project, None).is_err(), "{bytes}");
            assert!(update_report(&paths, &config).unwrap()["development_error"].is_string());
            let files = package::collect(&web, false).unwrap();
            let mut manifest = read_manifest(bundle("1.0.0", "", PAGE).path()).unwrap();
            manifest.assets = package::inventory(&files);
            manifest.tree_sha256 = package::digest(&files);
            assert!(manifest.verify_files(&files).is_err(), "{bytes}");
            fs::remove_file(web.join(name)).unwrap();
        }
        fs::write(
            web.join("js/main.js"),
            r#"
            // import "./ignored.js"
            const example = 'import("./ignored.js")';
            import("./" + computed);
            import(`./${computed}`);
            import "../start.js#ok";
        "#,
        )
        .unwrap();
        fs::write(
            web.join("js/style.css"),
            r#"/* url(not-real) */ p { background: url(data:image/png;base64,AAAA) }"#,
        )
        .unwrap();
        assert!(package::build(&project, None).is_ok());
        assert_eq!(
            update_report(&paths, &config).unwrap()["launch"],
            "development"
        );
    }

    #[test]
    fn entry_pins_decoded_paths_without_changing_query_or_fragment() {
        let home = tempfile::tempdir().unwrap();
        let paths = test_paths(home.path());
        let web = home.path().join("web");
        std::fs::create_dir_all(web.join("chunks")).unwrap();
        std::fs::write(web.join("chunks/a +雪.js"), "test").unwrap();
        let entry = web.join("index.html");
        std::fs::write(
            &entry,
            r#"<SCRIPT TYPE=module SRC = './assets/chunks/a +雪.js?v=1#x'></SCRIPT>
            <script defer src=assets/chunks/a%20+%E9%9B%AA.js></script>
            <link href="./assets/theme.css">"#,
        )
        .unwrap();
        let load = || snapshot(&paths, package::collect(&web, false)?, false);
        let html = load().unwrap();
        assert_eq!(html.matches("/assets/_shell/").count(), 2);
        assert!(html.contains("/chunks/a +雪.js?v=1#x'"));
        assert!(html.contains("/chunks/a%20+%E9%9B%AA.js>"));
        assert!(html.contains(r#"href="/assets/theme.css""#));
        for path in [
            "chunks%2Fa%20+雪.js",
            "chunks/a%2520+雪.js",
            "chunks/%ff",
            "chunks/%",
            "index.html",
            "%74heme.css",
            "chunks/%2e%2e/index.html",
        ] {
            std::fs::write(&entry, format!("<script src='/assets/{path}'></script>")).unwrap();
            assert!(load().is_err(), "{path}");
        }
    }

    #[test]
    fn incomplete_install_keeps_the_previous_pointer_and_broken_install_requires_recovery() {
        let home = tempfile::tempdir().unwrap();
        let paths = test_paths(home.path());
        let config = Config::default();
        assert!(read_index(&paths, &config).is_some());
        let valid = bundle("1.0.0", "good", PAGE);
        install_bundle_dir(&paths, valid.path()).unwrap();
        let old = resolve(&paths, &config).root.unwrap();
        for bad in [
            "<link href='/assets/styles.css?cache=1'>",
            "<script src=assets/app.js></script>",
            "<img src='./assets/missing-logo.png'>",
            "<script src='/assets/tests/x.js'></script>",
            "<script src='/assets/../app.js'></script>",
            "<script src='/assets/sdk.js'></script>",
        ] {
            let html = format!("{PAGE}{bad}");
            let invalid = bundle("1.0.0", "bad", &html);
            assert!(install_bundle_dir(&paths, invalid.path()).is_err());
            assert_eq!(resolve(&paths, &config).root.as_ref(), Some(&old));
        }
        assert!(read_asset(&paths, &config, "styles.css").is_none());
        assert!(read_asset(&paths, &config, "_shell/unknown/app.js").is_none());
        let html = read_index(&paths, &config).unwrap();
        let pinned = script_path(&html);
        std::fs::write(old.join("js/main.js"), "damaged").unwrap();
        assert_eq!(resolve(&paths, &config).source, ShellSource::Embedded);
        std::fs::remove_file(old.join("js/main.js")).unwrap();
        assert_eq!(resolve(&paths, &config).source, ShellSource::Embedded);
        assert!(read_asset(&paths, &config, "js/main.js").is_none());
        assert_eq!(read_asset(&paths, &config, pinned).unwrap(), b"good");
        assert!(read_index(&paths, &config).is_none());
        let report = update_report(&paths, &config).unwrap();
        assert_eq!(report["configured_version"], "1.0.0");
        assert_eq!(report["launch"], "recovery");
        assert!(embedded_index(&paths).is_some());
        install_bundle_dir(&paths, valid.path()).unwrap();
        assert_eq!(resolve(&paths, &config).source, ShellSource::Bundle);
        assert_ne!(resolve(&paths, &config).root.unwrap(), old);
    }

    #[test]
    fn development_edits_appear_on_reload_and_incomplete_edits_use_the_next_source() {
        let home = tempfile::tempdir().unwrap();
        let paths = test_paths(home.path());
        let installed = bundle("1.0.0", "installed", PAGE);
        install_bundle_dir(&paths, installed.path()).unwrap();
        let dev = bundle("1.0.0", "dev", PAGE);
        let web = dev.path().join("web");
        let mut config = Config::default();
        config.server.web_dir = Some(web.display().to_string());
        let load = || script_path(&read_index(&paths, &config).unwrap()).to_owned();
        let first = load();
        std::fs::write(web.join("js/main.js"), "edited").unwrap();
        assert_eq!(read_asset(&paths, &config, &first).unwrap(), b"dev");
        assert_eq!(read_asset(&paths, &config, &load()).unwrap(), b"edited");
        std::fs::remove_file(web.join("js/main.js")).unwrap();
        assert_eq!(resolve(&paths, &config).source, ShellSource::Bundle);
        assert_eq!(read_asset(&paths, &config, &load()).unwrap(), b"installed");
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
        let files = package::collect(&web, false).unwrap();
        let digest = package::digest(&files);
        let manifest = ShellManifest {
            product: package::Product::core("test", "Test"),
            entry: "index.html".into(),
            assets: package::inventory(&files),
            schema: BUNDLE_SCHEMA,
            version: "2.0.0".into(),
            api_min: "1".into(),
            api_max: API_VERSION.into(),
            built_at: "2026-01-01T00:00:00Z".into(),
            build: None,
            connect_report: None,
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
        let mut other = manifest.clone();
        other.tree_sha256 = "00".repeat(32);
        assert!(install_archive(&paths, &archive, Some(&other)).is_err());
        assert!(current_bundle_version(&paths).is_none());
        let installed = install_archive(&paths, &archive, None).unwrap();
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
        let files = package::collect(&bundle.join("web"), false).unwrap();
        let manifest = ShellManifest {
            product: package::Product::core("test", "Test"),
            entry: "index.html".into(),
            assets: package::inventory(&files),
            schema: BUNDLE_SCHEMA,
            version: "9.0.0".into(),
            api_min: "2".into(),
            api_max: "3".into(),
            built_at: String::new(),
            build: None,
            connect_report: None,
            tree_sha256: package::digest(&files),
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
        let files = package::collect(&web, false).unwrap();
        let digest = package::digest(&files);

        let mut manifest = ShellManifest {
            product: package::Product::core("test", "Test"),
            entry: "index.html".into(),
            assets: package::inventory(&files),
            schema: BUNDLE_SCHEMA,
            version: "1.0.0".into(),
            api_min: "1".into(),
            api_max: API_VERSION.into(),
            built_at: "2026-01-01T00:00:00Z".into(),
            build: None,
            connect_report: None,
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

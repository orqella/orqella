//! The same bounded static file set backs inspection, packaging and serving.
use super::*;
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;

const MAX_FILES: usize = 1024;
const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;
pub(crate) type Files = BTreeMap<String, Bytes>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Product {
    pub id: String,
    pub name: String,
    pub profiles: Vec<String>,
    pub clients: Vec<String>,
    pub adapter: u32,
    pub sdk: u32,
    pub broker: u32,
}

impl Product {
    pub fn core(id: &str, name: &str) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            profiles: vec!["core".into()],
            clients: vec!["browser".into()],
            adapter: 1,
            sdk: SDK_PROTOCOL,
            broker: BROKER_PROTOCOL,
        }
    }

    pub(super) fn validate(&self) -> Result<()> {
        let valid = |s: &str| {
            (1..=96).contains(&s.len())
                && s.split('.').all(|part| {
                    !part.is_empty()
                        && !part.starts_with('-')
                        && !part.ends_with('-')
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                })
        };
        if !valid(&self.id)
            || self.name.trim().is_empty()
            || self.name.len() > 128
            || self.name.chars().any(char::is_control)
        {
            bail!("invalid shell product ID or display name");
        }
        for values in [&self.profiles, &self.clients] {
            if values.is_empty()
                || values.len() > 64
                || values.iter().any(|s| !valid(s))
                || values.iter().collect::<BTreeSet<_>>().len() != values.len()
            {
                bail!("invalid or duplicate shell profile or client");
            }
        }
        if !self.profiles.iter().any(|p| p == "core") {
            bail!("a shell must declare the core profile");
        }
        if [self.adapter, self.sdk, self.broker].contains(&0) {
            bail!("shell protocol versions must be positive");
        }
        Ok(())
    }
}

/// Descriptive public build inputs only. Never used to discover or authorize
/// an update source, signing key, or client capability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildInfo {
    pub builder: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kit: Option<String>,
}

/// Publisher evidence, covered by the release signature or exact local
/// approval. The hub checks its scope, not the honesty of the publisher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectReport {
    pub suite: u32,
    pub product_id: String,
    pub version: String,
    pub tree_sha256: String,
    pub status: String,
    pub checks: Vec<String>,
}

const CONNECT_CHECKS: [&str; 4] = ["startup", "tab-binding", "recovery", "reconnect"];

#[derive(Debug)]
pub(crate) struct ConnectReviewRequired;

impl std::fmt::Display for ConnectReviewRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("review the unsigned Connect report and confirm its tree SHA-256")
    }
}
impl std::error::Error for ConnectReviewRequired {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Descriptor {
    product: Product,
    version: String,
    api_min: String,
    api_max: String,
    #[serde(default)]
    built_at: String,
    build: Option<BuildInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Asset {
    pub path: String,
    pub size: usize,
    pub sha256: String,
}

fn validate_path(path: &str, legacy: bool) -> Result<()> {
    if !safe_asset_path(path)
        || (!legacy && crate::theme::platform_path(&path.to_lowercase()))
        || path.len() > 512
        || path.split('/').count() > 32
        || path.contains(['?', '#', '"', '<', '>', '|', '*'])
        || path.chars().any(char::is_control)
        || path.split('/').any(|part| {
            let stem = part
                .split('.')
                .next()
                .unwrap_or_default()
                .trim_end_matches(' ')
                .to_ascii_uppercase();
            part.ends_with([' ', '.'])
                || part.len() > 255
                || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                || stem
                    .strip_prefix("COM")
                    .or_else(|| stem.strip_prefix("LPT"))
                    .is_some_and(|n| {
                        matches!(n, "¹" | "²" | "³")
                            || (n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
                    })
        })
    {
        bail!("unsafe or reserved shell asset: {path:?}");
    }
    Ok(())
}

// Reject ambiguous names before publishing even on a case-sensitive host.
// Compare prefixes as well as leaves: A/x and a/y disagree on the actual
// directory name after a transfer to a case-insensitive filesystem.
#[derive(Default)]
struct Names(BTreeMap<String, (String, bool)>);

impl Names {
    fn add(&mut self, path: &str) -> Result<()> {
        for end in path.match_indices('/').map(|(i, _)| i).chain([path.len()]) {
            let part = &path[..end];
            let directory = end < path.len();
            let key = part.to_uppercase().to_lowercase();
            if let Some((prior, was_dir)) = self.0.get(&key) {
                if !directory || !was_dir || prior != part {
                    bail!("duplicate or ambiguous shell path: {path}");
                }
            } else {
                self.0.insert(key, (part.to_owned(), directory));
                if self.0.len() > MAX_FILES * 2 {
                    bail!("too many build entries");
                }
            }
        }
        Ok(())
    }
}

pub(super) fn bounded(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() {
        bail!("expected a regular file: {}", path.display());
    }
    if meta.len() > limit as u64 {
        bail!("shell file exceeds size limit: {}", path.display());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        bail!("shell file exceeds size limit: {}", path.display());
    }
    Ok(bytes)
}

pub(crate) fn collect(root: &Path, development: bool) -> Result<Files> {
    collect_tree(root, development, false)
}

fn collect_tree(root: &Path, development: bool, legacy: bool) -> Result<Files> {
    if !root.symlink_metadata()?.is_dir() {
        bail!("expected a static build directory");
    }
    let mut files = Files::new();
    let mut seen = BTreeSet::new();
    let mut pending = vec![String::new()];
    let mut remaining = MAX_PAGE_BYTES;
    while let Some(prefix) = pending.pop() {
        for entry in fs::read_dir(root.join(&prefix))? {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("non-UTF-8 filename"))?;
            let path = format!("{prefix}{name}");
            // The official source checkout doubles as a live preview.
            if development
                && (name.starts_with('.')
                    || !safe_asset_path(&path)
                    || crate::theme::platform_path(&path)
                    || matches!(
                        path.as_str(),
                        "themes"
                            | "dist"
                            | "scripts"
                            | "core"
                            | "package.json"
                            | "kit.lock.json"
                            | "README.md"
                            | "AGENTS.md"
                            | "LICENSE"
                            | "shell.json"
                    ))
            {
                continue;
            }
            validate_path(&path, legacy)?;
            if !seen.insert(path.to_uppercase().to_lowercase()) || seen.len() > MAX_FILES * 2 {
                bail!("duplicate or excessive build entries: {path}");
            }
            if entry.file_type()?.is_dir() {
                pending.push(format!("{path}/"));
            } else {
                if files.len() >= MAX_FILES {
                    bail!("too many shell assets");
                }
                let data = bounded(&entry.path(), remaining.min(MAX_FILE_BYTES))?;
                remaining -= data.len();
                files.insert(path, Bytes::from(data));
            }
        }
    }
    Ok(files)
}

pub(super) fn inventory(files: &Files) -> Vec<Asset> {
    files
        .iter()
        .map(|(path, data)| Asset {
            path: path.clone(),
            size: data.len(),
            sha256: hex::encode(Sha256::digest(data)),
        })
        .collect()
}

pub(super) fn digest(files: &Files) -> String {
    let mut hash = Sha256::new();
    for (path, data) in files {
        hash.update((path.len() as u64).to_le_bytes());
        hash.update(path.as_bytes());
        hash.update(b"F\0"); // Static files are always non-executable.
        hash.update((data.len() as u64).to_le_bytes());
        hash.update(data);
    }
    hex::encode(hash.finalize())
}

impl ShellManifest {
    // Bind acknowledgement to the reviewed claim even for suites this hub
    // does not yet recognize. A future upgrade must not confer new trust.
    pub(crate) fn check_local_report(&self, reviewed: Option<&str>) -> Result<()> {
        if self.connect_report.as_ref().map(|r| r.tree_sha256.as_str()) != reviewed {
            bail!(ConnectReviewRequired);
        }
        Ok(())
    }

    pub(crate) fn connect_attested(&self) -> bool {
        self.product.clients.iter().any(|c| c == "connect")
            && self
                .product
                .profiles
                .iter()
                .any(|p| p == "connect-shared-origin")
            && self.connect_report.as_ref().is_some_and(|report| {
                report.suite == 1
                    && report.status == "passed"
                    && report.tree_sha256 == self.tree_sha256
                    && report.version == self.version
                    && report.product_id == self.product.id
                    && report.checks == CONNECT_CHECKS
            })
    }

    pub(super) fn validate(&self) -> Result<()> {
        if self.schema != BUNDLE_SCHEMA || self.entry != "index.html" {
            bail!("unsupported shell schema or entry point");
        }
        self.product.validate()?;
        if let Some(report) = &self.connect_report
            && (report.suite == 0
                || !hash(&report.tree_sha256)
                || !matches!(report.status.as_str(), "passed" | "failed")
                || report.checks.len() > 32
                || report.checks.iter().any(|id| {
                    id.is_empty()
                        || id.len() > 64
                        || !id.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
                })
                || Version::parse(&report.version).is_err()
                || Product::core(&report.product_id, "Report")
                    .validate()
                    .is_err())
        {
            bail!("invalid Connect report");
        }
        Version::parse(&self.version).context("invalid shell version")?;
        if !self.built_at.is_empty() {
            chrono::DateTime::parse_from_rfc3339(&self.built_at)
                .context("invalid build timestamp")?;
        }
        if let Some(build) = &self.build {
            if build.builder.trim().is_empty()
                || build.builder.len() > 128
                || build.builder.chars().any(char::is_control)
                || build.revision.as_ref().is_some_and(|s| {
                    !matches!(s.len(), 40 | 64)
                        || !s
                            .bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                })
            {
                bail!("invalid build metadata");
            }
            if let Some(kit) = &build.kit {
                Version::parse(kit).context("invalid build kit version")?;
            }
        }
        for bound in [&self.api_min, &self.api_max] {
            if bound.split('.').count() > 3
                || bound.split('.').any(|n| {
                    n.parse::<u64>().is_err()
                        || !n.bytes().all(|b| b.is_ascii_digit())
                        || (n.starts_with('0') && n.len() > 1)
                })
            {
                bail!("invalid shell API bound");
            }
        }
        if padded(&self.api_min) > padded(&self.api_max) {
            bail!("inverted shell API range");
        }
        if !hash(&self.tree_sha256) {
            bail!("invalid shell tree digest");
        }
        check_inventory(&self.assets)
    }

    pub(crate) fn supported(&self) -> bool {
        api_compatible(&self.api_min, &self.api_max)
            && self.product.adapter == 1
            && self.product.sdk == SDK_PROTOCOL
            && self.product.broker == BROKER_PROTOCOL
    }

    pub(crate) fn verify_files(&self, files: &Files) -> Result<()> {
        self.validate()?;
        if digest(files) != self.tree_sha256 || inventory(files) != self.assets {
            bail!("shell contents do not match the signed inventory");
        }
        validate_index(files)?;
        dependencies::check(files)?;
        Ok(())
    }
}

fn hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(super) fn check_inventory(assets: &[Asset]) -> Result<()> {
    if assets.len() > MAX_FILES
        || !assets.windows(2).all(|pair| pair[0].path < pair[1].path)
        || !assets.iter().any(|a| a.path == "index.html")
    {
        bail!("invalid shell tree or missing entry");
    }
    let mut seen = Names::default();
    let mut remaining = MAX_PAGE_BYTES;
    for asset in assets {
        validate_path(&asset.path, false)?;
        seen.add(&asset.path)?;
        if !hash(&asset.sha256) || asset.size > remaining.min(MAX_FILE_BYTES) {
            bail!("invalid shell inventory entry: {}", asset.path);
        }
        remaining -= asset.size;
    }
    Ok(())
}

pub(super) struct Reference {
    pub prefix: std::ops::Range<usize>,
    pub platform: bool,
}

// Decode once, by path rather than form rules: "+" is literal. Never let
// an encoded separator, traversal or second escape change file identity.
pub(super) fn asset_name(raw: &str) -> Result<String> {
    if raw.len() > 3 * 512 {
        bail!("shell asset URL too long");
    }
    let mut bytes = raw.bytes();
    let mut name = Vec::with_capacity(raw.len());
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let mut digit = || {
                bytes
                    .next()
                    .and_then(|b| (b as char).to_digit(16))
                    .context("invalid shell asset escape")
            };
            let value = (digit()? * 16 + digit()?) as u8;
            if matches!(value, b'/' | b'\\' | b'%') {
                bail!("ambiguous shell asset escape");
            }
            name.push(value);
        } else {
            name.push(byte);
        }
    }
    let path = String::from_utf8(name).context("invalid UTF-8 shell asset URL")?;
    if !safe_asset_path(&path) || path.len() > 512 || path == "index.html" {
        bail!("unsafe shell asset URL: {path:?}");
    }
    Ok(path)
}

// Validate and rewrite the same literal references. Do not try to infer
// arbitrary computed JS imports; the whole output tree is the inventory.
pub(super) fn validate_index(files: &Files) -> Result<(&str, Vec<Reference>)> {
    let index = std::str::from_utf8(files.get("index.html").context("missing index.html")?)?;
    if index.trim().is_empty() {
        bail!("empty shell entry");
    }
    let mut references = Vec::new();
    let mut consumed = 0;
    for (offset, prefix) in index.match_indices("assets/") {
        if offset < consumed {
            continue;
        }
        let before = &index[..offset];
        let before = before
            .strip_suffix("./")
            .or_else(|| before.strip_suffix('/'))
            .unwrap_or(before);
        let delim = before.trim_end();
        let quote = delim.chars().next_back();
        let quoted = matches!(quote, Some('"' | '\''));
        if !quoted && !delim.ends_with(['=', '(', ',']) {
            continue;
        }
        let start = offset + prefix.len();
        let rest = &index[start..];
        let end = rest
            .find(|c: char| {
                matches!(c, '?' | '#')
                    || if quoted {
                        Some(c) == quote
                    } else {
                        c.is_ascii_whitespace() || matches!(c, '>' | ')' | ',' | '"' | '\'')
                    }
            })
            .unwrap_or(rest.len());
        let raw = rest[..end].trim_end();
        let name = asset_name(raw)?;
        let platform = crate::theme::platform_path(&name);
        if platform && name != raw {
            bail!("use the literal platform URL /assets/{name}");
        }
        if !platform && !files.contains_key(&name) {
            bail!("missing shell asset {name}");
        }
        if references.len() >= 8192 {
            bail!("too many shell entry references");
        }
        references.push(Reference {
            prefix: before.len()..start,
            platform,
        });
        consumed = start + end;
    }
    Ok((index, references))
}

pub fn init(root: &Path, id: &str, name: &str) -> Result<()> {
    let product = Product::core(id, name);
    product.validate()?;
    fs::create_dir(root)?;
    fs::create_dir(root.join("web"))?;
    let spec = json!({ "product": product, "version": "0.1.0", "api_min": API_MIN, "api_max": API_VERSION });
    fs::write(root.join("shell.json"), serde_json::to_vec_pretty(&spec)?)?;
    fs::write(
        root.join("web/index.html"),
        include_str!("../../shell-kit/starter/index.html"),
    )?;
    fs::write(
        root.join("web/start.js"),
        include_str!("../../shell-kit/starter/start.js"),
    )?;
    fs::write(
        root.join("web/kit.js"),
        include_str!("../../shell-kit/kit.js"),
    )?;
    Ok(())
}

pub(super) fn describe(root: &Path, files: &Files) -> Result<ShellManifest> {
    let spec: Descriptor =
        serde_json::from_slice(&bounded(&root.join("shell.json"), MAX_METADATA_BYTES)?)
            .context("invalid shell.json descriptor")?;
    let manifest = ShellManifest {
        schema: BUNDLE_SCHEMA,
        product: spec.product,
        version: spec.version,
        api_min: spec.api_min,
        api_max: spec.api_max,
        built_at: spec.built_at,
        build: spec.build,
        connect_report: None,
        entry: "index.html".into(),
        assets: inventory(files),
        tree_sha256: digest(files),
    };
    manifest.validate()?;
    validate_index(files)?;
    dependencies::check(files)?;
    if serde_json::to_vec_pretty(&manifest)?.len() > MAX_METADATA_BYTES {
        bail!("manifest too large");
    }
    Ok(manifest)
}

pub fn build(root: &Path, output: Option<&Path>) -> Result<ShellManifest> {
    pack(root, output, None)
}

pub fn pack(input: &Path, output: Option<&Path>, report: Option<&Path>) -> Result<ShellManifest> {
    let temp;
    let root = if input.is_dir() {
        input
    } else {
        temp = unpack(&bounded(input, MAX_ARCHIVE_BYTES)?)?;
        temp.path()
    };
    let files = collect(&root.join("web"), false)?;
    let mut manifest = if root.join("shell.json").exists() {
        describe(root, &files)?
    } else {
        let manifest = read_manifest(root)?;
        manifest.verify_files(&files)?;
        manifest
    };
    if let Some(path) = report {
        manifest.connect_report =
            Some(serde_json::from_slice(&bounded(path, MAX_METADATA_BYTES)?)?);
        manifest.validate()?;
        if !manifest.connect_attested() {
            bail!("Connect report is incomplete, stale or for a different release");
        }
    }
    if let Some(output) = output {
        let metadata = serde_json::to_vec_pretty(&manifest)?;
        if metadata.len() > MAX_METADATA_BYTES {
            bail!("manifest too large");
        }
        fs::create_dir_all(output)?;
        if output
            .canonicalize()?
            .starts_with(root.join("web").canonicalize()?)
        {
            bail!("output must be outside the static build folder");
        }
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut archive = tar::Builder::new(encoder);
        let mut append = |name: &str, data: &[u8]| -> Result<()> {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            archive.append_data(&mut header, name, data)?;
            Ok(())
        };
        append("manifest.json", &metadata)?;
        for (path, data) in &files {
            append(&format!("web/{path}"), data)?;
        }
        let archive = archive.into_inner()?.finish()?;
        let name = archive_name(&Version::parse(&manifest.version)?);
        let checksum = format!("{}  {name}\n", hex::encode(Sha256::digest(&archive)));
        crate::util::write_atomic(&output.join(&name), &archive)?;
        crate::util::write_atomic(&output.join(format!("{name}.sha256")), checksum.as_bytes())?;
        crate::util::write_atomic(&output.join(UPDATE_MANIFEST), &metadata)?;
    }
    Ok(manifest)
}

pub(crate) fn unpack(bytes: &[u8]) -> Result<tempfile::TempDir> {
    extract(bytes, false)
}

fn extract(bytes: &[u8], legacy: bool) -> Result<tempfile::TempDir> {
    if bytes.len() > MAX_ARCHIVE_BYTES {
        bail!("shell archive too large");
    }
    let dir = tempfile::tempdir()?;
    let decoder = flate2::bufread::GzDecoder::new(bytes);
    let mut archive = tar::Archive::new(decoder.take(MAX_ARCHIVE_BYTES as u64));
    let mut remaining = MAX_PAGE_BYTES;
    let mut seen = Names::default();
    let mut metadata = false;
    let mut count = 0;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let name = std::str::from_utf8(&entry.path_bytes())?.to_owned();
        if !entry.header().entry_type().is_file() {
            bail!("invalid shell archive entry");
        }
        let size = usize::try_from(entry.size())?;
        if name == "manifest.json" {
            if metadata || size > MAX_METADATA_BYTES {
                bail!("duplicate or oversized shell manifest");
            }
            metadata = true;
        } else {
            let path = name.strip_prefix("web/").context("expected web/ asset")?;
            validate_path(path, legacy)?;
            seen.add(path)?;
            count += 1;
            if count > MAX_FILES || size > remaining.min(MAX_FILE_BYTES) {
                bail!("shell archive exceeds size limit");
            }
            remaining -= size;
        }
        let path = dir.path().join(&name);
        fs::create_dir_all(path.parent().context("invalid shell asset path")?)?;
        let mut file = fs::File::create_new(path)?;
        if std::io::copy(&mut entry, &mut file)? != size as u64 {
            bail!("truncated shell asset");
        }
    }
    // Consume the tar padding and gzip trailer too. Otherwise a truncated
    // gzip stream can appear complete at the first tar end marker.
    let mut reader = archive.into_inner();
    let mut buffer = [0; 8192];
    loop {
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        if buffer[..n].iter().any(|b| *b != 0) {
            bail!("unexpected data after shell archive");
        }
    }
    if reader.limit() == 0 || !reader.into_inner().into_inner().is_empty() {
        bail!("oversized or concatenated shell archive");
    }
    Ok(dir)
}

pub fn verify(path: &Path) -> Result<ShellManifest> {
    let temp;
    let root = if path.is_dir() {
        path
    } else {
        temp = unpack(&bounded(path, MAX_ARCHIVE_BYTES)?)?;
        temp.path()
    };
    let manifest = read_manifest(root)?;
    manifest.verify_files(&collect(&root.join("web"), false)?)?;
    Ok(manifest)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Legacy {
    schema: u32,
    version: String,
    api_min: String,
    api_max: String,
    #[serde(default)]
    built_at: String,
    tree_sha256: String,
}

// Import is the only place that follows a pre-cutover current.json.
pub fn legacy_current(paths: &Paths) -> Result<PathBuf> {
    #[derive(Deserialize)]
    struct Pointer {
        version: String,
        generation: Option<uuid::Uuid>,
    }
    let pointer: Pointer = serde_json::from_slice(&bounded(
        &paths.shell_dir().join("current.json"),
        MAX_METADATA_BYTES,
    )?)?;
    let version = Version::parse(&pointer.version)?;
    let directory = match pointer.generation {
        Some(id) => format!("{version}~{id}"),
        None => version.to_string(),
    };
    let root = paths.shell_dir().join("bundles").join(directory);
    let metadata: Legacy =
        serde_json::from_slice(&bounded(&root.join("manifest.json"), MAX_METADATA_BYTES)?)?;
    if metadata.version != pointer.version {
        bail!("legacy pointer version mismatch");
    }
    Ok(root)
}

#[derive(Debug, Serialize)]
pub struct LocalReview {
    pub installed: bool,
    pub digest: String,
    pub revision: uuid::Uuid,
    pub activate: bool,
    pub manifest: ShellManifest,
}

/// Review and publish the same captured bytes. A directory's approval
/// includes its manifest, not just the tree (which has no product ID).
pub fn install_local(
    paths: &Paths,
    path: &Path,
    legacy: Option<(&str, &str)>,
    approval: Option<&str>,
    activate: bool,
    reviewed_connect: Option<&str>,
) -> Result<LocalReview> {
    let revision = store::Registry::read(paths)?.revision;
    let temp;
    let root = if path.is_dir() {
        path
    } else {
        temp = extract(&bounded(path, MAX_ARCHIVE_BYTES)?, legacy.is_some())?;
        temp.path()
    };
    let mut files = collect_tree(&root.join("web"), false, legacy.is_some())?;
    let manifest = if let Some((id, name)) = legacy {
        let old: Legacy =
            serde_json::from_slice(&bounded(&root.join("manifest.json"), MAX_METADATA_BYTES)?)?;
        if old.schema != 1 || old.tree_sha256 != digest(&files) {
            bail!("expected an intact schema 1 static bundle");
        }
        // Only discard the old platform copies after verifying the entire input.
        files.retain(|path, _| !crate::theme::platform_path(path));
        ShellManifest {
            schema: BUNDLE_SCHEMA,
            product: Product::core(id, name),
            version: old.version,
            api_min: old.api_min,
            api_max: old.api_max,
            built_at: old.built_at,
            build: None,
            connect_report: None,
            entry: "index.html".into(),
            assets: inventory(&files),
            tree_sha256: digest(&files),
        }
    } else {
        read_manifest(root)?
    };
    manifest.verify_files(&files)?;
    if !manifest.supported() {
        bail!("incompatible shell");
    }
    let review = ("orqella.shell.local.v2", revision, activate, &manifest);
    let digest = hex::encode(Sha256::digest(serde_json::to_vec(&review)?));
    if let Some(approval) = approval {
        manifest.check_local_report(reviewed_connect)?;
        if approval != digest {
            bail!(
                "package, activation choice or registry changed; repeat without --approve to review again"
            );
        }
        store::install(
            paths,
            &manifest,
            files,
            store::Publication::local(activate, Some(revision)),
        )?;
    }
    Ok(LocalReview {
        installed: approval.is_some(),
        digest,
        revision,
        activate,
        manifest,
    })
}

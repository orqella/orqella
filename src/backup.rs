use crate::config::{Config, Paths};
use crate::modules::signing;
use crate::shells::store::{self as shells, Omission, Registry};
use crate::util::sync_dir;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use zip::ZipArchive;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

fn deflated() -> SimpleFileOptions {
    SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated)
}

/// Preserve the executable bit when a module ships scripts or prebuilt
/// sidecars. Zip stores Unix modes; other platforms ignore the field.
#[cfg(unix)]
fn with_mode(options: SimpleFileOptions, path: &Path) -> SimpleFileOptions {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(metadata) => options.unix_permissions(metadata.permissions().mode() & 0o777),
        Err(_) => options,
    }
}

#[cfg(not(unix))]
fn with_mode(options: SimpleFileOptions, _path: &Path) -> SimpleFileOptions {
    options
}

fn create_archive(
    destination: &Path,
    build: impl FnOnce(&mut ZipWriter<std::fs::File>) -> Result<()>,
) -> Result<PathBuf> {
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = destination.with_extension(format!("tmp.{}", uuid::Uuid::new_v4().simple()));
    let mut options = std::fs::OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(&temporary)
        .with_context(|| format!("could not create {}", temporary.display()))?;
    crate::util::restrict_file(&temporary)?;
    let mut zip = ZipWriter::new(file);
    let write_result = build(&mut zip);
    let file = match write_result {
        Ok(()) => match zip.finish() {
            Ok(file) => file,
            Err(error) => {
                let _ = std::fs::remove_file(&temporary);
                return Err(error).context("could not finish archive");
            }
        },
        Err(error) => {
            drop(zip);
            let _ = std::fs::remove_file(&temporary);
            return Err(error);
        }
    };
    file.sync_all()
        .with_context(|| format!("could not sync {}", temporary.display()))?;
    drop(file);
    std::fs::rename(&temporary, destination)
        .with_context(|| format!("could not replace {}", destination.display()))?;
    Ok(destination.to_path_buf())
}

pub fn create_backup(paths: &Paths, destination: &Path) -> Result<PathBuf> {
    Ok(create_backup_reviewed(paths, destination, false)?.0)
}

const OMISSIONS: &str = "shell/omissions.json";

/// The omission report is metadata, never a second source of registry policy.
pub fn create_backup_reviewed(
    paths: &Paths,
    destination: &Path,
    omit_damaged_shells: bool,
) -> Result<(PathBuf, Vec<String>)> {
    let _lock = restore_lock(paths)?;
    let _shell_lock = crate::shells::store::lock(paths)?;
    recover_locked(paths)?;
    if !paths.config_file.is_file() {
        bail!(
            "no Orqella config at {}; start the daemon or run `orqella doctor` first",
            paths.config_file.display()
        );
    }
    let mut registry = Registry::read(paths)?;
    let omitted = registry.verified_subset(paths);
    let descriptions = omitted
        .iter()
        .map(Omission::description)
        .collect::<Result<Vec<_>>>()?;
    if !omit_damaged_shells && !omitted.is_empty() {
        bail!(
            "cannot verify dashboard releases:\n{}\nRepair them or use backup create --omit-damaged-shells for a partial backup.",
            descriptions.join("\n")
        );
    }
    let output = create_archive(destination, |zip| {
        let options = deflated();
        let config = fs::read(&paths.config_file)?;
        write_bytes(zip, options, "config.toml", &config)?;
        if let Some(bytes) = crate::pairing::history::backup_snapshot(
            &paths.data_dir.join("paired-devices.json"),
            &config,
        )? {
            write_bytes(zip, options, "paired-devices.json", &bytes)?;
        }
        add_file(
            zip,
            options,
            "theme.css",
            &paths.config_dir.join("theme.css"),
        )?;
        add_tree(
            zip,
            options,
            "themes",
            &paths.config_dir.join("themes"),
            &[],
        )?;
        add_file(zip, options, "state.json", &paths.state_file)?;
        add_file(
            zip,
            options,
            "dashboards.json",
            &paths.data_dir.join("dashboards.json"),
        )?;
        add_tree(
            zip,
            options,
            "modules",
            &paths.modules_dir,
            &["sidecar.log"],
        )?;
        add_tree(
            zip,
            options,
            "module-data",
            &paths.data_dir.join("module-data"),
            &[],
        )?;
        add_tree(
            zip,
            options,
            "retained-modules",
            &paths.data_dir.join("retained-modules"),
            &[],
        )?;
        add_file(
            zip,
            options,
            "audit.jsonl",
            &paths.data_dir.join("audit.jsonl"),
        )?;
        add_file(zip, options, signing::KEY_FILE, &signing::key_path(paths))?;
        let shell = paths.shell_dir();
        add_file(
            zip,
            options,
            "shell/current.json",
            &shell.join("current.json"),
        )?;
        if !omitted.is_empty() {
            let report = serde_json::to_vec(&omitted)?;
            if report.len() > shells::MAX_REGISTRY_BYTES {
                bail!("dashboard omission report exceeds 16 MiB");
            }
            write_bytes(zip, options, OMISSIONS, &report)?;
        }
        if shell.join("registry-v2.json").try_exists()? {
            let bytes = serde_json::to_vec(&registry)?;
            Registry::decode(&bytes)?;
            write_bytes(zip, options, "shell/registry-v2.json", &bytes)?;
        }
        add_tree(zip, options, "shell/bundles", &shell.join("bundles"), &[])?;
        for item in registry.products.values() {
            for release in &item.releases {
                let folder = format!("generations/{}", release.generation);
                let root = shell.join(&folder);
                // The initial scan may precede a long module-data copy.
                // Archive exactly the verified bytes, never a later reopen.
                let files = shells::verified_files(&root, &item.origin, release)?;
                let mut add = |relative: &str, bytes: &[u8]| {
                    write_bytes(zip, options, &format!("shell/{folder}/{relative}"), bytes)
                };
                add("manifest.json", &serde_json::to_vec(&release.manifest)?)?;
                if item.origin != shells::Origin::Local {
                    let mut bytes = Vec::new();
                    let limit = crate::shells::MAX_METADATA_BYTES * 4;
                    crate::util::open_read_beneath(&root, Path::new("proof.json"))?
                        .take(limit as u64 + 1)
                        .read_to_end(&mut bytes)?;
                    if bytes.len() > limit {
                        bail!("publisher proof exceeds size limit");
                    }
                    serde_json::from_slice::<shells::Proof>(&bytes)?
                        .verify(&item.origin, &release.manifest)?;
                    add("proof.json", &bytes)?;
                }
                for (path, bytes) in files {
                    add(&format!("web/{path}"), &bytes)?;
                }
            }
        }
        Ok(())
    })?;
    Ok((output, descriptions))
}

pub fn create_support_bundle(
    paths: &Paths,
    config: &Config,
    destination: &Path,
) -> Result<PathBuf> {
    create_support_bundle_with_source(paths, config, destination, false)
}

/// Archive-relative paths only, including any TASK.md/AGENTS.md files when
/// source is requested. Preview and creation use the same allow/exclude rules.
pub fn support_preview(paths: &Paths, include_source: bool) -> Result<Vec<String>> {
    let mut names = vec!["config.redacted.toml".to_owned(), "doctor.txt".to_owned()];
    names.extend(support_files(paths, include_source)?.into_keys());
    Ok(names)
}

pub fn create_support_bundle_with_source(
    paths: &Paths,
    config: &Config,
    destination: &Path,
    include_source: bool,
) -> Result<PathBuf> {
    let files = support_files(paths, include_source)?;
    let mut redacted = config.clone();
    redacted.server.web_dir = config.server.web_dir.as_ref().map(|_| "[redacted]".into());
    for field in [
        &mut redacted.shell.repository,
        &mut redacted.shell.public_key,
        &mut redacted.update.repository,
        &mut redacted.update.public_key,
    ] {
        if !field.is_empty() {
            *field = "[redacted]".into();
        }
    }
    redacted.agent = config.agent.known_settings();
    redacted.peer_token = Some("[redacted]".into());
    for peer in &mut redacted.peers {
        peer.token = "[redacted]".into();
    }
    for value in redacted.agent.env.values_mut() {
        *value = "[redacted]".into();
    }
    if !redacted.agent.args.is_empty() {
        redacted.agent.args = vec!["[redacted]".into()];
    }
    for mount in &mut redacted.proxy {
        mount.base_url = crate::config::redact_url_userinfo(&mount.base_url);
    }
    let config_text = toml::to_string_pretty(&redacted)?;
    let mut doctor = String::new();
    doctor.push_str(&format!("orqella {}\n", env!("CARGO_PKG_VERSION")));
    doctor.push_str(&format!("config: {}\n", paths.config_file.display()));
    doctor.push_str(&format!("data: {}\n", paths.data_dir.display()));
    doctor.push_str(&format!("dashboard: {}\n", config.server.dashboard));
    match crate::shells::store::Registry::read(paths) {
        Ok(registry) => {
            let shell = crate::shells::resolve(paths, config);
            let installs = registry.products.values();
            doctor.push_str(&format!(
                "shell: {:?} {} (embedded {}, schema {}); {} installations, {} pinned, {} revoked\n",
                shell.source, shell.version, shell.bundled_version, crate::shells::BUNDLE_SCHEMA,
                registry.products.len(), installs.clone().filter(|item| item.pinned).count(),
                installs.filter(|item| item.revoked).count()
            ));
        }
        Err(_) => doctor.push_str("shell: invalid registry; offline reset available\n"),
    }
    doctor.push_str(&format!("origin: {}\n", config.origin()));
    doctor.push_str(&format!(
        "git: {}\n",
        if crate::util::git_available() {
            "available"
        } else {
            "missing"
        }
    ));
    doctor.push_str(&format!("proxy mounts: {}\n", config.proxy.len()));
    doctor.push_str(&format!(
        "machines: {} ({} routes)\n",
        config.machine_ids().len(),
        config.peers.len()
    ));
    create_archive(destination, |zip| {
        let options = deflated();
        write_bytes(zip, options, "config.redacted.toml", config_text.as_bytes())?;
        write_bytes(zip, options, "doctor.txt", doctor.as_bytes())?;
        for (name, file) in files {
            match file {
                SupportFile::Module(relative) => {
                    let mut file = crate::util::open_read_beneath(&paths.modules_dir, &relative)?;
                    zip.start_file(name, options.unix_permissions(0o600))?;
                    std::io::copy(&mut file, zip)?;
                }
                SupportFile::Log(text) => write_bytes(zip, options, &name, text.as_bytes())?,
            }
        }
        Ok(())
    })
}

/// Maximum bytes copied from any single log. Support bundles are for triage,
/// not archival, and the last few pages are what matters.
const LOG_TAIL_BYTES: u64 = 32 * 1024;

fn module_ids(root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
}

enum SupportFile {
    Module(PathBuf),
    Log(String),
}

fn support_files(paths: &Paths, include_source: bool) -> Result<BTreeMap<String, SupportFile>> {
    let mut files = BTreeMap::new();
    add_log_tail(
        &mut files,
        "logs/update.log",
        &paths.data_dir.join("update.log"),
    )?;
    if let Ok(entries) = fs::read_dir(&paths.logs_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type()?.is_file()
                && path.extension().is_some_and(|ext| ext == "log")
                && let Some(name) = path.file_name().and_then(|name| name.to_str())
            {
                add_log_tail(&mut files, &format!("logs/{name}"), &path)?;
            }
        }
    }
    for module in module_ids(&paths.modules_dir) {
        let root = paths.modules_dir.join(&module);
        add_log_tail(
            &mut files,
            &format!("logs/modules/{module}/sidecar.log"),
            &root.join("sidecar.log"),
        )?;
        if include_source {
            visit_tree(
                &root,
                &root,
                &[
                    "*.log",
                    "target",
                    "node_modules",
                    ".venv",
                    ".git",
                    ".config",
                    ".cache",
                    ".local",
                    ".env.*",
                    "secrets.*",
                    "credentials.*",
                    "*.pem",
                    "*.key",
                    "*.p12",
                    "*.pfx",
                    "id_rsa",
                    "id_ed25519",
                    "id_mldsa44_ed25519",
                ],
                true,
                &mut |path| {
                    let relative = path.strip_prefix(&paths.modules_dir)?;
                    let name = format!("modules/{}", relative.to_string_lossy().replace('\\', "/"));
                    validated_parts(&name)?;
                    files.insert(name, SupportFile::Module(relative.to_owned()));
                    Ok(())
                },
            )?;
        } else if root
            .join("module.toml")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
        {
            files.insert(
                format!("modules/{module}/module.toml"),
                SupportFile::Module(Path::new(&module).join("module.toml")),
            );
        }
    }
    Ok(files)
}

fn add_log_tail(files: &mut BTreeMap<String, SupportFile>, name: &str, path: &Path) -> Result<()> {
    if !path
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_file())
    {
        return Ok(());
    }
    let Ok(mut file) = crate::util::open_read_no_follow(path) else {
        return Ok(());
    };
    let length = file.metadata()?.len();
    if length > LOG_TAIL_BYTES {
        file.seek(SeekFrom::End(-(LOG_TAIL_BYTES as i64)))?;
    }
    let mut bytes = Vec::new();
    file.take(LOG_TAIL_BYTES).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let redacted = redact_log(&text);
    if !redacted.trim().is_empty() {
        files.insert(name.to_owned(), SupportFile::Log(redacted));
    }
    Ok(())
}

/// Logs can contain module tokens, admin tokens, or Authorization headers.
/// Replace any line that looks like it carries a secret. This is deliberately
/// conservative: losing a line is better than leaking a credential.
fn redact_log(text: &str) -> String {
    const MARKERS: &[&str] = &[
        "authorization:",
        "bearer ",
        "cookie:",
        "set-cookie:",
        "api_key",
        "apikey",
        "password",
        "secret",
        "token",
        "x-orqella-admin-token",
        "x-orqella-module-token",
        "x-orqella-peer-token",
        "https://",
        "http://",
        "__orqella_",
        "shell.update",
        "automatic shell update failed",
    ];
    text.lines()
        .map(|line| {
            let lowered = line.to_ascii_lowercase();
            if MARKERS.iter().any(|marker| lowered.contains(marker)) {
                "[redacted log line]\n".to_string()
            } else {
                format!("{line}\n")
            }
        })
        .collect()
}

fn add_file<W: Write + Seek>(
    zip: &mut ZipWriter<W>,
    options: SimpleFileOptions,
    name: &str,
    path: &Path,
) -> Result<()> {
    if !path.is_file() {
        return Ok(());
    }
    zip.start_file(name, with_mode(options, path))?;
    let mut file = std::fs::File::open(path)?;
    std::io::copy(&mut file, zip)?;
    Ok(())
}

fn excluded_name(name: &str, exclude: &str) -> bool {
    if let Some(suffix) = exclude.strip_prefix("*.") {
        return name.ends_with(&format!(".{suffix}"));
    }
    if let Some(prefix) = exclude.strip_suffix(".*") {
        return name == prefix || name.starts_with(&format!("{prefix}."));
    }
    name == exclude
}

fn add_tree<W: Write + Seek>(
    zip: &mut ZipWriter<W>,
    options: SimpleFileOptions,
    prefix: &str,
    root: &Path,
    excludes: &[&str],
) -> Result<()> {
    if !root.is_dir() {
        return Ok(());
    }
    visit_tree(root, root, excludes, false, &mut |path| {
        let relative = path.strip_prefix(root)?;
        let archive_name = format!("{prefix}/{}", relative.to_string_lossy().replace('\\', "/"));
        zip.start_file(archive_name, with_mode(options, path))?;
        let mut file = crate::util::open_read_beneath(root, relative)?;
        std::io::copy(&mut file, zip)?;
        Ok(())
    })
}

fn visit_tree(
    root: &Path,
    dir: &Path,
    excludes: &[&str],
    skip_module_data: bool,
    visit: &mut impl FnMut(&Path) -> Result<()>,
) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy().to_ascii_lowercase();
        if excludes.iter().any(|exclude| excluded_name(&name, exclude)) {
            continue;
        }
        let path = entry.path();
        if skip_module_data && dir == root && name == "data" {
            continue;
        }
        if entry.file_type()?.is_dir() {
            visit_tree(root, &path, excludes, skip_module_data, visit)?;
        } else if entry.file_type()?.is_file() {
            visit(&path)?;
        }
    }
    Ok(())
}

fn write_bytes<W: Write + Seek>(
    zip: &mut ZipWriter<W>,
    options: SimpleFileOptions,
    name: &str,
    bytes: &[u8],
) -> Result<()> {
    zip.start_file(name, options.unix_permissions(0o600))?;
    zip.write_all(bytes)?;
    Ok(())
}

/// What a backup archive contains. Computed without touching local state, so
/// the CLI can describe the restore before asking for confirmation.
#[derive(Debug, Default, Clone)]
pub struct BackupSummary {
    pub files: usize,
    pub bytes: u64,
    pub modules: Vec<String>,
    pub module_data_files: usize,
    pub custom_themes: usize,
    pub has_config: bool,
    pub has_theme_override: bool,
    pub has_state: bool,
    pub has_dashboards: bool,
    pub has_audit: bool,
    pub has_signing_key: bool,
    pub shell_releases: usize,
    pub shell_omissions: Vec<String>,
}

#[derive(Debug, Default, Clone)]
pub struct RestoreReport {
    pub files: usize,
    pub bytes: u64,
    pub modules: Vec<String>,
    pub module_data_files: usize,
    pub custom_themes: usize,
    pub shell_notes: Vec<String>,
    pub blocked_pairings: usize,
    pub kept_private: usize,
    pub skipped_private: usize,
    pub protected_peer_secret: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Config,
    ThemeOverride,
    Theme,
    State,
    Pairing,
    Dashboards,
    Audit,
    ModuleSigningKey,
    Module,
    ModuleData,
    Retained,
    Shell,
}

struct PlannedEntry {
    index: usize,
    kind: EntryKind,
    /// Path relative to the restore staging root. Every component has already
    /// been checked for traversal and platform-specific path tricks.
    relative: PathBuf,
    size: u64,
    mode: Option<u32>,
}

/// Inspect a backup without modifying the installation. A support bundle is
/// rejected: it is redacted and must never be treated as a restore artifact.
pub fn inspect_backup(path: &Path) -> Result<BackupSummary> {
    inspect_contents(path, false)
}

/// Also stream every restorable file to EOF, including opaque module data.
/// The same file handle is used for inventory, store and payload checks.
pub fn verify_backup(path: &Path) -> Result<BackupSummary> {
    inspect_contents(path, true)
}

// Historical evidence only. Never publish the archive path, inventory, or
// credentials. This receipt is local and is not part of the restored state.
#[derive(Serialize, Deserialize)]
pub struct CreationReceipt {
    machine_id: String,
    verified_at: String,
    files: usize,
    shell_omissions: usize,
    has_dashboards: bool,
    has_state: bool,
}

pub fn record_creation(paths: &Paths, summary: &BackupSummary) -> Result<()> {
    let config: Config = toml::from_str(&fs::read_to_string(&paths.config_file)?)?;
    let record = CreationReceipt {
        machine_id: config.machine_id,
        verified_at: crate::util::now_iso(),
        files: summary.files,
        shell_omissions: summary.shell_omissions.len(),
        has_dashboards: summary.has_dashboards,
        has_state: summary.has_state,
    };
    crate::util::write_atomic(
        &paths.data_dir.join("backup-receipt.json"),
        &serde_json::to_vec(&record)?,
    )
}

pub fn last_creation(paths: &Paths, machine_id: &str) -> Option<CreationReceipt> {
    let file =
        crate::util::open_read_no_follow(&paths.data_dir.join("backup-receipt.json")).ok()?;
    let record: CreationReceipt = serde_json::from_reader(file.take(4096)).ok()?;
    (!machine_id.is_empty() && record.machine_id == machine_id).then_some(record)
}

fn inspect_contents(path: &Path, read_all: bool) -> Result<BackupSummary> {
    let label = path.display().to_string();
    let mut archive = open_archive(path)?;
    let planned = plan_restore(&mut archive, &label)?;
    let shell_omissions = validate_shell_inventory(&mut archive, &planned, true)?;
    validate_stores(&planned, &label, |entry| {
        let mut bytes = Vec::new();
        archive
            .by_index(entry.index)?
            .take(entry.size.saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 != entry.size {
            bail!("unexpected size for {}", entry.relative.display());
        }
        Ok(bytes)
    })?;
    if read_all {
        for entry in &planned {
            let mut file = archive
                .by_index(entry.index)?
                .take(entry.size.saturating_add(1));
            let actual = std::io::copy(&mut file, &mut std::io::sink())
                .with_context(|| format!("cannot read {}", entry.relative.display()))?;
            if actual != entry.size {
                bail!("unexpected size for {}", entry.relative.display());
            }
        }
    }
    Ok(BackupSummary {
        shell_omissions,
        ..summarize(&planned)
    })
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ShellDamage {
    pub releases: Vec<String>,
    pub protected_review: Option<String>,
    revision: uuid::Uuid,
}

impl ShellDamage {
    fn check(paths: &Paths, registry: &mut Registry) -> Result<Self> {
        use sha2::{Digest, Sha256};
        let omitted = registry.verified_subset(paths);
        let revision = registry.revision;
        let protected_review = if omitted.iter().any(Omission::protected) {
            let review = serde_json::to_vec(&("shell.quarantine.v1", revision, &omitted))?;
            Some(hex::encode(Sha256::digest(review)))
        } else {
            None
        };
        Ok(Self {
            revision,
            protected_review,
            releases: omitted
                .iter()
                .map(Omission::description)
                .collect::<Result<_>>()?,
        })
    }
}

pub fn review_shell_damage(paths: &Paths) -> Result<ShellDamage> {
    let _lock = restore_lock(paths)?;
    let _shell_lock = shells::lock(paths)?;
    recover_locked(paths)?;
    ShellDamage::check(paths, &mut Registry::read(paths)?)
}

/// Replace the local configuration, themes, module store, modules, and module
/// data with the contents of `source`.
///
/// Stage each replacement on its own filesystem. Keep every displaced target
/// until all the swaps have committed, including removals of optional files.
pub fn restore_backup(paths: &Paths, source: &Path) -> Result<RestoreReport> {
    restore_backup_reviewed(paths, source, None)
}

pub fn restore_backup_reviewed(
    paths: &Paths,
    source: &Path,
    quarantine: Option<(&ShellDamage, Option<&str>)>,
) -> Result<RestoreReport> {
    let _lock = restore_lock(paths)?;
    let _shell_lock = crate::shells::store::lock(paths)?;
    recover_locked(paths)?;
    let label = source.display().to_string();
    let mut archive = open_archive(source)?;
    let planned = plan_restore(&mut archive, &label)?;
    // Restore verifies the bytes again from the staged tree before commit.
    let omissions = validate_shell_inventory(&mut archive, &planned, false)?;
    let mut current = Registry::read(paths).context("cannot verify destination shell policy")?;
    let default = current.default.clone();
    let damage = ShellDamage::check(paths, &mut current)?;
    match quarantine {
        Some((review, confirmation))
            if review != &damage || confirmation != damage.protected_review.as_deref() =>
        {
            bail!(
                "damaged dashboard review changed or missing protected confirmation; review again"
            );
        }
        None if !damage.releases.is_empty() => {
            bail!(
                "repair damaged dashboard releases or review quarantine:\n{}",
                damage.releases.join("\n")
            );
        }
        _ => {}
    }
    let mut summary = summarize(&planned);
    let mut transaction = Transaction::prepare(paths, &planned)?;
    let mut directories = BTreeSet::new();
    for entry in &planned {
        if entry.relative == Path::new(OMISSIONS) {
            summary.files -= 1;
            summary.bytes -= entry.size;
            continue;
        }
        let target = transaction.staged_file(&entry.relative)?;
        let parent = target.parent().context("missing restore parent")?;
        fs::create_dir_all(parent)?;
        for directory in parent
            .ancestors()
            .take(entry.relative.components().count() - 1)
        {
            if !directories.insert(directory.to_path_buf()) {
                break;
            }
        }
        let zip_file = archive
            .by_index(entry.index)
            .with_context(|| format!("could not read {} from {label}", entry.relative.display()))?;
        let mut output = create_private_file(&target)?;
        let size = std::io::copy(
            &mut zip_file.take(entry.size.saturating_add(1)),
            &mut output,
        )
        .with_context(|| format!("could not extract {}", entry.relative.display()))?;
        if size != entry.size {
            bail!("unexpected size for {}", entry.relative.display());
        }
        if entry.relative.components().count() > 1 {
            apply_file_mode(&target, entry.mode)?;
        }
        output.sync_all()?;
    }
    drop(archive);
    validate_stores(&planned, &label, |entry| {
        Ok(fs::read(transaction.staged_file(&entry.relative)?)?)
    })?;
    let mut shell_notes = shells::reconcile_restore(
        paths,
        &current,
        current.default != default,
        &transaction.staged_file(Path::new("shell"))?,
        &mut directories,
    )?;
    shell_notes.extend(
        omissions
            .into_iter()
            .map(|s| format!("Not included in this backup: {s}")),
    );
    if !damage.releases.is_empty() {
        transaction.quarantine_shell(paths)?;
        shell_notes.push(format!(
            "Previous dashboard store retained in shell-quarantine/{}/",
            transaction.journal.id
        ));
        shell_notes.extend(
            damage
                .releases
                .into_iter()
                .map(|s| format!("Damaged copy set aside: {s}")),
        );
    }
    crate::modules::store::reconcile_restored_grants(
        &transaction.staged_file(Path::new("state.json"))?,
        &transaction.staged_file(Path::new("modules"))?,
    )?;
    // A backup cannot point the destination at a development directory,
    // authorize a new update signer, or turn on automatic installation.
    let config_path = transaction.staged_file(Path::new("config.toml"))?;
    let mut config: toml::Value = toml::from_str(&fs::read_to_string(&config_path)?)?;
    let destination = fs::read_to_string(&paths.config_file)
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok());
    let pairings = crate::pairing::history::reconcile_restore(
        &paths.data_dir.join("paired-devices.json"),
        &transaction.staged_file(Path::new("paired-devices.json"))?,
        &mut config,
        destination.as_ref(),
    )?;
    if pairings.kept_private != 0 {
        // Reconciliation can stage a new file even for a config-only ZIP.
        transaction
            .journal
            .incoming
            .insert("paired-devices.json".into());
    }
    let mut changed = pairings.protected_secret || pairings.removed_routes;
    if let Some(server) = config.get_mut("server").and_then(toml::Value::as_table_mut) {
        changed |= server.remove("web_dir").is_some();
    }
    for (section, fields) in [
        ("update", &["repository", "public_key"][..]),
        ("shell", &["repository", "public_key", "auto_apply"][..]),
    ] {
        let local = destination.as_ref().and_then(|cfg| cfg.get(section));
        let table = config.as_table_mut().context("invalid configuration")?;
        if !table.contains_key(section) && local.is_none() {
            continue;
        }
        let restored = table
            .entry(section)
            .or_insert_with(|| toml::Value::Table(Default::default()))
            .as_table_mut()
            .context("invalid update policy")?;
        for field in fields {
            let prior = local.and_then(|settings| settings.get(*field));
            if restored.get(*field) != prior {
                if let Some(value) = prior {
                    restored.insert((*field).into(), value.clone());
                } else {
                    restored.remove(*field);
                }
                changed = true;
            }
        }
        if section == "shell"
            && local
                .and_then(|s| s.get("auto_check"))
                .and_then(toml::Value::as_bool)
                == Some(false)
        {
            restored.insert("auto_check".into(), toml::Value::Boolean(false));
            changed = true;
        }
    }
    if changed {
        let rendered = toml::to_string_pretty(&config)?;
        toml::from_str::<Config>(&rendered).context("invalid destination update policy")?;
        crate::util::write_atomic(&config_path, rendered.as_bytes())?;
    }
    // Flush nested entries before their parents and the journal.
    for directory in directories.iter().rev() {
        sync_dir(directory)?;
    }
    transaction.commit(paths)?;
    Ok(RestoreReport {
        blocked_pairings: pairings.blocked_pairings,
        kept_private: pairings.kept_private,
        skipped_private: pairings.skipped_private,
        protected_peer_secret: pairings.protected_secret,
        shell_notes,
        files: summary.files,
        bytes: summary.bytes,
        modules: summary.modules,
        module_data_files: summary.module_data_files,
        custom_themes: summary.custom_themes,
    })
}

const JOURNAL: &str = "restore-journal.json";

fn restore_lock(paths: &Paths) -> Result<fs::File> {
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(paths.data_dir.join("restore.lock"))?;
    // Serialize startup and backup commands. Even a momentary overlap (e.g.
    // an inherited descriptor between fork and exec) must not abort startup.
    lock.lock().context("could not lock the restore journal")?;
    Ok(lock)
}

/// Call immediately after Paths::discover(), before loading or creating config.
pub fn recover_interrupted_restore(paths: &Paths) -> Result<()> {
    let _lock = restore_lock(paths)?;
    let _shell_lock = crate::shells::store::lock(paths)?;
    recover_locked(paths)?;
    // A damaged shell registry must not block startup or the offline reset.
    if let Err(error) = crate::shells::store::recover_publication(paths) {
        tracing::warn!(%error, "shell cleanup deferred; retaining generations");
    }
    Ok(())
}

fn recover_locked(paths: &Paths) -> Result<()> {
    let path = paths.data_dir.join(JOURNAL);
    if !path.try_exists()? {
        return Ok(());
    }
    let journal: Journal = serde_json::from_reader(crate::util::open_read_no_follow(&path)?)
        .context("invalid restore journal; refusing to load partial state")?;
    let mut tx = Transaction::from_journal(paths, journal)?;
    tx.rollback(paths)
        .context("could not recover interrupted restore")
}

// Journal entries are local names, never paths supplied to rename/remove.
#[derive(Serialize, Deserialize)]
struct Journal {
    id: uuid::Uuid,
    original: BTreeSet<String>,
    incoming: BTreeSet<String>,
    #[serde(default)]
    quarantine_shell: bool,
}

struct Swap {
    name: &'static str,
    target: PathBuf,
    stage: PathBuf,
    directory: bool,
}

struct Transaction {
    journal: Journal,
    swaps: Vec<Swap>,
    // Once the journal is published, only a durable commit or rollback may
    // release the previous generation, even if rollback itself fails.
    cleanup: bool,
}

impl Drop for Transaction {
    fn drop(&mut self) {
        if self.cleanup {
            for swap in &self.swaps {
                if let Err(error) = fs::remove_dir_all(&swap.stage) {
                    tracing::warn!(%error, path = %swap.stage.display(), "restore cleanup failed");
                }
            }
        }
    }
}

impl Transaction {
    fn targets(paths: &Paths, journal: &Journal) -> Vec<Swap> {
        let data = &paths.data_dir;
        [
            ("config.toml", paths.config_file.clone(), false),
            ("theme.css", paths.config_dir.join("theme.css"), false),
            ("state.json", paths.state_file.clone(), false),
            ("dashboards.json", data.join("dashboards.json"), false),
            ("audit.jsonl", data.join("audit.jsonl"), false),
            (
                "paired-devices.json",
                data.join("paired-devices.json"),
                false,
            ),
            (signing::KEY_FILE, signing::key_path(paths), false),
            ("themes", paths.config_dir.join("themes"), true),
            ("modules", paths.modules_dir.clone(), true),
            ("module-data", data.join("module-data"), true),
            ("retained-modules", data.join("retained-modules"), true),
            ("shell", paths.shell_dir(), true),
        ]
        .into_iter()
        // Older backups should keep a local machine's signing key.
        .filter(|(name, _, _)| *name != signing::KEY_FILE || journal.incoming.contains(*name))
        .map(|(name, target, directory)| Swap {
            stage: target.with_file_name(format!(".restore-{}-{name}", journal.id)),
            name,
            target,
            directory,
        })
        .collect()
    }

    fn prepare(paths: &Paths, entries: &[PlannedEntry]) -> Result<Self> {
        let incoming = entries
            .iter()
            .filter_map(|entry| entry.relative.iter().next())
            .map(|name| name.to_string_lossy().into_owned())
            .collect();
        let mut tx = Self {
            journal: Journal {
                id: uuid::Uuid::new_v4(),
                original: BTreeSet::new(),
                incoming,
                quarantine_shell: false,
            },
            swaps: Vec::new(),
            cleanup: true,
        };
        for swap in Self::targets(paths, &tx.journal) {
            match fs::symlink_metadata(&swap.target) {
                Ok(meta)
                    if (swap.directory && meta.is_dir()) || (!swap.directory && meta.is_file()) =>
                {
                    tx.journal.original.insert(swap.name.into());
                }
                Ok(_) => bail!(
                    "refusing symlink or wrong file type at {}",
                    swap.target.display()
                ),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            fs::create_dir(&swap.stage)?;
            tx.swaps.push(swap);
            let swap = tx.swaps.last().expect("just pushed");
            crate::util::restrict_dir(&swap.stage)?;
            if swap.directory {
                fs::create_dir(swap.stage.join("new"))?;
                crate::util::restrict_dir(&swap.stage.join("new"))?;
            }
        }
        Ok(tx)
    }

    fn from_journal(paths: &Paths, journal: Journal) -> Result<Self> {
        if journal.quarantine_shell
            && !paths
                .data_dir
                .join("shell-quarantine")
                .symlink_metadata()?
                .is_dir()
        {
            bail!("unsafe restore quarantine");
        }
        let swaps = Self::targets(paths, &journal);
        for swap in &swaps {
            if !fs::symlink_metadata(&swap.stage)?.is_dir() {
                bail!("invalid restore staging directory {}", swap.stage.display());
            }
        }
        Ok(Self {
            journal,
            swaps,
            cleanup: false,
        })
    }

    fn staged_file(&self, relative: &Path) -> Result<PathBuf> {
        let swap = self
            .swaps
            .iter()
            .find(|swap| relative.starts_with(swap.name))
            .context("unknown restore destination")?;
        let mut path = swap.stage.join("new");
        if swap.directory {
            path.push(relative.strip_prefix(swap.name)?);
        }
        Ok(path)
    }

    fn quarantine_shell(&mut self, paths: &Paths) -> Result<()> {
        let root = shells::quarantine_dir(paths)?;
        if root.join(self.journal.id.to_string()).try_exists()?
            || !self.journal.original.contains("shell")
        {
            bail!("cannot reserve dashboard quarantine");
        }
        self.journal.quarantine_shell = true;
        Ok(())
    }

    // Move the old store in one rename. A durable journal still rolls it
    // back on interruption; a committed restore never cleans up quarantine.
    fn previous(&self, swap: &Swap) -> PathBuf {
        if self.journal.quarantine_shell && swap.name == "shell" {
            swap.target
                .with_file_name("shell-quarantine")
                .join(self.journal.id.to_string())
        } else {
            swap.stage.join("old")
        }
    }

    fn publish(&mut self, paths: &Paths) -> Result<()> {
        for swap in &self.swaps {
            sync_dir(&swap.stage)?;
            sync_dir(swap.target.parent().context("missing target parent")?)?;
        }
        let path = paths.data_dir.join(JOURNAL);
        let bytes = serde_json::to_vec(&self.journal)?;
        self.cleanup = false;
        if let Err(error) = crate::util::write_atomic(&path, &bytes) {
            self.cleanup = matches!(path.try_exists(), Ok(false));
            return Err(error);
        }
        sync_dir(&paths.data_dir)
    }

    fn install(&self, swap: &Swap) -> Result<()> {
        if self.journal.original.contains(swap.name) {
            let old = self.previous(swap);
            fs::rename(&swap.target, &old)?;
            sync_dir(old.parent().context("missing previous store parent")?)?;
        }
        if swap.directory || self.journal.incoming.contains(swap.name) {
            fs::rename(swap.stage.join("new"), &swap.target)?;
            sync_dir(&swap.stage)?;
        }
        sync_dir(swap.target.parent().context("missing target parent")?)
    }

    fn commit(&mut self, paths: &Paths) -> Result<()> {
        self.publish(paths)?;
        let result = self
            .swaps
            .iter()
            .try_for_each(|swap| {
                self.install(swap)
                    .with_context(|| format!("could not install {}", swap.target.display()))
            })
            .and_then(|()| self.finish(paths));
        if let Err(error) = result {
            self.rollback(paths).with_context(|| {
                format!("restore failed ({error:#}); rollback incomplete, journal retained")
            })?;
            return Err(error);
        }
        Ok(())
    }

    fn rollback(&mut self, paths: &Paths) -> Result<()> {
        // An old path exists iff the original was moved and hasn't yet been
        // restored. Originals that never existed must also be absent on retry.
        for swap in self.swaps.iter().rev() {
            let old = self.previous(swap);
            let had_original = self.journal.original.contains(swap.name);
            let displaced = old.try_exists()?;
            let installed_new = !had_original
                && (swap.directory || self.journal.incoming.contains(swap.name))
                && !swap.stage.join("new").try_exists()?;
            if displaced || installed_new {
                if swap.target.try_exists()? {
                    fs::rename(
                        &swap.target,
                        swap.stage.join(format!("discard-{}", uuid::Uuid::new_v4())),
                    )?;
                }
                if displaced {
                    fs::rename(&old, &swap.target)?;
                    sync_dir(old.parent().context("missing previous store parent")?)?;
                }
            } else if had_original && !swap.target.try_exists()? {
                bail!("missing previous {}", swap.target.display());
            }
            sync_dir(swap.target.parent().context("missing target parent")?)?;
            sync_dir(&swap.stage)?;
        }
        self.finish(paths)
    }

    fn finish(&mut self, paths: &Paths) -> Result<()> {
        fs::remove_file(paths.data_dir.join(JOURNAL))?;
        // The journal unlink is the commit point. If it cannot be flushed,
        // never destroy the earlier generation or start a second rollback.
        match sync_dir(&paths.data_dir) {
            Ok(()) => self.cleanup = true,
            Err(error) => {
                tracing::warn!(%error, "retained restore staging after journal sync failed")
            }
        }
        Ok(())
    }
}

fn open_archive(path: &Path) -> Result<ZipArchive<std::fs::File>> {
    let file = std::fs::File::open(path)
        .with_context(|| format!("could not open backup {}", path.display()))?;
    ZipArchive::new(file).with_context(|| format!("could not read backup zip {}", path.display()))
}

fn plan_restore(archive: &mut ZipArchive<std::fs::File>, label: &str) -> Result<Vec<PlannedEntry>> {
    let mut planned = Vec::new();
    let mut seen = BTreeSet::new();
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .with_context(|| format!("could not read entry {index} from {label}"))?;
        let name = entry
            .name()
            .with_context(|| format!("{label} contains an entry with an invalid name"))?
            .to_string();
        if entry.is_symlink() {
            bail!("{label} contains a symlink entry {name:?}; refusing to restore it");
        }
        if entry.is_dir() {
            let directory = name.trim_end_matches('/');
            if !directory.is_empty() {
                validated_parts(directory)?;
            }
            continue;
        }
        // A retired seed is not restore material. Keep the surrounding user
        // data recoverable without extracting or decoding that identity.
        if name == "module-signing.key" {
            continue;
        }
        let (kind, relative) = classify_entry(&name)?;
        if !seen.insert(relative.clone()) {
            bail!("{label} contains duplicate entry {name:?}");
        }
        planned.push(PlannedEntry {
            index,
            kind,
            relative,
            size: entry.size(),
            mode: entry.unix_mode(),
        });
    }
    if !planned.iter().any(|entry| entry.kind == EntryKind::Config) {
        bail!("{label} is not an Orqella backup: it has no config.toml");
    }
    Ok(planned)
}

// Check the exact file list before extraction. Backups must not supply cached
// update reviews, unreferenced generations, temporary files, or locks.
fn validate_shell_inventory(
    archive: &mut ZipArchive<fs::File>,
    entries: &[PlannedEntry],
    inspect: bool,
) -> Result<Vec<String>> {
    use crate::shells::MAX_METADATA_BYTES;
    use crate::shells::store::{Origin, Proof, Registry};
    let mut files = entries
        .iter()
        .filter(|entry| entry.kind == EntryKind::Shell)
        .map(|entry| (entry.relative.clone(), entry))
        .collect::<BTreeMap<_, _>>();
    files.remove(Path::new("shell/current.json"));
    files.retain(|path, _| !path.starts_with("shell/bundles"));
    let mut report = None;
    let mut omissions = Vec::new();
    if let Some(record) = files.remove(Path::new(OMISSIONS)) {
        if record.size > shells::MAX_REGISTRY_BYTES as u64
            || !files.contains_key(Path::new("shell/registry-v2.json"))
        {
            bail!("invalid dashboard omission report");
        }
        let mut bytes = Vec::new();
        archive
            .by_index(record.index)?
            .take(record.size + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 != record.size {
            bail!("unexpected dashboard omission report size");
        }
        report = Some(serde_json::from_slice::<Vec<Omission>>(&bytes)?);
    }
    if let Some(record) = files.remove(Path::new("shell/registry-v2.json")) {
        if record.size > crate::shells::store::MAX_REGISTRY_BYTES as u64 {
            bail!("backup shell registry exceeds 16 MiB");
        }
        let mut bytes = Vec::new();
        archive
            .by_index(record.index)?
            .take(record.size + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 != record.size {
            bail!("unexpected shell registry size");
        }
        let registry = Registry::decode(&bytes)?;
        if let Some(report) = report {
            Omission::validate_report(&report, &registry)?;
            omissions = report
                .iter()
                .map(Omission::description)
                .collect::<Result<_>>()?;
        }
        for item in registry.products.values() {
            for release in &item.releases {
                let folder =
                    PathBuf::from("shell/generations").join(release.generation.to_string());
                let mut require = |path: &str, size: Option<usize>| -> Result<Vec<u8>> {
                    let entry = files
                        .remove(&folder.join(path))
                        .context("missing shell generation file")?;
                    let max = if path == "proof.json" {
                        MAX_METADATA_BYTES * 4
                    } else {
                        MAX_METADATA_BYTES
                    };
                    if size.map_or(entry.size > max as u64, |size| size as u64 != entry.size) {
                        bail!(
                            "wrong size for shell generation file {}",
                            entry.relative.display()
                        );
                    }
                    let mut bytes = Vec::new();
                    if inspect {
                        archive
                            .by_index(entry.index)?
                            .take(entry.size + 1)
                            .read_to_end(&mut bytes)?;
                        if bytes.len() as u64 != entry.size {
                            bail!("invalid shell file length: {}", entry.relative.display());
                        }
                    }
                    Ok(bytes)
                };
                let metadata = require("manifest.json", None)?;
                if inspect
                    && serde_json::from_slice::<crate::shells::ShellManifest>(&metadata)?
                        != release.manifest
                {
                    bail!("backup shell manifest mismatch");
                }
                if item.origin != Origin::Local {
                    let proof = require("proof.json", None)?;
                    if inspect {
                        serde_json::from_slice::<Proof>(&proof)?
                            .verify(&item.origin, &release.manifest)?;
                    }
                }
                let mut tree = BTreeMap::new();
                for asset in &release.manifest.assets {
                    let bytes = require(&format!("web/{}", asset.path), Some(asset.size))?;
                    if inspect {
                        tree.insert(asset.path.clone(), bytes.into());
                    }
                }
                if inspect {
                    release.manifest.verify_files(&tree)?;
                }
            }
        }
    }
    if let Some(path) = files.keys().next() {
        bail!("unexpected shell file in backup: {}", path.display());
    }
    Ok(omissions)
}

/// Reject absolute paths, traversal, and names that mean something different
/// on Windows. Archive names are always forward-slash separated.
fn validated_parts(name: &str) -> Result<Vec<&str>> {
    if name.is_empty() {
        bail!("archive contains an empty entry name");
    }
    if name.contains('\\') || name.contains('\0') {
        bail!("archive entry {name:?} is not a safe relative path");
    }
    let parts: Vec<&str> = name.split('/').collect();
    for part in &parts {
        if part.is_empty() || *part == "." || *part == ".." || part.contains(':') {
            bail!("archive entry {name:?} is not a safe relative path");
        }
    }
    Ok(parts)
}

fn classify_entry(name: &str) -> Result<(EntryKind, PathBuf)> {
    let parts = validated_parts(name)?;
    let kind = match parts[0] {
        "config.toml" if parts.len() == 1 => EntryKind::Config,
        "theme.css" if parts.len() == 1 => EntryKind::ThemeOverride,
        "themes" if parts.len() >= 2 => EntryKind::Theme,
        "state.json" if parts.len() == 1 => EntryKind::State,
        "paired-devices.json" if parts.len() == 1 => EntryKind::Pairing,
        "dashboards.json" if parts.len() == 1 => EntryKind::Dashboards,
        "audit.jsonl" if parts.len() == 1 => EntryKind::Audit,
        signing::KEY_FILE if parts.len() == 1 => EntryKind::ModuleSigningKey,
        "modules" if parts.len() >= 2 => EntryKind::Module,
        "module-data" if parts.len() >= 2 => EntryKind::ModuleData,
        "retained-modules" if parts.len() >= 2 => EntryKind::Retained,
        "shell" if parts.len() >= 2 => EntryKind::Shell,
        "config.redacted.toml" | "doctor.txt" | "logs" => {
            bail!(
                "this archive looks like an Orqella support bundle, not a backup; support bundles cannot be restored"
            )
        }
        other => bail!("this file is not an Orqella backup: unexpected entry {other:?}"),
    };
    Ok((kind, PathBuf::from(name)))
}

fn summarize(planned: &[PlannedEntry]) -> BackupSummary {
    let mut summary = BackupSummary::default();
    let mut modules = BTreeSet::new();
    for entry in planned {
        summary.files += 1;
        summary.bytes = summary.bytes.saturating_add(entry.size);
        match entry.kind {
            EntryKind::Config => summary.has_config = true,
            EntryKind::ThemeOverride => summary.has_theme_override = true,
            EntryKind::Theme => {
                if entry.relative.extension().and_then(|value| value.to_str()) == Some("css") {
                    summary.custom_themes += 1;
                }
            }
            EntryKind::State => summary.has_state = true,
            EntryKind::Pairing => {}
            EntryKind::Dashboards => summary.has_dashboards = true,
            EntryKind::Audit => summary.has_audit = true,
            EntryKind::ModuleSigningKey => summary.has_signing_key = true,
            EntryKind::Module => {
                if let Some(id) = module_id(&entry.relative) {
                    modules.insert(id);
                }
            }
            EntryKind::ModuleData | EntryKind::Retained => summary.module_data_files += 1,
            EntryKind::Shell => {
                if entry.relative.starts_with("shell/generations")
                    && entry.relative.components().count() == 4
                    && entry.relative.ends_with("manifest.json")
                {
                    summary.shell_releases += 1;
                }
            }
        }
    }
    summary.modules = modules.into_iter().collect();
    summary
}

fn module_id(relative: &Path) -> Option<String> {
    relative
        .components()
        .nth(1)
        .and_then(|component| component.as_os_str().to_str())
        .map(str::to_string)
}

#[derive(Deserialize)]
struct ShellPointer {
    version: String,
    #[serde(rename = "generation")]
    _generation: Option<uuid::Uuid>,
}

fn validate_stores(
    planned: &[PlannedEntry],
    label: &str,
    mut read: impl FnMut(&PlannedEntry) -> Result<Vec<u8>>,
) -> Result<()> {
    for entry in planned {
        let path = &entry.relative;
        let depth = path.components().count();
        match entry.kind {
            EntryKind::Config
            | EntryKind::State
            | EntryKind::Pairing
            | EntryKind::Dashboards
            | EntryKind::ModuleSigningKey => {}
            EntryKind::ModuleData
                if depth == 2 && path.extension().is_some_and(|e| e == "json") => {}
            EntryKind::Retained
                if depth == 4
                    && (path.ends_with("storage.json") || path.ends_with("snapshot.json")) => {}
            EntryKind::Shell
                if path == Path::new("shell/current.json")
                    || path == Path::new("shell/registry-v2.json")
                    || (path.starts_with("shell/bundles")
                        && depth == 4
                        && path.ends_with("manifest.json")) => {}
            _ => continue,
        }
        validate_store(entry, &read(entry)?).with_context(|| {
            format!(
                "{label} is not a valid Orqella backup: invalid {}",
                path.display()
            )
        })?;
    }
    Ok(())
}

fn validate_store(entry: &PlannedEntry, bytes: &[u8]) -> Result<()> {
    if entry.kind == EntryKind::Config {
        toml::from_str::<Config>(std::str::from_utf8(bytes)?)
            .map_err(|_| anyhow::anyhow!("config.toml is not valid Orqella TOML"))?;
        return Ok(());
    }
    if entry.kind == EntryKind::ModuleSigningKey {
        anyhow::ensure!(bytes.len() <= 128, "oversized module signing key");
        signing::decode_key(bytes)?;
        return Ok(());
    }
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        bail!("expected a JSON object");
    }
    match entry.kind {
        EntryKind::State => {
            serde_json::from_slice::<crate::modules::store::PersistedState>(bytes)?;
        }
        EntryKind::Dashboards => {
            crate::http::dashboards::validate_store(bytes)?;
        }
        EntryKind::Pairing => {
            serde_json::from_slice::<crate::pairing::PairingData>(bytes)?.validate()?;
        }
        EntryKind::Retained if entry.relative.ends_with("snapshot.json") => {
            let record: crate::modules::store::Snapshot = serde_json::from_slice(bytes)?;
            crate::util::validate_module_id(&record.id)?;
            let mut parts = entry.relative.iter().skip(1);
            if parts.next() != Some(record.id.as_ref())
                || parts.next() != Some(record.snapshot.as_ref())
                || record.snapshot.len() != 32
                || !record.snapshot.bytes().all(|b| b.is_ascii_hexdigit())
            {
                bail!("retained module snapshot identity mismatch");
            }
        }
        EntryKind::ModuleData | EntryKind::Retained => {
            serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(bytes)?;
        }
        EntryKind::Shell if entry.relative == Path::new("shell/registry-v2.json") => {
            crate::shells::store::Registry::decode(bytes)?;
        }
        EntryKind::Shell => {
            let version = if entry.relative.ends_with("current.json") {
                serde_json::from_slice::<ShellPointer>(bytes)?.version
            } else {
                // Legacy backup metadata may be restored for an explicit
                // one-time import, but never loaded as a current bundle.
                #[derive(Deserialize)]
                struct ArchivedManifest {
                    schema: u32,
                    version: String,
                }
                let archived: ArchivedManifest = serde_json::from_slice(bytes)?;
                if archived.schema != 1 {
                    serde_json::from_slice::<crate::shells::ShellManifest>(bytes)?;
                }
                archived.version
            };
            crate::shells::parse_version(&version).context("invalid shell version")?;
        }
        _ => unreachable!("only typed stores reach validation"),
    }
    Ok(())
}

fn create_private_file(path: &Path) -> Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    options
        .open(path)
        .with_context(|| format!("could not create {}", path.display()))
}

/// Keep executable bits but never restore group/world write or setuid bits.
fn apply_file_mode(path: &Path, mode: Option<u32>) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = ((mode.unwrap_or(0o600) & 0o777) | 0o600) & 0o755;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
            .with_context(|| format!("could not set permissions on {}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use zip::ZipArchive;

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
    fn backup_receipt_is_local_and_only_describes_the_matching_machine() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let config = Config::load_or_create(&paths).unwrap();
        let id = &config.machine_id;
        assert!(last_creation(&paths, id).is_none());
        let archive = create_backup(&paths, &root.path().join("private-name.zip")).unwrap();
        let summary = verify_backup(&archive).unwrap();
        record_creation(&paths, &summary).unwrap();
        assert!(last_creation(&paths, "other").is_none());
        let receipt = last_creation(&paths, id).unwrap();
        assert_eq!(receipt.files, summary.files);
        assert!(
            !serde_json::to_string(&receipt)
                .unwrap()
                .contains("private-name")
        );
        let second = create_backup(&paths, &root.path().join("another.zip")).unwrap();
        assert_eq!(verify_backup(&second).unwrap().files, summary.files);
        fs::write(paths.data_dir.join("backup-receipt.json"), "broken").unwrap();
        assert!(last_creation(&paths, id).is_none());
    }

    #[test]
    fn support_bundle_redacts_secrets_and_omits_runtime_data() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let module = paths.modules_dir.join("demo");
        std::fs::create_dir_all(module.join("ui")).unwrap();
        std::fs::create_dir_all(module.join("data")).unwrap();
        std::fs::create_dir_all(module.join(".config")).unwrap();
        fs::write(module.join("module.toml"), "id = 'demo'").unwrap();
        fs::write(module.join("TASK.md"), "synthetic private request").unwrap();
        fs::write(module.join("AGENTS.md"), "project instructions").unwrap();
        std::fs::write(module.join("ui/index.html"), "page").unwrap();
        std::fs::write(module.join("data/secret.json"), "do not ship").unwrap();
        std::fs::write(module.join(".config/secret"), "do not ship").unwrap();
        std::fs::write(module.join(".env"), "TOKEN=do-not-ship").unwrap();
        std::fs::write(module.join(".env.local"), "TOKEN=do-not-ship").unwrap();
        std::fs::write(module.join("server.pem"), "do not ship").unwrap();
        std::fs::write(paths.state_file.clone(), "{}").unwrap();
        std::fs::write(paths.data_dir.join("audit.jsonl"), "secret prompt\n").unwrap();
        std::fs::write(
            paths.data_dir.join("update.log"),
            "started\nmodule token=abc123\nfailed https://private-feed.invalid/releases/\nfinished\n",
        )
        .unwrap();
        std::fs::write(module.join("sidecar.log"), "ready\nAuthorization: secret\n").unwrap();
        let mut config = Config::default();
        config.server.web_dir = Some("/private-preview".into());
        config.shell.repository = "https://private-feed.invalid/releases/".into();
        config.shell.public_key = "private-publisher".into();
        config.update.repository = "private-org/core".into();
        config.agent.args = vec!["--token".into(), "agent-arg-secret".into()];
        config
            .agent
            .env
            .insert("API_TOKEN".into(), "agent-secret".into());
        config.proxy.push(crate::config::ProxyConfig {
            id: "demo".into(),
            title: "Demo".into(),
            base_url: "http://user:proxy-secret@127.0.0.1:8080".into(),
            host: None,
            websocket: true,
            frame: false,
            rewrite_origin: false,
        });
        let destination = root.path().join("support.zip");
        create_support_bundle(&paths, &config, &destination).unwrap();

        let mut archive = ZipArchive::new(std::fs::File::open(destination).unwrap()).unwrap();
        assert!(archive.by_name("modules/demo/module.toml").is_ok());
        assert!(archive.by_name("modules/demo/ui/index.html").is_err());
        assert!(archive.by_name("modules/demo/TASK.md").is_err());
        assert!(archive.by_name("modules/demo/AGENTS.md").is_err());
        let preview = support_preview(&paths, false).unwrap();
        assert_eq!(preview.len(), archive.len());
        assert!(preview.iter().all(|name| archive.by_name(name).is_ok()));
        let with_source = root.path().join("source.zip");
        create_support_bundle_with_source(&paths, &config, &with_source, true).unwrap();
        let mut source = open_archive(&with_source).unwrap();
        let preview = support_preview(&paths, true).unwrap();
        assert_eq!(preview.len(), source.len());
        assert!(preview.iter().all(|name| source.by_name(name).is_ok()));
        assert!(preview.contains(&"modules/demo/TASK.md".into()));
        assert!(preview.contains(&"modules/demo/AGENTS.md".into()));
        assert!(preview.contains(&"modules/demo/ui/index.html".into()));
        assert!(source.by_name("modules/demo/data/secret.json").is_err());
        assert!(source.by_name("modules/demo/.env").is_err());
        assert!(source.by_name("modules/demo/server.pem").is_err());
        assert!(archive.by_name("state.json").is_err());
        assert!(archive.by_name("audit.jsonl").is_err());
        assert!(archive.by_name("modules/demo/data/secret.json").is_err());
        assert!(archive.by_name("modules/demo/.config/secret").is_err());
        assert!(archive.by_name("modules/demo/.env").is_err());
        assert!(archive.by_name("modules/demo/.env.local").is_err());
        assert!(archive.by_name("modules/demo/server.pem").is_err());
        let mut config_text = String::new();
        archive
            .by_name("config.redacted.toml")
            .unwrap()
            .read_to_string(&mut config_text)
            .unwrap();
        assert!(!config_text.contains("agent-secret"));
        assert!(!config_text.contains("agent-arg-secret"));
        assert!(!config_text.contains("proxy-secret"));
        for private in [
            "private-feed",
            "private-publisher",
            "private-preview",
            "private-org",
        ] {
            assert!(!config_text.contains(private));
        }
        let mut doctor = String::new();
        archive
            .by_name("doctor.txt")
            .unwrap()
            .read_to_string(&mut doctor)
            .unwrap();
        assert!(doctor.contains("schema 2"));
        assert!(!doctor.contains("private-"));
        assert!(config_text.contains("[redacted]"));
        let mut update_log = String::new();
        archive
            .by_name("logs/update.log")
            .unwrap()
            .read_to_string(&mut update_log)
            .unwrap();
        assert!(update_log.contains("started"));
        assert!(!update_log.contains("abc123"));
        assert!(!update_log.contains("private-feed"));
        let mut sidecar_log = String::new();
        archive
            .by_name("logs/modules/demo/sidecar.log")
            .unwrap()
            .read_to_string(&mut sidecar_log)
            .unwrap();
        assert!(sidecar_log.contains("ready"));
        assert!(!sidecar_log.contains("Authorization: secret"));
    }

    #[test]
    fn backup_contains_config_state_modules_and_runtime_data_but_not_logs() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        std::fs::write(&paths.config_file, "theme = \"signal\"\n").unwrap();
        std::fs::write(paths.config_dir.join("theme.css"), ":root {}").unwrap();
        std::fs::create_dir_all(paths.config_dir.join("themes")).unwrap();
        std::fs::write(paths.config_dir.join("themes/custom-demo.css"), ":root {}").unwrap();
        std::fs::write(paths.config_dir.join("themes/custom-demo.json"), "{}").unwrap();
        std::fs::write(&paths.state_file, "{}").unwrap();
        std::fs::write(paths.data_dir.join("paired-devices.json"), "{}").unwrap();
        std::fs::write(paths.data_dir.join(crate::fleet::BINDINGS), "private").unwrap();
        std::fs::write(paths.data_dir.join("dashboards.json"), "{}").unwrap();
        std::fs::write(paths.data_dir.join("audit.jsonl"), "{}\n").unwrap();
        std::fs::write(paths.data_dir.join("module-signing.key"), "signing").unwrap();
        signing::load_or_create_key(&paths).unwrap();
        let module = paths.modules_dir.join("demo");
        std::fs::create_dir_all(module.join("ui")).unwrap();
        std::fs::create_dir_all(module.join("data")).unwrap();
        std::fs::write(module.join("ui/index.html"), "page").unwrap();
        std::fs::write(module.join("data/private.json"), "runtime").unwrap();
        std::fs::write(module.join("sidecar.log"), "log").unwrap();
        std::fs::create_dir_all(paths.data_dir.join("module-data/demo")).unwrap();
        std::fs::write(paths.data_dir.join("module-data/demo/state.json"), "{}").unwrap();

        let destination = root.path().join("backup.zip");
        create_backup(&paths, &destination).unwrap();
        let mut archive = ZipArchive::new(std::fs::File::open(destination).unwrap()).unwrap();
        let mut names = Vec::new();
        for index in 0..archive.len() {
            names.push(archive.by_index(index).unwrap().name().unwrap().to_string());
        }
        for expected in [
            "config.toml",
            "theme.css",
            "themes/custom-demo.css",
            "themes/custom-demo.json",
            "state.json",
            "paired-devices.json",
            "dashboards.json",
            "audit.jsonl",
            signing::KEY_FILE,
            "modules/demo/ui/index.html",
            "modules/demo/data/private.json",
            "module-data/demo/state.json",
        ] {
            assert!(
                names.contains(&expected.to_string()),
                "missing {expected}: {names:?}"
            );
        }
        assert!(!names.iter().any(|name| name.ends_with("sidecar.log")));
        assert!(
            !names
                .iter()
                .any(|name| name.ends_with(crate::fleet::BINDINGS))
        );
    }

    #[tokio::test]
    async fn unsupported_backend_grants_are_removed_before_restore_commit_and_on_rescan() {
        use crate::modules::store::ModuleStore;
        let root = tempfile::tempdir().unwrap();
        let source = paths(&root.path().join("source"));
        let target = paths(&root.path().join("target"));
        source.ensure().unwrap();
        target.ensure().unwrap();
        fs::write(&source.config_file, "theme = 'signal'\n").unwrap();
        let directory = source.module_dir("demo");
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("index.html"), "<p>Page</p>").unwrap();
        let supported = r#"schema=1
id="demo"
name="Demo"
version="1.0.0"
entry="index.html"
permissions=["storage", "backend", "mcp"]
[backend]
kind="sidecar"
command=["demo"]
"#;
        let other = if cfg!(windows) { "linux" } else { "windows" };
        let unsupported = format!("{supported}platforms=['{other}']\n");
        fs::write(directory.join("module.toml"), &unsupported).unwrap();
        let original = serde_json::json!({"future": 1, "modules": {"demo": {
            "future": 2, "granted_permissions": ["storage","backend","mcp"]
        }}});
        fs::write(&source.state_file, original.to_string()).unwrap();
        let archive = root.path().join("portable.zip");
        create_backup(&source, &archive).unwrap();
        restore_backup(&target, &archive).unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(&target.state_file).unwrap()).unwrap();
        assert_eq!(saved["future"], 1);
        assert_eq!(saved["modules"]["demo"]["future"], 2);
        assert_eq!(
            saved["modules"]["demo"]["granted_permissions"],
            serde_json::json!(["storage"])
        );
        assert_eq!(
            saved["modules"]["demo"]["pending_permissions"],
            serde_json::json!(["backend", "mcp"])
        );
        // Also handle a portable home moved without going through backup.
        let store = ModuleStore::load(source.clone()).await.unwrap();
        let view = store.list().remove(0);
        assert!(!view.manifest.backend_supported);
        for permission in ["backend", "mcp"] {
            assert!(
                store
                    .set_permissions_checked(
                        "demo",
                        vec![permission.into()],
                        Some(&view.permission_revision),
                        true
                    )
                    .is_err()
            );
            assert!(
                store
                    .set_permissions("demo", vec![permission.into()])
                    .is_err()
            );
        }
        assert_eq!(store.list()[0].granted_permissions, ["storage"]);
        fs::write(directory.join("module.toml"), supported).unwrap();
        store.rescan().unwrap();
        let view = store.list().remove(0);
        assert!(view.manifest.backend_supported);
        assert_eq!(view.granted_permissions, ["storage"]);
        assert_eq!(view.pending_permissions, ["backend", "mcp"]);
        store
            .set_permissions_checked(
                "demo",
                vec!["storage".into(), "backend".into(), "mcp".into()],
                Some(&view.permission_revision),
                true,
            )
            .unwrap();
        fs::write(directory.join("module.toml"), unsupported).unwrap();
        store.rescan().unwrap();
        assert_eq!(store.list()[0].granted_permissions, ["storage"]);
    }

    #[test]
    fn shared_secret_restore_distinguishes_failed_rotation_retirement_and_other_machines() {
        let root = tempfile::tempdir().unwrap();
        let local = paths(root.path());
        local.ensure().unwrap();
        let mut config = Config::load_or_create(&local).unwrap();
        let original = config.peer_token().to_owned();
        let archive = root.path().join("before.zip");
        create_backup(&local, &archive).unwrap();
        let store = crate::pairing::PairingStore::load(local.data_dir.join("paired-devices.json"));
        // Interrupted before the new config was published: no retirement.
        store.revoke_all_for_rotation(&original).unwrap();
        assert!(
            !restore_backup(&local, &archive)
                .unwrap()
                .protected_peer_secret
        );
        assert!(Config::load_or_create(&local).unwrap().peer_token() == original);
        store.revoke_all_for_rotation(&original).unwrap();
        config.peer_token = Some("replacement".into());
        config.save(&local).unwrap();
        assert!(
            restore_backup(&local, &archive)
                .unwrap()
                .protected_peer_secret
        );
        assert!(Config::load_or_create(&local).unwrap().peer_token() == "replacement");
        fs::write(&local.config_file, "broken [").unwrap();
        assert!(
            restore_backup(&local, &archive)
                .unwrap()
                .protected_peer_secret
        );
        let generated = Config::load_or_create(&local).unwrap();
        assert!(!generated.peer_token().is_empty() && generated.peer_token() != original);
        let fresh_root = tempfile::tempdir().unwrap();
        let fresh = paths(fresh_root.path());
        fresh.ensure().unwrap();
        Config::load_or_create(&fresh).unwrap();
        assert!(
            !restore_backup(&fresh, &archive)
                .unwrap()
                .protected_peer_secret
        );
        assert!(Config::load_or_create(&fresh).unwrap().peer_token() == original);
    }

    #[test]
    fn private_approvals_follow_local_keys_across_restore() -> Result<()> {
        use crate::pairing::PairingStore;
        let root = tempfile::tempdir()?;
        let local = paths(root.path());
        local.ensure()?;
        let config = b"config_version = 3\nmachine_id = 'original'\n";
        fs::write(&local.config_file, config)?;
        let file = local.data_dir.join("paired-devices.json");
        let private = local.data_dir.join("private-route");
        fs::create_dir(&private)?;
        fs::write(private.join("phone.seq"), "47")?;
        let store = PairingStore::load(file.clone());
        store.register_peer("lost", "Lost", "mobile", "webrtc", "lost-key", None)?;
        let empty = create_backup(&local, &root.path().join("config-only.zip"))?;
        let mut archive = open_archive(&empty)?;
        assert!(archive.by_name("paired-devices.json").is_err());
        assert!(archive.by_name("private-route/phone.seq").is_err());
        store.register_peer("other", "Peer", "hub", "direct", "ordinary", None)?;
        let mixed = create_backup(&local, &root.path().join("mixed.zip"))?;
        let mut json = String::new();
        open_archive(&mixed)?
            .by_name("paired-devices.json")?
            .read_to_string(&mut json)?;
        assert!(json.contains("other") && !json.contains("lost"));
        // Simulate an older build which exported all device rows.
        let legacy = create_archive(&root.path().join("legacy.zip"), |zip| {
            write_bytes(zip, deflated(), "config.toml", config)?;
            write_bytes(zip, deflated(), "paired-devices.json", &fs::read(&file)?)
        })?;
        store.revoke("lost")?;
        store.register_peer("phone", "Phone", "mobile", "webrtc", "current-key", None)?;
        drop(store);
        for source in [&empty, &legacy, &mixed] {
            let report = restore_backup(&local, source)?;
            assert_eq!(report.kept_private, 1);
            assert_eq!(report.skipped_private, usize::from(source == &legacy));
            let restored = PairingStore::load(file.clone());
            assert_eq!(restored.list().len(), if source == &empty { 1 } else { 2 });
            assert!(
                restored
                    .list()
                    .iter()
                    .any(|d| d.machine_id == "phone" && !d.revoked)
            );
            assert_eq!(
                restored.start_native("ordinary").is_some(),
                source != &empty
            );
            assert!(restored.start_native("current-key").is_none());
            #[cfg(feature = "private-route")]
            {
                assert!(restored.private_lease("current-key").is_some());
                assert!(restored.private_lease("lost-key").is_none());
            }
            assert_eq!(fs::read(private.join("phone.seq"))?, b"47");
        }
        let fresh = paths(&root.path().join("fresh"));
        fresh.ensure()?;
        let report = restore_backup(&fresh, &legacy)?;
        assert_eq!((report.kept_private, report.skipped_private), (0, 1));
        let devices = PairingStore::load(fresh.data_dir.join("paired-devices.json"));
        assert_eq!(devices.list().len(), 1);
        assert!(devices.start_native("ordinary").is_some());
        assert!(!fresh.data_dir.join("private-route").exists());
        Ok(())
    }

    #[test]
    fn conflicting_restores_leave_private_access_intact() -> Result<()> {
        use crate::pairing::PairingStore;
        let root = tempfile::tempdir()?;
        let local = paths(root.path());
        local.ensure()?;
        let config = "machine_id = 'original'\n";
        fs::write(&local.config_file, config)?;
        let file = local.data_dir.join("paired-devices.json");
        PairingStore::load(file.clone()).register_peer(
            "phone",
            "Phone",
            "mobile",
            "webrtc",
            "current-key",
            None,
        )?;
        let original = fs::read(&file)?;
        for (id, token, contents) in [
            ("other", "different", "machine_id = 'different'\n"),
            ("other", "different", "config_version = 3\n"),
            ("phone", "different", config),
            ("other", "current-key", config),
        ] {
            let source = tempfile::tempdir()?;
            let incoming = paths(source.path());
            incoming.ensure()?;
            fs::write(&incoming.config_file, contents)?;
            PairingStore::load(incoming.data_dir.join("paired-devices.json"))
                .register_peer(id, "Peer", "hub", "direct", token, None)?;
            let archive = create_backup(&incoming, &source.path().join("other.zip"))?;
            let err = restore_backup(&local, &archive).unwrap_err();
            assert!(format!("{err:#}").contains("private"), "{err:#}");
            assert_eq!(fs::read(&file)?, original);
            assert_eq!(fs::read_to_string(&local.config_file)?, config);
        }
        Ok(())
    }

    #[test]
    fn restore_cannot_reactivate_revoked_or_replaced_pairings() {
        use crate::pairing::PairingStore;
        let root = tempfile::tempdir().unwrap();
        let local = paths(root.path());
        local.ensure().unwrap();
        let file = local.data_dir.join("paired-devices.json");
        let store = PairingStore::load(file.clone());
        let mut config = String::from("config_version = 3\n");
        for id in ["revoked", "replaced", "independent"] {
            store
                .register_peer(id, id, "hub", "direct", id, None)
                .unwrap();
            config.push_str(&format!(
                "[[peers]]\nid='pair-{id}'\nname='{id}'\nmachine_id='{id}'\ntransport='direct'\ntoken='{id}'\nurl='http://127.0.0.1:9477'\n"
            ));
        }
        fs::write(&local.config_file, config).unwrap();
        let archive = root.path().join("before.zip");
        create_backup(&local, &archive).unwrap();
        store.revoke("revoked").unwrap();
        store
            .register_peer("replaced", "New", "hub", "direct", "new", None)
            .unwrap();
        drop(store);
        for _ in 0..2 {
            let report = restore_backup(&local, &archive).unwrap();
            assert_eq!(report.blocked_pairings, 2);
            let restored = PairingStore::load(file.clone());
            let config = Config::load_or_create(&local).unwrap();
            assert_eq!(config.peers.len(), 1);
            assert_eq!(config.peers[0].machine_id, "independent");
            assert!(restored.start_native("independent").is_some());
            for token in ["revoked", "replaced"] {
                assert!(restored.start_native(token).is_none());
                assert!(
                    restored
                        .register_peer("other", "Other", "hub", "direct", token, None)
                        .is_err()
                );
            }
        }
        let after = root.path().join("after.zip");
        create_backup(&local, &after).unwrap();
        assert!(
            open_archive(&after)
                .unwrap()
                .by_name("pairing-revocations.json")
                .is_err()
        );
        let fresh_root = tempfile::tempdir().unwrap();
        let fresh = paths(fresh_root.path());
        fresh.ensure().unwrap();
        assert_eq!(
            restore_backup(&fresh, &archive).unwrap().blocked_pairings,
            0
        );
        let other = PairingStore::load(fresh.data_dir.join("paired-devices.json"));
        assert!(other.start_native("replaced").is_some());
        let prior = fs::read(&file).unwrap();
        fs::write(local.data_dir.join("pairing-revocations.json"), "{").unwrap();
        assert!(restore_backup(&local, &archive).is_err());
        assert!(fs::read(&file).unwrap() == prior);
        let paused = PairingStore::load(file);
        assert!(paused.available().is_err());
        assert!(paused.start_native("independent").is_none());
    }

    #[test]
    fn backup_round_trips_config_themes_modules_and_data() {
        let source_root = tempfile::tempdir().unwrap();
        let source = paths(source_root.path());
        source.ensure().unwrap();
        std::fs::write(&source.config_file, "theme = \"signal\"\n").unwrap();
        std::fs::write(source.config_dir.join("theme.css"), "/* override */").unwrap();
        std::fs::create_dir_all(source.config_dir.join("themes")).unwrap();
        std::fs::write(
            source.config_dir.join("themes/custom-demo.css"),
            ":root { --bg: #000; }",
        )
        .unwrap();
        std::fs::write(
            source.config_dir.join("themes/custom-demo.json"),
            "{\"name\":\"Demo\"}",
        )
        .unwrap();
        std::fs::write(&source.state_file, "{\"modules\":{}}").unwrap();
        std::fs::write(
            source.data_dir.join("paired-devices.json"),
            "{\"version\":1}",
        )
        .unwrap();
        std::fs::write(source.data_dir.join("dashboards.json"), "{\"version\":1}").unwrap();
        std::fs::write(source.data_dir.join("audit.jsonl"), "{\"event\":1}\n").unwrap();
        std::fs::write(source.data_dir.join("module-signing.key"), "ab".repeat(32)).unwrap();
        let original = signing::load_or_create_key(&source).unwrap();
        std::fs::create_dir_all(source.modules_dir.join("demo/ui")).unwrap();
        std::fs::write(
            source.modules_dir.join("demo/ui/index.html"),
            "<h1>demo</h1>",
        )
        .unwrap();
        std::fs::write(source.modules_dir.join("demo/run.sh"), "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                source.modules_dir.join("demo/run.sh"),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        std::fs::create_dir_all(source.data_dir.join("module-data")).unwrap();
        let retained = "retained-modules/demo/0123456789abcdef0123456789abcdef";
        let saved = source.data_dir.join(retained);
        fs::create_dir_all(saved.join("data")).unwrap();
        fs::write(saved.join("snapshot.json"), r#"{"id":"demo","snapshot":"0123456789abcdef0123456789abcdef","source":"local","digest":"abc","version":"1","at":"test"}"#).unwrap();
        fs::write(saved.join("storage.json"), r#"{"private":"host"}"#).unwrap();
        fs::write(saved.join("data/file"), "retained runtime").unwrap();
        std::fs::write(
            source.data_dir.join("module-data/demo.json"),
            "{\"saved\":true}",
        )
        .unwrap();
        let source_bundle = source.shell_dir().join("bundles/0.1.0");
        std::fs::create_dir_all(source_bundle.join("web")).unwrap();
        std::fs::write(source_bundle.join("web/index.html"), "<html>bundle</html>").unwrap();
        std::fs::write(
            source_bundle.join("manifest.json"),
            r#"{"schema":1,"version":"0.1.0"}"#,
        )
        .unwrap();
        std::fs::write(
            source.shell_dir().join("current.json"),
            "{\"version\":\"0.1.0\"}",
        )
        .unwrap();

        let destination = source_root.path().join("backup.zip");
        create_backup(&source, &destination).unwrap();
        let summary = verify_backup(&destination).unwrap();
        assert_eq!(summary.modules, vec!["demo".to_string()]);
        assert_eq!(summary.custom_themes, 1);
        assert!(summary.has_config);
        assert!(summary.has_signing_key);

        let target_root = tempfile::tempdir().unwrap();
        let target = paths(target_root.path());
        target.ensure().unwrap();
        std::fs::write(&target.config_file, "theme = \"daybreak\"\n").unwrap();
        std::fs::write(target.config_dir.join("theme.css"), "/* old */").unwrap();
        std::fs::create_dir_all(target.config_dir.join("themes")).unwrap();
        std::fs::write(target.config_dir.join("themes/old.css"), "old").unwrap();
        std::fs::write(&target.state_file, "{\"old\":true}").unwrap();
        std::fs::write(target.data_dir.join("dashboards.json"), "{\"old\":true}").unwrap();
        std::fs::write(target.data_dir.join("audit.jsonl"), "old\n").unwrap();
        std::fs::write(target.data_dir.join(crate::fleet::BINDINGS), "destination").unwrap();
        std::fs::create_dir_all(target.modules_dir.join("old")).unwrap();
        std::fs::write(target.modules_dir.join("old/file"), "old").unwrap();
        std::fs::create_dir_all(target.data_dir.join("module-data")).unwrap();
        std::fs::write(target.data_dir.join("module-data/old.json"), "{}").unwrap();

        let report = restore_backup(&target, &destination).unwrap();
        assert_eq!(
            fs::read_to_string(target.data_dir.join(crate::fleet::BINDINGS)).unwrap(),
            "destination"
        );
        assert_eq!(report.modules, vec!["demo".to_string()]);
        assert_eq!(
            std::fs::read_to_string(&target.config_file).unwrap(),
            "theme = \"signal\"\n"
        );
        assert_eq!(
            std::fs::read_to_string(target.config_dir.join("theme.css")).unwrap(),
            "/* override */"
        );
        assert!(target.config_dir.join("themes/custom-demo.css").is_file());
        assert!(target.config_dir.join("themes/custom-demo.json").is_file());
        assert!(!target.config_dir.join("themes/old.css").exists());
        assert!(target.modules_dir.join("demo/ui/index.html").is_file());
        assert!(!target.modules_dir.join("old").exists());
        assert!(target.data_dir.join("module-data/demo.json").is_file());
        let saved = target.data_dir.join(retained);
        assert_eq!(
            fs::read_to_string(saved.join("data/file")).unwrap(),
            "retained runtime"
        );
        assert_eq!(
            fs::read_to_string(saved.join("storage.json")).unwrap(),
            r#"{"private":"host"}"#
        );
        assert!(saved.join("snapshot.json").is_file());
        assert!(!target.data_dir.join("module-data/old.json").exists());
        assert_eq!(
            std::fs::read_to_string(&target.state_file).unwrap(),
            "{\"modules\":{}}"
        );
        assert_eq!(
            std::fs::read_to_string(target.data_dir.join("paired-devices.json")).unwrap(),
            "{\"version\":1}"
        );
        assert_eq!(
            std::fs::read_to_string(target.data_dir.join("dashboards.json")).unwrap(),
            "{\"version\":1}"
        );
        assert_eq!(
            std::fs::read_to_string(target.data_dir.join("audit.jsonl")).unwrap(),
            "{\"event\":1}\n"
        );
        assert!(!target.data_dir.join("module-signing.key").exists());
        assert_eq!(
            signing::public_key_hex(&signing::load_or_create_key(&target).unwrap()),
            signing::public_key_hex(&original)
        );
        assert_eq!(
            std::fs::read_to_string(target.shell_dir().join("current.json")).unwrap(),
            "{\"version\":\"0.1.0\"}"
        );
        assert_eq!(
            std::fs::read_to_string(target.shell_dir().join("bundles/0.1.0/web/index.html"))
                .unwrap(),
            "<html>bundle</html>"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(target.modules_dir.join("demo/run.sh"))
                .unwrap()
                .permissions()
                .mode();
            assert_ne!(mode & 0o111, 0, "executable bit was not restored");
        }
    }

    #[test]
    fn restore_rejects_path_traversal_without_touching_local_state() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        std::fs::write(&paths.config_file, "theme = \"daybreak\"\n").unwrap();
        let archive_path = root.path().join("evil.zip");
        let file = std::fs::File::create(&archive_path).unwrap();
        let mut zip = ZipWriter::new(file);
        let options = SimpleFileOptions::default();
        zip.start_file("config.toml", options).unwrap();
        zip.write_all(b"theme = \"signal\"\n").unwrap();
        zip.start_file("../escape.txt", options).unwrap();
        zip.write_all(b"escaped").unwrap();
        zip.finish().unwrap();

        let error = restore_backup(&paths, &archive_path).unwrap_err();
        assert!(format!("{error:#}").contains("not a safe relative path"));
        assert!(!root.path().join("escape.txt").exists());
        assert_eq!(
            std::fs::read_to_string(&paths.config_file).unwrap(),
            "theme = \"daybreak\"\n"
        );
    }

    #[test]
    fn restore_rejects_symlinks_and_support_bundles() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        std::fs::write(&paths.config_file, "theme = \"daybreak\"\n").unwrap();
        let archive_path = root.path().join("symlink.zip");
        let file = std::fs::File::create(&archive_path).unwrap();
        let mut zip = ZipWriter::new(file);
        let options = SimpleFileOptions::default();
        zip.start_file("config.toml", options).unwrap();
        zip.write_all(b"theme = \"signal\"\n").unwrap();
        zip.add_symlink("modules/demo/link", "/etc/passwd", options)
            .unwrap();
        zip.finish().unwrap();
        let error = restore_backup(&paths, &archive_path).unwrap_err();
        assert!(format!("{error:#}").contains("symlink"));

        let support = root.path().join("support.zip");
        create_support_bundle(&paths, &Config::default(), &support).unwrap();
        let error = restore_backup(&paths, &support).unwrap_err();
        assert!(format!("{error:#}").contains("support bundle"));
    }

    #[test]
    fn restore_validates_config_before_replacing_anything() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        std::fs::write(&paths.config_file, "theme = \"daybreak\"\n").unwrap();
        let archive_path = root.path().join("bad.zip");
        let file = std::fs::File::create(&archive_path).unwrap();
        let mut zip = ZipWriter::new(file);
        let options = SimpleFileOptions::default();
        zip.start_file("config.toml", options).unwrap();
        zip.write_all(b"this is not toml ==").unwrap();
        zip.finish().unwrap();
        let error = restore_backup(&paths, &archive_path).unwrap_err();
        assert!(format!("{error:#}").contains("valid Orqella backup"));
        assert_eq!(
            std::fs::read_to_string(&paths.config_file).unwrap(),
            "theme = \"daybreak\"\n"
        );
        let staging = std::fs::read_dir(&paths.data_dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(".restore-"))
            .count();
        assert_eq!(staging, 0, "staging directory was not cleaned up");
    }

    #[test]
    fn rejects_well_formed_json_with_invalid_store_types_before_mutation() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path()).unwrap();
        fs::write(&paths.config_file, "original").unwrap();
        let source = root.path().join("bad.zip");
        for (name, invalid) in [
            ("state.json", r#"{"modules":{"bad":{"enabled":3}}}"#),
            ("dashboards.json", r#"{"dashboards":[{"id":"bad"}]}"#),
            ("dashboards.json", r#"{"pins":{"demo":true}}"#),
            ("paired-devices.json", r#"{"devices":[{}]}"#),
            ("module-data/demo.json", "[]"),
            ("retained-modules/demo/id/storage.json", "false"),
            ("retained-modules/demo/id/snapshot.json", "{}"),
            (signing::KEY_FILE, "deadbeef"),
            ("shell/current.json", r#"{"version":3}"#),
            ("shell/checks/embedded.json", "{}"),
            ("shell/generations/orphan/manifest.json", "{}"),
        ] {
            create_archive(&source, |zip| {
                write_bytes(zip, deflated(), "config.toml", b"theme='signal'")?;
                write_bytes(zip, deflated(), name, invalid.as_bytes())
            })
            .unwrap();
            assert!(inspect_backup(&source).is_err(), "{name}");
            let error = restore_backup(&paths, &source).unwrap_err();
            assert!(error.to_string().contains(name), "{error:#}");
            assert_eq!(fs::read_to_string(&paths.config_file).unwrap(), "original");
            assert!(!paths.data_dir.join(JOURNAL).exists());
        }
    }

    fn transaction_fixture(paths: &Paths) -> Transaction {
        fs::write(&paths.config_file, "original").unwrap();
        crate::shells::store::reset(paths).unwrap();
        fs::write(paths.config_dir.join("theme.css"), "original theme").unwrap();
        fs::write(paths.modules_dir.join("sentinel"), "original module").unwrap();
        let entries: Vec<_> = ["config.toml", "state.json"]
            .into_iter()
            .map(|name| {
                let (kind, relative) = classify_entry(name).unwrap();
                PlannedEntry {
                    index: 0,
                    kind,
                    relative,
                    mode: None,
                    size: 0,
                }
            })
            .collect();
        let tx = Transaction::prepare(paths, &entries).unwrap();
        for entry in entries {
            fs::write(tx.staged_file(&entry.relative).unwrap(), "replacement").unwrap();
        }
        for swap in &tx.swaps {
            assert_eq!(swap.target.parent(), swap.stage.parent());
        }
        tx
    }

    fn assert_original(paths: &Paths) {
        let registry = crate::shells::store::Registry::read(paths).unwrap();
        assert!(registry.suppress_development);
        assert!(!registry.overrides);
        assert_eq!(fs::read_to_string(&paths.config_file).unwrap(), "original");
        assert_eq!(
            fs::read_to_string(paths.config_dir.join("theme.css")).unwrap(),
            "original theme"
        );
        assert_eq!(
            fs::read_to_string(paths.modules_dir.join("sentinel")).unwrap(),
            "original module"
        );
        assert!(!paths.state_file.exists());
        assert!(!paths.config_dir.join("themes").exists());
        assert!(!paths.data_dir.join(JOURNAL).exists());
    }

    #[test]
    fn late_swap_failure_rolls_back_files_removals_and_directories() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path()).unwrap();
        let mut tx = transaction_fixture(&paths);
        let shell = tx.swaps.iter().find(|swap| swap.name == "shell").unwrap();
        fs::remove_dir(shell.stage.join("new")).unwrap();
        assert!(tx.commit(&paths).unwrap_err().to_string().contains("shell"));
        drop(tx);
        assert_original(&paths);
    }

    #[test]
    fn omission_metadata_cannot_claim_duplicates_or_invent_protected_copies() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        fs::write(&paths.config_file, "original").unwrap();
        let file = root.path().join("partial.zip");
        let row = serde_json::json!({
            "key": "a".repeat(64), "product": "example", "version": "1.0.0",
            "generation": uuid::Uuid::new_v4(), "active": false, "known_good": false, "pinned": false
        });
        let mut pinned = row.clone();
        pinned["pinned"] = true.into();
        let mut invalid = row.clone();
        invalid["product"] = "untrusted\nmessage".into();
        for rows in [vec![], vec![row.clone(), row], vec![pinned], vec![invalid]] {
            create_archive(&file, |zip| {
                write_bytes(zip, deflated(), "config.toml", b"theme='signal'")?;
                write_bytes(
                    zip,
                    deflated(),
                    "shell/registry-v2.json",
                    &serde_json::to_vec(&Registry::default())?,
                )?;
                write_bytes(zip, deflated(), OMISSIONS, &serde_json::to_vec(&rows)?)
            })
            .unwrap();
            assert!(inspect_backup(&file).is_err());
            assert!(restore_backup(&paths, &file).is_err());
            assert_eq!(fs::read(&paths.config_file).unwrap(), b"original");
        }
    }

    #[test]
    fn interrupted_quarantine_restores_the_original_shell_tree() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path()).unwrap();
        let mut tx = transaction_fixture(&paths);
        fs::write(paths.shell_dir().join("damaged"), "keep").unwrap();
        tx.quarantine_shell(&paths).unwrap();
        let old = paths
            .data_dir
            .join("shell-quarantine")
            .join(tx.journal.id.to_string());
        tx.publish(&paths).unwrap();
        for swap in &tx.swaps {
            tx.install(swap).unwrap();
        }
        drop(tx);
        assert!(old.join("damaged").exists());
        recover_interrupted_restore(&paths).unwrap();
        assert_original(&paths);
        assert!(!old.exists());
        assert_eq!(
            fs::read(paths.shell_dir().join("damaged")).unwrap(),
            b"keep"
        );
    }

    #[test]
    fn restart_after_shell_swap_recovers_destination_policy_and_data() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path()).unwrap();
        let mut tx = transaction_fixture(&paths);
        let before = crate::shells::store::Registry::read(&paths)
            .unwrap()
            .revision;
        tx.publish(&paths).unwrap();
        for swap in &tx.swaps {
            tx.install(swap).unwrap();
        }
        drop(tx);
        assert!(!paths.shell_dir().join("registry-v2.json").exists());
        recover_interrupted_restore(&paths).unwrap();
        assert_original(&paths);
        assert_eq!(
            crate::shells::store::Registry::read(&paths)
                .unwrap()
                .revision,
            before
        );
    }

    #[test]
    fn restart_recovers_journal_even_between_the_two_directory_renames() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path()).unwrap();
        let mut tx = transaction_fixture(&paths);
        tx.publish(&paths).unwrap();
        for swap in &tx.swaps {
            if swap.name == "modules" {
                fs::rename(&swap.target, swap.stage.join("old")).unwrap();
                break;
            }
            tx.install(swap).unwrap();
        }
        drop(tx);
        assert_eq!(
            fs::read_to_string(&paths.config_file).unwrap(),
            "replacement"
        );
        assert!(!paths.modules_dir.exists());
        let restarted = Paths::from_root(root.path()).unwrap();
        recover_interrupted_restore(&restarted).unwrap();
        recover_interrupted_restore(&restarted).unwrap();
        assert_original(&restarted);
    }

    #[test]
    fn backup_requires_a_config_file() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let error = create_backup(&paths, &root.path().join("backup.zip")).unwrap_err();
        assert!(format!("{error:#}").contains("no Orqella config"));
    }

    #[test]
    fn failed_archive_build_does_not_leave_a_temporary_file() {
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("backup.zip");
        let error = create_archive(&destination, |_zip| anyhow::bail!("boom")).unwrap_err();
        assert!(format!("{error:#}").contains("boom"));
        assert!(!destination.exists());
        let leftovers = std::fs::read_dir(root.path())
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp."))
            .count();
        assert_eq!(leftovers, 0);
    }
}

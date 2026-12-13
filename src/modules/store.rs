use crate::config::Paths;
use crate::modules::git;
use crate::modules::manifest::{ConfigFieldType, Manifest, ManifestSummary};
use crate::modules::{SidecarManager, signing::digest_tree};
use crate::util;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, Weak};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModuleState {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub granted_permissions: Vec<String>,
    #[serde(default)]
    pub pending_permissions: Vec<String>,
    #[serde(default)]
    pub config: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub installed_at: String,
    /// Hash of the backend policy that was reviewed when sensitive grants were
    /// approved. A changed policy forces re-consent even after a restart.
    #[serde(default)]
    pub policy_fingerprint: String,
}

fn default_true() -> bool {
    true
}

impl Default for ModuleState {
    fn default() -> Self {
        Self {
            enabled: true,
            granted_permissions: Vec::new(),
            pending_permissions: Vec::new(),
            config: BTreeMap::new(),
            source: "local".into(),
            installed_at: util::now_iso(),
            policy_fingerprint: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PersistedState {
    #[serde(default = "state_version")]
    pub version: u32,
    #[serde(default)]
    pub modules: HashMap<String, ModuleState>,
    /// Last installed distribution, not HEAD. Checkpoints and agent edits
    /// must never advance this baseline. Legacy installations have none.
    #[serde(default)]
    upstream: HashMap<String, String>,
}

#[derive(Debug, Serialize)]
pub struct ChangePlan {
    pub id: String,
    pub action: &'static str,
    pub source: String,
    pub version: String,
    pub previous_source: Option<String>,
    pub previous_version: Option<String>,
    pub customized: bool,
    pub source_changed: bool,
    pub added_permissions: Vec<String>,
    pub removed_permissions: Vec<String>,
    pub changed_files: Vec<String>,
    pub pending_permissions: Vec<String>,
    pub rollback: Option<String>,
    pub digest: String,
    pub confirmation: String,
}

pub struct PreparedChange {
    staging: tempfile::TempDir,
    manifest: Manifest,
    source: String,
    restricted: bool,
    mode: ChangeMode,
}

enum ChangeMode {
    Distribution,
    IndexUpdate(String),
    Create,
    Edit(String),
    Git(String),
    Restore(Snapshot),
}

impl PreparedChange {
    pub(crate) fn for_index_update(mut self, installed_at: String) -> Self {
        self.mode = ChangeMode::IndexUpdate(installed_at);
        self
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Snapshot {
    pub id: String,
    pub snapshot: String,
    pub at: String,
    pub source: String,
    pub version: String,
    pub digest: String,
    #[serde(default)]
    upstream: Option<String>,
}

#[derive(Serialize)]
pub struct History {
    pub code: Vec<Snapshot>,
    pub retained: Vec<Snapshot>,
}

const CODE_HISTORY: &str = "backups/modules";
const RETAINED: &str = "retained-modules";
const MAX_CODE_VERSIONS: usize = 5;

pub(super) fn safe_source(source: &str) -> String {
    match source.strip_prefix("git:") {
        Some(url) => format!("git:{}", crate::config::redact_url_userinfo(url)),
        None => source.to_owned(),
    }
}

fn state_version() -> u32 {
    1
}

#[derive(Debug, Clone)]
pub struct InstalledModule {
    pub manifest: Manifest,
    pub root: PathBuf,
    pub state: ModuleState,
}

impl InstalledModule {
    pub fn grants(&self, permission: &str) -> bool {
        self.state
            .granted_permissions
            .iter()
            .any(|granted| granted == permission)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ModuleView {
    #[serde(flatten)]
    pub manifest: ManifestSummary,
    /// Stable host label for the browser module origin. It contains no module
    /// ID characters and is safe to concatenate with a configured suffix.
    pub browser_origin_id: String,
    pub enabled: bool,
    pub granted_permissions: Vec<String>,
    pub pending_permissions: Vec<String>,
    pub config_schema: crate::modules::manifest::ModuleConfigSchema,
    pub config: BTreeMap<String, serde_json::Value>,
    pub source: String,
    pub installed_at: String,
    /// The sandbox this host will actually apply, after accounting for the
    /// platform and the module's policy. Windows is always false today.
    pub backend_sandbox_effective: bool,
    pub git: ModuleGitView,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModuleGitView {
    pub is_repo: bool,
    pub repository: Option<String>,
    pub repository_name: Option<String>,
    pub branch: Option<String>,
    pub commit: Option<String>,
    pub commit_short: Option<String>,
    pub dirty: bool,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
}

/// A stable, hostname-safe label for the per-module browser origin. The
/// module ID never appears in the host, so IDs with dots or long names cannot
/// create ambiguous DNS labels.
fn browser_origin_id(id: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(id.as_bytes());
    let mut label = String::with_capacity(18);
    label.push_str("m-");
    for byte in digest.iter().take(8) {
        label.push_str(&format!("{byte:02x}"));
    }
    label
}

impl From<git::RepoStatus> for ModuleGitView {
    fn from(status: git::RepoStatus) -> Self {
        let repository = status
            .repository
            .as_deref()
            .map(crate::config::redact_url_userinfo);
        Self {
            is_repo: status.is_repo,
            repository_name: repository.as_deref().and_then(git::github_repository),
            repository,
            branch: status.branch,
            commit_short: status.commit.as_deref().map(git::short_commit),
            commit: status.commit,
            dirty: status.dirty,
            upstream: status.upstream,
            ahead: status.ahead,
            behind: status.behind,
        }
    }
}

impl ModuleView {
    fn from_module(module: &InstalledModule, status: git::RepoStatus) -> Self {
        let git: ModuleGitView = status.into();
        Self {
            browser_origin_id: browser_origin_id(&module.manifest.id),
            manifest: module.manifest.summary(),
            enabled: module.state.enabled,
            granted_permissions: module.state.granted_permissions.clone(),
            pending_permissions: module.state.pending_permissions.clone(),
            config_schema: module.manifest.config.clone(),
            config: module.state.config.clone(),
            source: safe_source(&module.state.source),
            installed_at: module.state.installed_at.clone(),
            backend_sandbox_effective: crate::modules::sidecar::effective_sandbox_for_manifest(
                &module.manifest,
            ),
            git,
        }
    }
}

struct CachedGitStatus {
    at: Instant,
    status: git::RepoStatus,
}

// Concurrent readers share one probe per checkout. Invalidating drops the
// map's slot, so an in-flight probe cannot repopulate it after replacement.
type GitSlot = Arc<Mutex<Option<CachedGitStatus>>>;

pub struct ModuleStore {
    paths: Paths,
    modules: RwLock<BTreeMap<String, InstalledModule>>,
    state: RwLock<PersistedState>,
    /// Publisher keys used to verify git installs and updates.
    trusted_keys: RwLock<Vec<crate::config::TrustedKey>>,
    /// Git status is relatively expensive (several subprocesses per module).
    /// List views may reuse a very short-lived snapshot; mutations invalidate
    /// it explicitly.
    git_cache: Mutex<HashMap<String, GitSlot>>,
    /// Serializes mutations of checkouts and the shared backup directory.
    /// Inventory reads do not take this lock.
    operation_lock: Mutex<()>,
    storage_locks: [Mutex<()>; 64],
    sidecars: RwLock<Weak<SidecarManager>>,
}

impl ModuleStore {
    pub async fn load(paths: Paths) -> Result<Self> {
        let state = match load_state(&paths.state_file) {
            Ok(state) => state,
            Err(error) => {
                let backup = paths
                    .state_file
                    .with_extension(format!("corrupt.{}", chrono::Utc::now().timestamp()));
                if paths.state_file.is_file() {
                    let _ = std::fs::copy(&paths.state_file, &backup);
                    let _ = crate::util::restrict_file(&backup);
                }
                tracing::error!(
                    %error,
                    backup = %backup.display(),
                    "module state is invalid; starting with conservative permissions"
                );
                PersistedState::default()
            }
        };
        if paths.state_file.is_file() {
            let _ = crate::util::restrict_file(&paths.state_file);
        }
        let store = Self {
            paths,
            modules: RwLock::new(BTreeMap::new()),
            state: RwLock::new(state),
            trusted_keys: RwLock::new(Vec::new()),
            git_cache: Mutex::new(HashMap::new()),
            operation_lock: Mutex::new(()),
            storage_locks: std::array::from_fn(|_| Mutex::new(())),
            sidecars: RwLock::default(),
        };
        store.scan()?;
        store.migrate_sources()?;
        Ok(store)
    }

    pub fn set_trusted_keys(&self, keys: Vec<crate::config::TrustedKey>) {
        *self.trusted_keys.write().expect("trusted keys lock") = keys;
    }

    pub fn attach_sidecars(&self, sidecars: &Arc<SidecarManager>) {
        *self.sidecars.write().expect("sidecar manager lock") = Arc::downgrade(sidecars);
    }

    fn lock_storage(&self, id: &str) -> MutexGuard<'_, ()> {
        use sha2::{Digest, Sha256};
        let slot = usize::from(Sha256::digest(id.as_bytes())[0]) % self.storage_locks.len();
        self.storage_locks[slot]
            .lock()
            .expect("module storage lock")
    }

    pub fn storage_guard(&self, module: &InstalledModule) -> Result<MutexGuard<'_, ()>> {
        let id = &module.manifest.id;
        let guard = self.lock_storage(id);
        let live = self.get(id).context("module removed")?;
        if live.state.installed_at != module.state.installed_at
            || live.state.source != module.state.source
            || !live.state.enabled
            || !live.grants("storage")
        {
            bail!("module changed; reopen it before accessing storage");
        }
        Ok(guard)
    }

    fn verify_tree(&self, root: &Path, allow_unsigned: bool) -> Result<()> {
        let keys = self.trusted_keys.read().expect("trusted keys lock").clone();
        crate::modules::signing::verify_tree(root, &keys, allow_unsigned, false)
            .map(|_| ())
            .with_context(|| {
                format!(
                    "module at {} is not signed by a trusted publisher",
                    root.display()
                )
            })
    }

    fn scan(&self) -> Result<()> {
        let mut modules = BTreeMap::new();
        let mut git_available = None;
        if !self.paths.modules_dir.exists() {
            std::fs::create_dir_all(&self.paths.modules_dir)?;
        }
        for entry in std::fs::read_dir(&self.paths.modules_dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let root = entry.path();
            let manifest = match Manifest::load(&root) {
                Ok(manifest) => manifest,
                Err(error) => {
                    tracing::warn!(path = %root.display(), %error, "skipping invalid module");
                    continue;
                }
            };
            if *git_available.get_or_insert_with(util::git_available) {
                match git::init_checkout(
                    &root,
                    &format!(
                        "Import {} {} into its module repository",
                        manifest.name, manifest.version
                    ),
                ) {
                    Ok(true) => {
                        tracing::info!(module = %manifest.id, "initialized module repository")
                    }
                    Ok(false) => {}
                    Err(error) => {
                        tracing::warn!(module = %manifest.id, %error, "module is not a git checkout")
                    }
                }
            }
            let mut state = self
                .state
                .read()
                .expect("module state lock")
                .modules
                .get(&manifest.id)
                .cloned()
                .unwrap_or_else(|| conservative_module_state(&manifest));
            state.config = merge_config(state.config.clone(), &manifest);
            let policy = backend_policy_fingerprint(&manifest);
            if !state.policy_fingerprint.is_empty() && state.policy_fingerprint != policy {
                // The backend policy changed outside the update path (manual
                // checkout, crash, or restored files). Sensitive grants must be
                // reviewed again before they are usable.
                state
                    .granted_permissions
                    .retain(|permission| !is_sensitive_permission(permission));
            }
            state.policy_fingerprint = policy;
            state
                .granted_permissions
                .retain(|permission| manifest.permissions.contains(permission));
            state.pending_permissions = manifest
                .permissions
                .iter()
                .filter(|permission| !state.granted_permissions.contains(permission))
                .cloned()
                .collect();
            modules.insert(
                manifest.id.clone(),
                InstalledModule {
                    manifest,
                    root,
                    state,
                },
            );
        }
        let mut live = self.modules.write().expect("module lock");
        *live = modules;
        self.git_cache.lock().expect("git cache lock").clear();
        Ok(())
    }

    fn migrate_sources(&self) -> Result<()> {
        let mut changed = false;
        {
            let mut modules = self.modules.write().expect("module lock");
            let mut persisted = self.state.write().expect("state lock");
            for module in modules.values_mut() {
                let source = if module.state.source == "builtin" {
                    Some(format!("local:{}", module.root.display()))
                } else {
                    // The original authoring directory may be temporary.
                    // Its disappearance must not change the recorded origin.
                    None
                };
                let Some(source) = source else {
                    continue;
                };
                module.state.source = source.clone();
                if let Some(record) = persisted.modules.get_mut(&module.manifest.id) {
                    record.source = source;
                }
                changed = true;
            }
        }
        if changed {
            self.save_state()?;
        }
        Ok(())
    }

    fn save_state(&self) -> Result<()> {
        let state = self.state.read().expect("state lock").clone();
        self.persist(&state)
    }

    fn persist(&self, state: &PersistedState) -> Result<()> {
        let raw = serde_json::to_vec_pretty(&state)?;
        if let Err(error) = util::write_atomic(&self.paths.state_file, &raw)
            && std::fs::read(&self.paths.state_file).ok().as_ref() != Some(&raw)
        {
            return Err(error);
        }
        Ok(())
    }

    fn git_slot(&self, id: &str) -> GitSlot {
        self.git_cache
            .lock()
            .expect("git cache lock")
            .entry(id.to_owned())
            .or_default()
            .clone()
    }

    fn invalidate_git(&self, id: &str) {
        self.git_cache.lock().expect("git cache lock").remove(id);
    }

    fn view(&self, module: &InstalledModule) -> ModuleView {
        Self::cached_view(module, self.git_slot(&module.manifest.id))
    }

    fn cached_view(module: &InstalledModule, slot: GitSlot) -> ModuleView {
        const TTL: Duration = Duration::from_secs(2);
        let mut cached = slot.lock().expect("git status lock");
        let now = Instant::now();
        let status = if let Some(entry) = cached.as_ref().filter(|c| now.duration_since(c.at) < TTL)
        {
            entry.status.clone()
        } else {
            let status = git::inventory_status(&module.root);
            *cached = Some(CachedGitStatus {
                at: now,
                status: status.clone(),
            });
            status
        };
        drop(cached);
        ModuleView::from_module(module, status)
    }

    pub fn list(&self) -> Vec<ModuleView> {
        // Snapshot the slots with their modules, then release both map locks
        // before running Git or waiting for another reader's probe.
        let modules = self
            .modules
            .read()
            .expect("module lock")
            .values()
            .map(|module| (module.clone(), self.git_slot(&module.manifest.id)))
            .collect::<Vec<_>>();
        modules
            .into_iter()
            .map(|(module, slot)| Self::cached_view(&module, slot))
            .collect()
    }

    pub fn summaries(&self) -> Vec<ManifestSummary> {
        self.modules
            .read()
            .expect("module lock")
            .values()
            .map(|module| module.manifest.summary())
            .collect()
    }

    /// Cheap module snapshots for lifecycle work. Unlike `list`, this does not
    /// run git commands for every module.
    pub fn installed(&self) -> Vec<InstalledModule> {
        self.modules
            .read()
            .expect("module lock")
            .values()
            .cloned()
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<InstalledModule> {
        self.modules.read().expect("module lock").get(id).cloned()
    }

    /// Resolve a per-module browser origin host label such as
    /// `m-0123456789abcdef-<tab>-<node>`. Instance and node suffixes are
    /// intentionally ignored; they isolate storage, not identity.
    pub fn for_browser_origin_label(&self, label: &str) -> Option<InstalledModule> {
        let label = label.get(..18)?.to_ascii_lowercase();
        self.modules
            .read()
            .expect("module lock")
            .values()
            .find(|module| browser_origin_id(&module.manifest.id) == label)
            .cloned()
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let _operation = self.operation_lock.lock().expect("module operation lock");
        let mut module = self.get(id).context("module not found")?;
        module.state.enabled = enabled;
        self.save_module(module)
    }

    fn save_module(&self, module: InstalledModule) -> Result<()> {
        let id = module.manifest.id.clone();
        let mut candidate = self.state.read().expect("state lock").clone();
        candidate.modules.insert(id.clone(), module.state.clone());
        self.persist(&candidate)?;
        *self.state.write().expect("state lock") = candidate;
        self.modules
            .write()
            .expect("module lock")
            .insert(id, module);
        Ok(())
    }

    pub fn install_from_path(&self, source: &Path) -> Result<ModuleView> {
        self.apply(self.prepare_local(source)?, None)
    }

    pub fn prepare_local(&self, source: &Path) -> Result<PreparedChange> {
        self.stage(
            source,
            false,
            format!("local:{}", source.canonicalize()?.display()),
        )
    }

    pub fn install_from_path_restricted(&self, source: &Path) -> Result<ModuleView> {
        let mut change = self.stage(source, false, format!("package:{}", digest_tree(source)?))?;
        change.restricted = true;
        change.mode = ChangeMode::Create;
        self.apply(change, None)
    }

    pub fn install_new_from_path(&self, source: &Path) -> Result<ModuleView> {
        let mut change = self.prepare_local(source)?;
        change.mode = ChangeMode::Create;
        self.apply(change, None)
    }

    pub fn install_edit_if_unchanged(
        &self,
        source: &Path,
        expected_digest: &str,
    ) -> Result<ModuleView> {
        let mut change = self.prepare_local(source)?;
        change.mode = ChangeMode::Edit(expected_digest.to_owned());
        self.apply(change, None)
    }

    pub fn install_from_source(&self, source: &str, branch: Option<&str>) -> Result<ModuleView> {
        self.install_from_source_with_options(source, branch, true)
    }

    /// Install a git module, optionally requiring a trusted package signature.
    pub fn install_from_source_with_options(
        &self,
        source: &str,
        branch: Option<&str>,
        allow_unsigned: bool,
    ) -> Result<ModuleView> {
        self.apply(self.prepare_remote(source, branch, allow_unsigned)?, None)
    }

    pub fn prepare_remote(
        &self,
        source: &str,
        branch: Option<&str>,
        allow_unsigned: bool,
    ) -> Result<PreparedChange> {
        let source = source.trim();
        if !git::is_remote(source) {
            bail!("module source must be a git URL");
        }
        let temp = tempfile::tempdir().context("could not create a module checkout")?;
        let checkout = temp.path().join("checkout");
        git::clone(source, branch, &checkout)?;
        self.verify_tree(&checkout, allow_unsigned)?;
        let label = match branch {
            Some(branch) => format!("git:{source}#{branch}"),
            None => format!("git:{source}"),
        };
        self.stage(&checkout, true, safe_source(&label))
    }

    /// Install a tree prepared from the module index after checking the
    /// index's immutable id, version, and tree digest. The index is the
    /// integrity boundary for this path, so no publisher signature is needed.
    pub fn install_from_index_tree(
        &self,
        source: &Path,
        include_git: bool,
        expected_id: &str,
        expected_version: &str,
        expected_digest: &str,
    ) -> Result<ModuleView> {
        self.apply(
            self.prepare_index_tree(
                source,
                include_git,
                expected_id,
                expected_version,
                expected_digest,
                &format!("index:{expected_id}"),
            )?,
            None,
        )
    }

    pub fn prepare_index_tree(
        &self,
        source: &Path,
        include_git: bool,
        expected_id: &str,
        expected_version: &str,
        expected_digest: &str,
        label: &str,
    ) -> Result<PreparedChange> {
        let root = find_module_root(source)?;
        let manifest = Manifest::load(&root)?;
        if manifest.id != expected_id {
            bail!(
                "module index expected {}, but the package contains {}",
                expected_id,
                manifest.id
            );
        }
        if manifest.version != expected_version {
            bail!(
                "module index expected {} {}, but the package contains {}",
                expected_id,
                expected_version,
                manifest.version
            );
        }
        let actual = crate::modules::signing::digest_tree(&root)?;
        if !actual.eq_ignore_ascii_case(expected_digest) {
            bail!("module contents do not match the module index digest");
        }
        let change = self.stage(&root, include_git, label.into())?;
        if change.manifest.id != expected_id
            || change.manifest.version != expected_version
            || !digest_tree(change.staging.path())?.eq_ignore_ascii_case(expected_digest)
        {
            bail!("staged module does not match the module index");
        }
        Ok(change)
    }

    fn stage(&self, source: &Path, include_git: bool, label: String) -> Result<PreparedChange> {
        let root = find_module_root(source)?;
        let staging = tempfile::tempdir_in(&self.paths.data_dir)?;
        if staging
            .path()
            .canonicalize()?
            .starts_with(root.canonicalize()?)
        {
            bail!("module source contains the staging directory");
        }
        copy_module_tree(&root, staging.path(), include_git)?;
        let manifest = Manifest::load(staging.path())?;
        manifest.validate(staging.path())?;
        if digest_tree(&root)? != digest_tree(staging.path())? {
            bail!("module changed during staging or contains unsupported files");
        }
        Ok(PreparedChange {
            staging,
            manifest,
            source: label,
            restricted: false,
            mode: ChangeMode::Distribution,
        })
    }

    fn next_state(
        change: &PreparedChange,
        previous: Option<&InstalledModule>,
        source_changed: bool,
    ) -> ModuleState {
        let installed = &change.manifest;
        let (mut granted_permissions, mut pending_permissions) = if let Some(previous) = previous {
            if source_changed {
                // A different source replacing an existing module is a new
                // trust decision. Never carry a previous backend/agent grant
                // across that boundary without a fresh review.
                (Vec::new(), installed.permissions.clone())
            } else {
                let mut granted = previous.state.granted_permissions.clone();
                granted.retain(|permission| installed.permissions.contains(permission));
                let pending = installed
                    .permissions
                    .iter()
                    .filter(|permission| !granted.contains(permission))
                    .cloned()
                    .collect();
                (granted, pending)
            }
        } else if !change.restricted && !matches!(change.mode, ChangeMode::Restore(_)) {
            let granted: Vec<String> = installed
                .permissions
                .iter()
                .filter(|permission| !is_sensitive_permission(permission))
                .cloned()
                .collect();
            let pending = installed
                .permissions
                .iter()
                .filter(|permission| !granted.contains(permission))
                .cloned()
                .collect();
            (granted, pending)
        } else {
            (Vec::new(), installed.permissions.clone())
        };
        if let Some(previous) = previous
            && installed.permissions.iter().any(|p| p == "backend")
            && backend_policy_changed(&previous.manifest, installed)
        {
            // Sandbox policy is a security control, not ordinary metadata.
            // A source update that relaxes it must go back through the
            // permission review instead of silently running with more access.
            granted_permissions.retain(|permission| permission != "backend");
            if !pending_permissions
                .iter()
                .any(|permission| permission == "backend")
            {
                pending_permissions.push("backend".into());
            }
        }
        let previous_config = previous
            .filter(|_| !source_changed)
            .map(|module| module.state.config.clone())
            .unwrap_or_default();
        ModuleState {
            enabled: previous
                .as_ref()
                .map(|module| module.state.enabled)
                .unwrap_or(true),
            granted_permissions,
            pending_permissions,
            config: merge_config(previous_config, installed),
            source: change.source.clone(),
            installed_at: util::now_iso(),
            policy_fingerprint: backend_policy_fingerprint(installed),
        }
    }

    pub fn customized(&self, module: &InstalledModule) -> Result<bool> {
        let digest = digest_tree(&module.root)?;
        // A different (or unknown) distribution already requires review.
        // Otherwise check the live worktree, never the inventory's TTL cache.
        Ok(self.distribution_changed(&module.manifest.id, &digest) || {
            let status = git::worktree_status(&module.root);
            status.dirty || status.ahead > 0
        })
    }

    pub(super) fn change_action(
        installed: bool,
        switching: bool,
        customized: bool,
    ) -> &'static str {
        if !installed {
            "install"
        } else if switching {
            "switch_source"
        } else if customized {
            "customized"
        } else {
            "update"
        }
    }

    fn is_customized(&self, id: &str, digest: &str, status: &git::RepoStatus) -> bool {
        status.dirty || status.ahead > 0 || self.distribution_changed(id, digest)
    }

    fn distribution_changed(&self, id: &str, digest: &str) -> bool {
        self.state
            .read()
            .expect("state lock")
            .upstream
            .get(id)
            .map(String::as_str)
            != Some(digest)
    }

    pub fn preview(&self, change: &PreparedChange) -> Result<ChangePlan> {
        let _op = self.operation_lock.lock().expect("module operation lock");
        self.plan(change, self.get(&change.manifest.id).as_ref())
    }

    fn plan(
        &self,
        change: &PreparedChange,
        previous: Option<&InstalledModule>,
    ) -> Result<ChangePlan> {
        use sha2::{Digest, Sha256};
        let id = &change.manifest.id;
        let root = self.paths.module_dir(id);
        if previous.is_none() && exists(&root)? {
            bail!("module directory already exists; inspect it before installing");
        }
        if let Some(old) = previous
            && (old.root != root || !exists(&root)?)
        {
            bail!("module directory changed; reload before continuing");
        }
        let rollback = previous.map(|m| digest_tree(&m.root)).transpose()?;
        let git = previous.map(|m| git::status(&m.root)).unwrap_or_default();
        let customized = rollback
            .as_deref()
            .is_some_and(|digest| self.is_customized(id, digest, &git));
        let previous_source = previous.map(|m| safe_source(&m.state.source));
        let source_changed = previous_source
            .as_ref()
            .is_some_and(|s| s != &change.source);
        match &change.mode {
            ChangeMode::IndexUpdate(installed_at)
                if previous.map(|m| &m.state.installed_at) != Some(installed_at) =>
            {
                bail!("module changed while preparing the update; review it again")
            }
            ChangeMode::Create if previous.is_some() => {
                bail!("module `{id}` already exists; choose a new ID")
            }
            ChangeMode::Edit(expected) if rollback.as_ref() != Some(expected) => bail!(
                "module `{id}` changed or was removed during the edit; compare the retained workshop"
            ),
            ChangeMode::Git(head) if source_changed || git.commit.as_ref() != Some(head) => {
                bail!("module changed while preparing the update; review it again")
            }
            _ => {}
        }
        let old = previous
            .map(|m| m.manifest.permissions.as_slice())
            .unwrap_or_default();
        let new = &change.manifest.permissions;
        let mut plan = ChangePlan {
            id: id.clone(),
            action: Self::change_action(previous.is_some(), source_changed, customized),
            source: change.source.clone(),
            previous_source,
            version: change.manifest.version.clone(),
            previous_version: previous.map(|m| m.manifest.version.clone()),
            customized,
            source_changed,
            added_permissions: new.iter().filter(|p| !old.contains(p)).cloned().collect(),
            removed_permissions: old.iter().filter(|p| !new.contains(p)).cloned().collect(),
            changed_files: if customized || source_changed {
                let mut files = Vec::new();
                compare_files(&root, change.staging.path(), Path::new(""), &mut files)?;
                files
            } else {
                Vec::new()
            },
            pending_permissions: Self::next_state(change, previous, source_changed)
                .pending_permissions,
            rollback,
            digest: digest_tree(change.staging.path())?,
            confirmation: String::new(),
        };
        let restore = match &change.mode {
            ChangeMode::Restore(record) => Some(&record.snapshot),
            _ => None,
        };
        let input = serde_json::to_vec(&(&plan, previous.map(|m| &m.state), git.commit, restore))?;
        plan.confirmation = hex::encode(Sha256::digest(input));
        Ok(plan)
    }

    fn quiesced(
        &self,
        id: &str,
        operation: impl FnOnce(&mut BTreeMap<String, InstalledModule>) -> Result<()>,
    ) -> Result<()> {
        let sidecars = self
            .sidecars
            .read()
            .expect("sidecar manager lock")
            .upgrade();
        // RPC storage also takes these locks in this order. Do not expose
        // the old manifest to the supervisor or new requests mid-swap.
        let _storage = self.lock_storage(id);
        let mut modules = self.modules.write().expect("module lock");
        let was_running = sidecars
            .as_ref()
            .is_some_and(|manager| manager.is_running(id));
        let _startup = sidecars
            .as_ref()
            .map(|manager| manager.quiesce(id))
            .transpose()?;
        let result = operation(&mut modules);
        if result.is_ok()
            && let Some(manager) = &sidecars
        {
            manager.published(
                id,
                modules
                    .get(id)
                    .map(|module| module.state.installed_at.clone()),
            );
        }
        if result.is_err()
            && was_running
            && let Some(manager) = sidecars
            && let Some(module) = modules.get(id).cloned()
            && module.state.enabled
            && module.grants("backend")
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move {
                if let Err(error) = manager.start(&module).await {
                    manager.record_failure(&module.manifest.id, error.to_string());
                }
            });
        }
        result
    }

    pub fn apply(
        &self,
        mut change: PreparedChange,
        confirmation: Option<&str>,
    ) -> Result<ModuleView> {
        let _op = self.operation_lock.lock().expect("module operation lock");
        let id = change.manifest.id.clone();
        let previous = self.get(&id);
        let destination = self.paths.module_dir(&id);
        let staged = change.staging.path();
        let editing = matches!(change.mode, ChangeMode::Edit(_));
        if editing {
            let old = previous.as_ref().context("module removed during edit")?;
            change.source = safe_source(&old.state.source);
            // The workshop's .git is untrusted and may be stale. Carry over
            // the current repository, including checkpoints made mid-job.
            let repo = old.root.join(".git");
            if exists(&repo)? {
                let target = staged.join(".git");
                std::fs::create_dir(&target)?;
                copy_module_tree_inner(&repo, &target, true, &old.root)?;
            }
        }
        if util::git_available() {
            git::init_checkout(
                staged,
                &format!("Install {} {}", id, change.manifest.version),
            )?;
            if editing {
                git::commit_all(staged, "Orqella agent module edit")?;
            }
        }
        let plan = self.plan(&change, previous.as_ref())?;
        if let Some(token) = confirmation {
            if token != plan.confirmation {
                bail!("change plan expired; compare the current versions again");
            }
        } else if matches!(
            change.mode,
            ChangeMode::Distribution | ChangeMode::IndexUpdate(_)
        ) && change.source.starts_with("index:")
            && let Some(old) = &previous
            && super::index::version_cmp(&change.manifest.version, &old.manifest.version)
                != std::cmp::Ordering::Greater
        {
            bail!("no newer index release; preview and confirm to reinstall or downgrade");
        } else if !editing
            && (plan.customized
                || plan.source_changed
                || matches!(change.mode, ChangeMode::Restore(_)))
        {
            bail!(
                "{}: review the change plan before replacing `{id}`",
                if plan.source_changed {
                    "switch source"
                } else {
                    "customized module"
                }
            );
        }
        let state = Self::next_state(&change, previous.as_ref(), plan.source_changed);
        let mut candidate = self.state.read().expect("state lock").clone();
        candidate.modules.insert(id.clone(), state.clone());
        match &change.mode {
            ChangeMode::Edit(_) => {}
            ChangeMode::Restore(record) => {
                candidate.upstream.remove(&id);
                if let Some(digest) = &record.upstream {
                    candidate.upstream.insert(id.clone(), digest.clone());
                }
            }
            _ => {
                candidate.upstream.insert(id.clone(), plan.digest.clone());
            }
        }
        let installed = InstalledModule {
            root: destination.clone(),
            manifest: change.manifest.clone(),
            state,
        };
        self.quiesced(&id, |modules| {
            // Recheck after stopping: the sidecar or an outside editor could
            // have touched the live checkout while building the candidate.
            if self.plan(&change, previous.as_ref())?.confirmation != plan.confirmation {
                bail!("module changed before publication; review it again");
            }
            Moves::run(|moves| {
                let mut preserve = None;
                if let Some(old) = &previous {
                    let record = self.snapshot(
                        old,
                        plan.rollback.clone().context("missing rollback digest")?,
                    );
                    let backup = self
                        .new_snapshot(moves, CODE_HISTORY, &record)?
                        .join("code");
                    moves.rename(&destination, &backup)?;
                    let data = backup.join("data");
                    if plan.source_changed {
                        self.retain_data(moves, &record, &data)?;
                    } else if exists(&data)? {
                        if !data.is_dir() {
                            bail!("invalid module data directory");
                        }
                        preserve = Some(data);
                    }
                } else if exists(&self.storage_path(&id))? {
                    // Pre-retention uninstalls could leave KV data behind.
                    let mut orphan = self.snapshot(&installed, String::new());
                    orphan.source = "unknown (legacy storage)".into();
                    orphan.version.clear();
                    self.retain_data(moves, &orphan, &destination.join("data"))?;
                }
                moves.rename(staged, &destination)?;
                if let Some(data) = preserve {
                    moves.rename(&data, &destination.join("data"))?;
                }
                self.persist(&candidate)
            })?;
            *self.state.write().expect("state lock") = candidate;
            modules.insert(id.clone(), installed.clone());
            self.invalidate_git(&id);
            Ok(())
        })?;
        if let Err(error) = self.prune(&id) {
            tracing::warn!(%id, %error, "code history cleanup failed");
        }
        Ok(self.view(&installed))
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let _op = self.operation_lock.lock().expect("module operation lock");
        let module = self.get(id).context("module not found")?;
        let mut candidate = self.state.read().expect("state lock").clone();
        candidate.modules.remove(id);
        candidate.upstream.remove(id);
        self.quiesced(id, |modules| {
            let record = self.snapshot(&module, digest_tree(&module.root)?);
            Moves::run(|moves| {
                let code = self
                    .new_snapshot(moves, CODE_HISTORY, &record)?
                    .join("code");
                moves.rename(&module.root, &code)?;
                self.retain_data(moves, &record, &code.join("data"))?;
                self.persist(&candidate)
            })?;
            *self.state.write().expect("state lock") = candidate;
            modules.remove(id);
            self.invalidate_git(id);
            Ok(())
        })?;
        if let Err(error) = self.prune(id) {
            tracing::warn!(%id, %error, "code history cleanup failed");
        }
        Ok(())
    }

    /// Reload manifests and git metadata after files changed on disk.
    pub fn rescan(&self) -> Result<()> {
        let _operation = self.operation_lock.lock().expect("module operation lock");
        self.scan()
    }

    /// Commit the current module tree to its own repository.
    pub fn checkpoint(&self, id: &str, message: &str) -> Result<ModuleView> {
        let _operation = self.operation_lock.lock().expect("module operation lock");
        let module = self.get(id).context("module not found")?;
        git::ensure_repo(&module.root, message)?;
        git::commit_all(&module.root, message)?;
        self.invalidate_git(id);
        Ok(self.view(&module))
    }

    /// Fast-forward the module checkout from its configured upstream.
    pub fn update_from_git(&self, id: &str) -> Result<ModuleView> {
        self.update_from_git_with_options(id, true)
    }

    /// Fast-forward the module checkout and verify the new tree when required.
    pub fn update_from_git_with_options(
        &self,
        id: &str,
        allow_unsigned: bool,
    ) -> Result<ModuleView> {
        self.apply(self.prepare_git(id, allow_unsigned)?, None)
    }

    pub fn prepare_git(&self, id: &str, allow_unsigned: bool) -> Result<PreparedChange> {
        let module = self.get(id).context("module not found")?;
        if !module.state.source.starts_with("git:") {
            bail!("not a Git-managed module; install from the intended source instead");
        }
        let status = git::status(&module.root);
        let customized = self.is_customized(id, &digest_tree(&module.root)?, &status);
        let origin = status.repository.context("missing module origin")?;
        let label = safe_source(&format!("git:{origin}"));
        let source = safe_source(&module.state.source);
        let branch = status.branch.as_deref().context("missing module branch")?;
        if status
            .upstream
            .as_deref()
            .and_then(|s| s.strip_prefix("origin/"))
            != Some(branch)
            || (source != label && source != format!("{label}#{branch}"))
        {
            bail!("module origin or upstream changed; review a source switch instead");
        }
        if customized {
            // A clean upstream clone makes a comparison possible even when
            // the local checkout has diverged. Only an explicit, current
            // confirmation can replace those edits.
            let mut change = self.prepare_remote(&origin, Some(branch), allow_unsigned)?;
            if change.manifest.id != id {
                bail!("upstream changed the module ID");
            }
            change.source = source;
            change.mode = ChangeMode::Git(status.commit.context("missing module HEAD")?);
            return Ok(change);
        }
        // Fetch and fast-forward an independent copy. Even .git and the
        // working tree are unchanged if validation or the subsequent swap fails.
        let mut change = self.stage(&module.root, true, source)?;
        let staged = change.staging.path();
        git::fetch(staged)?;
        let target = git::upstream_commit(staged)?;
        git::fast_forward(staged, &target)?;
        if git::run(staged, &["rev-parse", "HEAD"])? != target {
            bail!("module has local commits; cannot fast-forward");
        }
        self.verify_tree(staged, allow_unsigned)?;
        change.manifest = Manifest::load(staged)?;
        change.manifest.validate(staged)?;
        if change.manifest.id != id || staged.join("data").try_exists()? {
            bail!("updated tree changed the module ID or includes runtime data");
        }
        change.mode = ChangeMode::Git(status.commit.context("missing module HEAD")?);
        Ok(change)
    }

    pub fn set_permissions(&self, id: &str, permissions: Vec<String>) -> Result<ModuleView> {
        let _operation = self.operation_lock.lock().expect("module operation lock");
        let mut module = self.get(id).context("module not found")?;
        for permission in &permissions {
            if !module.manifest.permissions.contains(permission) {
                bail!("module does not declare permission {permission}");
            }
        }
        module.state.granted_permissions = permissions.clone();
        module.state.policy_fingerprint = backend_policy_fingerprint(&module.manifest);
        module.state.pending_permissions = module
            .manifest
            .permissions
            .iter()
            .filter(|permission| !permissions.contains(permission))
            .cloned()
            .collect();
        self.save_module(module.clone())?;
        Ok(self.view(&module))
    }
}

fn backend_policy_fingerprint(manifest: &Manifest) -> String {
    use sha2::Digest;
    let mut read_paths = manifest.backend.read_paths.clone();
    read_paths.sort();
    let mut value = serde_json::json!({
        "kind": manifest.backend.kind,
        "platforms": manifest.backend.platforms,
        "sandbox": manifest.backend.sandbox,
        "network": manifest.backend.network,
        "read_paths": read_paths,
        "command": manifest.backend.command,
        "artifacts": manifest.backend.artifacts,
        "requirements": manifest.backend.requirements,
        "python": manifest.backend.python,
        "health_path": manifest.backend.health_path,
        "ready_timeout_ms": manifest.backend.ready_timeout_ms,
    });
    // Only modules that actually use MCP contribute to the reviewed policy.
    // Existing modules without a `[mcp]` section must keep their old
    // fingerprint after upgrading, otherwise every sensitive grant would be
    // revoked on the first daemon restart with this feature.
    if manifest.mcp.enabled || !manifest.mcp.tools.is_empty() {
        value["mcp"] = serde_json::to_value(&manifest.mcp).unwrap_or(serde_json::Value::Null);
    }
    hex::encode(sha2::Sha256::digest(value.to_string().as_bytes()))
}

fn backend_policy_changed(previous: &Manifest, next: &Manifest) -> bool {
    let previous_sandbox = previous.backend.sandbox.unwrap_or(true);
    let next_sandbox = next.backend.sandbox.unwrap_or(true);
    let mut previous_paths = previous.backend.read_paths.clone();
    let mut next_paths = next.backend.read_paths.clone();
    previous_paths.sort();
    next_paths.sort();
    previous_sandbox != next_sandbox
        || previous.backend.kind != next.backend.kind
        || previous.backend.platforms != next.backend.platforms
        || previous.backend.health_path != next.backend.health_path
        || previous.backend.ready_timeout_ms != next.backend.ready_timeout_ms
        || previous.backend.network != next.backend.network
        || previous_paths != next_paths
        || previous.backend.command != next.backend.command
        || previous.backend.artifacts != next.backend.artifacts
        || previous.backend.requirements != next.backend.requirements
        || previous.backend.python != next.backend.python
        // Tool declarations are part of the reviewed execution surface. A
        // module update that adds or changes MCP tools must re-consent the
        // backend grant before the new tools can run.
        || previous.mcp != next.mcp
}

/// Renames are undone in strict reverse order, including data transfers.
/// Never recursively delete a checkout on an error path: it may contain the
/// only copy of the user's data. Stop if a rollback move itself fails.
#[derive(Default)]
struct Moves {
    done: Vec<(PathBuf, PathBuf)>,
    created: Vec<PathBuf>,
}

impl Moves {
    fn run(f: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        let mut moves = Self::default();
        if let Err(error) = f(&mut moves) {
            for (from, to) in moves.done.iter().rev() {
                std::fs::rename(to, from).with_context(|| {
                    format!(
                        "{error:#}; rollback failed: recover {} to {}",
                        to.display(),
                        from.display()
                    )
                })?;
            }
            for path in moves.created {
                let _ = std::fs::remove_file(path.join("snapshot.json"));
                let _ = std::fs::remove_dir(path);
            }
            return Err(error);
        }
        Ok(())
    }

    fn rename(&mut self, from: &Path, to: &Path) -> Result<()> {
        if exists(to)? {
            bail!("refusing to overwrite {}", to.display());
        }
        std::fs::rename(from, to)
            .with_context(|| format!("moving {} to {}", from.display(), to.display()))?;
        self.done.push((from.into(), to.into()));
        Ok(())
    }
}

fn exists(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_symlink() => bail!("refusing symlink {}", path.display()),
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

impl ModuleStore {
    fn storage_path(&self, id: &str) -> PathBuf {
        self.paths
            .data_dir
            .join("module-data")
            .join(format!("{id}.json"))
    }

    fn snapshot_path(&self, area: &str, id: &str, snapshot: &str) -> Result<PathBuf> {
        util::validate_module_id(id)?;
        if snapshot.len() != 32 || !snapshot.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("invalid snapshot ID");
        }
        let mut path = self.paths.data_dir.clone();
        for component in area.split('/').chain([id, snapshot]) {
            path.push(component);
            exists(&path)?;
        }
        Ok(path)
    }

    fn snapshot(&self, module: &InstalledModule, digest: String) -> Snapshot {
        let id = &module.manifest.id;
        Snapshot {
            id: id.clone(),
            snapshot: uuid::Uuid::new_v4().simple().to_string(),
            at: util::now_iso(),
            source: safe_source(&module.state.source),
            version: module.manifest.version.clone(),
            digest,
            upstream: self
                .state
                .read()
                .expect("state lock")
                .upstream
                .get(id)
                .cloned(),
        }
    }

    fn new_snapshot(&self, moves: &mut Moves, area: &str, record: &Snapshot) -> Result<PathBuf> {
        let path = self.snapshot_path(area, &record.id, &record.snapshot)?;
        std::fs::create_dir_all(path.parent().expect("snapshot parent"))?;
        std::fs::create_dir(&path)?;
        moves.created.push(path.clone());
        util::restrict_dir(&path)?;
        util::write_atomic(&path.join("snapshot.json"), &serde_json::to_vec(record)?)?;
        Ok(path)
    }

    fn read_snapshot(&self, area: &str, id: &str, snapshot: &str) -> Result<(PathBuf, Snapshot)> {
        let path = self.snapshot_path(area, id, snapshot)?;
        let file = util::open_read_no_follow(&path.join("snapshot.json"))?;
        let record: Snapshot = serde_json::from_reader(file)?;
        if record.id != id || record.snapshot != snapshot {
            bail!("snapshot identity mismatch");
        }
        Ok((path, record))
    }

    fn snapshots(&self, area: &str, filter: Option<&str>) -> Result<Vec<Snapshot>> {
        let mut records = vec![];
        let root = self.paths.data_dir.join(area);
        if !exists(&root)? {
            return Ok(records);
        }
        for dir in std::fs::read_dir(root)? {
            let dir = dir?;
            let id = dir.file_name().to_string_lossy().into_owned();
            if !dir.file_type()?.is_dir()
                || filter.is_some_and(|s| s != id)
                || util::validate_module_id(&id).is_err()
            {
                continue;
            }
            for entry in std::fs::read_dir(dir.path())? {
                let entry = entry?;
                if !entry.file_type()?.is_dir() {
                    continue;
                }
                let key = entry.file_name().to_string_lossy().into_owned();
                if let Ok((path, record)) = self.read_snapshot(area, &id, &key)
                    && (if area == CODE_HISTORY {
                        path.join("code").is_dir()
                    } else {
                        path.join("data").is_dir() || path.join("storage.json").is_file()
                    })
                {
                    records.push(record);
                }
            }
        }
        records.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| b.snapshot.cmp(&a.snapshot)));
        Ok(records)
    }

    pub fn history(&self) -> Result<History> {
        let _op = self.operation_lock.lock().expect("module operation lock");
        Ok(History {
            code: self.snapshots(CODE_HISTORY, None)?,
            retained: self.snapshots(RETAINED, None)?,
        })
    }

    fn prune(&self, id: &str) -> Result<()> {
        for record in self
            .snapshots(CODE_HISTORY, Some(id))?
            .iter()
            .skip(MAX_CODE_VERSIONS)
        {
            let path = self.snapshot_path(CODE_HISTORY, id, &record.snapshot)?;
            if exists(&path.join("code"))? && !exists(&path.join("code/data"))? {
                std::fs::remove_dir_all(path)?;
            }
        }
        Ok(())
    }

    fn retain_data(&self, moves: &mut Moves, record: &Snapshot, data: &Path) -> Result<()> {
        let storage = self.storage_path(&record.id);
        exists(storage.parent().expect("storage parent"))?;
        let runtime = exists(data)?;
        let host = exists(&storage)?;
        if !runtime && !host {
            return Ok(());
        }
        if (runtime && !data.is_dir()) || (host && !storage.is_file()) {
            bail!("unexpected module data type");
        }
        let path = self.new_snapshot(moves, RETAINED, record)?;
        if runtime {
            moves.rename(data, &path.join("data"))?;
        }
        if host {
            moves.rename(&storage, &path.join("storage.json"))?;
        }
        Ok(())
    }

    pub fn prepare_restore(&self, id: &str, snapshot: &str) -> Result<PreparedChange> {
        let (path, record) = self.read_snapshot(CODE_HISTORY, id, snapshot)?;
        let root = path.join("code");
        if !exists(&root)? || exists(&root.join("data"))? {
            bail!("invalid code snapshot");
        }
        let mut change = self.stage(&root, true, record.source.clone())?;
        if change.manifest.id != id || digest_tree(change.staging.path())? != record.digest {
            bail!("saved code does not match the rollback point");
        }
        change.mode = ChangeMode::Restore(record);
        Ok(change)
    }

    pub fn delete_data(&self, id: &str, snapshot: &str, source: &str) -> Result<()> {
        let _op = self.operation_lock.lock().expect("module operation lock");
        let (path, record) = self.read_snapshot(RETAINED, id, snapshot)?;
        if record.source != source {
            bail!("confirm the retained data source");
        }
        // Only retained data is eligible, never an installed module or code snapshot.
        if exists(&path.join("data"))? {
            std::fs::remove_dir_all(path.join("data"))?;
        }
        if exists(&path.join("storage.json"))? {
            std::fs::remove_file(path.join("storage.json"))?;
        }
        std::fs::remove_file(path.join("snapshot.json"))?;
        std::fs::remove_dir(path)?;
        Ok(())
    }

    pub fn restore_data(
        &self,
        id: &str,
        snapshot: &str,
        source: &str,
        target_source: &str,
    ) -> Result<ModuleView> {
        let _op = self.operation_lock.lock().expect("module operation lock");
        let (path, record) = self.read_snapshot(RETAINED, id, snapshot)?;
        let module = self
            .get(id)
            .context("install the module before restoring data")?;
        if record.source != source
            || safe_source(&module.state.source) != target_source
            || source.is_empty()
            || target_source.is_empty()
        {
            bail!("confirm both the retained source and the current module source");
        }
        let data = path.join("data");
        let storage = path.join("storage.json");
        let runtime = exists(&data)?;
        let host = exists(&storage)?;
        if (!runtime && !host) || (runtime && !data.is_dir()) || (host && !storage.is_file()) {
            bail!("missing or invalid retained data");
        }
        let current = self.snapshot(&module, digest_tree(&module.root)?);
        self.quiesced(id, |_| {
            Moves::run(|moves| {
                let live = module.root.join("data");
                self.retain_data(moves, &current, &live)?;
                if runtime {
                    moves.rename(&data, &live)?;
                }
                if host {
                    let dest = self.storage_path(id);
                    std::fs::create_dir_all(dest.parent().expect("storage parent"))?;
                    moves.rename(&storage, &dest)?;
                }
                Ok(())
            })
        })?;
        let _ = std::fs::remove_file(path.join("snapshot.json"));
        let _ = std::fs::remove_dir(path);
        Ok(self.view(&module))
    }
}

fn is_sensitive_permission(permission: &str) -> bool {
    matches!(
        permission,
        "agent" | "backend" | "downloads" | "media.record" | "app.open" | "mcp"
    ) || permission.starts_with("fs.read:")
        || permission.starts_with("fs.write:")
        || permission.starts_with("net.fetch:")
        || permission.starts_with("secrets:")
        || permission.starts_with("node.exec:")
        || permission.starts_with("node.proxy.manage:")
        || permission.starts_with("node.proxy:")
        || permission.starts_with("node.action:")
}

/// State for a module that has no persisted record. Never grant a capability
/// that can execute code, access the microphone, or open an application
/// without an explicit review.
fn conservative_module_state(manifest: &Manifest) -> ModuleState {
    let (granted, pending) = manifest
        .permissions
        .iter()
        .cloned()
        .partition(|permission| !is_sensitive_permission(permission));
    ModuleState {
        granted_permissions: granted,
        pending_permissions: pending,
        policy_fingerprint: backend_policy_fingerprint(manifest),
        ..ModuleState::default()
    }
}

impl ModuleStore {
    pub fn set_config(
        &self,
        id: &str,
        values: BTreeMap<String, serde_json::Value>,
    ) -> Result<ModuleView> {
        let _operation = self.operation_lock.lock().expect("module operation lock");
        let mut module = self.get(id).context("module not found")?;
        let mut next = module.state.config.clone();
        for field in &module.manifest.config.fields {
            let Some(value) = values.get(&field.key) else {
                bail!("missing config value {}", field.key);
            };
            validate_config_value(field, value)?;
            next.insert(field.key.clone(), value.clone());
        }
        if values.keys().any(|key| {
            !module
                .manifest
                .config
                .fields
                .iter()
                .any(|field| &field.key == key)
        }) {
            bail!("unknown config field");
        }
        module.state.config = next;
        self.save_module(module.clone())?;
        Ok(self.view(&module))
    }
}

fn merge_config(
    existing: BTreeMap<String, serde_json::Value>,
    manifest: &Manifest,
) -> BTreeMap<String, serde_json::Value> {
    let mut values = existing;
    values.retain(|key, _| manifest.config.fields.iter().any(|field| &field.key == key));
    for field in &manifest.config.fields {
        if !values.contains_key(&field.key)
            && let Ok(value) = serde_json::to_value(&field.default)
        {
            values.insert(field.key.clone(), value);
        }
    }
    values
}

fn validate_config_value(
    field: &crate::modules::manifest::ConfigField,
    value: &serde_json::Value,
) -> Result<()> {
    match field.kind {
        ConfigFieldType::Boolean => {
            if !value.is_boolean() {
                bail!("config {} must be a boolean", field.key);
            }
        }
        ConfigFieldType::Number => {
            let Some(number) = value.as_f64() else {
                bail!("config {} must be a number", field.key);
            };
            if let Some(min) = field.min
                && number < min
            {
                bail!("config {} must be at least {min}", field.key);
            }
            if let Some(max) = field.max
                && number > max
            {
                bail!("config {} must be at most {max}", field.key);
            }
        }
        ConfigFieldType::Text => {
            if !value.is_string() {
                bail!("config {} must be text", field.key);
            }
        }
        ConfigFieldType::Select => {
            let Some(text) = value.as_str() else {
                bail!("config {} must be a selection", field.key);
            };
            if !field.options.iter().any(|option| option.value == text) {
                bail!("config {} has an unknown option", field.key);
            }
        }
    }
    Ok(())
}

fn load_state(path: &Path) -> Result<PersistedState> {
    if !path.exists() {
        return Ok(PersistedState::default());
    }
    let raw = std::fs::read_to_string(path)?;
    Ok(serde_json::from_str(&raw)?)
}

fn find_module_root(source: &Path) -> Result<PathBuf> {
    if source.join("module.toml").is_file() {
        return Ok(source.to_path_buf());
    }
    for entry in std::fs::read_dir(source)
        .with_context(|| format!("could not read module source {}", source.display()))?
    {
        let entry = entry?;
        if entry.file_type()?.is_dir() && entry.path().join("module.toml").is_file() {
            return Ok(entry.path());
        }
    }
    bail!("no module.toml found in {}", source.display())
}

/// Compare only package paths; never traverse runtime data, Git or symlinks.
/// Keep the preview bounded, including when switching unrelated repositories.
fn compare_files(old: &Path, new: &Path, relative: &Path, out: &mut Vec<String>) -> Result<()> {
    let mut names = std::collections::BTreeSet::new();
    for root in [old, new] {
        let dir = root.join(relative);
        if dir.is_dir() {
            for entry in std::fs::read_dir(dir)? {
                let name = entry?.file_name();
                if name != ".git" && !excluded_path(relative.as_os_str().is_empty(), &name) {
                    names.insert(name);
                }
            }
        }
    }
    for name in names {
        if out.len() >= 12 {
            if out.len() == 12 {
                out.push("…".into());
            }
            break;
        }
        let rel = relative.join(name);
        let left = old.join(&rel);
        let right = new.join(&rel);
        let kind = if !exists(&left)? {
            "+"
        } else if !exists(&right)? {
            "−"
        } else if left.is_dir() && right.is_dir() {
            compare_files(old, new, &rel, out)?;
            continue;
        } else if left.is_file()
            && right.is_file()
            && std::fs::read(&left)? == std::fs::read(&right)?
            && std::fs::metadata(&left)?.permissions() == std::fs::metadata(&right)?.permissions()
        {
            continue;
        } else {
            "~"
        };
        out.push(format!("{kind} {}", rel.display()));
    }
    Ok(())
}

fn excluded_path(at_root: bool, name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    (at_root
        && (name.eq_ignore_ascii_case("data")
            || matches!(
                name.as_ref(),
                "sidecar.log" | ".config" | ".cache" | ".local"
            )))
        || matches!(
            name.as_ref(),
            "target" | "node_modules" | ".venv" | "__pycache__"
        )
}

fn copy_module_tree(src: &Path, dst: &Path, include_git: bool) -> Result<()> {
    copy_module_tree_inner(src, dst, include_git, src)
}

fn copy_module_tree_inner(src: &Path, dst: &Path, include_git: bool, root: &Path) -> Result<()> {
    let at_root = src == root;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == ".git" {
            if !include_git {
                continue;
            }
        } else if excluded_path(at_root, &name) {
            continue;
        }
        let target = dst.join(name);
        if entry.file_type()?.is_dir() {
            std::fs::create_dir_all(&target)?;
            copy_module_tree_inner(&entry.path(), &target, include_git, root)?;
        } else if entry.file_type()?.is_file() {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_mcp_does_not_change_the_reviewed_policy_fingerprint() {
        let base: Manifest = toml::from_str(
            r#"schema = 1
id = "test.policy"
name = "Policy"
version = "0.1.0"
permissions = ["backend"]

[backend]
kind = "sidecar"
command = ["sh", "-c", "true"]
"#,
        )
        .unwrap();
        let mut with_tool = base.clone();
        with_tool.mcp.enabled = true;
        with_tool
            .mcp
            .tools
            .push(crate::modules::manifest::McpToolDecl {
                name: "status".into(),
                title: None,
                description: "Read status.".into(),
                input_schema: "mcp/status.schema.json".into(),
                path: "/api/mcp/status".into(),
                mutating: false,
            });
        assert_eq!(
            backend_policy_fingerprint(&base),
            backend_policy_fingerprint(&base.clone())
        );
        assert_ne!(
            backend_policy_fingerprint(&base),
            backend_policy_fingerprint(&with_tool)
        );
    }

    #[test]
    fn browser_origin_ids_are_stable_and_hostname_safe() {
        let first = browser_origin_id("voice-assistant");
        assert_eq!(first, browser_origin_id("voice-assistant"));
        assert_ne!(first, browser_origin_id("home-assistant"));
        assert!(first.starts_with("m-"));
        assert_eq!(first.len(), 18);
        assert!(first[2..].bytes().all(|byte| byte.is_ascii_hexdigit()));
    }

    #[test]
    fn git_views_redact_credentials_from_remote_urls() {
        let view = ModuleGitView::from(git::RepoStatus {
            is_repo: true,
            repository: Some("https://user:secret@github.com/acme/demo.git".into()),
            branch: Some("main".into()),
            commit: Some("abc".into()),
            ..git::RepoStatus::default()
        });
        let repository = view.repository.unwrap();
        assert!(!repository.contains("secret"));
        assert!(!repository.contains("user@"));
        assert_eq!(view.repository_name.as_deref(), Some("acme/demo"));
    }

    fn temp_paths() -> Paths {
        let root = tempfile::tempdir().unwrap().keep();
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
    fn missing_state_does_not_grant_execution_permissions() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("ui")).unwrap();
        std::fs::write(root.path().join("ui/overview.html"), "card").unwrap();
        std::fs::write(
            root.path().join("module.toml"),
            r#"schema = 1
id = "test.permissions"
name = "Permissions"
version = "0.1.0"
api_version = "1"
overview = "ui/overview.html"
permissions = ["node.metrics", "backend", "media.record", "agent"]
"#,
        )
        .unwrap();
        let manifest = Manifest::load(root.path()).unwrap();
        let state = conservative_module_state(&manifest);
        assert!(state.granted_permissions.contains(&"node.metrics".into()));
        assert!(!state.granted_permissions.contains(&"backend".into()));
        assert!(!state.granted_permissions.contains(&"media.record".into()));
        assert!(!state.granted_permissions.contains(&"agent".into()));
        assert!(state.pending_permissions.contains(&"backend".into()));
    }

    #[tokio::test]
    async fn corrupt_state_fails_closed_and_preserves_the_file() {
        let paths = temp_paths();
        paths.ensure().unwrap();
        let root = paths.modules_dir.join("corrupt");
        std::fs::create_dir_all(root.join("ui")).unwrap();
        std::fs::write(root.join("ui/overview.html"), "card").unwrap();
        std::fs::write(
            root.join("module.toml"),
            r#"schema = 1
id = "test.corrupt"
name = "Corrupt"
version = "0.1.0"
api_version = "1"
overview = "ui/overview.html"
permissions = ["node.metrics", "backend"]
"#,
        )
        .unwrap();
        std::fs::write(&paths.state_file, "{not json").unwrap();
        let store = ModuleStore::load(paths.clone()).await.unwrap();
        let module = store.get("test.corrupt").unwrap();
        assert!(module.grants("node.metrics"));
        assert!(!module.grants("backend"));
        assert!(module.state.pending_permissions.contains(&"backend".into()));
        let backups = std::fs::read_dir(&paths.data_dir)
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("state.corrupt.")
            })
            .count();
        assert_eq!(backups, 1);
    }

    #[tokio::test]
    async fn git_install_requires_a_trusted_signature_unless_allowed() {
        let paths = temp_paths();
        paths.ensure().unwrap();
        let source = tempfile::tempdir().unwrap();
        std::fs::write(
            source.path().join("module.toml"),
            r#"schema = 1
id = "test.unsigned-remote"
name = "Unsigned Remote"
version = "0.1.0"
api_version = "1"
overview = "ui/overview.html"
"#,
        )
        .unwrap();
        std::fs::create_dir(source.path().join("ui")).unwrap();
        std::fs::write(source.path().join("ui/overview.html"), "one").unwrap();
        git::ensure_repo(source.path(), "initial").unwrap();
        let bare = tempfile::tempdir().unwrap();
        git::run(bare.path(), &["init", "--bare", "-b", "main"]).unwrap();
        let bare_url = format!("file://{}", bare.path().display());
        git::run(source.path(), &["remote", "add", "origin", &bare_url]).unwrap();
        git::run(source.path(), &["push", "-u", "origin", "main"]).unwrap();

        let store = ModuleStore::load(paths).await.unwrap();
        store.set_trusted_keys(Vec::new());
        assert!(
            store
                .install_from_source_with_options(&bare_url, Some("main"), false)
                .is_err()
        );
        let installed = store
            .install_from_source_with_options(&bare_url, Some("main"), true)
            .unwrap();
        assert_eq!(installed.manifest.id, "test.unsigned-remote");
    }

    #[tokio::test]
    async fn installs_a_verified_index_tree_and_rejects_a_bad_digest() {
        let paths = temp_paths();
        paths.ensure().unwrap();
        let source = tempfile::tempdir().unwrap();
        std::fs::write(
            source.path().join("module.toml"),
            r#"schema = 1
id = "test.index"
name = "Index"
version = "0.1.0"
api_version = "1"
overview = "ui/overview.html"
"#,
        )
        .unwrap();
        std::fs::create_dir(source.path().join("ui")).unwrap();
        std::fs::write(source.path().join("ui/overview.html"), "indexed").unwrap();
        git::ensure_repo(source.path(), "initial").unwrap();
        let commit = git::run(source.path(), &["rev-parse", "HEAD"]).unwrap();
        let bare = tempfile::tempdir().unwrap();
        git::run(bare.path(), &["init", "--bare", "-b", "main"]).unwrap();
        let bare_url = format!("file://{}", bare.path().display());
        git::run(source.path(), &["remote", "add", "origin", &bare_url]).unwrap();
        git::run(source.path(), &["push", "-u", "origin", "main"]).unwrap();

        let checkout = tempfile::tempdir().unwrap();
        let checkout_path = checkout.path().join("checkout");
        git::clone_at_commit(&bare_url, &commit, &checkout_path).unwrap();
        let digest = crate::modules::signing::digest_tree(&checkout_path).unwrap();
        let store = ModuleStore::load(paths).await.unwrap();
        assert!(
            store
                .install_from_index_tree(
                    &checkout_path,
                    true,
                    "test.index",
                    "0.1.0",
                    &"0".repeat(64),
                )
                .is_err()
        );
        let installed = store
            .install_from_index_tree(&checkout_path, true, "test.index", "0.1.0", &digest)
            .unwrap();
        assert_eq!(installed.manifest.id, "test.index");
        assert_eq!(installed.source, "index:test.index");
    }

    #[tokio::test]
    async fn installs_and_updates_from_a_git_remote() {
        let paths = temp_paths();
        paths.ensure().unwrap();
        let source = tempfile::tempdir().unwrap();
        std::fs::write(
            source.path().join("module.toml"),
            r#"schema = 1
id = "test.remote"
name = "Remote"
version = "0.1.0"
api_version = "1"
overview = "ui/overview.html"
"#,
        )
        .unwrap();
        std::fs::create_dir(source.path().join("ui")).unwrap();
        std::fs::write(source.path().join("ui/overview.html"), "one").unwrap();
        git::ensure_repo(source.path(), "initial").unwrap();
        let bare = tempfile::tempdir().unwrap();
        git::run(bare.path(), &["init", "--bare", "-b", "main"]).unwrap();
        let bare_url = format!("file://{}", bare.path().display());
        git::run(source.path(), &["remote", "add", "origin", &bare_url]).unwrap();
        git::run(source.path(), &["push", "-u", "origin", "main"]).unwrap();

        let store = ModuleStore::load(paths.clone()).await.unwrap();
        let installed = store.install_from_source(&bare_url, Some("main")).unwrap();
        assert_eq!(installed.manifest.id, "test.remote");
        assert!(installed.git.is_repo);
        assert!(!installed.git.dirty);
        assert_eq!(installed.git.repository.as_deref(), Some(bare_url.as_str()));

        std::fs::write(source.path().join("ui/overview.html"), "two").unwrap();
        std::fs::write(
            source.path().join("module.toml"),
            std::fs::read_to_string(source.path().join("module.toml"))
                .unwrap()
                .replace("0.1.0", "0.2.0"),
        )
        .unwrap();
        git::commit_all(source.path(), "update to two").unwrap();
        git::run(source.path(), &["push", "origin", "main"]).unwrap();

        let updated = store.update_from_git("test.remote").unwrap();
        assert_eq!(updated.manifest.version, "0.2.0");
        assert_eq!(
            std::fs::read_to_string(paths.module_dir("test.remote").join("ui/overview.html"))
                .unwrap(),
            "two"
        );
    }

    #[tokio::test]
    async fn checkpoint_commits_and_clears_dirty_state() {
        let paths = temp_paths();
        paths.ensure().unwrap();
        let source = tempfile::tempdir().unwrap();
        std::fs::write(
            source.path().join("module.toml"),
            r#"schema = 1
id = "test.checkpoint"
name = "Checkpoint"
version = "0.1.0"
api_version = "1"
overview = "ui/overview.html"
"#,
        )
        .unwrap();
        std::fs::create_dir(source.path().join("ui")).unwrap();
        std::fs::write(source.path().join("ui/overview.html"), "one").unwrap();
        let store = ModuleStore::load(paths.clone()).await.unwrap();
        store.install_from_path(source.path()).unwrap();
        let root = paths.module_dir("test.checkpoint");
        assert!(!git::status(&root).dirty);
        std::fs::write(root.join("ui/overview.html"), "two").unwrap();
        assert!(git::status(&root).dirty);
        store.checkpoint("test.checkpoint", "edit").unwrap();
        assert!(!git::status(&root).dirty);
    }

    #[tokio::test]
    async fn changing_sandbox_policy_revokes_the_backend_grant() {
        let paths = temp_paths();
        paths.ensure().unwrap();
        let source = tempfile::tempdir().unwrap();
        std::fs::create_dir(source.path().join("ui")).unwrap();
        std::fs::write(source.path().join("ui/index.html"), "page").unwrap();
        std::fs::write(
            source.path().join("module.toml"),
            r#"schema = 1
id = "test.sandbox"
name = "Sandbox"
version = "0.1.0"
entry = "ui/index.html"
permissions = ["backend"]

[backend]
kind = "sidecar"
command = ["sh", "-c", "true"]
sandbox = true
"#,
        )
        .unwrap();
        let store = ModuleStore::load(paths.clone()).await.unwrap();
        store.install_from_path(source.path()).unwrap();
        store
            .set_permissions("test.sandbox", vec!["backend".into()])
            .unwrap();

        std::fs::write(
            source.path().join("module.toml"),
            r#"schema = 1
id = "test.sandbox"
name = "Sandbox"
version = "0.2.0"
entry = "ui/index.html"
permissions = ["backend"]

[backend]
kind = "sidecar"
command = ["sh", "-c", "true"]
sandbox = false
"#,
        )
        .unwrap();
        let updated = store.install_from_path(source.path()).unwrap();
        assert!(!updated.granted_permissions.contains(&"backend".to_string()));
        assert!(updated.pending_permissions.contains(&"backend".to_string()));
    }

    #[tokio::test]
    async fn changing_mcp_tools_revokes_the_backend_grant() {
        let paths = temp_paths();
        paths.ensure().unwrap();
        let source = tempfile::tempdir().unwrap();
        std::fs::create_dir(source.path().join("ui")).unwrap();
        std::fs::create_dir(source.path().join("mcp")).unwrap();
        std::fs::write(source.path().join("ui/index.html"), "page").unwrap();
        std::fs::write(
            source.path().join("mcp/status.schema.json"),
            r#"{"type":"object"}"#,
        )
        .unwrap();
        std::fs::write(
            source.path().join("mcp/other.schema.json"),
            r#"{"type":"object"}"#,
        )
        .unwrap();
        std::fs::write(
            source.path().join("module.toml"),
            r#"schema = 1
id = "test.mcp-policy"
name = "MCP policy"
version = "0.1.0"
entry = "ui/index.html"
permissions = ["backend", "mcp"]

[backend]
kind = "sidecar"
command = ["sh", "-c", "true"]
sandbox = true

[mcp]
enabled = true

[[mcp.tools]]
name = "status"
description = "Read status."
input_schema = "mcp/status.schema.json"
path = "/api/mcp/status"
"#,
        )
        .unwrap();
        let store = ModuleStore::load(paths.clone()).await.unwrap();
        store.install_from_path(source.path()).unwrap();
        store
            .set_permissions("test.mcp-policy", vec!["backend".into(), "mcp".into()])
            .unwrap();

        std::fs::write(
            source.path().join("module.toml"),
            r#"schema = 1
id = "test.mcp-policy"
name = "MCP policy"
version = "0.2.0"
entry = "ui/index.html"
permissions = ["backend", "mcp"]

[backend]
kind = "sidecar"
command = ["sh", "-c", "true"]
sandbox = true

[mcp]
enabled = true

[[mcp.tools]]
name = "status"
description = "Read status."
input_schema = "mcp/status.schema.json"
path = "/api/mcp/status"

[[mcp.tools]]
name = "other"
description = "Another tool."
input_schema = "mcp/other.schema.json"
path = "/api/mcp/other"
"#,
        )
        .unwrap();
        let updated = store.install_from_path(source.path()).unwrap();
        assert!(!updated.granted_permissions.contains(&"backend".to_string()));
        assert!(updated.pending_permissions.contains(&"backend".to_string()));
    }

    #[tokio::test]
    async fn installs_a_local_module_and_preserves_data() {
        let paths = temp_paths();
        paths.ensure().unwrap();
        let store = ModuleStore::load(paths.clone()).await.unwrap();
        assert!(store.get("system").is_none());
        assert!(store.get("opencode").is_none());

        let source = tempfile::tempdir().unwrap();
        std::fs::create_dir(source.path().join("ui")).unwrap();
        std::fs::write(source.path().join("ui/index.html"), "hi").unwrap();
        std::fs::write(
            source.path().join("module.toml"),
            r#"schema = 1
id = "test-module"
name = "Test"
version = "0.1.0"
entry = "ui/index.html"
permissions = []
"#,
        )
        .unwrap();
        let installed = store.install_from_path(source.path()).unwrap();
        assert_eq!(installed.manifest.id, "test-module");
        assert!(store.get("test-module").is_some());
        let data = paths.modules_dir.join("test-module/data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("keep.txt"), "keep me").unwrap();

        std::fs::write(
            source.path().join("module.toml"),
            r#"schema = 1
id = "test-module"
name = "Test"
version = "0.2.0"
entry = "ui/index.html"
permissions = ["agent"]
"#,
        )
        .unwrap();
        let updated = store.install_from_path(source.path()).unwrap();
        assert_eq!(updated.manifest.version, "0.2.0");
        assert_eq!(
            std::fs::read_to_string(data.join("keep.txt")).unwrap(),
            "keep me"
        );
        assert!(updated.granted_permissions.is_empty());
        assert_eq!(updated.pending_permissions, vec!["agent".to_string()]);
        let granted = store
            .set_permissions("test-module", vec!["agent".to_string()])
            .unwrap();
        assert_eq!(granted.granted_permissions, vec!["agent".to_string()]);
        assert!(granted.pending_permissions.is_empty());
    }

    fn write_config_source(source: &Path) {
        std::fs::create_dir_all(source.join("ui")).unwrap();
        std::fs::write(source.join("ui/index.html"), "page").unwrap();
        std::fs::write(
            source.join("module.toml"),
            r#"schema = 1
id = "test.config"
name = "Config"
version = "0.1.0"
api_version = "1"
entry = "ui/index.html"

[[config.fields]]
key = "refresh_ms"
type = "number"
label = "Refresh"
default = 3000
min = 1000
max = 60000

[[config.fields]]
key = "mode"
type = "select"
label = "Mode"
default = "compact"
options = [
  { value = "compact", label = "Compact" },
  { value = "full", label = "Full" },
]
"#,
        )
        .unwrap();
    }

    #[tokio::test]
    async fn inventory_refreshes_after_expiry_and_detaches_inflight_slots_on_mutation() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(home.path()).unwrap();
        let store = ModuleStore::load(paths.clone()).await.unwrap();
        let src = tempfile::tempdir().unwrap();
        write_config_source(src.path());
        let id = "test.config";
        let original = store.install_from_path(src.path()).unwrap();
        let module = store.get(id).unwrap();
        let slot = store.git_slot(id);
        assert!(!original.git.dirty);
        assert!(!store.customized(&module).unwrap());

        // A staged change with the original working tree still has the
        // distribution digest. The catalog must not reuse a clean list view.
        let page = module.root.join("ui/index.html");
        std::fs::write(&page, "changed").unwrap();
        git::run(&module.root, &["add", "ui/index.html"]).unwrap();
        std::fs::write(&page, "page").unwrap();
        assert!(store.customized(&module).unwrap());
        slot.lock().unwrap().as_mut().unwrap().at -= Duration::from_secs(3);
        assert!(store.list()[0].git.dirty);

        std::fs::write(&page, "changed").unwrap();
        let checkpoint = store.checkpoint(id, "new page").unwrap();
        assert_ne!(checkpoint.git.commit, original.git.commit);
        assert!(!checkpoint.git.dirty);
        assert!(!Arc::ptr_eq(&slot, &store.git_slot(id)));
        assert_eq!(store.list()[0].git.commit, checkpoint.git.commit);
        std::fs::write(&page, "another edit").unwrap();
        store.rescan().unwrap();
        assert!(store.list()[0].git.dirty);
    }

    #[tokio::test]
    async fn committed_edits_keep_origin_and_cannot_be_overwritten_by_catalog_or_stale_jobs() {
        let paths = temp_paths();
        paths.ensure().unwrap();
        let store = ModuleStore::load(paths.clone()).await.unwrap();
        let src = tempfile::tempdir().unwrap();
        write_config_source(src.path());
        let id = "test.config";
        let base = digest_tree(src.path()).unwrap();
        store
            .install_from_index_tree(src.path(), false, id, "0.1.0", &base)
            .unwrap();
        let root = paths.module_dir(id);
        let head = git::run(&root, &["rev-parse", "HEAD"]).unwrap();
        assert!(store.install_new_from_path(src.path()).is_err());
        std::fs::write(src.path().join("ui/index.html"), "private edit").unwrap();
        let view = store.install_edit_if_unchanged(src.path(), &base).unwrap();
        assert_eq!(view.source, "index:test.config");
        assert!(!view.git.dirty);
        assert_eq!(git::run(&root, &["rev-parse", "HEAD^"]).unwrap(), head);
        drop(store);
        let store = ModuleStore::load(paths).await.unwrap();
        assert!(store.customized(&store.get(id).unwrap()).unwrap());
        write_config_source(src.path());
        assert!(
            store
                .install_from_index_tree(src.path(), false, id, "0.1.0", &base)
                .is_err()
        );
        assert!(store.install_edit_if_unchanged(src.path(), &base).is_err());
        assert_eq!(
            std::fs::read_to_string(root.join("ui/index.html")).unwrap(),
            "private edit"
        );
        store.remove(id).unwrap();
        assert!(store.install_edit_if_unchanged(src.path(), &base).is_err());
        assert!(store.get(id).is_none());
    }

    #[tokio::test]
    async fn switching_source_requires_fresh_review_and_separates_both_stores() {
        let paths = temp_paths();
        paths.ensure().unwrap();
        let store = ModuleStore::load(paths.clone()).await.unwrap();
        let src = tempfile::tempdir().unwrap();
        write_config_source(src.path());
        let spec = src.path().join("module.toml");
        let contents = std::fs::read_to_string(&spec)
            .unwrap()
            .replace("schema = 1", "schema = 1\npermissions = [\"storage\"]");
        std::fs::write(spec, contents).unwrap();
        let old = store.install_from_path(src.path()).unwrap();
        let id = "test.config";
        let root = paths.module_dir(id);
        let data = crate::modules::ensure_module_data_dir(&root)
            .unwrap()
            .join("secret");
        let kv = store.storage_path(id);
        std::fs::create_dir_all(kv.parent().unwrap()).unwrap();
        std::fs::write(&kv, r#"{"value":"host"}"#).unwrap();
        std::fs::write(&data, "runtime").unwrap();
        let digest = digest_tree(src.path()).unwrap();
        let prepare = || {
            store
                .prepare_index_tree(src.path(), false, id, "0.1.0", &digest, "index:test.config")
                .unwrap()
        };
        let before = store.preview(&prepare()).unwrap();
        assert_eq!(before.action, "switch_source");
        assert!(store.apply(prepare(), None).is_err());
        std::fs::write(root.join("ui/index.html"), "custom").unwrap();
        assert!(store.apply(prepare(), Some(&before.confirmation)).is_err());
        let after = store.preview(&prepare()).unwrap();
        assert!(after.customized);
        let new = store.apply(prepare(), Some(&after.confirmation)).unwrap();
        assert!(new.granted_permissions.is_empty());
        assert_eq!(new.pending_permissions, ["storage"]);
        assert!(!data.exists() && !kv.exists());
        let saved = store.history().unwrap().retained.remove(0);
        let key = &saved.snapshot;
        assert!(
            store
                .restore_data(id, key, &old.source, &old.source)
                .is_err()
        );
        assert!(
            store
                .restore_data(id, key, &new.source, &new.source)
                .is_err()
        );
        store
            .restore_data(id, key, &old.source, &new.source)
            .unwrap();
        assert_eq!(std::fs::read_to_string(&data).unwrap(), "runtime");
        assert_eq!(std::fs::read_to_string(&kv).unwrap(), r#"{"value":"host"}"#);
        store.remove(id).unwrap();
        assert!(!kv.exists() && !root.exists());
        let history = store.history().unwrap();
        let removed = history
            .code
            .iter()
            .find(|entry| entry.source == new.source)
            .unwrap();
        let restore = store.prepare_restore(id, &removed.snapshot).unwrap();
        let plan = store.preview(&restore).unwrap();
        store.apply(restore, Some(&plan.confirmation)).unwrap();
        assert!(root.join("ui/index.html").is_file());
        assert!(!data.exists() && !kv.exists());
        let key = &history.retained[0].snapshot;
        assert!(store.delete_data(id, key, &old.source).is_err());
        store.delete_data(id, key, &new.source).unwrap();
        assert!(!store.snapshot_path(RETAINED, id, key).unwrap().exists());
        assert!(store.history().unwrap().retained.is_empty());
        assert!(root.join("module.toml").is_file());
    }

    #[tokio::test]
    async fn legacy_storage_is_quarantined_and_restoring_it_preserves_current_data() {
        let paths = temp_paths();
        paths.ensure().unwrap();
        let store = ModuleStore::load(paths.clone()).await.unwrap();
        let src = tempfile::tempdir().unwrap();
        write_config_source(src.path());
        let id = "test.config";
        let kv = store.storage_path(id);
        std::fs::create_dir_all(kv.parent().unwrap()).unwrap();
        std::fs::write(&kv, r#"{"key":"legacy"}"#).unwrap();
        let installed = store.install_from_path(src.path()).unwrap();
        assert!(!kv.exists());
        let orphan = store.history().unwrap().retained.remove(0);
        assert_ne!(orphan.source, installed.source);

        let data = crate::modules::ensure_module_data_dir(&paths.module_dir(id)).unwrap();
        std::fs::write(data.join("sentinel"), "new runtime").unwrap();
        std::fs::write(&kv, r#"{"key":"new host"}"#).unwrap();
        store
            .restore_data(id, &orphan.snapshot, &orphan.source, &installed.source)
            .unwrap();
        assert_eq!(std::fs::read_to_string(&kv).unwrap(), r#"{"key":"legacy"}"#);
        assert!(!data.exists());
        let retained = store.history().unwrap().retained;
        assert_eq!(retained.len(), 1);
        let saved = &retained[0];
        assert_eq!(saved.source, installed.source);
        store
            .restore_data(id, &saved.snapshot, &saved.source, &installed.source)
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(data.join("sentinel")).unwrap(),
            "new runtime"
        );
        assert_eq!(
            std::fs::read_to_string(kv).unwrap(),
            r#"{"key":"new host"}"#
        );
    }

    #[tokio::test]
    async fn failed_state_write_rolls_back_code_runtime_host_storage_and_memory() {
        let paths = temp_paths();
        paths.ensure().unwrap();
        let store = ModuleStore::load(paths.clone()).await.unwrap();
        let src = tempfile::tempdir().unwrap();
        write_config_source(src.path());
        store.install_from_path(src.path()).unwrap();
        let id = "test.config";
        let root = paths.module_dir(id);
        let data = crate::modules::ensure_module_data_dir(&root)
            .unwrap()
            .join("test");
        let kv = store.storage_path(id);
        std::fs::create_dir_all(kv.parent().unwrap()).unwrap();
        std::fs::write(&kv, "host").unwrap();
        std::fs::write(&data, "runtime").unwrap();
        let spec = src.path().join("module.toml");
        std::fs::write(
            &spec,
            std::fs::read_to_string(&spec)
                .unwrap()
                .replace("0.1.0", "0.2.0"),
        )
        .unwrap();
        std::fs::remove_file(&paths.state_file).unwrap();
        std::fs::create_dir(&paths.state_file).unwrap();
        assert!(store.install_from_path(src.path()).is_err());
        assert!(store.remove(id).is_err());
        assert!(store.set_enabled(id, false).is_err());
        assert!(store.get(id).unwrap().state.enabled);
        assert_eq!(store.get(id).unwrap().manifest.version, "0.1.0");
        assert_eq!(Manifest::load(&root).unwrap().version, "0.1.0");
        assert_eq!(std::fs::read_to_string(data).unwrap(), "runtime");
        assert_eq!(std::fs::read_to_string(kv).unwrap(), "host");
        let history = store.history().unwrap();
        assert!(history.code.is_empty() && history.retained.is_empty());
    }

    #[tokio::test]
    async fn code_history_is_bounded_and_never_prunes_retained_data() {
        let paths = temp_paths();
        paths.ensure().unwrap();
        let store = ModuleStore::load(paths.clone()).await.unwrap();
        let src = tempfile::tempdir().unwrap();
        write_config_source(src.path());
        let id = "test.config";
        store.install_from_path(src.path()).unwrap();
        let root = paths.module_dir(id);
        let data = crate::modules::ensure_module_data_dir(&root)
            .unwrap()
            .join("sentinel");
        std::fs::write(data, "runtime").unwrap();
        store.remove(id).unwrap();
        for n in 0..MAX_CODE_VERSIONS + 3 {
            std::fs::write(src.path().join("ui/index.html"), n.to_string()).unwrap();
            store.install_from_path(src.path()).unwrap();
        }
        let history = store.history().unwrap();
        assert_eq!(history.code.len(), MAX_CODE_VERSIONS);
        assert_eq!(history.retained.len(), 1);
        let retained = store
            .snapshot_path(RETAINED, id, &history.retained[0].snapshot)
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(retained.join("data/sentinel")).unwrap(),
            "runtime"
        );
        assert!(store.prepare_restore(id, "../").is_err());
    }

    #[tokio::test]
    async fn enabled_state_and_config_survive_a_reload() {
        let paths = temp_paths();
        paths.ensure().unwrap();
        let source = tempfile::tempdir().unwrap();
        write_config_source(source.path());
        let store = ModuleStore::load(paths.clone()).await.unwrap();
        store.install_from_path(source.path()).unwrap();
        store.set_enabled("test.config", false).unwrap();

        let mut values = BTreeMap::new();
        values.insert("refresh_ms".into(), serde_json::json!(5000));
        values.insert("mode".into(), serde_json::json!("full"));
        let updated = store.set_config("test.config", values).unwrap();
        assert!(!updated.enabled);
        assert_eq!(updated.config["refresh_ms"], 5000);
        assert_eq!(updated.config["mode"], "full");

        drop(store);
        let reloaded = ModuleStore::load(paths).await.unwrap();
        let module = reloaded.get("test.config").unwrap();
        assert!(!module.state.enabled);
        assert_eq!(module.state.config["refresh_ms"], 5000);
        assert_eq!(module.state.config["mode"], "full");
    }

    #[tokio::test]
    async fn config_validation_rejects_missing_unknown_and_invalid_values() {
        let paths = temp_paths();
        paths.ensure().unwrap();
        let source = tempfile::tempdir().unwrap();
        write_config_source(source.path());
        let store = ModuleStore::load(paths.clone()).await.unwrap();
        store.install_from_path(source.path()).unwrap();

        let mut missing = BTreeMap::new();
        missing.insert("refresh_ms".into(), serde_json::json!(3000));
        assert!(store.set_config("test.config", missing).is_err());

        let mut unknown = BTreeMap::new();
        unknown.insert("refresh_ms".into(), serde_json::json!(3000));
        unknown.insert("mode".into(), serde_json::json!("compact"));
        unknown.insert("extra".into(), serde_json::json!(true));
        assert!(store.set_config("test.config", unknown).is_err());

        for (refresh, mode) in [
            (serde_json::json!(10), serde_json::json!("compact")),
            (serde_json::json!("fast"), serde_json::json!("compact")),
            (serde_json::json!(3000), serde_json::json!("missing")),
        ] {
            let mut values = BTreeMap::new();
            values.insert("refresh_ms".into(), refresh);
            values.insert("mode".into(), mode);
            assert!(store.set_config("test.config", values).is_err());
        }
    }

    #[tokio::test]
    async fn permissions_must_be_declared_and_rescan_finds_new_checkouts() {
        let paths = temp_paths();
        paths.ensure().unwrap();
        let source = tempfile::tempdir().unwrap();
        write_config_source(source.path());
        let store = ModuleStore::load(paths.clone()).await.unwrap();
        store.install_from_path(source.path()).unwrap();
        assert!(
            store
                .set_permissions("test.config", vec!["backend".into()])
                .is_err()
        );

        let extra = paths.modules_dir.join("extra");
        std::fs::create_dir_all(extra.join("ui")).unwrap();
        std::fs::write(extra.join("ui/index.html"), "extra").unwrap();
        std::fs::write(
            extra.join("module.toml"),
            r#"schema = 1
id = "test.extra"
name = "Extra"
version = "0.1.0"
entry = "ui/index.html"
"#,
        )
        .unwrap();
        assert!(store.get("test.extra").is_none());
        store.rescan().unwrap();
        assert!(store.get("test.extra").is_some());
    }

    #[test]
    fn mcp_is_a_sensitive_permission() {
        assert!(is_sensitive_permission("mcp"));
        assert!(is_sensitive_permission("backend"));
        assert!(!is_sensitive_permission("storage"));
    }

    #[tokio::test]
    async fn invalid_sources_and_missing_modules_are_rejected() {
        let paths = temp_paths();
        paths.ensure().unwrap();
        let store = ModuleStore::load(paths.clone()).await.unwrap();
        let empty = tempfile::tempdir().unwrap();
        assert!(store.install_from_path(empty.path()).is_err());
        assert!(store.install_from_source("not-a-url", None).is_err());
        assert!(store.set_enabled("missing", false).is_err());
        assert!(store.remove("missing").is_err());
        assert!(store.set_config("missing", BTreeMap::new()).is_err());
        assert!(store.checkpoint("missing", "message").is_err());
    }
}

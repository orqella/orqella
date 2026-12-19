//! Immutable generations and one atomically published selection document.
use super::*;
use crate::util::sync_dir;
use std::collections::BTreeSet;
use std::fs;
use uuid::Uuid;

mod restore;
pub(crate) use restore::{Omission, reconcile_restore};

pub const EMBEDDED: &str = "embedded";
pub(crate) const MAX_REGISTRY_BYTES: usize = 16 * 1024 * 1024;

#[cfg(test)]
pub(super) mod faults {
    use std::cell::Cell;
    use std::io::{Error, ErrorKind, Result};

    thread_local! {
        pub static INTERRUPT: Cell<&'static str> = const { Cell::new("") };
    }

    pub fn at(step: &str) -> Result<()> {
        match INTERRUPT.get() {
            "full" if step == "asset" => Err(Error::from(ErrorKind::StorageFull)),
            "denied" if step == "before-registry" => Err(Error::from(ErrorKind::PermissionDenied)),
            value if value == step => std::process::exit(79),
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Origin {
    Local,
    Publisher { repository: String, key: String },
}

impl Origin {
    pub fn identity(&self, product: &str) -> String {
        let bytes = serde_json::to_vec(&(product, self)).expect("serializable identity");
        hex::encode(Sha256::digest(bytes))
    }

    pub(super) fn signer(&self) -> Option<String> {
        match self {
            Self::Local => None,
            Self::Publisher { key, .. } => Some(hex::encode(Sha256::digest(key.as_bytes()))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Release {
    pub generation: Uuid,
    pub manifest: ShellManifest,
    pub approved: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Installed {
    pub approval: Uuid,
    pub origin: Origin,
    pub revoked: bool,
    pub pinned: bool,
    #[serde(default)]
    pub check_when_inactive: bool,
    pub auto_apply: bool,
    pub known_good: Option<Uuid>,
    // Compact fingerprints outlive pruned generations. A rollback changes
    // what runs, never what this publisher has already shipped here.
    #[serde(default)]
    signed_versions: SignedVersions,
    // First is the current release of this product, independent of selection.
    pub releases: Vec<Release>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct SignedVersions(BTreeMap<String, String>);

impl SignedVersions {
    fn validate(&self) -> Result<()> {
        if self.0.iter().any(|(version, digest)| {
            Version::parse(version).is_err() || !crate::update::valid_digest(digest)
        }) {
            bail!("invalid signed version history");
        }
        Ok(())
    }

    pub(super) fn highest(&self) -> Option<Version> {
        self.0.keys().filter_map(|v| Version::parse(v).ok()).max()
    }

    pub(super) fn verify_version(&self, manifest: &ShellManifest) -> Result<()> {
        if let Some(known) = self.0.get(&manifest.version)
            && known != &fingerprint(manifest)?
        {
            bail!("publisher reused a version with different content");
        }
        Ok(())
    }
}

impl Installed {
    fn record_versions(&mut self) -> Result<()> {
        if self.origin != Origin::Local {
            for release in &self.releases {
                self.signed_versions.verify_version(&release.manifest)?;
                if !self
                    .signed_versions
                    .0
                    .contains_key(&release.manifest.version)
                {
                    self.signed_versions.0.insert(
                        release.manifest.version.clone(),
                        fingerprint(&release.manifest)?,
                    );
                }
            }
        }
        Ok(())
    }
}

fn fingerprint(manifest: &ShellManifest) -> Result<String> {
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(manifest)?)))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum HistoryState {
    #[default]
    Intact,
    Pending,
    Acknowledged,
}

#[derive(Debug)]
pub(crate) struct HistoryReviewRequired;

impl std::fmt::Display for HistoryReviewRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Signed dashboard history was lost. Review downgrade and version-reuse risks in Shells and recovery before approving a publisher.")
    }
}
impl std::error::Error for HistoryReviewRequired {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Registry {
    pub revision: Uuid,
    pub default: String,
    pub overrides: bool,
    pub suppress_development: bool,
    #[serde(default)]
    pub(super) history_state: HistoryState,
    pub products: BTreeMap<String, Installed>,
    // Hashed binding -> versions and manifest fingerprints only. There is
    // no authority, feed URL, public key, display name or approval here.
    #[serde(default)]
    removed: BTreeMap<String, SignedVersions>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            revision: Uuid::nil(),
            default: EMBEDDED.into(),
            overrides: true,
            suppress_development: false,
            history_state: HistoryState::Intact,
            products: BTreeMap::new(),
            removed: BTreeMap::new(),
        }
    }
}

impl Registry {
    pub(super) fn history(&self, key: &str) -> Option<&SignedVersions> {
        self.products
            .get(key)
            .map(|p| &p.signed_versions)
            .or_else(|| self.removed.get(key))
    }

    pub(super) fn requires_approval(&self, key: &str) -> bool {
        self.removed.contains_key(key)
            || (self.history_state != HistoryState::Intact && !self.products.contains_key(key))
    }

    pub(super) fn check_history(&self) -> Result<()> {
        if self.history_state == HistoryState::Pending {
            bail!(HistoryReviewRequired);
        }
        Ok(())
    }

    fn after_history_loss() -> Self {
        Self {
            history_state: HistoryState::Pending,
            suppress_development: true,
            overrides: false,
            ..Self::default()
        }
    }

    pub fn read(paths: &Paths) -> Result<Self> {
        let file = paths.shell_dir().join("registry-v2.json");
        match file.symlink_metadata() {
            Ok(_) => Self::decode(&package::bounded(&file, MAX_REGISTRY_BYTES)?),
            // A reset can be interrupted between quarantining the tree and
            // publishing its replacement. Never mistake that for a new hub.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // The empty store is persisted before creating generations,
                // so even an empty generation directory can be evidence of a
                // lost registry (for example after removing the last product).
                if paths.shell_dir().join("generations").try_exists()? {
                    bail!("missing shell registry; run orqella shell reset");
                }
                if paths.data_dir.join("shell-quarantine").try_exists()? {
                    return Ok(Self::after_history_loss());
                }
                Ok(Self::default())
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Publishing always replaces the entire file and gives it a fresh UUID.
    /// Probe just its first field on the request path. Any other encoding or
    /// unreadable file falls through to a full validated read.
    pub(crate) fn still_current(paths: &Paths, revision: Uuid) -> bool {
        use std::io::Read;
        let path = paths.shell_dir().join("registry-v2.json");
        let expected = format!("{{\"revision\":\"{revision}\",");
        let mut prefix = [0; 51];
        path.symlink_metadata().is_ok_and(|m| m.is_file())
            && fs::File::open(path)
                .and_then(|mut f| f.read_exact(&mut prefix))
                .is_ok()
            && prefix == expected.as_bytes()
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_REGISTRY_BYTES {
            bail!("shell registry exceeds 16 MiB; remove unused releases before installing more");
        }
        let mut state: Self = serde_json::from_slice(bytes)?;
        for (key, history) in &state.removed {
            if !crate::update::valid_digest(key)
                || state.products.contains_key(key)
                || history.0.is_empty()
            {
                bail!("invalid removed shell binding");
            }
            history.validate()?;
        }
        let mut seen = std::collections::BTreeSet::new();
        for (key, item) in &mut state.products {
            if item.releases.is_empty() || item.releases.len() > 4 {
                bail!("invalid release history");
            }
            if let Origin::Publisher { repository, key } = &item.origin {
                if state.history_state == HistoryState::Pending
                    && (!item.revoked || item.releases.iter().any(|r| r.approved))
                {
                    bail!("signed approvals require a reviewed dashboard history");
                }
                validate_source(repository)?;
                crate::update::slh_publisher(key).context("invalid shell publisher key")?;
                item.signed_versions.validate()?;
                item.record_versions()?;
            } else if !item.signed_versions.0.is_empty() {
                bail!("unexpected publisher history on a local installation");
            }
            for release in &item.releases {
                release.manifest.validate()?;
                if item.origin.identity(&release.manifest.product.id) != *key
                    || !seen.insert(release.generation)
                {
                    bail!("inconsistent installation identity");
                }
            }
            if item
                .known_good
                .is_some_and(|id| !item.releases.iter().any(|r| r.generation == id))
            {
                bail!("unknown recovery generation");
            }
        }
        if state.default != EMBEDDED {
            state.active(&state.default)?;
        }
        Ok(state)
    }

    pub fn active(&self, key: &str) -> Result<&Release> {
        let item = self.products.get(key).context("unknown shell")?;
        if item.origin != Origin::Local {
            self.check_history()?;
        }
        if item.revoked {
            bail!("shell trust was revoked");
        }
        item.releases
            .first()
            .filter(|r| r.approved)
            .context("release requires approval")
    }

    pub fn summary(&self, paths: &Paths) -> Value {
        let products: Vec<_> = self
            .products
            .iter()
            .map(|(key, item)| {
                let releases: Vec<_> = item
                    .releases
                    .iter()
                    .map(|release| {
                        json!({
                            "generation": release.generation,
                            "product": release.manifest.product,
                            "build": release.manifest.build,
                            "built_at": release.manifest.built_at,
                            "version": release.manifest.version,
                            "digest": release.manifest.tree_sha256,
                            "compatible": release.manifest.supported(),
                            "connect_attested": release.manifest.connect_attested(),
                            "connect_report": release.manifest.connect_report,
                            "approved": release.approved,
                        })
                    })
                    .collect();
            json!({ "key": key, "approval": item.approval, "origin": item.origin, "signer": item.origin.signer(), "revoked": item.revoked,
                "pinned": item.pinned, "check_when_inactive": item.check_when_inactive,
                "auto_apply": item.auto_apply, "known_good": item.known_good, "releases": releases,
                "highest_installed": item.signed_versions.highest().map(|version| version.to_string()),
                "update": update_status_for(paths, self, key) })
            })
            .collect();
        let review_official = official_channel().filter(|channel| {
            self.history_state != HistoryState::Pending && self.requires_approval(&channel.target())
        });
        json!({ "revision": self.revision, "default": self.default, "overrides": self.overrides, "official_key": official_key(),
            "history_state": self.history_state,
            "review_official": review_official,
            "suppress_development": self.suppress_development, "embedded_version": embedded_version(), "products": products })
    }

    fn publish(&mut self, paths: &Paths, obsolete: Vec<Release>) -> Result<()> {
        self.revision = Uuid::new_v4();
        let bytes = serde_json::to_vec(self)?;
        Self::decode(&bytes)?;
        #[cfg(test)]
        faults::at("before-registry")?;
        crate::util::write_atomic(&paths.shell_dir().join("registry-v2.json"), &bytes)?;
        #[cfg(test)]
        faults::at("published")?;
        // Rename is the visibility point. Never report an uncommitted write
        // or prune the old tree if the new directory entry cannot be flushed.
        if let Err(error) = sync_dir(&paths.shell_dir()) {
            tracing::warn!(%error, "shell registry published but sync failed; retaining prior generations");
        } else {
            #[cfg(test)]
            faults::at("durable")?;
            cleanup(paths, obsolete);
        }
        Ok(())
    }
}

pub(super) fn directory(paths: &Paths, generation: Uuid) -> PathBuf {
    paths
        .shell_dir()
        .join("generations")
        .join(generation.to_string())
}

pub(crate) fn lock(paths: &Paths) -> Result<fs::File> {
    fs::create_dir_all(&paths.data_dir)?;
    let file = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        // Restore swaps the entire shell directory. Keep the lock outside it.
        .open(paths.data_dir.join("shell-install.lock"))?;
    file.lock()?;
    Ok(file)
}

pub(crate) fn quarantine_dir(paths: &Paths) -> Result<PathBuf> {
    let quarantine = paths.data_dir.join("shell-quarantine");
    fs::create_dir_all(&quarantine)?;
    if !quarantine.symlink_metadata()?.is_dir() {
        bail!("refusing an unsafe shell quarantine directory");
    }
    crate::util::restrict_dir(&quarantine)?;
    sync_dir(&paths.data_dir)?;
    Ok(quarantine)
}

/// Offline escape hatch. Never overwrite an unreadable registry or remove
/// generations. A new approval is needed to recover quarantined products.
pub fn reset(paths: &Paths) -> Result<Registry> {
    let _lock = lock(paths)?;
    let mut state = match Registry::read(paths) {
        Ok(state) => state,
        Err(_) => {
            let dir = paths.shell_dir();
            if !dir.symlink_metadata()?.is_dir() {
                bail!("refusing to move an unsafe shell directory");
            }
            let quarantine = quarantine_dir(paths)?;
            // Keep even unidentifiable generations, outside the target of
            // backup restore. Never copy or traverse the damaged tree.
            fs::rename(&dir, quarantine.join(Uuid::new_v4().to_string()))?;
            sync_dir(&quarantine)?;
            sync_dir(&paths.data_dir)?;
            fs::create_dir(&dir)?;
            crate::util::restrict_dir(&dir)?;
            sync_dir(&paths.data_dir)?;
            Registry::after_history_loss()
        }
    };
    state.default = EMBEDDED.into();
    state.overrides = false;
    state.suppress_development = true;
    state.publish(paths, Vec::new())?;
    Ok(state)
}

pub fn status(paths: &Paths, release: &Release) -> Result<ShellStatus> {
    let root = directory(paths, release.generation);
    let manifest = read_manifest(&root)?;
    if manifest != release.manifest || !manifest.supported() {
        bail!("installed shell changed or is incompatible");
    }
    Ok(ShellStatus {
        product: Some(manifest.product),
        compatible: true,
        source: ShellSource::Bundle,
        version: manifest.version,
        api_min: manifest.api_min,
        api_max: manifest.api_max,
        tree_sha256: Some(manifest.tree_sha256),
        bundled_version: embedded_version().into(),
        path: Some(root.clone()),
        root: Some(root.join("web")),
    })
}

#[derive(Debug)]
pub(crate) struct StaleRevision;

impl std::fmt::Display for StaleRevision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("shell selection changed; refresh and review again")
    }
}
impl std::error::Error for StaleRevision {}

fn check_revision(state: &Registry, expected: Option<Uuid>) -> Result<()> {
    if expected.is_some_and(|value| value != state.revision) {
        bail!(StaleRevision);
    }
    Ok(())
}

pub(crate) struct Publication {
    pub origin: Origin,
    pub activate: bool,
    pub expected: Option<Uuid>,
    pub proof: Option<Proof>,
    pub renew: bool,
    pub repair: Option<Uuid>,
}

impl Publication {
    pub fn local(activate: bool, expected: Option<Uuid>) -> Self {
        Self {
            origin: Origin::Local,
            activate,
            expected,
            proof: None,
            renew: true,
            repair: None,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Proof {
    pub metadata: String,
    pub signature: String,
}

impl Proof {
    pub(crate) fn verify(&self, origin: &Origin, manifest: &ShellManifest) -> Result<()> {
        let Origin::Publisher { key, .. } = origin else {
            bail!("unexpected publisher signature");
        };
        if verify_signed(
            key,
            self.metadata.as_bytes(),
            self.signature.as_bytes(),
            &Version::parse(&manifest.version)?,
        )? != *manifest
        {
            bail!("signature does not cover this shell manifest");
        }
        Ok(())
    }
}

pub(crate) fn install(
    paths: &Paths,
    manifest: &ShellManifest,
    files: package::Files,
    publication: Publication,
) -> Result<()> {
    let Publication {
        origin,
        activate,
        expected,
        proof,
        renew,
        repair,
    } = publication;
    match &proof {
        Some(proof) => proof.verify(&origin, manifest)?,
        None if origin != Origin::Local => bail!("missing publisher signature"),
        None => {}
    }
    manifest.verify_files(&files)?;
    if !manifest.supported() {
        bail!("incompatible shell");
    }
    let _lock = lock(paths)?;
    let mut state = Registry::read(paths)?;
    check_revision(&state, expected)?;
    let key = origin.identity(&manifest.product.id);
    let repair_index = if let Some(id) = repair {
        if expected.is_none() || activate {
            bail!("repair requires an exact review and cannot activate a release");
        }
        state.active(&key)?;
        Some(
            state.products[&key]
                .releases
                .iter()
                .position(|r| r.generation == id && r.approved && r.manifest == *manifest)
                .context("repair does not match the reviewed release")?,
        )
    } else {
        None
    };
    if origin != Origin::Local {
        state.check_history()?;
        if state.requires_approval(&key) && !renew {
            bail!("approve the shell publisher again");
        }
    }
    let signed_versions = state.removed.remove(&key).unwrap_or_default();
    let item = state
        .products
        .entry(key.clone())
        .or_insert_with(|| Installed {
            approval: Uuid::new_v4(),
            origin,
            revoked: false,
            pinned: false,
            check_when_inactive: false,
            auto_apply: false,
            known_good: None,
            signed_versions,
            releases: Vec::new(),
        });
    if item.revoked {
        if !renew {
            bail!("shell trust was revoked; renew approval before installing");
        }
        item.approval = Uuid::new_v4();
        item.revoked = false;
        item.pinned = false;
        for release in &mut item.releases {
            release.approved = false;
        }
    }
    item.signed_versions.verify_version(manifest)?;
    if let Some(previous) = item.releases.first() {
        if item.pinned {
            bail!("unpin the shell before installing a release");
        }
        if repair_index.is_none()
            && Version::parse(&manifest.version)? < Version::parse(&previous.manifest.version)?
        {
            bail!("use explicit rollback to downgrade");
        }
    }
    let generation = Uuid::new_v4();
    let destination = directory(paths, generation);
    let parent = destination.parent().context("missing generation store")?;
    if state.revision.is_nil() {
        // Preserve the nil revision seen by reviewers if first publication
        // fails. A crash after the generation rename is now unambiguous.
        let initial = Registry::read(paths)?;
        crate::util::write_atomic(
            &paths.shell_dir().join("registry-v2.json"),
            &serde_json::to_vec(&initial)?,
        )?;
        sync_dir(&paths.shell_dir())?;
        sync_dir(&paths.data_dir)?;
    }
    fs::create_dir_all(parent)?;
    let staging = tempfile::Builder::new()
        .prefix(".stage-")
        .tempdir_in(parent)?;
    #[cfg(test)]
    faults::at("staged")?;
    let mut directories = BTreeSet::new();
    for (name, data) in files {
        let file = staging.path().join("web").join(name);
        crate::util::write_atomic(&file, &data)?;
        #[cfg(test)]
        faults::at("asset")?;
        for dir in file.ancestors().skip(1) {
            if !directories.insert(dir.to_owned()) || dir == staging.path() {
                break;
            }
        }
    }
    crate::util::write_atomic(
        &staging.path().join("manifest.json"),
        &serde_json::to_vec(manifest)?,
    )?;
    if let Some(proof) = proof {
        crate::util::write_atomic(
            &staging.path().join("proof.json"),
            &serde_json::to_vec(&proof)?,
        )?;
    }
    let release = Release {
        generation,
        manifest: manifest.clone(),
        approved: true,
    };
    verify_stored(staging.path(), &item.origin, &release)?;
    #[cfg(test)]
    faults::at("verified")?;
    for dir in directories.iter().rev() {
        sync_dir(dir)?;
    }
    // Reinstalling identical content replaces the physical copy, not a
    // rollback slot. A damaged copy must not block subsequent backups.
    let mut obsolete = Vec::new();
    if let Some(index) = repair_index {
        let replaced = std::mem::replace(&mut item.releases[index], release);
        if item.known_good == Some(replaced.generation) {
            item.known_good = Some(generation);
        }
        obsolete.push(replaced);
    } else {
        for index in (0..item.releases.len()).rev() {
            if item.releases[index].manifest == *manifest {
                let replaced = item.releases.remove(index);
                if item.known_good == Some(replaced.generation) {
                    item.known_good = Some(generation);
                }
                obsolete.push(replaced);
            }
        }
        item.releases.insert(0, release);
        item.record_versions()?;
        obsolete.extend(prune(item));
    }
    if activate {
        state.default = key;
    }
    // No registry ever references a staging directory. Make the immutable
    // tree durable before publishing the only pointer to it.
    fs::rename(staging.path(), &destination)?;
    #[cfg(test)]
    faults::at("renamed")?;
    sync_dir(parent)?;
    sync_dir(&paths.shell_dir())?;
    sync_dir(&paths.data_dir)?;
    state.publish(paths, obsolete)
}

/// Called under the publication lock, after any pending backup journal. Only
/// collect unreferenced UUID directories from a healthy, durable registry.
/// A missing registry with generations must be quarantined by explicit reset.
pub(crate) fn recover_publication(paths: &Paths) -> Result<()> {
    let root = paths.shell_dir();
    if root
        .join("registry-v2.json")
        .symlink_metadata()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        && paths.data_dir.join("shell-quarantine").try_exists()?
    {
        // Assign a fresh revision before accepting any acknowledgement.
        Registry::read(paths)?.publish(paths, Vec::new())?;
        sync_dir(&paths.data_dir)?;
    }
    let generations = root.join("generations");
    if !generations.try_exists()? || !generations.symlink_metadata()?.is_dir() {
        return Ok(());
    }
    let mut prune = root.join("registry-v2.json").is_file();
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("registry-") && name.ends_with(".broken") {
            prune = false;
        }
        if name
            .strip_prefix("registry-v2.tmp.")
            .is_some_and(|s| Uuid::parse_str(s).is_ok())
            && entry.file_type()?.is_file()
        {
            fs::remove_file(entry.path())?;
        }
    }
    let registry = Registry::read(paths)?;
    let live: BTreeSet<_> = registry
        .products
        .values()
        .flat_map(|p| p.releases.iter().map(|r| r.generation))
        .collect();
    sync_dir(&root)?;
    for entry in fs::read_dir(&generations)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if entry.file_type()?.is_dir()
            && (name.starts_with(".stage-")
                || (prune
                    && Uuid::parse_str(&name)
                        .is_ok_and(|id| id.to_string() == name && !live.contains(&id))))
        {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

fn prune(item: &mut Installed) -> Vec<Release> {
    let mut obsolete = Vec::new();
    for index in (3..item.releases.len()).rev() {
        if Some(item.releases[index].generation) != item.known_good {
            obsolete.push(item.releases.remove(index));
        }
    }
    obsolete
}

fn cleanup(paths: &Paths, obsolete: Vec<Release>) {
    for release in obsolete {
        if let Err(error) = fs::remove_dir_all(directory(paths, release.generation)) {
            tracing::warn!(%error, "could not prune unused shell generation");
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    AcknowledgeHistoryLoss {},
    Select {
        key: String,
    },
    Overrides {
        enabled: bool,
    },
    Development {
        enabled: bool,
    },
    CheckWhenInactive {
        key: String,
        enabled: bool,
    },
    AutoApply {
        key: String,
        enabled: bool,
    },
    Pin {
        key: String,
        enabled: bool,
    },
    Confirm {
        key: String,
        generation: Uuid,
    },
    Rollback {
        key: String,
        generation: Uuid,
    },
    Revoke {
        key: String,
    },
    Approve {
        key: String,
        generation: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reviewed_connect: Option<String>,
    },
    Remove {
        key: String,
    },
}

pub fn change(paths: &Paths, expected: Uuid, action: Change) -> Result<Registry> {
    let _lock = lock(paths)?;
    let mut state = Registry::read(paths)?;
    check_revision(&state, Some(expected))?;
    let mut obsolete = Vec::new();
    let mut removed_key = None;
    match action {
        Change::AcknowledgeHistoryLoss {} => {
            if state.history_state != HistoryState::Pending {
                bail!("no dashboard history warning is pending");
            }
            if state.revision.is_nil() {
                bail!("finish recovery with orqella shell reset first");
            }
            state.history_state = HistoryState::Acknowledged;
        }
        Change::Select { key } => {
            if key != EMBEDDED {
                let release = state.active(&key)?;
                launch_files(paths, &state.products[&key].origin, release)?;
            }
            state.default = key;
        }
        Change::Overrides { enabled } => state.overrides = enabled,
        Change::Development { enabled } => state.suppress_development = !enabled,
        Change::CheckWhenInactive { ref key, enabled } | Change::AutoApply { ref key, enabled } => {
            state.active(key)?;
            let item = state.products.get_mut(key).unwrap();
            if item.origin == Origin::Local {
                bail!("local releases have no update channel");
            }
            if matches!(action, Change::CheckWhenInactive { .. }) {
                item.check_when_inactive = enabled;
            } else {
                item.auto_apply = enabled;
            }
        }
        Change::Revoke { key } => {
            let item = state.products.get_mut(&key).context("unknown shell")?;
            item.revoked = true;
            item.check_when_inactive = false;
            item.auto_apply = false;
            item.pinned = false;
            item.known_good = None;
            for release in &mut item.releases {
                release.approved = false;
            }
            if state.default == key {
                state.default = EMBEDDED.into();
            }
        }
        Change::Approve {
            key,
            generation,
            reviewed_connect,
        } => {
            if state
                .products
                .get(&key)
                .is_some_and(|item| item.origin != Origin::Local)
            {
                state.check_history()?;
            }
            let item = state.products.get_mut(&key).context("unknown shell")?;
            let release = item
                .releases
                .iter_mut()
                .find(|r| r.generation == generation)
                .context("unknown generation")?;
            verify_stored(&directory(paths, generation), &item.origin, release)?;
            if item.origin == Origin::Local {
                release
                    .manifest
                    .check_local_report(reviewed_connect.as_deref())?;
            }
            release.approved = true;
            if item.revoked && item.releases[0].approved {
                item.approval = Uuid::new_v4();
                item.revoked = false;
            }
        }
        Change::Pin { key, enabled } => {
            state.active(&key)?;
            state.products.get_mut(&key).unwrap().pinned = enabled;
        }
        Change::Confirm { key, generation } => {
            let release = state.active(&key)?;
            if release.generation != generation {
                bail!("stale shell generation");
            }
            launch_files(paths, &state.products[&key].origin, release)?;
            state.products.get_mut(&key).unwrap().known_good = Some(generation);
        }
        Change::Rollback { key, generation } => {
            state.active(&key)?;
            let item = state.products.get_mut(&key).unwrap();
            if item.pinned {
                bail!("unpin before rollback");
            }
            let index = item
                .releases
                .iter()
                .position(|r| r.generation == generation && r.approved)
                .context("unknown rollback generation")?;
            launch_files(paths, &item.origin, &item.releases[index])?;
            item.releases[..=index].rotate_right(1);
            item.auto_apply = false;
        }
        Change::Remove { key } => {
            let item = state.products.get(&key).context("unknown shell")?;
            if state.default == key || item.pinned || item.known_good.is_some() {
                bail!("cannot remove a selected, pinned or recovery shell");
            }
            let removed = state.products.remove(&key).unwrap();
            if removed.origin != Origin::Local {
                state.removed.insert(key.clone(), removed.signed_versions);
            }
            removed_key = Some(key);
            obsolete = removed.releases;
        }
    }
    state.publish(paths, obsolete)?;
    if let Some(key) = removed_key {
        // An advisory cache failure cannot undo an already committed removal.
        let _ = fs::remove_file(paths.shell_dir().join("checks").join(format!("{key}.json")));
    }
    Ok(state)
}

pub(crate) fn verify_stored(root: &Path, origin: &Origin, release: &Release) -> Result<()> {
    verified_files(root, origin, release).map(drop)
}

pub(super) fn launch_files(
    paths: &Paths,
    origin: &Origin,
    release: &Release,
) -> Result<package::Files> {
    if !release.approved || !release.manifest.supported() {
        bail!("shell requires approval or is incompatible");
    }
    verified_files(&directory(paths, release.generation), origin, release)
}

pub(crate) fn verified_files(
    root: &Path,
    origin: &Origin,
    release: &Release,
) -> Result<package::Files> {
    if !root.symlink_metadata()?.is_dir() || read_manifest(root)? != release.manifest {
        bail!("installed shell manifest mismatch");
    }
    verify_proof(root, origin, release)?;
    let files = package::collect(&root.join("web"), false)?;
    release.manifest.verify_files(&files)?;
    Ok(files)
}

pub(super) fn verify_proof(root: &Path, origin: &Origin, release: &Release) -> Result<()> {
    if matches!(origin, Origin::Publisher { .. }) {
        let proof: Proof = serde_json::from_slice(&package::bounded(
            &root.join("proof.json"),
            MAX_METADATA_BYTES * 4,
        )?)?;
        proof.verify(origin, &release.manifest)?;
    }
    Ok(())
}

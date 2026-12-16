//! Reconcile a verified backup with the destination while the store is locked.
//! All writes go into the backup transaction, including retained generations.
use super::*;

/// Informational only. Never use archive omissions to make trust decisions
/// or to select a directory on the destination.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Omission {
    key: String,
    product: String,
    version: String,
    generation: Uuid,
    active: bool,
    pinned: bool,
    known_good: bool,
}

impl Omission {
    pub(crate) fn validate_report(report: &[Self], registry: &Registry) -> Result<()> {
        let mut seen: BTreeSet<_> = registry
            .products
            .values()
            .flat_map(|item| item.releases.iter().map(|r| r.generation))
            .collect();
        let mut heads = BTreeSet::new();
        let mut known_good = BTreeSet::new();
        if report.is_empty() {
            bail!("empty dashboard omission report");
        }
        for row in report {
            let item = registry.products.get(&row.key);
            if !seen.insert(row.generation)
                || (row.pinned && !row.active)
                || (row.active && (!heads.insert(&row.key) || item.is_some_and(|p| !p.revoked)))
                || (row.known_good
                    && (!known_good.insert(&row.key)
                        || item.is_some_and(|p| p.known_good.is_some())))
                || item.is_some_and(|p| p.releases[0].manifest.product.id != row.product)
            {
                bail!("inconsistent dashboard omission report");
            }
        }
        Ok(())
    }

    pub(crate) fn protected(&self) -> bool {
        self.active || self.pinned || self.known_good
    }

    pub(crate) fn description(&self) -> Result<String> {
        if !crate::update::valid_digest(&self.key) {
            bail!("invalid omitted shell binding");
        }
        package::Product::core(&self.product, "Backup").validate()?;
        Version::parse(&self.version)?;
        Ok(format!(
            "{} {} ({} · {}{}{}{})",
            self.product,
            self.version,
            self.key,
            self.generation,
            if self.active { " · active" } else { "" },
            if self.pinned { " · pinned" } else { "" },
            if self.known_good {
                " · known good"
            } else {
                ""
            }
        ))
    }
}

impl Registry {
    /// Filter a private copy for backup or reconciliation. Never publish it
    /// over the live store. Losing a head must not implicitly roll back.
    pub(crate) fn verified_subset(&mut self, paths: &Paths) -> Vec<Omission> {
        let mut omitted = Vec::new();
        self.products.retain(|key, item| {
            let head = item.releases[0].generation;
            item.releases.retain(|release| {
                if verify_stored(&directory(paths, release.generation), &item.origin, release)
                    .is_ok()
                {
                    return true;
                }
                let active = release.generation == head;
                let known_good = item.known_good == Some(release.generation);
                omitted.push(Omission {
                    key: key.clone(),
                    product: release.manifest.product.id.clone(),
                    version: release.manifest.version.clone(),
                    generation: release.generation,
                    active,
                    pinned: active && item.pinned,
                    known_good,
                });
                if known_good {
                    item.known_good = None;
                }
                false
            });
            if item.releases.first().is_none_or(|r| r.generation != head) {
                if self.default == *key {
                    self.default = EMBEDDED.into();
                }
                item.revoked = true;
                item.pinned = false;
                item.auto_apply = false;
                item.check_when_inactive = false;
                for release in &mut item.releases {
                    release.approved = false;
                }
            }
            if item.releases.is_empty() && item.origin != Origin::Local {
                self.removed
                    .insert(key.clone(), item.signed_versions.clone());
            }
            !item.releases.is_empty()
        });
        omitted
    }
}

fn merge(
    key: &str,
    prior: &Installed,
    incoming: &mut Installed,
    notes: &mut Vec<String>,
) -> Result<bool> {
    let local = &prior.releases[0];
    let archived = &incoming.releases[0];
    for release in &incoming.releases {
        prior.signed_versions.verify_version(&release.manifest)?;
    }
    let newer =
        Version::parse(&local.manifest.version)? > Version::parse(&archived.manifest.version)?;
    let keep = prior.pinned
        || newer
        || (!prior.revoked
            && (!archived.approved
                || (local.manifest.supported() && !archived.manifest.supported())));
    if keep && local.manifest != archived.manifest {
        notes.push(format!(
            "{} ({key}): kept {}{}; backup {} is in release history.{}",
            local.manifest.product.id,
            local.manifest.version,
            if prior.pinned { " (pinned)" } else { "" },
            archived.manifest.version,
            if archived.approved {
                ""
            } else {
                " Approval required before use."
            },
        ));
    }
    // Keep the two heads first, so an older backup can still be chosen
    // explicitly. The destination's known-good generation survives pruning.
    let mut releases = if keep {
        vec![local.clone(), archived.clone()]
    } else {
        vec![archived.clone(), local.clone()]
    };
    releases.extend_from_slice(&incoming.releases[1..]);
    releases.extend_from_slice(&prior.releases[1..]);
    // Restoring the same bytes from another hub must not consume a rollback
    // slot or replace a local approval with the archive's disabled flag.
    incoming.releases.clear();
    for release in releases {
        if incoming
            .releases
            .iter()
            .any(|r| r.manifest == release.manifest)
        {
            continue;
        }
        let existing = prior
            .releases
            .iter()
            .find(|r| r.manifest == release.manifest);
        incoming.releases.push(existing.cloned().unwrap_or(release));
    }
    incoming.signed_versions.clone_from(&prior.signed_versions);
    incoming.record_versions()?;
    incoming.approval = prior.approval;
    incoming.pinned = prior.pinned;
    incoming.known_good = prior.known_good;
    incoming.auto_apply = prior.auto_apply;
    incoming.check_when_inactive = prior.check_when_inactive;
    incoming.revoked = prior.revoked || !incoming.releases[0].approved;
    if incoming.revoked {
        // A verified retained recovery copy still needs pruning protection
        // when a damaged head was set aside. It gains no launch approval.
        incoming.pinned = false;
        incoming.auto_apply = false;
        incoming.check_when_inactive = false;
        for release in &mut incoming.releases {
            release.approved = false;
        }
    }
    prune(incoming);
    Ok(keep)
}

fn retain_generation(
    paths: &Paths,
    target: &Path,
    origin: &Origin,
    release: &Release,
    directories: &mut BTreeSet<PathBuf>,
) -> Result<()> {
    let source = directory(paths, release.generation);
    let mut copy = |relative: &str, limit| -> Result<()> {
        let data = package::bounded(&source.join(relative), limit)?;
        let file = target.join(relative);
        crate::util::write_atomic(&file, &data)?;
        for parent in file.ancestors().skip(1) {
            if !directories.insert(parent.to_owned()) || parent == target {
                break;
            }
        }
        Ok(())
    };
    copy("manifest.json", MAX_METADATA_BYTES)?;
    if origin != &Origin::Local {
        copy("proof.json", MAX_METADATA_BYTES * 4)?;
    }
    for asset in &release.manifest.assets {
        copy(&format!("web/{}", asset.path), asset.size)?;
    }
    verify_stored(target, origin, release)
}

pub(crate) fn reconcile_restore(
    paths: &Paths,
    current: &Registry,
    lost_default: bool,
    staged: &Path,
    directories: &mut BTreeSet<PathBuf>,
) -> Result<Vec<String>> {
    let file = staged.join("registry-v2.json");
    let mut restored = if file.try_exists()? {
        Registry::decode(&package::bounded(&file, MAX_REGISTRY_BYTES)?)?
    } else if current.products.is_empty()
        && current.revision.is_nil()
        && current.history_state == HistoryState::Intact
    {
        return Ok(Vec::new());
    } else {
        Registry::default()
    };
    let mut notes = Vec::new();
    restored.history_state = current.history_state;
    if current.history_state == HistoryState::Pending {
        notes.push(HistoryReviewRequired.to_string());
    }
    let generations = staged.join("generations");
    let mut archived = BTreeMap::new();
    restored.removed.clone_from(&current.removed);
    for (key, item) in &mut restored.products {
        let prior = current.products.get(key).filter(|p| !p.revoked);
        for release in &mut item.releases {
            verify_stored(
                &generations.join(release.generation.to_string()),
                &item.origin,
                release,
            )?;
            archived.insert(release.generation, (key.clone(), release.manifest.clone()));
            release.approved &= !item.revoked
                && prior.is_some_and(|approved| {
                    item.origin != Origin::Local
                        || approved
                            .releases
                            .iter()
                            .any(|r| r.approved && r.manifest == release.manifest)
                });
        }
        item.revoked = !item.releases[0].approved;
        // Health and pins are local policy, even for a valid signed archive.
        item.known_good = None;
        item.pinned = false;
        // Do not import unsupported claims about pruned releases from the
        // archive. Only the destination and verified proofs establish history.
        item.signed_versions = restored.removed.remove(key).unwrap_or_default();
        item.record_versions()?;
        item.auto_apply = false;
        item.check_when_inactive = false;
        item.approval = Uuid::new_v4();
    }
    for (key, prior) in &current.products {
        for local in &prior.releases {
            if let Some((owner, manifest)) = archived.get(&local.generation)
                && (owner != key || manifest != &local.manifest)
            {
                bail!("backup reuses a destination shell generation");
            }
        }
        let kept = if let Some(item) = restored.products.get_mut(key) {
            merge(key, prior, item, &mut notes)?
        } else {
            // Approval and revocation records live with the installation.
            // An absent product in a backup cannot remove either of them.
            restored.products.insert(key.clone(), prior.clone());
            let head = &prior.releases[0].manifest;
            notes.push(format!(
                "{} ({key}): retained destination-only {}{}",
                head.product.id,
                head.version,
                if prior.pinned { " (pinned)" } else { "" }
            ));
            true
        };
        if kept && current.default == *key {
            restored.default = key.clone();
        }
    }
    for item in restored.products.values() {
        for release in &item.releases {
            if archived.remove(&release.generation).is_none() {
                let target = generations.join(release.generation.to_string());
                retain_generation(paths, &target, &item.origin, release, directories)?;
                directories.insert(generations.clone());
            }
        }
    }
    for generation in archived.keys() {
        let unused = generations.join(generation.to_string());
        fs::remove_dir_all(&unused)?;
        directories.retain(|dir| !dir.starts_with(&unused));
    }
    if lost_default {
        notes.push(
            "The selected release was damaged. Using embedded until a new choice is made.".into(),
        );
        restored.default = EMBEDDED.into();
        restored.overrides = false;
    } else if restored.default != EMBEDDED
        && !restored
            .active(&restored.default)
            .is_ok_and(|r| r.manifest.supported())
    {
        notes.push("Restored default unavailable or awaiting approval; using embedded.".into());
        restored.default = EMBEDDED.into();
    }
    restored.revision = Uuid::new_v4();
    restored.suppress_development = lost_default || current.suppress_development;
    restored.overrides &= current.overrides;
    let bytes = serde_json::to_vec(&restored)?;
    Registry::decode(&bytes)?;
    crate::util::write_atomic(&file, &bytes)?;
    directories.insert(staged.to_owned());
    Ok(notes)
}

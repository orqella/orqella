//! Remembered access has a different lifetime from documents and drafts.
//! Only a managed, verified same-publisher update may carry this lineage.
use super::*;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Continuity {
    epoch: uuid::Uuid,
    content: Option<String>,
    publisher: Option<String>,
}

pub(super) fn permissions(values: &[String]) -> BTreeSet<&str> {
    values.iter().map(String::as_str).collect()
}

impl Continuity {
    pub(super) fn rotate(&mut self) {
        self.epoch = uuid::Uuid::new_v4();
    }

    // Scan runs before publisher configuration is attached. Preserve only
    // unchanged recorded bytes; an out-of-band edit cannot inherit a publisher.
    pub(super) fn reconcile(&mut self, root: &Path, authority_changed: bool) -> bool {
        let content = super::super::signing::resume_digest(root).ok();
        let changed = self.epoch.is_nil() || self.content != content;
        if changed {
            self.content = content;
            self.publisher = None;
        }
        if changed || authority_changed {
            self.rotate();
            return true;
        }
        false
    }
}

impl ModuleStore {
    fn approved_publisher(&self, root: &Path) -> Option<String> {
        self.verify_tree(root, GitPolicy::Trusted).ok()?.fingerprint
    }

    pub(super) fn next_approval(
        &self,
        change: &PreparedChange,
        previous: Option<&InstalledModule>,
        next: &ModuleState,
        plan: &ChangePlan,
    ) -> Continuity {
        let mut result = Continuity {
            epoch: uuid::Uuid::new_v4(),
            content: super::super::signing::resume_digest(change.staging.path()).ok(),
            publisher: None,
        };
        // Local installs, agent edits and historical restores are deliberately
        // exact-code approvals even when a signature file happens to be present.
        if matches!(change.mode, ChangeMode::Edit(_) | ChangeMode::Restore(_))
            || !(change.git_policy.is_some() || change.source.starts_with("index:"))
        {
            return result;
        }
        result.publisher = self.approved_publisher(change.staging.path());
        let Some(old) = previous else {
            return result;
        };
        if result.content.is_none()
            || result.publisher.is_none()
            || result.publisher != old.state.approval.publisher
            || plan.source_changed
            || plan.signer_changed
            || old.state.approval.epoch.is_nil()
            || old.state.enabled != next.enabled
            || permissions(&old.state.granted_permissions) != permissions(&next.granted_permissions)
            || permissions(&old.manifest.permissions) != permissions(&change.manifest.permissions)
            || old.state.policy_fingerprint != next.policy_fingerprint
            || old.manifest.node_scope != change.manifest.node_scope
            || old.manifest.ui.surface != change.manifest.ui.surface
            || old.manifest.ui.frame_origins != change.manifest.ui.frame_origins
            || old.manifest.entry.is_some() != change.manifest.entry.is_some()
            || old.manifest.overview.is_some() != change.manifest.overview.is_some()
            || old.state.approval.content != super::super::signing::resume_digest(&old.root).ok()
            || self.approved_publisher(&old.root) != result.publisher
        {
            return result;
        }
        result.epoch = old.state.approval.epoch;
        result
    }

    // Called off the async executor for a verified inventory or scoped review.
    // This is comparison metadata, never a credential or permission grant.
    pub(crate) fn approval_id(&self, module: &InstalledModule, machine: &str) -> Option<String> {
        use sha2::{Digest, Sha256};
        let saved = &module.state.approval;
        if machine.is_empty() || machine == "local" || !module.state.enabled || saved.epoch.is_nil()
        {
            return None;
        }
        let content = saved.content.as_ref()?;
        // Do not reuse document recovery's process-wide digest cache here:
        // approval renewal must notice files edited after the first request.
        if super::super::signing::resume_digest(&module.root)
            .ok()
            .as_ref()
            != Some(content)
        {
            return None;
        }
        if saved.publisher.is_some() && self.approved_publisher(&module.root) != saved.publisher {
            return None;
        }
        let current = self.get(&module.manifest.id)?;
        if current.grant_id("") != module.grant_id("")
            || current.state.approval.epoch != saved.epoch
        {
            return None;
        }
        let code = saved
            .publisher
            .as_deref()
            .map(|p| ("publisher", p))
            .unwrap_or(("exact", content));
        let bytes = serde_json::to_vec(&(
            "orqella.module.approval.v1",
            machine,
            &module.manifest.id,
            saved.epoch,
            &module.state.source,
            code,
            permissions(&module.state.granted_permissions),
            &module.state.policy_fingerprint,
            self.effective_sandbox(module),
        ))
        .ok()?;
        Some(hex::encode(Sha256::digest(bytes)))
    }
}

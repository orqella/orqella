use crate::config::{AgentConfig, Paths};
use crate::modules::manifest::Manifest;
use crate::modules::sidecar::SidecarManager;
use crate::modules::signing::digest_tree;
use crate::modules::store::ModuleStore;
use crate::theme;
use crate::util;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tracing::warn;

mod review;
use review::{BuildProgress, compare, snapshot};

/// Pass the prompt as the final argument by default, or substitute `{prompt}`
/// when a custom harness expects a flag or a different argument position.
fn prompt_args(agent: &AgentConfig, prompt: &str) -> Vec<String> {
    let mut args = Vec::with_capacity(agent.args.len() + 1);
    let mut substituted = false;
    for arg in &agent.args {
        if arg.contains("{prompt}") {
            args.push(arg.replace("{prompt}", prompt));
            substituted = true;
        } else {
            args.push(arg.clone());
        }
    }
    if !substituted {
        args.push(prompt.to_string());
    }
    args
}
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildJob {
    // Only the private job file serializes this. Unknown ownership (including
    // older job files) never grants a module access by job ID.
    #[serde(default, skip_serializing)]
    agent_owner: Option<uuid::Uuid>,
    pub id: String,
    pub prompt: String,
    pub status: String,
    pub error: Option<String>,
    pub module_id: Option<String>,
    /// Digest of the editable snapshot, never inferred from the live tree at recovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_digest: Option<String>,
    /// Installation can finish even if restarting the sidecar fails.
    #[serde(default, skip_serializing_if = "is_false")]
    pub installed: bool,
    pub workspace: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<ThemeJob>,
    pub started_at: String,
    pub finished_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Set when a previously interrupted job is completed from its workshop
    /// copy rather than by the live agent process.
    #[serde(default, skip_serializing_if = "is_false")]
    pub recovered: bool,
    #[serde(default)]
    pub progress: BuildProgress,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveBuildError {
    NotFound,
    Active,
}

fn is_build_job(job: &BuildJob) -> bool {
    matches!(job.kind.as_str(), "module" | "edit")
}

fn is_active_job(job: &BuildJob) -> bool {
    matches!(job.status.as_str(), "queued" | "running")
}

fn can_prune(job: &BuildJob) -> bool {
    matches!(job.status.as_str(), "failed" | "succeeded")
        || (!is_build_job(job) && job.status == "interrupted")
}

const RESTART_INTERRUPTED_PREFIX: &str = "Orqella restarted before this agent job finished";

fn interrupted_message(job: &BuildJob) -> String {
    let guidance = match job.kind.as_str() {
        "module" | "edit" => "Use Recover result to validate and install a completed module.",
        "theme" => "Check the theme picker before generating another theme.",
        _ => "Check the agent session and workspace before starting another job.",
    };
    format!("{RESTART_INTERRUPTED_PREFIX}; the harness session may still be running. {guidance}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeJob {
    pub id: String,
    pub selection: Option<ThemeSelection>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeSelection {
    Saved,
    Applied,
    Superseded,
    SaveFailed,
}

pub struct ThemeJobRequest {
    pub base_theme: String,
    pub base_css: String,
    pub base_scheme: String,
    pub theme_id: String,
    pub fallback_name: String,
    pub fallback_description: String,
    pub prompt: String,
}

pub struct BuildManager {
    paths: Paths,
    jobs_dir: PathBuf,
    agent: RwLock<AgentConfig>,
    sidecars: Arc<SidecarManager>,
    // Serialize the stop/swap/restart sequence across managed jobs. The
    // store independently checks the precondition under its operation lock.
    installation: tokio::sync::Mutex<()>,
    jobs: Arc<RwLock<HashMap<String, BuildJob>>>,
    processes: Arc<RwLock<HashMap<String, u32>>>,
}

const MAX_JOBS: usize = 100;
const MAX_ACTIVE_JOBS: usize = 4;

impl BuildManager {
    pub fn new(paths: Paths, agent: AgentConfig, sidecars: Arc<SidecarManager>) -> Self {
        let jobs_dir = paths.workshop_dir.join("agent-jobs");
        let jobs = load_jobs(&jobs_dir);
        let manager = Self {
            paths,
            jobs_dir,
            agent: RwLock::new(agent),
            sidecars,
            installation: tokio::sync::Mutex::new(()),
            jobs: Arc::new(RwLock::new(jobs)),
            processes: Arc::new(RwLock::new(HashMap::new())),
        };
        // A previous release may have admitted more than MAX_JOBS reviews.
        // Never evict a protected job to bring such a store under the limit.
        let mut jobs = manager.jobs.write().expect("build jobs lock");
        for id in Self::evictions(&jobs, 0, None) {
            manager.evict(&mut jobs, &id);
        }
        drop(jobs);
        manager
    }

    pub fn set_agent(&self, agent: AgentConfig) {
        *self.agent.write().expect("agent config lock") = agent;
    }

    /// Stop every agent process group owned by this daemon. The service unit
    /// deliberately uses `KillMode=process` so module sidecars and VMs survive
    /// a restart; agent jobs must not be left running behind that policy.
    pub fn shutdown(&self) {
        let pids: Vec<u32> = self
            .processes
            .read()
            .expect("agent processes lock")
            .values()
            .copied()
            .collect();
        for pid in pids {
            terminate_pid(pid);
        }
    }

    fn agent_snapshot(&self) -> AgentConfig {
        self.agent.read().expect("agent config lock").clone()
    }

    pub fn list(&self) -> Vec<BuildJob> {
        let mut jobs: Vec<_> = self
            .jobs
            .read()
            .expect("build jobs lock")
            .values()
            .cloned()
            .collect();
        jobs.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        jobs
    }

    pub fn get(&self, id: &str) -> Option<BuildJob> {
        self.jobs.read().expect("build jobs lock").get(id).cloned()
    }

    pub(crate) fn module_agent_job(&self, id: &str, owner: uuid::Uuid) -> Result<BuildJob> {
        self.get(id)
            .filter(|job| job.kind == "agent" && !owner.is_nil() && job.agent_owner == Some(owner))
            .context("agent job not found")
    }

    /// Remove one finished build job and its workshop copy. Active jobs are
    /// never deleted out from under a running agent.
    pub fn remove_build(&self, id: &str) -> std::result::Result<BuildJob, RemoveBuildError> {
        let job = {
            let mut jobs = self.jobs.write().expect("build jobs lock");
            let Some(job) = jobs.get(id).cloned() else {
                return Err(RemoveBuildError::NotFound);
            };
            if !is_build_job(&job) {
                return Err(RemoveBuildError::NotFound);
            }
            if is_active_job(&job) {
                return Err(RemoveBuildError::Active);
            }
            jobs.remove(id);
            job
        };
        self.remove_job_files(&job);
        Ok(job)
    }

    /// Interrupted workshops may still have a live external writer.
    pub fn clear_finished_builds(&self) -> usize {
        self.clear_builds(None).expect("unfiltered cleanup")
    }

    pub fn clear_builds(&self, selected: Option<&[String]>) -> Result<usize> {
        let removed = {
            let mut jobs = self.jobs.write().expect("build jobs lock");
            let eligible = |job: &BuildJob| is_build_job(job) && can_prune(job);
            let ids = if let Some(ids) = selected {
                let unique = ids.iter().collect::<std::collections::HashSet<_>>();
                if ids.is_empty()
                    || unique.len() != ids.len()
                    || !ids.iter().all(|id| jobs.get(id).is_some_and(eligible))
                {
                    anyhow::bail!("Build history changed. Refresh sessions before clearing.");
                }
                ids.to_vec()
            } else {
                jobs.values()
                    .filter(|j| eligible(j))
                    .map(|j| j.id.clone())
                    .collect()
            };
            ids.iter()
                .filter_map(|id| jobs.remove(id))
                .collect::<Vec<_>>()
        };
        for job in &removed {
            self.remove_job_files(job);
        }
        Ok(removed.len())
    }

    fn remove_job_files(&self, job: &BuildJob) {
        let record = self.jobs_dir.join(format!("{}.json", job.id));
        if let Err(error) = std::fs::remove_file(&record)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            warn!(job = %job.id, %error, "could not delete agent job record");
        }
        // Only delete a directory the daemon created directly under jobs/.
        // A persisted or hand-edited job file must not widen this into an
        // arbitrary recursive delete.
        if let Ok(workspace) = self.workshop(job)
            && let Err(error) = std::fs::remove_dir_all(&workspace)
        {
            warn!(job = %job.id, %error, "could not delete agent workspace");
        }
    }

    /// Validate the workshop copy left by an interrupted job and install its
    /// module. Recovery is explicit: a valid but unfinished tree is never
    /// installed automatically at daemon startup.
    pub async fn recover_build(
        self: &Arc<Self>,
        id: &str,
        modules: Arc<ModuleStore>,
    ) -> Result<BuildJob> {
        self.resume_build(id, modules, None).await
    }

    pub async fn resume_build(
        self: &Arc<Self>,
        id: &str,
        modules: Arc<ModuleStore>,
        approval: Option<String>,
    ) -> Result<BuildJob> {
        // Claim the job before yielding: another client cannot recover it
        // twice or clear its workshop while the installation is in progress.
        let job = {
            let mut jobs = self.jobs.write().expect("build jobs lock");
            let job = jobs
                .get_mut(id)
                .filter(|job| is_build_job(job))
                .context("build job not found")?;
            if is_active_job(job) {
                anyhow::bail!("this build session is still running");
            }
            if job.installed || job.status == "succeeded" {
                anyhow::bail!("this build result was already installed");
            }
            if job.status == "review" && approval.is_none() {
                anyhow::bail!("review and approve this build before installing");
            }
            if approval.is_some() && (job.status != "review" || !job.progress.review) {
                anyhow::bail!("this build is not awaiting review");
            }
            job.progress.issue.clear();
            job.progress.changes = None;
            job.progress.phase = "validate".into();
            job.status = "running".into();
            job.error = None;
            job.finished_at = None;
            job.clone()
        };
        self.persist(&job);
        // A disconnected HTTP client must not cancel a sidecar restart.
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            let recovered = approval.is_none() || job.recovered;
            manager
                .complete_build(&job, &modules, recovered, approval.as_deref())
                .await
        })
        .await?
    }

    fn fail_job(&self, id: &str, error: &anyhow::Error) {
        self.update(id, |job| {
            job.status = "failed".into();
            if job.progress.issue.is_empty() {
                job.progress.issue.clone_from(&job.progress.phase);
            }
            job.error = Some(format!("{error:#}"));
            job.finished_at = Some(util::now_iso());
        });
    }

    async fn finish_build(
        &self,
        job: &BuildJob,
        modules: &ModuleStore,
        recovered: bool,
    ) -> Result<BuildJob> {
        self.complete_build(job, modules, recovered, None).await
    }

    async fn complete_build(
        &self,
        job: &BuildJob,
        modules: &ModuleStore,
        recovered: bool,
        approval: Option<&str>,
    ) -> Result<BuildJob> {
        self.update(&job.id, |j| j.progress.phase = "validate".into());
        match self.install_result(job, modules, recovered, approval).await {
            Err(error) => {
                self.fail_job(&job.id, &error);
                // Installation committed before the sidecar failed. Return
                // its recorded result to both recovery and review callers.
                if let Some(result) = self.get(&job.id).filter(|j| j.installed) {
                    return Ok(result);
                }
                return Err(error);
            }
            Ok(installed) => self.update(&job.id, |job| {
                job.status = if installed { "succeeded" } else { "review" }.into();
                job.progress.phase.clone_from(&job.status);
                job.recovered = recovered;
                job.error = None;
                job.finished_at = Some(util::now_iso());
            }),
        }
        self.get(&job.id)
            .context("build job disappeared after installation")
    }

    fn workshop(&self, job: &BuildJob) -> Result<PathBuf> {
        let workspace = Path::new(&job.workspace);
        if workspace.parent() != Some(self.paths.workshop_dir.join("jobs").as_path())
            || workspace.file_name() != Some(job.id.as_ref())
            || !std::fs::symlink_metadata(workspace).is_ok_and(|m| m.is_dir())
        {
            anyhow::bail!("the workshop copy for this build session is missing");
        }
        Ok(workspace.to_owned())
    }

    fn stage_workshop(&self, job: &BuildJob) -> Result<tempfile::TempDir> {
        let workspace = self.workshop(job)?;
        // Pin the tree being validated. Never import agent-created Git history
        // (including legacy work orders) or modify the retained workshop.
        let stage = tempfile::tempdir_in(&self.paths.workshop_dir)?;
        copy_editable_tree_inner(&workspace, stage.path(), &workspace)?;
        Ok(stage)
    }

    pub fn changes(&self, id: &str, modules: &ModuleStore) -> Result<Value> {
        let job = self
            .get(id)
            .filter(is_build_job)
            .context("build job not found")?;
        if is_active_job(&job) || job.installed || job.status == "succeeded" {
            anyhow::bail!("only uninstalled, inactive workshops can be compared");
        }
        let stage = self.stage_workshop(&job)?;
        let manifest = Manifest::load(stage.path()).ok();
        let installed = job.module_id.as_deref().and_then(|id| modules.get(id));
        let before = installed.as_ref().map(|m| m.root.as_path());
        let files = snapshot(stage.path())?;
        Ok(serde_json::json!({
            "digest": review::fingerprint(&files)?,
            "manifest": manifest.map(|m| m.summary()),
            "comparison": compare(before, &files, true)?,
            "previous_permissions": installed.map(|m| m.manifest.permissions.clone()).unwrap_or_default(),
        }))
    }

    async fn install_result(
        &self,
        job: &BuildJob,
        modules: &ModuleStore,
        recovered: bool,
        approval: Option<&str>,
    ) -> Result<bool> {
        let stage = self.stage_workshop(job)?;
        let source = stage.path();
        let manifest =
            Manifest::load(source).context("the workshop copy does not contain a valid module")?;
        let id = &manifest.id;
        if job.kind == "edit" && job.module_id.as_ref() != Some(id) {
            anyhow::bail!(
                "the workshop ID `{id}` does not match the original module; restore its ID before recovery"
            );
        }
        check_work_order(source, &job.prompt)?;
        let files = snapshot(source)?;
        if let Some(expected) = approval
            && review::fingerprint(&files)? != expected
        {
            self.update(&job.id, |job| job.progress.issue = "review_changed".into());
            anyhow::bail!(
                "The workshop changed after review. Validate again to review the latest files."
            );
        }
        self.update(&job.id, |job| {
            job.module_id = Some(id.clone());
            job.progress.name.clone_from(&manifest.name);
        });
        // Serialize managed installs before checking for conflicts so racing
        // jobs report the same actionable issue as a stale review.
        let reviewing = job.progress.review && approval.is_none();
        let _installation = if reviewing {
            None
        } else {
            Some(self.installation.lock().await)
        };
        let installed = modules.get(id);
        let before = installed.as_ref().map(|m| m.root.as_path());
        let edit_base = if job.kind == "edit" {
            let Some(base) = job.base_digest.as_deref() else {
                self.update(&job.id, |job| job.progress.issue = "source_changed".into());
                anyhow::bail!(
                    "this older edit has no base digest; compare the workshop with a fresh edit"
                );
            };
            if before.map(digest_tree).transpose()?.as_deref() != Some(base) {
                self.update(&job.id, |job| job.progress.issue = "source_changed".into());
                anyhow::bail!(
                    "module `{id}` changed or was removed during the edit; compare the retained workshop"
                );
            }
            Some(base)
        } else {
            if installed.is_some() {
                self.update(&job.id, |job| job.progress.issue = "id_taken".into());
                anyhow::bail!("module `{id}` already exists; choose a new ID");
            }
            None
        };
        let summary = compare(before, &files, false)?;
        self.update(&job.id, |job| job.progress.changes = Some(summary));
        if reviewing {
            return Ok(false);
        }
        self.update(&job.id, |job| job.progress.phase = "install".into());

        // The store owns Git history, quiesces the sidecar under the same
        // lock as the digest check, and restores service on rollback.
        modules.attach_sidecars(&self.sidecars);
        let was_running = job.kind == "edit" && self.sidecars.is_running(id);
        if let Some(base) = edit_base {
            modules.install_edit_if_unchanged(source, base)
        } else {
            modules.install_new_from_path(source)
        }
        .context("could not install the module; workshop retained for comparison")?;
        self.mark_installed(&job.id, recovered);
        if let Some(module) = modules.get(id)
            && module.state.enabled
            && (was_running || module.grants("backend"))
            && let Err(error) = self.sidecars.start(&module).await
        {
            self.sidecars.record_failure(id, error.to_string());
            anyhow::bail!("Installed · needs attention: sidecar restart failed: {error:#}");
        }
        Ok(true)
    }

    fn mark_installed(&self, id: &str, recovered: bool) {
        self.update(id, |job| {
            job.installed = true;
            job.recovered = recovered;
            job.progress.phase = "backend".into();
        });
    }

    fn check_can_start(&self) -> Result<()> {
        if self
            .agent
            .read()
            .expect("agent config lock")
            .command
            .trim()
            .is_empty()
        {
            anyhow::bail!("Choose a coding agent in Settings → Agents on this machine first.");
        }
        Ok(())
    }

    fn evictions(
        jobs: &HashMap<String, BuildJob>,
        reserve: usize,
        keep: Option<&str>,
    ) -> Vec<String> {
        let remove = (jobs.len() + reserve).saturating_sub(MAX_JOBS);
        if remove == 0 {
            return Vec::new();
        }
        let mut finished = jobs
            .iter()
            .filter(|(_, job)| can_prune(job) && keep != Some(job.id.as_str()))
            .map(|(id, job)| (job.started_at.clone(), id.clone()))
            .collect::<Vec<_>>();
        finished.sort();
        finished
            .into_iter()
            .take(remove)
            .map(|(_, id)| id)
            .collect()
    }

    fn evict(&self, jobs: &mut HashMap<String, BuildJob>, id: &str) {
        let Some(job) = jobs.remove(id) else { return };
        if is_build_job(&job) {
            self.remove_job_files(&job);
        } else {
            // A general agent may be working in a user-owned project.
            let _ = std::fs::remove_file(self.jobs_dir.join(format!("{id}.json")));
        }
    }

    fn register(&self, job: &BuildJob, parent: Option<&str>) -> Result<()> {
        // Check and claim a slot under the same lock across all three job kinds.
        let mut jobs = self.jobs.write().expect("build jobs lock");
        if jobs.values().filter(|j| is_active_job(j)).count() >= MAX_ACTIVE_JOBS {
            anyhow::bail!("too many agent jobs are already active (maximum {MAX_ACTIVE_JOBS})");
        }
        let evictions = Self::evictions(&jobs, 1, parent);
        if jobs.len() - evictions.len() >= MAX_JOBS {
            anyhow::bail!(
                "Build history is full ({MAX_JOBS} sessions). Finish a review, recover an interrupted workshop or discard a session to free a slot."
            );
        }
        write_job(&self.jobs_dir.join(format!("{}.json", job.id)), job)?;
        for id in evictions {
            self.evict(&mut jobs, &id);
        }
        jobs.insert(job.id.clone(), job.clone());
        Ok(())
    }

    fn persist(&self, job: &BuildJob) {
        let path = self.jobs_dir.join(format!("{}.json", job.id));
        if let Err(error) = write_job(&path, job) {
            warn!(job = %job.id, %error, "could not persist agent job");
        }
    }

    pub fn start(self: &Arc<Self>, modules: Arc<ModuleStore>, prompt: String) -> Result<BuildJob> {
        self.start_module(modules, None, prompt, false, None)
    }

    pub fn start_edit(
        self: &Arc<Self>,
        modules: Arc<ModuleStore>,
        module_id: String,
        prompt: String,
    ) -> Result<BuildJob> {
        self.start_module(modules, Some(module_id), prompt, false, None)
    }

    #[cfg(test)]
    fn prepare_module(
        &self,
        modules: &ModuleStore,
        module_id: Option<String>,
        prompt: String,
    ) -> Result<BuildJob> {
        self.prepare_workshop(modules, module_id, prompt, false, None)
    }

    fn prepare_workshop(
        &self,
        modules: &ModuleStore,
        module_id: Option<String>,
        prompt: String,
        review: bool,
        from: Option<&str>,
    ) -> Result<BuildJob> {
        if prompt.trim().is_empty() {
            anyhow::bail!("describe the module or modification you want");
        }
        self.check_can_start()?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let workspace = self.paths.workshop_dir.join("jobs").join(&id);
        let base_digest = if let Some(previous) = from {
            let original = self
                .get(previous)
                .filter(is_build_job)
                .context("build job not found")?;
            if original.installed
                || (original.progress.review && !review)
                || !matches!(
                    original.status.as_str(),
                    "failed" | "interrupted" | "review"
                )
                || (original.kind == "edit") != module_id.is_some()
                || (original.kind == "edit"
                    && (original.module_id != module_id || original.base_digest.is_none()))
            {
                anyhow::bail!("cannot reuse this workshop for the selected target");
            }
            let source = self.workshop(&original)?;
            if let Err(error) = copy_editable_tree(&source, &workspace)
                .and_then(|_| check_work_order(&workspace, &original.prompt))
            {
                let _ = std::fs::remove_dir_all(&workspace);
                return Err(error);
            }
            original.base_digest
        } else if let Some(module_id) = &module_id {
            let installed = modules
                .get(module_id)
                .with_context(|| format!("module {module_id} is not installed"))?;
            let base = digest_tree(&installed.root)?;
            copy_editable_tree(&installed.root, &workspace)?;
            if digest_tree(&workspace)? != base {
                let _ = std::fs::remove_dir_all(&workspace);
                anyhow::bail!(
                    "could not take a consistent snapshot of `{module_id}`; check for symlinks or concurrent changes and retry"
                );
            }
            Some(base)
        } else {
            std::fs::create_dir_all(&workspace)?;
            None
        };
        // Do not checkpoint legacy generated task files into a fresh repo.
        if let Err(error) = check_work_order(&workspace, &prompt) {
            let _ = std::fs::remove_dir_all(&workspace);
            return Err(error);
        }
        let _ = util::init_git_repo(&workspace);
        let job = BuildJob {
            id: id.clone(),
            prompt,
            agent_owner: None,
            theme: None,
            status: "queued".into(),
            error: None,
            kind: if module_id.is_some() {
                "edit"
            } else {
                "module"
            }
            .into(),
            progress: BuildProgress {
                phase: "queued".into(),
                agent: self.agent_snapshot().effective_preset(),
                review,
                ..Default::default()
            },
            module_id,
            base_digest,
            installed: false,
            workspace: workspace.to_string_lossy().to_string(),
            started_at: util::now_iso(),
            finished_at: None,
            session_id: None,
            recovered: false,
        };
        // The private history record is the work order. It is a sibling of
        // jobs/, never part of a checkout or an exported package.
        if let Err(error) = self.register(&job, from) {
            let _ = std::fs::remove_dir_all(&workspace);
            return Err(error);
        }
        Ok(job)
    }

    pub fn start_module(
        self: &Arc<Self>,
        modules: Arc<ModuleStore>,
        module_id: Option<String>,
        prompt: String,
        review: bool,
        from: Option<&str>,
    ) -> Result<BuildJob> {
        let job = self.prepare_workshop(&modules, module_id, prompt, review, from)?;
        let manager = Arc::clone(self);
        let task = job.clone();
        tokio::spawn(async move {
            manager.update(&task.id, |job| {
                job.status = "running".into();
                job.progress.phase = "agent".into();
            });
            let prompt = module_prompt(task.module_id.as_deref(), &task.prompt);
            if let Err(error) = manager
                .clone()
                .execute_agent(
                    task.id.clone(),
                    manager.agent_snapshot(),
                    prompt,
                    task.workspace.clone().into(),
                )
                .await
            {
                manager.fail_job(&task.id, &error);
                return;
            }
            let _ = manager.finish_build(&task, &modules, false).await;
        });
        Ok(job)
    }

    pub fn start_theme(
        self: &Arc<Self>,
        request: ThemeJobRequest,
        select: impl FnOnce(&str) -> ThemeSelection + Send + 'static,
    ) -> Result<BuildJob> {
        if request.prompt.trim().is_empty() {
            anyhow::bail!("describe the theme you want");
        }
        self.check_can_start()?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let workspace = self.paths.workshop_dir.join("jobs").join(&id);
        std::fs::create_dir_all(&workspace)?;
        std::fs::write(workspace.join("base.css"), &request.base_css)?;
        std::fs::write(workspace.join("THEME.md"), include_str!("../docs/THEME.md"))?;
        std::fs::write(workspace.join("AGENTS.md"), theme_guidance())?;
        std::fs::write(
            workspace.join("TASK.md"),
            format!(
                "# Theme request\n\nBase theme: `{}`\n\n{}\n\nCreate `theme.css` and `theme.json` in this directory. This is a new standalone theme for the picker, not an override.\n",
                request.base_theme,
                request.prompt.trim()
            ),
        )?;
        let job = BuildJob {
            agent_owner: None,
            id: id.clone(),
            prompt: request.prompt.clone(),
            base_digest: None,
            installed: false,
            status: "queued".into(),
            error: None,
            module_id: None,
            workspace: workspace.to_string_lossy().to_string(),
            kind: "theme".into(),
            theme: Some(ThemeJob {
                id: request.theme_id.clone(),
                selection: None,
            }),
            progress: Default::default(),
            started_at: util::now_iso(),
            finished_at: None,
            session_id: None,
            recovered: false,
        };
        if let Err(error) = self.register(&job, None) {
            let _ = std::fs::remove_dir_all(&workspace);
            return Err(error);
        }
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            let runner = Arc::clone(&manager);
            if let Err(error) = runner
                .run_theme(id.clone(), workspace, request, select)
                .await
            {
                manager.update(&id, |job| {
                    job.status = "failed".into();
                    job.error = Some(format!("{error:#}"));
                    job.finished_at = Some(util::now_iso());
                });
            }
        });
        Ok(job)
    }

    pub(crate) fn start_agent(
        self: &Arc<Self>,
        prompt: String,
        root: String,
        owner: uuid::Uuid,
    ) -> Result<BuildJob> {
        if prompt.trim().is_empty() {
            anyhow::bail!("describe what the agent should do");
        }
        self.check_can_start()?;
        let root = std::path::PathBuf::from(shellexpand_home(&root));
        let root = root.canonicalize().context("agent root does not exist")?;
        if !root.is_dir() {
            anyhow::bail!("agent root is not a directory");
        }
        if root == std::path::Path::new("/") {
            anyhow::bail!("refusing to run the agent at the filesystem root");
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        let job = BuildJob {
            agent_owner: Some(owner),
            id: id.clone(),
            prompt: prompt.clone(),
            base_digest: None,
            installed: false,
            status: "queued".into(),
            error: None,
            module_id: None,
            workspace: root.to_string_lossy().to_string(),
            kind: "agent".into(),
            theme: None,
            progress: Default::default(),
            started_at: util::now_iso(),
            finished_at: None,
            session_id: None,
            recovered: false,
        };
        self.register(&job, None)?;
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            let runner = Arc::clone(&manager);
            if let Err(error) = runner.run_agent(id.clone(), root, prompt).await {
                manager.update(&id, |job| {
                    job.status = "failed".into();
                    job.error = Some(format!("{error:#}"));
                    job.finished_at = Some(util::now_iso());
                });
            }
        });
        Ok(job)
    }

    async fn run_agent(
        self: Arc<Self>,
        id: String,
        root: std::path::PathBuf,
        prompt: String,
    ) -> Result<()> {
        self.update(&id, |job| {
            job.status = "running".into();
        });
        let agent = self.agent_snapshot();
        self.clone()
            .execute_agent(id.clone(), agent, prompt, root)
            .await?;
        self.update(&id, |job| {
            job.status = "succeeded".into();
            job.finished_at = Some(util::now_iso());
        });
        Ok(())
    }

    async fn run_theme(
        self: Arc<Self>,
        id: String,
        workspace: PathBuf,
        request: ThemeJobRequest,
        select: impl FnOnce(&str) -> ThemeSelection,
    ) -> Result<()> {
        self.update(&id, |job| {
            job.status = "running".into();
        });
        let agent = self.agent_snapshot();
        let theme_prompt = format!(
            "Create a new standalone Orqella dashboard theme based on `{}` for this request:\n\n{}\n\nRead AGENTS.md, THEME.md, and base.css. Write `theme.css` with the complete token set and `theme.json` with the theme name, description, and color_scheme. Do not modify anything outside this directory.",
            request.base_theme, request.prompt
        );
        self.clone()
            .execute_agent(id.clone(), agent, theme_prompt, workspace.clone())
            .await?;
        let generated = std::fs::read_to_string(workspace.join("theme.css"))
            .context("agent finished, but did not create theme.css")?;
        let css = validate_generated_theme(&generated)?;
        let meta = std::fs::read_to_string(workspace.join("theme.json"))
            .ok()
            .and_then(|raw| serde_json::from_str::<GeneratedThemeMeta>(&raw).ok())
            .unwrap_or_default();
        let name = clean_theme_text(&meta.name, &request.fallback_name, 48);
        let description = clean_theme_text(&meta.description, &request.fallback_description, 200);
        let requested_scheme = meta.color_scheme.trim().to_ascii_lowercase();
        let color_scheme = match requested_scheme.as_str() {
            "light" => "light",
            "dark" => "dark",
            _ => request.base_scheme.as_str(),
        };
        theme::install_custom(
            &self.paths.config_dir,
            &request.theme_id,
            &name,
            &description,
            color_scheme,
            &css,
        )?;
        // Publication succeeded even if another client changed the selection
        // or the subsequent config write failed. Never rerun the agent for it.
        let selection = select(&request.theme_id);
        self.update(&id, |job| {
            if let Some(theme) = &mut job.theme {
                theme.selection = Some(selection);
            }
            job.status = "succeeded".into();
            job.finished_at = Some(util::now_iso());
        });
        Ok(())
    }

    /// Run the configured harness in the job workspace and watch its output
    /// for a conversation id. `timeout_secs = 0` leaves the agent running
    /// until it exits; a positive value stops the whole process group.
    async fn execute_agent(
        self: Arc<Self>,
        id: String,
        agent: AgentConfig,
        prompt: String,
        workspace: PathBuf,
    ) -> Result<std::process::ExitStatus> {
        // Soft hardening only: the harness uses the user's existing config and
        // credentials. A real filesystem boundary requires an OS sandbox; a
        // fake HOME alone does not stop absolute-path reads.
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let mut command = Command::new(&agent.command);
        command
            .args(prompt_args(&agent, &prompt))
            // The agent is a code-execution boundary of its own. Do not leak the
            // daemon's environment (cloud keys, SSH agent sockets, service
            // credentials) into a harness that may be prompt-injected.
            .env_clear()
            .env(
                "PATH",
                std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into()),
            )
            .env("LANG", "C.UTF-8")
            .env("TMPDIR", std::env::temp_dir())
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .envs(agent.resolved_env())
            .current_dir(&workspace)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        for key in [
            "SystemRoot",
            "WINDIR",
            "SystemDrive",
            "COMSPEC",
            "PATHEXT",
            "ProgramData",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "CommonProgramFiles",
            "NUMBER_OF_PROCESSORS",
            "PROCESSOR_ARCHITECTURE",
        ] {
            if let Ok(value) = std::env::var(key) {
                command.env(key, value);
            }
        }
        #[cfg(not(windows))]
        for key in [
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "XDG_CACHE_HOME",
        ] {
            if let Ok(value) = std::env::var(key) {
                command.env(key, value);
            }
        }
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        {
            command.creation_flags(0x00000008 | 0x00000200);
        }
        let mut child = command
            .spawn()
            .with_context(|| format!("could not start agent command `{}`", agent.command))?;
        if let Some(pid) = child.id() {
            self.processes
                .write()
                .expect("agent processes lock")
                .insert(id.clone(), pid);
        }
        let _process_entry = ProcessEntry {
            manager: Arc::clone(&self),
            id: id.clone(),
        };
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let watch_out = Arc::clone(&self);
        let watch_out_id = id.clone();
        let stdout_task = tokio::spawn(async move {
            if let Some(stdout) = stdout {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    watch_out.observe_output(&watch_out_id, &line);
                }
            }
        });
        let watch_err = Arc::clone(&self);
        let watch_err_id = id.clone();
        let stderr_task = tokio::spawn(async move {
            if let Some(stderr) = stderr {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    watch_err.observe_output(&watch_err_id, &line);
                }
            }
        });
        let status = match timeout_after(agent.timeout_secs) {
            None => child.wait().await.context("agent process failed")?,
            Some(timeout) => match tokio::time::timeout(timeout, child.wait()).await {
                Ok(status) => status.context("agent process failed")?,
                Err(_) => {
                    terminate_tree(&mut child).await;
                    let _ = child.wait().await;
                    // Do not wait forever for readers held open by a
                    // grandchild that escaped the process group.
                    stdout_task.abort();
                    stderr_task.abort();
                    anyhow::bail!(
                        "agent timed out after {} seconds; the harness session may still be running",
                        timeout.as_secs()
                    );
                }
            },
        };
        // A harness can exit while a detached child keeps the pipe open. Bound
        // the drain so the job cannot hang after the agent has finished.
        let mut stdout_task = stdout_task;
        let mut stderr_task = stderr_task;
        for task in [&mut stdout_task, &mut stderr_task] {
            if tokio::time::timeout(Duration::from_secs(5), &mut *task)
                .await
                .is_err()
            {
                task.abort();
                warn!(job = %id, "agent output pipe stayed open after the agent exited");
            }
        }
        if !status.success() {
            anyhow::bail!("agent exited with {status}");
        }
        Ok(status)
    }

    pub async fn wait_for_session(&self, id: &str, wait: std::time::Duration) -> Option<BuildJob> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let job = self.get(id)?;
            if job.session_id.is_some()
                || matches!(job.status.as_str(), "failed" | "succeeded" | "interrupted")
                || tokio::time::Instant::now() >= deadline
            {
                return Some(job);
            }
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
    }

    fn update(&self, id: &str, change: impl FnOnce(&mut BuildJob)) {
        let mut jobs = self.jobs.write().expect("build jobs lock");
        if let Some(job) = jobs.get_mut(id) {
            change(job);
            self.persist(job);
        }
    }

    fn observe_output(&self, id: &str, line: &str) {
        let Some(session) = session_id_from_line(line) else {
            return;
        };
        let mut jobs = self.jobs.write().expect("build jobs lock");
        if let Some(job) = jobs.get_mut(id)
            && job.session_id.as_deref() != Some(session.as_str())
        {
            job.session_id = Some(session);
            self.persist(job);
        }
    }
}

fn copy_editable_tree(src: &Path, dst: &Path) -> Result<()> {
    if dst.exists() {
        std::fs::remove_dir_all(dst)?;
    }
    std::fs::create_dir_all(dst)?;
    copy_editable_tree_inner(src, dst, src)
}

fn skip_editable(name: &std::ffi::OsStr, at_root: bool) -> bool {
    let name = name.to_string_lossy();
    (at_root
        && (name.eq_ignore_ascii_case("data")
            || matches!(
                name.as_ref(),
                ".config" | ".cache" | ".local" | "sidecar.log"
            )))
        || matches!(
            name.as_ref(),
            ".git" | "target" | "node_modules" | ".venv" | "__pycache__"
        )
}

fn copy_editable_tree_inner(src: &Path, dst: &Path, root: &Path) -> Result<()> {
    let at_root = src == root;
    for entry in std::fs::read_dir(src)
        .with_context(|| format!("could not read module source {}", src.display()))?
    {
        let entry = entry?;
        let name = entry.file_name();
        if skip_editable(&name, at_root) {
            continue;
        }
        let target = dst.join(name);
        if entry.file_type()?.is_dir() {
            std::fs::create_dir_all(&target)?;
            copy_editable_tree_inner(&entry.path(), &target, root)?;
        } else if entry.file_type()?.is_file() {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn shellexpand_home(value: &str) -> String {
    if let Some(rest) = value.strip_prefix("~/") {
        return dirs::home_dir()
            .map(|home| home.join(rest).to_string_lossy().to_string())
            .unwrap_or_else(|| value.to_string());
    }
    value.to_string()
}

fn session_id_from_line(line: &str) -> Option<String> {
    let value: Value = serde_json::from_str(line).ok()?;
    for key in ["sessionID", "session_id", "thread_id", "conversation_id"] {
        if let Some(id) = value.get(key).and_then(Value::as_str)
            && !id.trim().is_empty()
        {
            return Some(id.trim().to_string());
        }
    }
    value
        .get("session")
        .and_then(|session| session.get("id"))
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .map(|id| id.trim().to_string())
}

fn timeout_after(seconds: u64) -> Option<Duration> {
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

fn write_job(path: &Path, job: &BuildJob) -> Result<()> {
    let mut record = serde_json::to_value(job)?;
    if let Some(owner) = job.agent_owner {
        record["agent_owner"] = serde_json::json!(owner);
    }
    util::write_atomic(path, &serde_json::to_vec_pretty(&record)?)
}

fn load_jobs(dir: &Path) -> HashMap<String, BuildJob> {
    let mut jobs = HashMap::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return jobs,
    };
    for entry in entries.flatten() {
        if entry.path().extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(data) = std::fs::read(entry.path()) else {
            continue;
        };
        let Ok(mut job) = serde_json::from_slice::<BuildJob>(&data) else {
            continue;
        };
        let had_log = serde_json::from_slice::<Value>(&data)
            .ok()
            .and_then(|value| value.get("log").cloned())
            .is_some();
        let was_active = is_active_job(&job);
        // Older releases rewrote interrupted jobs as failed at startup. Keep
        // them distinct so the shell can offer a recovery action instead of
        // reporting a success as a failure.
        let restart_message = matches!(job.status.as_str(), "failed" | "interrupted")
            && job
                .error
                .as_deref()
                .is_some_and(|error| error.starts_with(RESTART_INTERRUPTED_PREFIX));
        let repair_interruption = restart_message
            && (job.status == "failed" || job.error.as_ref() != Some(&interrupted_message(&job)));
        if was_active && job.installed {
            job.status = "failed".into();
            job.error = Some("Installed · needs attention: Orqella restarted before sidecar startup was confirmed. Check the module and its log.".into());
            job.finished_at = Some(util::now_iso());
        } else if was_active || repair_interruption {
            job.status = "interrupted".into();
            job.error = Some(interrupted_message(&job));
            if job.finished_at.is_none() {
                job.finished_at = Some(util::now_iso());
            }
        }
        jobs.insert(job.id.clone(), job.clone());
        // Rewrite old job files so agent output is not retained on disk.
        if was_active || repair_interruption || had_log {
            let _ = write_job(&entry.path(), &job);
        }
    }
    jobs
}

struct ProcessEntry {
    manager: Arc<BuildManager>,
    id: String,
}

impl Drop for ProcessEntry {
    fn drop(&mut self) {
        self.manager
            .processes
            .write()
            .expect("agent processes lock")
            .remove(&self.id);
    }
}

#[cfg(unix)]
fn terminate_pid(pid: u32) {
    unsafe {
        libc::killpg(pid as libc::pid_t, libc::SIGKILL);
    }
}

#[cfg(windows)]
fn terminate_pid(pid: u32) {
    let _ = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(unix)]
async fn terminate_tree(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        // The agent was started as its own process-group leader, so this
        // reaches its tool subprocesses too.
        terminate_pid(pid);
    }
    let _ = child.start_kill();
}

#[cfg(windows)]
async fn terminate_tree(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        terminate_pid(pid);
    }
    let _ = child.kill().await;
}

fn module_prompt(module_id: Option<&str>, prompt: &str) -> String {
    let task = match module_id {
        Some(id) => format!("Edit the existing Orqella dashboard module. Keep its ID `{id}`."),
        None => "Build a new Orqella dashboard module with an unused ID.".into(),
    };
    let guide = include_str!("../docs/MODULE_AGENT.md")
        .split("## Standalone authoring only")
        .next()
        .unwrap_or_default();
    format!("Managed job: {task}\n\n{guide}\nPrivate user request:\n\n{prompt}")
}

// Older daemons wrote a work order into the checkout. Keep legitimate
// project-owned TASK.md files, but fail closed on a private or generated one.
fn check_work_order(root: &Path, prompt: &str) -> Result<()> {
    let path = root.join("TASK.md");
    if path.is_file() {
        let text = std::fs::read_to_string(path)?.replace("\r\n", "\n");
        if text.lines().any(|line| line.trim() == prompt.trim())
            || text.contains(&format!("\n\n{}\n\n", prompt.trim()))
            || crate::modules::package::legacy_request(&text)
        {
            anyhow::bail!(
                "TASK.md may contain a private work order. Inspect the file and remove private instructions before continuing."
            );
        }
    }
    Ok(())
}

fn theme_guidance() -> &'static str {
    r#"# Orqella theme task

Create a complete, standalone Orqella dashboard theme in this directory.

- Read `base.css` for the current theme and `THEME.md` for the token contract.
- Write `theme.css` as a complete theme, not a partial override. Start from `base.css` and keep every token definition, replacing values to match the request.
- Write `theme.json` with this shape:
  `{ "name": "Theme name", "description": "One sentence.", "color_scheme": "dark" }`
  Use `light` or `dark` for `color_scheme`.
- Keep the interface usable: readable text contrast, visible focus rings, and clear hover, active, warning, and error states.
- Use only CSS. Do not use `@import`, `@font-face`, `url()`, JavaScript, or remote assets.
- Do not modify anything outside this directory.
- The theme must be non-empty, stay under 256 KiB, contain a `:root` rule, and define the core tokens shown in `base.css`.
"#
}

#[derive(Debug, Default, Deserialize)]
struct GeneratedThemeMeta {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    color_scheme: String,
}

fn clean_theme_text(value: &str, fallback: &str, max_chars: usize) -> String {
    let value = if value.trim().is_empty() {
        fallback
    } else {
        value
    };
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

fn validate_generated_theme(raw: &str) -> Result<String> {
    const MAX_THEME_BYTES: usize = 256 * 1024;
    const REQUIRED_TOKENS: &[&str] = &[
        "--bg",
        "--panel",
        "--line",
        "--ink",
        "--muted",
        "--mint",
        "--radius",
        "--font-sans",
        "--font-mono",
        "--shadow",
    ];
    let css = raw.trim();
    if css.is_empty() {
        anyhow::bail!("generated theme.css is empty");
    }
    if css.len() > MAX_THEME_BYTES {
        anyhow::bail!("generated theme.css is larger than 256 KiB");
    }
    if css.as_bytes().contains(&0) {
        anyhow::bail!("generated theme.css contains binary data");
    }
    let lower = css.to_ascii_lowercase();
    if !lower.contains(":root") {
        anyhow::bail!("generated theme.css has no :root rule");
    }
    for token in REQUIRED_TOKENS {
        if !lower.contains(token) {
            anyhow::bail!("generated theme.css is missing the {token} token");
        }
    }
    for forbidden in ["@import", "@font-face", "url("] {
        if lower.contains(forbidden) {
            anyhow::bail!("generated theme.css contains unsupported {forbidden}");
        }
    }
    Ok(css.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_is_appended_by_default() {
        let agent = AgentConfig {
            args: vec!["-p".into(), "--output-format".into(), "text".into()],
            ..AgentConfig::default()
        };
        assert_eq!(
            prompt_args(&agent, "hello"),
            vec!["-p", "--output-format", "text", "hello"]
        );
    }

    #[test]
    fn parses_session_ids_from_agent_events() {
        assert_eq!(
            session_id_from_line(r#"{"type":"step_start","sessionID":"ses_123"}"#),
            Some("ses_123".to_string())
        );
        assert_eq!(
            session_id_from_line(r#"{"thread_id":"thread-123"}"#),
            Some("thread-123".to_string())
        );
        assert_eq!(session_id_from_line("plain log line"), None);
    }

    #[test]
    fn prompt_placeholder_is_substituted() {
        let agent = AgentConfig {
            args: vec!["--prompt".into(), "{prompt}".into(), "--json".into()],
            ..AgentConfig::default()
        };
        assert_eq!(
            prompt_args(&agent, "hello"),
            vec!["--prompt", "hello", "--json"]
        );
    }

    #[test]
    fn managed_jobs_only_receive_managed_authoring_instructions() {
        for id in [None, Some("com.example.demo")] {
            let prompt = module_prompt(id, "private request");
            assert!(prompt.ends_with("private request"));
            assert!(prompt.contains("orqella module check ."));
            assert!(prompt.contains("Do not commit, install"));
            assert!(!prompt.contains("orqella module dev ."));
            assert!(!prompt.contains("orqella module install ."));
            if let Some(id) = id {
                assert!(prompt.contains(id));
            }
        }
    }

    #[test]
    fn zero_timeout_means_no_timeout() {
        assert_eq!(timeout_after(0), None);
        assert_eq!(timeout_after(900), Some(Duration::from_secs(900)));
    }

    #[test]
    fn loads_persisted_jobs_and_marks_interrupted_work_interrupted() {
        let dir = tempfile::tempdir().expect("temp dir");
        let running = BuildJob {
            agent_owner: None,
            theme: None,
            progress: Default::default(),
            id: "running-job".into(),
            installed: false,
            base_digest: None,
            prompt: "build it".into(),
            status: "running".into(),
            error: None,
            module_id: None,
            workspace: "/tmp/workspace".into(),
            kind: "module".into(),
            started_at: "2026-11-11T20:00:00.000Z".into(),
            finished_at: None,
            session_id: Some("ses_123".into()),
            recovered: false,
        };
        let finished = BuildJob {
            id: "finished-job".into(),
            status: "succeeded".into(),
            error: None,
            finished_at: Some("2026-11-11T20:10:00.000Z".into()),
            ..running.clone()
        };
        let agent = BuildJob {
            id: "agent-job".into(),
            kind: "agent".into(),
            agent_owner: Some(uuid::Uuid::new_v4()),
            status: "interrupted".into(),
            error: Some(interrupted_message(&running)),
            ..running.clone()
        };
        write_job(&dir.path().join("agent-job.json"), &agent).unwrap();
        std::fs::write(
            dir.path().join("running-job.json"),
            serde_json::to_vec(&{
                let mut value = serde_json::to_value(&running).expect("serialize");
                value["log"] = serde_json::json!("legacy agent output");
                value
            })
            .expect("serialize"),
        )
        .expect("write");
        std::fs::write(
            dir.path().join("finished-job.json"),
            serde_json::to_vec(&finished).expect("serialize"),
        )
        .expect("write");
        let jobs = load_jobs(dir.path());
        assert_eq!(jobs.len(), 3);
        let repaired = load_jobs(dir.path());
        let restored_agent = &repaired["agent-job"];
        assert_eq!(restored_agent.agent_owner, agent.agent_owner);
        let message = restored_agent.error.as_deref().unwrap();
        assert!(message.contains("workspace") && !message.contains("Recover result"));
        let restored = jobs.get("running-job").expect("running job");
        assert_eq!(restored.status, "interrupted");
        assert_eq!(restored.session_id.as_deref(), Some("ses_123"));
        assert!(
            restored
                .error
                .as_deref()
                .unwrap_or("")
                .contains("restarted")
        );
        assert!(
            restored
                .error
                .as_deref()
                .unwrap_or("")
                .contains("Recover result")
        );
        let rewritten = std::fs::read(dir.path().join("running-job.json")).expect("read");
        let rewritten: Value = serde_json::from_slice(&rewritten).expect("json");
        assert!(rewritten.get("log").is_none());
        assert_eq!(rewritten["status"], "interrupted");
        assert_eq!(
            jobs.get("finished-job").expect("finished job").status,
            "succeeded"
        );
    }

    #[test]
    fn migrates_legacy_restart_failures_to_interrupted() {
        let dir = tempfile::tempdir().expect("temp dir");
        let job = BuildJob {
            agent_owner: None,
            theme: None,
            id: "legacy-job".into(),
            progress: Default::default(),
            installed: false,
            base_digest: None,
            prompt: "build it".into(),
            status: "failed".into(),
            error: Some(
                "Orqella restarted before this agent job finished; the harness session may still be running"
                    .into(),
            ),
            module_id: None,
            workspace: "/tmp/workspace".into(),
            kind: "module".into(),
            started_at: "2026-11-11T20:00:00.000Z".into(),
            finished_at: Some("2026-11-11T20:10:00.000Z".into()),
            session_id: None,
            recovered: false,
        };
        std::fs::write(
            dir.path().join("legacy-job.json"),
            serde_json::to_vec(&job).expect("serialize"),
        )
        .expect("write");
        let jobs = load_jobs(dir.path());
        let restored = jobs.get("legacy-job").expect("legacy job");
        assert_eq!(restored.status, "interrupted");
        assert!(!restored.recovered);
        assert_eq!(
            restored.finished_at.as_deref(),
            Some("2026-11-11T20:10:00.000Z")
        );
        assert!(
            restored
                .error
                .as_deref()
                .unwrap_or("")
                .contains("Recover result")
        );
    }

    const TEST_ID: &str = "com.example.recovered";
    const REQUEST: &str = "private-work-order-218b7b51";

    fn test_manager(paths: &Paths) -> Arc<BuildManager> {
        let sidecars = Arc::new(SidecarManager::new(
            crate::config::SidecarPolicy::default(),
            paths.data_dir.join("sidecar"),
            paths.logs_dir.clone(),
            paths.data_dir.join("venvs"),
            Vec::new(),
        ));
        Arc::new(BuildManager::new(
            paths.clone(),
            AgentConfig::default(),
            sidecars,
        ))
    }

    fn write_module(workspace: &Path) {
        std::fs::create_dir_all(workspace.join("ui")).unwrap();
        std::fs::write(workspace.join("ui/index.html"), "<html>recovered</html>").unwrap();
        std::fs::write(
            workspace.join("module.toml"),
            r#"schema = 1
id = "com.example.recovered"
name = "Recovered"
version = "0.1.0"
api_version = "1"
description = "Recovered module"
entry = "ui/index.html"
"#,
        )
        .unwrap();
    }

    #[tokio::test]
    async fn skipping_agent_setup_rejects_jobs_before_creating_a_workspace() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path()).unwrap();
        let manager = test_manager(&paths);
        manager.set_agent(crate::config::Config::load_or_create(&paths).unwrap().agent);
        let error = manager
            .start_agent(
                REQUEST.into(),
                root.path().display().to_string(),
                uuid::Uuid::new_v4(),
            )
            .unwrap_err();
        assert!(error.to_string().contains("Settings → Agents"));
        assert!(manager.jobs.read().unwrap().is_empty());
    }

    #[tokio::test]
    async fn review_pins_files_across_restart_and_recovery_and_keeps_history_private() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path()).unwrap();
        let modules = Arc::new(ModuleStore::load(paths.clone()).await.unwrap());
        let manager = test_manager(&paths);
        let job = manager
            .prepare_workshop(&modules, None, REQUEST.into(), true, None)
            .unwrap();
        let tree = Path::new(&job.workspace);
        write_module(tree);
        std::fs::create_dir(tree.join("data")).unwrap();
        std::fs::write(tree.join("data/private"), "runtime state").unwrap();
        let ready = manager.finish_build(&job, &modules, false).await.unwrap();
        assert_eq!(ready.status, "review");
        assert_eq!(manager.clear_finished_builds(), 0);
        assert!(modules.get(TEST_ID).is_none());
        let manager = test_manager(&paths);
        assert!(
            manager
                .recover_build(&job.id, modules.clone())
                .await
                .is_err()
        );
        let review = manager.changes(&job.id, &modules).unwrap();
        assert_eq!(review["comparison"]["added"], 2);
        assert!(!review.to_string().contains("runtime state"));
        assert!(
            !serde_json::to_string(&manager.list())
                .unwrap()
                .contains("<html>")
        );
        std::fs::write(tree.join("ui/index.html"), "changed after review").unwrap();
        assert!(
            manager
                .resume_build(
                    &job.id,
                    modules.clone(),
                    Some(review["digest"].as_str().unwrap().into())
                )
                .await
                .is_err()
        );
        assert!(modules.get(TEST_ID).is_none());
        let ready = manager
            .recover_build(&job.id, modules.clone())
            .await
            .unwrap();
        assert_eq!(ready.status, "review");
        let review = manager.changes(&job.id, &modules).unwrap();
        let installed = manager
            .resume_build(
                &job.id,
                modules.clone(),
                Some(review["digest"].as_str().unwrap().into()),
            )
            .await
            .unwrap();
        assert!(installed.installed);
        let edit = manager
            .prepare_workshop(&modules, Some(TEST_ID.into()), REQUEST.into(), true, None)
            .unwrap();
        std::fs::write(
            Path::new(&edit.workspace).join("ui/index.html"),
            "proposed edit",
        )
        .unwrap();
        manager.finish_build(&edit, &modules, false).await.unwrap();
        let review = manager.changes(&edit.id, &modules).unwrap();
        assert_eq!(review["comparison"]["modified"], 1);
        assert_eq!(
            review["comparison"]["files"][0]["before"],
            "changed after review"
        );
        assert_eq!(review["comparison"]["files"][0]["after"], "proposed edit");
        let page = paths.module_dir(TEST_ID).join("ui/index.html");
        std::fs::write(&page, "concurrent change").unwrap();
        assert!(
            manager
                .resume_build(
                    &edit.id,
                    modules.clone(),
                    Some(review["digest"].as_str().unwrap().into())
                )
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(page).unwrap(), "concurrent change");
        assert_eq!(
            manager.get(&edit.id).unwrap().progress.issue,
            "source_changed"
        );
    }

    #[tokio::test]
    async fn repair_copies_failed_workshop_without_changing_target_or_original() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path()).unwrap();
        let modules = ModuleStore::load(paths.clone()).await.unwrap();
        let manager = test_manager(&paths);
        let job = manager
            .prepare_module(&modules, None, REQUEST.into())
            .unwrap();
        let page = Path::new(&job.workspace).join("unfinished.html");
        std::fs::write(&page, "partial work").unwrap();
        assert!(manager.finish_build(&job, &modules, false).await.is_err());
        assert!(
            manager
                .prepare_workshop(
                    &modules,
                    Some(TEST_ID.into()),
                    REQUEST.into(),
                    false,
                    Some(&job.id)
                )
                .is_err()
        );
        let fix = manager
            .prepare_workshop(&modules, None, "fix validation".into(), true, Some(&job.id))
            .unwrap();
        let copy = Path::new(&fix.workspace).join("unfinished.html");
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "partial work");
        std::fs::write(copy, "changed").unwrap();
        assert_eq!(std::fs::read_to_string(page).unwrap(), "partial work");
    }

    #[tokio::test]
    async fn managed_build_and_edit_keep_requests_out_of_source_history_and_export() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path()).unwrap();
        let manager = test_manager(&paths);
        let modules = ModuleStore::load(paths.clone()).await.unwrap();
        let build = manager
            .prepare_module(&modules, None, REQUEST.into())
            .unwrap();
        let tree = Path::new(&build.workspace);
        assert!(!tree.join("TASK.md").exists());
        assert!(!tree.join("AGENTS.md").exists());
        write_module(tree);
        std::fs::write(tree.join("AGENTS.md"), "Run the local asset checker").unwrap();
        std::fs::write(tree.join("TASK.md"), "Project checklist").unwrap();
        manager.finish_build(&build, &modules, false).await.unwrap();

        let edit = manager
            .prepare_module(&modules, Some(TEST_ID.into()), format!("Edit: {REQUEST}"))
            .unwrap();
        let tree = Path::new(&edit.workspace);
        assert_eq!(
            std::fs::read_to_string(tree.join("AGENTS.md")).unwrap(),
            "Run the local asset checker"
        );
        std::fs::write(tree.join("ui/index.html"), "edited").unwrap();
        manager.finish_build(&edit, &modules, false).await.unwrap();
        let installed = modules.get(TEST_ID).unwrap();
        let bytes = crate::modules::package::export(&installed).unwrap();
        let export = crate::modules::package::import(&bytes).unwrap();
        for dir in [installed.root.as_path(), export.path()] {
            assert_eq!(
                std::fs::read_to_string(dir.join("AGENTS.md")).unwrap(),
                "Run the local asset checker"
            );
            assert_eq!(
                std::fs::read_to_string(dir.join("TASK.md")).unwrap(),
                "Project checklist"
            );
            assert_eq!(
                std::fs::read_to_string(dir.join("ui/index.html")).unwrap(),
                "edited"
            );
        }
        if util::git_available() {
            let history =
                crate::modules::git::run(&installed.root, &["log", "--all", "-p"]).unwrap();
            assert!(history.contains("recovered</html>"));
            assert!(history.contains("+edited"));
            assert!(!history.contains(REQUEST));
        }
        let reloaded = test_manager(&paths);
        assert_eq!(reloaded.get(&build.id).unwrap().prompt, REQUEST);
        assert_eq!(reloaded.get(&edit.id).unwrap().prompt, edit.prompt);
    }

    #[tokio::test]
    async fn recovery_rejects_legacy_request_and_cannot_reinstall_a_completed_result() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path()).unwrap();
        let modules = Arc::new(ModuleStore::load(paths.clone()).await.unwrap());
        let job = test_manager(&paths)
            .prepare_module(&modules, None, REQUEST.into())
            .unwrap();
        let tree = Path::new(&job.workspace);
        write_module(tree);
        std::fs::write(
            tree.join("TASK.md"),
            format!("# Module request\n\n{REQUEST}\n"),
        )
        .unwrap();
        let manager = test_manager(&paths);
        assert_eq!(manager.get(&job.id).unwrap().status, "interrupted");
        assert!(
            manager
                .recover_build(&job.id, modules.clone())
                .await
                .is_err()
        );
        assert!(modules.get(TEST_ID).is_none());
        assert!(tree.join("TASK.md").is_file());
        std::fs::remove_file(tree.join("TASK.md")).unwrap();
        let recovered = manager
            .recover_build(&job.id, modules.clone())
            .await
            .unwrap();
        assert_eq!(recovered.status, "succeeded");
        assert!(recovered.recovered);
        assert!(recovered.installed);
        assert!(modules.get(TEST_ID).is_some());
        modules.remove(TEST_ID).unwrap();
        assert!(
            manager
                .recover_build(&job.id, modules.clone())
                .await
                .is_err()
        );
        assert!(modules.get(TEST_ID).is_none());
    }

    #[tokio::test]
    async fn collision_drift_and_removal_preserve_both_trees_even_after_restart() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path()).unwrap();
        let modules = Arc::new(ModuleStore::load(paths.clone()).await.unwrap());
        let manager = test_manager(&paths);
        let new = manager
            .prepare_module(&modules, None, REQUEST.into())
            .unwrap();
        write_module(Path::new(&new.workspace));
        let existing = root.path().join("existing");
        write_module(&existing);
        modules.install_new_from_path(&existing).unwrap();
        let edit = manager
            .prepare_module(&modules, Some(TEST_ID.into()), REQUEST.into())
            .unwrap();
        let page = paths.module_dir(TEST_ID).join("ui/index.html");
        std::fs::write(&page, "another device").unwrap();
        for job in [&new, &edit] {
            assert!(manager.finish_build(job, &modules, false).await.is_err());
            assert_eq!(std::fs::read_to_string(&page).unwrap(), "another device");
            assert_eq!(manager.get(&job.id).unwrap().status, "failed");
        }
        let manager = test_manager(&paths);
        assert!(manager.get(&edit.id).unwrap().base_digest.is_some());
        for job in [&new, &edit] {
            assert!(
                manager
                    .recover_build(&job.id, modules.clone())
                    .await
                    .is_err()
            );
            assert_eq!(std::fs::read_to_string(&page).unwrap(), "another device");
            assert!(Path::new(&job.workspace).join("module.toml").exists());
        }
        let removed = manager
            .prepare_module(&modules, Some(TEST_ID.into()), REQUEST.into())
            .unwrap();
        modules.remove(TEST_ID).unwrap();
        assert!(
            manager
                .finish_build(&removed, &modules, false)
                .await
                .is_err()
        );
        assert!(
            manager
                .recover_build(&removed.id, modules.clone())
                .await
                .is_err()
        );
        assert!(!page.exists());
    }

    #[tokio::test]
    async fn failed_sidecar_start_is_an_installed_failure_not_a_second_install() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path()).unwrap();
        let modules = Arc::new(ModuleStore::load(paths.clone()).await.unwrap());
        let manager = test_manager(&paths);
        let existing = root.path().join("existing");
        write_module(&existing);
        let manifest = existing.join("module.toml");
        let mut text = std::fs::read_to_string(&manifest).unwrap();
        text.push_str("permissions = [\"backend\"]\n[backend]\nkind = \"sidecar\"\ncommand = [\"unused-test-command\"]\n");
        std::fs::write(manifest, text).unwrap();
        modules.install_new_from_path(&existing).unwrap();
        modules
            .set_permissions(TEST_ID, vec!["backend".into()])
            .unwrap();
        // Fail in home validation, before any process or socket is created.
        let live = paths.module_dir(TEST_ID);
        std::fs::create_dir_all(live.join("data")).unwrap();
        std::fs::write(live.join("data/home"), "not a directory").unwrap();
        let job = manager
            .prepare_module(&modules, Some(TEST_ID.into()), REQUEST.into())
            .unwrap();
        std::fs::write(Path::new(&job.workspace).join("ui/index.html"), "updated").unwrap();
        let manager = test_manager(&paths);
        let failed = manager
            .recover_build(&job.id, modules.clone())
            .await
            .unwrap();
        assert!(failed.installed && failed.recovered);
        assert_eq!(failed.status, "failed");
        assert!(
            failed
                .error
                .unwrap()
                .contains("module home path is not a directory")
        );
        assert_eq!(
            std::fs::read_to_string(live.join("ui/index.html")).unwrap(),
            "updated"
        );
        assert_eq!(manager.sidecars.status(TEST_ID).attempts, 1);
        assert!(
            manager
                .recover_build(&job.id, modules)
                .await
                .unwrap_err()
                .to_string()
                .contains("already installed")
        );
    }

    #[tokio::test]
    async fn recovery_never_guesses_a_missing_base_or_retries_an_unconfirmed_restart() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path()).unwrap();
        let modules = Arc::new(ModuleStore::load(paths.clone()).await.unwrap());
        let manager = test_manager(&paths);
        let existing = root.path().join("existing");
        write_module(&existing);
        modules.install_new_from_path(&existing).unwrap();
        let edit = manager
            .prepare_module(&modules, Some(TEST_ID.into()), REQUEST.into())
            .unwrap();
        manager.update(&edit.id, |job| job.base_digest = None);
        let legacy = test_manager(&paths);
        assert!(
            legacy
                .recover_build(&edit.id, modules.clone())
                .await
                .unwrap_err()
                .to_string()
                .contains("no base digest")
        );

        // Simulate a crash after installation, before the restart returned.
        let pending = manager
            .prepare_module(&modules, Some(TEST_ID.into()), REQUEST.into())
            .unwrap();
        manager.mark_installed(&pending.id, false);
        let reloaded = test_manager(&paths);
        let job = reloaded.get(&pending.id).unwrap();
        assert!(job.installed);
        assert_eq!(job.status, "failed");
        assert!(job.error.unwrap().contains("needs attention"));
        assert!(reloaded.recover_build(&pending.id, modules).await.is_err());
    }

    #[test]
    fn editable_copy_excludes_runtime_and_git_data() {
        let source = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(source.path().join(".git")).unwrap();
        std::fs::create_dir_all(source.path().join("data")).unwrap();
        std::fs::create_dir_all(source.path().join("ui/data")).unwrap();
        std::fs::create_dir_all(source.path().join("target")).unwrap();
        std::fs::create_dir_all(source.path().join("backend/__pycache__")).unwrap();
        std::fs::write(source.path().join(".git/config"), "git").unwrap();
        std::fs::write(source.path().join("data/secret"), "runtime").unwrap();
        std::fs::write(source.path().join("ui/data/presets.json"), "[]").unwrap();
        std::fs::write(source.path().join("target/build"), "build").unwrap();
        std::fs::write(source.path().join("module.toml"), "schema = 1").unwrap();
        let destination = tempfile::tempdir().unwrap();
        copy_editable_tree(source.path(), destination.path()).unwrap();
        assert!(destination.path().join("module.toml").is_file());
        assert!(destination.path().join("ui/data/presets.json").is_file());
        for skipped in [
            ".git/config",
            "data/secret",
            "target/build",
            "backend/__pycache__",
        ] {
            assert!(
                !destination.path().join(skipped).exists(),
                "{skipped} should not be copied"
            );
        }
    }

    const THEME_CSS: &str = r#":root {
        --bg: #101018;
        --panel: #181822;
        --line: #303040;
        --ink: #f0f0f8;
        --muted: #a0a0b0;
        --mint: #88aaff;
        --radius: 8px;
        --font-sans: sans-serif;
        --font-mono: monospace;
        --shadow: 0 0 1px #000;
    }"#;

    #[test]
    fn generated_themes_are_validated() {
        assert_eq!(validate_generated_theme(THEME_CSS).unwrap(), THEME_CSS);
        for invalid in [
            "",
            "body { color: red; }",
            ":root { --bg: #101018; }",
            r#":root { --bg: url(https://example.com/bg.png); }"#,
            r#":root { } @import 'https://example.com/theme.css';"#,
            r#":root { } @font-face { font-family: demo; }"#,
        ] {
            assert!(
                validate_generated_theme(invalid).is_err(),
                "{invalid} should be rejected"
            );
        }
        let oversized = format!("{THEME_CSS}\n/* {} */", "x".repeat(256 * 1024));
        assert!(validate_generated_theme(&oversized).is_err());
    }

    #[test]
    fn theme_metadata_uses_defaults_for_missing_fields() {
        assert_eq!(clean_theme_text("", "fallback", 12), "fallback");
        assert_eq!(clean_theme_text("  named  ", "fallback", 12), "named");
        assert_eq!(
            clean_theme_text("a theme with a very long name", "fallback", 8),
            "a theme"
        );
    }

    #[test]
    fn reads_session_ids_from_plain_and_nested_objects() {
        assert_eq!(
            session_id_from_line(r#"{"session":{"id":"ses_nested"}}"#),
            Some("ses_nested".to_string())
        );
        assert_eq!(
            session_id_from_line(r#"{"session_id":"ses_snake"}"#),
            Some("ses_snake".to_string())
        );
        assert_eq!(
            session_id_from_line(r#"{"conversation_id":"conv_1"}"#),
            Some("conv_1".to_string())
        );
        assert_eq!(session_id_from_line(r#"{"id":"not-a-session"}"#), None);
        assert_eq!(session_id_from_line(r#"{"session_id":"   "}"#), None);
        assert_eq!(session_id_from_line(""), None);
    }

    #[test]
    fn clearing_build_history_removes_records_and_workshop_copies() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path()).unwrap();
        let jobs_dir = paths.workshop_dir.join("agent-jobs");
        let workspaces = paths.workshop_dir.join("jobs");
        std::fs::create_dir_all(&jobs_dir).unwrap();

        let job = |id: &str, status: &str, kind: &str| BuildJob {
            agent_owner: None,
            theme: None,
            progress: Default::default(),
            id: id.into(),
            installed: false,
            base_digest: None,
            prompt: "build it".into(),
            status: status.into(),
            error: None,
            module_id: (kind == "edit").then(|| "com.example.demo".into()),
            workspace: workspaces.join(id).to_string_lossy().into_owned(),
            kind: kind.into(),
            started_at: "2026-11-11T20:00:00.000Z".into(),
            finished_at: Some("2026-11-11T20:10:00.000Z".into()),
            session_id: None,
            recovered: false,
        };
        let finished = job("finished-build", "succeeded", "module");
        let other = job("other-build", "failed", "edit");
        let interrupted = job("unfinished", "running", "edit");
        let review = job("pending", "review", "module");
        let theme = job("finished-theme", "succeeded", "theme");
        for entry in [&finished, &other, &theme, &interrupted, &review] {
            std::fs::create_dir_all(&entry.workspace).unwrap();
            std::fs::write(Path::new(&entry.workspace).join("TASK.md"), "done").unwrap();
            std::fs::write(
                jobs_dir.join(format!("{}.json", entry.id)),
                serde_json::to_vec(entry).unwrap(),
            )
            .unwrap();
        }

        let sidecars = Arc::new(SidecarManager::new(
            crate::config::SidecarPolicy::default(),
            root.path().join("sidecar"),
            root.path().join("logs"),
            root.path().join("venvs"),
            Vec::new(),
        ));
        let manager = BuildManager::new(paths, AgentConfig::default(), sidecars);
        let owner = uuid::Uuid::new_v4();
        for id in ["finished-build", "other-build", "finished-theme", "missing"] {
            assert_eq!(
                manager.module_agent_job(id, owner).unwrap_err().to_string(),
                "agent job not found"
            );
        }
        let active = job("running-build", "running", "module");
        std::fs::create_dir_all(&active.workspace).unwrap();
        manager
            .jobs
            .write()
            .expect("build jobs lock")
            .insert(active.id.clone(), active.clone());

        assert!(matches!(
            manager.remove_build("missing-build"),
            Err(RemoveBuildError::NotFound)
        ));
        assert!(matches!(
            manager.remove_build("running-build"),
            Err(RemoveBuildError::Active)
        ));
        assert!(matches!(
            manager.remove_build("finished-theme"),
            Err(RemoveBuildError::NotFound)
        ));
        assert!(
            manager
                .clear_builds(Some(&[finished.id.clone(), interrupted.id.clone()]))
                .is_err()
        );
        assert_eq!(
            manager
                .clear_builds(Some(std::slice::from_ref(&finished.id)))
                .unwrap(),
            1
        );
        assert_eq!(manager.clear_finished_builds(), 1);
        assert_eq!(manager.get("unfinished").unwrap().status, "interrupted");
        assert!(Path::new(&interrupted.workspace).exists());
        assert!(Path::new(&review.workspace).exists());
        assert!(manager.get("other-build").is_none());
        assert!(manager.get("running-build").is_some());
        assert!(manager.get("finished-theme").is_some());
        assert!(!Path::new(&other.workspace).exists());
        assert!(Path::new(&active.workspace).exists());
        assert!(Path::new(&theme.workspace).exists());
        for id in ["finished-build", "other-build"] {
            assert!(!jobs_dir.join(format!("{id}.json")).exists());
        }
        assert!(jobs_dir.join("finished-theme.json").exists());
        // Fill all but one slot with protected sessions. Only the theme
        // history record may be pruned when the next job is admitted.
        for i in 0..MAX_JOBS - 4 {
            manager
                .register(&job(&format!("pending-{i}"), "review", "module"), None)
                .unwrap();
        }
        let next = job("last-slot", "queued", "module");
        manager.register(&next, None).unwrap();
        assert!(manager.get("finished-theme").is_none());
        assert!(Path::new(&theme.workspace).exists());
        let refused = job("no-slot", "queued", "module");
        assert!(
            manager
                .register(&refused, None)
                .unwrap_err()
                .to_string()
                .contains("history is full")
        );
        assert!(!jobs_dir.join("no-slot.json").exists());
        assert!(jobs_dir.join("unfinished.json").exists());
        assert!(Path::new(&interrupted.workspace).exists());
        manager.remove_build("unfinished").unwrap();
        manager.register(&refused, None).unwrap();
        assert!(!Path::new(&interrupted.workspace).exists());
        assert_eq!(manager.list().len(), MAX_JOBS);
    }
}

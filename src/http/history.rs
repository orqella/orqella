//! A read-only projection of this hub's existing records. Never return raw
//! audit detail, job text, paths, log output, or repository identifiers.
use super::*;
use chrono::{DateTime, Utc};
use std::io::{Read, Seek, SeekFrom};

const LIMIT: usize = 200;

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/api/v1/history", get(history))
}

async fn history(State(state): State<Arc<AppState>>) -> Response {
    match tokio::task::spawn_blocking(move || collect(&state)).await {
        Ok(feed) => ([(header::CACHE_CONTROL, "no-store")], Json(feed)).into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "History unavailable").into_response(),
    }
}

#[derive(Serialize)]
struct Feed {
    audit_enabled: bool,
    partial: bool,
    truncated: bool,
    events: Vec<Change>,
}

#[derive(Serialize)]
struct Change {
    at: DateTime<Utc>,
    action: &'static str,
    module: Option<String>,
    source: &'static str,
    initiator: Option<&'static str>,
    detail: String,
}

impl Change {
    fn new(at: &str, action: &'static str, id: Option<&str>, source: &'static str) -> Option<Self> {
        if let Some(id) = id {
            util::validate_module_id(id).ok()?;
        }
        Some(Self {
            at: DateTime::parse_from_rfc3339(at).ok()?.with_timezone(&Utc),
            action,
            module: id.map(str::to_owned),
            source,
            initiator: None,
            detail: String::new(),
        })
    }
}

fn distribution(source: &str, fallback: &'static str) -> &'static str {
    match source.split(':').next() {
        Some("git") => "Git",
        Some("index") => "Module index",
        Some("local") => "Local folder",
        Some("builtin") => "Built-in",
        _ => fallback,
    }
}

// Version labels and proxy mount names can contain arbitrary user input.
fn version(value: &str) -> String {
    if value.len() <= 32
        && value.split('.').count() == 3
        && value.split('.').all(|part| part.parse::<u32>().is_ok())
    {
        format!("v{value}")
    } else {
        String::new()
    }
}

fn grants(values: &[Value]) -> String {
    use crate::modules::manifest::IMPLEMENTED_PERMISSIONS;
    let mut names = Vec::new();
    for value in values.iter().filter_map(Value::as_str) {
        let name = match value.split_once(':') {
            Some((prefix @ ("node.proxy" | "node.proxy.manage"), _)) => prefix,
            None if IMPLEMENTED_PERMISSIONS.contains(&value) => value,
            _ => continue,
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    if values.is_empty() {
        "No permissions granted".into()
    } else if names.is_empty() {
        format!("{} granted", values.len())
    } else {
        format!("Granted: {}", names.join(", "))
    }
}

fn audit_change(record: Value) -> Option<Change> {
    let at = record["at"].as_str()?;
    let detail = &record["detail"];
    // Build requests are represented by their job, not by a second
    // "started" event which could outlive a cleared session.
    const ACTIONS: &[&str] = &[
        "peer.update",
        "peer.module.install",
        "module.index_install",
        "module.install",
        "module.import",
        "module.update",
        "module.checkpoint",
        "module.permissions",
        "module.config",
        "module.enable",
        "module.disable",
        "module.remove",
        "module.restore",
        "module.restore_data",
        "module.delete_data",
        "module.sidecar.restart",
    ];
    let name = record["action"].as_str()?;
    let action = ACTIONS.iter().copied().find(|value| *value == name)?;
    let id = if action.starts_with("peer.") {
        None
    } else {
        Some(detail["module"].as_str()?)
    };
    let source = match action {
        "module.index_install" => "Module index",
        "module.import" => "Package",
        "module.checkpoint" => "Git",
        _ => distribution(detail["source"].as_str().unwrap_or_default(), "Audit log"),
    };
    let mut change = Change::new(at, action, id, source)?;
    change.initiator = match record["initiator"].as_str() {
        Some("Peer") => Some("Peer"),
        Some("Local client") => Some("Local client"),
        Some("Admin client") => Some("Admin client"),
        Some("Dashboard session") => Some("Dashboard session"),
        _ if action.starts_with("peer.") || detail["remote"] == true => Some("Peer"),
        _ => None,
    };
    if action == "module.permissions" {
        change.detail = grants(detail["granted"].as_array()?);
    } else if detail["sidecar_error"].is_string() {
        change.detail = "Sidecar needs attention".into();
    } else if let Some(v) = detail["version"].as_str() {
        change.detail = version(v);
    }
    Some(change)
}

fn job_change(job: crate::agent::BuildJob) -> Option<Change> {
    let action = match job.kind.as_str() {
        "edit" => "build.edit",
        "module" => "build.module",
        _ => return None,
    };
    let mut change = Change::new(
        job.finished_at.as_deref().unwrap_or(&job.started_at),
        action,
        job.module_id.as_deref(),
        "Build agent",
    )?;
    change.detail = match job.status.as_str() {
        "failed" if job.installed => "Installed · needs attention",
        "succeeded" if job.recovered => "Recovered and installed",
        "succeeded" => "Installed",
        "failed" => "Failed · not installed",
        "interrupted" => "Interrupted",
        "review" => "Awaiting review · not installed",
        "running" => "Running",
        "queued" => "Queued",
        _ => return None,
    }
    .into();
    if job.id.len() == 32 && job.id.bytes().all(|b| b.is_ascii_hexdigit()) {
        change.detail.push_str(&format!(" · Job {}", &job.id[..8]));
    }
    Some(change)
}

// Bound reads even after importing an older, unpruned backup. A partial
// leading line or an unfinished append is ignored by the JSON decoder.
fn read_tail(paths: &Paths, name: &str, limit: u64) -> Result<Vec<u8>> {
    let path = paths.data_dir.join(name);
    if !path.try_exists()? {
        return Ok(Vec::new());
    }
    let mut file = util::open_read_no_follow(&path)?;
    let start = file.metadata()?.len().saturating_sub(limit);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(limit).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn update_change(record: &Value, key: &str, action: &'static str) -> Option<Change> {
    let mut change = Change::new(record[key].as_str()?, action, None, "Daemon updater")?;
    change.detail = version(record["version"].as_str().unwrap_or_default());
    Some(change)
}

fn updates(paths: &Paths, events: &mut Vec<Change>) -> Result<()> {
    // update.json is overwritten by each attempt; the last confirmed
    // installation survives separately, even after a failed update.
    let bytes = read_tail(paths, "update-state.json", 4096)?;
    let applied = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|record| update_change(&record, "applied_at", "update.applied"));
    let confirmed = applied.is_some();
    events.extend(applied);
    let bytes = read_tail(paths, "update.json", 256 * 1024)?;
    if bytes.is_empty() {
        return Ok(());
    }
    let status: Value = serde_json::from_slice(&bytes)?;
    let action = match status["status"].as_str() {
        Some("succeeded") if !confirmed && status["version"].is_string() => "update.applied",
        Some("failed") => "update.failed",
        Some("pending_restart") => "update.pending_restart",
        Some("queued" | "running") => "update.running",
        _ => return Ok(()),
    };
    events.extend(update_change(&status, "updated_at", action));
    Ok(())
}

fn collect(state: &AppState) -> Feed {
    let audit_enabled = state.config().audit.enabled;
    let mut events = Vec::new();
    let mut partial = false;
    if audit_enabled {
        match read_tail(&state.paths, "audit.jsonl", 2 * 1024 * 1024) {
            Ok(bytes) => events.extend(
                bytes
                    .split(|b| *b == b'\n')
                    .rev()
                    .filter_map(|line| serde_json::from_slice(line).ok())
                    .filter_map(audit_change)
                    .take(LIMIT + 1),
            ),
            Err(_) => partial = true,
        }
    }
    // CLI and offline installs may have no audit event. Only fall back to
    // current inventory when a job or install event doesn't already cover it.
    let jobs = state.builder.list();
    for module in state.modules.installed() {
        let id = &module.manifest.id;
        let source = distribution(&module.state.source, "Module store");
        let Some(mut installed) = Change::new(
            &module.state.installed_at,
            "module.current",
            Some(id),
            source,
        ) else {
            continue;
        };
        if events.iter().any(|event| {
            event.module.as_ref() == Some(id)
                && event.at >= installed.at
                && matches!(
                    event.action,
                    "module.install"
                        | "module.update"
                        | "module.index_install"
                        | "module.import"
                        | "module.restore"
                )
        }) || jobs.iter().any(|job| {
            job.module_id.as_ref() == Some(id)
                && (job.installed || job.status == "succeeded")
                && job
                    .finished_at
                    .as_ref()
                    .is_some_and(|at| at >= &module.state.installed_at)
        }) {
            continue;
        }
        installed.detail = version(&module.manifest.version);
        events.push(installed);
    }
    events.extend(jobs.into_iter().filter_map(job_change));
    match state.modules.history() {
        Ok(history) => {
            for (action, records) in [
                ("backup.code", history.code),
                ("backup.data", history.retained),
            ] {
                for record in records {
                    let source = distribution(&record.source, "Module store");
                    if let Some(mut change) =
                        Change::new(&record.at, action, Some(&record.id), source)
                    {
                        change.initiator = Some("Orqella");
                        let v = version(&record.version);
                        change.detail = format!("Copy {} {v}", &record.snapshot[..8])
                            .trim_end()
                            .to_owned();
                        events.push(change);
                    }
                }
            }
        }
        Err(_) => partial = true,
    }
    partial |= updates(&state.paths, &mut events).is_err();
    events.sort_by_key(|event| std::cmp::Reverse(event.at));
    let truncated = events.len() > LIMIT;
    events.truncate(LIMIT);
    Feed {
        audit_enabled,
        partial,
        truncated,
        events,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[tokio::test]
    async fn local_history_merges_actual_copies_jobs_updates_and_safe_audit_fields() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path()).unwrap();
        let jobs = paths.workshop_dir.join("agent-jobs");
        fs::create_dir_all(&jobs).unwrap();
        let job = json!({
            "id": "a".repeat(32), "prompt": "private request", "kind": "edit",
            "workspace": "/private", "session_id": "private", "error": "private",
            "module_id": "demo", "status": "failed", "installed": true,
            "started_at": "2026-12-01T00:00:00Z", "finished_at": "2026-12-01T00:00:05Z"
        });
        fs::write(jobs.join("edit.json"), job.to_string()).unwrap();
        let snapshot = "b".repeat(32);
        let copy = paths.data_dir.join("backups/modules/demo").join(&snapshot);
        fs::create_dir_all(copy.join("code")).unwrap();
        fs::write(
            copy.join("snapshot.json"),
            json!({
                "id": "demo", "snapshot": snapshot, "at": "2026-12-01T00:00:04Z",
                "version": "1.0.0", "source": "git:https://private", "digest": "private"
            })
            .to_string(),
        )
        .unwrap();
        fs::write(paths.data_dir.join("audit.jsonl"), concat!(
            "bad line\n",
            r#"{"at":"2026-12-01T00:00:01Z","action":"module.checkpoint","detail":{"module":"demo","message":"private"}}"#, "\n",
            r#"{"at":"2026-12-01T01:00:02+01:00","action":"module.permissions","detail":{"module":"demo","granted":["agent","node.proxy:private","private"]}}"#, "\n",
            r#"{"at":"2026-12-01T00:00:03Z","action":"module.install","detail":{"module":"demo","source":"git:https://private","sidecar_error":"private"}}"#, "\n",
            r#"{"at":"2026-12-01T00:00:06Z","action":"peer.update","detail":{"remote":true}}"#, "\n",
            r#"{"at":"2026-12-01T00:00:07Z","action":"module.install","detail":{"module":"https://private"}}"#, "\n",
            r#"{"at":"2026-12-01T00:00:08Z","action":"private","detail":{"module":"demo"}}"#
        )).unwrap();
        fs::write(
            paths.data_dir.join("update-state.json"),
            json!({
                "applied_at": "2026-12-01T00:00:00Z", "version": "1.2.3", "asset": "private"
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            paths.data_dir.join("update.json"),
            json!({
                "updated_at": "2026-12-01T00:00:07Z", "status": "failed",
                "log": "private", "version": "1.2.4-private"
            })
            .to_string(),
        )
        .unwrap();
        let state = AppState::new(paths, Config::default()).await.unwrap();
        let feed = collect(&state);
        assert!(privileged_api_path("/api/v1/history"));
        assert!(!feed.partial);
        assert!(!serde_json::to_string(&feed).unwrap().contains("private"));
        let actions: Vec<_> = feed.events.iter().map(|e| e.action).collect();
        assert_eq!(
            actions,
            [
                "update.failed",
                "peer.update",
                "build.edit",
                "backup.code",
                "module.install",
                "module.permissions",
                "module.checkpoint",
                "update.applied"
            ]
        );
        assert_eq!(feed.events[1].initiator, Some("Peer"));
        assert!(feed.events[2].detail.contains("needs attention"));
        assert_eq!(feed.events[3].source, "Git");
        assert_eq!(feed.events[4].initiator, None);
        assert_eq!(feed.events[5].detail, "Granted: agent, node.proxy");
        state
            .update_config(|config| config.audit.enabled = false)
            .unwrap();
        let disabled = collect(&state);
        assert!(!disabled.audit_enabled);
        assert_eq!(disabled.events.len(), 4);
    }

    #[tokio::test]
    async fn limits_history_and_does_not_duplicate_a_confirmed_update() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path()).unwrap();
        let state = AppState::new(paths.clone(), Config::default())
            .await
            .unwrap();
        for file in ["update.json", "update-state.json"] {
            fs::write(
                paths.data_dir.join(file),
                json!({
                    "applied_at": "2026-12-01T00:00:00Z", "updated_at": "2026-12-01T00:00:01Z",
                    "version": "2.0.0", "status": "succeeded"
                })
                .to_string(),
            )
            .unwrap();
        }
        assert_eq!(collect(&state).events.len(), 1);
        let mut lines = String::new();
        for n in 0..=LIMIT {
            let record = json!({"at":"2026-12-02T00:00:00Z","action":"module.enable","detail":{"module":format!("test{n}")}});
            lines.push_str(&format!("{record}\n"));
        }
        fs::write(paths.data_dir.join("audit.jsonl"), lines).unwrap();
        let feed = collect(&state);
        assert!(feed.truncated);
        assert_eq!(feed.events.len(), LIMIT);
        assert_eq!(feed.events[0].module, Some(format!("test{LIMIT}")));
    }
}

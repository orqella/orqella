//! Git-backed module checkouts.
//!
//! Every installed module lives in its own git checkout. The daemon does not
//! embed the repository contents inside the Orqella source tree: a module is a
//! repository that can be developed and updated independently.

use crate::util;
use anyhow::{Context, Result, bail};
use std::path::Path;
use std::process::{Command, Stdio};

const GITIGNORE: &str = "\
# Orqella runtime data. Never publish module state or caches.
/data/
.venv/
node_modules/
target/
__pycache__/
/sidecar.log
/.config/
/.cache/
/.local/
";

pub const DEFAULT_BRANCH: &str = "main";

#[derive(Debug, Clone, Default)]
pub struct RepoStatus {
    pub is_repo: bool,
    pub repository: Option<String>,
    pub branch: Option<String>,
    pub commit: Option<String>,
    pub dirty: bool,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
}

fn safe_hooks_path() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

fn safe_git_args(args: &[&str]) -> Vec<String> {
    let hooks = safe_hooks_path();
    let mut values = vec![
        "-c".to_string(),
        "core.fsmonitor=false".to_string(),
        "-c".to_string(),
        format!("core.hooksPath={hooks}"),
        "-c".to_string(),
        "credential.helper=".to_string(),
        "-c".to_string(),
        "protocol.ext.allow=never".to_string(),
    ];
    values.extend(args.iter().map(|value| value.to_string()));
    values
}

pub fn run(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(safe_git_args(args))
        .current_dir(root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_HTTP_LOW_SPEED_LIMIT", "1")
        .env("GIT_HTTP_LOW_SPEED_TIME", "30")
        .output()
        .with_context(|| format!("could not run git in {}", root.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "git {} failed in {}: {}",
            args.join(" "),
            root.display(),
            stderr.trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub fn run_allow_failure(root: &Path, args: &[&str]) -> Option<String> {
    run(root, args).ok()
}

pub fn is_repo(root: &Path) -> bool {
    root.join(".git").exists()
}

fn origin(root: &Path) -> Option<String> {
    run_allow_failure(root, &["config", "--get", "remote.origin.url"])
        .filter(|value| !value.is_empty())
}

/// A single read-only scan for inventory and catalog views. Keep the explicit
/// ref checks in `status` for update decisions and as a fallback for older Git.
pub(super) fn worktree_status(root: &Path) -> RepoStatus {
    if !is_repo(root) {
        return RepoStatus::default();
    }
    let args = [
        "--no-optional-locks",
        "status",
        "--porcelain=v2",
        "--branch",
        "--ahead-behind",
    ];
    run_allow_failure(root, &args)
        .and_then(|output| parse_worktree_status(&output))
        .unwrap_or_else(|| status(root))
}

fn parse_worktree_status(output: &str) -> Option<RepoStatus> {
    let mut view = RepoStatus {
        is_repo: true,
        ..RepoStatus::default()
    };
    let mut head = None;
    let mut counts = None;
    for line in output.lines() {
        if let Some(oid) = line.strip_prefix("# branch.oid ") {
            view.commit = (oid != "(initial)").then(|| oid.to_owned());
        } else if let Some(branch) = line.strip_prefix("# branch.head ") {
            head = Some(branch);
        } else if let Some(upstream) = line.strip_prefix("# branch.upstream ") {
            view.upstream = Some(upstream.to_owned());
        } else if let Some(ab) = line.strip_prefix("# branch.ab +") {
            let (ahead, behind) = ab.split_once(" -")?;
            counts = Some((ahead.parse().ok()?, behind.parse().ok()?));
        } else if !line.starts_with('#') {
            // Without -z Git quotes embedded newlines in filenames. All
            // records after the headers are changes, including untracked files.
            view.dirty = true;
            break;
        }
    }
    let head = head?;
    if view.commit.is_some() && head != "(detached)" {
        view.branch = Some(head.to_owned());
    }
    if view.upstream.is_some() {
        // A gone upstream has no counts. Defer to the explicit ref lookup.
        (view.ahead, view.behind) = counts?;
    }
    Some(view)
}

pub(super) fn inventory_status(root: &Path) -> RepoStatus {
    let mut view = worktree_status(root);
    if view.is_repo && view.repository.is_none() {
        view.repository = origin(root);
    }
    view
}

pub fn status(root: &Path) -> RepoStatus {
    if !is_repo(root) {
        return RepoStatus::default();
    }
    let repository = origin(root);
    let branch = run_allow_failure(root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .filter(|value| !value.is_empty() && value != "HEAD");
    let commit = run_allow_failure(root, &["rev-parse", "HEAD"]).filter(|value| !value.is_empty());
    let dirty = run_allow_failure(root, &["status", "--porcelain"])
        .map(|value| !value.is_empty())
        .unwrap_or(false);
    let upstream = run_allow_failure(
        root,
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
    )
    .filter(|value| !value.is_empty());
    // @{u} is the left side, so its unique commits are how far HEAD is behind.
    let (behind, ahead) = upstream
        .as_deref()
        .and_then(|_| {
            run_allow_failure(
                root,
                &["rev-list", "--left-right", "--count", "@{u}...HEAD"],
            )
        })
        .and_then(|value| {
            let mut parts = value.split_whitespace();
            Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
        })
        .unwrap_or((0, 0));
    RepoStatus {
        is_repo: true,
        repository,
        branch,
        commit,
        dirty,
        upstream,
        ahead,
        behind,
    }
}

pub fn short_commit(commit: &str) -> String {
    commit.chars().take(12).collect()
}

pub fn ensure_gitignore(root: &Path) -> Result<bool> {
    let path = root.join(".gitignore");
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let mut missing = Vec::new();
    for line in GITIGNORE.lines() {
        let line = line.trim();
        if line.is_empty()
            || line.starts_with('#')
            || existing.lines().any(|item| item.trim() == line)
        {
            continue;
        }
        missing.push(line);
    }
    if missing.is_empty() {
        return Ok(false);
    }
    let mut next = existing;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str("\n# Added by Orqella\n");
    for line in missing {
        next.push_str(line);
        next.push('\n');
    }
    util::write_atomic(&path, next.as_bytes())?;
    Ok(true)
}

/// Initialize a repository and commit the current tree when the module does not
/// have git metadata yet. Existing repositories are left untouched so the
/// author keeps control of history.
pub fn ensure_repo(root: &Path, message: &str) -> Result<bool> {
    if !util::git_available() {
        bail!("git is not installed; modules require git for updates");
    }
    if is_repo(root) {
        // Keep runtime data out of an existing checkout without creating a
        // local commit that would make the next `git pull` diverge.
        ensure_local_excludes(root)?;
        return Ok(false);
    }
    ensure_gitignore(root)?;
    init_checkout(root, message)
}

/// Installed distribution bytes are covered by the publisher and index
/// digests. Never inject a tracked .gitignore into those bytes.
pub fn init_checkout(root: &Path, message: &str) -> Result<bool> {
    if is_repo(root) {
        ensure_local_excludes(root)?;
        return Ok(false);
    }
    run(root, &["init", "-b", DEFAULT_BRANCH])
        .or_else(|_| run(root, &["init"]))
        .context("could not initialize the module repository")?;
    ensure_local_excludes(root)?;
    commit_all(root, message)?;
    Ok(true)
}

/// Ignore runtime paths through the repository's local exclude file. This does
/// not alter tracked files, so a cloned module can still fast-forward.
pub fn ensure_local_excludes(root: &Path) -> Result<()> {
    if !root.join(".git").is_dir() {
        bail!("module is not a git repository");
    }
    let path = root.join(".git/info/exclude");
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let mut next = existing;
    let mut changed = false;
    for line in GITIGNORE.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if next.lines().any(|item| item.trim() == line) {
            continue;
        }
        if !changed {
            if !next.is_empty() && !next.ends_with('\n') {
                next.push('\n');
            }
            next.push_str("# Added by Orqella\n");
            changed = true;
        }
        next.push_str(line);
        next.push('\n');
    }
    if changed {
        util::write_atomic(&path, next.as_bytes())?;
    }
    Ok(())
}

pub fn commit_all(root: &Path, message: &str) -> Result<bool> {
    if !is_repo(root) {
        bail!("module is not a git repository");
    }
    // A tracked file or a negated ignore rule in the distribution must not
    // put runtime secrets into a checkpoint, even as staged Git objects.
    if !run(root, &["ls-files", "--", "data"])?.is_empty()
        || (root.join("data").try_exists()?
            && run(root, &["check-ignore", "-q", "--", "data"]).is_err())
    {
        bail!("module repository must ignore runtime data");
    }
    git_identity(root, &["add", "-A"])?;
    let staged = run_allow_failure(root, &["diff", "--cached", "--quiet"]);
    if staged.is_some() {
        // `git diff --cached --quiet` exits 0 when there are no changes.
        return Ok(false);
    }
    git_identity(root, &["commit", "--no-verify", "-m", message])?;
    Ok(true)
}

/// Fetch only the default branch tip. Read the root blob from Git rather
/// than checking out files, following symlinks or running checkout filters.
pub(super) async fn index_blob(url: &str, limit: u64) -> Result<Vec<u8>> {
    let repo = tempfile::tempdir()?;
    let run = |args: &[&str]| {
        let mut command = tokio::process::Command::new("git");
        command
            .current_dir(repo.path())
            .args(["-c", "http.followRedirects=false"])
            .args(safe_git_args(args))
            .env("GIT_ALLOW_PROTOCOL", "https")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_HTTP_LOW_SPEED_LIMIT", "1")
            .env("GIT_HTTP_LOW_SPEED_TIME", "15")
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        async move {
            let result = command
                .output()
                .await
                .context("Git is required for a Git index")?;
            anyhow::ensure!(
                result.status.success(),
                "could not fetch index.json from the Git repository's default branch"
            );
            Ok::<_, anyhow::Error>(result.stdout)
        }
    };
    run(&["init", "--bare", "--quiet"]).await?;
    run(&[
        "fetch",
        "--depth=1",
        "--no-tags",
        "--no-recurse-submodules",
        "--",
        url,
        "HEAD",
    ])
    .await?;
    let size = run(&["cat-file", "-s", "FETCH_HEAD:index.json"]).await?;
    anyhow::ensure!(
        std::str::from_utf8(&size)?.trim().parse::<u64>()? <= limit,
        "module index too large"
    );
    run(&["cat-file", "blob", "FETCH_HEAD:index.json"]).await
}

pub fn clone(url: &str, branch: Option<&str>, destination: &Path) -> Result<()> {
    if !util::git_available() {
        bail!("git is not installed; cannot install a module from a repository");
    }
    if destination.exists() {
        bail!("destination already exists: {}", destination.display());
    }
    let mut command = Command::new("git");
    command
        .args(safe_git_args(&[]))
        .arg("clone")
        .arg("--no-tags");
    if let Some(branch) = branch {
        command.arg("--branch").arg(branch);
    }
    command
        .arg(url)
        .arg(destination)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_HTTP_LOW_SPEED_LIMIT", "1")
        .env("GIT_HTTP_LOW_SPEED_TIME", "30")
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let output = command
        .output()
        .with_context(|| format!("could not clone {url}"))?;
    if !output.status.success() {
        bail!(
            "could not clone {url}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

/// Clone a repository and check out an exact commit from the module index.
/// The commit is the authoritative pin; a branch or tag name is only a hint.
pub fn clone_at_commit(url: &str, commit: &str, destination: &Path) -> Result<()> {
    if !util::git_available() {
        bail!("git is not installed; cannot install a module from a repository");
    }
    if destination.exists() {
        bail!("destination already exists: {}", destination.display());
    }
    if commit.len() < 40 || !commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("module index contains an invalid commit");
    }
    let mut command = Command::new("git");
    command
        .args(safe_git_args(&[]))
        .arg("clone")
        .arg("--no-checkout")
        .arg(url)
        .arg(destination)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_HTTP_LOW_SPEED_LIMIT", "1")
        .env("GIT_HTTP_LOW_SPEED_TIME", "30")
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let output = command
        .output()
        .with_context(|| format!("could not clone {url}"))?;
    if !output.status.success() {
        bail!(
            "could not clone {url}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    run(destination, &["checkout", "--detach", commit])
        .with_context(|| format!("could not check out module commit {commit}"))?;
    let head = run(destination, &["rev-parse", "HEAD"])?;
    if !head.eq_ignore_ascii_case(commit) {
        bail!("checked out {head}, expected module index commit {commit}");
    }
    Ok(())
}

/// Fetch the configured upstream without changing the live checkout.
pub fn fetch(root: &Path) -> Result<()> {
    if !is_repo(root) {
        bail!("module is not a git repository");
    }
    run(root, &["fetch", "--prune"])
        .map(|_| ())
        .context("could not fetch the module from its origin")
}

pub fn upstream_commit(root: &Path) -> Result<String> {
    let commit = run(root, &["rev-parse", "@{u}"])
        .context("module repository has no upstream branch; set an origin and upstream first")?;
    if commit.is_empty() {
        bail!("module upstream did not resolve to a commit");
    }
    Ok(commit)
}

/// Check out an upstream commit into a detached worktree for verification.
pub fn staging_worktree(root: &Path, staging: &Path, commit: &str) -> Result<()> {
    if staging.exists() {
        let _ = std::fs::remove_dir_all(staging);
    }
    if let Some(parent) = staging.parent() {
        std::fs::create_dir_all(parent)?;
    }
    run(
        root,
        &[
            "worktree",
            "add",
            "--detach",
            "--force",
            &staging.to_string_lossy(),
            commit,
        ],
    )
    .map(|_| ())
    .context("could not create a staging checkout for the module update")
}

pub fn remove_staging_worktree(root: &Path, staging: &Path) {
    let _ = run(
        root,
        &["worktree", "remove", "--force", &staging.to_string_lossy()],
    );
    if staging.exists() {
        let _ = std::fs::remove_dir_all(staging);
    }
    let _ = run(root, &["worktree", "prune"]);
}

/// Move the live checkout to a commit that was already verified in staging.
pub fn fast_forward(root: &Path, commit: &str) -> Result<()> {
    run(root, &["merge", "--ff-only", commit])
        .map(|_| ())
        .context("could not fast-forward the module checkout")
}

pub fn pull(root: &Path) -> Result<()> {
    if !is_repo(root) {
        bail!("module is not a git repository");
    }
    let status = status(root);
    if status.dirty {
        bail!("module has uncommitted changes; commit them before updating");
    }
    if status.upstream.is_none() {
        bail!("module repository has no upstream branch; set an origin and upstream first");
    }
    run(root, &["pull", "--ff-only"])
        .map(|_| ())
        .context("could not update the module from its origin")
}

fn git_identity(root: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new("git")
        .args(safe_git_args(&[
            "-c",
            "user.name=Orqella",
            "-c",
            "user.email=orqella@localhost",
        ]))
        .args(args)
        .current_dir(root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_HTTP_LOW_SPEED_LIMIT", "1")
        .env("GIT_HTTP_LOW_SPEED_TIME", "30")
        .output()
        .with_context(|| format!("could not run git in {}", root.display()))?;
    if !output.status.success() {
        bail!(
            "git {} failed in {}: {}",
            args.join(" "),
            root.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

pub fn is_remote(source: &str) -> bool {
    source.starts_with("http://")
        || source.starts_with("https://")
        || source.starts_with("ssh://")
        || source.starts_with("git@")
        || source.starts_with("git://")
        || source.starts_with("file://")
}

pub fn github_repository(url: &str) -> Option<String> {
    let url = url.trim();
    let tail = if let Some(rest) = url.strip_prefix("git@github.com:") {
        rest
    } else {
        url.strip_prefix("https://github.com/")
            .or_else(|| url.strip_prefix("http://github.com/"))
            .or_else(|| url.strip_prefix("ssh://git@github.com/"))?
    };
    let tail = tail.trim_end_matches('/').trim_end_matches(".git");
    let mut parts = tail.split('/');
    let owner = parts.next()?;
    let repo = parts.next()?;
    if owner.is_empty() || repo.is_empty() || parts.next().is_some() {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_matches_explicit_ref_checks_across_checkout_states() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let check = || {
            let view = inventory_status(root);
            let expected = status(root);
            assert_eq!(view.is_repo, expected.is_repo);
            assert_eq!(view.repository, expected.repository);
            assert_eq!(view.branch, expected.branch);
            assert_eq!(view.commit, expected.commit);
            assert_eq!(view.dirty, expected.dirty);
            assert_eq!(view.upstream, expected.upstream);
            assert_eq!((view.ahead, view.behind), (expected.ahead, expected.behind));
        };
        check();
        run(root, &["init", "-b", "main"]).unwrap();
        std::fs::write(root.join("page"), "first").unwrap();
        check(); // unborn branch, untracked file
        commit_all(root, "first").unwrap();
        run(
            root,
            &["remote", "add", "origin", "https://example.com/test"],
        )
        .unwrap();
        run(root, &["update-ref", "refs/remotes/origin/main", "HEAD"]).unwrap();
        run(root, &["branch", "--set-upstream-to=origin/main"]).unwrap();
        check();
        std::fs::write(root.join("page"), "second").unwrap();
        check();
        run(root, &["add", "page"]).unwrap();
        check();
        commit_all(root, "second").unwrap();
        check();
        let local = inventory_status(root);
        assert_eq!((local.ahead, local.behind), (1, 0));
        run(root, &["update-ref", "refs/remotes/origin/main", "HEAD"]).unwrap();
        run(root, &["checkout", "-b", "older", "HEAD~1"]).unwrap();
        run(root, &["branch", "--set-upstream-to=origin/main"]).unwrap();
        check();
        let older = inventory_status(root);
        assert_eq!((older.ahead, older.behind), (0, 1));
        run(root, &["update-ref", "-d", "refs/remotes/origin/main"]).unwrap();
        check(); // gone upstream
        run(root, &["checkout", "--detach", "HEAD"]).unwrap();
        check();
    }

    #[test]
    fn recognizes_github_remotes() {
        assert_eq!(
            github_repository("git@github.com:acme/weather.git").as_deref(),
            Some("acme/weather")
        );
        assert_eq!(
            github_repository("https://github.com/acme/weather.git").as_deref(),
            Some("acme/weather")
        );
        assert_eq!(
            github_repository("https://gitlab.com/acme/weather.git"),
            None
        );
    }

    #[test]
    fn keeps_module_data_out_of_git() {
        let root = tempfile::tempdir().unwrap();
        assert!(ensure_gitignore(root.path()).unwrap());
        let content = std::fs::read_to_string(root.path().join(".gitignore")).unwrap();
        assert!(content.contains("/data/"));
        std::fs::create_dir(root.path().join("data")).unwrap();
        std::fs::write(root.path().join("data/state.json"), "{}").unwrap();
        std::fs::create_dir(root.path().join("ui")).unwrap();
        std::fs::write(root.path().join("ui/index.html"), "ok").unwrap();
        std::fs::create_dir_all(root.path().join(".config/pulse")).unwrap();
        std::fs::write(root.path().join(".config/pulse/cookie"), "secret").unwrap();
        ensure_repo(root.path(), "initial").unwrap();
        let tracked = run(root.path(), &["ls-files"]).unwrap();
        assert!(tracked.contains("ui/index.html"));
        assert!(!tracked.contains("data/state.json"));
        assert!(!tracked.contains(".config/pulse/cookie"));
    }

    #[test]
    fn daemon_git_operations_ignore_repo_hooks_and_fsmonitor() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("file.txt"), "one").unwrap();
        ensure_repo(root.path(), "initial").unwrap();

        let marker = root.path().join("hook-ran");
        let hook = root.path().join(".git/hooks/pre-commit");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(root.path().join("file.txt"), "two").unwrap();
        assert!(commit_all(root.path(), "second").unwrap());
        assert!(!marker.exists(), "a module hook must not run");

        let fsmonitor = root.path().join("fsmonitor.sh");
        std::fs::write(
            &fsmonitor,
            format!("#!/bin/sh\ntouch {}\nexit 0\n", marker.display()),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fsmonitor, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let configured = std::process::Command::new("git")
            .args(["config", "core.fsmonitor"])
            .arg(&fsmonitor)
            .current_dir(root.path())
            .status()
            .unwrap();
        assert!(configured.success());
        let _ = status(root.path());
        let _ = inventory_status(root.path());
        assert!(!marker.exists(), "core.fsmonitor must not run");
    }

    #[test]
    fn classifies_remote_sources_without_accepting_local_paths() {
        for source in [
            "https://github.com/acme/weather.git",
            "http://example.com/acme/weather.git",
            "ssh://git@example.com/acme/weather.git",
            "git@github.com:acme/weather.git",
            "file:///tmp/weather",
        ] {
            assert!(is_remote(source), "{source}");
        }
        for source in ["", "acme/weather", "/tmp/weather", "C:\\weather"] {
            assert!(!is_remote(source), "{source}");
        }
    }

    #[test]
    fn short_commits_never_panic_on_short_input() {
        assert_eq!(short_commit(""), "");
        assert_eq!(short_commit("abc"), "abc");
        assert_eq!(short_commit("0123456789abcdef"), "0123456789ab");
    }

    #[test]
    fn gitignore_is_created_once_and_preserves_user_rules() {
        let root = tempfile::tempdir().unwrap();
        assert!(ensure_gitignore(root.path()).unwrap());
        assert!(!ensure_gitignore(root.path()).unwrap());
        let current = std::fs::read_to_string(root.path().join(".gitignore")).unwrap();
        std::fs::write(
            root.path().join(".gitignore"),
            format!("{current}\n# custom\nlocal.txt\n"),
        )
        .unwrap();
        assert!(!ensure_gitignore(root.path()).unwrap());
        let content = std::fs::read_to_string(root.path().join(".gitignore")).unwrap();
        assert!(content.contains("# custom"));
        assert!(content.contains("local.txt"));
        assert_eq!(content.matches("/data/").count(), 1);
    }
}

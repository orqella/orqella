//! Opt-in Linux launcher. The companion owns its own loopback gateway and
//! browser activation. No session URL or private profile enters Desktop IPC.
use super::*;
use std::process::Stdio;
use tokio::process::{Child, Command};

#[derive(Default)]
pub(super) struct Launcher(Mutex<Option<(String, Child)>>);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    name: String,
    linked: bool,
}

#[derive(Serialize, Default)]
pub(super) struct View {
    enabled: bool,
    choices: Vec<Choice>,
    active: Option<String>,
    finished: Option<bool>,
}

fn companion() -> Result<Command> {
    let path = std::env::current_exe()?.with_file_name("orqella");
    let metadata = path.symlink_metadata()?;
    anyhow::ensure!(metadata.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let owner = std::env::current_exe()?.metadata()?.uid();
        for file in [
            &metadata,
            &path.parent().context("install directory")?.metadata()?,
        ] {
            anyhow::ensure!(file.uid() == owner && file.mode() & 0o022 == 0);
        }
    }
    let mut cmd = Command::new(path);
    cmd.arg("private")
        .kill_on_drop(true)
        .env_remove("LD_LIBRARY_PATH")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(cmd)
}

fn route_args<'a>(choices: &[Choice], name: &'a str, mode: &str) -> Result<Vec<&'a str>> {
    let choice = choices
        .iter()
        .find(|c| c.name == name && focus_id(name))
        .context("unknown profile")?;
    let mut args = vec!["connect", name, "--supervised"];
    match mode {
        "auto" if choice.linked => args.push("--auto"),
        "tailscale" if choice.linked => args.push("--tailscale"),
        "private" => {}
        _ => anyhow::bail!("unverified route"),
    }
    Ok(args)
}

#[tauri::command]
pub(super) async fn private_picker(
    webview: tauri::Webview,
    state: tauri::State<'_, Launcher>,
    action: String,
    name: Option<String>,
) -> Result<View, String> {
    if !cfg!(all(target_os = "linux", feature = "private-picker")) {
        return Ok(View::default());
    }
    if !matches!(webview.label(), "main" | "settings")
        || !webview.url().is_ok_and(|url| settings_page_allowed(&url))
    {
        return Err("Open Desktop settings.".into());
    }
    run(&state, &action, name.as_deref()).await.map_err(|_| {
        "Could not open this route. Check the installed private client, pairing and network.".into()
    })
}

async fn run(launcher: &Launcher, action: &str, name: Option<&str>) -> Result<View> {
    let mut view = View {
        enabled: true,
        ..Default::default()
    };
    let mut slot = launcher.0.lock().await;
    if let Some((active, child)) = slot.as_mut() {
        if let Some(exit) = child.try_wait()? {
            view.finished = Some(exit.success());
            *slot = None;
        } else if action == "stop" {
            // Give Core a chance to drop pending subscriptions and its
            // gateway before falling back to forced shutdown.
            drop(child.stdin.take());
            match tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
                Ok(exit) => {
                    exit?;
                }
                Err(_) => child.kill().await?,
            }
            *slot = None;
        } else {
            view.active = Some(active.clone());
            return Ok(view);
        }
    }
    if matches!(action, "status" | "stop") {
        return Ok(view);
    }
    anyhow::ensure!(matches!(action, "list" | "private" | "auto" | "tailscale"));
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        companion()?.arg("choices").stdout(Stdio::piped()).output(),
    )
    .await??;
    anyhow::ensure!(output.status.success() && output.stdout.len() <= 32768);
    view.choices = serde_json::from_slice(&output.stdout)?;
    if matches!(action, "private" | "auto" | "tailscale") {
        let name = name.context("profile")?;
        let args = route_args(&view.choices, name, action)?;
        let child = companion()?.args(args).stdin(Stdio::piped()).spawn()?;
        *slot = Some((name.to_owned(), child));
        view.active = Some(name.to_owned());
    }
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;
    // Run in a disposable namespace with the matching CLI next to this
    // test binary. The fixture opener writes only the selected route.
    #[cfg(all(target_os = "linux", feature = "private-picker"))]
    #[tokio::test]
    #[ignore = "requires isolated private hub, paired desk profile and test opener"]
    async fn supervise_paired_gateway() -> Result<()> {
        let home = std::env::var("ORQELLA_PICKER_TEST_HOME")?;
        anyhow::ensure!(!home.is_empty() && std::env::var("ORQELLA_HOME")? == home);
        let marker = Path::new(&home).join("test-opened");
        anyhow::ensure!(!marker.try_exists()?);
        let launcher = Launcher::default();
        let list = run(&launcher, "list", None).await?;
        assert_eq!(list.choices.len(), 1);
        assert!(list.choices[0].linked);
        assert!(run(&launcher, "auto", Some("other")).await.is_err());
        let started = run(&launcher, "auto", Some("desk")).await?;
        assert_eq!(started.active.as_deref(), Some("desk"));
        tokio::time::timeout(Duration::from_secs(30), async {
            while !marker.is_file() {
                assert!(run(&launcher, "status", None).await?.active.is_some());
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        let repeated = run(&launcher, "tailscale", Some("desk")).await?;
        assert_eq!(repeated.active, started.active);
        assert!(run(&launcher, "stop", None).await?.active.is_none());
        assert!(run(&launcher, "status", None).await?.active.is_none());
        assert_eq!(std::fs::read_to_string(marker)?, "private\n");
        Ok(())
    }

    #[test]
    fn supervised_routes_require_imported_names_and_explicit_link() {
        let mut choices = vec![Choice {
            name: "desk".into(),
            linked: false,
        }];
        for bad in ["", "--help", "../desk", "other"] {
            assert!(route_args(&choices, bad, "private").is_err());
        }
        assert!(route_args(&choices, "desk", "auto").is_err());
        assert!(route_args(&choices, "desk", "tailscale").is_err());
        assert!(route_args(&choices, "desk", "--url-file").is_err());
        assert_eq!(
            route_args(&choices, "desk", "private").unwrap(),
            ["connect", "desk", "--supervised"]
        );
        choices[0].linked = true;
        assert_eq!(
            route_args(&choices, "desk", "tailscale").unwrap(),
            ["connect", "desk", "--supervised", "--tailscale"]
        );
        assert_eq!(
            route_args(&choices, "desk", "auto").unwrap(),
            ["connect", "desk", "--supervised", "--auto"]
        );
    }
}

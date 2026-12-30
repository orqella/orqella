//! Opt-in Linux launcher. The companion owns its own loopback gateway and
//! browser activation. No session URL or private profile enters Desktop IPC.
use super::*;
use std::process::Stdio;
use tokio::process::{Child, Command};

pub(super) struct Launcher {
    slot: Mutex<Option<(String, Child)>>,
    setup: Result<Option<Setup>>,
}

// Only the initial local process arguments can supply credential paths.
// Single-instance messages, deep links and webview IPC cannot change them.
struct Setup {
    name: String,
    mailbox: Option<(String, String)>,
    relay: Option<(String, String)>,
}

impl Launcher {
    pub(super) fn startup() -> Self {
        let setup = if cfg!(all(target_os = "linux", feature = "private-picker")) {
            Setup::parse(std::env::args().skip(1))
        } else {
            Ok(None)
        };
        Self {
            slot: Mutex::default(),
            setup,
        }
    }
}

impl Setup {
    fn parse(args: impl Iterator<Item = String>) -> Result<Option<Self>> {
        const FLAGS: [&str; 5] = [
            "--private-profile",
            "--mailbox-origin",
            "--mailbox-token-file",
            "--pair-relay",
            "--relay-password-file",
        ];
        let args: Vec<_> = args.collect();
        if !args
            .iter()
            .any(|s| FLAGS.contains(&s.split('=').next().unwrap_or_default()))
        {
            return Ok(None);
        }
        let mut fields = BTreeMap::new();
        let mut args = args.into_iter();
        while let Some(flag) = args.next() {
            if flag == "--settings" {
                continue;
            }
            anyhow::ensure!(FLAGS.contains(&flag.as_str()));
            let value = args.next().context("missing value")?;
            anyhow::ensure!(fields.insert(flag, value).is_none());
        }
        let name = fields
            .remove("--private-profile")
            .context("profile required")?;
        anyhow::ensure!(focus_id(&name));
        let mut pair = |address: &str, file: &str| -> Result<_> {
            match (fields.remove(address), fields.remove(file)) {
                (None, None) => Ok(None),
                (Some(url), Some(path)) if Path::new(&path).is_absolute() => Ok(Some((url, path))),
                _ => anyhow::bail!("expected destination and absolute credential path"),
            }
        };
        let mailbox = pair("--mailbox-origin", "--mailbox-token-file")?;
        let relay = pair("--pair-relay", "--relay-password-file")?;
        anyhow::ensure!(mailbox.is_some() || relay.is_some());
        // Display only canonical DNS destinations. Core revalidates the
        // addresses and checks file permissions when it needs the secrets.
        if let Some((origin, _)) = &mailbox {
            let authority = origin.strip_prefix("https://").context("HTTPS required")?;
            anyhow::ensure!(Self::dns(authority, false));
        }
        if let Some((url, _)) = &relay {
            let authority = url
                .strip_prefix("turns:")
                .and_then(|s| s.strip_suffix("?transport=tcp"))
                .context("TLS relay required")?;
            anyhow::ensure!(Self::dns(authority, true));
        }
        Ok(Some(Self {
            name,
            mailbox,
            relay,
        }))
    }

    fn dns(authority: &str, relay: bool) -> bool {
        let (host, port) = match authority.split_once(':') {
            Some((host, raw)) => (
                host,
                raw.parse::<u16>()
                    .is_ok_and(|p| p != 0 && (relay || p != 443) && p.to_string() == raw),
            ),
            None => (authority, !relay),
        };
        let last = host.rsplit('.').next().unwrap_or_default();
        port && host.len() <= 253
            && !last.bytes().all(|b| b.is_ascii_digit())
            && !last
                .strip_prefix("0x")
                .is_some_and(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))
            && host.split('.').all(|s| {
                (1..=63).contains(&s.len())
                    && !s.starts_with('-')
                    && !s.ends_with('-')
                    && s.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            })
    }

    fn append<'a>(&'a self, args: &mut Vec<&'a str>, name: &str, mode: &str) -> Result<()> {
        anyhow::ensure!(name == self.name);
        if mode == "tailscale" {
            return Ok(());
        }
        if let Some((url, path)) = &self.mailbox {
            args.extend(["--mailbox-origin", url, "--mailbox-token-file", path]);
        }
        if let Some((url, path)) = &self.relay {
            args.extend(["--pair-relay", url, "--relay-password-file", path]);
        }
        Ok(())
    }
}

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
    mailbox: Option<String>,
    relay: Option<String>,
    problem: Option<&'static str>,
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
    let mut slot = launcher.slot.lock().await;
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
    let Ok(setup) = &launcher.setup else {
        view.choices.clear();
        view.problem = Some(
            "Invalid private route options. Quit Desktop and check the profile, addresses and absolute file paths.",
        );
        return Ok(view);
    };
    if let Some(setup) = setup {
        view.choices.retain(|c| c.name == setup.name);
        if view.choices.is_empty() {
            view.problem = Some(
                "The requested private profile is unavailable. Check the profile name and import.",
            );
            return Ok(view);
        }
        view.mailbox = setup.mailbox.as_ref().map(|(url, _)| url.clone());
        view.relay = setup.relay.as_ref().map(|(url, _)| url.clone());
    }
    if matches!(action, "private" | "auto" | "tailscale") {
        let name = name.context("profile")?;
        let mut args = route_args(&view.choices, name, action)?;
        if let Some(setup) = setup {
            setup.append(&mut args, name, action)?;
        }
        let child = companion()?.args(args).stdin(Stdio::piped()).spawn()?;
        *slot = Some((name.to_owned(), child));
        view.active = Some(name.to_owned());
    }
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(input: &str) -> Result<Option<Setup>> {
        Setup::parse(input.split_ascii_whitespace().map(str::to_owned))
    }

    #[test]
    fn private_options_require_an_exact_profile_and_complete_endpoints() -> Result<()> {
        assert!(parse("--settings orqella://settings")?.is_none());
        let base = "--private-profile desk --mailbox-origin https://mail.example:9445 --mailbox-token-file /private/token";
        let relay = "--pair-relay turns:relay.example:443?transport=tcp --relay-password-file /private/client.password";
        for bad in [
            "--private-profile desk",
            "--private-profile=desk",
            "--mailbox-origin https://mail.example --mailbox-token-file /token",
            "--private-profile desk --pair-relay turns:a:443?transport=tcp",
            "--private-profile desk --mailbox-token-file /token",
        ] {
            assert!(parse(bad).is_err());
        }
        for bad in [
            "http://mail.example",
            "https://user@mail.example",
            "https://mail.example/",
            "https://mail.EXAMPLE",
            "https://mail.example:443",
            "https://127.0.0.1",
            "https://mail.example?token",
            "https://mail.example:0",
            "https://mail.example:01",
        ] {
            assert!(parse(&base.replace("https://mail.example:9445", bad)).is_err());
        }
        assert!(parse(&base.replace("/private/token", "relative")).is_err());
        assert!(parse(&base.replace("desk", "../desk")).is_err());
        assert!(parse(&format!("{base} --private-profile other")).is_err());
        assert!(parse(&format!("{base} --url-file /tmp/out")).is_err());
        assert!(parse(&format!("{base} {}", relay.replace("tcp", "udp"))).is_err());
        assert!(parse(&format!("{base} {}", relay.replace(":443", ""))).is_err());
        assert!(
            parse(&format!("--private-profile desk {relay}"))?
                .unwrap()
                .mailbox
                .is_none()
        );
        assert!(parse(base)?.unwrap().relay.is_none());
        let setup = parse(&format!("--settings {base} {relay}"))?.unwrap();
        let mut args = vec![];
        assert!(setup.append(&mut args, "other", "private").is_err());
        setup.append(&mut args, "desk", "tailscale")?;
        assert!(args.is_empty());
        setup.append(&mut args, "desk", "auto")?;
        assert_eq!(
            args,
            format!("{base} {relay}")
                .split_ascii_whitespace()
                .skip(2)
                .collect::<Vec<_>>()
        );
        Ok(())
    }

    #[cfg(all(target_os = "linux", feature = "private-picker"))]
    #[tokio::test]
    #[ignore = "requires disposable split HTTPS operators and a paired relay"]
    async fn supervise_restricted_gateway() -> Result<()> {
        let home = std::env::var("ORQELLA_PICKER_TEST_HOME")?;
        anyhow::ensure!(home == "/tmp/client" && std::env::var("ORQELLA_HOME")? == home);
        let marker = Path::new(&home).join("test-opened");
        anyhow::ensure!(!marker.try_exists()?);
        let mut launcher = Launcher {
            slot: Mutex::default(),
            setup: parse("--private-profile test"),
        };
        let blocked = run(&launcher, "private", Some("test")).await?;
        assert!(
            blocked.problem.is_some() && blocked.active.is_none() && blocked.choices.is_empty()
        );
        launcher.setup = parse(
            "--private-profile test --mailbox-origin https://client.test:9446 --mailbox-token-file /tmp/second/token --pair-relay turns:relay.test:3479?transport=tcp --relay-password-file /tmp/relay/client.password",
        );
        let list = run(&launcher, "list", None).await?;
        assert_eq!(list.choices.len(), 1);
        assert_eq!(list.mailbox.as_deref(), Some("https://client.test:9446"));
        assert_eq!(
            list.relay.as_deref(),
            Some("turns:relay.test:3479?transport=tcp")
        );
        assert!(!serde_json::to_string(&list)?.contains("/tmp/"));
        assert!(run(&launcher, "auto", Some("test")).await.is_err());
        assert!(run(&launcher, "private", Some("other")).await.is_err());
        let started = run(&launcher, "private", Some("test")).await?;
        assert_eq!(started.active.as_deref(), Some("test"));
        tokio::time::timeout(Duration::from_secs(60), async {
            while !marker.is_file() {
                assert!(run(&launcher, "status", None).await?.active.is_some());
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        assert!(run(&launcher, "stop", None).await?.active.is_none());
        assert_eq!(std::fs::read_to_string(marker)?, "private\n");
        Ok(())
    }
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
        let launcher = Launcher::startup();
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

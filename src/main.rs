use anyhow::{Context, Result, bail};
use clap::{CommandFactory, Parser, Subcommand};
use orqella::config::{Config, Paths};
use orqella::{backup, config, http, modules, skill::SKILL, util};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    name = "orqella",
    version,
    about = "A local-first, modular dashboard platform"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Manage opt-in Freenet / WebRTC routes.
    #[cfg(feature = "private-route")]
    Private {
        #[command(subcommand)]
        command: PrivateCommand,
    },
    /// Start the local daemon.
    Serve {
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        no_dashboard: bool,
    },
    /// Print and optionally open the dashboard URL.
    Open {
        #[arg(long)]
        no_open: bool,
        /// Open a module entry once in the approved Focus shell.
        #[arg(long)]
        focus: Option<String>,
        /// Hub-relative target for --focus (defaults to local).
        #[arg(long, requires = "focus")]
        node: Option<String>,
    },
    /// Install and connect the default agent workspace, then check Tailscale.
    Setup {
        /// Do not install the Agent Harness module.
        #[arg(long)]
        no_agent_harness: bool,
        /// Install the module without granting its first-party access.
        #[arg(long)]
        no_grant: bool,
        /// Do not stop or restart a running daemon.
        #[arg(long)]
        no_restart: bool,
        /// Install OpenCode and try a free model. With --no-agent-harness, set up only OpenCode.
        #[arg(long = "install-opencode", alias = "opencode")]
        install_opencode: bool,
        /// Print the current state without installing modules or changing config.
        #[arg(long)]
        status: bool,
        /// Exit 0 when no coding agent was found, 1 otherwise.
        #[arg(long)]
        needs_opencode: bool,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print, install, or remove local hostname entries (needed by Safari).
    #[cfg(unix)]
    Hosts {
        #[command(subcommand)]
        command: HostsCommand,
    },
    /// Inspect or configure Direct over Tailscale.
    Tailnet {
        #[command(subcommand)]
        command: TailnetCommand,
    },
    /// Pair this machine with another machine over Direct.
    Pair {
        /// Pair with this one-time code instead of creating a code.
        #[arg(long, value_name = "CODE")]
        connect: Option<String>,
        /// Target URL used with --connect.
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// Optional source URL to publish for a reverse route.
        #[arg(long, value_name = "URL")]
        source_url: Option<String>,
        /// Route transport: direct or tailnet.
        #[arg(long, default_value = "direct")]
        transport: String,
    },
    /// List machines or remove a paired Direct machine.
    Machines {
        #[command(subcommand)]
        command: MachinesCommand,
    },
    /// Module authoring and installation.
    Module {
        #[command(subcommand)]
        command: ModuleCommand,
    },
    /// Print the Orqella agent skill as text, or install it for local agents.
    Skill {
        /// Install the skill into the directories coding agents discover.
        #[arg(long)]
        install: bool,
        /// Install into this directory instead of the standard locations.
        #[arg(long, value_name = "DIR", requires = "install")]
        dir: Option<PathBuf>,
    },
    /// Start an AI module build against the running daemon.
    Build { prompt: String },
    /// Serve the Orqella MCP gateway over stdio.
    Mcp {
        /// Capability profile: read (default), dev, or admin.
        #[arg(long, default_value = "read", value_name = "PROFILE")]
        profile: String,
        /// Optional daemon base URL; defaults to the configured loopback origin.
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// Print an OpenCode MCP configuration snippet and exit.
        #[arg(long)]
        print_config: bool,
        /// Print a remote configuration snippet for the daemon's HTTP /mcp endpoint.
        #[arg(long)]
        print_http_config: bool,
    },
    /// Install or remove the per-user background service.
    Service {
        #[command(subcommand)]
        command: ServiceCommand,
    },
    /// Check for or apply daemon updates.
    Update {
        #[command(subcommand)]
        command: UpdateCommand,
    },
    /// Manage the dashboard shell bundle (list, check, update, install).
    Shell {
        #[command(subcommand)]
        command: ShellCommand,
    },
    /// Check the local installation.
    Doctor,
    /// Rotate this machine's peer API secret.
    RotatePeer,
    /// Remove the background service and optionally local Orqella state.
    Uninstall {
        /// Also delete config, module data, and daemon data.
        #[arg(long)]
        purge: bool,
        /// Do not prompt for confirmation.
        #[arg(long)]
        yes: bool,
    },
    /// Write a local backup zip or restore one.
    Backup {
        #[command(subcommand)]
        command: Option<BackupCommand>,
    },
    /// Write a redacted support bundle for troubleshooting.
    Support {
        output: Option<PathBuf>,
        /// Print the archive contents without writing a bundle.
        #[arg(long)]
        preview: bool,
        /// Include source files, which may contain private instructions.
        #[arg(long)]
        include_source: bool,
    },
}

#[derive(Subcommand)]
enum BackupCommand {
    /// Read back a backup and preview its contents without restoring it.
    Verify {
        /// Defaults to the newest normally named backup in your home directory.
        path: Option<PathBuf>,
    },
    /// Write a local backup zip (includes config, themes, state, modules, and module data).
    Create {
        /// Destination zip path. Defaults to ~/orqella-backup-<timestamp>.zip.
        output: Option<PathBuf>,
        /// Write a partial backup and list unverifiable dashboard releases.
        #[arg(long)]
        omit_damaged_shells: bool,
    },
    /// Restore config, themes, shells, modules and module data from a backup zip.
    Restore {
        /// Backup zip to restore. Defaults to the newest backup in the home directory.
        path: Option<PathBuf>,
        /// Do not prompt for confirmation.
        #[arg(long)]
        yes: bool,
        /// Skip writing a safety backup of the current state first.
        #[arg(long)]
        no_safety_backup: bool,
        /// Keep damaged dashboard files outside the restored store and omit them from the safety backup.
        #[arg(long)]
        quarantine_damaged_shells: bool,
        /// Confirm the reviewed list of active, pinned or known-good copies to set aside.
        #[arg(long, requires = "quarantine_damaged_shells")]
        confirm_protected_shells: Option<String>,
    },
}

#[derive(Subcommand)]
#[cfg(unix)]
enum HostsCommand {
    /// Print the optional Safari /etc/hosts block.
    Print,
    /// Add or refresh optional Safari hostnames in /etc/hosts.
    Install,
    /// Remove the optional Safari /etc/hosts block.
    Remove,
}

#[derive(Subcommand)]
enum TailnetCommand {
    /// Check Tailscale installation and sign-in without the Orqella daemon.
    Check {
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
        /// Exit nonzero unless Tailscale, HTTPS certificates, and Direct are ready.
        #[arg(long)]
        require: bool,
    },
    /// Show Tailscale and Direct readiness through the running daemon.
    Status {
        /// Print the raw daemon status as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List visible Tailscale devices and whether they are paired.
    Peers {
        /// Print the raw peer list as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Resolve a tailnet IP to its Tailscale identity.
    Whois {
        ip: String,
        /// Print the raw whois data as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Enable Direct and configure Orqella's Tailscale Serve entry.
    Enable,
    /// Disable Direct. Manual or shared Serve routes are left in place.
    Disable,
}

#[derive(Subcommand)]
enum MachinesCommand {
    /// List machines and their active transport.
    List {
        /// Print the raw machine list as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Remove the current Direct pairing; stop if it changes during removal.
    Remove { id: String },
}

#[derive(clap::Args)]
struct ChangeReview {
    /// Show source, customization, permissions and a confirmation digest without installing.
    #[arg(long, conflicts_with = "confirm")]
    preview: bool,
    /// Apply the exact plan returned by --preview, including a source switch or replacement.
    #[arg(long, value_name = "DIGEST")]
    confirm: Option<String>,
}

#[derive(Subcommand)]
enum ModuleCommand {
    /// Scaffold a new module.
    New {
        path: PathBuf,
        /// Choose page, card or both.
        #[arg(long, default_value = "page")]
        surface: String,
        #[arg(long)]
        force: bool,
    },
    /// Validate a module directory.
    Check {
        path: PathBuf,
        /// Exercise trusted local UI in a disposable Chromium fixture (requires Node and PLAYWRIGHT_MODULE).
        #[arg(long)]
        interactions: bool,
        /// Show the disposable preview and keep it open for inspection.
        #[arg(long)]
        preview: bool,
    },
    /// Install a module directory or git repository URL.
    Install {
        source: String,
        #[arg(long)]
        branch: Option<String>,
        /// Allow an unsigned git module. Local paths are always explicit trust.
        #[arg(long)]
        allow_unsigned: bool,
        #[command(flatten)]
        review: ChangeReview,
    },
    /// List installed modules.
    List,
    /// Print the module agent guide.
    Guide,
    /// Install a local copy and open its page or locate its card.
    Dev {
        path: PathBuf,
        /// Print the development link without launching a browser.
        #[arg(long)]
        no_open: bool,
    },
    /// Update from the module index or git upstream.
    Update {
        id: String,
        /// Allow an unsigned update.
        #[arg(long)]
        allow_unsigned: bool,
        #[command(flatten)]
        review: ChangeReview,
    },
    /// Commit the current module tree to its own git repository.
    Checkpoint { id: String, message: Option<String> },
    /// Remove an installed module, retaining its data for explicit recovery.
    Remove { id: String },
    /// List code rollback points and retained data snapshots.
    History,
    /// Preview a code rollback, or apply it with --confirm DIGEST.
    Restore {
        id: String,
        snapshot: String,
        #[arg(long)]
        confirm: Option<String>,
    },
    /// Restore retained data to the given installed source.
    RestoreData {
        id: String,
        snapshot: String,
        #[arg(long)]
        source: String,
        #[arg(long)]
        target_source: String,
    },
    /// Permanently delete a retained data snapshot.
    DeleteData {
        id: String,
        snapshot: String,
        #[arg(long)]
        source: String,
    },
    /// Export a module package to a file.
    Export {
        id: String,
        #[arg(required_unless_present = "preview")]
        output: Option<PathBuf>,
        /// Inspect the signed installed code and exclusions without writing a ZIP.
        #[arg(long, conflicts_with = "output")]
        preview: bool,
    },
    /// Import a module package file.
    Import { file: PathBuf },
    /// Push an installed module to a paired machine.
    Push { id: String, peer: String },
    /// Print this daemon's ML-DSA-65 module public key and fingerprint.
    Key,
    /// Trust a publisher public key (ML-DSA-65, hex).
    Trust {
        public_key: String,
        #[arg(long, default_value = "publisher")]
        label: String,
    },
    /// Sign a module directory in place with ML-DSA-65 (schema 2).
    Sign { path: PathBuf },
    /// Verify a module package file.
    Verify { file: PathBuf },
}

#[derive(Subcommand)]
enum ServiceCommand {
    Install,
    Uninstall,
    Status,
}

#[derive(Subcommand)]
enum ShellCommand {
    /// Create an independent shell project with a static web/ folder.
    Init {
        path: PathBuf,
        #[arg(long)]
        id: String,
        #[arg(long)]
        name: String,
    },
    /// Validate shell.json and print the complete public asset inventory.
    Inspect { path: PathBuf },
    /// Build a deterministic archive, checksum and signable manifest.
    Pack {
        path: PathBuf,
        #[arg(long)]
        output: Option<PathBuf>,
        /// Bind a passing shared-origin Connect report to this exact release.
        #[arg(long)]
        connect_report: Option<PathBuf>,
    },
    /// Verify the contents of an archive or bundle directory without installing it.
    Verify { path: PathBuf },
    /// Show the active shell version, source, and last update check.
    Status,
    /// Check the shell release repository for a newer bundle.
    Check,
    /// Verify and install the exact default shell release from `shell check`.
    Update {
        #[arg(long)]
        review: String,
    },
    /// Review a local package, then install the approved digest.
    Install {
        path: PathBuf,
        #[arg(long)]
        approve: Option<String>,
        /// Confirm the tested tree SHA-256 after reviewing an unsigned Connect report.
        #[arg(long, requires = "approve")]
        reviewed_connect: Option<String>,
        /// Also make this product the hub default.
        #[arg(long)]
        activate: bool,
    },
    /// Reinstall the exact signed generation and revision from `shell list`.
    Repair {
        key: String,
        #[arg(long)]
        revision: uuid::Uuid,
        #[arg(long)]
        generation: uuid::Uuid,
    },
    /// Convert a schema 1 archive or directory, defaulting to the old current pointer.
    Import {
        path: Option<PathBuf>,
        #[arg(long)]
        id: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        approve: Option<String>,
    },
    /// List installation keys, versions, and the registry revision.
    List,
    /// Review a signed publisher. Repeat with --approve DIGEST to install.
    Publisher {
        product: String,
        repository: String,
        key: String,
        #[arg(long)]
        approve: Option<String>,
    },
    /// Apply a reviewed management action as JSON, using the revision from list.
    Change {
        revision: uuid::Uuid,
        action: String,
    },
    /// Restore the embedded default and disable client overrides offline.
    Reset,
}

#[derive(Subcommand)]
enum UpdateCommand {
    /// Check the latest GitHub release for this platform.
    Check,
    /// Install the reviewed signed release, or finish a pending restart.
    Apply {
        /// Exact release review ID printed by `orqella update check`.
        #[arg(long)]
        review: Option<String>,
        #[arg(long)]
        parent_pid: Option<u32>,
    },
}

#[cfg(feature = "private-route")]
#[derive(clap::Args)]
struct RelayArgs {
    /// Require this dedicated turns:HOST:PORT?transport=tcp relay for the private route.
    #[arg(long, requires = "relay_password_file")]
    pair_relay: Option<String>,
    /// Protected hub.password on the hub, or client.password for connect.
    #[arg(long, requires = "pair_relay")]
    relay_password_file: Option<PathBuf>,
}

#[cfg(feature = "private-route")]
impl RelayArgs {
    fn load(self) -> Result<Option<orqella::private_route::PairRelay>> {
        match (self.pair_relay, self.relay_password_file) {
            (Some(url), Some(file)) => Ok(Some(orqella::private_route::PairRelay::from_file(
                url, &file,
            )?)),
            (None, None) => Ok(None),
            _ => bail!("provide both --pair-relay and --relay-password-file"),
        }
    }
}

#[cfg(feature = "private-route")]
#[derive(Subcommand)]
enum PrivateCommand {
    /// Check an operator's HTTPS mailbox before providing any credentials.
    CheckMailbox {
        origin: String,
        /// Also check this operator's turns:HOST:PORT?transport=tcp listener without credentials.
        #[arg(long)]
        pair_relay: Option<String>,
        /// Check an invitation listener before starting enrollment.
        #[arg(long, conflicts_with_all = ["web_origin", "hub"])]
        invite: bool,
        /// Check CORS for this exact pairing site on an active mailbox.
        #[arg(long, conflicts_with = "hub")]
        web_origin: Option<String>,
        /// Check only the active hub discovery challenge endpoint.
        #[arg(long)]
        hub: bool,
    },
    /// Hub: authorize one QR invitation in local Settings for five minutes.
    StageInvite {
        origin: String,
        owner_file: PathBuf,
        /// First check the invitation listener and optional relay without credentials.
        #[arg(long)]
        check: bool,
        /// Keep using this operator for hub discovery after approval.
        #[arg(long)]
        https_discovery: bool,
        #[command(flatten)]
        relay: RelayArgs,
    },
    /// Hub: show a five-minute phone invitation on a private terminal.
    Invite {
        name: String,
        origin: String,
        owner_file: PathBuf,
        /// First check the invitation listener and optional relay without credentials.
        #[arg(long)]
        check: bool,
        /// Keep using this operator for hub discovery after approval.
        #[arg(long)]
        https_discovery: bool,
        #[command(flatten)]
        relay: RelayArgs,
    },
    /// Client: create a ten-minute device request.
    Request { output: PathBuf },
    /// Hub: authorize full dashboard access for one verified device.
    Approve {
        input: PathBuf,
        fingerprint: String,
        name: String,
        output: PathBuf,
        /// Use a self-hosted HTTPS mailbox for hub discovery.
        #[arg(long)]
        hub_origin: Option<String>,
        #[command(flatten)]
        relay: RelayArgs,
    },
    /// Client: import a verified approval under a new profile name.
    Import {
        name: String,
        input: PathBuf,
        fingerprint: String,
    },
    /// Verify a Tailscale Serve destination against the paired hub key for Auto.
    LinkTailnet { name: String, origin: String },
    /// Client: open the dashboard and keep the local gateway running.
    Connect {
        name: String,
        #[command(flatten)]
        relay: RelayArgs,
        /// Use this exact HTTPS mailbox origin for private discovery during this run.
        #[arg(long, requires = "mailbox_token_file", conflicts_with = "tailscale")]
        mailbox_origin: Option<String>,
        /// Private file containing only this pair's mailbox bearer.
        #[arg(long, requires = "mailbox_origin")]
        mailbox_token_file: Option<PathBuf>,
        /// Write the sensitive one-use URL as a private JSON file instead of opening a browser.
        #[arg(long)]
        url_file: Option<PathBuf>,
        /// Prefer the last working route for a verified pair of destinations.
        #[arg(long, conflicts_with_all = ["url_file","tailscale"])]
        auto: bool,
        /// Use only the separately verified Tailscale Serve route.
        #[arg(long, conflicts_with = "url_file")]
        tailscale: bool,
        /// End the local gateway when its supervising Desktop process closes stdin.
        #[arg(long, hide = true, conflicts_with = "url_file")]
        supervised: bool,
    },
    /// Client: list imported profile names without revealing keys.
    Profiles,
    /// List the Desktop picker choices. No credentials or host addresses.
    Choices,
    /// Hub: list private devices and current revisions.
    Status,
    /// Hub: choose "local" or one exact HTTPS mailbox origin for an active device.
    Discovery {
        machine_id: String,
        revision: uuid::Uuid,
        destination: String,
    },
    /// Hub: require one TLS relay for this device, or restore the hub default.
    Relay {
        machine_id: String,
        revision: uuid::Uuid,
        /// turns:HOST:PORT?transport=tcp or default
        destination: String,
        /// Required for a relay URL. Omit for default.
        password_file: Option<PathBuf>,
    },
    /// Hub: create a new restricted mailbox directory for one active pairing.
    Mailbox {
        machine_id: String,
        revision: uuid::Uuid,
        directory: PathBuf,
    },
    /// Hub: disconnect a device and invalidate its sessions.
    Revoke {
        machine_id: String,
        revision: uuid::Uuid,
    },
}

#[cfg(feature = "private-route")]
async fn private_command(paths: &Paths, config: &Config, command: PrivateCommand) -> Result<()> {
    use orqella::private_route;
    use reqwest::Method;
    use serde_json::json;
    match command {
        PrivateCommand::CheckMailbox { .. } => unreachable!("mailbox checks precede hub setup"),
        PrivateCommand::StageInvite {
            origin,
            owner_file,
            check,
            https_discovery,
            relay,
        } => {
            let mut setup = private_route::Invitation::setup(&origin, &owner_file)?;
            setup.https_discovery = https_discovery;
            setup.pair_relay = relay.load()?;
            if check {
                setup.check_listeners().await?;
            }
            let result = daemon_json(
                paths,
                config,
                Method::POST,
                "/api/v1/private/stage",
                Some(serde_json::to_value(setup)?),
            )
            .await?;
            anyhow::ensure!(result["staged"] == true, "invitation was not staged");
            println!(
                "Open this hub with orqella open. Within five minutes, select Settings → General → Private network → Invite a phone and check {origin}."
            );
        }
        PrivateCommand::Invite {
            name,
            origin,
            owner_file,
            check,
            https_discovery,
            relay,
        } => {
            let relay = relay.load()?;
            let mut setup = private_route::Invitation::setup(&origin, &owner_file)?;
            setup.pair_relay = relay.clone();
            if check {
                setup.check_listeners().await?;
            }
            let invitation = private_route::Invitation::scan(setup, &name).await?;
            let request = invitation.confirm(&name).await?;
            let mut input = json!({"request":request,"name":name,"kind":"mobile"});
            if let Some(relay) = relay {
                input["pair_relay"] = json!(relay);
            }
            if https_discovery {
                input["hub_origin"] = origin.into();
            }
            let approval = daemon_json(
                paths,
                config,
                Method::POST,
                "/api/v1/private/approve",
                Some(input),
            )
            .await
            .context("Check private status and revoke any unexpected grant before restarting.")?;
            let digest = invitation.publish(approval).await.context(
                "Delivery uncertain. Revoke the new grant and retire the mailbox before starting over.")?;
            println!(
                "Compare this approval fingerprint on the phone before connecting:\n{digest}\nIf the phone did not receive it or the values differ, revoke the grant and retire the mailbox."
            );
        }
        PrivateCommand::Request { output } => println!(
            "Request fingerprint: {}",
            private_route::request(paths, &output)?
        ),
        PrivateCommand::Approve {
            input,
            fingerprint,
            name,
            output,
            hub_origin,
            relay,
        } => {
            if output.try_exists()? {
                bail!("approval output already exists");
            }
            let request = private_route::verify_file(&input, &fingerprint)?;
            let mut approval = json!({"request":request,"name":name});
            if let Some(relay) = relay.load()? {
                approval["pair_relay"] = json!(relay);
            }
            if let Some(origin) = hub_origin {
                approval["hub_origin"] = origin.into();
            }
            let reply = daemon_json(
                paths,
                config,
                Method::POST,
                "/api/v1/private/approve",
                Some(approval),
            )
            .await?;
            let digest = private_route::save_approval(&output, &reply).context(
                "Device approved but file not saved. Use private status and revoke before retrying.",
            )?;
            println!("Approval fingerprint: {digest}");
        }
        PrivateCommand::Import {
            name,
            input,
            fingerprint,
        } => {
            private_route::import(paths, &name, &input, &fingerprint)?;
            println!("Imported {name}. Use orqella private connect {name}");
        }
        PrivateCommand::LinkTailnet { name, origin } => {
            private_route::link_tailnet(paths, &name, &origin).await?;
            println!(
                "Verified the same hub on both routes. Use orqella private connect {name} --auto"
            );
        }
        PrivateCommand::Choices => println!(
            "{}",
            serde_json::to_string(&private_route::choices(paths)?)?
        ),
        PrivateCommand::Connect {
            name,
            relay,
            mailbox_origin,
            mailbox_token_file,
            url_file,
            auto,
            tailscale,
            supervised,
        } => {
            use private_route::Choice;
            let choice = if auto {
                Choice::Auto
            } else if tailscale {
                Choice::Tailscale
            } else {
                Choice::Private
            };
            anyhow::ensure!(
                !tailscale || relay.pair_relay.is_none(),
                "a dedicated relay is only for private connections"
            );
            let connect = private_route::connect(
                paths,
                &name,
                url_file.as_deref(),
                open_url,
                choice,
                relay
                    .pair_relay
                    .as_deref()
                    .zip(relay.relay_password_file.as_deref()),
                mailbox_origin.as_deref().zip(mailbox_token_file.as_deref()),
            );
            if supervised {
                let (tx, closed) = tokio::sync::oneshot::channel();
                std::thread::spawn(move || {
                    let _ = std::io::Read::read(&mut std::io::stdin(), &mut [0u8]);
                    let _ = tx.send(());
                });
                tokio::select! { biased; _=closed=>{},result=connect=>result? }
            } else {
                connect.await?
            }
        }
        PrivateCommand::Profiles => {
            println!(
                "{}",
                serde_json::to_string_pretty(&private_route::profiles(paths)?)?
            );
        }
        PrivateCommand::Discovery {
            machine_id,
            revision,
            destination,
        } => {
            let reply = daemon_json(paths, config, Method::POST, "/api/v1/private/discovery",
                Some(json!({"pairing":{"machine_id":machine_id,"revision":revision},"destination":destination}))).await?;
            anyhow::ensure!(reply["saved"] == true, "discovery setting was not saved");
            println!(
                "Saved {destination} for future offers from {machine_id}. Test a new login to verify connectivity."
            );
        }
        PrivateCommand::Relay {
            machine_id,
            revision,
            destination,
            password_file,
        } => {
            let choice = match (destination.as_str(), password_file) {
                ("default", None) => json!("default"),
                ("default", Some(_)) => bail!("omit the password file for default"),
                (_, None) => bail!("provide the protected hub.password file"),
                (_, Some(file)) => {
                    json!({"only":private_route::PairRelay::from_file(destination,&file)?})
                }
            };
            let reply=daemon_json(paths,config,Method::POST,"/api/v1/private/relay",
                Some(json!({"pairing":{"machine_id":machine_id,"revision":revision},"choice":choice}))).await?;
            anyhow::ensure!(reply["saved"] == true, "relay setting was not saved");
            println!(
                "Saved relay settings for future connections from {machine_id}. Existing sessions are unchanged."
            );
        }
        PrivateCommand::Mailbox {
            machine_id,
            revision,
            directory,
        } => {
            let keys = daemon_json(
                paths,
                config,
                Method::POST,
                "/api/v1/private/mailbox-keys",
                Some(json!({"machine_id": machine_id, "revision": revision})),
            )
            .await?;
            private_route::provision_mailbox(&directory, &machine_id, keys)?;
            println!(
                "Created client.pub, hub.pub and token. Deliver the credential privately. No service was started."
            );
        }
        PrivateCommand::Status => {
            let reply = daemon_json(paths, config, Method::GET, "/api/v1/pairing", None).await?;
            let devices: Vec<_> = reply["devices"]
                .as_array()
                .context("invalid device list")?
                .iter()
                .filter(|d| d["transport"] == "webrtc")
                .collect();
            println!("{}", serde_json::to_string_pretty(&devices)?);
        }
        PrivateCommand::Revoke {
            machine_id,
            revision,
        } => {
            if !machine_id.starts_with("rtc-") {
                bail!("expected a private device id");
            }
            daemon_json(
                paths,
                config,
                Method::POST,
                "/api/v1/pairing/revoke",
                Some(json!({"machine_id":machine_id,"revision":revision})),
            )
            .await?;
            println!("Revoked {machine_id}");
        }
    }
    Ok(())
}

fn init_logging() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("orqella=info")),
        )
        .with_target(false)
        .with_writer(std::io::stderr)
        // The fallback prints to the same stderr and can panic if the
        // launcher closed its pipe. Keep normal events and filters intact.
        .log_internal_errors(false)
        .compact()
        .init();
}

#[tokio::main]
async fn main() -> Result<()> {
    orqella::tls_provider()
        .install_default()
        .expect("install the TLS provider before creating clients");
    init_logging();
    let cli = Cli::parse();
    #[cfg(feature = "private-route")]
    if let Some(Command::Private {
        command:
            PrivateCommand::CheckMailbox {
                origin,
                pair_relay,
                invite,
                web_origin,
                hub,
            },
    }) = &cli.command
    {
        use orqella::private_route::{MailboxCheck, check_listeners};
        let check = if *invite {
            MailboxCheck::Invitation
        } else if *hub {
            MailboxCheck::Hub
        } else if let Some(site) = web_origin {
            MailboxCheck::Browser(site)
        } else {
            MailboxCheck::Client
        };
        let result = check_listeners(origin, check, pair_relay.as_deref()).await?;
        if pair_relay.is_some() {
            println!("Relay TLS verified. TURN authorization and allocation remain unchecked.");
        }
        println!(
            "{result} No credentials sent. Pairing, overlay delivery and ICE remain unchecked."
        );
        return Ok(());
    }
    if let Some(Command::Skill { install, dir }) = &cli.command {
        if *install {
            install_skill(dir.as_deref())?;
        } else {
            print!("{SKILL}");
        }
        return Ok(());
    }
    if let Some(Command::Backup { command: None }) = &cli.command {
        print_backup_help()?;
        return Ok(());
    }
    // Author tooling must work without creating, migrating or opening a hub.
    if let Some(Command::Shell { command }) = &cli.command {
        use orqella::shells::package;
        let manifest = match command {
            ShellCommand::Init { path, id, name } => return package::init(path, id, name),
            ShellCommand::Inspect { path } => Some(package::build(path, None)?),
            ShellCommand::Pack {
                path,
                output,
                connect_report,
            } => Some(package::pack(
                path,
                Some(output.as_deref().unwrap_or(&if path.is_dir() {
                    path.join("dist")
                } else {
                    path.with_file_name("dist")
                })),
                connect_report.as_deref(),
            )?),
            ShellCommand::Verify { path } => Some(package::verify(path)?),
            _ => None,
        };
        if let Some(manifest) = manifest {
            println!("{}", serde_json::to_string_pretty(&manifest)?);
            return Ok(());
        }
    }
    let paths = Paths::discover()?;
    backup::recover_interrupted_restore(&paths)?;
    if let Some(Command::Shell { command }) = &cli.command {
        use orqella::shells::store;
        let state = match command {
            ShellCommand::Reset => Some(store::reset(&paths)?),
            ShellCommand::List => Some(store::Registry::read(&paths)?),
            ShellCommand::Change { revision, action } => Some(store::change(
                &paths,
                *revision,
                serde_json::from_str(action)?,
            )?),
            _ => None,
        };
        if let Some(registry) = state {
            let summary = registry.summary(&paths);
            if summary["history_state"] == "pending" {
                eprintln!(
                    "Signed dashboard history is unavailable. Earlier downgrades or reuse of a version with different content may go undetected. Quarantined files remain in data/shell-quarantine, outside backups. To acknowledge this loss without approving any publisher: orqella shell change {} '{{\"action\":\"acknowledge_history_loss\"}}'",
                    registry.revision
                );
            }
            println!("{}", serde_json::to_string_pretty(&summary)?);
            return Ok(());
        }
    }
    if let Some(Command::Backup {
        command: Some(command),
    }) = &cli.command
    {
        // Backup create and restore do not depend on a healthy config.
        // Restore in particular must work when config.toml is corrupt.
        match command {
            BackupCommand::Verify { path } => {
                let source = match path {
                    Some(path) => path.clone(),
                    None => latest_backup_path()?,
                };
                let summary = backup::verify_backup(&source)?;
                print_backup_summary(&source, &summary);
                println!(
                    "verified    archive contents readable. No files restored. Rehearse on an isolated installation before relying on it."
                );
            }
            BackupCommand::Create {
                output,
                omit_damaged_shells,
            } => {
                if !paths.config_file.is_file() {
                    Config::load_or_create(&paths)
                        .context("could not create the initial Orqella config for the backup")?;
                }
                backup_create(&paths, output.clone(), *omit_damaged_shells)?;
            }
            BackupCommand::Restore {
                path,
                yes,
                no_safety_backup,
                quarantine_damaged_shells,
                confirm_protected_shells,
            } => {
                // Read the current config without migrating or rewriting it:
                // the restore should preserve exactly what is on disk until the
                // archive replaces it.
                let config = std::fs::read_to_string(&paths.config_file)
                    .ok()
                    .and_then(|raw| match toml::from_str::<Config>(&raw) {
                        Ok(config) => Some(config),
                        Err(error) => {
                            eprintln!("warning: could not parse the current config: {error:#}");
                            None
                        }
                    })
                    .unwrap_or_default();
                backup_restore(
                    &paths,
                    &config,
                    path.clone(),
                    *yes,
                    *no_safety_backup,
                    *quarantine_damaged_shells,
                    confirm_protected_shells.as_deref(),
                )
                .await?;
            }
        }
        return Ok(());
    }
    let mut config = Config::load_or_create(&paths)?;
    if let Ok(command) = std::env::var("ORQELLA_AGENT_COMMAND")
        && !command.trim().is_empty()
    {
        if command != config.agent.command && config.agent_has_credentials() {
            eprintln!(
                "Ignoring ORQELLA_AGENT_COMMAND: replace or remove saved Build credentials in Settings → Agents first."
            );
        } else {
            config.agent.command = command;
        }
    }
    match cli.command.unwrap_or(Command::Serve {
        port: None,
        no_dashboard: false,
    }) {
        Command::Serve { port, no_dashboard } => {
            http::serve(config, paths, port, no_dashboard).await?;
        }
        Command::Open {
            no_open,
            focus,
            node,
        } => {
            let origin = config.origin();
            #[cfg(target_os = "macos")]
            let origin = if orqella::hosts::missing(&config).is_empty() {
                origin
            } else {
                let loopback = config.loopback_origin();
                eprintln!("note: optional Safari host entries are missing; using {loopback}");
                eprintln!(
                    "      run `orqella hosts install` for the canonical origin and full app surfaces"
                );
                loopback
            };
            let origin = if let Some(module) = focus {
                let node = node.as_deref().unwrap_or("local");
                util::validate_module_id(&module)?;
                util::validate_module_id(node)?;
                util::validate_module_id(&config.machine_id)?;
                format!(
                    "{}/?focus={module}&focusNode={node}&focusHub={}",
                    origin.trim_end_matches('/'),
                    config.machine_id
                )
            } else {
                origin
            };
            println!("{origin}");
            if !no_open {
                open_url(&bootstrap_url(&paths, &origin));
            }
        }
        Command::Setup {
            no_agent_harness,
            no_grant,
            no_restart,
            install_opencode,
            status,
            needs_opencode,
            json,
        } => {
            setup_command(
                &paths,
                &mut config,
                orqella::setup::SetupOptions {
                    agent_harness: !no_agent_harness,
                    grant_permissions: !no_grant,
                    install_opencode,
                    status_only: status,
                    no_restart,
                },
                needs_opencode,
                json,
            )
            .await?
        }
        #[cfg(unix)]
        Command::Hosts { command } => hosts_command(command, &config)?,
        Command::Tailnet { command } => tailnet_command(&paths, &config, command).await?,
        #[cfg(feature = "private-route")]
        Command::Private { command } => private_command(&paths, &config, command).await?,
        Command::Pair {
            connect,
            url,
            source_url,
            transport,
        } => pair_command(&paths, &config, connect, url, source_url, transport).await?,
        Command::Machines { command } => machines_command(&paths, &config, command).await?,
        Command::Module { command } => module_command(command, paths, config).await?,
        // Handled before path discovery so printing or installing the skill
        // does not create Orqella config or data directories.
        Command::Skill { install, dir } => {
            if install {
                install_skill(dir.as_deref())?;
            } else {
                print!("{SKILL}");
            }
        }
        Command::Build { prompt } => build_command(prompt, config, paths.clone()).await?,
        Command::Mcp {
            profile,
            url,
            print_config,
            print_http_config,
        } => {
            if print_config && print_http_config {
                bail!("choose either --print-config or --print-http-config");
            }
            if print_http_config {
                orqella::mcp::print_http_config(&paths, &config)?;
            } else if print_config {
                orqella::mcp::print_config(&profile, url.as_deref())?;
            } else {
                orqella::mcp::run_stdio(&paths, &config, &profile, url).await?
            }
        }
        Command::Service { command } => service_command(command, &config)?,
        Command::Update { command } => match command {
            UpdateCommand::Check => {
                let config = config.clone();
                let paths = paths.clone();
                let value =
                    tokio::task::spawn_blocking(move || orqella::update::check(&config, &paths))
                        .await
                        .context("update check task failed")??;
                println!("{}", serde_json::to_string_pretty(&value)?);
            }
            UpdateCommand::Apply { parent_pid, review } => {
                let config = config.clone();
                let paths = paths.clone();
                tokio::task::spawn_blocking(move || {
                    orqella::update::apply(&config, &paths, parent_pid, review.as_deref())
                })
                .await
                .context("update task failed")??;
            }
        },
        Command::Shell { command } => shell_command(command, &paths, &config).await?,
        Command::Doctor => doctor(paths, config).await?,
        Command::RotatePeer => peer_rotate(paths, config).await?,
        Command::Uninstall { purge, yes } => uninstall(paths, &config, purge, yes)?,
        Command::Backup { .. } => {
            unreachable!("backup commands are handled before config loading")
        }
        Command::Support {
            output,
            preview,
            include_source,
        } => {
            if preview {
                for name in backup::support_preview(&paths, include_source)? {
                    println!("{name}");
                }
                return Ok(());
            }
            let destination = output.unwrap_or_else(|| default_archive_path("support"));
            let written = if include_source {
                backup::create_support_bundle_with_source(&paths, &config, &destination, true)?
            } else {
                backup::create_support_bundle(&paths, &config, &destination)?
            };
            println!("support bundle written to {}", written.display());
        }
    }
    Ok(())
}

#[cfg(unix)]
fn hosts_command(command: HostsCommand, config: &Config) -> Result<()> {
    match command {
        HostsCommand::Print => print!("{}", orqella::hosts::block(config)),
        HostsCommand::Install => orqella::hosts::install(config)?,
        HostsCommand::Remove => orqella::hosts::remove(config)?,
    }
    Ok(())
}

fn local_client() -> reqwest::Client {
    reqwest::Client::builder()
        .tls_certs_only([])
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build loopback daemon client")
}

fn admin_header(paths: &Paths) -> String {
    std::fs::read_to_string(paths.data_dir.join("admin.token"))
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_default()
}

async fn daemon_json(
    paths: &Paths,
    config: &Config,
    method: reqwest::Method,
    path: &str,
    body: Option<serde_json::Value>,
) -> Result<serde_json::Value> {
    let url = format!(
        "{}{}",
        config.loopback_origin().trim_end_matches('/'),
        if path.starts_with('/') {
            path.to_string()
        } else {
            format!("/{path}")
        }
    );
    let mut request = local_client()
        .request(method, &url)
        .header("X-Orqella", "1")
        .header("X-Orqella-Admin-Token", admin_header(paths));
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request
        .send()
        .await
        .with_context(|| format!("could not reach the daemon at {url}"))?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        bail!("daemon returned {status}: {}", text.trim());
    }
    if text.trim().is_empty() {
        return Ok(serde_json::Value::Null);
    }
    serde_json::from_str(&text).context("daemon returned invalid JSON")
}

fn tailnet_status_lines(value: &serde_json::Value) -> Vec<String> {
    let enabled = value["enabled"].as_bool().unwrap_or(false);
    if !enabled {
        return vec!["tailnet     disabled".into()];
    }
    let installed = value["installed"].as_bool().unwrap_or(true);
    let running = value["running"].as_bool().unwrap_or(false);
    let serve_configured = value["serve_configured"].as_bool().unwrap_or(false);
    let serve_url = value["serve_url"].as_str().unwrap_or("").trim();
    let tailnet = value["tailnet"].as_str().unwrap_or("").trim();
    let error = value["error"].as_str().unwrap_or("").trim();
    let peers = value["peers"].as_array().cloned().unwrap_or_default();
    let paired = peers
        .iter()
        .filter(|peer| peer["paired"].as_bool().unwrap_or(false))
        .count();
    let fleet = peers
        .iter()
        .filter(|peer| peer["fleet"].as_bool().unwrap_or(false))
        .count();
    let online = peers
        .iter()
        .filter(|peer| peer["online"].as_bool().unwrap_or(false))
        .count();
    let port = value["serve_port"].as_u64().unwrap_or(9443);

    let mut lines = Vec::new();
    if !installed {
        lines.push("tailnet     Tailscale is not installed".into());
        lines.push("hint        install Tailscale, sign in, then enable Direct".into());
        return lines;
    }
    if !running {
        lines.push("tailnet     enabled but Tailscale is not connected".into());
        if !error.is_empty() {
            lines.push(format!("detail      {error}"));
        }
        lines.push("hint        start Tailscale, then retry setup in Settings → General".into());
    } else if !error.is_empty() {
        lines.push(format!("tailnet     unavailable: {error}"));
        lines.push("hint        finish Tailscale setup, then retry in Settings → General".into());
    } else {
        let label = if tailnet.is_empty() {
            "connected".to_string()
        } else {
            format!("connected · {tailnet}")
        };
        lines.push(format!("tailnet     {label}"));
        if serve_configured {
            lines.push(format!("serve       {serve_url}"));
        } else {
            lines.push(format!(
                "serve       not configured (Orqella uses port {port})"
            ));
            lines.push("hint        retry setup in Settings → General".into());
        }
    }
    lines.push(format!(
        "peers       {paired} paired · {fleet} fleet · {online} online of {}",
        peers.len()
    ));
    lines
}

async fn tailnet_command(paths: &Paths, config: &Config, command: TailnetCommand) -> Result<()> {
    match command {
        TailnetCommand::Check { json, require } => {
            let report = orqella::setup::detect_tailscale(config).await;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                for line in orqella::setup::tailscale_lines(&report) {
                    println!("{line}");
                }
            }
            if require && !orqella::setup::tailscale_ready(&report) {
                std::process::exit(1);
            }
        }
        TailnetCommand::Status { json } => {
            let value =
                daemon_json(paths, config, reqwest::Method::GET, "/api/v1/tailnet", None).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                for line in tailnet_status_lines(&value) {
                    println!("{line}");
                }
            }
        }
        TailnetCommand::Peers { json } => {
            let value = daemon_json(
                paths,
                config,
                reqwest::Method::GET,
                "/api/v1/tailnet/peers",
                None,
            )
            .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&value)?);
                return Ok(());
            }
            let peers = value.as_array().cloned().unwrap_or_default();
            if peers.is_empty() {
                println!("no Tailscale peers are visible");
                return Ok(());
            }
            for peer in peers {
                let hostname = peer["hostname"].as_str().unwrap_or("").trim();
                let dns_name = peer["dns_name"].as_str().unwrap_or("").trim();
                let state = if peer["online"].as_bool().unwrap_or(false) {
                    "online"
                } else {
                    "offline"
                };
                let paired = if peer["paired"].as_bool().unwrap_or(false) {
                    " paired"
                } else {
                    ""
                };
                let fleet = if peer["fleet"].as_bool().unwrap_or(false) {
                    " fleet"
                } else {
                    ""
                };
                let protocol = match peer["hybrid_handshake"].as_bool() {
                    Some(true) => " · hybrid PQ WireGuard",
                    Some(false) => " · classical WireGuard",
                    None => "",
                };
                println!("{hostname:<24} {dns_name:<48} {state}{paired}{fleet}{protocol}");
            }
        }
        TailnetCommand::Whois { ip, json } => {
            let identity = orqella::tailnet::whois(&ip).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&identity)?);
            } else {
                println!("node        {} ({})", identity.hostname, identity.node_id);
                println!("dns         {}", identity.dns_name);
                println!(
                    "user        {} <{}>",
                    identity.display_name, identity.login_name
                );
                println!("addresses   {}", identity.addresses.join(", "));
                if !identity.tags.is_empty() {
                    println!("tags        {}", identity.tags.join(", "));
                }
                println!("authorized  {}", identity.machine_authorized);
            }
        }
        kind @ (TailnetCommand::Enable | TailnetCommand::Disable) => {
            let enable = matches!(kind, TailnetCommand::Enable);
            let value = daemon_json(
                paths,
                config,
                reqwest::Method::POST,
                if enable {
                    "/api/v1/tailnet/enable"
                } else {
                    "/api/v1/tailnet/disable"
                },
                Some(serde_json::json!({})),
            )
            .await?;
            for line in tailnet_status_lines(&value) {
                println!("{line}");
            }
            if !enable {
                println!(
                    "hint        Manual or shared routes may still expose the hub. Remove forwarding in Tailscale to stop it."
                );
            }
        }
    }
    Ok(())
}

async fn pair_command(
    paths: &Paths,
    config: &Config,
    connect: Option<String>,
    url: Option<String>,
    source_url: Option<String>,
    transport: String,
) -> Result<()> {
    let transport = transport.trim().to_ascii_lowercase();
    if !matches!(transport.as_str(), "direct" | "tailnet") {
        bail!("--transport must be direct or tailnet");
    }
    if let Some(code) = connect {
        let target_url = url.context("--url is required with --connect")?;
        let mut body = serde_json::json!({
            "code": code,
            "target_url": target_url,
            "transport": transport,
        });
        if let Some(source_url) = source_url {
            body["source_url"] = serde_json::Value::String(source_url);
        }
        let value = daemon_json(
            paths,
            config,
            reqwest::Method::POST,
            "/api/v1/pairing/connect",
            Some(body),
        )
        .await?;
        let target = &value["target"];
        println!(
            "paired      {} ({})",
            target["name"].as_str().unwrap_or("machine"),
            target["machine_id"].as_str().unwrap_or("unknown")
        );
        return Ok(());
    }
    if url.is_some() || source_url.is_some() {
        bail!("--url and --source-url require --connect");
    }
    let value = daemon_json(
        paths,
        config,
        reqwest::Method::POST,
        "/api/v1/pairing/start",
        Some(serde_json::json!({})),
    )
    .await?;
    println!("code        {}", value["code"].as_str().unwrap_or(""));
    println!(
        "expires     {} seconds",
        value["expires_in_secs"].as_u64().unwrap_or(300)
    );
    println!(
        "machine     {} ({})",
        value["name"].as_str().unwrap_or("this machine"),
        value["machine_id"].as_str().unwrap_or("unknown")
    );
    if let Ok(tailnet) =
        daemon_json(paths, config, reqwest::Method::GET, "/api/v1/tailnet", None).await
        && tailnet["running"] == true
        && tailnet["error"].is_null()
        && tailnet["serve_configured"] == true
    {
        println!(
            "url         {}",
            tailnet["serve_url"].as_str().unwrap_or("")
        );
    }
    println!(
        "next        on the other machine: orqella pair --connect <code> --url <url> --transport {transport}"
    );
    Ok(())
}

async fn machines_command(paths: &Paths, config: &Config, command: MachinesCommand) -> Result<()> {
    match command {
        MachinesCommand::List { json } => {
            let value =
                daemon_json(paths, config, reqwest::Method::GET, "/api/v1/peers", None).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&value)?);
                return Ok(());
            }
            let machines = value.as_array().cloned().unwrap_or_default();
            if machines.is_empty() {
                println!("no machines configured");
                return Ok(());
            }
            for machine in machines {
                let id = machine["id"].as_str().unwrap_or("");
                let name = machine["name"].as_str().unwrap_or("");
                let online = if machine["online"].as_bool().unwrap_or(false) {
                    "online"
                } else {
                    "offline"
                };
                let transports = machine["transports"]
                    .as_array()
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(serde_json::Value::as_str)
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .unwrap_or_default();
                let active = machine["active_transport"].as_str().unwrap_or("");
                println!("{id:<24} {name:<28} {online:<7} {transports:<16} {active}");
            }
        }
        MachinesCommand::Remove { id } => {
            let devices =
                daemon_json(paths, config, reqwest::Method::GET, "/api/v1/pairing", None).await?;
            let mut matches = devices["devices"]
                .as_array()
                .context("invalid paired device list")?
                .iter()
                .filter(|device| device["machine_id"] == id && device["revoked"] == false);
            let device = matches.next().context("no active pairing for this ID")?;
            if matches.next().is_some() {
                bail!("ambiguous pairing; review paired devices on the hub");
            }
            let revision = device["revision"]
                .as_str()
                .and_then(|s| s.parse::<uuid::Uuid>().ok())
                .context("update the daemon before removing paired devices")?;
            let result = daemon_json(
                paths,
                config,
                reqwest::Method::POST,
                "/api/v1/pairing/revoke",
                Some(serde_json::json!({ "machine_id": id, "revision": revision })),
            )
            .await?;
            if result["ok"] != true
                || result["machine_id"] != id
                || result["revision"] != device["revision"]
            {
                bail!("removal unconfirmed; review paired devices on the hub");
            }
            println!("removed     {id}");
        }
    }
    Ok(())
}

/// Resolve a local module source against the CLI caller's directory.
///
/// The daemon resolves paths against its own working directory, which is not
/// the directory the user ran the command from (especially for a service).
fn absolute_local_path(path: impl AsRef<Path>) -> Result<PathBuf> {
    let path = path.as_ref();
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .context("could not determine the current directory")?
            .join(path)
    };
    absolute
        .canonicalize()
        .with_context(|| format!("could not resolve module directory {}", absolute.display()))
}

async fn lifecycle_command(paths: &Paths, config: &Config, body: serde_json::Value) -> Result<()> {
    let outcome = match body["action"].as_str() {
        Some("restore_data") => "restored data for",
        Some("restore") => "restored code for",
        Some("update") => "updated",
        _ => "installed",
    };
    let result = daemon_json(
        paths,
        config,
        reqwest::Method::POST,
        "/api/v1/modules/lifecycle",
        Some(body),
    )
    .await?;
    if result["plan"].is_object() {
        println!("{}", serde_json::to_string_pretty(&result["plan"])?);
    } else if let Some(id) = result["module"]["id"].as_str() {
        println!("{outcome} {id}");
        if let Some(error) = result["sidecar_error"].as_str() {
            bail!("sidecar needs attention: {error}");
        }
    } else {
        println!("{}", serde_json::to_string_pretty(&result)?);
    }
    Ok(())
}

async fn module_command(command: ModuleCommand, paths: Paths, config: Config) -> Result<()> {
    use serde_json::json;
    match command {
        ModuleCommand::New { path, force, surface } => scaffold_module(&path, force, &surface)?,
        ModuleCommand::Check { path, interactions, preview } => {
            let manifest = check_module(&path)?;
            if interactions || preview {
                check_interactions(&path, &manifest, preview)?;
            }
        }
        ModuleCommand::Install {
            source,
            branch,
            allow_unsigned,
            review,
        } => {
            let client = local_client();
            let url = format!("{}api/v1/modules/install", config.loopback_origin());
            let remote = modules::git::is_remote(&source);
            let local_path = if remote {
                None
            } else {
                Some(absolute_local_path(&source)?)
            };
            let body = if let Some(path) = &local_path {
                serde_json::json!({ "path": path.display().to_string() })
            } else {
                serde_json::json!({
                    "url": source,
                    "branch": branch.clone().unwrap_or_default(),
                    "allow_unsigned": allow_unsigned
                })
            };
            if review.preview || review.confirm.is_some() {
                let mut change = body;
                change["action"] = json!("install");
                change["preview"] = json!(review.preview);
                change["confirmation"] = json!(review.confirm.unwrap_or_default());
                return lifecycle_command(&paths, &config, change).await;
            }
            let response = client
                .post(url)
                .header("X-Orqella", "1")
                .header("X-Orqella-Admin-Token", admin_header(&paths))
                .json(&body)
                .send()
                .await;
            match response {
                Ok(response) if response.status().is_success() => {
                    let body: serde_json::Value = response.json().await?;
                    let module = &body["module"];
                    if !module["id"].is_string() {
                        bail!("daemon did not confirm module installation");
                    }
                    println!(
                        "installed {} {} ({})",
                        module["name"].as_str().unwrap_or("module"),
                        module["version"].as_str().unwrap_or(""),
                        module["id"].as_str().unwrap_or("")
                    );
                    if let Some(error) = body["sidecar_error"].as_str() {
                        bail!("installed but sidecar needs attention: {error}");
                    }
                }
                Ok(response) => bail!(
                    "install failed: {} {}",
                    response.status(),
                    response.text().await.unwrap_or_default()
                ),
                Err(error) if !error.is_connect() => return Err(error.into()),
                Err(_) => {
                    let store = modules::ModuleStore::load(paths).await?;
                    store.set_trusted_keys(config.trusted_module_keys.clone());
                    let installed = if let Some(path) = &local_path {
                        store.install_from_path(path)?
                    } else {
                        store.install_from_source_with_options(
                            &source,
                            branch.as_deref(),
                            allow_unsigned,
                        )?
                    };
                    println!(
                        "installed {} {} ({}); start the daemon to use it",
                        installed.manifest.name, installed.manifest.version, installed.manifest.id
                    );
                }
            }
        }
        ModuleCommand::Update { id, allow_unsigned, review } => {
            if review.preview || review.confirm.is_some() {
                return lifecycle_command(&paths, &config, json!({
                    "action":"update", "id":id, "allow_unsigned":allow_unsigned,
                    "preview":review.preview, "confirmation":review.confirm.unwrap_or_default()
                })).await;
            }
            let client = local_client();
            let url = format!("{}api/v1/modules/{}/update", config.loopback_origin(), id);
            match client
                .post(url)
                .header("X-Orqella", "1")
                .header("X-Orqella-Admin-Token", admin_header(&paths))
                .json(&serde_json::json!({ "allow_unsigned": allow_unsigned }))
                .send()
                .await
            {
                Ok(response) if response.status().is_success() => {
                    let body: serde_json::Value = response.json().await?;
                    let module = &body["module"];
                    if module["id"] != id {
                        bail!("daemon did not confirm update of {id}");
                    }
                    if let Some(error) = body["sidecar_error"].as_str() {
                        bail!("updated {id} but sidecar needs attention: {error}");
                    }
                    println!(
                        "updated {} {} ({})",
                        module["name"].as_str().unwrap_or("module"),
                        module["version"].as_str().unwrap_or(""),
                        module["id"].as_str().unwrap_or(&id)
                    );
                }
                Ok(response) => bail!(
                    "update failed: {} {}",
                    response.status(),
                    response.text().await.unwrap_or_default()
                ),
                Err(error) if !error.is_connect() => return Err(error.into()),
                Err(_) => {
                    let store = modules::ModuleStore::load(paths).await?;
                    store.set_trusted_keys(config.trusted_module_keys.clone());
                    if store.get(&id).is_some_and(|m| m.state.source.starts_with("index:")) {
                        bail!("start the daemon to update {id} from the module index");
                    }
                    let updated = store.update_from_git_with_options(&id, allow_unsigned)?;
                    println!(
                        "updated {} {} ({}); start the daemon to use it",
                        updated.manifest.name, updated.manifest.version, updated.manifest.id
                    );
                }
            }
        }
        ModuleCommand::Checkpoint { id, message } => {
            let client = local_client();
            let url = format!("{}api/v1/modules/{}/checkpoint", config.loopback_origin(), id);
            let payload = serde_json::json!({ "message": message.unwrap_or_default() });
            match client
                .post(url)
                .header("X-Orqella", "1")
                .header("X-Orqella-Admin-Token", admin_header(&paths))
                .json(&payload)
                .send()
                .await
            {
                Ok(response) if response.status().is_success() => println!("checkpointed {id}"),
                Ok(response) => bail!(
                    "checkpoint failed: {} {}",
                    response.status(),
                    response.text().await.unwrap_or_default()
                ),
                Err(error) if !error.is_connect() => return Err(error.into()),
                Err(_) => {
                    let store = modules::ModuleStore::load(paths).await?;
                    store.checkpoint(&id, payload["message"].as_str().filter(|s| !s.trim().is_empty()).unwrap_or("Checkpoint from orqella CLI"))?;
                    println!("checkpointed {id}; start the daemon to use it");
                }
            }
        }
        ModuleCommand::List => {
            let store = modules::ModuleStore::load(paths).await?;
            for module in store.list() {
                println!(
                    "{:<24} {:<12} {:<8} {}",
                    module.manifest.id,
                    module.manifest.version,
                    if module.enabled {
                        "enabled"
                    } else {
                        "disabled"
                    },
                    module.manifest.name
                );
            }
        }
        ModuleCommand::Guide => {
            println!("{}", include_str!("../docs/MODULE_AGENT.md"));
        }
        ModuleCommand::Dev { path, no_open } => {
            let manifest = modules::Manifest::load(&path)?;
            let path = absolute_local_path(path)?;
            let lifecycle = "/api/v1/modules/lifecycle";
            let preview = daemon_json(&paths, &config, reqwest::Method::POST, lifecycle,
                Some(json!({"action":"install", "path":path, "preview":true}))).await?;
            let plan = &preview["plan"];
            let source = format!("local:{}", path.display());
            if plan["id"] != manifest.id || plan["source"] != source || plan["version"] != manifest.version
                || !plan["confirmation"].as_str().is_some_and(|s| s.len() == 64)
            {
                bail!("could not verify the local change plan; check the source and daemon");
            }
            eprintln!("{} → {} on this computer ({})", path.display(), manifest.id, config.machine_id);
            if let Some(files) = plan["changed_files"].as_array() {
                for file in files.iter().filter_map(|v| v.as_str()) {
                    eprintln!("  {}", file.escape_default());
                }
            }
            if !matches!(plan["action"].as_str(), Some("install" | "update"))
                || plan["customized"] != false || plan["source_changed"] != false
                || plan["signer_changed"] != false
                || (plan["action"] == "update" && plan["previous_source"] != source)
            {
                bail!("stopped before replacing customized code or another source. Inspect the installed copy and run `orqella module install <folder> --preview` to review replacement, settings and access");
            }
            let result = daemon_json(&paths, &config, reqwest::Method::POST,
                lifecycle, Some(json!({ "action":"install", "path": path, "confirmation":plan["confirmation"] }))).await
                .context("check the installed copy and module history before retrying")?;
            if result["ok"] != true || result["module"]["id"] != manifest.id || result["module"]["source"] != source {
                bail!("installation unconfirmed for {}; check module history before retrying", manifest.id);
            }
            if let Some(error) = result["sidecar_error"].as_str() {
                bail!("installed but sidecar needs attention: {error}");
            }
            let page = development_url(&config.origin(), &manifest);
            eprintln!("Installed {} ({}) from {} on this computer.", manifest.name, manifest.id, path.display());
            if result["module"]["enabled"] != true {
                eprintln!("Disabled. Enable in Settings → Apps (formerly Modules) before opening.");
            } else if result["module"]["backend"] == "sidecar" {
                eprintln!("Enabled. Check helper access and readiness in Settings → Apps (formerly Modules).");
            } else {
                eprintln!("Enabled. Open the link to check the installed UI.");
            }
            eprintln!("Re-run `orqella module dev` with this folder after each source edit, including UI changes.");
            if manifest.entry.is_none() {
                eprintln!("Card only: look for {} on a board. If missing, open a board → Edit → Cards, or create one in Settings → Boards (formerly Dashboards).", manifest.name);
            }
            println!("{page}");
            if !no_open {
                open_url(&bootstrap_url(&paths, &page));
            }
        }
        ModuleCommand::History => lifecycle_command(&paths, &config, json!({"action":"history"})).await?,
        ModuleCommand::Restore { id, snapshot, confirm } => lifecycle_command(&paths, &config, json!({
            "action":"restore", "id":id, "snapshot":snapshot, "preview":confirm.is_none(),
            "confirmation":confirm.unwrap_or_default()
        })).await?,
        ModuleCommand::RestoreData { id, snapshot, source, target_source } =>
            lifecycle_command(&paths, &config, json!({
                "action":"restore_data", "id":id, "snapshot":snapshot, "source":source, "target_source":target_source
            })).await?,
        ModuleCommand::DeleteData { id, snapshot, source } =>
            lifecycle_command(&paths, &config, json!({
                "action":"delete_data", "id":id, "snapshot":snapshot, "source":source
            })).await?,
        ModuleCommand::Remove { id } => {
            // Legacy DELETE could destroy data. Only ask a daemon with the
            // lifecycle contract, and never retry a lost response as DELETE.
            let result = daemon_json(&paths, &config, reqwest::Method::POST,
                "/api/v1/modules/lifecycle", Some(json!({"action":"remove", "id":id}))).await?;
            if result["kept_data"] != true {
                bail!("daemon did not confirm data retention for {id}; check module history");
            }
            println!("removed {id}; retained data is listed by `orqella module history`");
        }
        ModuleCommand::Export { id, output, preview } => {
            util::validate_module_id(&id)?;
            let client = local_client();
            let url = format!("{}/api/v1/modules/{}/export", config.origin(), id);
            let response = client
                .get(url)
                .header("X-Orqella-Admin-Token", admin_header(&paths))
                .send()
                .await?;
            if !response.status().is_success() {
                bail!(
                    "export failed: {}",
                    response.text().await.unwrap_or_default()
                );
            }
            let bytes = response.bytes().await?;
            if preview {
                let tree = modules::package::import(&bytes)?;
                let root = tree.path();
                let manifest = modules::Manifest::load(root)?;
                if manifest.id != id {
                    bail!("exported module ID changed");
                }
                let report = modules::signing::verify_tree(root, &[], false, true)?;
                println!("Installed code: {id} v{} on {}", manifest.version, config.machine_id);
                println!("Signer: {}", report.fingerprint.context("missing signer")?);
                println!("Revision: {}", modules::signing::digest_tree(root)?);
                println!("Includes uncommitted installed edits. Check every file for secrets, private prompts and local paths before sharing.");
                println!("Excluded: root data/, settings, grants, .git, .config, .cache, .local, target, node_modules, .venv, __pycache__ and sidecar.log. A new package signature accompanies these files:");
                for file in modules::signing::distribution_files(root)? {
                    println!("  {file:?}");
                }
            } else {
                let output = output.context("provide a ZIP destination or --preview")?;
                std::fs::write(&output, bytes)?;
                println!("exported {id} to {}", output.display());
            }
        }
        ModuleCommand::Import { file } => {
            let bytes = std::fs::read(&file)?;
            let client = local_client();
            let url = format!("{}/api/v1/modules/import", config.origin());
            let response = client
                .post(url)
                .header("X-Orqella", "1")
                .header("X-Orqella-Admin-Token", admin_header(&paths))
                .header("Content-Type", "application/zip")
                .body(bytes)
                .send()
                .await?;
            if !response.status().is_success() {
                bail!(
                    "import failed: {}",
                    response.text().await.unwrap_or_default()
                );
            }
            println!("imported {}", file.display());
        }
        ModuleCommand::Push { id, peer } => {
            let client = local_client();
            let url = format!(
                "{}/api/v1/peers/{}/modules/{}/sync",
                config.origin(),
                peer,
                id
            );
            let response = client
                .post(url)
                .header("X-Orqella", "1")
                .header("X-Orqella-Admin-Token", admin_header(&paths))
                .send()
                .await?;
            if !response.status().is_success() {
                bail!("push failed: {}", response.text().await.unwrap_or_default());
            }
            println!("pushed {id} to {peer}");
        }
        ModuleCommand::Key => {
            let key = modules::signing::load_or_create_key(&paths)?;
            let public = modules::signing::public_key_hex(&key);
            println!("public-key {public}");
            println!("fingerprint {}", modules::signing::fingerprint(&public));
        }
        ModuleCommand::Trust { public_key, label } => {
            if !modules::signing::valid_public_key(&public_key) {
                bail!("expected an ML-DSA-65 hex public key");
            }
            let token = admin_header(&paths);
            let client = local_client();
            let response = client
                .post(format!("{}/api/v1/trusted-keys", config.origin()))
                .header("X-Orqella", "1")
                .header("X-Orqella-Admin-Token", token)
                .json(&serde_json::json!({ "public_key": public_key, "label": label }))
                .send()
                .await;
            if let Ok(response) = response {
                if response.status().is_success() {
                    println!("trusted {public_key}");
                    return Ok(());
                }
                if !matches!(
                    response.status(),
                    reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::NOT_FOUND
                ) {
                    bail!(
                        "trust failed: {}",
                        response.text().await.unwrap_or_default()
                    );
                }
            }
            let mut config = Config::load_or_create(&paths)?;
            if !config
                .trusted_module_keys
                .iter()
                .any(|key| key.public_key.eq_ignore_ascii_case(&public_key))
            {
                config
                    .trusted_module_keys
                    .push(config::TrustedKey { public_key, label });
                config.save(&paths)?;
            }
            println!("trusted key saved");
        }
        ModuleCommand::Sign { path } => {
            let key = modules::signing::load_or_create_key(&paths)?;
            let record = modules::signing::sign_tree(&path, &key)?;
            println!("signed {} ({})", path.display(), record.fingerprint);
        }
        ModuleCommand::Verify { file } => {
            let bytes = std::fs::read(&file)?;
            let temp = modules::package::import(&bytes)?;
            let report = modules::signing::verify_tree(
                temp.path(),
                &config.trusted_module_keys,
                false,
                false,
            )?;
            println!(
                "verified: signed={} trusted={} fingerprint={}",
                report.signed,
                report.trusted,
                report.fingerprint.unwrap_or_default()
            );
        }
    }
    Ok(())
}

async fn build_command(prompt: String, config: Config, paths: Paths) -> Result<()> {
    let client = local_client();
    let url = format!("{}/api/v1/build", config.origin());
    let response = client
        .post(&url)
        .header("X-Orqella", "1")
        .header("X-Orqella-Admin-Token", admin_header(&paths))
        .json(&serde_json::json!({ "prompt": prompt }))
        .send()
        .await
        .with_context(|| format!("could not reach the daemon at {url}"))?;
    let status = response.status();
    let body: serde_json::Value = response.json().await.unwrap_or_default();
    if !status.is_success() {
        bail!("build request failed: {body}");
    }
    println!("{}", serde_json::to_string_pretty(&body)?);
    Ok(())
}

fn service_command(command: ServiceCommand, config: &Config) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let _ = config;
        linux_service(command)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = config;
        macos_service(command)
    }
    #[cfg(target_os = "windows")]
    {
        let _ = config;
        windows_service(command)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (command, config);
        bail!("service installation is not implemented for this platform; run `orqella serve`")
    }
}

#[cfg(target_os = "linux")]
fn linux_service(command: ServiceCommand) -> Result<()> {
    let unit_dir = dirs::config_dir()
        .context("config directory unavailable")?
        .join("systemd/user");
    let unit = unit_dir.join("orqella.service");
    match command {
        ServiceCommand::Install => {
            std::fs::create_dir_all(&unit_dir)?;
            let exe = std::env::current_exe().context("could not locate the orqella binary")?;
            let path =
                std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into());
            std::fs::write(
                &unit,
                format!(
                    "[Unit]\nDescription=Orqella local dashboard\nAfter=graphical-session.target\n\n[Service]\nType=simple\nEnvironment=PATH={path}\nExecStart={}\n# Do not SIGTERM every module sidecar and QEMU guest when the daemon\n# restarts. The daemon stops its own sidecars, and guests keep running.\nKillMode=process\nRestart=on-failure\nRestartSec=2\n\n[Install]\nWantedBy=default.target\n",
                    exe.display()
                ),
            )?;
            run_status(std::process::Command::new("systemctl").args(["--user", "daemon-reload"]))?;
            run_status(std::process::Command::new("systemctl").args([
                "--user",
                "enable",
                "--now",
                "orqella.service",
            ]))?;
            println!("installed and started orqella.service");
        }
        ServiceCommand::Uninstall => {
            let _ = run_status(std::process::Command::new("systemctl").args([
                "--user",
                "disable",
                "--now",
                "orqella.service",
            ]));
            let _ = std::fs::remove_file(&unit);
            let _ = run_status(
                std::process::Command::new("systemctl").args(["--user", "daemon-reload"]),
            );
            println!("removed orqella.service");
        }
        ServiceCommand::Status => {
            run_status(std::process::Command::new("systemctl").args([
                "--user",
                "status",
                "orqella.service",
                "--no-pager",
            ]))?;
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn macos_service(command: ServiceCommand) -> Result<()> {
    let agents = dirs::home_dir()
        .context("home directory unavailable")?
        .join("Library/LaunchAgents");
    let logs = dirs::home_dir()
        .context("home directory unavailable")?
        .join("Library/Logs/Orqella");
    let plist = agents.join("com.orqella.daemon.plist");
    let label = "com.orqella.daemon";
    match command {
        ServiceCommand::Install => {
            std::fs::create_dir_all(&agents)?;
            std::fs::create_dir_all(&logs)?;
            let exe = std::env::current_exe().context("could not locate the orqella binary")?;
            let path =
                std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into());
            let exe = xml_escape(&exe.to_string_lossy());
            let path = xml_escape(&path);
            let stdout = xml_escape(&logs.join("orqella.out.log").to_string_lossy());
            let stderr = xml_escape(&logs.join("orqella.err.log").to_string_lossy());
            std::fs::write(
                &plist,
                format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>{label}</string>
  <key>ProgramArguments</key><array><string>{exe}</string><string>serve</string></array>
  <key>EnvironmentVariables</key><dict><key>PATH</key><string>{path}</string></dict>
  <key>RunAtLoad</key><true/><key>KeepAlive</key><true/>
  <key>StandardOutPath</key><string>{stdout}</string>
  <key>StandardErrorPath</key><string>{stderr}</string>
</dict></plist>
"#
                ),
            )?;
            let plist_arg = plist.to_string_lossy().to_string();
            let uid = unsafe { libc::getuid() };
            let domain = format!("gui/{uid}");
            let service = format!("{domain}/{label}");
            // A stale registration from an older install is harmless; remove it
            // before bootstrapping the new plist. `bootout` is the modern
            // replacement for the deprecated `unload`.
            let _ = launchctl_output(&["bootout", &service]);
            let output = launchctl_output(&["bootstrap", &domain, &plist_arg])?;
            if !output.status.success() {
                bail!(
                    "launchctl bootstrap failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
            let _ = launchctl_output(&["kickstart", "-k", &service]);
            println!("installed and started LaunchAgent {label}");
        }
        ServiceCommand::Uninstall => {
            let uid = unsafe { libc::getuid() };
            let service = format!("gui/{uid}/{label}");
            let output = launchctl_output(&["bootout", &service])?;
            if !output.status.success() {
                let message = String::from_utf8_lossy(&output.stderr).to_lowercase();
                let already_unloaded = [
                    "could not find service",
                    "no such process",
                    "service not found",
                    "not currently loaded",
                    "boot-out failed: 3",
                ]
                .iter()
                .any(|text| message.contains(text));
                if !already_unloaded {
                    bail!(
                        "launchctl bootout failed: {}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    );
                }
            }
            let _ = std::fs::remove_file(&plist);
            println!("removed LaunchAgent {label}");
        }
        ServiceCommand::Status => {
            let uid = unsafe { libc::getuid() };
            let output = launchctl_output(&["print", &format!("gui/{uid}/{label}")])?;
            if !output.status.success() {
                bail!(
                    "LaunchAgent {label} is not loaded: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
            print!("{}", String::from_utf8_lossy(&output.stdout));
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn launchctl_output(args: &[&str]) -> Result<std::process::Output> {
    std::process::Command::new("launchctl")
        .args(args)
        .output()
        .context("could not run launchctl")
}

#[cfg(target_os = "macos")]
fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(target_os = "windows")]
fn windows_service(command: ServiceCommand) -> Result<()> {
    let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    match command {
        ServiceCommand::Install => {
            let exe = std::env::current_exe().context("could not locate the orqella binary")?;
            let value = format!("\"{}\" serve", exe.display());
            run_status(std::process::Command::new("reg").args([
                "add",
                key,
                "/v",
                "Orqella",
                "/t",
                "REG_SZ",
                "/d",
                value.as_str(),
                "/f",
            ]))?;
            println!("installed per-user Windows startup entry");
        }
        ServiceCommand::Uninstall => {
            run_status(
                std::process::Command::new("reg").args(["delete", key, "/v", "Orqella", "/f"]),
            )?;
            println!("removed per-user Windows startup entry");
        }
        ServiceCommand::Status => {
            run_status(std::process::Command::new("reg").args(["query", key, "/v", "Orqella"]))?;
        }
    }
    Ok(())
}

fn run_status(command: &mut std::process::Command) -> Result<()> {
    let status = command.status().context("could not run command")?;
    if !status.success() {
        bail!("command exited with {status}");
    }
    Ok(())
}

async fn peer_rotate(paths: Paths, mut config: Config) -> Result<()> {
    let url = format!("{}/api/v1/pairing/revoke-all?rotate=true", config.origin());
    let response = local_client()
        .post(url)
        .header("X-Orqella", "1")
        .header("X-Orqella-Admin-Token", admin_header(&paths))
        .send()
        .await;
    let revoked = match response {
        Ok(response) if !response.status().is_success() => {
            let status = response.status();
            let detail = response.text().await.unwrap_or_default();
            bail!("peer rotation not confirmed ({status}): {}", detail.trim());
        }
        Ok(response) => Some(response.json::<serde_json::Value>().await?),
        Err(error) if error.is_connect() => None,
        Err(error) => return Err(error.into()),
    };
    if let Some(value) = revoked {
        println!(
            "peer secret rotated; revoked {} paired device token(s)",
            value["revoked"].as_u64().unwrap_or(0)
        );
    } else {
        let store =
            orqella::pairing::PairingStore::load(paths.data_dir.join("paired-devices.json"));
        let count = store
            .revoke_all_for_rotation(config.peer_token())
            .context("shared secret not rotated")?;
        config.peer_token = Some(uuid::Uuid::new_v4().simple().to_string());
        config.peers.retain(|peer| !peer.is_pair_route());
        config.save(&paths).context("paired access blocked but shared secret not rotated; fix storage and retry rotate-peer")?;
        println!(
            "peer secret rotated; revoked {count} paired device token(s) in the saved store; restart running daemons"
        );
    }
    Ok(())
}

fn install_skill(dir: Option<&Path>) -> Result<()> {
    let results = match dir {
        Some(dir) => vec![(dir.to_path_buf(), orqella::skill::install(dir)?)],
        None => orqella::skill::install_default()?,
    };
    if results.is_empty() {
        bail!("could not find a home directory for the agent skill");
    }
    for (path, changed) in results {
        let status = if changed { "installed" } else { "current" };
        println!("skill {status}: {}", path.join("SKILL.md").display());
    }
    Ok(())
}

async fn setup_command(
    paths: &Paths,
    config: &mut Config,
    options: orqella::setup::SetupOptions,
    needs_opencode: bool,
    json: bool,
) -> Result<()> {
    if needs_opencode {
        std::process::exit(if orqella::setup::needs_opencode(config) {
            0
        } else {
            1
        });
    }
    let report = orqella::setup::run(paths, config, &options).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    for action in &report.actions {
        println!("==> {action}");
    }
    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
    if options.install_opencode && !options.agent_harness && !options.status_only {
        return Ok(());
    }
    println!("==> Agent workspace");
    if report.agent_harness.installed {
        let access = if report.agent_harness.pending_permissions.is_empty() {
            "access granted".to_string()
        } else {
            format!(
                "pending review: {}",
                report.agent_harness.pending_permissions.join(", ")
            )
        };
        println!(
            "    Agent Harness   {} · {access}",
            report.agent_harness.version
        );
        if report
            .agent_harness
            .granted_permissions
            .iter()
            .any(|permission| permission == "backend")
        {
            println!(
                "                    runs unsandboxed to launch harnesses; review in Settings -> Apps (formerly Modules)"
            );
        }
    } else {
        println!("    Agent Harness   not installed");
    }
    let harnesses = report
        .harnesses
        .iter()
        .filter(|harness| harness.installed)
        .map(|harness| {
            if harness.usable {
                harness.label.clone()
            } else {
                format!("{} (adapter needed)", harness.label)
            }
        })
        .collect::<Vec<_>>();
    println!(
        "    Coding agents   {}",
        if harnesses.is_empty() {
            "none found".to_string()
        } else {
            harnesses.join(", ")
        }
    );
    if !report.default_harness.is_empty() {
        println!("    Setup choice    {}", report.default_harness);
    }
    if report.opencode.installed {
        let mut detail = if report.opencode.service_running {
            "background service running".to_string()
        } else {
            "background service not running".to_string()
        };
        if !report.opencode.model.is_empty() {
            detail.push_str(&format!(" · {}", report.opencode.model));
        }
        println!("    OpenCode        {detail}");
    }
    if report.python.found {
        let version = if report.python.version.is_empty() {
            String::new()
        } else {
            format!(" {}", report.python.version)
        };
        println!("    Python          {}{version}", report.python.path);
    } else {
        println!("    Python          not found (Agent Harness needs Python 3.9+)");
    }
    if report.needs_opencode {
        println!();
        println!("No coding agent is installed. Install OpenCode with its free model:");
        println!("  orqella setup --install-opencode");
    }
    println!();
    println!("==> Remote access");
    for line in orqella::setup::tailscale_lines(&report.tailscale) {
        println!("    {line}");
    }
    Ok(())
}

fn print_local_review(review: orqella::shells::package::LocalReview) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(&review)?);
    if !review.installed {
        eprintln!("Review only. This unsigned shell will have full dashboard privileges.");
        if review.activate {
            eprintln!("This also changes the hub default.");
        }
        if let Some(report) = &review.manifest.connect_report {
            eprintln!(
                "Review the unsigned Connect report (suite {}, {}). Shared-origin Connect requires trusting this dashboard alongside other hubs. Include --reviewed-connect {}",
                report.suite, report.status, report.tree_sha256
            );
        }
        eprintln!(
            "Review the inventory and repeat with --approve {}",
            review.digest
        );
    }
    Ok(())
}

async fn shell_command(command: ShellCommand, paths: &Paths, config: &Config) -> Result<()> {
    match command {
        ShellCommand::Init { .. }
        | ShellCommand::List
        | ShellCommand::Reset
        | ShellCommand::Change { .. }
        | ShellCommand::Inspect { .. }
        | ShellCommand::Pack { .. }
        | ShellCommand::Verify { .. } => unreachable!("offline author commands precede hub setup"),
        ShellCommand::Status => {
            let status = orqella::shells::update_report(paths, config)?;
            println!("{}", serde_json::to_string_pretty(&status)?);
        }
        ShellCommand::Check => {
            let client = orqella::shells::FeedClients::new()?;
            let update = orqella::shells::review_default(&client, config, paths).await?;
            println!("{}", serde_json::to_string_pretty(&update)?);
        }
        ShellCommand::Publisher {
            product,
            repository,
            key,
            approve,
        } => {
            let channel = orqella::shells::Channel {
                product,
                repository,
                key,
            };
            let result = orqella::shells::publisher(
                &orqella::shells::FeedClients::new()?,
                paths,
                channel,
                approve.as_deref(),
            )
            .await?;
            println!("{}", serde_json::to_string_pretty(&result)?);
        }
        ShellCommand::Update { review } => {
            let client = orqella::shells::FeedClients::new()?;
            let outcome = orqella::shells::update_default(&client, config, paths, &review).await?;
            if outcome["action"] != "installed" {
                bail!(
                    "shell update skipped: {}; run `orqella shell check` again",
                    outcome["reason"].as_str().unwrap_or("no installation")
                );
            }
            println!("{}", serde_json::to_string_pretty(&outcome)?);
        }
        ShellCommand::Repair {
            key,
            revision,
            generation,
        } => {
            let feeds = orqella::shells::FeedClients::new()?;
            let manifest =
                orqella::shells::repair(&feeds, paths, &key, revision, generation).await?;
            println!("{}", serde_json::to_string_pretty(&manifest)?);
        }
        ShellCommand::Install {
            path,
            approve,
            activate,
            reviewed_connect,
        } => {
            print_local_review(orqella::shells::package::install_local(
                paths,
                &path,
                None,
                approve.as_deref(),
                activate,
                reviewed_connect.as_deref(),
            )?)?;
        }
        ShellCommand::Import {
            path,
            id,
            name,
            approve,
        } => {
            use orqella::shells::package;
            let source = match path {
                Some(path) => path,
                None => package::legacy_current(paths)?,
            };
            print_local_review(package::install_local(
                paths,
                &source,
                Some((&id, &name)),
                approve.as_deref(),
                false,
                None,
            )?)?;
        }
    }
    Ok(())
}

async fn doctor(paths: Paths, config: Config) -> Result<()> {
    println!("Orqella {}", env!("CARGO_PKG_VERSION"));
    println!("config      {}", paths.config_file.display());
    println!("data        {}", paths.data_dir.display());
    println!("modules     {}", paths.modules_dir.display());
    let shell = orqella::shells::resolve(&paths, &config);
    println!(
        "shell       v{} ({:?}) · embedded v{}",
        shell.version, shell.source, shell.bundled_version
    );
    match orqella::shells::update_report(&paths, &config) {
        Ok(report) => println!(
            "shell policy {} · {} · automatic installation {}",
            report["product"]["id"]
                .as_str()
                .unwrap_or("official embedded"),
            report["config"]["blocked"]
                .as_str()
                .or_else(|| report["config"]["repository"].as_str())
                .unwrap_or("unknown"),
            if report["config"]["auto_apply"] == true {
                "on"
            } else {
                "off"
            }
        ),
        Err(_) => println!("shell registry unreadable; run orqella shell reset to recover"),
    }
    println!(
        "dashboard   {}",
        if config.server.dashboard {
            "enabled"
        } else {
            "disabled"
        }
    );
    println!("origin      {}", config.origin());
    println!("loopback    {}", config.loopback_origin());
    let health_url = format!("{}healthz", config.loopback_origin());
    match local_client()
        .get(&health_url)
        .timeout(std::time::Duration::from_secs(2))
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => {
            let value: serde_json::Value = response.json().await.unwrap_or_default();
            let version = value
                .get("version")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let commit = value
                .get("commit")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let suffix = if commit != "unknown" {
                format!(" · {commit}")
            } else {
                String::new()
            };
            println!("daemon      running {version}{suffix}");
            if version != env!("CARGO_PKG_VERSION") {
                println!(
                    "warning: running daemon is {version}, this binary is {}; restart the service",
                    env!("CARGO_PKG_VERSION")
                );
            }
            match daemon_json(
                &paths,
                &config,
                reqwest::Method::GET,
                "/api/v1/tailnet",
                None,
            )
            .await
            {
                Ok(value) => {
                    for line in tailnet_status_lines(&value) {
                        println!("{line}");
                    }
                }
                Err(_) => println!("tailnet     status unavailable"),
            }
        }
        Ok(response) => println!("daemon      responded with HTTP {}", response.status()),
        Err(_) => println!("daemon      not responding at {health_url}"),
    }
    #[cfg(target_os = "macos")]
    {
        let missing = orqella::hosts::missing(&config);
        if missing.is_empty() {
            println!("safari      optional host entries present");
        } else {
            println!(
                "safari      optional host entries missing; `orqella hosts install` adds the canonical origin and app hosts"
            );
        }
    }
    println!(
        "git         {}",
        if util::git_available() {
            "available"
        } else {
            "not found"
        }
    );
    let skills = orqella::skill::installed_dirs();
    if skills.is_empty() {
        println!("skill       not installed (optional)");
    } else {
        let paths = skills
            .iter()
            .map(|dir| dir.join("SKILL.md").display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        println!("skill       {paths}");
    }
    let store = modules::ModuleStore::load(paths.clone()).await?;
    println!("installed   {} modules", store.list().len());
    for module in store.list() {
        println!(
            "  {:<20} {:<10} {}",
            module.manifest.id,
            module.manifest.version,
            if module.enabled {
                "enabled"
            } else {
                "disabled"
            }
        );
    }
    if let Ok(report) = orqella::setup::status(&paths, &config).await {
        if report.agent_harness.installed {
            let access = if report.agent_harness.pending_permissions.is_empty() {
                "access granted".to_string()
            } else {
                format!(
                    "pending: {}",
                    report.agent_harness.pending_permissions.join(", ")
                )
            };
            println!(
                "agent       Agent Harness {} · {access}",
                report.agent_harness.version
            );
        } else {
            println!("workspace   Agent Harness not installed (optional)");
        }
        let found = report
            .harnesses
            .iter()
            .filter(|harness| harness.installed)
            .map(|harness| harness.label.as_str())
            .collect::<Vec<_>>();
        if found.is_empty() {
            println!("harnesses   none found");
        } else {
            println!("harnesses   {}", found.join(", "));
        }
        if report.opencode.installed {
            let mut detail = if report.opencode.service_running {
                "service running".to_string()
            } else {
                "service not running".to_string()
            };
            if !report.opencode.model.is_empty() {
                detail.push_str(&format!(" · {}", report.opencode.model));
            }
            println!("opencode    {detail}");
        }
        if config.agent.command.is_empty() {
            println!("build       no agent selected (optional); choose one in Settings → Agents");
        }
    }
    Ok(())
}

fn uninstall(paths: Paths, config: &Config, purge: bool, yes: bool) -> Result<()> {
    if purge {
        validate_purge_paths(&paths)?;
    }
    if purge && !yes {
        print!(
            "Delete Orqella config, dashboard releases and approvals, modules, data and service state under {} and {}? [y/N] ",
            paths.config_dir.display(),
            paths.data_dir.display()
        );
        std::io::Write::flush(&mut std::io::stdout())?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            bail!("uninstall cancelled");
        }
    }
    if let Err(error) = service_command(ServiceCommand::Uninstall, config) {
        eprintln!("warning: could not remove the background service: {error:#}");
    }
    if purge {
        remove_local_state(&paths)?;
    } else {
        println!("kept config and data at {}", paths.config_dir.display());
        println!(
            "kept dashboard releases, approvals and module data at {}",
            paths.data_dir.display()
        );
        println!("run `orqella uninstall --purge` to delete them");
    }
    Ok(())
}

fn validate_purge_paths(paths: &Paths) -> Result<()> {
    for dir in [&paths.config_dir, &paths.data_dir, &paths.runtime_dir] {
        // Refuse to remove anything that is not clearly an Orqella-owned
        // directory. This protects against a malformed Paths value.
        if dir.file_name().and_then(|name| name.to_str()) != Some("orqella") {
            bail!("refusing to remove unexpected directory {}", dir.display());
        }
    }
    Ok(())
}

fn remove_local_state(paths: &Paths) -> Result<()> {
    validate_purge_paths(paths)?;
    for dir in [&paths.config_dir, &paths.data_dir, &paths.runtime_dir] {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => println!("removed {}", dir.display()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("could not remove {}", dir.display()));
            }
        }
    }
    Ok(())
}

fn backup_create(paths: &Paths, output: Option<PathBuf>, omit_damaged_shells: bool) -> Result<()> {
    let destination = output.unwrap_or_else(|| default_archive_path("backup"));
    let (written, omissions) =
        backup::create_backup_reviewed(paths, &destination, omit_damaged_shells)?;
    for release in omissions {
        eprintln!("partial backup · omitted {release}");
    }
    println!("backup written to {}", written.display());
    if paths.data_dir.join("private-route").exists() {
        println!("private     Device approvals, keys and counters stay on this hub.");
    }
    println!(
        "warning: this archive contains live peer credentials, identity keys, and module data; store it like a password."
    );
    let summary = backup::verify_backup(&written)
        .context("backup written but read-back failed; keep your last verified copy")?;
    println!(
        "verified    {} readable; rehearse restore on a separate installation",
        count_label(summary.files, "file", "files")
    );
    if backup::record_creation(paths, &summary).is_err() {
        eprintln!("warning: could not record this read-back for the dashboard");
    }
    Ok(())
}

fn print_backup_help() -> Result<()> {
    let command = Cli::command();
    if let Some(backup) = command.find_subcommand("backup").cloned() {
        backup.bin_name("orqella backup").print_help()?;
    }
    Ok(())
}

async fn backup_restore(
    paths: &Paths,
    config: &Config,
    path: Option<PathBuf>,
    yes: bool,
    no_safety_backup: bool,
    quarantine_damaged_shells: bool,
    confirm_protected_shells: Option<&str>,
) -> Result<()> {
    let source = match path {
        Some(path) => path,
        None => latest_backup_path()?,
    };
    let summary = backup::verify_backup(&source)?;
    print_backup_summary(&source, &summary);
    if existing_local_state(paths) {
        println!(
            "safety      {}",
            if no_safety_backup {
                "disabled by --no-safety-backup"
            } else {
                "a safety archive will be created and checked before replacement"
            }
        );
    }
    restore_reviewed(
        paths,
        config,
        &source,
        yes,
        no_safety_backup,
        quarantine_damaged_shells,
        confirm_protected_shells,
    )
    .await
}

fn print_backup_summary(source: &Path, summary: &backup::BackupSummary) {
    println!("backup      {}", source.display());
    println!(
        "contents    {}, {}, {}, {}",
        count_label(summary.files, "file", "files"),
        count_label(summary.modules.len(), "module", "modules"),
        count_label(
            summary.module_data_files,
            "module data file",
            "module data files"
        ),
        count_label(summary.custom_themes, "custom theme", "custom themes")
    );
    if !summary.modules.is_empty() {
        println!("modules     {}", summary.modules.join(", "));
    }
    println!(
        "shells      {}; destination approvals, pins and newer releases are protected",
        count_label(summary.shell_releases, "release", "releases")
    );
    if !summary.has_state || !summary.has_dashboards {
        println!(
            "note        this archive does not include every current Orqella data file; missing items are reset"
        );
    }
    for release in &summary.shell_omissions {
        eprintln!("partial backup · missing {release}");
    }
}

async fn restore_reviewed(
    paths: &Paths,
    config: &Config,
    source: &Path,
    yes: bool,
    no_safety_backup: bool,
    quarantine_damaged_shells: bool,
    confirm_protected_shells: Option<&str>,
) -> Result<()> {
    let damage = backup::review_shell_damage(paths)?;
    if !damage.releases.is_empty() {
        for release in &damage.releases {
            eprintln!("damaged destination dashboard · {release}");
        }
        eprintln!(
            "Repair these copies first, or use --quarantine-damaged-shells to set them aside outside backups. The safety backup will omit these copies. Affected active products will require fresh approval; a damaged default will reset to embedded."
        );
        if let Some(id) = &damage.protected_review {
            eprintln!(
                "To also set aside the listed active, pinned or known-good copies, add --confirm-protected-shells {id}"
            );
        }
        if !quarantine_damaged_shells {
            bail!("restore stopped before making changes");
        }
    }
    if confirm_protected_shells != damage.protected_review.as_deref() {
        bail!("missing or stale protected dashboard confirmation; review the current list");
    }

    let health_url = format!("{}healthz", config.loopback_origin());
    let daemon_running = local_client()
        .get(&health_url)
        .timeout(std::time::Duration::from_secs(2))
        .send()
        .await
        .is_ok_and(|response| response.status().is_success());
    if daemon_running {
        println!(
            "warning     a daemon is responding at {health_url}; stop it if it uses this installation, and restart it afterwards"
        );
    }

    if paths.data_dir.join("private-route").exists() {
        println!(
            "private     Currently approved private devices will have access to restored data. Revoke lost devices before restoring."
        );
    }
    if !yes && existing_local_state(paths) {
        print!(
            "Restore shell choices and replace the current Orqella config, themes, modules, and module data with this backup? [y/N] "
        );
        std::io::Write::flush(&mut std::io::stdout())?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            bail!("restore cancelled");
        }
    }

    if !no_safety_backup && existing_local_state(paths) {
        let destination = default_archive_path("backup-pre-restore");
        match backup::create_backup_reviewed(paths, &destination, quarantine_damaged_shells) {
            Ok((written, omissions)) => {
                for release in omissions {
                    eprintln!("partial safety backup · omitted {release}");
                }
                println!("safety backup written to {}", written.display());
                backup::verify_backup(&written)
                    .context("safety backup failed read-back; restore stopped")?;
            }
            Err(error) => {
                return Err(error).context(
                    "could not write a safety backup; pass --no-safety-backup to restore anyway",
                );
            }
        }
    }

    let report = backup::restore_backup_reviewed(
        paths,
        source,
        quarantine_damaged_shells.then_some((&damage, confirm_protected_shells)),
    )?;
    println!(
        "restored    {} files from {}",
        report.files,
        source.display()
    );
    if !report.modules.is_empty() {
        println!("modules     {}", report.modules.join(", "));
    }
    if report.protected_peer_secret {
        println!(
            "peer secret A retired shared secret was not restored. Manual peers must use this hub's current secret."
        );
    }
    if report.blocked_pairings != 0 {
        println!(
            "pairings    {} revoked or replaced on this hub stayed blocked. Pair again to grant access.",
            report.blocked_pairings
        );
    }
    if report.kept_private != 0 || report.skipped_private != 0 {
        println!(
            "private     {} kept; {} skipped. Review private access on this hub.",
            count_label(report.kept_private, "local approval", "local approvals"),
            count_label(report.skipped_private, "archive entry", "archive entries")
        );
    }
    if !report.shell_notes.is_empty() {
        for note in report.shell_notes {
            println!("shell       {note}");
        }
        println!(
            "Review releases in Shells and recovery. Unpin if needed, then choose Restore to roll back explicitly."
        );
    }
    println!(
        "restart the daemon to load the restored state; check boards, access and a module with saved data"
    );
    Ok(())
}

fn count_label(count: usize, singular: &str, plural: &str) -> String {
    format!("{count} {}", if count == 1 { singular } else { plural })
}

fn existing_local_state(paths: &Paths) -> bool {
    if paths.config_file.is_file()
        || paths.state_file.is_file()
        || paths.config_dir.join("theme.css").is_file()
        || paths.data_dir.join("dashboards.json").is_file()
    {
        return true;
    }
    for dir in [
        &paths.modules_dir,
        &paths.config_dir.join("themes"),
        &paths.data_dir.join("module-data"),
        &paths.data_dir.join("retained-modules"),
        &paths.shell_dir(),
    ] {
        if std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some()) {
            return true;
        }
    }
    false
}

fn latest_backup_path() -> Result<PathBuf> {
    let home = dirs::home_dir().context("could not find the home directory")?;
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    let entries =
        std::fs::read_dir(&home).with_context(|| format!("could not read {}", home.display()))?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with("orqella-backup-")
            || name.starts_with("orqella-backup-pre-restore-")
            || !name.ends_with(".zip")
        {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let modified = metadata.modified().unwrap_or(std::time::UNIX_EPOCH);
        if newest
            .as_ref()
            .is_none_or(|(current, _)| modified > *current)
        {
            newest = Some((modified, entry.path()));
        }
    }
    newest.map(|(_, path)| path).with_context(|| {
        format!(
            "no orqella-backup-*.zip found in {}; pass the backup path explicitly",
            home.display()
        )
    })
}

fn default_archive_path(kind: &str) -> PathBuf {
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(format!("orqella-{kind}-{stamp}.zip"))
}

fn bootstrap_url(paths: &Paths, origin: &str) -> String {
    let path = paths.data_dir.join("bootstrap.token");
    match std::fs::read_to_string(&path) {
        Ok(token) if !token.trim().is_empty() => {
            format!("{origin}#orqella_bootstrap={}", token.trim())
        }
        _ => {
            eprintln!(
                "note: no local bootstrap token at {}; start `orqella serve` first",
                path.display()
            );
            origin.to_string()
        }
    }
}

fn open_url(url: &str) {
    #[cfg(target_os = "linux")]
    let command = ("xdg-open", vec![url]);
    #[cfg(target_os = "macos")]
    let command = ("open", vec![url]);
    #[cfg(target_os = "windows")]
    let command = ("rundll32", vec!["url.dll,FileProtocolHandler", url]);
    let _ = std::process::Command::new(command.0)
        .args(command.1)
        .status();
}

fn development_url(origin: &str, manifest: &modules::Manifest) -> String {
    let origin = origin.trim_end_matches('/');
    if manifest.entry.is_some() {
        format!("{origin}/?module={}", manifest.id)
    } else {
        format!("{origin}/?card={}", manifest.id)
    }
}

fn scaffold_module(path: &Path, force: bool, surface: &str) -> Result<()> {
    let entries = match surface {
        "page" => "entry = \"ui/index.html\"",
        "card" => "overview = \"ui/index.html\"\noverview_default = true",
        "both" => {
            "entry = \"ui/index.html\"\noverview = \"ui/index.html\"\noverview_default = true"
        }
        _ => bail!("choose --surface page, card or both"),
    };
    if path.exists() && !force {
        bail!(
            "{} already exists; pass --force to replace it",
            path.display()
        );
    }
    std::fs::create_dir_all(path.join("ui"))?;
    let id = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("my-module")
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect::<String>();
    std::fs::write(
        path.join("module.toml"),
        format!(
            "schema = 1\nid = \"{id}\"\nname = \"{id}\"\nversion = \"0.1.0\"\napi_version = \"1\"\ndescription = \"CPU and memory readings on this computer.\"\n{entries}\nnode_scope = \"node\"\npermissions = [\"node.metrics\"]\n\n[backend]\nkind = \"none\"\n"
        ),
    )?;
    std::fs::write(
        path.join("ui/index.html"),
        include_str!("scaffold/index.html"),
    )?;
    std::fs::write(path.join("ui/app.js"), include_str!("scaffold/app.js"))?;
    std::fs::write(
        path.join("AGENTS.md"),
        include_str!("../docs/MODULE_AGENT.md"),
    )?;
    std::fs::write(
        path.join("README.md"),
        format!(
            "# {id}\n\nRun `orqella module check .`, then `orqella module dev .` after each edit. The daemon runs an installed copy. Verify the machine name and CPU reading, turn on live refresh and test a disconnect. No background program is required. Keep changes in source control before sharing.\n"
        ),
    )?;
    std::fs::write(
        path.join(".gitignore"),
        "/data/\n.venv/\nnode_modules/\ntarget/\n__pycache__/\n/sidecar.log\n/.config/\n/.cache/\n/.local/\n",
    )?;
    if util::init_git_repo(path) {
        println!("created {} (git initialized)", path.display());
    } else {
        println!(
            "created {} (git unavailable; changes cannot be rolled back with git)",
            path.display()
        );
    }
    Ok(())
}

fn check_module(path: &Path) -> Result<modules::Manifest> {
    let manifest = modules::Manifest::load(path)?;
    println!(
        "valid: {} {} ({})",
        manifest.name, manifest.version, manifest.id
    );
    println!(
        "runtime: {}",
        match manifest.backend.kind {
            modules::manifest::BackendKind::None => "no helper required",
            _ if !manifest.backend.supported_here() => "helper unsupported on this platform",
            _ => "helper declared; startup and grants untested",
        }
    );
    println!(
        "permissions: {}",
        if manifest.permissions.is_empty() {
            "none".into()
        } else {
            manifest.permissions.join(", ")
        }
    );
    if !manifest.dependencies.is_empty() {
        println!(
            "dependencies: {}",
            manifest
                .dependencies
                .iter()
                .map(|dependency| {
                    format!(
                        "{}{}",
                        dependency.id,
                        if dependency.optional {
                            " (optional)"
                        } else {
                            " (required)"
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if util::git_available() {
        if !util::is_git_repo(path) {
            println!(
                "warning: this module is not a git repository; changes cannot be rolled back with git."
            );
        } else {
            println!("git: module is under version control");
        }
    } else {
        println!("warning: git is not installed; module changes cannot be rolled back with git.");
    }
    Ok(manifest)
}

fn check_interactions(path: &Path, manifest: &modules::Manifest, preview: bool) -> Result<()> {
    use std::process::{Command, Stdio};
    let playwright = std::env::var_os("PLAYWRIGHT_MODULE")
        .map(PathBuf::from)
        .context("Set PLAYWRIGHT_MODULE to the absolute path to a trusted Playwright index.mjs")?;
    if !playwright.is_absolute() || !playwright.is_file() {
        bail!("PLAYWRIGHT_MODULE must be an absolute path to a trusted Playwright index.mjs");
    }
    let fixture = serde_json::json!({
        "id": manifest.id, "name": manifest.name, "version": manifest.version,
        "permissions": manifest.permissions, "preview": preview,
        "surfaces": { "page": manifest.entry, "overview": manifest.overview, "settings": manifest.settings },
        "styles": { "/assets/module.css": include_str!("assets/platform/module.css"),
                    "/assets/theme.css": include_str!("assets/platform/theme.css") },
    });
    let mut node = Command::new("node")
        .args([
            "--input-type=module",
            "-e",
            include_str!("scaffold/check.mjs"),
            "--",
        ])
        .arg(path.canonicalize()?)
        .stdin(Stdio::piped())
        .spawn()
        .context("interaction checks require Node.js")?;
    let written = serde_json::to_writer(
        node.stdin.take().context("missing fixture input")?,
        &fixture,
    );
    let status = node.wait()?;
    if !status.success() {
        bail!("interaction checks failed; see the surface and scenario above");
    }
    written?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn tracing_survives_closed_launcher_pipe() {
        const CHILD: &str = "ORQELLA_TEST_CLOSED_LOG";
        if std::env::var_os(CHILD).is_some() {
            init_logging();
            assert!(tracing::enabled!(tracing::Level::DEBUG));
            tracing::debug!("test diagnostic");
            println!("continued after trace");
            return;
        }
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::tracing_survives_closed_launcher_pipe",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("RUST_LOG", "debug")
            .stderr(writer)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("continued after trace"));
    }

    #[cfg(feature = "private-route")]
    #[test]
    fn listener_check_needs_no_password_but_invitation_does() {
        let url = "turns:relay.example:5349?transport=tcp";
        let probe = [
            "orqella",
            "private",
            "check-mailbox",
            "https://mail.example",
            "--invite",
            "--pair-relay",
            url,
        ];
        let password = ["--relay-password-file", "hub.password"];
        assert!(Cli::try_parse_from(probe).is_ok());
        assert!(Cli::try_parse_from(probe.into_iter().chain(password)).is_err());
        for verb in ["stage-invite", "invite"] {
            let mut args = vec!["orqella", "private", verb];
            if verb == "invite" {
                args.push("Phone");
            }
            args.extend(["https://mail.example", "owner", "--check"]);
            assert!(Cli::try_parse_from(&args).is_ok());
            args.extend(["--pair-relay", url]);
            assert!(Cli::try_parse_from(&args).is_err());
            args.extend(password);
            assert!(Cli::try_parse_from(&args).is_ok());
        }
    }

    #[cfg(feature = "private-route")]
    #[test]
    fn private_mailbox_requires_both_flags_and_a_private_route() {
        let base = ["orqella", "private", "connect", "desk"];
        let origin = ["--mailbox-origin", "https://mail.example"];
        let file = ["--mailbox-token-file", "token"];
        assert!(Cli::try_parse_from(base.into_iter().chain(origin)).is_err());
        assert!(Cli::try_parse_from(base.into_iter().chain(file)).is_err());
        let args = base.into_iter().chain(origin).chain(file);
        assert!(Cli::try_parse_from(args.clone()).is_ok());
        assert!(Cli::try_parse_from(args.clone().chain(["--auto"])).is_ok());
        assert!(Cli::try_parse_from(args.chain(["--tailscale"])).is_err());
    }

    #[test]
    fn cli_parses_core_commands_and_defaults() {
        assert!(Cli::try_parse_from(["orqella", "shell", "update"]).is_err());
        let review = "a".repeat(64);
        let cli = Cli::try_parse_from(["orqella", "shell", "update", "--review", &review]).unwrap();
        assert!(matches!(cli.command, Some(Command::Shell {
            command: ShellCommand::Update { review: value }
        }) if value == review));
        let cli = Cli::try_parse_from(["orqella"]).unwrap();
        assert!(cli.command.is_none());

        let cli = Cli::try_parse_from(["orqella", "serve", "--port", "9478"]).unwrap();
        match cli.command {
            Some(Command::Serve { port, no_dashboard }) => {
                assert_eq!(port, Some(9478));
                assert!(!no_dashboard);
            }
            _ => panic!("unexpected command"),
        }

        let cli = Cli::try_parse_from(["orqella", "module", "new", "./demo", "--force"]).unwrap();
        match cli.command {
            Some(Command::Module {
                command:
                    ModuleCommand::New {
                        path,
                        force,
                        surface,
                    },
            }) => {
                assert_eq!(path, PathBuf::from("./demo"));
                assert_eq!(surface, "page");
                assert!(force);
            }
            _ => panic!("unexpected command"),
        }

        let cli = Cli::try_parse_from(["orqella", "skill"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Skill {
                install: false,
                dir: None
            })
        ));
        let cli =
            Cli::try_parse_from(["orqella", "skill", "--install", "--dir", "./skills"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Skill {
                install: true,
                dir: Some(_)
            })
        ));
        assert!(Cli::try_parse_from(["orqella", "module", "unknown"]).is_err());

        let cli = Cli::try_parse_from(["orqella", "backup"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Backup { command: None })
        ));

        let cli = Cli::try_parse_from(["orqella", "backup", "create", "./demo.zip"]).unwrap();
        match cli.command {
            Some(Command::Backup {
                command: Some(BackupCommand::Create { output, .. }),
            }) => assert_eq!(output, Some(PathBuf::from("./demo.zip"))),
            _ => panic!("unexpected backup create command"),
        }

        let cli = Cli::try_parse_from([
            "orqella",
            "backup",
            "restore",
            "./demo.zip",
            "--yes",
            "--no-safety-backup",
        ])
        .unwrap();
        match cli.command {
            Some(Command::Backup {
                command:
                    Some(BackupCommand::Restore {
                        path,
                        yes,
                        no_safety_backup,
                        ..
                    }),
            }) => {
                assert_eq!(path, Some(PathBuf::from("./demo.zip")));
                assert!(yes);
                assert!(no_safety_backup);
            }
            _ => panic!("unexpected backup restore command"),
        }
    }

    #[test]
    fn bundled_skill_is_available_to_the_cli() {
        assert!(SKILL.starts_with("---\nname: orqella\n"));
        assert!(SKILL.contains("## Module commands"));
        assert!(SKILL.contains("orqella module dev"));
    }

    #[test]
    fn local_module_paths_are_resolved_against_the_caller_directory() {
        let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert_eq!(absolute_local_path(".").unwrap(), cwd);
        assert_eq!(absolute_local_path("./").unwrap(), cwd);

        let absolute = std::env::temp_dir().canonicalize().unwrap();
        assert_eq!(absolute_local_path(&absolute).unwrap(), absolute);
    }

    #[test]
    fn scaffold_creates_a_valid_module_and_refuses_to_overwrite() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("My Demo");
        scaffold_module(&path, false, "page").unwrap();
        for file in [
            "module.toml",
            "ui/index.html",
            "ui/app.js",
            "AGENTS.md",
            "README.md",
            ".gitignore",
        ] {
            assert!(path.join(file).is_file(), "{file} is missing");
        }
        let manifest = modules::Manifest::load(&path).unwrap();
        assert_eq!(manifest.id, "my-demo");
        assert_eq!(manifest.entry.as_deref(), Some("ui/index.html"));
        check_module(&path).unwrap();

        let error = scaffold_module(&path, false, "page").unwrap_err();
        assert!(format!("{error:#}").contains("--force"));
        scaffold_module(&path, true, "page").unwrap();
    }

    #[test]
    fn development_links_match_scaffold_surfaces() {
        let root = tempfile::tempdir().unwrap();
        for surface in ["card", "both", "page"] {
            let path = root.path().join(surface);
            scaffold_module(&path, false, surface).unwrap();
            check_module(&path).unwrap();
            let m = modules::Manifest::load(&path).unwrap();
            assert_eq!(m.overview.is_some(), surface != "page");
            assert_eq!(m.entry.is_some(), surface != "card");
            let query = if surface == "card" { "card" } else { "module" };
            assert_eq!(
                development_url("http://localhost:9477/", &m),
                format!("http://localhost:9477/?{query}={surface}")
            );
        }
        let bad = root.path().join("bad");
        assert!(scaffold_module(&bad, false, "invalid").is_err());
        assert!(!bad.exists());
    }

    #[test]
    fn check_module_rejects_an_empty_directory() {
        let root = tempfile::tempdir().unwrap();
        assert!(check_module(root.path()).is_err());
    }

    #[test]
    fn default_archive_paths_are_zip_files_named_by_kind() {
        for kind in ["backup", "support"] {
            let path = default_archive_path(kind);
            assert_eq!(
                path.extension().and_then(|value| value.to_str()),
                Some("zip")
            );
            let name = path.file_name().unwrap().to_string_lossy();
            assert!(name.starts_with(&format!("orqella-{kind}-")), "{name}");
        }
    }

    #[test]
    fn cli_parses_direct_commands() {
        let cli = Cli::try_parse_from(["orqella", "tailnet", "status", "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Tailnet {
                command: TailnetCommand::Status { json: true }
            })
        ));
        let cli = Cli::try_parse_from(["orqella", "tailnet", "disable"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Tailnet {
                command: TailnetCommand::Disable
            })
        ));
        let cli =
            Cli::try_parse_from(["orqella", "tailnet", "whois", "100.80.80.91", "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Tailnet {
                command: TailnetCommand::Whois { ip, json: true }
            }) if ip == "100.80.80.91"
        ));
        let cli = Cli::try_parse_from([
            "orqella",
            "pair",
            "--connect",
            "code-1",
            "--url",
            "https://hub.example.ts.net:9443",
            "--transport",
            "tailnet",
        ])
        .unwrap();
        match cli.command {
            Some(Command::Pair {
                connect,
                url,
                transport,
                ..
            }) => {
                assert_eq!(connect.as_deref(), Some("code-1"));
                assert_eq!(url.as_deref(), Some("https://hub.example.ts.net:9443"));
                assert_eq!(transport, "tailnet");
            }
            _ => panic!("unexpected command"),
        }
        let cli = Cli::try_parse_from(["orqella", "machines", "remove", "machine-1"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Machines {
                command: MachinesCommand::Remove { id }
            }) if id == "machine-1"
        ));
    }

    #[test]
    fn tailnet_status_lines_explain_the_next_action() {
        let disabled = tailnet_status_lines(&serde_json::json!({"enabled": false}));
        assert_eq!(disabled, vec!["tailnet     disabled"]);

        let missing = tailnet_status_lines(&serde_json::json!({
            "enabled": true,
            "installed": false,
            "running": false
        }));
        assert!(missing[0].contains("not installed"));
        assert!(missing[1].contains("install Tailscale"));

        let ready = tailnet_status_lines(&serde_json::json!({
            "enabled": true,
            "installed": true,
            "running": true,
            "serve_configured": true,
            "serve_url": "https://hub.tailnet-name.ts.net:9443",
            "tailnet": "tailnet-name.ts.net",
            "serve_port": 9443,
            "peers": [
                {"online": true, "paired": true},
                {"online": false, "paired": false}
            ]
        }));
        assert!(ready[0].contains("tailnet-name.ts.net"));
        assert!(
            ready
                .iter()
                .any(|line| line.contains("https://hub.tailnet-name.ts.net:9443"))
        );
        assert!(
            ready
                .iter()
                .any(|line| line.contains("1 paired · 0 fleet · 1 online of 2"))
        );

        let no_serve = tailnet_status_lines(&serde_json::json!({
            "enabled": true,
            "installed": true,
            "running": true,
            "serve_configured": false,
            "serve_port": 9443
        }));
        assert!(no_serve.iter().any(|line| line.contains("not configured")));
    }

    fn test_paths(root: &Path) -> Paths {
        Paths {
            config_dir: root.join("config/orqella"),
            data_dir: root.join("data/orqella"),
            runtime_dir: root.join("run/orqella"),
            config_file: root.join("config/orqella/config.toml"),
            state_file: root.join("data/orqella/state.json"),
            modules_dir: root.join("data/orqella/modules"),
            workshop_dir: root.join("data/orqella/workshop"),
            logs_dir: root.join("data/orqella/logs"),
        }
    }

    #[test]
    fn purge_removes_only_orqella_named_directories() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        for dir in [&paths.config_dir, &paths.data_dir, &paths.runtime_dir] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::create_dir_all(paths.shell_dir()).unwrap();
        let registry = paths.shell_dir().join("registry-v2.json");
        std::fs::write(&registry, "installation history").unwrap();
        let mut invalid = paths.clone();
        invalid.runtime_dir = root.path().join("run");
        assert!(remove_local_state(&invalid).is_err());
        assert!(paths.config_dir.exists() && registry.exists());
        let portable = Paths::from_root(&root.path().join("portable")).unwrap();
        assert!(remove_local_state(&portable).is_err());
        assert!(portable.data_dir.exists());
        remove_local_state(&paths).unwrap();
        assert!(!registry.exists());
        for dir in [&paths.config_dir, &paths.data_dir, &paths.runtime_dir] {
            assert!(!dir.exists(), "{} should be removed", dir.display());
        }

        let mut bad = test_paths(root.path());
        bad.config_dir = root.path().join("not-orqella");
        std::fs::create_dir_all(&bad.config_dir).unwrap();
        let error = remove_local_state(&bad).unwrap_err();
        assert!(format!("{error:#}").contains("refusing"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn xml_escaping_covers_service_values() {
        assert_eq!(
            xml_escape("a & b <tag> \"quoted\""),
            "a &amp; b &lt;tag&gt; &quot;quoted&quot;"
        );
    }
}

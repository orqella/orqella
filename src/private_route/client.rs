use super::*;
use orqella_desktop_gateway::{Gateway, GatewayConfig, OriginStore, Stream, StreamDial, Upstream};
use std::collections::BTreeMap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{RwLock, mpsc, oneshot};
use tokio_util::compat::FuturesAsyncReadCompatExt;

// A launcher can close its log pipe while a saved connection is idle.
// Progress output must never unwind the gateway or abort a fresh login.
fn progress(message: std::fmt::Arguments<'_>) {
    let _ = writeln!(std::io::stderr().lock(), "{message}");
}

#[derive(Serialize, Deserialize)]
struct Profile {
    seed: [u8; 32],
    approval: Approval,
    namespace: u8,
    port: u16,
}

pub fn request(paths: &Paths, output: &Path) -> Result<String> {
    let seed = rand::random();
    let key = public(seed)?;
    let dir = root(paths)?;
    let pending = dir.join(format!("pending-{}", fingerprint(&key)));
    create(&pending, &seed)?;
    let result = create(
        output,
        &Request {
            key: hex::encode(key),
            expires: now()? + 600,
        },
    );
    if result.is_err() {
        let _ = std::fs::remove_file(pending);
    }
    result
}

pub fn verify_file(path: &Path, expected: &str) -> Result<serde_json::Value> {
    let mut bytes = Vec::new();
    util::open_read_no_follow(path)?
        .take(32769)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 32768 && fingerprint(&bytes) == expected,
        "file does not match the independently verified fingerprint"
    );
    Ok(serde_json::from_slice(&bytes)?)
}

pub fn save_approval(path: &Path, value: &serde_json::Value) -> Result<String> {
    let approval: Approval = serde_json::from_value(value.clone())?;
    create(path, &approval)
}

fn profile_dir(paths: &Paths, name: &str) -> Result<PathBuf> {
    util::validate_module_id(name)?;
    Ok(root(paths)?.join(format!("client-{name}")))
}

pub fn import(paths: &Paths, name: &str, input: &Path, expected: &str) -> Result<()> {
    let target = profile_dir(paths, name)?;
    let approval: Approval = serde_json::from_value(verify_file(input, expected)?)?;
    let now = now()?;
    ensure!(
        approval.expires > now && approval.expires <= now + 600,
        "approval expired"
    );
    ensure!(approval.device.len() == 64 && approval.device.bytes().all(|v| v.is_ascii_hexdigit()));
    ensure!(
        approval.port != 0
            && !approval.host.is_empty()
            && approval
                .host
                .bytes()
                .all(|v| v.is_ascii_alphanumeric() || matches!(v, b'.' | b'-'))
    );
    let dir = root(paths)?;
    // Serialize competing imports, including two profile names for one key.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("imports"))?;
    lock.try_lock().context("another import is in progress")?;
    let _guard = ProfileLock(lock);
    let pending = dir.join(format!("pending-{}", approval.device));
    let seed = read(&pending)?;
    ensure!(fingerprint(&public(seed)?) == approval.device);
    Link::new(seed, hex::decode(&approval.key)?, approval.secret)?;
    ensure!(!target.try_exists()?, "choose a new profile name");
    let stage = tempfile::tempdir_in(&dir)?;
    util::restrict_dir(stage.path())?;
    let namespace = (128..=250)
        .find(|n| create(&dir.join(format!("namespace-{n}")), &name).is_ok())
        .context("no free browser namespace")?;
    create(&stage.path().join("sequence"), &0u64)?;
    create(&stage.path().join("apps"), &serde_json::json!({}))?;
    create(
        &stage.path().join("profile"),
        &Profile {
            seed,
            approval,
            namespace,
            port: 0,
        },
    )?;
    // Consume the pending key durably before publishing a complete profile.
    // An interrupted import may require re-enrollment; never clone a counter.
    std::fs::remove_file(pending)?;
    util::sync_dir(&dir)?;
    std::fs::rename(stage.path(), target)?;
    util::sync_dir(&dir)?;
    Ok(())
}

pub fn profiles(paths: &Paths) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(root(paths)?)? {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && entry.path().join("profile").is_file()
            && let Some(name) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.strip_prefix("client-"))
            && util::validate_module_id(name).is_ok()
        {
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

pub fn choices(paths: &Paths) -> Result<Vec<serde_json::Value>> {
    profiles(paths)?
        .into_iter()
        .map(|name| {
            let dir = profile_dir(paths, &name)?;
            let linked = read::<selection::Binding>(&dir.join("binding")).is_ok();
            Ok(serde_json::json!({"name":name,"linked":linked}))
        })
        .collect()
}

type Open = oneshot::Sender<yamux::Stream>;
struct Dial(RwLock<Option<mpsc::Sender<Open>>>);
impl std::fmt::Debug for Dial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Private WebRTC")
    }
}
impl StreamDial for Dial {
    fn open(&self) -> futures_util::future::BoxFuture<'_, Result<Box<dyn Stream>>> {
        Box::pin(async move {
            let route = self
                .0
                .read()
                .await
                .clone()
                .context("private route offline")?;
            let (tx, rx) = oneshot::channel();
            route
                .try_send(tx)
                .map_err(|_| anyhow::anyhow!("private route busy"))?;
            let stream = timeout(Duration::from_secs(12), rx).await??;
            Ok(Box::new(stream.compat()) as Box<dyn Stream>)
        })
    }
}

async fn drive(control: rtc::Secure, mut requests: mpsc::Receiver<Open>) {
    use std::task::Poll;
    let mut mux = rtc::multiplex(control, yamux::Mode::Client);
    let mut waiting = None;
    std::future::poll_fn(|cx| {
        // Only the client opens streams. Keep processing incoming frames
        // while waiting for capacity, even when no new streams are requested.
        if mux.poll_next_inbound(cx).is_ready() {
            return Poll::Ready(());
        }
        if waiting.is_none() {
            match requests.poll_recv(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => return Poll::Ready(()),
                Poll::Ready(Some(request)) => waiting = Some(request),
            }
        }
        match mux.poll_new_outbound(cx) {
            Poll::Ready(Ok(stream)) => {
                let _ = waiting.take().expect("stream requested").send(stream);
                cx.waker().wake_by_ref();
            }
            Poll::Ready(Err(_)) => return Poll::Ready(()),
            Poll::Pending => {}
        }
        Poll::Pending
    })
    .await
}

#[derive(Debug)]
struct UnconfirmedOffer;

impl std::fmt::Display for UnconfirmedOffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Private offer unconfirmed. Check the local Freenet node, connected peers and helper before a fresh login.")
    }
}
impl std::error::Error for UnconfirmedOffer {}

async fn negotiate(
    net: &rtc::Network,
    mailbox: Option<&mailbox::Mailbox>,
    link: Arc<Link>,
    dir: &Path,
    activate: bool,
    publishing: &mut bool,
) -> Result<(rtc::Peer, rtc::Secure, Uuid, String)> {
    let path = dir.join("sequence");
    let seq = read::<u64>(&path)?
        .checked_add(1)
        .context("sequence exhausted")?;
    advance(&path, seq)?;
    let nonce = rand::random();
    let pc = rtc::Peer::new(net).await?;
    let first = pc.open().await?;
    let sdp = pc.local(None).await?;
    tracing::debug!("private candidates gathered");
    let offer = signal::Signal {
        nonce,
        sdp,
        expires: now()? + 60,
        certificate: None,
    };
    let answer = if let Some(mailbox) = mailbox {
        mailbox.exchange(&link, seq, offer).await?
    } else {
        // Keep the terminal publication guard until either the helper
        // acknowledges the offer or the hub authenticates that exact offer.
        *publishing = true;
        match signal::send(&link, net.port, seq, offer)
            .await
            .map_err(|_| UnconfirmedOffer)?
        {
            signal::Publication::Confirmed => {
                *publishing = false;
                tracing::debug!("private offer published");
                signal::wait(&link, net.port, seq - 1, Some(nonce)).await.1
            }
            signal::Publication::Silent => {
                tracing::debug!("checking original answer after silent local offer");
                let answer = signal::recover_answer(&link, net.port, seq, nonce)
                    .await
                    .map_err(|_| UnconfirmedOffer)?;
                *publishing = false;
                answer
            }
        }
    };
    tracing::debug!("authenticated private answer received");
    let tls = rtc::client(answer.certificate.context("missing certificate")?)?;
    pc.answer(answer.sdp).await?;
    let io = timeout(Duration::from_secs(20), first)
        .await
        .map_err(|_| selection::Unreachable)??;
    tracing::debug!("private data channel open");
    let mut control = rtc::connect(io, &tls, &link, nonce).await?;
    control.write_u8(activate.into()).await?;
    control.flush().await?;
    let generation = Uuid::from_u128(control.read_u128().await?);
    let len = control.read_u16().await?;
    ensure!(if activate {
        (1..=128).contains(&len)
    } else {
        len == 0
    });
    let mut code = vec![0; len.into()];
    control.read_exact(&mut code).await?;
    ensure!(
        code.iter()
            .all(|v| v.is_ascii_alphanumeric() || matches!(v, b'-' | b'_'))
    );
    Ok((pc, control, generation, String::from_utf8(code)?))
}

fn origins(path: PathBuf) -> OriginStore {
    Arc::new(move |key, port| {
        let path = path.clone();
        Box::pin(async move {
            let mut apps: BTreeMap<String, (u8, Option<u16>)> = read(&path)?;
            let slot = match apps.get(&key) {
                Some((slot, saved)) => (*slot, port.or(*saved)),
                None => (
                    (2..=254)
                        .find(|v| !apps.values().any(|(n, _)| n == v))
                        .context("app origin pool full")?,
                    port,
                ),
            };
            if apps.insert(key, slot) != Some(slot) {
                util::write_atomic(&path, &serde_json::to_vec(&apps)?)?;
            }
            Ok(slot)
        })
    })
}

struct ProfileLock(std::fs::File);

impl Drop for ProfileLock {
    fn drop(&mut self) {
        // A child between fork and exec can otherwise keep the descriptor
        // locked briefly after the operation has returned.
        let _ = self.0.unlock();
    }
}

fn lock_profile(dir: &Path) -> Result<ProfileLock> {
    let guard = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("active"))?;
    guard.try_lock().context("profile already running")?;
    Ok(ProfileLock(guard))
}

pub async fn link_tailnet(paths: &Paths, name: &str, url: &str) -> Result<()> {
    let dir = profile_dir(paths, name)?;
    let _guard = lock_profile(&dir)?;
    let profile: Profile = read(&dir.join("profile"))?;
    let link = Link::new(
        profile.seed,
        hex::decode(&profile.approval.key)?,
        profile.approval.secret,
    )?;
    let binding = selection::Binding::establish(url, &link).await?;
    create(&dir.join("binding"), &binding)?;
    Ok(())
}

pub async fn connect(
    paths: &Paths,
    name: &str,
    url_file: Option<&Path>,
    open: fn(&str),
    choice: Choice,
    relay: Option<(&str, &Path)>,
    mailbox: Option<(&str, &Path)>,
) -> Result<()> {
    let dir = profile_dir(paths, name)?;
    ensure!(
        choice == Choice::Private || url_file.is_none(),
        "URL files are only for explicit private routes"
    );
    if let Some(output) = url_file {
        ensure!(!output.try_exists()?, "activation URL file already exists");
    }
    let path = dir.join("profile");
    // A separately named lock survives atomic replacement of profile files.
    let _guard = lock_profile(&dir)?;
    let mut profile: Profile = read(&path)?;
    let approval = &profile.approval;
    let link = Arc::new(Link::new(
        profile.seed,
        hex::decode(&approval.key)?,
        approval.secret,
    )?);
    let binding_path = dir.join("binding");
    let mut binding: Option<selection::Binding> =
        if binding_path.try_exists()? && choice != Choice::Private {
            Some(read(&binding_path)?)
        } else {
            None
        };
    let mut allow_serve = false;
    if choice != Choice::Private {
        let bound = binding
            .as_mut()
            .context("First verify both routes with private link-tailnet")?;
        if bound.first(choice) == Choice::Tailscale {
            match bound.verify(&link).await {
                Ok(()) => {
                    bound.success(&dir, Choice::Tailscale)?;
                    open(&bound.origin);
                    return Ok(());
                }
                Err(e) if choice == Choice::Auto && e.is::<selection::Unreachable>() => {
                    progress(format_args!(
                        "Verified Tailscale node offline. Trying private access."
                    ));
                }
                Err(e) => return Err(e),
            }
        } else {
            allow_serve = true;
        }
    }
    // A preferred verified Serve login needs neither private credential.
    let net = rtc::Network::load(paths)?;
    let net = match relay {
        Some((url, file)) => PairRelay::from_file(url.into(), file)?.network(net.port, "client")?,
        None => net,
    };
    let mailbox = mailbox
        .map(|(origin, path)| mailbox::Mailbox::load(origin, path, &net))
        .transpose()?;
    if mailbox.is_none() {
        signal::helper()?;
    }
    if allow_serve && mailbox.is_none() {
        // An unavailable local node can be diagnosed before issuing an
        // offer. A missing or invalid answer might instead be revocation.
        let node = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, net.port));
        if !matches!(timeout(Duration::from_secs(2), node).await, Ok(Ok(_))) {
            let bound = binding.as_mut().context("missing binding")?;
            bound.verify(&link).await?;
            bound.success(&dir, Choice::Tailscale)?;
            open(&bound.origin);
            return Ok(());
        }
    }
    let dial = Arc::new(Dial(RwLock::new(None)));
    let config = GatewayConfig {
        bind: [127, profile.namespace, 1, 3].into(),
        port: profile.port,
        shell_host: approval.host.clone(),
        app_origins: vec![],
        origin_namespace: profile.namespace,
        upstream: Upstream::authenticated(approval.host.clone(), approval.port, dial.clone()),
    };
    let gateway = Gateway::start_desktop(config, None, origins(dir.join("apps"))).await?;
    if profile.port == 0 {
        profile.port = gateway.local_addr.port();
        util::write_atomic(&path, &serde_json::to_vec(&profile)?)?;
    }
    let mut generation = None;
    let mut delay = 2;
    // Keep one registration across disconnect, backoff and negotiation.
    // A stop arriving as a stream fails must not be lost to a reconnect.
    let stop = tokio::signal::ctrl_c();
    tokio::pin!(stop);
    loop {
        let first = generation.is_none();
        let mut publishing = false;
        progress(format_args!("Negotiating private route…"));
        let result = tokio::select! {
            biased;
            _=&mut stop=>break,
            result=timeout(Duration::from_secs(55),negotiate(&net,mailbox.as_ref(),link.clone(),&dir,first,&mut publishing))=>result,
        };
        let (pc, control, current, code) = match result {
            Ok(Ok(value)) => value,
            Err(_) if publishing => bail!(UnconfirmedOffer),
            Ok(Err(e)) if e.is::<mailbox::Failure>() || e.is::<UnconfirmedOffer>() => {
                return Err(e);
            }
            Err(_) if mailbox.is_some() => bail!(
                "Private connection timed out. Publication may have succeeded. Check mailbox, hub and ICE settings before a fresh login."
            ),
            _ if !first => {
                progress(format_args!(
                    "Private route offline. Retrying connection in {delay}s; requests are discarded."
                ));
                tokio::select! {biased; _=&mut stop=>break,_=tokio::time::sleep(Duration::from_secs(delay))=>{}}
                delay = (delay * 2).min(120);
                continue;
            }
            Ok(Err(e)) if allow_serve && e.is::<selection::Unreachable>() => {
                let bound = binding.as_mut().context("missing binding")?;
                bound.verify(&link).await?;
                bound.success(&dir, Choice::Tailscale)?;
                open(&bound.origin);
                return Ok(());
            }
            // Upstream errors can contain endpoint addresses and SDP.
            Ok(Err(e)) if e.is::<rtc::RelayUnavailable>() => bail!(rtc::RelayUnavailable),
            Ok(Err(_)) if mailbox.is_some() => {
                bail!("Private connection failed. Check the pairing, clock and ICE settings.")
            }
            Ok(Err(_)) => bail!(
                "Private connection failed. Check the local Freenet node, helper, pairing, clock and ICE settings."
            ),
            Err(_) => {
                bail!("No authenticated route. Check Freenet, pairing, clock and ICE settings.")
            }
        };
        ensure!(
            generation.is_none_or(|previous| previous == current),
            "The hub session ended. Run orqella private connect {name} again for a fresh login."
        );
        generation = Some(current);
        let (tx, rx) = mpsc::channel(64);
        *dial.0.write().await = Some(tx);
        delay = 2;
        progress(format_args!(
            "Authenticated via {}. Gateway: {} (Ctrl-C to stop)",
            pc.route().await,
            gateway.base_url
        ));
        if first {
            if let Ok(mut bound) = read::<selection::Binding>(&binding_path)
                && bound.success(&dir, Choice::Private).is_err()
            {
                progress(format_args!("Could not save the last working route."));
            }
            let url = format!("{}#orqella_native={code}", gateway.base_url);
            if let Some(output) = url_file {
                create(output, &url)?;
            } else {
                tokio::task::spawn_blocking(move || open(&url));
            }
        }
        tokio::select! {
            biased;
            _=&mut stop=>break,
            _=drive(control,rx)=>{},
            _=async {while !pc.ended(){tokio::time::sleep(Duration::from_secs(2)).await;}}=>{},
        }
        *dial.0.write().await = None;
    }
    drop(gateway);
    Ok(())
}

#[cfg(all(test, unix))]
#[test]
fn progress_survives_closed_launcher_pipe() {
    // Exercise real stderr without redirecting the parallel test runner.
    const CHILD: &str = "ORQELLA_TEST_CLOSED_PROGRESS";
    if std::env::var_os(CHILD).is_some() {
        progress(format_args!("Negotiating private route…"));
        println!("continued after progress");
        return;
    }
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "private_route::client::progress_survives_closed_launcher_pipe",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .stderr(writer)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("continued after progress"));
}

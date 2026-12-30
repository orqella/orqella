//! A directional register per device. Only connection descriptions go here.
use super::*;
use aws_lc_rs::aead;
use std::process::Stdio;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
};

const DOMAIN: &[u8] = b"orqella/register/2\0";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Signal {
    pub expires: u64,
    pub nonce: [u8; 32],
    pub sdp: String,
    // Only the answer includes the short-lived inner TLS certificate.
    pub certificate: Option<String>,
}

// Offer mailbox is stable so a hub can subscribe. Answer addresses are
// attempt-specific: a restart must never depend on a stale cached answer.
pub(super) fn selector(answer: Option<[u8; 32]>) -> [u8; 32] {
    answer
        .map(|nonce| Sha256::digest(nonce).into())
        .unwrap_or_default()
}

fn encryption(link: &Link) -> Result<aead::LessSafeKey> {
    Ok(aead::LessSafeKey::new(aead::UnboundKey::new(
        &aead::AES_256_GCM,
        &link.secret,
    )?))
}

pub(super) fn seal(link: &Link, seq: u64, signal: &Signal) -> Result<Vec<u8>> {
    let mut out = DOMAIN.to_vec();
    out.extend(seq.to_be_bytes());
    out.extend(selector(signal.certificate.as_ref().map(|_| signal.nonce)));
    let iv = rand::random::<[u8; 12]>();
    let mut data = serde_json::to_vec(signal)?;
    encryption(link)?.seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(iv),
        aead::Aad::from(&out),
        &mut data,
    )?;
    out.extend(iv);
    out.extend(data);
    out.extend(link.sign(&out)?);
    ensure!(
        out.len() <= 16384,
        "too many ICE candidates for the register"
    );
    Ok(out)
}

pub(super) fn open(
    link: &Link,
    bytes: &[u8],
    floor: u64,
    answer: Option<[u8; 32]>,
) -> Result<(u64, Signal)> {
    let n = DOMAIN.len() + 8 + 32;
    ensure!(bytes.starts_with(DOMAIN) && (n + 28 + SIG..=16384).contains(&bytes.len()));
    ensure!(bytes[n - 32..n] == selector(answer));
    let seq = u64::from_be_bytes(bytes[DOMAIN.len()..n - 32].try_into()?);
    ensure!(seq > floor);
    let (signed, sig) = bytes.split_at(bytes.len() - SIG);
    link.verify(signed, sig)?;
    let iv = aead::Nonce::try_assume_unique_for_key(&signed[n..n + 12])?;
    let mut data = signed[n + 12..].to_vec();
    let clear = encryption(link)?.open_in_place(iv, aead::Aad::from(&signed[..n]), &mut data)?;
    let value: Signal = serde_json::from_slice(clear)?;
    let now = now()?;
    ensure!(value.expires > now && value.expires <= now + 120);
    ensure!(value.certificate.is_some() == answer.is_some());
    if let Some(nonce) = answer {
        ensure!(nonce == value.nonce && seq == floor + 1);
    }
    Ok((seq, value))
}

pub(super) fn helper() -> Result<PathBuf> {
    let path = std::env::current_exe()?
        .with_file_name(format!("orqella-freenet{}", std::env::consts::EXE_SUFFIX));
    ensure!(path.is_file(), "install orqella-freenet next to orqella");
    Ok(path)
}

// Pass only public mailbox parameters and sealed records through anonymous
// pipes. No shell, PATH lookup, inherited environment or node diagnostics.
async fn mailbox(
    port: u16,
    public: &[u8],
    answer: Option<[u8; 32]>,
    state: &[u8],
) -> Result<Child> {
    let mut child = Command::new(helper()?)
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().context("helper input")?;
    input.write_all(b"OQR2").await?;
    input.write_u16(port).await?;
    input.write_all(public).await?;
    input.write_all(&selector(answer)).await?;
    input.write_all(state).await?;
    drop(input);
    Ok(child)
}

async fn acknowledged(
    mut output: impl tokio::io::AsyncRead + Unpin,
    waiting_for_first_byte: &mut bool,
) -> Result<()> {
    *waiting_for_first_byte = true;
    let first = output.read_u8().await?;
    *waiting_for_first_byte = false;
    ensure!(
        first == 0 && output.read_u8().await? == 0 && output.read(&mut [0]).await? == 0,
        "invalid register acknowledgement"
    );
    Ok(())
}

pub(super) enum Publication {
    Confirmed,
    Silent,
}

pub(super) async fn send(link: &Link, port: u16, seq: u64, signal: Signal) -> Result<Publication> {
    let state = seal(link, seq, &signal)?;
    let mut waiting = false;
    let result = timeout(Duration::from_secs(12), async {
        let mut child = mailbox(
            port,
            link.key.public_key().as_ref(),
            signal.certificate.map(|_| signal.nonce),
            &state,
        )
        .await?;
        acknowledged(child.stdout.take().context("helper output")?, &mut waiting).await?;
        ensure!(child.wait().await?.success(), "no register acknowledgement");
        Ok(Publication::Confirmed)
    })
    .await;
    match result {
        // Only a timeout after the entire frame was handed to the helper
        // and before any reply byte is eligible for read-only recovery.
        Err(_) if waiting => Ok(Publication::Silent),
        other => other?,
    }
}

// A silent PUT is still unconfirmed. Retry only a clean, explicit miss
// from the helper, and never ignore an invalid response or reopen a PUT.
pub(super) async fn recover_answer(
    link: &Link,
    port: u16,
    seq: u64,
    nonce: [u8; 32],
) -> Result<Signal> {
    let selector = Some(nonce);
    let mut delay = Duration::from_millis(250);
    timeout(Duration::from_secs(15), async {
        loop {
            let answer = timeout(Duration::from_secs(5), async {
                let mut child = mailbox(port, &link.remote, selector, &[]).await?;
                let mut output = child.stdout.take().context("helper output")?;
                let size = output.read_u16().await?;
                if size == u16::MAX {
                    ensure!(output.read(&mut [0]).await? == 0 && child.wait().await?.success());
                    return Ok::<_, anyhow::Error>(None);
                }
                ensure!((1..=16384).contains(&size));
                let mut bytes = vec![0; usize::from(size)];
                output.read_exact(&mut bytes).await?;
                Ok(Some(open(link, &bytes, seq - 1, selector)?.1))
            })
            .await??;
            if let Some(answer) = answer {
                return Ok(answer);
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(1));
        }
    })
    .await?
}

async fn subscribe(
    link: &Link,
    port: u16,
    floor: u64,
    answer: Option<[u8; 32]>,
) -> Result<(u64, Signal)> {
    let mut child = mailbox(port, &link.remote, answer, &[]).await?;
    let output = child.stdout.as_mut().context("helper output")?;
    loop {
        let size = output.read_u16().await? as usize;
        // An explicit GET miss terminates this subscription. The caller
        // waits before opening another, just as it does after a node error.
        ensure!(size != usize::from(u16::MAX), "register not found");
        ensure!((1..=16384).contains(&size));
        let mut bytes = vec![0; size];
        output.read_exact(&mut bytes).await?;
        let result = open(link, &bytes, floor, answer);
        // A notification can race the GET, and caches can return a stale value.
        if result.is_ok() {
            return result;
        }
    }
}

pub(super) async fn wait(
    link: &Link,
    port: u16,
    floor: u64,
    answer: Option<[u8; 32]>,
) -> (u64, Signal) {
    // A live helper can miss an update while still holding the old GET
    // open. Fetch a fresh snapshot well within the client's 55s attempt.
    // Only replace the read; never repeat a publication or lower the floor.
    let (limit, max_backoff) = if answer.is_some() { (5, 1) } else { (15, 5) };
    wait_for_record(
        Duration::from_secs(limit),
        Duration::from_secs(max_backoff),
        || subscribe(link, port, floor, answer),
    )
    .await
}

async fn wait_for_record<F: Future<Output = Result<(u64, Signal)>>>(
    limit: Duration,
    max_backoff: Duration,
    mut read: impl FnMut() -> F,
) -> (u64, Signal) {
    let mut delay = Duration::from_millis(250);
    loop {
        if let Ok(Ok(record)) = timeout(limit, read()).await {
            return record;
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(max_backoff);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn silent_subscription_is_dropped_before_reading_a_fresh_verified_offer() -> Result<()> {
        let sender = Link::new([1; 32], public([2; 32])?, [3; 32])?;
        let receiver = Link::new([2; 32], public([1; 32])?, [3; 32])?;
        let offer = Signal {
            expires: now()? + 60,
            nonce: [4; 32],
            sdp: "example".into(),
            certificate: None,
        };
        let stale = seal(&sender, 1, &offer)?;
        let fresh = seal(&sender, 2, &offer)?;
        let active = Arc::new(());
        let mut reads = 0;
        let result = wait_for_record(Duration::from_millis(20), Duration::from_secs(5), || {
            reads += 1;
            let first = reads == 1;
            assert_eq!(Arc::strong_count(&active), 1, "overlapping subscriptions");
            let guard = active.clone();
            let record = if first { &stale } else { &fresh };
            let receiver = &receiver;
            async move {
                let _guard = guard;
                let result = open(receiver, record, 1, None);
                if first {
                    assert!(result.is_err());
                    return std::future::pending().await;
                }
                result
            }
        });
        let (sequence, signal) = timeout(Duration::from_secs(3), result).await?;
        assert_eq!(reads, 2);
        assert_eq!(sequence, 2);
        assert_eq!(signal.nonce, offer.nonce);
        Ok(())
    }

    #[tokio::test]
    async fn only_one_exact_empty_frame_acknowledges_a_write() {
        let mut waiting = false;
        assert!(acknowledged(&[0, 0][..], &mut waiting).await.is_ok());
        assert!(!waiting);
        for bytes in [
            &[][..],
            &[0],
            &[0, 1],
            &[255, 255],
            &[0, 0, 0],
            &[0, 0, 0, 0],
        ] {
            assert!(acknowledged(bytes, &mut waiting).await.is_err());
        }
    }

    #[tokio::test]
    async fn only_silence_before_the_first_byte_can_recover() -> Result<()> {
        for prefix in [&[][..], &[0], &[0, 0]] {
            let (mut input, output) = tokio::io::duplex(8);
            input.write_all(prefix).await?;
            let mut waiting = false;
            assert!(
                timeout(
                    Duration::from_millis(20),
                    acknowledged(output, &mut waiting)
                )
                .await
                .is_err()
            );
            assert_eq!(waiting, prefix.is_empty());
        }
        Ok(())
    }

    #[test]
    fn rejects_wrong_sender_direction_key_expiry_replay_and_substitution() -> Result<()> {
        let a = Link::new([1; 32], public([2; 32])?, [3; 32])?;
        let b = Link::new([2; 32], public([1; 32])?, [3; 32])?;
        let c = Link::new([2; 32], public([1; 32])?, [4; 32])?;
        let mut value = Signal {
            expires: now()? + 60,
            nonce: [5; 32],
            sdp: "example".into(),
            certificate: None,
        };
        let mut bytes = seal(&a, 7, &value)?;
        assert!(open(&b, &bytes, 6, None).is_ok());
        assert!(open(&b, &bytes, 7, None).is_err());
        assert!(open(&a, &bytes, 6, None).is_err());
        assert!(open(&c, &bytes, 6, None).is_err());
        assert!(open(&b, &bytes, 6, Some([5; 32])).is_err());
        bytes[50] ^= 1;
        assert!(open(&b, &bytes, 6, None).is_err());
        value.certificate = Some("example".into());
        let bytes = seal(&a, 7, &value)?;
        assert!(open(&b, &bytes, 6, Some([5; 32])).is_ok());
        assert!(open(&b, &bytes, 6, Some([6; 32])).is_err());
        value.expires = now()?;
        assert!(open(&b, &seal(&a, 7, &value)?, 6, Some([5; 32])).is_err());
        Ok(())
    }
}

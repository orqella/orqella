//! Only a new connection can select a route. Neither a dashboard request
//! nor a session token travels from one authorization domain to the other.
use super::*;
use orqella_desktop_transport::{SystemTailnetPeer, probe_system_tailnet, verified_hub};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Choice {
    Private,
    Auto,
    Tailscale,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Challenge {
    pub device: [u8; 32],
    pub nonce: [u8; 32],
    pub origin: String,
}

impl Challenge {
    pub fn message(&self) -> Vec<u8> {
        [
            b"orqella/serve-binding/1\0".as_slice(),
            &self.device,
            &self.nonce,
            self.origin.as_bytes(),
        ]
        .concat()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binding {
    pub origin: String,
    node: String,
    tailnet_last: bool,
}

#[derive(Debug)]
pub(super) struct Unreachable;
impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("route unreachable")
    }
}
impl std::error::Error for Unreachable {}

impl Binding {
    pub fn first(&self, choice: Choice) -> Choice {
        match choice {
            Choice::Auto if self.tailnet_last => Choice::Tailscale,
            Choice::Auto => Choice::Private,
            other => other,
        }
    }

    pub fn success(&mut self, dir: &Path, choice: Choice) -> Result<()> {
        self.tailnet_last = choice == Choice::Tailscale;
        util::write_atomic(&dir.join("binding"), &serde_json::to_vec(self)?)?;
        util::sync_dir(dir)
    }

    fn verify_node(&self, peers: &[SystemTailnetPeer]) -> Result<()> {
        // A missing peer might mean access was removed. Only an unambiguous,
        // still pinned but offline peer is a reachability failure.
        let mut view = peers.to_vec();
        let peer = view
            .iter_mut()
            .find(|p| p.node_id == self.node)
            .context("Tailscale identity unavailable")?;
        let online = peer.online;
        peer.online = true;
        let verified = verified_hub(&view, &self.origin, Some(&self.node))?;
        ensure!(
            verified.url == self.origin,
            "Tailscale address changed; verify the pairing again"
        );
        if !online {
            return Err(Unreachable.into());
        }
        Ok(())
    }

    pub async fn establish(url: &str, link: &Link) -> Result<Self> {
        let status = probe_system_tailnet().await;
        ensure!(
            status.running && !status.needs_login,
            "Sign in to Tailscale first"
        );
        let hub = verified_hub(&status.peers, url, None)?;
        let binding = Self {
            origin: hub.url,
            node: hub.node_id,
            tailnet_last: false,
        };
        binding.verify(link).await?;
        Ok(binding)
    }

    pub async fn verify(&self, link: &Link) -> Result<()> {
        let status = probe_system_tailnet().await;
        ensure!(
            status.running && !status.needs_login && status.error.is_none(),
            "Check Tailscale sign-in"
        );
        self.verify_node(&status.peers)?;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(6))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()?;
        let origin = &self.origin;
        let challenge = Challenge {
            device: Sha256::digest(link.key.public_key().as_ref()).into(),
            nonce: rand::random(),
            origin: origin.clone(),
        };
        let mut result = client
            .post(format!("{origin}/__orqella/private-binding"))
            .header("X-Orqella", "1")
            .json(&challenge)
            .send()
            .await?;
        ensure!(
            result.status() == 200
                && !result.headers().contains_key("set-cookie")
                && result.content_length().is_none_or(|n| n == SIG as u64)
                && result
                    .headers()
                    .get("content-type")
                    .is_some_and(|v| v == "application/octet-stream"),
            "Check Serve access and the active pairing"
        );
        // Enforce the exact signature size even on chunked replies.
        let mut signature = Vec::with_capacity(SIG);
        while let Some(chunk) = result.chunk().await? {
            ensure!(chunk.len() <= SIG - signature.len(), "Oversized hub proof");
            signature.extend_from_slice(&chunk);
        }
        ensure!(signature.len() == SIG, "Incomplete hub proof");
        link.verify(&challenge.message(), &signature)
            .context("Tailscale destination differs from the approved hub")?;
        let status = probe_system_tailnet().await;
        ensure!(status.running && !status.needs_login && status.error.is_none());
        self.verify_node(&status.peers)
            .map_err(|_| anyhow::anyhow!("Tailscale identity changed during login"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selection_requires_a_unique_unchanged_peer_and_remembers_success() -> Result<()> {
        let home = tempfile::tempdir()?;
        let mut binding = Binding {
            origin: "https://hub.tail.ts.net:9443".into(),
            node: "node-1".into(),
            tailnet_last: false,
        };
        assert_eq!(binding.first(Choice::Auto), Choice::Private);
        binding.success(home.path(), Choice::Tailscale)?;
        let mut restored: Binding = read(&home.path().join("binding"))?;
        assert_eq!(restored.first(Choice::Auto), Choice::Tailscale);
        assert_eq!(restored.first(Choice::Private), Choice::Private);
        restored.success(home.path(), Choice::Private)?;
        assert_eq!(restored.first(Choice::Auto), Choice::Private);
        let peer = SystemTailnetPeer {
            dns_name: "hub.tail.ts.net.".into(),
            node_id: "node-1".into(),
            online: true,
            ..Default::default()
        };
        binding.verify_node(std::slice::from_ref(&peer))?;
        let offline = SystemTailnetPeer {
            online: false,
            ..peer.clone()
        };
        assert!(
            binding
                .verify_node(std::slice::from_ref(&offline))
                .unwrap_err()
                .is::<Unreachable>()
        );
        for bad in [
            vec![],
            vec![peer.clone(), offline.clone()],
            vec![SystemTailnetPeer {
                dns_name: "other.tail.ts.net".into(),
                ..offline.clone()
            }],
            vec![SystemTailnetPeer {
                node_id: "replacement".into(),
                ..offline
            }],
        ] {
            assert!(!binding.verify_node(&bad).unwrap_err().is::<Unreachable>());
        }
        Ok(())
    }
}

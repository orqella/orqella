//! An explicit per-pair hub discovery path. Neither endpoint can redirect
//! the other. Publish each answer once, on the path that supplied its offer.
use super::*;
use std::{collections::HashMap, sync::Mutex};
use tokio::sync::watch;

pub(crate) type Listeners = Mutex<HashMap<Uuid, watch::Sender<Option<Route>>>>;

#[derive(Clone)]
pub(crate) enum Route {
    Local,
    Https {
        origin: String,
        client: reqwest::Client,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Setting {
    hub: String,
    destination: String,
}

pub(super) fn client(seconds: u64) -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .tls_backend_preconfigured(crate::update::hub_tls()?)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(seconds))
        .build()?)
}

impl Route {
    pub(super) fn new(destination: &str) -> Result<Self> {
        if destination == "local" {
            signal::helper()?;
            Ok(Self::Local)
        } else {
            invite::check_origin(destination)?;
            Ok(Self::Https {
                origin: destination.into(),
                client: client(20)?,
            })
        }
    }

    pub(super) fn save(&self, paths: &Paths, id: &str, key: &[u8]) -> Result<()> {
        let destination = match self {
            Self::Local => "local".into(),
            Self::Https { origin, .. } => origin.clone(),
        };
        let dir = root(paths)?;
        let setting = Setting {
            hub: fingerprint(key),
            destination,
        };
        util::write_atomic(
            &dir.join(format!("{id}.discovery")),
            &serde_json::to_vec(&setting)?,
        )?;
        util::sync_dir(&dir)
    }

    pub(super) fn load(paths: &Paths, id: &str, key: &[u8]) -> Result<Self> {
        let path = root(paths)?.join(format!("{id}.discovery"));
        // Legacy pairs have no file. A damaged setting must not silently
        // select another transport or send proofs for a replacement key.
        if let Err(e) = std::fs::symlink_metadata(&path) {
            ensure!(e.kind() == std::io::ErrorKind::NotFound);
            return Self::new("local");
        }
        let setting: Setting = read(&path)?;
        ensure!(setting.hub == fingerprint(key));
        Self::new(&setting.destination)
    }

    pub(super) async fn offer(&self, link: &Link, port: u16, floor: u64) -> (u64, signal::Signal) {
        let Self::Https { origin, client } = self else {
            return signal::wait(link, port, floor, None).await;
        };
        let mut delay = 1;
        loop {
            let poll = exchange(client, origin, link, Operation::Poll(floor));
            match timeout(Duration::from_secs(25), poll).await {
                Ok(Ok(Some(bytes))) => {
                    if let Ok(offer) = signal::open(link, &bytes, floor, None) {
                        return offer;
                    }
                }
                Ok(Ok(None)) => delay = 1,
                _ if delay == 1 => tracing::warn!(
                    "private HTTPS discovery unavailable; check hub origin, mailbox pins, TLS and operator node"
                ),
                _ => {}
            }
            tokio::time::sleep(Duration::from_secs(delay)).await;
            delay = (delay * 2).min(8);
        }
    }

    pub(super) async fn answer(
        &self,
        link: &Link,
        port: u16,
        seq: u64,
        answer: signal::Signal,
    ) -> Result<()> {
        let Self::Https { origin, client } = self else {
            ensure!(matches!(
                signal::send(link, port, seq, answer).await?,
                signal::Publication::Confirmed
            ));
            return Ok(());
        };
        ensure!(answer.certificate.is_some());
        let record = signal::seal(link, seq, &answer)?;
        timeout(
            Duration::from_secs(14),
            exchange(client, origin, link, Operation::Publish(record)),
        )
        .await??;
        Ok(())
    }
}

enum Operation {
    Poll(u64),
    Publish(Vec<u8>),
}

pub(super) fn empty(response: &reqwest::Response) -> bool {
    response.status() == 204 && !response.headers().contains_key("content-encoding")
}

pub(super) async fn binary(mut response: reqwest::Response, max: usize) -> Result<Vec<u8>> {
    ensure!(
        response.status() == 200
            && !response.headers().contains_key("content-encoding")
            && response.headers().get_all("content-type").iter().count() == 1
            && response
                .headers()
                .get("content-type")
                .is_some_and(|v| v == "application/octet-stream")
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(bytes.len() + chunk.len() <= max);
        bytes.extend(chunk);
    }
    ensure!(!bytes.is_empty());
    Ok(bytes)
}

async fn exchange(
    client: &reqwest::Client,
    origin: &str,
    link: &Link,
    op: Operation,
) -> Result<Option<Vec<u8>>> {
    let post = |path: &str| {
        client
            .post(format!("{origin}/v1/hub/{path}"))
            .header("content-type", "application/octet-stream")
    };
    let response = post("challenge")
        .timeout(Duration::from_secs(5))
        .body(Vec::new())
        .send()
        .await?;
    let nonce = binary(response, 32).await?;
    ensure!(nonce.len() == 32);
    let (action, code, payload) = match op {
        Operation::Poll(floor) => ("poll", 1, floor.to_be_bytes().to_vec()),
        Operation::Publish(record) => ("publish", 2, record),
    };
    let msg = [
        b"orqella/mailbox-hub/1\0".as_slice(),
        origin.as_bytes(),
        &[0],
        &link.remote,
        &nonce,
        &[code],
        &payload,
    ]
    .concat();
    let body = [nonce, link.sign(&msg)?, payload].concat();
    let response = post(action).body(body).send().await?;
    if empty(&response) {
        return Ok(None);
    }
    ensure!(code == 1);
    Ok(Some(binary(response, 16384).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn settings_pin_the_hub_and_do_not_save_credentials() -> Result<()> {
        let home = tempfile::tempdir()?;
        let paths = Paths::from_root(home.path())?;
        let origin = "https://box.example:9445";
        let route = Route::new(origin)?;
        let key = public([1; 32])?;
        route.save(&paths, "device", &key)?;
        let path = root(&paths)?.join("device.discovery");
        let setting: serde_json::Value = read(&path)?;
        assert_eq!(
            setting,
            serde_json::json!({"destination":origin, "hub":fingerprint(&key)})
        );
        assert!(matches!(
            Route::load(&paths, "device", &key)?,
            Route::Https { .. }
        ));
        assert!(Route::load(&paths, "device", &public([2; 32])?).is_err());
        util::write_atomic(&path, b"{}")?;
        assert!(Route::load(&paths, "device", &key).is_err());
        for bad in [
            "https://box.example/",
            "http://box.example",
            "https://user@box.example",
            "https://box.example?token",
        ] {
            assert!(Route::new(bad).is_err());
        }
        Ok(())
    }
}

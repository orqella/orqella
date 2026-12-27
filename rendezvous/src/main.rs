use anyhow::{Context, Result, ensure};
use iroh::{Endpoint, EndpointAddr, SecretKey, endpoint::presets::Minimal};
use iroh_relay::{
    server::{self, testing},
    tls::CaTlsConfig,
};
use orqella_rendezvous::{Register, api};
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use std::time::{Duration, Instant};

const ALPN: &[u8] = b"orqella/probe/1";

fn builder(secret: SecretKey) -> iroh::endpoint::Builder {
    Endpoint::builder(Minimal)
        .clear_ip_transports()
        .clear_relay_transports()
        .crypto_provider(std::sync::Arc::new(CryptoProvider {
            kx_groups: vec![aws_lc_rs::kx_group::X25519MLKEM768],
            ..aws_lc_rs::default_provider()
        }))
        .secret_key(secret)
        .alpns(vec![ALPN.to_vec()])
}
async fn endpoint(secret: SecretKey, ip: &str) -> Result<Endpoint> {
    Ok(builder(secret).bind_addr(ip)?.bind().await?)
}

async fn relay() -> Result<()> {
    let (roots, server_config) = testing::self_signed_tls_certs_and_config();
    let mut config = server::ServerConfig::default();
    let mut relay = testing::relay_config();
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let url: iroh::RelayUrl = format!("https://{}", listener.local_addr()?).parse()?;
    relay.tls = Some(server::TlsConfig::from_https_listener(
        listener,
        server::CertConfig::Manual { server_config },
    )?);
    relay.relay_urls = Some(server::RelayUrls::new([url.clone()])?);
    config.relay = Some(relay);
    let _guard = server::Server::spawn(config).await?;
    let build = || {
        builder(SecretKey::generate())
            .ca_tls_config(CaTlsConfig::custom_roots(roots.clone()))
            .relay_mode(iroh::RelayMode::custom([url.clone()]))
    };
    let a = build().bind().await?;
    let b = build().bind().await?;
    b.online().await;
    ensure!(a.bound_sockets().is_empty() && b.bound_sockets().is_empty());
    dial(&a, &b, EndpointAddr::new(b.id()).with_relay_url(url)).await?;
    println!("custom HTTPS relay, no endpoint UDP sockets, hybrid-only: 12/12 streams");
    a.close().await;
    b.close().await;
    Ok(())
}

async fn dial(client: &Endpoint, server: &Endpoint, addr: EndpointAddr) -> Result<()> {
    let expected = client.id();
    let send = async {
        let conn = client.connect(addr, ALPN).await?;
        ensure!(conn.remote_id() == server.id());
        for i in 0..12u8 {
            let (mut tx, mut rx) = conn.open_bi().await?;
            let data = vec![i; 65536];
            tx.write_all(&data).await?;
            tx.finish()?;
            ensure!(rx.read_to_end(data.len()).await? == data);
        }
        conn.close(0u32.into(), b"verified");
        Ok::<_, anyhow::Error>(())
    };
    let receive = async {
        let conn = server.accept().await.context("listener closed")?.await?;
        ensure!(conn.remote_id() == expected);
        for _ in 0..12 {
            let (mut tx, mut rx) = conn.accept_bi().await?;
            let data = rx.read_to_end(65536).await?;
            tx.write_all(&data).await?;
            tx.finish()?;
        }
        conn.closed().await;
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(send, receive)?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(15), relay()).await??;
    let client_key = SecretKey::generate();
    let hub_key = SecretKey::generate();
    let reg = Register::new()?;
    let mut writer = api(7511).await?;
    let mut reader = api(7512).await?;
    let mut last = None;
    for rev in 1..=3 {
        let server = endpoint(hub_key.clone(), "10.20.0.2:0").await?;
        let contact = EndpointAddr::new(server.id()).with_ip_addr(server.bound_sockets()[0]);
        ensure!(contact.relay_urls().next().is_none());
        ensure!(last.as_ref() != Some(&contact));
        let record = reg.seal(rev, &serde_json::to_vec(&contact)?)?;
        reg.publish(&mut writer, record, rev > 1).await?;
        let (seq, bytes) = if rev == 1 {
            reg.read(&mut reader, true).await?
        } else {
            loop {
                let change = reg.changed(&mut reader).await?;
                if change.0 >= rev {
                    break change;
                }
            }
        };
        let decoded: EndpointAddr = serde_json::from_slice(&bytes)?;
        ensure!(seq == rev && decoded == contact);
        println!("contact {rev} authenticated; new UDP mapping");
        if rev == 3 {
            let cold = reg.read(&mut api(7513).await?, false).await?;
            ensure!(cold == (seq, bytes));
            println!("cold peer recovered latest; STOP_OVERLAY");
            tokio::time::sleep(Duration::from_secs(3)).await;
            for port in 7510..7514 {
                ensure!(api(port).await.is_err());
            }
            println!("all four Freenet nodes stopped");
        }
        for _ in 0..if rev == 3 { 3 } else { 1 } {
            let client = endpoint(client_key.clone(), "10.20.0.3:0").await?;
            let start = Instant::now();
            tokio::time::timeout(
                Duration::from_secs(5),
                dial(&client, &server, decoded.clone()),
            )
            .await??;
            println!(
                "fresh endpoint, 12 bidirectional 64 KiB streams in {} ms",
                start.elapsed().as_millis()
            );
            client.close().await;
        }
        last = Some(decoded);
        server.close().await;
    }
    Ok(())
}

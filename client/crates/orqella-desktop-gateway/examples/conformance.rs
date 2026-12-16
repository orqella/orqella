//! Drive the production Desktop gateway against a disposable loopback hub.
//! The browser fixture owns stdin; closing it releases all origin listeners.
use anyhow::{Context, Result};
use orqella_desktop_gateway::{Gateway, GatewayConfig, Upstream};
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<()> {
    let port = std::env::args()
        .nth(1)
        .context("expected a fixture hub port")?
        .parse::<u16>()?;
    let mut config = GatewayConfig::local(0);
    config.upstream = Upstream::http(&config.shell_host, "127.0.0.1", port);
    let gateway = Gateway::start(config).await?;
    // Acknowledge the same operations as the window without changing the
    // user's display or sending a real notification. Settings stays absent.
    gateway.set_notification_sender(Arc::new(|_, _| {}));
    gateway.set_fullscreen_setter(Arc::new(|_| {}));
    println!("{}", gateway.base_url);
    std::io::stdin().read_line(&mut String::new())?;
    gateway.stop().await;
    Ok(())
}

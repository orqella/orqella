//! Orqella daemon and dashboard library surface.

/// Keep the same TLS policy in the CLI and embedded hubs. WebRTC can
/// enable a second provider transitively, making automatic selection ambiguous.
pub fn tls_provider() -> rustls::crypto::CryptoProvider {
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    provider.kx_groups = vec![rustls::crypto::aws_lc_rs::kx_group::X25519MLKEM768];
    provider
        .cipher_suites
        .retain(|suite| suite.tls13().is_some());
    provider
}

pub mod agent;
pub mod backup;
pub mod config;
pub mod downloads;
pub mod fleet;
pub mod hooks;
pub mod hosts;
pub mod http;
pub mod mcp;
pub mod media;
pub mod metrics;
pub mod modules;
pub mod pairing;
pub mod peers;
#[cfg(feature = "private-route")]
pub mod private_route;
pub mod proxy;
pub mod setup;
pub mod shells;
pub mod skill;
pub mod state;
pub mod supervisors;
pub mod tailnet;
pub mod theme;
pub mod update;
pub mod util;
pub mod wake;

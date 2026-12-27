//! Android development process. Only the parent reads stdout; never log it.
use anyhow::{Result, ensure};
use std::{io::Read, path::Path};

#[allow(dead_code, unused_imports)]
#[path = "../../src/private_route/mod.rs"]
mod private_route;
#[allow(dead_code)]
#[path = "../../src/util.rs"]
mod util;

mod config {
    use std::path::PathBuf;
    pub struct Paths {
        pub data_dir: PathBuf,
        pub config_dir: PathBuf,
    }
}

fn tls_provider() -> rustls::crypto::CryptoProvider {
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    provider.kx_groups = vec![rustls::crypto::aws_lc_rs::kx_group::X25519MLKEM768];
    provider
        .cipher_suites
        .retain(|suite| suite.tls13().is_some());
    provider
}

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    let _ = tls_provider().install_default();
    let root = std::env::current_dir()?;
    let paths = config::Paths {
        data_dir: root.clone(),
        config_dir: root,
    };
    match std::env::args().nth(1).as_deref() {
        Some("request") => println!("{}", private_route::request(&paths, Path::new("request"))?),
        Some("import") => {
            let mut fingerprint = String::new();
            std::io::stdin().take(65).read_to_string(&mut fingerprint)?;
            ensure!(fingerprint.len() == 64);
            private_route::import(&paths, "lab", Path::new("approval"), &fingerprint)?;
        }
        Some("connect") => {
            // EOF cancels even if Android kills the WebView process's owner.
            let (tx, rx) = tokio::sync::oneshot::channel();
            std::thread::spawn(move || {
                let _ = std::io::stdin().read_exact(&mut [0]);
                let _ = tx.send(());
            });
            tokio::select! {
                _ = rx => (),
                result = private_route::connect(&paths, "lab", None, |url| {
                    let (shell, app) = orqella_desktop_gateway::android_cookies();
                    println!("{shell}\n{app}\n{url}");
                }) => result?,
            }
        }
        _ => anyhow::bail!("unknown operation"),
    }
    Ok(())
}

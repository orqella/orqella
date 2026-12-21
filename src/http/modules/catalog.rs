//! Index choices and installs belong to the selected destination, even when
//! the dashboard is running on a different hub.
use super::*;
use crate::config::OFFICIAL_MODULE_INDEX_URL;
use crate::modules::{index, manifest::host_platform, package, signing, store::PreparedChange};
use anyhow::ensure;

const MAX_SOURCES: usize = 32;

pub(super) fn index_url(config: &Config, source: &str) -> Result<String> {
    if source.is_empty() {
        return Ok(config.modules.index_url.clone());
    }
    if source == "official" {
        return Ok(OFFICIAL_MODULE_INDEX_URL.to_owned());
    }
    index::validate_source(source)?;
    ensure!(
        config.modules.indexes.iter().any(|s| s == source),
        "index no longer configured; refresh the list"
    );
    Ok(source.to_owned())
}

// A removed source must never silently fall through to the default, even
// when both catalogs carry a newer version of the same module.
pub(super) fn update_source(config: &Config, id: &str, installed: &str) -> Result<String> {
    if installed == index::source_label(id, &config.modules.index_url) {
        return Ok(String::new());
    }
    if installed == index::source_label(id, OFFICIAL_MODULE_INDEX_URL) {
        return Ok("official".into());
    }
    let source = installed
        .strip_prefix(&format!("index:{id}@"))
        .context("original module index unavailable; choose an index in Settings")?;
    if !source.starts_with("machine:") {
        index_url(config, source)?;
    }
    Ok(source.into())
}

fn sources(state: &AppState) -> Value {
    let config = state.config();
    let default = &config.modules.index_url;
    let mut choices = vec![
        json!({"source":"","name":if default == OFFICIAL_MODULE_INDEX_URL {"Orqella · official"} else {"Configured default"}}),
        json!({"source":"local","name":"Local modules · this machine"}),
    ];
    if default != OFFICIAL_MODULE_INDEX_URL {
        choices.push(json!({"source":"official","name":"Orqella · official"}));
    }
    for address in &config.modules.indexes {
        if address != default
            && address != OFFICIAL_MODULE_INDEX_URL
            && index::validate_source(address).is_ok()
        {
            choices.push(json!({"source":address,"name":address,"removable":true}));
        }
    }
    for peer in state.machine_views().into_iter().filter(|p| !p.local) {
        choices.push(json!({"source":format!("machine:{}", peer.id),
            "name":format!("{} · {}",peer.name,peer.id),"online":peer.online}));
    }
    json!({"sources":choices})
}

pub(super) async fn manage(state: &Arc<AppState>, body: &Lifecycle) -> Result<Response> {
    let source = &body.index_source;
    let config = state.config();
    match body.action.as_str() {
        "index_sources" => return Ok(Json(sources(state)).into_response()),
        "index_add" | "index_remove" => {
            ensure!(
                !body.preview,
                "index configuration is not an install preview"
            );
            index::validate_source(source)?;
            let mut next = config.modules.indexes.clone();
            if body.action == "index_add" {
                ensure!(next.len() < MAX_SOURCES, "too many indexes");
                ensure!(
                    !next.contains(source)
                        && source != &config.modules.index_url
                        && source != OFFICIAL_MODULE_INDEX_URL,
                    "index already configured"
                );
                index::fetch(&state.index_client, source).await?;
                next.push(source.clone());
            } else {
                ensure!(next.contains(source), "index is no longer configured");
                next.retain(|url| url != source);
            }
            state
                .update_config_if(
                    |c| {
                        c.modules.indexes == config.modules.indexes
                            && c.modules.index_url == config.modules.index_url
                    },
                    |c| c.modules.indexes = next,
                )?
                .context("indexes changed; refresh before editing")?;
            state.audit(&format!("module.{}", body.action), json!({"source":source}));
            return Ok(Json(sources(state)).into_response());
        }
        "index_local" => return Ok(Json(local(state).await?).into_response()),
        "index_catalog" => (),
        _ => bail!("unknown catalog operation"),
    }
    let store = state.modules.clone();
    if source == "local" || source.starts_with("machine:") {
        let local_only = source == "local";
        let listing = if local_only {
            local(state).await?
        } else {
            let id = source.strip_prefix("machine:").context("invalid index")?;
            let bytes = peer_read(state, id, None).await?;
            let listing: LocalIndex = serde_json::from_slice(&bytes)?;
            ensure!(listing.machine == id, "unexpected source machine");
            listing
        };
        let catalog =
            tokio::task::spawn_blocking(move || listing.catalog(&store, &config, local_only))
                .await??;
        return Ok(Json(catalog).into_response());
    }
    let url = index_url(&config, source)?;
    let index = index::fetch(&state.index_client, &url).await?;
    Ok(Json(
        tokio::task::spawn_blocking(move || {
            index.catalog(&store, &host_platform(), index::MODULE_API_VERSION, &url)
        })
        .await?,
    )
    .into_response())
}

// Deliberately not ModuleView: never serialize paths, runtime settings,
// credentials, grant IDs, work orders or the source machine's Git remote.
#[derive(Serialize, Deserialize)]
struct LocalIndex {
    machine: String,
    signer: String,
    modules: Vec<LocalModule>,
    skipped: usize,
}

#[derive(Serialize, Deserialize)]
struct LocalModule {
    id: String,
    name: String,
    description: String,
    version: String,
    api_version: String,
    permissions: Vec<String>,
    digest: String,
    platforms: Vec<String>,
    artifacts: Vec<String>,
}

fn local_entry(
    store: &crate::modules::ModuleStore,
    entry: crate::modules::store::InstalledModule,
) -> Result<Option<LocalModule>> {
    let digest = signing::digest_tree(&entry.root)?;
    let origin = &entry.state.source;
    if origin != "local"
        && !origin.starts_with("local:")
        && !store.distribution_changed(&entry.manifest.id, &digest)
    {
        return Ok(None);
    }
    let m = crate::modules::Manifest::load(&entry.root)?;
    ensure!(
        m.id == entry.manifest.id,
        "module identity changed; refresh the installation"
    );
    let artifacts = if m.backend.kind == BackendKind::Sidecar && m.backend.command.is_empty() {
        m.backend
            .artifacts
            .into_iter()
            .map(|a| a.platform)
            .collect()
    } else {
        Vec::new()
    };
    Ok(Some(LocalModule {
        id: m.id,
        name: m.name,
        description: m.description,
        version: m.version,
        api_version: m.api_version,
        permissions: m.permissions,
        digest,
        platforms: m.backend.platforms,
        artifacts,
    }))
}

async fn local(state: &Arc<AppState>) -> Result<LocalIndex> {
    let state = state.clone();
    tokio::task::spawn_blocking(move || {
        let key = signing::load_or_create_key(&state.paths)?;
        let mut modules = Vec::new();
        let mut skipped = 0;
        // An incomplete edit or concurrent removal should not hide the other
        // builds or forward a filesystem error (including local paths).
        for entry in state.modules.installed() {
            match local_entry(&state.modules, entry) {
                Ok(Some(module)) => modules.push(module),
                Ok(None) => (),
                Err(_) => skipped += 1,
            }
        }
        Ok(LocalIndex {
            machine: state.config().machine_id.clone(),
            signer: signing::fingerprint(&signing::public_key_hex(&key)),
            modules,
            skipped,
        })
    })
    .await?
}

impl LocalIndex {
    fn catalog(
        self,
        store: &crate::modules::ModuleStore,
        config: &Config,
        local: bool,
    ) -> Result<Value> {
        let platform = host_platform();
        let trusted = local
            || config.trusted_module_keys.iter().any(|key| {
                signing::fingerprint(&key.public_key.to_ascii_lowercase()) == self.signer
            });
        let source = format!("machine:{}#{}", self.machine, self.signer);
        let mut modules = Vec::new();
        for m in self.modules {
            util::validate_module_id(&m.id)?;
            let installed = store.get(&m.id);
            let label = index::source_label(&m.id, &source);
            let switching = installed
                .as_ref()
                .is_some_and(|old| old.state.source != label);
            let compatible = m.api_version == index::MODULE_API_VERSION
                && (m.platforms.is_empty()
                    || m.platforms
                        .iter()
                        .any(|os| os.eq_ignore_ascii_case(crate::modules::manifest::host_os())))
                && (m.artifacts.is_empty()
                    || m.artifacts
                        .iter()
                        .any(|p| p.eq_ignore_ascii_case(&platform)));
            let action = if local {
                "installed"
            } else if !compatible || !trusted {
                "unavailable"
            } else if let Some(old) = &installed {
                if switching {
                    "switch_source"
                } else if store.customized(old)? {
                    "customized"
                } else if store.distribution_changed(&m.id, &m.digest) {
                    "update"
                } else {
                    "installed"
                }
            } else {
                "install"
            };
            modules.push(json!({
                "id":m.id, "name":m.name, "description":m.description, "permissions":m.permissions,
                "latest_version":m.version, "platforms":m.platforms, "source_type":"machine",
                "compatible":compatible, "installed_version":installed.map(|old| old.manifest.version),
                "index_digest":m.digest, "change_action":action, "update_available":action=="update",
            }));
        }
        Ok(
            json!({"modules":modules,"platform":platform,"source":source,"signer":self.signer,"trusted":trusted,"skipped":self.skipped}),
        )
    }
}

async fn peer_read(state: &AppState, machine: &str, module: Option<&str>) -> Result<Vec<u8>> {
    let peer = peer_by_id(state, machine)?;
    let lease = state.destination_lease(&peer)?;
    ensure!(
        peer.effective_machine_id() == machine,
        "source machine changed"
    );
    let base = state
        .peer_url(&peer)
        .context("source machine unavailable")?;
    let base = base.trim_end_matches('/');
    let (request, limit) = match module {
        Some(id) => {
            util::validate_module_id(id)?;
            (
                state
                    .client
                    .get(format!("{base}/api/v1/peer/modules/{id}/export")),
                256 * 1024 * 1024,
            )
        }
        None => (
            state
                .client
                .post(format!("{base}/api/v1/peer/modules/lifecycle"))
                .json(&json!({"action":"index_local"})),
            peers::JSON_LIMIT,
        ),
    };
    let response = peers::with_auth(request, &peer)
        .header("X-Orqella", "1")
        .timeout(Duration::from_secs(PEER_MODULE_EXPORT_TIMEOUT_SECS))
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("could not reach the source machine"))?;
    ensure!(
        response.status().is_success(),
        "source machine rejected the request; check connectivity and index support"
    );
    let bytes = peers::read_reply(response, limit).await?;
    ensure!(
        !lease.is_some_and(|lease| !lease.valid()) && launches::same_route(state, machine, &peer),
        "source route changed; refresh the index"
    );
    Ok(bytes)
}

pub(super) async fn prepare_shared(
    state: &Arc<AppState>,
    source: &str,
    id: &str,
    version: &str,
    digest: &str,
) -> Result<PreparedChange> {
    let (machine, signer) = source
        .strip_prefix("machine:")
        .and_then(|s| s.split_once('#'))
        .context("select the signed machine index again")?;
    let bytes = peer_read(state, machine, Some(id)).await?;
    let store = state.modules.clone();
    let config = state.config();
    let (id, version, digest, signer) = (
        id.to_owned(),
        version.to_owned(),
        digest.to_owned(),
        signer.to_owned(),
    );
    let label = index::source_label(&id, source);
    tokio::task::spawn_blocking(move || {
        let archive = package::import(&bytes)?;
        let verified =
            signing::verify_tree(archive.path(), &config.trusted_module_keys, false, false)?;
        ensure!(
            verified.fingerprint.as_ref() == Some(&signer),
            "machine signing key changed"
        );
        let manifest = crate::modules::Manifest::load(archive.path())?;
        ensure!(
            manifest.api_version == index::MODULE_API_VERSION
                && (manifest.backend.kind != BackendKind::Sidecar
                    || manifest.backend.supported_here()),
            "incompatible shared module"
        );
        let version = if version.is_empty() {
            &manifest.version
        } else {
            &version
        };
        let digest = if digest.is_empty() {
            signing::digest_tree(archive.path())?
        } else {
            digest
        };
        Ok(store
            .prepare_index_tree(archive.path(), false, &id, version, &digest, &label)?
            .restricted())
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_keeps_the_original_index_even_when_defaults_change() {
        let mut config = Config::default();
        let git = "git+https://example.org/catalog.git";
        let endpoint = "https://example.org/api/v1/modules";
        config.modules.indexes = vec![git.into(), endpoint.into()];
        for url in [git, endpoint] {
            let installed = index::source_label("demo", url);
            let selector = update_source(&config, "demo", &installed).unwrap();
            assert_eq!(index_url(&config, &selector).unwrap(), url);
        }
        config.modules.indexes.remove(0);
        assert!(update_source(&config, "demo", &index::source_label("demo", git)).is_err());
        config.modules.index_url = endpoint.into();
        let selector = update_source(&config, "demo", "index:demo").unwrap();
        assert_eq!(
            index_url(&config, &selector).unwrap(),
            OFFICIAL_MODULE_INDEX_URL
        );
        assert!(index_url(&config, "https://unknown.test/index.json").is_err());
    }

    #[test]
    fn added_sources_require_clean_https_addresses() {
        for url in [
            "file:///catalog",
            "http://localhost/index.json",
            "git+ssh://host/repo",
            "git+https://user:token@example.org/repo",
            "https://example.org/?token=value",
            "https://example.org/#fragment",
            "https:///index.json",
            "https://example.org/\n",
        ] {
            assert!(index::validate_source(url).is_err(), "{url}");
        }
    }
}

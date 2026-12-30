use crate::config::{AgentConfig, AgentViewerConfig, Config, Paths};
use crate::metrics::{self};
use crate::modules::manifest::BackendKind;
use crate::modules::store::ModuleLease;
use crate::pairing::AccessLease;
use crate::peers;
use crate::proxy;
use crate::supervisors;
use crate::theme;
use crate::update;
use crate::util;
use anyhow::{Context, Result, bail};
use axum::body::{Body, Bytes};
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{DefaultBodyLimit, FromRequestParts, OriginalUri, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{any, delete, get, post, put};
use axum::{Json, Router};
use base64::Engine as _;
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::future::IntoFuture;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tower::{ServiceExt, make::Shared};

pub(crate) mod app_access;
pub(crate) mod browser_entry;
mod build;
mod capabilities;
pub(crate) mod dashboards;
mod downloads;
mod history;
mod launches;
mod mcp;
mod module_pages;
mod modules;
mod pairing;
mod paths;
#[cfg(feature = "private-route")]
pub(crate) mod peer_apps;
mod peer_routes;

pub(crate) use peer_routes::constant_time_eq;
use peer_routes::peer_authorized;
mod proxies;
mod rpc;
mod settings;
mod setup;
mod shell;
mod shell_control;
mod tailnet;
mod updates;

pub use crate::state::AppState;

const MAX_REQUEST_BYTES: usize = 64 * 1024 * 1024;

pub async fn serve(
    mut config: Config,
    paths: Paths,
    port_override: Option<u16>,
    no_dashboard: bool,
) -> Result<()> {
    if no_dashboard {
        config.server.dashboard = false;
    }
    if let Some(port) = port_override {
        config.server.port = port;
    }
    let state = AppState::new(paths.clone(), config.clone()).await?;
    supervisors::refresh_all_peers(Arc::clone(&state)).await;
    tokio::spawn(supervisors::peer_refresh_loop(Arc::clone(&state)));
    crate::shells::spawn_auto_check(Arc::clone(&state));

    let app = router(Arc::clone(&state));
    let trusted_token = state.bootstrap_token.clone();
    let host_state = Arc::clone(&state);
    let service = tower::service_fn(move |mut request: Request<Body>| {
        let app = app.clone();
        let host_state = Arc::clone(&host_state);
        async move {
            if app_access::home::reserved(&host_state, &request) {
                request.extensions_mut().insert(app);
                return Ok(app_access::home::serve(host_state, request).await);
            }
            if app_access::link::reserved(request.uri().path())
                && host_name(request.headers())
                    .is_some_and(|host| host_state.tailnet_host_allowed(host))
            {
                return Ok(app_access::link::serve(host_state, request, app).await);
            }
            if let Some((mount, node)) = app_route_for_state(&host_state, request.headers()) {
                if node.is_none() && request.uri().path() == "/__orqella_home/manage" {
                    return Ok(app_access::home::manage(host_state, &mount, request).await);
                }
                let path = request.uri().path().to_string();
                let query = request
                    .uri()
                    .query()
                    .map(|q| format!("?{q}"))
                    .unwrap_or_default();
                let rewritten = match node {
                    Some(node) => format!("/n/{node}/p/{mount}{path}{query}"),
                    None => format!("/p/{mount}{path}{query}"),
                };
                if let Ok(uri) = rewritten.parse::<axum::http::Uri>() {
                    *request.uri_mut() = uri;
                }
            }
            Ok::<_, std::convert::Infallible>(app.oneshot(request).await.unwrap_or_else(|_| {
                (StatusCode::INTERNAL_SERVER_ERROR, "router failed").into_response()
            }))
        }
    });
    #[cfg(not(unix))]
    let _ = (&service, &trusted_token);
    #[cfg(unix)]
    let trusted_service = service.clone();
    let addr: SocketAddr = format!("{}:{}", config.server.bind, config.server.port)
        .parse()
        .context("invalid bind address")?;
    if !addr.ip().is_loopback() && !config.server.allow_remote {
        bail!(
            "refusing to bind {addr}: Orqella's API has no remote authentication; \
             set [server] allow_remote = true only behind a trusted network/tunnel"
        );
    }
    if config.server.allow_remote {
        tracing::warn!(
            %addr,
            "allow_remote is enabled; the local API is reachable beyond loopback and has no remote authentication"
        );
    }
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("could not bind {addr}; is another Orqella already running?"))?;
    let local = listener.local_addr()?;
    #[cfg(feature = "private-route")]
    crate::private_route::resume(&state);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let socket_path = state.paths.runtime_dir.join("orqella.sock");
        let _ = std::fs::remove_file(&socket_path);
        match tokio::net::UnixListener::bind(&socket_path) {
            Ok(unix) => {
                let _ =
                    std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600));
                let trusted = tower::service_fn(move |mut request: Request<Body>| {
                    let service = trusted_service.clone();
                    let token = trusted_token.clone();
                    async move {
                        if let Ok(value) = HeaderValue::from_str(&token) {
                            request.headers_mut().insert("x-orqella-bootstrap", value);
                        }
                        Ok::<_, std::convert::Infallible>(
                            service.oneshot(request).await.unwrap_or_else(|_| {
                                (StatusCode::INTERNAL_SERVER_ERROR, "router failed").into_response()
                            }),
                        )
                    }
                });
                tokio::spawn(async move {
                    if let Err(error) = axum::serve(unix, Shared::new(trusted)).await {
                        tracing::warn!(%error, "trusted local socket listener stopped");
                    }
                });
            }
            Err(error) => {
                tracing::warn!(
                    path = %socket_path.display(),
                    %error,
                    "could not start the trusted local socket"
                );
            }
        }
    }
    tokio::spawn(supervisors::sidecar_supervisor(Arc::clone(&state)));
    let canonical = format!("http://{}:{}/", config.canonical_host(), local.port());
    tracing::info!(%local, %canonical, "Orqella is listening");
    println!("\n  Orqella  {canonical}");
    #[cfg(target_os = "macos")]
    if !crate::hosts::missing(&config).is_empty() {
        println!("  loopback {}", config.loopback_origin());
        println!("  safari   optional host entries: `orqella hosts install`");
    }
    println!("  data     {}\n", paths.data_dir.display());

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let server = axum::serve(listener, Shared::new(service))
        .with_graceful_shutdown(async move {
            let mut shutdown_rx = shutdown_rx;
            let _ = shutdown_rx.changed().await;
        })
        .into_future();
    tokio::pin!(server);
    let result = tokio::select! {
        result = server.as_mut() => result.context("HTTP server stopped unexpectedly"),
        _ = shutdown_signal() => {
            let _ = shutdown_tx.send(true);
            match tokio::time::timeout(std::time::Duration::from_secs(10), server.as_mut()).await {
                Ok(result) => result.context("HTTP server stopped during shutdown"),
                Err(_) => {
                    tracing::warn!("graceful shutdown timed out; closing remaining connections");
                    Ok(())
                }
            }
        }
    };
    state.builder.shutdown();
    state.sidecars.stop_all();
    result
}

pub fn router(state: Arc<AppState>) -> Router {
    let mut router = Router::new()
        .merge(modules::lifecycle_routes())
        .merge(dashboards::product_routes())
        .merge(history::routes())
        .route("/", get(shell::shell))
        .route(
            "/__orqella/local",
            get(browser_entry::landing).post(browser_entry::redeem),
        )
        .route("/__orqella/local.js", get(browser_entry::script))
        .route("/__orqella/probe", post(browser_entry::probe))
        .route("/__orqella/recovery", get(shell_control::recovery))
        .route("/__orqella/control.js", get(shell_control::script))
        .route(
            "/__orqella/reconnect.js",
            get(shell_control::reconnect_script),
        )
        .route("/__orqella/session.js", get(shell_control::session))
        .route("/__orqella/shortcut.js", get(shell_control::shortcut))
        .route("/__orqella/ui/{key}", get(shell_control::product))
        .route(
            "/api/v1/shell/products",
            get(shell_control::products).post(shell_control::change),
        )
        .route("/api/v1/shell/package", post(shell_control::package))
        .route("/api/v1/shell/publisher", post(shell_control::publisher))
        .route(
            "/api/v1/shell/products/{key}/update",
            post(shell_control::update),
        )
        .route("/__orqella/bootstrap", post(shell::bootstrap))
        .route("/__orqella/session", get(shell::session_status))
        .route("/__orqella/open-app", get(app_access::bookmark))
        .route("/__orqella/open-app.js", get(app_access::script))
        .route("/assets/theme.css", get(shell::theme_css))
        .route("/assets/{*path}", get(shell::asset))
        .route("/module-bootstrap.html", get(shell::module_bootstrap))
        .route("/module-bootstrap.js", get(shell::module_bootstrap_js))
        .route("/module-sw.js", get(shell::module_sw))
        .route("/module-bridge.js", get(shell::module_bridge))
        .route("/sdk/orqella.js", get(shell::sdk))
        .route("/favicon.ico", get(shell::favicon))
        .route("/healthz", get(shell::health))
        .route("/api/v1/info", get(shell::info))
        .route(
            "/api/v1/dashboards",
            get(dashboards::list_dashboards).put(dashboards::save_dashboards),
        )
        .route(
            "/api/v1/dashboards/{id}/layout/{profile}",
            put(dashboards::save_layout),
        )
        .route("/api/v1/dashboards/{id}/copy", post(dashboards::copy::send))
        .route(
            "/api/v1/dashboards/{id}/sync",
            post(dashboards::sync_dashboard),
        )
        .route(
            "/api/v1/dashboards/{id}/sync/fleet",
            post(dashboards::sync_fleet),
        )
        .route(
            "/api/v1/dashboards/{id}/sync/retry",
            post(dashboards::retry_dashboard_sync),
        )
        .route(
            "/api/v1/ecosystem/pins",
            get(dashboards::list_pins).put(dashboards::unchecked_pins),
        )
        .route("/api/v1/ecosystem/pins/checked", put(dashboards::save_pins))
        .route("/api/v1/system", get(shell::system))
        .route("/api/v1/nodes", get(nodes))
        .route("/api/v1/nodes/refresh", post(refresh_nodes))
        .route("/api/v1/nodes/{node}/probe", post(probe_node))
        .route(
            "/api/v1/nodes/{node}/launch-target",
            post(launches::module_target),
        )
        .route(
            "/api/v1/nodes/{node}/capabilities",
            get(capabilities::target),
        )
        .route("/api/v1/peer/capabilities", get(capabilities::peer))
        .route(
            "/api/v1/nodes/{node}/module-access",
            get(module_pages::node_access),
        )
        .route("/api/v1/peer/module-access", get(module_pages::peer_access))
        .route("/api/v1/nodes/{node}/system", get(node_system))
        .route("/api/v1/fs/dirs", get(paths::list_dirs))
        .route("/api/v1/nodes/{node}/fs/dirs", get(paths::node_list_dirs))
        .route("/api/v1/peer/fs/dirs", get(paths::peer_list_dirs))
        .route("/api/v1/nodes/{node}/wake", post(wake_node))
        .route(
            "/api/v1/nodes/{node}/modules",
            get(module_pages::node_modules),
        )
        .route(
            "/api/v1/nodes/{node}/module-index",
            get(modules::node_module_index),
        )
        .route(
            "/api/v1/nodes/{node}/modules/install",
            post(modules::node_install_module),
        )
        .route(
            "/api/v1/nodes/{node}/modules/{id}",
            delete(modules::node_module_remove),
        )
        .route(
            "/api/v1/nodes/{node}/modules/{id}/enable",
            post(modules::node_module_enable),
        )
        .route(
            "/api/v1/nodes/{node}/modules/{id}/disable",
            post(modules::node_module_disable),
        )
        .route(
            "/api/v1/nodes/{node}/modules/{id}/permissions",
            post(modules::unchecked_edit),
        )
        .route(
            "/api/v1/nodes/{node}/modules/{id}/permissions/reviewed",
            post(modules::node_reviewed_permissions),
        )
        .route(
            "/api/v1/nodes/{node}/modules/{id}/config/checked",
            post(modules::node_checked_config),
        )
        .route(
            "/api/v1/nodes/{node}/modules/{id}/config",
            post(modules::unchecked_edit),
        )
        .route(
            "/api/v1/nodes/{node}/modules/{id}/log",
            get(modules::node_module_log),
        )
        .route(
            "/api/v1/nodes/{node}/modules/{id}/sidecar/restart",
            post(modules::node_module_restart_sidecar),
        )
        .route(
            "/api/v1/nodes/{node}/modules/{id}/update",
            post(modules::node_module_update),
        )
        .route(
            "/api/v1/nodes/{node}/modules/{id}/checkpoint",
            post(modules::node_module_checkpoint),
        )
        .route(
            "/api/v1/nodes/{node}/modules/{id}/export",
            get(modules::node_module_export),
        )
        .route(
            "/api/v1/nodes/{node}/modules/{id}/rpc",
            post(module_pages::node_module_rpc),
        )
        .route("/api/v1/services", get(services))
        .route("/api/v1/peers", get(list_peers))
        .route(
            "/api/v1/peers/{id}/modules/{module}/sync",
            post(modules::sync_module),
        )
        .route("/api/v1/module-index", get(modules::get_module_index))
        .route("/api/v1/mcp/tools", get(mcp::list_module_tools))
        .route(
            "/api/v1/mcp/module-tools/{module}/{tool}",
            post(mcp::call_module_tool),
        )
        .route("/api/v1/modules", get(modules::list_modules))
        .route(
            "/api/v1/modules/{id}",
            get(modules::module_detail).delete(modules::remove_module),
        )
        .route("/api/v1/modules/{id}/enable", post(modules::enable_module))
        .route(
            "/api/v1/modules/{id}/disable",
            post(modules::disable_module),
        )
        .route("/api/v1/modules/{id}/rpc", post(rpc::module_rpc))
        .route(
            "/api/v1/modules/{id}/permissions",
            post(modules::unchecked_edit),
        )
        .route("/api/v1/modules/{id}/config", post(modules::unchecked_edit))
        .route("/api/v1/modules/{id}/log", get(modules::module_log))
        .route(
            "/api/v1/modules/{id}/sidecar/restart",
            post(modules::restart_sidecar),
        )
        .route(
            "/api/v1/modules/{id}/update",
            post(modules::update_module_git),
        )
        .route(
            "/api/v1/modules/{id}/checkpoint",
            post(modules::checkpoint_module),
        )
        .route("/api/v1/modules/install", post(modules::install_module))
        .route("/api/v1/modules/import", post(modules::import_module))
        .route("/api/v1/modules/{id}/export", get(modules::export_module))
        .route(
            "/api/v1/build",
            get(build::list_builds)
                .post(build::start_build)
                .delete(build::clear_builds),
        )
        .route(
            "/api/v1/build/{id}",
            get(build::get_build).delete(build::remove_build),
        )
        .route("/api/v1/build/{id}/recover", post(build::recover_build))
        .route("/api/v1/build/{id}/open", get(build::open_build_session))
        .route(
            "/api/v1/nodes/{node}/build/workshop",
            get(build::node_workshop_info).post(build::node_workshop),
        )
        .route(
            "/api/v1/nodes/{node}/build/{id}/changes",
            get(build::node_changes),
        )
        .route(
            "/api/v1/nodes/{node}/build",
            get(build::node_list_builds)
                .post(build::node_start_build)
                .delete(build::node_clear_builds),
        )
        .route(
            "/api/v1/nodes/{node}/build/{id}",
            delete(build::node_remove_build),
        )
        .route(
            "/api/v1/nodes/{node}/build/{id}/recover",
            post(build::node_recover_build),
        )
        .route(
            "/api/v1/nodes/{node}/build/{id}/open",
            get(build::node_open_build),
        )
        .route("/api/v1/update/check", get(updates::update_check))
        .route(
            "/api/v1/update/check/{node}",
            get(updates::update_check_node),
        )
        .route("/api/v1/update/apply", post(updates::update_apply))
        .route(
            "/api/v1/update/apply/{node}",
            post(updates::update_apply_node),
        )
        .route("/api/v1/update/reviewed", post(updates::update_apply))
        .route(
            "/api/v1/update/reviewed/{node}",
            post(updates::update_apply_node),
        )
        .route("/api/v1/update/status", get(updates::update_status))
        .route("/api/v1/shell/status", get(updates::shell_status))
        .route("/api/v1/shell/peer-status", get(updates::shell_peer_status))
        .route("/api/v1/shell/check", post(updates::shell_check))
        .route("/api/v1/shell/check/{node}", get(updates::shell_check_node))
        .route("/api/v1/shell/apply", post(updates::shell_apply))
        .route(
            "/api/v1/shell/apply/{node}",
            post(updates::shell_apply_node),
        )
        .route("/api/v1/shell/reviewed", post(updates::shell_apply))
        .route(
            "/api/v1/shell/reviewed/{node}",
            post(updates::shell_apply_node),
        )
        .route(
            "/api/v1/update/peer-status",
            get(updates::update_peer_status),
        )
        .route("/api/v1/proxy/{mount}", get(proxies::proxy_status))
        .route("/api/v1/apps/access", post(app_access::issue))
        .route("/api/v1/pages/access", post(app_access::pages::issue))
        .route(
            "/api/v1/instances",
            post(app_access::pages::instances::handle),
        )
        .route(
            "/api/v1/instances/access",
            post(app_access::pages::group::issue),
        )
        .route(
            "/api/v1/dashboards/access",
            post(app_access::pages::board::issue),
        )
        .route("/api/v1/apps/handoff", post(app_access::confirm))
        .route(
            "/api/v1/downloads/{id}",
            get(downloads::local_download_bare),
        )
        .route(
            "/api/v1/downloads/{id}/{filename}",
            get(downloads::local_download),
        )
        .route(
            "/api/v1/peer/downloads/{id}",
            get(downloads::peer_download_bare),
        )
        .route(
            "/api/v1/peer/downloads/{id}/{filename}",
            get(downloads::peer_download),
        )
        .route(
            "/api/v1/nodes/{node}/downloads/{id}/{filename}",
            get(downloads::node_download),
        )
        .route(
            "/api/v1/peer/dashboards/copy",
            post(dashboards::copy::receive),
        )
        .route(
            "/api/v1/peer/dashboards/sync",
            post(dashboards::peer_sync_dashboard),
        )
        .route(
            "/api/v1/peer/dashboards/sync/checked",
            post(dashboards::peer_sync_dashboard),
        )
        .route(
            "/api/v1/peer/dashboards/sync/fleet",
            post(dashboards::peer_sync_fleet),
        )
        .route("/api/v1/peer/ping", get(peer_routes::peer_ping))
        .route("/api/v1/peer/info", get(peer_routes::peer_info))
        .route("/api/v1/peer/launch-target/{node}", get(launches::identity))
        .route(
            "/api/v1/peer/launch-target/{node}/cached",
            get(launches::cached_identity),
        )
        .route("/api/v1/peer/wake", get(peer_wake))
        .route("/api/v1/peer/system", get(peer_routes::peer_system))
        .route("/api/v1/peer/update/check", get(updates::peer_update_check))
        .route(
            "/api/v1/peer/update/apply",
            post(updates::peer_update_apply),
        )
        .route(
            "/api/v1/peer/update/reviewed",
            post(updates::peer_update_apply),
        )
        .route(
            "/api/v1/peer/update/status",
            get(updates::peer_update_status),
        )
        .route("/api/v1/peer/shell/status", get(updates::peer_shell_status))
        .route("/api/v1/peer/shell/check", get(updates::peer_shell_check))
        .route("/api/v1/peer/shell/apply", post(updates::peer_shell_apply))
        .route(
            "/api/v1/peer/shell/reviewed",
            post(updates::peer_shell_apply),
        )
        .route("/api/v1/peer/modules", get(module_pages::peer_modules))
        .route("/api/v1/peer/module-index", get(modules::peer_module_index))
        .route(
            "/api/v1/peer/modules/install",
            post(modules::peer_install_module),
        )
        .route(
            "/api/v1/peer/modules/{id}/enable",
            post(modules::peer_module_enable),
        )
        .route(
            "/api/v1/peer/modules/{id}/disable",
            post(modules::peer_module_disable),
        )
        .route(
            "/api/v1/peer/modules/{id}/permissions",
            post(modules::peer_unchecked_edit),
        )
        .route(
            "/api/v1/peer/modules/{id}/permissions/reviewed",
            post(modules::peer_reviewed_permissions),
        )
        .route(
            "/api/v1/peer/modules/{id}/config/checked",
            post(modules::peer_checked_config),
        )
        .route(
            "/api/v1/peer/modules/{id}/config",
            post(modules::peer_unchecked_edit),
        )
        .route(
            "/api/v1/peer/modules/{id}/log",
            get(modules::peer_module_log),
        )
        .route(
            "/api/v1/peer/modules/{id}/sidecar/restart",
            post(modules::peer_module_restart_sidecar),
        )
        .route(
            "/api/v1/peer/modules/{id}/update",
            post(modules::peer_module_update),
        )
        .route(
            "/api/v1/peer/modules/{id}/checkpoint",
            post(modules::peer_module_checkpoint),
        )
        .route(
            "/api/v1/peer/modules/{id}/export",
            get(modules::peer_module_export),
        )
        .route(
            "/api/v1/peer/modules/import",
            post(modules::peer_import_module),
        )
        .route(
            "/api/v1/peer/build",
            get(build::peer_list_builds)
                .post(build::peer_start_build)
                .delete(build::peer_clear_builds),
        )
        .route("/api/v1/peer/build/{id}", delete(build::peer_remove_build))
        .route(
            "/api/v1/peer/build/{id}/recover",
            post(build::peer_recover_build),
        )
        .route("/api/v1/peer/build/{id}/open", get(build::peer_open_build))
        .route(
            "/api/v1/peer/build/workshop",
            get(build::peer_workshop_info).post(build::peer_workshop),
        )
        .route("/api/v1/peer/build/{id}/changes", get(build::peer_changes))
        .route(
            "/api/v1/peer/modules/{id}/rpc/owned-job",
            post(module_pages::peer_module_rpc),
        )
        .route(
            "/api/v1/peer/modules/{id}/rpc",
            post(module_pages::peer_module_rpc),
        )
        .route(
            "/api/v1/peer/modules/{id}",
            get(module_pages::peer_module_page).delete(modules::peer_module_remove),
        )
        .route(
            "/api/v1/peer/modules/{id}/overview",
            get(module_pages::peer_module_overview),
        )
        .route(
            "/api/v1/peer/modules/{id}/settings",
            get(module_pages::peer_module_settings),
        )
        .route(
            "/api/v1/peer/modules/{id}/asset/{*path}",
            get(module_pages::peer_module_asset),
        )
        .route(
            "/api/v1/peer/modules/{id}/ws/{*path}",
            get(module_pages::peer_module_ws),
        )
        .route(
            "/api/v1/peer/modules/{id}/media/{token}/{*path}",
            get(module_pages::peer_module_media),
        )
        .route("/api/v1/peer/proxy/{mount}", any(proxies::peer_proxy_root))
        .route("/api/v1/peer/proxy/{mount}/", any(proxies::peer_proxy_root))
        .route(
            "/api/v1/peer/proxy/{mount}/{*path}",
            any(proxies::peer_proxy_path),
        )
        .route("/api/v1/config", get(shell::config_view))
        .route("/api/v1/config/audit", post(settings::set_audit))
        .route(
            "/api/v1/config/theme",
            get(settings::theme_status).post(settings::set_theme),
        )
        .route(
            "/api/v1/config/theme/preview/{id}",
            get(settings::preview_theme),
        )
        .route("/api/v1/config/theme/draft", post(settings::draft_theme))
        .route(
            "/api/v1/config/theme/agent",
            post(settings::start_theme_agent),
        )
        .route(
            "/api/v1/config/theme/agent/{id}",
            get(settings::theme_agent_status),
        )
        .route("/api/v1/config/agent", post(settings::unchecked_agent))
        .route("/api/v1/config/agent/checked", post(settings::edit_agent))
        .route("/api/v1/setup/opencode", post(setup::install_opencode))
        .route("/api/v1/pairing/start", post(pairing::pairing_start))
        .route("/api/v1/pairing/claim", post(pairing::pairing_claim))
        .route("/api/v1/pairing/connect", post(pairing::pairing_connect))
        .route("/api/v1/pairing", get(pairing::pairing_list))
        .route("/api/v1/pairing/revoke", post(pairing::pairing_revoke))
        .route(
            "/api/v1/pairing/revoke-all",
            post(pairing::pairing_revoke_all),
        )
        .route(
            "/api/v1/pairing/native/start",
            post(pairing::pairing_native_start),
        )
        .route("/__orqella/native-session", post(shell::native_session))
        .route("/__orqella/tailnet-session", post(shell::tailnet_session))
        .route("/api/v1/tailnet", get(tailnet::tailnet_status))
        .route("/api/v1/tailnet/peers", get(tailnet::tailnet_peers))
        .route("/api/v1/tailnet/identity", get(tailnet::tailnet_identity))
        .route("/api/v1/tailnet/enable", post(tailnet::tailnet_enable))
        .route("/api/v1/tailnet/disable", post(tailnet::tailnet_disable))
        .route(
            "/api/v1/onboarding/complete",
            post(settings::complete_onboarding),
        )
        .route(
            "/api/v1/trusted-keys",
            get(modules::list_trusted_keys).post(modules::add_trusted_key),
        )
        .route("/api/v1/audit", get(peer_routes::audit))
        .route("/m/{id}", get(module_pages::module_index))
        .route("/m/{id}/", get(module_pages::module_index))
        .route("/m/{id}/overview", get(module_pages::module_overview))
        .route("/m/{id}/settings", get(module_pages::module_settings))
        .route("/m/{id}/ws/{*path}", get(module_pages::module_ws))
        .route(
            "/m/{id}/media/{token}/{*path}",
            get(module_pages::module_media),
        )
        .route("/m/{id}/{*path}", get(module_pages::module_asset))
        .route("/p/{mount}", any(proxies::proxy_redirect))
        .route("/p/{mount}/", any(proxies::proxy_root))
        .route("/p/{mount}/{*path}", any(proxy::handle))
        .route("/n/{node}/m/{id}", get(module_pages::remote_module_index))
        .route("/n/{node}/m/{id}/", get(module_pages::remote_module_index))
        .route(
            "/n/{node}/m/{id}/overview",
            get(module_pages::remote_module_overview),
        )
        .route(
            "/n/{node}/m/{id}/settings",
            get(module_pages::remote_module_settings),
        )
        .route(
            "/n/{node}/m/{id}/asset/{*path}",
            get(module_pages::remote_module_asset),
        )
        .route(
            "/n/{node}/m/{id}/ws/{*path}",
            get(module_pages::remote_module_ws),
        )
        .route(
            "/n/{node}/m/{id}/media/{token}/{*path}",
            get(module_pages::remote_module_media),
        )
        .route(
            "/n/{node}/m/{id}/{*path}",
            get(module_pages::remote_module_asset),
        )
        .route("/n/{node}/p/{mount}", any(proxies::remote_proxy_root))
        .route("/n/{node}/p/{mount}/", any(proxies::remote_proxy_root))
        .route(
            "/n/{node}/p/{mount}/{*path}",
            any(proxies::remote_proxy_path),
        );
    #[cfg(feature = "private-route")]
    {
        router = router
            .route(
                "/api/v1/apps/target",
                post(peer_apps::resolve).layer(DefaultBodyLimit::max(1024)),
            )
            .route("/api/v1/peer/app-target/{mount}", get(peer_apps::describe))
            .route(
                "/api/v1/peer/checked/{pin}/p/{mount}/",
                any(peer_apps::root),
            )
            .route(
                "/api/v1/peer/checked/{pin}/p/{mount}/{*path}",
                any(peer_apps::path),
            )
            .route(
                "/api/v1/private/relay",
                post(crate::private_route::set_relay).layer(DefaultBodyLimit::max(1024)),
            )
            .route(
                "/api/v1/private/discovery",
                post(crate::private_route::set_discovery).layer(DefaultBodyLimit::max(1024)),
            )
            .route(
                "/api/v1/private/stage",
                post(crate::private_route::stage).layer(DefaultBodyLimit::max(1536)),
            )
            .route(
                "/api/v1/private/invitation",
                post(crate::private_route::invitation).layer(DefaultBodyLimit::max(1024)),
            )
            .route(
                "/api/v1/private/mailbox-keys",
                post(crate::private_route::mailbox_keys).layer(DefaultBodyLimit::max(1024)),
            )
            .route(
                "/__orqella/private-binding",
                post(shell::private_binding).layer(DefaultBodyLimit::max(1024)),
            )
            .route(
                "/api/v1/private/approve",
                post(crate::private_route::approve).layer(DefaultBodyLimit::max(8192)),
            )
            .route(
                "/api/v1/private/network",
                get(crate::private_route::network)
                    .post(crate::private_route::save_network)
                    .layer(DefaultBodyLimit::max(65536)),
            );
    }
    router = mcp::mount(Arc::clone(&state), router);
    router
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            host_and_csrf,
        ))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            fleet_peer_auth,
        ))
        .with_state(state)
}

// Keep existing text bodies readable by the CLI and earlier HTTP 1.1 clients.
// Codes are protocol literals, never derived from an upstream error message.
fn api_error(status: StatusCode, code: &'static str, message: impl Into<String>) -> Response {
    (status, [("x-orqella-error", code)], message.into()).into_response()
}

fn target_error(error: reqwest::Error) -> Response {
    if error.is_timeout() {
        api_error(
            StatusCode::BAD_GATEWAY,
            "target_timeout",
            "The machine did not respond in time.",
        )
    } else {
        api_error(
            StatusCode::BAD_GATEWAY,
            "target_unavailable",
            "Could not reach the machine.",
        )
    }
}

fn invalid_target_response() -> Response {
    api_error(
        StatusCode::BAD_GATEWAY,
        "invalid_target_response",
        "Invalid response from the machine.",
    )
}

fn target_unauthorized() -> Response {
    api_error(
        StatusCode::BAD_GATEWAY,
        "target_unauthorized",
        "The machine denied access. Check its connection.",
    )
}

fn requires_marker(method: &Method, path: &str) -> bool {
    if matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) {
        return path.starts_with("/api/") && !path.starts_with("/api/v1/peer/");
    }
    // These reads perform network work or expose metadata. Require the
    // marker to prevent cross-site requests from an image or frame.
    matches!(*method, Method::GET | Method::HEAD)
        && (matches!(
            path,
            "/api/v1/update/check" | "/api/v1/module-index" | "/api/v1/shell/peer-status"
        ) || path.ends_with("/fs/dirs")
            || (path.starts_with("/api/v1/nodes/")
                && (path.ends_with("/capabilities")
                    || path.ends_with("/module-index")
                    || path.ends_with("/module-access")))
            || path.starts_with("/api/v1/proxy/"))
}

// A browser still sending an archive can see a broken pipe instead of the
// rejection if we close with unread data. Never parse, buffer or approve it.
// Only finish an already-started, known-size upload, with one total deadline.
async fn discard_stale_package(request: Request<Body>) {
    let Some(mut remaining) = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|length| length.to_str().ok()?.parse::<usize>().ok())
        .filter(|length| (1..=MAX_REQUEST_BYTES).contains(length))
    else {
        return;
    };
    if request.headers().contains_key("expect") {
        return;
    }
    let mut chunks = request.into_body().into_data_stream();
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        while let Some(Ok(chunk)) = chunks.next().await {
            remaining = remaining.saturating_sub(chunk.len());
            if remaining == 0 {
                break;
            }
        }
    })
    .await;
}

async fn host_and_csrf(
    State(state): State<Arc<AppState>>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    if request
        .extensions()
        .get::<app_access::pages::Direct>()
        .is_some()
    {
        return app_access::pages::serve(state, request, next).await;
    }
    let method = request.method().clone();
    let path = request.uri().path();
    if !host_allowed_state(&state, request.headers(), path) {
        return (StatusCode::MISDIRECTED_REQUEST, "unrecognized Host header").into_response();
    }
    if requires_marker(&method, path)
        && request
            .headers()
            .get("x-orqella")
            .and_then(|v| v.to_str().ok())
            != Some("1")
    {
        return (StatusCode::FORBIDDEN, "missing X-Orqella header").into_response();
    }
    if let Some(origin) = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
    {
        if module_websocket_path(path) && origin != "null" && !shell_origin_state(&state, origin) {
            return (StatusCode::FORBIDDEN, "origin is not allowed").into_response();
        }
        // A peer app carries the browser Origin already checked by its hub.
        // The two hubs need not have the same canonical host. Require the
        // independently verified daemon identity before accepting that relay.
        if !origin_allowed_state(&state, origin)
            && !(origin == "null" && module_sandbox_path(path))
            && !((path.starts_with("/api/v1/peer/proxy/")
                || path.starts_with("/api/v1/peer/checked/"))
                && peer_authorized(&state, request.headers()))
        {
            return (StatusCode::FORBIDDEN, "origin is not allowed").into_response();
        }
    }
    // Peer routes and the two pairing exchanges authenticate independently.
    // Every other API route, including reads, requires full access.
    // X-Orqella is only CSRF protection.
    state.refresh_shell_sessions();
    if request.headers().contains_key("x-orqella-page-host") {
        return app_access::pages::serve(state, request, next).await;
    }
    if method == Method::GET
        && (matches!(path, "/" | "/__orqella/recovery" | "/__orqella/open-app")
            || path.starts_with("/__orqella/ui/"))
        && state.config().server.dashboard
        && let Some(challenge) = shell::reconnect_challenge(&state, request.headers())
    {
        return shell_control::reconnect(challenge);
    }
    let (auth, initiator, mut access) = request_auth(&state, request.headers());
    #[cfg(feature = "private-route")]
    if !crate::private_route::permits(access.as_ref()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if auth == AuthLevel::None && privileged_api_path(path) {
        return (StatusCode::UNAUTHORIZED, "an Orqella session is required").into_response();
    }
    if privileged_api_path(path)
        && let Some(expected) = request.headers().get("x-orqella-session-revision")
        && !access
            .as_ref()
            .is_some_and(|lease| expected == shell::session_revision(&state, lease).as_str())
    {
        if access.is_some() && method == Method::POST && path == "/api/v1/shell/package" {
            discard_stale_package(request).await;
        }
        return api_error(
            StatusCode::UNAUTHORIZED,
            "session_changed",
            "dashboard session changed",
        );
    }
    // Module documents require a session. Module scripts are CORS requests
    // from an opaque sandboxed origin and cannot present the shell cookie, so
    // static assets (and the token/capability-checked WebSocket and media
    // routes) are exempt. An app host is a routing hint, not authorization.
    let local_app_path =
        path.starts_with("/p/") || (path.starts_with("/n/") && path.split('/').nth(3) == Some("p"));
    let mut handoff = None;
    if local_app_path && let Some((mount, node)) = app_route_for_state(&state, request.headers()) {
        match app_access::check(&state, &request, &mount, node.as_deref()) {
            Ok((owner, delivery)) => {
                #[cfg(feature = "private-route")]
                if !crate::private_route::permits(Some(&owner)) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                access = Some(owner);
                handoff = delivery;
            }
            Err(response) => return *response,
        }
    } else if auth != AuthLevel::Privileged && (module_document_path(path) || local_app_path) {
        return (
            StatusCode::UNAUTHORIZED,
            "a privileged local session is required for this surface",
        )
            .into_response();
    }
    // An asset may resolve to HTML through percent encoding or a symlink.
    // Check its resolved type too, without blocking opaque-frame JS/CSS.
    let anonymous_asset =
        auth == AuthLevel::None && module_sandbox_path(path) && !path.starts_with("/assets/");
    let initiator = if path.starts_with("/api/v1/peer/") {
        access = request
            .headers()
            .get("x-orqella-peer-token")
            .and_then(|v| v.to_str().ok())
            .and_then(|token| state.pairing.peer_lease(token))
            .map(AccessLease::Peer);
        Some("Peer")
    } else {
        initiator
    };
    // A paired WebView cookie is not proof of the current Serve caller.
    // Check app grants too, after resolving their owning dashboard session.
    if let Some(
        lease @ AccessLease::Session {
            id,
            pair: Some(pair),
            ..
        },
    ) = &access
        && pair.tailnet_node_id.is_some()
        && (!pairing::native_source_matches(&state, request.headers(), pair, local_app_path).await
            || !lease.valid())
    {
        state.end_session(*id);
        return api_error(
            StatusCode::UNAUTHORIZED,
            "session_changed",
            "Reconnect to verify this paired device.",
        );
    }
    let revoking = matches!(
        path,
        "/api/v1/pairing/revoke" | "/api/v1/pairing/revoke-all" | "/api/v1/tailnet/disable"
    );
    if handoff.is_some() {
        request.extensions_mut().insert(proxy::AppHandoff);
    }
    let mut response = crate::pairing::REQUEST_ACCESS
        .scope(
            access.clone(),
            crate::state::AUDIT_INITIATOR.scope(initiator, next.run(request)),
        )
        .await;
    if local_app_path {
        if let Some(delivery) = handoff {
            response = delivery.observe(response);
        }
        // Recheck the grant even for a previously fetched application.
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
    }
    if anonymous_asset
        && response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|mime| mime.starts_with("text/html"))
    {
        return (StatusCode::UNAUTHORIZED, "an Orqella session is required").into_response();
    }
    if revoking
        || response
            .extensions()
            .get::<shell_control::SignedOut>()
            .is_some()
    {
        response
    } else {
        guard_stream(response, access)
    }
}

pub(crate) fn guard_stream(response: Response, access: Option<AccessLease>) -> Response {
    match access {
        Some(lease) if response.status() != StatusCode::SWITCHING_PROTOCOLS => response
            .map(|body| Body::from_stream(body.into_data_stream().take_until(lease.revoked()))),
        _ => response,
    }
}

// Guard both the wait for headers/results and the body. In particular, a
// revoked chunked download must fail, not appear to have reached clean EOF.
async fn module_response(lease: ModuleLease, work: impl Future<Output = Response>) -> Response {
    let denied = || {
        let error = "Module access revoked. Check the status of any submitted job before retrying.";
        (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "code": "access_revoked", "error": error })),
        )
            .into_response()
    };
    let response = tokio::select! {
        biased;
        _ = lease.clone().revoked() => return denied(),
        response = work => response,
    };
    if !lease.valid() {
        return denied();
    }
    response.map(|body| {
        let state = (body.into_data_stream(), Box::pin(lease.revoked()));
        Body::from_stream(stream::unfold(Some(state), |state| async move {
            let (mut body, mut revoked) = state?;
            tokio::select! {
                biased;
                _ = &mut revoked => Some((Err(std::io::Error::other("module access revoked")), None)),
                chunk = body.next() => Some((chunk?.map_err(std::io::Error::other), Some((body, revoked)))),
            }
        }))
    })
}

async fn access_revoked(access: Option<AccessLease>) {
    match access {
        Some(lease) => lease.revoked().await,
        None => std::future::pending().await,
    }
}

/// Complete every upstream handshake before announcing Open. Carry the
/// authorizing generations across both connection setup and the detached task.
pub(crate) async fn websocket_upgrade(
    (mut ws, headers): (WebSocketUpgrade, HeaderMap),
    mut request: Request<()>,
    connector: Option<tokio_tungstenite::Connector>,
    grant: Option<AccessLease>,
    destination: Option<crate::pairing::PairLease>,
    lease: Option<ModuleLease>,
) -> Response {
    // requested_protocols() is a set. Preserve the client's preference
    // order on both hops and use the set only to verify the chosen value.
    let mut offered = String::new();
    for value in headers.get_all(header::SEC_WEBSOCKET_PROTOCOL) {
        let Ok(protocols) = value.to_str() else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        for protocol in protocols.split(',').map(str::trim) {
            if protocol.is_empty() {
                return StatusCode::BAD_REQUEST.into_response();
            }
            if !offered.is_empty() {
                offered.push_str(", ");
            }
            offered.push_str(protocol);
            if offered.len() > 4096 {
                return StatusCode::BAD_REQUEST.into_response();
            }
        }
    }
    if !offered.is_empty() {
        let Ok(value) = HeaderValue::from_str(&offered) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        request
            .headers_mut()
            .insert(header::SEC_WEBSOCKET_PROTOCOL, value);
    }
    async fn backend_revoked(lease: Option<ModuleLease>) {
        match lease {
            Some(lease) => lease.revoked().await,
            None => std::future::pending().await,
        }
    }
    let caller = crate::pairing::current_access();
    let destination = destination.map(AccessLease::Peer);
    let denied = || StatusCode::FORBIDDEN.into_response();
    let (upstream, response) = tokio::select! {
        biased;
        _ = access_revoked(caller.clone()) => return denied(),
        _ = access_revoked(grant.clone()) => return denied(),
        _ = access_revoked(destination.clone()) => return denied(),
        _ = backend_revoked(lease.clone()) => return denied(),
        result = tokio::time::timeout(
            Duration::from_secs(15),
            tokio_tungstenite::connect_async_tls_with_config(request, None, false, connector),
        ) => match result {
            Ok(Ok(pair)) => pair,
            Ok(Err(_)) => return StatusCode::BAD_GATEWAY.into_response(),
            Err(_) => return StatusCode::GATEWAY_TIMEOUT.into_response(),
        }
    };
    let mut selected = response
        .headers()
        .get_all(header::SEC_WEBSOCKET_PROTOCOL)
        .iter();
    if let Some(protocol) = selected.next() {
        if selected.next().is_some() || !ws.requested_protocols().any(|value| value == protocol) {
            return StatusCode::BAD_GATEWAY.into_response();
        }
        ws.set_selected_protocol(protocol.clone());
    }
    ws.on_upgrade(move |socket| async move {
        tokio::select! {
            biased;
            _ = access_revoked(caller) => {},
            _ = access_revoked(grant) => {},
            _ = access_revoked(destination) => {},
            _ = backend_revoked(lease) => {},
            _ = proxy::bridge(socket, upstream) => {},
        }
    })
}

/// Authorize a peer API request from the tailnet fleet. Pair-token requests
/// keep the existing path; tokenless requests must arrive through this hub's
/// Serve host and resolve to an authorized tailnet node.
async fn fleet_peer_auth(
    State(state): State<Arc<AppState>>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    if !request.uri().path().starts_with("/api/v1/peer/") {
        return next.run(request).await;
    }
    // Never trust client-supplied verification headers. The middleware sets
    // these only after `tailscale whois` succeeds.
    request.headers_mut().remove("x-orqella-fleet-node");
    request.headers_mut().remove("x-orqella-fleet-login");
    let (has_token, peer_marked) =
        request
            .headers()
            .get("x-orqella-peer-token")
            .map_or((false, false), |value| {
                let nonempty = value
                    .to_str()
                    .ok()
                    .is_some_and(|value| !value.trim().is_empty());
                (nonempty, true)
            });
    if has_token {
        let token = request.headers()["x-orqella-peer-token"]
            .to_str()
            .unwrap_or_default();
        if !pairing::token_allowed(&state, request.headers(), token).await {
            return StatusCode::FORBIDDEN.into_response();
        }
        return next.run(request).await;
    }
    // Fleet routes synthesize an empty token header in some call sites. Its
    // presence is a daemon-only CSRF marker: browsers cannot set a custom
    // header on a simple cross-origin request. Remove it before handlers so
    // they fall through to the verified fleet identity.
    request.headers_mut().remove("x-orqella-peer-token");
    let config = state.config();
    if !config.tailnet.enabled || !config.tailnet.fleet {
        return (
            StatusCode::UNAUTHORIZED,
            "a peer token or tailnet fleet access is required",
        )
            .into_response();
    }
    if !peer_marked
        && request
            .headers()
            .get("x-orqella")
            .and_then(|value| value.to_str().ok())
            != Some("1")
    {
        return (StatusCode::FORBIDDEN, "missing X-Orqella header").into_response();
    }
    let host = host_name(request.headers()).unwrap_or("");
    if host.is_empty() || !state.tailnet_host_allowed(host) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "code": "not_serve_host",
                "error": "this request did not come through the hub's tailnet Serve host",
            })),
        )
            .into_response();
    }
    match state.fleet_auth.verify(request.headers()).await {
        Ok(identity) => {
            if let Ok(value) = HeaderValue::from_str(&identity.node_id) {
                request.headers_mut().insert("x-orqella-fleet-node", value);
            }
            if let Ok(value) = HeaderValue::from_str(&identity.login_name) {
                request.headers_mut().insert("x-orqella-fleet-login", value);
            }
            next.run(request).await
        }
        Err(error) => (
            error.status(),
            Json(json!({
                "code": error.code(),
                "error": error.message(),
            })),
        )
            .into_response(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AuthLevel {
    None,
    Privileged,
}

pub(super) fn api_auth_level(state: &AppState, headers: &HeaderMap) -> AuthLevel {
    request_auth(state, headers).0
}

fn request_auth(
    state: &AppState,
    headers: &HeaderMap,
) -> (AuthLevel, Option<&'static str>, Option<AccessLease>) {
    let bootstrap = headers
        .get("x-orqella-bootstrap")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if !bootstrap.is_empty()
        && constant_time_eq(bootstrap.as_bytes(), state.bootstrap_token.as_bytes())
    {
        return (AuthLevel::Privileged, Some("Local client"), None);
    }
    let admin = headers
        .get("x-orqella-admin-token")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if !admin.is_empty() && constant_time_eq(admin.as_bytes(), state.admin_token.as_bytes()) {
        return (AuthLevel::Privileged, Some("Admin client"), None);
    }
    if let Some(token) = cookie_value(headers, "orqella_session") {
        return if let Some(lease) = state.session_grant(token) {
            (
                AuthLevel::Privileged,
                Some("Dashboard session"),
                Some(lease),
            )
        } else {
            (AuthLevel::None, None, None)
        };
    }
    (AuthLevel::None, None, None)
}

fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

fn privileged_api_path(path: &str) -> bool {
    path.starts_with("/api/")
        && !path.starts_with("/api/v1/peer/")
        && !matches!(
            path,
            "/api/v1/pairing/claim" | "/api/v1/pairing/native/start"
        )
}

fn request_is_https(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("https"))
}

fn host_name(headers: &HeaderMap) -> Option<&str> {
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())?
        .trim()
        .trim_end_matches('.');
    if let Some(rest) = host.strip_prefix('[') {
        let (addr, after) = rest.split_once(']')?;
        if !after.is_empty()
            && !after
                .strip_prefix(':')
                .is_some_and(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
        return Some(addr);
    }
    Some(host.split(':').next().unwrap_or(host))
}

fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|address| address.is_loopback())
}

fn host_allowed_state(state: &AppState, headers: &HeaderMap, path: &str) -> bool {
    if host_allowed(headers, &state.config(), path) {
        return true;
    }
    if host_name(headers).is_some_and(|host| state.tailnet_host_allowed(host)) {
        return true;
    }
    app_route_for_state(state, headers).is_some()
}

fn host_allowed(headers: &HeaderMap, config: &Config, path: &str) -> bool {
    let Some(host) = host_name(headers) else {
        return false;
    };
    if is_loopback_host(host) {
        return true;
    }
    if host.eq_ignore_ascii_case(config.canonical_host()) {
        return true;
    }
    // A request that reaches the explicitly configured bind address is a
    // legitimate local/opt-in remote request. Loopback hosts are handled above.
    if !config.server.bind.trim().is_empty() && host.eq_ignore_ascii_case(config.server.bind.trim())
    {
        return true;
    }
    if module_origin_host(host, config) {
        return module_origin_static_path(path);
    }
    app_route_for_host(headers, config).is_some()
}

/// Module origins only exist to serve the generic bootstrap files. They must
/// never expose the shell, API, or module assets directly; those go through
/// the shell broker.
fn module_origin_host(host: &str, config: &Config) -> bool {
    let suffix = format!(".modules.{}", config.canonical_host());
    host.strip_suffix(&suffix)
        .is_some_and(|label| label.starts_with("m-") && valid_host_label(label))
}

fn module_origin_static_path(path: &str) -> bool {
    matches!(
        path,
        "/module-bootstrap.html"
            | "/module-bootstrap.js"
            | "/module-sw.js"
            | "/module-bridge.js"
            | "/favicon.ico"
    )
}

fn valid_host_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 96
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn app_route_for_host(headers: &HeaderMap, config: &Config) -> Option<(String, Option<String>)> {
    let host = host_name(headers)?;
    if let Some(mount) = config.proxy.iter().find(|mount| {
        mount
            .host
            .as_deref()
            .is_some_and(|configured| configured.trim_end_matches('.').eq_ignore_ascii_case(host))
    }) {
        return Some((mount.id.clone(), None));
    }
    let suffix = format!(".{}", config.canonical_host());
    let prefix = host.len().checked_sub(suffix.len()).and_then(|idx| {
        host[idx..]
            .eq_ignore_ascii_case(&suffix)
            .then_some(&host[..idx])
    })?;
    let (mount, node) = prefix.split_once('.')?;
    if !valid_host_label(mount) || !valid_host_label(node) {
        return None;
    }
    if !config
        .peers
        .iter()
        .any(|peer| peer.effective_machine_id() == node || peer.id == node)
    {
        return None;
    }
    Some((mount.to_string(), Some(node.to_string())))
}

/// Resolve an app host for both configured peers and discovered fleet peers.
/// Fleet machines use the same `<mount>.<node>.<canonical>` shape as paired
/// machines, so app surfaces and their origin-specific service workers keep
/// working without a separate code path.
pub(crate) fn app_route_for_state(
    state: &AppState,
    headers: &HeaderMap,
) -> Option<(String, Option<String>)> {
    let config = state.config();
    if let Some(route) = app_route_for_host(headers, &config) {
        return Some(route);
    }
    let host = host_name(headers)?;
    let suffix = format!(".{}", config.canonical_host());
    let prefix = host.len().checked_sub(suffix.len()).and_then(|idx| {
        host[idx..]
            .eq_ignore_ascii_case(&suffix)
            .then_some(&host[..idx])
    })?;
    let (mount, node) = prefix.split_once('.')?;
    if !valid_host_label(mount) || !valid_host_label(node) {
        return None;
    }
    state
        .resolve_peer(node)
        .is_some()
        .then(|| (mount.to_string(), Some(node.to_string())))
}

/// Sandboxed module frames have an opaque origin and send `Origin: null`.
/// Their module scripts, imports, assets, and WebSockets all use the module
/// paths, and the shared theme/module stylesheets live under `/assets/`, so
/// accept that origin only there. The module backend still authenticates the
/// daemon's module token; a module that needs stronger browser authentication
/// should add its own short token (the Terminal module does this).
fn module_sandbox_path(path: &str) -> bool {
    if path.starts_with("/m/") || path.starts_with("/assets/") {
        return true;
    }
    let Some(rest) = path.strip_prefix("/n/") else {
        return false;
    };
    let mut parts = rest.split('/');
    parts.next(); // node id
    parts.next() == Some("m")
}

/// Module *documents* need the shell's privileged session. Their static
/// assets do not: an ES module is fetched with CORS from an opaque sandboxed
/// origin and therefore drops the SameSite shell cookie. The peer token is
/// still attached server-side by the remote module route.
fn module_document_path(path: &str) -> bool {
    let path = match path.strip_prefix("/n/") {
        Some(rest) => rest.split_once('/').map_or("", |(_, path)| path),
        None => path.trim_start_matches('/'),
    };
    let Some(module) = path.strip_prefix("m/") else {
        return false;
    };
    let asset = module.split_once('/').map_or("", |(_, path)| path);
    matches!(asset, "" | "overview" | "settings")
        || (!asset.starts_with("media/")
            && !asset.starts_with("ws/")
            && asset.to_ascii_lowercase().ends_with(".html"))
}

/// Module WebSocket routes are reached from the shell, from the sandboxed
/// module frame (`Origin: null`), or from the trusted native/browser bridge
/// (no Origin). A configured full-app origin has no business opening another
/// module's sidecar WebSocket.
fn module_websocket_path(path: &str) -> bool {
    module_sandbox_path(path) && (path.ends_with("/ws") || path.contains("/ws/"))
}

fn shell_origin_state(state: &AppState, origin: &str) -> bool {
    shell_origin(origin, &state.config()) || state.tailnet_origin_allowed(origin)
}

fn shell_origin(origin: &str, config: &Config) -> bool {
    let Ok(url) = url::Url::parse(origin) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    is_loopback_host(host) || host.eq_ignore_ascii_case(config.canonical_host())
}

fn origin_allowed_state(state: &AppState, origin: &str) -> bool {
    origin_allowed(origin, &state.config()) || state.tailnet_origin_allowed(origin)
}

fn origin_allowed(origin: &str, config: &Config) -> bool {
    let Ok(url) = url::Url::parse(origin) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let suffix = format!(".{}", config.canonical_host());
    is_loopback_host(host)
        || host.eq_ignore_ascii_case(config.canonical_host())
        || host
            .len()
            .checked_sub(suffix.len())
            .is_some_and(|idx| host[idx..].eq_ignore_ascii_case(&suffix))
}

async fn refresh_nodes(State(state): State<Arc<AppState>>) -> Response {
    state.refresh_fleet().await;
    supervisors::refresh_all_peers(Arc::clone(&state)).await;
    nodes(State(state)).await
}

/// How long the explicit wake flow waits for a peer to answer. Sleep-resumed
/// machines can take half a minute to re-establish Tailscale; the dashboard
/// continues polling after this, so the total modal timeout is a little longer.
const WAKE_RETRY_SECS: u64 = 45;

async fn probe_node(State(state): State<Arc<AppState>>, Path(node): Path<String>) -> Response {
    if node != "local"
        && supervisors::probe_peer(Arc::clone(&state), &node)
            .await
            .is_none()
        && state.resolve_peer(&node).is_none()
    {
        return (StatusCode::NOT_FOUND, format!("unknown machine: {node}")).into_response();
    }
    nodes(State(state)).await
}

async fn nodes(State(state): State<Arc<AppState>>) -> Response {
    let local = crate::wake::local_interfaces();
    let mut nodes = vec![json!({
        "id": "local",
        "name": local_name(),
        "online": true,
        "local": true,
        "latency_ms": 0,
    })];
    for machine in state.machine_views() {
        let denied = machine.error.as_deref() == Some(peers::DENIED);
        let wake = !denied
            && state
                .resolve_peer(&machine.id)
                .and_then(|peer| state.verified_interfaces(&peer))
                .is_some_and(|interfaces| {
                    !crate::wake::matching_targets(&interfaces, &local).is_empty()
                });
        nodes.push(json!({
            "id": machine.id,
            "name": machine.name,
            "online": machine.online,
            "local": false,
            "latency_ms": machine.latency_ms,
            "error": machine.error,
            "checked_at": machine.checked_at,
            "transports": machine.transports,
            "active_transport": machine.active_transport,
            "access_denied": denied,
            "wake": wake,
        }));
    }
    Json(nodes).into_response()
}

/// Metrics for one machine. The shell reaches peer metrics through the module
/// RPC bridge; the MCP gateway and other local clients use this route instead.
async fn node_system(State(state): State<Arc<AppState>>, Path(node): Path<String>) -> Response {
    if node == "local" {
        return shell::system(State(state)).await;
    }
    let peer = match peer_by_id(&state, &node) {
        Ok(peer) => peer,
        Err(error) => return (StatusCode::NOT_FOUND, error.to_string()).into_response(),
    };
    let url = state.peer_url(&peer);
    match peers::fetch_json(&state.client, &peer, url.as_deref(), "/api/v1/peer/system").await {
        Ok(value) => Json(value).into_response(),
        Err(error) => (
            StatusCode::BAD_GATEWAY,
            format!("could not read metrics from {}: {error}", peer.name),
        )
            .into_response(),
    }
}

async fn wake_node(State(state): State<Arc<AppState>>, Path(node): Path<String>) -> Response {
    let Some(peer) = state.resolve_peer(&node) else {
        return (StatusCode::NOT_FOUND, format!("unknown machine: {node}")).into_response();
    };
    if peer.id != node || state.verified_interfaces(&peer).is_none() {
        return (
            StatusCode::CONFLICT,
            "No verified wake route for this machine.",
        )
            .into_response();
    }
    match launches::wake_destination(&state, &node).await {
        Ok((peer, false)) => wake_route(state, peer).await,
        Ok((peer, true)) => Json(json!({
            "ok": true, "node": peer.id, "name": peer.name, "online": true,
            "sent": 0, "tcp_targets": 0, "tcp_connected": 0,
        }))
        .into_response(),
        Err(_) => (
            StatusCode::CONFLICT,
            "Cannot verify this machine. Check access and select it again.",
        )
            .into_response(),
    }
}

async fn wake_route(state: Arc<AppState>, peer: crate::config::PeerConfig) -> Response {
    let targets = state.wake_targets(&peer);
    if targets.is_empty() {
        return (
            StatusCode::NOT_FOUND,
            format!("no wake-on-LAN available for {}", peer.name),
        )
            .into_response();
    }
    let magic = crate::wake::send_targets(&targets, 3).await;
    let tcp = crate::wake::trigger_tcp(&targets, crate::wake::DEFAULT_WAKE_TCP_PORT).await;
    if magic.is_err() && tcp.attempted == 0 {
        let error = magic
            .err()
            .map(|error| format!("{error:#}"))
            .unwrap_or_default();
        return (StatusCode::BAD_GATEWAY, error).into_response();
    }
    // A sleeping Mac needs a few seconds to wake and re-announce itself. Probe
    // the peer here so the explicit wake flow gets a definitive answer; the
    // dashboard waits for verified identity before switching. Keep the total wait
    // bounded even when each probe runs into its own request timeout.
    let mut online = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(WAKE_RETRY_SECS);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        tokio::time::sleep(remaining.min(Duration::from_secs(1))).await;
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(
            remaining,
            supervisors::probe_peer(Arc::clone(&state), &peer.id),
        )
        .await
        {
            Ok(Some(health)) if health.online => {
                if !launches::verified_after_wake(&state, &peer).await {
                    return (
                        StatusCode::CONFLICT,
                        "Machine identity changed during wake.",
                    )
                        .into_response();
                }
                online = true;
                break;
            }
            Ok(Some(health)) if health.error.as_deref() == Some(peers::DENIED) => break,
            Ok(None) => break,
            _ => {}
        }
    }
    state.audit(
        "node.wake",
        json!({
            "node": peer.id,
            "name": peer.name,
            "targets": targets.len(),
            "sent": magic.as_ref().ok().copied().unwrap_or(0),
            "tcp_targets": tcp.attempted,
            "tcp_connected": tcp.connected,
            "online": online,
        }),
    );
    Json(json!({
        "ok": true,
        "node": peer.id,
        "name": peer.name,
        "sent": magic.as_ref().ok().copied().unwrap_or(0),
        "tcp_targets": tcp.attempted,
        "tcp_connected": tcp.connected,
        "online": online,
    }))
    .into_response()
}

async fn peer_wake(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    Json(json!({"machine_id": state.config().machine_id, "interfaces": crate::wake::local_interfaces()})).into_response()
}

async fn services(State(state): State<Arc<AppState>>) -> Response {
    let config = state.config();
    let services: Vec<_> = config
        .proxy
        .iter()
        .map(|mount| {
            let row = json!({
                "id": mount.id,
                "title": if mount.title.is_empty() { &mount.id } else { &mount.title },
                "base_url": crate::config::redact_url_userinfo(&mount.base_url),
                "host": mount.host,
                "websocket": mount.websocket,
                "kind": "web-service",
            });
            #[cfg(feature = "private-route")]
            let row = crate::private_route::catalog_row(row, mount);
            row
        })
        .collect();
    Json(services).into_response()
}

async fn list_peers(State(state): State<Arc<AppState>>) -> Response {
    Json(state.machine_views()).into_response()
}

fn app_url_for_node(state: &AppState, mount: &str, node: &str) -> Option<String> {
    let config = state.config();
    if node == "local" {
        let mount_cfg = config.proxy(mount)?;
        return mount_cfg
            .host
            .as_ref()
            .map(|host| format!("http://{host}:{}/", config.server.port));
    }
    if !valid_host_label(mount) || !valid_host_label(node) {
        return None;
    }
    state.resolve_peer(node)?;
    let canonical = config.canonical_host();
    // The peer route is keyed by mount ID, never by a same-ID local
    // proxy's custom hostname. Reject collisions with local app hosts.
    let hostname = format!("{mount}.{node}.{canonical}");
    if config.proxy.iter().any(|proxy| {
        proxy
            .host
            .as_deref()
            .is_some_and(|host| host.trim_end_matches('.').eq_ignore_ascii_case(&hostname))
    }) {
        return None;
    }
    Some(format!("http://{hostname}:{}/", config.server.port))
}

fn safe_app_path(value: Option<&str>) -> String {
    value
        .filter(|path| {
            path.starts_with('/')
                && !path.starts_with("//")
                && !path.contains('\\')
                && !path.chars().any(char::is_control)
                && !path.split('/').any(|part| part == "..")
        })
        .unwrap_or_default()
        .to_string()
}

fn app_open_payload(
    state: &AppState,
    mount: &str,
    node: &str,
    path: Option<&str>,
    handoff: Option<&str>,
    title: Option<&str>,
) -> Result<Value> {
    let config = state
        .config()
        .proxy(mount)
        .cloned()
        .context("proxy mount not found")?;
    let Some(url) = app_url_for_node(state, &config.id, node) else {
        anyhow::bail!(
            "proxy mount `{}` has no configured host; add `host = \"{}.orqella.localhost\"` and restart",
            config.id,
            config.id
        );
    };
    let host = url
        .strip_prefix("http://")
        .and_then(|rest| rest.split(':').next())
        .map(str::to_string);
    let title = title
        .map(str::to_string)
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| {
            if config.title.is_empty() {
                config.id.clone()
            } else {
                config.title.clone()
            }
        });
    let server_key =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(url.trim_end_matches('/'));
    let path_template = launches::checked_path(path)?;
    let path = path_template.replace("{server_key}", &server_key);
    Ok(json!({
        "mount": config.id,
        "title": title,
        "node": node,
        "host": host,
        "url": url,
        "path": path,
        "path_template": path_template,
        "handoff": launches::checked_path(handoff)?,
    }))
}

fn expand_viewer_path(template: &str, session: &str, root: Option<&str>) -> String {
    let encoded_root: String =
        url::form_urlencoded::byte_serialize(root.unwrap_or_default().as_bytes()).collect();
    let encoded_session: String =
        url::form_urlencoded::byte_serialize(session.as_bytes()).collect();
    template
        .replace("{session}", &encoded_session)
        .replace("{session_id}", &encoded_session)
        .replace("{root}", &encoded_root)
}

fn valid_viewer_url(value: &str) -> bool {
    let Some(rest) = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !authority.is_empty()
        && !authority.contains(['{', '}', '@'])
        && !value.contains('\\')
        && !value.chars().any(char::is_control)
        && url::Url::parse(value).is_ok_and(|url| url.host_str().is_some())
}

fn conversation_open_payload(
    state: &AppState,
    viewer: &AgentViewerConfig,
    session: &str,
    node: &str,
    root: Option<&str>,
) -> Result<Value> {
    let session = session.trim();
    if session.is_empty() {
        bail!("conversation session is empty");
    }
    let expand = |value: &str| expand_viewer_path(value, session, root);
    match viewer.kind.as_str() {
        "module" => {
            let path = if viewer.path.is_empty() {
                "/".to_string()
            } else {
                expand(&viewer.path)
            };
            Ok(json!({
                "module": viewer.module,
                "node": node,
                "path": launches::checked_path(Some(&path))?,
                "title": viewer.title,
            }))
        }
        "app" => {
            let path = if viewer.path.is_empty() {
                "/".to_string()
            } else {
                expand(&viewer.path)
            };
            let app = app_open_payload(
                state,
                &viewer.mount,
                node,
                Some(&path),
                None,
                Some(&viewer.title),
            )?;
            Ok(json!({ "app": app }))
        }
        "url" => {
            let url = expand(&viewer.url);
            if !valid_viewer_url(&viewer.url) || !valid_viewer_url(&url) {
                bail!("invalid conversation viewer URL");
            }
            Ok(json!({ "external": true, "url": url }))
        }
        _ => bail!("conversation viewer is not configured"),
    }
}

fn node_from_params(params: &Value) -> String {
    params
        .get("node")
        .and_then(Value::as_str)
        .filter(|node| !node.is_empty())
        .unwrap_or("local")
        .to_string()
}

// Reads, background monitors, restored tabs and module traffic all use this
// lookup. Only an explicit wake operation is allowed to send a wake packet.
fn peer_by_id(state: &AppState, id: &str) -> Result<crate::config::PeerConfig> {
    state
        .resolve_peer(id)
        .with_context(|| format!("unknown node {id}"))
}

fn local_name() -> String {
    hostname::get()
        .ok()
        .and_then(|name| name.into_string().ok())
        .unwrap_or_else(|| "local".into())
}

fn storage_path(paths: &Paths, id: &str) -> std::path::PathBuf {
    paths
        .data_dir
        .join("module-data")
        .join(format!("{id}.json"))
}

fn read_module_storage(paths: &Paths, id: &str) -> Result<serde_json::Map<String, Value>> {
    let path = storage_path(paths, id);
    if !path.try_exists()? {
        return Ok(serde_json::Map::new());
    }
    let _ = util::restrict_file(&path);
    let raw = std::fs::read_to_string(&path)?;
    Ok(serde_json::from_str(&raw)?)
}

fn write_module_storage(
    paths: &Paths,
    id: &str,
    value: &serde_json::Map<String, Value>,
) -> Result<()> {
    let path = storage_path(paths, id);
    util::write_atomic(&path, serde_json::to_vec_pretty(value)?.as_slice())?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            // Windows session 0 / S4U processes may not have a console. Do not
            // turn a missing control handler into an immediate clean shutdown.
            tracing::debug!(%error, "no console control handler; running until terminated");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        let mut signal =
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                Ok(signal) => signal,
                Err(_) => return,
            };
        signal.recv().await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[cfg(test)]
mod tests;

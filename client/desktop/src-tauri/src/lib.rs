#[cfg(target_os = "linux")]
use gtk::prelude::*;
#[cfg(target_os = "linux")]
mod app_view;
mod approval_coordinator;
#[cfg(target_os = "linux")]
mod remembered_modules;
mod scoped_approvals;
mod scoped_host;
mod shortcuts;

use crate::approval_coordinator::ConnectionKind;
use crate::scoped_host::lifecycle::LifecycleHooks;
use crate::scoped_host::owner::ScopedHostOwner;
use crate::scoped_host::profile_port::{WEBKIT_PROFILE_DIR_NAME, prepare_profile_port};
use crate::scoped_host::runtime::{
    LocalHealthProbe, ProductionScopedHostRuntime, ScopedConnectionCell, ScopedHostRuntime,
    ScopedHostRuntimeError, ScopedHostSlot, preflight_pending_forgets, production_hidden_purge,
    production_native_window_host,
};
use anyhow::{Context, Result};
use orqella_desktop_gateway::{
    AppOriginConfig, FullscreenSetter, Gateway, GatewayConfig, OriginStore, SessionHealth,
    SettingsOpener, Upstream,
};
use orqella_desktop_transport::{
    DEFAULT_SERVE_PORT, DiscoveredHub, PairingRejected, SystemTailnetPeer, TailnetHub,
    TailnetStatus as DaemonTailnetStatus, discover_tailnet_hubs, hub_base_url,
    local_tailnet_status, native_unlock_code, pair_tailnet, probe_hub_candidates,
    probe_system_tailnet, verified_hub,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::net::IpAddr;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tauri::menu::{MenuBuilder, MenuItemBuilder, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::webview::{DownloadEvent, PageLoadEvent, PermissionKind, PermissionResponse};
use tauri::{Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tokio::sync::Mutex;
use tracing_subscriber::prelude::*;

const SHELL_PORT: u16 = 19477;
const LOCAL_HUB: &str = "http://127.0.0.1:9477";
const LOCAL_HEALTH_INTERVAL: Duration = Duration::from_secs(3);
const KEYCHAIN_SERVICE: &str = "io.orqella.desktop";

const RELOAD_SHORTCUT_SCRIPT: &str = r#"
(() => {
  if (window.top !== window) return;
  window.addEventListener('keydown', (event) => {
    const reload = event.key === 'F5'
      || ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'r');
    if (!reload || event.repeat) return;
    event.preventDefault();
    event.stopPropagation();
    location.reload();
  }, true);
})();
"#;

/// Mark pages as running inside the native desktop shell.
///
/// The Linux client falls back to WebKitGTK's shared-memory transport on some
/// Wayland setups (and whenever the user forces it). That path repaints the
/// whole window for every animation frame, so a single ambient CSS animation
/// can consume a full CPU core on a large window. Themes use the
/// `data-orqella-motion="reduce"` marker to keep their static styling without
/// the continuous motion. It runs in every frame so module pages get the same
/// treatment as the shell.
const SHELL_MARKER_SCRIPT: &str = r#"
(() => {
  const reduceMotion = __ORQELLA_REDUCE_MOTION__;
  const mark = () => {
    const root = document.documentElement;
    if (!root) return false;
    root.dataset.orqellaShell = 'desktop';
    if (reduceMotion) root.dataset.orqellaMotion = 'reduce';
    return true;
  };
  if (mark()) return;
  const observer = new MutationObserver(() => {
    if (mark()) observer.disconnect();
  });
  observer.observe(document, { childList: true });
})();
"#;

fn shell_marker_script(reduce_motion: bool) -> String {
    SHELL_MARKER_SCRIPT.replace(
        "__ORQELLA_REDUCE_MOTION__",
        if reduce_motion { "true" } else { "false" },
    )
}

/// Browser-style page zoom for the whole webview.
///
/// Module pages and app surfaces live in frames, so the listener runs in every
/// frame. A frame that sees the gesture relays it to the top document, which
/// owns the Tauri IPC bridge; the Rust side keeps the level and applies it to
/// the native webview (which scales every frame together).
const ZOOM_SHORTCUT_SCRIPT: &str = r#"
(() => {
  const IS_MACOS = __ORQELLA_IS_MACOS__;
  const isTop = window.top === window;
  const WHEEL_THRESHOLD = 100;
  const ZOOM_IN = 1;
  const ZOOM_OUT = -1;
  const ZOOM_RESET = 0;
  let wheelDelta = 0;

  const invoke = (command, args) => {
    const bridge = window.__TAURI_INTERNALS__;
    if (!bridge || typeof bridge.invoke !== 'function') return;
    bridge.invoke(command, args).catch(() => {});
  };

  const requestZoom = (steps) => {
    if (isTop) {
      invoke('zoom_page', { steps });
      return;
    }
    try {
      window.top.postMessage({ type: 'orqella:zoom', steps }, '*');
    } catch (_) {}
  };

  const zoomModified = (event) => IS_MACOS
    ? (event.metaKey || event.ctrlKey)
    : event.ctrlKey;

  const onWheel = (event) => {
    if (!zoomModified(event)) {
      wheelDelta = 0;
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    const unit = event.deltaMode === 1 ? 40 : event.deltaMode === 2 ? 100 : 1;
    wheelDelta += event.deltaY * unit;
    if (Math.abs(wheelDelta) < WHEEL_THRESHOLD) return;
    const steps = Math.trunc(wheelDelta / WHEEL_THRESHOLD);
    wheelDelta -= steps * WHEEL_THRESHOLD;
    if (steps !== 0) requestZoom(-steps);
  };

  const onKey = (event) => {
    if (!zoomModified(event) || event.altKey) return;
    let steps;
    if (event.key === '0' || event.code === 'Digit0' || event.code === 'Numpad0') {
      steps = ZOOM_RESET;
    } else if (event.key === '=' || event.key === '+'
      || event.code === 'Equal' || event.code === 'NumpadAdd') {
      steps = ZOOM_IN;
    } else if (event.key === '-' || event.key === '_'
      || event.code === 'Minus' || event.code === 'NumpadSubtract') {
      steps = ZOOM_OUT;
    } else {
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    requestZoom(steps);
  };

  if (isTop) {
    // Frames can only ask for page zoom. The request is cosmetic, and the
    // Rust command clamps it to a fixed level table.
    window.addEventListener('message', (event) => {
      const data = event.data;
      if (!data || data.type !== 'orqella:zoom') return;
      const steps = data.steps;
      if (typeof steps !== 'number' || !Number.isFinite(steps)) return;
      invoke('zoom_page', { steps: Math.max(-100, Math.min(100, Math.trunc(steps))) });
    });
  }

  window.addEventListener('wheel', onWheel, { capture: true, passive: false });
  window.addEventListener('keydown', onKey, true);
})();
"#;

fn zoom_shortcut_script() -> String {
    ZOOM_SHORTCUT_SCRIPT.replace(
        "__ORQELLA_IS_MACOS__",
        if cfg!(target_os = "macos") {
            "true"
        } else {
            "false"
        },
    )
}

/// Discrete page-zoom stops, matching the levels browsers use.
const ZOOM_LEVELS: [f64; 17] = [
    0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0,
];
const DEFAULT_ZOOM_INDEX: usize = 7;
const MAX_ZOOM_MESSAGE_STEPS: i32 = 100;

fn zoom_index_after(current: usize, steps: i32) -> usize {
    if steps == 0 {
        return DEFAULT_ZOOM_INDEX;
    }
    let last = (ZOOM_LEVELS.len() - 1) as i64;
    (current as i64 + i64::from(steps)).clamp(0, last) as usize
}

fn local_hub() -> String {
    // Debug-only override for exercising the disconnected state.
    #[cfg(debug_assertions)]
    if let Ok(value) = std::env::var("ORQELLA_LOCAL_HUB")
        && !value.trim().is_empty()
    {
        return value;
    }
    LOCAL_HUB.to_string()
}
const LOG_FILE_NAME: &str = "orqella.log";
const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

/// Line-oriented writer that removes credentials before they reach disk.
///
/// The formatter may write an event in several chunks, so complete lines are
/// buffered and redacted as a unit. Any trailing partial line is redacted on
/// flush.
struct RedactingWriter<W: Write> {
    inner: W,
    buffer: Vec<u8>,
    in_private_key: bool,
}

impl<W: Write> RedactingWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            buffer: Vec::new(),
            in_private_key: false,
        }
    }

    fn write_redacted_line(&mut self, text: &str) -> std::io::Result<()> {
        if self.in_private_key {
            if text.contains("-----END") {
                self.in_private_key = false;
            }
            return Ok(());
        }
        if text.contains("-----BEGIN") && text.contains("PRIVATE KEY") && !text.contains("-----END")
        {
            self.in_private_key = true;
            self.inner.write_all(b"[REDACTED PRIVATE KEY]\n")?;
            return Ok(());
        }
        self.inner.write_all(redact_text(text).as_bytes())?;
        self.inner.write_all(b"\n")
    }

    fn drain_complete_lines(&mut self) -> std::io::Result<()> {
        while let Some(position) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let line = self.buffer.drain(..=position).collect::<Vec<_>>();
            let text = String::from_utf8_lossy(&line);
            let text = text.trim_end_matches(['\r', '\n']);
            self.write_redacted_line(text)?;
        }
        Ok(())
    }
}

impl<W: Write> Write for RedactingWriter<W> {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.buffer.extend_from_slice(buffer);
        self.drain_complete_lines()?;
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if !self.buffer.is_empty() {
            let text = String::from_utf8_lossy(&self.buffer).into_owned();
            self.buffer.clear();
            let text = text.trim_end_matches(['\r', '\n']);
            if self.in_private_key {
                self.in_private_key = false;
                self.inner.write_all(b"[REDACTED PRIVATE KEY]\n")?;
            } else {
                self.inner.write_all(redact_text(text).as_bytes())?;
                self.inner.write_all(b"\n")?;
            }
        }
        self.inner.flush()
    }
}

fn redaction_patterns() -> &'static [(regex::Regex, &'static str)] {
    static PATTERNS: OnceLock<Vec<(regex::Regex, &'static str)>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        vec![
            // Cookie headers can contain several values; redact the remainder
            // of the line rather than only the first value.
            (
                regex::Regex::new(r#"(?i)\b(cookie|set-cookie)\b("?\s*[:=]\s*"?).*"#)
                    .expect("cookie redaction pattern"),
                "$1$2[REDACTED]",
            ),
            (
                regex::Regex::new(
                    r#"(?i)\b(authorization|token|access_token|refresh_token|ws_token|device_code|user_code|confirmation_code|orqella_bootstrap|orqella_native|orqella_session|__orqella_(?:access|tunnel|ws|transport)|orqella_app_access|x-orqella-(?:bootstrap|native)|ticket|nonce|password|secret|api[_-]?key)\b("?\s*[:=]\s*"?)(?:bearer\s+)?([^\s,;"'&}]+)"#,
                )
                .expect("credential redaction pattern"),
                "$1$2[REDACTED]",
            ),
            (
                regex::Regex::new(r#"(?i)/(downloads|media|auth/connect|__orqella/native/shim)/[^\s"'<>]+"#)
                    .expect("capability path redaction pattern"),
                "/$1/[REDACTED]",
            ),
            (
                regex::Regex::new(r"(?i)\bbearer\s+[A-Za-z0-9._~+/=-]+")
                    .expect("bearer redaction pattern"),
                "[REDACTED]",
            ),
            (
                regex::Regex::new(
                    r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?-----END [A-Z ]*PRIVATE KEY-----",
                )
                .expect("private key redaction pattern"),
                "[REDACTED PRIVATE KEY]",
            ),
        ]
    })
}

fn redact_text(value: &str) -> String {
    let mut redacted = value.to_string();
    for (pattern, replacement) in redaction_patterns() {
        redacted = pattern.replace_all(&redacted, *replacement).into_owned();
    }
    redacted
}

fn log_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        return std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("io.orqella.desktop")
            .join("logs");
    }
    #[cfg(target_os = "macos")]
    {
        return std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("Library")
            .join("Logs")
            .join("io.orqella.desktop");
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let base = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .map(|home| home.join(".local").join("state"))
            })
            .unwrap_or_else(std::env::temp_dir);
        base.join("io.orqella.desktop").join("logs")
    }
}

fn create_private_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)?;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(path)
    }
}

fn set_private_file(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

fn open_log_file() -> std::io::Result<std::fs::File> {
    let directory = log_dir();
    create_private_dir(&directory)?;
    let path = directory.join(LOG_FILE_NAME);
    if std::fs::metadata(&path).is_ok_and(|metadata| metadata.len() > MAX_LOG_BYTES) {
        let rotated = directory.join(format!("{LOG_FILE_NAME}.1"));
        let _ = std::fs::remove_file(&rotated);
        let _ = std::fs::rename(&path, rotated);
        let _ = set_private_file(&directory.join(format!("{LOG_FILE_NAME}.1")));
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    options.mode(0o600);
    let file = options.open(&path)?;
    set_private_file(&path)?;
    Ok(file)
}

fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        "orqella_desktop=info,orqella_desktop_gateway=info,orqella_desktop_transport=info".into()
    });
    let registry = tracing_subscriber::registry().with(filter);
    let console = tracing_subscriber::fmt::layer().with_writer(std::sync::Mutex::new(
        RedactingWriter::new(std::io::stdout()),
    ));
    match open_log_file() {
        Ok(file) => {
            let file = std::sync::Mutex::new(RedactingWriter::new(file));
            registry
                .with(console)
                .with(
                    tracing_subscriber::fmt::layer()
                        .with_ansi(false)
                        .with_writer(file),
                )
                .init();
        }
        Err(error) => {
            registry.with(console).init();
            eprintln!("could not open the Orqella log file: {error}");
        }
    }
}

fn read_recent_logs(max_lines: usize) -> String {
    let path = log_dir().join(LOG_FILE_NAME);
    let Ok(value) = std::fs::read_to_string(path) else {
        return String::new();
    };
    let mut lines = value.lines().collect::<Vec<_>>();
    if lines.len() > max_lines {
        lines = lines.split_off(lines.len() - max_lines);
    }
    redact_text(&lines.join("\n"))
}

fn diagnostics_export_path(app: &tauri::AppHandle) -> Result<PathBuf> {
    #[cfg(debug_assertions)]
    if let Ok(path) = std::env::var("ORQELLA_DIAGNOSTICS_EXPORT_PATH")
        && !path.trim().is_empty()
    {
        return Ok(PathBuf::from(path));
    }
    let directory = app.path().download_dir()?;
    std::fs::create_dir_all(&directory)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    Ok(unique_download_path(
        &directory,
        &format!("orqella-diagnostics-{stamp}.txt"),
    ))
}

fn diagnostics_bundle(diagnostics: &Diagnostics, logs: &str) -> String {
    let summary = serde_json::to_string_pretty(diagnostics).unwrap_or_else(|_| "{}".to_string());
    format!(
        "Orqella desktop diagnostics\n\n## Summary\n\n{summary}\n\n## Recent logs (redacted)\n\n{}\n",
        redact_text(logs)
    )
}

fn write_private_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(path)?;
    file.write_all(contents)?;
    set_private_file(path)
}

fn write_diagnostics_bundle(path: &Path, diagnostics: &Diagnostics, logs: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_private_file(path, diagnostics_bundle(diagnostics, logs).as_bytes())?;
    Ok(())
}

#[derive(Default)]
enum StartupLink {
    #[default]
    Waiting,
    Focus(String),
    Closed,
}

#[derive(Default)]
struct AppState {
    /// Native app windows keep the connection owner alive after Home closes.
    /// Shared with lifecycle hooks without an AppState reference cycle.
    app_windows: Arc<AtomicUsize>,
    /// Synchronous scoped owner connection snapshot; updated only at real
    /// verified connection/profile transitions.
    scoped_connection: Arc<ScopedConnectionCell>,
    /// Single-flight lazy scoped runtime slot. Clean startup leaves this
    /// uninitialized (no owner/store/listener/WebKit/keychain work).
    scoped_host: ScopedHostSlot<Arc<ProductionScopedHostRuntime>>,
    /// Verified local machine/installation expected by the runtime-owned local
    /// health monitor; cleared on explicit disconnects/profile transitions.
    scoped_local_identity: std::sync::Mutex<Option<(String, uuid::Uuid)>>,
    /// Serialize gateway replacement and origin allocation, not network probes.
    switch: Mutex<()>,
    gateway: Mutex<Option<Gateway>>,
    /// Bound until Disconnect or a deliberate switch to another target.
    local_machine: Mutex<Option<String>>,
    mode: Mutex<String>,
    profile: Mutex<Profile>,
    /// Exact origin of the running desktop gateway, used by the sync
    /// permission and navigation callbacks.
    gateway_origin: std::sync::Mutex<Option<String>>,
    // A cold-start shortcut is consumed by the initial navigation only.
    focus_entry: std::sync::Mutex<StartupLink>,
    focus_supported: AtomicBool,
    /// Exact app origins registered with the running gateway.
    navigation_origins: std::sync::Mutex<orqella_desktop_gateway::AppOrigins>,
    /// Explicit Settings stays open. The same page shown automatically
    /// during a startup outage yields to the verified dashboard.
    settings_requested: AtomicBool,
    /// Settings zoom is independent of requests from the remote dashboard.
    settings_zoom: AtomicUsize,
    /// Base URL of the bundled local pages, captured from the startup window.
    local_page_base: std::sync::Mutex<Option<url::Url>>,
    session: AtomicU64,
    downloads: std::sync::Mutex<Vec<DownloadRecord>>,
    /// Index into [`ZOOM_LEVELS`]. Native webviews keep their zoom across
    /// navigations, so this must live for the whole app session.
    zoom_index: AtomicUsize,
}

impl AppState {
    // Binding a gateway does not mean a dashboard exists yet. Until the
    // first navigation takes its destination, the bundled startup page
    // cannot ask for confirmation or forward a link to the chooser.
    fn route_focus(&self, query: String) -> Option<(String, String)> {
        let mut entry = self.focus_entry.lock().expect("focus entry lock");
        if self.settings_requested.load(Ordering::SeqCst) {
            return None;
        }
        if !matches!(*entry, StartupLink::Closed) {
            *entry = StartupLink::Focus(query);
            return None;
        }
        drop(entry);
        let origin = self
            .gateway_origin
            .lock()
            .expect("gateway origin lock")
            .clone()?;
        Some((origin, query))
    }

    fn finish_startup(&self) -> Option<String> {
        let mut entry = self.focus_entry.lock().expect("focus entry lock");
        match std::mem::replace(&mut *entry, StartupLink::Closed) {
            StartupLink::Focus(query) => Some(query),
            _ => None,
        }
    }

    fn select(&self, stay_in_settings: bool) -> u64 {
        self.finish_startup();
        let session = self.session.fetch_add(1, Ordering::SeqCst) + 1;
        self.settings_requested
            .store(stay_in_settings, Ordering::SeqCst);
        session
    }

    fn should_navigate(&self, session: u64) -> Result<bool> {
        ensure_session_current(self, session)?;
        Ok(!self.settings_requested.load(Ordering::SeqCst))
    }

    fn new() -> Self {
        Self {
            app_windows: Arc::new(AtomicUsize::new(0)),
            scoped_connection: Arc::new(ScopedConnectionCell::new()),
            scoped_host: ScopedHostSlot::new(),
            mode: Mutex::new("starting".into()),
            profile: Mutex::new(Profile::default()),
            zoom_index: AtomicUsize::new(DEFAULT_ZOOM_INDEX),
            settings_zoom: AtomicUsize::new(DEFAULT_ZOOM_INDEX),
            ..Self::default()
        }
    }

    async fn scoped_profile_changed(&self) -> u64 {
        let generation = self.scoped_connection.bump_profile_generation();
        *self
            .scoped_local_identity
            .lock()
            .expect("scoped local identity") = None;
        self.scoped_connection
            .publish_unavailable(ConnectionKind::Disconnected, None);
        if let Some(runtime) = self.scoped_host.ready().await {
            runtime.stop_local_health_monitor();
            runtime.profile_changed(generation);
            runtime.connection_changed();
        }
        generation
    }

    async fn scoped_publish_local(&self, machine: String, installation: Option<uuid::Uuid>) {
        let runtime = self.scoped_host.ready().await;
        if let Some(runtime) = &runtime {
            runtime.stop_local_health_monitor();
        }
        self.scoped_connection.publish_local(machine.clone());
        *self
            .scoped_local_identity
            .lock()
            .expect("scoped local identity") =
            installation.map(|installation| (machine.clone(), installation));
        if let Some(runtime) = runtime {
            runtime.sync_connection_fence();
            if let Some(installation) = installation {
                runtime.start_local_health_monitor(
                    machine,
                    installation,
                    Arc::new(DesktopLocalHealthProbe),
                    LOCAL_HEALTH_INTERVAL,
                );
            }
            runtime.schedule_connection_retry();
        }
    }

    async fn scoped_publish_unavailable(&self, kind: ConnectionKind, machine: Option<String>) {
        let runtime = self.scoped_host.ready().await;
        if let Some(runtime) = &runtime {
            runtime.stop_local_health_monitor();
        }
        *self
            .scoped_local_identity
            .lock()
            .expect("scoped local identity") = None;
        self.scoped_connection.publish_unavailable(kind, machine);
        if let Some(runtime) = runtime {
            runtime.connection_changed();
        }
    }
}

#[cfg(target_os = "linux")]
static LINUX_GL_QUIRK_REQUIRED: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinuxWebKitTransport {
    /// Keep DMA-BUF and NVIDIA explicit sync. A GL paint context is created
    /// before the window's first frame, so GTK never commits the shared-memory
    /// buffer that strict compositors reject.
    DmaBufWithGlQuirk,
    /// Fall back to WebKitGTK's shared-memory renderer.
    ForceSharedMemory,
    /// Respect an explicit user choice; change nothing.
    Unchanged,
}

#[cfg(target_os = "linux")]
fn linux_webkit_transport(
    wayland: bool,
    using_x11: bool,
    nvidia: bool,
    hyprland: bool,
    force_shm_set: bool,
    dmabuf_disabled: bool,
    explicit_sync_set: bool,
) -> LinuxWebKitTransport {
    if !wayland || force_shm_set || dmabuf_disabled || explicit_sync_set {
        return LinuxWebKitTransport::Unchanged;
    }
    if using_x11 {
        return LinuxWebKitTransport::ForceSharedMemory;
    }
    if nvidia && hyprland {
        LinuxWebKitTransport::DmaBufWithGlQuirk
    } else {
        LinuxWebKitTransport::ForceSharedMemory
    }
}

#[cfg(target_os = "linux")]
fn configure_linux_wayland() {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var("XDG_SESSION_TYPE").is_ok_and(|value| value == "wayland");
    if !wayland {
        return;
    }

    // GDK_BACKEND=x11 runs WebKitGTK through XWayland. Keep the shared-memory
    // fallback there: the X11 DMA-BUF path cannot always allocate GBM buffers.
    let using_x11 = std::env::var("GDK_BACKEND").is_ok_and(|value| {
        value
            .split(',')
            .next()
            .is_some_and(|backend| backend.trim().eq_ignore_ascii_case("x11"))
    });
    let nvidia = Path::new("/proc/driver/nvidia/version").exists();
    let hyprland = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
        || ["XDG_CURRENT_DESKTOP", "XDG_SESSION_DESKTOP"]
            .iter()
            .any(|key| {
                std::env::var(key).is_ok_and(|value| {
                    value
                        .split(':')
                        .any(|desktop| desktop.eq_ignore_ascii_case("Hyprland"))
                })
            });

    // WebKitGTK's DMA-BUF renderer enables Wayland explicit sync, but GTK's
    // first frame can be committed from a shared-memory buffer that carries no
    // acquire point. Hyprland rejects that with a protocol error (Error 71) and
    // closes the connection. Disabling explicit sync or the DMA-BUF renderer
    // both avoid the crash but hurt presentation. Keep both instead: a GL paint
    // context is created before the first frame in install_linux_gl_quirk(),
    // so GTK never attaches the shared-memory buffer. Other Wayland setups keep
    // the shared-memory fallback.
    //
    // Do not use WEBKIT_DISABLE_DMABUF_RENDERER=1 for this: on WebKitGTK 2.54
    // it leaves the renderer transport mode empty, so the web process never
    // initializes its shared PlatformDisplay. The first WebCodecs H.264 decoder
    // (for example noVNC's VM console capability probe) then hits
    // RELEASE_ASSERT(s_sharedDisplay) and aborts the web process.
    let transport = linux_webkit_transport(
        wayland,
        using_x11,
        nvidia,
        hyprland,
        std::env::var_os("WEBKIT_DMABUF_RENDERER_FORCE_SHM").is_some(),
        std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_some(),
        std::env::var_os("__NV_DISABLE_EXPLICIT_SYNC").is_some(),
    );
    match transport {
        LinuxWebKitTransport::DmaBufWithGlQuirk => {
            LINUX_GL_QUIRK_REQUIRED.store(true, Ordering::SeqCst);
        }
        LinuxWebKitTransport::ForceSharedMemory => unsafe {
            std::env::set_var("WEBKIT_DMABUF_RENDERER_FORCE_SHM", "1");
        },
        LinuxWebKitTransport::Unchanged => {}
    }
}

/// Create a GL paint context before the first frame on NVIDIA + Hyprland.
///
/// GTK decides at the start of every frame whether to draw with GL or into a
/// shared-memory buffer, based on whether the window already has a paint GL
/// context. WebKitGTK creates one from inside the draw, so the first frame
/// starts as a shared-memory frame and the EGL surface appears halfway through
/// it. NVIDIA's driver then arms explicit sync; GTK attaches the shared-memory
/// buffer, which has no acquire point, and Hyprland closes the connection.
/// Creating the GL context up front makes every frame a GL frame.
///
/// The technique is from `tauri-plugin-wayland-nvidia-quirk` (Apache-2.0):
/// <https://github.com/arsalan-anwari/tauri-plugin-wayland-nvidia-quirk>.
#[cfg(target_os = "linux")]
fn install_linux_gl_quirk() {
    if !LINUX_GL_QUIRK_REQUIRED.load(Ordering::SeqCst) {
        return;
    }

    let Some(application) = gtk::gio::Application::default() else {
        tracing::warn!(
            "no GtkApplication is available for the NVIDIA/Wayland GL quirk; falling back to the explicit-sync workaround"
        );
        set_explicit_sync_fallback();
        return;
    };
    let application = match application.downcast::<gtk::Application>() {
        Ok(application) => application,
        Err(_) => {
            tracing::warn!(
                "the default GApplication is not a GtkApplication; falling back to the explicit-sync workaround"
            );
            set_explicit_sync_fallback();
            return;
        }
    };

    // The signal runs synchronously while GTK builds a window, before it is
    // realized, so the GL context exists before the first frame reaches the
    // compositor. Windows created later (for example Settings) are covered too.
    application.connect_window_added(|_, window| {
        arm_gl_paint_context(window);
    });
    for window in application.windows() {
        arm_gl_paint_context(&window);
    }
    tracing::info!("installed WebKitGTK NVIDIA/Wayland GL paint-context quirk");
}

#[cfg(target_os = "linux")]
fn set_explicit_sync_fallback() {
    // Keeps the process usable if the GL context cannot be created. This is the
    // old workaround, kept only as a last resort because it disables the
    // low-latency explicit-sync path.
    unsafe {
        std::env::set_var("__NV_DISABLE_EXPLICIT_SYNC", "1");
    }
}

#[cfg(target_os = "linux")]
fn arm_gl_paint_context<W>(window: &W)
where
    W: gtk::glib::object::IsA<gtk::Widget>,
{
    if window.is_realized() {
        match create_paint_gl_context(window) {
            Ok(()) => tracing::debug!("armed WebKitGTK GL paint context on a realized window"),
            Err(error) => {
                tracing::warn!(%error, "could not create the WebKitGTK GL paint context");
                set_explicit_sync_fallback();
            }
        }
        return;
    }

    // "realize" is G_SIGNAL_RUN_FIRST, so the GdkWindow exists by the time this
    // runs, and it still lands before the first frame.
    window.connect_realize(|window| match create_paint_gl_context(window) {
        Ok(()) => tracing::debug!("armed WebKitGTK GL paint context before the first frame"),
        Err(error) => {
            tracing::warn!(%error, "could not create the WebKitGTK GL paint context");
            set_explicit_sync_fallback();
        }
    });
}

#[cfg(target_os = "linux")]
fn create_paint_gl_context<W>(window: &W) -> Result<(), String>
where
    W: gtk::glib::object::IsA<gtk::Widget>,
{
    let gdk_window = window
        .window()
        .ok_or_else(|| "the window has no GdkWindow".to_string())?;
    // The context is dropped immediately; only the paint context that GDK
    // creates as a side effect matters.
    gdk_window
        .create_gl_context()
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn same_http_origin(url: &url::Url, origin: &str) -> bool {
    let Ok(expected) = url::Url::parse(origin) else {
        return false;
    };
    expected.scheme() == url.scheme()
        && expected.host_str() == url.host_str()
        && expected.port_or_known_default() == url.port_or_known_default()
}

fn desktop_navigation_allowed(state: &AppState, url: &url::Url) -> bool {
    if matches!(url.scheme(), "tauri" | "about") {
        return true;
    }
    if url.scheme() != "http" {
        return false;
    }
    if let Ok(origin) = state.gateway_origin.lock()
        && let Some(origin) = origin.as_deref()
        && same_http_origin(url, origin)
    {
        return true;
    }
    state
        .navigation_origins
        .lock()
        .is_ok_and(|origins| origins.contains(&url.origin().ascii_serialization()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NewWindowAction {
    Navigate,
    External,
    Ignore,
}

/// Route a `window.open`/`target="_blank"` request. Desktop links to an
/// allowed loopback origin navigate the existing window; every other HTTP(S)
/// link goes to the system browser. Nothing opens a second Tauri webview.
fn new_window_action(state: &AppState, url: &url::Url) -> NewWindowAction {
    if !matches!(url.scheme(), "http" | "https") {
        return NewWindowAction::Ignore;
    }
    if is_embedded_auth_frame(url) {
        return NewWindowAction::Ignore;
    }
    if desktop_navigation_allowed(state, url) {
        NewWindowAction::Navigate
    } else {
        NewWindowAction::External
    }
}

/// Hidden cross-origin auth frames, such as Firebase's `/__/auth/iframe`, are
/// embedded by the page. WebKit can surface their creation as a new-window
/// request; they must never open the system browser.
fn is_embedded_auth_frame(url: &url::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    (host.ends_with(".firebaseapp.com") || host.ends_with(".firebase.com"))
        && url.path().starts_with("/__/auth/iframe")
}

#[cfg(target_os = "linux")]
fn configure_linux_webkit_media() {
    configure_linux_gstreamer_plugins();

    // WebKitGTK 2.54's GStreamer GL video sink produces black frames on NVIDIA
    // while the DMA-BUF renderer is active. Disable only the video sink so the
    // web view keeps using DMA-BUF for page compositing. Respect an explicit
    // user setting.
    if Path::new("/proc/driver/nvidia/version").exists()
        && std::env::var_os("WEBKIT_GST_DISABLE_GL_SINK").is_none()
    {
        unsafe {
            std::env::set_var("WEBKIT_GST_DISABLE_GL_SINK", "1");
        }
    }
}

/// AppImage AppRun points GStreamer at the bundle's plugin directory. The
/// Tauri AppImage bundler only includes the plugins when `bundleMediaFramework`
/// is enabled; older or locally built bundles can have an empty directory, and
/// then WebKit's media pipeline cannot find `appsink`/`autoaudiosink` and
/// aborts on the first video. Append the host's plugin directories when the
/// bundle does not provide the core media plugins.
#[cfg(target_os = "linux")]
fn configure_linux_gstreamer_plugins() {
    const REQUIRED_PLUGINS: [&str; 4] = [
        "libgstapp.so",
        "libgstcoreelements.so",
        "libgstplayback.so",
        "libgstautodetect.so",
    ];

    let Some(appdir) = std::env::var_os("APPDIR") else {
        return;
    };
    let bundled = Path::new(&appdir).join("usr/lib/gstreamer-1.0");
    let bundled_has_plugins = REQUIRED_PLUGINS
        .iter()
        .all(|plugin| bundled.join(plugin).exists());

    let set_scanner = |candidate: &Path| {
        for key in ["GST_PLUGIN_SCANNER", "GST_PLUGIN_SCANNER_1_0"] {
            let current = std::env::var_os(key);
            if current
                .as_deref()
                .is_some_and(|value| Path::new(value).is_file())
            {
                continue;
            }
            unsafe {
                std::env::set_var(key, candidate);
            }
        }
    };

    let bundled_scanner = bundled.join("gst-plugin-scanner");
    if bundled_scanner.is_file() {
        // The linuxdeploy GStreamer hook points GST_PLUGIN_SCANNER_1_0 at a
        // path that does not exist. Point both scanner variables at the real
        // bundled helper.
        set_scanner(&bundled_scanner);
    }

    if bundled_has_plugins {
        return;
    }

    let hosts = [
        PathBuf::from("/usr/lib/gstreamer-1.0"),
        PathBuf::from("/usr/lib/x86_64-linux-gnu/gstreamer-1.0"),
        PathBuf::from("/usr/lib/aarch64-linux-gnu/gstreamer-1.0"),
    ]
    .into_iter()
    .filter(|path| {
        path.is_dir()
            && REQUIRED_PLUGINS
                .iter()
                .all(|plugin| path.join(plugin).exists())
    })
    .collect::<Vec<_>>();
    if hosts.is_empty() {
        return;
    }

    for key in ["GST_PLUGIN_SYSTEM_PATH_1_0", "GST_PLUGIN_SYSTEM_PATH"] {
        let mut value = std::env::var_os(key)
            .and_then(|value| value.into_string().ok())
            .unwrap_or_default();
        for host in &hosts {
            let host = host.to_string_lossy();
            if value.split(':').any(|entry| entry == host) {
                continue;
            }
            if !value.is_empty() && !value.ends_with(':') {
                value.push(':');
            }
            value.push_str(&host);
        }
        if !value.is_empty() {
            unsafe {
                std::env::set_var(key, value);
            }
        }
    }

    // The plugin directory alone is not enough: GStreamer also needs the
    // external plugin scanner helper. The AppImage may not have one, so point
    // at the host's scanner when the configured value does not exist.
    for candidate in [
        Path::new("/usr/lib/gstreamer-1.0/gst-plugin-scanner"),
        Path::new("/usr/lib/x86_64-linux-gnu/gstreamer-1.0/gst-plugin-scanner"),
        Path::new("/usr/lib/aarch64-linux-gnu/gstreamer-1.0/gst-plugin-scanner"),
        Path::new("/usr/libexec/gstreamer-1.0/gst-plugin-scanner"),
    ] {
        if candidate.is_file() {
            set_scanner(candidate);
            break;
        }
    }
    tracing::info!("AppImage is missing GStreamer plugins; using host plugin paths");
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    provider.kx_groups = vec![rustls::crypto::aws_lc_rs::kx_group::X25519MLKEM768];
    provider
        .cipher_suites
        .retain(|suite| suite.tls13().is_some());
    provider
        .install_default()
        .expect("install the desktop TLS provider before initializing plugins");
    #[cfg(target_os = "linux")]
    configure_linux_wayland();
    #[cfg(target_os = "linux")]
    configure_linux_webkit_media();
    init_logging();

    let state = Arc::new(AppState::new());
    let permission_state = Arc::clone(&state);
    let navigation_state = Arc::clone(&state);
    #[cfg(target_os = "macos")]
    let (launched, launch_events) = tokio::sync::oneshot::channel();
    let app = tauri::Builder::default()
        .manage(state)
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.set_focus();
            }
            handle_deep_links(app, &argv);
        }))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_window_state::Builder::default().build())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(navigation_plugin(navigation_state))
        .on_permission_request(move |webview, kind| match kind {
            PermissionKind::Microphone
            | PermissionKind::Camera
            | PermissionKind::Geolocation
            | PermissionKind::Notifications
            | PermissionKind::ClipboardRead
            | PermissionKind::DisplayCapture => {
                let allowed = webview.url().ok().is_some_and(|url| {
                    permission_state
                        .gateway_origin
                        .lock()
                        .ok()
                        .and_then(|origin| origin.clone())
                        .is_some_and(|origin| same_http_origin(&url, &origin))
                });
                if allowed {
                    PermissionResponse::Allow
                } else {
                    PermissionResponse::Default
                }
            }
            _ => PermissionResponse::Default,
        })
        .invoke_handler(tauri::generate_handler![
            desktop_status,
            connect_local,
            pair_tailnet_machine,
            connect_tailnet_machine,
            connect_tailnet_hub,
            tailnet_probe,
            tailnet_discover,
            tailnet_open_login,
            disconnect_session,
            test_notification,
            diagnostics,
            export_diagnostics,
            updater_configured,
            check_updates,
            install_update,
            saved_hubs,
            list_downloads,
            zoom_page,
            close_settings,
        ])
        .setup(move |app| {
            #[cfg(target_os = "linux")]
            install_linux_gl_quirk();
            create_main_window(app.handle())?;
            install_menu(app.handle())?;
            install_tray(app.handle())?;
            let startup_args = std::env::args().collect::<Vec<_>>();
            handle_deep_links(app.handle(), &startup_args);
            #[cfg(target_os = "macos")]
            {
                use tauri_plugin_deep_link::DeepLinkExt;
                // Launch Services may deliver the cold-start URL before setup.
                // Read it once on the event loop, before starting the gateway.
                // Later opens go through the live window's draft confirmation.
                if let Ok(Some(urls)) = app.deep_link().get_current() {
                    let urls = urls.into_iter().map(String::from).collect::<Vec<_>>();
                    handle_deep_links(app.handle(), &urls);
                }
                let handle = app.handle().clone();
                app.deep_link().on_open_url(move |event| {
                    let urls = event.urls().into_iter().map(String::from).collect::<Vec<_>>();
                    handle_deep_links(&handle, &urls);
                });
            }
            let state = app.state::<Arc<AppState>>().inner().clone();
            let session = state.session.load(Ordering::SeqCst);
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                #[cfg(target_os = "macos")]
                if launch_events.await.is_err() || ensure_session_current(&state, session).is_err() {
                    return;
                }
                match load_profile(&handle) {
                    Ok(profile) => {
                        *state.profile.lock().await = profile;
                        state.scoped_profile_changed().await;
                        if let Err(error) = preflight_scoped_runtime(&handle, &state).await {
                            tracing::warn!(
                                code = error.code(),
                                "scoped hosted-module startup preflight failed closed"
                            );
                        }
                    }
                    Err(error) => {
                        tracing::error!(%error, "could not load private desktop origins");
                        state.profile.lock().await.unavailable = true;
                        *state.mode.lock().await = "disconnected".into();
                        let _ = state.scoped_profile_changed().await;
                        show_settings(&handle);
                        return;
                    }
                }
                let profile = state.profile.lock().await.clone();
                if profile.mode == "signed_out" {
                    *state.mode.lock().await = "signed_out".into();
                    show_settings(&handle);
                    return;
                }
                // A same-user daemon on this machine always wins: it is already
                // the user's Tailscale node, so no separate Tailscale login or
                // remote discovery is needed.
                let mut connected =
                    match connect_local_with_retry(&handle, state.clone(), session)
                        .await
                    {
                        Ok(_) => true,
                        Err(error) => {
                            tracing::info!(
                                error = %format!("{error:#}"),
                                "no local Orqella daemon for this user"
                            );
                            false
                        }
                    };
                if ensure_session_current(&state, session).is_err() {
                    return;
                }
                if !connected
                    && profile.auto_connect
                    && profile.mode == "tailnet"
                    && let Some(target) = profile.last_target.clone()
                {
                    match connect_target(&handle, &state, &target, session)
                    .await
                    {
                        Ok(_) => connected = true,
                        Err(error) => {
                            tracing::warn!(error = %format!("{error:#}"), "could not restore Tailscale Direct session");
                            let switch = state.switch.lock().await;
                            if ensure_session_current(&state, session).is_err() {
                                return;
                            }
                            if profile.hubs.iter().any(|hub| hub.id == target
                                && hub.auth == HubAuth::Paired && !hub.tailnet_node_id.is_empty()) {
                                if retry_delay(0, true, &error).is_none() {
                                    stop_auto_connect(&handle, &state).await;
                                } else {
                                    *state.mode.lock().await = "reconnecting".into();
                                    show_settings_for(&handle, &state);
                                    drop(switch);
                                    retry_selected(&handle, &state, session, &target, true).await;
                                    return;
                                }
                            }
                        }
                    }
                }
                if !connected {
                    let _switch = state.switch.lock().await;
                    if ensure_session_current(&state, session).is_err() {
                        return;
                    }
                    *state.mode.lock().await = "disconnected".into();
                    tracing::info!("no local daemon or saved hub; showing onboarding");
                    show_settings(&handle);
                }
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Orqella desktop");
    // Drain the initial Launch Services events before a fast local
    // connection can consume the launch destination. Never re-read a
    // previously delivered URL on later activations.
    #[cfg(target_os = "macos")]
    let mut launched = Some(launched);
    app.run(move |_, _event| {
        #[cfg(target_os = "macos")]
        if matches!(_event, tauri::RunEvent::MainEventsCleared)
            && let Some(sent) = launched.take()
        {
            let _ = sent.send(());
        }
    });
}

// WebView2 presents bundled documents as HTTP. Keep these main-window
// navigations out of ShellExecute without treating them as gateway origins.
#[cfg(any(windows, test))]
fn windows_bundled_page(label: &str, url: &url::Url) -> bool {
    label == "main"
        && matches!(
            url.as_str(),
            "http://tauri.localhost/"
                | "http://tauri.localhost/index.html"
                | "http://tauri.localhost/settings.html"
        )
}

fn navigation_plugin<R: tauri::Runtime>(state: Arc<AppState>) -> tauri::plugin::TauriPlugin<R> {
    tauri::plugin::Builder::new("orqella-navigation")
        .on_navigation(move |_webview, url| {
            if _webview.label() == "settings" {
                return settings_page_allowed(url);
            }
            #[cfg(windows)]
            if windows_bundled_page(_webview.label(), url) {
                return true;
            }
            #[cfg(target_os = "linux")]
            if _webview.label() == "main"
                && state
                    .navigation_origins
                    .lock()
                    .is_ok_and(|origins| origins.contains(&url.origin().ascii_serialization()))
            {
                return false;
            }
            if is_embedded_auth_frame(url) {
                return false;
            }
            if desktop_navigation_allowed(&state, url) {
                return true;
            }
            if matches!(url.scheme(), "http" | "https") {
                open_external(url.as_str());
            }
            false
        })
        .build()
}

fn create_main_window(app: &tauri::AppHandle) -> Result<()> {
    let download_handle = app.clone();
    let navigation_state = app.state::<Arc<AppState>>().inner().clone();
    let page_state = navigation_state.clone();
    let navigation_app = app.clone();
    let reduce_motion =
        cfg!(target_os = "linux") && std::env::var_os("WEBKIT_DMABUF_RENDERER_FORCE_SHM").is_some();
    let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("Orqella")
        .inner_size(1280.0, 820.0)
        .min_inner_size(880.0, 600.0)
        .initialization_script(RELOAD_SHORTCUT_SCRIPT)
        .initialization_script_for_all_frames(shell_marker_script(reduce_motion))
        .initialization_script_for_all_frames(zoom_shortcut_script())
        .on_page_load(|window, payload| {
            // Native webviews preserve zoom across navigations, but reapply it
            // so the JS-visible gesture state and the displayed scale stay in
            // step if a platform ever resets the webview.
            if matches!(payload.event(), PageLoadEvent::Started) {
                let state = window.state::<Arc<AppState>>();
                let index = state.zoom_index.load(Ordering::SeqCst);
                if index != DEFAULT_ZOOM_INDEX {
                    let _ = window.set_zoom(ZOOM_LEVELS[index]);
                }
            }
        })
        .on_download(move |_webview, event| handle_download_event(&download_handle, event))
        .on_new_window(move |url, _features| {
            handle_new_window(&navigation_app, navigation_state.as_ref(), "main", &url)
        })
        .build()?;
    // Tiling sessions have no in-window menu. Handle this in GTK so it also
    // works with focus inside a sandboxed frame or a failed document.
    #[cfg(target_os = "linux")]
    if !in_window_menu_enabled() {
        let handle = app.clone();
        window.with_webview(move |platform| {
            platform.inner().connect_key_press_event(move |_, event| {
                use gtk::gdk::{ModifierType, keys::constants::comma};
                use gtk::glib::Propagation;
                if event.keyval() == comma
                    && event.state().contains(ModifierType::CONTROL_MASK)
                    && !handle
                        .state::<Arc<AppState>>()
                        .settings_requested
                        .load(Ordering::SeqCst)
                {
                    show_settings(&handle);
                    return Propagation::Stop;
                }
                Propagation::Proceed
            });
        })?;
    }
    if let Ok(url) = window.url()
        && url.scheme() != "about"
    {
        *page_state
            .local_page_base
            .lock()
            .expect("local page base lock") = Some(url);
    }
    let handle = app.clone();
    window.on_window_event(move |event| {
        #[cfg(target_os = "linux")]
        if let tauri::WindowEvent::CloseRequested { api, .. } = event
            && native_windows_keep_launcher_alive(handle.state::<Arc<AppState>>().as_ref())
        {
            api.prevent_close();
            if let Some(home) = handle.get_webview_window("main") {
                let _ = home.hide();
            }
            return;
        }
        if matches!(event, tauri::WindowEvent::Destroyed) {
            dismiss_settings_panel(&handle);
        }
    });
    apply_test_theme(&window);
    Ok(())
}

#[cfg(target_os = "linux")]
fn acquire_native_window(state: &AppState) {
    state.app_windows.fetch_add(1, Ordering::SeqCst);
}

#[cfg(target_os = "linux")]
fn release_native_window(state: &AppState) {
    state.app_windows.fetch_sub(1, Ordering::SeqCst);
}

pub(crate) struct DesktopLocalHealthProbe;

impl LocalHealthProbe for DesktopLocalHealthProbe {
    fn verify<'a>(
        &'a self,
    ) -> crate::scoped_host::bridge::BackendFuture<'a, Result<(String, uuid::Uuid), String>> {
        Box::pin(async move {
            let token = local_bootstrap_token()
                .ok_or_else(|| "local bootstrap token is unavailable".to_owned())?;
            let base = local_hub();
            let hub = probe_hub_with_bootstrap(&base, &token)
                .await
                .map_err(|error| format!("{error:#}"))?;
            if !hub
                .platform
                .features
                .iter()
                .any(|feature| feature == "views.approvals.local.v1")
            {
                return Err("local hub does not support remembered approvals".to_owned());
            }
            let (machine, installation) =
                crate::approval_coordinator::verify_local_daemon_identity(&base, &token)
                    .await
                    .map_err(|error| error.to_string())?;
            if machine.trim().is_empty() || machine != hub.config.machine_id {
                return Err("local hub identity does not match".to_owned());
            }
            Ok((machine, installation))
        })
    }
}

async fn initialize_scoped_host(
    app: &tauri::AppHandle,
    state: &Arc<AppState>,
) -> Result<Arc<ProductionScopedHostRuntime>, ScopedHostRuntimeError> {
    let config_dir = app
        .path()
        .app_config_dir()
        .map_err(|_| ScopedHostRuntimeError::ProfilePortUnavailable)?;
    let webkit_dir = app
        .path()
        .app_local_data_dir()
        .map_err(|_| ScopedHostRuntimeError::ProfilePortUnavailable)?
        .join(WEBKIT_PROFILE_DIR_NAME);
    let profile_path = config_dir.join("profile.json");
    create_private_dir(&config_dir).map_err(|_| ScopedHostRuntimeError::ProfilePortUnavailable)?;
    let guard = {
        let mut profile = state.profile.lock().await;
        profile
            .require_loaded()
            .map_err(|_| ScopedHostRuntimeError::ProfilePortUnavailable)?;
        prepare_profile_port(&mut profile, &profile_path, &webkit_dir)
            .map_err(|_| ScopedHostRuntimeError::ProfilePortUnavailable)?
    };
    let connection = state.scoped_connection.clone();
    let owner = ScopedHostOwner::open_local(&config_dir, move || connection.snapshot()).map_err(
        |error| match error {
            crate::scoped_host::owner::ScopedHostOwnerInitError::Coordinator(error) => {
                crate::scoped_host::runtime::map_coordinator_error(error)
            }
            crate::scoped_host::owner::ScopedHostOwnerInitError::Http(_) => {
                ScopedHostRuntimeError::ListenerUnavailable
            }
        },
    )?;
    let owner = Arc::new(owner);
    let window_host = production_native_window_host(app);
    let windows = state.app_windows.clone();
    let hooks = LifecycleHooks::new(
        {
            let windows = windows.clone();
            move || {
                windows.fetch_add(1, Ordering::SeqCst);
            }
        },
        move || {
            windows.fetch_sub(1, Ordering::SeqCst);
        },
    );
    let runtime = ScopedHostRuntime::start(
        owner,
        guard,
        webkit_dir,
        state.scoped_connection.clone(),
        hooks,
        production_hidden_purge(app),
        window_host,
    )
    .await?;
    let runtime = Arc::new(runtime);
    let snapshot = state.scoped_connection.snapshot();
    let mut identity = state
        .scoped_local_identity
        .lock()
        .expect("scoped local identity")
        .clone();
    if identity.is_none()
        && snapshot.kind == ConnectionKind::Local
        && let Some(machine) = snapshot.machine.clone()
        && let Ok((verified_machine, installation)) = DesktopLocalHealthProbe.verify().await
        && verified_machine == machine
    {
        *state
            .scoped_local_identity
            .lock()
            .expect("scoped local identity") = Some((machine.clone(), installation));
        identity = Some((machine, installation));
    }
    if let Some((machine, installation)) = identity
        && snapshot.kind == ConnectionKind::Local
        && snapshot.machine.as_deref() == Some(machine.as_str())
    {
        runtime.start_local_health_monitor(
            machine,
            installation,
            Arc::new(DesktopLocalHealthProbe),
            LOCAL_HEALTH_INTERVAL,
        );
    }
    Ok(runtime)
}

#[allow(dead_code)]
async fn ensure_scoped_host(
    app: &tauri::AppHandle,
    state: &Arc<AppState>,
) -> Result<Arc<ProductionScopedHostRuntime>, ScopedHostRuntimeError> {
    let init_app = app.clone();
    let init_state = state.clone();
    state
        .scoped_host
        .ensure(move || async move { initialize_scoped_host(&init_app, &init_state).await })
        .await
}

/// Startup lazy preflight. Clean profiles leave the runtime uninitialized;
/// genuine pending combined Forget initializes once under the same slot lock
/// and runs lifecycle hidden-purge/ack/hub reconciliation before any command.
async fn preflight_scoped_runtime(
    app: &tauri::AppHandle,
    state: &Arc<AppState>,
) -> Result<bool, ScopedHostRuntimeError> {
    let app_preflight = app.clone();
    let app_init = app.clone();
    let state_init = state.clone();
    state
        .scoped_host
        .preflight_or_leave_lazy(
            move || {
                let config_dir = app_preflight
                    .path()
                    .app_config_dir()
                    .map_err(|_| ScopedHostRuntimeError::ProfilePortUnavailable)?;
                preflight_pending_forgets(&config_dir)
            },
            move || async move { initialize_scoped_host(&app_init, &state_init).await },
        )
        .await
}

#[cfg(target_os = "linux")]
fn native_windows_keep_launcher_alive(state: &AppState) -> bool {
    state.app_windows.load(Ordering::SeqCst) > 0
}

#[cfg(target_os = "linux")]
fn retire_hidden_launcher(app: &tauri::AppHandle) {
    if !native_windows_keep_launcher_alive(app.state::<Arc<AppState>>().as_ref())
        && app.get_webview_window("settings").is_none()
        && let Some(home) = app.get_webview_window("main")
        && home.is_visible().is_ok_and(|visible| !visible)
    {
        let _ = home.close();
    }
}

/// Resolve a bundled local page without relying on the remote dashboard URL.
fn local_page_url(state: &AppState, path: &str) -> Option<url::Url> {
    if let Some(base) = state
        .local_page_base
        .lock()
        .expect("local page base lock")
        .clone()
        && let Ok(url) = base.join(path)
    {
        return Some(url);
    }
    let base = if cfg!(windows) {
        "http://tauri.localhost/"
    } else {
        "tauri://localhost/"
    };
    url::Url::parse(base).ok()?.join(path).ok()
}

/// Test-only system theme override for automated light/dark screenshots.
fn apply_test_theme(window: &WebviewWindow) {
    #[cfg(debug_assertions)]
    {
        let Ok(theme) = std::env::var("ORQELLA_TEST_THEME") else {
            return;
        };
        let theme = match theme.as_str() {
            "light" => Some(tauri::Theme::Light),
            "dark" => Some(tauri::Theme::Dark),
            _ => None,
        };
        if let Some(theme) = theme {
            let _ = window.set_theme(Some(theme));
        }
    }
    #[cfg(not(debug_assertions))]
    let _ = window;
}

fn download_filename(url: &url::Url) -> String {
    let raw = url
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .filter(|name| !name.is_empty())
        .unwrap_or("download");
    let decoded = percent_encoding::percent_decode_str(raw).decode_utf8_lossy();
    let cleaned = decoded
        .chars()
        .map(|character| {
            if character.is_control()
                || matches!(
                    character,
                    '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
                )
            {
                '_'
            } else {
                character
            }
        })
        .collect::<String>();
    let cleaned = cleaned.trim_end_matches(['.', ' ']).to_string();
    if cleaned.trim_matches('.').is_empty() {
        return "download".into();
    }
    let stem = cleaned
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if reserved {
        format!("_{cleaned}")
    } else {
        cleaned
    }
}

fn unique_download_path(dir: &std::path::Path, filename: &str) -> PathBuf {
    available_download_path(dir, filename, &[])
}

fn available_download_path(
    dir: &std::path::Path,
    filename: &str,
    pending: &[DownloadRecord],
) -> PathBuf {
    let available = |path: &Path| {
        !path.exists()
            && !pending
                .iter()
                .any(|record| record.path == path && !record.finished())
    };
    let initial = dir.join(filename);
    if available(&initial) {
        return initial;
    }
    let path = std::path::Path::new(filename);
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("download");
    let extension = path.extension().and_then(|value| value.to_str());
    for index in 1..1000 {
        let name = match extension {
            Some(extension) => format!("{stem}-{index}.{extension}"),
            None => format!("{stem}-{index}"),
        };
        let candidate = dir.join(name);
        if available(&candidate) {
            return candidate;
        }
    }
    dir.join(format!("download-{}", uuid::Uuid::new_v4()))
}

fn update_download(
    app: &tauri::AppHandle,
    path: &Path,
    id: Option<&str>,
    status: &str,
    bytes: u64,
) -> bool {
    let state = app.state::<Arc<AppState>>();
    let Ok(mut downloads) = state.downloads.lock() else {
        return false;
    };
    let Some(record) = downloads
        .iter_mut()
        .rev()
        .find(|record| record.path == path && id.is_none_or(|id| id == record.id))
    else {
        return false;
    };
    if record.finished() {
        return false;
    }
    if record.status == status && record.bytes == bytes {
        return true;
    }
    record.status = status.into();
    record.bytes = bytes;
    let record = record.clone();
    drop(downloads);
    let _ = app.emit("orqella-download", record);
    true
}

fn handle_download_event(app: &tauri::AppHandle, event: DownloadEvent<'_>) -> bool {
    match event {
        DownloadEvent::Requested { url, destination } => {
            let Ok(directory) = app.path().download_dir() else {
                tracing::warn!("could not resolve downloads directory");
                return false;
            };
            if std::fs::create_dir_all(&directory).is_err() {
                tracing::warn!("could not create downloads directory");
                return false;
            }
            let filename = download_filename(&url);
            let state = app.state::<Arc<AppState>>();
            let Ok(mut downloads) = state.downloads.lock() else {
                return false;
            };
            *destination = available_download_path(&directory, &filename, &downloads);
            let record = DownloadRecord {
                id: uuid::Uuid::new_v4().to_string(),
                path: destination.clone(),
                status: "downloading".into(),
                bytes: 0,
            };
            downloads.push(record.clone());
            if downloads.len() > 100 {
                downloads.remove(0);
            }
            drop(downloads);
            let _ = app.emit("orqella-download", &record);
            let poll_app = app.clone();
            tauri::async_runtime::spawn(async move {
                // A pause in file growth is not evidence of a successful download.
                // WebKitGTK can omit Finished; a late event remains authoritative.
                for tick in 1..=1200 {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    let bytes = std::fs::metadata(&record.path)
                        .map(|metadata| metadata.len())
                        .unwrap_or(0);
                    let status = if tick == 1200 {
                        "unconfirmed"
                    } else {
                        "downloading"
                    };
                    if !update_download(&poll_app, &record.path, Some(&record.id), status, bytes) {
                        return;
                    }
                }
            });
            true
        }
        DownloadEvent::Finished {
            path: Some(path),
            success,
            ..
        } => {
            let bytes = std::fs::metadata(&path)
                .map(|metadata| metadata.len())
                .unwrap_or(0);
            let status = if success { "finished" } else { "failed" };
            update_download(app, &path, None, status, bytes);
            true
        }
        _ => true,
    }
}

/// Move the main webview through the browser-style [`ZOOM_LEVELS`] stops.
///
/// `steps` is positive to zoom in and negative to zoom out; zero restores
/// 100%. Input is handled in the page because module and app surfaces are
/// iframes, but zooming itself stays native so every frame scales together.
#[tauri::command]
fn zoom_page(
    webview: tauri::Webview,
    state: tauri::State<'_, Arc<AppState>>,
    steps: i32,
) -> Result<f64, String> {
    // The capability already scopes this command to the shell origin, but
    // re-check the navigation allowlist so an unexpected origin that matches a
    // URL pattern still cannot touch the webview.
    let url = webview.url().map_err(|error| error.to_string())?;
    let index = match webview.label() {
        "settings" if settings_page_allowed(&url) => &state.settings_zoom,
        "main" if desktop_navigation_allowed(state.inner(), &url) => &state.zoom_index,
        _ => return Err("page zoom is not available on this origin".into()),
    };
    let steps = steps.clamp(-MAX_ZOOM_MESSAGE_STEPS, MAX_ZOOM_MESSAGE_STEPS);
    let current = index.load(Ordering::SeqCst);
    let next = zoom_index_after(current, steps);
    let level = ZOOM_LEVELS[next];
    webview.set_zoom(level).map_err(|error| error.to_string())?;
    index.store(next, Ordering::SeqCst);
    tracing::debug!(steps, level, "page zoom adjusted");
    Ok(level)
}

#[tauri::command]
fn list_downloads(state: tauri::State<'_, Arc<AppState>>) -> Result<Vec<DownloadRecord>, String> {
    let downloads = state.downloads.lock().map_err(|error| error.to_string())?;
    Ok(downloads.clone())
}

fn in_window_menu_enabled() -> bool {
    #[cfg(target_os = "linux")]
    {
        let desktop = std::env::var("XDG_CURRENT_DESKTOP")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let tiling = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
            || std::env::var_os("SWAYSOCK").is_some()
            || std::env::var_os("NIRI_SOCKET").is_some()
            || desktop
                .split(':')
                .any(|value| matches!(value, "hyprland" | "sway" | "river" | "wayfire" | "niri"));
        !tiling
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

fn install_menu(app: &tauri::AppHandle) -> Result<()> {
    if !in_window_menu_enabled() {
        tracing::info!("tiling compositor detected; using Ctrl+, and the tray for Settings");
        return Ok(());
    }
    let settings = MenuItemBuilder::with_id("settings", "Settings…")
        .accelerator("CmdOrCtrl+,")
        .build(app)?;
    let recovery = MenuItemBuilder::with_id("recovery", "Shells and recovery…")
        .accelerator("CmdOrCtrl+Shift+.")
        .build(app)?;
    let quit = PredefinedMenuItem::quit(app, None)?;
    let menu = MenuBuilder::new(app)
        .items(&[&settings, &recovery, &quit])
        .build()?;
    app.set_menu(menu)?;
    app.on_menu_event(|app, event| {
        if event.id() == "settings" {
            show_settings(app);
        } else if event.id() == "recovery" {
            show_recovery(app);
        }
    });
    Ok(())
}

fn focus_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 96
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

// Accept identifiers only. Never pass a raw OS URL, path, origin, transport
// parameters or command to the webview. The chooser checks the actual hub.
fn focus_query(url: &url::Url) -> Option<String> {
    if url.scheme() != "orqella"
        || url.host_str() != Some("module")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let module = url.path().strip_prefix('/')?;
    if !focus_id(module) {
        return None;
    }
    let (mut hub, mut node) = (None, None);
    for (key, value) in url.query_pairs() {
        if !focus_id(&value) {
            return None;
        }
        match key.as_ref() {
            "hub" if hub.is_none() => hub = Some(value),
            "node" if node.is_none() => node = Some(value),
            _ => return None,
        }
    }
    Some(format!(
        "?focus={module}&focusNode={}&focusHub={}",
        node.as_deref().unwrap_or("local"),
        hub?
    ))
}

fn open_focus(app: &tauri::AppHandle, query: String) {
    let state = app.state::<Arc<AppState>>();
    let Some((origin, query)) = state.route_focus(query) else {
        return;
    };
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if !window
        .url()
        .is_ok_and(|url| same_http_origin(&url, &origin) && url.path() == "/")
    {
        return;
    }
    let origin = serde_json::json!(origin);
    if !state.focus_supported.load(Ordering::SeqCst) {
        let _ = window.eval("alert('Update this hub to open pages in Orqella Focus.')");
        return;
    }
    let query = serde_json::json!(query);
    // Recheck in the main document to close the navigation race. A running
    // desktop may have editors in this document.
    let _ = window.eval(format!(
        r#"
        if (window === top && location.origin === {origin} && location.pathname === "/" &&
            window.OrqellaClient?.client === "desktop" && window.OrqellaShell &&
            confirm("Open this page in Focus? Unsaved dashboard work may be lost.")) {{
            location.assign("/" + {query});
        }}"#
    ));
}

fn handle_deep_links(app: &tauri::AppHandle, args: &[String]) {
    for arg in args {
        if arg == "--settings" {
            show_settings(app);
            continue;
        }
        let Ok(url) = url::Url::parse(arg) else {
            continue;
        };
        if url.scheme() != "orqella" {
            continue;
        }
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.show();
            let _ = window.set_focus();
        }
        match url.host_str() {
            Some("settings") => show_settings(app),
            Some("module") => {
                if let Some(query) = focus_query(&url) {
                    open_focus(app, query);
                    return;
                }
            }
            _ => {}
        }
    }
}

fn install_tray(app: &tauri::AppHandle) -> Result<()> {
    let menu = MenuBuilder::new(app)
        .text("tray-open", "Open Orqella")
        .text("tray-settings", "Settings…")
        .text("tray-recovery", "Shells and recovery…")
        .separator()
        .text("tray-quit", "Quit")
        .build()?;
    let mut builder = TrayIconBuilder::with_id("orqella-tray")
        .tooltip("Orqella")
        .menu(&menu)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "tray-open" => {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
            }
            "tray-settings" => show_settings(app),
            "tray-recovery" => show_recovery(app),
            "tray-quit" => app.exit(0),
            _ => {}
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

fn show_recovery(app: &tauri::AppHandle) {
    let app = app.clone();
    let state = app.state::<Arc<AppState>>().inner().clone();
    let session = state.session.load(Ordering::SeqCst);
    state.settings_requested.store(false, Ordering::SeqCst);
    tauri::async_runtime::spawn(async move {
        let _switch = state.switch.lock().await;
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.show();
            let _ = window.set_focus();
        }
        if navigate_gateway(&app, &state, "__orqella/recovery", session, None)
            .await
            .is_err()
            && ensure_session_current(&state, session).is_ok()
        {
            show_settings(&app);
        }
    });
}

fn settings_page_allowed(url: &url::Url) -> bool {
    url.as_str()
        == if cfg!(windows) {
            "http://tauri.localhost/settings.html"
        } else {
            "tauri://localhost/settings.html"
        }
}

fn dismiss_settings_panel(app: &tauri::AppHandle) {
    if let Some(panel) = app.get_webview_window("settings") {
        let _ = panel.destroy();
    }
}

// A return URL cannot restore an in-memory draft or a one-visit Focus page.
// Keep the live document mounted. Only startup and recovery without a gateway
// need the connection page in the main window.
fn show_settings(app: &tauri::AppHandle) {
    if let Some(panel) = app.get_webview_window("settings") {
        let _ = panel.show();
        let _ = panel.set_focus();
        return;
    }
    let state = app.state::<Arc<AppState>>().inner().clone();
    if state
        .gateway_origin
        .lock()
        .expect("gateway origin lock")
        .is_some()
    {
        let app = app.clone();
        let session = state.session.load(Ordering::SeqCst);
        // WebView2 window creation must run outside synchronous event callbacks.
        tauri::async_runtime::spawn(async move {
            let _switch = state.switch.lock().await;
            if ensure_session_current(&state, session).is_err()
                || app.get_webview_window("main").is_none()
                || state.gateway.lock().await.is_none()
            {
                return;
            }
            if let Some(panel) = app.get_webview_window("settings") {
                let _ = panel.show();
                let _ = panel.set_focus();
                return;
            }
            let panel = WebviewWindowBuilder::new(
                &app,
                "settings",
                WebviewUrl::App("settings.html".into()),
            )
            .title("Desktop settings")
            .inner_size(780.0, 720.0)
            .min_inner_size(360.0, 360.0)
            .initialization_script(zoom_shortcut_script())
            .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
            .build();
            let panel = match panel {
                Ok(panel) => panel,
                Err(error) => {
                    tracing::warn!(%error, "could not open Desktop settings");
                    return;
                }
            };
            apply_test_theme(&panel);
            let _ = panel.set_zoom(ZOOM_LEVELS[state.settings_zoom.load(Ordering::SeqCst)]);
            let _ = panel.set_focus();
            let handle = app.clone();
            panel.on_window_event(move |event| {
                if !matches!(event, tauri::WindowEvent::Destroyed) {
                    return;
                }
                #[cfg(target_os = "linux")]
                retire_hidden_launcher(&handle);
                let handle = handle.clone();
                tauri::async_runtime::spawn(async move {
                    let state = handle.state::<Arc<AppState>>();
                    let _switch = state.switch.lock().await;
                    // The user may close the panel after an unsuccessful switch.
                    if state.gateway.lock().await.is_none()
                        && handle.get_webview_window("settings").is_none()
                    {
                        show_settings_for(&handle, state.inner());
                    }
                });
            });
        });
        return;
    }
    state.settings_requested.store(true, Ordering::SeqCst);
    show_settings_for(app, &state);
}

fn show_settings_for(app: &tauri::AppHandle, state: &Arc<AppState>) {
    dismiss_settings_panel(app);
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let Some(page) = local_page_url(state, "settings.html") else {
        tracing::warn!("local page base is unavailable");
        state.settings_requested.store(false, Ordering::SeqCst);
        return;
    };
    if window.url().is_ok_and(|current| current == page) {
        let _ = window.show();
        let _ = window.set_focus();
        return;
    }
    if let Err(error) = window.navigate(page) {
        tracing::warn!(%error, "could not show settings page");
        state.settings_requested.store(false, Ordering::SeqCst);
    }
    let _ = window.show();
    let _ = window.set_focus();
}

#[tauri::command]
async fn close_settings(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<(), String> {
    if webview.label() == "settings" {
        dismiss_settings_panel(&app);
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.set_focus();
        }
        return Ok(());
    }
    close_settings_inner(&app, state.inner())
        .await
        .map_err(|error| error.to_string())
}

async fn close_settings_inner(app: &tauri::AppHandle, state: &Arc<AppState>) -> Result<()> {
    let session = state.session.load(Ordering::SeqCst);
    let _switch = state.switch.lock().await;
    ensure_session_current(state, session)?;
    if state.gateway.lock().await.is_some() {
        state.settings_requested.store(false, Ordering::SeqCst);
        navigate_gateway(app, state, "", session, None).await?;
        return Ok(());
    }
    // No dashboard is available. Keep the local page visible; the close
    // control is hidden in this state.
    Ok(())
}

#[derive(Clone, Serialize)]
struct DownloadRecord {
    id: String,
    #[serde(skip)]
    path: PathBuf,
    status: String,
    bytes: u64,
}

impl DownloadRecord {
    fn finished(&self) -> bool {
        matches!(self.status.as_str(), "finished" | "failed")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Profile {
    #[serde(skip)]
    unavailable: bool,
    /// Stable identity for this desktop installation when pairing with hubs.
    #[serde(default)]
    machine_id: String,
    #[serde(default = "default_shell_port")]
    shell_port: u16,
    /// Stable loopback shell port per hub profile. A distinct origin per hub
    /// keeps cookies, localStorage, and service workers isolated when the user
    /// switches machines.
    #[serde(default)]
    shell_ports: BTreeMap<String, u16>,
    #[serde(default)]
    retired_ports: BTreeSet<u16>,
    /// Peer app cookies are host-scoped, independently of the gateway port.
    #[serde(default)]
    namespaces: BTreeMap<String, u8>,
    #[serde(default)]
    retired_namespaces: BTreeSet<u8>,
    #[serde(default)]
    retired_app_ips: BTreeSet<u8>,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    last_target: Option<String>,
    #[serde(default)]
    last_target_name: Option<String>,
    #[serde(default)]
    auto_connect: bool,
    #[serde(default)]
    hubs: Vec<SavedHub>,
    /// Stable app-origin leases keyed by hub/profile, mount, and canonical host.
    #[serde(default)]
    app_origins: BTreeMap<String, AppOriginLease>,
    /// Hub profile -> node|mount|canonical host -> permanent dynamic slot.
    #[serde(default)]
    peer_app_origins: BTreeMap<String, BTreeMap<String, AppOriginLease>>,
    /// Dedicated native scoped-host listener port. Stable port preserves the
    /// trusted origin's WebKit IndexedDB recovery store across restarts.
    #[serde(default)]
    scoped_host_port: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AppOriginLease {
    /// Static 127.0.1.x or dynamic 127.<namespace>.x.2. On macOS the slot
    /// is part of the dynamic hostname; the port is persisted separately.
    ip: u8,
    /// Only pre-existing static assignments may use 127.0.0.x. Some other
    /// addresses in that pool formerly hosted unrecorded dynamic apps.
    #[serde(default)]
    private_pool: bool,
    /// Preferred local port on macOS.
    #[serde(default)]
    port: Option<u16>,
}

impl AppOriginLease {
    fn static_address(&self) -> IpAddr {
        IpAddr::from([127, 0, u8::from(self.private_pool), self.ip])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
enum HubAuth {
    /// A pairing-code token unlocks a privileged native session.
    #[default]
    Paired,
    /// Discovered over Tailscale; the hub authorizes the Serve identity.
    Tailscale,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedHub {
    id: String,
    name: String,
    #[serde(default)]
    last_connected_at: String,
    #[serde(default)]
    machine_id: String,
    #[serde(default)]
    tailnet_url: String,
    #[serde(default)]
    tailnet_node_id: String,
    /// Fallback when the OS keychain is unavailable; the profile file is 0600.
    #[serde(default)]
    tailnet_token: String,
    #[serde(default)]
    auth: HubAuth,
}

impl SavedHub {
    fn remote_session(
        &self,
        probe_cookie: String,
        app: &tauri::AppHandle,
        state: &Arc<AppState>,
        session: u64,
    ) -> orqella_desktop_gateway::RemoteSession {
        use orqella_desktop_gateway::{NativeProof, RemoteSession};
        let paired_proof: Option<NativeProof> = if self.auth == HubAuth::Paired {
            let saved = self.clone();
            Some(Arc::new(move || {
                let saved = saved.clone();
                Box::pin(async move {
                    saved.verify_current_address().await?;
                    let code = saved
                        .native_code(&saved.token())
                        .await?
                        .context("missing paired proof")?;
                    saved.verify_current_address().await?;
                    Ok(code)
                })
            }))
        } else {
            None
        };
        let app = app.clone();
        let state = Arc::downgrade(state);
        let target = self.id.clone();
        RemoteSession {
            probe_cookie,
            paired_proof,
            confirmation: Arc::new(move |required| {
                let app = app.clone();
                let state = state.clone();
                let target = target.clone();
                Box::pin(async move {
                    let Some(state) = state.upgrade() else {
                        return Ok(());
                    };
                    let mut profile = state.profile.lock().await;
                    if ensure_session_current(&state, session).is_ok()
                        && profile.last_target.as_ref() == Some(&target)
                    {
                        profile.set_confirmation(required);
                        save_profile(&app, &profile)?;
                    }
                    Ok(())
                })
            }),
        }
    }

    fn keychain_id(&self) -> &str {
        // New pairings have a per-binding key. A replacement claiming the
        // same machine ID must not replace the original device's credential.
        if self.id.starts_with("paired-node-") {
            &self.id
        } else {
            &self.machine_id
        }
    }

    fn verified_url(&self, peers: &[SystemTailnetPeer]) -> Result<String> {
        if self.tailnet_node_id.trim().is_empty() {
            match self.auth {
                HubAuth::Paired => anyhow::bail!("No verified node ID. Pair this hub again."),
                HubAuth::Tailscale => {
                    anyhow::bail!("No verified node ID. Discover this hub again.")
                }
            }
        }
        Ok(verified_hub(peers, &self.tailnet_url, Some(&self.tailnet_node_id))?.url)
    }

    async fn verify_current_address(&self) -> Result<()> {
        if self.verified_url(&current_peers().await)? != self.tailnet_url {
            anyhow::bail!("The hub address changed. Reconnect to use the verified address.");
        }
        Ok(())
    }

    fn token(&self) -> String {
        if self.auth == HubAuth::Tailscale {
            String::new()
        } else if !self.tailnet_token.trim().is_empty() {
            self.tailnet_token.clone()
        } else {
            load_tailnet_token(self.keychain_id()).unwrap_or_default()
        }
    }

    /// Each consumer (probe or WebView) needs its own single-use code.
    async fn native_code(&self, token: &str) -> Result<Option<String>> {
        if self.auth == HubAuth::Tailscale {
            return Ok(None);
        }
        if token.trim().is_empty() {
            anyhow::bail!("this paired machine has no saved token; pair it again");
        }
        let hub = TailnetHub {
            machine_id: self.machine_id.clone(),
            name: self.name.clone(),
            base_url: self.tailnet_url.clone(),
            token: token.to_owned(),
            tailnet_node_id: self.tailnet_node_id.clone(),
        };
        let native = native_unlock_code(&hub)
            .await
            .context("request a native unlock code")?;
        if native.code.trim().is_empty() {
            anyhow::bail!("hub returned an empty native unlock code");
        }
        Ok(Some(native.code))
    }
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            unavailable: false,
            machine_id: uuid::Uuid::new_v4().to_string(),
            shell_port: default_shell_port(),
            shell_ports: BTreeMap::new(),
            retired_ports: BTreeSet::new(),
            namespaces: BTreeMap::new(),
            retired_namespaces: BTreeSet::new(),
            retired_app_ips: BTreeSet::new(),
            mode: "local".into(),
            last_target: None,
            last_target_name: None,
            auto_connect: false,
            hubs: Vec::new(),
            app_origins: BTreeMap::new(),
            peer_app_origins: BTreeMap::new(),
            scoped_host_port: None,
        }
    }
}

fn retire_duplicates<T: Copy + Ord>(values: impl Iterator<Item = T>, retired: &mut BTreeSet<T>) {
    let mut seen = BTreeSet::new();
    for value in values {
        if !seen.insert(value) {
            retired.insert(value);
        }
    }
}

impl Profile {
    fn set_confirmation(&mut self, required: bool) {
        self.mode = if required { "signed_out" } else { "tailnet" }.into();
        self.auto_connect = !required;
    }

    fn require_loaded(&self) -> Result<()> {
        if self.unavailable {
            anyhow::bail!(
                "Cannot read the Desktop profile. Check profile.json and its permissions, then restart Desktop."
            );
        }
        Ok(())
    }

    /// A shared origin has no trustworthy owner. Never assign it to the
    /// first hub to reconnect, even if the other profile has been removed.
    fn isolate_origins(&mut self) {
        self.shell_ports
            .entry("local".into())
            .or_insert(self.shell_port);
        for key in self.shell_ports.keys().filter(|key| *key != "local") {
            // Older clients used this hash directly, without collision detection.
            self.namespaces
                .entry(key.clone())
                .or_insert_with(|| profile_origin_namespace(key));
        }
        retire_duplicates(self.shell_ports.values().copied(), &mut self.retired_ports);
        retire_duplicates(
            self.namespaces.values().copied(),
            &mut self.retired_namespaces,
        );
        retire_duplicates(
            self.app_origins.values().map(|lease| lease.ip),
            &mut self.retired_app_ips,
        );
        self.shell_ports
            .retain(|_, port| !self.retired_ports.contains(port));
        self.namespaces
            .retain(|_, ns| *ns != 0 && !self.retired_namespaces.contains(ns));
        self.app_origins.retain(|_, lease| {
            (2..=254).contains(&lease.ip) && !self.retired_app_ips.contains(&lease.ip)
        });
    }

    fn namespace(&mut self, key: &str) -> Result<u8> {
        if key == "local" {
            return Ok(0);
        }
        if let Some(&ns) = self.namespaces.get(key) {
            return Ok(ns);
        }
        let ns = std::iter::once(profile_origin_namespace(key))
            .chain(1..=254)
            .find(|n| {
                !self.retired_namespaces.contains(n) && !self.namespaces.values().any(|v| v == n)
            })
            .context("No isolated Desktop app origin is available")?;
        self.namespaces.insert(key.into(), ns);
        Ok(ns)
    }

    fn reserve_peer_app(
        &mut self,
        hub: &str,
        owner: String,
        port: Option<u16>,
    ) -> Result<AppOriginLease> {
        self.require_loaded()?;
        let pool = self.peer_app_origins.entry(hub.to_owned()).or_default();
        let mut used = BTreeSet::new();
        for lease in pool.values() {
            if !(2..=254).contains(&lease.ip) || !used.insert(lease.ip) {
                anyhow::bail!(
                    "Conflicting Desktop app origins. Check profile.json before reopening apps."
                );
            }
        }
        if let Some(lease) = pool.get_mut(&owner) {
            if port.is_some() {
                lease.port = port;
            }
            return Ok(lease.clone());
        }
        let ip = (2..=254)
            .find(|slot| !used.contains(slot))
            .context("All 253 private app addresses on this hub are reserved")?;
        let lease = AppOriginLease {
            ip,
            port,
            private_pool: true,
        };
        pool.insert(owner, lease.clone());
        Ok(lease)
    }

    fn gateway_ports(&self, key: &str) -> Vec<u16> {
        let preferred = self
            .shell_ports
            .get(key)
            .copied()
            .unwrap_or_else(|| {
                if key == "local" {
                    self.shell_port
                } else {
                    self.shell_port.saturating_add(1000)
                }
            })
            .max(1024);
        (preferred..=u16::MAX)
            .chain(1024..preferred)
            .filter(|port| {
                !self.retired_ports.contains(port)
                    && self.scoped_host_port != Some(*port)
                    && !self
                        .shell_ports
                        .iter()
                        .any(|(owner, used)| owner != key && port == used)
            })
            .take(20)
            .collect()
    }

    fn remember_port(&mut self, key: &str, port: u16) {
        if let Some(old) = self.shell_ports.insert(key.into(), port)
            && old != port
        {
            self.retired_ports.insert(old);
        }
        if key == "local" {
            self.shell_port = port;
        }
    }
}

fn chrono_like_now() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs().to_string())
        .unwrap_or_default()
}

fn default_shell_port() -> u16 {
    SHELL_PORT
}

fn profile_path(app: &tauri::AppHandle) -> Result<PathBuf> {
    let dir = app
        .path()
        .app_config_dir()
        .context("resolve desktop config directory")?;
    create_private_dir(&dir)?;
    Ok(dir.join("profile.json"))
}

/// Drop saved hubs that no longer carry a Tailscale Serve URL and prune the
/// profile state that belonged to the removed Link transport. Profiles from
/// that transport had no tailnet URL, so their hubs do not survive.
fn retain_tailnet_hubs(profile: &mut Profile) -> bool {
    let before_hubs = profile.hubs.len();
    profile
        .hubs
        .retain(|hub| !hub.tailnet_url.trim().is_empty());
    let hub_ids = profile
        .hubs
        .iter()
        .map(|hub| hub.id.clone())
        .collect::<BTreeSet<_>>();
    let before_ports = profile.shell_ports.len();
    profile.shell_ports.retain(|key, port| {
        let keep = key == "local" || hub_ids.contains(key);
        if !keep {
            profile.retired_ports.insert(*port);
        }
        keep
    });
    let before_origins = profile.app_origins.len();
    let before_namespaces = profile.namespaces.len();
    profile.namespaces.retain(|key, ns| {
        if hub_ids.contains(key) {
            return true;
        }
        profile.retired_namespaces.insert(*ns);
        false
    });
    profile.app_origins.retain(|key, lease| {
        let keep = key
            .split('|')
            .next()
            .is_some_and(|profile_key| profile_key == "local" || hub_ids.contains(profile_key));
        if !keep {
            profile.retired_app_ips.insert(lease.ip);
        }
        keep
    });
    let mut changed = profile.hubs.len() != before_hubs
        || profile.namespaces.len() != before_namespaces
        || profile.shell_ports.len() != before_ports
        || profile.app_origins.len() != before_origins;
    if profile.mode == "remote" {
        profile.mode = "local".into();
        changed = true;
    }
    if profile
        .last_target
        .as_ref()
        .is_some_and(|target| !hub_ids.contains(target))
    {
        profile.last_target = None;
        profile.last_target_name = None;
        changed = true;
    }
    changed
}

fn load_profile(app: &tauri::AppHandle) -> Result<Profile> {
    let path = profile_path(app)?;
    if !path.try_exists()? {
        return Ok(Profile::default());
    }
    let _ = set_private_file(&path);
    let value = std::fs::read_to_string(path)?;
    let mut profile: Profile = serde_json::from_str(&value)?;
    let mut changed = false;
    if profile.machine_id.trim().is_empty() {
        profile.machine_id = uuid::Uuid::new_v4().to_string();
        changed = true;
    }
    profile.isolate_origins();
    changed |= retain_tailnet_hubs(&mut profile);
    if changed {
        save_profile(app, &profile)?;
    }
    Ok(profile)
}

fn save_profile(app: &tauri::AppHandle, profile: &Profile) -> Result<()> {
    profile.require_loaded()?;
    let path = profile_path(app)?;
    let tmp = path.with_extension(format!("tmp.{}", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        write_private_file(&tmp, &serde_json::to_vec_pretty(profile)?)?;
        std::fs::File::options()
            .write(true)
            .open(&tmp)?
            .sync_all()?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

#[derive(Debug, Serialize)]
struct StatusPayload {
    mode: String,
    shell_url: Option<String>,
    /// A retired gateway can still have a visible draft in its paused page.
    has_dashboard: bool,
}

#[tauri::command]
async fn desktop_status(state: tauri::State<'_, Arc<AppState>>) -> Result<StatusPayload, String> {
    state
        .profile
        .lock()
        .await
        .require_loaded()
        .map_err(|e| e.to_string())?;
    let mode = state.mode.lock().await.clone();
    let gateway = state.gateway.lock().await;
    let shell_url = gateway
        .as_ref()
        .filter(|gateway| !gateway.retired())
        .map(|gateway| gateway.base_url.clone());
    Ok(StatusPayload {
        mode,
        shell_url,
        has_dashboard: gateway.is_some(),
    })
}

#[tauri::command]
async fn connect_local(
    app: tauri::AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<StatusPayload, String> {
    let reconnect = *state.mode.lock().await == "local";
    let session = if reconnect {
        // End the old session but keep the identity check on every retry.
        let session = state.select(false);
        let _switch = state.switch.lock().await;
        ensure_session_current(&state, session).map_err(|error| error.to_string())?;
        state
            .scoped_publish_unavailable(ConnectionKind::Disconnected, None)
            .await;
        retire_live_page(&app, &state)?;
        stop_gateway(&state).await;
        session
    } else {
        leave_selection(&app, &state, false).await?
    };
    connect_local_inner(&app, state.inner().clone(), session)
        .await
        .map_err(|error| error.to_string())
}

fn desktop_name() -> String {
    hostname::get()
        .ok()
        .and_then(|name| name.into_string().ok())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "Orqella Desktop".into())
}

#[tauri::command]
async fn pair_tailnet_machine(
    app: tauri::AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    url: String,
    code: String,
) -> Result<SavedHubPayload, String> {
    let machine_id = {
        let profile = state.profile.lock().await;
        profile.require_loaded().map_err(|e| e.to_string())?;
        profile.machine_id.clone()
    };
    if machine_id.trim().is_empty() {
        return Err("this desktop has no pairing identity; reopen Settings and retry".into());
    }
    let expected = verified_hub(&current_peers().await, &url, None).map_err(|e| e.to_string())?;
    let hub = pair_tailnet(&expected.url, &code, &machine_id, &desktop_name())
        .await
        .map_err(|error| error.to_string())?;
    if hub.tailnet_node_id != expected.node_id
        || hub.machine_id.trim().is_empty()
        || hub.token.trim().is_empty()
        || !verified_hub(
            &current_peers().await,
            &expected.url,
            Some(&expected.node_id),
        )
        .is_ok_and(|now| now.url == expected.url)
    {
        return Err(
            "Could not verify the paired Tailscale device. Check the address and pair again."
                .into(),
        );
    }
    let payload = {
        let mut profile = state.profile.lock().await;
        let existing = profile.hubs.iter().position(|saved| {
            saved.auth == HubAuth::Paired
                && saved.machine_id == hub.machine_id
                && saved.tailnet_node_id == hub.tailnet_node_id
        });
        let mut saved = SavedHub {
            id: existing
                .map(|i| profile.hubs[i].id.clone())
                .unwrap_or_else(|| format!("paired-node-{}", uuid::Uuid::new_v4())),
            name: hub.name,
            last_connected_at: String::new(),
            machine_id: hub.machine_id,
            tailnet_url: hub.base_url,
            tailnet_node_id: hub.tailnet_node_id,
            tailnet_token: String::new(),
            auth: HubAuth::Paired,
        };
        if !save_tailnet_token(saved.keychain_id(), &hub.token) {
            saved.tailnet_token = hub.token;
        }
        if let Some(i) = existing {
            profile.hubs[i] = saved.clone();
        } else {
            profile.hubs.retain(|old| {
                !(old.auth == HubAuth::Paired
                    && old.machine_id == saved.machine_id
                    && old.tailnet_node_id.is_empty())
            });
            profile.hubs.push(saved.clone());
        }
        if let Err(error) = save_profile(&app, &profile) {
            return Err(format!("could not save the paired machine: {error}"));
        }
        SavedHubPayload {
            id: saved.id.clone(),
            name: saved.name.clone(),
            last_connected_at: saved.last_connected_at.clone(),
            machine_id: saved.machine_id.clone(),
            tailnet_url: saved.tailnet_url.clone(),
            tailnet_node_id: saved.tailnet_node_id.clone(),
            has_tailnet_token: !saved.token().is_empty(),
            auth: saved.auth,
        }
    };
    Ok(payload)
}

#[tauri::command]
async fn connect_tailnet_machine(
    app: tauri::AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    target_id: String,
) -> Result<StatusPayload, String> {
    let session = leave_selection(&app, &state, false).await?;
    connect_target(&app, &state, &target_id, session)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn connect_tailnet_hub(
    app: tauri::AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    url: String,
    node_id: String,
    name: Option<String>,
) -> Result<StatusPayload, String> {
    let session = leave_selection(&app, &state, false).await?;
    connect_tailnet_hub_inner(&app, state.inner().clone(), url, node_id, name, session)
        .await
        .map_err(|error| error.to_string())
}

#[derive(Debug, Serialize)]
struct TailnetHubPayload {
    node_id: String,
    name: String,
    url: String,
}

#[derive(Debug, Serialize)]
struct TailnetProbePayload {
    /// `local_daemon` when the local hub's Tailscale connection is used;
    /// `system` when this machine's Tailscale client is the only source.
    source: String,
    installed: bool,
    running: bool,
    needs_login: bool,
    backend_state: String,
    login_name: String,
    tailnet: String,
    auth_url: Option<String>,
    hubs: Vec<TailnetHubPayload>,
    error: Option<String>,
}

fn tailnet_hub_payloads(hubs: Vec<DiscoveredHub>) -> Vec<TailnetHubPayload> {
    hubs.into_iter()
        .map(|hub| TailnetHubPayload {
            node_id: hub.node_id,
            name: hub.name,
            url: hub.url,
        })
        .collect()
}

fn local_tailnet_probe_payload(
    status: DaemonTailnetStatus,
    hubs: Vec<DiscoveredHub>,
) -> TailnetProbePayload {
    TailnetProbePayload {
        source: "local_daemon".into(),
        installed: true,
        running: status.running,
        needs_login: false,
        backend_state: if status.running {
            "Running".into()
        } else {
            "Stopped".into()
        },
        login_name: status.login_name,
        tailnet: status.tailnet,
        auth_url: None,
        hubs: tailnet_hub_payloads(hubs),
        error: status.error,
    }
}

fn system_tailnet_probe_payload(
    status: orqella_desktop_transport::SystemTailnetStatus,
    hubs: Vec<DiscoveredHub>,
) -> TailnetProbePayload {
    TailnetProbePayload {
        source: "system".into(),
        installed: status.installed,
        running: status.running,
        needs_login: status.needs_login,
        backend_state: status.backend_state,
        login_name: status.login_name,
        tailnet: status.tailnet,
        auth_url: status.auth_url,
        hubs: tailnet_hub_payloads(hubs),
        error: status.error,
    }
}

/// Read the local daemon's Tailscale status with this user's bootstrap token.
/// A success also proves the daemon belongs to the current user.
async fn local_daemon_tailnet_status() -> Option<DaemonTailnetStatus> {
    let token = local_bootstrap_token()?;
    local_tailnet_status(&local_hub(), &token).await.ok()
}

fn daemon_peers(status: &DaemonTailnetStatus) -> Vec<SystemTailnetPeer> {
    status
        .peers
        .iter()
        .map(|peer| SystemTailnetPeer {
            hybrid_handshake: peer.hybrid_handshake,
            node_id: peer.node_id.clone(),
            hostname: peer.hostname.clone(),
            dns_name: peer.dns_name.clone(),
            online: peer.online,
        })
        .collect()
}

async fn current_peers() -> Vec<SystemTailnetPeer> {
    if let Some(status) = local_daemon_tailnet_status().await
        && status.enabled
    {
        return if status.running {
            daemon_peers(&status)
        } else {
            Vec::new()
        };
    }
    let status = probe_system_tailnet().await;
    if status.running {
        status.peers
    } else {
        Vec::new()
    }
}

async fn tailnet_probe_payload() -> TailnetProbePayload {
    if let Some(status) = local_daemon_tailnet_status().await
        && status.running
    {
        return local_tailnet_probe_payload(status, Vec::new());
    }
    system_tailnet_probe_payload(probe_system_tailnet().await, Vec::new())
}

#[tauri::command]
async fn tailnet_probe() -> Result<TailnetProbePayload, String> {
    Ok(tailnet_probe_payload().await)
}

#[tauri::command]
async fn tailnet_discover() -> Result<TailnetProbePayload, String> {
    // Prefer the local daemon: it is already the user's Tailscale node, so no
    // separate Tailscale login is needed. Fall back to the system client only
    // when this machine has no daemon.
    if let Some(status) = local_daemon_tailnet_status().await
        && status.running
    {
        let peers = daemon_peers(&status);
        let hubs = probe_hub_candidates(&peers, DEFAULT_SERVE_PORT).await;
        return Ok(local_tailnet_probe_payload(status, hubs));
    }
    let (status, hubs) = discover_tailnet_hubs().await;
    Ok(system_tailnet_probe_payload(status, hubs))
}

#[tauri::command]
async fn tailnet_open_login() -> Result<(), String> {
    // A same-user daemon already owns the machine's Tailscale connection.
    if local_daemon_tailnet_status()
        .await
        .is_some_and(|status| status.running)
    {
        return Ok(());
    }
    let status = probe_system_tailnet().await;
    if !status.installed {
        open_external("https://tailscale.com/download");
        return Ok(());
    }
    if let Some(url) = status
        .auth_url
        .as_deref()
        .filter(|url| !url.trim().is_empty())
    {
        open_external(url);
        return Ok(());
    }
    if status.running {
        return Ok(());
    }
    open_tailscale_app().map_err(|error| format!("{error:#}"))
}

fn open_tailscale_app() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .args(["-a", "Tailscale"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .context("open the Tailscale app")?;
        return Ok(());
    }
    #[cfg(target_os = "windows")]
    {
        for key in ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"] {
            let Some(directory) = std::env::var_os(key) else {
                continue;
            };
            let path = PathBuf::from(directory)
                .join("Tailscale")
                .join("tailscale-ipn.exe");
            if path.exists() {
                std::process::Command::new(path)
                    .spawn()
                    .context("open the Tailscale app")?;
                return Ok(());
            }
        }
        anyhow::bail!("open the Tailscale app and sign in, then try again");
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        anyhow::bail!("open the Tailscale app or run `tailscale up`, then try again");
    }
}

#[tauri::command]
async fn disconnect_session(
    app: tauri::AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<StatusPayload, String> {
    leave_selection(&app, &state, true).await?;
    Ok(StatusPayload {
        mode: "disconnected".into(),
        has_dashboard: false,
        shell_url: None,
    })
}

// Only called after the user explicitly confirmed leaving. Retire the old
// document before reusing its gateway. The panel keeps any connection error.
fn retire_live_page(app: &tauri::AppHandle, state: &AppState) -> Result<(), String> {
    if state
        .gateway_origin
        .lock()
        .expect("gateway origin lock")
        .is_some()
    {
        let page = local_page_url(state, "index.html").ok_or("missing startup page")?;
        app.get_webview_window("main")
            .ok_or("missing dashboard")?
            .navigate(page)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Cancel probes before waiting for an in-flight gateway replacement. A
/// failed switch leaves no previous target eligible for automatic startup.
async fn leave_selection(
    app: &tauri::AppHandle,
    state: &Arc<AppState>,
    stay_in_settings: bool,
) -> Result<u64, String> {
    let session = state.select(stay_in_settings);
    let _switch = state.switch.lock().await;
    ensure_session_current(state, session).map_err(|e| e.to_string())?;
    state
        .scoped_publish_unavailable(ConnectionKind::Disconnected, None)
        .await;
    retire_live_page(app, state)?;
    stop_gateway(state).await;
    *state.local_machine.lock().await = None;
    *state.mode.lock().await = "disconnected".into();
    let mut profile = state.profile.lock().await;
    profile.require_loaded().map_err(|e| e.to_string())?;
    profile.mode = "disconnected".into();
    profile.auto_connect = false;
    save_profile(app, &profile).map_err(|e| format!("could not save disconnected profile: {e}"))?;
    if stay_in_settings {
        show_settings_for(app, state);
    }
    Ok(session)
}

#[derive(Debug, Serialize)]
struct Diagnostics {
    app_version: String,
    platform: String,
    mode: String,
    shell_url: Option<String>,
    hub_version: Option<String>,
    webview: Option<String>,
    log_file: Option<String>,
}

#[derive(Debug, Serialize)]
struct SavedHubPayload {
    id: String,
    name: String,
    last_connected_at: String,
    machine_id: String,
    tailnet_url: String,
    tailnet_node_id: String,
    has_tailnet_token: bool,
    auth: HubAuth,
}

#[tauri::command]
async fn saved_hubs(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<SavedHubPayload>, String> {
    let profile = state.profile.lock().await;
    Ok(profile
        .hubs
        .iter()
        .map(|hub| SavedHubPayload {
            id: hub.id.clone(),
            name: hub.name.clone(),
            last_connected_at: hub.last_connected_at.clone(),
            machine_id: hub.machine_id.clone(),
            tailnet_url: hub.tailnet_url.clone(),
            tailnet_node_id: hub.tailnet_node_id.clone(),
            has_tailnet_token: !hub.token().is_empty(),
            auth: hub.auth,
        })
        .collect())
}

#[derive(Debug, Serialize)]
struct UpdateInfo {
    version: String,
    notes: Option<String>,
    published: Option<String>,
}

#[derive(Clone, Serialize)]
struct UpdateProgress {
    downloaded: u64,
    total: Option<u64>,
}

#[tauri::command]
fn updater_configured() -> bool {
    option_env!("ORQELLA_DESKTOP_UPDATER").is_some()
}

// Public installer downloads redirect to GitHub. Do not change the global
// hybrid-only provider used for authenticated hub sessions.
fn distribution_updater(app: &tauri::AppHandle) -> Result<tauri_plugin_updater::Updater, String> {
    use rustls_platform_verifier::BuilderVerifierExt;
    use tauri_plugin_updater::UpdaterExt;
    let tls = rustls::ClientConfig::builder_with_provider(
        rustls::crypto::aws_lc_rs::default_provider().into(),
    )
    .with_protocol_versions(&[&rustls::version::TLS13])
    .and_then(|builder| builder.with_platform_verifier())
    .map_err(|error| error.to_string())?
    .with_no_client_auth();
    app.updater_builder()
        .configure_client(move |client| {
            client
                .https_only(true)
                .tls_backend_preconfigured(tls.clone())
        })
        .build()
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn check_updates(app: tauri::AppHandle) -> Result<Option<UpdateInfo>, String> {
    if option_env!("ORQELLA_DESKTOP_UPDATER").is_none() {
        return Err(
            "Release updates are not configured in this preview build. See docs/UPDATES.md.".into(),
        );
    }
    let updater = distribution_updater(&app)?;
    let update = updater.check().await.map_err(|error| error.to_string())?;
    Ok(update.map(|update| UpdateInfo {
        version: update.version,
        notes: update.body,
        published: update.date.map(|date| date.to_string()),
    }))
}

#[tauri::command]
async fn install_update(app: tauri::AppHandle) -> Result<Option<String>, String> {
    if option_env!("ORQELLA_DESKTOP_UPDATER").is_none() {
        return Err(
            "Release updates are not configured in this preview build. See docs/UPDATES.md.".into(),
        );
    }
    let updater = distribution_updater(&app)?;
    let Some(update) = updater.check().await.map_err(|error| error.to_string())? else {
        return Ok(None);
    };
    let version = update.version.clone();
    let progress_handle = app.clone();
    let mut downloaded = 0u64;
    update
        .download_and_install(
            move |chunk, total| {
                downloaded += chunk as u64;
                let _ = progress_handle.emit(
                    "orqella-update-progress",
                    UpdateProgress { downloaded, total },
                );
            },
            || {},
        )
        .await
        .map_err(|error| format!("{error:#}"))?;
    let _ = app.emit("orqella-update-installed", &version);
    app.restart();
}

async fn hub_version(state: &AppState) -> Option<String> {
    let base_url = state
        .gateway
        .lock()
        .await
        .as_ref()
        .map(|gateway| gateway.base_url.clone())?;
    let client = reqwest::Client::builder()
        .tls_certs_only([])
        .timeout(Duration::from_secs(2))
        .no_proxy()
        .build()
        .ok()?;
    let value = client
        .get(format!("{base_url}api/v1/info"))
        .send()
        .await
        .ok()?
        .json::<serde_json::Value>()
        .await
        .ok()?;
    value
        .get("version")
        .and_then(|version| version.as_str())
        .map(str::to_string)
}

async fn collect_diagnostics(state: &AppState, webview: Option<String>) -> Diagnostics {
    let shell_url = state
        .gateway
        .lock()
        .await
        .as_ref()
        .map(|gateway| gateway.base_url.clone());
    Diagnostics {
        app_version: env!("CARGO_PKG_VERSION").into(),
        platform: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        mode: state.mode.lock().await.clone(),
        shell_url,
        hub_version: hub_version(state).await,
        webview,
        log_file: Some(log_dir().join(LOG_FILE_NAME).to_string_lossy().into_owned()),
    }
}

#[tauri::command]
async fn diagnostics(
    state: tauri::State<'_, Arc<AppState>>,
    webview: Option<String>,
) -> Result<Diagnostics, String> {
    Ok(collect_diagnostics(&state, webview).await)
}

#[tauri::command]
async fn export_diagnostics(
    app: tauri::AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    webview: Option<String>,
) -> Result<String, String> {
    let diagnostics = collect_diagnostics(&state, webview).await;
    let logs = read_recent_logs(5000);
    let path = diagnostics_export_path(&app).map_err(|error| format!("{error:#}"))?;
    write_diagnostics_bundle(&path, &diagnostics, &logs).map_err(|error| format!("{error:#}"))?;
    tracing::info!(
        bytes = diagnostics_bundle(&diagnostics, &logs).len(),
        "diagnostics exported"
    );
    Ok(path.to_string_lossy().into_owned())
}

#[tauri::command]
async fn test_notification(app: tauri::AppHandle) -> Result<(), String> {
    use tauri_plugin_notification::NotificationExt;
    app.notification()
        .builder()
        .title("Orqella")
        .body("Desktop notifications are working.")
        .show()
        .map_err(|error| error.to_string())
}

fn ensure_session_current(state: &AppState, session: u64) -> Result<()> {
    if state.session.load(Ordering::SeqCst) != session {
        anyhow::bail!("connection attempt was cancelled");
    }
    Ok(())
}

/// Probe the local daemon and prove it belongs to this user by exchanging
/// this user's bootstrap token. A daemon run by another account on the same
/// machine is not auto-connected.
async fn probe_local_hub() -> Result<(HubInfo, String)> {
    let token = local_bootstrap_token().context(
        "No local service found for this user. Standalone Desktop needs Orqella Core. Install the combined package or check `orqella service status` if Core is already installed.",
    )?;
    let hub = probe_hub_with_bootstrap(&local_hub(), &token).await?;
    Ok((hub, token))
}

async fn probe_hub_with_bootstrap(base: &str, token: &str) -> Result<HubInfo> {
    let client = reqwest::Client::builder()
        .tls_certs_only([])
        .timeout(Duration::from_secs(4))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()?;
    let base = base.trim_end_matches('/');
    let response = client
        .get(format!("{base}/api/v1/info"))
        .header("x-orqella-bootstrap", token.trim())
        .send()
        .await
        .context("The local service is stopped or unreachable. Check `orqella service status` and start Orqella on this computer, then retry.")?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        anyhow::bail!("the local Orqella daemon is running for a different user");
    }
    if !response.status().is_success() {
        anyhow::bail!("local hub returned {}", response.status());
    }
    response
        .json::<HubInfo>()
        .await
        .context("Unexpected local service response. Check the Orqella service and port.")?
        .validate_api()
        .context("Incompatible local service. Check for Core and Desktop updates on this computer.")
}

/// Give a known local install a short window to finish starting at login
/// before falling back to remote discovery. Fresh profiles with no bootstrap
/// token try only once.
async fn connect_local_with_retry(
    app: &tauri::AppHandle,
    state: Arc<AppState>,
    session: u64,
) -> Result<StatusPayload> {
    let attempts = if local_bootstrap_token().is_some() {
        3
    } else {
        1
    };
    let mut last_error = None;
    for attempt in 0..attempts {
        match connect_local_inner(app, state.clone(), session).await {
            Ok(payload) => return Ok(payload),
            Err(error) => {
                ensure_session_current(&state, session)?;
                last_error = Some(error);
                if attempt + 1 < attempts {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("local daemon is not available")))
}

async fn connect_local_inner(
    app: &tauri::AppHandle,
    state: Arc<AppState>,
    session: u64,
) -> Result<StatusPayload> {
    ensure_session_current(&state, session)?;
    tracing::info!("connect_local_inner: starting local session");
    let (hub, proof) = probe_local_hub().await?;
    let installation = match crate::approval_coordinator::verify_local_daemon_identity(
        &local_hub(),
        &proof,
    )
    .await
    {
        Ok((machine, installation)) if machine == hub.config.machine_id => Some(installation),
        Ok(_) => anyhow::bail!(
            "The local service identity changed. Check the installation before disconnecting and selecting it again."
        ),
        // A clean or mismatched approval store can legitimately make the
        // optional identity read unavailable before the runtime is active;
        // explicit local-machine mismatch checks still apply below.
        Err(_) => None,
    };
    let _switch = state.switch.lock().await;
    ensure_session_current(&state, session)?;
    if let Some(expected) = state.local_machine.lock().await.as_ref()
        && (expected.is_empty() || expected != &hub.config.machine_id)
    {
        anyhow::bail!(
            "The local service identity changed. Check the installation before disconnecting and selecting it again."
        );
    }
    start_gateway(app, &state, "local", "127.0.0.1", 9477, None, &hub).await?;
    if ensure_session_current(&state, session).is_err() {
        stop_gateway(&state).await;
        state
            .scoped_publish_unavailable(ConnectionKind::Disconnected, None)
            .await;
        anyhow::bail!("connection attempt was cancelled");
    }
    *state.mode.lock().await = "local".into();
    *state.local_machine.lock().await = Some(hub.config.machine_id.clone());
    {
        let mut profile = state.profile.lock().await;
        profile.mode = "local".into();
        profile.auto_connect = true;
        if let Err(error) = save_profile(app, &profile) {
            tracing::warn!(%error, "could not save local profile");
        }
    }
    state
        .scoped_publish_local(hub.config.machine_id.clone(), installation)
        .await;
    if let Err(error) = navigate_gateway(app, &state, "", session, Some(&proof)).await {
        stop_gateway(&state).await;
        *state.mode.lock().await = "disconnected".into();
        state
            .scoped_publish_unavailable(ConnectionKind::Disconnected, None)
            .await;
        return Err(error);
    }
    Ok(StatusPayload {
        mode: "local".into(),
        has_dashboard: true,
        shell_url: state
            .gateway
            .lock()
            .await
            .as_ref()
            .map(|gateway| gateway.base_url.clone()),
    })
}

async fn connect_target(
    app: &tauri::AppHandle,
    state: &Arc<AppState>,
    target_id: &str,
    session: u64,
) -> Result<StatusPayload> {
    let saved = {
        let profile = state.profile.lock().await;
        profile
            .hubs
            .iter()
            .find(|hub| hub.id == target_id)
            .cloned()
            .context("saved machine is no longer available")?
    };
    connect_saved_hub(app, state, saved, session).await
}

async fn connect_saved_hub(
    app: &tauri::AppHandle,
    state: &Arc<AppState>,
    mut saved: SavedHub,
    session: u64,
) -> Result<StatusPayload> {
    ensure_session_current(state, session)?;
    saved.tailnet_url = saved.verified_url(&current_peers().await)?;
    ensure_session_current(state, session)?;
    let token = saved.token();
    let parsed = url::Url::parse(&saved.tailnet_url).context("invalid machine URL")?;
    if parsed.scheme() != "https" {
        anyhow::bail!("Tailscale hubs must use an https Serve URL");
    }
    let host = parsed
        .host_str()
        .context("machine URL has no host")?
        .to_string();
    let port = parsed.port_or_known_default().unwrap_or(443);
    let (hub_info, probe_cookie) = probe_hub(&saved, &token).await?;
    saved.verify_current_address().await?;
    let _switch = state.switch.lock().await;
    ensure_session_current(state, session)?;
    {
        let mut profile = state.profile.lock().await;
        let hub = profile
            .hubs
            .iter_mut()
            .find(|hub| hub.id == saved.id)
            .context("saved machine is no longer available")?;
        if !hub.machine_id.is_empty() && hub.machine_id != hub_info.config.machine_id {
            return Err(InstallationChanged.into());
        }
        hub.machine_id = hub_info.config.machine_id.clone();
    }
    start_gateway(
        app,
        state,
        &saved.id,
        &host,
        port,
        Some(saved.remote_session(probe_cookie, app, state, session)),
        &hub_info,
    )
    .await?;
    if ensure_session_current(state, session).is_err() {
        stop_gateway(state).await;
        state
            .scoped_publish_unavailable(ConnectionKind::Disconnected, None)
            .await;
        anyhow::bail!("connection attempt was cancelled");
    }
    *state.mode.lock().await = "tailnet".into();
    {
        let mut profile = state.profile.lock().await;
        profile.mode = "tailnet".into();
        profile.last_target = Some(saved.id.clone());
        profile.last_target_name = Some(saved.name.clone());
        if let Some(hub) = profile.hubs.iter_mut().find(|hub| hub.id == saved.id) {
            hub.tailnet_url = saved.tailnet_url.clone();
            hub.last_connected_at = chrono_like_now();
            if hub.auth == HubAuth::Paired && hub.token().is_empty() && !token.trim().is_empty() {
                hub.tailnet_token = token;
            }
        }
    }
    state
        .scoped_publish_unavailable(
            ConnectionKind::UnsupportedRemote,
            Some(hub_info.config.machine_id.clone()),
        )
        .await;
    if let Err(error) = navigate_gateway(app, state, "", session, None).await {
        stop_gateway(state).await;
        *state.mode.lock().await = "disconnected".into();
        state
            .scoped_publish_unavailable(ConnectionKind::Disconnected, None)
            .await;
        return Err(error);
    }
    {
        let mut profile = state.profile.lock().await;
        ensure_session_current(state, session)?;
        profile.auto_connect = profile.mode != "signed_out";
        if let Err(error) = save_profile(app, &profile) {
            tracing::warn!(%error, "could not save tailnet profile");
        }
    }
    begin_health_monitor(app.clone(), state.clone(), saved.id.clone(), session);
    Ok(StatusPayload {
        mode: "tailnet".into(),
        has_dashboard: true,
        shell_url: state
            .gateway
            .lock()
            .await
            .as_ref()
            .map(|gateway| gateway.base_url.clone()),
    })
}

/// Connect to a hub discovered on the tailnet. The hub authorizes this
/// machine's Tailscale Serve identity, so no pairing code is needed.
async fn connect_tailnet_hub_inner(
    app: &tauri::AppHandle,
    state: Arc<AppState>,
    url: String,
    node_id: String,
    name: Option<String>,
    session: u64,
) -> Result<StatusPayload> {
    let base = verified_hub(&current_peers().await, &url, Some(&node_id))?.url;
    let parsed = url::Url::parse(&base).context("invalid hub URL")?;
    let host = parsed
        .host_str()
        .context("hub URL has no host")?
        .to_string();
    let fallback_name = host.split('.').next().unwrap_or(&host).to_string();
    let display_name = name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or(fallback_name);
    let saved = {
        let mut profile = state.profile.lock().await;
        ensure_session_current(&state, session)?;
        let existing = profile.hubs.iter().position(|hub| {
            hub.auth == HubAuth::Tailscale
                && hub.tailnet_node_id == node_id
                && url::Url::parse(&hub.tailnet_url)
                    .is_ok_and(|old| old.port_or_known_default() == parsed.port_or_known_default())
        });
        let saved = if let Some(index) = existing {
            let hub = &mut profile.hubs[index];
            hub.name = display_name;
            hub.clone()
        } else {
            profile.hubs.retain(|old| {
                !(old.auth == HubAuth::Tailscale
                    && old.tailnet_node_id.is_empty()
                    && old
                        .tailnet_url
                        .trim_end_matches('/')
                        .eq_ignore_ascii_case(&base))
            });
            let hub = SavedHub {
                id: format!("tailnet-node-{}", uuid::Uuid::new_v4()),
                name: display_name,
                last_connected_at: String::new(),
                machine_id: String::new(),
                tailnet_url: base,
                tailnet_node_id: node_id,
                tailnet_token: String::new(),
                auth: HubAuth::Tailscale,
            };
            profile.hubs.push(hub.clone());
            hub
        };
        if let Err(error) = save_profile(app, &profile) {
            return Err(anyhow::anyhow!(
                "could not save the discovered hub: {error}"
            ));
        }
        saved
    };
    connect_saved_hub(app, &state, saved, session).await
}

fn valid_dns_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && !value.starts_with('-')
        && !value.ends_with('-')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn valid_host_name(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && !host.starts_with('.')
        && !host.ends_with('.')
        && host.split('.').all(valid_dns_label)
}

fn canonical_host_allowed(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    valid_host_name(&host) && (host == "orqella.localhost" || host.ends_with(".orqella.localhost"))
}

fn proxy_host_allowed(host: &str, canonical: &str) -> bool {
    let host = host.to_ascii_lowercase();
    let canonical = canonical.to_ascii_lowercase();
    valid_host_name(&host) && (host == canonical || host.ends_with(&format!(".{canonical}")))
}

fn stable_hash(value: &str) -> u64 {
    // FNV-1a gives a short, stable label without adding a dependency.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in value.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn stable_hub_label(profile_key: &str) -> String {
    format!("hub-{:016x}", stable_hash(profile_key))
}

fn profile_origin_namespace(profile_key: &str) -> u8 {
    if profile_key == "local" {
        0
    } else {
        (stable_hash(profile_key) % 254 + 1) as u8
    }
}

fn profile_browser_label(profile_key: &str) -> Option<String> {
    (profile_key != "local").then(|| stable_hub_label(profile_key))
}

fn app_origin_key(profile_key: &str, mount: &str, canonical_host: &str) -> String {
    format!(
        "{profile_key}|{mount}|{}",
        canonical_host.to_ascii_lowercase()
    )
}

async fn allocate_app_origins(
    app: &tauri::AppHandle,
    state: &Arc<AppState>,
    profile_key: &str,
    hub: &HubInfo,
    canonical: &str,
) -> Vec<(String, AppOriginConfig)> {
    let mut profile = state.profile.lock().await;
    let mut used = profile
        .app_origins
        .values()
        .map(|lease| lease.ip)
        .collect::<BTreeSet<_>>();
    used.extend(&profile.retired_app_ips);
    let mut changed = false;
    let mut result = Vec::new();
    let browser_label = profile_browser_label(profile_key);

    for proxy in &hub.config.proxy {
        let Some(host) = proxy.host.as_ref() else {
            continue;
        };
        if !proxy_host_allowed(host, canonical) {
            tracing::warn!(host = %host, canonical = %canonical, "ignoring app host outside the hub namespace");
            continue;
        }
        // A mount added while Desktop was running already has an on-demand
        // origin. Keep it when it later appears in the startup inventory.
        if profile
            .peer_app_origins
            .get(profile_key)
            .is_some_and(|pool| pool.contains_key(&app_origin_key("local", &proxy.id, host)))
        {
            continue;
        }
        let key = app_origin_key(profile_key, &proxy.id, host);
        let lease = if let Some(lease) = profile.app_origins.get(&key) {
            lease.clone()
        } else {
            let Some(ip) = (2u8..=254).find(|ip| !used.contains(ip)) else {
                tracing::warn!(mount = %proxy.id, "app origin pool is exhausted");
                continue;
            };
            let lease = AppOriginLease {
                ip,
                port: None,
                private_pool: true,
            };
            used.insert(ip);
            profile.app_origins.insert(key.clone(), lease.clone());
            changed = true;
            lease
        };
        result.push((
            key,
            AppOriginConfig {
                ip: lease.static_address(),
                mount: proxy.id.clone(),
                node: "local".into(),
                canonical_host: host.clone(),
                browser_label: browser_label.clone(),
                preferred_port: lease.port,
            },
        ));
    }

    if changed && let Err(error) = save_profile(app, &profile) {
        tracing::warn!(%error, "could not save app origin leases");
    }
    result
}

async fn remember_app_origin_ports(
    app: &tauri::AppHandle,
    state: &Arc<AppState>,
    gateway: &Gateway,
    origins: &[(String, AppOriginConfig)],
) {
    let mut profile = state.profile.lock().await;
    let mut changed = false;
    for (key, origin_config) in origins {
        let Some(origin) = gateway.app_origin(origin_config.ip).await else {
            continue;
        };
        let Ok(url) = url::Url::parse(&origin) else {
            continue;
        };
        let Some(port) = url.port() else {
            continue;
        };
        if let Some(lease) = profile.app_origins.get_mut(key)
            && lease.port != Some(port)
        {
            lease.port = Some(port);
            changed = true;
        }
    }
    *state
        .navigation_origins
        .lock()
        .expect("navigation origin lock") = gateway.app_origins();
    if changed && let Err(error) = save_profile(app, &profile) {
        tracing::warn!(%error, "could not save app origin ports");
    }
}

fn peer_origin_store(app: &tauri::AppHandle, state: &Arc<AppState>, hub: &str) -> OriginStore {
    let app = app.clone();
    let state = Arc::downgrade(state);
    let hub = hub.to_owned();
    Arc::new(move |owner, port| {
        let app = app.clone();
        let state = state.clone();
        let hub = hub.clone();
        Box::pin(async move {
            let state = state.upgrade().context("Desktop closed")?;
            let mut profile = state.profile.lock().await;
            let mut next = profile.clone();
            let lease = next.reserve_peer_app(&hub, owner.clone(), port)?;
            let previous = profile
                .peer_app_origins
                .get(&hub)
                .and_then(|pool| pool.get(&owner));
            if previous.is_none_or(|old| old.port != lease.port) {
                save_profile(&app, &next).context("could not save private app address")?;
                *profile = next;
            }
            Ok((lease.ip, lease.port))
        })
    })
}

async fn start_gateway(
    app: &tauri::AppHandle,
    state: &Arc<AppState>,
    profile_key: &str,
    upstream_host: &str,
    upstream_port: u16,
    remote: Option<orqella_desktop_gateway::RemoteSession>,
    hub: &HubInfo,
) -> Result<()> {
    let (ports, namespace) = {
        let mut profile = state.profile.lock().await;
        profile.require_loaded()?;
        (
            profile.gateway_ports(profile_key),
            profile.namespace(profile_key)?,
        )
    };
    stop_gateway(state).await;
    let canonical = hub
        .config
        .canonical_host
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "orqella.localhost".into());
    let canonical = if canonical_host_allowed(&canonical) {
        canonical
    } else {
        tracing::warn!(host = %canonical, "hub canonical host is outside the supported namespace");
        "orqella.localhost".to_string()
    };
    let upstream = match &remote {
        Some(_) => Upstream::https(upstream_host, upstream_port),
        None => Upstream::http(canonical.clone(), upstream_host, upstream_port)
            .with_canonical_port(hub.config.port.unwrap_or(9477)),
    };
    let app_origin_specs = allocate_app_origins(app, state, profile_key, hub, &canonical).await;
    let app_origins = app_origin_specs
        .iter()
        .map(|(_, config)| config.clone())
        .collect::<Vec<_>>();

    let mut last_error = None;
    let store = peer_origin_store(app, state, profile_key);
    for port in ports {
        let config = GatewayConfig {
            bind: IpAddr::from([127, 0, 0, 1]),
            port,
            shell_host: canonical.clone(),
            upstream: upstream.clone(),
            app_origins: app_origins.clone(),
            origin_namespace: namespace,
        };
        let started = Gateway::start_desktop(config, remote.clone(), store.clone()).await;
        match started {
            Ok(gateway) => {
                // Commit the lease before any WebView can visit the origin.
                let persisted = {
                    let mut profile = state.profile.lock().await;
                    profile.remember_port(profile_key, port);
                    save_profile(app, &profile)
                };
                if let Err(error) = persisted {
                    gateway.stop().await;
                    return Err(error.context("could not save isolated Desktop origins"));
                }
                remember_app_origin_ports(app, state, &gateway, &app_origin_specs).await;
                #[cfg(target_os = "linux")]
                gateway.set_app_view_opener(app_view::opener(
                    app,
                    state,
                    profile_key,
                    &hub.config.machine_id,
                ));
                #[cfg(target_os = "linux")]
                if remote.is_none() {
                    gateway.set_remembered_module_handler(remembered_modules::handler(
                        app,
                        state,
                        &gateway.base_url,
                        &hub.config.machine_id,
                    ));
                }
                let settings_app = app.clone();
                let settings_opener: SettingsOpener = Arc::new(move || {
                    let app = settings_app.clone();
                    let callback_app = app.clone();
                    if let Err(error) = app.run_on_main_thread(move || show_settings(&callback_app))
                    {
                        tracing::warn!(%error, "could not schedule settings page");
                    }
                });
                gateway.set_settings_opener(settings_opener);
                let notification_app = app.clone();
                gateway.set_notification_sender(Arc::new(move |title, body| {
                    use tauri_plugin_notification::NotificationExt;
                    if let Err(error) = notification_app
                        .notification()
                        .builder()
                        .title(title)
                        .body(body)
                        .show()
                    {
                        tracing::warn!(%error, "could not show native notification");
                    }
                }));
                let fullscreen_app = app.clone();
                let fullscreen_setter: FullscreenSetter = Arc::new(move |enabled| {
                    let app = fullscreen_app.clone();
                    let callback_app = app.clone();
                    if let Err(error) = app.run_on_main_thread(move || {
                        if let Some(window) = callback_app.get_webview_window("main")
                            && let Err(error) = window.set_fullscreen(enabled)
                        {
                            tracing::warn!(%error, "could not set native fullscreen");
                        }
                    }) {
                        tracing::warn!(%error, "could not schedule native fullscreen");
                    }
                });
                gateway.set_fullscreen_setter(fullscreen_setter);
                let focus_supported = hub.platform.features.iter().any(|f| f == "shell.focus");
                if focus_supported {
                    gateway.set_shortcut_creator(shortcuts::creator(app, &hub.config.machine_id));
                }
                state
                    .focus_supported
                    .store(focus_supported, Ordering::SeqCst);
                *state.gateway_origin.lock().expect("gateway origin lock") =
                    Some(gateway.base_url.trim_end_matches('/').to_string());
                *state.gateway.lock().await = Some(gateway);
                return Ok(());
            }
            Err(error) => {
                last_error = Some(error);
            }
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("no loopback shell port available")))
}

fn local_bootstrap_token() -> Option<String> {
    let data_dir = if let Some(home) = std::env::var_os("ORQELLA_HOME") {
        PathBuf::from(home).join("data")
    } else {
        #[cfg(target_os = "windows")]
        {
            std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)?
                .join("orqella")
        }
        #[cfg(target_os = "macos")]
        {
            std::env::var_os("HOME")
                .map(PathBuf::from)?
                .join("Library")
                .join("Application Support")
                .join("orqella")
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME")
                        .map(PathBuf::from)
                        .map(|home| home.join(".local").join("share"))
                })?
                .join("orqella")
        }
    };
    let token = std::fs::read_to_string(data_dir.join("bootstrap.token")).ok()?;
    let token = token.trim();
    (!token.is_empty()).then(|| token.to_string())
}

async fn navigate_gateway(
    app: &tauri::AppHandle,
    state: &Arc<AppState>,
    path: &str,
    session: u64,
    local_proof: Option<&str>,
) -> Result<()> {
    if !state.should_navigate(session)? {
        return Ok(());
    }
    let mut url = state
        .gateway
        .lock()
        .await
        .as_ref()
        .filter(|gateway| !gateway.retired())
        .map(|gateway| gateway.base_url.clone())
        .context("gateway is not running")?;
    let mode = state.mode.lock().await.clone();
    let native_code = if mode == "tailnet" {
        let saved = {
            let profile = state.profile.lock().await;
            profile
                .hubs
                .iter()
                .find(|hub| Some(&hub.id) == profile.last_target.as_ref())
                .cloned()
                .context("saved machine is no longer available")?
        };
        // For discovered hubs the shell performs its own Serve exchange.
        saved.verify_current_address().await?;
        saved.native_code(&saved.token()).await?
    } else {
        None
    };
    if !state.should_navigate(session)? {
        return Ok(());
    }
    let window = app
        .get_webview_window("main")
        .context("main webview window is missing")?;
    let shortcut = state.finish_startup();
    if path.is_empty()
        && session == 0
        && let Some(query) = shortcut
    {
        if state.focus_supported.load(Ordering::SeqCst) {
            url.push_str(&query);
        } else {
            url.push_str("__orqella/recovery");
        }
    } else {
        url.push_str(path);
    }
    // Recovery and closing Settings are not permission to sign back in.
    if let Some(token) = local_proof {
        url.push_str("#orqella_bootstrap=");
        url.push_str(token);
    } else if let Some(code) = native_code {
        url.push_str("#orqella_native=");
        url.push_str(&code);
    }
    window.navigate(url.parse()?)?;
    dismiss_settings_panel(app);
    Ok(())
}

async fn stop_gateway(state: &Arc<AppState>) {
    *state.gateway_origin.lock().expect("gateway origin lock") = None;
    *state
        .navigation_origins
        .lock()
        .expect("navigation origin lock") = Default::default();
    let gateway = state.gateway.lock().await.take();
    if let Some(gateway) = gateway {
        gateway.stop().await;
    }
}

fn interface_signature() -> Vec<String> {
    let mut addresses = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .map(|interface| format!("{}:{}", interface.name, interface.addr.ip()))
        .collect::<Vec<_>>();
    addresses.sort();
    addresses
}

fn resumed_or_network_changed(elapsed: Duration, network_changed: bool) -> bool {
    network_changed || elapsed > Duration::from_secs(30)
}

fn retry_delay(attempt: u32, paired: bool, error: &anyhow::Error) -> Option<Duration> {
    if error.is::<PairingRejected>()
        || error.is::<InstallationChanged>()
        || (!paired && attempt >= 2)
    {
        return None;
    }
    Some(Duration::from_secs((2u64 << attempt.min(5)).min(60)))
}

async fn stop_auto_connect(app: &tauri::AppHandle, state: &AppState) {
    let mut profile = state.profile.lock().await;
    profile.auto_connect = false;
    if let Err(error) = save_profile(app, &profile) {
        tracing::warn!(%error, "could not save disconnected profile");
    }
}

async fn retry_selected(
    app: &tauri::AppHandle,
    state: &Arc<AppState>,
    session: u64,
    target: &str,
    paired: bool,
) {
    let mut attempt = 0u32;
    loop {
        if ensure_session_current(state, session).is_err() {
            return;
        }
        let result = connect_target(app, state, target, session).await;
        let Err(error) = result else { return };
        if ensure_session_current(state, session).is_err() {
            return;
        }
        tracing::warn!(attempt, error = %format!("{error:#}"), "Orqella reconnect attempt failed");
        let Some(delay) = retry_delay(attempt, paired, &error) else {
            break;
        };
        attempt = attempt.saturating_add(1);
        tokio::time::sleep(delay).await;
    }
    let _switch = state.switch.lock().await;
    if ensure_session_current(state, session).is_ok() {
        state
            .scoped_publish_unavailable(ConnectionKind::Disconnected, None)
            .await;
        stop_gateway(state).await;
        *state.mode.lock().await = "disconnected".into();
        stop_auto_connect(app, state).await;
        show_settings_for(app, state);
    }
}

fn begin_health_monitor(app: tauri::AppHandle, state: Arc<AppState>, target: String, session: u64) {
    tokio::spawn(async move {
        let mut failures = 0u8;
        let mut interfaces = interface_signature();
        let mut last_tick = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            let elapsed = last_tick.elapsed();
            last_tick = Instant::now();
            let current_interfaces = interface_signature();
            let network_changed = current_interfaces != interfaces;
            if network_changed {
                tracing::info!(
                    previous = interfaces.len(),
                    current = current_interfaces.len(),
                    "network interfaces changed; probing hub"
                );
                interfaces = current_interfaces;
            }
            if resumed_or_network_changed(elapsed, network_changed) {
                if elapsed > Duration::from_secs(30) {
                    tracing::info!(
                        elapsed_secs = elapsed.as_secs(),
                        "detected resume from sleep; probing hub"
                    );
                }
                // Probe immediately after a wake or address change instead of
                // waiting for three missed health checks.
                failures = 2;
            }
            if state.session.load(Ordering::SeqCst) != session {
                return;
            }
            if *state.mode.lock().await != "tailnet" {
                return;
            }
            let Some(watch) = state
                .gateway
                .lock()
                .await
                .as_ref()
                .and_then(Gateway::session_watch)
            else {
                return;
            };
            // A healthy HTTP endpoint at a recycled name is not proof that
            // it is still the active hub. Stop the old gateway before retry.
            let mut paired = false;
            let verified = {
                let saved = state
                    .profile
                    .lock()
                    .await
                    .hubs
                    .iter()
                    .find(|h| h.id == target)
                    .cloned();
                match saved {
                    Some(saved) => {
                        paired = saved.auth == HubAuth::Paired;
                        saved.verify_current_address().await.is_ok()
                    }
                    None => false,
                }
            };
            if ensure_session_current(&state, session).is_err() {
                return;
            }
            let health = if !verified {
                SessionHealth::Lost
            } else {
                watch.check().await
            };
            if matches!(
                health,
                SessionHealth::Active | SessionHealth::ReconnectRequired
            ) {
                failures = 0;
                continue;
            }
            failures += 1;
            if health == SessionHealth::Unreachable && failures < 3 {
                continue;
            }
            {
                let _switch = state.switch.lock().await;
                if ensure_session_current(&state, session).is_err() {
                    return;
                }
                state
                    .scoped_publish_unavailable(ConnectionKind::UnsupportedRemote, None)
                    .await;
                stop_gateway(&state).await;
                // Never turn a publisher sign-out into a silent login when
                // the connection goes away with the challenge still open.
                if watch.requires_confirmation().await {
                    *state.mode.lock().await = "signed_out".into();
                    state
                        .scoped_publish_unavailable(ConnectionKind::Disconnected, None)
                        .await;
                    stop_auto_connect(&app, &state).await;
                    show_settings_for(&app, &state);
                    return;
                }
                *state.mode.lock().await = "reconnecting".into();
            }
            retry_selected(&app, &state, session, &target, paired).await;
            return;
        }
    });
}

#[derive(Debug, Clone, Deserialize)]
struct HubInfo {
    api_version: String,
    #[serde(default)]
    platform: HubPlatform,
    #[serde(default)]
    config: HubConfig,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct HubPlatform {
    #[serde(default)]
    features: Vec<String>,
}

impl HubInfo {
    fn validate_api(self) -> Result<Self> {
        // /api/v1 is additive. Older hubs report "1", newer hubs "1.1", etc.
        let mut parts = self.api_version.split('.');
        if parts.next() != Some("1")
            || !parts.all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        {
            anyhow::bail!("unsupported hub API version {}", self.api_version);
        }
        Ok(self)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
struct HubConfig {
    #[serde(default)]
    machine_id: String,
    #[serde(default)]
    canonical_host: Option<String>,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    proxy: Vec<HubProxy>,
}

#[derive(Debug, Clone, Deserialize)]
struct HubProxy {
    id: String,
    #[serde(default)]
    host: Option<String>,
}

#[derive(Debug)]
struct InstallationChanged;

impl std::fmt::Display for InstallationChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Cannot verify the saved machine ID. Pair a new installation separately.")
    }
}

impl std::error::Error for InstallationChanged {}

async fn probe_hub(saved: &SavedHub, token: &str) -> Result<(HubInfo, String)> {
    let base = hub_base_url(&saved.tailnet_url)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(4))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()?;
    // Authorize before reading any hub configuration. Never pass the probe
    // cookie to the WebView or fall back to another identity on denial.
    let exchange = match saved.native_code(token).await? {
        Some(code) => client
            .post(format!("{base}/__orqella/native-session"))
            .json(&serde_json::json!({ "code": code })),
        None => client.post(format!("{base}/__orqella/tailnet-session")),
    };
    let session = exchange.header("X-Orqella", "1").send().await?;
    if !session.status().is_success() {
        let status = session.status();
        match saved.auth {
            HubAuth::Tailscale => anyhow::bail!(
                "hub denied Tailscale access ({status}); check Serve identity and the hub's browser access policy"
            ),
            HubAuth::Paired => anyhow::bail!("hub rejected native unlock ({status})"),
        }
    }
    let cookie = session_cookie(session.headers()).context("hub did not issue a session cookie")?;
    let response = client
        .get(format!("{base}/api/v1/info"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await?;
    if !response.status().is_success() {
        anyhow::bail!("hub returned {}", response.status());
    }
    let info = response.json::<HubInfo>().await?.validate_api()?;
    if info.config.machine_id.trim().is_empty()
        || (!saved.machine_id.is_empty() && saved.machine_id != info.config.machine_id)
    {
        return Err(InstallationChanged.into());
    }
    Ok((info, cookie))
}

fn session_cookie(headers: &reqwest::header::HeaderMap) -> Option<String> {
    headers
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|value| value.split(';').next())
        .find_map(|pair| {
            pair.trim()
                .strip_prefix("orqella_session=")
                .filter(|token| !token.is_empty())
                .map(|token| format!("orqella_session={token}"))
        })
}

fn safe_external_url(value: &str) -> Option<String> {
    let url = url::Url::parse(value).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    Some(url.to_string())
}

/// AppImage builds put their bundled libraries on `LD_LIBRARY_PATH`. Helpers
/// such as `xdg-open` are shell scripts, so the host `/bin/sh` would load those
/// libraries and can fail before the URL is handled. Run external helpers
/// against the host libraries instead.
#[cfg(target_os = "linux")]
fn use_host_libraries(command: &mut std::process::Command) {
    command.env_remove("LD_LIBRARY_PATH");
    command.env_remove("LD_PRELOAD");
}

fn open_external(url: &str) {
    let Some(url) = safe_external_url(url) else {
        tracing::warn!("refusing to open a non-http(s) external URL");
        return;
    };

    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("open");
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    let mut command = std::process::Command::new("xdg-open");
    #[cfg(not(target_os = "windows"))]
    command.arg(&url);

    #[cfg(target_os = "linux")]
    use_host_libraries(&mut command);

    // Windows: never route through cmd.exe. `cmd /C start` re-parses the URL
    // and treats `&`, `|`, and `^` as command separators.
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let wide = |value: &str| {
            std::ffi::OsStr::new(value)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect::<Vec<_>>()
        };
        let operation = wide("open");
        let target = wide(&url);
        unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                operation.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            );
        }
        return;
    }

    #[cfg(not(target_os = "windows"))]
    if let Err(error) = command
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        tracing::warn!(%error, "could not open external URL");
    }
}

fn handle_new_window<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &AppState,
    target_label: &str,
    url: &url::Url,
) -> tauri::webview::NewWindowResponse<R> {
    match new_window_action(state, url) {
        NewWindowAction::Navigate => {
            if let Some(window) = app.get_webview_window(target_label)
                && window.navigate(url.clone()).is_err()
            {
                tracing::warn!("could not navigate new-window request");
            }
        }
        NewWindowAction::External => open_external(url.as_str()),
        NewWindowAction::Ignore => {}
    }
    tauri::webview::NewWindowResponse::Deny
}

fn keyring_entry(name: &str) -> Result<keyring::Entry> {
    keyring::Entry::new(KEYCHAIN_SERVICE, name).context("open OS keychain")
}

fn save_tailnet_token(machine_id: &str, token: &str) -> bool {
    keyring_entry(&format!("tailnet-token-{machine_id}"))
        .and_then(|entry| {
            entry
                .set_password(token)
                .map_err(|error| anyhow::anyhow!(error))
        })
        .is_ok()
}

fn load_tailnet_token(machine_id: &str) -> Option<String> {
    if machine_id.trim().is_empty() {
        return None;
    }
    keyring_entry(&format!("tailnet-token-{machine_id}"))
        .ok()?
        .get_password()
        .ok()
        .filter(|token| !token.trim().is_empty())
}

#[cfg(test)]
mod tests {
    #[test]
    fn shortcuts_are_hub_bound_and_never_copy_paths_or_credentials() {
        let query = |value: &str| super::focus_query(&url::Url::parse(value).unwrap());
        assert_eq!(
            query("orqella://module/files?hub=desk&node=lab").as_deref(),
            Some("?focus=files&focusNode=lab&focusHub=desk")
        );
        assert_eq!(
            query("orqella://module/files?hub=desk").as_deref(),
            Some("?focus=files&focusNode=local&focusHub=desk")
        );
        for invalid in [
            "orqella://module/files",
            "orqella://module/files?hub=a&hub=b",
            "orqella://module/files/path?hub=a",
            "orqella://module/files?hub=a&path=private",
            "orqella://module/files?hub=a#login",
            "orqella://module/files?hub=a&node=x%26y",
            "orqella://app/files?hub=a",
            "orqella://user@module/files?hub=a",
        ] {
            assert!(query(invalid).is_none());
        }
    }
    use super::*;

    #[test]
    fn cold_link_after_gateway_start_still_reaches_the_first_navigation() {
        let state = AppState::new();
        // start_gateway has published its origin but the startup window is
        // still on the bundled page, which cannot handle live navigation.
        *state.gateway_origin.lock().unwrap() = Some("http://127.0.0.1:19477".into());
        let query = "?focus=files&focusNode=local&focusHub=other";
        assert_eq!(state.route_focus(query.into()), None);
        assert_eq!(state.finish_startup().as_deref(), Some(query));
        assert_eq!(state.finish_startup(), None);
        assert_eq!(
            state.route_focus(query.into()),
            Some(("http://127.0.0.1:19477".into(), query.into()))
        );
        assert_eq!(state.finish_startup(), None);
    }

    #[test]
    fn startup_shortcuts_do_not_follow_switches_or_override_settings() {
        let state = AppState::new();
        assert_eq!(state.route_focus("first".into()), None);
        state.select(false);
        assert_eq!(state.route_focus("second".into()), None);
        assert_eq!(state.finish_startup(), None);
        let state = AppState::new();
        state.settings_requested.store(true, Ordering::SeqCst);
        assert_eq!(state.route_focus("ignored".into()), None);
        assert_eq!(state.finish_startup(), None);
    }

    #[test]
    fn local_pages_use_the_bundled_app_base() {
        let state = AppState::new();
        let url = local_page_url(&state, "settings.html").expect("local settings URL");
        assert_eq!(url.path(), "/settings.html");
        #[cfg(windows)]
        assert_eq!(url.scheme(), "http");
        #[cfg(not(windows))]
        assert_eq!(url.scheme(), "tauri");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_webkit_transport_respects_overrides_and_fallbacks() {
        use LinuxWebKitTransport::{DmaBufWithGlQuirk, ForceSharedMemory, Unchanged};
        assert_eq!(
            linux_webkit_transport(false, false, true, true, false, false, false),
            Unchanged
        );
        assert_eq!(
            linux_webkit_transport(true, false, true, true, true, false, false),
            Unchanged
        );
        assert_eq!(
            linux_webkit_transport(true, false, true, true, false, true, false),
            Unchanged
        );
        assert_eq!(
            linux_webkit_transport(true, false, true, true, false, false, true),
            Unchanged
        );
        assert_eq!(
            linux_webkit_transport(true, true, true, true, false, false, false),
            ForceSharedMemory
        );
        assert_eq!(
            linux_webkit_transport(true, false, true, false, false, false, false),
            ForceSharedMemory
        );
        assert_eq!(
            linux_webkit_transport(true, false, false, true, false, false, false),
            ForceSharedMemory
        );
        assert_eq!(
            linux_webkit_transport(true, false, true, true, false, false, false),
            DmaBufWithGlQuirk
        );
    }

    #[test]
    fn old_link_profiles_lose_their_hubs_without_breaking() {
        let mut profile: Profile = serde_json::from_str(
            r#"{
                "shell_port": 19477,
                "mode": "remote",
                "hubs": [{"id": "link-1", "name": "Hub", "last_connected_at": "now"}]
            }"#,
        )
        .expect("profile");
        assert!(profile.machine_id.is_empty());
        assert_eq!(profile.hubs.len(), 1);
        assert!(profile.hubs[0].tailnet_url.is_empty());
        assert!(profile.hubs[0].tailnet_token.is_empty());
        profile.last_target = Some("link-1".into());
        profile.last_target_name = Some("Hub".into());
        profile.app_origins.insert(
            "link-1|opencode|opencode.orqella.localhost".into(),
            AppOriginLease {
                ip: 2,
                port: None,
                private_pool: false,
            },
        );
        assert!(retain_tailnet_hubs(&mut profile));
        assert!(profile.hubs.is_empty());
        assert_eq!(profile.mode, "local");
        assert!(profile.last_target.is_none());
        assert!(profile.last_target_name.is_none());
        assert!(profile.app_origins.is_empty());
    }

    #[test]
    fn paired_tailnet_hubs_survive_profile_cleanup() {
        let mut profile = Profile::default();
        profile.hubs.push(SavedHub {
            id: "tailnet-hub-1".into(),
            name: "eoluDESK".into(),
            last_connected_at: String::new(),
            machine_id: "hub-1".into(),
            tailnet_url: "https://desk.tailnet-name.ts.net:9443".into(),
            tailnet_node_id: "n123".into(),
            tailnet_token: String::new(),
            auth: HubAuth::Paired,
        });
        profile.shell_ports.insert("local".into(), 19477);
        profile.shell_ports.insert("tailnet-hub-1".into(), 20477);
        profile
            .shell_ports
            .insert("orphaned-link-hub".into(), 21477);
        profile.app_origins.insert(
            "tailnet-hub-1|opencode|opencode.orqella.localhost".into(),
            AppOriginLease {
                ip: 2,
                port: None,
                private_pool: false,
            },
        );
        profile.app_origins.insert(
            "orphaned-link-hub|opencode|opencode.orqella.localhost".into(),
            AppOriginLease {
                ip: 3,
                port: None,
                private_pool: false,
            },
        );
        assert!(retain_tailnet_hubs(&mut profile));
        assert_eq!(profile.hubs.len(), 1);
        assert!(profile.shell_ports.contains_key("local"));
        assert!(profile.shell_ports.contains_key("tailnet-hub-1"));
        assert!(!profile.shell_ports.contains_key("orphaned-link-hub"));
        assert_eq!(profile.app_origins.len(), 1);
        assert!(
            profile
                .app_origins
                .contains_key("tailnet-hub-1|opencode|opencode.orqella.localhost")
        );
        assert!(!retain_tailnet_hubs(&mut profile));
    }

    #[test]
    fn peer_origins_are_permanent_per_hub_and_never_recycled_on_exhaustion() {
        let mut profile = Profile::default();
        let first = "studio|editor|editor.studio.orqella.localhost";
        let second = "laptop|editor|editor.laptop.orqella.localhost";
        let a = profile
            .reserve_peer_app("home", first.into(), Some(19800))
            .unwrap();
        let b = profile
            .reserve_peer_app("home", second.into(), None)
            .unwrap();
        assert_ne!(a.ip, b.ip);
        let mut restored: Profile =
            serde_json::from_slice(&serde_json::to_vec(&profile).unwrap()).unwrap();
        restored.isolate_origins();
        assert_eq!(
            restored
                .reserve_peer_app("home", second.into(), None)
                .unwrap()
                .ip,
            b.ip
        );
        let reopened = restored
            .reserve_peer_app("home", first.into(), None)
            .unwrap();
        assert_eq!((reopened.ip, reopened.port), (a.ip, Some(19800)));
        for n in 0..251 {
            restored
                .reserve_peer_app("home", format!("peer{n}|app|app.orqella.localhost"), None)
                .unwrap();
        }
        assert!(
            restored
                .reserve_peer_app("home", "extra".into(), None)
                .is_err()
        );
        assert_eq!(
            restored
                .reserve_peer_app("home", first.into(), None)
                .unwrap()
                .ip,
            a.ip
        );
        assert!(
            restored
                .reserve_peer_app("work", "extra".into(), None)
                .is_ok()
        );
        restored
            .peer_app_origins
            .get_mut("home")
            .unwrap()
            .get_mut(first)
            .unwrap()
            .ip = b.ip;
        assert!(
            restored
                .reserve_peer_app("home", second.into(), None)
                .is_err()
        );
    }

    #[test]
    fn shared_desktop_origins_are_retired_for_both_hubs_across_restart() {
        let mut profile: Profile = serde_json::from_str(r#"{
            "shell_ports":{"local":19477,"left":20477,"right":20477,"other":20478},
            "namespaces":{"left":7,"right":7,"other":8},
            "app_origins":{"left|app|host":{"ip":3},"right|app|host":{"ip":3},"other|app|host":{"ip":4}}
        }"#).unwrap();
        profile.isolate_origins();
        assert_eq!(profile.gateway_ports("local")[0], 19477);
        assert_eq!(profile.gateway_ports("other")[0], 20478);
        assert_eq!(profile.namespace("other").unwrap(), 8);
        assert_eq!(profile.app_origins.len(), 1);
        assert_eq!(profile.app_origins["other|app|host"].ip, 4);
        assert_eq!(
            profile.app_origins["other|app|host"].static_address(),
            IpAddr::from([127, 0, 0, 4])
        );
        assert!(profile.retired_app_ips.contains(&3));
        let mut namespaces = BTreeSet::from([0, 7, 8]);
        let mut ports = BTreeSet::from([19477, 20477, 20478]);
        for key in ["right", "left", "new"] {
            let port = profile.gateway_ports(key)[0];
            assert!(ports.insert(port));
            profile.remember_port(key, port);
            assert!(namespaces.insert(profile.namespace(key).unwrap()));
        }
        // A busy port forces a fallback. No other hub may inherit its data.
        let old = profile.gateway_ports("left")[0];
        let fallback = profile.gateway_ports("left")[1];
        profile.remember_port("left", fallback);
        let mut profile: Profile =
            serde_json::from_slice(&serde_json::to_vec(&profile).unwrap()).unwrap();
        profile.isolate_origins();
        assert_eq!(profile.gateway_ports("left")[0], fallback);
        assert!(
            profile
                .gateway_ports("next")
                .iter()
                .all(|port| !ports.contains(port) && *port != fallback)
        );
        assert!(profile.retired_ports.contains(&old));
        assert!(profile.retired_ports.contains(&20477));
        assert!(namespaces.insert(profile.namespace("next").unwrap()));
    }

    #[test]
    fn legacy_namespace_collisions_are_resolved_before_either_hub_reopens() {
        let mut profile = Profile::default();
        let mut hashes = BTreeMap::new();
        for index in 0..255 {
            let key = format!("profile-{index}");
            let ns = profile_origin_namespace(&key);
            if let Some(other) = hashes.insert(ns, key.clone()) {
                profile.shell_ports.insert(other.clone(), 21000);
                profile.shell_ports.insert(key.clone(), 21001);
                profile.isolate_origins();
                let a = profile.namespace(&key).unwrap();
                let b = profile.namespace(&other).unwrap();
                assert_ne!(a, b);
                assert_ne!(a, ns);
                assert_ne!(b, ns);
                return;
            }
        }
        panic!("expected collision in the 254 legacy namespaces");
    }

    #[test]
    fn default_profiles_get_a_stable_pairing_identity() {
        let first = Profile::default();
        let second = Profile::default();
        assert!(!first.machine_id.is_empty());
        assert_ne!(first.machine_id, second.machine_id);
        assert_eq!(first.mode, "local");
    }

    #[test]
    fn desktop_accepts_additive_v1_hubs_only() {
        let check = |version: &str| {
            HubInfo {
                api_version: version.into(),
                platform: HubPlatform::default(),
                config: HubConfig::default(),
            }
            .validate_api()
        };
        for version in ["1", "1.0", "1.1", "1.12", "1.2.3"] {
            assert!(check(version).is_ok(), "{version:?}");
        }
        for version in ["", "0.1", "2", "10.1", "1.", "1..1", "1.bad", "1.1-beta"] {
            assert!(check(version).is_err(), "{version:?}");
        }
    }

    #[tokio::test]
    async fn local_bootstrap_probe_rejects_another_users_daemon() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let task = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buffer = [0u8; 2048];
                let read = stream.read(&mut buffer).unwrap();
                let request = String::from_utf8_lossy(&buffer[..read]).to_ascii_lowercase();
                let authorized = request.contains("x-orqella-bootstrap: good");
                let (status, body) = if authorized {
                    ("200 OK", r#"{"api_version":"1.1","config":{}}"#)
                } else {
                    ("401 Unauthorized", "unauthorized")
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });

        let hub = probe_hub_with_bootstrap(&format!("http://{address}"), "good")
            .await
            .expect("bootstrap probe");
        assert_eq!(hub.api_version, "1.1");
        let error = probe_hub_with_bootstrap(&format!("http://{address}"), "wrong")
            .await
            .expect_err("another user's token must be rejected");
        assert!(error.to_string().contains("different user"));
        task.join().unwrap();
    }

    #[tokio::test]
    async fn paired_retry_outlives_a_long_outage_but_stops_on_revocation_or_replacement() {
        let offline = anyhow::anyhow!("offline");
        assert_eq!(retry_delay(0, true, &offline), Some(Duration::from_secs(2)));
        assert_eq!(
            retry_delay(3, true, &offline),
            Some(Duration::from_secs(16))
        );
        assert_eq!(
            retry_delay(u32::MAX, true, &offline),
            Some(Duration::from_secs(60))
        );
        assert_eq!(retry_delay(2, false, &offline), None);
        let revoked = anyhow::Error::from(PairingRejected).context("request a native unlock code");
        assert_eq!(retry_delay(0, true, &revoked), None);
    }

    #[test]
    fn signed_out_profile_survives_restart_without_persisting_any_challenge() {
        let mut profile = Profile {
            last_target: Some("studio".into()),
            ..Profile::default()
        };
        profile.set_confirmation(true);
        let mut restored: Profile =
            serde_json::from_slice(&serde_json::to_vec(&profile).unwrap()).unwrap();
        assert_eq!(restored.mode, "signed_out");
        assert!(!restored.auto_connect);
        assert_eq!(restored.last_target.as_deref(), Some("studio"));
        restored.set_confirmation(false);
        assert_eq!(restored.mode, "tailnet");
        assert!(restored.auto_connect);
    }

    #[test]
    fn explicit_settings_and_switches_supersede_in_flight_startup_and_retry() {
        let state = AppState::new();
        let startup = state.session.load(Ordering::SeqCst);
        assert!(state.should_navigate(startup).unwrap());
        state.settings_requested.store(true, Ordering::SeqCst);
        assert!(!state.should_navigate(startup).unwrap());
        let first = state.select(false);
        assert!(state.should_navigate(startup).is_err());
        let next = state.select(false);
        assert!(state.should_navigate(first).is_err());
        assert!(state.should_navigate(next).unwrap());
        let disconnected = state.select(true);
        assert!(state.should_navigate(next).is_err());
        assert!(!state.should_navigate(disconnected).unwrap());
    }

    #[tokio::test]
    async fn saved_hub_probe_authenticates_before_info_and_stops_on_denial() {
        use axum::http::{HeaderMap, Method, StatusCode, Uri};
        use axum::response::IntoResponse;
        use axum::{Json, Router};
        use serde_json::json;

        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = calls.clone();
        let app = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: String| {
                let seen = seen.clone();
                async move {
                    let path = uri.path();
                    seen.lock().unwrap().push(format!("{method} {path}"));
                    if path == "/api/v1/info" {
                        assert_eq!(headers["cookie"], "orqella_session=probe");
                        assert!(!headers.contains_key("authorization"));
                        return Json(json!({"api_version":"1.1","config":{"machine_id":"studio"}}))
                            .into_response();
                    }
                    assert_eq!(headers["x-orqella"], "1");
                    assert!(!headers.contains_key("cookie"));
                    if path == "/api/v1/pairing/native/start" {
                        assert_eq!(headers["authorization"], "Bearer paired");
                        return Json(json!({"code":"once","expires_in_secs":60})).into_response();
                    }
                    assert!(!headers.contains_key("authorization"));
                    match path {
                        "/__orqella/native-session" => {
                            assert_eq!(
                                serde_json::from_str::<serde_json::Value>(&body).unwrap(),
                                json!({"code":"once"})
                            );
                        }
                        "/__orqella/tailnet-session" => assert!(body.is_empty()),
                        _ => return StatusCode::NOT_FOUND.into_response(),
                    }
                    (
                        [("set-cookie", "orqella_session=probe; HttpOnly; Secure")],
                        "ok",
                    )
                        .into_response()
                }
            },
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let mut saved: SavedHub = serde_json::from_value(json!({
            "id":"test", "name":"Test", "auth":"tailscale", "tailnet_token":"paired",
            "tailnet_url":format!("http://{}/", listener.local_addr().unwrap())
        }))
        .unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        assert!(saved.token().is_empty());
        probe_hub(&saved, &saved.token()).await.unwrap();
        saved.auth = HubAuth::Paired;
        assert!(probe_hub(&saved, "").await.is_err());
        probe_hub(&saved, &saved.token()).await.unwrap();
        assert_eq!(
            *calls.lock().unwrap(),
            [
                "POST /__orqella/tailnet-session",
                "GET /api/v1/info",
                "POST /api/v1/pairing/native/start",
                "POST /__orqella/native-session",
                "GET /api/v1/info",
            ]
        );
        saved.machine_id = "previous-install".into();
        let changed = probe_hub(&saved, &saved.token()).await.unwrap_err();
        assert_eq!(retry_delay(0, true, &changed), None);
        saved.auth = HubAuth::Tailscale;
        assert!(probe_hub(&saved, "").await.is_err());
        task.abort();
        for status in [
            StatusCode::FORBIDDEN,
            StatusCode::OK,
            StatusCode::TEMPORARY_REDIRECT,
        ] {
            let seen = calls.clone();
            calls.lock().unwrap().clear();
            let app = Router::new().fallback(move |uri: Uri| {
                seen.lock().unwrap().push(uri.path().to_string());
                async move { (status, [("location", "/")]) }
            });
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            saved.tailnet_url = format!("http://{}", listener.local_addr().unwrap());
            let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            assert!(probe_hub(&saved, "").await.is_err());
            assert_eq!(*calls.lock().unwrap(), ["/__orqella/tailnet-session"]);
            task.abort();
        }
    }

    #[test]
    fn saved_hubs_require_a_binding_even_if_the_address_matches() {
        let mut hub: SavedHub = serde_json::from_str(
            r#"{
            "id":"test", "name":"Studio", "tailnet_url":"https://studio.test:9443"
        }"#,
        )
        .unwrap();
        let peers = [SystemTailnetPeer {
            hybrid_handshake: None,
            node_id: "original".into(),
            dns_name: "studio.test".into(),
            hostname: "Studio".into(),
            online: true,
        }];
        for auth in [HubAuth::Paired, HubAuth::Tailscale] {
            hub.auth = auth;
            for id in ["", "another"] {
                hub.tailnet_node_id = id.into();
                assert!(hub.verified_url(&peers).is_err());
            }
            hub.tailnet_node_id = "original".into();
            assert_eq!(hub.verified_url(&peers).unwrap(), hub.tailnet_url);
            assert!(hub.verified_url(&[]).is_err());
        }
    }

    #[test]
    fn hub_auth_defaults_to_paired_and_tailscale_hubs_are_tokenless() {
        let profile: Profile = serde_json::from_str(
            r#"{
                "hubs": [{
                    "id": "tailnet-1",
                    "name": "Hub",
                    "machine_id": "hub-1",
                    "tailnet_url": "https://hub.tail.ts.net:9443"
                }]
            }"#,
        )
        .expect("profile");
        assert_eq!(profile.hubs[0].auth, HubAuth::Paired);

        let profile: Profile = serde_json::from_str(
            r#"{
                "hubs": [{
                    "id": "tailnet-url-1",
                    "name": "Hub",
                    "tailnet_url": "https://hub.tail.ts.net:9443",
                    "auth": "tailscale"
                }]
            }"#,
        )
        .expect("profile");
        assert_eq!(profile.hubs[0].auth, HubAuth::Tailscale);
        assert!(profile.hubs[0].token().is_empty());
    }

    #[test]
    fn shell_marker_script_marks_desktop_and_resolves_motion() {
        let reduced = shell_marker_script(true);
        assert!(reduced.contains("root.dataset.orqellaShell = 'desktop'"));
        assert!(reduced.contains("const reduceMotion = true;"));
        assert!(!reduced.contains("__ORQELLA_REDUCE_MOTION__"));

        let full = shell_marker_script(false);
        assert!(full.contains("const reduceMotion = false;"));
        assert!(!full.contains("__ORQELLA_REDUCE_MOTION__"));
    }

    #[test]
    fn downloads_use_safe_unique_names() {
        let url = url::Url::parse("http://127.0.0.1:19477/files/report%20one.txt?x=1").unwrap();
        assert_eq!(download_filename(&url), "report one.txt");
        let reserved = url::Url::parse("http://127.0.0.1:19477/files/CON").unwrap();
        assert_eq!(download_filename(&reserved), "_CON");
        let dir =
            std::env::temp_dir().join(format!("orqella-download-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = unique_download_path(&dir, "report.txt");
        std::fs::write(&first, b"one").unwrap();
        let second = unique_download_path(&dir, "report.txt");
        assert_ne!(first, second);
        assert_eq!(second.file_name().unwrap(), "report-1.txt");
        let pending = DownloadRecord {
            id: "request".into(),
            path: second,
            status: "unconfirmed".into(),
            bytes: 42,
        };
        assert_eq!(
            serde_json::to_value(&pending).unwrap(),
            serde_json::json!({"id":"request","status":"unconfirmed","bytes":42})
        );
        let third = available_download_path(&dir, "report.txt", &[pending]);
        assert_eq!(third.file_name().unwrap(), "report-2.txt");
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn detects_resume_and_network_changes() {
        assert!(!resumed_or_network_changed(Duration::from_secs(10), false));
        assert!(resumed_or_network_changed(Duration::from_secs(31), false));
        assert!(resumed_or_network_changed(Duration::from_secs(1), true));
        let signature = interface_signature();
        assert!(
            signature.windows(2).all(|pair| pair[0] <= pair[1]),
            "interface signature must be sorted: {signature:?}"
        );
    }

    #[test]
    fn redacts_credentials_in_logs() {
        let cases = [
            (
                "Authorization: Bearer orq_secret_value",
                "Authorization: [REDACTED]",
            ),
            ("token=abc123&next=1", "token=[REDACTED]&next=1"),
            ("password: hunter2", "password: [REDACTED]"),
            (
                r#"{"access_token":"abc.def","safe":true}"#,
                r#"{"access_token":"[REDACTED]","safe":true}"#,
            ),
            ("Set-Cookie: session=abc; Path=/", "Set-Cookie: [REDACTED]"),
            ("ws_token=term_secret&x=1", "ws_token=[REDACTED]&x=1"),
            ("device_code=dev_secret", "device_code=[REDACTED]"),
            ("#orqella_native=once", "#orqella_native=[REDACTED]"),
            ("?__orqella_access=once", "?__orqella_access=[REDACTED]"),
            ("?__orqella_ws=once", "?__orqella_ws=[REDACTED]"),
            ("X-Orqella-Native: once", "X-Orqella-Native: [REDACTED]"),
            (
                "/api/v1/nodes/peer/downloads/proof/private.txt?x=y",
                "/api/v1/nodes/peer/downloads/[REDACTED]",
            ),
            (
                "/m/files/media/proof/private.mp4",
                "/m/files/media/[REDACTED]",
            ),
            ("/auth/connect/test-code", "/auth/connect/[REDACTED]"),
            (
                "/__orqella/native/shim/test-key",
                "/__orqella/native/shim/[REDACTED]",
            ),
            ("#orqella_bootstrap=local", "#orqella_bootstrap=[REDACTED]"),
            ("orqella_session=abc", "orqella_session=[REDACTED]"),
            (
                "X-Orqella-Bootstrap: abc",
                "X-Orqella-Bootstrap: [REDACTED]",
            ),
        ];
        for (input, expected) in cases {
            let redacted = redact_text(input);
            assert_eq!(redacted, expected, "input: {input}");
        }
        let private_key = "-----BEGIN OPENSSH PRIVATE KEY-----\nsecret-key-material\n-----END OPENSSH PRIVATE KEY-----";
        let redacted = redact_text(private_key);
        assert_eq!(redacted, "[REDACTED PRIVATE KEY]");
        assert!(!redacted.contains("secret-key-material"));
    }

    #[test]
    fn diagnostics_bundle_contains_redacted_logs() {
        let diagnostics = Diagnostics {
            app_version: "0.1.0".into(),
            platform: "linux x86_64".into(),
            mode: "local".into(),
            shell_url: Some("http://127.0.0.1:19477/".into()),
            hub_version: Some("0.1.0".into()),
            webview: Some("WebKitGTK".into()),
            log_file: Some("/tmp/orqella.log".into()),
        };
        let bundle = diagnostics_bundle(
            &diagnostics,
            "connected with token=super-secret\nAuthorization: Bearer abc.def\nok",
        );
        assert!(bundle.contains("\"app_version\": \"0.1.0\""));
        assert!(bundle.contains("token=[REDACTED]"));
        assert!(bundle.contains("Authorization: [REDACTED]"));
        assert!(!bundle.contains("super-secret"));
        assert!(!bundle.contains("abc.def"));
        assert!(bundle.contains("\nok"));
    }

    #[test]
    fn writes_diagnostics_bundle_to_disk() {
        let directory =
            std::env::temp_dir().join(format!("orqella-diagnostics-test-{}", std::process::id()));
        let path = directory.join("bundle.txt");
        let diagnostics = Diagnostics {
            app_version: "0.1.0".into(),
            platform: "linux x86_64".into(),
            mode: "local".into(),
            shell_url: None,
            hub_version: None,
            webview: None,
            log_file: None,
        };
        write_diagnostics_bundle(&path, &diagnostics, "secret=one").unwrap();
        let value = std::fs::read_to_string(&path).unwrap();
        assert!(value.contains("Orqella desktop diagnostics"));
        assert!(!value.contains("one"));
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn redacting_writer_flushes_partial_lines() {
        let mut output = Vec::new();
        {
            let mut writer = RedactingWriter::new(&mut output);
            writer.write_all(b"token=abc").unwrap();
            writer.flush().unwrap();
        }
        assert_eq!(String::from_utf8(output).unwrap(), "token=[REDACTED]\n");
    }

    #[test]
    fn redacting_writer_hides_multiline_private_keys() {
        let mut output = Vec::new();
        {
            let mut writer = RedactingWriter::new(&mut output);
            writer
                .write_all(b"before\n-----BEGIN OPENSSH PRIVATE KEY-----\nsecret-material\n-----END OPENSSH PRIVATE KEY-----\nafter\n")
                .unwrap();
            writer.flush().unwrap();
        }
        let value = String::from_utf8(output).unwrap();
        assert!(value.contains("before"));
        assert!(value.contains("after"));
        assert!(value.contains("[REDACTED PRIVATE KEY]"));
        assert!(!value.contains("secret-material"));
    }

    #[test]
    fn safe_external_urls_are_http_or_https_only() {
        assert_eq!(
            safe_external_url("https://example.com/a?b=1&c=2").as_deref(),
            Some("https://example.com/a?b=1&c=2")
        );
        assert!(safe_external_url("javascript:alert(1)").is_none());
        assert!(safe_external_url("file:///tmp/x").is_none());
        assert!(safe_external_url("https://user:pass@example.com/").is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn external_helpers_use_host_libraries() {
        let mut command = std::process::Command::new("xdg-open");
        use_host_libraries(&mut command);
        let removals = command
            .get_envs()
            .map(|(key, value)| (key.to_string_lossy().into_owned(), value.is_none()))
            .collect::<Vec<_>>();
        assert!(removals.contains(&("LD_LIBRARY_PATH".to_string(), true)));
        assert!(removals.contains(&("LD_PRELOAD".to_string(), true)));
    }

    #[test]
    fn app_origin_hosts_are_namespaced_and_stable() {
        assert!(canonical_host_allowed("orqella.localhost"));
        assert!(canonical_host_allowed("opencode.orqella.localhost"));
        assert!(!canonical_host_allowed("opencode.evil.example"));
        assert!(proxy_host_allowed(
            "opencode.orqella.localhost",
            "orqella.localhost"
        ));
        assert!(!proxy_host_allowed("evil.example", "orqella.localhost"));
        assert_eq!(stable_hub_label("target-a"), stable_hub_label("target-a"));
        assert_ne!(stable_hub_label("target-a"), stable_hub_label("target-b"));
        assert_eq!(
            profile_origin_namespace("target-a"),
            profile_origin_namespace("target-a")
        );
        assert_ne!(profile_origin_namespace("target-a"), 0);
        assert_eq!(profile_origin_namespace("local"), 0);
        assert!(valid_dns_label("opencode-1"));
        assert!(!valid_dns_label("bad_host"));
    }

    #[cfg(unix)]
    #[test]
    fn private_files_and_directories_use_restricted_modes() {
        use std::os::unix::fs::PermissionsExt;
        let root =
            std::env::temp_dir().join(format!("orqella-private-mode-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        create_private_dir(&root).unwrap();
        let file = root.join("profile.json");
        write_private_file(&file, b"{}").unwrap();
        assert_eq!(
            std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn host_names_are_validated_without_accepting_empty_labels() {
        assert!(valid_host_name("orqella.localhost"));
        assert!(valid_host_name("opencode.node-1.orqella.localhost"));
        assert!(!valid_host_name(""));
        assert!(!valid_host_name(".orqella.localhost"));
        assert!(!valid_host_name("orqella.localhost."));
        assert!(!valid_host_name("orqella..localhost"));
        assert!(!valid_host_name("bad_host.localhost"));
        assert!(!valid_host_name(&format!("{}.localhost", "a".repeat(64))));
        assert!(proxy_host_allowed(
            "opencode.node-1.orqella.localhost",
            "orqella.localhost"
        ));
        assert!(!proxy_host_allowed(
            "opencode.evil.example",
            "orqella.localhost"
        ));
    }

    #[test]
    fn profile_namespaces_and_labels_are_stable_and_distinct() {
        assert_eq!(profile_origin_namespace("local"), 0);
        assert_eq!(
            profile_origin_namespace("target-a"),
            profile_origin_namespace("target-a")
        );
        assert_ne!(profile_origin_namespace("target-a"), 0);
        assert_eq!(profile_browser_label("local"), None);
        assert_eq!(
            profile_browser_label("target-a"),
            Some(stable_hub_label("target-a"))
        );
        assert!(
            profile_browser_label("target-a")
                .unwrap()
                .starts_with("hub-")
        );
        assert_eq!(
            app_origin_key("target-a", "opencode", "OpenCode.Orqella.Localhost"),
            "target-a|opencode|opencode.orqella.localhost"
        );
    }

    #[test]
    fn finds_the_session_cookie_among_other_set_cookie_headers() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.append(
            reqwest::header::SET_COOKIE,
            reqwest::header::HeaderValue::from_static("theme=dark; Path=/"),
        );
        headers.append(
            reqwest::header::SET_COOKIE,
            reqwest::header::HeaderValue::from_static(
                "orqella_session=abc123; Path=/; HttpOnly; SameSite=Strict",
            ),
        );
        assert_eq!(
            session_cookie(&headers).as_deref(),
            Some("orqella_session=abc123")
        );
        assert_eq!(session_cookie(&reqwest::header::HeaderMap::new()), None);
    }

    #[test]
    fn desktop_csp_does_not_allow_eval() {
        let config = include_str!("../tauri.conf.json");
        assert!(!config.contains("unsafe-eval"));
        assert!(config.contains("connect-src ipc: http://ipc.localhost"));
    }

    #[test]
    fn zoom_steps_stop_at_browser_limits_and_reset() {
        assert_eq!(DEFAULT_ZOOM_INDEX, 7);
        assert_eq!(ZOOM_LEVELS[DEFAULT_ZOOM_INDEX], 1.0);
        assert_eq!(zoom_index_after(DEFAULT_ZOOM_INDEX, 1), 8);
        assert_eq!(zoom_index_after(DEFAULT_ZOOM_INDEX, -1), 6);
        assert_eq!(zoom_index_after(0, -3), 0);
        assert_eq!(
            zoom_index_after(ZOOM_LEVELS.len() - 1, 4),
            ZOOM_LEVELS.len() - 1
        );
        assert_eq!(zoom_index_after(3, 0), DEFAULT_ZOOM_INDEX);
        assert_eq!(zoom_index_after(0, i32::MIN), 0);
    }

    #[test]
    fn zoom_script_is_ready_for_every_frame() {
        let script = zoom_shortcut_script();
        assert!(!script.contains("__ORQELLA_IS_MACOS__"));
        assert!(script.contains("orqella:zoom"));
        assert!(script.contains("zoom_page"));
        assert!(script.contains("addEventListener('wheel'"));
        assert!(script.contains("addEventListener('keydown'"));
    }

    #[test]
    fn remote_zoom_capability_only_reaches_loopback_origins() {
        let capability: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/main-remote-zoom.json"))
                .expect("parse remote zoom capability");
        assert_eq!(capability["local"], serde_json::json!(false));
        assert_eq!(
            capability["permissions"],
            serde_json::json!(["allow-zoom-page"])
        );
        let patterns = capability["remote"]["urls"]
            .as_array()
            .expect("remote urls")
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .expect("url pattern")
                    .parse::<tauri::utils::url::UrlPattern>()
                    .expect("valid url pattern")
            })
            .collect::<Vec<_>>();
        let covered = |value: &str| {
            let url = url::Url::parse(value).expect("url");
            patterns.iter().any(|pattern| pattern.test(&url))
        };
        for url in [
            "http://127.0.0.1:19477/",
            "http://localhost:19477/",
            "http://orqella.localhost:19477/",
            "http://opencode.orqella.localhost:8810/",
            "http://orqella.local:19477/",
            "http://opencode.hub-3f.orqella.local:54421/",
            "http://peer-3-4.orqella-app.local:54421/",
        ] {
            assert!(covered(url), "{url} must be covered by the zoom capability");
        }
        for url in [
            "https://127.0.0.1:19477/",
            "http://198.51.100.7:8810/",
            "http://example.com/",
            "http://127.0.0.1.example.com:19477/",
        ] {
            assert!(!covered(url), "{url} must not reach the zoom command");
        }
    }

    #[test]
    fn live_settings_only_loads_the_bundled_document() {
        let state = AppState::new();
        let page = local_page_url(&state, "settings.html").unwrap();
        assert!(settings_page_allowed(&page));
        for value in [
            "index.html",
            "settings.html?next=other",
            "settings.html#other",
            "http://127.0.0.1:19477/settings.html",
            "https://example.org/settings.html",
        ] {
            assert!(!settings_page_allowed(&page.join(value).unwrap()));
        }
    }

    #[test]
    fn windows_keeps_only_bundled_main_pages_inside_the_webview() {
        let state = AppState::new();
        for path in ["", "index.html", "settings.html"] {
            let url = url::Url::parse(&format!("http://tauri.localhost/{path}")).unwrap();
            assert!(windows_bundled_page("main", &url));
            assert!(!windows_bundled_page("app", &url));
            assert!(!desktop_navigation_allowed(&state, &url));
        }
        for value in [
            "http://tauri.localhost:9477/",
            "http://tauri.localhost.example/index.html",
            "http://user@tauri.localhost/",
            "http://tauri.localhost/settings.html?next=other",
            "http://tauri.localhost/#fragment",
            "http://tauri.localhost/another.html",
            "https://tauri.localhost/",
        ] {
            assert!(!windows_bundled_page(
                "main",
                &url::Url::parse(value).unwrap()
            ));
        }
    }

    #[tokio::test]
    async fn navigation_allows_only_the_gateway_and_app_origins() {
        let state = AppState::new();
        *state.gateway_origin.lock().unwrap() = Some("http://127.0.0.1:19477".to_string());
        let allowed =
            |value: &str| desktop_navigation_allowed(&state, &url::Url::parse(value).unwrap());
        assert!(allowed("http://127.0.0.1:19477/"));
        assert!(!allowed("http://127.0.0.1:9999/"));
        assert!(!allowed("http://127.0.0.2:8810/"));
        let gateway = Gateway::start(GatewayConfig::local(0)).await.unwrap();
        *state.navigation_origins.lock().unwrap() = gateway.app_origins();
        let origin = gateway
            .lease_app_origin("laptop", "home", "home.laptop.orqella.localhost")
            .await
            .unwrap();
        assert!(allowed(&format!("{origin}files")));
        assert!(!allowed(&origin.replace("http:", "https:")));
        *state.navigation_origins.lock().unwrap() = Default::default();
        assert!(!allowed(&origin));
        gateway.stop().await;
        assert!(!allowed("https://example.com/"));
    }

    #[test]
    fn new_window_actions_route_links_without_opening_webviews() {
        let state = AppState::new();
        *state.gateway_origin.lock().unwrap() = Some("http://127.0.0.1:19477".to_string());
        let action = |value: &str| new_window_action(&state, &url::Url::parse(value).unwrap());
        assert_eq!(
            action("http://127.0.0.1:19477/settings"),
            NewWindowAction::Navigate
        );
        assert_eq!(
            action("https://github.com/orqella/orqella"),
            NewWindowAction::External
        );
        assert_eq!(action("http://example.com/"), NewWindowAction::External);
        assert_eq!(action("about:blank"), NewWindowAction::Ignore);
        assert_eq!(
            action("tauri://localhost/index.html"),
            NewWindowAction::Ignore
        );
        assert_eq!(action("file:///tmp/x"), NewWindowAction::Ignore);
        assert_eq!(action("mailto:dev@example.com"), NewWindowAction::Ignore);
        assert_eq!(
            action(
                "https://dreamboothy.firebaseapp.com/__/auth/iframe?apiKey=x&parent=http%3A%2F%2F127.0.0.4%3A19477"
            ),
            NewWindowAction::Ignore
        );
        assert_eq!(
            action("https://dreamboothy.firebaseapp.com/__/auth/handler?apiKey=x"),
            NewWindowAction::External
        );
        assert_eq!(
            action("https://example.com/__/auth/iframe"),
            NewWindowAction::External
        );
    }

    #[test]
    fn permission_origins_match_exactly() {
        let origin = "http://127.0.0.1:19477";
        assert!(same_http_origin(
            &url::Url::parse("http://127.0.0.1:19477/app").unwrap(),
            origin,
        ));
        assert!(!same_http_origin(
            &url::Url::parse("http://127.0.0.1:8810/").unwrap(),
            origin,
        ));
        assert!(!same_http_origin(
            &url::Url::parse("http://127.0.0.2:19477/").unwrap(),
            origin,
        ));
    }

    #[test]
    fn download_filenames_handle_reserved_names_and_missing_segments() {
        let root = url::Url::parse("http://127.0.0.1:19477/").unwrap();
        assert_eq!(download_filename(&root), "download");
        let dotted = url::Url::parse("http://127.0.0.1:19477/file...").unwrap();
        assert_eq!(download_filename(&dotted), "file");
        let reserved = url::Url::parse("http://127.0.0.1:19477/LPT9.txt").unwrap();
        assert_eq!(download_filename(&reserved), "_LPT9.txt");
        let unicode = url::Url::parse("http://127.0.0.1:19477/r%C3%A9sum%C3%A9.pdf").unwrap();
        assert_eq!(download_filename(&unicode), "résumé.pdf");
        let slash = url::Url::parse("http://127.0.0.1:19477/one%2Ftwo.txt").unwrap();
        assert_eq!(download_filename(&slash), "one_two.txt");
    }

    #[tokio::test]
    async fn scoped_connection_snapshot_is_monotonic_and_runtime_stays_lazy() {
        let state = AppState::new();
        assert!(!state.scoped_host.is_initialized().await);
        let initial = state.scoped_connection.snapshot();
        assert_eq!(initial.profile_generation, 1);
        assert_eq!(initial.connection_epoch, 0);
        assert_eq!(initial.kind, ConnectionKind::Disconnected);
        assert_eq!(initial.machine, None);

        assert_eq!(state.scoped_profile_changed().await, 2);
        let loaded = state.scoped_connection.snapshot();
        assert_eq!(loaded.profile_generation, 2);
        assert_eq!(loaded.connection_epoch, 1);
        assert_eq!(loaded.kind, ConnectionKind::Disconnected);

        state
            .scoped_publish_local("studio".into(), Some(uuid::Uuid::new_v4()))
            .await;
        let local = state.scoped_connection.snapshot();
        assert_eq!(local.connection_epoch, 2);
        assert_eq!(local.kind, ConnectionKind::Local);
        assert_eq!(local.machine.as_deref(), Some("studio"));

        state
            .scoped_publish_unavailable(ConnectionKind::Disconnected, None)
            .await;
        let disconnected = state.scoped_connection.snapshot();
        assert_eq!(disconnected.connection_epoch, 3);
        assert_eq!(disconnected.kind, ConnectionKind::Disconnected);
        assert_eq!(disconnected.machine, None);

        state
            .scoped_publish_unavailable(ConnectionKind::UnsupportedRemote, Some("remote".into()))
            .await;
        let remote = state.scoped_connection.snapshot();
        assert_eq!(remote.connection_epoch, 4);
        assert_eq!(remote.kind, ConnectionKind::UnsupportedRemote);
        assert_eq!(remote.machine.as_deref(), Some("remote"));

        state
            .scoped_publish_local("studio".into(), Some(uuid::Uuid::new_v4()))
            .await;
        let reconnected = state.scoped_connection.snapshot();
        assert_eq!(reconnected.connection_epoch, 5);
        assert_eq!(reconnected.profile_generation, 2);
        assert_eq!(reconnected.kind, ConnectionKind::Local);
        assert_eq!(reconnected.machine.as_deref(), Some("studio"));
        assert!(!state.scoped_host.is_initialized().await);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn native_scoped_windows_keep_the_launcher_alive_until_released() {
        let state = AppState::new();
        assert!(!native_windows_keep_launcher_alive(&state));
        acquire_native_window(&state);
        assert!(native_windows_keep_launcher_alive(&state));
        acquire_native_window(&state);
        release_native_window(&state);
        assert!(native_windows_keep_launcher_alive(&state));
        release_native_window(&state);
        assert!(!native_windows_keep_launcher_alive(&state));
    }
}

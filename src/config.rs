use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub const DEFAULT_PORT: u16 = 9477;
pub const DEFAULT_HOST: &str = "orqella.localhost";

/// Current on-disk config format. Increment when adding a one-time migration.
const CONFIG_VERSION: u32 = 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// On-disk config format version. Orqella uses this to run one-time
    /// migrations; it is not a user setting.
    #[serde(default)]
    pub config_version: u32,
    /// Stable identity for this Orqella installation. It is the canonical
    /// machine id used by Direct pairing and by multi-route peer resolution.
    #[serde(default)]
    pub machine_id: String,
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub agent: AgentConfig,
    #[serde(default = "default_proxy_mounts")]
    pub proxy: Vec<ProxyConfig>,
    /// Paired remote machines.
    #[serde(default)]
    pub peers: Vec<PeerConfig>,
    /// Tailscale Direct transport settings.
    #[serde(default)]
    pub tailnet: TailnetConfig,
    /// Opt-in Streamable HTTP MCP endpoint on the daemon's loopback listener.
    #[serde(default)]
    pub mcp: McpHttpConfig,
    #[serde(default)]
    pub audit: AuditConfig,
    #[serde(default)]
    pub modules: ModulesConfig,
    #[serde(default)]
    pub sidecar: SidecarPolicy,
    #[serde(default)]
    pub trusted_module_keys: Vec<TrustedKey>,
    #[serde(default)]
    pub onboarding: OnboardingConfig,
    #[serde(default)]
    pub update: UpdateConfig,
    #[serde(default)]
    pub shell: ShellConfig,
    #[serde(default = "default_theme")]
    pub theme: String,
    // Even selecting the same theme again supersedes in-flight generation.
    // A restart invalidates stale picker snapshots without changing config.toml.
    #[serde(skip, default = "uuid::Uuid::new_v4")]
    pub theme_revision: uuid::Uuid,
    #[serde(default)]
    pub peer_token: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_bind")]
    pub bind: String,
    #[serde(default = "default_true")]
    pub dashboard: bool,
    #[serde(default = "default_canonical_host")]
    pub canonical_host: String,
    /// Explicitly allow binding to a non-loopback address. This does not
    /// enable TLS or grant a browser session.
    #[serde(default)]
    pub allow_remote: bool,
    /// Optional external shell directory (development / hotfix use). When set
    /// and it contains `index.html`, it takes precedence over installed
    /// bundles and the embedded shell. `ORQELLA_WEB_DIR` overrides this.
    #[serde(default)]
    pub web_dir: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentViewerConfig {
    /// `module` for an Orqella module page, `app` for a configured proxy
    /// mount, `url` for an external conversation URL, or empty to infer.
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub module: String,
    #[serde(default)]
    pub mount: String,
    /// Path template for an app viewer. `{session}` is replaced with the
    /// conversation id; defaults to `/`.
    #[serde(default)]
    pub path: String,
    /// URL template for an external viewer. `{session}` is replaced with the
    /// conversation id.
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(flatten)]
    pub(crate) extra: BTreeMap<String, toml::Value>,
}

impl AgentViewerConfig {
    fn is_empty(&self) -> bool {
        self.kind.trim().is_empty()
            && self.module.trim().is_empty()
            && self.mount.trim().is_empty()
            && self.path.trim().is_empty()
            && self.url.trim().is_empty()
            && self.title.trim().is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentConfig {
    /// Metadata for the Settings picker. Command and args remain authoritative.
    #[serde(default)]
    pub preset: String,
    #[serde(default = "default_agent_command")]
    pub command: String,
    #[serde(default = "default_agent_args")]
    pub args: Vec<String>,
    /// Extra environment for the agent CLI. Values may use `${VAR}` to read a
    /// secret from the daemon environment instead of storing it in config.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Stop the agent process after this many seconds. `0` (the default)
    /// leaves it running until it exits, so long module builds are not
    /// reported as failed while the harness is still working.
    #[serde(default = "default_agent_timeout")]
    pub timeout_secs: u64,
    /// Where to open the conversation created by the agent.
    #[serde(default)]
    pub viewer: AgentViewerConfig,
    // Preserve newer file settings, but never project unrecognized keys into
    // the public API, module hook results, or a support bundle.
    #[serde(flatten)]
    pub(crate) extra: BTreeMap<String, toml::Value>,
}

impl AgentConfig {
    pub(crate) fn known_settings(&self) -> Self {
        let mut known = self.clone();
        known.extra.clear();
        known.viewer.extra.clear();
        known
    }

    pub fn effective_preset(&self) -> String {
        let preset = self.preset.trim();
        if !preset.is_empty() {
            return preset.to_string();
        }
        let name = Path::new(&self.command)
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        match name.as_str() {
            "opencode" => "opencode",
            "codex" => "codex",
            "claude" => "claude",
            "gemini" => "gemini",
            _ => "custom",
        }
        .to_string()
    }

    /// Resolve the configured conversation viewer, falling back to the
    /// optional Agent Harness module for built-in presets.
    pub fn resolved_viewer(&self) -> Option<AgentViewerConfig> {
        if !self.viewer.is_empty() {
            let mut viewer = self.viewer.clone();
            viewer.extra.clear();
            viewer.kind = viewer.kind.trim().to_string();
            viewer.module = viewer.module.trim().to_string();
            viewer.mount = viewer.mount.trim().to_string();
            viewer.path = viewer.path.trim().to_string();
            viewer.url = viewer.url.trim().to_string();
            viewer.title = viewer.title.trim().to_string();
            if viewer.kind.eq_ignore_ascii_case("none") {
                return None;
            }
            let kind = if !viewer.kind.is_empty() {
                viewer.kind.to_ascii_lowercase()
            } else if !viewer.url.is_empty() {
                "url".to_string()
            } else if !viewer.module.is_empty() {
                "module".to_string()
            } else if !viewer.mount.is_empty() {
                "app".to_string()
            } else {
                return None;
            };
            if kind == "url" {
                if viewer.url.is_empty() {
                    return None;
                }
                viewer.kind = "url".to_string();
                if viewer.title.is_empty() {
                    viewer.title = "Conversation".to_string();
                }
                return Some(viewer);
            }
            if kind == "module" {
                if viewer.module.is_empty() {
                    return None;
                }
                viewer.kind = "module".to_string();
                if viewer.path.is_empty() {
                    viewer.path = "/".to_string();
                }
                if viewer.title.is_empty() {
                    viewer.title = viewer.module.clone();
                }
                return Some(viewer);
            }
            if kind == "app" {
                if viewer.mount.is_empty() {
                    return None;
                }
                viewer.kind = "app".to_string();
                if viewer.path.is_empty() {
                    viewer.path = "/".to_string();
                }
                if viewer.title.is_empty() {
                    viewer.title = viewer.mount.clone();
                }
                return Some(viewer);
            }
            return None;
        }
        // Preset defaults point at the Agent Harness module, which owns the
        // per-harness registry, session index, and conversation UI. The path
        // carries the preset id so the module can route without guessing.
        let preset = self.effective_preset();
        let (title, path) = match preset.as_str() {
            "opencode" => (
                "OpenCode",
                "/?harness=opencode&session={session}&cwd={root}".to_string(),
            ),
            "codex" => (
                "Codex",
                "/?harness=codex&session={session}&cwd={root}".to_string(),
            ),
            "claude" => (
                "Claude Code",
                "/?harness=claude&session={session}&cwd={root}".to_string(),
            ),
            "gemini" => (
                "Gemini CLI",
                "/?harness=gemini&session={session}&cwd={root}".to_string(),
            ),
            "custom" => ("Conversation", "/?session={session}&cwd={root}".to_string()),
            _ => return None,
        };
        Some(AgentViewerConfig {
            kind: "module".to_string(),
            module: "agent-harness".to_string(),
            mount: String::new(),
            path,
            title: title.to_string(),
            url: String::new(),
            extra: BTreeMap::new(),
        })
    }

    /// Resolve `${VAR}` and `$VAR` references from the daemon environment.
    /// Missing variables are omitted so the CLI can fall back to its own auth.
    pub fn resolved_env(&self) -> Vec<(String, String)> {
        self.env
            .iter()
            .filter_map(|(key, value)| {
                let value = value.trim();
                let name = value
                    .strip_prefix("${")
                    .and_then(|value| value.strip_suffix('}'))
                    .or_else(|| value.strip_prefix('$'))
                    .filter(|name| !name.is_empty());
                match name {
                    Some(name) => std::env::var(name).ok().map(|value| (key.clone(), value)),
                    None => Some((key.clone(), value.to_string())),
                }
            })
            .collect()
    }
}

pub fn agent_presets() -> Vec<serde_json::Value> {
    vec![
        serde_json::json!({
            "id": "opencode",
            "name": "OpenCode",
            "command": "opencode",
            "args": ["run", "--auto", "--format", "json"],
            "hint": "Uses OpenCode's configured providers."
        }),
        serde_json::json!({
            "id": "codex",
            "name": "Codex CLI",
            "command": "codex",
            "args": ["-a", "never", "exec", "--skip-git-repo-check", "--json", "--sandbox", "workspace-write"],
            "hint": "OpenAI Codex CLI. Use --oss/--local-provider or its config for custom providers."
        }),
        serde_json::json!({
            "id": "claude",
            "name": "Claude Code",
            "command": "claude",
            "args": ["-p", "--dangerously-skip-permissions", "--output-format", "text"],
            "hint": "Claude Code non-interactive. Supports ANTHROPIC_BASE_URL/ANTHROPIC_AUTH_TOKEN."
        }),
        serde_json::json!({
            "id": "gemini",
            "name": "Gemini CLI",
            "command": "gemini",
            "args": ["--prompt", "{prompt}", "--yolo", "--output-format", "json"],
            "hint": "Gemini CLI non-interactive mode. Sign in with `gemini` first."
        }),
        serde_json::json!({
            "id": "custom",
            "name": "Custom harness",
            "command": "",
            "args": [],
            "hint": "Any CLI harness. Prompt is appended as the final arg, or use {prompt} in an argument."
        }),
    ]
}

pub fn preset_defaults(preset: &str) -> Option<(&'static str, Vec<String>)> {
    match preset {
        "opencode" => Some((
            "opencode",
            vec![
                "run".into(),
                "--auto".into(),
                "--format".into(),
                "json".into(),
            ],
        )),
        "codex" => Some((
            "codex",
            vec![
                "-a".into(),
                "never".into(),
                "exec".into(),
                "--skip-git-repo-check".into(),
                "--json".into(),
                "--sandbox".into(),
                "workspace-write".into(),
            ],
        )),
        "claude" => Some((
            "claude",
            vec![
                "-p".into(),
                "--dangerously-skip-permissions".into(),
                "--output-format".into(),
                "text".into(),
            ],
        )),
        "gemini" => Some((
            "gemini",
            vec![
                "--prompt".into(),
                "{prompt}".into(),
                "--yolo".into(),
                "--output-format".into(),
                "json".into(),
            ],
        )),
        _ => None,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for AuditConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustedKey {
    pub public_key: String,
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SidecarPolicy {
    #[serde(default = "default_sidecar_sandbox")]
    pub sandbox: bool,
    #[serde(default = "default_sidecar_memory")]
    pub max_memory_mb: u64,
}

impl Default for SidecarPolicy {
    fn default() -> Self {
        Self {
            sandbox: default_sidecar_sandbox(),
            max_memory_mb: default_sidecar_memory(),
        }
    }
}

fn default_sidecar_sandbox() -> bool {
    cfg!(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "windows"
    ))
}
fn default_sidecar_memory() -> u64 {
    8192
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModulesConfig {
    /// Static module index consumed by Settings → Install module.
    #[serde(default = "default_module_index_url")]
    pub index_url: String,
    /// Additional catalogs, never fallback sources for an existing install.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub indexes: Vec<String>,
}

impl Default for ModulesConfig {
    fn default() -> Self {
        Self {
            index_url: default_module_index_url(),
            indexes: Vec::new(),
        }
    }
}

pub const OFFICIAL_MODULE_INDEX_URL: &str =
    "https://raw.githubusercontent.com/orqella/orqella-module-index/main/index.json";

fn default_module_index_url() -> String {
    OFFICIAL_MODULE_INDEX_URL.into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateConfig {
    /// GitHub repository that publishes daemon releases, as `owner/repo`.
    #[serde(default = "default_update_repository")]
    pub repository: String,
    /// Trusted minisign public key (base64 or a `.pub` path). The official
    /// repository defaults to the built-in key. Signed hashes are mandatory.
    #[serde(default)]
    pub public_key: String,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            repository: default_update_repository(),
            public_key: String::new(),
        }
    }
}

fn default_update_repository() -> String {
    "orqella/orqella".into()
}

/// Dashboard shell bundle distribution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShellConfig {
    /// Check the shell release repository in the background.
    #[serde(default = "default_true")]
    pub auto_check: bool,
    /// Install a compatible bundle automatically after a background check.
    /// Off by default: a shell runs with the privileged session.
    #[serde(default)]
    pub auto_apply: bool,
    /// GitHub repository that publishes shell bundles, as `owner/repo`.
    #[serde(default = "default_shell_repository")]
    pub repository: String,
    /// Optional minisign public key for shell bundles. Falls back to
    /// `[update] public_key`.
    #[serde(default)]
    pub public_key: String,
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            auto_check: true,
            auto_apply: false,
            repository: default_shell_repository(),
            public_key: String::new(),
        }
    }
}

fn default_shell_repository() -> String {
    "orqella/orqella-shell".into()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OnboardingConfig {
    #[serde(default)]
    pub completed: bool,
}

/// Tailscale Direct transport settings.
///
/// The runtime manager lands in a later phase; keeping this in config v3 now
/// lets route records and enable/disable state survive upgrades.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TailnetConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Dedicated tailnet HTTPS port for the Orqella Serve entry. Do not use
    /// 443 so an existing user Serve configuration is never overwritten.
    #[serde(default = "default_tailnet_serve_port")]
    pub serve_port: u16,
    /// Configure Orqella's Serve entry when Direct is enabled.
    #[serde(default = "default_true")]
    pub auto_serve: bool,
    /// Allow a browser arriving through Tailscale Serve to exchange a verified
    /// tailnet identity for a privileged Orqella session. Set it to false to
    /// disable the Serve browser exchange entirely.
    #[serde(default = "default_true")]
    pub browser_control: bool,
    /// Empty accepts verified logins allowed by the Serve ACL. A nonempty
    /// list restricts every login, including the hub owner's.
    #[serde(default)]
    pub browser_users: Vec<String>,
    /// Explicit, operator-owned service hostnames for independent mobile
    /// web apps. One FQDN per local mount. Never configured by a module.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub home_apps: Vec<HomeApp>,
    /// Discover every Orqella hub on the tailnet and authorize peer API
    /// requests by verified Tailscale Serve identity. Tailscale ACLs decide
    /// which machines can reach this hub's Serve port; Orqella pairing is not
    /// required for fleet machines. Pairing remains available for routes that
    /// do not use Tailscale.
    #[serde(default = "default_true")]
    pub fleet: bool,
}

impl Default for TailnetConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            serve_port: default_tailnet_serve_port(),
            auto_serve: true,
            browser_control: true,
            browser_users: Vec::new(),
            home_apps: Vec::new(),
            fleet: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HomeApp {
    pub mount: String,
    pub host: String,
    pub machine_id: String,
    #[serde(default)]
    pub module: Option<String>,
    #[serde(default)]
    pub app_host: String,
    #[serde(default)]
    pub upstream: String,
}

fn default_tailnet_serve_port() -> u16 {
    9443
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpHttpConfig {
    /// Mount Streamable HTTP MCP at `/mcp` on the daemon listener.
    #[serde(default)]
    pub enabled: bool,
    /// Capability profile for HTTP MCP clients: read, dev, or admin.
    #[serde(default = "default_mcp_profile")]
    pub profile: String,
}

impl Default for McpHttpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            profile: default_mcp_profile(),
        }
    }
}

fn default_mcp_profile() -> String {
    "read".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProxyConfig {
    pub id: String,
    #[serde(default)]
    pub title: String,
    pub base_url: String,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default = "default_true")]
    pub websocket: bool,
    /// Allow this upstream to be framed by the Orqella app surface. Only use
    /// this for a trusted app that sends X-Frame-Options/CSP frame-ancestors.
    #[serde(default)]
    pub frame: bool,
    /// Present the upstream's own origin instead of the browser's. For
    /// loopback apps that reject a foreign Host/Origin pair (CSWSH checks),
    /// such as ComfyUI. The proxy is the authenticated boundary, so this does
    /// not widen access beyond what the mount already grants.
    #[serde(default)]
    pub rewrite_origin: bool,
}

/// How a peer route reaches another machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PeerTransport {
    /// The user's Tailscale tailnet.
    #[default]
    Tailnet,
    /// A same-LAN direct route.
    Direct,
}

impl PeerTransport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tailnet => "tailnet",
            Self::Direct => "direct",
        }
    }

    pub fn default_priority(self) -> u8 {
        match self {
            Self::Direct => 0,
            Self::Tailnet => 10,
        }
    }
}

/// One transport route to a remote machine.
///
/// `id` is unique per route; `machine_id` is the canonical machine identity.
/// Multiple routes may share a `machine_id`; the runtime resolves them to one
/// `MachineView`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerConfig {
    pub id: String,
    #[serde(default)]
    pub machine_id: String,
    pub name: String,
    #[serde(default)]
    pub transport: PeerTransport,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub token: String,
    #[serde(default = "default_peer_priority")]
    pub priority: u8,
    /// Tailscale node id for `transport = "tailnet"`; used to refresh the
    /// route URL when the node's MagicDNS name changes.
    #[serde(default)]
    pub tailnet_node_id: String,
}

impl PeerConfig {
    pub fn is_pair_route(&self) -> bool {
        !self.machine_id.is_empty()
            && self.id.strip_prefix("pair-") == Some(self.machine_id.as_str())
    }

    /// Backward-compatible machine identity for pre-v3 route records.
    pub fn effective_machine_id(&self) -> &str {
        if self.machine_id.trim().is_empty() {
            &self.id
        } else {
            &self.machine_id
        }
    }
}

fn default_peer_priority() -> u8 {
    PeerTransport::default().default_priority()
}

#[derive(Debug, Clone)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub config_file: PathBuf,
    pub state_file: PathBuf,
    pub modules_dir: PathBuf,
    pub workshop_dir: PathBuf,
    pub logs_dir: PathBuf,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            config_version: CONFIG_VERSION,
            machine_id: String::new(),
            server: ServerConfig::default(),
            agent: AgentConfig::default(),
            proxy: default_proxy_mounts(),
            peers: Vec::new(),
            tailnet: TailnetConfig::default(),
            mcp: McpHttpConfig::default(),
            audit: AuditConfig::default(),
            modules: ModulesConfig::default(),
            sidecar: SidecarPolicy::default(),
            trusted_module_keys: Vec::new(),
            onboarding: OnboardingConfig::default(),
            update: UpdateConfig::default(),
            shell: ShellConfig::default(),
            theme: default_theme(),
            theme_revision: uuid::Uuid::new_v4(),
            peer_token: None,
        }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            bind: default_bind(),
            dashboard: true,
            canonical_host: default_canonical_host(),
            allow_remote: false,
            web_dir: None,
        }
    }
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            preset: "opencode".into(),
            command: default_agent_command(),
            args: default_agent_args(),
            env: BTreeMap::new(),
            timeout_secs: default_agent_timeout(),
            viewer: AgentViewerConfig::default(),
            extra: BTreeMap::new(),
        }
    }
}

fn default_port() -> u16 {
    DEFAULT_PORT
}
fn default_bind() -> String {
    "127.0.0.1".into()
}
fn default_true() -> bool {
    true
}
fn default_canonical_host() -> String {
    DEFAULT_HOST.into()
}
fn default_theme() -> String {
    crate::theme::default_theme().into()
}
fn default_agent_command() -> String {
    "opencode".into()
}
fn default_agent_args() -> Vec<String> {
    vec![
        "run".into(),
        "--auto".into(),
        "--format".into(),
        "json".into(),
    ]
}
fn default_agent_timeout() -> u64 {
    0
}

fn default_proxy_mounts() -> Vec<ProxyConfig> {
    Vec::new()
}

impl Paths {
    pub fn discover() -> Result<Self> {
        if let Some(root) = std::env::var_os("ORQELLA_HOME") {
            let root = PathBuf::from(root);
            return Self::from_root(&root);
        }
        let config_dir = dirs::config_dir()
            .context("could not find the platform config directory")?
            .join("orqella");
        let data_dir = dirs::data_local_dir()
            .context("could not find the platform data directory")?
            .join("orqella");
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("orqella-runtime"))
            .join("orqella");
        Self::from_parts(config_dir, data_dir, runtime_dir)
    }

    /// Portable layout used by `ORQELLA_HOME` and tests:
    /// `<root>/config`, `<root>/data`, and `<root>/run`.
    pub fn from_root(root: &Path) -> Result<Self> {
        Self::from_parts(root.join("config"), root.join("data"), root.join("run"))
    }

    fn from_parts(config_dir: PathBuf, data_dir: PathBuf, runtime_dir: PathBuf) -> Result<Self> {
        let paths = Self {
            config_file: config_dir.join("config.toml"),
            state_file: data_dir.join("state.json"),
            modules_dir: data_dir.join("modules"),
            workshop_dir: data_dir.join("workshop"),
            logs_dir: data_dir.join("logs"),
            config_dir,
            data_dir,
            runtime_dir,
        };
        paths.ensure()?;
        Ok(paths)
    }

    pub fn ensure(&self) -> Result<()> {
        for dir in [
            &self.config_dir,
            &self.data_dir,
            &self.modules_dir,
            &self.workshop_dir,
            &self.logs_dir,
            &self.shell_dir(),
            &self.runtime_dir,
        ] {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("could not create {}", dir.display()))?;
            let _ = crate::util::restrict_dir(dir);
        }
        Ok(())
    }

    pub fn module_dir(&self, id: &str) -> PathBuf {
        self.modules_dir.join(id)
    }

    /// Installed shell generations, product registry and per-installation checks.
    pub fn shell_dir(&self) -> PathBuf {
        self.data_dir.join("shell")
    }
}

impl Config {
    pub fn load_or_create(paths: &Paths) -> Result<Self> {
        if !paths.config_file.exists() {
            let mut config = Self::default();
            // Only new installations start without a Build agent. Keep the
            // historical defaults for existing (including partial) TOML files.
            config.agent.preset.clear();
            config.agent.command.clear();
            config.agent.args.clear();
            config.ensure_secrets();
            config.save(paths)?;
            return Ok(config);
        }
        let _ = crate::util::restrict_file(&paths.config_file);
        let raw = std::fs::read_to_string(&paths.config_file)
            .with_context(|| format!("could not read {}", paths.config_file.display()))?;
        let mut config: Self = toml::from_str(&raw)
            .with_context(|| format!("invalid config at {}", paths.config_file.display()))?;
        let mut changed = config.ensure_secrets();
        if let Some(canonical) = crate::theme::canonical(&config.theme)
            && canonical != config.theme
        {
            config.theme = canonical.to_string();
            changed = true;
        }
        if config.migrate_config() {
            changed = true;
        }
        if changed {
            config.save(paths)?;
        }
        Ok(config)
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        paths.ensure()?;
        let raw = toml::to_string_pretty(self).context("could not serialize config")?;
        // The staged file is private before publication. Do not fail after
        // rename: callers only publish the new in-memory snapshot on success.
        crate::util::write_atomic(&paths.config_file, raw.as_bytes())
    }

    fn ensure_secrets(&mut self) -> bool {
        let mut changed = self.ensure_machine_id();
        if self.peer_token.as_deref().unwrap_or_default().is_empty() {
            self.peer_token = Some(uuid::Uuid::new_v4().simple().to_string());
            changed = true;
        }
        changed
    }

    /// Generate a stable machine id if the config does not have one yet.
    pub fn ensure_machine_id(&mut self) -> bool {
        if self.machine_id.trim().is_empty() {
            self.machine_id = uuid::Uuid::new_v4().simple().to_string();
            true
        } else {
            false
        }
    }

    /// Drop peers from retired direct-URL, SSH, and Link configuration paths.
    /// Pre-v3 configs have no verified Tailscale routes to preserve.
    pub fn prune_legacy_peers(&mut self) -> usize {
        let before = self.peers.len();
        self.peers.clear();
        before
    }

    /// Remove malformed route records while preserving supported transports.
    pub fn prune_invalid_routes(&mut self) -> usize {
        let before = self.peers.len();
        self.peers.retain(|peer| !peer.id.trim().is_empty());
        before - self.peers.len()
    }

    /// Run one-time config migrations. Returns whether the config changed.
    fn migrate_config(&mut self) -> bool {
        let mut changed = self.ensure_machine_id();
        let before = self.trusted_module_keys.len();
        self.trusted_module_keys
            .retain(|key| crate::modules::signing::valid_public_key(&key.public_key));
        changed |= before != self.trusted_module_keys.len();
        if self.config_version < 3 {
            let removed = self.prune_legacy_peers();
            if removed > 0 {
                tracing::warn!(
                    count = removed,
                    "removed legacy direct/SSH peers during the v3 machine-route migration"
                );
            }
            for peer in &mut self.peers {
                if peer.machine_id.trim().is_empty() {
                    peer.machine_id = peer.id.clone();
                }
                peer.transport = PeerTransport::default();
                peer.priority = PeerTransport::default().default_priority();
            }
            if self.migrate_legacy_agent_timeout() {
                tracing::info!(
                    "disabled the legacy 15-minute agent timeout; set [agent].timeout_secs to a positive value to re-enable"
                );
            }
            self.config_version = CONFIG_VERSION;
            changed = true;
        }
        for peer in &mut self.peers {
            if peer.machine_id.trim().is_empty() {
                peer.machine_id = peer.id.clone();
                changed = true;
            }
        }
        let removed = self.prune_invalid_routes();
        if removed > 0 {
            tracing::warn!(count = removed, "removed invalid machine route records");
            changed = true;
        }
        changed
    }

    /// The old default stopped every agent job after 15 minutes, which could
    /// report a failure while a service-backed harness kept working. Treat an
    /// unmodified legacy value as the new "no timeout" default.
    fn migrate_legacy_agent_timeout(&mut self) -> bool {
        if self.agent.timeout_secs == 900 {
            self.agent.timeout_secs = 0;
            return true;
        }
        false
    }

    pub fn peer_token(&self) -> &str {
        self.peer_token.as_deref().unwrap_or_default()
    }

    pub fn machine_ids(&self) -> Vec<String> {
        let mut ids = BTreeSet::new();
        for peer in &self.peers {
            let id = peer.effective_machine_id().trim();
            if !id.is_empty() {
                ids.insert(id.to_string());
            }
        }
        ids.into_iter().collect()
    }

    pub fn proxy(&self, id: &str) -> Option<&ProxyConfig> {
        self.proxy.iter().find(|mount| mount.id == id)
    }

    pub fn canonical_host(&self) -> &str {
        self.server.canonical_host.trim_end_matches('.')
    }

    pub fn origin(&self) -> String {
        format!("http://{}:{}", self.canonical_host(), self.server.port)
    }

    /// A loopback URL that works without `/etc/hosts` or browser-specific
    /// `*.localhost` resolution. Use the configured bind when it is a
    /// loopback address; otherwise fall back to `127.0.0.1`.
    pub fn loopback_origin(&self) -> String {
        let bind = self.server.bind.trim();
        let host = match bind.parse::<std::net::IpAddr>() {
            Ok(std::net::IpAddr::V4(ip)) if ip.is_loopback() => ip.to_string(),
            Ok(std::net::IpAddr::V6(ip)) if ip.is_loopback() => format!("[{ip}]"),
            _ => "127.0.0.1".into(),
        };
        format!("http://{host}:{}/", self.server.port)
    }

    fn redacted_agent_env(&self) -> BTreeMap<String, String> {
        self.agent
            .env
            .iter()
            .map(|(key, value)| {
                let value = if value.trim().starts_with("${") || value.trim().starts_with('$') {
                    value.clone()
                } else {
                    "[redacted]".to_string()
                };
                (key.clone(), value)
            })
            .collect()
    }

    pub(crate) fn redacted_agent_args(&self) -> Vec<String> {
        let mut redact_next = false;
        self.agent
            .args
            .iter()
            .map(|arg| {
                if redact_next {
                    redact_next = false;
                    return "[redacted]".to_string();
                }
                let lower = arg.to_ascii_lowercase();
                let sensitive_flag = [
                    "--api-key",
                    "--apikey",
                    "--token",
                    "--access-token",
                    "--auth-token",
                    "--password",
                    "--secret",
                    "--client-secret",
                ]
                .iter()
                .any(|flag| lower == *flag);
                if sensitive_flag {
                    redact_next = true;
                    return arg.clone();
                }
                if let Some((flag, _value)) = arg.split_once('=')
                    && [
                        "--api-key",
                        "--apikey",
                        "--token",
                        "--access-token",
                        "--auth-token",
                        "--password",
                        "--secret",
                        "--client-secret",
                    ]
                    .iter()
                    .any(|sensitive| flag.eq_ignore_ascii_case(sensitive))
                {
                    return format!("{flag}=[redacted]");
                }
                arg.clone()
            })
            .collect()
    }

    /// Bind even masked values without exposing a hash that can be used to
    /// guess them offline. Restarting the daemon invalidates open editors.
    pub(crate) fn agent_revision(&self) -> String {
        use hmac::{Hmac, Mac};
        static KEY: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
        let mut mac =
            Hmac::<sha2::Sha256>::new_from_slice(KEY.get_or_init(rand::random)).expect("HMAC key");
        mac.update(&serde_json::to_vec(&(&self.machine_id, &self.agent)).expect("agent config"));
        hex::encode(mac.finalize().into_bytes())
    }

    pub fn agent_has_protected_args(&self) -> bool {
        self.redacted_agent_args() != self.agent.args
    }

    pub fn agent_has_credentials(&self) -> bool {
        !self.agent.env.is_empty() || self.agent_has_protected_args()
    }

    pub fn config_summary(&self) -> serde_json::Value {
        serde_json::json!({
            "port": self.server.port,
            "bind": self.server.bind,
            "dashboard": self.server.dashboard,
            "allow_remote": self.server.allow_remote,
            "canonical_host": self.canonical_host(),
            "origin": self.origin(),
            "machine_id": self.machine_id,
            "proxy": self
                .proxy
                .iter()
                .map(|mount| serde_json::json!({
                    "id": mount.id, "title": mount.title, "host": mount.host,
                    "base_url": redact_url_userinfo(&mount.base_url),
                    "websocket": mount.websocket, "frame": mount.frame,
                    "rewrite_origin": mount.rewrite_origin,
                }))
                .collect::<Vec<_>>(),
            "peers": self.peers.iter().map(|p| serde_json::json!({
                "id": p.id,
                "machine_id": p.effective_machine_id(),
                "name": p.name,
                "transport": p.transport.as_str(),
                "priority": p.priority,
            })).collect::<Vec<_>>(),
            "audit": { "enabled": self.audit.enabled },
            "sidecar": { "sandbox": self.sidecar.sandbox, "max_memory_mb": self.sidecar.max_memory_mb },
            "onboarding": { "completed": self.onboarding.completed },
            "update": { "repository": self.update.repository, "public_key": self.update.public_key },
            "shell": {
                "auto_check": self.shell.auto_check, "auto_apply": self.shell.auto_apply,
                "repository": self.shell.repository, "public_key": self.shell.public_key,
            },
            "theme": self.theme.clone(),
            "tailnet": {
                "enabled": self.tailnet.enabled,
                "serve_port": self.tailnet.serve_port,
                "auto_serve": self.tailnet.auto_serve,
                "browser_control": self.tailnet.browser_control,
                "browser_users": self.tailnet.browser_users,
                "fleet": self.tailnet.fleet,
            },
            "mcp": {
                "enabled": self.mcp.enabled,
                "profile": self.mcp.profile,
            },
            "agent": {
                "revision": self.agent_revision(),
                "preset": self.agent.effective_preset(),
                "command": self.agent.command,
                "args": self.redacted_agent_args(),
                "env": self.redacted_agent_env(),
                "timeout_secs": self.agent.timeout_secs,
                "viewer": self.agent.known_settings().viewer,
                "resolved_viewer": self.agent.resolved_viewer(),
            },
            "agent_presets": agent_presets(),
        })
    }
}

/// Remove URL userinfo before returning a proxy mount over the API. A
/// `base_url` may legitimately contain basic-auth credentials; those belong to
/// the daemon's outbound request, not to the shell or a module.
pub fn redact_url_userinfo(value: &str) -> String {
    let Ok(mut url) = url::Url::parse(value) else {
        return value.to_string();
    };
    if url.username().is_empty() && url.password().is_none() {
        return value.to_string();
    }
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_is_enabled_by_default_but_can_be_disabled() {
        assert!(Config::default().audit.enabled);
        let config = AuditConfig::default();
        assert!(config.enabled);
        assert!(!AuditConfig { enabled: false }.enabled);
    }

    #[test]
    fn http_mcp_is_opt_in_and_read_only_by_default() {
        let config = Config::default();
        assert!(!config.mcp.enabled);
        assert_eq!(config.mcp.profile, "read");
        let summary = config.config_summary();
        assert_eq!(summary["mcp"]["enabled"], false);
        assert_eq!(summary["mcp"]["profile"], "read");
    }

    #[test]
    fn tailnet_defaults_are_disabled_and_use_a_dedicated_port() {
        let config = Config::default();
        assert!(!config.tailnet.enabled);
        assert_eq!(config.tailnet.serve_port, 9443);
        assert!(config.tailnet.auto_serve);
        assert!(config.tailnet.browser_control);
        assert!(config.tailnet.browser_users.is_empty());
        assert!(config.tailnet.fleet);
        let config: Config = toml::from_str(
            "[tailnet]\nenabled = true\nserve_port = 9444\nbrowser_control = true\nbrowser_users = [\"user@example.com\"]\nfleet = false\n",
        )
        .expect("config");
        assert!(config.tailnet.enabled);
        assert_eq!(config.tailnet.serve_port, 9444);
        assert!(config.tailnet.auto_serve);
        assert!(config.tailnet.browser_control);
        assert_eq!(config.tailnet.browser_users, vec!["user@example.com"]);
        assert!(!config.tailnet.fleet);
    }

    #[test]
    fn config_summary_redacts_agent_env_literals_and_proxy_credentials() {
        let mut config = Config::default();
        config
            .agent
            .env
            .insert("API_TOKEN".into(), "literal-secret".into());
        config
            .agent
            .env
            .insert("FROM_ENV".into(), "${FROM_ENV}".into());
        config.proxy.push(ProxyConfig {
            id: "demo".into(),
            title: "Demo".into(),
            base_url: "http://user:pass@127.0.0.1:8080".into(),
            host: None,
            websocket: true,
            frame: false,
            rewrite_origin: false,
        });
        config.peers.push(PeerConfig {
            id: "tailnet-demo".into(),
            machine_id: "machine-demo".into(),
            name: "Demo peer".into(),
            transport: PeerTransport::Tailnet,
            url: Some("https://demo.example.ts.net:9443".into()),
            token: "route-secret".into(),
            priority: 10,
            tailnet_node_id: "n123".into(),
        });
        let summary = config.config_summary();
        assert_eq!(summary["agent"]["env"]["API_TOKEN"], "[redacted]");
        assert_eq!(summary["agent"]["env"]["FROM_ENV"], "${FROM_ENV}");
        let base = summary["proxy"][0]["base_url"].as_str().unwrap();
        assert!(!base.contains("user"), "{base}");
        assert!(!base.contains("pass"), "{base}");
        assert!(base.contains("127.0.0.1:8080"), "{base}");
        assert_eq!(summary["peers"][0]["machine_id"], "machine-demo");
        assert_eq!(summary["peers"][0]["transport"], "tailnet");
        assert!(!summary.to_string().contains("route-secret"));
    }

    #[test]
    fn remote_bind_requires_an_explicit_opt_in() {
        let config = ServerConfig::default();
        assert!(!config.allow_remote);
        assert_eq!(config.bind, "127.0.0.1");
    }

    #[test]
    fn agent_presets_have_commands_and_expected_ids() {
        let presets = agent_presets();
        let ids: Vec<_> = presets
            .iter()
            .filter_map(|preset| preset["id"].as_str())
            .collect();
        assert_eq!(ids, vec!["opencode", "codex", "claude", "gemini", "custom"]);
        for preset in presets {
            if preset["id"] == "custom" {
                assert!(preset["command"].as_str().unwrap().is_empty());
            } else {
                assert!(!preset["command"].as_str().unwrap().is_empty());
            }
        }
        assert!(preset_defaults("codex").is_some());
        assert!(preset_defaults("claude").is_some());
        assert!(preset_defaults("unknown").is_none());
    }

    #[test]
    fn legacy_agent_timeout_is_migrated_to_no_timeout() {
        let mut config = Config::default();
        config.agent.timeout_secs = 900;
        assert!(config.migrate_legacy_agent_timeout());
        assert_eq!(config.agent.timeout_secs, 0);
        assert!(!config.migrate_legacy_agent_timeout());
        config.agent.timeout_secs = 1800;
        assert!(!config.migrate_legacy_agent_timeout());
        assert_eq!(config.agent.timeout_secs, 1800);
    }

    #[test]
    fn agent_preset_is_inferred_from_command_for_legacy_configs() {
        let mut agent = AgentConfig::default();
        agent.preset.clear();
        agent.command = "/usr/local/bin/codex".into();
        assert_eq!(agent.effective_preset(), "codex");
        agent.command = "my-agent".into();
        assert_eq!(agent.effective_preset(), "custom");
    }

    #[test]
    fn opencode_preset_has_a_default_conversation_viewer() {
        let agent = AgentConfig::default();
        let viewer = agent.resolved_viewer().expect("viewer");
        assert_eq!(viewer.kind, "module");
        assert_eq!(viewer.module, "agent-harness");
        assert_eq!(
            viewer.path,
            "/?harness=opencode&session={session}&cwd={root}"
        );
    }

    #[test]
    fn other_presets_route_through_the_agent_harness_module() {
        for (preset, path) in [
            ("codex", "/?harness=codex&session={session}&cwd={root}"),
            ("claude", "/?harness=claude&session={session}&cwd={root}"),
            ("gemini", "/?harness=gemini&session={session}&cwd={root}"),
            ("custom", "/?session={session}&cwd={root}"),
        ] {
            let agent = AgentConfig {
                preset: preset.into(),
                ..AgentConfig::default()
            };
            let viewer = agent.resolved_viewer().expect(preset);
            assert_eq!(viewer.kind, "module", "{preset}");
            assert_eq!(viewer.module, "agent-harness", "{preset}");
            assert_eq!(viewer.path, path, "{preset}");
        }
    }

    #[test]
    fn custom_conversation_viewer_wins() {
        let agent = AgentConfig {
            viewer: AgentViewerConfig {
                kind: "url".into(),
                url: "https://example.com/c/{session}".into(),
                ..AgentViewerConfig::default()
            },
            ..AgentConfig::default()
        };
        let viewer = agent.resolved_viewer().expect("viewer");
        assert_eq!(viewer.kind, "url");
        assert_eq!(viewer.url, "https://example.com/c/{session}");
    }

    #[test]
    fn conversation_viewer_can_be_disabled() {
        let agent = AgentConfig {
            viewer: AgentViewerConfig {
                kind: "none".into(),
                ..AgentViewerConfig::default()
            },
            ..AgentConfig::default()
        };
        assert!(agent.resolved_viewer().is_none());
    }

    #[test]
    fn agent_env_expands_literal_values() {
        let mut agent = AgentConfig::default();
        agent
            .env
            .insert("OPENAI_BASE_URL".into(), "http://127.0.0.1:1234/v1".into());
        let resolved = agent.resolved_env();
        assert!(resolved.contains(&("OPENAI_BASE_URL".into(), "http://127.0.0.1:1234/v1".into())));
    }

    #[test]
    fn legacy_ssh_peer_blocks_are_ignored() {
        let raw = r#"
[[peers]]
id = "studio"
name = "Studio"
token = "old"

[peers.ssh]
target = "user@studio"
remote_port = 9477
"#;
        let mut config: Config = toml::from_str(raw).expect("legacy config parses");
        assert_eq!(config.prune_legacy_peers(), 1);
        assert!(config.peers.is_empty());
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::*;

    fn paths(root: &Path) -> Paths {
        Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            runtime_dir: root.join("run"),
            config_file: root.join("config/config.toml"),
            state_file: root.join("data/state.json"),
            modules_dir: root.join("data/modules"),
            workshop_dir: root.join("data/workshop"),
            logs_dir: root.join("data/logs"),
        }
    }

    #[test]
    fn new_hubs_do_not_select_an_agent_or_enable_direct() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let mut config = Config::load_or_create(&paths).unwrap();
        assert!(!config.onboarding.completed);
        config.onboarding.completed = true;
        config.save(&paths).unwrap();
        let mut config = Config::load_or_create(&paths).unwrap();
        assert!(config.agent.command.is_empty());
        assert!(config.agent.args.is_empty());
        assert!(!config.tailnet.enabled);

        config.agent = AgentConfig::default();
        config.tailnet.enabled = true;
        config.save(&paths).unwrap();
        let upgraded = Config::load_or_create(&paths).unwrap();
        assert_eq!(upgraded.agent.command, config.agent.command);
        assert!(upgraded.tailnet.enabled);

        for existing in ["theme = 'nocturne'", "[agent]\ntimeout_secs = 60"] {
            std::fs::write(&paths.config_file, existing).unwrap();
            let agent = Config::load_or_create(&paths).unwrap().agent;
            assert_eq!(agent.command, "opencode");
            assert_eq!(agent.args, AgentConfig::default().args);
        }
    }

    #[test]
    fn paths_ensure_creates_every_runtime_directory() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        for dir in [
            &paths.config_dir,
            &paths.data_dir,
            &paths.modules_dir,
            &paths.workshop_dir,
            &paths.logs_dir,
            &paths.runtime_dir,
        ] {
            assert!(dir.is_dir(), "{} was not created", dir.display());
        }
        assert_eq!(paths.module_dir("demo"), paths.modules_dir.join("demo"));
    }

    #[test]
    fn custom_root_uses_a_portable_config_data_run_layout() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path()).unwrap();
        assert_eq!(paths.config_dir, root.path().join("config"));
        assert_eq!(paths.data_dir, root.path().join("data"));
        assert_eq!(paths.runtime_dir, root.path().join("run"));
        assert_eq!(paths.config_file, root.path().join("config/config.toml"));
        assert!(paths.config_dir.is_dir());
        assert!(paths.data_dir.is_dir());
        assert!(paths.logs_dir.is_dir());
    }

    #[test]
    fn config_load_or_create_persists_a_stable_peer_token() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let first = Config::load_or_create(&paths).unwrap();
        let token = first.peer_token().to_string();
        let machine_id = first.machine_id.clone();
        assert!(!token.is_empty());
        assert!(!machine_id.is_empty());
        assert!(paths.config_file.is_file());
        let second = Config::load_or_create(&paths).unwrap();
        assert_eq!(second.peer_token(), token);
        assert_eq!(second.machine_id, machine_id);
        assert_eq!(second.config_version, CONFIG_VERSION);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&paths.config_file)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn invalid_config_reports_the_offending_path() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        std::fs::write(&paths.config_file, "server = [not valid").unwrap();
        let error = Config::load_or_create(&paths).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("invalid config"), "{message}");
        assert!(message.contains("config.toml"), "{message}");
    }

    #[test]
    fn legacy_config_is_migrated_and_saved() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        std::fs::write(
            &paths.config_file,
            r#"
[agent]
timeout_secs = 900

[[peers]]
id = "old-direct"
name = "Old"
url = "http://127.0.0.1:9478"
token = "legacy"
"#,
        )
        .unwrap();
        let config = Config::load_or_create(&paths).unwrap();
        assert_eq!(config.agent.timeout_secs, 0);
        assert!(config.peers.is_empty());
        assert!(config.peer_token().len() >= 32);
        assert!(config.machine_id.len() >= 32);
        let saved = std::fs::read_to_string(&paths.config_file).unwrap();
        assert!(!saved.contains("old-direct"));
        assert!(saved.contains("config_version = 3"));
    }

    #[test]
    fn v3_tailnet_routes_are_not_pruned() {
        let mut config = Config {
            config_version: 3,
            machine_id: "local-machine".into(),
            ..Config::default()
        };
        config.peers.push(PeerConfig {
            id: "tailnet-abc".into(),
            machine_id: "machine-1".into(),
            name: "Tailnet peer".into(),
            transport: PeerTransport::Tailnet,
            url: Some("https://peer.example.ts.net:9443".into()),
            token: "secret".into(),
            priority: 10,
            tailnet_node_id: "n123".into(),
        });
        assert!(!config.migrate_config());
        assert_eq!(config.peers.len(), 1);
        assert_eq!(config.peers[0].transport, PeerTransport::Tailnet);
        assert_eq!(config.machine_ids(), vec!["machine-1".to_string()]);
    }

    #[test]
    fn v3_tailnet_route_round_trips_through_disk() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let mut config = Config {
            machine_id: "local-machine".into(),
            ..Config::default()
        };
        config.peers.push(PeerConfig {
            id: "tailnet-abc".into(),
            machine_id: "machine-1".into(),
            name: "Tailnet peer".into(),
            transport: PeerTransport::Tailnet,
            url: Some("https://peer.example.ts.net:9443".into()),
            token: "secret".into(),
            priority: 10,
            tailnet_node_id: "n123".into(),
        });
        config.save(&paths).unwrap();
        let loaded = Config::load_or_create(&paths).unwrap();
        assert_eq!(loaded.machine_id, "local-machine");
        assert_eq!(loaded.config_version, 3);
        assert_eq!(loaded.peers.len(), 1);
        assert_eq!(loaded.peers[0].machine_id, "machine-1");
        assert_eq!(loaded.peers[0].transport, PeerTransport::Tailnet);
        assert_eq!(loaded.peers[0].priority, 10);
        assert_eq!(loaded.peers[0].tailnet_node_id, "n123");
    }

    #[test]
    fn url_userinfo_redaction_is_conservative() {
        assert_eq!(
            redact_url_userinfo("http://user:pass@127.0.0.1:8080/path"),
            "http://127.0.0.1:8080/path"
        );
        assert_eq!(
            redact_url_userinfo("http://127.0.0.1:8080/path"),
            "http://127.0.0.1:8080/path"
        );
        assert_eq!(redact_url_userinfo("not a URL"), "not a URL");
        assert_eq!(
            redact_url_userinfo("http://token@127.0.0.1:1/"),
            "http://127.0.0.1:1/"
        );
    }

    #[test]
    fn canonical_host_and_origin_ignore_trailing_dots() {
        let mut config = Config::default();
        config.server.canonical_host = "orqella.localhost.".into();
        config.server.port = 9999;
        assert_eq!(config.canonical_host(), "orqella.localhost");
        assert_eq!(config.origin(), "http://orqella.localhost:9999");
    }

    #[test]
    fn loopback_origin_follows_a_loopback_bind_and_falls_back_to_v4() {
        let mut config = Config::default();
        config.server.port = 9999;
        assert_eq!(config.loopback_origin(), "http://127.0.0.1:9999/");
        config.server.bind = "127.0.0.5".into();
        assert_eq!(config.loopback_origin(), "http://127.0.0.5:9999/");
        config.server.bind = "::1".into();
        assert_eq!(config.loopback_origin(), "http://[::1]:9999/");
        config.server.bind = "0.0.0.0".into();
        assert_eq!(config.loopback_origin(), "http://127.0.0.1:9999/");
    }

    #[test]
    fn proxy_lookup_matches_only_the_exact_mount() {
        let mut config = Config::default();
        config.proxy.push(ProxyConfig {
            id: "demo".into(),
            title: "Demo".into(),
            base_url: "http://127.0.0.1:8080".into(),
            host: None,
            websocket: true,
            frame: false,
            rewrite_origin: false,
        });
        assert_eq!(
            config.proxy("demo").map(|mount| mount.id.as_str()),
            Some("demo")
        );
        assert!(config.proxy("Demo").is_none());
        assert!(config.proxy("").is_none());
    }

    #[test]
    fn agent_viewer_app_and_module_templates_resolve() {
        let app = AgentConfig {
            viewer: AgentViewerConfig {
                kind: "app".into(),
                mount: "opencode".into(),
                path: "/session/{session}".into(),
                ..AgentViewerConfig::default()
            },
            ..AgentConfig::default()
        };
        let viewer = app.resolved_viewer().expect("app viewer");
        assert_eq!(viewer.kind, "app");
        assert_eq!(viewer.mount, "opencode");
        assert_eq!(viewer.path, "/session/{session}");

        let module = AgentConfig {
            viewer: AgentViewerConfig {
                kind: "module".into(),
                module: "opencode".into(),
                ..AgentViewerConfig::default()
            },
            ..AgentConfig::default()
        };
        assert_eq!(module.resolved_viewer().unwrap().module, "opencode");

        let invalid = AgentConfig {
            viewer: AgentViewerConfig {
                kind: "module".into(),
                ..AgentViewerConfig::default()
            },
            ..AgentConfig::default()
        };
        assert!(invalid.resolved_viewer().is_none());
    }
}

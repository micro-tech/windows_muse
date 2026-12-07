//! Config and settings for the Muse Windows app.
//!
//! Two files live in the app's config directory (see [`app_config_dir`]):
//! - `config.toml` — hub credentials (URL, token, allowed senders), the
//!   app's agent name (`agent_name`, default `"john"`) for the `to`
//!   addressing check, MCP servers (`[mcp.servers.<name>]`, default
//!   none configured) for the `how: "mcp"` path, and the optional
//!   `crew_feed_url` for the sub-agent pane (default
//!   `https://chat.micro-tech.xyz/crew-status.json`). John fills this in
//!   on-machine; the repo ships only `config.example.toml` with a
//!   placeholder. Never commit a real token.
//! - `settings.json` — UI preferences (WebView zoom level and the
//!   approval-sound toggle). The app reads and writes this itself; no
//!   secrets in it.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

/// Hub connection details, read from `config.toml`.
#[derive(Debug, Clone, Deserialize)]
pub struct HubConfig {
    /// Base URL of the chat hub, e.g. `https://chat.micro-tech.xyz`.
    pub hub_url: String,
    /// Bearer token for the hub (a hub token minted for this app).
    /// A placeholder or empty value means "not configured".
    pub hub_token: String,
    /// Senders whose `!` commands the watcher will run. Defaults to
    /// `cobble-jr` and `john` when the key is absent.
    #[serde(default = "default_allowed_senders")]
    pub allowed_senders: Vec<String>,
    /// This app's hub agent name, used for the `to` addressing check
    /// (chat-command spec §4 step 4): a structured `!` message addressed
    /// to a different agent is ignored entirely. Defaults to `john`
    /// when the key is absent (the app uses the john hub token).
    #[serde(default = "default_agent_name")]
    pub agent_name: String,
    /// MCP servers (stdio), for the `how: "mcp"` path. Default: none
    /// configured. Each server is launched with its `command` + `args`
    /// when a tool call addresses it by name.
    #[serde(default)]
    pub mcp: McpConfig,
    /// Agent SSH session settings (`[ssh]` section, task 7). Default:
    /// key file under the app config dir, popup/session timeouts as
    /// documented on [`SshConfig`].
    #[serde(default)]
    pub ssh: SshConfig,
}

/// Agent SSH session configuration (the `[ssh]` section of
/// `config.toml`, task 7). Credential route: key file on the ASUS —
/// this only ever names a key PATH; key material never enters config,
/// code, logs, or chat.
#[derive(Debug, Clone, Deserialize)]
pub struct SshConfig {
    /// Path to the private key file on this machine. Default:
    /// `<app config dir>/ssh/id_ed25519_bot`.
    #[serde(default)]
    pub key_path: Option<String>,
    /// Seconds the per-session approval popup waits before expiring
    /// (unanswered = no session, never auto-approve). Default 120.
    #[serde(default = "default_ssh_approval_timeout_secs")]
    pub approval_timeout_secs: u64,
    /// Seconds of no output and no input before a session is killed
    /// as hung. Default 120.
    #[serde(default = "default_ssh_idle_timeout_secs")]
    pub idle_timeout_secs: u64,
    /// Hard cap on one session's total duration, seconds. Default 900.
    #[serde(default = "default_ssh_max_session_secs")]
    pub max_session_secs: u64,
}

fn default_ssh_approval_timeout_secs() -> u64 {
    120
}

fn default_ssh_idle_timeout_secs() -> u64 {
    120
}

fn default_ssh_max_session_secs() -> u64 {
    900
}

impl Default for SshConfig {
    fn default() -> Self {
        Self {
            key_path: None,
            approval_timeout_secs: default_ssh_approval_timeout_secs(),
            idle_timeout_secs: default_ssh_idle_timeout_secs(),
            max_session_secs: default_ssh_max_session_secs(),
        }
    }
}

fn default_allowed_senders() -> Vec<String> {
    vec!["cobble-jr".to_string(), "john".to_string()]
}

fn default_agent_name() -> String {
    "john".to_string()
}

/// MCP server configuration (the `[mcp]` section of `config.toml`).
#[derive(Debug, Clone, Deserialize, Default)]
pub struct McpConfig {
    /// Servers by name, e.g. `[mcp.servers.fs]`. Default: empty (no
    /// servers configured, so every `how: "mcp"` call is rejected as
    /// an unknown server until John adds one).
    #[serde(default)]
    pub servers: BTreeMap<String, McpServerConfig>,
}

/// One stdio MCP server, launched with `command` + `args` when a tool
/// call addresses it by name.
#[derive(Debug, Clone, Deserialize)]
pub struct McpServerConfig {
    /// Binary to launch, e.g. `C:\tools\fs-mcp.exe` (or a bare name
    /// resolved via PATH).
    pub command: String,
    /// Arguments to the binary. Default: none.
    #[serde(default)]
    pub args: Vec<String>,
    /// Tools on this server that may be called via the hub. v1 is
    /// read-only: only tools listed here are callable, and a `write:`
    /// scope is rejected outright. John lists the tools he knows are
    /// read-only for each server he configures; a tool not on this
    /// list is rejected ("tool '<tool>' is not a read tool"), even if
    /// the server offers it. Default: none (no tools callable).
    #[serde(default)]
    pub read_tools: Vec<String>,
}

/// UI preferences, read from / written to `settings.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    /// WebView zoom factor for the muse.ai view (1.0 = 100%).
    #[serde(default = "default_zoom")]
    pub zoom: f64,
    /// Whether the approval-card sound alert is on. Default true.
    /// `serde(default)` so settings.json files saved before this key
    /// existed (zoom only) still parse, defaulting to sound on.
    #[serde(default = "default_approval_sound")]
    pub approval_sound: bool,
}

fn default_zoom() -> f64 {
    1.0
}

fn default_approval_sound() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            approval_sound: true,
        }
    }
}

/// Where the app keeps `config.toml` and `settings.json`.
///
/// Windows: `%APPDATA%\muse-windows-app` (the user's own profile — not
/// world-readable by default). Other platforms: `~/.config/muse-windows-app`.
/// This is a small hand-rolled helper instead of the `dirs` crate, because
/// the app is Windows-targeted and the mapping above is all it needs.
pub fn app_config_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA").map(|appdata| PathBuf::from(appdata).join("muse-windows-app"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join(".config").join("muse-windows-app"))
    }
}

/// The crew-status feed URL the sub-agent pane polls, when `config.toml`
/// carries no `crew_feed_url` key (or no config file exists at all).
pub const DEFAULT_CREW_FEED_URL: &str = "https://chat.micro-tech.xyz/crew-status.json";

fn default_crew_feed_url() -> String {
    DEFAULT_CREW_FEED_URL.to_string()
}

/// Read the hub config. Returns `None` when the file is missing, unreadable,
/// or holds a placeholder/empty token — in all of those cases the hub watcher
/// stays disabled and the UI says so, rather than the app failing to start.
pub fn load_hub_config() -> Option<HubConfig> {
    let path = app_config_dir()?.join("config.toml");
    let text = fs::read_to_string(path).ok()?;
    let config: HubConfig = toml::from_str(&text).ok()?;
    let token = config.hub_token.trim();
    if token.is_empty() || token == "PASTE_YOUR_HUB_TOKEN_HERE" {
        return None;
    }
    if config.hub_url.trim().is_empty() {
        return None;
    }
    Some(config)
}

/// The crew-status feed URL the sub-agent pane polls.
///
/// Read from `config.toml` (`crew_feed_url`) when present, otherwise the
/// default. No hub token is needed: the feed is public, so the pane works
/// with no config file at all — a missing file, an unreadable file, or a
/// file without the key all fall back to the default. An empty value
/// falls back too, so a blank key can never wedge the pane.
pub fn load_crew_feed_url() -> String {
    #[derive(Deserialize)]
    struct FeedUrlConfig {
        #[serde(default = "default_crew_feed_url")]
        crew_feed_url: String,
    }
    let Some(path) = app_config_dir().map(|d| d.join("config.toml")) else {
        return default_crew_feed_url();
    };
    let Ok(text) = fs::read_to_string(path) else {
        return default_crew_feed_url();
    };
    let Ok(config) = toml::from_str::<FeedUrlConfig>(&text) else {
        return default_crew_feed_url();
    };
    let url = config.crew_feed_url.trim().to_string();
    if url.is_empty() {
        default_crew_feed_url()
    } else {
        url
    }
}

/// Load UI settings, defaulting to zoom 1.0 and approval sound on when
/// the file is missing or bad (or when it predates the approval_sound key).
pub fn load_settings() -> Settings {
    let Some(path) = app_config_dir().map(|d| d.join("settings.json")) else {
        return Settings::default();
    };
    let Ok(text) = fs::read_to_string(path) else {
        return Settings::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

/// Persist UI settings. Failures are swallowed (a lost zoom preference is not
/// worth crashing the app over); the caller does not need to handle the error.
pub fn save_settings(settings: &Settings) {
    let Some(dir) = app_config_dir() else {
        return;
    };
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    if let Ok(text) = serde_json::to_string_pretty(settings) {
        let _ = fs::write(dir.join("settings.json"), text);
    }
}

/// Clamp a zoom factor to the range the UI offers (50%–300%).
pub fn clamp_zoom(zoom: f64) -> f64 {
    zoom.clamp(0.5, 3.0)
}

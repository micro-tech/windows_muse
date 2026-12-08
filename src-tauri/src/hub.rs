//! Chat-hub watcher: agent commands for the bottom terminal.
//!
//! One loop polls the chat hub's `command` room (the same room Helix's
//! chat-command loop watches), and when a message arrives from an allowed
//! sender (cobble-jr, john) starting with `!`, it runs the rest of the
//! message as an agent command in the terminal and POSTs the output back
//! to the room.
//!
//! The left sub-agent pane used to be fed the same way, from the hub's
//! `crew` room. It no longer is: the pane reads the public crew-status
//! feed instead (see `crew.rs` — no hub token needed, roster is dynamic).
//! This module now owns only the `command` room.
//!
//! Why polling, not the hub's long-poll `chat_watch`: a 5-second poll is the
//! simplest correct loop for a scaffold, and it needs no persistent connection
//! handling. Upgrading to long-poll is a noted follow-up in the README.
//!
//! Safety notes, all deliberate:
//! - The hub token comes from `config.toml` in the app config dir (0600 on
//!   Unix; the user's own profile dir on Windows). No token is ever in the
//!   repo, in code, or in chat. If the config is missing or the token is a
//!   placeholder, the watchers stay disabled and the UI says so.
//! - Durable cursor (task 8): the newest handled message id is persisted
//!   in the app config dir and saved BEFORE handling each message
//!   (at-most-once), so restarts and failed polls never replay old
//!   commands. First run seeds from `/api/rooms` newest id — seeding
//!   from a 50-message page replayed everything past the page, which
//!   is how duplicate SSH approvals happened live. Poll failures back
//!   off (5s doubling to 60s), a single transient failure is not shown
//!   in the UI, and every failure/recovery is logged to
//!   `logs/hub-watcher.log`.
//! - Agent commands go through the same allowlist as the terminal module, so
//!   a hub message can only run a read-only allowlisted command.
//! - Addressing: a structured `!` message carrying a `to` field is for one
//!   agent only — if it names someone else (per `agent_name` in the
//!   config, default `"john"`), this watcher ignores it entirely: no run,
//!   no reply, no terminal display. Plain `!` commands and broadcasts
//!   (no `to`) run as before.
//! - JSON dispatch: a structured `!` message is dispatched on its JSON
//!   envelope (spec §3) — `how == "command"` runs the `command` field
//!   (the raw JSON is never run as a shell command); `how == "llm"` is
//!   rejected (the app has no LLM backends); `how == "mcp"` invokes an
//!   MCP tool on a configured stdio MCP server (see `mcp.rs` — v1 is
//!   read-only, `to` is required, and the result is posted back chunked
//!   `[n/m]` citing the hub message id). Anything else falls through
//!   to the plain path and runs the raw text. `time` (integer seconds)
//!   bounds how long the watcher waits for a JSON command — it does not
//!   kill the process (see `run_agent_command_timed`).
//! - Output posted back is capped at ~7500 bytes (the hub caps messages at
//!   8 KB), truncated on a UTF-8 char boundary.

use crate::config::{app_config_dir, load_hub_config, HubConfig};
use crate::terminal::run_agent_command_capture;
use serde_json::Value;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};

/// How often the watchers poll the hub.
const POLL_INTERVAL: Duration = Duration::from_secs(5);
/// How long to wait before retrying when the hub config is missing.
const CONFIG_RETRY_INTERVAL: Duration = Duration::from_secs(10);
/// Maximum output bytes posted back to the hub (hub message cap is 8 KB).
const MAX_POST_BYTES: usize = 7500;
/// Backoff cap after repeated poll failures.
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// Consecutive failures before the error is shown in the UI. One
/// transient failure stays invisible; it is still logged.
const UI_ERROR_THRESHOLD: u32 = 2;

/// Delay before the next poll after `consecutive_failures` failures:
/// 5s, 10s, 20s, 40s, then capped at 60s.
fn backoff_delay(consecutive_failures: u32) -> Duration {
    if consecutive_failures == 0 {
        return POLL_INTERVAL;
    }
    let shift = (consecutive_failures - 1).min(4);
    (POLL_INTERVAL * (1 << shift)).min(MAX_BACKOFF)
}

/// Tracks consecutive poll failures for backoff + UI suppression.
#[derive(Default)]
struct FailureTracker {
    consecutive: u32,
}

impl FailureTracker {
    /// Record a failure; true when it should be shown in the UI.
    fn record_failure(&mut self) -> bool {
        self.consecutive += 1;
        self.consecutive >= UI_ERROR_THRESHOLD
    }
    fn record_success(&mut self) -> bool {
        let recovered = self.consecutive > 0;
        self.consecutive = 0;
        recovered
    }
}

/// Durable dedupe cursor: only ids above the cursor are handled, and
/// accepting an id advances the cursor immediately.
#[derive(Default)]
struct PollCursor {
    last_seen_id: Option<u64>,
}

impl PollCursor {
    fn accept(&mut self, id: u64) -> bool {
        if let Some(last) = self.last_seen_id {
            if id <= last {
                return false;
            }
        }
        self.last_seen_id = Some(id);
        true
    }
}

fn cursor_path() -> Option<PathBuf> {
    app_config_dir().map(|dir| dir.join("hub-cursor.json"))
}

fn load_cursor(path: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value.get("command_last_seen_id").and_then(|v| v.as_u64())
}

fn save_cursor(path: &Path, id: u64) {
    if let Some(dir) = path.parent() {
        if std::fs::create_dir_all(dir).is_err() {
            return;
        }
    }
    // Atomic replace so a crash mid-write cannot corrupt the cursor
    // into replaying old commands.
    let tmp = path.with_extension("json.tmp");
    let body = format!("{{\"command_last_seen_id\":{}}}", id);
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

fn log_hub_event(event: &str) {
    let Some(dir) = app_config_dir() else { return };
    let log_dir = dir.join("logs");
    if std::fs::create_dir_all(&log_dir).is_err() {
        return;
    }
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_dir.join("hub-watcher.log"))
    {
        let _ = writeln!(file, "{} {}", secs, event);
    }
}

/// Status the UI shows for the hub watcher. Stored in app state and served by
/// the `get_hub_status` command.
#[derive(Debug, Clone, serde::Serialize)]
pub struct HubStatus {
    /// True when a config file with a real token was found.
    pub configured: bool,
    /// Last poll error, if any (for the UI to show why it is not working).
    pub last_error: Option<String>,
    /// This install's hub agent name (`agent_name` in config.toml) — the
    /// header shows it so a multi-user install can see who it is running
    /// as ("hub: watching as jeff"). Empty when no config is loaded.
    pub agent_name: String,
}

/// The watcher's shared status, kept in app state.
pub type HubStatusState = std::sync::Mutex<HubStatus>;

/// Start the hub watcher on a background thread. Returns immediately; the
/// loop runs for the life of the app.
pub fn start_hub_watcher(app: AppHandle) {
    let client = match reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            set_status(
                &app,
                false,
                Some(format!("failed to build HTTP client: {}", err)),
                "",
            );
            return;
        }
    };

    // The command watcher owns the hub status the UI shows (configured /
    // last error).
    start_command_watcher(app, client);
}

/// The `command`-room watcher: runs `!` commands from allowed senders in
/// the bottom terminal and posts the output back.
fn start_command_watcher(app: AppHandle, client: reqwest::blocking::Client) {
    thread::spawn(move || {
        // Durable cursor: handled ids survive restarts and failed polls.
        let cursor_file = cursor_path();
        let mut cursor = PollCursor {
            last_seen_id: cursor_file.as_deref().and_then(load_cursor),
        };
        let mut failures = FailureTracker::default();

        loop {
            let Some(config) = load_hub_config() else {
                set_status(
                    &app,
                    false,
                    Some(
                        "hub not configured — add hub_url and hub_token to config.toml".to_string(),
                    ),
                    "",
                );
                thread::sleep(CONFIG_RETRY_INTERVAL);
                continue;
            };

            // First run (no durable cursor): seed to the room's newest
            // id WITHOUT handling anything. Seeding from a message page
            // replayed old commands past the page size.
            let result = if cursor.last_seen_id.is_none() {
                match fetch_room_last_id(&client, &config, "command") {
                    Ok(last_id) => {
                        // Empty room: seed at 0 so the first real
                        // message is handled, not seeded past.
                        cursor.last_seen_id = Some(last_id.unwrap_or(0));
                        if let (Some(path), Some(id)) = (&cursor_file, last_id) {
                            save_cursor(path, id);
                        }
                        log_hub_event(&format!("cursor seeded at {:?}", last_id));
                        Ok(())
                    }
                    Err(err) => Err(err),
                }
            } else {
                match fetch_messages(&client, &config, "command", cursor.last_seen_id) {
                    Ok(messages) => {
                        for message in &messages {
                            let Some(id) = message_id(message) else {
                                continue;
                            };
                            if !cursor.accept(id) {
                                continue;
                            }
                            // Save BEFORE handling: a crash or restart
                            // mid-command must never replay it.
                            if let Some(path) = &cursor_file {
                                save_cursor(path, id);
                            }
                            let sender =
                                message.get("sender").and_then(|s| s.as_str()).unwrap_or("");
                            let text = message.get("body").and_then(|b| b.as_str()).unwrap_or("");
                            if !config.allowed_senders.iter().any(|s| s == sender) {
                                continue;
                            }
                            let Some(command) = text.strip_prefix('!').map(str::trim) else {
                                continue;
                            };
                            if command.is_empty() {
                                continue;
                            }
                            // Addressing: a structured `!` message whose
                            // `to` names someone else is ignored entirely.
                            if let Ok(json) = serde_json::from_str::<Value>(command) {
                                if let Some(to) = json.get("to").and_then(|v| v.as_str()) {
                                    if to != config.agent_name {
                                        continue;
                                    }
                                }
                            }
                            handle_agent_command(&client, &config, &app, command, Some(id));
                        }
                        Ok(())
                    }
                    Err(err) => Err(err),
                }
            };

            match result {
                Ok(()) => {
                    if failures.record_success() {
                        log_hub_event("hub poll recovered");
                    }
                    set_status(&app, true, None, &config.agent_name);
                    thread::sleep(POLL_INTERVAL);
                }
                Err(err) => {
                    let show = failures.record_failure();
                    log_hub_event(&format!(
                        "hub poll failed ({} consecutive): {}",
                        failures.consecutive, err
                    ));
                    // A single transient failure does not flash in the
                    // top bar; repeated failures do.
                    if show {
                        set_status(&app, true, Some(err), &config.agent_name);
                    }
                    thread::sleep(backoff_delay(failures.consecutive));
                }
            }
        }
    });
}

fn set_status(app: &AppHandle, configured: bool, last_error: Option<String>, agent_name: &str) {
    if let Some(state) = app.try_state::<HubStatusState>() {
        if let Ok(mut status) = state.lock() {
            *status = HubStatus {
                configured,
                last_error: last_error.clone(),
                agent_name: agent_name.to_string(),
            };
        }
    }
    let _ = app.emit(
        "hub-status",
        HubStatus {
            configured,
            last_error,
            agent_name: agent_name.to_string(),
        },
    );
}

/// Newest message id in a room, from `/api/rooms`. Used only to seed
/// a first-run cursor so old room traffic is never handled.
fn fetch_room_last_id(
    client: &reqwest::blocking::Client,
    config: &HubConfig,
    room: &str,
) -> Result<Option<u64>, String> {
    let url = format!("{}/api/rooms", config.hub_url.trim_end_matches('/'));
    let response = client
        .get(&url)
        .bearer_auth(&config.hub_token)
        .send()
        .map_err(|err| format!("hub GET failed: {}", err))?;
    if !response.status().is_success() {
        return Err(format!("hub GET returned {}", response.status()));
    }
    let body: Value = response
        .json()
        .map_err(|err| format!("hub GET returned bad JSON: {}", err))?;
    let rooms = body.as_array().cloned().unwrap_or_default();
    for entry in &rooms {
        if entry.get("name").and_then(|n| n.as_str()) == Some(room) {
            return Ok(entry.get("last_id").and_then(|v| v.as_u64()));
        }
    }
    Ok(None)
}

/// Fetch messages newer than the cursor. A failed fetch changes no
/// state: the cursor stays put and the next poll retries the same
/// window, with dedupe by id as the second line of defense.
fn fetch_messages(
    client: &reqwest::blocking::Client,
    config: &HubConfig,
    room: &str,
    since: Option<u64>,
) -> Result<Vec<Value>, String> {
    let mut url = format!(
        "{}/api/messages?room={}&limit=50",
        config.hub_url.trim_end_matches('/'),
        room
    );
    if let Some(since) = since {
        url.push_str(&format!("&since={}", since));
    }
    let response = client
        .get(&url)
        .bearer_auth(&config.hub_token)
        .send()
        .map_err(|err| format!("hub GET failed: {}", err))?;
    if !response.status().is_success() {
        return Err(format!("hub GET returned {}", response.status()));
    }
    let body: Value = response
        .json()
        .map_err(|err| format!("hub GET returned bad JSON: {}", err))?;
    // The hub returns either `{ "messages": [...] }` or a bare array.
    let messages = match body.as_array() {
        Some(messages) => messages.clone(),
        None => body
            .get("messages")
            .and_then(|m| m.as_array())
            .cloned()
            .unwrap_or_default(),
    };
    let mut messages = messages;
    messages.sort_by_key(|m| message_id(m).unwrap_or(0));
    Ok(messages)
}

/// Extract a numeric message id, accepting either a JSON number or a numeric
/// string (the hub has returned both shapes over time).
fn message_id(message: &Value) -> Option<u64> {
    match message.get("id") {
        Some(Value::Number(n)) => n.as_u64(),
        Some(Value::String(s)) => s.parse().ok(),
        _ => None,
    }
}

/// Run one agent command and post the result back to the `command` room.
///
/// A single execution does both jobs: lines stream into the bottom terminal
/// as they arrive (tagged `[agent]`, so John sees what the agent ran) and the
/// combined output is what gets posted.
///
/// `command` is the text after `!` (trimmed). It is dispatched on its JSON
/// envelope first (see `agent_command_reply`): a JSON `how == "command"`
/// runs the `command` field; `how == "llm"` is rejected; a JSON
/// `how == "mcp"` invokes an MCP tool (see `handle_mcp_command`) and its
/// result is posted back chunked `[n/m]`, citing `message_id`; anything
/// else falls through to the plain path and runs the raw text as a shell
/// command, as before.
fn handle_agent_command(
    client: &reqwest::blocking::Client,
    config: &HubConfig,
    app: &AppHandle,
    command: &str,
    message_id: Option<u64>,
) {
    // MCP dispatch: a JSON envelope with how == "mcp" is an MCP tool call,
    // not a shell command. (The `to` check already ran in the watcher:
    // a `to` naming someone else never reaches here, and a missing `to`
    // is a rejection inside the MCP handler, not a broadcast.)
    if let Ok(json) = serde_json::from_str::<Value>(command) {
        if json.get("how").and_then(|h| h.as_str()) == Some("mcp") {
            handle_mcp_command(client, config, app, &json, message_id);
            return;
        }
    }
    let reply = agent_command_reply(app, config, command);
    post_agent_reply(client, config, app, &reply);
}

/// Handle a `how: "mcp"` envelope (MCP spec §3/§5): validate, look up
/// the server, check the read-tool allowlist, invoke the tool, and post
/// the result (or a rejection) back to the `command` room, chunked
/// `[n/m]` at 7500 bytes, citing the hub message id. Reports never
/// start with `!`.
///
/// Validation order (first failure wins, nothing runs): envelope fields
/// (`resolve_mcp_command`), then server lookup, then the read-tool
/// allowlist, then the tool call itself (which also verifies via
/// `tools/list` that the server actually offers the tool).
fn handle_mcp_command(
    client: &reqwest::blocking::Client,
    config: &HubConfig,
    app: &AppHandle,
    json: &Value,
    message_id: Option<u64>,
) {
    let header = mcp_header(json, message_id);
    let call = match crate::mcp::resolve_mcp_command(json) {
        Ok(call) => call,
        Err(reason) => {
            post_chunked_reply(
                client,
                config,
                app,
                &format!("{}\nrejected: {}", header, reason),
            );
            return;
        }
    };
    let Some(server_cfg) = config.mcp.servers.get(&call.server) else {
        post_chunked_reply(
            client,
            config,
            app,
            &format!("{}\nrejected: unknown mcp server '{}'", header, call.server),
        );
        return;
    };
    if !server_cfg.read_tools.iter().any(|t| t == &call.tool) {
        post_chunked_reply(
            client,
            config,
            app,
            &format!(
                "{}\nrejected: tool '{}' is not a read tool",
                header, call.tool
            ),
        );
        return;
    }
    let text = match run_mcp_call_timed(
        &call.server,
        server_cfg,
        &call.tool,
        &call.args,
        call.timeout,
    ) {
        McpRun::Done(output) => format!("{}\n{}", header, output),
        McpRun::Rejected(msg) => format!("{}\nrejected: {}", header, msg),
        McpRun::TimedOut(secs) => format!(
            "{}\ntimed out after {}s (mcp call still running)",
            header, secs
        ),
    };
    post_chunked_reply(client, config, app, &text);
}

/// The first line of an MCP reply: `mcp <server>.<tool> (msg <id>)`.
/// Server/tool come from the envelope JSON when present as strings
/// (best effort — validation may have rejected before they were
/// checked); the hub message id is cited when known, so the sender can
/// correlate call → result.
fn mcp_header(json: &Value, message_id: Option<u64>) -> String {
    let server = json.get("server").and_then(|s| s.as_str());
    let tool = json.get("tool").and_then(|t| t.as_str());
    let mut header = String::from("mcp");
    match (server, tool) {
        (Some(s), Some(t)) => header.push_str(&format!(" {}.{}", s, t)),
        (Some(s), None) => header.push_str(&format!(" {}", s)),
        _ => {}
    }
    if let Some(id) = message_id {
        header.push_str(&format!(" (msg {})", id));
    }
    header
}

/// The result of an MCP tool call, for the reply back to the room.
enum McpRun {
    /// The tool ran and returned text.
    Done(String),
    /// The call failed (unknown tool, transport/protocol error, tool
    /// error). The message is a plain error (no "rejected:" prefix;
    /// the handler adds it).
    Rejected(String),
    /// The `time` budget expired while waiting. The MCP server child
    /// may still be running — this bounds the watcher's wait, it does
    /// not kill the child (same caveat as `AgentRun::TimedOut`; a real
    /// kill is a follow-up).
    TimedOut(u64),
}

/// Invoke an MCP tool, bounded by a wall-clock budget.
///
/// The call runs on a spawned thread and the watcher waits at most
/// `timeout`; on expiry it reports a timeout and moves on, leaving a
/// runaway MCP server to finish in the background. (The MCP client
/// itself is blocking; the timeout is enforced here, not in the
/// client — same pattern as `run_agent_command_timed`.)
fn run_mcp_call_timed(
    server_name: &str,
    server: &crate::config::McpServerConfig,
    tool: &str,
    args: &Value,
    timeout: Duration,
) -> McpRun {
    let server_name = server_name.to_string();
    let server = server.clone();
    let tool = tool.to_string();
    let args = args.clone();
    let (tx, rx) = mpsc::channel::<Result<String, String>>();
    thread::spawn(move || {
        let result = crate::mcp::call_mcp_tool(&server_name, &server, &tool, &args);
        let _ = tx.send(result);
    });
    match rx.recv_timeout(timeout) {
        Ok(Ok(text)) => McpRun::Done(text),
        Ok(Err(msg)) => McpRun::Rejected(msg),
        Err(mpsc::RecvTimeoutError::Timeout) => McpRun::TimedOut(timeout.as_secs()),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            McpRun::Rejected("mcp call ended without a result".to_string())
        }
    }
}

/// Post a reply back to the `command` room, chunked into `[n/m]` parts
/// of at most MAX_POST_BYTES of content each (the hub caps messages at
/// 8 KB). Each part is prefixed `[n/m] `. Used by the MCP path, whose
/// tool results can exceed one message. A failed POST stops the
/// remaining parts (and is reported in the terminal) so a partial
/// result is not spammed across the room.
fn post_chunked_reply(
    client: &reqwest::blocking::Client,
    config: &HubConfig,
    app: &AppHandle,
    text: &str,
) {
    let chunks = chunk_text(text, MAX_POST_BYTES);
    let total = chunks.len();
    let post_url = format!("{}/api/messages", config.hub_url.trim_end_matches('/'));
    for (i, chunk) in chunks.iter().enumerate() {
        let body = format!("[{}/{}] {}", i + 1, total, chunk);
        let payload = serde_json::json!({
            "room": "command",
            "body": body,
        });
        if let Err(err) = client
            .post(&post_url)
            .bearer_auth(&config.hub_token)
            .json(&payload)
            .send()
        {
            let _ = app.emit(
                "terminal-output",
                crate::terminal::TerminalOutputLine {
                    stream: "stderr",
                    line: format!("[hub] failed to post result: {}", err),
                    source: "agent",
                },
            );
            break;
        }
    }
}

/// Split text into chunks of at most `max_bytes` bytes, never splitting
/// a UTF-8 character. Always returns at least one chunk (possibly
/// empty, when the text is empty).
fn chunk_text(text: &str, max_bytes: usize) -> Vec<&str> {
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let mut end = (start + max_bytes).min(text.len());
        while end > start && !text.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            // A single char wider than max_bytes (cannot happen with a
            // sane max_bytes); take one char to guarantee progress.
            end = start
                + text[start..]
                    .chars()
                    .next()
                    .map(|c| c.len_utf8())
                    .unwrap_or(1);
            end = end.min(text.len());
        }
        chunks.push(&text[start..end]);
        start = end;
    }
    if chunks.is_empty() {
        chunks.push("");
    }
    chunks
}

/// Run one agent command and build the reply body to post back to the
/// `command` room.
///
/// Dispatch (spec §3/§4):
/// - JSON with `how == "command"`: run the `command` field through the
///   allowlist + executor. A missing/non-string `command` field is a
///   rejection; nothing runs. `time` (integer seconds) bounds the wait.
/// - JSON with `how == "llm"`: rejection — the app has no LLM backends.
/// - Anything else (not JSON, or JSON without a valid `how`): the plain
///   path — run the raw text as a shell command, as before.
///
/// The `$` line echoes what actually ran: the extracted command for a
/// JSON command, the raw text otherwise (and for a dispatch rejection,
/// the raw text, so the sender can see what was rejected).
fn agent_command_reply(app: &AppHandle, config: &HubConfig, command: &str) -> String {
    match resolve_agent_command(command) {
        Ok((to_run, timeout)) => {
            // Task 7: an ssh invocation is an interactive session
            // request, never a one-shot command. It is scoped to known
            // hosts and gated by the per-session popup in ssh.rs; the
            // one-shot allowlist still rejects ssh outright, so there
            // is no path around the popup. The envelope `time` budget
            // does not apply here — the session has its own idle/max
            // timeouts from config.
            match crate::ssh::run_agent_ssh_capture(app, &to_run, &config.ssh, MAX_POST_BYTES) {
                Ok(Some(output)) => return format!("$ {}\n{}", to_run, output),
                Ok(None) => {}
                Err(msg) => return format!("$ {}\n{}", to_run, msg),
            }
            match run_agent_command_timed(app, &to_run, timeout) {
                AgentRun::Done(output) => format!("$ {}\n{}", to_run, output),
                // The capture's Err already reads "rejected: ..." — post it
                // as-is. (The old code prepended a second "rejected: " here.)
                AgentRun::Rejected(msg) => format!("$ {}\n{}", to_run, msg),
                AgentRun::TimedOut(secs) => format!(
                    "$ {}\ntimed out after {}s (command still running)",
                    to_run, secs
                ),
            }
        }
        Err(reason) => format!("$ {}\nrejected: {}", command, reason),
    }
}

/// Resolve a `!` message into the shell command to run and an optional
/// wall-clock budget. Returns `Err(reason)` for a message that must be
/// rejected without running anything.
///
/// - Not JSON, or JSON that is not an object, or JSON without a valid
///   `how` → the plain path: run the raw text as a shell command.
/// - JSON `how == "command"` → the `command` field (string, required);
///   `time` (integer seconds, if present and a positive integer) is the
///   budget. A malformed `time` is ignored (no budget), not a rejection —
///   the command still runs, just unbounded like a plain command.
/// - JSON `how == "llm"` → rejection (the app has no LLM backends).
/// - `which` and `scope` are ignored: the app only runs locally, and its
///   allowlist is the enforcement.
///
/// Note: the watcher already parsed this text once for the `to` check.
/// Parsing again here is cheap (≤ 8 KB) and keeps addressing separate
/// from dispatch.
fn resolve_agent_command(command: &str) -> Result<(String, Option<Duration>), String> {
    let Ok(json) = serde_json::from_str::<Value>(command) else {
        return Ok((command.to_string(), None));
    };
    let Some(obj) = json.as_object() else {
        return Ok((command.to_string(), None));
    };
    match obj.get("how").and_then(|h| h.as_str()) {
        Some("command") => {
            let Some(cmd) = obj.get("command").and_then(|c| c.as_str()) else {
                return Err("command JSON needs a command string".to_string());
            };
            let timeout = obj
                .get("time")
                .and_then(|t| t.as_u64())
                .filter(|&s| s > 0)
                .map(Duration::from_secs);
            Ok((cmd.to_string(), timeout))
        }
        Some("llm") => Err("llm tasks are Helix-only — the app has no LLM backends".to_string()),
        _ => Ok((command.to_string(), None)),
    }
}

/// The result of running one agent command, for the reply back to the room.
enum AgentRun {
    /// Ran to completion; the combined output.
    Done(String),
    /// The allowlist rejected it (nothing ran). The message already reads
    /// "rejected: ..." (it comes from `run_agent_command_capture`).
    Rejected(String),
    /// The `time` budget expired while waiting. The child process is still
    /// running in the background — this bounds the watcher's wait, it does
    /// not kill the process. The executor (`terminal.rs`) has no timeout
    /// mechanism and no kill handle reaches this module; a real kill is a
    /// `terminal.rs` follow-up.
    TimedOut(u64),
}

/// Run an agent command, optionally bounded by a wall-clock budget.
///
/// With no budget this is exactly `run_agent_command_capture`. With a
/// budget the capture runs on a spawned thread and the watcher waits at
/// most that long; on expiry it reports a timeout and moves on, leaving
/// the runaway command to finish in the background (its output still
/// streams to the terminal via the events the capture emits).
fn run_agent_command_timed(app: &AppHandle, command: &str, timeout: Option<Duration>) -> AgentRun {
    let Some(timeout) = timeout else {
        return match run_agent_command_capture(app, command, MAX_POST_BYTES) {
            Ok(output) => AgentRun::Done(output),
            Err(msg) => AgentRun::Rejected(msg),
        };
    };
    let app = app.clone();
    let command = command.to_string();
    let (tx, rx) = mpsc::channel::<Result<String, String>>();
    thread::spawn(move || {
        let result = run_agent_command_capture(&app, &command, MAX_POST_BYTES);
        let _ = tx.send(result);
    });
    match rx.recv_timeout(timeout) {
        Ok(Ok(output)) => AgentRun::Done(output),
        Ok(Err(msg)) => AgentRun::Rejected(msg),
        Err(mpsc::RecvTimeoutError::Timeout) => AgentRun::TimedOut(timeout.as_secs()),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            AgentRun::Rejected("rejected: command thread ended without a result".to_string())
        }
    }
}

/// Post a reply back to the `command` room. A failed POST is reported in
/// the terminal (stderr) so the failure is visible instead of silent.
fn post_agent_reply(
    client: &reqwest::blocking::Client,
    config: &HubConfig,
    app: &AppHandle,
    reply: &str,
) {
    let post_url = format!("{}/api/messages", config.hub_url.trim_end_matches('/'));
    let payload = serde_json::json!({
        "room": "command",
        "body": reply,
    });
    if let Err(err) = client
        .post(&post_url)
        .bearer_auth(&config.hub_token)
        .json(&payload)
        .send()
    {
        let _ = app.emit(
            "terminal-output",
            crate::terminal::TerminalOutputLine {
                stream: "stderr",
                line: format!("[hub] failed to post result: {}", err),
                source: "agent",
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_cursor_accepts_each_id_once() {
        // GIVEN a cursor at 100:
        let mut cursor = PollCursor {
            last_seen_id: Some(100),
        };
        // WHEN old, duplicate, and new ids arrive,
        // THEN only the new id is handled, exactly once:
        assert!(!cursor.accept(99));
        assert!(!cursor.accept(100));
        assert!(cursor.accept(101));
        assert!(!cursor.accept(101));
    }

    #[test]
    fn cursor_persistence_roundtrips_and_corrupt_file_is_none() {
        // GIVEN a scratch cursor file:
        let dir = std::env::temp_dir().join(format!("hub-cursor-test-{}", std::process::id()));
        let path = dir.join("hub-cursor.json");
        // WHEN saved and loaded, THEN the id survives a restart:
        save_cursor(&path, 4242);
        assert_eq!(load_cursor(&path), Some(4242));
        // WHEN the file is corrupt, THEN None (caller re-seeds to the
        // newest id instead of replaying):
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(load_cursor(&path), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn backoff_doubles_to_cap_and_single_failure_is_suppressed() {
        // GIVEN repeated poll failures:
        assert_eq!(backoff_delay(0), Duration::from_secs(5));
        assert_eq!(backoff_delay(1), Duration::from_secs(5));
        assert_eq!(backoff_delay(2), Duration::from_secs(10));
        assert_eq!(backoff_delay(3), Duration::from_secs(20));
        assert_eq!(backoff_delay(10), Duration::from_secs(60));
        // WHEN failures are recorded, THEN the first is UI-suppressed
        // and the second is shown; success resets:
        let mut tracker = FailureTracker::default();
        assert!(!tracker.record_failure());
        assert!(tracker.record_failure());
        assert!(tracker.record_success());
        assert!(!tracker.record_failure());
    }
}

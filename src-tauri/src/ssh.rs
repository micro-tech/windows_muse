//! Agent-invoked interactive SSH sessions (task 7).
//!
//! Deliberately separate from the one-shot agent path in `terminal.rs`:
//! `ssh` is NOT on the one-shot allowlist and never runs through
//! PowerShell. An agent SSH request is parsed here, scoped to known
//! hosts only, gated by a per-session popup approval in the shell UI,
//! and only then spawned as a direct `ssh` child process with piped
//! stdio and a forced remote TTY (`-tt`) — the closest supported
//! equivalent to ConPTY in this app without adding a PTY crate. Output
//! streams to the bottom terminal line by line and is returned for the
//! hub reply, exactly like one-shot agent commands.
//!
//! Safety invariants, all deliberate:
//! - Known hosts only: `bot`, `192.168.1.168`, `100.84.56.110`, user
//!   `cobble` only. Anything else is rejected before a popup exists.
//! - Per-session popup approval showing host and exact remote command.
//!   Denied or expired (unanswered) means nothing starts, ever. There
//!   is no blanket or standing permission.
//! - Credential route (John, 2026-12-07): key file on the ASUS. The app
//!   only ever references a key PATH from config; key material is never
//!   read, logged, or sent anywhere by this code.
//! - Idle + max-duration timeouts kill hung sessions; John can kill a
//!   live session from the terminal header; terminal input routes into
//!   the live session while one is active.
//! - Every request is logged (host, command, approval outcome,
//!   start/end, exit) to `logs/ssh-sessions.log` in the app config dir.
//! - Batch mode (task 8): several remote commands in one request under
//!   ONE popup listing every command; sequential, stop on failure.
//!   Agent stdin into a live session (nano) is deliberately not built:
//!   the hub watcher thread blocks for the whole session, so follow-up
//!   input cannot arrive, and a TUI needs raw control bytes this
//!   line-based piped session does not carry.

use crate::allowlist::token_has_forbidden_char;
use crate::config::{app_config_dir, SshConfig};
use crate::terminal::{truncate_utf8_safe, TerminalOutputLine};
use serde::Serialize;
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};

/// Hosts an agent SSH session may target. The R630 Helix box only:
/// LAN name, LAN address, tailnet address.
pub const ALLOWED_SSH_HOSTS: &[&str] = &["bot", "192.168.1.168", "100.84.56.110"];

/// The only remote user an agent SSH session may log in as.
pub const ALLOWED_SSH_USER: &str = "cobble";

/// A parsed, scoped agent SSH request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshRequest {
    pub host: String,
    pub user: String,
    /// Remote command tokens, exactly as approved in the popup.
    pub remote_command: Vec<String>,
}

impl SshRequest {
    /// Human-readable form shown in the popup, terminal, log, and hub.
    pub fn display_command(&self) -> String {
        format!(
            "ssh {}@{} {}",
            self.user,
            self.host,
            self.remote_command.join(" ")
        )
    }
}

/// Maximum remote commands in one batch approval.
pub const MAX_BATCH_COMMANDS: usize = 10;

/// A parsed, scoped SSH batch: one target, several remote commands,
/// one approval popup listing every command exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshBatchRequest {
    pub host: String,
    pub user: String,
    pub remote_commands: Vec<Vec<String>>,
}

impl SshBatchRequest {
    pub fn requests(&self) -> Vec<SshRequest> {
        self.remote_commands
            .iter()
            .map(|remote_command| SshRequest {
                host: self.host.clone(),
                user: self.user.clone(),
                remote_command: remote_command.clone(),
            })
            .collect()
    }

    /// Numbered list shown in the popup, terminal, and hub reply.
    pub fn display_commands(&self) -> String {
        let total = self.remote_commands.len();
        self.requests()
            .iter()
            .enumerate()
            .map(|(i, r)| format!("[{}/{}] {}", i + 1, total, r.display_command()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn log_summary(&self) -> String {
        format!(
            "ssh-batch {}@{} ({} commands)",
            self.user,
            self.host,
            self.remote_commands.len()
        )
    }
}

fn validate_target(target: &str) -> Result<(String, String), String> {
    if target.starts_with('-') {
        return Err("ssh flags are not allowed; the app builds the ssh options".to_string());
    }
    let (user, host) = match target.split_once('@') {
        Some((user, host)) => (user, host),
        None => (ALLOWED_SSH_USER, target),
    };
    if user != ALLOWED_SSH_USER {
        return Err(format!(
            "ssh user '{}' is not allowed; only '{}'",
            user, ALLOWED_SSH_USER
        ));
    }
    if !ALLOWED_SSH_HOSTS.contains(&host) {
        return Err(format!(
            "ssh host '{}' is not on the known-host list ({})",
            host,
            ALLOWED_SSH_HOSTS.join(", ")
        ));
    }
    Ok((user.to_string(), host.to_string()))
}

fn parse_remote_command(text: &str) -> Result<Vec<String>, String> {
    let tokens: Vec<String> = text.split_whitespace().map(|t| t.to_string()).collect();
    if tokens.is_empty() {
        return Err(
            "ssh needs a remote command; a bare login shell is not an agent session".to_string(),
        );
    }
    for token in &tokens {
        if let Some(bad) = token_has_forbidden_char(token) {
            return Err(format!(
                "token '{}' contains forbidden character '{}'",
                token, bad
            ));
        }
    }
    Ok(tokens)
}

fn finish_batch(target: &str, command_texts: Vec<String>) -> Result<SshBatchRequest, String> {
    if command_texts.len() < 2 {
        return Err("ssh-batch needs at least 2 remote commands".to_string());
    }
    if command_texts.len() > MAX_BATCH_COMMANDS {
        return Err(format!(
            "ssh-batch is capped at {} commands",
            MAX_BATCH_COMMANDS
        ));
    }
    let (user, host) = validate_target(target)?;
    let mut remote_commands = Vec::new();
    for text in &command_texts {
        remote_commands.push(parse_remote_command(text)?);
    }
    Ok(SshBatchRequest {
        host,
        user,
        remote_commands,
    })
}

/// Parse an SSH batch request. Two forms, same validation:
/// plain multiline (`ssh-batch cobble@bot` then one remote command per
/// line) and JSON (`{"how":"ssh-batch","target":"cobble@bot",
/// "commands":["hostname","uptime"]}`).
/// `Ok(None)` = not a batch request; `Err` = reject, no popup.
pub fn parse_ssh_batch_command(command: &str) -> Result<Option<SshBatchRequest>, String> {
    let trimmed = command.trim();
    if trimmed.starts_with('{') {
        let Ok(json) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            return Ok(None);
        };
        if json.get("how").and_then(|h| h.as_str()) != Some("ssh-batch") {
            return Ok(None);
        }
        let Some(target) = json.get("target").and_then(|t| t.as_str()) else {
            return Err("ssh-batch JSON needs a target string".to_string());
        };
        let Some(commands) = json.get("commands").and_then(|c| c.as_array()) else {
            return Err("ssh-batch JSON needs a commands array".to_string());
        };
        let mut texts = Vec::new();
        for entry in commands {
            let Some(text) = entry.as_str() else {
                return Err("ssh-batch commands must be strings".to_string());
            };
            texts.push(text.to_string());
        }
        return finish_batch(target, texts).map(Some);
    }
    let mut lines = trimmed.lines();
    let Some(first) = lines.next() else {
        return Ok(None);
    };
    let head: Vec<&str> = first.split_whitespace().collect();
    if head.is_empty() || !head[0].eq_ignore_ascii_case("ssh-batch") {
        return Ok(None);
    }
    if head.len() != 2 {
        return Err("ssh-batch needs exactly one target: ssh-batch cobble@bot".to_string());
    }
    let texts: Vec<String> = lines
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    finish_batch(head[1], texts).map(Some)
}

/// Parse an agent command as an SSH session request.
///
/// Returns `Ok(None)` when the command is not an ssh invocation at all
/// (the caller falls through to the one-shot allowlist path),
/// `Ok(Some(request))` for a scoped ssh request, and `Err(reason)` for
/// an ssh invocation that must be rejected without a popup.
pub fn parse_ssh_command(command: &str) -> Result<Option<SshRequest>, String> {
    let tokens: Vec<&str> = command.trim().split_whitespace().collect();
    if tokens.is_empty() || !tokens[0].eq_ignore_ascii_case("ssh") {
        return Ok(None);
    }
    // No agent-supplied ssh flags: the app builds the ssh argv itself
    // (key path, BatchMode, timeouts). A flag token here could smuggle
    // a different key, a proxy jump, or local forwarding past the popup.
    if tokens.len() < 2 {
        return Err("ssh needs a target host and a remote command".to_string());
    }
    let (user, host) = validate_target(tokens[1])?;
    let remote_command = parse_remote_command(&tokens[2..].join(" "))?;
    Ok(Some(SshRequest {
        host,
        user,
        remote_command,
    }))
}

/// Outcome of waiting on a popup approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalOutcome {
    Approved,
    Denied,
    /// Unanswered popup: the session never starts. Never auto-approves.
    Expired,
}

/// Per-session popup approval gate. Each request gets its own id and
/// channel; the UI answers by id; waiting is bounded by a timeout.
#[derive(Default)]
pub struct ApprovalGate {
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, mpsc::Sender<bool>>>,
}

impl ApprovalGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a pending approval; returns its id and the receiver the
    /// session thread waits on.
    pub fn request(&self) -> (u64, mpsc::Receiver<bool>) {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = mpsc::channel();
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(id, tx);
        }
        (id, rx)
    }

    /// Answer a pending approval from the UI. False when the id is
    /// unknown or already answered/expired.
    pub fn respond(&self, id: u64, approved: bool) -> bool {
        let sender = self
            .pending
            .lock()
            .ok()
            .and_then(|mut pending| pending.remove(&id));
        match sender {
            Some(tx) => tx.send(approved).is_ok(),
            None => false,
        }
    }

    /// Wait for the answer, bounded by `timeout`. Expiry cleans up the
    /// pending entry so a late UI click cannot resurrect the session.
    pub fn wait(&self, id: u64, rx: &mpsc::Receiver<bool>, timeout: Duration) -> ApprovalOutcome {
        match rx.recv_timeout(timeout) {
            Ok(true) => ApprovalOutcome::Approved,
            Ok(false) => ApprovalOutcome::Denied,
            Err(_) => {
                if let Ok(mut pending) = self.pending.lock() {
                    pending.remove(&id);
                }
                ApprovalOutcome::Expired
            }
        }
    }
}

fn approval_gate() -> &'static ApprovalGate {
    static GATE: OnceLock<ApprovalGate> = OnceLock::new();
    GATE.get_or_init(ApprovalGate::new)
}

/// Answer a popup approval from the shell UI (Tauri command target).
pub fn respond_ssh_approval(id: u64, approved: bool) -> bool {
    approval_gate().respond(id, approved)
}

/// The live session, if any: input channel + kill flag for the UI.
struct ActiveSession {
    input_tx: mpsc::Sender<String>,
    kill: std::sync::Arc<AtomicBool>,
}

fn active_session() -> &'static Mutex<Option<ActiveSession>> {
    static ACTIVE: OnceLock<Mutex<Option<ActiveSession>>> = OnceLock::new();
    ACTIVE.get_or_init(|| Mutex::new(None))
}

/// Route a line of terminal input into the live SSH session.
/// False when no session is active (the UI then treats it as a normal
/// human command).
pub fn send_session_input(line: String) -> bool {
    match active_session().lock() {
        Ok(guard) => match &*guard {
            Some(session) => session.input_tx.send(line).is_ok(),
            None => false,
        },
        Err(_) => false,
    }
}

/// Kill the live SSH session from the UI. False when none is active.
pub fn kill_active_session() -> bool {
    match active_session().lock() {
        Ok(guard) => match &*guard {
            Some(session) => {
                session.kill.store(true, Ordering::SeqCst);
                true
            }
            None => false,
        },
        Err(_) => false,
    }
}

/// Popup payload emitted to the shell UI as `ssh-approval-request`.
#[derive(Debug, Clone, Serialize)]
pub struct SshApprovalRequest {
    pub id: u64,
    pub host: String,
    pub user: String,
    pub command: String,
    pub expires_in_secs: u64,
}

/// Session state payload emitted as `ssh-session-state`.
#[derive(Debug, Clone, Serialize)]
pub struct SshSessionState {
    pub active: bool,
    pub host: String,
}

/// Why a session process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEnd {
    Exited,
    IdleTimeout,
    MaxDuration,
    Killed,
}

impl SessionEnd {
    pub fn label(self) -> &'static str {
        match self {
            SessionEnd::Exited => "exited",
            SessionEnd::IdleTimeout => "killed by idle timeout",
            SessionEnd::MaxDuration => "killed by max session duration",
            SessionEnd::Killed => "killed from the UI",
        }
    }
}

/// Result of running one session process to completion.
pub struct SessionOutcome {
    pub code: Option<i32>,
    pub output: String,
    pub end: SessionEnd,
}

/// Run a session child process: stream output lines to `on_line`,
/// forward input lines to its stdin, enforce idle/max timeouts and the
/// kill flag. Generic over the command so the timeout/kill behavior is
/// testable without a real ssh server.
pub fn run_session_process(
    mut command: Command,
    idle_timeout: Duration,
    max_duration: Duration,
    kill: &AtomicBool,
    input_rx: &mpsc::Receiver<String>,
    on_line: &mut dyn FnMut(&'static str, &str),
) -> Result<SessionOutcome, String> {
    let mut child: Child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("failed to start session: {}", err))?;

    let (tx, rx) = mpsc::channel::<(&'static str, String)>();
    let mut readers = Vec::new();
    for (stream_name, stream) in [
        (
            "stdout",
            child
                .stdout
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
        ),
        (
            "stderr",
            child
                .stderr
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
        ),
    ] {
        let Some(stream) = stream else { continue };
        let tx = tx.clone();
        readers.push(thread::spawn(move || {
            let reader = BufReader::new(stream);
            for line in reader.lines() {
                match line {
                    Ok(line) => {
                        if tx.send((stream_name, line)).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        }));
    }
    drop(tx);

    let mut stdin = child.stdin.take();
    let started = Instant::now();
    let mut last_activity = Instant::now();
    let mut output = String::new();
    let end;
    loop {
        // Forward any queued terminal input.
        while let Ok(line) = input_rx.try_recv() {
            if let Some(stdin) = stdin.as_mut() {
                let _ = writeln!(stdin, "{}", line);
                let _ = stdin.flush();
            }
            last_activity = Instant::now();
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok((stream, line)) => {
                last_activity = Instant::now();
                if !output.is_empty() {
                    output.push('\n');
                }
                output.push_str(&line);
                on_line(stream, &line);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {}
        }
        match child.try_wait() {
            Ok(Some(_)) => {
                end = SessionEnd::Exited;
                break;
            }
            Ok(None) => {}
            Err(_) => {
                end = SessionEnd::Exited;
                break;
            }
        }
        if kill.load(Ordering::SeqCst) {
            end = SessionEnd::Killed;
            break;
        }
        if last_activity.elapsed() >= idle_timeout {
            end = SessionEnd::IdleTimeout;
            break;
        }
        if started.elapsed() >= max_duration {
            end = SessionEnd::MaxDuration;
            break;
        }
    }
    if end != SessionEnd::Exited {
        let _ = child.kill();
    }
    // Drain any final output so the hub reply is not missing the tail.
    while let Ok((stream, line)) = rx.recv_timeout(Duration::from_millis(200)) {
        if !output.is_empty() {
            output.push('\n');
        }
        output.push_str(&line);
        on_line(stream, &line);
    }
    for reader in readers {
        let _ = reader.join();
    }
    let code = child.wait().ok().and_then(|status| status.code());
    Ok(SessionOutcome { code, output, end })
}

/// Resolve the SSH key path: config override, else the default under
/// the app config dir (`ssh/id_ed25519_bot`). Path only — key material
/// is never read by this app.
pub fn resolve_key_path(config: &SshConfig) -> Option<PathBuf> {
    if let Some(path) = &config.key_path {
        let trimmed = path.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    app_config_dir().map(|dir| dir.join("ssh").join("id_ed25519_bot"))
}

fn log_session_event(event: &str) {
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
        .open(log_dir.join("ssh-sessions.log"))
    {
        let _ = writeln!(file, "{} {}", secs, event);
    }
}

fn emit_line(app: &AppHandle, stream: &'static str, line: String) {
    let _ = app.emit(
        "terminal-output",
        TerminalOutputLine {
            stream,
            line,
            source: "agent",
        },
    );
}

fn ensure_not_busy(display: &str) -> Result<(), String> {
    // One live session at a time: a second request while one runs is
    // rejected loud instead of queueing behind an approval popup.
    let busy = matches!(active_session().lock(), Ok(guard) if guard.is_some());
    if busy {
        log_session_event(&format!("rejected busy: {}", display));
        return Err("rejected: an SSH session is already active".to_string());
    }
    Ok(())
}

fn ensure_key(app: &AppHandle, config: &SshConfig, display: &str) -> Result<PathBuf, String> {
    let Some(key_path) = resolve_key_path(config) else {
        return Err("rejected: no app config dir for the SSH key path".to_string());
    };
    if !key_path.is_file() {
        let msg = format!(
            "rejected: SSH key file not found at {} — generate it on the ASUS and install the public half on bot (see README)",
            key_path.display()
        );
        log_session_event(&format!("rejected missing-key: {}", display));
        emit_line(app, "stderr", format!("[agent] {}", msg));
        return Err(msg);
    }
    Ok(key_path)
}

/// One popup approval for a single session or a whole batch. Nothing
/// spawns before this returns Ok; denied/expired fail closed and loud.
fn request_approval(
    app: &AppHandle,
    host: &str,
    user: &str,
    popup_command: &str,
    log_display: &str,
    config: &SshConfig,
) -> Result<(), String> {
    let approval_timeout = Duration::from_secs(config.approval_timeout_secs.max(1));
    let (approval_id, approval_rx) = approval_gate().request();
    let _ = app.emit(
        "ssh-approval-request",
        SshApprovalRequest {
            id: approval_id,
            host: host.to_string(),
            user: user.to_string(),
            command: popup_command.to_string(),
            expires_in_secs: approval_timeout.as_secs(),
        },
    );
    emit_line(
        app,
        "stderr",
        format!(
            "[agent] SSH approval requested: {} (expires in {}s)",
            log_display,
            approval_timeout.as_secs()
        ),
    );
    match approval_gate().wait(approval_id, &approval_rx, approval_timeout) {
        ApprovalOutcome::Approved => Ok(()),
        ApprovalOutcome::Denied => {
            log_session_event(&format!("denied: {}", log_display));
            emit_line(app, "stderr", "[agent] SSH session denied".to_string());
            Err("rejected: SSH session denied at the popup".to_string())
        }
        ApprovalOutcome::Expired => {
            log_session_event(&format!("expired: {}", log_display));
            emit_line(
                app,
                "stderr",
                "[agent] SSH approval expired; no session started".to_string(),
            );
            Err("rejected: SSH approval expired; no session started".to_string())
        }
    }
}

/// Spawn one already-approved session and run it to completion.
fn run_approved(
    app: &AppHandle,
    request: &SshRequest,
    config: &SshConfig,
    key_path: &PathBuf,
) -> Result<SessionOutcome, String> {
    let display = request.display_command();
    let mut cmd = Command::new("ssh");
    cmd.args([
        "-tt",
        "-i",
        &key_path.to_string_lossy(),
        "-o",
        "BatchMode=yes",
        "-o",
        "IdentitiesOnly=yes",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=2",
        &format!("{}@{}", request.user, request.host),
    ]);
    cmd.args(&request.remote_command);

    let (input_tx, input_rx) = mpsc::channel::<String>();
    let kill = std::sync::Arc::new(AtomicBool::new(false));
    {
        let mut guard = active_session()
            .lock()
            .map_err(|_| "rejected: session registry unavailable".to_string())?;
        *guard = Some(ActiveSession {
            input_tx,
            kill: kill.clone(),
        });
    }
    let _ = app.emit(
        "ssh-session-state",
        SshSessionState {
            active: true,
            host: request.host.clone(),
        },
    );
    log_session_event(&format!("approved start: {}", display));
    emit_line(app, "stderr", format!("[agent] SSH session: {}", display));

    let app_clone = app.clone();
    let outcome = run_session_process(
        cmd,
        Duration::from_secs(config.idle_timeout_secs.max(1)),
        Duration::from_secs(config.max_session_secs.max(1)),
        &kill,
        &input_rx,
        &mut |stream, line| {
            emit_line(&app_clone, stream, line.to_string());
        },
    );

    {
        if let Ok(mut guard) = active_session().lock() {
            *guard = None;
        }
    }
    let _ = app.emit(
        "ssh-session-state",
        SshSessionState {
            active: false,
            host: request.host.clone(),
        },
    );
    match &outcome {
        Ok(outcome) => {
            log_session_event(&format!(
                "end {} exit={:?}: {}",
                outcome.end.label(),
                outcome.code,
                display
            ));
            emit_line(
                app,
                "stderr",
                format!(
                    "[agent] SSH session {} (exit {})",
                    outcome.end.label(),
                    outcome.code.unwrap_or(-1)
                ),
            );
        }
        Err(msg) => {
            log_session_event(&format!("failed {}: {}", msg, display));
            emit_line(
                app,
                "stderr",
                format!("[agent] SSH session failed: {}", msg),
            );
        }
    }
    outcome
}

/// Run batch steps sequentially, stopping at the first failure
/// (spawn error, nonzero exit, timeout/kill). Returns one result per
/// attempted step; unattempted steps are absent, which is how the
/// caller knows the batch stopped early.
pub fn run_batch_sequence<F>(
    requests: &[SshRequest],
    mut runner: F,
) -> Vec<Result<SessionOutcome, String>>
where
    F: FnMut(usize, &SshRequest) -> Result<SessionOutcome, String>,
{
    let mut results = Vec::new();
    for (i, request) in requests.iter().enumerate() {
        let result = runner(i, request);
        let failed = match &result {
            Ok(outcome) => outcome.end != SessionEnd::Exited || outcome.code != Some(0),
            Err(_) => true,
        };
        results.push(result);
        if failed {
            break;
        }
    }
    results
}

fn run_agent_ssh_batch(
    app: &AppHandle,
    batch: &SshBatchRequest,
    config: &SshConfig,
    max_bytes: usize,
) -> Result<String, String> {
    let summary = batch.log_summary();
    ensure_not_busy(&summary)?;
    let key_path = ensure_key(app, config, &summary)?;
    request_approval(
        app,
        &batch.host,
        &batch.user,
        &batch.display_commands(),
        &summary,
        config,
    )?;
    let requests = batch.requests();
    let total = requests.len();
    let results = run_batch_sequence(&requests, |i, request| {
        emit_line(
            app,
            "stderr",
            format!(
                "[agent] [{}/{}] {}",
                i + 1,
                total,
                request.display_command()
            ),
        );
        run_approved(app, request, config, &key_path)
    });
    let mut sections = Vec::new();
    for (i, result) in results.iter().enumerate() {
        let header = format!("[{}/{}] {}", i + 1, total, requests[i].display_command());
        let body = match result {
            Ok(outcome) => {
                let out = if outcome.output.is_empty() {
                    "(no output)".to_string()
                } else {
                    outcome.output.clone()
                };
                format!("{} (exit {})\n{}", header, outcome.code.unwrap_or(-1), out)
            }
            Err(msg) => format!("{} failed\n{}", header, msg),
        };
        sections.push(body);
    }
    if results.len() < total {
        sections.push(format!(
            "[batch stopped after command {}/{}: failure, remaining commands not run]",
            results.len(),
            total
        ));
    }
    Ok(truncate_utf8_safe(&sections.join("\n"), max_bytes))
}

/// Run one agent SSH session (or batch) request end to end:
/// parse/scope, popup approval, spawn, stream, log, return combined
/// output for the hub.
///
/// `Ok(None)` means the command was not ssh at all (caller falls
/// through to the one-shot path). `Err` is a rejection/failure message
/// for the hub reply; nothing ran, or the session failed loud.
pub fn run_agent_ssh_capture(
    app: &AppHandle,
    command: &str,
    config: &SshConfig,
    max_bytes: usize,
) -> Result<Option<String>, String> {
    if let Some(batch) = parse_ssh_batch_command(command)? {
        return run_agent_ssh_batch(app, &batch, config, max_bytes).map(Some);
    }
    let request = match parse_ssh_command(command)? {
        Some(request) => request,
        None => return Ok(None),
    };
    let display = request.display_command();
    ensure_not_busy(&display)?;
    let key_path = ensure_key(app, config, &display)?;
    request_approval(
        app,
        &request.host,
        &request.user,
        &display,
        &display,
        config,
    )?;
    match run_approved(app, &request, config, &key_path) {
        Ok(outcome) => {
            let output = if outcome.output.is_empty() {
                format!(
                    "(no output, {}, exit code {})",
                    outcome.end.label(),
                    outcome.code.unwrap_or(-1)
                )
            } else if outcome.end != SessionEnd::Exited {
                format!("{}\n[session {}]", outcome.output, outcome.end.label())
            } else {
                outcome.output
            };
            Ok(Some(truncate_utf8_safe(&output, max_bytes)))
        }
        Err(msg) => Err(format!("rejected: {}", msg)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Test names: method_setup_expectedOutcome, given/when/then.

    #[test]
    fn parse_ssh_command_with_non_ssh_command_returns_none() {
        // GIVEN a one-shot allowlisted command:
        // WHEN it is parsed as ssh,
        // THEN it is not an ssh request (one-shot path unchanged):
        assert_eq!(parse_ssh_command("hostname"), Ok(None));
        assert_eq!(parse_ssh_command("Get-Process"), Ok(None));
    }

    #[test]
    fn parse_ssh_command_with_known_host_is_scoped() {
        // GIVEN ssh to bot with a remote command:
        let parsed = parse_ssh_command("ssh cobble@bot hostname");
        // WHEN parsed, THEN user/host/command are exact:
        assert_eq!(
            parsed,
            Ok(Some(SshRequest {
                host: "bot".to_string(),
                user: "cobble".to_string(),
                remote_command: vec!["hostname".to_string()],
            }))
        );
    }

    #[test]
    fn parse_ssh_command_with_unlisted_host_is_rejected() {
        // GIVEN ssh to a host not on the known list:
        // WHEN parsed, THEN rejected before any popup:
        assert!(parse_ssh_command("ssh cobble@example.com hostname").is_err());
        assert!(parse_ssh_command("ssh cobble@192.168.1.50 hostname").is_err());
    }

    #[test]
    fn parse_ssh_command_with_wrong_user_is_rejected() {
        // GIVEN ssh as root to a known host:
        // WHEN parsed, THEN rejected:
        assert!(parse_ssh_command("ssh root@bot hostname").is_err());
    }

    #[test]
    fn parse_ssh_command_with_agent_flags_is_rejected() {
        // GIVEN agent-supplied ssh flags (key/proxy smuggling):
        // WHEN parsed, THEN rejected:
        assert!(parse_ssh_command("ssh -i otherkey cobble@bot hostname").is_err());
        assert!(parse_ssh_command("ssh -L 8080:localhost:80 cobble@bot hostname").is_err());
    }

    #[test]
    fn parse_ssh_command_with_shell_operator_is_rejected() {
        // GIVEN a remote command chaining a second command:
        // WHEN parsed, THEN rejected for the operator:
        assert!(parse_ssh_command("ssh cobble@bot hostname; rm -rf /").is_err());
        assert!(parse_ssh_command("ssh cobble@bot hostname | tee x").is_err());
    }

    #[test]
    fn parse_ssh_command_without_remote_command_is_rejected() {
        // GIVEN a bare login shell request:
        // WHEN parsed, THEN rejected:
        assert!(parse_ssh_command("ssh cobble@bot").is_err());
    }

    #[test]
    fn approval_gate_with_approval_returns_approved() {
        // GIVEN a pending approval answered yes:
        let gate = ApprovalGate::new();
        let (id, rx) = gate.request();
        assert!(gate.respond(id, true));
        // WHEN waited on, THEN approved:
        assert_eq!(
            gate.wait(id, &rx, Duration::from_secs(1)),
            ApprovalOutcome::Approved
        );
    }

    #[test]
    fn approval_gate_with_denial_returns_denied() {
        // GIVEN a pending approval answered no:
        let gate = ApprovalGate::new();
        let (id, rx) = gate.request();
        assert!(gate.respond(id, false));
        // WHEN waited on, THEN denied:
        assert_eq!(
            gate.wait(id, &rx, Duration::from_secs(1)),
            ApprovalOutcome::Denied
        );
    }

    #[test]
    fn approval_gate_with_no_answer_expires_and_starts_nothing() {
        // GIVEN an unanswered popup:
        let gate = ApprovalGate::new();
        let (id, rx) = gate.request();
        // WHEN the wait times out, THEN expired, and a late click
        // cannot resurrect it:
        assert_eq!(
            gate.wait(id, &rx, Duration::from_millis(20)),
            ApprovalOutcome::Expired
        );
        assert!(!gate.respond(id, true));
    }

    #[cfg(unix)]
    #[test]
    fn run_session_process_with_echo_streams_output_and_exits() {
        // GIVEN a short-lived session process:
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo hello-from-session"]);
        let (_input_tx, input_rx) = mpsc::channel::<String>();
        let kill = AtomicBool::new(false);
        let mut lines = Vec::new();
        // WHEN run, THEN output is captured and end is Exited:
        let outcome = run_session_process(
            cmd,
            Duration::from_secs(5),
            Duration::from_secs(10),
            &kill,
            &input_rx,
            &mut |_stream, line| lines.push(line.to_string()),
        )
        .expect("session runs");
        assert_eq!(outcome.end, SessionEnd::Exited);
        assert_eq!(outcome.output, "hello-from-session");
        assert_eq!(lines, vec!["hello-from-session".to_string()]);
    }

    #[cfg(unix)]
    #[test]
    fn run_session_process_with_hung_child_is_killed_by_idle_timeout() {
        // GIVEN a hung session process producing no output:
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30"]);
        let (_input_tx, input_rx) = mpsc::channel::<String>();
        let kill = AtomicBool::new(false);
        // WHEN run with a short idle timeout, THEN it is killed:
        let outcome = run_session_process(
            cmd,
            Duration::from_millis(150),
            Duration::from_secs(30),
            &kill,
            &input_rx,
            &mut |_stream, _line| {},
        )
        .expect("session runs");
        assert_eq!(outcome.end, SessionEnd::IdleTimeout);
    }

    #[test]
    fn parse_ssh_batch_plain_multiline_lists_every_command() {
        // GIVEN a plain multiline batch:
        let parsed = parse_ssh_batch_command(
            "ssh-batch cobble@bot\nhostname\ntail -n 5 /home/cobble/helix/logs/error_log.md",
        );
        // WHEN parsed, THEN both commands are scoped and listed numbered:
        let batch = parsed.expect("valid").expect("batch");
        assert_eq!(batch.remote_commands.len(), 2);
        assert_eq!(
            batch.display_commands(),
            "[1/2] ssh cobble@bot hostname\n[2/2] ssh cobble@bot tail -n 5 /home/cobble/helix/logs/error_log.md"
        );
    }

    #[test]
    fn parse_ssh_batch_json_form_is_scoped() {
        // GIVEN the JSON envelope form:
        let parsed = parse_ssh_batch_command(
            r#"{"how":"ssh-batch","target":"cobble@bot","commands":["hostname","uptime"]}"#,
        );
        // WHEN parsed, THEN same batch shape:
        let batch = parsed.expect("valid").expect("batch");
        assert_eq!(batch.host, "bot");
        assert_eq!(batch.remote_commands.len(), 2);
    }

    #[test]
    fn parse_ssh_batch_with_bad_member_is_rejected_wholesale() {
        // GIVEN one good and one operator-smuggling command:
        // WHEN parsed, THEN the whole batch is rejected, no popup:
        assert!(
            parse_ssh_batch_command("ssh-batch cobble@bot\nhostname\nuptime; rm -rf /").is_err()
        );
        assert!(parse_ssh_batch_command("ssh-batch root@bot\nhostname\nuptime").is_err());
        assert!(parse_ssh_batch_command("ssh-batch cobble@example.com\nhostname\nuptime").is_err());
        assert!(parse_ssh_batch_command("ssh-batch cobble@bot\nhostname").is_err());
    }

    #[test]
    fn parse_ssh_batch_with_non_batch_command_returns_none() {
        // GIVEN single ssh and one-shot commands:
        // WHEN parsed as batch, THEN none (single path preserved):
        assert_eq!(parse_ssh_batch_command("ssh cobble@bot hostname"), Ok(None));
        assert_eq!(parse_ssh_batch_command("hostname"), Ok(None));
    }

    #[test]
    fn run_batch_sequence_stops_at_first_failure() {
        // GIVEN three requests, the second failing:
        let requests = vec![
            SshRequest {
                host: "bot".into(),
                user: "cobble".into(),
                remote_command: vec!["a".into()],
            },
            SshRequest {
                host: "bot".into(),
                user: "cobble".into(),
                remote_command: vec!["b".into()],
            },
            SshRequest {
                host: "bot".into(),
                user: "cobble".into(),
                remote_command: vec!["c".into()],
            },
        ];
        let mut ran = Vec::new();
        // WHEN run sequentially, THEN the third never runs:
        let results = run_batch_sequence(&requests, |i, _| {
            ran.push(i);
            Ok(SessionOutcome {
                code: Some(if i == 1 { 1 } else { 0 }),
                output: String::new(),
                end: SessionEnd::Exited,
            })
        });
        assert_eq!(ran, vec![0, 1]);
        assert_eq!(results.len(), 2);
    }

    #[test]
    fn approval_overlay_anchored_over_terminal_not_window_center() {
        // GIVEN the shell stylesheet
        let css = include_str!("../../src/styles.css");
        // WHEN the approval overlay rule is read
        let start = css.find("#ssh-approval {").expect("overlay rule exists");
        let block = &css[start..css[start..].find('}').map(|i| start + i).unwrap()];
        // THEN it anchors to the shell-owned terminal strip, never the
        // window center the native Muse WebView covers:
        assert!(block.contains("bottom: 0"), "overlay block: {block}");
        assert!(block.contains("height: 220px"), "overlay block: {block}");
        assert!(!block.contains("inset: 0"), "overlay block: {block}");
    }
}

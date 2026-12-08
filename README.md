# Muse for Windows

A Tauri v2 (Rust) desktop app that wraps [muse.ai](https://muse.ai) for Windows — built because reading the web app meant running the browser at 130% zoom. It is a window plus a font control, not new Muse features: the main view is muse.ai itself, with two additions John asked for — a left pane showing sub-agents (grok-cli's layout, with a little spinner on any agent that is working) and a terminal pane along the bottom that Muse or a Muse sub-agent can run commands in.

## Version

The header shows the app version next to the Muse brand, e.g. `v0.1.0 (c3c73a0)` — SemVer from the Cargo package version in `src-tauri/Cargo.toml` (mirrored in `src-tauri/tauri.conf.json`), plus the short git commit stamped at build time so two builds of the same version can be told apart. Bumping the version is one edit in `Cargo.toml` (keep `tauri.conf.json` in step); the UI reads it from the package, never a hardcoded copy. If the version cannot be read, the header shows `version unknown` instead of blanking.

## Layout

```
┌──────────────────────────────────────────────────────┐
│ Muse                    [A−] [———●———] [A+] [130%]  │  ← header: zoom control + hub status (shows the install's agent name)
├──────────┬───────────────────────────────────────────┤
│ Agents   │                                           │
│ • Surveyor 1      idle                              │
│ • Code Ranger 1   working  (spinner)                 │  ← muse.ai, in its own WebView
│ • Code Reviewer   idle                              │
│ • Quartermaster   idle                              │
│ • Sapper 1        idle                              │
│ • Artificer 1     idle                              │
├──────────┴───────────────────────────────────────────┤
│ Terminal — john                                      │
│ PS> hostname                                         │  ← bottom terminal
│ ...                                                  │
└──────────────────────────────────────────────────────┘
```

## Why a child WebView (not an iframe)

muse.ai sends `X-Frame-Options: SAMEORIGIN` and CSP `frame-ancestors 'self'` (verified with `curl -I https://muse.ai` on 2026-11-06), so an `<iframe>` in the app shell is blocked. The main view is therefore a real child WebView navigated to https://muse.ai, created with Tauri's `Window::add_child` (behind Tauri's `unstable` feature — see `src-tauri/Cargo.toml`) and `.auto_resize()`. The shell (left pane, terminal, zoom controls) lives in the main window's own WebView, which loads the local `src/index.html`. The shell measures the main-view area and tells Rust its rectangle (`set_muse_view_rect`), so the child WebView sits exactly over it.

## The bottom terminal

- **John typing:** commands run as-is (his own machine, his own commands).
- **Agent commands:** Muse or a Muse sub-agent sends a command through the chat hub's `command` room (same as Helix's chat-command loop). The app's hub watcher polls the room, and on a message from an allowed sender (`cobble-jr`, `john`) starting with `!`, it runs the command in the bottom terminal and POSTs the output back to the room. Output is capped at ~7500 bytes (the hub caps messages at 8 KB).
- **Safety:** agent commands go through an allowlist (`src-tauri/src/allowlist.rs`) — read-only / diagnostic commands only, starting from the Helix chat-command ASUS allowlist (`hostname`, `whoami`, `Get-Process`, `Get-Service`, `Get-ComputerInfo`, `systeminfo`) plus a few read-only basics. Any token containing a shell operator or quote (`; | & $ \` " ' < > ( ) { }`) is rejected before anything runs. Human-typed commands are not allowlisted.

## Agent SSH sessions (task 7)

An agent may request an interactive SSH session to the R630 by sending `!ssh cobble@bot <remote command>` in the hub `command` room. This is a separate path from one-shot agent commands — `ssh` is not on the one-shot allowlist and never runs through PowerShell.

- **Scope:** known hosts only (`bot`, `192.168.1.168`, `100.84.56.110`), user `cobble` only, no agent-supplied ssh flags, no shell operators or quotes in any token, and a remote command is required (no bare login shell). Anything else is rejected before a popup exists.
- **Per-session popup approval:** every session pops an approval card in the app showing the target host and the exact command. Nothing starts until John taps Approve. Deny, or no answer within `approval_timeout_secs` (default 120), means no session — it never auto-approves and there is no blanket or standing permission.
- **Session:** the app spawns `ssh -tt` directly (key file, `BatchMode=yes`, `IdentitiesOnly=yes`), streams output into the bottom terminal, and posts the combined output back to the hub. While a session is live, terminal input routes into the session (`ssh>` prompt) and a Kill button in the terminal header ends it. Idle timeout (default 120s of no output/input) and max duration (default 900s) kill hung sessions. One session at a time.
- **Logging:** every request is logged to `logs/ssh-sessions.log` in the app config directory (host, command, approval outcome, start/end, exit). Key material is never logged.
- **Credential setup (John, on-machine):** key file on the ASUS. Generate it there, install only the public half on bot, verify manually once:
  1. On the ASUS: `mkdir %APPDATA%\muse-windows-app\ssh` then `ssh-keygen -t ed25519 -f %APPDATA%\muse-windows-app\ssh\id_ed25519_bot` (no passphrase — the popup is the gate, and `BatchMode` cannot answer a passphrase prompt).
  2. Copy the `.pub` file's contents into `~cobble/.ssh/authorized_keys` on bot (paste the public key only, never the private key, never in chat).
  3. Verify once by hand from the ASUS: `ssh -i %APPDATA%\muse-windows-app\ssh\id_ed25519_bot cobble@bot hostname` and accept the host key if prompted.
  4. Optional `[ssh]` section in `config.toml` overrides `key_path`, `approval_timeout_secs`, `idle_timeout_secs`, `max_session_secs` (see `config.example.toml`).

### SSH batch mode (task 8)

Several remote commands under **one** approval popup. Plain form, one remote command per line:

```
!ssh-batch cobble@bot
hostname
tail -n 20 /home/cobble/.helix/logs/error_log.md
```

JSON form: `!{"how":"ssh-batch","target":"cobble@bot","commands":["hostname","uptime"]}`

- 2–10 commands, same scope validation per command (known hosts, `cobble` only, no flags/operators/quotes). One bad member rejects the whole batch before any popup.
- The popup lists every command numbered. Approve runs them sequentially, each as its own SSH session, with `[i/n]` boundaries in the terminal and hub reply. Deny or expiry runs none.
- **Stop on failure:** first nonzero exit, timeout/kill, or spawn failure stops the batch; remaining commands do not run and the reply says so.
- **Nano / interactive editors: not supported for the agent.** The hub watcher thread blocks for the whole session, so follow-up agent input cannot arrive mid-session, and a TUI editor needs raw control bytes (Ctrl-O/Ctrl-X) and terminal size that the line-based piped session does not carry. John can still type into a live session from the terminal (`ssh>` prompt). Batch mode is the multi-command path.

### Hub watcher reliability (task 8)

- **No replays:** the newest handled command-room message id is persisted in `hub-cursor.json` in the app config directory, saved before each command runs. Restarts and failed polls never re-run old commands. First run seeds the cursor from the room's newest id.
- **Errors:** poll failures are logged to `logs/hub-watcher.log`, retry with backoff (5s doubling to 60s), and a single transient failure does not flash in the top bar — repeated failures do.

## Hub setup (agent commands)

The watcher needs a hub token. It lives ONLY in an on-machine config file — never in the repo, never in chat.

The installer asks for the token and agent name at install time (see Installing, step 4) and writes them into a fresh config. The manual steps below are the fallback — and how to change the token or name on an existing install, which the installer never touches.

1. Copy `config.example.toml` to the app config directory:
   - Windows: `%APPDATA%\muse-windows-app\config.toml`
   - Linux: `~/.config/muse-windows-app/config.toml`
2. Replace `PASTE_YOUR_HUB_TOKEN_HERE` with a hub token minted for this app.
3. Restart the app. The header shows `hub: watching command room` when it is live, or `hub: not configured` until then.

If the config is missing or the token is a placeholder, the watcher stays disabled and everything else (muse.ai view, terminal, zoom) still works.

## Zoom control

The header has A− / A+ buttons, a slider (50%–300%), and a reset. It sets the muse.ai WebView zoom (not the shell's) and persists it in `settings.json` in the same config directory, so the app opens at your saved zoom. Default is 100%.

## Sub-agent pane — live crew feed

The left pane shows John's crew and lights up whichever one is working. The feed is the public crew-status document at `https://chat.micro-tech.xyz/crew-status.json` — no hub token is needed for the pane. The app polls it every 5 seconds and renders the rows in the feed's roster order.

### The feed format

```json
{
  "updated": "2026-11-28T14:05:00Z",
  "feed": "crew-status",
  "version": 1,
  "roster": [
    { "name": "Surveyor 1", "role": "Recon and task lists" },
    { "name": "Code Ranger 1", "role": "Builds" }
  ],
  "agents": {
    "Code Ranger 1": { "status": "working", "task": "fixing the build", "updated": "2026-11-28T14:04:41Z" }
  }
}
```

- `roster` — the pane order. A name in `roster` with no entry in `agents` reads as `idle` with an empty task. A name in `agents` but not in `roster` is ignored.
- `status` — one of `"idle"`, `"working"`, `"done"`, `"failed"`. Anything else reads as idle.
- `task` — a short label of what the agent is doing, shown under the name while it works (and briefly while it shows done/failed). Optional; missing means empty.
- `updated` — ISO 8601 UTC, when that agent's last post arrived.

Behavior: a `"working"` entry shows the spinner on that agent plus the task label. A `"done"`/`"failed"` entry clears the spinner and shows the done/failed state for 10 seconds, then the row goes back to idle (the age is judged from `updated` at render time). The roster is dynamic: a new agent appears in the pane as soon as the feed lists it — no code change, no rebuild. If the feed has never loaded, the pane shows the built-in fallback roster (all eight crew members) idle.

If a fetch fails, or the feed is malformed, the pane keeps showing the last good feed and the note under the list reads "Crew feed: stale — showing last update." It never blanks. The feed URL is configurable in `config.toml` (`crew_feed_url`); the default is the URL above, so the pane works with no config file at all.

The feed itself is published by a writer job on the KVM, which reads the hub `crew` room (the hub token stays server-side) and writes the public JSON. Cobble jr still posts `working`/`done`/`failed` to the hub room when it dispatches a crew member; the app just no longer reads the room directly.

## Build and run (on the ASUS, Windows)

Prerequisites:

- Rust via rustup (https://rustup.rs) — `cargo` and `rustc` on PATH.
- Tauri CLI v2: `cargo install tauri-cli --version "^2"`
- WebView2 — preinstalled on Windows 10/11 (no action needed).

Then, from the repo root:

```
cargo tauri dev        # run it (serves the static files in src/)
cargo tauri build      # build the installer (NSIS) into src-tauri/target/release/bundle/
```

`cargo tauri dev` serves the plain HTML/CSS/JS in `src/` — there is no bundler and no npm step. The shell uses Tauri's global JS API (`window.__TAURI__`), enabled by `"withGlobalTauri": true` in `tauri.conf.json`.

## Installing (on the ASUS, Windows)

The repo ships a small standalone Rust installer (`installer/`) that copies the built app into `%LOCALAPPDATA%\muse-windows-app` — no admin required. It creates Desktop + Start Menu shortcuts, writes a fresh `config.toml` from `config.example.toml` only if you don't already have one (an existing config is never overwritten, so your hub token is safe), copies itself into the install dir, and registers an uninstaller under Settings → Apps → Muse for Windows.

1. Build the app (release):
   ```
   cargo tauri build
   ```
   This puts `muse-windows-app.exe` in `src-tauri/target/release/`.
2. Build the installer:
   ```
   cargo build --release --manifest-path installer/Cargo.toml
   ```
   (or `cd installer && cargo build --release`) — this produces `installer/target/release/muse-installer.exe`.
3. Put `muse-installer.exe` in the same folder as `muse-windows-app.exe` and run it:
   ```
   muse-installer.exe
   ```
   Or point it at the exe explicitly:
   ```
   muse-installer.exe --from C:\path\to\muse-windows-app.exe
   ```
4. When the installer prompts for them, paste your hub token (masked; leave it blank to keep the placeholder and fill it in later) and confirm the agent name — this install's name on the chat hub, default `john`. The token and name are written into the fresh `config.toml` only; an existing config is never touched. A token change on an existing install is still a manual `config.toml` edit. The installer writes only a token YOU supply at install time, never a baked-in one. Restart the app after changing the config.

Installing for someone else (e.g. Jeff): mint a hub token for them on the KVM (`token add <name>`, with the hub config so it lands in the real database), hand the token to them directly — never in chat — and they paste it at install time along with their agent name (e.g. `jeff`). Their install then answers only to its own name: `to:"jeff"` runs there, `to:"john"` is ignored. Remote terminal commands default to OFF for a non-`john` install (the installer asks, default No); with them off, nobody can run commands on that PC via the hub. If the token is left blank, the hub stays unconfigured but the crew pane still works (it reads the public feed, no token needed). A token that passes the installer's format check (64 hex chars) can still be rejected by the hub — that surfaces as a hub-status error on first app launch, not at install time. For the pre-configured route — a zip with the token and name already in it, so Jeff just double-clicks the installer — see Per-user installer packages (V2) below.

Flags:
- `--silent` / `-s` — no prompts, defaults (install dir, both shortcuts, reinstall over an existing install).
- `--hub-token <TOKEN>` — hub token to write into a fresh config (64 hex chars; fails fast on a malformed value).
- `--agent-name <NAME>` — agent name for this install (default `john`). A non-`john` name in silent mode keeps remote commands off — there is no silent opt-in.
- `--uninstall` — removes the install dir, both shortcuts, and the uninstaller registration. Your `config.toml` (hub token) is left alone — delete it by hand if you want it gone.
- `--force` / `-f` — reinstall over an existing install without asking (interactive mode only; silent already overwrites).
- `--from <path>` — path to the `muse-windows-app.exe` to install. Without it, the installer looks next to itself, then at the repo's `src-tauri/target/release/`.

To uninstall later: `muse-installer.exe --uninstall`, or Settings → Apps → Muse for Windows → Uninstall.

## Per-user installer packages (V2)

One install = one person = one terminal, addressed by name. John (agent `john`) and Jeff (agent `jeff`) each run their own install with their own hub token; a structured `!` command carrying a `to` field runs only on the install it names (`to:"jeff"` runs on Jeff's PC, `to:"john"` is ignored there), and a non-`john` install has `allowed_senders = []` by default, so nobody can run commands on it via the hub at all. The header shows which agent an install is running as (`hub: watching as jeff`), and the terminal header carries the name too. The muse.ai view is the installing user's own Muse — Jeff signs in with his own Facebook. The crew pane needs no token (public feed), so it works on every install.

### Building a package: `New-UserPackage.ps1`

John runs this on the ASUS, from the repo root. Name in, zip out:

```
.\New-UserPackage.ps1 -Name jeff
```

It prompts for the token (masked, never echoed — prefer the prompt over `-Key`, which stays in the shell history), builds the app (`cargo tauri build`) and the installer, writes a custom `config.toml` for that user (hub token + agent name, `allowed_senders = []` unless the name is `john`), and zips `muse-windows-app-<name>.zip` next to the script: installer exe + app exe + config.toml + README.txt. `-SkipBuild` re-packs the exes already in `target/release` without rebuilding.

The key comes from the admin page (log in at `https://chat.micro-tech.xyz/admin.html`, add user, copy the token once) or from the KVM CLI (`chat-hub token add <name> --config /etc/chat-hub/config.toml` — always pass `--config`; without it the CLI writes a stray `./hub.db`). The script never mints a key itself; it only takes one as input. A malformed key (not 64 hex chars) is rejected before anything is written, and a missing exe fails the script before packaging. The staging dir (which holds the live token) is deleted when the script ends, even on failure.

### Sending the zip

The zip carries a LIVE bearer token for one person only. Send it over a private channel — never public, never in a group chat, never on a shared drive. If it is forwarded by mistake, revoke that user's token on the admin page and build a fresh package. The script and the installer never log, print, or echo a token.

### Install precedence

A `config.toml` sitting beside the installer exe is installed verbatim as the fresh config — it wins over the installer's token/name prompts (which are skipped when one is present) and over `--hub-token` / `--agent-name` in silent mode. The never-overwrite rule is unchanged: an existing config in `%APPDATA%\muse-windows-app` is kept verbatim, even when a beside-the-exe config is present. A beside config with a malformed token or agent name fails the installer before anything is written.

### Jeff walkthrough (end to end)

1. John logs into the admin page and adds user `jeff`, copies the token once. (Or mints it on the KVM CLI with `--config`.)
2. On the ASUS: `.\New-UserPackage.ps1 -Name jeff`, paste the token at the prompt. Inspect the zip: `config.toml` holds Jeff's key and `agent_name = "jeff"`; no token value appears in any script output. Note the printed zip size and record it in the README's V2 section (the script prints it).
3. Send `muse-windows-app-jeff.zip` to Jeff over a private channel.
4. Jeff unzips it anywhere, double-clicks `muse-installer.exe`, and clicks through — no token to type, no settings to fill in.
5. Jeff signs in to Muse with his own Facebook. The header reads `hub: watching as jeff`; the crew pane shows the crew; a `to:"jeff"` command from cobble-jr runs in his terminal, a `to:"john"` command is ignored, and a plain `!` command does not run (`allowed_senders` is empty).
6. Reinstalling later keeps his existing config untouched.

## Project layout

```
muse-windows-app/
  README.md
  config.example.toml      # hub config template (placeholder token only)
  New-UserPackage.ps1      # per-user package build script (V2, ASUS PowerShell)
  installer/               # standalone Rust installer (muse-installer.exe, no admin)
    Cargo.toml
    src/main.rs
  src/                     # app shell (plain HTML/CSS/JS, no bundler)
    index.html
    styles.css
    app.js
  src-tauri/
    Cargo.toml             # tauri v2 (+ "unstable" for Window::add_child)
    tauri.conf.json
    build.rs
    src/
      main.rs              # entry: child WebView, zoom, Tauri commands
      allowlist.rs         # agent-command allowlist + metachar rejection (+ tests)
      config.rs            # hub config + settings (zoom) load/save
      crew.rs              # crew pane state + feed polling -> `crew-update` events
      crew_parse.rs        # feed parsing + row building, std-only (+ tests)
      terminal.rs          # run commands, stream output to the terminal
      ssh.rs               # agent SSH sessions: scope, popup gate, timeouts (+ tests)
      hub.rs               # chat-hub watcher: `command` room only
```

## Known limitations / follow-ups

- **Tauri `unstable` feature:** `Window::add_child` (the child WebView API) is behind Tauri's `unstable` feature. If Tauri stabilizes it, drop the flag from `src-tauri/Cargo.toml`. If the child WebView misbehaves on Windows, the fallback is a second window for muse.ai instead of a child WebView.
- **The command watcher polls** the hub every 5 seconds; **the crew pane polls** the crew-status feed every 5 seconds. Upgrading the command watcher to the hub's long-poll `chat_watch` is a follow-up.
- **Crew done/failed shows for 10 seconds**, then the row goes back to idle. The age is judged from the feed's per-agent timestamp at render time, so a newer feed always wins.
- **No JSON envelope (yet):** the watcher handles `!` + plain command text through the allowlist. Helix's `!` + JSON envelope (`how`/`which`/`time`/`scope`) is not parsed here — a follow-up if the app should accept structured tasks.
- **Terminal is a simple scrollback + input line**, not a full terminal emulator. xterm.js is the upgrade path if the simple terminal is not enough (it would replace the scrollback div, not the Rust backend).
- **Terminal height is fixed (220px).** A draggable splitter between the main view and the terminal is a follow-up.
- **The scaffold has not been built on Windows yet.** The sandbox `cargo check` could not complete (Tauri on Linux needs webkit2gtk system libraries, which are not installed there). The first real verification is `cargo tauri dev` on the ASUS — the Rust code is platform-agnostic except the cfg-gated shell choice (PowerShell on Windows, `sh` elsewhere).

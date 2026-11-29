# Sound alert for approval cards — windows_muse plan

## Goal

John misses approval cards because he is on another screen (gaming / YouTube)
when they appear, and the cards expire after ~30 minutes. Add a sound alert to
the Windows app that plays when an approval card appears in the muse.ai
WebView, with a settings toggle to turn it off. Default: ON.

## Status / how this plan was made

Scoped by Surveyor 1, 2026-11-29. The repo DOES have `.zed/task_list.json`
(task 1 done); the next task is **task 2** — the task entries below are ready
to file there. Nothing was built. The sandbox cannot compile this Tauri app
(no GTK3), so no sandbox verification is possible; ASUS is the only real
verification (see §6).

**Important: the detection marker is NOT pinned yet.** The approval card is
part of the Muse web UI, which we do not control, and the sandbox could not
observe it: there is no live-browser access from here, and fetching
https://muse.ai was blocked (`control_plane_destination_blocked`) — and even
a successful fetch would only show the static SPA shell, not a card that only
renders during a live approval. Task 2.1 (live observation on the ASUS) MUST
complete before the watcher is written. Do not guess a class name or selector.

## 1. Architecture (v1)

- **Injection:** Tauri `WebviewBuilder::with_initialization_script` on the
  muse.ai child WebView (built in `src-tauri/src/main.rs` `setup()`).
  The init script runs before page scripts on every load, so the watcher
  survives reloads and SPA navigation. No new Rust dependency, no new
  capability, no bundled audio file.
- **Watcher:** the init script installs a `MutationObserver` on
  `document.body` (`childList`, `subtree`) and checks added nodes against
  the marker from 2.1. On a match it beeps once per card instance
  (dedupe by element, e.g. a `WeakSet` / data attribute) and re-arms when
  the card disappears, so a later approval beeps again. A short cooldown
  (~2 s between beeps) guards against DOM churn firing a burst.
- **Sound:** in-page Web Audio beep (see §3). No Rust↔page IPC is needed on
  the alert path.
- **Toggle state:** Rust bakes the current setting into the init script at
  startup (`window.__MUSE_ALERT = { enabled: <bool> }` from
  `load_settings()`). Flipping the toggle calls `muse.eval(...)` to update
  the live flag, so no page-to-Rust invoke is required.
- **New module:** `src-tauri/src/approval_sound.rs` — init-script builder,
  the `set_approval_sound` / `get_approval_sound` commands, and the beep
  script as a raw-string constant. Follows the repo's one-module-per-concern
  pattern (`allowlist.rs`, `config.rs`, `crew.rs`, `hub.rs`, `terminal.rs`).
  `main.rs` only wires it: add the init script to the child `WebviewBuilder`
  and register the two commands.

## 2. Detection signal (to be pinned in 2.1)

Recommended matcher shape — a COMBINATION of at least two signals, never a
single class name (React class names are often hashed and change on rebuild):

1. **Semantic (preferred):** `role="dialog"` / `role="alertdialog"`, or an
   `aria-label` / `aria-labelledby` mentioning approval. Semantic roles
   change rarely.
2. **Structural:** a container holding BOTH an Approve-labelled button AND a
   Deny/Reject-labelled button. A button pair is distinctive; ordinary chat
   text never presents both as buttons in one container.
3. **Text:** approval wording inside a card-like container. Text ALONE is
   not sufficient — the words "approve"/"approval" appear in ordinary chat
   and would false-positive.

The matcher must combine (1) or (2) with (3), dedupe per element, and
cooldown. During observation (2.1) also check: is the card in the main
document, a shadow root, or an iframe?

**What would break it:** Muse changes the card's DOM (new component,
different roles/buttons/text) — the watcher then silently stops matching and
needs its marker re-pinned. Shadow DOM needs the observer to pierce shadow
roots. An iframe from a different origin would be a blocker: the init script
cannot see inside it, and a different approach would be needed.

## 3. Sound approach (recommended: Web Audio in-page)

- Two-tone beep via `AudioContext` + `OscillatorNode` (e.g. 880 Hz then
  1320 Hz, ~150 ms each, gain ~0.2, short envelope). No audio file.
- **Autoplay policy:** an `AudioContext` created with no user gesture starts
  `suspended` and `resume()` may not unlock it. Mitigate: resume the
  context on the first `pointerdown`/`keydown` in the page (once), and call
  `resume()` again at detection time. In practice John clicks/types in the
  app before any approval appears, so the context is normally unlocked by
  then. If it is still suspended at detection, log `console.warn` and stay
  silent (do not throw).
- **Test beep:** turning the toggle ON plays one test beep immediately, so
  John can verify the audio path without waiting for a real approval.
- **Fallback (NOT v1):** native sound via the `rodio` crate + a bundled
  `.wav`, triggered by the page script invoking a Rust command (requires
  confirming `window.__TAURI__` is present in the child WebView) or by Rust
  polling `muse.eval(...)`. Build this ONLY if ASUS testing shows the Web
  Audio beep is unreliable (e.g. context stays suspended). See task 2.7.

## 4. Toggle placement

Follow the existing settings pattern (`src-tauri/src/config.rs`, `settings.json`):

- `Settings` gains `approval_sound: bool` with
  `#[serde(default = "default_approval_sound")]`, default `true` (ON).
  Old `settings.json` files without the key still parse via the serde default.
  `load_settings` / `save_settings` are unchanged.
- New Tauri commands in `approval_sound.rs`, registered in `main.rs`:
  `set_approval_sound(app, enabled: bool) -> Result<bool, String>` (persist
  to `settings.json` AND `muse.eval("window.__MUSE_ALERT.enabled = ...")`
  to update the live flag) and `get_approval_sound() -> bool`.
- Shell UI: a toggle in the header next to the zoom controls
  (`src/index.html`, `src/app.js`, `src/styles.css`) — e.g. a button
  "Sound: on/off" or a checkbox "Approval sound". `app.js` calls
  `get_approval_sound` on load for the initial state and `set_approval_sound`
  on click, mirroring the existing `set_zoom` / `get_zoom` wiring.
- No capability changes: `invoke` is covered by `core:default`, `eval` is a
  Rust-side API, and Web Audio is a web API.

## 5. Tasks (file as task 2 in `.zed/task_list.json`)

### 2 — Sound alert when an approval card appears (Windows app)

**Priority:** high (John keeps missing 30-minute approval cards).
**Branch:** `ranger-approval-sound` off `origin/main`. **PR target:** `main`.
Do NOT merge until ASUS verification (2.6) passes.

**Test strategy (whole task):** sandbox cannot verify — no GTK3, Tauri does
not compile here. ASUS build is the only real verification (see 2.6).
`cargo check` / `cargo fmt` in the sandbox are not a substitute.

### 2.1 — Observe the live approval card DOM on the ASUS and pin the marker

Trigger a real approval in the app (e.g. ask Cobble jr to create a PR or send
an email — anything that shows an approval card), then capture the card's DOM.
Use the temporary `dump_dom` Tauri command: it fires a one-way `muse.eval`
of `window.__MUSE_ALERT.dumpDom()`, and the page downloads the DOM as
`approval-dom-dump.html` to the Downloads folder (no return path exists
from the page to Rust — both `eval_with_callback` and the events response
timed out on the ASUS — so the page saves the file itself). Open the file
from Downloads and record in this plan (or a note): the stable marker chosen
from §2 (role/aria, Approve+Deny button pair, text), AND whether the card
lives in the main document, a shadow root, or an iframe. If it is in a
cross-origin iframe, STOP and report — the init-script approach cannot see
it. Done when the marker is written down and the matcher design in §2 is
confirmed against the real DOM. (No code in this subtask.)

### 2.2 — Settings + commands for the toggle

Add `approval_sound: bool` (default `true`) to `Settings` in
`src-tauri/src/config.rs`. Add `set_approval_sound` / `get_approval_sound`
in the new `src-tauri/src/approval_sound.rs`, registered in `main.rs`.
`set_approval_sound` persists to `settings.json` and updates the live flag
via `muse.eval`. Done when: old `settings.json` files (no key) still load
(default on); flipping the setting persists across restart; the live flag in
the WebView updates without a reload.

### 2.3 — Injector + watcher

In `approval_sound.rs`, build the init script (MutationObserver, combined
matcher from the 2.1 marker, dedupe per card instance, ~2 s cooldown) and
wire `with_initialization_script` into the child `WebviewBuilder` in
`main.rs` `setup()`, baking the current setting into
`window.__MUSE_ALERT.enabled`. Depends on 2.1. Done when: the script is
installed on every load of the muse.ai WebView and the observer is running
(verified by the 2.6 ASUS steps, not by sandbox checks).

### 2.4 — Web Audio beep + gesture unlock + test beep

Two-tone beep in the injected script (880 Hz → 1320 Hz, ~150 ms each, gain
~0.2); resume the `AudioContext` on first `pointerdown`/`keydown` and again
at detection; `console.warn` (no throw) if still suspended. Turning the
toggle ON plays one test beep. Done when: a beep sounds on a detected card
after normal page interaction, and no error is thrown when the context is
suspended.

### 2.5 — Header toggle UI

Add the toggle to the header in `src/index.html` (next to zoom controls),
wire it in `src/app.js` (`get_approval_sound` on load,
`set_approval_sound` on click), minimal styling in `src/styles.css`
matching the header. Depends on 2.2. Done when: the toggle reflects the
saved setting on load, flips it on click, and the label stays in sync.

### 2.6 — ASUS verification (John's steps, not Ranger's)

On the ASUS: pull the branch, `cargo tauri dev`, then (a) trigger a real
approval and confirm the beep sounds; (b) toggle sound OFF, trigger another
approval, confirm silence; (c) toggle ON and confirm the test beep; (d) chat
normally (type "approve"/"approval" in conversation) and confirm NO beep
(no false positives); (e) restart the app and confirm the toggle state
persisted. Depends on 2.3–2.5. Task 2 is done only when all of (a)–(e)
pass. If (a) fails because the AudioContext stays suspended, file the
native-sound fallback (2.7) instead of marking 2.6 done.

### 2.7 — FOLLOW-UP (not v1): native sound fallback

Only if 2.6 shows the Web Audio beep is unreliable. Add `rodio` + a bundled
short `.wav`, triggered from the page script via a Rust command (confirm
`window.__TAURI__` is present in the child WebView first) or by Rust polling
`muse.eval(...)`. Do not build this in v1.

## 6. ASUS verification steps (John)

```
git pull
git checkout ranger-approval-sound
cargo tauri dev
```

Then run the checks in 2.6 (a)–(e). After merge, rebuild + reinstall via the
repo's installer flow (`cargo tauri build`, then `muse-installer.exe` — see
README "Installing").

## 7. Risks / blockers

- **Marker not yet observed** — the whole watcher depends on 2.1. If the
  card is in a cross-origin iframe, the init-script approach is blocked.
- **Muse UI drift** — if Muse changes the card's DOM, the watcher silently
  stops matching; re-pin the marker (repeat 2.1).
- **Autoplay policy** — beep is silent until a user gesture unlocks audio
  in that page session; mitigated by the gesture listener + resume at
  detection, with the native fallback (2.7) if it proves unreliable.
- **Sandbox cannot verify** — no GTK3, no Tauri compile, no Windows test
  run. Do not mark task 2 done on sandbox checks alone.

//! Approval-card sound alert for the muse.ai WebView.
//!
//! The muse.ai child WebView gets an initialization script (see
//! [`build_init_script`]) that sets up `window.__MUSE_ALERT`: an enabled
//! flag, a Web Audio two-tone beep, and a gesture unlock for the
//! `AudioContext` (autoplay policy). The card watcher (task 2.3) is added
//! later and calls `window.__MUSE_ALERT.beep()` when it detects an
//! approval card. The detection marker is NOT pinned yet (task 2.1) — do
//! not guess a selector here.
//!
//! Toggle state lives in `Settings.approval_sound` (default true) and is
//! baked into the init script at startup; flipping the toggle updates the
//! live flag via `muse.eval` and plays one test beep when turned on, so
//! John can verify the audio path without waiting for a real approval.
//!
//! The `dump_dom` command is TEMPORARY (task 2.1): it triggers a
//! browser download of the live page DOM so the detection marker can be
//! pinned. Remove it (and its header button) once 2.1 is done and the
//! watcher (2.3) is built.

use crate::config::{load_settings, save_settings};
use tauri::Manager;

/// Build the initialization script for the muse.ai child WebView.
///
/// `enabled` is baked in as `window.__MUSE_ALERT.enabled` at startup.
/// The script runs before page scripts on every load, so the beep +
/// gesture unlock survive reloads and SPA navigation. The card watcher
/// (task 2.3) will be added to this script once the marker is pinned
/// (task 2.1).
pub fn build_init_script(enabled: bool) -> String {
    INIT_SCRIPT.replace(
        "__MUSE_ALERT_ENABLED__",
        if enabled { "true" } else { "false" },
    )
}

/// The injected script. `__MUSE_ALERT_ENABLED__` is replaced by
/// [`build_init_script`] with the saved setting. Runs only on
/// https://muse.ai (origin guard) and installs once per page load.
const INIT_SCRIPT: &str = r#"// Approval-sound init script (injected by the Windows app into the
// muse.ai WebView). Sets up window.__MUSE_ALERT: enabled flag, Web Audio
// two-tone beep, gesture unlock for the AudioContext (autoplay policy).
// The card watcher (task 2.3) is added later and calls
// window.__MUSE_ALERT.beep() when it detects an approval card.
(function () {
  "use strict";
  if (window.location.origin !== "https://muse.ai") return;
  if (window.__MUSE_ALERT) return; // already installed on this page

  // Single source of truth for the toggle; set_approval_sound updates
  // window.__MUSE_ALERT.enabled live via muse.eval, and beep() reads it
  // through this same object.
  var alert = { enabled: __MUSE_ALERT_ENABLED__ };

  function ensureAudioCtx() {
    if (alert.audioCtx) return alert.audioCtx;
    try {
      var AC = window.AudioContext || window.webkitAudioContext;
      if (!AC) return null;
      alert.audioCtx = new AC();
    } catch (e) {
      return null;
    }
    return alert.audioCtx;
  }

  function unlockAudio() {
    var ctx = ensureAudioCtx();
    if (ctx && ctx.state === "suspended") {
      ctx.resume().catch(function () { /* stay silent */ });
    }
  }

  // Autoplay policy: an AudioContext created without a user gesture
  // starts suspended. Resume on the first pointerdown/keydown (once),
  // and beep() resumes again at detection time.
  function onGesture() {
    unlockAudio();
    window.removeEventListener("pointerdown", onGesture);
    window.removeEventListener("keydown", onGesture);
  }
  window.addEventListener("pointerdown", onGesture);
  window.addEventListener("keydown", onGesture);

  function tone(ctx, freq, startAt, dur) {
    var osc = ctx.createOscillator();
    var gain = ctx.createGain();
    osc.type = "sine";
    osc.frequency.value = freq;
    gain.gain.setValueAtTime(0.0001, startAt);
    gain.gain.exponentialRampToValueAtTime(0.2, startAt + 0.02);
    gain.gain.setValueAtTime(0.2, startAt + dur - 0.02);
    gain.gain.exponentialRampToValueAtTime(0.0001, startAt + dur);
    osc.connect(gain);
    gain.connect(ctx.destination);
    osc.start(startAt);
    osc.stop(startAt + dur + 0.05);
  }

  // Two-tone beep: 880 Hz then 1320 Hz, ~150 ms each. No-op when the
  // toggle is off. If the context is still suspended, resume and play
  // once it unlocks; if it stays suspended, warn and stay silent (never
  // throw — a failed beep must not break the page).
  function beep() {
    if (!alert.enabled) return;
    var ctx = ensureAudioCtx();
    if (!ctx) return;
    function play() {
      if (ctx.state !== "running") {
        console.warn("[muse-alert] AudioContext still suspended; approval beep skipped");
        return;
      }
      var now = ctx.currentTime;
      tone(ctx, 880, now, 0.15);
      tone(ctx, 1320, now + 0.16, 0.15);
    }
    if (ctx.state === "suspended") {
      ctx.resume().then(play).catch(function () {
        console.warn("[muse-alert] AudioContext resume failed; approval beep skipped");
      });
    } else {
      play();
    }
  }

  alert.beep = beep;
  alert.unlockAudio = unlockAudio;
  window.__MUSE_ALERT = alert;

  // TEMPORARY (task 2.1): download the live page DOM as a file.
  // dump_dom (Rust) triggers this one-way via muse.eval — no return
  // path exists from this page back to Rust: eval_with_callback never
  // fires here (WRY's ExecuteScriptWithResult silently drops the
  // callback when its result is null), and the events response never
  // arrives either (window.__TAURI__.event is not available in the
  // external page context, so the listener never installs). The
  // browser saves the file to the user's Downloads folder as
  // approval-dom-dump.html. Remove once 2.1 is done and the watcher
  // (2.3) is built.
  function dumpDom() {
    try {
      var html = document.documentElement ? document.documentElement.outerHTML : "";
      if (!html) {
        console.warn("[muse-alert] dumpDom: no documentElement to dump");
        return;
      }
      var blob = new Blob([html], { type: "text/html" });
      var url = URL.createObjectURL(blob);
      var a = document.createElement("a");
      a.href = url;
      a.download = "approval-dom-dump.html";
      document.body.appendChild(a);
      a.click();
      document.body.removeChild(a);
      window.setTimeout(function () { URL.revokeObjectURL(url); }, 1000);
    } catch (e) {
      console.warn("[muse-alert] dumpDom failed", e);
    }
  }

  alert.dumpDom = dumpDom;
})();
"#;

/// Persist the approval-sound toggle and update the live flag in the
/// muse.ai WebView. Turning it ON plays one test beep (in the same
/// `eval`, so the flag is set before the beep reads it). Returns the new
/// value. A missing or not-yet-loaded page must not fail the toggle, so
/// `eval` errors are swallowed.
#[tauri::command]
pub fn set_approval_sound(app: tauri::AppHandle, enabled: bool) -> Result<bool, String> {
    let mut settings = load_settings();
    settings.approval_sound = enabled;
    save_settings(&settings);
    if let Some(muse) = app.get_webview("muse") {
        let script = if enabled {
            "window.__MUSE_ALERT && (window.__MUSE_ALERT.enabled = true, window.__MUSE_ALERT.beep());"
        } else {
            "window.__MUSE_ALERT && (window.__MUSE_ALERT.enabled = false);"
        };
        let _ = muse.eval(script);
    }
    Ok(enabled)
}

/// The saved approval-sound toggle (true when nothing is saved yet).
#[tauri::command]
pub fn get_approval_sound() -> bool {
    load_settings().approval_sound
}

/// TEMPORARY helper for task 2.1 (live observation of the approval card
/// DOM on the ASUS). Triggers a browser download of the muse.ai page's
/// full HTML as `approval-dom-dump.html` in the user's Downloads folder.
/// John triggers a real approval, then invokes this to capture the
/// card's DOM so the detection marker can be pinned (2.1).
///
/// One-way only — no return path exists from this page back to Rust:
/// `eval_with_callback` never fires here (WRY's `ExecuteScriptWithResult`
/// silently drops the callback when its result is null, so the 15 s wait
/// always timed out), and the events response never arrived either
/// (`window.__TAURI__.event` is not available in the external page
/// context, so the listener never installed). So this just fires a plain
/// `eval` of `window.__MUSE_ALERT.dumpDom()` and returns immediately;
/// the page itself saves the file. The send path (Rust -> page) is
/// proven: the toggle's `muse.eval` updates the live flag and John hears
/// the test beep.
///
/// TEMPORARY — remove once 2.1 is done and the watcher (2.3) is built.
/// TODO(2.1): remove this command (and its header button) once the
/// marker is pinned.
#[tauri::command]
pub fn dump_dom(app: tauri::AppHandle) -> Result<String, String> {
    let Some(muse) = app.get_webview("muse") else {
        return Err("muse webview not found".to_string());
    };
    // Plain eval, no callback: nothing comes back from this page, so
    // there is nothing to wait for. A successful dispatch means the
    // page's dumpDom() runs and the browser saves the file.
    muse.eval("window.__MUSE_ALERT && window.__MUSE_ALERT.dumpDom();")
        .map_err(|err| err.to_string())?;
    Ok("DOM download started — check Downloads for approval-dom-dump.html".to_string())
}

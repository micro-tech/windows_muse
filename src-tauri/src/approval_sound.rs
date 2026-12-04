//! Approval-card sound alert for the muse.ai WebView.
//!
//! The muse.ai child WebView gets an initialization script (see
//! [`build_init_script`]) that sets up `window.__MUSE_ALERT`: an enabled
//! flag, a Web Audio two-tone beep, a gesture unlock for the
//! `AudioContext` (autoplay policy), and the approval-card watcher
//! (task 2.3) — a MutationObserver that beeps when a card appears.
//! Marker pinned in task 2.1 from a live capture:
//! `[data-testid="hatch-inline-approval-card"]`, fallback
//! `[data-hatch-composer-approval-stack]`. The card is in the main
//! document (no shadow DOM, no iframe).
//!
//! Toggle state lives in `Settings.approval_sound` (default true) and is
//! baked into the init script at startup; flipping the toggle updates the
//! live flag via `muse.eval` and plays one test beep when turned on, so
//! John can verify the audio path without waiting for a real approval.

use crate::config::{load_settings, save_settings};
use tauri::Manager;

/// Build the initialization script for the muse.ai child WebView.
///
/// `enabled` is baked in as `window.__MUSE_ALERT.enabled` at startup.
/// The script runs before page scripts on every load, so the beep,
/// gesture unlock, and card watcher survive reloads and SPA navigation.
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
// two-tone beep, gesture unlock for the AudioContext (autoplay policy),
// and the approval-card watcher (task 2.3) that beeps when a card
// appears. Marker pinned in task 2.1 from a live capture:
// [data-testid="hatch-inline-approval-card"], fallback
// [data-hatch-composer-approval-stack].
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

  // --- Approval-card watcher (task 2.3). ---
  // Marker pinned in task 2.1 from a live Gmail-send approval capture
  // (approval-dom-dump-1.html): the card carries
  // data-testid="hatch-inline-approval-card" (exactly 1 occurrence,
  // unique to the card). Fallback is the wrapper
  // data-hatch-composer-approval-stack, which only counts when it
  // contains a decision button (data-hatch-approval-primary-action) —
  // an empty wrapper must not beep. Do NOT key on the text "Needs
  // approval" alone: it appears in 6 places (sidebar/header/avatar).
  // The card is in the main document (no shadow DOM, no iframe).
  var CARD_SELECTOR = '[data-testid="hatch-inline-approval-card"]';
  var STACK_SELECTOR = '[data-hatch-composer-approval-stack]';
  var ACTION_SELECTOR = '[data-hatch-approval-primary-action="true"]';
  var BEEP_COOLDOWN_MS = 2000;

  function isCard(node) {
    if (!node || node.nodeType !== 1) return false;
    if (node.matches(CARD_SELECTOR)) return true;
    if (node.matches(STACK_SELECTOR)) {
      return !!node.querySelector(ACTION_SELECTOR);
    }
    return false;
  }

  function installWatcher() {
    if (!document.body) {
      // Init script runs before the body is parsed; retry once the DOM
      // is ready.
      document.addEventListener("DOMContentLoaded", installWatcher, { once: true });
      return;
    }
    var seen = new WeakSet();
    var lastBeepAt = 0;

    function noteCard(card) {
      if (!isCard(card) || seen.has(card)) return;
      seen.add(card);
      var now = Date.now();
      if (now - lastBeepAt < BEEP_COOLDOWN_MS) return;
      lastBeepAt = now;
      beep(); // no-ops when the toggle is off
    }

    function checkNode(node) {
      if (!node || node.nodeType !== 1) return;
      if (isCard(node)) noteCard(node);
      var found = node.querySelectorAll(CARD_SELECTOR + ", " + STACK_SELECTOR);
      for (var i = 0; i < found.length; i++) noteCard(found[i]);
    }

    function forgetNode(node) {
      if (!node || node.nodeType !== 1) return;
      if (seen.has(node)) seen.delete(node);
      var inner = node.querySelectorAll ? node.querySelectorAll(CARD_SELECTOR + ", " + STACK_SELECTOR) : [];
      for (var i = 0; i < inner.length; i++) seen.delete(inner[i]);
    }

    var observer = new MutationObserver(function (mutations) {
      for (var i = 0; i < mutations.length; i++) {
        var m = mutations[i];
        for (var a = 0; a < m.addedNodes.length; a++) checkNode(m.addedNodes[a]);
        // Re-arm: a removed card can beep again if it reappears.
        for (var r = 0; r < m.removedNodes.length; r++) forgetNode(m.removedNodes[r]);
      }
    });
    observer.observe(document.body, { childList: true, subtree: true });
    alert.observer = observer;

    // Card may already be present (observer installed after it rendered).
    checkNode(document.body);
  }

  installWatcher();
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

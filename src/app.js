// Muse Windows app shell.
// Uses the Tauri v2 global API (window.__TAURI__), enabled by
// "withGlobalTauri": true in tauri.conf.json — no bundler, no npm step.
// Plain JS on purpose: the shell is a thin UI over the Rust backend.

(function () {
  "use strict";

  var tauri = window.__TAURI__ || null;
  var invoke = tauri ? tauri.core.invoke : null;
  var listen = tauri ? tauri.event.listen : null;

  var scrollback = document.getElementById("terminal-scrollback");
  var input = document.getElementById("terminal-input");
  var museView = document.getElementById("muse-view");
  var history = [];
  var historyIndex = -1;

  function appendLine(text, cssClass) {
    var div = document.createElement("div");
    div.className = cssClass || "line-stdout";
    div.textContent = text;
    scrollback.appendChild(div);
    // Keep the scrollback bounded (last 500 lines) so a chatty command
    // cannot grow the DOM without limit.
    while (scrollback.children.length > 500) {
      scrollback.removeChild(scrollback.firstChild);
    }
    scrollback.scrollTop = scrollback.scrollHeight;
  }

  // --- Muse view rectangle: tell Rust where to put the child WebView. ---
  function sendMuseRect() {
    if (!invoke) return;
    var rect = museView.getBoundingClientRect();
    invoke("set_muse_view_rect", {
      x: rect.left,
      y: rect.top,
      width: rect.width,
      height: rect.height,
    }).catch(function (err) {
      console.error("set_muse_view_rect failed:", err);
    });
  }

  // --- App version (task 6). ---
  // Header stamp from the Rust package version (+ build commit), so a
  // new build is distinguishable from an old one at a glance. Any
  // failure leaves the placeholder — never a blank header.
  function loadAppVersion() {
    if (!invoke) return;
    invoke("get_app_version")
      .then(function (version) {
        if (version) {
          document.getElementById("app-version").textContent = version;
        }
      })
      .catch(function (err) {
        console.error("get_app_version failed:", err);
      });
  }

  // --- Agents pane (live crew feed — see README "Sub-agent pane"). ---
  // Initial load comes from get_agents; afterwards the Rust backend emits
  // a crew-update event after each feed poll.
  function renderAgents(agents) {
    var list = document.getElementById("agent-list");
    list.innerHTML = "";
    agents.forEach(function (agent) {
      var li = document.createElement("li");
      if (agent.working) {
        li.className = "working";
      } else if (agent.status === "done") {
        li.className = "done";
      } else if (agent.status === "failed") {
        li.className = "failed";
      }
      if (agent.working) {
        var spinner = document.createElement("span");
        spinner.className = "spinner";
        li.appendChild(spinner);
      }
      var name = document.createElement("span");
      name.className = "agent-name";
      name.textContent = agent.name;
      var status = document.createElement("span");
      status.className = "agent-status";
      status.textContent = agent.status;
      li.appendChild(name);
      li.appendChild(status);
      if (agent.task) {
        var task = document.createElement("span");
        task.className = "agent-task";
        task.textContent = agent.task;
        li.appendChild(task);
      }
      list.appendChild(li);
    });
  }

  function loadAgents() {
    if (!invoke) return;
    invoke("get_agents")
      .then(renderAgents)
      .catch(function (err) {
        console.error("get_agents failed:", err);
      });
  }

  // --- Crew feed status (live vs stale). ---
  // The pane polls the public crew-status feed; when a fetch fails the
  // Rust backend keeps the last good feed and marks it stale. The note
  // under the agent list says so, instead of the pane silently going
  // out of date.
  function renderFeedStatus(status) {
    var note = document.getElementById("agents-note");
    note.textContent = status.stale
      ? "Crew feed: stale — showing last update."
      : "Crew feed: live.";
  }

  function refreshFeedStatus() {
    if (!invoke) return;
    invoke("get_crew_feed_status")
      .then(renderFeedStatus)
      .catch(function (err) {
        console.error("get_crew_feed_status failed:", err);
      });
  }

  // --- Zoom control (the reason this app exists — 130% without the browser). ---
  var slider = document.getElementById("zoom-slider");
  var zoomLabel = document.getElementById("zoom-label");

  function applyZoom(zoom) {
    // zoom is a factor (1.0 = 100%); the slider is a percentage.
    var pct = Math.round(zoom * 100);
    slider.value = String(pct);
    zoomLabel.textContent = pct + "%";
    document.getElementById("zoom-reset").textContent = pct + "%";
  }

  function setZoom(zoom) {
    if (!invoke) return;
    invoke("set_zoom", { zoom: zoom })
      .then(applyZoom)
      .catch(function (err) {
        console.error("set_zoom failed:", err);
      });
  }

  function currentZoom() {
    return parseInt(slider.value, 10) / 100;
  }

  document.getElementById("zoom-out").addEventListener("click", function () {
    setZoom(currentZoom() - 0.1);
  });
  document.getElementById("zoom-in").addEventListener("click", function () {
    setZoom(currentZoom() + 0.1);
  });
  document.getElementById("zoom-reset").addEventListener("click", function () {
    setZoom(1.0);
  });
  slider.addEventListener("change", function () {
    setZoom(currentZoom());
  });

  // --- Approval sound toggle (beeps when an approval card appears). ---
  // Mirrors the zoom wiring: get_approval_sound on load for the initial
  // state, set_approval_sound on click. Turning it ON plays one test beep
  // (Rust-side) so the audio path can be verified without a real approval.
  var soundToggle = document.getElementById("sound-toggle");
  var soundEnabled = true;

  function applySound(enabled) {
    soundEnabled = enabled;
    soundToggle.textContent = enabled ? "Sound: on" : "Sound: off";
  }

  soundToggle.addEventListener("click", function () {
    if (!invoke) return;
    invoke("set_approval_sound", { enabled: !soundEnabled })
      .then(applySound)
      .catch(function (err) {
        console.error("set_approval_sound failed:", err);
      });
  });

  // --- Hub status. ---
  // Shows which agent this install is running as, so a multi-user
  // install can see its own name ("hub: watching as jeff"). The
  // terminal header carries the name too; both fall back to the plain
  // labels when no hub config is loaded.
  function renderHubStatus(status) {
    var dot = document.getElementById("hub-dot");
    var text = document.getElementById("hub-text");
    var title = document.getElementById("terminal-title");
    var name = status.agent_name || "";
    if (status.configured) {
      dot.className = "dot on";
      text.textContent = status.last_error
        ? "hub: " + status.last_error
        : name
          ? "hub: watching as " + name
          : "hub: watching command room";
      if (name) {
        title.textContent = "Terminal — " + name;
      }
    } else {
      dot.className = "dot off";
      text.textContent = status.last_error
        ? "hub: " + status.last_error
        : "hub: not configured";
      title.textContent = "Terminal";
    }
  }

  function refreshHubStatus() {
    if (!invoke) return;
    invoke("get_hub_status")
      .then(renderHubStatus)
      .catch(function (err) {
        console.error("get_hub_status failed:", err);
      });
  }

  // --- Terminal. ---
  // While an agent SSH session is live (task 7), terminal input routes
  // into the session instead of running as a human command.
  var sshSessionActive = false;
  var sshApprovalId = null;
  var sshApprovalTimer = null;

  function runHumanCommand(command) {
    appendLine("PS> " + command, "line-cmd");
    if (!invoke) return;
    invoke("run_terminal_command", { command: command, source: "human" }).catch(
      function (err) {
        appendLine("error: " + err, "line-stderr");
      }
    );
  }

  input.addEventListener("keydown", function (event) {
    if (event.key === "Enter") {
      var command = input.value.trim();
      if (command) {
        history.push(command);
        historyIndex = history.length;
        if (sshSessionActive && invoke) {
          appendLine("ssh> " + command, "line-cmd");
          invoke("ssh_session_input", { line: command }).catch(function (err) {
            appendLine("error: " + err, "line-stderr");
          });
        } else {
          runHumanCommand(command);
        }
      }
      input.value = "";
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      if (history.length > 0 && historyIndex > 0) {
        historyIndex -= 1;
        input.value = history[historyIndex];
      }
    } else if (event.key === "ArrowDown") {
      event.preventDefault();
      if (historyIndex < history.length - 1) {
        historyIndex += 1;
        input.value = history[historyIndex];
      } else {
        historyIndex = history.length;
        input.value = "";
      }
    }
  });

  // Terminal output from the Rust backend (human AND agent commands).
  // NOTE: `listen` registers via the `plugin:event|listen` IPC command, which
  // needs the `core:event:allow-listen` permission (granted in
  // src-tauri/capabilities/default.json). Without that permission the
  // registration fails and no output ever reaches this pane — the pane then
  // only shows the `PS> ...` echo. The `.catch` below makes such a failure
  // visible instead of silent.
  if (listen) {
    listen("terminal-output", function (event) {
      var payload = event.payload;
      var cssClass = payload.stream === "stderr" ? "line-stderr" : "line-stdout";
      if (payload.source === "agent") cssClass = "line-agent";
      appendLine(payload.line, cssClass);
    }).catch(function (err) {
      appendLine("terminal-output events unavailable: " + err, "line-stderr");
    });
    listen("terminal-exit", function (event) {
      var code = event.payload.code;
      var who = event.payload.source === "agent" ? "[agent] " : "";
      appendLine(
        who + "(exit" + (code === null ? " — killed" : " " + code) + ")",
        "line-stderr"
      );
    }).catch(function (err) {
      appendLine("terminal-exit events unavailable: " + err, "line-stderr");
    });
    listen("hub-status", function (event) {
      renderHubStatus(event.payload);
    });
    listen("crew-feed-status", function (event) {
      renderFeedStatus(event.payload);
    });
    listen("crew-update", function (event) {
      renderAgents(event.payload);
    });
    // Per-session SSH approval popup (task 7): show host + exact
    // command; Approve/Deny answer by id; unanswered hides itself at
    // expiry and the backend starts nothing.
    listen("ssh-approval-request", function (event) {
      var payload = event.payload;
      sshApprovalId = payload.id;
      document.getElementById("ssh-approval-detail").textContent =
        payload.command;
      document.getElementById("ssh-approval-expiry").textContent =
        "Target " + payload.user + "@" + payload.host +
        " — expires in " + payload.expires_in_secs +
        "s. No answer means no session.";
      document.getElementById("ssh-approval").hidden = false;
      if (sshApprovalTimer) clearTimeout(sshApprovalTimer);
      sshApprovalTimer = setTimeout(function () {
        document.getElementById("ssh-approval").hidden = true;
        sshApprovalId = null;
      }, payload.expires_in_secs * 1000);
    });
    listen("ssh-session-state", function (event) {
      sshSessionActive = !!event.payload.active;
      document.getElementById("ssh-kill").hidden = !sshSessionActive;
      document.getElementById("terminal-prompt").textContent =
        sshSessionActive ? "ssh>" : "PS>";
    });
    listen("app-ready", function () {
      sendMuseRect();
    });
  }

  function answerSshApproval(approved) {
    document.getElementById("ssh-approval").hidden = true;
    if (sshApprovalTimer) clearTimeout(sshApprovalTimer);
    if (invoke && sshApprovalId !== null) {
      invoke("respond_ssh_approval", {
        id: sshApprovalId,
        approved: approved,
      }).catch(function (err) {
        appendLine("error: " + err, "line-stderr");
      });
    }
    sshApprovalId = null;
  }
  document
    .getElementById("ssh-approve")
    .addEventListener("click", function () {
      answerSshApproval(true);
    });
  document.getElementById("ssh-deny").addEventListener("click", function () {
    answerSshApproval(false);
  });
  document.getElementById("ssh-kill").addEventListener("click", function () {
    if (invoke) {
      invoke("kill_ssh_session").catch(function (err) {
        appendLine("error: " + err, "line-stderr");
      });
    }
  });

  // --- Startup. ---
  if (!tauri) {
    appendLine(
      "Tauri API not available (withGlobalTauri is off?) — the shell will not work.",
      "line-stderr"
    );
  } else {
    loadAppVersion();
    loadAgents();
    refreshFeedStatus();
    invoke("get_zoom").then(applyZoom).catch(function () {});
    invoke("get_approval_sound").then(applySound).catch(function () {});
    refreshHubStatus();
    setInterval(refreshHubStatus, 10000);
    // Measure the muse view area once the layout settles, then on every
    // layout change (window resize, terminal resize, etc.).
    sendMuseRect();
    if (window.ResizeObserver) {
      new ResizeObserver(function () {
        sendMuseRect();
      }).observe(museView);
    }
    window.addEventListener("resize", sendMuseRect);
    appendLine("Muse Windows app ready. Type a command below, or watch agent commands run here.", "line-stdout");
  }
})();

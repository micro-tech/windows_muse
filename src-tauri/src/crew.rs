//! Live crew feed for the left sub-agent pane.
//!
//! The pane shows John's crew and lights up whichever one is working. The
//! feed is the public crew-status document at
//! `https://chat.micro-tech.xyz/crew-status.json` (see the README and
//! `crew-status-feed-spec.md`): one JSON document carrying the roster in
//! pane order plus each agent's latest status, refreshed by the KVM writer
//! job from the hub `crew` room. This module polls it every 5 seconds and
//! emits a `crew-update` event the shell renders.
//!
//! The roster is dynamic: a new agent appears in the pane as soon as the
//! feed lists it — no code change, no rebuild. The hardcoded [`ROSTER`]
//! in `crew_parse.rs` is only the offline fallback, shown before the
//! first feed fetch succeeds.
//!
//! No hub token is involved: the feed is public, so the pane works with
//! no hub config at all. On fetch failure the last good feed stays on
//! screen and the feed is marked stale; the pane never blanks. A
//! malformed feed is the same as a failed fetch — the last good feed
//! stays, stale is set, nothing crashes.

use crate::config::load_crew_feed_url;
use crate::crew_parse::{feed_rows, parse_crew_feed, Feed, FeedRow, ROSTER};
use serde::Serialize;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, SystemTime};
use tauri::{AppHandle, Emitter, Manager};

/// How often the pane polls the crew-status feed.
const FEED_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// One row of the left sub-agent pane.
#[derive(Debug, Clone, Serialize)]
pub struct AgentRow {
    pub name: String,
    pub status: String,
    pub task: String,
    pub working: bool,
}

/// Whether the crew feed is live or stale (the last fetch failed or the
/// last fetch returned a malformed feed). Served by `get_crew_feed_status`
/// and emitted as a `crew-feed-status` event whenever it changes.
#[derive(Debug, Clone, Serialize)]
pub struct CrewFeedStatus {
    pub stale: bool,
}

/// The pane's live state: the last good feed, or nothing yet.
/// Missing feed reads as the fallback roster, all idle — the pane still
/// shows the roster exactly like the scaffold did.
#[derive(Default)]
pub struct CrewState {
    feed: Mutex<Option<Feed>>,
    stale: Mutex<bool>,
}

impl CrewState {
    /// Apply freshly fetched feed text. A good parse replaces the stored
    /// feed and clears stale; a bad parse keeps the last good feed and
    /// marks stale.
    pub fn apply_feed(&self, text: &str) {
        match parse_crew_feed(text) {
            Some(feed) => {
                let mut slot = self
                    .feed
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *slot = Some(feed);
                *self
                    .stale
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = false;
            }
            None => self.mark_stale(),
        }
    }

    /// Mark the feed stale without touching the stored feed: the last
    /// good feed stays on screen.
    pub fn mark_stale(&self) {
        *self
            .stale
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
    }

    /// True when the last fetch failed or returned a malformed feed.
    pub fn is_stale(&self) -> bool {
        *self
            .stale
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Rows for the pane, in feed roster order (or fallback order when
    /// no feed has ever loaded). A done/failed row older than the
    /// display window reads as idle here — the age is evaluated at
    /// render time from the feed's per-agent timestamps, so a stale done
    /// flips to idle on the next poll even if the feed text is unchanged.
    pub fn rows(&self) -> Vec<AgentRow> {
        let feed = self
            .feed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match feed.as_ref() {
            Some(feed) => feed_rows(feed, SystemTime::now())
                .into_iter()
                .map(to_agent_row)
                .collect(),
            None => ROSTER
                .iter()
                .map(|name| AgentRow {
                    name: name.to_string(),
                    status: "idle".to_string(),
                    task: String::new(),
                    working: false,
                })
                .collect(),
        }
    }
}

fn to_agent_row(row: FeedRow) -> AgentRow {
    AgentRow {
        name: row.name,
        status: row.status.to_string(),
        task: row.task,
        working: row.working,
    }
}

/// Poll the crew-status feed every 5 seconds and refresh the pane.
///
/// The feed URL comes from `config.toml` (`crew_feed_url`) when present,
/// otherwise the default — and it is re-read every cycle, so editing the
/// config takes effect without a restart. No auth is sent: the feed is
/// public. A failed fetch or a malformed feed keeps the last good feed
/// on screen and marks it stale; the pane never blanks. The `crew-update`
/// event fires after every cycle so the shell re-renders (including the
/// done/failed expiry, which is evaluated at render time), and a
/// `crew-feed-status` event fires whenever the stale flag changes.
pub fn start_crew_feed_watcher(app: AppHandle) {
    thread::spawn(move || {
        let client = match reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
        {
            Ok(client) => client,
            Err(_) => return,
        };
        loop {
            let url = load_crew_feed_url();
            let fetched: Result<String, reqwest::Error> = client
                .get(&url)
                .send()
                .and_then(|response| response.error_for_status())
                .and_then(|response| response.text());
            if let Some(state) = app.try_state::<CrewState>() {
                let was_stale = state.is_stale();
                match fetched {
                    Ok(text) => state.apply_feed(&text),
                    Err(_) => state.mark_stale(),
                }
                let _ = app.emit("crew-update", state.rows());
                if state.is_stale() != was_stale {
                    let _ = app.emit(
                        "crew-feed-status",
                        CrewFeedStatus {
                            stale: state.is_stale(),
                        },
                    );
                }
            }
            thread::sleep(FEED_POLL_INTERVAL);
        }
    });
}

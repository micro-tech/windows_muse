//! Pure crew-feed parsing and row building — std-only on purpose.
//!
//! The live pane is fed by the public crew-status feed
//! (`https://chat.micro-tech.xyz/crew-status.json`, see the README and
//! `crew-status-feed-spec.md`): one JSON document carrying the roster in
//! pane order plus each agent's latest status. The domain rules (which
//! feed shapes are real, which statuses are real, when a done/failed row
//! goes idle again) have nothing to do with Tauri or HTTP. They live here,
//! in a module with no external imports, so the tests run with a standalone
//! `rustc --test` — the same pattern as `allowlist.rs`. The Tauri side
//! (`crew.rs`) fetches the feed text and hands it to [`parse_crew_feed`];
//! this module does the judging.
//!
//! The feed is the single source of truth for the roster: a new agent
//! appears in the pane as soon as the feed lists it, with no code change
//! and no rebuild. The hardcoded [`ROSTER`] below is only the offline
//! fallback — the rows the pane shows when no feed has ever loaded.

use std::collections::HashMap;
use std::time::{Duration, SystemTime};

/// The crew roster, in pane order — OFFLINE FALLBACK ONLY. The live pane
/// renders the feed's roster; this list is what it shows before the first
/// feed fetch succeeds. Eight names, in the same order as the feed.
pub const ROSTER: &[&str] = &[
    "Surveyor 1",
    "Code Ranger 1",
    "Code Reviewer",
    "Quartermaster",
    "Sapper 1",
    "Artificer 1",
    "Sentry 1",
    "Marshal 1",
];

/// How long a done/failed state stays visible before the row goes idle
/// again. Evaluated at render time from the feed's per-agent `updated`
/// timestamp, so a stale done/failed flips to idle on the next poll.
pub const FEED_DONE_DISPLAY: Duration = Duration::from_secs(10);

/// What a crew member is doing, as the pane shows it.
///
/// `Idle` is a pane state as well as a feed status — a feed row with no
/// agents entry reads as idle, and a done/failed row older than
/// [`FEED_DONE_DISPLAY`] reads as idle too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrewStatus {
    Idle,
    Working,
    Done,
    Failed,
}

/// One row of the left sub-agent pane, as built from a feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedRow {
    pub name: String,
    pub status: &'static str,
    pub task: String,
    pub working: bool,
}

/// One entry of the feed's `roster` array: the name, in pane order, and
/// the role shown nowhere in the pane today but kept for the dashboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedRosterEntry {
    pub name: String,
    pub role: String,
}

/// One entry of the feed's `agents` map: the agent's latest status, task
/// label, and when that post arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedAgentState {
    pub status: CrewStatus,
    pub task: String,
    pub updated: SystemTime,
}

/// A parsed crew-status feed: the roster in pane order plus the latest
/// known state per agent. An agent in `agents` but not in `roster` is
/// ignored at render time; a roster name with no `agents` entry reads
/// as idle.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Feed {
    pub roster: Vec<FeedRosterEntry>,
    pub agents: HashMap<String, FeedAgentState>,
}

/// Build pane rows from a parsed feed, in roster order.
///
/// A roster name with no agents entry reads as idle with an empty task.
/// A done/failed entry older than [`FEED_DONE_DISPLAY`] reads as idle
/// (its task is cleared with it — the pane never shows a stale "done"
/// with a stale label). A working entry never expires on age. An unknown
/// status string in the feed reads as idle. Agents not in the roster are
/// ignored — they never produce a row.
pub fn feed_rows(feed: &Feed, now: SystemTime) -> Vec<FeedRow> {
    feed.roster
        .iter()
        .map(|entry| {
            let (status, task, working) = match feed.agents.get(&entry.name) {
                Some(state) if state.status == CrewStatus::Working => {
                    ("working", state.task.clone(), true)
                }
                Some(state) if matches!(state.status, CrewStatus::Done | CrewStatus::Failed) => {
                    let age = now.duration_since(state.updated).unwrap_or(Duration::ZERO);
                    if age < FEED_DONE_DISPLAY {
                        (
                            if state.status == CrewStatus::Done {
                                "done"
                            } else {
                                "failed"
                            },
                            state.task.clone(),
                            false,
                        )
                    } else {
                        ("idle", String::new(), false)
                    }
                }
                _ => ("idle", String::new(), false),
            };
            FeedRow {
                name: entry.name.clone(),
                status,
                task,
                working,
            }
        })
        .collect()
}

/// Parse the crew-status feed document into a [`Feed`], or `None` when the
/// text is not a feed at all.
///
/// Tolerant where it is safe to be: `role` and `task` default to empty,
/// a missing `agents` map means "everyone idle", an unknown status reads
/// as idle, and an unparseable per-agent `updated` reads as the epoch
/// (so a done/failed entry with a bad timestamp goes idle at once, while
/// a working entry is unaffected — working never expires on age).
/// Strict where it matters: malformed JSON, a missing `roster`, or an
/// empty roster is not a feed — the caller keeps the last good one.
pub fn parse_crew_feed(text: &str) -> Option<Feed> {
    let root = parse_json(text)?;
    let roster_json = root.get("roster")?.as_array()?;
    let mut roster = Vec::new();
    for entry in roster_json {
        let Some(name) = entry.get("name").and_then(|n| n.as_str()) else {
            continue;
        };
        if name.trim().is_empty() {
            continue;
        }
        let role = entry
            .get("role")
            .and_then(|r| r.as_str())
            .unwrap_or("")
            .to_string();
        roster.push(FeedRosterEntry {
            name: name.to_string(),
            role,
        });
    }
    if roster.is_empty() {
        return None;
    }
    let mut agents = HashMap::new();
    if let Some(agents_json) = root.get("agents") {
        if let Some(obj) = agents_json.as_object() {
            for (name, state) in obj {
                let status = parse_feed_status(state.get("status").and_then(|s| s.as_str()));
                let task = state
                    .get("task")
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_string();
                let updated = state
                    .get("updated")
                    .and_then(|u| u.as_str())
                    .and_then(parse_iso8601_utc)
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                agents.insert(
                    name.clone(),
                    FeedAgentState {
                        status,
                        task,
                        updated,
                    },
                );
            }
        }
    }
    Some(Feed { roster, agents })
}

/// Map a feed `status` string to a [`CrewStatus`]. Unknown (or missing)
/// values read as idle — a feed is not a place to crash over.
fn parse_feed_status(status: Option<&str>) -> CrewStatus {
    match status.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("working") => CrewStatus::Working,
        Some("done") => CrewStatus::Done,
        Some("failed") => CrewStatus::Failed,
        _ => CrewStatus::Idle,
    }
}

/// Parse an ISO 8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`, with an
/// optional fractional-seconds part) into a [`SystemTime`]. Returns `None`
/// for anything else — the caller treats that as "unknown time".
fn parse_iso8601_utc(text: &str) -> Option<SystemTime> {
    let bytes = text.as_bytes();
    if bytes.len() < 20 {
        return None;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let num = |from: usize, to: usize| -> Option<i64> { text.get(from..to)?.parse::<i64>().ok() };
    let year = num(0, 4)?;
    let month = num(5, 7)?;
    let day = num(8, 10)?;
    let hour = num(11, 13)?;
    let minute = num(14, 16)?;
    let second = num(17, 19)?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    // After the seconds: an optional `.fraction`, then a mandatory `Z`.
    let mut rest = &text[19..];
    if let Some(frac) = rest.strip_prefix('.') {
        let digits = frac.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 {
            return None;
        }
        rest = &frac[digits..];
    }
    if rest != "Z" {
        return None;
    }
    let days = days_from_civil(year, month as u32, day as u32);
    let secs = days * 86_400 + hour * 3_600 + minute * 60 + second;
    if secs < 0 {
        return None;
    }
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs as u64))
}

/// Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// --- Minimal JSON parsing (std-only) -------------------------------------
//
// The feed is parsed here, not with serde_json, because this module must
// stay std-only for the standalone `rustc --test` runs. This is a small
// strict JSON reader: objects, arrays, strings (with escapes, including
// `\u` with surrogate pairs), numbers, `true`/`false`/`null`, whitespace.
// Anything malformed is `None` — the caller keeps the last good feed.

#[derive(Debug, Clone, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(items) => Some(items),
            _ => None,
        }
    }

    fn as_object(&self) -> Option<&[(String, Json)]> {
        match self {
            Json::Obj(entries) => Some(entries),
            _ => None,
        }
    }
}

fn parse_json(text: &str) -> Option<Json> {
    let mut parser = JsonParser {
        src: text.as_bytes(),
        pos: 0,
    };
    parser.ws();
    let value = parser.value()?;
    parser.ws();
    if parser.pos != parser.src.len() {
        return None;
    }
    Some(value)
}

struct JsonParser<'a> {
    src: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn ws(&mut self) {
        while self.pos < self.src.len()
            && matches!(self.src[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    fn expect(&mut self, byte: u8) -> Option<()> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Some(())
        } else {
            None
        }
    }

    fn literal(&mut self, word: &str) -> Option<()> {
        if self.src[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Some(())
        } else {
            None
        }
    }

    fn value(&mut self) -> Option<Json> {
        match self.peek()? {
            b'{' => self.object(),
            b'[' => self.array(),
            b'"' => self.string().map(Json::Str),
            b't' => self.literal("true").map(|_| Json::Bool(true)),
            b'f' => self.literal("false").map(|_| Json::Bool(false)),
            b'n' => self.literal("null").map(|_| Json::Null),
            b'-' | b'0'..=b'9' => self.number(),
            _ => None,
        }
    }

    fn object(&mut self) -> Option<Json> {
        self.expect(b'{')?;
        let mut entries = Vec::new();
        self.ws();
        if self.expect(b'}').is_some() {
            return Some(Json::Obj(entries));
        }
        loop {
            self.ws();
            let key = self.string()?;
            self.ws();
            self.expect(b':')?;
            self.ws();
            let value = self.value()?;
            entries.push((key, value));
            self.ws();
            match self.peek()? {
                b',' => {
                    self.pos += 1;
                }
                b'}' => {
                    self.pos += 1;
                    return Some(Json::Obj(entries));
                }
                _ => return None,
            }
        }
    }

    fn array(&mut self) -> Option<Json> {
        self.expect(b'[')?;
        let mut items = Vec::new();
        self.ws();
        if self.expect(b']').is_some() {
            return Some(Json::Arr(items));
        }
        loop {
            self.ws();
            items.push(self.value()?);
            self.ws();
            match self.peek()? {
                b',' => {
                    self.pos += 1;
                }
                b']' => {
                    self.pos += 1;
                    return Some(Json::Arr(items));
                }
                _ => return None,
            }
        }
    }

    fn string(&mut self) -> Option<String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let byte = self.peek()?;
            match byte {
                b'"' => {
                    self.pos += 1;
                    return Some(out);
                }
                b'\\' => {
                    self.pos += 1;
                    let esc = self.peek()?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let first = self.hex4()?;
                            if (0xD800..0xDC00).contains(&first) {
                                // High surrogate: expect a `\uDC00–DFFF` low half.
                                if self.peek() == Some(b'\\')
                                    && self.src.get(self.pos + 1) == Some(&b'u')
                                {
                                    self.pos += 2;
                                    let second = self.hex4()?;
                                    if (0xDC00..0xE000).contains(&second) {
                                        let c =
                                            0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00);
                                        out.push(char::from_u32(c)?);
                                    } else {
                                        return None;
                                    }
                                } else {
                                    return None;
                                }
                            } else if (0xDC00..0xE000).contains(&first) {
                                return None;
                            } else {
                                out.push(char::from_u32(first)?);
                            }
                        }
                        _ => return None,
                    }
                }
                0x00..=0x1F => return None,
                _ => {
                    // Copy one UTF-8 char verbatim.
                    let rest = std::str::from_utf8(&self.src[self.pos..]).ok()?;
                    let ch = rest.chars().next()?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
    }

    fn hex4(&mut self) -> Option<u32> {
        let text = std::str::from_utf8(self.src.get(self.pos..self.pos + 4)?).ok()?;
        if !text.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let value = u32::from_str_radix(text, 16).ok()?;
        self.pos += 4;
        Some(value)
    }

    fn number(&mut self) -> Option<Json> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while matches!(
            self.peek(),
            Some(b'0'..=b'9') | Some(b'.') | Some(b'e') | Some(b'E') | Some(b'+') | Some(b'-')
        ) {
            self.pos += 1;
        }
        let text = std::str::from_utf8(self.src.get(start..self.pos)?).ok()?;
        text.parse::<f64>().ok().map(Json::Num)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Test names follow the Ranger convention: method_setup_expectedOutcome,
    // with given/when/then sections.

    /// The spec's example feed, as the KVM writer would publish it.
    fn example_feed_json() -> String {
        r#"{
  "updated": "2026-11-28T14:05:00Z",
  "feed": "crew-status",
  "version": 1,
  "roster": [
    { "name": "Surveyor 1", "role": "Recon and task lists" },
    { "name": "Code Ranger 1", "role": "Builds" },
    { "name": "Code Reviewer", "role": "Reviews" },
    { "name": "Quartermaster", "role": "Nightly runs" },
    { "name": "Sapper 1", "role": "Web UI" },
    { "name": "Artificer 1", "role": "Icons" },
    { "name": "Sentry 1", "role": "Nightly security scans" },
    { "name": "Marshal 1", "role": "Project manager, cross-repo status board" }
  ],
  "agents": {
    "Surveyor 1": { "status": "idle", "task": "", "updated": "2026-11-28T14:05:00Z" },
    "Code Ranger 1": { "status": "working", "task": "fixing the build", "updated": "2026-11-28T14:04:41Z" }
  }
}"#
        .to_string()
    }

    /// "Now" for the row tests: the feed's own write time.
    fn now() -> SystemTime {
        parse_iso8601_utc("2026-11-28T14:05:00Z").unwrap()
    }

    #[test]
    fn parse_iso8601_utc_with_valid_timestamp_returns_epoch_seconds() {
        // GIVEN the feed's write timestamp:
        let text = "2026-11-28T14:05:00Z";

        // WHEN it is parsed,
        // THEN it is the known epoch value:
        assert_eq!(
            parse_iso8601_utc(text),
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_795_874_700))
        );
    }

    #[test]
    fn parse_iso8601_utc_with_fractional_seconds_parses() {
        // GIVEN a timestamp with a fractional part:
        let text = "2026-11-28T14:05:00.250Z";

        // WHEN it is parsed,
        // THEN the fraction is accepted (and ignored):
        assert_eq!(
            parse_iso8601_utc(text),
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_795_874_700))
        );
    }

    #[test]
    fn parse_iso8601_utc_with_garbage_returns_none() {
        // GIVEN timestamps that are not ISO 8601 UTC:
        // WHEN they are parsed,
        // THEN they are rejected:
        assert_eq!(parse_iso8601_utc("yesterday"), None);
        assert_eq!(parse_iso8601_utc("2026-11-28 14:05:00"), None);
        assert_eq!(parse_iso8601_utc("2026-13-28T14:05:00Z"), None);
    }

    #[test]
    fn parse_crew_feed_with_full_feed_returns_roster_in_order() {
        // GIVEN the spec's example feed:
        let text = example_feed_json();

        // WHEN it is parsed,
        // THEN the roster comes back in pane order with roles, and the
        // agents map holds the two posted states:
        let feed = parse_crew_feed(&text).unwrap();
        let names: Vec<&str> = feed.roster.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Surveyor 1",
                "Code Ranger 1",
                "Code Reviewer",
                "Quartermaster",
                "Sapper 1",
                "Artificer 1",
                "Sentry 1",
                "Marshal 1",
            ]
        );
        assert_eq!(feed.roster[1].role, "Builds");
        assert_eq!(
            feed.roster[7].role,
            "Project manager, cross-repo status board"
        );
        let ranger = feed.agents.get("Code Ranger 1").unwrap();
        assert_eq!(ranger.status, CrewStatus::Working);
        assert_eq!(ranger.task, "fixing the build");
    }

    #[test]
    fn parse_crew_feed_with_malformed_json_returns_none() {
        // GIVEN text that is not a feed:
        // WHEN it is parsed,
        // THEN it is rejected, so the caller keeps the last good feed:
        assert_eq!(parse_crew_feed("not json"), None);
        assert_eq!(parse_crew_feed("{}"), None);
        assert_eq!(parse_crew_feed(r#"{"roster": []}"#), None);
        assert_eq!(parse_crew_feed(r#"{"roster": [{"name": "  "}]}"#), None);
    }

    #[test]
    fn parse_crew_feed_with_unknown_status_reads_idle() {
        // GIVEN a feed whose agent posts a status outside the vocabulary:
        let text = r#"{
          "roster": [{ "name": "Surveyor 1", "role": "Recon" }],
          "agents": { "Surveyor 1": { "status": "sleeping", "task": "napping", "updated": "2026-11-28T14:05:00Z" } }
        }"#;

        // WHEN it is parsed,
        // THEN the agent reads as idle instead of breaking the pane:
        let feed = parse_crew_feed(text).unwrap();
        assert_eq!(
            feed.agents.get("Surveyor 1").unwrap().status,
            CrewStatus::Idle
        );
    }

    #[test]
    fn feed_rows_with_roster_name_missing_from_agents_reads_idle() {
        // GIVEN a feed where only one of three roster names has posted:
        let text = r#"{
          "roster": [
            { "name": "Surveyor 1", "role": "Recon" },
            { "name": "Code Ranger 1", "role": "Builds" },
            { "name": "Marshal 1", "role": "PM" }
          ],
          "agents": {
            "Code Ranger 1": { "status": "working", "task": "fixing the build", "updated": "2026-11-28T14:04:41Z" }
          }
        }"#;
        let feed = parse_crew_feed(text).unwrap();

        // WHEN rows are built,
        // THEN the unposted names read idle with an empty task:
        let rows = feed_rows(&feed, now());
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].status, "idle");
        assert_eq!(rows[0].task, "");
        assert!(!rows[0].working);
        assert_eq!(rows[1].status, "working");
        assert_eq!(rows[1].task, "fixing the build");
        assert!(rows[1].working);
        assert_eq!(rows[2].status, "idle");
        assert_eq!(rows[2].task, "");
    }

    #[test]
    fn feed_rows_with_agent_not_in_roster_ignores_it() {
        // GIVEN a feed where an unknown name posted alongside the roster:
        let text = r#"{
          "roster": [{ "name": "Surveyor 1", "role": "Recon" }],
          "agents": {
            "Ghost 1": { "status": "working", "task": "haunting", "updated": "2026-11-28T14:05:00Z" },
            "Surveyor 1": { "status": "idle", "task": "", "updated": "2026-11-28T14:05:00Z" }
          }
        }"#;
        let feed = parse_crew_feed(text).unwrap();

        // WHEN rows are built,
        // THEN only the roster name produces a row:
        let rows = feed_rows(&feed, now());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "Surveyor 1");
    }

    #[test]
    fn feed_rows_with_done_older_than_ten_seconds_reads_idle() {
        // GIVEN a feed where one agent finished 11s ago and one 5s ago:
        let text = r#"{
          "roster": [
            { "name": "Surveyor 1", "role": "Recon" },
            { "name": "Quartermaster", "role": "Nightly" }
          ],
          "agents": {
            "Surveyor 1": { "status": "done", "task": "nightly run", "updated": "2026-11-28T14:04:49Z" },
            "Quartermaster": { "status": "done", "task": "nightly run", "updated": "2026-11-28T14:04:55Z" }
          }
        }"#;
        let feed = parse_crew_feed(text).unwrap();

        // WHEN rows are built at the feed's write time,
        // THEN the 11s-old done reads idle (task cleared) and the 5s-old
        // done still shows:
        let rows = feed_rows(&feed, now());
        assert_eq!(rows[0].status, "idle");
        assert_eq!(rows[0].task, "");
        assert!(!rows[0].working);
        assert_eq!(rows[1].status, "done");
        assert_eq!(rows[1].task, "nightly run");
    }

    #[test]
    fn feed_rows_with_failed_older_than_ten_seconds_reads_idle() {
        // GIVEN a feed where an agent failed 11s ago:
        let text = r#"{
          "roster": [{ "name": "Sapper 1", "role": "Web UI" }],
          "agents": {
            "Sapper 1": { "status": "failed", "task": "web UI build", "updated": "2026-11-28T14:04:49Z" }
          }
        }"#;
        let feed = parse_crew_feed(text).unwrap();

        // WHEN rows are built at the feed's write time,
        // THEN the stale failed reads idle:
        let rows = feed_rows(&feed, now());
        assert_eq!(rows[0].status, "idle");
        assert_eq!(rows[0].task, "");
    }

    #[test]
    fn feed_rows_with_working_and_old_updated_stays_working() {
        // GIVEN a feed where a working agent's timestamp is minutes old:
        let text = r#"{
          "roster": [{ "name": "Code Ranger 1", "role": "Builds" }],
          "agents": {
            "Code Ranger 1": { "status": "working", "task": "long build", "updated": "2026-11-28T13:55:00Z" }
          }
        }"#;
        let feed = parse_crew_feed(text).unwrap();

        // WHEN rows are built,
        // THEN working never expires on age:
        let rows = feed_rows(&feed, now());
        assert_eq!(rows[0].status, "working");
        assert_eq!(rows[0].task, "long build");
        assert!(rows[0].working);
    }

    #[test]
    fn feed_rows_with_new_agent_in_feed_appears_in_rows() {
        // GIVEN a feed whose roster grew a ninth agent that just posted:
        let text = r#"{
          "roster": [
            { "name": "Surveyor 1", "role": "Recon" },
            { "name": "Newbie 1", "role": "Learner" }
          ],
          "agents": {
            "Newbie 1": { "status": "working", "task": "first task", "updated": "2026-11-28T14:05:00Z" }
          }
        }"#;
        let feed = parse_crew_feed(text).unwrap();

        // WHEN rows are built,
        // THEN the new agent appears, in roster order, with no code change:
        let rows = feed_rows(&feed, now());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].name, "Newbie 1");
        assert_eq!(rows[1].status, "working");
        assert_eq!(rows[1].task, "first task");
        assert!(rows[1].working);
    }

    #[test]
    fn fallback_roster_has_eight_agents_in_order() {
        // GIVEN the offline fallback roster:
        // WHEN it is read,
        // THEN it holds all eight crew members, feed order:
        assert_eq!(
            ROSTER,
            [
                "Surveyor 1",
                "Code Ranger 1",
                "Code Reviewer",
                "Quartermaster",
                "Sapper 1",
                "Artificer 1",
                "Sentry 1",
                "Marshal 1",
            ]
        );
    }
}

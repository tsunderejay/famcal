//! The on-disk event cache shared with the Omarchy clock plugin.
//!
//! Format (written by the Python sync, read by the plugin's `Model.js`,
//! now also written by `famcal sync`):
//!
//! ```json
//! {"version": 1, "generatedAt": "...", "source": "famcal-api", "count": 22,
//!  "eventsByDay": {"2026-12-13": [{"title": "...", "start": "12:30",
//!                                  "end": "13:30", "allDay": false,
//!                                  "location": ""}]}}
//! ```
//!
//! Loading is lenient per-event (invalid entries are skipped, invalid
//! times become `null`, strings are truncated) mirroring `Model.js`, but
//! a missing/corrupt file is a hard error so scripts fail loudly instead
//! of silently reporting an empty calendar.

use chrono::{DateTime, Local, NaiveDate, Timelike};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const MAX_CACHE_BYTES: u64 = 16 * 1024 * 1024;
pub const TITLE_MAX: usize = 200;
pub const LOCATION_MAX: usize = 120;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Event {
    pub title: String,
    pub start: Option<String>,
    pub end: Option<String>,
    #[serde(rename = "allDay")]
    pub all_day: bool,
    pub location: String,
    /// Portal `dataContent` (notes/description) when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Portal `evAlarmsString` verbatim when non-default (e.g. `0:0:-30`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reminders: Option<String>,
    /// Server `dataID` (for CLI edit/remove by `--id`); absent in
    /// caches written before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Photo references (`dataSpareField4_webUrl` paths or file keys).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub photos: Vec<String>,
    /// Birthday alert lead as the portal stores it (`birtydayAlert`).
    #[serde(
        default,
        rename = "birthdayAlert",
        skip_serializing_if = "Option::is_none"
    )]
    pub birthday_alert: Option<String>,
    /// Birthday notification recipients as stored upstream.
    #[serde(
        default,
        rename = "birthdayNotify",
        skip_serializing_if = "Option::is_none"
    )]
    pub birthday_notify: Option<String>,
    /// Comments attached to the event, when the portal carries any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comments: Vec<Comment>,
}

/// One comment on an event/memo (tolerant capture of portal shapes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Comment {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
}

/// Clean a portal `comments` value (array of objects/strings) into
/// bounded Comment records; anything unrecognized is skipped.
pub fn clean_comments(v: Option<&serde_json::Value>) -> Vec<Comment> {
    let Some(list) = v.and_then(|x| x.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in list.iter().take(20) {
        if let Some(s) = item.as_str() {
            let text: String = s.trim().chars().take(1000).collect();
            if !text.is_empty() {
                out.push(Comment {
                    text,
                    author: None,
                    time: None,
                });
            }
            continue;
        }
        let Some(obj) = item.as_object() else {
            continue;
        };
        let text = ["content", "text", "comment", "dataContent"]
            .iter()
            .find_map(|k| obj.get(*k).and_then(|t| t.as_str()))
            .unwrap_or("")
            .trim()
            .chars()
            .take(1000)
            .collect::<String>();
        if text.is_empty() {
            continue;
        }
        let pick = |keys: &[&str]| -> Option<String> {
            for k in keys {
                match obj.get(*k) {
                    Some(serde_json::Value::String(s)) if !s.trim().is_empty() => {
                        return Some(s.trim().chars().take(300).collect())
                    }
                    Some(serde_json::Value::Number(n)) => return Some(n.to_string()),
                    _ => continue,
                }
            }
            None
        };
        out.push(Comment {
            text,
            author: pick(&[
                "author",
                "userName",
                "nickName",
                "userID",
                "userId",
                "email",
                "createUserID",
            ]),
            time: pick(&["time", "createTime", "dataCreateTime", "showTime"]),
        });
    }
    out
}

/// One event occurrence flattened with its day — the CLI's output unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Occurrence {
    pub date: String,
    pub title: String,
    pub start: Option<String>,
    pub end: Option<String>,
    #[serde(rename = "allDay")]
    pub all_day: bool,
    pub location: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reminders: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub photos: Vec<String>,
    #[serde(
        default,
        rename = "birthdayAlert",
        skip_serializing_if = "Option::is_none"
    )]
    pub birthday_alert: Option<String>,
    #[serde(
        default,
        rename = "birthdayNotify",
        skip_serializing_if = "Option::is_none"
    )]
    pub birthday_notify: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comments: Vec<Comment>,
}

impl Occurrence {
    fn new(date: &str, ev: &Event) -> Self {
        Occurrence {
            date: date.to_string(),
            title: ev.title.clone(),
            start: ev.start.clone(),
            end: ev.end.clone(),
            all_day: ev.all_day,
            location: ev.location.clone(),
            content: ev.content.clone(),
            reminders: ev.reminders.clone(),
            id: ev.id.clone(),
            photos: ev.photos.clone(),
            birthday_alert: ev.birthday_alert.clone(),
            birthday_notify: ev.birthday_notify.clone(),
            comments: ev.comments.clone(),
        }
    }
}

/// One item inside a shopping list or task checklist. `done`/`status`
/// are only present when the portal payload carried a task status for
/// the item (shopping-item stubs don't); `time` is the portal's
/// `showTime` verbatim (or a formatted epoch value).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EntryItem {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub done: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<EntryItem>,
}

/// A non-event calendar entry as stored in lists.json (no date — the
/// day key carries it, like `Event` in events.json).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EntryData {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub title: String,
    pub start: Option<String>,
    pub end: Option<String>,
    #[serde(rename = "allDay")]
    pub all_day: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<EntryItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comments: Vec<Comment>,
}

/// A non-event entry flattened with its day — the CLI output unit for
/// `shopping`/`tasks`/`notes`/`trips`/`recipes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub date: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub title: String,
    pub start: Option<String>,
    pub end: Option<String>,
    #[serde(rename = "allDay")]
    pub all_day: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<EntryItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comments: Vec<Comment>,
}

impl Entry {
    fn new(date: &str, d: &EntryData) -> Self {
        Entry {
            date: date.to_string(),
            kind: d.kind.clone(),
            id: d.id.clone(),
            title: d.title.clone(),
            start: d.start.clone(),
            end: d.end.clone(),
            all_day: d.all_day,
            content: d.content.clone(),
            status: d.status,
            priority: d.priority,
            items: d.items.clone(),
            comments: d.comments.clone(),
        }
    }
}

/// Parsed lists.json (the non-event sibling of the events cache).
#[derive(Debug, Clone, Default)]
pub struct LoadedEntries {
    pub version: Option<u64>,
    pub generated_at: Option<String>,
    pub source: Option<String>,
    pub entries_by_day: BTreeMap<String, Vec<EntryData>>,
}

impl LoadedEntries {
    pub fn total(&self) -> usize {
        self.entries_by_day.values().map(|v| v.len()).sum()
    }
}

#[derive(Debug, Clone, Default)]
pub struct LoadedCache {
    pub version: Option<u64>,
    pub generated_at: Option<String>,
    pub source: Option<String>,
    pub events_by_day: BTreeMap<String, Vec<Event>>,
}

impl LoadedCache {
    pub fn total(&self) -> usize {
        self.events_by_day.values().map(|v| v.len()).sum()
    }
    pub fn first_date(&self) -> Option<&str> {
        self.events_by_day.keys().next().map(|s| s.as_str())
    }
    pub fn last_date(&self) -> Option<&str> {
        self.events_by_day.keys().next_back().map(|s| s.as_str())
    }
}

// ---- paths ---------------------------------------------------------------

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn config_dir() -> PathBuf {
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => home_dir().join(".config"),
    }
}

pub fn data_dir() -> PathBuf {
    match std::env::var_os("XDG_DATA_HOME") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => home_dir().join(".local").join("share"),
    }
}

/// Default cache location: `~/.local/share/famcal/events.json`
/// (the same file the Omarchy clock plugin reads).
pub fn default_cache_path() -> PathBuf {
    data_dir().join("famcal").join("events.json")
}

/// API credentials fallback file: `~/.config/famcal/credentials`.
pub fn default_credentials_path() -> PathBuf {
    config_dir().join("famcal").join("credentials")
}

/// Default config file: `~/.config/famcal/config.toml`.
pub fn default_config_path() -> PathBuf {
    config_dir().join("famcal").join("config.toml")
}

/// Default non-event entries cache: `~/.local/share/famcal/lists.json`
/// (sibling of the events cache; only `famcal sync` writes it).
pub fn default_entries_path() -> PathBuf {
    data_dir().join("famcal").join("lists.json")
}

/// The non-event kinds read from `calendarsShow` groups.
pub const ENTRY_KINDS: [&str; 5] = ["shopping", "task", "memo", "trip", "recipes"];
pub const CONTENT_MAX: usize = 4000;

// ---- parsing -------------------------------------------------------------

pub fn valid_date_key(s: &str) -> Option<NaiveDate> {
    if s.len() != 10 {
        return None;
    }
    let d = NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()?;
    if d.format("%Y-%m-%d").to_string() == s {
        Some(d)
    } else {
        None
    }
}

pub fn date_key(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

/// Strict `HH:MM` (24h) -> minutes since midnight.
pub fn valid_time_minutes(t: &str) -> Option<i32> {
    let b = t.as_bytes();
    if b.len() != 5 || b[2] != b':' {
        return None;
    }
    if !b
        .iter()
        .enumerate()
        .all(|(i, c)| i == 2 || c.is_ascii_digit())
    {
        return None;
    }
    let hh: i32 = t[..2].parse().ok()?;
    let mm: i32 = t[3..].parse().ok()?;
    if hh > 23 || mm > 59 {
        return None;
    }
    Some(hh * 60 + mm)
}

fn clean_event(v: &serde_json::Value) -> Option<Event> {
    let obj = v.as_object()?;
    let title_raw = obj.get("title").and_then(|t| t.as_str()).unwrap_or("");
    let title: String = title_raw.chars().take(TITLE_MAX).collect();
    if title.is_empty() {
        return None;
    }
    let clean_time = |key: &str| -> Option<String> {
        let s = obj.get(key).and_then(|t| t.as_str())?;
        if valid_time_minutes(s).is_some() {
            Some(s.to_string())
        } else {
            None
        }
    };
    let location_raw = obj.get("location").and_then(|t| t.as_str()).unwrap_or("");
    let content = obj
        .get("content")
        .and_then(|t| t.as_str())
        .map(|s| s.trim().chars().take(CONTENT_MAX).collect::<String>())
        .filter(|s| !s.is_empty());
    let reminders = obj
        .get("reminders")
        .and_then(|t| t.as_str())
        .map(|s| s.trim().chars().take(64).collect::<String>())
        .filter(|s| !s.is_empty() && s != "0:0:0");
    let id = clean_scalar_string(obj.get("id"))
        .filter(|s| !s.is_empty())
        .map(|s: String| s.chars().take(80).collect::<String>());
    let photos = obj
        .get("photos")
        .and_then(|t| t.as_array())
        .map(|list| {
            list.iter()
                .take(20)
                .filter_map(|x| x.as_str())
                .map(|s| s.trim().chars().take(300).collect::<String>())
                .filter(|s| !s.is_empty())
                .collect::<Vec<String>>()
        })
        .unwrap_or_default();
    let birthday_alert = clean_scalar_string(obj.get("birthdayAlert"))
        .filter(|s| !s.trim().is_empty())
        .map(|s: String| s.trim().chars().take(32).collect::<String>());
    let birthday_notify = obj
        .get("birthdayNotify")
        .and_then(|t| t.as_str())
        .map(|s| s.trim().chars().take(300).collect::<String>())
        .filter(|s| !s.is_empty());
    Some(Event {
        title,
        start: clean_time("start"),
        end: clean_time("end"),
        all_day: obj.get("allDay") == Some(&serde_json::Value::Bool(true)),
        location: location_raw.chars().take(LOCATION_MAX).collect(),
        content,
        reminders,
        id,
        photos,
        birthday_alert,
        birthday_notify,
        comments: clean_comments(obj.get("comments")),
    })
}

pub fn parse_cache_text(text: &str, path: &std::path::Path) -> Result<LoadedCache, String> {
    let data: serde_json::Value = serde_json::from_str(text)
        .map_err(|e| format!("cache at {} is not valid JSON: {e}", path.display()))?;
    let obj = data
        .as_object()
        .ok_or_else(|| format!("cache at {} is not a JSON object", path.display()))?;
    let by_day = obj
        .get("eventsByDay")
        .and_then(|v| v.as_object())
        .ok_or_else(|| {
            format!(
                "cache at {} has no eventsByDay object (sync first?)",
                path.display()
            )
        })?;
    let mut events_by_day: BTreeMap<String, Vec<Event>> = BTreeMap::new();
    for (key, list) in by_day {
        if valid_date_key(key).is_none() {
            continue;
        }
        let Some(list) = list.as_array() else {
            continue;
        };
        let clean: Vec<Event> = list.iter().filter_map(clean_event).collect();
        if !clean.is_empty() {
            events_by_day.insert(key.clone(), clean);
        }
    }
    Ok(LoadedCache {
        version: obj.get("version").and_then(|v| v.as_u64()),
        generated_at: obj
            .get("generatedAt")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        source: obj
            .get("source")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        events_by_day,
    })
}

pub fn load_cache(path: &PathBuf) -> Result<LoadedCache, String> {
    let meta = std::fs::metadata(path)
        .map_err(|_| format!("no cache at {} (run `famcal sync` first)", path.display()))?;
    if meta.len() > MAX_CACHE_BYTES {
        return Err(format!(
            "cache at {} exceeds size limit ({} bytes)",
            path.display(),
            MAX_CACHE_BYTES
        ));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read cache at {}: {e}", path.display()))?;
    parse_cache_text(&text, path)
}

// ---- entries (lists.json) parsing -----------------------------------------

fn clean_scalar_string(v: Option<&serde_json::Value>) -> Option<String> {
    match v {
        Some(serde_json::Value::String(s)) => {
            let s = s.trim();
            if s.is_empty() {
                None
            } else {
                Some(s.to_string())
            }
        }
        Some(serde_json::Value::Number(n)) => Some(n.to_string()),
        Some(serde_json::Value::Bool(b)) => Some(b.to_string()),
        _ => None,
    }
}

fn clean_i64(v: Option<&serde_json::Value>) -> Option<i64> {
    match v {
        Some(serde_json::Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Some(serde_json::Value::String(s)) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn clean_item(v: &serde_json::Value, depth: usize) -> Option<EntryItem> {
    let obj = v.as_object()?;
    let title_raw = ["title", "showTitle", "dataTitle", "name"]
        .iter()
        .find_map(|k| obj.get(*k).and_then(|t| t.as_str()))
        .unwrap_or("");
    let title: String = title_raw.chars().take(TITLE_MAX).collect();
    if title.is_empty() {
        return None;
    }
    let status = clean_i64(obj.get("status"));
    let done = match obj.get("done") {
        Some(serde_json::Value::Bool(b)) => Some(*b),
        _ => status.map(|s| s == 1),
    };
    let priority = clean_i64(obj.get("priority")).filter(|p| *p != 0);
    let time = clean_scalar_string(obj.get("time")).map(|t: String| t.chars().take(64).collect());
    let mut children = Vec::new();
    if depth < 6 {
        if let Some(list) = obj.get("children").and_then(|c| c.as_array()) {
            children = list
                .iter()
                .filter_map(|c| clean_item(c, depth + 1))
                .collect();
        }
    }
    Some(EntryItem {
        id: clean_scalar_string(obj.get("id")),
        title,
        time,
        done,
        status,
        priority,
        children,
    })
}

fn clean_entry(v: &serde_json::Value) -> Option<EntryData> {
    let obj = v.as_object()?;
    let kind = obj
        .get("kind")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if kind.is_empty() {
        return None;
    }
    let title_raw = obj.get("title").and_then(|t| t.as_str()).unwrap_or("");
    let title: String = title_raw.chars().take(TITLE_MAX).collect();
    if title.is_empty() {
        return None;
    }
    let clean_time = |key: &str| -> Option<String> {
        let s = obj.get(key).and_then(|t| t.as_str())?;
        if valid_time_minutes(s).is_some() {
            Some(s.to_string())
        } else {
            None
        }
    };
    let content = obj
        .get("content")
        .and_then(|t| t.as_str())
        .map(|s| s.trim().chars().take(CONTENT_MAX).collect::<String>())
        .filter(|s| !s.is_empty());
    let mut items = Vec::new();
    if let Some(list) = obj.get("items").and_then(|i| i.as_array()) {
        items = list.iter().filter_map(|i| clean_item(i, 0)).collect();
    }
    Some(EntryData {
        kind,
        id: clean_scalar_string(obj.get("id")),
        title,
        start: clean_time("start"),
        end: clean_time("end"),
        all_day: obj.get("allDay") == Some(&serde_json::Value::Bool(true)),
        content,
        status: clean_i64(obj.get("status")),
        priority: clean_i64(obj.get("priority")).filter(|p| *p != 0),
        items,
        comments: clean_comments(obj.get("comments")),
    })
}

pub fn parse_entries_text(text: &str, path: &std::path::Path) -> Result<LoadedEntries, String> {
    let data: serde_json::Value = serde_json::from_str(text)
        .map_err(|e| format!("entries cache at {} is not valid JSON: {e}", path.display()))?;
    let obj = data
        .as_object()
        .ok_or_else(|| format!("entries cache at {} is not a JSON object", path.display()))?;
    let by_day = obj
        .get("entriesByDay")
        .and_then(|v| v.as_object())
        .ok_or_else(|| {
            format!(
                "entries cache at {} has no entriesByDay object (sync first?)",
                path.display()
            )
        })?;
    let mut entries_by_day: BTreeMap<String, Vec<EntryData>> = BTreeMap::new();
    for (key, list) in by_day {
        if valid_date_key(key).is_none() {
            continue;
        }
        let Some(list) = list.as_array() else {
            continue;
        };
        let clean: Vec<EntryData> = list.iter().filter_map(clean_entry).collect();
        if !clean.is_empty() {
            entries_by_day.insert(key.clone(), clean);
        }
    }
    Ok(LoadedEntries {
        version: obj.get("version").and_then(|v| v.as_u64()),
        generated_at: obj
            .get("generatedAt")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        source: obj
            .get("source")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        entries_by_day,
    })
}

pub fn load_entries(path: &PathBuf) -> Result<LoadedEntries, String> {
    let meta = std::fs::metadata(path).map_err(|_| {
        format!(
            "no entries cache at {} (run `famcal sync` first)",
            path.display()
        )
    })?;
    if meta.len() > MAX_CACHE_BYTES {
        return Err(format!(
            "entries cache at {} exceeds size limit ({} bytes)",
            path.display(),
            MAX_CACHE_BYTES
        ));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read entries cache at {}: {e}", path.display()))?;
    parse_entries_text(&text, path)
}

// ---- queries -------------------------------------------------------------

/// Flatten all events, sorted like the sync writes them: by date, all-day
/// first, then start time, then title (case-insensitive).
pub fn flatten(by_day: &BTreeMap<String, Vec<Event>>) -> Vec<Occurrence> {
    let mut out: Vec<Occurrence> = Vec::new();
    for (date, events) in by_day {
        for ev in events {
            out.push(Occurrence::new(date, ev));
        }
    }
    sort_occurrences(&mut out);
    out
}

pub fn sort_occurrences(occs: &mut [Occurrence]) {
    occs.sort_by(|a, b| {
        let rank = |o: &Occurrence| if o.all_day { 0 } else { 1 };
        a.date
            .cmp(&b.date)
            .then(rank(a).cmp(&rank(b)))
            .then(a.start.cmp(&b.start))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
}

pub fn today_date(now: &DateTime<Local>) -> NaiveDate {
    now.date_naive()
}

pub fn now_minutes(now: &DateTime<Local>) -> i32 {
    now.hour() as i32 * 60 + now.minute() as i32
}

pub fn events_on(by_day: &BTreeMap<String, Vec<Event>>, date: NaiveDate) -> Vec<Occurrence> {
    let key = date_key(date);
    let mut out: Vec<Occurrence> = by_day
        .get(&key)
        .map(|events| events.iter().map(|ev| Occurrence::new(&key, ev)).collect())
        .unwrap_or_default();
    sort_occurrences(&mut out);
    out
}

/// The next upcoming event at/after now: ongoing timed events count,
/// all-day today counts as starting at midnight. Mirrors the plugin's
/// `famcalNextEvent` in Model.js.
pub fn next_event(
    by_day: &BTreeMap<String, Vec<Event>>,
    now: &DateTime<Local>,
) -> Option<Occurrence> {
    let today = date_key(today_date(now));
    let now_min = now_minutes(now);
    let mut best: Option<(Occurrence, i32)> = None;
    for occ in flatten(by_day) {
        if occ.date < today {
            continue;
        }
        let start_min = if occ.all_day {
            0
        } else {
            occ.start
                .as_deref()
                .and_then(valid_time_minutes)
                .unwrap_or(0)
        };
        if occ.date == today && !occ.all_day && now_min >= 0 {
            let end_min = occ
                .end
                .as_deref()
                .and_then(valid_time_minutes)
                .unwrap_or(start_min);
            if end_min <= now_min {
                continue;
            }
        }
        let better = match &best {
            None => true,
            Some((b, b_min)) => {
                occ.date < b.date
                    || (occ.date == b.date
                        && (start_min < *b_min || (start_min == *b_min && occ.title < b.title)))
            }
        };
        if better {
            best = Some((occ, start_min));
        }
    }
    best.map(|(o, _)| o)
}

/// Upcoming events in `[today, today + days)`; today's already-passed
/// timed events are excluded (mirrors the plugin popup list). All-day
/// events today still count. `days == 0` yields nothing.
pub fn upcoming(
    by_day: &BTreeMap<String, Vec<Event>>,
    now: &DateTime<Local>,
    days: i64,
) -> Vec<Occurrence> {
    if days <= 0 {
        return Vec::new();
    }
    let start = today_date(now);
    let end = start
        .checked_add_signed(chrono::Duration::days(days - 1))
        .unwrap_or(start);
    let today = date_key(start);
    let now_min = now_minutes(now);
    flatten(by_day)
        .into_iter()
        .filter(|o| o.date >= today && o.date <= date_key(end))
        .filter(|o| {
            !(o.date == today
                && !o.all_day
                && o.start
                    .as_deref()
                    .and_then(valid_time_minutes)
                    .map(|m| m < now_min)
                    .unwrap_or(false))
        })
        .collect()
}

/// All events with `from <= date <= to` (inclusive), past included.
pub fn between(
    by_day: &BTreeMap<String, Vec<Event>>,
    from: NaiveDate,
    to: NaiveDate,
) -> Vec<Occurrence> {
    let lo = date_key(from);
    let hi = date_key(to);
    flatten(by_day)
        .into_iter()
        .filter(|o| o.date >= lo && o.date <= hi)
        .collect()
}

/// Case-insensitive substring match on title/location, optionally
/// bounded to `[from, to]` (either side may be `None`).
pub fn search(
    by_day: &BTreeMap<String, Vec<Event>>,
    query: &str,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
) -> Vec<Occurrence> {
    let q = query.trim().to_lowercase();
    let lo = from.map(date_key);
    let hi = to.map(date_key);
    flatten(by_day)
        .into_iter()
        .filter(|o| lo.as_ref().map(|l| &o.date >= l).unwrap_or(true))
        .filter(|o| hi.as_ref().map(|h| &o.date <= h).unwrap_or(true))
        .filter(|o| {
            q.is_empty()
                || o.title.to_lowercase().contains(&q)
                || o.location.to_lowercase().contains(&q)
                || o.content
                    .as_deref()
                    .map(|c| c.to_lowercase().contains(&q))
                    .unwrap_or(false)
                || o.comments
                    .iter()
                    .any(|c| c.text.to_lowercase().contains(&q))
        })
        .collect()
}

/// Flatten all non-event entries, sorted by date, kind, then title.
pub fn flatten_entries(by_day: &BTreeMap<String, Vec<EntryData>>) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    for (date, entries) in by_day {
        for e in entries {
            out.push(Entry::new(date, e));
        }
    }
    out.sort_by(|a, b| {
        a.date
            .cmp(&b.date)
            .then(a.kind.cmp(&b.kind))
            .then(a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
    out
}

/// Entries of one `kind` (`shopping`, `task`, `memo`, `trip`, `recipes`)
/// optionally bounded to `[from, to]` (either side may be `None`).
fn item_matches_query(item: &EntryItem, q: &str) -> bool {
    item.title.to_lowercase().contains(q) || item.children.iter().any(|c| item_matches_query(c, q))
}

/// Case-insensitive substring match over an entry's title, content,
/// item titles (recursive), and comment texts. Empty query matches all.
pub fn entry_matches_query(e: &Entry, q: &str) -> bool {
    let q = q.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    e.title.to_lowercase().contains(&q)
        || e.content
            .as_deref()
            .map(|c| c.to_lowercase().contains(&q))
            .unwrap_or(false)
        || e.items.iter().any(|i| item_matches_query(i, &q))
        || e.comments
            .iter()
            .any(|c| c.text.to_lowercase().contains(&q))
}

pub fn entries_of_kind(
    by_day: &BTreeMap<String, Vec<EntryData>>,
    kind: &str,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
    query: &str,
) -> Vec<Entry> {
    let lo = from.map(date_key);
    let hi = to.map(date_key);
    flatten_entries(by_day)
        .into_iter()
        .filter(|e| e.kind == kind)
        .filter(|e| lo.as_ref().map(|l| &e.date >= l).unwrap_or(true))
        .filter(|e| hi.as_ref().map(|h| &e.date <= h).unwrap_or(true))
        .filter(|e| entry_matches_query(e, query))
        .collect()
}

/// Find a shopping list in the entries cache by ID (exact), then exact
/// title, then unique case-insensitive title substring. Returns the
/// day key it was grouped under plus the entry.
pub fn find_shopping_list(
    by_day: &BTreeMap<String, Vec<EntryData>>,
    selector: &str,
) -> Option<(String, EntryData)> {
    let mut all: Vec<(String, EntryData)> = Vec::new();
    for (day, entries) in by_day {
        for e in entries {
            if e.kind == "shopping" {
                all.push((day.clone(), e.clone()));
            }
        }
    }
    if let Some(found) = all.iter().find(|(_, e)| e.id.as_deref() == Some(selector)) {
        return Some(found.clone());
    }
    if let Some(found) = all.iter().find(|(_, e)| e.title == selector) {
        return Some(found.clone());
    }
    let query = selector.to_lowercase();
    let partial: Vec<&(String, EntryData)> = all
        .iter()
        .filter(|(_, e)| e.title.to_lowercase().contains(&query))
        .collect();
    if partial.len() == 1 {
        return Some(partial[0].clone());
    }
    None
}

/// Find an item inside a list (recursive through children) by ID
/// (exact), then exact title, then unique case-insensitive substring.
pub fn find_shopping_item(list: &EntryData, selector: &str) -> Option<EntryItem> {
    fn walk<'a>(items: &'a [EntryItem], out: &mut Vec<&'a EntryItem>) {
        for item in items {
            out.push(item);
            walk(&item.children, out);
        }
    }
    let mut all: Vec<&EntryItem> = Vec::new();
    walk(&list.items, &mut all);
    if let Some(found) = all.iter().find(|i| i.id.as_deref() == Some(selector)) {
        return Some((*found).clone());
    }
    if let Some(found) = all.iter().find(|i| i.title == selector) {
        return Some((*found).clone());
    }
    let query = selector.to_lowercase();
    let partial: Vec<&&EntryItem> = all
        .iter()
        .filter(|i| i.title.to_lowercase().contains(&query))
        .collect();
    if partial.len() == 1 {
        return Some((*partial[0]).clone());
    }
    None
}

/// Find a memo in the entries cache by ID (exact), then exact title or
/// content first line, then unique case-insensitive substring of
/// title/content. Returns the day key plus the entry.
pub fn find_memo(
    by_day: &BTreeMap<String, Vec<EntryData>>,
    selector: &str,
) -> Option<(String, EntryData)> {
    let mut all: Vec<(String, EntryData)> = Vec::new();
    for (day, entries) in by_day {
        for e in entries {
            if e.kind == "memo" {
                all.push((day.clone(), e.clone()));
            }
        }
    }
    if let Some(found) = all.iter().find(|(_, e)| e.id.as_deref() == Some(selector)) {
        return Some(found.clone());
    }
    if let Some(found) = all.iter().find(|(_, e)| {
        e.title == selector
            || e.content
                .as_deref()
                .map(|c| c.lines().next().unwrap_or("").trim())
                == Some(selector)
    }) {
        return Some(found.clone());
    }
    let query = selector.to_lowercase();
    let partial: Vec<&(String, EntryData)> = all
        .iter()
        .filter(|(_, e)| {
            e.title.to_lowercase().contains(&query)
                || e.content
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(&query)
        })
        .collect();
    if partial.len() == 1 {
        return Some(partial[0].clone());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn cache(json: &str) -> LoadedCache {
        parse_cache_text(json, &PathBuf::from("test.json")).unwrap()
    }

    fn now_at(s: &str) -> DateTime<Local> {
        let naive = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M").unwrap();
        Local.from_local_datetime(&naive).single().unwrap()
    }

    const FIXTURE: &str = r#"{
      "version": 1, "generatedAt": "2026-12-11T20:57:28+00:00", "source": "famcal-api", "count": 5,
      "eventsByDay": {
        "2026-12-11": [{"title":"Yesterday done","start":"09:00","end":"10:00","allDay":false,"location":""}],
        "2026-12-12": [
          {"title":"Morning past","start":"07:00","end":"08:00","allDay":false,"location":""},
          {"title":"Ongoing thing","start":"09:00","end":"13:00","allDay":false,"location":"Office"},
          {"title":"All day today","start":null,"end":null,"allDay":true,"location":""},
          {"title":"Later today","start":"18:00","end":"19:00","allDay":false,"location":"Home"}],
        "2026-12-13": [{"title":"Team lunch","start":"12:30","end":"13:30","allDay":false,"location":"Cafe"}],
        "not-a-date": [{"title":"Bad key","start":null,"end":null,"allDay":true,"location":""}]
      }}"#;

    #[test]
    fn cleaning_skips_bad_keys_and_entries() {
        let c = cache(
            r#"{"eventsByDay":{
              "2026-12-12":[
                {"title":"","start":null,"end":null,"allDay":true,"location":""},
                {"title":"Kept","id":42,"start":"9am","end":"25:00","allDay":"yes","location":123},
                "junk", 42],
              "2026-13-01":[{"title":"Bad month","start":null,"end":null,"allDay":true,"location":""}]
            }}"#,
        );
        assert_eq!(c.total(), 1);
        let ev = &c.events_by_day["2026-12-12"][0];
        assert_eq!(ev.title, "Kept");
        assert_eq!(ev.start, None);
        assert_eq!(ev.end, None);
        assert!(!ev.all_day);
        assert_eq!(ev.location, "");
        assert_eq!(ev.id.as_deref(), Some("42"));
    }

    #[test]
    fn valid_time_bounds() {
        assert_eq!(valid_time_minutes("00:00"), Some(0));
        assert_eq!(valid_time_minutes("23:59"), Some(1439));
        assert_eq!(valid_time_minutes("24:00"), None);
        assert_eq!(valid_time_minutes("12:60"), None);
        assert_eq!(valid_time_minutes("9:00"), None);
        assert_eq!(valid_time_minutes("09:0"), None);
    }

    #[test]
    fn next_counts_ongoing_and_allday() {
        let c = cache(FIXTURE);
        // 12:00 on the 12th: "Morning past" has ended; all-day (startMin 0)
        // and the ongoing 09:00 event remain. All-day wins on startMin.
        let nxt = next_event(&c.events_by_day, &now_at("2026-12-12T12:00")).unwrap();
        assert_eq!(nxt.title, "All day today");
        assert_eq!(nxt.date, "2026-12-12");
    }

    #[test]
    fn next_skips_ended_today_and_picks_tomorrow() {
        let c = cache(
            r#"{"eventsByDay":{
              "2026-12-12":[{"title":"Done","start":"09:00","end":"10:00","allDay":false,"location":""}],
              "2026-12-13":[{"title":"Tomorrow","start":"12:30","end":null,"allDay":false,"location":""}]
            }}"#,
        );
        let nxt = next_event(&c.events_by_day, &now_at("2026-12-12T12:00")).unwrap();
        assert_eq!(nxt.title, "Tomorrow");
    }

    #[test]
    fn next_ongoing_when_no_allday() {
        let c = cache(
            r#"{"eventsByDay":{
              "2026-12-12":[{"title":"Ongoing","start":"09:00","end":"13:00","allDay":false,"location":""}],
              "2026-12-13":[{"title":"Tomorrow","start":"08:00","end":null,"allDay":false,"location":""}]
            }}"#,
        );
        let nxt = next_event(&c.events_by_day, &now_at("2026-12-12T12:00")).unwrap();
        assert_eq!(nxt.title, "Ongoing");
    }

    #[test]
    fn upcoming_filters_past_today_but_keeps_allday() {
        let c = cache(FIXTURE);
        let up = upcoming(&c.events_by_day, &now_at("2026-12-12T12:00"), 2);
        let titles: Vec<&str> = up.iter().map(|o| o.title.as_str()).collect();
        // "Ongoing thing" started 09:00 (< now), so the list filter drops it
        // even though it has not ended — matching Model.js
        // famcalIsPastTimedToday. It still counts for `next`.
        assert_eq!(titles, vec!["All day today", "Later today", "Team lunch"]);
        // days=1 stops at today.
        let one = upcoming(&c.events_by_day, &now_at("2026-12-12T12:00"), 1);
        assert!(one.iter().all(|o| o.date == "2026-12-12"));
        assert_eq!(
            upcoming(&c.events_by_day, &now_at("2026-12-12T12:00"), 0).len(),
            0
        );
    }

    #[test]
    fn between_inclusive_and_search() {
        let c = cache(FIXTURE);
        let d = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        let btw = between(&c.events_by_day, d("2026-12-12"), d("2026-12-12"));
        assert_eq!(btw.len(), 4);
        let found = search(&c.events_by_day, "CAFE", None, None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].title, "Team lunch");
        let found = search(
            &c.events_by_day,
            "tea",
            Some(d("2026-12-13")),
            Some(d("2026-12-13")),
        );
        assert_eq!(found.len(), 1);
        let found = search(
            &c.events_by_day,
            "tea",
            Some(d("2026-12-12")),
            Some(d("2026-12-12")),
        );
        assert_eq!(found.len(), 0);
    }

    fn entries_cache(json: &str) -> LoadedEntries {
        parse_entries_text(json, std::path::Path::new("lists.json")).unwrap()
    }

    #[test]
    fn entries_cleaning_and_kind_query() {
        let c = entries_cache(
            r#"{"version":1,"generatedAt":"2026-12-11T00:00:00+00:00","source":"famcal-api","count":3,
              "entriesByDay":{
                "2026-12-20":[
                  {"kind":"shopping","id":"5","title":"Groceries","start":null,"end":null,"allDay":true,
                   "items":[
                     {"id":"51","title":"Milk"},
                     {"title":"Eggs","time":"2026-12-20 09:00","status":1,
                      "children":[{"title":"Free range","status":0}]}]},
                  {"kind":"memo","title":"Note","start":null,"end":null,"allDay":true,"content":"call plumber"},
                  {"kind":"","title":"No kind","start":null,"end":null,"allDay":true},
                  {"kind":"task","title":"","start":null,"end":null,"allDay":true}],
                "bad-date":[{"kind":"task","title":"Bad","start":null,"end":null,"allDay":true}]
              }}"#,
        );
        assert_eq!(c.total(), 2);
        let shop = entries_of_kind(&c.entries_by_day, "shopping", None, None, "");
        assert_eq!(shop.len(), 1);
        assert_eq!(shop[0].items.len(), 2);
        assert_eq!(shop[0].items[0].done, None);
        assert_eq!(shop[0].items[1].done, Some(true));
        assert_eq!(shop[0].items[1].children[0].done, Some(false));
        let notes = entries_of_kind(&c.entries_by_day, "memo", None, None, "");
        assert_eq!(notes[0].content.as_deref(), Some("call plumber"));
        let d = NaiveDate::parse_from_str("2026-12-21", "%Y-%m-%d").unwrap();
        assert_eq!(
            entries_of_kind(&c.entries_by_day, "shopping", Some(d), None, "").len(),
            0
        );
        assert_eq!(
            entries_of_kind(&c.entries_by_day, "trip", None, None, "").len(),
            0
        );
        assert_eq!(
            entries_of_kind(&c.entries_by_day, "shopping", None, None, "milk").len(),
            1,
            "query matches item titles"
        );
        assert_eq!(
            entries_of_kind(&c.entries_by_day, "memo", None, None, "PLUMBER").len(),
            1,
            "query is case-insensitive over content"
        );
    }

    #[test]
    fn finders_match_id_title_and_substring() {
        let item = |id: &str, title: &str, status: i64, children: Vec<EntryItem>| EntryItem {
            id: Some(id.to_string()),
            title: title.to_string(),
            time: None,
            done: Some(status == 1),
            status: Some(status),
            priority: None,
            children,
        };
        let list = EntryData {
            kind: "shopping".to_string(),
            id: Some("list-1".to_string()),
            title: "Groceries".to_string(),
            start: None,
            end: None,
            all_day: true,
            content: None,
            status: Some(10),
            priority: None,
            items: vec![
                item("item-1", "Milk", 0, vec![]),
                item(
                    "item-2",
                    "Eggs",
                    1,
                    vec![item("item-3", "Free range dozen", 0, vec![])],
                ),
            ],
            comments: vec![],
        };
        let memo = EntryData {
            kind: "memo".to_string(),
            id: Some("memo-1".to_string()),
            title: "Plumber".to_string(),
            start: None,
            end: None,
            all_day: true,
            content: Some("Plumber\nAsk about boiler".to_string()),
            status: None,
            priority: None,
            items: vec![],
            comments: vec![],
        };
        let mut by_day: BTreeMap<String, Vec<EntryData>> = BTreeMap::new();
        by_day.insert("2026-12-14".to_string(), vec![list.clone(), memo]);

        assert_eq!(
            find_shopping_list(&by_day, "list-1")
                .unwrap()
                .1
                .id
                .as_deref(),
            Some("list-1")
        );
        assert_eq!(
            find_shopping_list(&by_day, "Groceries").unwrap().0,
            "2026-12-14"
        );
        assert!(find_shopping_list(&by_day, "groc").is_some());
        assert!(find_shopping_list(&by_day, "nope").is_none());

        assert_eq!(find_shopping_item(&list, "item-1").unwrap().title, "Milk");
        assert_eq!(
            find_shopping_item(&list, "Free range dozen")
                .unwrap()
                .id
                .as_deref(),
            Some("item-3"),
            "nested child items are found"
        );
        assert!(find_shopping_item(&list, "missing").is_none());

        assert_eq!(
            find_memo(&by_day, "memo-1").unwrap().1.id.as_deref(),
            Some("memo-1")
        );
        assert!(find_memo(&by_day, "Plumber").is_some());
        assert!(find_memo(&by_day, "boiler").is_some());
        assert!(find_memo(&by_day, "nope").is_none());
    }

    #[test]
    fn events_on_sorted_allday_first() {
        let c = cache(FIXTURE);
        let d = NaiveDate::parse_from_str("2026-12-12", "%Y-%m-%d").unwrap();
        let evs = events_on(&c.events_by_day, d);
        assert_eq!(evs[0].title, "All day today");
        assert_eq!(evs.len(), 4);
    }
}

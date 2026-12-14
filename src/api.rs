//! Unofficial client for FamCal's private portal API.
//!
//! Port of `famcal_api.py` from the Omarchy clock plugin (jamie.clock):
//! reverse-engineered from the portal.famcal.app web app. The portal
//! talks to `https://auth-famcal.polycents.com` with a Bearer token from
//! `POST /api/users/login`, then reads events from
//! `GET /api/sys/calendarsShow`. This is undocumented and may change
//! without notice; it is used read-only, with your own credentials.
//!
//! Credentials come from `$FAMCAL_EMAIL`/`$FAMCAL_PASSWORD`, then the
//! desktop keyring via `secret-tool` (service `famcal-omarchy`, entry
//! `famcal` — the same entry the Python sync uses), then the JSON file
//! `~/.config/famcal/credentials` (0600 fallback).

use crate::cache::{EntryData, EntryItem, Event, CONTENT_MAX, LOCATION_MAX, TITLE_MAX};
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveDateTime, TimeZone};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration as StdDuration;

pub const DEFAULT_BASE_URL: &str = "https://auth-famcal.polycents.com";
pub const MAX_BYTES: u64 = 10 * 1024 * 1024;
pub const MAX_TOTAL: usize = 5000;
const EVENT_GROUP_KEYS: [&str; 4] = ["event", "events", "birthday", "anniver"];
/// Non-event groups in `calendarsShow` (kind names as stored in lists.json).
pub const ENTRY_GROUP_KEYS: [&str; 5] = ["shopping", "task", "memo", "trip", "recipes"];
const TITLE_KEYS: [&str; 6] = [
    "dataTitle",
    "title",
    "evTitle",
    "eventTitle",
    "name",
    "fc_dataTitle",
];
const START_KEYS: [&str; 6] = [
    "evStartTime",
    "start",
    "startTime",
    "evStart",
    "fc_startTime",
    "beginTime",
];
const END_KEYS: [&str; 5] = ["evEndTime", "end", "endTime", "evEnd", "fc_endTime"];
const LOCATION_KEYS: [&str; 5] = ["evLocation", "location", "address", "place", "evPlace"];

pub const SECRET_SERVICE: &str = "famcal-omarchy";
pub const SECRET_ENTRY: &str = "famcal";
const SECRET_LABEL: &str = "FamCal Omarchy calendar sync";

pub type ApiResult<T> = Result<T, String>;
pub type EventsByDay = BTreeMap<String, Vec<Event>>;
pub type EntriesByDay = BTreeMap<String, Vec<EntryData>>;
pub type CollectAllResult = ApiResult<(EventsByDay, usize, EntriesByDay, usize)>;

// ---- small helpers (ported) ----------------------------------------------

pub fn clean_msg(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(200)
        .collect()
}

fn sanitize(value: Option<&Value>, limit: usize) -> String {
    let s = match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    };
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}

fn scalar_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// First value for `key` found anywhere in a nested dict/list payload.
pub fn find_key<'a>(obj: &'a Value, key: &str) -> Option<&'a Value> {
    match obj {
        Value::Object(map) => {
            if let Some(v) = map.get(key) {
                return Some(v);
            }
            for v in map.values() {
                if let Some(found) = find_key(v, key) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(list) => {
            for v in list {
                if let Some(found) = find_key(v, key) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

/// Portal responses wrap as `{code: 200, data: {...}}`; unwrap once/twice.
fn unwrap_payload(mut cur: &Value) -> &Value {
    for _ in 0..2 {
        if let Some(obj) = cur.as_object() {
            if obj.contains_key("data") && (obj.contains_key("code") || obj.contains_key("sign")) {
                cur = &obj["data"];
                continue;
            }
        }
        break;
    }
    cur
}

fn truthy_flag(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Some(Value::String(s)) => {
            matches!(s.trim().to_lowercase().as_str(), "true" | "1" | "yes")
        }
        Some(_) => true,
        None => false,
    }
}

fn is_hidden(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => !*b,
        Some(Value::Number(n)) => n.as_f64() == Some(0.0),
        Some(Value::String(s)) => matches!(s.trim().to_lowercase().as_str(), "false" | "0" | "no"),
        Some(_) => false,
    }
}

fn first_value<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    for k in keys {
        if let Some(v) = obj.get(*k) {
            match v {
                Value::Null => continue,
                Value::String(s) if s.is_empty() => continue,
                _ => return Some(v),
            }
        }
    }
    None
}

fn tz_header_value() -> String {
    let offset = Local::now().offset().local_minus_utc();
    let hours = (offset as f64).abs() / 3600.0;
    if hours.fract() == 0.0 {
        format!("{}", hours as i64)
    } else {
        let r = (hours * 100.0).round() / 100.0;
        format!("{r}")
    }
}

fn naive_to_local(naive: NaiveDateTime) -> DateTime<Local> {
    // DST gap: LocalResult::None — walk forward to the first valid time.
    let mut probe = naive;
    for _ in 0..=180 {
        match Local.from_local_datetime(&probe) {
            chrono::LocalResult::Single(d) => return d,
            chrono::LocalResult::Ambiguous(d, _) => return d,
            chrono::LocalResult::None => probe += Duration::minutes(1),
        }
    }
    naive.and_utc().with_timezone(&Local)
}

/// Parse a FamCal datetime-ish value -> (aware datetime, is_date_only).
/// Handles "YYYY-MM-DD HH:mm:ss", ISO with Z/offset, plain dates, and
/// epoch seconds/milliseconds. Naive values are local wall time.
pub fn parse_flexible_dt(value: &Value) -> Option<(DateTime<Local>, bool)> {
    match value {
        Value::Number(n) => {
            let v = n.as_f64()?;
            if v > 10_000_000_000.0 {
                let dt = DateTime::from_timestamp_millis(v as i64)?;
                Some((dt.with_timezone(&Local), false))
            } else if v > 1_000_000_000.0 {
                let dt = DateTime::from_timestamp(v as i64, 0)?;
                Some((dt.with_timezone(&Local), false))
            } else {
                None
            }
        }
        Value::String(raw) => {
            let s = raw.trim();
            if s.is_empty() {
                return None;
            }
            if s.len() >= 10 && s.len() <= 13 && s.chars().all(|c| c.is_ascii_digit()) {
                if let Ok(n) = s.parse::<i64>() {
                    return parse_flexible_dt(&json!(n));
                }
            }
            if s.len() == 10 {
                if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
                    let naive = d.and_hms_opt(0, 0, 0)?;
                    return Some((naive_to_local(naive), true));
                }
            }
            let iso: String = if s.contains(' ') && !s.contains('T') {
                s.replacen(' ', "T", 1)
            } else {
                s.to_string()
            };
            let iso2: String = match iso.strip_suffix('Z') {
                Some(stripped) => format!("{stripped}+00:00"),
                None => iso.clone(),
            };
            let iso2 = iso2.as_str();
            if let Ok(dt) = DateTime::parse_from_rfc3339(iso2) {
                return Some((dt.with_timezone(&Local), false));
            }
            for fmt in [
                "%Y-%m-%dT%H:%M:%S%.f%:z",
                "%Y-%m-%dT%H:%M:%S%:z",
                "%Y-%m-%dT%H:%M%:z",
                "%Y-%m-%dT%H:%M:%S%z",
                "%Y-%m-%dT%H:%M:%S%.f%z",
                "%Y-%m-%dT%H:%M:%S%.f",
                "%Y-%m-%dT%H:%M:%S",
                "%Y-%m-%dT%H:%M",
            ] {
                if fmt.contains("%:z") || fmt.contains("%z") {
                    if let Ok(dt) = DateTime::parse_from_str(iso2, fmt) {
                        return Some((dt.with_timezone(&Local), false));
                    }
                } else if let Ok(naive) = NaiveDateTime::parse_from_str(iso2, fmt) {
                    return Some((naive_to_local(naive), false));
                }
            }
            None
        }
        _ => None,
    }
}

// ---- credentials -----------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Credentials {
    pub email: String,
    pub password: String,
}

/// Is the `secret-tool` executable on PATH?
pub fn secret_tool_found() -> bool {
    match std::env::var_os("PATH") {
        Some(paths) => std::env::split_paths(&paths).any(|d| d.join("secret-tool").is_file()),
        None => false,
    }
}

/// Does the desktop keyring hold our entry? (Value never surfaced.)
pub fn keyring_present() -> bool {
    Command::new("secret-tool")
        .args(["lookup", "service", SECRET_SERVICE, "entry", SECRET_ENTRY])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn load_from_secret_tool() -> Option<Credentials> {
    let out = Command::new("secret-tool")
        .args(["lookup", "service", SECRET_SERVICE, "entry", SECRET_ENTRY])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let data: Value = serde_json::from_str(text).ok()?;
    let obj = data.as_object()?;
    let email = obj
        .get("email")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let password = obj
        .get("password")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if email.is_empty() || password.is_empty() {
        return None;
    }
    Some(Credentials { email, password })
}

pub fn store_credentials_keyring(email: &str, password: &str) -> ApiResult<()> {
    let email = email.trim().to_lowercase();
    if email.is_empty() || password.is_empty() {
        return Err("email and password are required".to_string());
    }
    let payload = json!({"email": email, "password": password}).to_string();
    let mut child = Command::new("secret-tool")
        .args([
            "store",
            &format!("--label={SECRET_LABEL}"),
            "service",
            SECRET_SERVICE,
            "entry",
            SECRET_ENTRY,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("secret-tool failed: {e} (is libsecret installed?)"))?;
    use std::io::Write;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(payload.as_bytes());
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("secret-tool failed: {e}"))?;
    if !out.status.success() {
        let detail = clean_msg(&String::from_utf8_lossy(&out.stderr));
        let suffix = if detail.is_empty() {
            String::new()
        } else {
            format!(": {detail}")
        };
        return Err(format!(
            "secret-tool failed to store credentials (is the keyring unlocked?){suffix}"
        ));
    }
    Ok(())
}

/// (email, password) with precedence per-field: `$FAMCAL_EMAIL`/
/// `$FAMCAL_PASSWORD`, then the desktop keyring, then the JSON
/// credentials file at `path` (0600 fallback).
pub fn load_credentials(path: &Path) -> Option<Credentials> {
    let mut email = std::env::var("FAMCAL_EMAIL").unwrap_or_default();
    let mut password = std::env::var("FAMCAL_PASSWORD").unwrap_or_default();
    if email.is_empty() || password.is_empty() {
        if let Some(secret) = load_from_secret_tool() {
            if email.is_empty() {
                email = secret.email;
            }
            if password.is_empty() {
                password = secret.password;
            }
        }
    }
    if email.is_empty() || password.is_empty() {
        if let Ok(text) = std::fs::read_to_string(path) {
            let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
            if let Ok(data) = serde_json::from_str::<Value>(text) {
                if let Some(obj) = data.as_object() {
                    if email.is_empty() {
                        email = obj
                            .get("email")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                    }
                    if password.is_empty() {
                        password = obj
                            .get("password")
                            .or_else(|| obj.get("sharedPassword"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                    }
                }
            }
        }
    }
    let email = email.trim().to_lowercase();
    if email.is_empty() || password.is_empty() {
        None
    } else {
        Some(Credentials { email, password })
    }
}

// ---- event normalization (ported) -----------------------------------------

pub fn normalize_occurrence(entry: &Value, detail: Option<&Value>) -> Option<Event> {
    let entry_obj = entry.as_object()?;
    let mut merged: Map<String, Value> = Map::new();
    if let Some(d) = detail.and_then(|v| v.as_object()) {
        for (k, v) in d {
            merged.insert(k.clone(), v.clone());
        }
    }
    for (k, v) in entry_obj {
        merged.insert(k.clone(), v.clone());
    }
    if is_hidden(merged.get("isShow")) {
        return None;
    }
    let title = {
        let t = sanitize(first_value(&merged, &TITLE_KEYS), TITLE_MAX);
        if t.is_empty() {
            "(untitled)".to_string()
        } else {
            t
        }
    };
    let all_day_flag = truthy_flag(merged.get("evRepeatIsAllDay"));
    let start_parsed = first_value(&merged, &START_KEYS).and_then(parse_flexible_dt);
    let end_parsed = first_value(&merged, &END_KEYS).and_then(parse_flexible_dt);

    let (start_str, end_str, all_day) = if !all_day_flag {
        match &start_parsed {
            Some((dt, false)) => {
                let start = dt.format("%H:%M").to_string();
                let end = match &end_parsed {
                    Some((edt, false)) => Some(edt.format("%H:%M").to_string()),
                    _ => None,
                };
                (Some(start), end, false)
            }
            _ => (None, None, true),
        }
    } else {
        (None, None, true)
    };

    let content = merged
        .get("dataContent")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().chars().take(CONTENT_MAX).collect::<String>())
        .filter(|s| !s.is_empty());
    let reminders = merged
        .get("evAlarmsString")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().chars().take(64).collect::<String>())
        .filter(|s| !s.is_empty() && s != "0:0:0");
    // Photos: prefer the parallel _webUrl list (downloadable paths),
    // fall back to space-joined file keys in dataSpareField4.
    let photos: Vec<String> = match merged.get("dataSpareField4_webUrl") {
        Some(Value::Array(list)) => list
            .iter()
            .take(20)
            .filter_map(|v| v.as_str())
            .map(|s| s.trim().chars().take(300).collect::<String>())
            .filter(|s| !s.is_empty())
            .collect(),
        Some(Value::String(s)) if !s.trim().is_empty() => {
            vec![s.trim().chars().take(300).collect::<String>()]
        }
        _ => merged
            .get("dataSpareField4")
            .and_then(|v| v.as_str())
            .map(|s| {
                s.split_whitespace()
                    .take(20)
                    .map(|x| x.chars().take(300).collect::<String>())
                    .collect()
            })
            .unwrap_or_default(),
    };
    let birthday_alert = merged
        .get("birtydayAlert")
        .and_then(scalar_string)
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().chars().take(32).collect::<String>());
    let birthday_notify = merged
        .get("birthdayNotify")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().chars().take(300).collect::<String>())
        .filter(|s| !s.is_empty());
    Some(Event {
        title,
        start: start_str,
        end: end_str,
        all_day,
        location: sanitize(first_value(&merged, &LOCATION_KEYS), LOCATION_MAX),
        content,
        reminders,
        id: entry_id_of(&merged),
        photos,
        birthday_alert,
        birthday_notify,
        comments: crate::cache::clean_comments(merged.get("comments")),
    })
}

fn numeric_i64(value: Option<&Value>) -> Option<i64> {
    match value {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn entry_id_of(obj: &Map<String, Value>) -> Option<String> {
    obj.get("dataID")
        .and_then(scalar_string)
        .filter(|s| !s.is_empty())
}

fn item_time(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::Number(_)) => {
            parse_flexible_dt(value.unwrap()).map(|(dt, _)| dt.format("%Y-%m-%d %H:%M").to_string())
        }
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() || t == "0" {
                None
            } else {
                Some(t.chars().take(64).collect())
            }
        }
        _ => None,
    }
}

/// Build checklist items (shopping lists, task children). Group entries
/// carry `childData` stubs ({dataID, showTitle, showTime, childData});
/// details carry `child` full items. Mirror the web app: merge detail
/// under stub by dataID, recursively — plus include detail-only items
/// the web UI drops, so reads lose nothing.
fn build_items(
    stubs: &[Value],
    details: &[Value],
    depth: usize,
    budget: &mut usize,
) -> Vec<EntryItem> {
    if depth > 6 || *budget == 0 {
        return Vec::new();
    }
    let mut out: Vec<EntryItem> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut push_one = |primary: &Value, secondary: Option<&Value>, out: &mut Vec<EntryItem>| {
        if *budget == 0 {
            return;
        }
        let Some(pobj) = primary.as_object() else {
            return;
        };
        let mut merged: Map<String, Value> = Map::new();
        if let Some(sobj) = secondary.and_then(|v| v.as_object()) {
            for (k, v) in sobj {
                merged.insert(k.clone(), v.clone());
            }
        }
        for (k, v) in pobj {
            merged.insert(k.clone(), v.clone());
        }
        let title_keys = ["dataTitle", "showTitle", "title", "name"];
        let title = sanitize(first_value(&merged, &TITLE_KEYS_XL), TITLE_MAX)
            .if_empty_then(|| sanitize(first_value(&merged, &title_keys), TITLE_MAX));
        if title.is_empty() {
            return;
        }
        *budget -= 1;
        let status = numeric_i64(merged.get("tskStatus"));
        let child_stubs: Vec<Value> = merged
            .get("childData")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let child_details: Vec<Value> = merged
            .get("child")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let children = build_items(&child_stubs, &child_details, depth + 1, budget);
        out.push(EntryItem {
            id: entry_id_of(&merged),
            title,
            time: item_time(merged.get("showTime")),
            done: status.map(|s| s == 1),
            status,
            priority: numeric_i64(merged.get("tskPriorityIndex")).filter(|p| *p != 0),
            children,
        });
    };
    for stub in stubs {
        let stub_id = stub
            .as_object()
            .and_then(|o| o.get("dataID"))
            .and_then(scalar_string);
        let detail = stub_id.as_deref().and_then(|sid| {
            details.iter().find(|d| {
                d.as_object()
                    .and_then(|o| o.get("dataID"))
                    .and_then(scalar_string)
                    .as_deref()
                    == Some(sid)
            })
        });
        if let Some(sid) = &stub_id {
            seen_ids.insert(sid.clone());
        }
        push_one(stub, detail, &mut out);
    }
    for det in details {
        let det_id = det
            .as_object()
            .and_then(|o| o.get("dataID"))
            .and_then(scalar_string);
        if let Some(did) = &det_id {
            if seen_ids.contains(did) {
                continue;
            }
            seen_ids.insert(did.clone());
        }
        push_one(det, None, &mut out);
    }
    out
}

trait IfEmptyThen {
    fn if_empty_then(self, alt: impl FnOnce() -> String) -> String;
}
impl IfEmptyThen for String {
    fn if_empty_then(self, alt: impl FnOnce() -> String) -> String {
        if self.is_empty() {
            alt()
        } else {
            self
        }
    }
}

const TITLE_KEYS_XL: [&str; 7] = [
    "dataTitle",
    "title",
    "showTitle",
    "evTitle",
    "eventTitle",
    "name",
    "fc_dataTitle",
];

/// One non-event `calendarsShow` occurrence -> cache entry, or None to
/// skip. Same merge/hidden rules as events; title falls back to the
/// first line of `dataContent` (memos have no title field).
pub fn normalize_entry(kind: &str, entry: &Value, detail: Option<&Value>) -> Option<EntryData> {
    let entry_obj = entry.as_object()?;
    let mut merged: Map<String, Value> = Map::new();
    if let Some(d) = detail.and_then(|v| v.as_object()) {
        for (k, v) in d {
            merged.insert(k.clone(), v.clone());
        }
    }
    for (k, v) in entry_obj {
        merged.insert(k.clone(), v.clone());
    }
    if is_hidden(merged.get("isShow")) {
        return None;
    }
    let content = merged
        .get("dataContent")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().chars().take(CONTENT_MAX).collect::<String>())
        .filter(|s| !s.is_empty());
    let title = sanitize(first_value(&merged, &TITLE_KEYS_XL), TITLE_MAX).if_empty_then(|| {
        content
            .as_deref()
            .map(|c| sanitize(Some(&json!(c.lines().next().unwrap_or(""))), TITLE_MAX))
            .unwrap_or_default()
    });
    let title = if title.is_empty() {
        "(untitled)".to_string()
    } else {
        title
    };
    let all_day_flag = truthy_flag(merged.get("evRepeatIsAllDay"));
    let start_parsed = first_value(&merged, &START_KEYS).and_then(parse_flexible_dt);
    let end_parsed = first_value(&merged, &END_KEYS).and_then(parse_flexible_dt);
    let (start_str, end_str, all_day) = if !all_day_flag {
        match &start_parsed {
            Some((dt, false)) => {
                let start = dt.format("%H:%M").to_string();
                let end = match &end_parsed {
                    Some((edt, false)) => Some(edt.format("%H:%M").to_string()),
                    _ => None,
                };
                (Some(start), end, false)
            }
            _ => (None, None, true),
        }
    } else {
        (None, None, true)
    };
    let child_stubs: Vec<Value> = merged
        .get("childData")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let child_details: Vec<Value> = merged
        .get("child")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut budget: usize = 500;
    let items = build_items(&child_stubs, &child_details, 0, &mut budget);
    Some(EntryData {
        kind: kind.to_string(),
        id: entry_id_of(&merged),
        title,
        start: start_str,
        end: end_str,
        all_day,
        content,
        status: numeric_i64(merged.get("tskStatus")),
        priority: numeric_i64(merged.get("tskPriorityIndex")).filter(|p| *p != 0),
        items,
        comments: crate::cache::clean_comments(merged.get("comments")),
    })
}

/// `(startTime, endTime)` YYYY-MM-DD params per month, week-padded like
/// the portal (Sunday-start weeks around the month).
pub fn month_chunks(start_date: NaiveDate, end_date: NaiveDate) -> Vec<(String, String)> {
    let mut chunks = Vec::new();
    let (mut year, mut month) = (start_date.year(), start_date.month());
    while (year, month) <= (end_date.year(), end_date.month()) {
        let month_start = NaiveDate::from_ymd_opt(year, month, 1).unwrap();
        let (ny, nm) = if month == 12 {
            (year + 1, 1)
        } else {
            (year, month + 1)
        };
        let next_month = NaiveDate::from_ymd_opt(ny, nm, 1).unwrap();
        let month_end = next_month - Duration::days(1);
        let days_since_sunday = |d: NaiveDate| d.weekday().num_days_from_sunday() as i64;
        let pad_start = days_since_sunday(month_start);
        let pad_end = 6 - days_since_sunday(month_end);
        chunks.push((
            (month_start - Duration::days(pad_start))
                .format("%Y-%m-%d")
                .to_string(),
            (month_end + Duration::days(pad_end))
                .format("%Y-%m-%d")
                .to_string(),
        ));
        year = ny;
        month = nm;
    }
    chunks
}

#[allow(clippy::too_many_arguments)]
fn handle_occurrence(
    date_key: &str,
    entry: &Value,
    detail_by_id: &HashMap<String, Value>,
    window_start: NaiveDate,
    window_end: NaiveDate,
    seen: &mut HashSet<(String, String, String, Option<String>)>,
    collected: &mut Vec<(NaiveDate, u8, String, String, Event)>,
) {
    let Some(date) = crate::cache::valid_date_key(date_key) else {
        return;
    };
    if date < window_start || date > window_end {
        return;
    }
    let entry_id = entry
        .as_object()
        .and_then(|o| o.get("dataID"))
        .and_then(scalar_string)
        .unwrap_or_default();
    let detail = detail_by_id.get(&entry_id);
    let Some(public) = normalize_occurrence(entry, detail) else {
        return;
    };
    let dedupe = (
        date_key.to_string(),
        entry_id,
        public.title.clone(),
        public.start.clone(),
    );
    if !seen.insert(dedupe) {
        return;
    }
    let rank = if public.all_day { 0 } else { 1 };
    collected.push((
        date,
        rank,
        public.start.clone().unwrap_or_default(),
        public.title.to_lowercase(),
        public,
    ));
}

fn is_recipes_entry(entry: &Value, detail: Option<&Value>) -> bool {
    let has = |v: Option<&Value>| {
        v.and_then(|x| x.as_object())
            .and_then(|o| o.get("eventType"))
            .and_then(|t| t.as_str())
            == Some("recipes")
    };
    has(Some(entry)) || has(detail)
}

#[allow(clippy::too_many_arguments)]
fn handle_entry_occurrence(
    date_key: &str,
    kind: &str,
    entry: &Value,
    detail_by_id: &HashMap<String, Value>,
    window_start: NaiveDate,
    window_end: NaiveDate,
    seen: &mut HashSet<(String, String, String, String)>,
    collected: &mut Vec<(NaiveDate, String, String, EntryData)>,
) {
    let Some(date) = crate::cache::valid_date_key(date_key) else {
        return;
    };
    if date < window_start || date > window_end {
        return;
    }
    let entry_id = entry
        .as_object()
        .and_then(|o| o.get("dataID"))
        .and_then(scalar_string)
        .unwrap_or_default();
    let detail = detail_by_id.get(&entry_id);
    let Some(public) = normalize_entry(kind, entry, detail) else {
        return;
    };
    let dedupe = (
        date_key.to_string(),
        kind.to_string(),
        entry_id,
        public.title.to_lowercase(),
    );
    if !seen.insert(dedupe) {
        return;
    }
    collected.push((date, kind.to_string(), public.title.to_lowercase(), public));
}

/// Fold `calendarsShow` payloads (one per month chunk) into events and
/// non-event entries (shopping/task/memo/trip/recipes) by day.
/// `show_fn(start, end)` fetches one chunk — injectable for tests.
/// Recipes arrive inside the `events` group with `eventType="recipes"`
/// (as the web app renders them) and are routed to entries.
pub fn collect_all<F>(
    mut show_fn: F,
    today: NaiveDate,
    days_back: i64,
    days_forward: i64,
    toggles: &crate::config::GroupToggles,
) -> CollectAllResult
where
    F: FnMut(&str, &str) -> ApiResult<Value>,
{
    let window_start = today - Duration::days(days_back);
    let window_end = today + Duration::days(days_forward);

    let mut collected: Vec<(NaiveDate, u8, String, String, Event)> = Vec::new();
    let mut seen: HashSet<(String, String, String, Option<String>)> = HashSet::new();
    let mut collected_entries: Vec<(NaiveDate, String, String, EntryData)> = Vec::new();
    let mut seen_entries: HashSet<(String, String, String, String)> = HashSet::new();

    for (start_time, end_time) in month_chunks(window_start, window_end) {
        let payload = show_fn(&start_time, &end_time)?;
        let data = unwrap_payload(&payload).clone();
        let show = find_key(&data, "calendarsShow").cloned();
        let detail_list = find_key(&data, "dataDetail").cloned();
        let mut detail_by_id: HashMap<String, Value> = HashMap::new();
        if let Some(Value::Array(list)) = &detail_list {
            for item in list {
                if let Some(obj) = item.as_object() {
                    if let Some(id) = obj.get("dataID").and_then(scalar_string) {
                        detail_by_id.insert(id, item.clone());
                    }
                }
            }
        }

        match &show {
            Some(Value::Object(show_map)) => {
                for (date_key, groups) in show_map {
                    let Some(groups) = groups.as_object() else {
                        continue;
                    };
                    for key in EVENT_GROUP_KEYS {
                        if let Some(Value::Array(entries)) = groups.get(key) {
                            for entry in entries {
                                let eid = entry
                                    .as_object()
                                    .and_then(|o| o.get("dataID"))
                                    .and_then(scalar_string)
                                    .unwrap_or_default();
                                let detail = detail_by_id.get(&eid);
                                let is_birthday_kind = key == "birthday" || key == "anniver";
                                if is_recipes_entry(entry, detail) {
                                    if toggles.recipes {
                                        handle_entry_occurrence(
                                            date_key,
                                            "recipes",
                                            entry,
                                            &detail_by_id,
                                            window_start,
                                            window_end,
                                            &mut seen_entries,
                                            &mut collected_entries,
                                        );
                                    }
                                } else if is_birthday_kind {
                                    if toggles.birthdays {
                                        handle_occurrence(
                                            date_key,
                                            entry,
                                            &detail_by_id,
                                            window_start,
                                            window_end,
                                            &mut seen,
                                            &mut collected,
                                        );
                                    }
                                } else if toggles.events {
                                    handle_occurrence(
                                        date_key,
                                        entry,
                                        &detail_by_id,
                                        window_start,
                                        window_end,
                                        &mut seen,
                                        &mut collected,
                                    );
                                }
                            }
                        }
                    }
                    for key in ENTRY_GROUP_KEYS {
                        if !toggles.enabled_for_entry_kind(key) {
                            continue;
                        }
                        if let Some(Value::Array(entries)) = groups.get(key) {
                            for entry in entries {
                                handle_entry_occurrence(
                                    date_key,
                                    key,
                                    entry,
                                    &detail_by_id,
                                    window_start,
                                    window_end,
                                    &mut seen_entries,
                                    &mut collected_entries,
                                );
                            }
                        }
                    }
                }
            }
            _ => {
                // Fallback shape: no per-day groups, flat detail list only.
                if let Some(Value::Array(list)) = &detail_list {
                    for entry in list {
                        let Some(obj) = entry.as_object() else {
                            continue;
                        };
                        let parsed = first_value(obj, &START_KEYS)
                            .and_then(parse_flexible_dt)
                            .or_else(|| obj.get("fc_startTime").and_then(parse_flexible_dt));
                        let Some((dt, _)) = parsed else {
                            continue;
                        };
                        let dk = dt.format("%Y-%m-%d").to_string();
                        let show_type = obj
                            .get("dataShowType")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if ENTRY_GROUP_KEYS.contains(&show_type) || is_recipes_entry(entry, None) {
                            let kind = if show_type.is_empty() {
                                "recipes"
                            } else {
                                show_type
                            };
                            if toggles.enabled_for_entry_kind(kind) {
                                handle_entry_occurrence(
                                    &dk,
                                    kind,
                                    entry,
                                    &detail_by_id,
                                    window_start,
                                    window_end,
                                    &mut seen_entries,
                                    &mut collected_entries,
                                );
                            }
                        } else if show_type == "birthday" || show_type == "anniver" {
                            if toggles.birthdays {
                                handle_occurrence(
                                    &dk,
                                    entry,
                                    &detail_by_id,
                                    window_start,
                                    window_end,
                                    &mut seen,
                                    &mut collected,
                                );
                            }
                        } else if toggles.events {
                            handle_occurrence(
                                &dk,
                                entry,
                                &detail_by_id,
                                window_start,
                                window_end,
                                &mut seen,
                                &mut collected,
                            );
                        }
                    }
                }
            }
        }
        if collected.len() >= MAX_TOTAL && collected_entries.len() >= MAX_TOTAL {
            break;
        }
    }

    collected.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(a.1.cmp(&b.1))
            .then(a.2.cmp(&b.2))
            .then(a.3.cmp(&b.3))
    });
    let mut by_day: BTreeMap<String, Vec<Event>> = BTreeMap::new();
    for (date, _, _, _, public) in collected.into_iter().take(MAX_TOTAL) {
        by_day
            .entry(date.format("%Y-%m-%d").to_string())
            .or_default()
            .push(public);
    }
    let total: usize = by_day.values().map(|v| v.len()).sum();

    collected_entries.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut entries_by_day: BTreeMap<String, Vec<EntryData>> = BTreeMap::new();
    for (date, _, _, public) in collected_entries.into_iter().take(MAX_TOTAL) {
        entries_by_day
            .entry(date.format("%Y-%m-%d").to_string())
            .or_default()
            .push(public);
    }
    let entries_total: usize = entries_by_day.values().map(|v| v.len()).sum();
    Ok((by_day, total, entries_by_day, entries_total))
}

// ---- writes (create/edit/delete events) -------------------------------------
//
// Payload shape reverse-engineered from the portal web app's Add-Event
// form (portal.famcal.app calendar bundle): times are epoch
// milliseconds, recurrence is an RRULE string, reminders are negative
// `d:h:m` offsets, members are space-joined emails, and visibility
// rides in `dataSpareField2` ("1" = private). Edit/delete call sites
// aren't in the web bundle; edit = create payload + `dataID` +
// `editType: "allEvents"` (the only accepted value found by probing;
// other spellings/numbers are rejected with "editType is error"),
// delete = `{dataID, deleteType: "allEvents"}` (same probing story).
// Verified live against a sacrificial test
// event created, edited, and deleted via this client.

#[derive(Debug, Clone)]
pub struct EventWrite {
    pub title: String,
    pub content: String,
    pub all_day: bool,
    pub start_ms: i64,
    pub end_ms: i64,
    pub alarms: String,
    pub notify_members: String,
    pub who_members: String,
    pub private: bool,
    pub file_keys: String,
    pub color: String,
    pub repeat: String,
}

pub fn build_event_payload(w: &EventWrite) -> Value {
    json!({
        "dataTitle": w.title,
        "dataContent": w.content,
        "evRepeatIsAllDay": w.all_day,
        "evStartTime": w.start_ms,
        "evEndTime": w.end_ms,
        "evAlarmsString": w.alarms,
        "evNotifyMembers": w.notify_members,
        "evWhoMembers": w.who_members,
        "dataSpareField2": if w.private { "1" } else { "0" },
        "dataSpareField4": w.file_keys,
        "evShowColor": w.color,
        "evRepeat": w.repeat,
    })
}

/// Edit payload: create payload + `dataID` + the server-required
/// `editType: "allEvents"` (edits the whole event/series).
pub fn build_edit_payload(w: &EventWrite, data_id: &Value) -> Value {
    let mut p = build_event_payload(w);
    if let Some(obj) = p.as_object_mut() {
        obj.insert("dataID".to_string(), data_id.clone());
        obj.insert("editType".to_string(), json!("allEvents"));
    }
    p
}

/// Portal write responses carry `sign`; anything but `"1"` is a
/// failure with the server's (sanitized) message.
fn check_sign(resp: &Value, path: &str) -> ApiResult<()> {
    if let Some(sign) = find_key(resp, "sign") {
        if scalar_string(sign).as_deref() != Some("1") {
            let msg = ["msg", "message", "error"]
                .iter()
                .find_map(|k| find_key(resp, k).and_then(scalar_string))
                .map(|m| clean_msg(&m))
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| "request failed".to_string());
            return Err(format!("FamCal {path} failed: {msg}"));
        }
    }
    Ok(())
}

/// Delete payload: `{dataID, deleteType: "allEvents"}` — the server
/// rejects a bare `{dataID}` with "deleteType is error" (verified live).
pub fn build_delete_payload(data_id: &Value) -> Value {
    json!({"dataID": data_id, "deleteType": "allEvents"})
}

/// Shopping lists are unified records (`dataType: 0`, `dataShowType:
/// "shopping"`, `tskIsList: 1`) written through the same generic
/// create/edit/delete endpoints as events; field defaults/types mirror
/// the live records returned by calendarsShow. Items are child records
/// (`tskIsList: 0`, `tskForeignID` = the list's dataID,
/// `tskStatus` 0/1 = unchecked/checked).
pub fn build_shopping_list_payload(title: &str) -> Value {
    json!({
        "dataTitle": title,
        "dataType": 0,
        "dataShowType": "shopping",
        "dataHasDeleted": 0,
        "evRepeatCount": 0,
        "evRepeatIsAllDay": 0,
        "groupSortNumber": 0,
        "tskHaveAlert": 0,
        "tskIsList": 1,
        "tskIsProject": 0,
        "tskIsRepeat": 0,
        "tskListSortNumber": 0,
        "tskPriorityIndex": 0,
        "tskProjectSortType": 0,
        "tskRepeatCycle": 1,
        "tskRepeatType": 0,
        "tskShowCompleted": 1,
        "tskStatus": 10,
        "child": [],
    })
}

pub fn build_shopping_item_payload(list_id: &Value, title: &str) -> Value {
    json!({
        "dataTitle": title,
        "dataType": 0,
        "dataShowType": "shopping",
        "dataHasDeleted": false,
        "tskForeignID": list_id,
        "tskIsList": false,
        "tskListSortNumber": 0,
        "tskPriorityIndex": 0,
        "tskProjectSortType": 0,
        "tskStatus": 0,
        "child": [],
    })
}

/// Memo create payload (`dataType: 1`): body text in `dataContent`,
/// `dataDate` is the YYYY-MM-DD day the memo belongs to.
pub fn build_memo_payload(content: &str, date: &str) -> Value {
    json!({
        "dataType": 1,
        "dataShowType": "memo",
        "dataContent": content,
        "dataDate": date,
        "comments": [],
    })
}

/// Item check/uncheck edit: start from the item's full live record (so
/// untouched fields survive the edit), flip `tskStatus`, and add the
/// server-required `editType: "allEvents"`.
pub fn build_item_status_edit(detail: &Value, data_id: &Value, done: bool) -> Value {
    let status = if done { 1 } else { 0 };
    if let Some(obj) = detail.as_object() {
        let mut out = obj.clone();
        out.insert("tskStatus".to_string(), json!(status));
        out.insert("editType".to_string(), json!("allEvents"));
        if !out.contains_key("dataID") {
            out.insert("dataID".to_string(), data_id.clone());
        }
        return Value::Object(out);
    }
    json!({"dataID": data_id, "editType": "allEvents", "tskStatus": status})
}

/// Find a record by dataID anywhere in a calendarsShow payload
/// (top-level dataDetail records and nested child items included).
pub fn find_record_by_id(value: &Value, data_id: &str) -> Option<Value> {
    if let Some(obj) = value.as_object() {
        if obj.get("dataID").and_then(scalar_string).as_deref() == Some(data_id) {
            return Some(value.clone());
        }
        for v in obj.values() {
            if let Some(found) = find_record_by_id(v, data_id) {
                return Some(found);
            }
        }
    } else if let Some(items) = value.as_array() {
        for item in items {
            if let Some(found) = find_record_by_id(item, data_id) {
                return Some(found);
            }
        }
    }
    None
}

/// Bundle recurrence builder: `RRULE:FREQ=X;INTERVAL=1[;UNTIL=ms][;COUNT=n]`.
pub fn build_rrule(freq: &str, until_ms: Option<i64>, count: Option<u32>) -> ApiResult<String> {
    let f = freq.trim().to_uppercase();
    if f.is_empty() {
        return Ok(String::new());
    }
    if !matches!(f.as_str(), "DAILY" | "WEEKLY" | "MONTHLY" | "YEARLY") {
        return Err(format!(
            "invalid repeat frequency {freq:?} (expected daily, weekly, monthly, or yearly)"
        ));
    }
    let mut s = format!("RRULE:FREQ={f};INTERVAL=1");
    if let Some(u) = until_ms {
        s += &format!(";UNTIL={u}");
    }
    if let Some(c) = count {
        s += &format!(";COUNT={c}");
    }
    Ok(s)
}

fn encode_one_reminder(s: &str) -> String {
    let t = s.trim();
    for (suffix, scale) in [('w', 7i64), ('d', 1), ('h', 0), ('m', 0)] {
        if let Some(num) = t.strip_suffix(suffix) {
            if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
                if let Ok(n) = num.parse::<i64>() {
                    return match suffix {
                        'w' | 'd' => format!("-{}:0:0", n * scale),
                        'h' => format!("0:-{n}:0"),
                        _ => format!("0:0:-{n}"),
                    };
                }
            }
        }
    }
    t.to_string()
}

/// Reminder durations (`30m`, `12h`, `1d`, `2w`) -> the portal's
/// negative `d:h:m` offset string; empty list -> `0:0:0` (bundle default).
pub fn encode_reminders(durations: &[String]) -> String {
    if durations.is_empty() {
        return "0:0:0".to_string();
    }
    durations
        .iter()
        .map(|d| encode_one_reminder(d))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn resolve_color(color: Option<&str>) -> String {
    match color {
        None | Some("") | Some("joint Color") | Some("joint") => "ColorForJointEvents".to_string(),
        Some(c) => c.to_string(),
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Member {
    pub name: String,
    pub email: String,
}

/// Resolve `--who`/`--notify` tokens (emails pass through; names match
/// family members case-insensitively) to space-joinable email lists.
pub fn resolve_member_tokens(tokens: &[String], members: &[Member]) -> ApiResult<Vec<String>> {
    let mut out = Vec::new();
    for tok in tokens {
        for part in tok.split(',') {
            let p = part.trim();
            if p.is_empty() {
                continue;
            }
            if p.contains('@') {
                out.push(p.to_string());
                continue;
            }
            match members.iter().find(|m| m.name.eq_ignore_ascii_case(p)) {
                Some(m) => out.push(m.email.clone()),
                None => {
                    return Err(format!(
                        "unknown member {p:?} (known: {})",
                        members
                            .iter()
                            .map(|m| m.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                }
            }
        }
    }
    Ok(out)
}

/// A live-located event occurrence: its server ID (original JSON value),
/// day, and detail-under-entry merged fields.
#[derive(Debug, Clone)]
pub struct LocatedEvent {
    pub data_id: Value,
    pub date: String,
    pub merged: Map<String, Value>,
}

// ---- HTTP client ------------------------------------------------------------

pub struct FamCalClient {
    base_url: String,
    email: String,
    password: String,
    token: Option<String>,
    http: reqwest::blocking::Client,
}

/// Retry classification for one HTTP attempt. The portal has no
/// structured rate-limit code (always HTTP 200 + `sign`/`msg`, no
/// `Retry-After` observed), so limits are detected by message text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetryKind {
    Never,
    GetOnly,
    Always,
}

struct ReqFailure {
    message: String,
    kind: RetryKind,
    retry_after: Option<StdDuration>,
}

/// Exponential backoff (500ms doubling + <250ms jitter), honouring a
/// `Retry-After` hint capped at 60s.
pub(crate) fn retry_delay(attempt: u32, retry_after: Option<StdDuration>) -> StdDuration {
    if let Some(d) = retry_after {
        return d.min(StdDuration::from_secs(60));
    }
    let base_ms = 500u64 << (attempt.saturating_sub(1).min(5));
    let jitter_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.subsec_nanos() % 250) as u64)
        .unwrap_or(0);
    StdDuration::from_millis(base_ms + jitter_ms)
}

fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<StdDuration> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(StdDuration::from_secs)
}

/// Business-limit signal in a parsed response: `sign="0"` with a
/// limit message (the only limit channel this API exposes).
pub(crate) fn is_limit_sign(v: &Value) -> bool {
    if find_key(v, "sign").and_then(scalar_string).as_deref() != Some("0") {
        return false;
    }
    ["msg", "message", "error"].iter().any(|k| {
        find_key(v, k)
            .and_then(scalar_string)
            .map(|m| m.to_lowercase().contains("limit"))
            .unwrap_or(false)
    })
}

impl FamCalClient {
    pub fn new(base_url: &str, email: &str, password: &str) -> ApiResult<Self> {
        let http = reqwest::blocking::Client::builder()
            .timeout(StdDuration::from_secs(20))
            .build()
            .map_err(|e| format!("failed to build HTTP client: {e}"))?;
        Ok(FamCalClient {
            base_url: base_url.trim_end_matches('/').to_string(),
            email: email.trim().to_lowercase(),
            password: password.to_string(),
            token: None,
            http,
        })
    }

    fn headers(&self, auth: bool) -> reqwest::header::HeaderMap {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert("platform", "web".parse().unwrap());
        h.insert(
            "tz",
            tz_header_value()
                .parse()
                .unwrap_or_else(|_| "0".parse().unwrap()),
        );
        h.insert("Accept", "application/json".parse().unwrap());
        if auth {
            if let Some(t) = &self.token {
                if let Ok(v) = format!("Bearer {t}").parse() {
                    h.insert("Authorization", v);
                }
            }
        }
        h
    }

    fn request_once(
        &self,
        method: reqwest::Method,
        url: &str,
        params: Option<&[(&str, &str)]>,
        body: Option<Value>,
        auth: bool,
    ) -> Result<Value, ReqFailure> {
        let mut req = self.http.request(method, url).headers(self.headers(auth));
        if let Some(params) = params {
            req = req.query(params);
        }
        if let Some(b) = body {
            let text = serde_json::to_string(&b).unwrap_or_else(|_| "{}".to_string());
            req = req.body(text).header("Content-Type", "application/json");
        }
        let mut resp = req.send().map_err(|e| {
            let kind = if e.is_connect() {
                RetryKind::Always
            } else if e.is_timeout() {
                RetryKind::GetOnly
            } else {
                RetryKind::Never
            };
            ReqFailure {
                message: format!("network error calling FamCal API: {e}"),
                kind,
                retry_after: None,
            }
        })?;
        let status = resp.status();
        let retry_after = parse_retry_after(resp.headers());
        if !status.is_success() {
            let mut buf = Vec::new();
            let _ = resp.by_ref().take(MAX_BYTES + 1).read_to_end(&mut buf);
            let text = String::from_utf8_lossy(&buf);
            let msg = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}'))
                .ok()
                .and_then(|v| {
                    ["msg", "message", "error"]
                        .iter()
                        .find_map(|k| find_key(&v, k).and_then(scalar_string))
                })
                .map(|m| clean_msg(&m))
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| clean_msg(&text));
            let kind = if status.as_u16() == 429 {
                RetryKind::Always
            } else if status.is_server_error() {
                RetryKind::GetOnly
            } else {
                RetryKind::Never
            };
            return Err(ReqFailure {
                message: format!(
                    "HTTP {} from FamCal API{}",
                    status.as_u16(),
                    if msg.is_empty() {
                        String::new()
                    } else {
                        format!(": {msg}")
                    }
                ),
                kind,
                retry_after,
            });
        }
        let mut buf = Vec::new();
        resp.by_ref()
            .take(MAX_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|e| ReqFailure {
                message: format!("network error calling FamCal API: {e}"),
                kind: RetryKind::GetOnly,
                retry_after: None,
            })?;
        if buf.len() as u64 > MAX_BYTES {
            return Err(ReqFailure {
                message: "FamCal API response exceeds size limit".to_string(),
                kind: RetryKind::Never,
                retry_after: None,
            });
        }
        if buf.iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(json!({}));
        }
        if buf.starts_with(&[0xEF, 0xBB, 0xBF]) {
            buf.drain(..3);
        }
        serde_json::from_slice(&buf).map_err(|_| ReqFailure {
            message: "FamCal API returned a non-JSON response".to_string(),
            kind: RetryKind::Never,
            retry_after: None,
        })
    }

    /// JSON request with bounded retries: GETs retry transient
    /// failures and limit-signalled responses; writes retry only
    /// connect errors and HTTP 429 (explicit non-execution), never
    /// other failures that might have been processed server-side.
    fn request_json(
        &self,
        method: reqwest::Method,
        url: &str,
        params: Option<&[(&str, &str)]>,
        body: Option<Value>,
        auth: bool,
    ) -> ApiResult<Value> {
        let is_get = method == reqwest::Method::GET;
        let max_attempts: u32 = if is_get { 4 } else { 3 };
        let mut attempt: u32 = 0;
        loop {
            attempt += 1;
            match self.request_once(method.clone(), url, params, body.clone(), auth) {
                Ok(v) => {
                    if is_get && attempt < max_attempts && is_limit_sign(&v) {
                        std::thread::sleep(retry_delay(attempt, None));
                        continue;
                    }
                    return Ok(v);
                }
                Err(f) => {
                    let retryable = attempt < max_attempts
                        && (f.kind == RetryKind::Always
                            || (f.kind == RetryKind::GetOnly && is_get));
                    if retryable {
                        std::thread::sleep(retry_delay(attempt, f.retry_after));
                        continue;
                    }
                    return Err(if attempt > 1 {
                        format!("{} (after {attempt} attempts)", f.message)
                    } else {
                        f.message
                    });
                }
            }
        }
    }

    pub fn login(&mut self) -> ApiResult<String> {
        if self.email.is_empty() || self.password.is_empty() {
            return Err("no FamCal credentials configured".to_string());
        }
        // Login must not carry a (stale) Authorization header.
        let payload = self.request_json(
            reqwest::Method::POST,
            &format!("{}/api/users/login", self.base_url),
            None,
            Some(json!({"email": self.email, "password": self.password, "platform": "web"})),
            false,
        )?;
        if let Some(sign) = find_key(&payload, "sign") {
            if scalar_string(sign).as_deref() != Some("1") {
                let msg = ["msg", "message", "error"]
                    .iter()
                    .find_map(|k| find_key(&payload, k).and_then(scalar_string))
                    .map(|m| clean_msg(&m))
                    .filter(|m| !m.is_empty())
                    .unwrap_or_else(|| "login failed".to_string());
                return Err(format!("FamCal login failed: {msg}"));
            }
        }
        let token = find_key(&payload, "token")
            .and_then(scalar_string)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                "FamCal login returned no token (response shape may have changed)".to_string()
            })?;
        self.token = Some(token.clone());
        Ok(token)
    }

    pub fn calendars_show(&mut self, start31: &str, end_time: &str) -> ApiResult<Value> {
        if self.token.is_none() {
            self.login()?;
        }
        self.request_json(
            reqwest::Method::GET,
            &format!("{}/api/sys/calendarsShow", self.base_url),
            Some(&[
                ("dateRange", "month"),
                ("startTime", start31),
                ("endTime", end_time),
            ]),
            None,
            true,
        )
    }

    /// Fetch one record's full live detail (top-level or nested child
    /// item) via the calendarsShow chunk covering `date`.
    pub fn fetch_record_detail(
        &mut self,
        date: NaiveDate,
        data_id: &str,
    ) -> ApiResult<Option<Value>> {
        for (start, end) in month_chunks(date, date) {
            let resp = self.calendars_show(&start, &end)?;
            let data = unwrap_payload(&resp);
            if let Some(found) = find_record_by_id(data, data_id) {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    fn ensured_login(&mut self) -> ApiResult<()> {
        if self.token.is_none() {
            self.login()?;
        }
        Ok(())
    }

    fn write_request(&mut self, path: &str, payload: &Value) -> ApiResult<Value> {
        self.ensured_login()?;
        let resp = self.request_json(
            reqwest::Method::POST,
            &format!("{}{path}", self.base_url),
            None,
            Some(payload.clone()),
            true,
        )?;
        check_sign(&resp, path)?;
        Ok(unwrap_payload(&resp).clone())
    }

    pub fn create_event(&mut self, payload: &Value) -> ApiResult<Value> {
        self.write_request("/api/sys/createEvent", payload)
    }

    pub fn edit_event(&mut self, payload: &Value) -> ApiResult<Value> {
        self.write_request("/api/sys/editEvent", payload)
    }

    pub fn delete_event(&mut self, data_id: &Value) -> ApiResult<Value> {
        let payload = build_delete_payload(data_id);
        self.write_request("/api/sys/deleteEvent", &payload)
    }

    /// Upload a photo via multipart `fileUpload` (the web app's field
    /// name), returning its server file key for `dataSpareField4`.
    pub fn upload_photo(&mut self, path: &Path) -> ApiResult<String> {
        self.ensured_login()?;
        let bytes = std::fs::read(path)
            .map_err(|e| format!("cannot read photo {}: {e}", path.display()))?;
        if bytes.len() > 10 * 1024 * 1024 {
            return Err(format!("photo {} exceeds the 10 MiB limit", path.display()));
        }
        let file_name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "photo".to_string());
        let mime = match path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase()
            .as_str()
        {
            "jpg" | "jpeg" => "image/jpeg",
            "png" => "image/png",
            "gif" => "image/gif",
            "webp" => "image/webp",
            _ => "application/octet-stream",
        };
        let part = reqwest::blocking::multipart::Part::bytes(bytes)
            .file_name(file_name)
            .mime_str(mime)
            .map_err(|e| format!("bad photo mime type: {e}"))?;
        let form = reqwest::blocking::multipart::Form::new().part("fileUpload", part);
        let mut resp = self
            .http
            .post(format!("{}/api/sys/uploadFile", self.base_url))
            .headers(self.headers(true))
            .multipart(form)
            .send()
            .map_err(|e| format!("network error calling FamCal API: {e}"))?;
        let status = resp.status();
        let mut buf = Vec::new();
        use std::io::Read as _;
        let _ = resp.by_ref().take(MAX_BYTES + 1).read_to_end(&mut buf);
        if !status.is_success() {
            return Err(format!(
                "HTTP {} from FamCal API (uploadFile)",
                status.as_u16()
            ));
        }
        if buf.starts_with(&[0xEF, 0xBB, 0xBF]) {
            buf.drain(..3);
        }
        let parsed: Value = serde_json::from_slice(&buf)
            .map_err(|_| "FamCal API returned a non-JSON response".to_string())?;
        check_sign(&parsed, "/api/sys/uploadFile")?;
        find_key(&parsed, "fileKey")
            .and_then(scalar_string)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "upload returned no fileKey".to_string())
    }

    pub fn list_members(&mut self) -> ApiResult<Vec<Member>> {
        self.ensured_login()?;
        let resp = self.request_json(
            reqwest::Method::GET,
            &format!("{}/api/users/getAllUser", self.base_url),
            None,
            None,
            true,
        )?;
        let data = unwrap_payload(&resp);
        let users = find_key(data, "users")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut out = Vec::new();
        for u in users {
            let Some(obj) = u.as_object() else { continue };
            let email = obj.values().find_map(|v| match v {
                Value::String(s) if s.contains('@') => Some(s.clone()),
                _ => None,
            });
            let name = ["memberName", "nickName", "name", "showName", "userName"]
                .iter()
                .find_map(|k| obj.get(*k).and_then(|v| v.as_str()))
                .or_else(|| {
                    obj.iter().find_map(|(k, v)| {
                        if k.to_lowercase().contains("name") {
                            match v {
                                Value::String(s) if !s.contains('@') => Some(s.as_str()),
                                _ => None,
                            }
                        } else {
                            None
                        }
                    })
                });
            if let (Some(email), Some(name)) = (email, name) {
                out.push(Member {
                    name: name.to_string(),
                    email,
                });
            }
        }
        Ok(out)
    }

    /// Candidate image paths (S3 keys) from `basicInfo`: the user's
    /// possible avatar/group-photo slots (`userSpareField{1,2}_webUrl`).
    /// Returned verbatim; classification happens at store time.
    pub fn image_urls(&mut self) -> ApiResult<Vec<String>> {
        self.ensured_login()?;
        let resp = self.request_json(
            reqwest::Method::GET,
            &format!("{}/api/users/basicInfo", self.base_url),
            None,
            None,
            true,
        )?;
        let data = unwrap_payload(&resp);
        let mut out: Vec<String> = Vec::new();
        for key in ["userSpareField1_webUrl", "userSpareField2_webUrl"] {
            if let Some(s) = find_key(data, key).and_then(scalar_string) {
                if !s.trim().is_empty() && !out.contains(&s) {
                    out.push(s);
                }
            }
        }
        Ok(out)
    }

    /// Download an image by portal path (relative S3 key or absolute
    /// URL). No auth header is sent to the storage host. Capped at 20 MiB.
    pub fn fetch_image_bytes(&self, key_or_url: &str) -> ApiResult<Vec<u8>> {
        let url = if key_or_url.starts_with("http") {
            key_or_url.to_string()
        } else {
            format!(
                "https://familycalendar.s3.us-east-1.amazonaws.com/{}",
                key_or_url.trim_start_matches('/')
            )
        };
        use std::io::Read as _;
        let mut attempt: u32 = 0;
        loop {
            attempt += 1;
            let mut resp = match self.http.get(&url).send() {
                Ok(r) => r,
                Err(e) => {
                    let retryable = attempt < 3 && (e.is_connect() || e.is_timeout());
                    if retryable {
                        std::thread::sleep(retry_delay(attempt, None));
                        continue;
                    }
                    return Err(format!(
                        "network error downloading image{}: {e}",
                        if attempt > 1 {
                            format!(" (after {attempt} attempts)")
                        } else {
                            String::new()
                        }
                    ));
                }
            };
            let status = resp.status();
            if !status.is_success() {
                let retryable = attempt < 3 && (status.as_u16() == 429 || status.is_server_error());
                if retryable {
                    let ra = parse_retry_after(resp.headers());
                    std::thread::sleep(retry_delay(attempt, ra));
                    continue;
                }
                return Err(format!("HTTP {} downloading image", status.as_u16()));
            }
            let mut buf = Vec::new();
            match resp
                .by_ref()
                .take(20 * 1024 * 1024 + 1)
                .read_to_end(&mut buf)
            {
                Ok(_) => {
                    if buf.len() > 20 * 1024 * 1024 {
                        return Err("image exceeds the 20 MiB limit".to_string());
                    }
                    return Ok(buf);
                }
                Err(e) => {
                    if attempt < 3 {
                        std::thread::sleep(retry_delay(attempt, None));
                        continue;
                    }
                    return Err(format!("network error downloading image: {e}"));
                }
            }
        }
    }

    fn locate_in_payload(
        &self,
        payload: &Value,
        date: Option<NaiveDate>,
        wanted_id: Option<&str>,
        title_substr: Option<&str>,
    ) -> Vec<LocatedEvent> {
        let data = unwrap_payload(payload);
        let show = find_key(data, "calendarsShow").cloned();
        let detail_list = find_key(data, "dataDetail").cloned();
        let mut detail_by_id: HashMap<String, Value> = HashMap::new();
        if let Some(Value::Array(list)) = &detail_list {
            for item in list {
                if let Some(obj) = item.as_object() {
                    if let Some(id) = obj.get("dataID").and_then(scalar_string) {
                        detail_by_id.insert(id, item.clone());
                    }
                }
            }
        }
        let mut out = Vec::new();
        let Some(Value::Object(show_map)) = &show else {
            return out;
        };
        for (date_key, groups) in show_map {
            if let Some(want_date) = date {
                if crate::cache::valid_date_key(date_key) != Some(want_date) {
                    continue;
                }
            }
            let Some(groups) = groups.as_object() else {
                continue;
            };
            for key in EVENT_GROUP_KEYS.iter().chain(ENTRY_GROUP_KEYS.iter()) {
                let Some(Value::Array(entries)) = groups.get(*key) else {
                    continue;
                };
                for entry in entries {
                    let Some(eobj) = entry.as_object() else {
                        continue;
                    };
                    let Some(id_val) = eobj.get("dataID").cloned() else {
                        continue;
                    };
                    let id_str = scalar_string(&id_val).unwrap_or_default();
                    if let Some(w) = wanted_id {
                        if id_str != w {
                            continue;
                        }
                    }
                    let detail = detail_by_id.get(&id_str);
                    let mut merged: Map<String, Value> = Map::new();
                    if let Some(dobj) = detail.and_then(|v| v.as_object()) {
                        for (k, v) in dobj {
                            merged.insert(k.clone(), v.clone());
                        }
                    }
                    for (k, v) in eobj {
                        merged.insert(k.clone(), v.clone());
                    }
                    if let Some(sub) = title_substr {
                        let title = sanitize(first_value(&merged, &TITLE_KEYS_XL), TITLE_MAX)
                            .to_lowercase();
                        if !title.contains(&sub.to_lowercase()) {
                            continue;
                        }
                    }
                    out.push(LocatedEvent {
                        data_id: id_val,
                        date: date_key.clone(),
                        merged,
                    });
                }
            }
        }
        out
    }

    /// Live lookup of events on one day whose title contains `substr`.
    pub fn find_events(&mut self, date: NaiveDate, substr: &str) -> ApiResult<Vec<LocatedEvent>> {
        self.ensured_login()?;
        let (s, e) = month_chunks(date, date)
            .into_iter()
            .next()
            .unwrap_or_default();
        let payload = self.calendars_show(&s, &e)?;
        Ok(self.locate_in_payload(&payload, Some(date), None, Some(substr)))
    }

    /// Live lookup by server ID over the default sync window.
    pub fn find_by_id(&mut self, id: &str, today: NaiveDate) -> ApiResult<Option<LocatedEvent>> {
        self.ensured_login()?;
        let chunks = month_chunks(today - Duration::days(31), today + Duration::days(183));
        for (s, e) in chunks {
            let payload = self.calendars_show(&s, &e)?;
            let found = self.locate_in_payload(&payload, None, Some(id), None);
            if let Some(first) = found.into_iter().next() {
                return Ok(Some(first));
            }
        }
        Ok(None)
    }

    /// Fetch both events and non-event entries over the window,
    /// honouring the group toggles.
    pub fn fetch_all(
        &mut self,
        today: NaiveDate,
        days_back: i64,
        days_forward: i64,
        groups: &crate::config::GroupToggles,
    ) -> CollectAllResult {
        // Clone the bits the closure needs; login happens on first use.
        let mut client = FamCalClient {
            base_url: self.base_url.clone(),
            email: self.email.clone(),
            password: self.password.clone(),
            token: self.token.clone(),
            http: self.http.clone(),
        };
        let result = collect_all(
            |s, e| client.calendars_show(s, e),
            today,
            days_back,
            days_forward,
            groups,
        );
        self.token = client.token.clone();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn parse_date_only_and_naive() {
        let (dt, date_only) = parse_flexible_dt(&json!("2026-12-25")).unwrap();
        assert!(date_only);
        assert_eq!(dt.format("%Y-%m-%d %H:%M").to_string(), "2026-12-25 00:00");
        let (dt, _) = parse_flexible_dt(&json!("2026-12-11 09:30:00")).unwrap();
        assert_eq!(dt.format("%H:%M").to_string(), "09:30");
        let (dt, _) = parse_flexible_dt(&json!("2026-12-11T09:30")).unwrap();
        assert_eq!(dt.format("%H:%M").to_string(), "09:30");
        let (dt, _) = parse_flexible_dt(&json!("2026-12-11T09:30:00Z")).unwrap();
        assert_eq!(
            dt.format("%H:%M").to_string(),
            DateTime::parse_from_rfc3339("2026-12-11T09:30:00Z")
                .unwrap()
                .with_timezone(&Local)
                .format("%H:%M")
                .to_string()
        );
    }

    #[test]
    fn parse_epoch() {
        let (dt, _) = parse_flexible_dt(&json!(1733925000i64)).unwrap();
        assert!(dt.timestamp() == 1733925000);
        let (dt2, _) = parse_flexible_dt(&json!("1733925000000")).unwrap();
        assert!(dt2.timestamp() == 1733925000);
        assert!(parse_flexible_dt(&json!(42)).is_none());
        assert!(parse_flexible_dt(&json!("nonsense")).is_none());
    }

    #[test]
    fn normalize_timed_allday_hidden_and_merge() {
        let entry = json!({
            "dataID": 7, "dataTitle": "  Dentist   appointment ",
            "evStartTime": "2026-12-11 09:00:00", "evEndTime": "2026-12-11 10:00:00",
            "evLocation": "High   Street",
            "dataContent": "  bring card  ", "evAlarmsString": "0:0:-30"
        });
        let detail = json!({"dataTitle": "From detail", "evLocation": "Detail place"});
        let ev = normalize_occurrence(&entry, Some(&detail)).unwrap();
        assert_eq!(ev.title, "Dentist appointment"); // entry wins over detail
        assert_eq!(ev.start.as_deref(), Some("09:00"));
        assert_eq!(ev.end.as_deref(), Some("10:00"));
        assert!(!ev.all_day);
        assert_eq!(ev.location, "High Street");
        assert_eq!(ev.content.as_deref(), Some("bring card"));
        assert_eq!(ev.reminders.as_deref(), Some("0:0:-30"));

        // Date-only start forces all-day even without the flag.
        let entry = json!({"title": "Birthday", "evStartTime": "2026-12-25"});
        let ev = normalize_occurrence(&entry, None).unwrap();
        assert!(ev.all_day);
        assert_eq!(ev.start, None);

        // Explicit all-day flag wins over a timed start.
        let entry =
            json!({"title": "Trip", "evRepeatIsAllDay": 1, "evStartTime": "2026-12-25 08:00:00"});
        let ev = normalize_occurrence(&entry, None).unwrap();
        assert!(ev.all_day);
        assert_eq!(ev.start, None);

        // Hidden entries are skipped.
        assert!(normalize_occurrence(&json!({"title": "Secret", "isShow": false}), None).is_none());
        assert!(normalize_occurrence(&json!({"title": "Secret", "isShow": 0}), None).is_none());
    }

    #[test]
    fn month_chunks_week_padded_sunday_start() {
        // Dec 2026: Dec 1 2026 is a Tuesday -> pad_start 2 (Nov 29, Sunday).
        // Dec 31 2026 is a Thursday -> pad_end 2 (Jan 2 2027, Saturday).
        let chunks = month_chunks(d("2026-11-10"), d("2027-01-15"));
        // Verified against the Python implementation's _month_chunks.
        assert_eq!(chunks[0], ("2026-11-01".into(), "2026-12-05".into())); // Nov 1 2026 is Sunday
        assert_eq!(chunks[1], ("2026-11-29".into(), "2027-01-02".into()));
        assert_eq!(chunks[2], ("2026-12-27".into(), "2027-02-06".into()));
        assert_eq!(chunks.len(), 3);
    }

    #[test]
    fn collect_groups_dedupe_window_and_fallback() {
        let payload = json!({
            "code": 200,
            "data": {
                "calendarsShow": {
                    "2026-12-25": {
                        "birthday": [{"dataID": 1, "dataTitle": "Mum", "evStartTime": "2026-12-25"}],
                        "task": [{"dataID": 99, "dataTitle": "Ignored task", "evStartTime": "2026-12-25 09:00:00"}],
                        "event": [
                            {"dataID": 2, "dataTitle": "Lunch", "evStartTime": "2026-12-25 12:00:00", "evEndTime": "2026-12-25 13:00:00"},
                            {"dataID": 2, "dataTitle": "Lunch", "evStartTime": "2026-12-25 12:00:00", "evEndTime": "2026-12-25 13:00:00"}
                        ]
                    },
                    "2020-01-01": {
                        "event": [{"dataID": 3, "dataTitle": "Out of window", "evStartTime": "2020-01-01 09:00:00"}]
                    }
                },
                "dataDetail": []
            }
        });
        let mut calls = 0;
        let (by_day, total, entries, etotal) = collect_all(
            |_, _| {
                calls += 1;
                Ok(if calls == 1 {
                    payload.clone()
                } else {
                    json!({"code":200,"data":{"calendarsShow":{},"dataDetail":[]}})
                })
            },
            d("2026-12-12"),
            31,
            183,
            &crate::config::GroupToggles::default(),
        )
        .unwrap();
        assert_eq!(total, 2); // birthday + deduped lunch; task group not an event
        assert_eq!(etotal, 1); // the ignored-as-event task lands in entries
        assert_eq!(entries["2026-12-25"][0].kind, "task");
        assert_eq!(by_day["2026-12-25"][0].title, "Mum"); // all-day first
        assert_eq!(by_day["2026-12-25"][1].title, "Lunch");
        assert!(calls >= 1);

        // Flat fallback shape.
        let flat = json!({
            "code": 200,
            "data": {
                "dataDetail": [
                    {"dataID": 5, "dataTitle": "Flat", "evStartTime": "2026-12-20 09:00:00"}
                ]
            }
        });
        let (by_day, total, _, _) = collect_all(
            |_, _| Ok(flat.clone()),
            d("2026-12-12"),
            31,
            183,
            &crate::config::GroupToggles::default(),
        )
        .unwrap();
        assert_eq!(total, 1);
        assert_eq!(by_day["2026-12-20"][0].title, "Flat");
    }

    #[test]
    fn normalize_shopping_stubs_and_nesting() {
        let entry = json!({
            "dataID": 5, "showTitle": "Groceries",
            "childData": [
                {"dataID": 51, "showTitle": "Milk", "showTime": ""},
                {"dataID": 52, "showTitle": "Eggs", "showTime": 1733925000000i64,
                 "childData": [{"dataID": 53, "showTitle": "Free range", "showTime": ""}]}
            ]
        });
        let detail = json!({"dataShowType": "shopping", "tskIsList": 1, "tskStatus": 10});
        let e = normalize_entry("shopping", &entry, Some(&detail)).unwrap();
        assert_eq!(e.kind, "shopping");
        assert_eq!(e.id.as_deref(), Some("5"));
        assert_eq!(e.title, "Groceries");
        assert_eq!(e.status, Some(10));
        assert!(e.all_day);
        assert_eq!(e.items.len(), 2);
        assert_eq!(e.items[0].title, "Milk");
        assert_eq!(e.items[0].done, None);
        assert_eq!(e.items[0].time, None);
        assert!(e.items[1].time.is_some());
        assert_eq!(e.items[1].children[0].title, "Free range");
    }

    #[test]
    fn normalize_task_merges_detail_children() {
        let entry = json!({
            "dataID": 9,
            "childData": [{"dataID": 91, "showTitle": "Stub title", "showTime": ""}]
        });
        let detail = json!({
            "dataTitle": "Trip prep", "tskStatus": 0, "tskPriorityIndex": 2,
            "child": [
                {"dataID": 91, "dataTitle": "Book train", "tskStatus": 1},
                {"dataID": 92, "dataTitle": "Detail only", "tskStatus": 0}
            ]
        });
        let e = normalize_entry("task", &entry, Some(&detail)).unwrap();
        assert_eq!(e.title, "Trip prep");
        assert_eq!(e.status, Some(0));
        assert_eq!(e.priority, Some(2));
        assert_eq!(e.items.len(), 2);
        assert_eq!(e.items[0].title, "Book train"); // merged: detail title wins via stub merge order
        assert_eq!(e.items[0].done, Some(true));
        assert_eq!(e.items[1].title, "Detail only");
        assert_eq!(e.items[1].done, Some(false));
    }

    #[test]
    fn shopping_and_memo_payload_shapes() {
        let list = build_shopping_list_payload("Groceries");
        assert_eq!(list["dataTitle"], "Groceries");
        assert_eq!(list["dataType"], 0);
        assert_eq!(list["dataShowType"], "shopping");
        assert_eq!(list["tskIsList"], 1);
        assert_eq!(list["tskStatus"], 10);
        assert_eq!(list["child"], json!([]));

        let item = build_shopping_item_payload(&json!("list-1"), "Milk");
        assert_eq!(item["dataTitle"], "Milk");
        assert_eq!(item["tskForeignID"], "list-1");
        assert_eq!(item["tskIsList"], false);
        assert_eq!(item["tskStatus"], 0);

        let memo = build_memo_payload("Call the plumber", "2026-12-14");
        assert_eq!(memo["dataType"], 1);
        assert_eq!(memo["dataShowType"], "memo");
        assert_eq!(memo["dataContent"], "Call the plumber");
        assert_eq!(memo["dataDate"], "2026-12-14");
    }

    #[test]
    fn item_status_edit_preserves_fields_and_flips() {
        let detail = json!({
            "dataID": "item-1", "dataTitle": "Milk", "tskStatus": 0,
            "tskPriorityIndex": 2, "tskForeignID": "list-1", "custom": "keep"
        });
        let payload = build_item_status_edit(&detail, &json!("item-1"), true);
        assert_eq!(payload["tskStatus"], 1);
        assert_eq!(payload["editType"], "allEvents");
        assert_eq!(payload["tskPriorityIndex"], 2);
        assert_eq!(payload["custom"], "keep");
        assert_eq!(payload["dataID"], "item-1");
    }

    #[test]
    fn find_record_by_id_searches_children() {
        let payload = json!({
            "calendarsShow": {"2026-12-14": {"shopping": [{"dataID": "l1"}]}},
            "dataDetail": [{
                "dataID": "l1", "dataShowType": "shopping",
                "child": [{"dataID": "i1", "dataTitle": "Milk"}]
            }]
        });
        let found = find_record_by_id(&payload, "i1").unwrap();
        assert_eq!(found["dataTitle"], "Milk");
        assert!(find_record_by_id(&payload, "missing").is_none());
    }

    #[test]
    fn normalize_memo_title_from_content() {
        let entry = json!({"dataID": 3});
        let detail = json!({
            "dataShowType": "memo", "dataType": 1,
            "dataContent": "Call the plumber about the leak\nAsk about prices.", "comments": []
        });
        let e = normalize_entry("memo", &entry, Some(&detail)).unwrap();
        assert_eq!(e.kind, "memo");
        assert_eq!(e.title, "Call the plumber about the leak");
        assert!(e.content.unwrap().contains("Ask about prices."));
        assert!(e.all_day);
        assert_eq!(e.start, None);
    }

    #[test]
    fn collect_all_routes_recipes_and_other_kinds() {
        let payload = json!({
            "code": 200,
            "data": {
                "calendarsShow": {
                    "2026-12-20": {
                        "events": [
                            {"dataID": 1, "dataTitle": "Pasta", "eventType": "recipes",
                             "evStartTime": "2026-12-20 18:00:00", "evEndTime": "2026-12-20 19:00:00"},
                            {"dataID": 2, "dataTitle": "Normal", "evStartTime": "2026-12-20 09:00:00"}
                        ],
                        "shopping": [
                            {"dataID": 5, "showTitle": "Groceries",
                             "childData": [{"dataID": 51, "showTitle": "Milk", "showTime": ""}]}
                        ],
                        "memo": [{"dataID": 3}]
                    }
                },
                "dataDetail": [
                    {"dataID": 3, "dataShowType": "memo", "dataContent": "A note\nmore text"}
                ]
            }
        });
        let (events, total, entries, etotal) = collect_all(
            |_, _| Ok(payload.clone()),
            d("2026-12-12"),
            31,
            183,
            &crate::config::GroupToggles::default(),
        )
        .unwrap();
        assert_eq!(total, 1);
        assert_eq!(events["2026-12-20"][0].title, "Normal");
        assert_eq!(etotal, 3);
        let kinds: Vec<&str> = entries["2026-12-20"]
            .iter()
            .map(|e| e.kind.as_str())
            .collect();
        assert_eq!(kinds, vec!["memo", "recipes", "shopping"]);
        let shop = entries["2026-12-20"]
            .iter()
            .find(|e| e.kind == "shopping")
            .unwrap();
        assert_eq!(shop.items[0].title, "Milk");
    }

    #[test]
    fn build_rrule_and_reminders() {
        assert_eq!(build_rrule("", None, None).unwrap(), "");
        assert_eq!(
            build_rrule("weekly", None, Some(10)).unwrap(),
            "RRULE:FREQ=WEEKLY;INTERVAL=1;COUNT=10"
        );
        assert_eq!(
            build_rrule("Daily", Some(1790000000000), None).unwrap(),
            "RRULE:FREQ=DAILY;INTERVAL=1;UNTIL=1790000000000"
        );
        assert!(build_rrule("hourly", None, None).is_err());
        assert_eq!(encode_reminders(&[]), "0:0:0");
        assert_eq!(encode_reminders(&["30m".into()]), "0:0:-30");
        assert_eq!(
            encode_reminders(&["12h".into(), "1d".into(), "2w".into()]),
            "0:-12:0 -1:0:0 -14:0:0"
        );
        assert_eq!(encode_reminders(&["0:0:-5".into()]), "0:0:-5");
        assert_eq!(resolve_color(None), "ColorForJointEvents");
        assert_eq!(resolve_color(Some("joint Color")), "ColorForJointEvents");
        assert_eq!(resolve_color(Some("Jamie")), "Jamie");
    }

    #[test]
    fn build_payload_shape() {
        let w = EventWrite {
            title: "Dentist".into(),
            content: "bring card".into(),
            all_day: false,
            start_ms: 1790000000000,
            end_ms: 1790003600000,
            alarms: "0:0:-30".into(),
            notify_members: "a@x.test".into(),
            who_members: "a@x.test b@x.test".into(),
            private: true,
            file_keys: "k1 k2".into(),
            color: "ColorForJointEvents".into(),
            repeat: "RRULE:FREQ=WEEKLY;INTERVAL=1;COUNT=3".into(),
        };
        let p = build_event_payload(&w);
        assert_eq!(p["dataTitle"], json!("Dentist"));
        assert_eq!(p["dataContent"], json!("bring card"));
        assert_eq!(p["evRepeatIsAllDay"], json!(false));
        assert_eq!(p["evStartTime"], json!(1790000000000i64));
        assert_eq!(p["evEndTime"], json!(1790003600000i64));
        assert_eq!(p["evAlarmsString"], json!("0:0:-30"));
        assert_eq!(p["evNotifyMembers"], json!("a@x.test"));
        assert_eq!(p["evWhoMembers"], json!("a@x.test b@x.test"));
        assert_eq!(p["dataSpareField2"], json!("1"));
        assert_eq!(p["dataSpareField4"], json!("k1 k2"));
        assert_eq!(p["evShowColor"], json!("ColorForJointEvents"));
        assert_eq!(p["evRepeat"], json!("RRULE:FREQ=WEEKLY;INTERVAL=1;COUNT=3"));
        let ep = build_edit_payload(&w, &json!("abc-123"));
        assert_eq!(ep["dataID"], json!("abc-123"));
        assert_eq!(ep["editType"], json!("allEvents"));
        assert_eq!(ep["dataTitle"], json!("Dentist"));
        assert_eq!(
            build_delete_payload(&json!("abc-123")),
            json!({"dataID": "abc-123", "deleteType": "allEvents"})
        );
    }

    #[test]
    fn resolve_member_tokens_by_name_and_email() {
        let members = vec![
            Member {
                name: "Jamie".into(),
                email: "jamie@x.test".into(),
            },
            Member {
                name: "Alex".into(),
                email: "alex@x.test".into(),
            },
        ];
        let out = resolve_member_tokens(
            &[
                "alex".into(),
                "jamie@x.test".into(),
                "Jamie, alex@x.test".into(),
            ],
            &members,
        )
        .unwrap();
        assert_eq!(
            out,
            vec!["alex@x.test", "jamie@x.test", "jamie@x.test", "alex@x.test"]
        );
        assert!(resolve_member_tokens(&["Nobody".into()], &members).is_err());
    }

    #[test]
    fn collect_all_respects_group_toggles() {
        let payload = json!({
            "code": 200,
            "data": {
                "calendarsShow": {
                    "2026-12-20": {
                        "events": [
                            {"dataID": 2, "dataTitle": "Normal", "evStartTime": "2026-12-20 09:00:00"}
                        ],
                        "birthday": [
                            {"dataID": 1, "dataTitle": "Bday", "evStartTime": "2026-12-20"}
                        ],
                        "shopping": [
                            {"dataID": 5, "showTitle": "Groceries",
                             "childData": [{"dataID": 51, "showTitle": "Milk", "showTime": ""}]}
                        ],
                        "memo": [{"dataID": 3}]
                    }
                },
                "dataDetail": [
                    {"dataID": 3, "dataShowType": "memo", "dataContent": "A note"}
                ]
            }
        });
        let toggles = crate::config::GroupToggles {
            events: false,
            shopping: false,
            ..Default::default()
        };
        let (events, total, entries, etotal) = collect_all(
            |_, _| Ok(payload.clone()),
            d("2026-12-12"),
            31,
            183,
            &toggles,
        )
        .unwrap();
        assert_eq!(total, 1);
        assert_eq!(events["2026-12-20"][0].title, "Bday");
        assert_eq!(etotal, 1);
        assert_eq!(entries["2026-12-20"][0].kind, "memo");
    }

    #[test]
    fn retry_delay_backoff_and_retry_after_cap() {
        let d1 = retry_delay(1, None);
        assert!(d1 >= StdDuration::from_millis(500) && d1 < StdDuration::from_millis(750));
        let d2 = retry_delay(2, None);
        assert!(d2 >= StdDuration::from_millis(1000) && d2 < StdDuration::from_millis(1250));
        assert_eq!(
            retry_delay(1, Some(StdDuration::from_secs(5))),
            StdDuration::from_secs(5)
        );
        assert_eq!(
            retry_delay(1, Some(StdDuration::from_secs(600))),
            StdDuration::from_secs(60),
            "Retry-After is capped at 60s"
        );
    }

    #[test]
    fn limit_sign_detection() {
        assert!(is_limit_sign(
            &json!({"data": {"sign": "0", "msg": "eventID is exceed the limit"}})
        ));
        assert!(is_limit_sign(
            &json!({"code": 200, "data": {"sign": 0, "message": "Rate Limit exceeded"}})
        ));
        assert!(!is_limit_sign(&json!({"data": {"sign": "1", "msg": "ok"}})));
        assert!(!is_limit_sign(
            &json!({"data": {"sign": "0", "msg": "editType is error"}})
        ));
        assert!(!is_limit_sign(&json!({"code": 200, "message": "ok"})));
    }

    #[test]
    fn clean_msg_collapses_and_truncates() {
        assert_eq!(clean_msg("  a\n b\t c  "), "a b c");
        assert_eq!(clean_msg(&"x".repeat(300)).chars().count(), 200);
    }
}

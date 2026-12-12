//! Pre-event notifications: port of the plugin's `famcal_notify.py`.
//!
//! Reads the events cache, finds timed events starting within the lead
//! window (default 30 minutes, today and tomorrow), and sends one
//! desktop notification per event (clicking opens the FamCal web
//! calendar). Dedupe state lives in `notify-state.json` next to the
//! cache (same file/format as the Python version, so existing state
//! carries over). All-day events are not notified.

use crate::cache::{load_cache, valid_time_minutes, Event};
use chrono::{DateTime, Duration, Local, NaiveDate, TimeZone};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration as StdDuration, Instant};

pub const PORTAL_URL: &str = "https://portal.famcal.app/calendar";
pub const LEAD_MINUTES: i64 = 30;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DueEvent {
    pub date: String,
    pub title: String,
    pub start: Option<String>,
    pub end: Option<String>,
    #[serde(rename = "allDay")]
    pub all_day: bool,
    pub location: String,
    #[serde(rename = "minutesUntil")]
    pub minutes_until: i64,
    #[serde(rename = "stateKey")]
    pub state_key: String,
    pub sent: bool,
}

fn local_at(date: NaiveDate, minutes: i32) -> DateTime<Local> {
    let naive = date
        .and_hms_opt((minutes / 60) as u32, (minutes % 60) as u32, 0)
        .unwrap_or_default();
    match Local.from_local_datetime(&naive) {
        chrono::LocalResult::Single(d) => d,
        chrono::LocalResult::Ambiguous(d, _) => d,
        chrono::LocalResult::None => naive.and_utc().with_timezone(&Local),
    }
}

/// Timed events starting within `[0, lead]` minutes from `now`
/// (checks today and tomorrow for shortly-after-midnight events).
pub fn due_events(
    by_day: &BTreeMap<String, Vec<Event>>,
    now: &DateTime<Local>,
    lead: i64,
) -> Vec<DueEvent> {
    let mut due = Vec::new();
    for offset in [0i64, 1] {
        let day = now.date_naive() + Duration::days(offset);
        let key = day.format("%Y-%m-%d").to_string();
        let Some(entries) = by_day.get(&key) else {
            continue;
        };
        for ev in entries {
            if ev.all_day {
                continue;
            }
            let Some(start_min) = ev.start.as_deref().and_then(valid_time_minutes) else {
                continue;
            };
            let start_dt = local_at(day, start_min);
            let delta_min = (start_dt.timestamp() - now.timestamp()) as f64 / 60.0;
            if delta_min < 0.0 || delta_min > lead as f64 {
                continue;
            }
            due.push(DueEvent {
                date: key.clone(),
                title: ev.title.clone(),
                start: ev.start.clone(),
                end: ev.end.clone(),
                all_day: false,
                location: ev.location.clone(),
                minutes_until: delta_min as i64,
                state_key: format!("{}T{}#{}", key, ev.start.as_deref().unwrap_or(""), ev.title),
                sent: false,
            });
        }
    }
    due.sort_by(|a, b| {
        a.minutes_until
            .cmp(&b.minutes_until)
            .then(a.title.cmp(&b.title))
    });
    due
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct NotifyState {
    notified: BTreeMap<String, String>,
}

/// Load dedupe state leniently (missing/corrupt -> empty, like Python).
pub fn load_state(path: &Path) -> NotifyState {
    let Ok(text) = std::fs::read_to_string(path) else {
        return NotifyState::default();
    };
    let Ok(data) = serde_json::from_str::<serde_json::Value>(&text) else {
        return NotifyState::default();
    };
    let mut notified = BTreeMap::new();
    if let Some(obj) = data.get("notified").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                notified.insert(k.clone(), s.to_string());
            }
        }
    }
    NotifyState { notified }
}

/// Drop notified keys older than 7 days. Returns True if changed.
pub fn prune_state(state: &mut NotifyState, now: &DateTime<Local>) -> bool {
    let cutoff = (now.date_naive() - Duration::days(7))
        .format("%Y-%m-%d")
        .to_string();
    let before = state.notified.len();
    state
        .notified
        .retain(|k, _| k.get(..10).unwrap_or(k) >= cutoff.as_str());
    state.notified.len() != before
}

pub fn save_state(path: &Path, state: &NotifyState) -> Result<(), String> {
    #[derive(Serialize)]
    struct File<'a> {
        notified: &'a BTreeMap<String, String>,
    }
    let text = serde_json::to_string_pretty(&File {
        notified: &state.notified,
    })
    .map_err(|e| format!("failed to serialize notify state: {e}"))?
        + "\n";
    crate::sync::write_atomic(&text, path)
}

/// A body whose first character is `-` (e.g. a dash-leading event
/// title) could be misparsed as a flag by the notify tool; a single
/// leading space (invisible in practice) prevents that.
fn guard_dash_arg(s: &str) -> String {
    if s.starts_with('-') {
        format!(" {s}")
    } else {
        s.to_string()
    }
}

fn send_notification(headline: &str, body: &str) -> Result<bool, String> {
    let safe_body = guard_dash_arg(body);
    let mut child = Command::new("omarchy-notification-send")
        .args([
            "--app-name",
            "FamCal",
            headline,
            safe_body.as_str(),
            "--exec",
            "xdg-open",
            PORTAL_URL,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{e}"))?;
    let deadline = Instant::now() + StdDuration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status.success()),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("omarchy-notification-send timed out after 10s".to_string());
                }
                std::thread::sleep(StdDuration::from_millis(50));
            }
            Err(e) => return Err(format!("{e}")),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct NotifyOutcome {
    pub no_cache: bool,
    pub sent: usize,
    pub failed: usize,
    pub save_failed: bool,
    pub dry_run: bool,
    pub due: Vec<DueEvent>,
}

/// Run one notify check. Sends are skipped for events already in the
/// dedupe state; `dry_run` reports would-send events without sending
/// or writing state.
pub fn run(
    cache_path: &Path,
    state_path: &Path,
    lead: i64,
    dry_run: bool,
) -> Result<NotifyOutcome, String> {
    let loaded = match load_cache(&cache_path.to_path_buf()) {
        Ok(l) => l,
        Err(_) => {
            return Ok(NotifyOutcome {
                no_cache: true,
                dry_run,
                ..Default::default()
            })
        }
    };
    let now = Local::now();
    let mut state = load_state(state_path);
    let mut changed = prune_state(&mut state, &now);
    let mut outcome = NotifyOutcome {
        dry_run,
        ..Default::default()
    };
    for mut ev in due_events(&loaded.events_by_day, &now, lead) {
        if state.notified.contains_key(&ev.state_key) {
            continue;
        }
        if dry_run {
            outcome.due.push(ev);
            continue;
        }
        let mut body = format!(
            "{} starts at {} (in {}m)",
            ev.title,
            ev.start.as_deref().unwrap_or(""),
            ev.minutes_until
        );
        if !ev.location.is_empty() {
            body += &format!("\n{}", ev.location);
        }
        match send_notification("FamCal", &body) {
            Ok(true) => {
                ev.sent = true;
                let stamp = now.format("%Y-%m-%dT%H:%M:%S%:z").to_string();
                state.notified.insert(ev.state_key.clone(), stamp);
                changed = true;
                outcome.sent += 1;
                outcome.due.push(ev);
            }
            Ok(false) => {
                outcome.failed += 1;
                outcome.due.push(ev);
            }
            Err(e) => {
                eprintln!("famcal-notify: WARNING sending notification failed: {e}");
                outcome.failed += 1;
                outcome.due.push(ev);
            }
        }
    }
    if changed && !dry_run {
        if let Err(e) = save_state(state_path, &state) {
            eprintln!("famcal-notify: WARNING failed to save notify state: {e}");
            outcome.save_failed = true;
        }
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::parse_cache_text;
    use chrono::TimeZone;

    fn now_at(s: &str) -> DateTime<Local> {
        let naive = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M").unwrap();
        Local.from_local_datetime(&naive).single().unwrap()
    }

    fn by_day(json: &str) -> BTreeMap<String, Vec<Event>> {
        parse_cache_text(json, Path::new("events.json"))
            .unwrap()
            .events_by_day
    }

    // Mirrors tests/test_famcal_notify.py fixtures.
    const FIXTURE: &str = r#"{"eventsByDay":{
      "2026-12-11":[
        {"title":"Past","start":"11:59","end":"12:30","allDay":false,"location":""},
        {"title":"Due soon","start":"12:29","end":"13:00","allDay":false,"location":"Hall"},
        {"title":"Edge","start":"12:30","end":"13:00","allDay":false,"location":""},
        {"title":"Too late","start":"12:31","end":"13:00","allDay":false,"location":""},
        {"title":"All day","start":null,"end":null,"allDay":true,"location":""}],
      "2026-12-12":[
        {"title":"After midnight","start":"00:15","end":"01:00","allDay":false,"location":""}]
    }}"#;

    #[test]
    fn window_and_filters() {
        let due = due_events(&by_day(FIXTURE), &now_at("2026-12-11T12:00"), 30);
        let titles: Vec<&str> = due.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles, vec!["Due soon", "Edge"]);
        assert_eq!(due[0].minutes_until, 29);
        assert_eq!(due[1].minutes_until, 30);
        assert_eq!(due[0].state_key, "2026-12-11T12:29#Due soon");
    }

    #[test]
    fn after_midnight_catch() {
        let due = due_events(&by_day(FIXTURE), &now_at("2026-12-11T23:50"), 30);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].title, "After midnight");
        assert_eq!(due[0].minutes_until, 25);
    }

    #[test]
    fn dash_guard_prefixes_only_leading_dash() {
        assert_eq!(guard_dash_arg("-starts with dash"), " -starts with dash");
        assert_eq!(guard_dash_arg("normal title"), "normal title");
        assert_eq!(guard_dash_arg("-"), " -");
        assert_eq!(guard_dash_arg(""), "");
    }

    #[test]
    fn prune_drops_older_than_seven_days() {
        let mut state = NotifyState {
            notified: [
                ("2026-12-03T12:00#old".to_string(), "x".to_string()),
                ("2026-12-04T12:00#edge".to_string(), "x".to_string()),
                ("2026-12-11T12:00#new".to_string(), "x".to_string()),
            ]
            .into_iter()
            .collect(),
        };
        // now = Dec 11 -> cutoff Dec 4 (kept), Dec 3 dropped.
        assert!(prune_state(&mut state, &now_at("2026-12-11T12:00")));
        assert_eq!(state.notified.len(), 2);
        assert!(!prune_state(&mut state, &now_at("2026-12-11T12:00")));
    }
}

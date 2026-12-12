//! Minimal read-only HTTP API over the caches (`famcal serve`):
//! GET /today /next /upcoming /on /search /shopping /tasks /notes
//! /trips /recipes /status /feed.ics /health as JSON (or iCalendar).
//! Binds loopback by default; caches are re-read per request.

use crate::cache::{
    entries_of_kind, events_on, flatten, load_cache, load_entries, next_event,
    search as cache_search, upcoming, valid_date_key, LoadedCache, LoadedEntries,
};
use chrono::{DateTime, Local, NaiveDate, Utc};
use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;

fn pct_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_query(qs: &str) -> Vec<(String, String)> {
    qs.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (pct_decode(k), pct_decode(v)),
            None => (pct_decode(p), String::new()),
        })
        .collect()
}

fn query_get<'a>(query: &'a [(String, String)], key: &str) -> Option<&'a str> {
    query
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn parse_date_query(v: &str, today: NaiveDate) -> Option<NaiveDate> {
    match v.trim().to_lowercase().as_str() {
        "today" => Some(today),
        "tomorrow" => today.checked_add_signed(chrono::Duration::days(1)),
        _ => valid_date_key(v.trim()),
    }
}

fn json_ok(v: &Value) -> (u16, String, String) {
    (
        200,
        serde_json::to_string(v).unwrap_or_else(|_| "null".to_string()),
        "application/json".into(),
    )
}

fn json_err(status: u16, msg: &str) -> (u16, String, String) {
    (
        status,
        json!({"error": msg}).to_string(),
        "application/json".into(),
    )
}

/// Pure routing for tests: (status, body, content-type).
pub fn route(
    method: &str,
    path: &str,
    query: &[(String, String)],
    events: &LoadedCache,
    entries: &LoadedEntries,
    now: &DateTime<Local>,
) -> (u16, String, String) {
    if method != "GET" {
        return json_err(405, "method not allowed (GET only)");
    }
    let today = now.date_naive();
    let by_day = &events.events_by_day;
    match path {
        "/health" => json_ok(&json!({"ok": true})),
        "/today" => json_ok(&serde_json::to_value(events_on(by_day, today)).unwrap_or(Value::Null)),
        "/next" => json_ok(&serde_json::to_value(next_event(by_day, now)).unwrap_or(Value::Null)),
        "/upcoming" => {
            let days_raw = query_get(query, "days").unwrap_or("7");
            match days_raw.parse::<u32>() {
                Ok(0) | Err(_) => json_err(400, "invalid days (expected integer >= 1)"),
                Ok(days) => {
                    let occs = upcoming(by_day, now, i64::from(days));
                    json_ok(&serde_json::to_value(occs).unwrap_or(Value::Null))
                }
            }
        }
        "/on" => {
            let Some(raw) = query_get(query, "date") else {
                return json_err(
                    400,
                    "missing date parameter (?date=YYYY-MM-DD|today|tomorrow)",
                );
            };
            match parse_date_query(raw, today) {
                Some(d) => {
                    json_ok(&serde_json::to_value(events_on(by_day, d)).unwrap_or(Value::Null))
                }
                None => json_err(400, &format!("invalid date {raw:?}")),
            }
        }
        "/search" => {
            let Some(q) = query_get(query, "q") else {
                return json_err(400, "missing q parameter (?q=text)");
            };
            let from = query_get(query, "from").and_then(|v| parse_date_query(v, today));
            let to = query_get(query, "to").and_then(|v| parse_date_query(v, today));
            if (query_get(query, "from").is_some() && from.is_none())
                || (query_get(query, "to").is_some() && to.is_none())
            {
                return json_err(400, "invalid from/to date");
            }
            let occs = cache_search(by_day, q, from, to);
            json_ok(&serde_json::to_value(occs).unwrap_or(Value::Null))
        }
        "/shopping" | "/tasks" | "/notes" | "/trips" | "/recipes" => {
            let kind = match path {
                "/shopping" => "shopping",
                "/tasks" => "task",
                "/notes" => "memo",
                "/trips" => "trip",
                _ => "recipes",
            };
            let from_raw = query_get(query, "from");
            let to_raw = query_get(query, "to");
            let from = from_raw.and_then(|v| parse_date_query(v, today));
            let to = to_raw.and_then(|v| parse_date_query(v, today));
            if (from_raw.is_some() && from.is_none()) || (to_raw.is_some() && to.is_none()) {
                return json_err(400, "invalid from/to date");
            }
            let q = query_get(query, "q").unwrap_or("");
            let occs = entries_of_kind(&entries.entries_by_day, kind, from, to, q);
            json_ok(&serde_json::to_value(occs).unwrap_or(Value::Null))
        }
        "/status" => json_ok(&json!({
            "generatedAt": events.generated_at,
            "source": events.source,
            "count": events.total(),
            "firstDate": events.first_date(),
            "lastDate": events.last_date(),
            "lists": {
                "generatedAt": entries.generated_at,
                "source": entries.source,
                "count": entries.total(),
            },
        })),
        "/feed.ics" => {
            let occs = flatten(by_day);
            let body = crate::ics::render_ics(&occs, &Utc::now());
            (200, body, "text/calendar; charset=utf-8".into())
        }
        _ => json_err(404, &format!("not found: {path}")),
    }
}

/// Blocking HTTP loop. Loads both caches fresh per request.
pub fn run(host: &str, port: u16, cache_path: &Path, entries_path: &Path) -> Result<(), String> {
    let addr = format!("{host}:{port}");
    let server = tiny_http::Server::http(&addr).map_err(|e| format!("cannot bind {addr}: {e}"))?;
    let actual = server.server_addr();
    println!("famcal: listening on http://{actual}");
    std::io::stdout().flush().ok();
    for req in server.incoming_requests() {
        let method = req.method().to_string();
        let url = req.url().to_string();
        let (path, qs) = match url.split_once('?') {
            Some((p, q)) => (p.to_string(), q.to_string()),
            None => (url.clone(), String::new()),
        };
        let query = parse_query(&qs);
        if let Some(name) = path.strip_prefix("/images/") {
            let allowed = [
                "family-photo.jpg",
                "family-photo.png",
                "avatar.jpg",
                "avatar.png",
            ];
            let img_dir = entries_path
                .parent()
                .map(|p| p.join("images"))
                .unwrap_or_else(|| std::path::PathBuf::from("images"));
            let (status, bytes, ct) = if allowed.contains(&name) {
                match std::fs::read(img_dir.join(name)) {
                    Ok(b) => (
                        200,
                        b,
                        if name.ends_with(".png") {
                            "image/png"
                        } else {
                            "image/jpeg"
                        },
                    ),
                    Err(_) => (
                        404,
                        br#"{"error":"image not found"}"#.to_vec(),
                        "application/json",
                    ),
                }
            } else {
                (
                    404,
                    br#"{"error":"unknown image"}"#.to_vec(),
                    "application/json",
                )
            };
            let header = tiny_http::Header::from_bytes(&b"Content-Type"[..], ct.as_bytes())
                .expect("static header");
            let response = tiny_http::Response::from_data(bytes)
                .with_status_code(status)
                .with_header(header);
            let _ = req.respond(response);
            continue;
        }
        if let Some(name) = path.strip_prefix("/photos/") {
            let valid_name = !name.is_empty()
                && !name.contains('/')
                && !name.contains("..")
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
                && (name.ends_with(".jpg") || name.ends_with(".png"));
            let photo_dir = entries_path
                .parent()
                .map(|p| p.join("photos"))
                .unwrap_or_else(|| std::path::PathBuf::from("photos"));
            let (status, bytes, ct) = if valid_name {
                match std::fs::read(photo_dir.join(name)) {
                    Ok(b) => (
                        200,
                        b,
                        if name.ends_with(".png") {
                            "image/png"
                        } else {
                            "image/jpeg"
                        },
                    ),
                    Err(_) => (
                        404,
                        br#"{"error":"photo not found"}"#.to_vec(),
                        "application/json",
                    ),
                }
            } else {
                (
                    404,
                    br#"{"error":"unknown photo"}"#.to_vec(),
                    "application/json",
                )
            };
            let header = tiny_http::Header::from_bytes(&b"Content-Type"[..], ct.as_bytes())
                .expect("static header");
            let response = tiny_http::Response::from_data(bytes)
                .with_status_code(status)
                .with_header(header);
            let _ = req.respond(response);
            continue;
        }
        let (status, body, content_type) = if path == "/health" {
            json_ok(&json!({"ok": true}))
        } else {
            match (
                load_cache(&cache_path.to_path_buf()),
                load_entries(&entries_path.to_path_buf()),
            ) {
                (Ok(events), Ok(entries)) => {
                    route(&method, &path, &query, &events, &entries, &Local::now())
                }
                (Err(e), _) | (_, Err(e)) => json_err(500, &e),
            }
        };
        let header = tiny_http::Header::from_bytes(&b"Content-Type"[..], content_type.as_bytes())
            .expect("static header");
        let response = tiny_http::Response::from_string(body)
            .with_status_code(status)
            .with_header(header);
        let _ = req.respond(response);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::{parse_cache_text, parse_entries_text, LoadedCache, LoadedEntries};
    use chrono::TimeZone;

    fn now_at(s: &str) -> DateTime<Local> {
        let naive = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M").unwrap();
        Local.from_local_datetime(&naive).single().unwrap()
    }

    fn fixtures() -> (LoadedCache, LoadedEntries) {
        let events: LoadedCache = parse_cache_text(
            r#"{"version":1,"generatedAt":"2026-12-11T00:00:00+00:00","source":"famcal-api","count":2,
              "eventsByDay":{
                "2026-12-13":[{"title":"Team lunch","start":"12:30","end":"13:30","allDay":false,"location":"","content":"bring card","reminders":"0:0:-30"}],
                "2026-12-20":[{"title":"Trip","start":null,"end":null,"allDay":true,"location":""}]
              }}"#,
            Path::new("events.json"),
        )
        .unwrap();
        let entries: LoadedEntries = parse_entries_text(
            r#"{"version":1,"entriesByDay":{
              "2026-12-13":[{"kind":"shopping","id":"5","title":"Groceries","start":null,"end":null,"allDay":true,"items":[{"title":"Milk"}]}]
            }}"#,
            Path::new("lists.json"),
        )
        .unwrap();
        (events, entries)
    }

    #[test]
    fn routes_basics() {
        let (events, entries) = fixtures();
        let now = now_at("2026-12-12T10:00");
        let q: Vec<(String, String)> = vec![];
        let (st, body, _) = route("GET", "/health", &q, &events, &entries, &now);
        assert_eq!(st, 200);
        assert!(body.contains("\"ok\":true"));

        let (st, body, _) = route("GET", "/next", &q, &events, &entries, &now);
        assert_eq!(st, 200);
        assert!(body.contains("Team lunch"), "body={body}");
        assert!(body.contains("bring card"), "content in next: {body}");
        assert!(body.contains("0:0:-30"), "reminders in next: {body}");

        let (st, body, _) = route("GET", "/today", &q, &events, &entries, &now);
        assert_eq!(st, 200);
        assert_eq!(body, "[]");

        let (st, _, _) = route("POST", "/next", &q, &events, &entries, &now);
        assert_eq!(st, 405);
        let (st, _, _) = route("GET", "/nope", &q, &events, &entries, &now);
        assert_eq!(st, 404);
        let (st, _, _) = route(
            "GET",
            "/upcoming",
            &[("days".into(), "0".into())],
            &events,
            &entries,
            &now,
        );
        assert_eq!(st, 400);
        let (st, body, _) = route(
            "GET",
            "/on",
            &[("date".into(), "tomorrow".into())],
            &events,
            &entries,
            &now,
        );
        assert_eq!(st, 200);
        assert!(body.contains("Team lunch"));
        let (st, body, _) = route(
            "GET",
            "/search",
            &[("q".into(), "bring".into())],
            &events,
            &entries,
            &now,
        );
        assert_eq!(st, 200);
        assert!(body.contains("Team lunch"), "content search: {body}");
        let (st, body, _) = route("GET", "/shopping", &q, &events, &entries, &now);
        assert_eq!(st, 200);
        assert!(body.contains("Groceries") && body.contains("Milk"));
        let (st, body, ct) = route("GET", "/feed.ics", &q, &events, &entries, &now);
        assert_eq!(st, 200);
        assert!(ct.starts_with("text/calendar"));
        assert!(body.contains("BEGIN:VCALENDAR") && body.contains("Team lunch"));
    }

    #[test]
    fn query_parsing_decodes() {
        let q = parse_query("q=hello+world&date=2026-12-13%20x&flag");
        assert_eq!(query_get(&q, "q"), Some("hello world"));
        assert_eq!(query_get(&q, "date"), Some("2026-12-13 x"));
        assert_eq!(query_get(&q, "flag"), Some(""));
    }
}

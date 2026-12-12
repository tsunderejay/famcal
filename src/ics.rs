//! iCalendar (.ics) rendering of cache occurrences for subscription
//! feeds (Google/Apple/Thunderbird "add calendar by URL") and export.
//! Occurrence-level: each cached occurrence becomes one VEVENT with a
//! deterministic UID; recurrence series are expanded, not preserved.

use crate::cache::{valid_date_key, Occurrence};
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, NaiveTime, Utc};

fn escape_text(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace(';', "\\;")
        .replace(',', "\\,")
        .replace(['\n', '\r'], "\\n")
}

fn uid_for(o: &Occurrence) -> String {
    // FNV-1a 64 of date|title|start|end — deterministic per occurrence.
    let material = format!(
        "{}|{}|{}|{}",
        o.date,
        o.title,
        o.start.as_deref().unwrap_or(""),
        o.end.as_deref().unwrap_or("")
    );
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in material.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("famcal-{hash:016x}@famcal-cli")
}

fn floating(date: NaiveDate, hhmm: &str) -> String {
    let clean: String = hhmm.chars().filter(|c| c.is_ascii_digit()).collect();
    let (hh, mm) = if clean.len() == 4 {
        (&clean[..2], &clean[2..])
    } else {
        ("00", "00")
    };
    format!("{}T{}{}00", date.format("%Y%m%d"), hh, mm)
}

pub fn render_ics(occs: &[Occurrence], generated_utc: &DateTime<Utc>) -> String {
    let mut lines: Vec<String> = vec![
        "BEGIN:VCALENDAR".into(),
        "VERSION:2.0".into(),
        "PRODID:-//famcal-cli//EN".into(),
        "CALSCALE:GREGORIAN".into(),
    ];
    let stamp = generated_utc.format("%Y%m%dT%H%M%SZ").to_string();
    for o in occs {
        let Some(date) = valid_date_key(&o.date) else {
            continue;
        };
        lines.push("BEGIN:VEVENT".into());
        lines.push(format!("UID:{}", uid_for(o)));
        lines.push(format!("DTSTAMP:{stamp}"));
        if o.all_day {
            lines.push(format!("DTSTART;VALUE=DATE:{}", date.format("%Y%m%d")));
            let end_date = date + Duration::days(1);
            lines.push(format!("DTEND;VALUE=DATE:{}", end_date.format("%Y%m%d")));
        } else {
            let start = o.start.clone().unwrap_or_else(|| "00:00".into());
            lines.push(format!("DTSTART:{}", floating(date, &start)));
            let end = match &o.end {
                Some(e) => floating(date, e),
                None => {
                    // Default 1-hour duration, rolling into the next day if needed.
                    let start_naive = NaiveDateTime::new(
                        date,
                        NaiveTime::parse_from_str(&start, "%H:%M").unwrap_or_default(),
                    );
                    (start_naive + Duration::hours(1))
                        .format("%Y%m%dT%H%M00")
                        .to_string()
                }
            };
            lines.push(format!("DTEND:{end}"));
        }
        lines.push(format!("SUMMARY:{}", escape_text(&o.title)));
        if !o.location.is_empty() {
            lines.push(format!("LOCATION:{}", escape_text(&o.location)));
        }
        if let Some(content) = &o.content {
            if !content.trim().is_empty() {
                lines.push(format!("DESCRIPTION:{}", escape_text(content)));
            }
        }
        lines.push("END:VEVENT".into());
    }
    lines.push("END:VCALENDAR".into());
    lines.join("\r\n") + "\r\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::Occurrence;

    fn occ(
        date: &str,
        title: &str,
        start: Option<&str>,
        end: Option<&str>,
        all_day: bool,
    ) -> Occurrence {
        Occurrence {
            date: date.into(),
            title: title.into(),
            start: start.map(|s| s.into()),
            end: end.map(|s| s.into()),
            all_day,
            location: String::new(),
            content: None,
            reminders: None,
            id: None,
            photos: Vec::new(),
            birthday_alert: None,
            birthday_notify: None,
            comments: Vec::new(),
        }
    }

    #[test]
    fn renders_timed_allday_and_escaping() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-12T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut timed = occ(
            "2026-12-13",
            "Team, lunch; planning",
            Some("12:30"),
            Some("13:30"),
            false,
        );
        timed.content = Some("line1\nline2".into());
        let out = render_ics(
            &[
                timed,
                occ("2026-12-20", "Trip", None, None, true),
                occ("bad-date", "Skip", None, None, false),
            ],
            &now,
        );
        assert!(out.starts_with("BEGIN:VCALENDAR\r\nVERSION:2.0"));
        assert!(out.contains("DTSTART:20261213T123000"));
        assert!(out.contains("DTEND:20261213T133000"));
        assert!(out.contains(r"SUMMARY:Team\, lunch\; planning"));
        assert!(out.contains(r"DESCRIPTION:line1\nline2"));
        assert!(out.contains("DTSTART;VALUE=DATE:20261220"));
        assert!(out.contains("DTEND;VALUE=DATE:20261221"));
        assert!(!out.contains("Skip"));
        assert!(out.ends_with("END:VCALENDAR\r\n"));
        assert!(out.contains("DTSTAMP:20261212T100000Z"));
        // Deterministic UIDs per occurrence.
        let again = render_ics(&[occ("2026-12-20", "Trip", None, None, true)], &now);
        assert!(out.contains(again.lines().find(|l| l.starts_with("UID:")).unwrap()));
    }
}

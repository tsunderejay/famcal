//! `famcal sync`: fetch events (portal API) and write the JSON cache.
//!
//! On any fetch/login error the previous cache is left untouched. The
//! write is atomic (temp file + rename, mode 0600, parent 0700) and
//! skipped entirely when the events are unchanged, so the git
//! auto-commit in the cache directory only fires on real changes —
//! same contract as the Python sync it replaces.

use crate::api::{self, FamCalClient};
use crate::cache::{load_cache, load_entries, EntryData, Event};
use chrono::Local;
use serde::Serialize;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
pub struct SyncOutcome {
    pub changed: bool,
    pub count: usize,
    pub days: usize,
    pub source: String,
    pub out: PathBuf,
    pub lists_changed: bool,
    pub lists_count: usize,
    pub lists_days: usize,
    pub lists_out: PathBuf,
    pub committed: bool,
}

#[derive(Serialize)]
struct CacheFile<'a> {
    version: u32,
    #[serde(rename = "generatedAt")]
    generated_at: String,
    source: String,
    count: usize,
    #[serde(rename = "eventsByDay")]
    events_by_day: &'a BTreeMap<String, Vec<Event>>,
}

#[derive(Serialize)]
struct EntriesCacheFile<'a> {
    version: u32,
    #[serde(rename = "generatedAt")]
    generated_at: String,
    source: String,
    count: usize,
    #[serde(rename = "entriesByDay")]
    entries_by_day: &'a BTreeMap<String, Vec<EntryData>>,
}

pub fn write_cache(
    by_day: &BTreeMap<String, Vec<Event>>,
    total: usize,
    out_path: &Path,
    source_label: &str,
) -> Result<(), String> {
    let payload = CacheFile {
        version: 1,
        generated_at: chrono::Utc::now()
            .format("%Y-%m-%dT%H:%M:%S+00:00")
            .to_string(),
        source: source_label.to_string(),
        count: total,
        events_by_day: by_day,
    };
    let text = serde_json::to_string_pretty(&payload)
        .map_err(|e| format!("failed to serialize cache: {e}"))?
        + "\n";
    write_atomic(&text, out_path)
}

pub fn write_entries_cache(
    by_day: &BTreeMap<String, Vec<EntryData>>,
    total: usize,
    out_path: &Path,
    source_label: &str,
) -> Result<(), String> {
    let payload = EntriesCacheFile {
        version: 1,
        generated_at: chrono::Utc::now()
            .format("%Y-%m-%dT%H:%M:%S+00:00")
            .to_string(),
        source: source_label.to_string(),
        count: total,
        entries_by_day: by_day,
    };
    let text = serde_json::to_string_pretty(&payload)
        .map_err(|e| format!("failed to serialize entries cache: {e}"))?
        + "\n";
    write_atomic(&text, out_path)
}

pub fn write_atomic(text: &str, out_path: &Path) -> Result<(), String> {
    let parent = out_path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    let tmp = parent.join(format!(
        ".{}.tmp{}",
        out_path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ));
    {
        let mut f = std::fs::File::create(&tmp)
            .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
        f.write_all(text.as_bytes())
            .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, out_path)
        .map_err(|e| format!("cannot write {}: {e}", out_path.display()))?;
    Ok(())
}

/// True when the existing cache already holds exactly these events
/// (ignoring `generatedAt`/`source` churn), so an unchanged sync
/// neither rewrites the file nor creates a git commit.
pub fn cache_events_unchanged(out_path: &Path, by_day: &BTreeMap<String, Vec<Event>>) -> bool {
    match load_cache(&out_path.to_path_buf()) {
        Ok(existing) => &existing.events_by_day == by_day,
        Err(_) => false,
    }
}

/// Same unchanged check for the non-event entries cache.
pub fn entries_cache_unchanged(out_path: &Path, by_day: &BTreeMap<String, Vec<EntryData>>) -> bool {
    match load_entries(&out_path.to_path_buf()) {
        Ok(existing) => &existing.entries_by_day == by_day,
        Err(_) => false,
    }
}

/// Commit the cache to the git repo in its directory, if one exists.
/// Returns Ok(true) when a commit was made. Failures are the caller's
/// to warn about — the sync itself already succeeded.
/// Commit any of `paths` (same directory) that git reports changed.
pub fn autocommit_paths(paths: &[&Path], total: usize) -> Result<bool, String> {
    let Some(first) = paths.first() else {
        return Ok(false);
    };
    let repo = first.parent().unwrap_or(Path::new("."));
    if !repo.join(".git").exists() {
        return Ok(false);
    }
    let file_names: Vec<String> = paths
        .iter()
        .map(|p| {
            p.file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "events.json".to_string())
        })
        .collect();
    let run = |args: &[&str]| -> Result<std::process::Output, String> {
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .map_err(|e| format!("git failed: {e}"))
    };
    use std::process::Command;
    let mut changed: Vec<&str> = Vec::new();
    for name in &file_names {
        let status = run(&["status", "--porcelain", "--", name])?;
        if status.status.success() && !status.stdout.iter().all(|b| b.is_ascii_whitespace()) {
            changed.push(name.as_str());
        }
    }
    if changed.is_empty() {
        return Ok(false);
    }
    let mut add_args: Vec<&str> = vec!["add", "--"];
    add_args.extend(changed.iter().copied());
    let add = run(&add_args)?;
    if !add.status.success() {
        return Err(clean_git_stderr(&add.stderr));
    }
    let stamp = Local::now().format("%Y-%m-%d %H:%M").to_string();
    let msg = format!("Calendar sync {stamp}: {total} event occurrence(s)");
    let commit = run(&["commit", "-q", "-m", &msg])?;
    if !commit.status.success() {
        return Err(clean_git_stderr(&commit.stderr));
    }
    Ok(true)
}

fn clean_git_stderr(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    s.chars().take(200).collect()
}

pub fn not_configured_message(credentials_path: &Path) -> String {
    format!(
        "no FamCal credentials configured — set FAMCAL_EMAIL/FAMCAL_PASSWORD, run `famcal sync --store-credentials` (desktop keyring), or put JSON {{\"email\": ..., \"password\": ...}} in {} (mode 0600)",
        credentials_path.display()
    )
}

/// Fetch via the portal API and write the caches (events and
/// non-event entries). `Err` leaves any previous caches untouched.
/// Each file is rewritten only when its contents changed.
pub fn run_api_sync(
    base_url: &str,
    credentials_path: &Path,
    days_back: i64,
    days_forward: i64,
    out_path: &Path,
    entries_out_path: &Path,
    autocommit: bool,
) -> Result<SyncOutcome, String> {
    let creds = api::load_credentials(credentials_path)
        .ok_or_else(|| not_configured_message(credentials_path))?;
    let mut client = FamCalClient::new(base_url, &creds.email, &creds.password)?;
    let today = Local::now().date_naive();
    let (by_day, total, entries_by_day, entries_total) = client
        .fetch_all(today, days_back, days_forward)
        .map_err(|e| format!("fetching FamCal API (previous caches kept): {e}"))?;
    let days = by_day.len();
    let lists_days = entries_by_day.len();
    let changed = !cache_events_unchanged(out_path, &by_day);
    let lists_changed = !entries_cache_unchanged(entries_out_path, &entries_by_day);
    if changed {
        write_cache(&by_day, total, out_path, "famcal-api")?;
    }
    if lists_changed {
        write_entries_cache(
            &entries_by_day,
            entries_total,
            entries_out_path,
            "famcal-api",
        )?;
    }
    let committed = if autocommit && (changed || lists_changed) {
        let mut paths: Vec<&Path> = Vec::new();
        if changed {
            paths.push(out_path);
        }
        if lists_changed {
            paths.push(entries_out_path);
        }
        match autocommit_paths(&paths, total) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("famcal: WARNING git auto-commit failed (sync itself succeeded): {e}");
                false
            }
        }
    } else {
        false
    };
    Ok(SyncOutcome {
        changed,
        count: total,
        days,
        source: "famcal-api".to_string(),
        out: out_path.to_path_buf(),
        lists_changed,
        lists_count: entries_total,
        lists_days,
        lists_out: entries_out_path.to_path_buf(),
        committed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::Event;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "famcal-test-{}-{}-{tag}-{nanos}",
            std::process::id(),
            n
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample() -> BTreeMap<String, Vec<Event>> {
        let mut m = BTreeMap::new();
        m.insert(
            "2026-12-11".to_string(),
            vec![Event {
                title: "X".to_string(),
                start: None,
                end: None,
                all_day: true,
                location: String::new(),
                content: None,
                reminders: None,
            }],
        );
        m
    }

    #[test]
    fn write_and_unchanged_detection() {
        let dir = temp_dir("write");
        let out = dir.join("events.json");
        let by_day = sample();
        assert!(!cache_events_unchanged(&out, &by_day));
        write_cache(&by_day, 1, &out, "test").unwrap();
        assert!(cache_events_unchanged(&out, &by_day));
        let loaded = load_cache(&out).unwrap();
        assert_eq!(loaded.source.as_deref(), Some("test"));
        assert_eq!(loaded.total(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&out).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let other = BTreeMap::new();
        assert!(!cache_events_unchanged(&out, &other));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn entries_write_and_unchanged_detection() {
        use crate::cache::{load_entries, EntryData, EntryItem};
        let dir = temp_dir("entries");
        let out = dir.join("lists.json");
        let mut by_day: BTreeMap<String, Vec<EntryData>> = BTreeMap::new();
        by_day.insert(
            "2026-12-20".to_string(),
            vec![EntryData {
                kind: "shopping".to_string(),
                id: Some("5".to_string()),
                title: "Groceries".to_string(),
                start: None,
                end: None,
                all_day: true,
                content: None,
                status: Some(10),
                priority: None,
                items: vec![EntryItem {
                    id: Some("51".to_string()),
                    title: "Milk".to_string(),
                    time: None,
                    done: None,
                    status: None,
                    priority: None,
                    children: Vec::new(),
                }],
            }],
        );
        assert!(!entries_cache_unchanged(&out, &by_day));
        write_entries_cache(&by_day, 1, &out, "test").unwrap();
        assert!(entries_cache_unchanged(&out, &by_day));
        let loaded = load_entries(&out).unwrap();
        assert_eq!(loaded.total(), 1);
        assert_eq!(loaded.source.as_deref(), Some("test"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&out).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn autocommit_only_on_change_and_no_repo_noop() {
        if std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let dir = temp_dir("git");
        let git = |repo: &Path, args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .output()
                .unwrap()
        };
        assert!(git(&dir, &["init", "-b", "main", "-q"]).status.success());
        assert!(git(&dir, &["config", "user.email", "test@example.invalid"])
            .status
            .success());
        assert!(git(&dir, &["config", "user.name", "Test"]).status.success());

        let out = dir.join("events.json");
        let by_day = sample();
        write_cache(&by_day, 1, &out, "test").unwrap();
        assert!(autocommit_paths(&[&out], 1).unwrap());
        // Second call with no file change: no new commit.
        assert!(!autocommit_paths(&[&out], 1).unwrap());
        let log = git(&dir, &["log", "--oneline"]);
        let text = String::from_utf8_lossy(&log.stdout);
        assert_eq!(text.lines().count(), 1, "log: {text}");
        let _ = std::fs::remove_dir_all(&dir);

        // No repo: must not raise.
        let dir2 = temp_dir("nogit");
        let out2 = dir2.join("events.json");
        write_cache(&sample(), 1, &out2, "test").unwrap();
        assert!(!autocommit_paths(&[&out2], 1).unwrap());
        let _ = std::fs::remove_dir_all(&dir2);
    }
}

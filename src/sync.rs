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
    pub images_changed: bool,
    pub images_count: usize,
    pub images_dir: PathBuf,
    pub photos_changed: bool,
    pub photos_count: usize,
    pub photos_dir: PathBuf,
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
    write_atomic_bytes(text.as_bytes(), out_path)
}

pub fn write_atomic_bytes(bytes: &[u8], out_path: &Path) -> Result<(), String> {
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
        f.write_all(bytes)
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

/// Find the enclosing git repo by walking up from `start`.
fn repo_root(start: &Path) -> Option<PathBuf> {
    let mut cur = Some(start);
    while let Some(dir) = cur {
        if dir.join(".git").exists() {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

/// Commit any of `paths` that git reports changed, in the repo
/// enclosing them. Returns Ok(true) when a commit was made. Failures
/// are the caller's to warn about — the sync itself already succeeded.
pub fn autocommit_paths(paths: &[&Path], total: usize) -> Result<bool, String> {
    let Some(first) = paths.first() else {
        return Ok(false);
    };
    let Some(repo) = first.parent().and_then(repo_root) else {
        return Ok(false);
    };
    let repo = repo.as_path();
    let file_names: Vec<String> = paths
        .iter()
        .map(|p| {
            // Repo-relative paths so subdir files (images/*.jpg) match too.
            p.strip_prefix(repo)
                .unwrap_or(p)
                .to_string_lossy()
                .into_owned()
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

/// Pixel dimensions + format of a JPEG/PNG blob, for classifying
/// portal images (square = avatar, otherwise family/group photo).
pub fn image_dims(blob: &[u8]) -> Option<(u32, u32, &'static str)> {
    if blob.len() >= 24 && &blob[..4] == b"\x89PNG" {
        let w = u32::from_be_bytes([blob[16], blob[17], blob[18], blob[19]]);
        let h = u32::from_be_bytes([blob[20], blob[21], blob[22], blob[23]]);
        return Some((w, h, "png"));
    }
    if blob.len() >= 4 && &blob[..2] == b"\xff\xd8" {
        let mut i = 2usize;
        while i + 9 < blob.len() {
            if blob[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = blob[i + 1];
            if matches!(marker, 0xC0..=0xC2) {
                let h = u16::from_be_bytes([blob[i + 5], blob[i + 6]]) as u32;
                let w = u16::from_be_bytes([blob[i + 7], blob[i + 8]]) as u32;
                return Some((w, h, "jpg"));
            }
            if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
                i += 2;
                continue;
            }
            if i + 3 >= blob.len() {
                break;
            }
            let seglen = u16::from_be_bytes([blob[i + 2], blob[i + 3]]) as usize;
            if seglen < 2 {
                break;
            }
            i += 2 + seglen;
        }
    }
    None
}

/// Store downloaded images under `dir` (classified by dimensions).
/// Returns (changed paths, valid image count). Writes only on change.
pub fn store_images(
    dir: &Path,
    items: &[(String, Vec<u8>)],
) -> Result<(Vec<PathBuf>, usize), String> {
    let mut changed_paths = Vec::new();
    let mut count = 0usize;
    for (_label, blob) in items {
        let Some((w, h, kind)) = image_dims(blob) else {
            continue;
        };
        count += 1;
        let ext = if kind == "png" { "png" } else { "jpg" };
        let name = if w == h { "avatar" } else { "family-photo" };
        let path = dir.join(format!("{name}.{ext}"));
        let existing = std::fs::read(&path).unwrap_or_default();
        if existing != *blob {
            write_atomic_bytes(blob, &path)?;
            changed_paths.push(path);
        }
    }
    Ok((changed_paths, count))
}

/// Download the account's candidate images and store them under `dir`.
pub fn pull_images(client: &mut FamCalClient, dir: &Path) -> Result<(Vec<PathBuf>, usize), String> {
    let urls = client.image_urls()?;
    let mut items = Vec::new();
    for url in &urls {
        match client.fetch_image_bytes(url) {
            Ok(blob) => items.push((url.clone(), blob)),
            Err(e) => eprintln!("famcal: WARNING image download failed ({e}); skipping"),
        }
    }
    store_images(dir, &items)
}

fn sanitize_photo_name(reference: &str, ext: &str) -> String {
    let base = reference.rsplit('/').next().unwrap_or("");
    let stem_raw = base.split('.').next().unwrap_or("");
    let stem: String = stem_raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if stem.is_empty() || stem == "." || stem == ".." {
        let mut hash: u64 = 0xcbf29ce484222325;
        for b in reference.as_bytes() {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        format!("photo-{hash:016x}.{ext}")
    } else {
        format!("{stem}.{ext}")
    }
}

/// Store downloaded event photos under `dir`, named by sanitized
/// reference basename + detected extension. Returns (changed, valid).
pub fn store_photos(
    dir: &Path,
    items: &[(String, Vec<u8>)],
) -> Result<(Vec<PathBuf>, usize), String> {
    let mut changed_paths = Vec::new();
    let mut count = 0usize;
    for (reference, blob) in items {
        let Some((_w, _h, kind)) = image_dims(blob) else {
            continue;
        };
        count += 1;
        let ext = if kind == "png" { "png" } else { "jpg" };
        let path = dir.join(sanitize_photo_name(reference, ext));
        let existing = std::fs::read(&path).unwrap_or_default();
        if existing != *blob {
            write_atomic_bytes(blob, &path)?;
            changed_paths.push(path);
        }
    }
    Ok((changed_paths, count))
}

/// Download every photo referenced by `by_day` events into
/// `<cache>/photos/`. Unchanged files are not rewritten.
pub fn pull_event_photos(
    client: &mut FamCalClient,
    dir: &Path,
    by_day: &BTreeMap<String, Vec<Event>>,
) -> Result<(Vec<PathBuf>, usize), String> {
    let mut refs: Vec<String> = Vec::new();
    for ev in by_day.values().flatten() {
        for photo in &ev.photos {
            if !refs.contains(photo) {
                refs.push(photo.clone());
            }
        }
    }
    let mut items = Vec::new();
    for reference in &refs {
        match client.fetch_image_bytes(reference) {
            Ok(blob) => items.push((reference.clone(), blob)),
            Err(e) => eprintln!("famcal: WARNING photo download failed ({e}); skipping"),
        }
    }
    store_photos(dir, &items)
}

fn count_image_files(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.path().is_file())
                .count()
        })
        .unwrap_or(0)
}

/// Fetch via the portal API and write the caches (events and
/// non-event entries), plus images when enabled. `Err` leaves any
/// previous caches untouched. Each file is rewritten only when its
/// contents changed.
#[allow(clippy::too_many_arguments)]
pub fn run_api_sync(
    base_url: &str,
    credentials_path: &Path,
    days_back: i64,
    days_forward: i64,
    out_path: &Path,
    entries_out_path: &Path,
    groups: &crate::config::GroupToggles,
    autocommit: bool,
) -> Result<SyncOutcome, String> {
    let creds = api::load_credentials(credentials_path)
        .ok_or_else(|| not_configured_message(credentials_path))?;
    let mut client = FamCalClient::new(base_url, &creds.email, &creds.password)?;
    let today = Local::now().date_naive();
    let (by_day, total, entries_by_day, entries_total) = client
        .fetch_all(today, days_back, days_forward, groups)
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
    let images_dir = entries_out_path
        .parent()
        .map(|p| p.join("images"))
        .unwrap_or_else(|| PathBuf::from("images"));
    let (image_paths, images_count) = if groups.images {
        match pull_images(&mut client, &images_dir) {
            Ok((paths, count)) => (paths, count),
            Err(e) => {
                eprintln!("famcal: WARNING image sync failed (caches themselves succeeded): {e}");
                (Vec::new(), count_image_files(&images_dir))
            }
        }
    } else {
        (Vec::new(), 0)
    };
    let images_changed = !image_paths.is_empty();
    let photos_dir = entries_out_path
        .parent()
        .map(|p| p.join("photos"))
        .unwrap_or_else(|| PathBuf::from("photos"));
    let (photo_paths, photos_count) = if groups.images {
        match pull_event_photos(&mut client, &photos_dir, &by_day) {
            Ok(x) => x,
            Err(e) => {
                eprintln!(
                    "famcal: WARNING event photo sync failed (caches themselves succeeded): {e}"
                );
                (Vec::new(), 0)
            }
        }
    } else {
        (Vec::new(), 0)
    };
    let photos_changed = !photo_paths.is_empty();
    let committed = if autocommit && (changed || lists_changed || images_changed || photos_changed)
    {
        let mut paths: Vec<&Path> = Vec::new();
        if changed {
            paths.push(out_path);
        }
        if lists_changed {
            paths.push(entries_out_path);
        }
        for p in &image_paths {
            paths.push(p.as_path());
        }
        for p in &photo_paths {
            paths.push(p.as_path());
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
        images_changed,
        images_count,
        images_dir,
        photos_changed,
        photos_count,
        photos_dir,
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
                id: None,
                photos: Vec::new(),
                birthday_alert: None,
                birthday_notify: None,
                comments: Vec::new(),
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
    fn store_images_classifies_and_skips_unchanged() {
        fn jpeg(w: u16, h: u16) -> Vec<u8> {
            let mut b = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08];
            b.extend_from_slice(&h.to_be_bytes());
            b.extend_from_slice(&w.to_be_bytes());
            b.extend_from_slice(&[0x03, 0x01, 0x22, 0x00]);
            b
        }
        fn png(w: u32, h: u32) -> Vec<u8> {
            let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
            b.extend_from_slice(&13u32.to_be_bytes());
            b.extend_from_slice(b"IHDR");
            b.extend_from_slice(&w.to_be_bytes());
            b.extend_from_slice(&h.to_be_bytes());
            b
        }
        assert_eq!(image_dims(&jpeg(200, 100)), Some((200, 100, "jpg")));
        assert_eq!(image_dims(&png(50, 50)), Some((50, 50, "png")));
        assert_eq!(image_dims(b"not an image"), None);

        let dir = temp_dir("images");
        let items = vec![
            ("a".to_string(), jpeg(200, 100)),
            ("b".to_string(), png(50, 50)),
            ("c".to_string(), b"junk".to_vec()),
        ];
        let (changed, count) = store_images(&dir, &items).unwrap();
        assert_eq!(count, 2);
        assert_eq!(changed.len(), 2);
        assert!(dir.join("family-photo.jpg").exists());
        assert!(dir.join("avatar.png").exists());
        let (changed2, count2) = store_images(&dir, &items).unwrap();
        assert_eq!(count2, 2);
        assert!(changed2.is_empty(), "unchanged images must not rewrite");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("family-photo.jpg"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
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
                comments: Vec::new(),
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
        // Subdirectory files (images/*.jpg) resolve the repo by walking up.
        let sub = dir.join("images");
        std::fs::create_dir_all(&sub).unwrap();
        let pic = sub.join("family-photo.jpg");
        std::fs::write(&pic, b"fake-jpeg").unwrap();
        assert!(autocommit_paths(&[&pic], 1).unwrap());
        assert!(!autocommit_paths(&[&pic], 1).unwrap());
        let _ = std::fs::remove_dir_all(&dir);

        // No repo: must not raise.
        let dir2 = temp_dir("nogit");
        let out2 = dir2.join("events.json");
        write_cache(&sample(), 1, &out2, "test").unwrap();
        assert!(!autocommit_paths(&[&out2], 1).unwrap());
        let _ = std::fs::remove_dir_all(&dir2);
    }
}

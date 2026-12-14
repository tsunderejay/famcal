//! famcal — FamCal calendar CLI for scripts.
//!
//! Get commands read the local JSON cache (written by `famcal sync`,
//! default `~/.local/share/famcal/events.json` — the same file the
//! Omarchy clock plugin reads) and never touch the network. `--json`
//! on every get command prints a stable machine-readable shape:
//!
//! ```json
//! [{"date":"2026-12-13","title":"Team lunch","start":"12:30",
//!   "end":"13:30","allDay":false,"location":""}]
//! ```
//!
//! Exit codes: 0 = success (including empty results), 1 = runtime
//! error (missing/corrupt cache, bad date argument, sync failure),
//! 2 = command-line usage error (clap).

mod api;
mod cache;
mod config;
mod ics;
mod notify;
mod serve;
mod sync;

use cache::*;
use chrono::{DateTime, Duration, Local, NaiveDate, TimeZone, Utc};
use clap::{Parser, Subcommand};
use std::io::Write;
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "famcal",
    version,
    about = "FamCal calendar CLI: sync events to a local cache and query them for scripts",
    long_about = "FamCal calendar CLI for scripts. Get commands read the local JSON cache \
                  (default ~/.local/share/famcal/events.json, the same file the Omarchy clock \
                  plugin reads) and never touch the network. `famcal sync` refreshes the cache \
                  from the FamCal portal API."
)]
struct Cli {
    /// Events cache JSON to read/write.
    #[arg(long, global = true, env = "FAMCAL_CACHE", value_name = "PATH")]
    cache: Option<PathBuf>,
    /// Non-event entries cache JSON (default: lists.json next to the events cache).
    #[arg(long, global = true, env = "FAMCAL_LISTS_CACHE", value_name = "PATH")]
    lists_cache: Option<PathBuf>,
    /// Config TOML (default ~/.config/famcal/config.toml; missing = defaults).
    #[arg(long, global = true, env = "FAMCAL_CONFIG", value_name = "PATH")]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

/// Shared options for the non-event read commands.
#[derive(clap::Args, Debug)]
struct KindArgs {
    /// Only entries matching this text (title/content/items/comments).
    #[arg(value_name = "QUERY")]
    query: Option<String>,
    /// Only entries on/after this date (YYYY-MM-DD, `today`, `tomorrow`).
    #[arg(long, value_name = "DATE")]
    from: Option<String>,
    /// Only entries on/before this date (YYYY-MM-DD, `today`, `tomorrow`).
    #[arg(long = "to", value_name = "DATE")]
    to: Option<String>,
    #[arg(long, help = "Print JSON instead of human-readable lines")]
    json: bool,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Events happening today (past included).
    Today {
        #[arg(long, help = "Print JSON instead of human-readable lines")]
        json: bool,
    },
    /// The next upcoming event (ongoing events count; nothing = `null` in JSON).
    Next {
        #[arg(long, help = "Print JSON instead of human-readable lines")]
        json: bool,
    },
    /// Upcoming events starting today, excluding today's already-passed timed events.
    Upcoming {
        /// Number of days to include, starting today.
        #[arg(long, default_value_t = 7, value_name = "DAYS")]
        days: u32,
        #[arg(long, help = "Print JSON instead of human-readable lines")]
        json: bool,
    },
    /// Events on one day: a date (YYYY-MM-DD), `today`, or `tomorrow`.
    #[command(alias = "date")]
    On {
        date: String,
        #[arg(long, help = "Print JSON instead of human-readable lines")]
        json: bool,
    },
    /// Events between two dates, inclusive (YYYY-MM-DD, `today`, `tomorrow`).
    Between {
        from: String,
        to: String,
        #[arg(long, help = "Print JSON instead of human-readable lines")]
        json: bool,
    },
    /// Search titles and locations (case-insensitive substring).
    Search {
        query: String,
        /// Only events on/after this date (YYYY-MM-DD, `today`, `tomorrow`).
        #[arg(long, value_name = "DATE")]
        from: Option<String>,
        /// Only events on/before this date (YYYY-MM-DD, `today`, `tomorrow`).
        #[arg(long = "to", value_name = "DATE")]
        to: Option<String>,
        #[arg(long, help = "Print JSON instead of human-readable lines")]
        json: bool,
    },
    /// Show cache location, freshness, source, and event range.
    Status {
        #[arg(long, help = "Print JSON instead of human-readable lines")]
        json: bool,
    },
    /// Shopping lists from the calendar (with their items).
    Shopping(KindArgs),
    /// Tasks from the calendar (with checklist items and status).
    Tasks(KindArgs),
    /// Notes/memos from the calendar.
    Notes(KindArgs),
    /// Trips from the calendar.
    Trips(KindArgs),
    /// Recipes from the calendar.
    Recipes(KindArgs),
    /// Create a new shopping list (then refresh the caches).
    ShoppingNew(ShoppingNewArgs),
    /// Add an item to a shopping list (list by ID or title from cache).
    ShoppingAdd(ShoppingAddArgs),
    /// Toggle a shopping item between checked and unchecked.
    ShoppingToggle(ShoppingToggleArgs),
    /// Delete a shopping item, or the whole list when no item is given.
    ShoppingRemove(ShoppingRemoveArgs),
    /// Create a memo/note (then refresh the caches).
    MemoAdd(MemoAddArgs),
    /// Delete a memo by ID or title/first-line match.
    MemoRemove(MemoRemoveArgs),
    /// Create a new calendar event (then refresh the caches).
    Add(AddArgs),
    /// Edit an existing event by ID or by day+title match.
    Edit(EditArgs),
    /// Delete an event by ID or by day+title match (asks first unless --yes).
    Remove(RemoveArgs),
    /// Send a desktop notification 30 minutes before each upcoming timed event.
    Notify(NotifyArgs),
    /// List family members (live from the portal API).
    Members {
        #[arg(long, help = "Print JSON instead of human-readable lines")]
        json: bool,
    },
    /// Export cached events as an iCalendar (.ics) feed.
    Export(ExportArgs),
    /// Serve the caches as a read-only HTTP JSON API (plus /feed.ics).
    Serve(ServeArgs),
    /// Check cache, credentials, keyring, and (optionally) API health.
    Doctor(DoctorArgs),
    /// Print shell completion script to stdout.
    Completions {
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
    /// Print man page(s) (stdout, or files under --out).
    Man(ManArgs),
    /// Show the effective configuration (config file + defaults).
    Config {
        #[arg(long, help = "Print JSON instead of human-readable lines")]
        json: bool,
    },
    /// Pull the family photo + avatar into the cache images folder.
    Images {
        #[arg(long, help = "Print JSON instead of human-readable lines")]
        json: bool,
    },
    /// Refresh the caches from the FamCal portal API (read-only).
    Sync(SyncArgs),
}

#[derive(clap::Args, Debug)]
struct ExportArgs {
    /// Write the feed to FILE instead of stdout.
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
    /// Only export events on/after this date (YYYY-MM-DD, today, tomorrow).
    #[arg(long, value_name = "DATE")]
    from: Option<String>,
    /// Only export events on/before this date (YYYY-MM-DD, today, tomorrow).
    #[arg(long = "to", value_name = "DATE")]
    to: Option<String>,
}

#[derive(clap::Args, Debug)]
struct ServeArgs {
    /// Interface to bind (default loopback only).
    #[arg(long, default_value = "127.0.0.1")]
    host: String,
    /// Port to bind (0 = ephemeral; the chosen port is printed).
    #[arg(long, default_value_t = 8787)]
    port: u16,
}

#[derive(clap::Args, Debug)]
struct DoctorArgs {
    /// Also try a live FamCal login/API check.
    #[arg(long)]
    online: bool,
    #[arg(long, help = "Print JSON instead of human-readable lines")]
    json: bool,
}

#[derive(clap::Args, Debug)]
struct ManArgs {
    /// Write man pages into this directory (default: famcal man page to stdout).
    #[arg(long, value_name = "DIR")]
    out: Option<PathBuf>,
}

#[derive(clap::Args, Debug)]
struct NotifyArgs {
    /// Minutes before start to notify.
    #[arg(long, default_value_t = notify::LEAD_MINUTES as u32, value_name = "MINUTES")]
    lead: u32,
    /// Dedupe state JSON (default: notify-state.json next to the events cache).
    #[arg(long, value_name = "PATH")]
    state: Option<PathBuf>,
    /// Report what would be sent without sending or writing state.
    #[arg(long)]
    dry_run: bool,
    #[arg(long, help = "Print a JSON summary instead of human-readable lines")]
    json: bool,
}

/// How to find the event to edit/remove: exactly one of
/// `--id <ID>` or `--on <DATE> --title <TEXT>`.
#[derive(clap::Args, Debug)]
struct SelectorArgs {
    #[arg(
        long,
        value_name = "ID",
        help = "Server event ID (see --json output of the read commands)"
    )]
    id: Option<String>,
    #[arg(
        long,
        value_name = "DATE",
        help = "Day to search (YYYY-MM-DD, today, tomorrow)"
    )]
    on: Option<String>,
    #[arg(
        long = "title",
        value_name = "TEXT",
        help = "Title substring to match on that day"
    )]
    title: Option<String>,
}

#[derive(clap::Args, Debug)]
struct AddArgs {
    /// Event title.
    title: String,
    /// Start date/time: YYYY-MM-DD[ HH:MM[:SS]], today, or tomorrow (default today 12:00).
    #[arg(long, value_name = "DT")]
    start: Option<String>,
    /// End date/time (default start + 1 hour; all-day: end of day).
    #[arg(long, value_name = "DT")]
    end: Option<String>,
    /// All-day event.
    #[arg(long)]
    all_day: bool,
    /// Description/notes text.
    #[arg(long, value_name = "TEXT")]
    note: Option<String>,
    /// Recurrence frequency: daily, weekly, monthly, or yearly.
    #[arg(long, value_name = "FREQ")]
    repeat: Option<String>,
    /// Recurrence until date/time (requires --repeat).
    #[arg(long, value_name = "DT")]
    until: Option<String>,
    /// Recurrence occurrence count (requires --repeat).
    #[arg(long, value_name = "COUNT")]
    count: Option<u32>,
    /// Reminder lead time, repeatable: 30m, 12h, 1d, 2w.
    #[arg(long = "remind", value_name = "DUR")]
    remind: Vec<String>,
    /// Participant: family member name or email, repeatable/comma-separated.
    #[arg(long = "who", value_name = "NAME_OR_EMAIL")]
    who: Vec<String>,
    /// Members to notify: name or email, repeatable/comma-separated.
    #[arg(long = "notify", value_name = "NAME_OR_EMAIL")]
    notify: Vec<String>,
    /// Private visibility (default public/joint).
    #[arg(long)]
    private: bool,
    /// Event color (default joint color) as shown by the portal.
    #[arg(long, value_name = "COLOR")]
    color: Option<String>,
    /// Photo file to upload and attach (repeatable).
    #[arg(long = "photo", value_name = "FILE")]
    photo: Vec<PathBuf>,
    /// Do not refresh the local caches after creating.
    #[arg(long)]
    no_sync: bool,
    #[arg(long, help = "Print a JSON summary instead of human-readable lines")]
    json: bool,
}

#[derive(clap::Args, Debug)]
struct EditArgs {
    #[command(flatten)]
    selector: SelectorArgs,
    /// New title.
    #[arg(long, value_name = "TEXT")]
    new_title: Option<String>,
    /// New start date/time.
    #[arg(long, value_name = "DT")]
    start: Option<String>,
    /// New end date/time.
    #[arg(long, value_name = "DT")]
    end: Option<String>,
    /// Make it an all-day event.
    #[arg(long)]
    all_day: bool,
    /// Make it a timed event.
    #[arg(long)]
    timed: bool,
    /// Replace description/notes text.
    #[arg(long, value_name = "TEXT")]
    note: Option<String>,
    /// Replace recurrence with this frequency.
    #[arg(long, value_name = "FREQ")]
    repeat: Option<String>,
    /// Recurrence until date/time (requires --repeat).
    #[arg(long, value_name = "DT")]
    until: Option<String>,
    /// Recurrence occurrence count (requires --repeat).
    #[arg(long, value_name = "COUNT")]
    count: Option<u32>,
    /// Remove any recurrence.
    #[arg(long)]
    clear_repeat: bool,
    /// Replace reminders (repeatable): 30m, 12h, 1d, 2w.
    #[arg(long = "remind", value_name = "DUR")]
    remind: Vec<String>,
    /// Replace participants: name or email, repeatable/comma-separated.
    #[arg(long = "who", value_name = "NAME_OR_EMAIL")]
    who: Vec<String>,
    /// Replace notified members: name or email, repeatable/comma-separated.
    #[arg(long = "notify", value_name = "NAME_OR_EMAIL")]
    notify: Vec<String>,
    /// Make it private.
    #[arg(long)]
    private: bool,
    /// Make it public/joint.
    #[arg(long)]
    public: bool,
    /// New event color.
    #[arg(long, value_name = "COLOR")]
    color: Option<String>,
    /// Photo file to upload and attach (repeatable; adds to existing photos).
    #[arg(long = "photo", value_name = "FILE")]
    photo: Vec<PathBuf>,
    /// Do not refresh the local caches after editing.
    #[arg(long)]
    no_sync: bool,
    #[arg(long, help = "Print a JSON summary instead of human-readable lines")]
    json: bool,
}

#[derive(clap::Args, Debug)]
struct RemoveArgs {
    #[command(flatten)]
    selector: SelectorArgs,
    /// Delete without prompting (required in non-interactive shells).
    #[arg(long)]
    yes: bool,
    /// Do not refresh the local caches after deleting.
    #[arg(long)]
    no_sync: bool,
    #[arg(long, help = "Print a JSON summary instead of human-readable lines")]
    json: bool,
}

#[derive(clap::Args, Debug)]
struct ShoppingNewArgs {
    /// List title.
    title: String,
    /// Do not refresh the local caches after creating.
    #[arg(long)]
    no_sync: bool,
    #[arg(long, help = "Print a JSON summary instead of human-readable lines")]
    json: bool,
}

#[derive(clap::Args, Debug)]
struct ShoppingAddArgs {
    /// List ID or exact title (from the local cache).
    list: String,
    /// Item title.
    item: String,
    /// Do not refresh the local caches after adding.
    #[arg(long)]
    no_sync: bool,
    #[arg(long, help = "Print a JSON summary instead of human-readable lines")]
    json: bool,
}

#[derive(clap::Args, Debug)]
struct ShoppingToggleArgs {
    /// List ID or exact title (from the local cache).
    list: String,
    /// Item ID or exact title (from the local cache).
    item: String,
    /// Do not refresh the local caches after toggling.
    #[arg(long)]
    no_sync: bool,
    #[arg(long, help = "Print a JSON summary instead of human-readable lines")]
    json: bool,
}

#[derive(clap::Args, Debug)]
struct ShoppingRemoveArgs {
    /// List ID or exact title (from the local cache).
    list: String,
    /// Item ID or exact title to delete; omit to delete the whole list.
    item: Option<String>,
    /// Delete without prompting (required in non-interactive shells).
    #[arg(long)]
    yes: bool,
    /// Do not refresh the local caches after deleting.
    #[arg(long)]
    no_sync: bool,
    #[arg(long, help = "Print a JSON summary instead of human-readable lines")]
    json: bool,
}

#[derive(clap::Args, Debug)]
struct MemoAddArgs {
    /// Memo text.
    text: String,
    /// Do not refresh the local caches after creating.
    #[arg(long)]
    no_sync: bool,
    #[arg(long, help = "Print a JSON summary instead of human-readable lines")]
    json: bool,
}

#[derive(clap::Args, Debug)]
struct MemoRemoveArgs {
    /// Memo ID or title/first-line match (from the local cache).
    selector: String,
    /// Delete without prompting (required in non-interactive shells).
    #[arg(long)]
    yes: bool,
    /// Do not refresh the local caches after deleting.
    #[arg(long)]
    no_sync: bool,
    #[arg(long, help = "Print a JSON summary instead of human-readable lines")]
    json: bool,
}

#[derive(clap::Args, Debug)]
struct SyncArgs {
    /// Days into the past to fetch (default: config sync.days-back, else 31).
    #[arg(long, value_name = "DAYS")]
    days_back: Option<u32>,
    /// Days into the future to fetch (default: config sync.days-forward, else 183).
    #[arg(long, value_name = "DAYS")]
    days_forward: Option<u32>,
    /// Cache JSON to write (overrides --cache).
    #[arg(long, value_name = "PATH")]
    out: Option<PathBuf>,
    /// API credentials JSON file.
    #[arg(long, value_name = "PATH")]
    credentials: Option<PathBuf>,
    /// FamCal portal API base URL.
    #[arg(long, value_name = "URL")]
    api_base_url: Option<String>,
    /// Interactively store credentials in the desktop keyring, then exit.
    #[arg(long)]
    store_credentials: bool,
    /// Do not auto-commit the cache in its git repo (if any).
    #[arg(long)]
    no_autocommit: bool,
    #[arg(long, help = "Print a JSON summary instead of human-readable lines")]
    json: bool,
}

fn cache_path(cli: &Cli) -> PathBuf {
    cli.cache.clone().unwrap_or_else(default_cache_path)
}

/// Non-event entries cache for a given events cache file: explicit
/// `--lists-cache` wins, otherwise `lists.json` next to the events file.
fn entries_path_for(cli: &Cli, events_file: &std::path::Path) -> PathBuf {
    if let Some(p) = &cli.lists_cache {
        return p.clone();
    }
    if events_file == default_cache_path() {
        return default_entries_path();
    }
    match events_file.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join("lists.json"),
        _ => PathBuf::from("lists.json"),
    }
}

fn entries_path(cli: &Cli) -> PathBuf {
    entries_path_for(cli, &cache_path(cli))
}

fn config_path(cli: &Cli) -> PathBuf {
    cli.config.clone().unwrap_or_else(default_config_path)
}

fn images_dir_for(entries_file: &std::path::Path) -> PathBuf {
    match entries_file.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join("images"),
        _ => PathBuf::from("images"),
    }
}

fn parse_date_arg(s: &str, today: NaiveDate) -> Result<NaiveDate, String> {
    let t = s.trim().to_lowercase();
    match t.as_str() {
        "today" => return Ok(today),
        "tomorrow" => {
            return today
                .checked_add_signed(Duration::days(1))
                .ok_or_else(|| format!("date out of range: {s}"))
        }
        _ => {}
    }
    match valid_date_key(&t) {
        Some(d) => Ok(d),
        None => Err(format!(
            "invalid date {s:?} (expected YYYY-MM-DD, today, or tomorrow)"
        )),
    }
}

fn format_occurrence(o: &Occurrence) -> String {
    let when = if o.all_day {
        "All day".to_string()
    } else {
        match (&o.start, &o.end) {
            (Some(s), Some(e)) => format!("{s}-{e}"),
            (Some(s), None) => s.clone(),
            _ => "--:--".to_string(),
        }
    };
    let loc = if o.location.is_empty() {
        String::new()
    } else {
        format!(" @ {}", o.location)
    };
    let mut line = format!("{} {:<14} {}{}", o.date, when, o.title, loc);
    if let Some(content) = &o.content {
        for l in content.lines() {
            line += &format!("\n  {l}");
        }
    }
    if let Some(reminders) = &o.reminders {
        line += &format!("\n  remind: {}", decode_reminders(reminders));
    }
    if !o.photos.is_empty() {
        line += &format!("\n  photos: {}", o.photos.len());
    }
    if o.birthday_alert.is_some() || o.birthday_notify.is_some() {
        let mut bits = Vec::new();
        if let Some(a) = &o.birthday_alert {
            bits.push(format!("alert {a}"));
        }
        if let Some(n) = &o.birthday_notify {
            bits.push(format!("notify {n}"));
        }
        line += &format!("\n  birthday: {}", bits.join("; "));
    }
    for c in &o.comments {
        line += &format!("\n  comment: {}", comment_line(c));
    }
    line
}

fn comment_line(c: &Comment) -> String {
    let mut meta = Vec::new();
    if let Some(a) = &c.author {
        meta.push(a.clone());
    }
    if let Some(t) = &c.time {
        meta.push(t.clone());
    }
    if meta.is_empty() {
        c.text.clone()
    } else {
        format!("{} ({})", c.text, meta.join(" "))
    }
}

/// Humanize the portal's negative `d:h:m` alarm offsets
/// (`-1:-9:0` = 1d9h before; `0:0:-30` = 30m before). Unparseable
/// tokens pass through verbatim.
fn decode_reminders(raw: &str) -> String {
    let mut phrases = Vec::new();
    for tok in raw.split_whitespace() {
        let parts: Vec<i64> = tok
            .split(':')
            .map(|p| p.trim().trim_start_matches('-').parse::<i64>())
            .collect::<Result<Vec<_>, _>>()
            .unwrap_or_default();
        if parts.is_empty() || parts.len() > 3 {
            phrases.push(tok.to_string());
            continue;
        }
        let (d, h, m) = match parts.len() {
            1 => (0, 0, parts[0]),
            2 => (0, parts[0], parts[1]),
            _ => (parts[0], parts[1], parts[2]),
        };
        let mut bits = Vec::new();
        if d != 0 {
            bits.push(format!("{d}d"));
        }
        if h != 0 {
            bits.push(format!("{h}h"));
        }
        if m != 0 {
            bits.push(format!("{m}m"));
        }
        if bits.is_empty() {
            phrases.push("0m before".to_string());
        } else {
            phrases.push(format!("{} before", bits.join(" ")));
        }
    }
    phrases.join(", ")
}

fn print_occurrences(occs: &[Occurrence], json: bool, empty_msg: &str) -> Result<(), String> {
    if json {
        let text = serde_json::to_string_pretty(occs)
            .map_err(|e| format!("failed to serialize output: {e}"))?;
        println!("{text}");
    } else if occs.is_empty() {
        println!("{empty_msg}");
    } else {
        for o in occs {
            println!("{}", format_occurrence(o));
        }
    }
    Ok(())
}

fn kind_label(kind: &str) -> &'static str {
    match kind {
        "shopping" => "Shopping",
        "task" => "Task",
        "memo" => "Note",
        "trip" => "Trip",
        "recipes" => "Recipe",
        _ => "Entry",
    }
}

fn print_item_human(item: &EntryItem, indent: usize) {
    let pad = " ".repeat(indent);
    let marker = match item.done {
        Some(true) => "[x] ",
        Some(false) => "[ ] ",
        None => "",
    };
    let time = match &item.time {
        Some(t) => format!(" @{t}"),
        None => String::new(),
    };
    let star = if item.priority.is_some() { " *" } else { "" };
    println!("{pad}- {marker}{}{time}{star}", item.title);
    for child in &item.children {
        print_item_human(child, indent + 2);
    }
}

fn print_entry_human(e: &Entry) {
    let time_str = if e.all_day {
        String::new()
    } else {
        match (&e.start, &e.end) {
            (Some(s), Some(en)) => format!(" {s}-{en}"),
            (Some(s), None) => format!(" {s}"),
            _ => String::new(),
        }
    };
    let star = if e.priority.is_some() { " *" } else { "" };
    let done = if e.status == Some(1) { " (done)" } else { "" };
    println!(
        "{} {}: {}{}{}{}",
        e.date,
        kind_label(&e.kind),
        e.title,
        time_str,
        star,
        done
    );
    if let Some(content) = &e.content {
        if content.trim() != e.title.trim() {
            for line in content.lines() {
                println!("  {line}");
            }
        }
    }
    for item in &e.items {
        print_item_human(item, 2);
    }
    for c in &e.comments {
        println!("  comment: {}", comment_line(c));
    }
}

fn print_entries(entries: &[Entry], json: bool, empty_msg: &str) -> Result<(), String> {
    if json {
        let text = serde_json::to_string_pretty(entries)
            .map_err(|e| format!("failed to serialize output: {e}"))?;
        println!("{text}");
    } else if entries.is_empty() {
        println!("{empty_msg}");
    } else {
        for e in entries {
            print_entry_human(e);
        }
    }
    Ok(())
}

fn run_kind(cli: &Cli, kind: &str, args: &KindArgs, today: NaiveDate) -> Result<(), String> {
    if !ENTRY_KINDS.contains(&kind) {
        return Err(format!("unknown entry kind {kind:?}"));
    }
    let from = args
        .from
        .as_deref()
        .map(|s| parse_date_arg(s, today))
        .transpose()?;
    let to = args
        .to
        .as_deref()
        .map(|s| parse_date_arg(s, today))
        .transpose()?;
    if let (Some(f), Some(t)) = (from, to) {
        if f > t {
            return Err(format!(
                "--from {} is after --to {}",
                date_key(f),
                date_key(t)
            ));
        }
    }
    let loaded = load_entries(&entries_path(cli))?;
    let entries = entries_of_kind(
        &loaded.entries_by_day,
        kind,
        from,
        to,
        args.query.as_deref().unwrap_or(""),
    );
    let empty_msg = match kind {
        "shopping" => "No shopping lists",
        "task" => "No tasks",
        "memo" => "No notes",
        "trip" => "No trips",
        "recipes" => "No recipes",
        _ => "No entries",
    };
    print_entries(&entries, args.json, empty_msg)
}

fn load(cli: &Cli) -> Result<LoadedCache, String> {
    load_cache(&cache_path(cli))
}

fn now() -> DateTime<Local> {
    Local::now()
}

fn run(cli: Cli) -> Result<(), String> {
    let now = now();
    let today = today_date(&now);
    match &cli.command {
        Command::Today { json } => {
            let c = load(&cli)?;
            let occs = events_on(&c.events_by_day, today);
            print_occurrences(&occs, *json, "No events today")
        }
        Command::Next { json } => {
            let c = load(&cli)?;
            let nxt = next_event(&c.events_by_day, &now);
            if *json {
                let text = serde_json::to_string_pretty(&nxt)
                    .map_err(|e| format!("failed to serialize output: {e}"))?;
                println!("{text}");
            } else {
                match &nxt {
                    Some(o) => println!("{}", format_occurrence(o)),
                    None => println!("No upcoming events"),
                }
            }
            Ok(())
        }
        Command::Upcoming { days, json } => {
            if *days == 0 {
                return Err("--days must be at least 1".to_string());
            }
            let c = load(&cli)?;
            let occs = upcoming(&c.events_by_day, &now, i64::from(*days));
            print_occurrences(&occs, *json, "No upcoming events")
        }
        Command::On { date, json } => {
            let d = parse_date_arg(date, today)?;
            let c = load(&cli)?;
            let occs = events_on(&c.events_by_day, d);
            print_occurrences(&occs, *json, &format!("No events on {}", date_key(d)))
        }
        Command::Between { from, to, json } => {
            let f = parse_date_arg(from, today)?;
            let t = parse_date_arg(to, today)?;
            if f > t {
                return Err(format!(
                    "--from {} is after --to {}",
                    date_key(f),
                    date_key(t)
                ));
            }
            let c = load(&cli)?;
            let occs = between(&c.events_by_day, f, t);
            print_occurrences(&occs, *json, "No events in range")
        }
        Command::Search {
            query,
            from,
            to,
            json,
        } => {
            let f = from
                .as_deref()
                .map(|s| parse_date_arg(s, today))
                .transpose()?;
            let t = to
                .as_deref()
                .map(|s| parse_date_arg(s, today))
                .transpose()?;
            if let (Some(f), Some(t)) = (f, t) {
                if f > t {
                    return Err(format!(
                        "--from {} is after --to {}",
                        date_key(f),
                        date_key(t)
                    ));
                }
            }
            let c = load(&cli)?;
            let occs = search(&c.events_by_day, query, f, t);
            print_occurrences(&occs, *json, "No matching events")
        }
        Command::Shopping(args) => run_kind(&cli, "shopping", args, today),
        Command::Tasks(args) => run_kind(&cli, "task", args, today),
        Command::Notes(args) => run_kind(&cli, "memo", args, today),
        Command::Trips(args) => run_kind(&cli, "trip", args, today),
        Command::Recipes(args) => run_kind(&cli, "recipes", args, today),
        Command::ShoppingNew(args) => run_shopping_new(&cli, args, today),
        Command::ShoppingAdd(args) => run_shopping_add(&cli, args),
        Command::ShoppingToggle(args) => run_shopping_toggle(&cli, args),
        Command::ShoppingRemove(args) => run_shopping_remove(&cli, args),
        Command::MemoAdd(args) => run_memo_add(&cli, args, today),
        Command::MemoRemove(args) => run_memo_remove(&cli, args),
        Command::Status { json } => status(&cli, *json),
        Command::Add(args) => run_add(&cli, args, today),
        Command::Edit(args) => run_edit(&cli, args, today),
        Command::Remove(args) => run_remove(&cli, args, today),
        Command::Notify(args) => run_notify_cmd(&cli, args),
        Command::Members { json } => run_members(*json),
        Command::Export(args) => run_export(&cli, args, today),
        Command::Serve(args) => serve::run(
            &args.host,
            args.port,
            &cache_path(&cli),
            &entries_path(&cli),
        ),
        Command::Doctor(args) => run_doctor(&cli, args),
        Command::Completions { shell } => {
            use clap::CommandFactory;
            let mut cmd = Cli::command();
            clap_complete::generate(*shell, &mut cmd, "famcal", &mut std::io::stdout());
            Ok(())
        }
        Command::Man(args) => run_man(args),
        Command::Config { json } => run_config_cmd(&cli, *json),
        Command::Images { json } => run_images(&cli, *json),
        Command::Sync(args) => run_sync(&cli, args),
    }
}

fn lists_status(cli: &Cli) -> (serde_json::Value, String) {
    let path = entries_path(cli);
    match load_entries(&path) {
        Ok(le) => {
            let line = format!(
                "lists:       {} ({} entries, generatedAt {})",
                path.display(),
                le.total(),
                le.generated_at.as_deref().unwrap_or("-")
            );
            (
                serde_json::json!({
                    "cache": path.display().to_string(),
                    "exists": true,
                    "version": le.version,
                    "generatedAt": le.generated_at,
                    "source": le.source,
                    "count": le.total(),
                }),
                line,
            )
        }
        Err(_) => (
            serde_json::json!({
                "cache": path.display().to_string(),
                "exists": false,
                "version": null,
                "generatedAt": null,
                "source": null,
                "count": null,
            }),
            format!("lists:       {} (not synced yet)", path.display()),
        ),
    }
}

fn status(cli: &Cli, json: bool) -> Result<(), String> {
    let path = cache_path(cli);
    let (lists_json, lists_line) = lists_status(cli);
    if !path.exists() {
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "cache": path.display().to_string(),
                    "exists": false,
                    "version": null,
                    "generatedAt": null,
                    "source": null,
                    "count": null,
                    "firstDate": null,
                    "lastDate": null,
                    "lists": lists_json,
                })
            );
        } else {
            println!("cache: {} (missing — run `famcal sync`)", path.display());
            println!("{lists_line}");
        }
        return Ok(());
    }
    let c = load_cache(&path)?;
    if json {
        println!(
            "{}",
            serde_json::json!({
                "cache": path.display().to_string(),
                "exists": true,
                "version": c.version,
                "generatedAt": c.generated_at,
                "source": c.source,
                "count": c.total(),
                "firstDate": c.first_date(),
                "lastDate": c.last_date(),
                "lists": lists_json,
            })
        );
    } else {
        println!("cache:       {}", path.display());
        println!("generatedAt: {}", c.generated_at.as_deref().unwrap_or("-"));
        println!("source:      {}", c.source.as_deref().unwrap_or("-"));
        println!("count:       {}", c.total());
        println!(
            "range:       {} .. {}",
            c.first_date().unwrap_or("-"),
            c.last_date().unwrap_or("-")
        );
        println!("{lists_line}");
    }
    Ok(())
}

fn store_credentials(credentials_path: &std::path::Path) -> Result<(), String> {
    let existing = api::load_credentials(credentials_path);
    let prompt_email = match &existing {
        Some(c) => format!("FamCal email [{}]: ", c.email),
        None => "FamCal email: ".to_string(),
    };
    print!("{prompt_email}");
    std::io::stdout().flush().ok();
    let mut email_in = String::new();
    std::io::stdin()
        .read_line(&mut email_in)
        .map_err(|e| format!("reading email failed: {e}"))?;
    let email = email_in.trim().to_string();
    let email = if email.is_empty() {
        existing
            .as_ref()
            .map(|c| c.email.clone())
            .unwrap_or_default()
    } else {
        email
    };
    if email.is_empty() {
        return Err("email and password are required".to_string());
    }
    let pw1 = rpassword::prompt_password("FamCal shared password: ")
        .map_err(|e| format!("reading password failed: {e}"))?;
    let pw2 = rpassword::prompt_password("Repeat password: ")
        .map_err(|e| format!("reading password failed: {e}"))?;
    if pw1.is_empty() {
        return Err("email and password are required".to_string());
    }
    if pw1 != pw2 {
        return Err("passwords do not match".to_string());
    }
    api::store_credentials_keyring(&email, &pw1)?;
    println!("famcal: credentials stored in the desktop keyring (encrypted at rest).");
    println!(
        "famcal: delete the plaintext fallback if you filled it in: rm {}",
        credentials_path.display()
    );
    Ok(())
}

// ---- writes ---------------------------------------------------------------

fn parse_dt(s: &str, today: NaiveDate) -> Result<DateTime<Local>, String> {
    let t = s.trim().to_lowercase();
    let norm = match t.as_str() {
        "today" => format!("{} 12:00", date_key(today)),
        "tomorrow" => format!(
            "{} 12:00",
            date_key(today.checked_add_signed(Duration::days(1)).unwrap_or(today))
        ),
        _ => s.trim().to_string(),
    };
    api::parse_flexible_dt(&serde_json::json!(norm))
        .map(|(dt, _)| dt)
        .ok_or_else(|| {
            format!("invalid datetime {s:?} (expected YYYY-MM-DD[ HH:MM[:SS]], today, or tomorrow)")
        })
}

fn local_at(date: NaiveDate, hh: u32, mm: u32) -> DateTime<Local> {
    let naive = date.and_hms_opt(hh, mm, 0).unwrap_or_default();
    match Local.from_local_datetime(&naive) {
        chrono::LocalResult::Single(d) => d,
        chrono::LocalResult::Ambiguous(d, _) => d,
        chrono::LocalResult::None => naive.and_utc().with_timezone(&Local),
    }
}

fn write_client() -> Result<api::FamCalClient, String> {
    let creds = api::load_credentials(&default_credentials_path())
        .ok_or_else(|| sync::not_configured_message(&default_credentials_path()))?;
    let base_url =
        std::env::var("FAMCAL_API_BASE_URL").unwrap_or_else(|_| api::DEFAULT_BASE_URL.to_string());
    api::FamCalClient::new(&base_url, &creds.email, &creds.password)
}

fn resolve_tokens(
    client: &mut api::FamCalClient,
    tokens: &[String],
) -> Result<Vec<String>, String> {
    if tokens.is_empty() {
        return Ok(Vec::new());
    }
    let needs_members = tokens.iter().any(|t| {
        t.split(',')
            .any(|p| !p.trim().is_empty() && !p.trim().contains('@'))
    });
    let members = if needs_members {
        client.list_members()?
    } else {
        Vec::new()
    };
    api::resolve_member_tokens(tokens, &members)
}

fn sync_after_write(cli: &Cli, no_sync: bool) -> bool {
    if no_sync {
        return false;
    }
    let out = cache_path(cli);
    let lists_out = entries_path(cli);
    let base_url =
        std::env::var("FAMCAL_API_BASE_URL").unwrap_or_else(|_| api::DEFAULT_BASE_URL.to_string());
    let cfg = match config::load_config(&config_path(cli)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("famcal: WARNING write succeeded but cache sync failed: {e}");
            return false;
        }
    };
    let groups = cfg.group_toggles();
    match sync::run_api_sync(
        &base_url,
        &default_credentials_path(),
        cfg.days_back().unwrap_or(31),
        cfg.days_forward().unwrap_or(183),
        &out,
        &lists_out,
        &groups,
        true,
    ) {
        Ok(_) => true,
        Err(e) => {
            eprintln!("famcal: WARNING write succeeded but cache sync failed: {e}");
            false
        }
    }
}

fn print_write_result(
    json: bool,
    action: &str,
    data_id: Option<serde_json::Value>,
    title: &str,
    date: &str,
    synced: bool,
) -> Result<(), String> {
    if json {
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "action": action,
                "dataID": data_id,
                "title": title,
                "date": date,
                "synced": synced,
            })
        );
    } else {
        let id_str = match &data_id {
            Some(v) => format!(
                " {}",
                match v {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                }
            ),
            None => String::new(),
        };
        println!("famcal: {action} event{id_str} \"{title}\" on {date}");
    }
    Ok(())
}

fn locate_target(
    client: &mut api::FamCalClient,
    sel: &SelectorArgs,
    today: NaiveDate,
) -> Result<api::LocatedEvent, String> {
    match (&sel.id, &sel.on, &sel.title) {
        (Some(id), None, None) => client
            .find_by_id(id, today)?
            .ok_or_else(|| format!("no event with id {id:?} found in the -31d..+183d window")),
        (None, Some(on), Some(title)) => {
            let date = parse_date_arg(on, today)?;
            let found = client.find_events(date, title)?;
            match found.len() {
                1 => Ok(found.into_iter().next().unwrap()),
                0 => Err(format!("no event matching {title:?} on {}", date_key(date))),
                n => {
                    let list = found
                        .iter()
                        .map(|f| {
                            format!(
                                "  {} {}",
                                f.data_id,
                                f.merged
                                    .get("dataTitle")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("(untitled)")
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    Err(format!(
                        "{n} events match {title:?} on {}; narrow it down with --id:\n{list}",
                        date_key(date)
                    ))
                }
            }
        }
        _ => Err("specify either --id <ID> or --on <DATE> --title <TEXT>".to_string()),
    }
}

fn merged_scalar(m: &serde_json::Map<String, serde_json::Value>, keys: &[&str]) -> Option<String> {
    for k in keys {
        match m.get(*k) {
            Some(serde_json::Value::String(s)) if !s.is_empty() => return Some(s.clone()),
            Some(serde_json::Value::Number(n)) => return Some(n.to_string()),
            _ => continue,
        }
    }
    None
}

fn merged_ms(m: &serde_json::Map<String, serde_json::Value>, keys: &[&str]) -> Option<i64> {
    for k in keys {
        if let Some(v) = m.get(*k) {
            if let Some((dt, _)) = api::parse_flexible_dt(v) {
                return Some(dt.timestamp_millis());
            }
        }
    }
    None
}

fn merged_truthy(m: &serde_json::Map<String, serde_json::Value>, key: &str) -> bool {
    match m.get(key) {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::Number(n)) => n.as_f64() == Some(1.0),
        Some(serde_json::Value::String(s)) => {
            matches!(s.trim().to_lowercase().as_str(), "true" | "1" | "yes")
        }
        _ => false,
    }
}

fn validate_repeat_args(
    repeat: &Option<String>,
    until: &Option<String>,
    count: Option<u32>,
    today: NaiveDate,
) -> Result<String, String> {
    if repeat.is_none() && (until.is_some() || count.is_some()) {
        return Err("--until/--count require --repeat".to_string());
    }
    if let Some(0) = count {
        return Err("--count must be at least 1".to_string());
    }
    let until_ms = match until {
        Some(u) => Some(parse_dt(u, today)?.timestamp_millis()),
        None => None,
    };
    api::build_rrule(repeat.as_deref().unwrap_or(""), until_ms, count)
}

fn run_add(cli: &Cli, args: &AddArgs, today: NaiveDate) -> Result<(), String> {
    if args.title.trim().is_empty() {
        return Err("title must not be empty".to_string());
    }
    let repeat = validate_repeat_args(&args.repeat, &args.until, args.count, today)?;
    let start_dt = match &args.start {
        Some(s) => parse_dt(s, today)?,
        None => local_at(today, 12, 0),
    };
    let (start_ms, end_ms) = if args.all_day {
        let sd = start_dt.date_naive();
        let ed = match &args.end {
            Some(s) => parse_dt(s, today)?.date_naive(),
            None => sd,
        };
        if ed < sd {
            return Err("end date is before start date".to_string());
        }
        (
            local_at(sd, 0, 0).timestamp_millis(),
            local_at(ed, 23, 59).timestamp_millis(),
        )
    } else {
        let end_dt = match &args.end {
            Some(s) => parse_dt(s, today)?,
            None => start_dt + Duration::hours(1),
        };
        if end_dt < start_dt {
            return Err("end is before start".to_string());
        }
        (start_dt.timestamp_millis(), end_dt.timestamp_millis())
    };
    let mut client = write_client()?;
    let who = resolve_tokens(&mut client, &args.who)?;
    let notify = resolve_tokens(&mut client, &args.notify)?;
    let mut photo_keys: Vec<String> = Vec::new();
    for p in &args.photo {
        photo_keys.push(client.upload_photo(p)?);
    }
    let w = api::EventWrite {
        title: args.title.trim().to_string(),
        content: args.note.clone().unwrap_or_default(),
        all_day: args.all_day,
        start_ms,
        end_ms,
        alarms: api::encode_reminders(&args.remind),
        notify_members: notify.join(" "),
        who_members: who.join(" "),
        private: args.private,
        file_keys: photo_keys.join(" "),
        color: api::resolve_color(args.color.as_deref()),
        repeat,
    };
    let payload = api::build_event_payload(&w);
    let resp = client.create_event(&payload)?;
    let mut data_id = api::find_key(&resp, "dataID").cloned();
    if data_id.is_none() {
        if let Ok(found) = client.find_events(start_dt.date_naive(), &args.title) {
            if let Some(f) = found.into_iter().find(|f| {
                f.merged
                    .get("dataTitle")
                    .and_then(|v| v.as_str())
                    .map(|t| t.trim() == args.title.trim())
                    .unwrap_or(false)
            }) {
                data_id = Some(f.data_id);
            }
        }
    }
    let synced = sync_after_write(cli, args.no_sync);
    print_write_result(
        args.json,
        "created",
        data_id,
        &w.title,
        &date_key(start_dt.date_naive()),
        synced,
    )
}

fn run_edit(cli: &Cli, args: &EditArgs, today: NaiveDate) -> Result<(), String> {
    if args.all_day && args.timed {
        return Err("--all-day and --timed conflict".to_string());
    }
    if args.private && args.public {
        return Err("--private and --public conflict".to_string());
    }
    if args.clear_repeat && args.repeat.is_some() {
        return Err("--clear-repeat and --repeat conflict".to_string());
    }
    let repeat_override = if args.clear_repeat {
        Some(String::new())
    } else {
        match validate_repeat_args(&args.repeat, &args.until, args.count, today) {
            Ok(r) if args.repeat.is_some() => Some(r),
            Ok(_) => None,
            Err(e) => return Err(e),
        }
    };
    let mut client = write_client()?;
    let located = locate_target(&mut client, &args.selector, today)?;
    let m = &located.merged;
    let title = match &args.new_title {
        Some(t) => {
            if t.trim().is_empty() {
                return Err("title must not be empty".to_string());
            }
            t.trim().to_string()
        }
        None => merged_scalar(m, &["dataTitle", "title", "showTitle"])
            .ok_or_else(|| "current event has no title; pass --title".to_string())?,
    };
    let content = match &args.note {
        Some(n) => n.clone(),
        None => merged_scalar(m, &["dataContent"]).unwrap_or_default(),
    };
    let all_day = if args.timed {
        false
    } else if args.all_day {
        true
    } else {
        merged_truthy(m, "evRepeatIsAllDay")
    };
    let start_ms = match &args.start {
        Some(s) => parse_dt(s, today)?.timestamp_millis(),
        None => merged_ms(m, &["evStartTime", "start", "startTime"])
            .ok_or_else(|| "current start time unknown; pass --start".to_string())?,
    };
    let end_ms = match &args.end {
        Some(s) => parse_dt(s, today)?.timestamp_millis(),
        None => merged_ms(m, &["evEndTime", "end", "endTime"]).unwrap_or(start_ms + 3_600_000),
    };
    if end_ms < start_ms {
        return Err("end is before start".to_string());
    }
    let alarms = if args.remind.is_empty() {
        merged_scalar(m, &["evAlarmsString"]).unwrap_or_else(|| "0:0:0".to_string())
    } else {
        api::encode_reminders(&args.remind)
    };
    let who = if args.who.is_empty() {
        merged_scalar(m, &["evWhoMembers"]).unwrap_or_default()
    } else {
        resolve_tokens(&mut client, &args.who)?.join(" ")
    };
    let notify = if args.notify.is_empty() {
        merged_scalar(m, &["evNotifyMembers"]).unwrap_or_default()
    } else {
        resolve_tokens(&mut client, &args.notify)?.join(" ")
    };
    let private = if args.private {
        true
    } else if args.public {
        false
    } else {
        merged_scalar(m, &["dataSpareField2"]).as_deref() == Some("1")
    };
    let merged_color = merged_scalar(m, &["evShowColor"]);
    let color = api::resolve_color(args.color.as_deref().or(merged_color.as_deref()));
    let repeat = match repeat_override {
        Some(r) => r,
        None => merged_scalar(m, &["evRepeat"]).unwrap_or_default(),
    };
    let mut file_keys = merged_scalar(m, &["dataSpareField4"]).unwrap_or_default();
    for p in &args.photo {
        let key = client.upload_photo(p)?;
        if !file_keys.is_empty() {
            file_keys.push(' ');
        }
        file_keys.push_str(&key);
    }
    let w = api::EventWrite {
        title: title.clone(),
        content,
        all_day,
        start_ms,
        end_ms,
        alarms,
        notify_members: notify,
        who_members: who,
        private,
        file_keys,
        color,
        repeat,
    };
    let payload = api::build_edit_payload(&w, &located.data_id);
    client.edit_event(&payload)?;
    let synced = sync_after_write(cli, args.no_sync);
    let start_date = Local
        .timestamp_millis_opt(start_ms)
        .single()
        .map(|dt| date_key(dt.date_naive()))
        .unwrap_or_else(|| located.date.clone());
    print_write_result(
        args.json,
        "edited",
        Some(located.data_id.clone()),
        &title,
        &start_date,
        synced,
    )
}

fn run_remove(cli: &Cli, args: &RemoveArgs, today: NaiveDate) -> Result<(), String> {
    use std::io::IsTerminal;
    if !args.yes && !std::io::stdin().is_terminal() {
        return Err(
            "refusing to delete without confirmation in a non-interactive shell: pass --yes"
                .to_string(),
        );
    }
    let mut client = write_client()?;
    let located = locate_target(&mut client, &args.selector, today)?;
    let title = merged_scalar(&located.merged, &["dataTitle", "title", "showTitle"])
        .unwrap_or_else(|| "(untitled)".to_string());
    if !args.yes {
        println!(
            "Delete event {} \"{}\" on {}?",
            located.data_id, title, located.date
        );
        print!("[y/N] ");
        std::io::stdout().flush().ok();
        let mut line = String::new();
        std::io::stdin()
            .read_line(&mut line)
            .map_err(|e| format!("reading confirmation failed: {e}"))?;
        if !matches!(line.trim().to_lowercase().as_str(), "y" | "yes") {
            println!("famcal: not deleted");
            return Ok(());
        }
    }
    client.delete_event(&located.data_id)?;
    let synced = sync_after_write(cli, args.no_sync);
    print_write_result(
        args.json,
        "deleted",
        Some(located.data_id.clone()),
        &title,
        &located.date,
        synced,
    )
}

fn print_list_result(
    json: bool,
    action: &str,
    data_id: Option<serde_json::Value>,
    title: &str,
    synced: bool,
) -> Result<(), String> {
    if json {
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "action": action,
                "dataID": data_id,
                "title": title,
                "synced": synced,
            })
        );
    } else {
        let id_str = match &data_id {
            Some(v) => format!(
                " {}",
                match v {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                }
            ),
            None => String::new(),
        };
        println!("famcal: {action}{id_str} \"{title}\"");
    }
    Ok(())
}

fn confirm_delete(yes: bool, what: &str) -> Result<bool, String> {
    use std::io::IsTerminal;
    if yes {
        return Ok(true);
    }
    if !std::io::stdin().is_terminal() {
        return Err(
            "refusing to delete without confirmation in a non-interactive shell: pass --yes"
                .to_string(),
        );
    }
    println!("{what}?");
    print!("[y/N] ");
    std::io::stdout().flush().ok();
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| format!("reading confirmation failed: {e}"))?;
    Ok(matches!(line.trim().to_lowercase().as_str(), "y" | "yes"))
}

fn load_shopping_list(cli: &Cli, selector: &str) -> Result<(String, cache::EntryData), String> {
    let loaded = load_entries(&entries_path(cli))?;
    cache::find_shopping_list(&loaded.entries_by_day, selector)
        .ok_or_else(|| format!("shopping list {selector:?} not found in cache (run `famcal sync`)"))
}

fn run_shopping_new(cli: &Cli, args: &ShoppingNewArgs, _today: NaiveDate) -> Result<(), String> {
    let title = args.title.trim();
    if title.is_empty() {
        return Err("title must not be empty".to_string());
    }
    let mut client = write_client()?;
    let payload = api::build_shopping_list_payload(title);
    let resp = client.create_event(&payload)?;
    let data_id = api::find_key(&resp, "dataID").cloned();
    let synced = sync_after_write(cli, args.no_sync);
    print_list_result(args.json, "created shopping list", data_id, title, synced)
}

fn run_shopping_add(cli: &Cli, args: &ShoppingAddArgs) -> Result<(), String> {
    let item = args.item.trim();
    if item.is_empty() {
        return Err("item must not be empty".to_string());
    }
    let (_day, list) = load_shopping_list(cli, &args.list)?;
    let list_id = list
        .id
        .clone()
        .ok_or_else(|| "shopping list has no ID in cache (run `famcal sync`)".to_string())?;
    let mut client = write_client()?;
    let payload = api::build_shopping_item_payload(&serde_json::Value::String(list_id), item);
    let resp = client.create_event(&payload)?;
    let data_id = api::find_key(&resp, "dataID").cloned();
    let synced = sync_after_write(cli, args.no_sync);
    print_list_result(
        args.json,
        "added item to shopping list",
        data_id,
        item,
        synced,
    )
}

fn run_shopping_toggle(cli: &Cli, args: &ShoppingToggleArgs) -> Result<(), String> {
    let (day, list) = load_shopping_list(cli, &args.list)?;
    let item = cache::find_shopping_item(&list, &args.item).ok_or_else(|| {
        format!(
            "item {:?} not found in shopping list {:?} (run `famcal sync`)",
            args.item, list.title
        )
    })?;
    let item_id = item
        .id
        .clone()
        .ok_or_else(|| "shopping item has no ID in cache (run `famcal sync`)".to_string())?;
    let done = item.done == Some(true) || item.status == Some(1);
    let date = NaiveDate::parse_from_str(&day, "%Y-%m-%d")
        .map_err(|e| format!("bad cache day {day:?}: {e}"))?;
    let mut client = write_client()?;
    let detail = client.fetch_record_detail(date, &item_id)?.ok_or_else(|| {
        format!("could not fetch live record for item {item_id} (run `famcal sync` and retry)")
    })?;
    let payload =
        api::build_item_status_edit(&detail, &serde_json::Value::String(item_id.clone()), !done);
    client.edit_event(&payload)?;
    let synced = sync_after_write(cli, args.no_sync);
    print_list_result(
        args.json,
        if done {
            "unchecked item"
        } else {
            "checked item"
        },
        Some(serde_json::Value::String(item_id)),
        &item.title,
        synced,
    )
}

fn run_shopping_remove(cli: &Cli, args: &ShoppingRemoveArgs) -> Result<(), String> {
    let (_day, list) = load_shopping_list(cli, &args.list)?;
    let list_id = list
        .id
        .clone()
        .ok_or_else(|| "shopping list has no ID in cache (run `famcal sync`)".to_string())?;
    let mut client = write_client()?;
    if let Some(item_selector) = &args.item {
        let item = cache::find_shopping_item(&list, item_selector).ok_or_else(|| {
            format!(
                "item {:?} not found in shopping list {:?} (run `famcal sync`)",
                item_selector, list.title
            )
        })?;
        let item_id = item
            .id
            .clone()
            .ok_or_else(|| "shopping item has no ID in cache (run `famcal sync`)".to_string())?;
        let what = format!(
            "Delete item {:?} from shopping list {:?}",
            item.title, list.title
        );
        if !confirm_delete(args.yes, &what)? {
            println!("famcal: not deleted");
            return Ok(());
        }
        client.delete_event(&serde_json::Value::String(item_id.clone()))?;
        let synced = sync_after_write(cli, args.no_sync);
        return print_list_result(
            args.json,
            "deleted shopping item",
            Some(serde_json::Value::String(item_id)),
            &item.title,
            synced,
        );
    }
    let what = format!("Delete shopping list {:?}", list.title);
    if !confirm_delete(args.yes, &what)? {
        println!("famcal: not deleted");
        return Ok(());
    }
    client.delete_event(&serde_json::Value::String(list_id.clone()))?;
    let synced = sync_after_write(cli, args.no_sync);
    print_list_result(
        args.json,
        "deleted shopping list",
        Some(serde_json::Value::String(list_id)),
        &list.title,
        synced,
    )
}

fn run_memo_add(cli: &Cli, args: &MemoAddArgs, today: NaiveDate) -> Result<(), String> {
    let text = args.text.trim();
    if text.is_empty() {
        return Err("memo text must not be empty".to_string());
    }
    let mut client = write_client()?;
    let payload = api::build_memo_payload(text, &date_key(today));
    let resp = client.create_event(&payload)?;
    let data_id = api::find_key(&resp, "dataID").cloned();
    let synced = sync_after_write(cli, args.no_sync);
    let title = text.lines().next().unwrap_or("").trim();
    print_list_result(args.json, "created memo", data_id, title, synced)
}

fn run_memo_remove(cli: &Cli, args: &MemoRemoveArgs) -> Result<(), String> {
    let loaded = load_entries(&entries_path(cli))?;
    let (_day, memo) =
        cache::find_memo(&loaded.entries_by_day, &args.selector).ok_or_else(|| {
            format!(
                "memo {:?} not found in cache (run `famcal sync`)",
                args.selector
            )
        })?;
    let memo_id = memo
        .id
        .clone()
        .ok_or_else(|| "memo has no ID in cache (run `famcal sync`)".to_string())?;
    let what = format!("Delete memo {:?}", memo.title);
    if !confirm_delete(args.yes, &what)? {
        println!("famcal: not deleted");
        return Ok(());
    }
    let mut client = write_client()?;
    client.delete_event(&serde_json::Value::String(memo_id.clone()))?;
    let synced = sync_after_write(cli, args.no_sync);
    print_list_result(
        args.json,
        "deleted memo",
        Some(serde_json::Value::String(memo_id)),
        &memo.title,
        synced,
    )
}

fn run_notify_cmd(cli: &Cli, args: &NotifyArgs) -> Result<(), String> {
    let cache = cache_path(cli);
    let state_path = match &args.state {
        Some(p) => p.clone(),
        None => match cache.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join("notify-state.json"),
            _ => PathBuf::from("notify-state.json"),
        },
    };
    let outcome = notify::run(&cache, &state_path, i64::from(args.lead), args.dry_run)?;
    if args.json {
        println!(
            "{}",
            serde_json::json!({
                "sent": outcome.sent,
                "failed": outcome.failed,
                "dryRun": outcome.dry_run,
                "noCache": outcome.no_cache,
                "stateSaveFailed": outcome.save_failed,
                "due": outcome.due,
            })
        );
    } else if outcome.no_cache {
        println!(
            "famcal-notify: no usable cache at {} (sync first?); nothing to do",
            cache.display()
        );
    } else {
        if outcome.dry_run {
            for ev in &outcome.due {
                println!(
                    "famcal-notify: would notify: {} starts at {} (in {}m)",
                    ev.title,
                    ev.start.as_deref().unwrap_or(""),
                    ev.minutes_until
                );
            }
        }
        println!("famcal-notify: {} notification(s) sent", outcome.sent);
        if outcome.failed > 0 {
            eprintln!(
                "famcal-notify: WARNING {} notification(s) failed to send",
                outcome.failed
            );
        }
    }
    // Python parity: any failed send (or failed state save) exits 1.
    if outcome.failed > 0 || outcome.save_failed {
        std::io::stdout().flush().ok();
        std::process::exit(1);
    }
    Ok(())
}

fn run_members(json: bool) -> Result<(), String> {
    let mut client = write_client()?;
    let members = client.list_members()?;
    if json {
        let text = serde_json::to_string_pretty(&members)
            .map_err(|e| format!("failed to serialize output: {e}"))?;
        println!("{text}");
    } else if members.is_empty() {
        println!("No members found");
    } else {
        for m in &members {
            println!("{} <{}>", m.name, m.email);
        }
    }
    Ok(())
}

fn run_export(cli: &Cli, args: &ExportArgs, today: NaiveDate) -> Result<(), String> {
    let from = args
        .from
        .as_deref()
        .map(|s| parse_date_arg(s, today))
        .transpose()?;
    let to = args
        .to
        .as_deref()
        .map(|s| parse_date_arg(s, today))
        .transpose()?;
    if let (Some(f), Some(t)) = (from, to) {
        if f > t {
            return Err(format!(
                "--from {} is after --to {}",
                date_key(f),
                date_key(t)
            ));
        }
    }
    let c = load(cli)?;
    let lo = from.map(date_key);
    let hi = to.map(date_key);
    let occs: Vec<Occurrence> = flatten(&c.events_by_day)
        .into_iter()
        .filter(|o| lo.as_ref().map(|l| &o.date >= l).unwrap_or(true))
        .filter(|o| hi.as_ref().map(|h| &o.date <= h).unwrap_or(true))
        .collect();
    let body = ics::render_ics(&occs, &Utc::now());
    match &args.out {
        Some(path) => {
            std::fs::write(path, &body)
                .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        }
        None => {
            print!("{body}");
            std::io::stdout().flush().ok();
        }
    }
    Ok(())
}

fn run_man(args: &ManArgs) -> Result<(), String> {
    use clap::CommandFactory;
    let cmd = Cli::command();
    let render = |c: clap::Command| -> Result<Vec<u8>, String> {
        let mut buf = Vec::new();
        clap_mangen::Man::new(c)
            .render(&mut buf)
            .map_err(|e| format!("failed to render man page: {e}"))?;
        Ok(buf)
    };
    match &args.out {
        None => {
            let buf = render(cmd)?;
            std::io::stdout()
                .write_all(&buf)
                .map_err(|e| format!("cannot write man page: {e}"))?;
        }
        Some(dir) => {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
            let write_page = |name: &str, bytes: &[u8]| -> Result<(), String> {
                let path = dir.join(format!("famcal{name}.1"));
                std::fs::write(&path, bytes)
                    .map_err(|e| format!("cannot write {}: {e}", path.display()))
            };
            write_page("", &render(cmd.clone())?)?;
            for sub in cmd.get_subcommands() {
                let name = sub.get_name();
                if name == "help" {
                    continue;
                }
                write_page(&format!("-{name}"), &render(sub.clone())?)?;
            }
        }
    }
    Ok(())
}

fn run_doctor(cli: &Cli, args: &DoctorArgs) -> Result<(), String> {
    let mut checks: Vec<serde_json::Value> = Vec::new();
    let mut any_fail = false;
    let mut push = |name: &str, status: &str, message: String| {
        if status == "FAIL" {
            any_fail = true;
        }
        checks.push(serde_json::json!({"name": name, "status": status, "message": message}));
    };

    let cache = cache_path(cli);
    match load_cache(&cache) {
        Ok(c) => {
            push(
                "events cache",
                "PASS",
                format!(
                    "{} occurrence(s), {}..{}",
                    c.total(),
                    c.first_date().unwrap_or("-"),
                    c.last_date().unwrap_or("-")
                ),
            );
            match &c.generated_at {
                Some(ts) => {
                    let age_h = chrono::DateTime::parse_from_rfc3339(ts)
                        .map(|t| (Local::now().timestamp() - t.timestamp()) / 3600)
                        .unwrap_or(-1);
                    if age_h < 0 {
                        push(
                            "cache freshness",
                            "WARN",
                            format!("unparseable generatedAt {ts:?}"),
                        );
                    } else if age_h > 48 {
                        push(
                            "cache freshness",
                            "WARN",
                            format!("cache is {age_h}h old (daily sync expected)"),
                        );
                    } else {
                        push("cache freshness", "PASS", format!("generated {age_h}h ago"));
                    }
                }
                None => push("cache freshness", "WARN", "no generatedAt timestamp".into()),
            }
        }
        Err(e) => push("events cache", "FAIL", e),
    }
    let lists = entries_path(cli);
    match load_entries(&lists) {
        Ok(l) => push("lists cache", "PASS", format!("{} entr(y/ies)", l.total())),
        Err(_) => push(
            "lists cache",
            "WARN",
            format!(
                "no entries cache at {} (run `famcal sync`)",
                lists.display()
            ),
        ),
    }
    let cfg_path = config_path(cli);
    let toggles = match config::load_config(&cfg_path) {
        Ok(cfg) => {
            if cfg_path.exists() {
                push(
                    "config file",
                    "PASS",
                    format!("parsed {}", cfg_path.display()),
                );
            } else {
                push("config file", "PASS", "absent — built-in defaults".into());
            }
            cfg.group_toggles()
        }
        Err(e) => {
            push("config file", "FAIL", e);
            config::GroupToggles::default()
        }
    };
    let img_dir = images_dir_for(&entries_path(cli));
    if toggles.images {
        let n = std::fs::read_dir(&img_dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .filter(|e| e.path().is_file())
                    .count()
            })
            .unwrap_or(0);
        if n > 0 {
            push(
                "images",
                "PASS",
                format!("{n} image(s) in {}", img_dir.display()),
            );
        } else {
            push(
                "images",
                "WARN",
                "no images pulled yet (run `famcal sync` or `famcal images`)".into(),
            );
        }
    } else {
        push("images", "PASS", "disabled by config".into());
    }
    if toggles.images {
        let photo_dir = entries_path(cli)
            .parent()
            .map(|p| p.join("photos"))
            .unwrap_or_else(|| std::path::PathBuf::from("photos"));
        let refs = load_cache(&cache_path(cli))
            .map(|c| {
                let mut seen: Vec<&String> = Vec::new();
                for ev in c.events_by_day.values().flatten() {
                    for ph in &ev.photos {
                        if !seen.contains(&ph) {
                            seen.push(ph);
                        }
                    }
                }
                seen.len()
            })
            .unwrap_or(0);
        let files = std::fs::read_dir(&photo_dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .filter(|e| e.path().is_file())
                    .count()
            })
            .unwrap_or(0);
        if refs == 0 {
            push("event photos", "PASS", "none referenced by events".into());
        } else if files >= refs {
            push(
                "event photos",
                "PASS",
                format!("{files} photo file(s) for {refs} referenced"),
            );
        } else {
            push(
                "event photos",
                "WARN",
                format!("{files}/{refs} photo(s) pulled (run `famcal sync`)"),
            );
        }
    } else {
        push("event photos", "PASS", "disabled by config".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Some(parent) = cache.parent() {
            let mode = std::fs::metadata(parent)
                .map(|m| m.permissions().mode() & 0o777)
                .unwrap_or(0);
            if mode == 0o700 {
                push("cache dir permissions", "PASS", "0700".into());
            } else {
                push(
                    "cache dir permissions",
                    "WARN",
                    format!("{mode:o} (expected 0700)"),
                );
            }
        }
    }

    let creds_path = default_credentials_path();
    let env_set = std::env::var_os("FAMCAL_EMAIL").is_some_and(|v| !v.is_empty())
        && std::env::var_os("FAMCAL_PASSWORD").is_some_and(|v| !v.is_empty());
    let tool_found = api::secret_tool_found();
    let keyring = tool_found && api::keyring_present();
    let file_present = creds_path.exists();
    let configured = api::load_credentials(&creds_path).is_some();
    push(
        "credentials configured",
        if configured { "PASS" } else { "FAIL" },
        if configured {
            format!(
                "sources: env={}, keyring={}, file fallback={}",
                env_set, keyring, file_present
            )
        } else {
            "none found — run `famcal sync --store-credentials`".into()
        },
    );
    push(
        "secret-tool",
        if tool_found { "PASS" } else { "WARN" },
        if tool_found {
            "on PATH".into()
        } else {
            "not on PATH (keyring unavailable; file fallback only)".into()
        },
    );
    push(
        "keyring entry",
        if keyring { "PASS" } else { "WARN" },
        if keyring {
            "present".into()
        } else {
            "absent (env/file fallback applies)".into()
        },
    );

    if args.online {
        match write_client() {
            Ok(mut client) => match client.list_members() {
                Ok(m) => push(
                    "portal API (online)",
                    "PASS",
                    format!("login ok, {} member(s)", m.len()),
                ),
                Err(e) => push("portal API (online)", "FAIL", e),
            },
            Err(e) => push("portal API (online)", "FAIL", e),
        }
    }

    if args.json {
        println!("{}", serde_json::json!({"ok": !any_fail, "checks": checks}));
    } else {
        for c in &checks {
            println!(
                "{} {}: {}",
                c["status"].as_str().unwrap_or("?"),
                c["name"].as_str().unwrap_or("?"),
                c["message"].as_str().unwrap_or("?")
            );
        }
    }
    if any_fail {
        std::io::stdout().flush().ok();
        std::process::exit(1);
    }
    Ok(())
}

fn run_config_cmd(cli: &Cli, json: bool) -> Result<(), String> {
    let path = config_path(cli);
    let cfg = config::load_config(&path)?;
    let t = cfg.group_toggles();
    let days_back = cfg.days_back().unwrap_or(31);
    let days_forward = cfg.days_forward().unwrap_or(183);
    if json {
        println!(
            "{}",
            serde_json::json!({
                "config": path.display().to_string(),
                "exists": path.exists(),
                "groups": {
                    "events": t.events,
                    "birthdays": t.birthdays,
                    "shopping": t.shopping,
                    "tasks": t.task,
                    "notes": t.memo,
                    "trips": t.trip,
                    "recipes": t.recipes,
                    "images": t.images,
                },
                "sync": {"daysBack": days_back, "daysForward": days_forward},
            })
        );
    } else {
        println!(
            "# effective config ({}: {})",
            path.display(),
            if path.exists() {
                "loaded"
            } else {
                "missing — defaults"
            }
        );
        println!("[groups]");
        println!("events = {}", t.events);
        println!("birthdays = {}", t.birthdays);
        println!("shopping = {}", t.shopping);
        println!("tasks = {}", t.task);
        println!("notes = {}", t.memo);
        println!("trips = {}", t.trip);
        println!("recipes = {}", t.recipes);
        println!("images = {}", t.images);
        println!("[sync]");
        println!("days-back = {days_back}");
        println!("days-forward = {days_forward}");
    }
    Ok(())
}

fn run_images(cli: &Cli, json: bool) -> Result<(), String> {
    let cfg = config::load_config(&config_path(cli))?;
    let dir = images_dir_for(&entries_path(cli));
    if !cfg.group_toggles().images {
        if json {
            println!(
                "{}",
                serde_json::json!({"enabled": false, "count": 0, "changed": 0, "dir": dir.display().to_string()})
            );
        } else {
            println!("famcal: images disabled by config (groups.images = false)");
        }
        return Ok(());
    }
    let mut client = write_client()?;
    let (changed, count) = sync::pull_images(&mut client, &dir)?;
    if json {
        println!(
            "{}",
            serde_json::json!({
                "enabled": true,
                "count": count,
                "changed": changed.len(),
                "dir": dir.display().to_string(),
                "files": changed.iter().map(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()).collect::<Vec<_>>(),
            })
        );
    } else if changed.is_empty() {
        println!(
            "famcal: images up to date ({count} image(s) in {})",
            dir.display()
        );
    } else {
        for p in &changed {
            println!("famcal: updated {}", p.display());
        }
        println!("famcal: {count} image(s) in {}", dir.display());
    }
    Ok(())
}

fn run_sync(cli: &Cli, args: &SyncArgs) -> Result<(), String> {
    let credentials_path = args
        .credentials
        .clone()
        .unwrap_or_else(default_credentials_path);
    if args.store_credentials {
        return store_credentials(&credentials_path);
    }
    let cfg = config::load_config(&config_path(cli))?;
    let groups = cfg.group_toggles();
    let days_back = args
        .days_back
        .map(i64::from)
        .or_else(|| cfg.days_back())
        .unwrap_or(31);
    let days_forward = args
        .days_forward
        .map(i64::from)
        .or_else(|| cfg.days_forward())
        .unwrap_or(183);
    let out = args
        .out
        .clone()
        .or_else(|| cli.cache.clone())
        .unwrap_or_else(default_cache_path);
    let base_url = args
        .api_base_url
        .clone()
        .or_else(|| std::env::var("FAMCAL_API_BASE_URL").ok())
        .unwrap_or_else(|| api::DEFAULT_BASE_URL.to_string());
    let lists_out = entries_path_for(cli, &out);
    let outcome = sync::run_api_sync(
        &base_url,
        &credentials_path,
        days_back,
        days_forward,
        &out,
        &lists_out,
        &groups,
        !args.no_autocommit,
    )?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&outcome)
                .map_err(|e| format!("failed to serialize output: {e}"))?
        );
    } else {
        if outcome.changed {
            println!(
                "famcal: wrote {} occurrence(s) on {} day(s) to {} (source: {})",
                outcome.count,
                outcome.days,
                outcome.out.display(),
                outcome.source
            );
        } else {
            println!(
                "famcal: events unchanged ({} occurrence(s)); cache not rewritten",
                outcome.count
            );
        }
        if outcome.lists_changed {
            println!(
                "famcal: wrote {} entr(y/ies) on {} day(s) to {} (source: {})",
                outcome.lists_count,
                outcome.lists_days,
                outcome.lists_out.display(),
                outcome.source
            );
        }
        if outcome.images_changed {
            println!(
                "famcal: updated {} image(s) in {}",
                outcome.images_count,
                outcome.images_dir.display()
            );
        }
        if outcome.photos_changed {
            println!(
                "famcal: updated {} photo(s) in {}",
                outcome.photos_count,
                outcome.photos_dir.display()
            );
        }
        if outcome.committed {
            if let Some(parent) = outcome.out.parent() {
                println!(
                    "famcal: committed calendar copy in {} git repo",
                    parent.display()
                );
            }
        }
    }
    Ok(())
}

fn main() {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => std::process::exit(0),
        Err(e) => {
            eprintln!("famcal: ERROR {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::decode_reminders;

    #[test]
    fn decode_portal_reminder_offsets() {
        assert_eq!(decode_reminders("0:0:-30"), "30m before");
        assert_eq!(decode_reminders("-1:-9:0"), "1d 9h before");
        assert_eq!(decode_reminders("0:-2:0"), "2h before");
        assert_eq!(decode_reminders("0:0:-5 -1:0:0"), "5m before, 1d before");
        assert_eq!(decode_reminders("0:0:0"), "0m before");
        assert_eq!(decode_reminders("garbage"), "garbage");
    }
}

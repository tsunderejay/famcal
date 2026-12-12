//! famcal — FamCal calendar CLI for scripts.
//!
//! Get commands read the local JSON cache (written by `famcal sync`,
//! default `~/.local/share/famcal/events.json` — the same file the
//! Omarchy clock plugin reads) and never touch the network. `--json`
//! on every get command prints a stable machine-readable shape:
//!
//! ```json
//! [{"date":"2026-12-13","title":"Example tea","start":"12:30",
//!   "end":"13:30","allDay":false,"location":""}]
//! ```
//!
//! Exit codes: 0 = success (including empty results), 1 = runtime
//! error (missing/corrupt cache, bad date argument, sync failure),
//! 2 = command-line usage error (clap).

mod api;
mod cache;
mod notify;
mod sync;

use cache::*;
use chrono::{DateTime, Duration, Local, NaiveDate, TimeZone};
use clap::{Parser, Subcommand, ValueEnum};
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

    #[command(subcommand)]
    command: Command,
}

/// Shared options for the non-event read commands.
#[derive(clap::Args, Debug)]
struct KindArgs {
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
    /// Create a new calendar event (then refresh the caches).
    Add(AddArgs),
    /// Edit an existing event by ID or by day+title match.
    Edit(EditArgs),
    /// Delete an event by ID or by day+title match (asks first unless --yes).
    Remove(RemoveArgs),
    /// Send a desktop notification 30 minutes before each upcoming timed event.
    Notify(NotifyArgs),
    /// Refresh the caches from the FamCal portal API (read-only).
    Sync(SyncArgs),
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

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Source {
    /// API if credentials are configured (ICS fallback not ported yet).
    #[default]
    Auto,
    Api,
    Ics,
}

#[derive(clap::Args, Debug)]
struct SyncArgs {
    /// Data source.
    #[arg(long, value_enum, default_value_t = Source::Auto)]
    source: Source,
    /// Days into the past to fetch.
    #[arg(long, default_value_t = 31, value_name = "DAYS")]
    days_back: u32,
    /// Days into the future to fetch.
    #[arg(long, default_value_t = 183, value_name = "DAYS")]
    days_forward: u32,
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
    format!("{} {:<14} {}{}", o.date, when, o.title, loc)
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
    let entries = entries_of_kind(&loaded.entries_by_day, kind, from, to);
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
        Command::Status { json } => status(&cli, *json),
        Command::Add(args) => run_add(&cli, args, today),
        Command::Edit(args) => run_edit(&cli, args, today),
        Command::Remove(args) => run_remove(&cli, args, today),
        Command::Notify(args) => run_notify_cmd(&cli, args),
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
    match sync::run_api_sync(
        &base_url,
        &default_credentials_path(),
        31,
        183,
        &out,
        &lists_out,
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
        file_keys: String::new(),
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
        file_keys: merged_scalar(m, &["dataSpareField4"]).unwrap_or_default(),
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

fn run_sync(cli: &Cli, args: &SyncArgs) -> Result<(), String> {
    let credentials_path = args
        .credentials
        .clone()
        .unwrap_or_else(default_credentials_path);
    if args.store_credentials {
        return store_credentials(&credentials_path);
    }
    if args.source == Source::Ics {
        return Err(
            "ICS source not yet ported to the Rust CLI; --source api is supported".to_string(),
        );
    }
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
        i64::from(args.days_back),
        i64::from(args.days_forward),
        &out,
        &lists_out,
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

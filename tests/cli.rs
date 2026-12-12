use chrono::{Duration, Local, NaiveDate};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_cache(tag: &str, json: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "famcal-cli-test-{}-{}-{tag}-{nanos}",
        std::process::id(),
        n
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("events.json");
    std::fs::write(&path, json).unwrap();
    path
}

fn run(args: &[&str], cache: &PathBuf) -> Output {
    Command::new(env!("CARGO_BIN_EXE_famcal"))
        .arg("--cache")
        .arg(cache)
        .args(args)
        .output()
        .unwrap()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn key(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

/// Fixture relative to today: yesterday (ended), today (all-day + timed
/// spanning the whole day), tomorrow (timed with a location).
fn fixture() -> String {
    let today = Local::now().date_naive();
    let y = key(today - Duration::days(1));
    let t = key(today);
    let tm = key(today + Duration::days(1));
    format!(
        r#"{{"version":1,"generatedAt":"2026-12-11T20:57:28+00:00","source":"famcal-api","count":4,
          "eventsByDay":{{
            "{y}":[{{"title":"Yesterday done","start":"09:00","end":"10:00","allDay":false,"location":""}}],
            "{t}":[
              {{"title":"Today all day","start":null,"end":null,"allDay":true,"location":""}},
              {{"title":"Today ongoing","start":"00:00","end":"23:59","allDay":false,"location":"Office"}}
            ],
            "{tm}":[{{"title":"Tomorrow tea","start":"12:30","end":"13:30","allDay":false,"location":"Somewhere"}}]
          }}}}"#
    )
}

#[test]
fn today_and_on_and_between() {
    let cache = temp_cache("today", &fixture());
    let out = run(&["today"], &cache);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s = stdout(&out);
    assert!(s.contains("Today all day"), "today output: {s}");
    assert!(s.contains("Today ongoing"), "today output: {s}");
    assert!(!s.contains("Tomorrow tea"), "today output: {s}");
    assert!(!s.contains("Yesterday done"), "today output: {s}");

    let out = run(&["today", "--json"], &cache);
    let v: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(v.as_array().unwrap().len(), 2);
    assert_eq!(v[0]["allDay"], serde_json::json!(true));

    let tomorrow = Local::now().date_naive() + Duration::days(1);
    let out = run(&["on", &key(tomorrow), "--json"], &cache);
    let v: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(v[0]["title"], "Tomorrow tea");
    assert_eq!(v[0]["date"], key(tomorrow));

    // `tomorrow` keyword and the `date` alias.
    let out = run(&["date", "tomorrow"], &cache);
    assert!(stdout(&out).contains("Tomorrow tea"));

    let today = Local::now().date_naive();
    let yesterday = today - Duration::days(1);
    let out = run(&["between", &key(yesterday), &key(today)], &cache);
    let s = stdout(&out);
    assert!(s.contains("Yesterday done") && s.contains("Today ongoing") && !s.contains("Tomorrow"));
}

#[test]
fn next_upcoming_search_status() {
    let cache = temp_cache("next", &fixture());
    let out = run(&["next", "--json"], &cache);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    // All-day today has startMin 0, so it wins over the all-day-long timed event.
    assert_eq!(v["title"], "Today all day");

    let out = run(&["upcoming", "--days", "2"], &cache);
    let s = stdout(&out);
    assert!(s.contains("Tomorrow tea"), "upcoming: {s}");
    assert!(!s.contains("Yesterday"), "upcoming: {s}");

    let out = run(&["search", "somewhere"], &cache);
    assert!(
        stdout(&out).contains("Tomorrow tea"),
        "search: {}",
        stdout(&out)
    );
    let out = run(&["search", "nomatchxyz", "--json"], &cache);
    assert_eq!(stdout(&out).trim(), "[]");

    let out = run(&["status", "--json"], &cache);
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(v["exists"], serde_json::json!(true));
    assert_eq!(v["count"], serde_json::json!(4));
    assert_eq!(v["source"], "famcal-api");
}

#[test]
fn missing_cache_and_bad_args_fail() {
    let dir = std::env::temp_dir().join(format!("famcal-cli-test-missing-{}", std::process::id()));
    let cache = dir.join("nope.json");
    let out = run(&["today"], &cache);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("famcal sync"), "stderr: {err}");

    // Status still succeeds and reports exists:false.
    let out = run(&["status", "--json"], &cache);
    assert!(
        out.status.success(),
        "status stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(v["exists"], serde_json::json!(false));

    let cache = temp_cache("badargs", &fixture());
    let out = run(&["on", "next friday"], &cache);
    assert!(!out.status.success());
    let out = run(&["upcoming", "--days", "0"], &cache);
    assert!(!out.status.success());
    let today = Local::now().date_naive();
    let tomorrow = today + Duration::days(1);
    let out = run(&["between", &key(tomorrow), &key(today)], &cache);
    assert!(!out.status.success());
}

fn entries_fixture() -> String {
    let today = Local::now().date_naive();
    let t = key(today);
    let tm = key(today + Duration::days(1));
    format!(
        r#"{{"version":1,"generatedAt":"2026-12-11T20:57:28+00:00","source":"famcal-api","count":3,
          "entriesByDay":{{
            "{t}":[
              {{"kind":"shopping","id":"5","title":"Groceries","start":null,"end":null,"allDay":true,
                "status":10,
                "items":[{{"id":"51","title":"Milk"}},{{"id":"52","title":"Eggs","status":1}}]}},
              {{"kind":"task","id":"9","title":"Trip prep","start":"09:00","end":null,"allDay":false,
                "status":0,"priority":2,
                "items":[{{"id":"91","title":"Book train","status":1}}]}}
            ],
            "{tm}":[
              {{"kind":"memo","id":"3","title":"Call plumber","start":null,"end":null,"allDay":true,
                "content":"Call plumber\nAsk about prices."}}
            ]
          }}}}"#
    )
}

#[test]
fn entries_commands_read_lists_cache() {
    // --lists-cache points straight at the fixture; --cache stays default-unused.
    let entries = temp_cache("lists", &entries_fixture());
    let run_lists = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_famcal"))
            .arg("--lists-cache")
            .arg(&entries)
            .args(args)
            .output()
            .unwrap()
    };

    let out = run_lists(&["shopping"]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s = stdout(&out);
    assert!(
        s.contains("Groceries") && s.contains("Milk"),
        "shopping: {s}"
    );
    assert!(s.contains("[x] Eggs"), "shopping done marker: {s}");

    let out = run_lists(&["shopping", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(v[0]["kind"], "shopping");
    assert_eq!(v[0]["id"], "5");
    assert_eq!(v[0]["items"][0]["title"], "Milk");
    assert_eq!(v[0]["items"][1]["done"], serde_json::json!(true));

    let out = run_lists(&["tasks"]);
    let s = stdout(&out);
    assert!(
        s.contains("Trip prep") && s.contains("[x] Book train"),
        "tasks: {s}"
    );

    let out = run_lists(&["notes", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(v[0]["kind"], "memo");
    assert!(v[0]["content"]
        .as_str()
        .unwrap()
        .contains("Ask about prices"));

    let out = run_lists(&["trips"]);
    assert!(out.status.success());
    assert_eq!(stdout(&out).trim(), "No trips");

    let out = run_lists(&["recipes", "--json"]);
    assert_eq!(stdout(&out).trim(), "[]");

    // Range filtering: tomorrow's note excluded when bounded to today only.
    let today = Local::now().date_naive();
    let out = run_lists(&[
        "notes",
        "--from",
        &key(today),
        "--to",
        &key(today),
        "--json",
    ]);
    assert_eq!(stdout(&out).trim(), "[]");

    // Missing lists cache: error with sync guidance.
    let missing = entries.with_file_name("no-lists.json");
    let out = Command::new(env!("CARGO_BIN_EXE_famcal"))
        .arg("--lists-cache")
        .arg(&missing)
        .args(["shopping"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("famcal sync"));
}

#[test]
fn notify_missing_cache_and_dry_run() {
    let run_notify = |cache: &PathBuf, state: &PathBuf, extra: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_famcal"));
        cmd.arg("--cache")
            .arg(cache)
            .arg("notify")
            .arg("--state")
            .arg(state);
        cmd.args(extra).output().unwrap()
    };

    // Missing cache: exit 0, nothing-to-do message, no state written.
    let seed = temp_cache("nmiss", "{}");
    let missing = seed.with_file_name("missing-events.json");
    let state = seed.with_file_name("notify-state.json");
    let out = run_notify(&missing, &state, &[]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout(&out).contains("nothing to do"),
        "out: {}",
        stdout(&out)
    );
    assert!(!state.exists());

    // Dry-run: event starting in ~10 minutes is reported, nothing sent,
    // no state file written.
    let start = Local::now() + Duration::minutes(10);
    let fixture = format!(
        r#"{{"version":1,"eventsByDay":{{"{}":[{{"title":"Due test","start":"{}","end":"{}","allDay":false,"location":"Lab"}}]}}}}"#,
        key(start.date_naive()),
        start.format("%H:%M"),
        start.format("%H:%M")
    );
    let cache = temp_cache("ndry", &fixture);
    let state = cache.with_file_name("notify-state.json");
    let out = run_notify(&cache, &state, &["--dry-run", "--json"]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(v["sent"], serde_json::json!(0));
    assert_eq!(v["failed"], serde_json::json!(0));
    assert_eq!(v["due"][0]["title"], "Due test");
    let mins = v["due"][0]["minutesUntil"].as_i64().unwrap_or(-1);
    assert!((8..=10).contains(&mins), "minutes_until={mins}");
    assert!(!state.exists(), "dry-run must not write state");
}

#[test]
fn write_validation_paths_fail_before_network() {
    let run_bin = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_famcal"))
            .args(args)
            .output()
            .unwrap()
    };
    // Bad recurrence frequency.
    let out = run_bin(&["add", "X", "--repeat", "hourly"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("invalid repeat"));
    // --until without --repeat.
    let out = run_bin(&["add", "X", "--until", "2027-01-01"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--until/--count require --repeat"));
    // Bad start datetime.
    let out = run_bin(&["add", "X", "--start", "next friday"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("invalid datetime"));
    // Empty title.
    let out = run_bin(&["add", "  "]);
    assert!(!out.status.success());
    // Conflicting edit flags.
    let out = run_bin(&["edit", "--id", "1", "--all-day", "--timed"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("conflict"));
    // Delete without --yes in a piped (non-terminal) shell refuses early.
    let out = run_bin(&["remove", "--id", "123"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--yes"));
}

#[test]
fn config_command_and_bad_config() {
    let dir = std::env::temp_dir().join(format!("famcal-cfg-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = dir.join("config.toml");
    std::fs::write(&cfg, "[groups]\nshopping = false\nimages = false\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_famcal"))
        .arg("--config")
        .arg(&cfg)
        .args(["config", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(v["groups"]["shopping"], serde_json::json!(false));
    assert_eq!(v["groups"]["images"], serde_json::json!(false));
    assert_eq!(v["groups"]["events"], serde_json::json!(true));

    // Invalid config fails sync before any network use.
    std::fs::write(&cfg, "[groups]\nbogus = true\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_famcal"))
        .arg("--config")
        .arg(&cfg)
        .args(["sync"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("invalid config"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn export_completions_man_doctor() {
    let cache = temp_cache("export", &fixture());
    let run_c = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_famcal"))
            .arg("--cache")
            .arg(&cache)
            .args(args)
            .output()
            .unwrap()
    };
    let out = run_c(&["export"]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s = stdout(&out);
    assert!(
        s.contains("BEGIN:VCALENDAR") && s.contains("BEGIN:VEVENT"),
        "export: {s}"
    );
    assert!(s.contains("Today ongoing"), "export: {s}");

    let out = Command::new(env!("CARGO_BIN_EXE_famcal"))
        .args(["completions", "bash"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(stdout(&out).contains("famcal"), "completions output empty");

    let out = Command::new(env!("CARGO_BIN_EXE_famcal"))
        .args(["man"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(stdout(&out).contains("famcal"), "man output empty");

    // Doctor: structure only (credential checks are machine-dependent).
    let out = run_c(&["doctor", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    let checks = v["checks"].as_array().expect("checks array");
    assert!(checks
        .iter()
        .any(|c| c["name"] == "events cache" && c["status"] == "PASS"));
}

#[test]
fn serve_smoke() {
    use std::io::{Read, Write};
    let cache = temp_cache("serve-events", &fixture());
    let lists = temp_cache("serve-lists", &entries_fixture());
    let port = 21000 + (std::process::id() % 10000);
    let mut child = Command::new(env!("CARGO_BIN_EXE_famcal"))
        .arg("--cache")
        .arg(&cache)
        .arg("--lists-cache")
        .arg(&lists)
        .args(["serve", "--port", &port.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut body = String::new();
    for _ in 0..50 {
        match std::net::TcpStream::connect(("127.0.0.1", port as u16)) {
            Ok(mut stream) => {
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                    .ok();
                let _ = write!(
                    stream,
                    "GET /today HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
                );
                let mut buf = String::new();
                if stream.read_to_string(&mut buf).is_ok() && buf.contains("Today all day") {
                    body = buf;
                    break;
                }
            }
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(100)),
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    assert!(body.contains("200"), "serve response: {body}");
    assert!(body.contains("Today all day"), "serve /today body: {body}");
}

#[test]
fn help_lists_commands() {
    let out = Command::new(env!("CARGO_BIN_EXE_famcal"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(out.status.success());
    let s = stdout(&out);
    for cmd in [
        "today",
        "next",
        "upcoming",
        "search",
        "status",
        "shopping",
        "tasks",
        "notes",
        "trips",
        "recipes",
        "add",
        "edit",
        "remove",
        "notify",
        "members",
        "export",
        "serve",
        "doctor",
        "completions",
        "man",
        "sync",
    ] {
        assert!(s.contains(cmd), "help missing {cmd}: {s}");
    }
}

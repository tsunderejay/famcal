# famcal

A Rust CLI for FamCal: sync events from the (unofficial, reverse-engineered)
FamCal portal API into a local JSON cache, and query that cache with simple
get commands designed for scripts. It centralizes the FamCal logic that
formerly lived in the Omarchy clock plugin (`jamie.clock` Python sync/
notify scripts + `Model.js` querying) behind one binary.

The cache format and location are unchanged
(`~/.local/share/famcal/events.json`), so the clock plugin keeps reading the
same file; its systemd timers now run this binary. Full details,
credentials, output shapes, and the migration plan: [docs/usage.md](docs/usage.md).

## Quickstart

```bash
cargo install --path .          # installs `famcal` to ~/.cargo/bin
famcal sync                     # refresh the cache from the portal API
famcal today                    # today's events
famcal next                     # next upcoming event
famcal upcoming --days 7        # the coming week
famcal search dentist           # substring search (title/location)
famcal shopping                 # shopping lists with items
famcal tasks                    # tasks with checklist items/status
famcal notes                    # notes/memos
famcal today --json             # stable JSON for scripts
```

Get commands (`today`, `next`, `upcoming`, `on`, `between`, `search`,
`status`) read only the cache — they never touch the network. `sync` is the
only command that does.

## Commands

| Command | What it does |
|---------|--------------|
| `famcal today [--json]` | Today's events (past included) |
| `famcal next [--json]` | Next upcoming event; ongoing events count (`null` if none) |
| `famcal upcoming [--days N] [--json]` | Next N days from today, excluding today's already-passed timed events (default 7) |
| `famcal on <DATE> [--json]` | Events on a day (`YYYY-MM-DD`, `today`, `tomorrow`) |
| `famcal between <FROM> <TO> [--json]` | Events in an inclusive date range |
| `famcal search <QUERY> [--from D] [--to D] [--json]` | Case-insensitive title/location substring search |
| `famcal shopping [--from D] [--to D] [--json]` | Shopping lists with items (from `lists.json`) |
| `famcal tasks [--from D] [--to D] [--json]` | Tasks with checklist items, status, priority |
| `famcal notes [--from D] [--to D] [--json]` | Notes/memos with their text |
| `famcal trips` / `famcal recipes` (same options) | Trips / recipes (recipes ride in the events group upstream) |
| `famcal status [--json]` | Cache paths, freshness, source, counts, date range |
| `famcal sync [opts]` | Fetch via the portal API and rewrite both caches (`events.json` + `lists.json`; 0600, atomic, unchanged-aware, git auto-commit like the Python sync) |
| `famcal add "<TITLE>" [opts] [--json]` | Create an event (`--start/--end`, `--all-day`, `--repeat`, `--remind`, `--note`, `--who/--notify`, `--private`), then refresh caches |
| `famcal edit (--id ID \| --on DATE --title TEXT) [opts]` | Edit an event's title/times/note/recurrence/reminders/members/visibility (unset fields preserved) |
| `famcal remove (--id ID \| --on DATE --title TEXT) [--yes]` | Delete an event (whole series if recurring); prompts unless `--yes` |
| `famcal notify [--lead MINUTES] [--dry-run] [--json]` | Desktop notification 30 min before each timed event (deduped via `notify-state.json`) |

Global options `--cache <PATH>` (or `$FAMCAL_CACHE`) and
`--lists-cache <PATH>` (or `$FAMCAL_LISTS_CACHE`) select non-default cache
files (lists defaults to `lists.json` next to the events cache). Exit codes:
`0` success (including empty results), `1` runtime error
(missing/corrupt cache, bad date, sync failure), `2` usage error.

## Develop

```bash
cargo test        # unit tests (API port, cache queries) + CLI integration tests
cargo clippy --all-targets
cargo fmt --check
```

Status: v0.2.0 — event gets, read commands for every other calendar group
(shopping/task/memo/trip/recipes), the API sync, and event writes
(`add`/`edit`/`remove`, verified by a live create→edit→delete round-trip).
Verified against the Python sync (identical `eventsByDay` on live data).
Not yet ported: the ICS fallback source and shopping/task/memo writes.
The Omarchy plugin's systemd timers now run this binary (`famcal sync` /
`famcal notify`); its Python scripts are removed. See
[docs/usage.md](docs/usage.md#status-and-roadmap).

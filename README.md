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

> **Authorship:** this project was written by an AI coding assistant
> (Muse Ember via OpenCode), directed and verified live by the repository
> owner. Design decisions, dead ends, and verification evidence are recorded
> in [docs/design.md](docs/design.md).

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
`status`, `shopping`, `tasks`, `notes`, `trips`, `recipes`) and `notify`
read only the caches — they never touch the network. `sync`, `add`,
`edit`, and `remove` talk to the portal API.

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
| `famcal add "<TITLE>" [opts] [--json]` | Create an event (`--start/--end`, `--all-day`, `--repeat`, `--remind`, `--note`, `--who/--notify`, `--private`, `--photo`), then refresh caches |
| `famcal edit (--id ID \| --on DATE --title TEXT) [opts]` | Edit an event's title/times/note/recurrence/reminders/members/visibility/photos (unset fields preserved) |
| `famcal remove (--id ID \| --on DATE --title TEXT) [--yes]` | Delete an event (whole series if recurring); prompts unless `--yes` |
| `famcal shopping-new "<TITLE>"` | Create a shopping list, then refresh caches |
| `famcal shopping-add <LIST> "<ITEM>"` | Add an item to a shopping list (by ID/title from cache) |
| `famcal shopping-toggle <LIST> <ITEM>` | Toggle a shopping item checked/unchecked |
| `famcal shopping-remove <LIST> [ITEM] [--yes]` | Delete a shopping item, or the whole list |
| `famcal memo-add "<TEXT>"` / `famcal memo-remove <ID-or-title> [--yes]` | Create/delete a memo |
| `famcal notify [--lead MINUTES] [--dry-run] [--json]` | Desktop notification 30 min before each timed event (deduped via `notify-state.json`) |
| `famcal config [--json]` | Show effective config (groups/images toggles + sync window from `config.toml`) |
| `famcal images [--json]` | Pull family photo + avatar into `<cache>/images/` (honours `groups.images`) |
| `famcal members [--json]` | Live family member list (names/emails from the portal) |
| `famcal export [--from D] [--to D] [--out FILE]` | iCalendar (.ics) feed of cached events to stdout/file |
| `famcal serve [--host IP] [--port N]` | Read-only HTTP JSON API over the caches (+ `/feed.ics`); loopback by default |
| `famcal doctor [--online] [--json]` | Health checklist: caches, freshness, permissions, credential sources, live login |
| `famcal completions <SHELL>` / `famcal man [--out DIR]` | Shell completions / man pages |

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

## How this was built (AI-assisted)

Built in a single live session with an AI coding assistant, directed by
the repository owner, who set the order of work (simple gets first, then
reads for every calendar group, then writes, then notify + plugin
migration) and made the calls on scope (Google Calendar sync deferred,
to check FamCal's terms before any publishing).

The starting point was existing, working code — the owner's Omarchy
clock plugin Python (`famcal_api.py`/`famcal_sync.py`/`famcal_notify.py`)
and `Model.js` query logic. The assistant ported those faithfully,
keeping the cache file/format, the keyring entry, and the notify state
file identical so the migration was drop-in. What the Python code did
*not* have — writes — the assistant reverse-engineered from the portal
web app's own JavaScript bundles (found `createEvent` and its exact
payload), then found the missing `editType`/`deleteType: "allEvents"`
fields by probing rejected requests against sacrificial test events it
created, edited, and deleted live. (Details and dead ends:
[docs/design.md](docs/design.md).)

Verification was deliberately redundant: every feature was checked
against an independent implementation where one existed (Rust sync
output byte-identical `eventsByDay` to the Python sync; `next`/`upcoming`
matched the plugin's `Model.js` under Node on the real cache), covered
by automated tests, and exercised live on the real calendar before the
systemd timers were switched and the Python deleted. The owner
spot-checked each stage live (including creating/deleting real events
at their request) before authorizing the next.

Status: v0.5.0 — event gets (incl. notes/reminders/photos/comments/birthday
alerts), read commands for every
other calendar group (shopping/task/memo/trip/recipes), the API sync,
event writes with photo attach (`add`/`edit`/`remove`, verified by live
create→edit→delete round-trips), `notify`, `members`, `.ics` export,
HTTP `serve`, `doctor`, and completions/man pages. Verified against the
Python sync (identical `eventsByDay` on live data). ICS sync was removed
(API-only); shopping/memo writes added via the generic record
endpoints (task/trip/recipe writes not yet — no live samples to model).
The Omarchy plugin's systemd timers now run this binary (`famcal sync` /
`famcal notify`); its Python scripts are removed. See
[docs/usage.md](docs/usage.md#status-and-roadmap).

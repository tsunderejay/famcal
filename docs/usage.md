# famcal usage

## Build and install

```bash
cargo install --path .   # -> ~/.cargo/bin/famcal
# or, without installing:
cargo run --release -- <args>
```

Requires Rust stable. Runtime deps are only `secret-tool` (libsecret, for
the keyring) and `git` (both already used by the plugin sync).

## The cache (shared with the Omarchy plugin)

Default path: `~/.local/share/famcal/events.json`
(`$XDG_DATA_HOME/famcal/events.json` if set; override with `--cache` or
`$FAMCAL_CACHE`). This is the exact file the `jamie.clock` plugin's popup
reads via `WatchedFile`, in the exact format its `Model.js` expects:

```json
{
  "version": 1,
  "generatedAt": "2026-12-11T20:57:28+00:00",
  "source": "famcal-api",
  "count": 22,
  "eventsByDay": {
    "2026-12-13": [
      {"title": "Team lunch", "start": "12:30", "end": "13:30",
       "allDay": false, "location": ""}
    ]
  }
}
```

Events are fetched over a window of −31d…+183d around today. Files are
written atomically (temp file + rename), mode `0600`, parent directory
`0700`. When the events are unchanged the file is not rewritten and no git
commit is created in the cache's own repo (`~/.local/share/famcal/`).

Reading validates leniently per event (bad entries skipped, invalid
`HH:MM` times become `null`, title/location truncated to 200/120 chars,
`allDay` only when literally `true` — mirroring `Model.js`), but a
missing or corrupt cache is a hard error (exit 1) so scripts fail loudly.

Non-event calendar data (shopping lists, tasks, notes/memos, trips,
recipes) lives in a sibling file, `lists.json`
(`$FAMCAL_LISTS_CACHE` or `--lists-cache` to override; by default it sits
next to the events cache):

```json
{"version": 1, "generatedAt": "...", "source": "famcal-api", "count": 2,
 "entriesByDay": {
   "2026-12-20": [
     {"kind": "shopping", "id": "5", "title": "Groceries",
      "start": null, "end": null, "allDay": true, "status": 10,
      "items": [{"id": "51", "title": "Milk"}]}
   ]}}
```

`kind` is one of `shopping`, `task`, `memo`, `trip`, `recipes`. Optional
fields (`content`, `status`, `priority`, `items`) are omitted when absent.
`items` nest via `children` (shopping/task sub-items); an item's `done`
appears only when the portal carried a task status for it (`tskStatus`
1 = done). Only `famcal sync` writes `lists.json`; the plugin itself only
reads `eventsByDay` from `events.json`.

## Get commands

Human output is one line per event:

```
2026-12-13 12:30-13:30    Team lunch
2026-12-20 All day         Example market @ Somewhere
```

`--json` prints a stable array of occurrence objects
(`date`, `title`, `start`, `end`, `allDay`, `location`; `start`/`end`
are `null` for all-day events). `next --json` prints one object or
`null`. Empty results print `[]` (JSON) or a friendly line (human) and
still exit 0.

- `today` — all of today's events, past included.
- `next` — earliest upcoming event. Ongoing timed events count
  (an event counts until its end time passes); all-day today counts as
  starting at midnight. Same semantics as the plugin bar label
  (`famcalNextEvent` in `Model.js`).
- `upcoming [--days N]` — `[today, today+N)`; today's timed events that
  already started are excluded (all-day today still counts), matching
  the plugin popup list. Default `--days 7`.
- `on <DATE>` / `between <FROM> <TO>` — exact day / inclusive range,
  past included. Dates accept `YYYY-MM-DD`, `today`, `tomorrow`.
- `search <QUERY> [--from DATE] [--to DATE]` — case-insensitive
  substring over title and location, across the whole cache (which
  already spans the −31d…+183d sync window) unless bounded.
- `status` — cache paths, `generatedAt`, source, counts, first/last date
  (plus a `lists` object for the entries cache). A missing events cache
  is reported (`exists: false` in JSON) with exit 0; every other get
  command errors with `run \`famcal sync\` first`.

- `shopping`, `tasks`, `notes`, `trips`, `recipes` — every other group
  in the calendar, read from `lists.json` (offline like the event gets).
  Each accepts the same `--from`/`--to` bounds and `--json`. Human output
  shows items as an indented checklist (`[x]`/`[ ]` only when the portal
  gave the item a status; `*` marks priority), and note/trip/recipe
  bodies under their titles:

  ```
  2026-12-20 Shopping: Groceries
    - Milk
    - [x] Eggs
  2026-12-21 Task: Trip prep *
    - [x] Book train
  2026-12-24 Note: Call plumber
    Call plumber
    Ask about prices.
  ```

  JSON entries carry `date`, `kind`, optional `id`, `title`, `start`,
  `end`, `allDay`, and whichever of `content`/`status`/`priority`/`items`
  apply. Recipes are routed here even though upstream sends them inside
  the `events` group (`eventType: "recipes"`), matching how the web app
  renders them. Empty kinds print e.g. `No trips` (human) or `[]` (JSON).

Example script use:

```bash
next_title=$(famcal next --json | jq -r .title)
famcal search dentist --from today --to tomorrow
famcal upcoming --days 14 --json | jq -r '.[] | "\(.date) \(.title)"'
```

## Sync

```bash
famcal sync [--days-back 31] [--days-forward 183]
            [--out PATH] [--credentials PATH] [--api-base-url URL]
            [--no-autocommit] [--json]
famcal sync --store-credentials
```

`sync` logs in to `https://auth-famcal.polycents.com`
(`POST /api/users/login`), queries `GET /api/sys/calendarsShow` one
week-padded month at a time (the server expands recurrences into
per-day groups), normalizes/dedupes/sorts the occurrences, and writes
both caches (`events.json` and `lists.json`, each rewritten only when
its contents changed; the lists file sits next to `--out`). On any
login/fetch error it exits 1 and leaves the previous caches untouched.
Like the Python sync, if the cache directory is a git repo changed
caches are auto-committed there (`--no-autocommit` skips). The `--json`
summary reports both files, e.g. `{"changed": true, "count": 22, ...,
"lists_changed": true, "lists_count": 2, "lists_days": 2, ...}`.

Retries/backoff: the portal has no structured rate-limit code (always
HTTP 200 with `data.sign`/`data.msg`; limits surface only as sign=0
with a “limit” message, and no `Retry-After` header was observed). The
client therefore retries GETs up to 4 attempts and writes up to 3
(connect errors and HTTP 429 only — never ambiguous failures that
might have been processed) with exponential backoff (500ms doubling +
jitter, or `Retry-After` capped at 60s), and GETs also retry
limit-signalled responses. Exhausted retries append "(after N
attempts)" to the error. Server-side create quotas (observed as
“eventID is exceed the limit” on all creates) outlast any in-command
backoff — failed syncs keep the previous caches and the timers retry
on their next tick.

### Credentials

Precedence per field: `$FAMCAL_EMAIL`/`$FAMCAL_PASSWORD`, then the
desktop keyring via `secret-tool` (service `famcal-omarchy`, entry
`famcal` — the same entry the Python sync stores), then the JSON file
`~/.config/famcal/credentials` (`{"email": ..., "password": ...}`,
mode 0600). `famcal sync --store-credentials` prompts (password not
echoed) and stores into the keyring. The password is the family's
shared FamCal password; never pass it on the command line.

### Configuration (config.toml)

Sync scope is controlled by `~/.config/famcal/config.toml`
(`--config`/`$FAMCAL_CONFIG` to override). Missing file = built-in
defaults; invalid content (including unknown keys) fails the command
before any network call. Everything is enabled by default:

```toml
[groups]
events = true        # timed/all-day events
birthdays = true     # birthday/anniversary groups (as events)
shopping = true
tasks = true
notes = true         # memos
trips = true
recipes = true
images = true        # family photo + avatar into <cache>/images/

[sync]
days-back = 31
days-forward = 183
```

CLI flags win over config (`--days-back`/`--days-forward` override
`sync.days-*`). Disabled groups are not fetched into the caches at
all: e.g. `shopping = false` keeps the shopping list out of
`lists.json`, `images = false` skips the photo/avatar download
(`<cache dir>/images/family-photo.jpg`, `avatar.jpg`, each written
only when bytes change and included in the git auto-commit).
`famcal config [--json]` prints the effective resolved config;
`famcal images [--json]` pulls just the images now (no-op with a
message when disabled). `famcal doctor` also validates the config.

### Notifications

`famcal notify [--lead MINUTES] [--state PATH] [--dry-run] [--json]`
sends one desktop notification (`omarchy-notification-send`, app name
“FamCal”, click opens the FamCal web calendar) for each timed event
starting within `--lead` minutes (default 30; checks today + tomorrow),
deduped in `notify-state.json` next to the events cache (same
`{"notified": {key: timestamp}}` format as the old Python script, pruned
after 7 days). Dry-run reports without sending or writing state. Failed
sends exit 1 and are not marked notified. The plugin's notify timer runs
this daily-check equivalent every 15 minutes.

## More commands

- `famcal members [--json]` — live family member list from
  `GET /api/users/getAllUser` (`Name <email>` per line).
- `famcal export [--from D] [--to D] [--out FILE]` — iCalendar feed of
  cached events to stdout (or FILE): occurrence-level VEVENTs (series
  expanded, deterministic UIDs). Serve the file anywhere, or use
  `serve`'s `/feed.ics`, for “subscribe by URL” in Google/Apple/
  Thunderbird calendars.
- `famcal serve [--host IP] [--port N]` — read-only HTTP JSON API over
  the caches: `/today`, `/next`, `/upcoming?days=`, `/on?date=`,
  `/search?q=`, `/shopping`, `/tasks`, `/notes`, `/trips`, `/recipes`,
  `/status`, `/feed.ics`, `/health`. Binds `127.0.0.1` by default
  (port 0 = ephemeral, chosen port printed); caches re-read per request.
- `famcal doctor [--online] [--json]` — checklist: both caches parse +
  freshness, cache-dir permissions, credential sources present
  (env/keyring/file, values never shown), `secret-tool` availability,
  and with `--online` a live portal login check. Exits 1 on any FAIL.
- `famcal completions <bash|zsh|fish|powershell|elvish>` — shell
  completion script to stdout. `famcal man [--out DIR]` — man page(s)
  to stdout, or `famcal.1` + per-subcommand pages under DIR.
- Photo attach: `add`/`edit` accept `--photo FILE` (repeatable),
  uploaded via the portal's `uploadFile` endpoint and stored in the
  event's `dataSpareField4` (edit appends to existing photos).

Event JSON/human output now also carries portal `dataContent` as
`content` (indented note lines in human output) and `evAlarmsString`
as `reminders` (decoded to e.g. `30m before` in human output; omitted
when unset/`0:0:0`). `search` matches content and comment texts too.
Birthday/anniversary events additionally carry `birthdayAlert` +
`birthdayNotify` when the portal sets them. Event photos are listed
in `photos` (portal `_webUrl` paths) and, when `groups.images` is on,
downloaded to `<cache>/photos/` during sync (additive cache — deleting
an event doesn't garbage-collect its pulled photos) and served at
`/photos/<file>` by `serve`. Comments on events/memos are captured
(`comments: [{text, author?, time?}]`) and shown indented in human
output. The kind commands (`shopping`, `tasks`, `notes`, `trips`,
`recipes`) accept an optional positional QUERY matched
case-insensitively over title/content/items/comments (`serve`:
`?q=` on those routes).

## Writing events

Writes go straight to the portal API (same login/credentials as `sync`),
then refresh both caches (`--no-sync` skips that). JSON output is
`{"ok": true, "action": "created"|"edited"|"deleted", "dataID": ...,
"title": ..., "date": ..., "synced": bool}`. If the write succeeds but
the cache refresh fails, that's a stderr warning with `synced: false`
(exit still 0) — re-run `famcal sync` to recover.

```bash
famcal add "Dentist" --start "2027-01-25 11:35" --end "2027-01-25 12:35" \
  --note "bring card" --remind 30m --remind 1d --who Alex
famcal add "Holidays" --start 2027-08-10 --all-day --repeat yearly
famcal edit --id <DATAID> --new-title "Dentist (moved)" --start "2027-01-25 14:00"
famcal edit --on 2027-01-25 --title Dentist --remind 1h
famcal remove --on 2027-01-25 --title Dentist        # asks [y/N] first
famcal remove --id <DATAID> --yes                    # scripts/CI
```

- **Selectors** (edit/remove): `--id <ID>` (IDs are returned in write
  results and in the lists commands' `--json` output; the events cache
  deliberately carries no server ID, so for pre-existing events use the
  other selector) or `--on <DATE> --title <TEXT>` (live lookup by
  day + case-insensitive title substring; must match exactly one).
  `--id` lookup searches the −31d…+183d window.
- **Times** accept `YYYY-MM-DD[ HH:MM[:SS]]`, `today`, `tomorrow`
  (local). Defaults mirror the web form: today 12:00 → +1h, all-day uses
  00:00–23:59. Recurrence is `RRULE:FREQ=…;INTERVAL=1[;UNTIL=ms][;COUNT=n]`
  built from `--repeat daily|weekly|monthly|yearly` + `--until`/`--count`.
  Reminders (`--remind 30m|12h|1d|2w`, repeatable) encode to the portal's
  negative `d:h:m` offsets. `--who`/`--notify` take member names or
  emails (repeatable, comma-separated; names resolve via `getAllUser`).
  Portal events have no location field, and photo upload isn't exposed.
- **Edit** preserves every field you don't override (including photos
  and the existing recurrence — use `--clear-repeat` to drop it). Edit
  and delete both send `editType`/`deleteType: "allEvents"`: the server
  rejects other values (“editType is error”), so both operations act on
  the **whole event/series**, never a single occurrence of a recurring
  event. There is no occurrence-scoped edit.
- **Remove** without `--yes` prompts on a terminal and refuses outright
  in non-interactive shells (validation happens before any network call).
- Shopping lists and memos **are writable** via the same generic
  record endpoints (`createEvent`/`editEvent`/`deleteEvent` with
  `dataType`/`dataShowType` discriminators; see below). Task/trip/
  recipe writes are not exposed yet (no live samples to model their
  payloads from); reads for all groups are in the commands above.

Verified live (Dec 2026): create → cache-visible → edit (title) →
delete (gone), via both `--id` and `--on/--title` selectors; all-day
weekly `COUNT=2` produced exactly two occurrences with note/reminder
saved as sent, and series delete removed both.

### Writing shopping lists and memos

Shopping lists are unified records (`dataType: 0`, `dataShowType:
"shopping"`, `tskIsList: 1`); items are child records with
`tskForeignID` pointing at the list and `tskStatus` 0/1 =
unchecked/checked. Memos are `dataType: 1` with `dataContent` text.
The same generic create/edit/delete endpoints handle them:

```bash
famcal shopping-new "Groceries"
famcal shopping-add Groceries "Milk"          # list by ID or exact title (cache)
famcal shopping-toggle Groceries Milk         # flip checked state
famcal shopping-remove Groceries Milk         # delete one item…
famcal shopping-remove Groceries --yes        # …or the whole list
famcal memo-add "Call the plumber about the boiler"
famcal memo-remove <ID-or-title-or-first-line> --yes
```

Selectors resolve against the local cache (ID exact, then title
exact, then unique substring), so run `famcal sync` first after
changing lists on the phone. Toggles fetch the item's full live
record and flip only `tskStatus`, preserving other fields. Like
event writes, these refresh both caches afterwards (unless
`--no-sync`) and are subject to the server-side create quota
described under Sync — while it's exhausted they fail cleanly with
the server's message and existing data is untouched (phone-created
changes are unaffected).

### API only (ICS removed)

The old Python sync's ICS fallback was removed with it; there is no
`--source` flag anymore — `sync` is portal-API only. (An `.ics` *export*
exists for subscriptions; see “More commands” below.)

## Status and roadmap

Done (v0.1.0–0.5.0): cache model + get commands (`today`, `next`, `upcoming`,
`on`, `between`, `search`, `status`), read commands for every other
calendar group (`shopping`, `tasks`, `notes`, `trips`, `recipes` from
`lists.json`), portal-API sync port (credentials, month chunks,
normalization, atomic writes, unchanged detection, git auto-commit).
Verified live: Rust and Python syncs produce identical `eventsByDay`,
and `next`/`upcoming` match the plugin's `Model.js` output on the real
cache. Event writes (`add`/`edit`/`remove` via `createEvent`/`editEvent`/
`deleteEvent`, with the server-required `editType`/`deleteType:
"allEvents"`) added in v0.2.0 and verified live by create→edit→delete
round-trips (also via the `--on/--title` selector and for all-day +
recurring events). Shopping/memo writes added via the same generic
record endpoints (payloads modeled on live records; live round-trip
verification pending the server create quota resetting — see Sync).

v0.3.0 added event `content`/`reminders` in reads, `members`, photo
attach (`--photo`), `export` (.ics feed), `serve` (HTTP JSON + /feed.ics),
`doctor`, and shell completions/man pages; ICS sync was removed (API-only).

Not yet: task/trip/recipe writes (payloads unmodeled — no live samples yet).
The plugin migration is done: its systemd units
(`famcal-sync.*` / `famcal-notify.*`) now run this binary, and the
plugin's Python sync/notify scripts (and their tests) are removed — the
plugin only reads `events.json` exactly as before.

The portal API is unofficial (reverse-engineered from the
portal.famcal.app web app) and may change without notice; failures are
reported cleanly with the server's message and the old cache kept.

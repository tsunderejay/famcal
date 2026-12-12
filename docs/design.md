# Design notes

How famcal works, and the constraints that shaped it. Written by an AI
coding assistant (Muse Ember via OpenCode) during the build session
(2026-12-12), directed and verified live by the repository owner. All
findings below were verified against the live FamCal portal API, the
portal web bundles, and the owner's existing Omarchy clock plugin.

## Starting point

The owner already had a working FamCal integration inside the
`jamie.clock` Omarchy plugin: Python scripts on systemd timers wrote a
normalized JSON cache (`~/.local/share/famcal/events.json`), and the
clock popup read it. The goal was to centralize that logic in a Rust
CLI other scripts could use — without breaking the plugin.

Compatibility rules adopted up front, all kept:

- Same cache path/format for events (the plugin's `Model.js` keeps
  reading it unchanged); non-event data went to a sibling `lists.json`
  the plugin ignores and the old Python written by neither timer could
  clobber.
- Same credential sources and precedence (env → desktop keyring via
  `secret-tool` service `famcal-omarchy`/entry `famcal` → 0600 JSON
  file), so the stored keyring secret works for both implementations.
- Same notify dedupe state file/format when `notify` was ported.
- Same git auto-commit contract in the cache directory.

## Mechanism

- **Sync** logs in (`POST /api/users/login`), queries
  `GET /api/sys/calendarsShow` one week-padded month at a time over
  −31d…+183d (the server expands recurrences into per-day groups, so no
  local RRULE work), normalizes/dedupes/sorts, and writes both caches
  atomically (temp + rename, 0600, parent 0700) only when contents
  changed. The plugin's Python did the same; the Rust output was diffed
  against it (identical `eventsByDay` on live data, 22 occurrences).
- **Config toggles** (`config.toml`, all on by default) gate exactly
  what sync pulls: each calendar group and the image downloads
  (family photo/avatar classified by dimensions into `<cache>/images/`).
  CLI flags override config sync-window days; unknown keys are errors.
- **Reads are cache-only** and mirror `Model.js` semantics exactly,
  including its quirks: `next` counts ongoing events and all-day today
  (startMin 0); `upcoming` drops today's already-*started* timed events
  even if still ongoing (the popup list filter). An early unit-test
  expectation got the second one wrong — Node execution of the real
  `Model.js` against the real cache settled it.
- **Groups:** `event`/`events`/`birthday`/`anniver` are events.
  `shopping`/`task`/`memo`/`trip`/`recipes` go to `lists.json`.
  Recipes are special: upstream sends them inside the `events` group
  with `eventType: "recipes"` (the web app renders them that way), so
  they are routed to `recipes`, not events.
- **Entry merging** mirrors the web app: detail (`dataDetail`, keyed by
  `dataID`) under group entry; shopping/task children merge group
  `childData` stubs with detail `child` items by ID, recursively. One
  deliberate superset: detail-only children the web UI drops are kept,
  so reads lose nothing. Item `done` is only emitted when the portal
  carried `tskStatus` (1 = done); shopping stubs don't, so shopping
  items show no checkbox state rather than an invented one.

## Reverse engineering the write API

The Python code was read-only, so writes had to come from the portal
web app itself (`portal.famcal.app`, Next.js bundles):

- Endpoint inventory in the calendar bundle: `createEvent`,
  `editEvent`, `deleteEvent`, `uploadFile` under `/api/sys/`, plus
  `basicInfo`, `getAllUser`, `getSyncData` under `/api/users/`.
- The Add-Event form's submit handler gave the exact create payload:
  epoch-ms times, `evRepeat` built as
  `RRULE:FREQ=<FREQ>;INTERVAL=1[;UNTIL=ms][;COUNT=n]`, reminders
  encoded from `30m`/`12h`/`1d`/`2w` to negative `d:h:m` offsets,
  members as space-joined emails, visibility in `dataSpareField2`.
- Edit/delete have **no call sites in the web bundle** (the calendar
  page's edit/delete handlers are unwired there). Their payloads were
  found empirically against sacrificial test events created for the
  purpose: bare `{dataID}` and numeric/string `editType` candidates
  (0/1/2, `this`, `all`, `single`, …) are all rejected with
  “editType is error”; `editType: "allEvents"` is accepted, and
  `deleteType: "allEvents"` likewise for delete. Consequence: edits
  and deletes are whole-series only — there is no occurrence-scoped
  edit to expose.
- Group/entry shapes for shopping/memo were confirmed from a live
  structural scan (keys/counts only); tasks/trips/recipes had zero
  occurrences in the window, so their normalization is generic and
  tolerant rather than fixture-proven.
- `getSyncData` turned out to carry only avatar/group-photo sync IDs —
  nothing calendar-related. Google Home was also investigated and
  dropped for now: per Google's official script-editor reference there
  is no calendar starter and no webhook starter (starters are time,
  device state/events, presence, voice), so Home integration would go
  through a Google Calendar mirror — deferred by the owner.

## Verification evidence

- `cargo test`: 35 tests (unit: API port fixtures incl. month-chunk
  padding cross-checked against the Python implementation, payload
  builders, cache-query semantics, notify due-window/prune mirrored
  from the Python tests, sync write/unchanged/git-autocommit on real
  temp repos; integration: every subcommand against generated cache
  fixtures, write-validation paths). Clippy `-D warnings` and fmt clean.
- Live parity: Rust vs Python sync → identical `eventsByDay`;
  `next`/`upcoming` vs Node-run `Model.js` on the real cache → identical.
- Live write round-trips (sacrificial events, deleted afterwards):
  create→edit→delete by `--id`; by `--on`+`--title` selector; all-day
  weekly `COUNT=2` + note + reminder (server echo verified:
  `dataContent`, `evAlarmsString=0:0:-30`, exact RRULE string), series
  delete removed both occurrences. Owner-requested real events
  (a titled 11:00 event, at the owner's request) were created/deleted
  the same way.
- Live notify: dry-run identified a due test event, real run sent one
  desktop notification, re-run deduped to 0, state file restored.
- Migration: timers repointed to `%h/.cargo/bin/famcal`, `daemon-reload`,
  both services run via systemd with `Result=success` (journal shows
  the `python3` → `famcal` handoff), plugin `node` tests pass,
  `omarchy plugin validate` exits 0. Plugin commit `f06567b` removed
  the Python (1,832 lines); this repo's root commit is `273c871`.

## Full-data grab and redaction

At the owner's request, everything the portal exposes was pulled once
(2024–2028 sweep via the same API, plus `basicInfo`/`getAllUser`) and
posted in-session. Redaction was verified programmatically before
posting: zero email addresses (mapped to member names), zero UUIDs,
zero URLs, zero token/password strings in the output. The redacted
render was saved only to ephemeral `/tmp/opencode/famcal-full.*`.

## Limitations and open risks

- **Unofficial API.** The portal API is undocumented and may change or
  be blocked at any time; failures are reported cleanly and previous
  caches kept.
- **Terms of use.** FamCal's terms (Appxy, 2021) prohibit automated
  extraction and use beyond intended purposes, with account termination
  as the stated remedy. This client is personal-use, own-credentials,
  low-volume, and mimics the official web client — but publishing was
  deliberately *not* done; the repo is local-only pending the owner's
  decision (see README status).
- **Not ported:** shopping/task/memo writes (endpoints not present in
  the web bundle — mobile-app territory). ICS sync was *removed*
  rather than ported (no `--source` flag; API-only), while `.ics`
  export was added for subscription feeds. Photo upload is exposed
  (`--photo` via `uploadFile`, verified live), and photo *reading* was
  added later (`dataSpareField4_webUrl` paths cached + pulled to
  `<cache>/photos/` under the images toggle). Comments are captured
  tolerantly (no live sample with comments existed to fixture against);
  comment *writing* endpoints remain unknown.
- **Fidelity limits:** occurrence-scoped edits/deletes don't exist
  upstream; portal events have no location field (the cache `location`
  only ever came from ICS); color/member mappings to other calendar
  systems are approximate.
- **Cache IDs:** the events cache deliberately carries no server ID
  (format shared with the plugin), so pre-existing events are selected
  by `--on`+`--title`; IDs come from write results and lists output.

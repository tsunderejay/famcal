# famcal

Rust CLI for FamCal: `famcal sync` refreshes JSON caches from the
portal API; get commands (`today`, `next`, `upcoming`, `on`, `between`,
`search`, `status`, plus `shopping`/`tasks`/`notes`/`trips`/`recipes`)
query them for scripts, `notify` sends due-soon desktop notifications,
and `add`/`edit`/`remove` write events (then refresh caches). The events
cache file/format is shared
with the Omarchy `jamie.clock` plugin (`~/.local/share/famcal/events.json`);
non-event entries live in sibling `lists.json` (Rust sync only).

- Build/install: `cargo install --path .`
- Test: `cargo test` (unit + CLI integration), `cargo clippy --all-targets`, `cargo fmt --check`
- Run: `famcal <command> --help`; dev binary at `target/release/famcal`

Docs: [README.md](README.md) (overview/quickstart, AI authorship),
[docs/usage.md](docs/usage.md) (commands, cache format, credentials, sync
behavior, roadmap), [docs/design.md](docs/design.md) (design decisions,
reverse-engineering findings, dead ends, verification evidence).

Keep README/docs in sync when commands, defaults, or the cache format change.
Shopping/memo writes are ported (generic record CRUD; live verification
pending the server create quota resetting); task/trip/recipe writes are
not ported yet. ICS sync intentionally removed (API-only) — see
docs/usage.md.

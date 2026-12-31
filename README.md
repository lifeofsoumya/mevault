# mevault

A private, local, encrypted memory about you, shared with your AI agents over MCP. macOS only for now.

- One Rust binary over stdio. No server, no open port, no network code.
- One SQLCipher (AES-256) SQLite file. The key lives in the macOS Keychain.
- Any type, any fields. Every field is indexed, so it can be filtered, sorted, counted and grouped without a migration.

## Set up

You need macOS and [Rust](https://rustup.rs) 1.89 or newer, plus Apple's command line tools (`xcode-select --install`).

From a copy of this repository:

```bash
cargo build --release
./target/release/mevault place-binary     # installs it and links ~/.local/bin/mevault
mevault init
mevault recovery-key                      # in your own terminal; write it down, keep it offline
mevault install all                       # every supported agent found on this Mac, or name them
mevault install-hooks all                 # auto-save reminders and the session-start card
```

If `mevault` is not found, `place-binary` printed the line to add to `~/.zshrc`. Agents: `claude-code`,
`claude-desktop`, `codex`, `cursor`, `muse`, `opencode`. Hooks work with `claude-code` and `codex`; in Codex,
approve them once with `/hooks`. Restart an agent to pick up the change. Run `mevault help` for every command.

After you rebuild and run `place-binary` again, macOS may ask whether the new build can use the Keychain key.

## Remove

```bash
mevault uninstall all                     # disconnects agents and hooks; your vault stays
mevault destroy                           # erases the vault, its backups and the key for good
```

Config files are backed up beside the original before each change (`*.mevault-<time>.bak`).

## Tools agents get

| Tool | For |
|---|---|
| `remember` | Save a fact. Same type and key merges into the existing record. |
| `search` | Full-text, several phrasings at once. |
| `query` | Filters, sorting, paging, counts, sums, grouping, date buckets, links. |
| `update`, `forget` | Change or remove one record. Both can be undone. |
| `describe` | Types, fields in use and common values. |
| `define_type` | Optional: declare fields, aliases and what makes a record unique. |

```json
{"type": "job_application", "where": [{"field": "applied_on", "op": "gte", "value": "2026-11"}], "group_by": "status"}
```

## How it is stored

`records` holds JSON. `fields` holds one indexed row per JSON leaf, rebuilt on every write.
`records_fts` is the full-text index. `types` are hints (fields, aliases, keys), never limits.
`links` joins records, `revisions` powers undo, `audit` logs who touched which id, not what it said.

A schema change goes in `MIGRATIONS` in `src/db.rs`. Append only.

## Privacy

- **normal**: any connected agent can read it. **private**: only agents you `mevault allow`, and only when they set `include_private`. `health`, `family` and `document` are private by default.
- Agents can make a record more private, never less.
- Guesses, and anything read from files or web pages, wait in `mevault inbox` for you.
- Passwords, keys, card numbers and ID numbers are refused on a best-effort basis.
- Answers are capped at about 24 KB, and agents get no export tool. You can run `mevault export` yourself; the file it writes is not encrypted.

What this cannot do:

- What an agent fetches goes to its model provider and may stay in that agent's local transcripts.
- Agents name themselves (`--client`). `mevault allow` is a guard against accidents, not proof of who is asking.
- An agent labels its own saves as stated or observed. A fooled agent can mislabel one.
- A program running as you can run `mevault` too. Owner commands need a terminal, which stops accidents, not a determined attacker.
- Sealed records (Touch ID, never sent to agents) are not built yet. The level is reserved.

## Backups

An encrypted backup is made daily on first use; the last 14 are kept in `backups/`. They are on the same
disk, so copy them elsewhere now and then. Restoring on a new Mac needs a backup file and your recovery code:
`mevault recover`, then `mevault restore <file>`.

## Tests

```bash
cargo test
cargo test --release --test scale -- --ignored --nocapture   # 100,000 records, about 2 minutes
```

## Contributing and security

See [CONTRIBUTING.md](CONTRIBUTING.md). Report security problems privately, as described in [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE)

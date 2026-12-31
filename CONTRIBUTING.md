# Contributing

Contributions should build and run on macOS with Rust 1.89 or newer.

```sh
cargo build
cargo test
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

The 100,000-record scale test is ignored in the regular test run. Run it explicitly with `cargo test --release --test scale -- --ignored --nocapture` when appropriate.

Migrations in `src/db.rs` are append-only. Never use a real vault in tests. Use temporary test data; debug builds support isolated paths through `MEVAULT_HOME` and `MEVAULT_DEV_KEY_FILE`.

Never put vault contents, recovery codes, or other personal data in issues or pull requests.

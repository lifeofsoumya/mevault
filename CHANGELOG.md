# Changelog

This project follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [0.1.0] - Unreleased

- Provide a local macOS Rust binary that exposes encrypted personal memory to AI agents over MCP stdio.
- Store records in an SQLCipher encrypted SQLite database, with the key in the macOS Keychain and a recovery code for recovery.
- Support saving, searching, querying, updating, forgetting, and undoing records, with indexed fields, privacy levels, and links.
- Add agent setup and removal, lifecycle hooks, automatic local backups, restore, and full erase.

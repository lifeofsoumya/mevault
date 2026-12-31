# Security policy

## Supported versions

The latest 0.x release is supported with security fixes.

## Reporting a vulnerability

Please report vulnerabilities privately through GitHub's private vulnerability reporting on this repository's Security tab. Do not open a public issue for an unpatched vulnerability. Include steps to reproduce and the affected version when possible. Do not include vault contents or recovery codes.

## Scope

Reports are in scope when they show a security impact in mevault's code or release artifacts, including unauthorized access to or modification of vault data, key handling, or unsafe behavior in the MCP stdio interface.

The following are outside the security boundary: compromise of the user's macOS account or device, a malicious process running as the same user, and data exposure after an agent sends fetched records to its model provider or stores them in local transcripts. General feature requests and issues without a security impact should use the issue tracker.

## Threat model and limitations

Mevault stores its SQLite database with SQLCipher encryption. On macOS, the vault key is stored in the Keychain. File permissions restrict the vault files, but another process running as the same macOS user can run mevault and access the vault. The app's owner commands require a terminal to reduce accidental use, not to stop a determined same-user process.

MCP client names are supplied by the connecting caller. They are labels used by the private-record allowlist, not authenticated identities; a caller that can connect can claim an allowed name. Private records therefore do not protect against an untrusted process with access to the user's account.

When an agent fetches records, the agent may send that data to its model provider and may retain it in local transcripts. Mevault cannot control those systems. Password, key, card-number, and ID-number rejection is best effort and is not a guarantee that sensitive data will be detected.

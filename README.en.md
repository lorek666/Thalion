# Thalion (泰然)

[中文](README.md)

Thalion is an open-source desktop agent for everyday users. Inside a folder you choose, it sorts files, edits documents, looks things up and runs commands. It asks for your approval before making changes.

> Status: early development (M0: macOS command-line build). Not ready for daily use.

## Design principles
- **Ask before acting**: writing, deleting, running commands and network access all need your approval; dangerous actions are confirmed every time.
- **Only the folder you choose**: paths outside the workspace and sensitive files such as `.env`, keys and `~/.ssh` are always refused.
- **Undo file changes.** Built-in file tools create a restore point before each change, even in folders without Git. Commands, uploads and external services can have lasting effects. Thalion flags those risks when it asks for approval.
- **Commands run in a sandbox**: on macOS the system sandbox limits what a command can reach; if the sandbox is unavailable, the command is refused.
- **Credentials stay off disk**: API keys live only in the system keychain, and logs are redacted by default.

## Build from source
Requires Rust (the version is pinned in `rust-toolchain.toml`; rustup installs it automatically).

```
cargo build --workspace
cargo test --workspace
```

## Contributing
See [CONTRIBUTING.md](CONTRIBUTING.md). Please report security issues privately as described in [SECURITY.md](SECURITY.md).

## License
[Apache-2.0](LICENSE). Borrowed third-party code is listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

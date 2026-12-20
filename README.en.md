# Thalion (泰然)

[中文](README.md)

## User guides

- [Quickstart](docs/en/quickstart.md)
- [Security and permissions](docs/en/security-and-permissions.md)
- [Memory and background jobs](docs/en/memory-and-jobs.md)
- [Usage and diagnostics](docs/en/usage-and-diagnostics.md)
- [CLI and development guide](docs/en/cli-guide.md)

Thalion is an open-source desktop agent for everyday users. The desktop preview can chat, list files in a folder you choose, and move files after you approve. Use the CLI below to edit documents or run commands.

> You can try the macOS CLI and desktop previews from source. This guide does not provide a desktop installer. Use copies of files for your first run.

## Design principles
- **Ask before acting**: tools ask for approval before writing, deleting, running commands or accessing the network; dangerous actions are confirmed every time.
- **Only the folder you choose**: paths outside the workspace and sensitive files such as `.env`, keys and `~/.ssh` are always refused.
- **Undo file changes.** Built-in file tools create a restore point before each change, even in folders without Git. Commands, uploads and external services can have lasting effects. Thalion flags those risks when it asks for approval.
- **Commands run in a sandbox**: on macOS the system sandbox limits what a command can reach; if the sandbox is unavailable, the command is refused.
- **Credentials stay in the system keychain**: do not paste your API key into terminal commands or chat. Runtime logs are redacted by default.

## macOS CLI quick start

**1. Build the CLI and choose a trial folder.** From the repository root, run the following with the Rust version in [rust-toolchain.toml](rust-toolchain.toml):

```sh
cargo build --locked -p thalion-cli --bins
./target/debug/thalion --help
```

This builds both the CLI and its companion for running commands in the sandbox. Run the remaining commands from the repository root too. Create a folder, put copies of a few non-sensitive files in it, and replace `./trial` below with that folder. If you set a custom Cargo target directory, use its binary path instead.

**2. Test your model connection.** A live connection currently needs an existing generic password in the macOS Keychain. The CLI reads credentials; it has no command to save a key. The service name is `thalion-anthropic` for Anthropic, `thalion-gemini` for Gemini, or `thalion` for a relay. The default account is `default`. For another account, add `--keyring-account ACCOUNT` to each connection or chat command. The account name is not the key.

This example uses Anthropic. Replace `MODEL_ID` with a model ID your account can use:

```sh
./target/debug/thalion test-connection --provider anthropic --model MODEL_ID
./target/debug/thalion chat --provider anthropic --model MODEL_ID --workspace "./trial"
```

The connection test reports tool calling, streaming, long context and prompt caching. For Gemini, replace `anthropic` with `gemini` in both commands. For a relay you trust, use `--provider relay` and add `--base-url` followed by its HTTPS base URL. Official providers do not accept a custom URL. **The model connection is separate from network tools**: chat content and tool results used to answer it go to the selected model service. Refusing a network tool does not make the conversation offline.

**3. Try sorting and undoing.** In chat, ask “Sort the files in this folder by extension.” Check the paths in the approval prompt. To approve, enter `yes` in English or `是` in Chinese; enter `no` or `否` to refuse. An undo hint appears only when Thalion confirms a reversible change by a built-in file tool, even if the task only partly succeeds. Refusal alone or a confirmed no-change operation does not produce a hint.

At the next message prompt, press Ctrl-D to leave chat. Replace `TASK_ID` with the ID in the undo hint. Use the original workspace and Thalion data directory:

```sh
./target/debug/thalion undo TASK_ID --workspace "./trial"
```

Check the counts of restored files and conflicts. Conflicting files are not overwritten; inspect them yourself. Undo applies to recorded built-in file operations, not external commands or services.

**Resume a conversation.** Restart with the same workspace, provider endpoint, keychain account, model and Thalion data directory:

```sh
./target/debug/thalion chat --resume --provider anthropic --model MODEL_ID --workspace "./trial"
```

Enter a new message when prompted. Thalion restores recent, verified, completed conversation text only; it neither replays tools nor carries forward approvals. If there is no matching history, omit `--resume` to start a new chat. To select the interface language explicitly, add `--locale en` or `--locale zh-CN`.

## Try the desktop preview from source

On first use, Thalion follows your system language, falling back to English if it is unavailable or unsupported. Choose English or Simplified Chinese. Your saved choice takes precedence next time. If saving fails, retry or use the language for this session without replacing your existing setting.

Select **Continue** to connect a model. The default is a custom relay with no prefilled address; official providers are also available. Enter your key and, for a relay, its address. Select **Test connection**. A relay can see everything sent to the model, including file contents and command results. Search the model list or enter an exact model ID. **Check model** sends test messages, not your files, and may incur token charges.

Review the four results and select **Save this model**. Models without tool support are limited to chat. Testing sends the key to the provider you chose. Thalion stores it locally in your system credential store only after you save the model. For the same destination, leave the key field blank to reuse it next time. Going back without saving leaves the previous selection intact.

Select **Choose a working folder**, then **Browse folders…** to open the system folder picker. Cancelling keeps any previous choice. Choosing a folder does not read its files, send them to your provider or approve changes. After you pick a folder, the folder conversation opens.

With a model that supports tools, select **Sort files by type**. Your provider can see your messages and the listed file names; this sorting flow does not send file contents to the model. When Thalion proposes moves, check each source and destination, then select **Approve these moves** or **Keep these files in place**. Your choice applies only to that batch.

**Verified moves** shows where the files went. If Thalion cannot verify some changes, inspect the folder before trying again. To restore them, select **Undo file moves** before leaving the conversation. If a new file occupies an original location, Thalion will not overwrite it. To restore the original, first move the new file aside, then select **Retry undo**.

With the repository's pinned Rust, Node and pnpm versions on your development machine, run these commands from the repository root:

```sh
pnpm install --frozen-lockfile --ignore-scripts --ignore-pnpmfile
pnpm -C apps/desktop build
cargo run --locked -p thalion-desktop
```

Building the entire Rust workspace also requires building those frontend assets first. A CLI-only build does not.

### Token usage dashboard

On **Choose your language**, select **View token usage**. You don't need to connect a model first. The same button appears at the bottom of **Folder conversation**. Wait for any task or undo to finish. If asked whether to leave, select **Stay here** first.

By default, the dashboard groups model calls saved on this device by **Session**. Select **Task** to see tasks within each session or **Model** to compare models by provider. Use **Previous page** and **Next page** to browse up to 20 groups per page. **Refresh** reloads the current page. **Back** closes the dashboard.

For example, **Calls with data: 2/3** under **Input** means the count includes only two of the three calls. **Not reported** means the provider supplied no count, not that it reported `0`. Likewise, **Not available** for **Cache hit rate** does not mean 0%. Expand **More counts and local estimate** to see **Estimated input (not a bill)** separately from reported counts.

## Contributing
See [CONTRIBUTING.md](CONTRIBUTING.md). Please report security issues privately as described in [SECURITY.md](SECURITY.md).

## License
[Apache-2.0](LICENSE). Borrowed third-party code is listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

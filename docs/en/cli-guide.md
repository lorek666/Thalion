# CLI and development guide

## Build

Use the Rust, Node, and pnpm versions pinned by the repository. From the repository root, install frontend dependencies and build the desktop preview:

~~~sh
pnpm install --frozen-lockfile --ignore-scripts --ignore-pnpmfile
pnpm -C apps/desktop build
cargo run --locked -p thalion-desktop
~~~

To use only the CLI, build its binary:

~~~sh
cargo build --locked -p thalion-cli --bins
./target/debug/thalion --help
~~~

## CLI commands

<code>thalion</code> provides these commands:

- <code>thalion chat</code>: start an interactive chat. Select a service with <code>--provider anthropic|gemini|relay</code>, a model with <code>--model MODEL_ID</code>, and a workspace with <code>--workspace PATH</code>. A relay also needs an HTTPS base URL via <code>--base-url URL</code> or <code>THALION_BASE_URL</code>.
- <code>thalion test-connection</code>: test the connection and check tool calls, streaming, long context, and prompt caching.
- <code>thalion undo TASK_ID --workspace PATH</code>: undo file changes recorded for a task.
- <code>thalion eval run evals/tasks</code>: run the repository's offline Evals. <code>--min-pass</code> must be between 0.9 and 1.0.
- <code>thalion eval live --provider PROVIDER --model MODEL_ID</code>: run live model behavior checks. This connects to a service and may incur charges.

Live connections require credentials already stored in the system Keychain. Anthropic uses service <code>thalion-anthropic</code>, Gemini uses <code>thalion-gemini</code>, and compatible relays use <code>thalion</code>. The default account is <code>default</code>. The CLI does not accept a Key in a command-line argument or config file.

Use the global <code>--locale zh-CN</code> or <code>--locale en</code> option to select the interface language. Interactive chat supports <code>/compact</code> to shorten older context. Restart with <code>--resume</code> to restore verified conversation text; earlier tools are not rerun and earlier approvals are not restored.

## Evals and checks

<code>eval run</code> executes the repository's task fixtures locally and does not need live model credentials. Checkers validate task artifacts and safety boundaries. <code>eval live</code> is the command that accesses a live service. Before submitting changes, follow the format, test, dependency, and Eval checks in the [contributor guide](../../CONTRIBUTING.md).

## Logs and troubleshooting

The CLI stores runtime and usage records locally, with credentials and sensitive fields redacted from logs. Do not paste an API key into chat or a shell command. If a connection fails, check the service address, the saved credential for the matching Keychain service and account, account balance, and network.

If <code>--resume</code> cannot find verified matching history, check that the workspace, provider, Keychain account, and model match the earlier chat. Remove <code>--resume</code> to start a new chat when you do not need recovery. Undo reports conflicts and does not force-overwrite a destination file.

See [Security and permissions](security-and-permissions.md) for product boundaries and [Usage and diagnostics](usage-and-diagnostics.md) for token counts and diagnostic archives.

## Read next

- [Quickstart](quickstart.md)
- [Contributing](../../CONTRIBUTING.md)

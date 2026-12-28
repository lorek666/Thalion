# Quickstart

Thalion is an open-source desktop agent. The current desktop preview can chat, inspect file names in a folder you choose, and move files after you approve. Use the macOS CLI to edit documents or run commands. For your first run, use copies that contain no sensitive information.

## Step 1: Build and prepare a trial folder

From the repository root, build the CLI and its command sandbox launcher:

~~~sh
cargo build --locked -p thalion-cli --bins
./target/debug/thalion --help
~~~

Create a trial folder and put a few non-sensitive file copies in it. Replace <code>./trial</code> in the examples below with that folder. The workspace is the area Thalion can access. Selecting a folder does not read file contents, send them to a model, or change them.

## Step 2: Test a model connection

The CLI supports Anthropic, Gemini, and OpenAI-compatible relays. A live connection currently needs an API key already stored in the macOS system Keychain. The CLI reads saved credentials; it has no command to save a key. The default Keychain account is <code>default</code>; this is an account name, not a key.

Anthropic example (replace <code>MODEL_ID</code> with a model available to your account):

~~~sh
./target/debug/thalion test-connection --provider anthropic --model MODEL_ID
./target/debug/thalion chat --provider anthropic --model MODEL_ID --workspace "./trial"
~~~

For Gemini, replace <code>anthropic</code> with <code>gemini</code>. For a relay, use <code>--provider relay --base-url "https://your-relay.example"</code>. A relay receives the content sent to the model, including chat messages and tool results such as file contents read by the model. Do not use a relay you do not trust with private files.

## Step 3: Sort and undo

In chat, enter “Sort the files in this folder by extension.” Review the source and destination paths in each approval prompt. In English, enter <code>yes</code> to approve or <code>no</code> to refuse. In Chinese, use <code>是</code> or <code>否</code>. Approval applies to the current request only.

The task report's undo hint contains a task ID. After leaving chat, run this command in the same workspace:

~~~sh
./target/debug/thalion undo TASK_ID --workspace "./trial"
~~~

Check the restored and conflict counts. Undo does not overwrite a conflicting file with the same name. It reverses recorded built-in file operations; it does not reverse command or external-service side effects.

## Desktop preview

1. Choose a trusted relay or an official provider. For a relay, enter its HTTPS address. Enter the key, select **Test connection**, choose a model and select **Check model**. These checks contact the provider and may incur charges. Verify tool support and select **Save this model**.
2. Select **Choose a working folder**, then **Browse folders…** and pick the trial folder. Select **Sort files by type**. The model sees your messages and the listed file names. This workflow keeps file contents on your device.
3. Check each source and destination. Select **Approve these moves** or **Keep these files in place**. To restore the files, select **Undo file moves** before leaving the conversation. If a new file occupies an original location, inspect it and move it aside before selecting **Retry undo**.

See the [CLI and development guide](cli-guide.md) for build commands and [Security and permissions](security-and-permissions.md) for access boundaries.

## Read next

- [CLI and development guide](cli-guide.md)
- [Security and permissions](security-and-permissions.md)
- [Memory and background jobs](memory-and-jobs.md)
- [Usage and diagnostics](usage-and-diagnostics.md)

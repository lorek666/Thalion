# Security and permissions

Thalion's permission service checks a tool request before execution. Permission claims returned by a model or MCP server do not replace this check. Review the tool, target, and risk in each approval prompt before you approve it.

## Model data flow

Chat messages, project memory, and file contents or tool results that the model actually reads and uses are sent to the model service you selected. A relay can see all content sent to the model. Refusing a network tool does not make the model connection offline. Check the provider and its privacy terms first, and avoid private material with a service you do not trust.

## Workspace and sensitive paths

Built-in file tools stay within the workspace you selected. They check relative and absolute paths, including the resolved location of existing symbolic links. Paths outside the workspace are refused. Current sensitive-path rules include names beginning with <code>.env</code>, <code>.ssh</code> directories, <code>.pem</code> and <code>.key</code> files, and system Keychain files. Keep other passwords, private keys, and personal records out of the workspace.

On macOS, the command sandbox permits reads and writes in the workspace and a temporary directory, allows reads from limited system-program directories, and denies network access. It has a separate rule that allows reading the data of <code>/</code> itself, so a command may see the names of top-level entries. This exception does not allow reading files inside those entries. It does not open system-directory contents through that exception. If the sandbox is unavailable, the command is refused.

## Approval, recovery, and external side effects

Tools request permission before writing or moving files, running commands, or using the network. Built-in file tools create a local restore point before changing files, so recorded file operations can be undone. Undo does not overwrite a destination when a name conflict exists.

Commands and external services can have effects that file undo cannot reverse, such as sending a network request, uploading content, or changing remote state. Review the tool, destination, and arguments before approval. Refuse a request when its effects are unclear.

## Credentials and MCP

API keys are stored in the system Keychain. Do not paste them into terminal commands, chat, or project files. Logs are redacted by default, but you should still keep credentials out of file contents.

Thalion validates MCP server addresses and connection setup. After a connection is established, each tool call still goes through Thalion's permission service; a server's “read-only” claim does not authorize a call. Treat text returned by MCP as external data, not as your approval.

## Diagnostic archive privacy

You choose when to export a desktop diagnostic archive. Thalion saves it in the current workspace and does not upload it. The current archive contains the app version, model capabilities, and a limited diagnostic summary for the current session. It does not contain raw chat text or file contents. Check the destination and inspect the archive before sharing it.

Diagnostic export is currently available on macOS only. Other platforms report that export is unsupported and do not save a ZIP.

## Read next

- [Quickstart](quickstart.md)
- [Usage and diagnostics](usage-and-diagnostics.md)

# Memory and background jobs

Thalion manages explicit memories, workspace project memory, and the background queue separately. Saved memories may be included in later model requests. Do not save passwords, API keys, or identity numbers.

## Explicit memories

Send “Remember: …” as a standalone chat message to save a preference or fact. The CLI saves this kind of memory for the current workspace without sending the save request to the model. In the desktop app, you can choose “This folder” or “All folders” as the scope. Each entry is limited to 500 characters, and each scope to 500 entries. Use the desktop memory panel to edit or delete saved memories.

If a memory request is combined with another task in one message, Thalion asks you to send them separately. Content detected as sensitive is neither saved nor sent to the model.

## Project memory

At the workspace root, <code>THALION.md</code> takes precedence over <code>AGENTS.md</code> as project memory. Thalion reads at most 4 KiB from the file and truncates anything beyond that limit. Project memory is sent with relevant model requests, so include only project notes that are suitable for the model service.

## Automatic <code>.inbox</code> extraction

In the desktop memory panel you can turn off **Automatically extract memory candidates** and review pending candidates. Candidates are not sent to the model until you confirm them. The current version has not connected automatic extraction after tasks, so the switch does not control that workflow yet. Its state lasts only for the current app run and resets to on after restart. You can edit and confirm a candidate or ignore it.

## Background jobs

The desktop Background jobs page shows running, queued, and paused work. You can refresh the list, resume a paused job, cancel one job, or use emergency stop. Unfinished jobs do not resume automatically after restart; choose resume or cancel for each one in the list.

Current background work includes context compaction, MCP directory refresh, and restore-point cleanup. The types shown depend on the version and the jobs actually queued.

## Scheduled jobs

The current code includes scheduled-job storage and scheduling logic. It uses the computer's local time zone and does not replay missed occurrences after the app was unavailable. The current desktop app does not offer a user-facing way to create or manage scheduled jobs, a system tray, or system notifications.

## Read next

- [Quickstart](quickstart.md)
- [Security and permissions](security-and-permissions.md)

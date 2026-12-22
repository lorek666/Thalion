# Usage and diagnostics

## Token usage dashboard

The desktop Token usage dashboard reports model calls saved on this device. Group them by session, task, or model. The dashboard is paginated, with up to 20 groups per page.

A provider may report only some input or output counts. “Recorded X / Y calls” means only X calls reported that count; missing calls are not counted as zero. An explicit <code>0</code> differs from “not reported.” An unavailable cache-hit rate also does not mean zero. Local estimates appear separately and are not provider billing figures.

## Estimates and provider counts

The dashboard shows provider-reported counts when available and lists a local input estimate separately. Tokenizers and provider accounting methods can differ, so estimates may not match a bill. Use the model provider's billing records for charges.

## Export a diagnostic archive

In desktop Settings, open Diagnostics, select Export diagnostics, and choose a new <code>.zip</code> filename in the current workspace from the native save dialog. Wait for active work to finish first. Export fails without replacing an existing file if the name is taken or the destination cannot be verified.

The diagnostic ZIP contains the app version, model capabilities, and a limited diagnostic summary for the current session. It does not contain raw chat text or file contents. Thalion saves it locally and does not upload it. Inspect the file before sharing.

Diagnostic export is currently available on macOS only. Linux, Windows, and other unsupported platforms do not save a diagnostic ZIP.

## Privacy boundaries

Usage and diagnostic observations are stored locally. Chat content, project memory, and tool results read by the model follow the data flow described in [Security and permissions](security-and-permissions.md). A diagnostic archive is not a chat backup or a complete audit record.

## Read next

- [Security and permissions](security-and-permissions.md)
- [CLI and development guide](cli-guide.md)

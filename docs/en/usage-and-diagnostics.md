# Usage and diagnostics

## Token usage dashboard

The desktop Token usage dashboard reports model calls saved on this device. Group them by session, task, or model. The dashboard is paginated, with up to 20 groups per page.

A provider may report only some input or output counts. **Calls with data: 2/3** means two of three calls reported that count. The total includes only those two calls. **Not reported** differs from an explicit <code>0</code>. An unavailable cache-hit rate also does not mean zero. Local estimates appear separately and are not provider billing figures.

## Estimates and provider counts

The dashboard shows provider-reported counts when available and lists a local input estimate separately. Tokenizers and provider accounting methods can differ, so estimates may not match a bill. Use the model provider's billing records for charges.

## Export a diagnostic archive

Wait for active work to finish. At the bottom of **Folder conversation**, open **Diagnostics** and select **Export diagnostics**. In the save dialog, choose a new <code>.zip</code> name and save it directly in the root of the current local working folder. Export fails without replacing an existing file if the name is taken or the destination cannot be verified.

The diagnostic ZIP contains the app version, model capabilities, and a limited diagnostic summary for the current session. It does not contain raw chat text or file contents. Thalion saves it locally and does not upload it. Inspect the file before sharing.

Diagnostic export is currently available on macOS only. Linux, Windows, and other unsupported platforms do not save a diagnostic ZIP.

## Privacy boundaries

Usage and diagnostic observations are stored locally. Chat content, project memory, and tool results read by the model follow the data flow described in [Security and permissions](security-and-permissions.md). A diagnostic archive is not a chat backup or a complete audit record.

## Read next

- [Security and permissions](security-and-permissions.md)
- [CLI and development guide](cli-guide.md)

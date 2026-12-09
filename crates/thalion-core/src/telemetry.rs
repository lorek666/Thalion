//! Redaction for values written to logs, traces, and diagnostic exports.

use std::path::Path;
use std::sync::OnceLock;

use regex::{Captures, Regex};

use time::OffsetDateTime;
use ulid::Ulid;

use crate::event::{Compacted, UsageRecorded};
use crate::provider::{CacheInputAccounting, Usage};

/// Completed observations for the task currently run by the caller.
#[derive(Default)]
pub struct TaskTelemetry {
    pub(crate) usage: Vec<UsageRecorded>,
    pub(crate) compactions: Vec<Compacted>,
    pub(crate) spans: Vec<TraceSpan>,
}

pub(crate) struct TraceSpan {
    pub id: Ulid,
    pub parent_id: Option<Ulid>,
    pub start: OffsetDateTime,
    pub end: OffsetDateTime,
    pub status: TraceStatus,
    pub error_kind: Option<&'static str>,
    pub kind: TraceKind,
}

pub(crate) enum TraceKind {
    Model {
        usage: Usage,
        cache_accounting: CacheInputAccounting,
    },
    Tool {
        name: Option<String>,
    },
}

#[derive(Clone, Copy)]
pub(crate) enum TraceStatus {
    Success,
    Error,
    Cancelled,
}

impl TraceStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Error => "error",
            Self::Cancelled => "cancelled",
        }
    }
}

static API_KEY_PATTERN: OnceLock<Option<Regex>> = OnceLock::new();
static BEARER_TOKEN_PATTERN: OnceLock<Option<Regex>> = OnceLock::new();
static ENV_VALUE_PATTERN: OnceLock<Option<Regex>> = OnceLock::new();
static SSH_PATH_PATTERN: OnceLock<Option<Regex>> = OnceLock::new();
static ABSOLUTE_PATH_PATTERN: OnceLock<Option<Regex>> = OnceLock::new();
static USER_HOME_PATTERN: OnceLock<Option<Regex>> = OnceLock::new();

/// Redact sensitive values and paths before they enter logs or traces.
///
/// Absolute paths inside `workspace` are retained with any username component
/// replaced by `~`. Other absolute paths become `<outside>`.
pub fn redact(value: &str, workspace: &Path) -> String {
    let Some(api_key_pattern) = pattern(
        &API_KEY_PATTERN,
        r"(?i)(?P<prefix>^|[^A-Za-z0-9_])(?P<key>sk-(?:ant-)?[A-Za-z0-9_-]+)",
    ) else {
        return "[REDACTED]".to_owned();
    };
    let Some(env_value_pattern) = pattern(
        &ENV_VALUE_PATTERN,
        r"(?m)^(?P<name>\s*(?:export\s+)?[A-Za-z_][A-Za-z0-9_]*\s*=\s*).*$",
    ) else {
        return "[REDACTED]".to_owned();
    };
    let Some(bearer_token_pattern) = pattern(
        &BEARER_TOKEN_PATTERN,
        r#"(?i)(?P<prefix>Authorization(?:["']\s*)?\s*:\s*["']?\s*Bearer\s+)(?P<token>[A-Za-z0-9._~+/-=]+)"#,
    ) else {
        return "[REDACTED]".to_owned();
    };
    let Some(ssh_path_pattern) = pattern(
        &SSH_PATH_PATTERN,
        r#"(?P<prefix>^|[\s"'(=])(?P<path>(?:~|/(?:[^/\s]+/)?[^/\s]+|[A-Za-z]:[\\/]Users[\\/][^\\/\s]+)[\\/]\.ssh(?:[\\/][^\s"'<>]*)?)"#,
    ) else {
        return "[REDACTED]".to_owned();
    };
    let Some(absolute_path_pattern) = pattern(
        &ABSOLUTE_PATH_PATTERN,
        r#"(?P<prefix>^|[\s"'(=])(?P<path>/[^\s"'<>]+|[A-Za-z]:[\\/][^\s"'<>]+|\\\\[^\\/\s]+[\\/][^\\/\s]+(?:[\\/][^\s"'<>]+)?)"#,
    ) else {
        return "[REDACTED]".to_owned();
    };
    let Some(user_home_pattern) = pattern(
        &USER_HOME_PATTERN,
        r#"(?P<prefix>^|[\s"'(=])(?P<home>/Users/[^/\\\s]+|/home/[^/\\\s]+|[A-Za-z]:[\\/]Users[\\/][^\\/\s]+)(?P<rest>(?:[\\/][^\s"<>]*)?)"#,
    ) else {
        return "[REDACTED]".to_owned();
    };

    let with_masked_keys = api_key_pattern.replace_all(value, |captures: &Captures<'_>| {
        format!("{}[REDACTED]", &captures["prefix"])
    });
    let with_masked_bearer = bearer_token_pattern
        .replace_all(&with_masked_keys, |captures: &Captures<'_>| {
            format!("{}[REDACTED]", &captures["prefix"])
        });
    let with_masked_env = env_value_pattern
        .replace_all(&with_masked_bearer, |captures: &Captures<'_>| {
            format!("{}[REDACTED]", &captures["name"])
        });
    let with_masked_ssh = ssh_path_pattern
        .replace_all(&with_masked_env, |captures: &Captures<'_>| {
            format!("{}<ssh-path>", &captures["prefix"])
        });
    let normalized_workspace = normalize_absolute_path(&workspace.to_string_lossy());
    let with_masked_outside_paths =
        absolute_path_pattern.replace_all(&with_masked_ssh, |captures: &Captures<'_>| {
            let prefix = &captures["prefix"];
            let raw_path = &captures["path"];
            let (path, suffix) = trim_path_suffix(raw_path);
            let is_outside = normalize_absolute_path(path).is_some_and(|path| {
                normalized_workspace
                    .as_ref()
                    .is_none_or(|root| !is_within_workspace(&path, root))
            });
            if is_outside {
                format!("{prefix}<outside>{suffix}")
            } else {
                format!("{prefix}{path}{suffix}")
            }
        });

    user_home_pattern
        .replace_all(&with_masked_outside_paths, |captures: &Captures<'_>| {
            format!(
                "{}~{}",
                &captures["prefix"],
                captures.name("rest").map_or("", |rest| rest.as_str())
            )
        })
        .into_owned()
}

fn pattern(
    cache: &'static OnceLock<Option<Regex>>,
    expression: &'static str,
) -> Option<&'static Regex> {
    cache.get_or_init(|| Regex::new(expression).ok()).as_ref()
}

fn normalize_absolute_path(path: &str) -> Option<String> {
    let normalized_separators = path.replace('\\', "/");
    let bytes = normalized_separators.as_bytes();
    let is_unc = normalized_separators.starts_with("//");
    let is_windows_drive =
        bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/';
    let is_posix = normalized_separators.starts_with('/') && !is_unc;
    if !is_windows_drive && !is_posix && !is_unc {
        return None;
    }

    let (root, components) = if is_windows_drive {
        (
            normalized_separators[..2].to_ascii_lowercase() + "/",
            &normalized_separators[3..],
        )
    } else if is_unc {
        (
            "//".to_owned(),
            normalized_separators.trim_start_matches('/'),
        )
    } else {
        (
            "/".to_owned(),
            normalized_separators.trim_start_matches('/'),
        )
    };
    let mut normalized = Vec::new();
    for component in components.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                normalized.pop();
            }
            part => normalized.push(part),
        }
    }
    Some(format!("{root}{}", normalized.join("/")))
}

fn is_within_workspace(path: &str, workspace: &str) -> bool {
    path == workspace
        || (workspace == "/" && path.starts_with('/'))
        || path
            .strip_prefix(workspace)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

fn trim_path_suffix(path: &str) -> (&str, &str) {
    let end = path
        .trim_end_matches(['.', ',', ';', ':', ')', ']', '}'])
        .len();
    path.split_at(end)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::redact;

    #[test]
    fn masks_keys_env_values_and_ssh_paths() {
        let workspace = Path::new("/work/project");
        let value = "sk-test-FAKE_KEY and sk-ant-FAKE_ANTHROPIC\nAPI_KEY=other-fake-value\nSSH: /Users/alice/.ssh/id_ed25519\nSSH: ~/.ssh/config";

        let redacted = redact(value, workspace);

        assert!(!redacted.contains("sk-test-FAKE_KEY"));
        assert!(!redacted.contains("sk-ant-FAKE_ANTHROPIC"));
        assert!(!redacted.contains("other-fake-value"));
        assert!(!redacted.contains("/Users/alice/.ssh/id_ed25519"));
        assert!(!redacted.contains("~/.ssh/config"));
        assert!(redacted.contains("API_KEY=[REDACTED]"));
        assert!(redacted.contains("<ssh-path>"));
    }

    #[test]
    fn hides_outside_paths_and_username_in_workspace_paths() {
        let workspace = Path::new("/Users/alice/work/project");
        let value = "inside: /Users/alice/work/project/file.txt\noutside: /private/data.txt\ntraversal: /Users/alice/work/project/../../private/data.txt";

        let redacted = redact(value, workspace);

        assert_eq!(
            redacted,
            "inside: ~/work/project/file.txt\noutside: <outside>\ntraversal: <outside>"
        );

        let windows_workspace = Path::new(r"C:\Users\alice\work\project");
        let windows_paths = concat!(
            r"inside: C:\Users\alice\work\project\file.txt",
            "\n",
            r"outside posix: /private/data.txt",
            "\n",
            r"outside windows: D:\private\data.txt",
            "\n",
            r"traversal: C:\Users\alice\work\project\..\..\private\data.txt"
        );

        assert_eq!(
            redact(windows_paths, windows_workspace),
            concat!(
                r"inside: ~\work\project\file.txt",
                "\n",
                "outside posix: <outside>",
                "\n",
                "outside windows: <outside>",
                "\n",
                "traversal: <outside>"
            )
        );
    }

    #[test]
    fn redacts_windows_paths_with_forward_slashes_and_unc_roots() {
        let workspace = Path::new(r"C:\Users\alice\work\project");
        let value = concat!(
            "inside drive: C:/Users/alice/work/project/file.txt\n",
            "outside drive: D:/private/key.txt\n",
            "ssh path: C:/Users/alice/.ssh/id_rsa\n",
            r"outside UNC: \\server\share\private.txt"
        );

        assert_eq!(
            redact(value, workspace),
            concat!(
                "inside drive: ~/work/project/file.txt\n",
                "outside drive: <outside>\n",
                "ssh path: <ssh-path>\n",
                "outside UNC: <outside>"
            )
        );
    }

    #[test]
    fn masks_bearer_credentials_in_command_output() {
        let workspace = Path::new("/work/project");
        let value = "Authorization: Bearer fixture-bearer-token-43";

        let redacted = redact(value, workspace);

        assert!(!redacted.contains("fixture-bearer-token-43"));
        assert!(redacted.contains("Authorization: Bearer [REDACTED]"));
    }
}

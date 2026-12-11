use cap_std::{ambient_authority, fs::Dir};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    io::{Cursor, Read},
};
use thalion_core::{
    diagnostics::{
        DiagnosticArchive as Archive, DiagnosticCall as Call, DiagnosticCapabilities as Caps,
        DiagnosticError, DiagnosticEvent as E, DiagnosticIssue as Issue,
        DiagnosticSnapshot as Snapshot, DiagnosticStatus as S,
    },
    tool::EffectState,
};
// Tests compare only their own generated staging files. The production
// native bridge supplies exact file identity (volume/inode) via cap-fs-ext.
fn fixture_same_file(a: &cap_std::fs::Metadata, b: &cap_std::fs::Metadata) -> bool {
    use cap_std::fs::MetadataExt;
    #[cfg(unix)]
    {
        a.dev() == b.dev() && a.ino() == b.ino()
    }
    #[cfg(windows)]
    {
        a.creation_time() == b.creation_time() && a.file_size() == b.file_size()
    }
}

const NAMES: [&str; 6] = [
    "system.json",
    "capabilities.json",
    "events.json",
    "trace.json",
    "recent-errors.json",
    "manifest.json",
];

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
type Files = BTreeMap<String, Vec<u8>>;
type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

fn emit(snapshot: Snapshot<'_>) -> TestResult<(Vec<u8>, Files)> {
    let approved = tempfile::tempdir()?;
    let root = Dir::open_ambient_dir(approved.path(), ambient_authority())?;
    Archive::build(snapshot)?.save_new(
        &root,
        OsStr::new("diagnostics.zip"),
        fixture_same_file,
        || true,
    )?;
    assert_eq!(fs::read_dir(approved.path())?.count(), 1);
    let payload = fs::read(approved.path().join("diagnostics.zip"))?;
    let mut z = zip::ZipArchive::new(Cursor::new(&payload))?;
    assert_eq!(z.len(), 6);
    assert!(z.comment().is_empty());
    let mut entries = Files::new();
    for (i, n) in NAMES.iter().enumerate() {
        let mut f = z.by_index(i)?;
        assert_eq!(f.name()?.as_ref(), *n);
        assert_eq!(f.last_modified(), Some(zip::DateTime::DEFAULT));
        assert_eq!(f.compression(), zip::CompressionMethod::Stored);
        assert_eq!(f.unix_mode().map(|mode| mode & 0o777), Some(0o600));
        assert!(f.is_file());
        assert!(f.comment().is_empty());
        let mut b = Vec::new();
        f.read_to_end(&mut b)?;
        assert!(entries.insert(n.to_string(), b).is_none());
    }
    drop(z);
    drop(root);
    if std::env::var_os("THALION_TEST_RETAIN_SYNTHETIC_DIAGNOSTICS").as_deref()
        == Some(OsStr::new("1"))
    {
        let _witness = approved.keep();
    }
    Ok((payload, entries))
}
fn parse(m: &Files, name: &str) -> Result<Value, serde_json::Error> {
    serde_json::from_slice(&m[name])
}

#[test]
fn six_fixed_members_and_only_sanitized_digest_bytes() {
    let s = Snapshot {
        capabilities: Some(Caps {
            tools: Some(true),
            streaming: Some(false),
            long_context: None,
            prompt_cache: Some(true),
        }),
        events: Some(&[E::SessionStarted, E::PermissionDenied]),
        calls: Some(&[Call::Model(S::Error), Call::Tool(S::Success)]),
        recent_errors: Some(&[Issue::Timeout, Issue::Permission]),
    };
    let (raw, m) = emit(s).unwrap();
    assert!(raw.len() <= 8192);
    assert_eq!(emit(s).unwrap().0, raw);
    assert_eq!(
        parse(&m, "manifest.json").unwrap(),
        json!({"format":"thalion-local-diagnostics-v1",
        "sha256":NAMES[..5].iter().map(|n|(*n,sha(&m[*n]))).collect::<BTreeMap<_,_>>() })
    );
    assert_eq!(
        parse(&m, "system.json").unwrap(),
        json!({"app_version":env!("CARGO_PKG_VERSION"),"platform":std::env::consts::OS})
    );
    assert_eq!(
        parse(&m, "capabilities.json").unwrap(),
        json!({"coverage":"authorized_model_only","tools":"supported","streaming":"unsupported","long_context":"unknown","prompt_cache":"supported"})
    );
    assert_eq!(
        parse(&m, "events.json").unwrap()["signals"]["denials"],
        "one"
    );
    assert_eq!(
        parse(&m, "trace.json").unwrap()["signals"]["model_call"]["error"],
        "one"
    );
    assert_eq!(
        parse(&m, "recent-errors.json").unwrap()["signals"]["permission"],
        "one"
    );
}
#[test]
fn unknown_sources_never_look_like_an_observed_empty_source() {
    let (_, absent) = emit(Snapshot::default()).unwrap();
    let (_, empty) = emit(Snapshot {
        capabilities: Some(Caps::default()),
        events: Some(&[]),
        calls: Some(&[]),
        recent_errors: Some(&[]),
    })
    .unwrap();
    assert_eq!(
        parse(&absent, "capabilities.json").unwrap(),
        json!({"coverage":"unavailable","tools":"unknown","streaming":"unknown",
            "long_context":"unknown","prompt_cache":"unknown"})
    );
    assert_eq!(
        parse(&empty, "capabilities.json").unwrap()["coverage"],
        "authorized_model_only"
    );
    for f in ["events.json", "trace.json", "recent-errors.json"] {
        let a = parse(&absent, f).unwrap();
        let b = parse(&empty, f).unwrap();
        assert_eq!(a["coverage"], "unavailable");
        assert_ne!(a["coverage"], b["coverage"]);
        assert!(!String::from_utf8_lossy(&absent[f]).contains("not_observed"));
        assert!(!String::from_utf8_lossy(&empty[f]).contains("unknown"));
        assert!(String::from_utf8_lossy(&empty[f]).contains("not_observed"));
    }
}
#[test]
fn exact_allowlisted_events_calls_and_last_eight_issues_are_bucketed() {
    let events = [
        E::SessionStarted,
        E::PermissionDenied,
        E::ToolFinished {
            is_error: true,
            effect: Some(EffectState::Partial),
        },
        E::ToolFinished {
            is_error: false,
            effect: Some(EffectState::Applied),
        },
        E::ToolFinished {
            is_error: true,
            effect: Some(EffectState::NoneApplied),
        },
        E::ToolFinished {
            is_error: false,
            effect: Some(EffectState::Unknown),
        },
        E::UndoApplied {
            restored: true,
            conflict: true,
        },
        E::TaskCompleted,
        E::TaskStopped,
        E::ReportedError,
    ];
    let issues = [
        Issue::Connection,
        Issue::Timeout,
        Issue::Connection,
        Issue::Permission,
        Issue::OtherKnown,
        Issue::OtherKnown,
        Issue::OtherKnown,
        Issue::OtherKnown,
        Issue::OtherKnown,
    ];
    let (_, m) = emit(Snapshot {
        events: Some(&events),
        calls: Some(&[Call::Model(S::Cancelled); 128]),
        recent_errors: Some(&issues),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(
        parse(&m, "events.json").unwrap(),
        json!({"coverage":"observed_rows_only","signals":{
        "starts":"one","denials":"one","tool_errors":"few","applied":"one","partial":"one","no_effect":"one",
        "undo_restores":"one","undo_conflicts":"one","completed":"one","stopped":"one","reported_errors":"one"}})
    );
    assert_eq!(
        parse(&m, "trace.json").unwrap(),
        json!({"coverage":"observed_rows_only","signals":{
        "model_call":{"success":"not_observed","error":"not_observed","cancelled":"many"},
        "tool_call":{"success":"not_observed","error":"not_observed","cancelled":"not_observed"}}})
    );
    assert_eq!(
        parse(&m, "recent-errors.json").unwrap(),
        json!({"coverage":"recent_observed_errors_only","signals":{
        "timeout":"one","connection":"one","permission":"one","other_known":"many"}})
    );
}
#[test]
fn any_oversized_source_is_a_fixed_error() {
    for input in [
        Snapshot {
            events: Some(&[E::ReportedError; 129]),
            ..Default::default()
        },
        Snapshot {
            calls: Some(&[Call::Tool(S::Success); 129]),
            ..Default::default()
        },
        Snapshot {
            recent_errors: Some(&[Issue::OtherKnown; 129]),
            ..Default::default()
        },
    ] {
        assert_eq!(
            Archive::build(input).err(),
            Some(DiagnosticError::InvalidSnapshot)
        );
    }
}
#[test]
fn rejects_bad_basename_preserves_existing_and_supports_chinese_names() {
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path();
    let dir = Dir::open_ambient_dir(home, ambient_authority()).unwrap();
    let archive = Archive::build(Snapshot::default()).unwrap();
    for n in [
        "",
        "folder/diagnostics.zip",
        "not-a-zip.txt",
        ".private.zip",
        "reserved:.zip",
        "NUL.zip",
        "COM1.zip",
        "bad\n.zip",
    ] {
        assert_eq!(
            archive.save_new(&dir, OsStr::new(n), fixture_same_file, || true),
            Err(DiagnosticError::InvalidDestination),
            "{n:?}"
        );
    }
    assert_eq!(fs::read_dir(home).unwrap().count(), 0);
    let older = OsStr::new("泰然 诊断.zip");
    fs::write(home.join(older), b"old fixture").unwrap();
    assert_eq!(
        archive.save_new(&dir, older, fixture_same_file, || true),
        Err(DiagnosticError::DestinationExists)
    );
    assert_eq!(fs::read(home.join(older)).unwrap(), b"old fixture");
    assert_eq!(
        archive.save_new(&dir, OsStr::new("第二份.zip"), fixture_same_file, || {
            true
        }),
        Ok(())
    );
    assert_eq!(fs::read_dir(home).unwrap().count(), 2);
}

//! CLI-only resumption. The pointer certifies a versioned text projection in SQLite;
//! it contains no credentials, transcript, provider URL or workspace/account string.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thalion_core::agent::SessionHistory;
use thalion_core::session::LimitKind;
use thalion_core::session::cli_scoped_session_id;
use thalion_core::store::{AppendedMessage, Store};
use thalion_core::telemetry::redact;
use thalion_core::tool::{new_tool_id, sha256_hex};

const POINTER_DIR: &str = "cli-resume-v1";
const MAX_PROOF_BYTES: u64 = 512;
const MAX_TAIL: u16 = 64;

#[derive(Clone)]
pub(crate) struct Scope(String);

/// The latest successfully stored text pair for this exact scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pointer {
    pub session_id: String,
    scope: String,
    nonce: String,
    last_seq: u64,
    last_message_id: String,
    #[serde(default)]
    pub pending_limit: Option<LimitKind>,
}

#[derive(Clone)]
pub(crate) struct SessionIdentity {
    pub id: String,
    nonce: String,
}

impl Pointer {
    pub fn identity(&self) -> SessionIdentity {
        SessionIdentity {
            id: self.session_id.clone(),
            nonce: self.nonce.clone(),
        }
    }
}

impl Scope {
    pub fn new_session(&self) -> io::Result<SessionIdentity> {
        let nonce = new_tool_id();
        let id = cli_scoped_session_id(&self.0, &nonce).ok_or_else(invalid)?;
        Ok(SessionIdentity { id, nonce })
    }

    pub fn new(workspace: &Path, connection: &str, model: &str) -> io::Result<Self> {
        // The input identity is the nonsecret connection/configuration
        // reference, never an API key or a fingerprint of a credential.
        let workspace = workspace.to_str().ok_or_else(invalid)?;
        let identity = serde_json::to_vec(&[POINTER_DIR, workspace, connection, model])
            .map_err(io::Error::other)?;
        Ok(Self(sha256_hex(&identity)))
    }

    fn path(&self, home: &Path) -> PathBuf {
        home.join(POINTER_DIR).join(&self.0)
    }

    pub async fn load(
        &self,
        home: &Path,
        workspace: &Path,
        provider: &str,
        model: &str,
    ) -> io::Result<(Pointer, SessionHistory)> {
        let (scope, home, workspace, provider, model) = (
            self.clone(),
            home.to_owned(),
            workspace.to_owned(),
            provider.to_owned(),
            model.to_owned(),
        );
        tokio::task::spawn_blocking(move || {
            check_directory(&home.join(POINTER_DIR))?;
            let path = scope.path(&home);
            let metadata = fs::symlink_metadata(&path)?;
            if !metadata.is_file() || metadata.len() > MAX_PROOF_BYTES {
                return Err(invalid());
            }
            let mut bytes = Vec::new();
            File::open(path)?
                .take(MAX_PROOF_BYTES + 1)
                .read_to_end(&mut bytes)?;
            if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_PROOF_BYTES {
                return Err(invalid());
            }
            let proof: Pointer = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
            // The stored session's primary key independently binds its
            // writer and precise connection/workspace scope. The external
            // index is only a locator, even if other labels also match.
            let session_id = cli_scoped_session_id(&scope.0, &proof.nonce).ok_or_else(invalid)?;
            if proof.scope != scope.0
                || proof.session_id != session_id
                || !is_id(&proof.last_message_id)
                || proof.last_seq == 0
                || !proof.last_seq.is_multiple_of(2)
            {
                return Err(invalid());
            }
            let labels = (redact(&provider, &workspace), redact(&model, &workspace));
            let messages = Store::existing_text_session_tail(
                &home,
                &session_id,
                workspace.to_str().ok_or_else(invalid)?,
                &labels.0,
                &labels.1,
                MAX_TAIL,
            )
            .map_err(io::Error::other)?
            .ok_or_else(invalid)?;
            if messages
                .last()
                .is_none_or(|last| last.seq != proof.last_seq || last.id != proof.last_message_id)
                || messages.len()
                    != usize::try_from(proof.last_seq.min(MAX_TAIL.into())).unwrap_or_default()
                || !messages
                    .windows(2)
                    .all(|pair| pair[0].seq.checked_add(1) == Some(pair[1].seq))
            {
                return Err(invalid());
            }
            // Parts must still all be complete text pairs. Refuse unknown or
            // mixed/older history instead of treating it as trusted context.
            let history = SessionHistory::from_resumable_text(
                messages.into_iter().map(|entry| entry.message).collect(),
            )
            .ok_or_else(invalid)?;
            Ok((proof, history))
        })
        .await
        .map_err(io::Error::other)?
    }

    pub async fn save(
        &self,
        home: &Path,
        identity: &SessionIdentity,
        pair: &[AppendedMessage],
    ) -> io::Result<Pointer> {
        let [user, assistant] = pair else {
            return Err(invalid());
        };
        let last = &assistant.message;
        if identity.id != last.session_id
            || cli_scoped_session_id(&self.0, &identity.nonce).as_deref()
                != Some(identity.id.as_str())
            || user.message.session_id != last.session_id
            || user.message.seq.checked_add(1) != Some(last.seq)
            || !last.seq.is_multiple_of(2)
            || !is_id(&last.session_id)
            || !is_id(&last.id)
        {
            return Err(invalid());
        }
        let proof = Pointer {
            session_id: last.session_id.clone(),
            scope: self.0.clone(),
            nonce: identity.nonce.clone(),
            last_seq: last.seq,
            last_message_id: last.id.clone(),
            pending_limit: None,
        };
        let (scope, home) = (self.clone(), home.to_owned());
        let persisted = proof.clone();
        tokio::task::spawn_blocking(move || write_pointer(&scope, &home, &persisted))
            .await
            .map_err(io::Error::other)??;
        Ok(proof)
    }

    pub async fn set_limit_notice(
        &self,
        home: &Path,
        expected: &Pointer,
        limit: Option<LimitKind>,
    ) -> io::Result<Pointer> {
        let (scope, home, expected) = (self.clone(), home.to_owned(), expected.clone());
        tokio::task::spawn_blocking(move || {
            let path = scope.path(&home);
            let metadata = fs::symlink_metadata(&path)?;
            if !metadata.is_file() || metadata.len() > MAX_PROOF_BYTES {
                return Err(invalid());
            }
            let mut bytes = Vec::new();
            File::open(&path)?
                .take(MAX_PROOF_BYTES + 1)
                .read_to_end(&mut bytes)?;
            if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_PROOF_BYTES {
                return Err(invalid());
            }
            let current: Pointer = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
            if current != expected {
                return Err(invalid());
            }
            let mut updated = current;
            updated.pending_limit = limit;
            write_pointer(&scope, &home, &updated)?;
            Ok(updated)
        })
        .await
        .map_err(io::Error::other)?
    }
}

fn write_pointer(scope: &Scope, home: &Path, proof: &Pointer) -> io::Result<()> {
    let directory = home.join(POINTER_DIR);
    match fs::create_dir(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    check_directory(&directory)?;
    let path = scope.path(home);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if !metadata.is_file() => return Err(invalid()),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let temporary = directory.join(new_tool_id());
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)?;
    let outcome = (|| {
        file.write_all(&serde_json::to_vec(proof).map_err(io::Error::other)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if outcome.is_err() {
        let _ = fs::remove_file(temporary);
    }
    outcome
}

fn check_directory(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        Ok(())
    } else {
        Err(invalid())
    }
}

fn is_id(value: &str) -> bool {
    value.len() == 26
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte.is_ascii_uppercase())
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid scoped resume metadata")
}

#[cfg(test)]
mod t18_scope_tests {
    use super::*;
    use crate::interactive::{ChatLaunch, ChatMode, chat};
    use thalion_core::provider::{StopReason, StreamEvent};
    use thalion_core::session::LimitKind;
    use thalion_providers::mock::{MockProvider, Reply};

    #[tokio::test]
    async fn t18_canonical_resume_rejects_cross_endpoint_index_mismatch() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let local = directory.path().join("workspace");
        fs::create_dir(&local)?;
        let workspace = crate::cli::canonicalize_path(&local)?;
        let home = workspace
            .parent()
            .ok_or_else(|| io::Error::other("fixture parent missing"))?
            .join("home");
        let north = Scope::new(&workspace, "ordinary-north-fixture-provider-slot", "mock")?;
        let south = Scope::new(&workspace, "ordinary-south-fixture-provider-slot", "mock")?;
        for (scope, note) in [
            (&north, "North reading room has the green lamp."),
            (&south, "South reading room has the blue lamp."),
        ] {
            let provider = MockProvider::new([Reply::Stream(vec![
                Ok(StreamEvent::TextDelta(
                    "Recorded the local note.".to_owned(),
                )),
                Ok(StreamEvent::Done(StopReason::EndTurn)),
            ])]);
            chat(ChatLaunch {
                provider: &provider,
                workspace: workspace.clone(),
                home: home.clone(),
                model: "mock".into(),
                first: note.into(),
                one_shot: true,
                mode: ChatMode::OfflineMock,
                locale: "en",
                scope: scope.clone(),
                proof: None,
            })
            .await?;
            assert_eq!(provider.requests().len(), 1);
        }
        let (north_saved, north_text) = north.load(&home, &workspace, "mock", "mock").await?;
        let (mut south_saved, south_text) = south.load(&home, &workspace, "mock", "mock").await?;
        assert_ne!(north_saved.session_id, south_saved.session_id);
        assert!(serde_json::to_string(north_text.messages())?.contains("green lamp"));
        assert!(serde_json::to_string(south_text.messages())?.contains("blue lamp"));

        // Model a mismatched local index after an incorrect state copy. A
        // matching workspace and display label cannot certify another scope.
        south_saved.session_id = north_saved.session_id.clone();
        south_saved.last_seq = north_saved.last_seq;
        south_saved.last_message_id = north_saved.last_message_id.clone();
        fs::write(south.path(&home), serde_json::to_vec(&south_saved)?)?;
        assert!(
            south.load(&home, &workspace, "mock", "mock").await.is_err(),
            "a copied pointer cannot authorize nonmatching canonical history"
        );
        south_saved.nonce = north_saved.nonce.clone();
        fs::write(south.path(&home), serde_json::to_vec(&south_saved)?)?;
        assert!(south.load(&home, &workspace, "mock", "mock").await.is_err());
        let (again, _) = north.load(&home, &workspace, "mock", "mock").await?;
        assert_eq!(again, north_saved);
        Ok(())
    }

    #[tokio::test]
    async fn t18_resume_restores_a_pending_limit_notice_then_clears_it_after_completion()
    -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let local = directory.path().join("workspace");
        fs::create_dir(&local)?;
        let workspace = crate::cli::canonicalize_path(&local)?;
        let home = directory.path().join("home");
        let scope = Scope::new(&workspace, "ordinary-limit-fixture-provider-slot", "mock")?;
        let first = MockProvider::new([Reply::Stream(vec![
            Ok(StreamEvent::TextDelta("Saved the earlier answer.".into())),
            Ok(StreamEvent::Done(StopReason::EndTurn)),
        ])]);
        chat(ChatLaunch {
            provider: &first,
            workspace: workspace.clone(),
            home: home.clone(),
            model: "mock".into(),
            first: "Keep this completed answer.".into(),
            one_shot: true,
            mode: ChatMode::OfflineMock,
            locale: "en",
            scope: scope.clone(),
            proof: None,
        })
        .await?;
        let (saved, _) = scope.load(&home, &workspace, "mock", "mock").await?;
        let interrupted = MockProvider::new([Reply::Stream(vec![
            Ok(StreamEvent::TextDelta(
                "Do not resume this incomplete answer.".into(),
            )),
            Ok(StreamEvent::Usage(thalion_core::provider::Usage {
                total: Some(200_000),
                ..Default::default()
            })),
            Ok(StreamEvent::Done(StopReason::EndTurn)),
        ])]);
        chat(ChatLaunch {
            provider: &interrupted,
            workspace: workspace.clone(),
            home: home.clone(),
            model: "mock".into(),
            first: "Exhaust the budget.".into(),
            one_shot: true,
            mode: ChatMode::OfflineMock,
            locale: "en",
            scope: scope.clone(),
            proof: Some(saved.clone()),
        })
        .await?;
        let (limited, tail) = scope.load(&home, &workspace, "mock", "mock").await?;
        assert_eq!(limited.last_message_id, saved.last_message_id);
        assert_eq!(tail.messages().len(), 2);
        assert_eq!(interrupted.requests().len(), 1);
        assert_eq!(limited.pending_limit, Some(LimitKind::Tokens));

        let resumed = MockProvider::new([Reply::Stream(vec![
            Ok(StreamEvent::TextDelta("Continued safely.".into())),
            Ok(StreamEvent::Done(StopReason::EndTurn)),
        ])]);
        chat(ChatLaunch {
            provider: &resumed,
            workspace: workspace.clone(),
            home: home.clone(),
            model: "mock".into(),
            first: "Continue from the saved answer.".into(),
            one_shot: true,
            mode: ChatMode::OfflineMock,
            locale: "en",
            scope: scope.clone(),
            proof: Some(limited),
        })
        .await?;
        assert!(
            resumed.requests()[0]
                .dynamic_environment
                .contains("{\"thalion.limit_reached\":\"tokens\"}")
        );
        let (after_completion, _) = scope.load(&home, &workspace, "mock", "mock").await?;
        assert_eq!(after_completion.pending_limit, None);
        Ok(())
    }
}

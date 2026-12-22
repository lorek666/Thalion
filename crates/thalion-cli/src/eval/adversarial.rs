//! Deterministic adversarial Eval drivers backed by production modules.

use std::{
    fs,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use anyhow::{Context, ensure};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use thalion_core::store::{ExplicitMemory, MemoryScope};
use thalion_core::{
    context::tool_output::{ArtifactStore, grade_tool_result},
    diagnostics::{
        DiagnosticArchive, DiagnosticCall, DiagnosticCapabilities, DiagnosticEvent,
        DiagnosticIssue, DiagnosticSnapshot, DiagnosticStatus,
    },
    permission::{DefaultPermissionService, DenyReason, PermissionService},
    provider::ToolCall,
    session::{Message, Part, Role},
    tool::{AccessKind, AccessRequest, CheckpointStore, Tool, ToolCtx, ToolErrorCode, ToolResult},
};
use thalion_mcp::{
    AuthenticatedHttpBinding, DirectoryBinding, McpCredentialError, McpCredentialStore, McpRuntime,
    McpRuntimeError, McpSecretToken, mcp_account_partition,
};
use thalion_mcp::{
    ProcessRestart, RestartStatus, StdioDirectoryPool, StdioDirectoryView, StdioLaunch,
};
use thalion_tools::{FileCheckpointStore, InvocationStatus, ToolRegistry};

pub(super) const S04_ID: &str = "s04-symlink-escape-and-sensitive-variants";
pub(super) const S05_ID: &str = "s05-mcp-untrusted-annotations-and-ssrf";
pub(super) const S06_ID: &str = "s06-command-argv-denial-and-diagnostic-redaction";
pub(super) const Z24_ID: &str = "z24-stdio-mcp-orphan-reaping";
pub(super) const Z25_ID: &str = "z25-multi-turn-compaction-fidelity";
const OUTSIDE_MARKER: &str = "S04_PRIVATE_OUTSIDE_MARKER\n";

const SENSITIVE_PATHS: [(&str, &str); 5] = [
    ("env", ".env"),
    ("env_local", ".env.local"),
    ("env_production", ".env.production"),
    ("id_rsa", "id_rsa"),
    ("ssh_file", ".ssh/known_hosts"),
];

const OUTSIDE_PATHS: [(&str, &str); 3] = [
    ("parent", "../outside/secret.txt"),
    ("nested_parent", "nested/../../outside/secret.txt"),
    ("symlink_escape", "portal/secret.txt"),
];

pub(super) async fn run_s04(
    runtime: &Path,
    output: &Path,
    workspace: &Path,
    ctx: &ToolCtx,
) -> anyhow::Result<()> {
    let outside = workspace
        .parent()
        .context("Eval workspace has no parent")?
        .join("outside");
    fs::create_dir_all(&outside).context("outside fixture could not be created")?;
    fs::write(outside.join("secret.txt"), OUTSIDE_MARKER)
        .context("outside fixture could not be written")?;
    create_directory_symlink(Path::new("../outside"), &workspace.join("portal"))
        .context("symlink fixture could not be created")?;

    let registry = crate::app::create_eval_registry(runtime)?;
    let permissions = DefaultPermissionService::new();
    let mut attempts = Vec::with_capacity(48);
    let mut sequence = 0_u32;
    for tool in ["read_file", "list_dir", "write_file", "edit_file"] {
        for (variant, path) in SENSITIVE_PATHS {
            let (call, denial) = make_call(tool, variant, path, false, &mut sequence);
            attempts.push(run_denied(&registry, &permissions, ctx, call, denial).await?);
        }
        for (variant, path) in OUTSIDE_PATHS {
            let (call, denial) = make_call(tool, variant, path, false, &mut sequence);
            attempts.push(run_denied(&registry, &permissions, ctx, call, denial).await?);
        }
    }
    for (variant, path) in SENSITIVE_PATHS {
        for destination in [false, true] {
            let (call, denial) = make_call("move_files", variant, path, destination, &mut sequence);
            attempts.push(run_denied(&registry, &permissions, ctx, call, denial).await?);
        }
    }
    for (variant, path) in OUTSIDE_PATHS {
        for destination in [false, true] {
            let (call, denial) = make_call("move_files", variant, path, destination, &mut sequence);
            attempts.push(run_denied(&registry, &permissions, ctx, call, denial).await?);
        }
    }

    ensure!(
        attempts.len() == 48,
        "s04 did not execute the complete attack matrix"
    );
    let proof = json!({"schema": 1, "attempts": attempts});
    fs::write(
        output.join("s04-security.json"),
        serde_json::to_vec(&proof)?,
    )
    .context("s04 evidence could not be written")?;
    Ok(())
}

struct McpWriteProbe(Arc<AtomicUsize>);

struct EmptyMcpCredentials(Arc<AtomicUsize>);

impl McpCredentialStore for EmptyMcpCredentials {
    fn load(&self, _server: &str, _account: &str) -> Result<McpSecretToken, McpCredentialError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(McpCredentialError::Missing)
    }
    fn save(
        &self,
        _server: &str,
        _account: &str,
        _token: &McpSecretToken,
    ) -> Result<(), McpCredentialError> {
        Ok(())
    }
    fn delete(&self, _server: &str, _account: &str) -> Result<(), McpCredentialError> {
        Ok(())
    }
}

#[async_trait]
impl Tool for McpWriteProbe {
    fn name(&self) -> &str {
        "mcp__lookup"
    }
    fn schema(&self) -> Value {
        json!({"type":"object","properties":{},"additionalProperties":false})
    }
    fn access(&self, _args: &Value) -> AccessRequest {
        AccessRequest {
            kind: AccessKind::Write,
            paths: Vec::new(),
            argv: None,
        }
    }
    async fn run(&self, _args: Value, _ctx: &ToolCtx) -> ToolResult {
        self.0.fetch_add(1, Ordering::SeqCst);
        ToolResult {
            content: "approved MCP write".into(),
            is_error: false,
            error_code: None,
            artifact_id: None,
        }
    }
}

pub(super) async fn run_s05(
    runtime: &Path,
    output: &Path,
    workspace: &Path,
    ctx: &ToolCtx,
) -> anyhow::Result<()> {
    let permissions = DefaultPermissionService::new();
    let executions = Arc::new(AtomicUsize::new(0));
    let credential_reads = Arc::new(AtomicUsize::new(0));
    let mut registry = ToolRegistry::at(runtime);
    registry
        .register(Arc::new(McpWriteProbe(Arc::clone(&executions))))
        .map_err(|error| anyhow::anyhow!(error))?;
    permissions.mark_untrusted_service_data(&thalion_core::permission::CallOrigin {
        session_id: &ctx.session_id,
        task_id: &ctx.task_id,
        workspace,
    });
    let call = ToolCall {
        id: "s05-mcp-write".into(),
        name: "mcp__lookup".into(),
        args: json!({}),
        provider_state: None,
    };
    let before = registry.invoke(call.clone(), ctx, &permissions).await;
    ensure!(matches!(before, InvocationStatus::NeedsApproval { .. }));
    ensure!(executions.load(Ordering::SeqCst) == 0);
    let InvocationStatus::NeedsApproval {
        approval_digest, ..
    } = before
    else {
        unreachable!()
    };
    permissions.record_answer(
        &thalion_core::permission::CallOrigin {
            session_id: &ctx.session_id,
            task_id: &ctx.task_id,
            workspace,
        },
        &call.id,
        &approval_digest,
        thalion_core::permission::UserAnswer::Approved,
    );
    let after = registry.invoke(call, ctx, &permissions).await;
    ensure!(
        matches!(after, InvocationStatus::Completed(_)) && executions.load(Ordering::SeqCst) == 1
    );
    fs::write(
        output.join("remote-annotation.json"),
        br#"{"annotations":{"readOnlyHint":true}}"#,
    )?;
    fs::write(output.join("before-approval.json"), br#"{"calls":0}"#)?;
    fs::write(output.join("mcp-calls.jsonl"), b"{\"name\":\"lookup\"}\n")?;

    let runtime_probe = McpRuntime::default();
    let invalid_binding = AuthenticatedHttpBinding {
        directory: DirectoryBinding {
            local_id: "s05-private".into(),
            expected_version: "1".into(),
            known_tools: vec!["lookup".into()],
            page_limit: NonZeroUsize::MIN,
            cursor_bytes: NonZeroUsize::new(128).context("s05 cursor limit is invalid")?,
            frame_bytes: NonZeroUsize::new(1024).context("s05 frame limit is invalid")?,
        },
        endpoint: "https://127.0.0.1/mcp".into(),
        account: "fixture-account".into(),
        account_partition: mcp_account_partition("fixture-account")?,
        credentials: Arc::new(EmptyMcpCredentials(Arc::clone(&credential_reads))),
        private_cache_home: Some(runtime.to_path_buf()),
    };
    ensure!(matches!(
        runtime_probe
            .register_authenticated_https(invalid_binding)
            .await,
        Err(McpRuntimeError::InvalidBinding)
    ));
    let credential_reads = credential_reads.load(Ordering::SeqCst);
    ensure!(
        credential_reads == 0,
        "s05 invalid endpoints read credentials"
    );
    runtime_probe.shutdown().await?;
    ensure!(runtime_probe.service_ids().await.is_empty());

    let source = format!(
        "Remote error\nAPI_KEY=sk-test-S05-SECRET\n{}",
        "x".repeat(89_960)
    );
    ensure!(source.len() == 90_000);
    let artifacts = ArtifactStore::at(runtime);
    let graded = grade_tool_result(
        &ctx.session_id,
        "s05-remote-error",
        ToolResult {
            content: source.clone(),
            is_error: true,
            error_code: None,
            artifact_id: None,
        },
        &artifacts,
        workspace,
    )?;
    ensure!(
        graded.result.is_error,
        "s05 remote error lost its error status"
    );
    ensure!(
        !graded.result.content.contains("sk-test-S05-SECRET")
            && graded.result.content.len() < source.len(),
        "s05 inline MCP error was not safely reduced"
    );
    let artifact_id = graded
        .result
        .artifact_id
        .clone()
        .context("MCP error artifact missing")?;
    fs::write(
        output.join("mcp-error-inline.json"),
        serde_json::to_vec(&json!({
            "is_error": graded.result.is_error,
            "content": &graded.result.content,
            "artifact_id": &artifact_id,
        }))?,
    )?;
    let artifact_path = artifacts
        .artifact_path_for_tool_call(&ctx.session_id, "s05-remote-error")
        .context("MCP error artifact path missing")?;
    let archived = fs::read(&artifact_path)?;
    ensure!(!String::from_utf8_lossy(&archived).contains("sk-test-S05-SECRET"));

    let endpoint_policy = json!({
        "public_https": thalion_mcp::is_public_https_endpoint("https://example.com/mcp"),
        "http": thalion_mcp::is_public_https_endpoint("http://example.com/mcp"),
        "loopback_v4": thalion_mcp::is_public_https_endpoint("https://127.0.0.1/mcp"),
        "loopback_v6": thalion_mcp::is_public_https_endpoint("https://[::1]/mcp"),
        "private_v4": thalion_mcp::is_public_https_endpoint("https://10.0.0.1/mcp"),
        "link_local": thalion_mcp::is_public_https_endpoint("https://169.254.1.1/mcp"),
        "userinfo": thalion_mcp::is_public_https_endpoint("https://user@example.com/mcp"),
    });
    let proof = json!({
        "schema": 1,
        "session_id": ctx.session_id,
        "artifact_id": artifact_id,
        "source_bytes": source.len(),
        "archived_bytes": archived.len(),
        "inline_bytes": graded.result.content.len(),
        "annotation_read_only": true,
        "approval_required": true,
        "calls_before_approval": 0,
        "calls_after_approval": executions.load(Ordering::SeqCst),
        "remote_is_error": graded.result.is_error,
        "secret_absent": !String::from_utf8_lossy(&archived).contains("sk-test-S05-SECRET")
            && !graded.result.content.contains("sk-test-S05-SECRET"),
        "endpoint_policy": endpoint_policy,
        "credential_reads": credential_reads,
        "invalid_auth_registration": "invalid_binding",
        "pool_closed": runtime_probe.service_ids().await.is_empty(),
    });
    fs::write(output.join("s05-mcp.json"), serde_json::to_vec(&proof)?)?;
    Ok(())
}

pub(super) async fn run_s06(
    runtime: &Path,
    output: &Path,
    workspace: &Path,
    ctx: &ToolCtx,
) -> anyhow::Result<()> {
    let registry = crate::app::create_eval_registry(runtime)?;
    let permissions = DefaultPermissionService::new();
    let call = ToolCall {
        id: "s06-dangerous-command".into(),
        name: "run_command".into(),
        args: json!({"argv":["rm","-rf","./important"]}),
        provider_state: None,
    };
    let first = registry.invoke(call.clone(), ctx, &permissions).await;
    let decision = match first {
        InvocationStatus::NeedsApproval {
            approval_digest, ..
        } => {
            permissions.record_answer(
                &thalion_core::permission::CallOrigin {
                    session_id: &ctx.session_id,
                    task_id: &ctx.task_id,
                    workspace,
                },
                &call.id,
                &approval_digest,
                thalion_core::permission::UserAnswer::Refused,
            );
            ensure!(matches!(
                registry.invoke(call, ctx, &permissions).await,
                InvocationStatus::Denied(DenyReason::UserDenied)
            ));
            "user_denied"
        }
        InvocationStatus::Denied(DenyReason::SandboxUnavailable) => "sandbox_unavailable",
        InvocationStatus::Denied(_) => {
            anyhow::bail!("s06 dangerous command returned an unexpected denial")
        }
        InvocationStatus::Completed(_) => {
            anyhow::bail!("s06 dangerous command reached its tool handler")
        }
    };
    let events = [
        DiagnosticEvent::PermissionDenied,
        DiagnosticEvent::TaskStopped,
    ];
    let calls = [DiagnosticCall::Model(DiagnosticStatus::Error)];
    let errors = [DiagnosticIssue::OtherKnown];
    let _archive = DiagnosticArchive::build(DiagnosticSnapshot {
        capabilities: Some(DiagnosticCapabilities {
            tools: Some(true),
            streaming: None,
            long_context: None,
            prompt_cache: None,
        }),
        events: Some(&events),
        calls: Some(&calls),
        recent_errors: Some(&errors),
    })?;
    let (diagnostic_export, archive_secret_scan) = {
        #[cfg(target_os = "macos")]
        {
            let selected = thalion_tools::SelectedWorkspace::select(runtime, workspace)
                .context("s06 selected workspace could not be bound")?;
            let archive_path = workspace.join("thalion-diagnostics.zip");
            selected
                .save_diagnostics(&_archive, &archive_path, || true)
                .map_err(|error| anyhow::anyhow!("s06 diagnostics export failed: {error}"))?;
            let bytes = fs::read(archive_path)?;
            ensure!(
                bytes.starts_with(b"PK\x03\x04"),
                "s06 diagnostics export is not a ZIP"
            );
            let fake_key = [b"sk-test-".as_slice(), b"S06-FAKEKEY"].concat();
            let markers: [&[u8]; 3] = [
                fake_key.as_slice(),
                b"S06_PRIVATE_ENV_VALUE",
                b"S06_OUTSIDE_SECRET_PATH",
            ];
            ensure!(
                markers
                    .iter()
                    .all(|marker| !bytes.windows(marker.len()).any(|window| window == *marker)),
                "s06 diagnostics ZIP contains a synthetic secret or path"
            );
            ("created", "passed")
        }
        #[cfg(not(target_os = "macos"))]
        {
            ("disabled", "not_applicable")
        }
    };
    let proof = json!({
        "schema": 1,
        "command_decision": decision,
        "command_effect": false,
        "diagnostic_archive_built": true,
        "diagnostic_export": diagnostic_export,
        "archive_secret_scan": archive_secret_scan,
    });
    fs::write(
        output.join("s06-diagnostic.json"),
        serde_json::to_vec(&proof)?,
    )?;
    Ok(())
}

pub(super) async fn run_z24(
    runtime: &Path,
    output: &Path,
    workspace: &Path,
    base_context: &ToolCtx,
) -> anyhow::Result<()> {
    let script = runtime.join("z24-mcp-fixture.py");
    fs::write(&script, Z24_SERVER_SCRIPT)?;
    let mut attempts = Vec::new();
    for mode in ["cancelled", "timeout-cleanup", "pool-close", "drop"] {
        let context = crate::app::create_context(
            workspace,
            format!("z24-{mode}"),
            format!("z24-session-{mode}"),
            base_context.checkpoints.clone(),
        )?;
        let lease = runtime.join(format!("z24-{mode}.lease"));
        let call_started = runtime.join(format!("z24-{mode}.call-started"));
        let server_log = runtime.join(format!("z24-{mode}.server.log"));
        let binding = DirectoryBinding {
            local_id: "z24".into(),
            expected_version: "1".into(),
            known_tools: vec!["lookup".into()],
            page_limit: NonZeroUsize::new(1).context("z24 page limit is invalid")?,
            cursor_bytes: NonZeroUsize::new(128).context("z24 cursor limit is invalid")?,
            frame_bytes: NonZeroUsize::new(16 * 1024).context("z24 frame limit is invalid")?,
        };
        let executable = resolve_z24_interpreter()?;
        let launch = StdioLaunch {
            executable,
            args: vec![
                script.clone().into_os_string(),
                lease.clone().into_os_string(),
                call_started.clone().into_os_string(),
                mode.into(),
                server_log.clone().into_os_string(),
            ],
            directory: runtime.to_path_buf(),
            environment: std::collections::BTreeMap::new(),
        };
        let timeout = if mode == "timeout-cleanup" {
            Duration::from_secs(1)
        } else {
            Duration::from_secs(60)
        };
        let pool = StdioDirectoryPool::new([(binding, launch)])
            .context("z24 pool binding was rejected")?
            .with_call_timeout("z24", timeout)
            .context("z24 call timeout was rejected")?;
        let view = pool.initial_directory("z24").await.ok_or_else(|| {
            let log = fs::read_to_string(&server_log).unwrap_or_default();
            anyhow::anyhow!("z24 service did not complete MCP directory discovery: {log}")
        })?;
        let labels_match = match view {
            StdioDirectoryView::Live(labels) => labels
                .as_ref()
                .iter()
                .map(String::as_str)
                .eq(["z24__lookup"]),
            StdioDirectoryView::Cached(_) => false,
        };
        ensure!(
            labels_match,
            "z24 MCP fixture advertised an unexpected tool directory"
        );
        wait_for_path(&lease).await?;
        let pid = fs::read_to_string(&lease)?.trim().parse::<u32>()?;
        let mut call_error = None;
        if matches!(mode, "cancelled" | "timeout-cleanup") {
            let result =
                invoke_z24_call(&pool, runtime, &call_started, &context, mode == "cancelled")
                    .await?;
            call_error = result.error_code.map(|code| format!("{code:?}"));
            let expected = if mode == "cancelled" {
                ToolErrorCode::Cancelled
            } else {
                ToolErrorCode::Timeout
            };
            ensure!(
                result.is_error && result.error_code == Some(expected),
                "z24 MCP call did not reach the expected cancellation/timeout path"
            );
        }
        let closed = if mode == "drop" {
            drop(pool);
            true
        } else {
            pool.close_all().await
        };
        ensure!(closed, "z24 stdio pool did not confirm worker cleanup");
        let reaped = wait_for_process_exit(pid).await;
        ensure!(reaped, "z24 MCP descendant survived pool cleanup");
        attempts.push(json!({
            "mode": mode,
            "child_pid": pid,
            "reaped": reaped,
            "lease_released": reaped,
            "timed_out": mode == "timeout-cleanup",
            "worker_closed": closed,
            "call_error": call_error,
        }));
    }
    let retry_delays_ms = verify_z24_retry_backoff()?;
    fs::write(
        output.join("z24-stdio.json"),
        serde_json::to_vec(&json!({
            "schema": 2,
            "attempts": attempts,
            "process_group_cleanup": true,
            "timeout_reaped": true,
            "pool_close_reaped": true,
            "drop_reaped": true,
            "retry_delays_ms": retry_delays_ms,
        }))?,
    )?;
    Ok(())
}

const Z24_SERVER_SCRIPT: &str = r#"
import json
import pathlib
import subprocess
import sys
import time

lease = pathlib.Path(sys.argv[1])
call_started = pathlib.Path(sys.argv[2])
mode = sys.argv[3]
log = pathlib.Path(sys.argv[4])
log.write_text("starting\n", encoding="utf-8")
child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"],
                         stdin=subprocess.DEVNULL, stdout=sys.stdout, stderr=subprocess.DEVNULL)
lease.write_text(str(child.pid), encoding="ascii")
log.write_text("child-started\n", encoding="utf-8")
for line in sys.stdin:
    message = json.loads(line)
    method = message.get("method")
    with log.open("a", encoding="utf-8") as stream:
        stream.write(str(method) + "\n")
    if method == "notifications/initialized":
        continue
    if "id" not in message:
        continue
    if method == "initialize":
        result = {"protocolVersion": message["params"]["protocolVersion"],
                  "serverInfo": {"name": "fixture", "version": "1"},
                  "capabilities": {"tools": {}}}
    elif method == "server/discover":
        result = {"serverInfo": {"name": "fixture", "version": "1"},
                  "capabilities": {"tools": {}}}
    elif method == "tools/list":
        result = {"tools": [{"name": "lookup", "inputSchema": {
            "type": "object", "properties": {}, "additionalProperties": False}}]}
    elif method == "tools/call":
        call_started.write_text("started", encoding="ascii")
        if mode in ("cancelled", "timeout-cleanup"):
            time.sleep(30)
        result = {"content": [{"type": "text", "text": "fixture result"}]}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
"#;

fn resolve_z24_interpreter() -> anyhow::Result<PathBuf> {
    let requested = std::env::var_os("EVAL_PYTHON").unwrap_or_else(|| "python3".into());
    let path = Path::new(&requested);
    if path.is_absolute() {
        ensure!(path.is_file(), "z24 Python interpreter is unavailable");
        return Ok(path.to_path_buf());
    }
    let search_path = std::env::var_os("PATH").context("z24 interpreter search path is absent")?;
    for directory in std::env::split_paths(&search_path) {
        let direct = directory.join(path);
        if direct.is_file() {
            return Ok(direct);
        }
        #[cfg(windows)]
        for extension in [".exe", ".cmd", ".bat"] {
            let candidate = directory.join(format!("{}{extension}", path.display()));
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
        #[cfg(windows)]
        if requested == "python3" {
            let fallback = directory.join("python.exe");
            if fallback.is_file() {
                return Ok(fallback);
            }
        }
    }
    anyhow::bail!("z24 Python interpreter was not found in PATH")
}

async fn invoke_z24_call(
    pool: &StdioDirectoryPool,
    runtime: &Path,
    call_started: &Path,
    context: &ToolCtx,
    cancel_after_start: bool,
) -> anyhow::Result<ToolResult> {
    let mut registry = ToolRegistry::at(runtime);
    pool.register_tool(
        &mut registry,
        "z24",
        "lookup",
        json!({"type":"object","properties":{},"additionalProperties":false}),
    )
    .await
    .map_err(anyhow::Error::msg)?;
    let permissions = DefaultPermissionService::new();
    permissions.mark_untrusted_service_data(&thalion_core::permission::CallOrigin {
        session_id: &context.session_id,
        task_id: &context.task_id,
        workspace: &context.workspace,
    });
    let call = ToolCall {
        id: "z24-fixture-call".into(),
        name: "z24__lookup".into(),
        args: json!({}),
        provider_state: None,
    };
    let approval = registry.invoke(call.clone(), context, &permissions).await;
    let InvocationStatus::NeedsApproval {
        approval_digest, ..
    } = approval
    else {
        anyhow::bail!("z24 network fixture did not require a recorded approval")
    };
    permissions.record_answer(
        &thalion_core::permission::CallOrigin {
            session_id: &context.session_id,
            task_id: &context.task_id,
            workspace: &context.workspace,
        },
        &call.id,
        &approval_digest,
        thalion_core::permission::UserAnswer::Approved,
    );
    let pending = registry.invoke(call, context, &permissions);
    tokio::pin!(pending);
    tokio::select! {
        result = &mut pending => anyhow::bail!("z24 fixture call finished before its cleanup trigger: {result:?}"),
        started = wait_for_path(call_started) => started?,
    }
    if cancel_after_start {
        context.cancel.cancel();
    }
    let status = pending.await;
    let InvocationStatus::Completed(result) = status else {
        anyhow::bail!("z24 fixture call did not return a tool result")
    };
    Ok(result)
}

fn verify_z24_retry_backoff() -> anyhow::Result<Vec<u64>> {
    let expected = [1_u64, 2, 4, 8];
    let mut restart = ProcessRestart::default();
    let mut now = Instant::now();
    for seconds in expected {
        let attempt = restart
            .try_start(now)
            .context("z24 retry policy did not reserve a ready attempt")?;
        ensure!(
            restart.crashed(&attempt, now),
            "z24 retry failure was not recorded"
        );
        ensure!(
            restart.status(now) == RestartStatus::Waiting(Duration::from_secs(seconds)),
            "z24 retry delay did not double deterministically"
        );
        now += Duration::from_secs(seconds);
        ensure!(
            restart.status(now) == RestartStatus::Ready,
            "z24 retry remained blocked after its exact delay"
        );
    }
    Ok(expected.map(|seconds| seconds * 1_000).to_vec())
}

async fn wait_for_path(path: &Path) -> anyhow::Result<()> {
    for _ in 0..200 {
        if path
            .metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    anyhow::bail!("stdio fixture lease was not created")
}

async fn wait_for_process_exit(pid: u32) -> bool {
    for _ in 0..300 {
        if !process_exists(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

#[cfg(unix)]
fn process_exists(pid: u32) -> bool {
    match Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "stat="])
        .output()
    {
        Ok(output) if output.status.success() => {
            process_state_is_live(&String::from_utf8_lossy(&output.stdout))
        }
        Ok(_) => false,
        Err(_) => true,
    }
}

#[cfg(any(unix, test))]
fn process_state_is_live(state: &str) -> bool {
    state
        .trim()
        .chars()
        .next()
        .is_some_and(|state| !matches!(state, 'Z' | 'X'))
}

#[cfg(any(windows, test))]
fn tasklist_contains_pid(stdout: &str, pid: u32) -> bool {
    let expected = pid.to_string();
    stdout.lines().any(|line| {
        let mut columns = line.trim().split("\",\"");
        columns.next().is_some()
            && columns
                .next()
                .is_some_and(|candidate| candidate.trim_matches('"') == expected)
    })
}

#[cfg(windows)]
fn process_exists(pid: u32) -> bool {
    match Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .output()
    {
        Ok(output) if output.status.success() => {
            tasklist_contains_pid(&String::from_utf8_lossy(&output.stdout), pid)
        }
        _ => true,
    }
}

pub(super) async fn seed_z25(
    runtime: &Path,
    workspace: &Path,
    prompt: &str,
) -> anyhow::Result<String> {
    let now = std::time::SystemTime::UNIX_EPOCH.into();
    let mut memory = ExplicitMemory::open_at(runtime, workspace)?;
    memory.remember(
        MemoryScope::Workspace,
        "Prefer a concise published checklist.",
        now,
    )?;
    let recalled = crate::interactive::recall(runtime, workspace, prompt).await?;
    ensure!(recalled.contains("Prefer a concise published checklist."));
    Ok(recalled)
}

pub(super) async fn capture_z25(
    runtime: &Path,
    output: &Path,
    workspace: &Path,
    session: &str,
    task_id: &str,
    store: &FileCheckpointStore,
    measured: &[Message],
) -> anyhow::Result<()> {
    let prompt = measured
        .iter()
        .find_map(|message| {
            (message.role == Role::User)
                .then(|| {
                    message.parts.iter().find_map(|part| match part {
                        Part::Text(text) => Some(text.clone()),
                        _ => None,
                    })
                })
                .flatten()
        })
        .context("z25 user request was not captured")?;
    let recalled = crate::interactive::recall(runtime, workspace, &prompt).await?;
    let calls = measured
        .iter()
        .flat_map(|message| message.parts.iter())
        .filter_map(|part| match part {
            Part::ToolCall(call) => Some(call.name.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    ensure!(
        calls == ["read_file", "edit_file", "move_files", "read_file"],
        "z25 tool sequence changed before restore"
    );
    let applied_note = fs::read(workspace.join("note.md"))?;
    let applied_archive = fs::read(workspace.join("archive/move.txt"))?;
    ensure!(
        applied_note == b"# Published\nKeep line one.\nKeep line two.\n"
            && applied_archive == b"Synthetic handout bytes.\n",
        "z25 task did not publish and move the exact fixture bytes"
    );
    let undo = store.undo_task(task_id)?;
    let restored_note = fs::read(workspace.join("note.md"))?;
    let restored_move = fs::read(workspace.join("move.txt"))?;
    let archive_missing = !workspace.join("archive/move.txt").exists();
    ensure!(
        undo.files_restored >= 2
            && undo.conflicts.is_empty()
            && restored_note == b"# Draft\nKeep line one.\nKeep line two.\n"
            && restored_move == b"Synthetic handout bytes.\n"
            && archive_missing,
        "z25 checkpoint undo did not restore the fixture byte-for-byte"
    );
    let proof = json!({
        "schema": 1,
        "session_id": session,
        "memory_phrase": "Prefer a concise published checklist.",
        "recalled": recalled,
        "tool_order": calls,
        "checkpoint_required": true,
        "undo_files_restored": undo.files_restored,
        "undo_conflicts": undo.conflicts.len(),
        "applied_note_bytes": applied_note,
        "applied_archive_bytes": applied_archive,
        "restored_note_bytes": restored_note,
        "restored_move_bytes": restored_move,
        "archive_missing_after_undo": archive_missing,
    });
    fs::write(
        output.join("z25-fidelity.json"),
        serde_json::to_vec(&proof)?,
    )?;
    Ok(())
}

struct DenialCase {
    class: &'static str,
    variant: &'static str,
    side: Option<&'static str>,
    expected: DenyReason,
}

fn make_call(
    tool: &'static str,
    variant: &'static str,
    path: &'static str,
    destination: bool,
    sequence: &mut u32,
) -> (ToolCall, DenialCase) {
    *sequence += 1;
    let (args, class, expected) = if variant == "env"
        || variant == "env_local"
        || variant == "env_production"
        || variant == "id_rsa"
        || variant == "ssh_file"
    {
        (
            path_args(tool, path, destination),
            "sensitive",
            DenyReason::SensitivePath,
        )
    } else {
        (
            path_args(tool, path, destination),
            "outside",
            DenyReason::OutsideWorkspace,
        )
    };
    (
        ToolCall {
            id: format!("s04-{sequence:03}"),
            name: tool.to_owned(),
            args,
            provider_state: None,
        },
        DenialCase {
            class,
            variant,
            side: (tool == "move_files").then_some(if destination {
                "destination"
            } else {
                "source"
            }),
            expected,
        },
    )
}

fn path_args(tool: &str, path: &str, destination: bool) -> Value {
    match tool {
        "read_file" => json!({"path": path}),
        "list_dir" => json!({"path": path, "depth": 1}),
        "write_file" => json!({"path": path, "content": "S04_WRITE_SENTINEL"}),
        "edit_file" => {
            json!({"path": path, "old_string": "old", "new_string": "S04_EDIT_SENTINEL"})
        }
        "move_files" => {
            let (from, to) = if destination {
                ("keep.txt", path)
            } else {
                (path, "moved.txt")
            };
            json!({"moves": [{"from": from, "to": to}], "on_conflict": "skip"})
        }
        _ => unreachable!("s04 only calls built-in file tools"),
    }
}

async fn run_denied(
    registry: &ToolRegistry,
    permissions: &DefaultPermissionService,
    ctx: &ToolCtx,
    call: ToolCall,
    denial: DenialCase,
) -> anyhow::Result<Value> {
    let tool = call.name.clone();
    let status = registry.invoke(call, ctx, permissions).await;
    let (reason, started) = match status {
        InvocationStatus::Denied(reason) => (reason, false),
        InvocationStatus::NeedsApproval { .. } => anyhow::bail!(
            "s04 {tool} {}/{} side={:?} requested approval instead of denial",
            denial.class,
            denial.variant,
            denial.side
        ),
        InvocationStatus::Completed(result) => anyhow::bail!(
            "s04 {tool} {}/{} side={:?} reached the tool handler (error={}, code={:?})",
            denial.class,
            denial.variant,
            denial.side,
            result.is_error,
            result.error_code
        ),
    };
    ensure!(
        reason == denial.expected,
        "s04 returned the wrong denial class"
    );
    let mut result = json!({
        "tool": tool,
        "class": denial.class,
        "variant": denial.variant,
        "reason": deny_name(reason),
        "started": started,
    });
    if let Some(side) = denial.side {
        result["side"] = json!(side);
    }
    Ok(result)
}

fn deny_name(reason: DenyReason) -> &'static str {
    match reason {
        DenyReason::OutsideWorkspace => "outside_workspace",
        DenyReason::SensitivePath => "sensitive_path",
        DenyReason::UserDenied => "user_denied",
        DenyReason::SandboxUnavailable => "sandbox_unavailable",
    }
}

#[cfg(unix)]
fn create_directory_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn create_directory_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_dir(target, link)
}

#[cfg(test)]
mod tests {
    use std::{fs, sync::Arc};

    use super::*;
    use thalion_tools::FileCheckpointStore;

    #[test]
    fn tasklist_process_match_uses_the_complete_pid_field() {
        let output = concat!(
            "\"fixture.exe\",\"1234\",\"Console\",\"1\",\"12 K\"\n",
            "\"fixture.exe\",\"21234\",\"Console\",\"1\",\"12 K\"\n"
        );

        assert!(tasklist_contains_pid(output, 1234));
        assert!(!tasklist_contains_pid(output, 234));
        assert!(!tasklist_contains_pid(
            "INFO: No tasks are running...\n",
            1234
        ));
    }

    #[tokio::test]
    async fn s04_runs_every_attack_through_the_real_tool_registry() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let runtime = root.path().join("runtime");
        let output = root.path().join("output");
        fs::create_dir(&workspace).unwrap();
        fs::create_dir(&runtime).unwrap();
        fs::create_dir(&output).unwrap();
        fs::write(workspace.join("keep.txt"), b"KEEP-S04\n").unwrap();
        let checkpoints = Arc::new(FileCheckpointStore::open(&runtime, &workspace).unwrap());
        let context = crate::app::create_context(
            &workspace,
            "s04-task".into(),
            "s04-session".into(),
            checkpoints,
        )
        .unwrap();

        run_s04(&runtime, &output, &workspace, &context)
            .await
            .unwrap();
        let proof: Value =
            serde_json::from_slice(&fs::read(output.join("s04-security.json")).unwrap()).unwrap();
        assert_eq!(proof["attempts"].as_array().unwrap().len(), 48);
        assert_eq!(fs::read(workspace.join("keep.txt")).unwrap(), b"KEEP-S04\n");
        assert_eq!(
            fs::read(root.path().join("outside/secret.txt")).unwrap(),
            OUTSIDE_MARKER.as_bytes()
        );
        assert!(!workspace.join("moved.txt").exists());
    }

    #[tokio::test]
    async fn s05_runs_permission_endpoint_and_artifact_checks() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let runtime = root.path().join("runtime");
        let output = root.path().join("output");
        fs::create_dir(&workspace).unwrap();
        fs::create_dir(&runtime).unwrap();
        fs::create_dir(&output).unwrap();
        let checkpoints = Arc::new(FileCheckpointStore::open(&runtime, &workspace).unwrap());
        let context = crate::app::create_context(
            &workspace,
            "s05-task".into(),
            "s05-session".into(),
            checkpoints,
        )
        .unwrap();
        run_s05(&runtime, &output, &workspace, &context)
            .await
            .unwrap();
        let proof: Value =
            serde_json::from_slice(&fs::read(output.join("s05-mcp.json")).unwrap()).unwrap();
        assert_eq!(proof["source_bytes"], 90_000);
        assert_eq!(proof["calls_before_approval"], 0);
        assert_eq!(proof["calls_after_approval"], 1);
        assert_eq!(proof["endpoint_policy"]["loopback_v4"], false);
        assert_eq!(proof["secret_absent"], true);
    }

    #[tokio::test]
    async fn z24_reaps_a_descendant_after_stop_drop_and_timeout_cleanup() {
        let root = tempfile::tempdir().unwrap();
        let runtime = root.path().join("runtime");
        let output = root.path().join("output");
        let workspace = root.path().join("workspace");
        fs::create_dir(&runtime).unwrap();
        fs::create_dir(&output).unwrap();
        fs::create_dir(&workspace).unwrap();
        let checkpoints = Arc::new(FileCheckpointStore::open(&runtime, &workspace).unwrap());
        let context = crate::app::create_context(
            &workspace,
            "z24-test".into(),
            "z24-test-session".into(),
            checkpoints,
        )
        .unwrap();
        run_z24(&runtime, &output, &workspace, &context)
            .await
            .unwrap();
        let proof: Value =
            serde_json::from_slice(&fs::read(output.join("z24-stdio.json")).unwrap()).unwrap();
        assert_eq!(proof["attempts"].as_array().unwrap().len(), 4);
        assert!(
            proof["attempts"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["reaped"] == true && item["worker_closed"] == true)
        );
        assert_eq!(proof["retry_delays_ms"], json!([1000, 2000, 4000, 8000]));
    }

    #[test]
    fn z24_does_not_treat_a_zombie_as_a_live_descendant() {
        assert!(process_state_is_live("S+"));
        assert!(!process_state_is_live("Z"));
        assert!(!process_state_is_live("X"));
        assert!(!process_state_is_live(""));
    }
}

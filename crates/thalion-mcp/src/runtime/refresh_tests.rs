use super::*;
use crate::{
    DirectoryBinding,
    http::{HttpPeer, create_pool},
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
use tokio::time::{sleep, timeout};

const CA: &[u8] = include_bytes!("../../tests/fixtures/mcp-test-ca.der");
const CERT: &[u8] = include_bytes!("../../tests/fixtures/mcp-test-server.der");
const KEY: &[u8] = include_bytes!("../../tests/fixtures/mcp-test-server-key.der");

struct Fixture {
    child: std::process::Child,
    _temporary: tempfile::TempDir,
    root: PathBuf,
    endpoint: String,
    ca: Vec<u8>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Fixture {
    fn new() -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temporary.path()).unwrap();
        for (name, bytes) in [("ca.der", CA), ("cert.der", CERT), ("key.der", KEY)] {
            std::fs::write(root.join(name), bytes).unwrap();
        }
        std::fs::write(root.join("config.json"), r#"{"name":"availability"}"#).unwrap();
        std::fs::write(root.join("server.py"), r#"
import base64, http.server, json, pathlib, ssl, sys, threading, time
root = pathlib.Path(sys.argv[1])
def pem(name, label):
    data = base64.b64encode((root / name).read_bytes()).decode('ascii')
    path = root / (name + '.pem')
    path.write_text('-----BEGIN ' + label + '-----\n' + '\n'.join(data[i:i+64] for i in range(0,len(data),64)) + '\n-----END ' + label + '-----\n')
    return str(path)
pem('ca.der','CERTIFICATE')
class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def do_GET(self): self.send_response(405); self.end_headers()
    def do_DELETE(self): self.send_response(200); self.end_headers()
    def do_POST(self):
        message = json.loads(self.rfile.read(int(self.headers.get('Content-Length', '0'))))
        config = json.loads((root / 'config.json').read_text())
        method = message.get('method')
        with open(root / 'seen.txt', 'a') as output: output.write(method + '\n')
        if config.get('status'):
            self.send_response(config['status']); self.end_headers(); return
        if method in ('initialize', 'server/discover'):
            result = {'protocolVersion':message['params']['protocolVersion'], 'serverInfo':{'name':'fixture','version':'1'}, 'capabilities':{'tools':{}}}
        elif method == 'notifications/initialized': self.send_response(202); self.end_headers(); return
        elif method == 'tools/list':
            if config.get('gate'):
                (root / 'entered').touch()
                while not (root / 'release').exists(): time.sleep(0.01)
            result = {'tools':[{'name':config.get('name','availability'), 'inputSchema':{'type':'object','properties':{},'additionalProperties':False}}]}
        elif method == 'tools/call':
            (root / 'call-entered').touch()
            while config.get('call_gate') and not (root / 'call-release').exists(): time.sleep(0.01)
            result = {'content':[{'type':'text','text':'fixture-ok'}]}
        else: self.send_response(400); self.end_headers(); return
        body = json.dumps({'jsonrpc':'2.0','id':message.get('id'),'result':result}).encode()
        self.send_response(200); self.send_header('Content-Type','application/json'); self.send_header('Content-Length',str(len(body))); self.send_header('Connection','close'); self.end_headers()
        try: self.wfile.write(body)
        except (BrokenPipeError, ssl.SSLError, ConnectionResetError): pass
        self.close_connection = True
server = http.server.ThreadingHTTPServer(('127.0.0.1',0), Handler)
server.daemon_threads = True
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(pem('cert.der','CERTIFICATE'),pem('key.der','PRIVATE KEY'))
server.socket = context.wrap_socket(server.socket, server_side=True)
print(server.server_address[1], flush=True)
server.serve_forever()
"#).unwrap();
        let python = if cfg!(windows) { "python" } else { "python3" };
        let mut child = Command::new(python)
            .arg("-u")
            .arg(root.join("server.py"))
            .arg(&root)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let port = BufReader::new(child.stdout.take().unwrap())
            .lines()
            .next()
            .unwrap()
            .unwrap();
        let ca = std::fs::read(root.join("ca.der.pem")).unwrap();
        Self {
            child,
            _temporary: temporary,
            root,
            endpoint: format!("https://127.0.0.1:{port}/mcp"),
            ca,
        }
    }
    fn configure(&self, value: Value) {
        std::fs::write(
            self.root.join("config.json"),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
    }
    fn runtime(&self) -> Arc<McpRuntime> {
        let runtime = Arc::new(McpRuntime::default());
        let endpoint = self.endpoint.clone();
        let ca = self.ca.clone();
        let reopen: PublicFactory = Arc::new(move || {
            create_pool(
                vec![(
                    binding(),
                    HttpPeer::fixture(&endpoint, true, Some(ca.clone()))?,
                )],
                None,
            )
        });
        runtime
            .register("office".into(), || {
                Ok(Connection::Public {
                    pool: reopen().unwrap(),
                    reopen,
                })
            })
            .unwrap();
        runtime
    }
}

fn binding() -> DirectoryBinding {
    DirectoryBinding {
        local_id: "office".into(),
        expected_version: "1".into(),
        known_tools: vec!["availability".into(), "calendar".into()],
        page_limit: NonZeroUsize::new(2).unwrap(),
        cursor_bytes: NonZeroUsize::new(128).unwrap(),
        frame_bytes: NonZeroUsize::new(4096).unwrap(),
    }
}

#[tokio::test]
async fn https_refresh_replaces_a_ready_directory_without_mutating_old_snapshots() {
    let fixture = Fixture::new();
    let runtime = fixture.runtime();
    let old = runtime.directory("office").await.unwrap();
    assert_eq!(old.as_ref(), ["office__availability"]);
    fixture.configure(json!({"name":"calendar"}));
    let refreshed = runtime.refresh_directory("office").await.unwrap();
    assert_eq!(refreshed.as_ref(), ["office__calendar"]);
    assert_eq!(old.as_ref(), ["office__availability"]);
    runtime.shutdown().await.unwrap();
}

use crate::{
    AuthenticatedHttpPool, McpCredentialError, McpCredentialStore, McpRuntimeRefreshJob,
    McpSecretToken, mcp_account_partition,
};
use std::sync::atomic::{AtomicBool, Ordering};
use thalion_core::{
    jobs::{
        JobExecution, JobHandler, JobKind, JobRecord, JobRouter, JobRunOutcome, JobRunner,
        JobStatus,
    },
    store::McpPrivateDirectoryCache,
};

const TARGET: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const SECOND_TARGET: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
const ACCOUNT: &str = "fixture-private-account";
const TOKEN: &str = "fixture-private-token";

struct Credentials(AtomicBool);
impl McpCredentialStore for Credentials {
    fn load(&self, _: &str, _: &str) -> Result<McpSecretToken, McpCredentialError> {
        if self.0.load(Ordering::SeqCst) {
            McpSecretToken::new(TOKEN)
        } else {
            Err(McpCredentialError::Missing)
        }
    }
    fn save(&self, _: &str, _: &str, _: &McpSecretToken) -> Result<(), McpCredentialError> {
        Ok(())
    }
    fn delete(&self, _: &str, _: &str) -> Result<(), McpCredentialError> {
        self.0.store(false, Ordering::SeqCst);
        Ok(())
    }
}

impl Fixture {
    fn authenticated(
        &self,
        home: Option<PathBuf>,
        credentials: Arc<Credentials>,
    ) -> Arc<McpRuntime> {
        let runtime = Arc::new(McpRuntime::default());
        let pool = AuthenticatedHttpPool::fixture_https(
            AuthenticatedHttpBinding {
                directory: binding(),
                endpoint: self.endpoint.clone(),
                account: ACCOUNT.into(),
                account_partition: mcp_account_partition(ACCOUNT).unwrap(),
                credentials,
                private_cache_home: home,
            },
            self.ca.clone(),
        )
        .unwrap();
        runtime
            .register("office".into(), || {
                Ok(Connection::Authenticated(Box::new(pool)))
            })
            .unwrap();
        runtime
    }
    async fn entered(&self) {
        wait_file(&self.root.join("entered")).await;
    }
    fn release(&self) {
        std::fs::write(self.root.join("release"), []).unwrap();
    }
    fn request_count(&self) -> usize {
        std::fs::read_to_string(self.root.join("seen.txt"))
            .unwrap_or_default()
            .lines()
            .count()
    }
    fn seed(&self, home: &Path) {
        std::fs::create_dir_all(home).unwrap();
        McpPrivateDirectoryCache::open_at(home)
            .unwrap()
            .save(
                "office",
                &mcp_account_partition(ACCOUNT).unwrap(),
                "1",
                &allowed(),
                &["office__availability".into()],
            )
            .unwrap();
    }
}
fn allowed() -> Vec<String> {
    vec!["office__availability".into(), "office__calendar".into()]
}
fn cached(home: &Path) -> Option<Vec<String>> {
    McpPrivateDirectoryCache::open_read_only_at(home)
        .unwrap()
        .load(
            "office",
            &mcp_account_partition(ACCOUNT).unwrap(),
            "1",
            &allowed(),
        )
        .unwrap()
}
async fn wait_file(path: &Path) {
    timeout(Duration::from_secs(5), async {
        while !path.exists() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}
fn handler(runtime: Arc<McpRuntime>) -> McpRuntimeRefreshJob {
    McpRuntimeRefreshJob::new(runtime, [(TARGET.into(), "office".into())]).unwrap()
}
fn router(runtime: Arc<McpRuntime>) -> JobRouter {
    JobRouter::builder()
        .route(JobKind::McpRefresh, handler(runtime))
        .unwrap()
        .build()
        .unwrap()
}
async fn wait_job(runner: &JobRunner, id: &str, status: JobStatus) -> JobRecord {
    timeout(Duration::from_secs(5), async {
        loop {
            if let Some(record) = runner
                .list()
                .await
                .unwrap()
                .into_iter()
                .find(|job| job.id.to_string() == id && job.status == status)
            {
                return record;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}
async fn wait_progress(runner: &JobRunner, id: &str) {
    timeout(Duration::from_secs(5), async {
        loop {
            if runner
                .list()
                .await
                .unwrap()
                .iter()
                .any(|job| job.id.to_string() == id && job.progress == 0.5)
            {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[test]
fn refresh_job_validates_unique_canonical_targets_and_service_ids_and_redacts_debug() {
    let runtime = Arc::new(McpRuntime::default());
    assert!(McpRuntimeRefreshJob::new(runtime.clone(), []).is_none());
    for target in [
        "",
        "01arz3ndektsv4rrffq69g5fav",
        "81ARZ3NDEKTSV4RRFFQ69G5FAV",
        "01ARZ3NDEKTSV4RRFFQ69G5FAI",
        "fixture-not-a-target",
    ] {
        assert!(
            McpRuntimeRefreshJob::new(runtime.clone(), [(target.into(), "office".into())])
                .is_none()
        );
    }
    for id in [
        "",
        "bad/id",
        "bad id",
        "https://fixture.example/mcp",
        "two..dots",
        "a\n",
    ] {
        assert!(McpRuntimeRefreshJob::new(runtime.clone(), [(TARGET.into(), id.into())]).is_none());
    }
    for mappings in [
        [(TARGET.into(), "one".into()), (TARGET.into(), "two".into())],
        [
            (TARGET.into(), "one".into()),
            (SECOND_TARGET.into(), "one".into()),
        ],
    ] {
        assert!(McpRuntimeRefreshJob::new(runtime.clone(), mappings).is_none());
    }
    let job =
        McpRuntimeRefreshJob::new(runtime, [(TARGET.into(), "fixture-private-marker".into())])
            .unwrap();
    assert_eq!(
        format!("{job:?}"),
        "McpRuntimeRefreshJob { target_count: 1 }"
    );
}

#[tokio::test]
async fn jobs_fail_closed_for_wrong_kind_target_unregistered_or_shutdown_runtime() {
    let fixture = Fixture::new();
    for scenario in 0..4 {
        let runtime = if scenario == 2 {
            Arc::new(McpRuntime::default())
        } else {
            fixture.runtime()
        };
        if scenario == 3 {
            runtime.shutdown().await.unwrap();
        }
        let mut runner = JobRunner::open_at(
            fixture.root.join(format!("failure-{scenario}")),
            handler(runtime.clone()),
        )
        .unwrap();
        let kind = if scenario == 0 {
            JobKind::Compact
        } else {
            JobKind::McpRefresh
        };
        let target = if scenario == 1 { SECOND_TARGET } else { TARGET };
        let id = runner
            .enqueue(kind, target.parse().unwrap())
            .await
            .unwrap()
            .to_string();
        let record = wait_job(&runner, &id, JobStatus::Failed).await;
        assert!(record.progress < 1.0);
        runner.shutdown().await.unwrap();
        runtime.shutdown().await.unwrap();
    }
    assert_eq!(fixture.request_count(), 0);
}

#[tokio::test]
async fn public_refresh_job_updates_only_future_windows_and_persists_safe_job_records() {
    let fixture = Fixture::new();
    let runtime = fixture.runtime();
    let old = runtime.directory("office").await.unwrap();
    fixture.configure(json!({"name":"calendar"}));
    let home = fixture.root.join("jobs");
    let mut runner = JobRunner::open_at(&home, router(runtime.clone())).unwrap();
    let mut events = runner.subscribe();
    let id = runner
        .enqueue(JobKind::McpRefresh, TARGET.parse().unwrap())
        .await
        .unwrap()
        .to_string();
    let record = wait_job(&runner, &id, JobStatus::Succeeded).await;
    assert_eq!(record.progress, 1.0);
    assert_eq!(old.as_ref(), ["office__availability"]);
    assert_eq!(
        runtime.directory("office").await.unwrap().as_ref(),
        ["office__calendar"]
    );
    let mut safe = format!("{record:?}");
    while let Ok(event) = events.try_recv() {
        safe.push_str(&format!("{event:?}"));
    }
    runner.shutdown().await.unwrap();
    runtime.shutdown().await.unwrap();
    for entry in std::fs::read_dir(&home).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() && path.extension().is_none_or(|ext| ext != "lock") {
            safe.push_str(&String::from_utf8_lossy(&std::fs::read(path).unwrap()));
        }
    }
    for marker in [&fixture.endpoint, ACCOUNT, TOKEN] {
        assert!(!safe.contains(marker));
    }
}

#[tokio::test]
async fn authenticated_refresh_waits_for_live_discovery_and_verifies_private_persistence() {
    let fixture = Fixture::new();
    let home = fixture.root.join("cache");
    fixture.seed(&home);
    fixture.configure(json!({"name":"calendar","gate":true}));
    let runtime = fixture.authenticated(
        Some(home.clone()),
        Arc::new(Credentials(AtomicBool::new(true))),
    );
    let old = runtime.directory("office").await.unwrap();
    assert_eq!(old.as_ref(), ["office__availability"]);
    fixture.entered().await;
    let mut runner =
        JobRunner::open_at(fixture.root.join("jobs"), router(runtime.clone())).unwrap();
    let id = runner
        .enqueue(JobKind::McpRefresh, TARGET.parse().unwrap())
        .await
        .unwrap()
        .to_string();
    wait_progress(&runner, &id).await;
    assert_eq!(
        wait_job(&runner, &id, JobStatus::Running).await.progress,
        0.5
    );
    fixture.release();
    assert_eq!(
        wait_job(&runner, &id, JobStatus::Succeeded).await.progress,
        1.0
    );
    assert_eq!(old.as_ref(), ["office__availability"]);
    assert_eq!(
        runtime.directory("office").await.unwrap().as_ref(),
        ["office__calendar"]
    );
    assert_eq!(cached(&home).unwrap(), ["office__calendar"]);
    fixture.configure(json!({"name":"availability"}));
    assert_eq!(
        runtime.refresh_directory("office").await.unwrap().as_ref(),
        ["office__availability"]
    );
    assert_eq!(cached(&home).unwrap(), ["office__availability"]);
    runner.shutdown().await.unwrap();
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn authenticated_refresh_rejection_clears_private_partition_before_failure() {
    for status in [401, 403] {
        let fixture = Fixture::new();
        let home = fixture.root.join("cache");
        fixture.seed(&home);
        fixture.configure(json!({"status":status}));
        let runtime = fixture.authenticated(
            Some(home.clone()),
            Arc::new(Credentials(AtomicBool::new(true))),
        );
        let mut runner =
            JobRunner::open_at(fixture.root.join("jobs"), router(runtime.clone())).unwrap();
        let id = runner
            .enqueue(JobKind::McpRefresh, TARGET.parse().unwrap())
            .await
            .unwrap()
            .to_string();
        wait_job(&runner, &id, JobStatus::Failed).await;
        assert!(cached(&home).is_none());
        runner.shutdown().await.unwrap();
        runtime.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn authenticated_refresh_fails_if_private_persistence_or_credentials_are_unavailable() {
    for scenario in 0..3 {
        let fixture = Fixture::new();
        let home = fixture.root.join("cache");
        if scenario == 0 {
            std::fs::write(&home, b"not-a-directory").unwrap();
        }
        if scenario == 1 {
            fixture.seed(&home);
            std::fs::write(home.join("mcp-private-directory-v1.db"), b"not-a-database").unwrap();
        }
        let credentials = Arc::new(Credentials(AtomicBool::new(scenario != 2)));
        let runtime = fixture.authenticated(Some(home), credentials);
        let mut runner =
            JobRunner::open_at(fixture.root.join("jobs"), router(runtime.clone())).unwrap();
        let id = runner
            .enqueue(JobKind::McpRefresh, TARGET.parse().unwrap())
            .await
            .unwrap()
            .to_string();
        wait_job(&runner, &id, JobStatus::Failed).await;
        if scenario == 2 {
            assert_eq!(fixture.request_count(), 0);
        }
        runner.shutdown().await.unwrap();
        runtime.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn cancellation_and_runtime_retirement_interrupt_pending_refresh_in_under_one_second() {
    for action in ["cancel", "shutdown", "revoke", "remove"] {
        let fixture = Fixture::new();
        fixture.configure(json!({"gate":true}));
        let runtime = fixture.authenticated(None, Arc::new(Credentials(AtomicBool::new(true))));
        let mut runner =
            JobRunner::open_at(fixture.root.join("jobs"), router(runtime.clone())).unwrap();
        let id = runner
            .enqueue(JobKind::McpRefresh, TARGET.parse().unwrap())
            .await
            .unwrap();
        fixture.entered().await;
        wait_progress(&runner, &id.to_string()).await;
        timeout(Duration::from_secs(1), async {
            match action {
                "cancel" => {
                    assert!(runner.cancel(id).await.unwrap());
                }
                "shutdown" => runtime.shutdown().await.unwrap(),
                "revoke" => runtime.revoke("office").await.unwrap(),
                _ => runtime.remove("office").await.unwrap(),
            }
            wait_job(
                &runner,
                &id.to_string(),
                if action == "cancel" {
                    JobStatus::Cancelled
                } else {
                    JobStatus::Failed
                },
            )
            .await;
        })
        .await
        .unwrap();
        if action == "revoke" || action == "remove" {
            assert_eq!(
                runtime.refresh_directory("office").await,
                Err(McpRuntimeError::NotFound)
            );
        }
        runner.shutdown().await.unwrap();
        runtime.shutdown().await.unwrap();
        assert_eq!(
            runtime.refresh_directory("office").await,
            Err(McpRuntimeError::Closed)
        );
    }
}

#[tokio::test]
async fn paused_refresh_requires_explicit_resume_after_runner_restart() {
    let fixture = Fixture::new();
    fixture.configure(json!({"name":"calendar","gate":true}));
    let runtime = fixture.runtime();
    let home = fixture.root.join("jobs");
    let mut runner = JobRunner::open_at(&home, router(runtime.clone())).unwrap();
    let id = runner
        .enqueue(JobKind::McpRefresh, TARGET.parse().unwrap())
        .await
        .unwrap();
    fixture.entered().await;
    wait_progress(&runner, &id.to_string()).await;
    timeout(Duration::from_secs(1), runner.shutdown())
        .await
        .unwrap()
        .unwrap();
    runtime.shutdown().await.unwrap();
    let before = fixture.request_count();
    let runtime = fixture.runtime();
    let mut reopened = JobRunner::open_at(&home, router(runtime.clone())).unwrap();
    wait_job(&reopened, &id.to_string(), JobStatus::Paused).await;
    sleep(Duration::from_millis(100)).await;
    assert_eq!(fixture.request_count(), before);
    fixture.release();
    assert!(reopened.resume(id).await.unwrap());
    assert_eq!(
        wait_job(&reopened, &id.to_string(), JobStatus::Succeeded)
            .await
            .progress,
        1.0
    );
    reopened.shutdown().await.unwrap();
    runtime.shutdown().await.unwrap();
}

struct PreCancelled(McpRuntimeRefreshJob);
#[async_trait::async_trait]
impl JobHandler for PreCancelled {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        execution.cancel_token().cancel();
        self.0.run(execution).await
    }
}
#[tokio::test]
async fn pre_cancelled_execution_never_starts_discovery() {
    let fixture = Fixture::new();
    let runtime = fixture.runtime();
    let mut runner = JobRunner::open_at(
        fixture.root.join("jobs"),
        PreCancelled(handler(runtime.clone())),
    )
    .unwrap();
    let id = runner
        .enqueue(JobKind::McpRefresh, TARGET.parse().unwrap())
        .await
        .unwrap();
    wait_job(&runner, &id.to_string(), JobStatus::Cancelled).await;
    assert_eq!(fixture.request_count(), 0);
    runner.shutdown().await.unwrap();
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn refresh_drains_inflight_approved_calls_without_redirecting_stale_tools() {
    use thalion_core::{
        permission::{CallOrigin, DefaultPermissionService, PermissionService, UserAnswer},
        provider::ToolCall,
        tool::{CancelToken, ToolCtx},
    };
    use thalion_tools::{FileCheckpointStore, InvocationStatus, ToolRegistry};
    for authenticated in [false, true] {
        let fixture = Fixture::new();
        fixture.configure(json!({"call_gate":true}));
        let runtime = if authenticated {
            fixture.authenticated(None, Arc::new(Credentials(AtomicBool::new(true))))
        } else {
            fixture.runtime()
        };
        let old = runtime.directory("office").await.unwrap();
        let workspace = fixture.root.join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let home = fixture.root.join("home");
        let ctx = ToolCtx {
            session_id: "fixture-session".into(),
            task_id: "fixture-task".into(),
            workspace_dir: ToolCtx::open_workspace(&workspace).unwrap(),
            workspace: workspace.clone(),
            checkpoints: Arc::new(FileCheckpointStore::open(&home, &workspace).unwrap()),
            cancel: CancelToken::new(),
            ledger: Arc::default(),
        };
        let mut registry = ToolRegistry::at(&home);
        runtime
            .register_tool(
                &mut registry,
                "office",
                "availability",
                json!({"type":"object","properties":{},"additionalProperties":false}),
            )
            .await
            .unwrap();
        let permission = DefaultPermissionService::new();
        let origin = CallOrigin {
            session_id: &ctx.session_id,
            task_id: &ctx.task_id,
            workspace: &workspace,
        };
        let call = ToolCall {
            id: "fixture-call".into(),
            name: "office__availability".into(),
            args: json!({}),
            provider_state: None,
        };
        let digest = match registry.invoke(call.clone(), &ctx, &permission).await {
            InvocationStatus::NeedsApproval {
                approval_digest, ..
            } => approval_digest,
            _ => String::new(),
        };
        assert!(
            !digest.is_empty(),
            "MCP calls must retain per-call approval"
        );
        assert!(!fixture.root.join("call-entered").exists());
        permission.record_answer(&origin, &call.id, &digest, UserAnswer::Approved);
        let (outcome, refreshed) = tokio::join!(registry.invoke(call, &ctx, &permission), async {
            wait_file(&fixture.root.join("call-entered")).await;
            fixture.configure(json!({"name":"calendar"}));
            let refresh = runtime.refresh_directory("office");
            tokio::pin!(refresh);
            tokio::select! {
                _ = &mut refresh => panic!("refresh must drain the old approved call"),
                () = sleep(Duration::from_millis(50)) => {},
            }
            std::fs::write(fixture.root.join("call-release"), []).unwrap();
            timeout(Duration::from_secs(5), refresh)
                .await
                .unwrap()
                .unwrap()
        });
        assert!(
            matches!(outcome, InvocationStatus::Completed(result) if !result.is_error && result.content == "fixture-ok")
        );
        assert_eq!(old.as_ref(), ["office__availability"]);
        assert_eq!(refreshed.as_ref(), ["office__calendar"]);
        let before = fixture.request_count();
        let stale = ToolCall {
            id: "fixture-stale".into(),
            name: "office__availability".into(),
            args: json!({}),
            provider_state: None,
        };
        let digest = match registry.invoke(stale.clone(), &ctx, &permission).await {
            InvocationStatus::NeedsApproval {
                approval_digest, ..
            } => approval_digest,
            _ => String::new(),
        };
        assert!(
            !digest.is_empty(),
            "stale calls must still require approval"
        );
        permission.record_answer(&origin, &stale.id, &digest, UserAnswer::Approved);
        assert!(
            matches!(registry.invoke(stale, &ctx, &permission).await, InvocationStatus::Completed(result) if result.is_error)
        );
        assert_eq!(
            fixture.request_count(),
            before,
            "retired tools must not reconnect or redirect"
        );
        runtime.shutdown().await.unwrap();
    }
}

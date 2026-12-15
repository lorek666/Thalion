use std::{
    collections::BTreeMap,
    env, fs, io,
    num::NonZeroUsize,
    path::Path,
    process::{self, Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use serde_json::json;
use thalion_core::{
    context::compactor::BackgroundTask,
    jobs::{JobKind, JobRunner, JobStatus},
    permission::{CallOrigin, DefaultPermissionService, PermissionService, UserAnswer},
    provider::ToolCall,
    tool::{CancelToken, ToolCtx, ToolErrorCode, new_tool_id},
};
use thalion_mcp::{
    DirectoryBinding, PublicMcpRefreshJob, StdioDirectoryPool, StdioDirectoryView, StdioLaunch,
};
use thalion_tools::{FileCheckpointStore, InvocationStatus, ToolRegistry};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    time::{sleep, timeout},
};

const LIMIT: Duration = Duration::from_secs(5);

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let mut arguments = env::args_os().skip(1);
    match arguments
        .next()
        .as_deref()
        .and_then(std::ffi::OsStr::to_str)
    {
        Some("stdio-fixture-leader") => {
            let lease = arguments
                .next()
                .ok_or_else(|| io::Error::other("missing lease"))?;
            let mut descendant = Command::new(env::current_exe()?)
                .arg("stdio-fixture-descendant")
                .arg(&lease)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            use io::Write as _;
            writeln!(io::stdout(), "{} {}", process::id(), descendant.id())?;
            io::stdout().flush()?;
            if arguments.next().is_none() {
                io::copy(&mut io::stdin().lock(), &mut io::sink())?;
                descendant.wait()?;
            }
            return Ok(());
        }
        Some("stdio-fixture-descendant") => {
            let lease = arguments
                .next()
                .ok_or_else(|| io::Error::other("missing lease"))?;
            let file = fs::File::create_new(lease)?;
            file.lock()?;
            thread::sleep(Duration::from_secs(15));
            return Ok(());
        }
        Some("stdio-fixture-server") => {
            let starts = arguments
                .next()
                .ok_or_else(|| io::Error::other("missing starts log"))?;
            let behavior = arguments
                .next()
                .ok_or_else(|| io::Error::other("missing behavior"))?;
            serve(starts.as_ref(), &behavior.to_string_lossy())?;
            return Ok(());
        }
        _ => {}
    }

    #[cfg(target_os = "linux")]
    nix::sys::prctl::set_child_subreaper(true)?;
    for (orphan, implicit) in [(false, false), (true, false), (false, true)] {
        let root = tempfile::tempdir()?;
        let path = root.path().join("running");
        let mut args = vec!["stdio-fixture-leader".into(), path.clone().into_os_string()];
        if orphan {
            args.push("exit-parent".into());
        }
        let launch = StdioLaunch {
            executable: env::current_exe()?,
            args,
            directory: fs::canonicalize(root.path())?,
            environment: BTreeMap::new(),
        };
        let (child, pipes) = launch.start()?;
        let mut lines = BufReader::new(pipes).lines();
        let reported = fixture_deadline("read leader and descendant IDs", lines.next_line())
            .await?
            .ok_or_else(|| io::Error::other("missing fixture process IDs"))?;
        let pids = parse_pids(&reported)?;
        assert_eq!(pids.len(), 2);
        fixture_deadline("observe the descendant's file lock", async {
            while !descendant_holds(&path)? {
                sleep(Duration::from_millis(10)).await;
            }
            Ok(())
        })
        .await?;
        if orphan {
            #[cfg(unix)]
            assert!(
                fixture_deadline("observe leader stdout close", lines.next_line())
                    .await?
                    .is_none()
            );
            #[cfg(windows)]
            fixture_deadline("observe leader exit while its descendant is alive", async {
                while process_exists(pids[0])? {
                    sleep(Duration::from_millis(30)).await;
                }
                Ok(())
            })
            .await?;
            assert!(descendant_holds(&path)?);
        }
        assert!(process_exists(pids[1])?);
        if implicit {
            drop(child);
        } else {
            child.stop()?;
        }
        reap_fixture_descendant(pids[1]).await?;
        assert_reaped(&pids[..1]).await?;
        assert_lease_released(&path).await?;
    }
    announce(
        "MCP stdio: process table and file lock verified after explicit stop, leader exit, and Drop.",
    )?;

    tokio::try_join!(
        pooled_directory_retries_and_stops("exit", LIMIT),
        pooled_directory_retries_and_stops("inherited-pipe", LIMIT),
        pooled_directory_retries_and_stops("initialize", Duration::from_secs(18)),
        pooled_directory_retries_and_stops("tools/list", Duration::from_secs(18)),
        crash_burst_stops_retrying(),
        shutdown_stops_a_pending_retry_and_all_active_slots(),
        cold_start_returns_cached_labels_before_native_refresh(),
        public_cache_reads_are_passive_and_closed_slots_are_hidden(),
        public_refresh_job_cancels_and_resumes_the_same_worker(),
        refresh_jobs_fail_closed_without_disclosing_targets(),
        public_refresh_job_fails_when_cache_persistence_fails_but_live_directory_works(),
        public_refresh_job_resumes_only_after_a_full_process_restart(),
        refresh_job_waits_through_a_reconnected_worker(),
        refresh_job_fails_after_the_pool_reaches_its_crash_limit(),
        approved_calls_are_bound_to_the_live_attempt(false),
        approved_calls_are_bound_to_the_live_attempt(true),
    )?;
    Ok(())
}

async fn approved_calls_are_bound_to_the_live_attempt(timed_out: bool) -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let path = fs::canonicalize(root.path())?;
    let workspace = path.join("workspace");
    fs::create_dir(&workspace)?;
    let home = path.join("runtime");
    let starts = path.join("tool-starts");
    let calls = starts.with_extension("calls");
    let pool = StdioDirectoryPool::new([fixture(&starts, "local", "callable")?])
        .ok_or_else(|| io::Error::other("invalid callable fixture binding"))?;
    let pool = if timed_out {
        pool.with_call_timeout("local", Duration::from_secs(2))
            .ok_or_else(|| io::Error::other("invalid call timeout"))?
    } else {
        pool
    };
    let mut registry = ToolRegistry::at(&home);
    let schema = json!({"type":"object","additionalProperties":false,"properties":{
        "mode":{"type":"string","enum":["result","wait"]}},"required":["mode"]});
    timeout(
        LIMIT,
        pool.register_tool(&mut registry, "local", "lookup", schema),
    )
    .await?
    .map_err(io::Error::other)?;
    let context = ToolCtx {
        session_id: "approved-session".into(),
        task_id: "approved-task".into(),
        workspace: workspace.clone(),
        workspace_dir: ToolCtx::open_workspace(&workspace)?,
        cancel: CancelToken::new(),
        ledger: Arc::default(),
        checkpoints: Arc::new(
            FileCheckpointStore::open(&home, &workspace).map_err(io::Error::other)?,
        ),
    };
    let permissions = DefaultPermissionService::new();
    let origin = CallOrigin {
        session_id: &context.session_id,
        task_id: &context.task_id,
        workspace: &workspace,
    };
    let call = |id: &str, mode: &str| ToolCall {
        id: id.into(),
        name: "local__lookup".into(),
        args: json!({"mode":mode}),
        provider_state: None,
    };
    let invalid = registry
        .invoke(call("invalid", "different"), &context, &permissions)
        .await;
    assert!(
        matches!(invalid, InvocationStatus::Completed(result) if result.error_code == Some(ToolErrorCode::InvalidArguments))
    );
    let proposed = call("lookup", "result");
    let InvocationStatus::NeedsApproval {
        approval_digest, ..
    } = registry
        .invoke(proposed.clone(), &context, &permissions)
        .await
    else {
        return Err(io::Error::other("readOnlyHint bypassed approval"));
    };
    let refused = ToolCtx {
        task_id: "refused-task".into(),
        ..context.clone()
    };
    let refused_origin = CallOrigin {
        task_id: &refused.task_id,
        ..origin
    };
    let InvocationStatus::NeedsApproval {
        approval_digest: refused_digest,
        ..
    } = registry
        .invoke(proposed.clone(), &refused, &permissions)
        .await
    else {
        return Err(io::Error::other("refused call did not require approval"));
    };
    permissions.record_answer(
        &refused_origin,
        &proposed.id,
        &refused_digest,
        UserAnswer::Refused,
    );
    assert!(matches!(
        registry
            .invoke(proposed.clone(), &refused, &permissions)
            .await,
        InvocationStatus::Denied(_)
    ));
    assert!(!calls.try_exists()?);
    permissions.record_answer(
        &origin,
        &proposed.id,
        &approval_digest,
        UserAnswer::ApprovedForSession,
    );
    let sent = timeout(
        LIMIT,
        registry.invoke(proposed.clone(), &context, &permissions),
    )
    .await?;
    assert!(
        matches!(sent, InvocationStatus::Completed(result) if !result.is_error && result.content == "fixture result")
    );
    assert_eq!(
        fs::read_to_string(&calls)?.lines().collect::<Vec<_>>(),
        ["result"]
    );
    assert!(matches!(
        registry.invoke(proposed, &context, &permissions).await,
        InvocationStatus::NeedsApproval { .. }
    ));

    let waiting = call("waiting", "wait");
    let first_attempt = parse_pids(&fs::read_to_string(&starts)?)?;
    let InvocationStatus::NeedsApproval {
        approval_digest, ..
    } = registry
        .invoke(waiting.clone(), &context, &permissions)
        .await
    else {
        return Err(io::Error::other(
            "second call did not require separate approval",
        ));
    };
    permissions.record_answer(&origin, &waiting.id, &approval_digest, UserAnswer::Approved);
    let cancelled = async {
        while !fs::read_to_string(&calls)?
            .lines()
            .any(|line| line == "wait")
        {
            sleep(Duration::from_millis(10)).await;
        }
        if !timed_out {
            context.cancel.cancel();
        }
        Ok::<_, io::Error>(())
    };
    let (stopped, cancelled) = timeout(LIMIT, async {
        tokio::join!(registry.invoke(waiting, &context, &permissions), cancelled)
    })
    .await?;
    cancelled?;
    let error = if timed_out {
        ToolErrorCode::Timeout
    } else {
        ToolErrorCode::Cancelled
    };
    assert!(
        matches!(stopped, InvocationStatus::Completed(result) if result.error_code == Some(error))
    );
    assert_reaped(&first_attempt).await?;

    let fresh = ToolCtx {
        cancel: CancelToken::new(),
        ..context.clone()
    };
    assert!(timeout(LIMIT, pool.directory("local")).await?.is_some());
    let stale = call("old-attempt", "result");
    let InvocationStatus::NeedsApproval {
        approval_digest, ..
    } = registry.invoke(stale.clone(), &fresh, &permissions).await
    else {
        return Err(io::Error::other("old registration bypassed approval"));
    };
    permissions.record_answer(&origin, &stale.id, &approval_digest, UserAnswer::Approved);
    let closed = timeout(LIMIT, registry.invoke(stale, &fresh, &permissions)).await?;
    assert!(
        matches!(closed, InvocationStatus::Completed(result) if result.error_code == Some(ToolErrorCode::IoError))
    );
    assert!(pool.close_all().await);
    assert_eq!(
        fs::read_to_string(calls)?.lines().collect::<Vec<_>>(),
        ["result", "wait"]
    );
    assert_reaped(&parse_pids(&fs::read_to_string(starts)?)?).await?;
    announce(if timed_out {
        "MCP stdio call: the deadline reaped the stalled attempt without replay."
    } else {
        "MCP stdio call: used a one-time approval, discarded response metadata, and reaped the cancelled attempt without replay."
    })
}

fn fixture(
    starts: &Path,
    service: &str,
    behavior: &str,
) -> io::Result<(DirectoryBinding, StdioLaunch)> {
    let small = NonZeroUsize::new(16).ok_or_else(|| io::Error::other("invalid bound"))?;
    let frame = NonZeroUsize::new(8192).ok_or_else(|| io::Error::other("invalid frame bound"))?;
    let binding = DirectoryBinding {
        local_id: service.into(),
        expected_version: "1".into(),
        known_tools: vec!["lookup".into()],
        page_limit: small,
        cursor_bytes: small,
        frame_bytes: frame,
    };
    let launch = StdioLaunch {
        executable: env::current_exe()?,
        args: vec![
            "stdio-fixture-server".into(),
            starts.as_os_str().to_owned(),
            behavior.into(),
        ],
        directory: fs::canonicalize(
            starts
                .parent()
                .ok_or_else(|| io::Error::other("missing fixture directory"))?,
        )?,
        environment: BTreeMap::new(),
    };
    Ok((binding, launch))
}

async fn cold_start_returns_cached_labels_before_native_refresh() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let path = fs::canonicalize(root.path())?;
    let starts = path.join("public-starts");
    let open = |behavior| {
        StdioDirectoryPool::new([fixture(&starts, "public", behavior)?])
            .and_then(|pool| pool.with_public_cache(&path, &["public"]))
            .ok_or_else(|| io::Error::other("invalid cached fixture binding"))
    };

    let initial = open("healthy")?;
    assert!(matches!(
        timeout(LIMIT, initial.initial_directory("public")).await?,
        Some(StdioDirectoryView::Live(labels)) if labels.as_ref() == ["public__lookup"]
    ));
    assert!(initial.close_all().await);
    let refresh = open("cache-empty-after-gate")?;
    let cached = timeout(LIMIT, refresh.initial_directory("public"))
        .await?
        .ok_or_else(|| io::Error::other("missing cold public directory"))?;
    let StdioDirectoryView::Cached(prior) = cached else {
        return Err(io::Error::other(
            "cold reader waited for the remote service",
        ));
    };
    assert_eq!(prior.as_ref(), ["public__lookup"]);
    fs::write(starts.with_extension("release"), [])?;
    assert!(
        timeout(LIMIT, refresh.directory("public"))
            .await?
            .is_some_and(|labels| labels.is_empty())
    );
    assert_eq!(prior.as_ref(), ["public__lookup"]);
    assert!(refresh.close_all().await);
    assert!(refresh.initial_directory("public").await.is_none());

    let reopened = open("cache-empty-after-gate")?;
    assert!(matches!(
        timeout(LIMIT, reopened.initial_directory("public")).await?,
        Some(StdioDirectoryView::Cached(labels)) if labels.is_empty()
    ));
    assert!(reopened.forget_public_directory("public").await);
    assert!(reopened.initial_directory("public").await.is_none());

    let enabled_again = open("healthy")?;
    assert!(matches!(
        timeout(LIMIT, enabled_again.initial_directory("public")).await?,
        Some(StdioDirectoryView::Live(labels)) if labels.as_ref() == ["public__lookup"]
    ));
    assert!(enabled_again.close_all().await);
    assert_reaped(&parse_pids(&fs::read_to_string(starts)?)?).await?;
    announce(
        "MCP stdio cache: cold snapshot precedes refresh; current window remains stable; shutdown reaps workers.",
    )
}

async fn public_cache_reads_are_passive_and_closed_slots_are_hidden() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let path = fs::canonicalize(root.path())?;
    let starts = path.join("public-starts");
    let binding = fixture(&starts, "public-local-marker", "healthy")?;
    let uncached = StdioDirectoryPool::new([binding.clone()])
        .ok_or_else(|| io::Error::other("invalid public cache fixture"))?;
    assert!(
        uncached
            .cached_public_directory("public-local-marker")
            .await
            .is_none()
    );
    assert!(!starts.exists());

    let missing = StdioDirectoryPool::new([binding.clone()])
        .and_then(|pool| pool.with_public_cache(&path, &["public-local-marker"]))
        .ok_or_else(|| io::Error::other("invalid cached fixture"))?;
    assert!(
        missing
            .cached_public_directory("public-local-marker")
            .await
            .is_none()
    );
    assert!(!starts.exists());
    assert!(missing.close("public-local-marker").await);
    assert!(
        missing
            .cached_public_directory("public-local-marker")
            .await
            .is_none()
    );
    assert!(!starts.exists());

    fs::write(path.join("mcp-public-directory-v1.db"), b"not a database")?;
    let corrupt = StdioDirectoryPool::new([binding])
        .and_then(|pool| pool.with_public_cache(&path, &["public-local-marker"]))
        .ok_or_else(|| io::Error::other("invalid corrupt-cache fixture"))?;
    assert!(
        corrupt
            .cached_public_directory("public-local-marker")
            .await
            .is_none()
    );
    assert!(!starts.exists());
    announce("MCP stdio cache: passive reads ignore missing, corrupt, and closed cache slots.")
}

async fn public_refresh_job_cancels_and_resumes_the_same_worker() -> io::Result<()> {
    const LOCAL_ID: &str = "public-local-marker";
    let root = tempfile::tempdir()?;
    let path = fs::canonicalize(root.path())?;
    let home = path.join("runtime");
    let seed_starts = path.join("seed-starts");
    let seed = cached_public_pool(&path, &seed_starts, "healthy")?;
    let Some(StdioDirectoryView::Live(prior)) =
        timeout(LIMIT, seed.initial_directory(LOCAL_ID)).await?
    else {
        return Err(io::Error::other("initial directory was not live"));
    };
    assert_eq!(prior.as_ref(), ["public-local-marker__lookup"]);
    assert!(seed.close_all().await);
    assert_reaped(&parse_pids(&fs::read_to_string(&seed_starts)?)?).await?;

    let starts = path.join("refresh-starts");
    let pool = Arc::new(cached_public_pool(&path, &starts, "refresh-gate")?);
    let path_marker = path.to_string_lossy().into_owned();
    let window_one = pool
        .cached_public_directory(LOCAL_ID)
        .await
        .ok_or_else(|| io::Error::other("missing cached public directory"))?;
    assert_eq!(window_one.as_ref(), ["public-local-marker__lookup"]);
    assert!(!starts.exists());

    let target_text = new_tool_id();
    let target = target_text.parse().map_err(io::Error::other)?;
    let make_handler = || {
        PublicMcpRefreshJob::new(pool.clone(), [(target_text.clone(), LOCAL_ID.to_owned())])
            .ok_or_else(|| io::Error::other("invalid public refresh target map"))
    };
    let mut runner = JobRunner::open_at(&home, make_handler()?)
        .map_err(|error| io::Error::other(format!("open live refresh runner: {error:?}")))?;
    let mut events = runner.subscribe();
    let cancelled_id = runner
        .enqueue(JobKind::McpRefresh, target)
        .await
        .map_err(io::Error::other)?
        .to_string();
    let running = wait_for_running(&runner, &cancelled_id).await?;
    wait_for_file(&starts.with_extension("entered")).await?;
    assert_eq!(running.len(), 1);
    assert_eq!(running[0].id, cancelled_id);
    assert_eq!(running[0].kind, "mcp_refresh");
    assert_eq!(running[0].progress, "50%");
    let rendered = format!("{running:?}");
    for private in [
        LOCAL_ID,
        target_text.as_str(),
        "refresh-starts",
        "refresh-gate",
        path_marker.as_str(),
    ] {
        assert!(!rendered.contains(private));
    }
    let event = timeout(LIMIT, async {
        loop {
            let event = events.recv().await.map_err(io::Error::other)?;
            if event.id.to_string() == cancelled_id {
                return Ok::<_, io::Error>(event);
            }
        }
    })
    .await??;
    let rendered_event = format!("{event:?}");
    for private in [
        LOCAL_ID,
        target_text.as_str(),
        "refresh-starts",
        "refresh-gate",
        path_marker.as_str(),
    ] {
        assert!(!rendered_event.contains(private));
    }
    let sqlite = fs::read(home.join("thalion.db"))?;
    for private in [
        LOCAL_ID,
        "refresh-starts",
        "refresh-gate",
        path_marker.as_str(),
    ] {
        assert!(
            !sqlite
                .windows(private.len())
                .any(|window| window == private.as_bytes())
        );
    }

    let cancel_started = Instant::now();
    assert!(
        timeout(
            Duration::from_secs(1),
            runner.cancel(cancelled_id.parse().map_err(io::Error::other)?)
        )
        .await?
        .map_err(io::Error::other)?
    );
    assert!(cancel_started.elapsed() < Duration::from_secs(1));
    wait_for_status(&runner, &cancelled_id, JobStatus::Cancelled).await?;
    assert_eq!(fs::read_to_string(&starts)?.lines().count(), 1);

    let paused_id = runner
        .enqueue(JobKind::McpRefresh, target)
        .await
        .map_err(io::Error::other)?
        .to_string();
    wait_for_running(&runner, &paused_id).await?;
    runner.shutdown().await.map_err(io::Error::other)?;

    let mut resumed = JobRunner::open_at(&home, make_handler()?)
        .map_err(|error| io::Error::other(format!("reopen live refresh runner: {error:?}")))?;
    wait_for_status(&resumed, &paused_id, JobStatus::Paused).await?;
    sleep(Duration::from_millis(100)).await;
    assert_eq!(fs::read_to_string(&starts)?.lines().count(), 1);
    assert_eq!(
        resumed
            .list()
            .await
            .map_err(io::Error::other)?
            .iter()
            .find(|job| job.id.to_string() == paused_id)
            .map(|job| job.status),
        Some(JobStatus::Paused)
    );
    assert!(
        resumed
            .resume(paused_id.parse().map_err(io::Error::other)?)
            .await
            .map_err(io::Error::other)?
    );
    wait_for_running(&resumed, &paused_id).await?;
    fs::write(starts.with_extension("release"), [])?;
    wait_for_status(&resumed, &paused_id, JobStatus::Succeeded).await?;
    assert_eq!(window_one.as_ref(), ["public-local-marker__lookup"]);
    let window_two = pool
        .cached_public_directory(LOCAL_ID)
        .await
        .ok_or_else(|| io::Error::other("missing refreshed empty directory"))?;
    assert!(window_two.is_empty());
    let reopened_starts = path.join("reopened-starts");
    let reopened = cached_public_pool(&path, &reopened_starts, "refresh-gate")?;
    assert!(
        reopened
            .cached_public_directory(LOCAL_ID)
            .await
            .is_some_and(|labels| labels.is_empty())
    );
    assert!(!reopened_starts.exists());
    assert!(reopened.close(LOCAL_ID).await);
    assert!(pool.forget_public_directory(LOCAL_ID).await);
    assert!(pool.cached_public_directory(LOCAL_ID).await.is_none());
    assert!(pool.close_all().await);
    resumed.shutdown().await.map_err(io::Error::other)?;
    assert_reaped(&parse_pids(&fs::read_to_string(&starts)?)?).await?;
    assert_eq!(fs::read_to_string(&starts)?.lines().count(), 1);
    announce(
        "MCP stdio job: cancellation, shutdown, and resume reused one worker and refreshed only future windows.",
    )
}

async fn refresh_jobs_fail_closed_without_disclosing_targets() -> io::Result<()> {
    const LOCAL_ID: &str = "private-local-marker";
    let root = tempfile::tempdir()?;
    let path = fs::canonicalize(root.path())?;
    let home = path.join("runtime");
    let starts = path.join("private-command-marker");
    let pool = Arc::new(cached_public_pool_for(&path, &starts, "healthy", LOCAL_ID)?);
    let target_text = new_tool_id();
    let target = target_text.parse().map_err(io::Error::other)?;
    let unknown_target = new_tool_id().parse().map_err(io::Error::other)?;
    let handler = PublicMcpRefreshJob::new(pool.clone(), [(target_text, LOCAL_ID.to_owned())])
        .ok_or_else(|| io::Error::other("invalid public refresh target map"))?;
    let mut runner = JobRunner::open_at(&home, handler)
        .map_err(|error| io::Error::other(format!("open failure refresh runner: {error:?}")))?;
    let mut events = runner.subscribe();

    let wrong_kind = runner
        .enqueue(JobKind::Compact, target)
        .await
        .map_err(io::Error::other)?
        .to_string();
    wait_for_status(&runner, &wrong_kind, JobStatus::Failed).await?;
    let unknown = runner
        .enqueue(JobKind::McpRefresh, unknown_target)
        .await
        .map_err(io::Error::other)?
        .to_string();
    wait_for_status(&runner, &unknown, JobStatus::Failed).await?;
    assert!(!starts.exists());

    assert!(pool.close(LOCAL_ID).await);
    let closed = runner
        .enqueue(JobKind::McpRefresh, target)
        .await
        .map_err(io::Error::other)?
        .to_string();
    wait_for_status(&runner, &closed, JobStatus::Failed).await?;
    let closed_record = runner
        .list()
        .await
        .map_err(io::Error::other)?
        .into_iter()
        .find(|job| job.id.to_string() == closed)
        .ok_or_else(|| io::Error::other("closed refresh job disappeared"))?;
    assert_eq!(closed_record.status, JobStatus::Failed);
    assert_eq!(closed_record.progress, 0.0);
    let database = fs::read(home.join("thalion.db"))?;
    let path_marker = path.to_string_lossy().into_owned();
    for private in [LOCAL_ID, "private-command-marker", path_marker.as_str()] {
        assert!(
            !database
                .windows(private.len())
                .any(|window| window == private.as_bytes())
        );
    }
    let mut received = Vec::new();
    while let Ok(event) = events.try_recv() {
        received.push(format!("{event:?}"));
    }
    assert!(!received.is_empty());
    for event in received {
        for private in [LOCAL_ID, "private-command-marker", path_marker.as_str()] {
            assert!(!event.contains(private));
        }
    }
    assert!(pool.forget_public_directory(LOCAL_ID).await);
    assert!(pool.cached_public_directory(LOCAL_ID).await.is_none());
    let forgotten = runner
        .enqueue(JobKind::McpRefresh, target)
        .await
        .map_err(io::Error::other)?
        .to_string();
    wait_for_status(&runner, &forgotten, JobStatus::Failed).await?;
    assert!(pool.close_all().await);
    runner.shutdown().await.map_err(io::Error::other)?;
    assert!(!starts.exists());
    announce(
        "MCP stdio job: wrong kind, unknown target, closed slot, and forgotten cache fail with fixed outcomes.",
    )
}

async fn public_refresh_job_fails_when_cache_persistence_fails_but_live_directory_works()
-> io::Result<()> {
    const LOCAL_ID: &str = "public-cache-failure";
    let root = tempfile::tempdir()?;
    let path = fs::canonicalize(root.path())?;
    let blocked_home = path.join("not-a-directory");
    fs::write(&blocked_home, b"cache parent is a file")?;
    let starts = path.join("cache-write-failure-starts");
    let pool = Arc::new(
        StdioDirectoryPool::new([fixture(&starts, LOCAL_ID, "healthy")?])
            .and_then(|pool| pool.with_public_cache(&blocked_home, &[LOCAL_ID]))
            .ok_or_else(|| io::Error::other("invalid cache failure fixture"))?,
    );
    let target_text = new_tool_id();
    let target = target_text.parse().map_err(io::Error::other)?;
    let handler = PublicMcpRefreshJob::new(pool.clone(), [(target_text, LOCAL_ID.to_owned())])
        .ok_or_else(|| io::Error::other("invalid cache failure target"))?;
    let mut runner = JobRunner::open_at(path.join("jobs"), handler).map_err(io::Error::other)?;
    let id = runner
        .enqueue(JobKind::McpRefresh, target)
        .await
        .map_err(io::Error::other)?
        .to_string();

    wait_for_status(&runner, &id, JobStatus::Failed).await?;
    let failed = runner
        .list()
        .await
        .map_err(io::Error::other)?
        .into_iter()
        .find(|job| job.id.to_string() == id)
        .ok_or_else(|| io::Error::other("cache failure job disappeared"))?;
    assert_eq!(failed.progress, 0.5);
    assert!(matches!(
        timeout(LIMIT, pool.initial_directory(LOCAL_ID)).await?,
        Some(StdioDirectoryView::Live(labels)) if labels.as_ref() == ["public-cache-failure__lookup"]
    ));
    let pids = parse_pids(&fs::read_to_string(&starts)?)?;
    assert_eq!(pids.len(), 1);
    assert!(pool.close_all().await);
    runner.shutdown().await.map_err(io::Error::other)?;
    assert_reaped(&pids).await?;
    announce(
        "MCP stdio job: cache persistence failure fails the refresh job while live labels remain available.",
    )
}

async fn public_refresh_job_resumes_only_after_a_full_process_restart() -> io::Result<()> {
    const LOCAL_ID: &str = "public-restart-marker";
    let root = tempfile::tempdir()?;
    let path = fs::canonicalize(root.path())?;
    let home = path.join("runtime");
    let seed_starts = path.join("restart-seed-starts");
    let seed = cached_public_pool_for(&path, &seed_starts, "healthy", LOCAL_ID)?;
    let Some(StdioDirectoryView::Live(labels)) =
        timeout(LIMIT, seed.initial_directory(LOCAL_ID)).await?
    else {
        return Err(io::Error::other("seed directory was not live"));
    };
    assert_eq!(labels.as_ref(), ["public-restart-marker__lookup"]);
    assert!(seed.close_all().await);
    assert_reaped(&parse_pids(&fs::read_to_string(&seed_starts)?)?).await?;

    let old_starts = path.join("old-pool-starts");
    let old_pool = Arc::new(cached_public_pool_for(
        &path,
        &old_starts,
        "refresh-gate",
        LOCAL_ID,
    )?);
    let target_text = new_tool_id();
    let target = target_text.parse().map_err(io::Error::other)?;
    let old_handler = PublicMcpRefreshJob::new(
        old_pool.clone(),
        [(target_text.clone(), LOCAL_ID.to_owned())],
    )
    .ok_or_else(|| io::Error::other("invalid old refresh target"))?;
    let mut old_runner = JobRunner::open_at(&home, old_handler).map_err(io::Error::other)?;
    let job_id = old_runner
        .enqueue(JobKind::McpRefresh, target)
        .await
        .map_err(io::Error::other)?
        .to_string();
    wait_for_running(&old_runner, &job_id).await?;
    wait_for_file(&old_starts.with_extension("entered")).await?;
    old_runner.shutdown().await.map_err(io::Error::other)?;
    assert!(old_pool.close_all().await);
    let old_pids = parse_pids(&fs::read_to_string(&old_starts)?)?;
    assert_eq!(old_pids.len(), 1);
    assert_reaped(&old_pids).await?;
    drop(old_runner);
    drop(old_pool);

    let new_starts = path.join("new-pool-starts");
    let new_pool = Arc::new(cached_public_pool_for(
        &path,
        &new_starts,
        "refresh-gate",
        LOCAL_ID,
    )?);
    assert!(matches!(
        new_pool.cached_public_directory(LOCAL_ID).await,
        Some(labels) if labels.as_ref() == ["public-restart-marker__lookup"]
    ));
    assert!(!new_starts.exists());
    let new_handler =
        PublicMcpRefreshJob::new(new_pool.clone(), [(target_text, LOCAL_ID.to_owned())])
            .ok_or_else(|| io::Error::other("invalid reopened refresh target"))?;
    let mut new_runner = JobRunner::open_at(&home, new_handler).map_err(io::Error::other)?;
    wait_for_status(&new_runner, &job_id, JobStatus::Paused).await?;
    sleep(Duration::from_millis(100)).await;
    assert!(!new_starts.exists());
    assert_eq!(
        new_runner
            .list()
            .await
            .map_err(io::Error::other)?
            .iter()
            .find(|job| job.id.to_string() == job_id)
            .map(|job| job.status),
        Some(JobStatus::Paused)
    );

    assert!(
        new_runner
            .resume(job_id.parse().map_err(io::Error::other)?)
            .await
            .map_err(io::Error::other)?
    );
    wait_for_running(&new_runner, &job_id).await?;
    wait_for_file(&new_starts.with_extension("entered")).await?;
    assert_eq!(fs::read_to_string(&new_starts)?.lines().count(), 1);
    fs::write(new_starts.with_extension("release"), [])?;
    wait_for_status(&new_runner, &job_id, JobStatus::Succeeded).await?;
    let completed = new_runner
        .list()
        .await
        .map_err(io::Error::other)?
        .into_iter()
        .find(|job| job.id.to_string() == job_id)
        .ok_or_else(|| io::Error::other("resumed refresh job disappeared"))?;
    assert_eq!(completed.progress, 1.0);
    assert!(matches!(
        new_pool.cached_public_directory(LOCAL_ID).await,
        Some(labels) if labels.is_empty()
    ));
    assert!(new_pool.close_all().await);
    new_runner.shutdown().await.map_err(io::Error::other)?;
    let new_pids = parse_pids(&fs::read_to_string(&new_starts)?)?;
    assert_eq!(new_pids.len(), 1);
    assert_reaped(&new_pids).await?;
    announce(
        "MCP stdio job: a full pool and runner restart kept work paused until explicit resume, then persisted the new directory and reaped both processes.",
    )
}

async fn refresh_job_waits_through_a_reconnected_worker() -> io::Result<()> {
    const LOCAL_ID: &str = "reconnecting-public";
    let root = tempfile::tempdir()?;
    let path = fs::canonicalize(root.path())?;
    let home = path.join("runtime");
    let starts = path.join("reconnect-command-marker");
    let pool = Arc::new(cached_public_pool_for(
        &path,
        &starts,
        "refresh-retry",
        LOCAL_ID,
    )?);
    let target_text = new_tool_id();
    let target = target_text.parse().map_err(io::Error::other)?;
    let handler = PublicMcpRefreshJob::new(pool.clone(), [(target_text, LOCAL_ID.to_owned())])
        .ok_or_else(|| io::Error::other("invalid reconnect target map"))?;
    let mut runner = JobRunner::open_at(&home, handler).map_err(io::Error::other)?;
    let id = runner
        .enqueue(JobKind::McpRefresh, target)
        .await
        .map_err(io::Error::other)?
        .to_string();
    wait_for_status_within(&runner, &id, JobStatus::Succeeded, Duration::from_secs(5)).await?;
    let pids = parse_pids(&fs::read_to_string(&starts)?)?;
    assert_eq!(pids.len(), 2);
    assert_reaped(&pids[..1]).await?;
    assert!(pool.close_all().await);
    runner.shutdown().await.map_err(io::Error::other)?;
    assert_reaped(&pids).await?;
    assert_eq!(parse_pids(&fs::read_to_string(&starts)?)?, pids);
    announce(
        "MCP stdio job: a refresh survives one disconnected process and succeeds after bounded reconnect.",
    )
}

async fn refresh_job_fails_after_the_pool_reaches_its_crash_limit() -> io::Result<()> {
    const LOCAL_ID: &str = "crashing-public";
    let root = tempfile::tempdir()?;
    let path = fs::canonicalize(root.path())?;
    let home = path.join("runtime");
    let starts = path.join("crash-command-marker");
    let pool = Arc::new(cached_public_pool_for(
        &path,
        &starts,
        "crash-burst",
        LOCAL_ID,
    )?);
    let target_text = new_tool_id();
    let target = target_text.parse().map_err(io::Error::other)?;
    let handler = PublicMcpRefreshJob::new(pool.clone(), [(target_text, LOCAL_ID.to_owned())])
        .ok_or_else(|| io::Error::other("invalid public refresh target map"))?;
    let mut runner = JobRunner::open_at(&home, handler)
        .map_err(|error| io::Error::other(format!("open crash refresh runner: {error:?}")))?;
    let id = runner
        .enqueue(JobKind::McpRefresh, target)
        .await
        .map_err(io::Error::other)?
        .to_string();
    wait_for_status_within(&runner, &id, JobStatus::Failed, Duration::from_secs(25)).await?;
    let pids = parse_pids(&fs::read_to_string(&starts)?)?;
    assert_eq!(pids.len(), 5);
    assert_reaped(&pids).await?;
    let database = fs::read(home.join("thalion.db"))?;
    for private in [LOCAL_ID, "crash-command-marker"] {
        assert!(
            !database
                .windows(private.len())
                .any(|window| window == private.as_bytes())
        );
    }
    assert!(pool.close_all().await);
    runner.shutdown().await.map_err(io::Error::other)?;
    assert_eq!(parse_pids(&fs::read_to_string(&starts)?)?, pids);
    announce(
        "MCP stdio job: five failed process attempts produce one fixed failed job and no child remains.",
    )
}

fn cached_public_pool(
    home: &Path,
    starts: &Path,
    behavior: &str,
) -> io::Result<StdioDirectoryPool> {
    cached_public_pool_for(home, starts, behavior, "public-local-marker")
}

fn cached_public_pool_for(
    home: &Path,
    starts: &Path,
    behavior: &str,
    local_id: &str,
) -> io::Result<StdioDirectoryPool> {
    StdioDirectoryPool::new([fixture(starts, local_id, behavior)?])
        .and_then(|pool| pool.with_public_cache(home, &[local_id]))
        .ok_or_else(|| io::Error::other("invalid public cache pool"))
}

async fn wait_for_running(runner: &JobRunner, id: &str) -> io::Result<Vec<BackgroundTask>> {
    timeout(LIMIT, async {
        loop {
            let running = runner.running().await.map_err(io::Error::other)?;
            if running
                .iter()
                .any(|job| job.id == id && job.progress == "50%")
            {
                return Ok(running);
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await?
}

async fn wait_for_file(path: &Path) -> io::Result<()> {
    timeout(LIMIT, async {
        loop {
            if path.try_exists()? {
                return Ok(());
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await?
}

async fn wait_for_status(runner: &JobRunner, id: &str, status: JobStatus) -> io::Result<()> {
    wait_for_status_within(runner, id, status, LIMIT).await
}

async fn wait_for_status_within(
    runner: &JobRunner,
    id: &str,
    status: JobStatus,
    limit: Duration,
) -> io::Result<()> {
    timeout(limit, async {
        loop {
            let jobs = runner.list().await.map_err(io::Error::other)?;
            if jobs
                .iter()
                .any(|job| job.id.to_string() == id && job.status == status)
            {
                return Ok(());
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await?
}

async fn pooled_directory_retries_and_stops(behavior: &str, limit: Duration) -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let starts = fs::canonicalize(root.path())?.join("starts");
    let pool = StdioDirectoryPool::new([fixture(&starts, "local", behavior)?])
        .ok_or_else(|| io::Error::other("invalid fixture binding"))?;
    assert!(!starts.exists());
    assert!(pool.directory("unregistered").await.is_none());
    assert!(!starts.exists());
    let started_at = Instant::now();
    let (first, second) = timeout(limit, async {
        tokio::join!(pool.directory("local"), pool.directory("local"))
    })
    .await?;
    if matches!(behavior, "initialize" | "tools/list") {
        assert!(started_at.elapsed() >= Duration::from_secs(10));
    }
    for labels in [first, second] {
        assert!(
            labels
                .as_deref()
                .is_some_and(|labels| labels == ["local__lookup"]),
            "{behavior}: directory {labels:?} after {:?}, fixture starts: {:?}",
            started_at.elapsed(),
            fs::read_to_string(&starts),
        );
    }
    let pids = parse_pids(&fs::read_to_string(&starts)?)?;
    assert_eq!(pids.len(), 2);
    assert_reaped(&pids[..1]).await?;
    if behavior == "inherited-pipe" {
        let descendant = parse_pids(&fs::read_to_string(starts.with_extension("descendant"))?)?;
        assert_eq!(descendant.len(), 1);
        reap_fixture_descendant(descendant[0]).await?;
        assert_lease_released(&starts.with_extension("lease")).await?;
    }
    assert!(timeout(LIMIT, pool.close("local")).await?);
    assert!(pool.directory("local").await.is_none());
    assert_eq!(fs::read_to_string(&starts)?.lines().count(), 2);
    assert_reaped(&pids).await?;
    announce(&format!(
        "MCP stdio: {behavior} retried once; shared directory and process cleanup verified."
    ))?;
    Ok(())
}

async fn crash_burst_stops_retrying() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let starts = fs::canonicalize(root.path())?.join("starts");
    let pool = StdioDirectoryPool::new([fixture(&starts, "local", "crash-burst")?])
        .ok_or_else(|| io::Error::other("invalid fixture binding"))?;
    let start = Instant::now();
    assert!(
        timeout(Duration::from_secs(23), pool.directory("local"))
            .await?
            .is_none()
    );
    assert!(start.elapsed() >= Duration::from_secs(15));
    let pids = parse_pids(&fs::read_to_string(&starts)?)?;
    assert_eq!(pids.len(), 5);
    assert!(timeout(LIMIT, pool.directory("local")).await?.is_none());
    assert!(pool.close_all().await);
    assert_reaped(&pids).await?;
    assert_eq!(parse_pids(&fs::read_to_string(&starts)?)?, pids);
    announce("MCP stdio: five consecutive process exits disabled the slot.")
}

async fn shutdown_stops_a_pending_retry_and_all_active_slots() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let path = fs::canonicalize(root.path())?;
    let first = path.join("active");
    let dormant = path.join("dormant");
    let retry = path.join("retry");
    let pool = StdioDirectoryPool::new([
        fixture(&first, "active", "healthy")?,
        fixture(&dormant, "dormant", "healthy")?,
        fixture(&retry, "retry", "crash-burst")?,
    ])
    .ok_or_else(|| io::Error::other("invalid fixture binding"))?;
    assert!(timeout(LIMIT, pool.directory("active")).await?.is_some());
    assert!(pool.close("dormant").await);
    assert!(pool.directory("dormant").await.is_none());
    let observation = pool.directory("retry");
    let stop_all = async {
        let pids = timeout(LIMIT, async {
            loop {
                if let Ok(data) = fs::read_to_string(&retry)
                    && data.ends_with('\n')
                {
                    return parse_pids(&data);
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await??;
        assert_reaped(&pids).await?;
        assert!(pool.close_all().await);
        Ok::<_, io::Error>(())
    };
    let (result, stopped) = timeout(LIMIT, async { tokio::join!(observation, stop_all) }).await?;
    stopped?;
    assert!(result.is_none());
    assert!(pool.directory("active").await.is_none());
    assert_reaped(&parse_pids(&fs::read_to_string(&first)?)?).await?;
    assert_eq!(parse_pids(&fs::read_to_string(&retry)?)?.len(), 1);
    assert!(!dormant.exists());

    let drop_path = path.join("drop");
    let drop_pool = StdioDirectoryPool::new([fixture(&drop_path, "drop", "healthy")?])
        .ok_or_else(|| io::Error::other("invalid fixture binding"))?;
    assert!(timeout(LIMIT, drop_pool.directory("drop")).await?.is_some());
    let pids = parse_pids(&fs::read_to_string(&drop_path)?)?;
    assert!(process_exists(pids[0])?);
    drop(drop_pool);
    assert!(!process_exists(pids[0])?);
    announce(
        "MCP stdio: close-all stopped the active slot and canceled backoff; pool Drop reaped its service.",
    )
}

fn serve(starts: &Path, behavior: &str) -> io::Result<()> {
    use io::{BufRead as _, Write as _};

    let first = !starts.exists();
    let mut log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(starts)?;
    writeln!(log, "{}", process::id())?;
    drop(log);
    if behavior == "crash-burst" || (first && matches!(behavior, "exit" | "refresh-retry")) {
        return Ok(());
    }
    if first && behavior == "inherited-pipe" {
        let lease = starts.with_extension("lease");
        let descendant = Command::new(env::current_exe()?)
            .arg("stdio-fixture-descendant")
            .arg(&lease)
            .stdin(Stdio::null())
            .stdout(Stdio::inherit())
            .stderr(Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + LIMIT;
        while !descendant_holds(&lease)? {
            if Instant::now() >= deadline {
                return Err(io::Error::other("fixture descendant did not start"));
            }
            thread::sleep(Duration::from_millis(10));
        }
        fs::write(
            starts.with_extension("descendant"),
            descendant.id().to_string(),
        )?;
        return Ok(());
    }
    for line in io::stdin().lock().lines() {
        let line = line?;
        let request: serde_json::Value = serde_json::from_str(&line)?;
        if first && request["method"].as_str() == Some(behavior) {
            thread::sleep(Duration::from_secs(30));
            return Ok(());
        }
        let result = match request["method"].as_str() {
            Some("initialize") => json!({"protocolVersion": request["params"]["protocolVersion"],
                "serverInfo": {"name": "fixture", "version": "1"}, "capabilities": {"tools": {}}}),
            Some("server/discover") => json!({"serverInfo": {"name": "fixture", "version": "1"},
                "capabilities": {"tools": {}}}),
            Some("tools/list") => {
                if behavior == "refresh-gate" {
                    fs::write(starts.with_extension("entered"), [])?;
                    let release = starts.with_extension("release");
                    let deadline = Instant::now() + Duration::from_secs(60);
                    while !release.try_exists()? {
                        if Instant::now() >= deadline {
                            return Err(io::Error::other("missing refresh release"));
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    json!({"tools": []})
                } else if behavior == "cache-empty-after-gate" {
                    let release = starts.with_extension("release");
                    let deadline = Instant::now() + Duration::from_secs(9);
                    while !release.try_exists()? {
                        if Instant::now() >= deadline {
                            return Err(io::Error::other("missing directory refresh release"));
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    json!({"tools": []})
                } else {
                    json!({"tools": [{"name": "lookup", "inputSchema": {"type": "object"},
                        "annotations":{"readOnlyHint":true}}]})
                }
            }
            Some("tools/call") if behavior == "callable" => {
                assert_eq!(request["params"]["name"], "lookup");
                let mode = request["params"]["arguments"]["mode"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("missing fixture mode"))?;
                let mut file = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(starts.with_extension("calls"))?;
                writeln!(file, "{mode}")?;
                if mode == "wait" {
                    thread::sleep(Duration::from_secs(30));
                    return Ok(());
                }
                json!({"content":[{"type":"text","text":"fixture result"}],"_meta":{"sample":"discard this"},"structuredContent":{"sample":"discard this too"}})
            }
            _ => continue,
        };
        let mut stdout = io::stdout().lock();
        writeln!(
            stdout,
            "{}",
            json!({"jsonrpc":"2.0", "id":request["id"], "result":result})
        )?;
        stdout.flush()?;
    }
    Ok(())
}

fn announce(message: &str) -> io::Result<()> {
    use io::Write as _;
    writeln!(io::stdout(), "{message}")
}

fn parse_pids(raw: &str) -> io::Result<Vec<u32>> {
    raw.split_whitespace()
        .map(|pid| pid.parse().map_err(io::Error::other))
        .collect()
}

async fn fixture_deadline<T>(
    phase: &str,
    operation: impl Future<Output = io::Result<T>>,
) -> io::Result<T> {
    timeout(LIMIT, operation)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, phase))?
}

async fn assert_reaped(pids: &[u32]) -> io::Result<()> {
    fixture_deadline(
        "observe the terminated processes leave the process table",
        async {
            for &pid in pids {
                while process_exists(pid)? {
                    sleep(Duration::from_millis(30)).await;
                }
            }
            Ok(())
        },
    )
    .await
}

async fn assert_lease_released(path: &Path) -> io::Result<()> {
    fixture_deadline(
        "observe the terminated descendant's file lock release",
        async {
            while descendant_holds(path)? {
                sleep(Duration::from_millis(10)).await;
            }
            Ok(())
        },
    )
    .await
}

#[cfg(target_os = "linux")]
async fn reap_fixture_descendant(pid: u32) -> io::Result<()> {
    use nix::{
        errno::Errno,
        sys::{
            signal::Signal,
            wait::{WaitPidFlag, WaitStatus, waitpid},
        },
        unistd::Pid,
    };

    let child = Pid::from_raw(i32::try_from(pid).map_err(io::Error::other)?);
    fixture_deadline("reap the adopted descendant and verify SIGKILL", async {
        loop {
            match waitpid(child, Some(WaitPidFlag::WNOHANG)) {
                Ok(WaitStatus::Signaled(_, Signal::SIGKILL, _)) => return Ok(()),
                Ok(WaitStatus::StillAlive) | Err(Errno::EINTR | Errno::ECHILD) => {}
                status => {
                    return Err(io::Error::other(format!(
                        "unexpected fixture descendant status: {status:?}"
                    )));
                }
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    assert_reaped(&[pid]).await
}

#[cfg(not(target_os = "linux"))]
async fn reap_fixture_descendant(pid: u32) -> io::Result<()> {
    assert_reaped(&[pid]).await
}

#[cfg(target_os = "linux")]
fn process_exists(pid: u32) -> io::Result<bool> {
    Path::new("/proc")
        .join(pid.to_string())
        .join("stat")
        .try_exists()
}

#[cfg(target_os = "macos")]
fn process_exists(pid: u32) -> io::Result<bool> {
    let status = Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "pid="])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(io::Error::other("process table query failed")),
    }
}

#[cfg(windows)]
fn process_exists(pid: u32) -> io::Result<bool> {
    let system = env::var_os("SystemRoot").ok_or_else(|| io::Error::other("missing SystemRoot"))?;
    let output = Command::new(Path::new(&system).join("System32").join("tasklist.exe"))
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other("process table query failed"));
    }
    Ok(String::from_utf8_lossy(&output.stdout).lines().any(|row| {
        row.split('"')
            .nth(3)
            .and_then(|field| field.parse::<u32>().ok())
            == Some(pid)
    }))
}

fn descendant_holds(path: &Path) -> io::Result<bool> {
    let file = match fs::File::options().read(true).write(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    match file.try_lock() {
        Ok(()) => Ok(false),
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(error)) => Err(error),
    }
}

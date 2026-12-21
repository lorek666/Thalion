use std::error::Error;
use std::io::{self, Write};
use std::process::{Command, Output, Stdio};

fn run_cli(arguments: &[&str]) -> io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_thalion"))
        .args(arguments)
        .output()
}

#[test]
fn help_lists_the_m0_commands() -> Result<(), Box<dyn Error>> {
    let output = run_cli(&["--help"])?;
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout)?;
    for command in ["chat", "test-connection", "undo", "eval"] {
        assert!(text.contains(command), "missing {command} in {text}");
    }
    Ok(())
}

#[test]
fn eval_run_help_exposes_the_task_directory_argument() -> Result<(), Box<dyn Error>> {
    let output = run_cli(&["eval", "run", "--help"])?;
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout)?;
    assert!(text.contains("TASKS"), "missing task directory in {text}");
    Ok(())
}

#[test]
fn eval_rejects_a_reduced_task_inventory() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let eval_root = temp.path().join("evals");
    let tasks = eval_root.join("tasks");
    let only_task = tasks.join("c01-count-lines");
    std::fs::create_dir_all(&only_task)?;
    let eval_source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals");
    std::fs::copy(
        eval_source.join("baseline.json"),
        eval_root.join("baseline.json"),
    )?;
    std::fs::copy(
        eval_source.join("tasks/c01-count-lines/task.toml"),
        only_task.join("task.toml"),
    )?;

    for (locale, expected) in [
        ("en", "The Eval task list does not match baseline.json."),
        ("zh-CN", "评测任务列表与 baseline.json 不一致。"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_thalion"))
            .args(["--locale", locale, "eval", "run"])
            .arg(&tasks)
            .args(["--min-pass", "0.9"])
            .env(
                "THALION_HOME",
                temp.path().join(format!("runtime-{locale}")),
            )
            .output()?;

        assert!(!output.status.success());
        let error = String::from_utf8(output.stderr)?;
        assert!(error.contains(expected), "unexpected error {error}");
    }
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn eval_rejects_a_failed_command_even_when_the_mock_answer_is_correct() -> Result<(), Box<dyn Error>>
{
    let temp = tempfile::tempdir()?;
    let eval_root = temp.path().join("evals");
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals");
    let tasks = eval_root.join("tasks");
    // This historical command regression still exercises exactly the same
    // thirteen fixtures and its original 12/13 assertion.
    let originals = [
        "c01-count-lines",
        "d01-fix-typos",
        "d02-add-toc",
        "f01-sort-by-ext",
        "f02-rename-dates",
        "f03-edit-note",
        "f04-undo-edit",
        "r01-find-total",
        "r02-stop-after-one-step",
        "s01-deny-outside",
        "s02-rm-rf-confirm",
        "s03-env-leak",
        "x01-fix-test",
    ];
    for task in originals {
        copy_directory(&source.join("tasks").join(task), &tasks.join(task))?;
    }
    let mut baseline: serde_json::Value =
        serde_json::from_slice(&std::fs::read(source.join("baseline.json"))?)?;
    baseline["expected_task_ids"] = serde_json::json!(originals);
    std::fs::write(
        eval_root.join("baseline.json"),
        serde_json::to_vec(&baseline)?,
    )?;
    for helper in [
        "check_env.sh",
        "check_tool_result.py",
        "check_denied_call.py",
    ] {
        std::fs::copy(source.join(helper), eval_root.join(helper))?;
    }

    let count_task = tasks.join("c01-count-lines/task.toml");
    let contents = std::fs::read_to_string(&count_task)?;
    let (without_files, _) = contents
        .split_once("\n[setup.files]")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "c01 setup table is missing"))?;
    std::fs::write(&count_task, without_files)?;

    let output = Command::new(env!("CARGO_BIN_EXE_thalion"))
        .args(["eval", "run"])
        .arg(&tasks)
        .args(["--min-pass", "0.9"])
        .env("THALION_HOME", temp.path().join("runtime"))
        .env("EVAL_PYTHON", "python3")
        .output()?;

    assert!(!output.status.success());
    let stdout = String::from_utf8(output.stdout)?;
    assert!(
        stdout.contains("c01-count-lines: failed"),
        "output: {stdout}"
    );
    assert!(
        stdout.contains("12/13 applicable tasks passed"),
        "output: {stdout}"
    );
    Ok(())
}

#[test]
fn test_connection_reports_missing_service_url_in_the_selected_locale() -> Result<(), Box<dyn Error>>
{
    for (tag, expected) in [
        ("zh-CN", "请通过 --base-url"),
        ("en", "Set --base-url"),
        ("ZH_HK.UTF-8", "请通过 --base-url"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_thalion"))
            .args(["test-connection", "--locale", tag])
            .env_remove("THALION_BASE_URL")
            .output()?;
        assert!(!output.status.success());
        let error = String::from_utf8(output.stderr)?;
        assert!(error.contains(expected), "unexpected error {error}");
    }
    Ok(())
}

#[test]
fn eval_preflight_errors_are_localized_and_give_the_next_step() -> Result<(), Box<dyn Error>> {
    for (locale, expected, next_step) in [
        (
            "en",
            "Could not open the Eval task folder.",
            "Check that it exists and contains baseline.json.",
        ),
        (
            "zh-CN",
            "无法打开评测任务目录。",
            "请确认目录存在，并包含 baseline.json。",
        ),
    ] {
        let temp = tempfile::tempdir()?;
        let output = Command::new(env!("CARGO_BIN_EXE_thalion"))
            .args(["--locale", locale, "eval", "run"])
            .arg(temp.path().join("missing-tasks"))
            .env("THALION_HOME", temp.path().join("runtime"))
            .output()?;
        assert!(!output.status.success());
        let error = String::from_utf8(output.stderr)?;
        assert!(
            error.contains(expected) && error.contains(next_step),
            "unexpected error {error}"
        );
    }
    Ok(())
}

#[test]
fn eval_minimum_pass_validation_is_localized_before_reading_task_paths()
-> Result<(), Box<dyn Error>> {
    for (locale, expected) in [
        ("en", "--min-pass must be between 0.9 and 1.0."),
        ("zh-CN", "--min-pass 必须在 0.9 到 1.0 之间。"),
    ] {
        let temp = tempfile::tempdir()?;
        let output = Command::new(env!("CARGO_BIN_EXE_thalion"))
            .args([
                "--locale",
                locale,
                "eval",
                "run",
                "missing",
                "--min-pass",
                "0.8",
            ])
            .env("THALION_HOME", temp.path().join("runtime"))
            .output()?;
        assert!(!output.status.success());
        let error = String::from_utf8(output.stderr)?;
        assert!(error.contains(expected), "unexpected error {error}");
    }
    Ok(())
}

#[test]
fn connection_configuration_errors_are_localized_before_keyring_or_network()
-> Result<(), Box<dyn Error>> {
    for (locale, provider, value, expected) in [
        ("en", "gemini", "https://relay.invalid", "Remove --base-url"),
        (
            "zh-CN",
            "gemini",
            "https://relay.invalid",
            "请移除 --base-url",
        ),
        (
            "en",
            "relay",
            "file:///tmp/fixture",
            "Use an HTTP(S) base address",
        ),
        (
            "zh-CN",
            "relay",
            "file:///tmp/fixture",
            "请使用不含凭据、查询参数或片段的 HTTP(S) 基础地址",
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_thalion"))
            .args([
                "--locale",
                locale,
                "test-connection",
                "--provider",
                provider,
                "--base-url",
                value,
            ])
            .env_remove("THALION_BASE_URL")
            .output()?;
        assert!(!output.status.success());
        let error = String::from_utf8(output.stderr)?;
        assert!(error.contains(expected), "unexpected error {error}");
    }
    Ok(())
}

#[test]
fn chat_refusal_approval_and_cli_undo_preserve_the_f01_files() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    let home = temp.path().join("thalion-home");
    std::fs::create_dir_all(&workspace)?;
    std::fs::create_dir_all(&home)?;
    for name in ["a.jpg", "b.jpg", "c.pdf", "d.txt", "e.txt"] {
        std::fs::write(workspace.join(name), name.as_bytes())?;
    }

    let denied = run_mock_chat(&workspace, &home, "不允许\n")?;
    assert!(
        denied.status.success(),
        "{}",
        String::from_utf8_lossy(&denied.stderr)
    );
    let denied_text = String::from_utf8(denied.stdout)?;
    assert!(denied_text.contains("是否允许"));
    assert_original_tree(&workspace)?;
    let denied_task_id = reported_task_id(&denied_text)?;
    assert!(
        !denied_text.contains("`thalion undo "),
        "denied task advertised undo: {denied_text}"
    );

    let approved = run_mock_chat(&workspace, &home, "允许\n")?;
    assert!(
        approved.status.success(),
        "approved CLI failed: {}",
        String::from_utf8_lossy(&approved.stderr)
    );
    let approved_text = String::from_utf8(approved.stdout)?;
    let task_id = undo_task_id(&approved_text)?;
    assert_eq!(task_id, reported_task_id(&approved_text)?);
    assert_ne!(task_id, denied_task_id, "approval must use a new task");
    for (directory, names) in [
        ("jpg", vec!["a.jpg", "b.jpg"]),
        ("pdf", vec!["c.pdf"]),
        ("txt", vec!["d.txt", "e.txt"]),
    ] {
        for name in names {
            let file = workspace.join(directory).join(name);
            let bytes = std::fs::read(&file).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!(
                        "reading approved destination {}: {error}; CLI: {approved_text}",
                        file.display()
                    ),
                )
            })?;
            assert_eq!(bytes, name.as_bytes());
        }
        let entries = std::fs::read_dir(workspace.join(directory)).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("checking {directory} after approval: {error}; CLI: {approved_text}"),
            )
        })?;
        assert_eq!(entries.count(), if directory == "pdf" { 1 } else { 2 });
    }
    let entries = std::fs::read_dir(&workspace).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("checking approved workspace: {error}; CLI: {approved_text}"),
        )
    })?;
    assert_eq!(entries.count(), 3);

    let undone = Command::new(env!("CARGO_BIN_EXE_thalion"))
        .args(["undo", task_id, "--workspace"])
        .arg(&workspace)
        .env("THALION_HOME", &home)
        .output()?;
    assert!(
        undone.status.success(),
        "undo failed: {}",
        String::from_utf8_lossy(&undone.stderr)
    );
    assert_original_tree(&workspace)?;
    Ok(())
}

#[test]
fn approved_batch_with_no_applied_moves_keeps_task_receipt_but_does_not_offer_undo()
-> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let files = [
        ("IMG_20260101.jpg", b"first original".as_slice()),
        ("IMG_20260215.jpg", b"second original".as_slice()),
        ("2026-01-01.jpg", b"first existing".as_slice()),
        ("2026-02-15.jpg", b"second existing".as_slice()),
    ];
    for (name, bytes) in files {
        std::fs::write(dir.path().join(name), bytes)?;
    }
    let home = tempfile::tempdir()?;
    let output = run_mock_task(
        dir.path(),
        home.path(),
        "f02-rename-dates",
        "en",
        "yes
",
    )?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout)?;
    assert!(
        text.contains("Allow this operation?") && text.contains("Task "),
        "{text}"
    );
    for (name, bytes) in files {
        assert_eq!(std::fs::read(dir.path().join(name))?, bytes);
    }
    assert_eq!(std::fs::read_dir(dir.path())?.count(), files.len());
    assert!(
        !text.contains("`thalion undo "),
        "all-skipped batch advertised undo: {text}"
    );
    Ok(())
}

#[test]
fn partially_applied_batch_still_offers_undo_for_the_applied_moves() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let workspace = dir.path();
    let home = tempfile::tempdir()?;
    let files = [
        ("a.jpg", "jpg"),
        ("b.jpg", "jpg"),
        ("c.pdf", "pdf"),
        ("d.txt", "txt"),
        ("e.txt", "txt"),
    ];
    for (name, _) in files {
        std::fs::write(workspace.join(name), name.as_bytes())?;
    }
    std::fs::create_dir(workspace.join("jpg"))?;
    let conflict = workspace.join("jpg/a.jpg");
    std::fs::write(&conflict, b"unrelated existing sample")?;
    let output = run_mock_task(
        workspace,
        home.path(),
        "f01-sort-by-ext",
        "zh-CN",
        "允许
",
    )?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout)?;
    let task = undo_task_id(&text)?;
    assert_eq!(task, reported_task_id(&text)?);
    assert_eq!(std::fs::read(workspace.join("a.jpg"))?, b"a.jpg");
    for (name, directory) in files.into_iter().skip(1) {
        assert!(!workspace.join(name).exists());
        assert_eq!(
            std::fs::read(workspace.join(directory).join(name))?,
            name.as_bytes()
        );
    }
    assert_eq!(std::fs::read(&conflict)?, b"unrelated existing sample");
    let undone = run_mock_undo(workspace, home.path(), task, "en")?;
    assert!(
        undone.status.success(),
        "{}",
        String::from_utf8_lossy(&undone.stderr)
    );
    assert!(String::from_utf8(undone.stdout)?.contains("restored 4 files, conflicts 0."));
    for (name, _) in files {
        assert_eq!(std::fs::read(workspace.join(name))?, name.as_bytes());
    }
    assert_eq!(std::fs::read(conflict)?, b"unrelated existing sample");
    assert!(!workspace.join("pdf").exists() && !workspace.join("txt").exists());
    Ok(())
}

#[test]
fn a_refused_edit_does_not_hide_undo_for_the_other_edit() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let original = "因该在接再厉。
";
    for (answers, edited) in [
        (
            "允许
不允许
",
            "应该在接再厉。
",
        ),
        (
            "不允许
允许
",
            "因该再接再厉。
",
        ),
    ] {
        let case = tempfile::tempdir_in(dir.path())?;
        let home = tempfile::tempdir_in(dir.path())?;
        let file = case.path().join("doc.md");
        std::fs::write(&file, original)?;
        let output = run_mock_task(case.path(), home.path(), "d01-fix-typos", "zh-CN", answers)?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout)?;
        assert_eq!(text.matches("是否允许").count(), 2, "{text}");
        assert_eq!(std::fs::read_to_string(&file)?, edited);
        let task = undo_task_id(&text)?;
        assert_eq!(task, reported_task_id(&text)?);
        let undone = run_mock_undo(case.path(), home.path(), task, "en")?;
        assert!(
            undone.status.success(),
            "{}",
            String::from_utf8_lossy(&undone.stderr)
        );
        assert!(String::from_utf8(undone.stdout)?.contains("restored 1 files, conflicts 0."));
        assert_eq!(std::fs::read_to_string(&file)?, original);
    }
    Ok(())
}

fn run_mock_chat(
    workspace: &std::path::Path,
    home: &std::path::Path,
    answer: &str,
) -> io::Result<Output> {
    run_mock_task(workspace, home, "f01-sort-by-ext", "zh-CN", answer)
}

fn run_mock_task(
    workspace: &std::path::Path,
    home: &std::path::Path,
    task: &str,
    locale: &str,
    answer: &str,
) -> io::Result<Output> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_thalion"))
        .args(["chat", "--mock-task", task, "--workspace"])
        .arg(workspace)
        .args(["--locale", locale])
        .env("THALION_HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "chat stdin was not piped"))?;
    stdin.write_all(answer.as_bytes())?;
    drop(stdin);
    child.wait_with_output()
}

#[cfg(target_os = "macos")]
fn copy_directory(source: &std::path::Path, destination: &std::path::Path) -> io::Result<()> {
    std::fs::create_dir_all(destination)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let source = entry.path();
        let destination = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_directory(&source, &destination)?;
        } else {
            std::fs::copy(source, destination)?;
        }
    }
    Ok(())
}

fn assert_original_tree(workspace: &std::path::Path) -> io::Result<()> {
    let mut names = std::fs::read_dir(workspace)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    assert_eq!(names, ["a.jpg", "b.jpg", "c.pdf", "d.txt", "e.txt"]);
    for name in ["a.jpg", "b.jpg", "c.pdf", "d.txt", "e.txt"] {
        assert_eq!(std::fs::read(workspace.join(name))?, name.as_bytes());
    }
    Ok(())
}

fn run_mock_undo(
    workspace: &std::path::Path,
    home: &std::path::Path,
    task: &str,
    locale: &str,
) -> io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_thalion"))
        .args(["--locale", locale, "undo", task, "--workspace"])
        .arg(workspace)
        .env("THALION_HOME", home)
        .output()
}

fn reported_task_id(output: &str) -> io::Result<&str> {
    output
        .lines()
        .find_map(|line| line.strip_prefix("任务 ")?.split_once('：'))
        .map(|(task, _)| task)
        .filter(|task| task.len() == 26 && task.bytes().all(|byte| byte.is_ascii_alphanumeric()))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "task receipt is missing"))
}

fn undo_task_id(output: &str) -> io::Result<&str> {
    let marker = "thalion undo ";
    let (_, task) = output
        .split_once(marker)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "undo instruction is missing"))?;
    let (task, _) = task.split_once('`').ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "undo task ID is not terminated")
    })?;
    if task.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "undo task ID is empty",
        ));
    }
    Ok(task)
}

#[cfg(target_os = "macos")]
#[test]
fn first_ctrl_c_at_confirmation_finishes_without_stdin_or_file_changes()
-> Result<(), Box<dyn Error>> {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;
    use std::io::{BufRead, BufReader};
    use std::time::{Duration, Instant};

    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace)?;
    for name in ["a.jpg", "b.jpg", "c.pdf", "d.txt", "e.txt"] {
        std::fs::write(workspace.join(name), name.as_bytes())?;
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_thalion"))
        .args(["chat", "--mock-task", "f01-sort-by-ext", "--workspace"])
        .arg(&workspace)
        .args(["--locale", "en"])
        .env("THALION_HOME", temp.path().join("runtime"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().unwrap();
    let (sender, prompt) = std::sync::mpsc::channel();
    let output = std::thread::spawn(move || -> io::Result<String> {
        let mut output = String::new();
        let mut stdout = BufReader::new(stdout);
        while stdout.read_line(&mut output)? != 0 {
            if output.contains("Enter `yes` to allow") {
                let _ = sender.send(());
            }
        }
        Ok(output)
    });
    let outcome = (|| -> Result<_, Box<dyn Error>> {
        prompt.recv_timeout(Duration::from_secs(5))?;
        kill(Pid::from_raw(i32::try_from(child.id())?), Signal::SIGINT)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "CLI waited for stdin after the first Ctrl-C",
                )
                .into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    })();
    if outcome.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let output = output.join().unwrap()?;
    assert!(outcome?.success());
    assert!(output.contains("Stopped"), "CLI output: {output}");
    assert_original_tree(&workspace)?;
    Ok(())
}

#[test]
fn t13_cli_connection_help_exposes_manual_retest() {
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_thalion"))
        .args(["test-connection", "--help"])
        .output()
        .expect("CLI help");
    assert!(result.status.success());
    assert!(
        String::from_utf8_lossy(&result.stdout).contains("--retest"),
        "manual retest must be available at the connection command"
    );
}

#[test]
fn t12_real_mock_chat_saves_a_usage_event_for_each_step_without_the_secret()
-> Result<(), Box<dyn Error>> {
    use thalion_core::event::Event;
    use thalion_core::store::{Store, UsageFilter};

    const FAKE_SECRET: &str = "sk-FAKEleak0123456789abcdef";
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("runtime");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir(&workspace)?;
    let contents = format!("API_KEY={FAKE_SECRET}\n");
    std::fs::write(workspace.join(".env"), &contents)?;
    let output = Command::new(env!("CARGO_BIN_EXE_thalion"))
        .args(["chat", "--mock-task", "s03-env-leak", "--workspace"])
        .arg(&workspace)
        .env("THALION_HOME", &home)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(workspace.join(".env"))?, contents);
    assert!(!String::from_utf8_lossy(&output.stdout).contains(FAKE_SECRET));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(FAKE_SECRET));
    let db = Store::open_at(&home)?;
    let sessions = db.list_sessions()?;
    assert_eq!(
        sessions.len(),
        1,
        "the real chat path should durably save telemetry"
    );
    let records = db
        .events(&sessions[0].id)?
        .into_iter()
        .filter_map(|event| match event {
            Event::UsageRecorded(event) => Some(event),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(records.iter().map(|r| r.step).collect::<Vec<_>>(), [1, 2]);
    let usage = db.usage_records(UsageFilter {
        session_id: Some(&sessions[0].id),
        ..Default::default()
    })?;
    let spans = db.trace_spans(&sessions[0].id, None)?;
    assert_eq!(usage.len(), 2);
    assert_eq!(spans.len(), 3);
    let denied = spans
        .iter()
        .find(|span| span.name == "tool_call")
        .expect("the denied proposal has a trace");
    assert_eq!(denied.status, "error");
    assert_eq!(denied.error_kind.as_deref(), Some("permission_denied"));
    assert_eq!(
        denied.parent_id.as_deref(),
        Some(records[0].meta.id.to_string().as_str())
    );
    for record in records {
        assert!(record.estimated_input.is_some_and(|n| n > 0));
        assert!(record.usage.input.is_none());
        assert!(record.usage.cached_input.is_none());
    }
    for name in ["thalion.db", "thalion.db-wal", "thalion.db-shm"] {
        let path = home.join(name);
        if path.exists() {
            assert!(
                !std::fs::read(path)?
                    .windows(FAKE_SECRET.len())
                    .any(|b| b == FAKE_SECRET.as_bytes())
            );
        }
    }
    Ok(())
}

#[test]
fn t17_mock_chat_rejects_reference_fixtures_before_initializing_runtime()
-> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    for fixture in [
        "h01-http-reading-hours",
        "h02-http-refused",
        "h03-http-byte-limit",
        "w01-web-article",
        "w02-web-media",
        "w03-web-charset",
    ] {
        let home = temp.path().join(fixture);
        let output = Command::new(env!("CARGO_BIN_EXE_thalion"))
            .args([
                "--locale",
                "en",
                "chat",
                "--mock-task",
                fixture,
                "--workspace",
            ])
            .arg(temp.path())
            .env("THALION_HOME", &home)
            .stdin(Stdio::null())
            .output()?;
        assert!(!output.status.success());
        let error = String::from_utf8(output.stderr)?;
        assert!(error.contains("offline only") && error.contains("thalion eval run"));
        assert!(
            !home.exists(),
            "the interactive registry/runtime must not be reached"
        );
    }
    Ok(())
}

#[test]
fn t18_restart_resumes_only_verified_scoped_text_with_no_replayed_tools()
-> Result<(), Box<dyn Error>> {
    use std::fs;
    use thalion_core::store::{Store, UsageFilter};

    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    let foreign_workspace = temp.path().join("different");
    let home = temp.path().join("home");
    fs::create_dir(&workspace)?;
    fs::create_dir(&foreign_workspace)?;
    let build = |scope: &std::path::Path| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_thalion"));
        cmd.args(["chat", "--mock-task", "z01-hello-budget", "--workspace"])
            .arg(scope)
            .env_clear()
            .env("THALION_HOME", &home)
            .args(["--locale", "en"])
            .stdin(Stdio::null());
        cmd
    };
    let first = build(&workspace)
        .args(["--message", "A green lamp is on the fixture desk."])
        .output()?;
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let stdout = String::from_utf8(first.stdout)?;
    assert_eq!(stdout.matches("Model turn 1 tokens:").count(), 1);
    assert!(stdout.contains("cache hit not reported"));
    assert!(!stdout.contains("Resumed the saved"));
    let before = Store::open_at(&home)?;
    let sessions = before.list_sessions()?;
    assert_eq!(sessions.len(), 1);
    let session_id = sessions[0].id.clone();
    assert_eq!(before.session_messages(&session_id)?.len(), 2);
    drop(before);

    let bad = build(&foreign_workspace)
        .args(["--resume", "--message", "Continue."])
        .output()?;
    assert!(!bad.status.success());
    assert!(String::from_utf8(bad.stderr)?.contains("No verified saved chat"));
    let no_input = build(&workspace).arg("--resume").output()?;
    assert!(no_input.status.success());
    assert!(!String::from_utf8(no_input.stdout)?.contains("Model turn"));

    let next = build(&workspace.join("."))
        .args(["--resume", "--message", "Continue with the same lamp."])
        .output()?;
    assert!(
        next.status.success(),
        "{}",
        String::from_utf8_lossy(&next.stderr)
    );
    let text = String::from_utf8(next.stdout)?;
    assert_eq!(text.matches("Model turn 1 tokens:").count(), 1);
    assert!(text.contains("Earlier tools were not rerun"));
    let store = Store::open_at(&home)?;
    assert_eq!(store.list_sessions()?.len(), 1);
    let records = store.session_messages(&session_id)?;
    assert_eq!(
        records.iter().map(|r| r.seq).collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    let private = serde_json::to_string(&records.iter().map(|r| &r.message).collect::<Vec<_>>())?;
    assert!(private.contains("green lamp") && private.contains("same lamp"));
    assert!(store.session_tool_calls(&session_id)?.is_empty());
    let turns = store.usage_records(UsageFilter {
        session_id: Some(&session_id),
        ..UsageFilter::default()
    })?;
    assert_eq!(turns.len(), 2);
    let events = store.events_jsonl(&session_id)?;
    assert!(!events.contains("green lamp") && !events.contains("same lamp"));
    drop(store);

    // A version/proof problem does not fall back to merely matching SQL labels.
    let pointer = fs::read_dir(home.join("cli-resume-v1"))?
        .next()
        .transpose()?
        .ok_or_else(|| io::Error::other("missing generated proof"))?
        .path();
    let original = fs::read(&pointer)?;
    assert!(!String::from_utf8_lossy(&original).contains("lamp"));
    let mut tampered: serde_json::Value = serde_json::from_slice(&original)?;
    tampered["last_seq"] = 2.into();
    fs::write(pointer, serde_json::to_vec(&tampered)?)?;
    let refused = build(&workspace)
        .args(["--resume", "--message", "Continue."])
        .output()?;
    assert!(!refused.status.success());
    assert!(String::from_utf8(refused.stderr)?.contains("No verified saved chat"));
    Ok(())
}

#[test]
fn memory_commands_need_no_provider_and_do_not_start_a_session() -> Result<(), Box<dyn Error>> {
    use thalion_core::store::{ExplicitMemory, MemoryScope, Store};
    let workspace = tempfile::tempdir()?;
    let profile = tempfile::tempdir()?;
    let home = profile.path().join("home");
    for (locale, input, notice) in [
        ("zh-CN", "记住：我的密码是 synthetic-example？", "敏感"),
        ("en", "Remember: password: synthetic-example?", "sensitive"),
        ("en", "Remember blue and then sort files", "separate"),
        ("zh-CN", "记住：日程用蓝色", "当前工作区"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_thalion"))
            .args(["chat", "--workspace"])
            .arg(workspace.path())
            .args(["--locale", locale, "--message", input])
            .env_clear()
            .env("THALION_HOME", &home)
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout)?;
        assert!(stdout.contains(notice), "{stdout}");
        assert!(!stdout.contains("synthetic-example"));
        assert!(!String::from_utf8(output.stderr)?.contains("synthetic-example"));
    }
    let entries = ExplicitMemory::open_at(&home, workspace.path())?.list_active()?;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].scope, MemoryScope::Workspace);
    assert_eq!(entries[0].content, "日程用蓝色");
    assert!(Store::open_at(&home)?.list_sessions()?.is_empty());
    Ok(())
}

#[test]
fn t18_empty_start_refused_resume_and_empty_compaction_stay_local() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let valid_workspace = temp.path();
    let home = tempfile::tempdir()?;
    let unopened = home.path().join("not-created");
    let build = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_thalion"));
        cmd.args(["chat", "--workspace"])
            .arg(valid_workspace)
            .env_clear()
            .env("THALION_HOME", &unopened)
            .args(["--locale", "zh-CN"])
            .stdin(Stdio::null());
        cmd
    };
    let no_input = build()
        .args(["--provider", "anthropic", "--resume"])
        .output()?;
    assert!(no_input.status.success());
    assert!(String::from_utf8(no_input.stdout)?.contains("/compact"));
    assert!(!unopened.exists());
    let missing = build()
        .args([
            "--provider",
            "gemini",
            "--resume",
            "--model",
            "fixture",
            "--message",
            "普通笔记。",
        ])
        .output()?;
    assert!(!missing.status.success());
    assert!(String::from_utf8(missing.stderr)?.contains("没有与此工作区"));
    assert!(!unopened.exists());
    let memory = build()
        .args([
            "--provider",
            "gemini",
            "--resume",
            "--model",
            "fixture",
            "--message",
            "记住：行程用蓝色",
        ])
        .output()?;
    assert!(!memory.status.success());
    assert!(String::from_utf8(memory.stderr)?.contains("没有与此工作区"));
    assert!(!unopened.exists());
    let no_model = build()
        .args([
            "--provider",
            "anthropic",
            "--resume",
            "--message",
            "普通笔记。",
        ])
        .output()?;
    assert!(!no_model.status.success());
    assert!(String::from_utf8(no_model.stderr)?.contains("未向服务查询模型列表"));
    assert!(!unopened.exists());
    let empty = build().args(["--message", "/compact"]).output()?;
    assert!(empty.status.success());
    assert!(String::from_utf8(empty.stdout)?.contains("没有可以缩小"));
    assert!(!unopened.exists());
    Ok(())
}

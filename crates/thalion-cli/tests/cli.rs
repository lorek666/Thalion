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
fn test_connection_reports_missing_service_url_in_the_selected_locale() -> Result<(), Box<dyn Error>>
{
    let output = run_cli(&["test-connection", "--locale", "zh-CN"])?;
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr)?;
    assert!(
        error.contains("请通过 --base-url"),
        "unexpected error {error}"
    );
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
    let denied_task_id = undo_task_id(&denied_text)?.to_owned();
    assert_original_tree(&workspace)?;

    let approved = run_mock_chat(&workspace, &home, "允许\n")?;
    assert!(approved.status.success());
    let approved_text = String::from_utf8(approved.stdout)?;
    let task_id = undo_task_id(&approved_text)?;
    assert_ne!(task_id, denied_task_id, "approval must use a new task");
    for (directory, names) in [
        ("jpg", vec!["a.jpg", "b.jpg"]),
        ("pdf", vec!["c.pdf"]),
        ("txt", vec!["d.txt", "e.txt"]),
    ] {
        for name in names {
            let file = workspace.join(directory).join(name);
            assert_eq!(std::fs::read(&file)?, name.as_bytes());
        }
        assert_eq!(
            std::fs::read_dir(workspace.join(directory))?.count(),
            if directory == "pdf" { 1 } else { 2 }
        );
    }
    assert_eq!(std::fs::read_dir(&workspace)?.count(), 3);

    let undone = Command::new(env!("CARGO_BIN_EXE_thalion"))
        .args(["undo", task_id, "--workspace"])
        .arg(&workspace)
        .env("THALION_HOME", &home)
        .output()?;
    assert!(undone.status.success());
    assert_original_tree(&workspace)?;
    Ok(())
}

fn run_mock_chat(
    workspace: &std::path::Path,
    home: &std::path::Path,
    answer: &str,
) -> io::Result<Output> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_thalion"))
        .args(["chat", "--mock-task", "f01-sort-by-ext", "--workspace"])
        .arg(workspace)
        .args(["--locale", "zh-CN"])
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

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};

use thalion_core::agent::CtrlC;

use super::*;

const CHILD_MODE: &str = "THALION_TEST_CTRL_C_CHILD";

struct IsolatedChild(Child);

impl Drop for IsolatedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn real_ctrl_c_cancels_pending_request_and_second_signal_exits() {
    let mut child = IsolatedChild(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::agent::signal::signal_child",
                "--nocapture",
            ])
            .env(CHILD_MODE, "1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let output = child.0.stdout.take().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            if send.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let wait_for = |marker: &str| {
        loop {
            let line = receive.recv_timeout(Duration::from_secs(8)).unwrap();
            if line.contains(marker) {
                break;
            }
        }
    };
    let interrupt = |pid: u32| {
        assert!(
            Command::new("/bin/kill")
                .args(["-s", "INT", &pid.to_string()])
                .status()
                .unwrap()
                .success()
        );
    };
    wait_for("CHILD_REQUEST_PENDING");
    interrupt(child.0.id());
    wait_for("CHILD_RECORDED_CANCELLED");
    interrupt(child.0.id());
    assert_eq!(child.0.wait().unwrap().code(), Some(130));
    reader.join().unwrap();
}

#[tokio::test]
async fn signal_child() {
    if std::env::var_os(CHILD_MODE).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    let _signals = CtrlC::install(ctx.cancel.clone()).unwrap();
    let provider = MockProvider::new([Reply::PendingRequest]);
    let registry = registry();
    let permission = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permission,
        &Answer(UserAnswer::Refused),
    );
    let mut input = request();
    input.limits.max_duration = Duration::from_secs(10);
    let mut history = SessionHistory::default();
    let (finish, ()) = tokio::join!(biased;
        agent.run_task(&mut history, input, &ctx, |_| {}),
        async {
            assert_eq!(provider.requests().len(), 1);
            writeln!(std::io::stdout(), "CHILD_REQUEST_PENDING").unwrap();
        }
    );
    assert_eq!(finish.outcome, TaskOutcome::Cancelled);
    assert_eq!(provider.requests().len(), 1);
    assert!(
        matches!(history.events().last(), Some(Event::TaskFinished(event)) if event.outcome == TaskOutcome::Cancelled)
    );
    writeln!(std::io::stdout(), "CHILD_RECORDED_CANCELLED").unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    std::process::exit(1);
}

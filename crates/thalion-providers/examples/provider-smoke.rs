use std::io::{Write, stdout};
use std::process::ExitCode;
use std::time::Duration;

use serde_json::json;
use thalion_providers::manual_smoke::{Failure, run_job};

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let result = tokio::time::timeout(Duration::from_secs(90), run_job())
        .await
        .unwrap_or(Err(Failure::Deadline));
    let (receipt, status) = match result {
        Ok(checks) => (
            json!({"status":"passed","checks":checks}),
            ExitCode::SUCCESS,
        ),
        Err(error) => (json!({"status":"failed","error":error}), ExitCode::FAILURE),
    };
    if writeln!(stdout().lock(), "{receipt}").is_err() {
        return ExitCode::FAILURE;
    }
    status
}

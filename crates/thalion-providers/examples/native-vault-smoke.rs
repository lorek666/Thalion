use std::io::{Write, stdout};
use std::process::Command;

use thalion_core::tool::sha256_hex;
use thalion_providers::desktop::native_smoke::run_phase;

fn main() -> Result<(), &'static str> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if let [phase, account] = args.as_slice() {
        return run_phase(phase, account);
    }
    if !args.is_empty() {
        return Err("unexpected probe arguments");
    }
    let directory = tempfile::tempdir().map_err(|_| "test directory unavailable")?;
    let account = sha256_hex(directory.path().as_os_str().as_encoded_bytes());
    let binary = std::env::current_exe().map_err(|_| "probe executable unavailable")?;
    let child = |phase: &str| {
        Command::new(&binary)
            .args([phase, &account])
            .status()
            .is_ok_and(|status| status.success())
            .then_some(())
            .ok_or("native vault probe failed")
    };
    child("write")?;
    let read = child("read");
    child("clear")?;
    child("absent")?;
    read?;
    writeln!(
        stdout().lock(),
        "Native vault: write, reopen, isolated destination and removal verified."
    )
    .map_err(|_| "could not write probe result")
}

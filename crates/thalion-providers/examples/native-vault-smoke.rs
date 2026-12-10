use std::io::{Write, stdout};
use std::process::Command;

use thalion_core::tool::sha256_hex;
use thalion_providers::desktop::native_smoke::{run_phase, run_selection_phase};

fn main() -> Result<(), &'static str> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if let [phase, home] = args.as_slice()
        && phase.ends_with("-selection")
    {
        return run_selection_phase(phase, std::path::Path::new(home));
    }
    if let [phase, account] = args.as_slice() {
        return run_phase(phase, account);
    }
    if !args.is_empty() {
        return Err("unexpected probe arguments");
    }
    let directory = tempfile::Builder::new()
        .prefix("thalion-vault-smoke-")
        .tempdir()
        .map_err(|_| "test directory unavailable")?;
    let account = sha256_hex(directory.path().as_os_str().as_encoded_bytes());
    let binary = std::env::current_exe().map_err(|_| "probe executable unavailable")?;
    let child = |phase: &str| {
        let argument = if phase.ends_with("-selection") {
            directory.path().as_os_str()
        } else {
            std::ffi::OsStr::new(&account)
        };
        Command::new(&binary)
            .arg(phase)
            .arg(argument)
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
    child("save-selection")?;
    let reopened = child("reopen-selection");
    child("clear-selection")?;
    child("missing-selection")?;
    reopened?;
    writeln!(
        stdout().lock(),
        "Native selection: published, reopened, isolated and cleaned across processes."
    )
    .map_err(|_| "could not write probe result")?;
    writeln!(
        stdout().lock(),
        "Native vault: write, reopen, isolated destination and removal verified."
    )
    .map_err(|_| "could not write probe result")
}

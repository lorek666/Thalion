use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use tauri::WebviewWindow;
use thalion_tools::SelectedWorkspace;

#[path = "organizer_vault.rs"]
mod vault;

const FILES: [&str; 5] = ["a.jpg", "b.jpg", "c.pdf", "d.txt", "e.txt"];

pub(super) fn setup(root: &Path) -> std::io::Result<(tauri::Builder<tauri::Wry>, PathBuf)> {
    keyring::set_default_credential_builder(Box::new(vault::ProbeVault::default()));
    let profile = root.join("profile");
    let folder = root.join("materials");
    fs::create_dir(&profile)?;
    fs::create_dir(&folder)?;
    for (index, file) in FILES.iter().enumerate() {
        fs::write(folder.join(file), [0, 255, index as u8])?;
    }
    let selected = SelectedWorkspace::select(&profile, &folder)?;
    Ok((
        thalion_desktop::organizer_probe_builder(profile, selected),
        folder,
    ))
}

fn matches_files(root: &Path, moved: bool) -> std::io::Result<bool> {
    if root.read_dir()?.collect::<Result<Vec<_>, _>>()?.len() != if moved { 3 } else { 5 } {
        return Ok(false);
    }
    if moved {
        for (name, count) in [("jpg", 2), ("pdf", 1), ("txt", 2)] {
            let directory = root.join(name);
            if !fs::symlink_metadata(&directory)?.is_dir()
                || directory.read_dir()?.collect::<Result<Vec<_>, _>>()?.len() != count
            {
                return Ok(false);
            }
        }
    }
    for (index, file) in FILES.iter().enumerate() {
        let directory = if moved {
            root.join(
                Path::new(file)
                    .extension()
                    .ok_or(std::io::ErrorKind::InvalidData)?,
            )
        } else {
            root.to_owned()
        };
        let path = directory.join(file);
        if !fs::symlink_metadata(&path)?.is_file() || fs::read(path)? != [0, 255, index as u8] {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn run(window: &WebviewWindow, phase: &str, folder: &Path) -> Result<(), String> {
    let port = std::env::var("THALION_SMOKE_PORT")
        .ok()
        .and_then(|raw| raw.parse::<u16>().ok())
        .filter(|value| *value != 0)
        .ok_or("organizer-port")?;
    let script = include_str!("native_organizer.js");
    if super::evaluate(
        window,
        &format!("{script}\nvoid runOrganizer({port}, '{phase}'); true"),
    )
    .as_deref()
        != Some("true")
    {
        return Err("organizer-launch".into());
    }
    let mut checks = [
        "before-refuse",
        "refused",
        "before-approve",
        "moved",
        "restored",
        "stopped",
    ]
    .into_iter()
    .peekable();
    let mut previous = None;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(75) {
        let value =
            super::evaluate(window, "window.organizerStatus || 'waiting'").unwrap_or_default();
        let status = value.trim_matches('"');
        match status {
            "passed" if checks.peek().is_none() || phase == "organizer-advice" => {
                return if matches_files(folder, false).unwrap_or(false) {
                    Ok(())
                } else {
                    Err("organizer-final-files".into())
                };
            }
            "waiting" | "" => {}
            _ if previous == Some(status) => {}
            _ if checks.peek().copied() == Some(status) => {
                let name = checks.next().ok_or("organizer-receipt")?;
                if !matches_files(folder, name == "moved").unwrap_or(false) {
                    return Err(format!("files-{name}"));
                }
                if super::evaluate(window, &format!("window.organizerAck = '{name}'; true"))
                    .as_deref()
                    != Some("true")
                {
                    return Err("organizer-ack".into());
                }
                previous = Some(name);
            }
            other
                if other.starts_with("organizer-")
                    && other.len() < 48
                    && other
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte == b'-') =>
            {
                return Err(other.into());
            }
            _ => return Err("organizer-receipt".into()),
        }
        thread::sleep(Duration::from_millis(40));
    }
    Err("organizer-timeout".into())
}

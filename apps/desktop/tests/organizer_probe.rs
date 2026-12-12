use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use tauri::WebviewWindow;
use thalion_tools::SelectedWorkspace;

#[path = "organizer_vault.rs"]
mod vault;

const FILES: [&str; 5] = ["a.jpg", "b.jpg", "c.pdf", "d.txt", "e.txt"];
const NEW_PDF: &[u8] = b"a new local file saved after the move";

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

fn matches_partial_restore(root: &Path) -> std::io::Result<bool> {
    let pdf = root.join("pdf");
    let root_entries = root.read_dir()?.collect::<Result<Vec<_>, _>>()?;
    let pdf_entries = pdf.read_dir()?.collect::<Result<Vec<_>, _>>()?;
    let replacement = fs::read(root.join("c.pdf"))?;
    if root_entries.len() != 6 || pdf_entries.len() != 1 || replacement != NEW_PDF {
        return Ok(false);
    }
    for (index, file) in FILES.iter().enumerate() {
        let path = if *file == "c.pdf" {
            pdf.join(file)
        } else {
            root.join(file)
        };
        if !fs::symlink_metadata(&path)?.is_file() || fs::read(path)? != [0, 255, index as u8] {
            return Ok(false);
        }
    }
    Ok(true)
}

fn verify_checkpoint(folder: &Path, name: &str, partial: bool) -> std::io::Result<bool> {
    let displaced = folder.with_file_name("new-pdf.fixture");
    if matches!(name, "partial" | "blocked-again") {
        if !matches_partial_restore(folder)? {
            return Ok(false);
        }
        if name == "blocked-again" {
            if displaced.try_exists()? {
                return Ok(false);
            }
            fs::rename(folder.join("c.pdf"), displaced)?;
        }
        return Ok(true);
    }
    if !matches_files(folder, name == "moved")? {
        return Ok(false);
    }
    if partial && name == "moved" {
        let mut replacement = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(folder.join("c.pdf"))?;
        replacement.write_all(NEW_PDF)?;
        replacement.sync_all()?;
    }
    Ok(!partial
        || !matches!(name, "restored" | "stopped" | "finished")
        || fs::read(displaced)? == NEW_PDF)
}

pub(super) fn run(window: &WebviewWindow, phase: &str, folder: &Path) -> Result<(), String> {
    let project = folder.join("THALION.md");
    let reference = format!("{}outside-the-prefix", "项目".repeat(683));
    if phase == "organizer-advice" {
        fs::write(&project, &reference).map_err(|_| "organizer-notes")?;
    }
    let port = std::env::var("THALION_SMOKE_PORT")
        .ok()
        .and_then(|raw| raw.parse::<u16>().ok())
        .filter(|value| *value != 0)
        .ok_or("organizer-port")?;
    let script = concat!(
        include_str!("native_usage.js"),
        "\n",
        include_str!("native_organizer.js")
    );
    if super::evaluate(
        window,
        &format!("{script}\nvoid runOrganizer({port}, '{phase}'); true"),
    )
    .as_deref()
        != Some("true")
    {
        return Err("organizer-launch".into());
    }
    let partial = phase == "organizer-partial-undo";
    let intermediate = ["partial", "blocked-again"];
    let mut checks = ["before-refuse", "refused", "before-approve", "moved"]
        .into_iter()
        .chain(intermediate.into_iter().filter(|_| partial))
        .chain(["restored", "stopped"])
        .peekable();
    let mut previous = None;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(75) {
        let value =
            super::evaluate(window, "window.organizerStatus || 'waiting'").unwrap_or_default();
        let status = value.trim_matches('"');
        match status {
            "passed" if checks.peek().is_none() || phase == "organizer-advice" => {
                if phase == "organizer-advice" {
                    if fs::read_to_string(&project).ok().as_ref() != Some(&reference) {
                        return Err("organizer-notes-changed".into());
                    }
                    fs::remove_file(&project).map_err(|_| "organizer-notes-cleanup")?;
                }
                return if verify_checkpoint(folder, "finished", partial).unwrap_or(false) {
                    Ok(())
                } else {
                    Err("organizer-final-files".into())
                };
            }
            "waiting" | "" => {}
            _ if previous == Some(status) => {}
            _ if checks.peek().copied() == Some(status) => {
                let name = checks.next().ok_or("organizer-receipt")?;
                if !verify_checkpoint(folder, name, partial).unwrap_or(false) {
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

use std::io::{Write, stderr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use tauri::{Manager, WebviewWindow, WebviewWindowBuilder};

#[path = "../../tests/organizer_probe.rs"]
mod organizer_probe;

const INSTALL: &str = r#"
window.languageRouteTest = (() => {
  const get = id => document.getElementById(id);
  let locale, radio, before, restored;
  const headings = new Set();
  const snapshot = () => ({
    lang: document.documentElement.lang,
    selected: document.querySelector('input:checked')?.value,
    heading: get('title')?.textContent, title: document.title,
    label: get(radio)?.labels?.[0]?.textContent
  });
  return {
    select(next) {
      locale = next;
      radio = locale === 'en' ? 'option-en' : 'option-zh';
      get(radio).click();
      return true;
    },
    ready() {
      const value = snapshot();
      return get('continue')?.disabled === false && value.lang === locale && value.selected === locale;
    },
    next() {
      before = snapshot();
      headings.add(before.heading);
      get('continue').click();
      return true;
    },
    done() {
      return !!get('done-title') && document.activeElement === get('done-title')
        && document.documentElement.lang === locale && document.title === before.title;
    },
    modelReady() {
      const service = get('model-service');
      return service?.value === 'relay' && service.options.length === 4
        && get('model-key')?.type === 'password' && get('model-key').value === ''
        && get('model-address')?.value === '' && !!get('relay-disclosure')?.textContent
        && get('done-title').textContent === (locale === 'en' ? 'Connect a model' : '接入模型');
    },
    back() {
      restored = null;
      function observe(event) {
        if (event.target.id === radio) {
          restored = snapshot();
          document.removeEventListener('focusin', observe, true);
        }
      }
      document.addEventListener('focusin', observe, true);
      get('back').click();
      return true;
    },
    focused() { return !!restored && !!get(radio) && document.activeElement === get(radio); },
    result() {
      if (restored.lang !== locale || restored.selected !== locale)
        return 'return-' + locale + '-lang-' + restored.lang + '-checked-' + restored.selected;
      return restored.heading === before.heading && restored.title === before.title
        && restored.label === before.label ? 'passed' : 'return-label';
    },
    bilingual() { return headings.size === 2; }
  };
})(); true
"#;

fn evaluate(window: &WebviewWindow, script: &str) -> Option<String> {
    let (sender, receiver) = mpsc::channel();
    window
        .eval_with_callback(script, move |value| {
            let _ = sender.send(value);
        })
        .ok()?;
    receiver.recv_timeout(Duration::from_secs(2)).ok()
}

fn wait(window: &WebviewWindow, script: &'static str, phase: &'static str) -> Result<(), String> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(8) {
        if evaluate(window, script).as_deref() == Some("true") {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(40));
    }
    Err(phase.into())
}

fn run(
    window: &WebviewWindow,
    phase: &str,
    focus_window: bool,
    folder: Option<&std::path::Path>,
) -> Result<(), String> {
    let once = |script, phase: &'static str| {
        (evaluate(window, script).as_deref() == Some("true"))
            .then_some(())
            .ok_or_else(|| phase.to_owned())
    };
    wait(
        window,
        "document.getElementById('continue')?.disabled === false",
        "initial",
    )?;
    if focus_window {
        let had_focus = evaluate(window, "document.hasFocus()").as_deref() == Some("true");
        let _ = writeln!(
            stderr().lock(),
            "thalion-probe:document-focused-before-show={had_focus}"
        );
        window.show().map_err(|_| "show-probe-window")?;
        window.set_focus().map_err(|_| "focus-probe-window")?;
        window
            .as_ref()
            .set_focus()
            .map_err(|_| "focus-probe-webview")?;
        wait(window, "document.hasFocus()", "probe-document-not-focused")?;
    }
    once(INSTALL, "observer")?;
    if let Some(folder) = folder {
        return organizer_probe::run(window, phase, folder);
    }
    match phase {
        "model-check" | "model-save" | "model-reopen" => {
            return model_flow(window, phase);
        }
        "chinese-to-english" => {
            wait(
                window,
                "document.documentElement.lang === 'zh-CN' && document.getElementById('option-zh').checked",
                "reopen-chinese",
            )?;
            once("languageRouteTest.select('en')", "switch-to-english")?;
            return wait(window, "languageRouteTest.ready()", "english-saved");
        }
        "read-english" => {
            return wait(
                window,
                "document.documentElement.lang === 'en' && document.getElementById('option-en').checked",
                "reopen-english",
            );
        }
        "session-only" => {
            once("languageRouteTest.select('zh-CN')", "unsupported-choice")?;
            wait(
                window,
                "!!document.getElementById('retry-language-save') && document.getElementById('continue').disabled",
                "unsupported-save-blocked",
            )?;
            once(
                "document.getElementById('use-session-language').click(); true",
                "explicit-temporary-choice",
            )?;
            wait(
                window,
                "languageRouteTest.ready() && !document.getElementById('retry-language-save')",
                "temporary-choice-ready",
            )?;
            once("languageRouteTest.next()", "temporary-continue")?;
            return wait(window, "languageRouteTest.done()", "temporary-completion");
        }
        "round-trip" => {}
        _ => return Err("unknown-test-phase".into()),
    }
    for pick in [
        "languageRouteTest.select('en')",
        "languageRouteTest.select('zh-CN')",
    ]
    .repeat(2)
    {
        once(pick, "select")?;
        wait(window, "languageRouteTest.ready()", "selection")?;
        once("languageRouteTest.next()", "continue")?;
        wait(window, "languageRouteTest.done()", "done-focus-or-language")?;
        wait(
            window,
            "languageRouteTest.modelReady()",
            "native-model-entry",
        )?;
        once("languageRouteTest.back()", "back")?;
        if wait(window, "languageRouteTest.focused()", "return-focus").is_err() {
            let status = evaluate(
                window,
                "(!document.hasFocus() ? 'blurred' : document.activeElement?.id === document.querySelector('input:checked')?.id ? 'event-missing' : 'target-missing')",
            );
            return Err(match status.as_deref().map(|code| code.trim_matches('"')) {
                Some("blurred") => "return-focus-document-blurred",
                Some("event-missing") => "return-focus-event-missing",
                Some("target-missing") => "return-focus-target-missing",
                _ => "return-focus-unavailable",
            }
            .into());
        }
        let value = evaluate(window, "languageRouteTest.result()").ok_or("return-receipt")?;
        let code = value.trim_matches('"');
        if code != "passed" {
            return Err(
                if code.len() <= 90
                    && code
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                {
                    code.to_owned()
                } else {
                    "return-receipt".into()
                },
            );
        }
        wait(window, "languageRouteTest.ready()", "return-ready")?;
    }
    once("languageRouteTest.bilingual()", "catalog")
}

fn model_flow(window: &WebviewWindow, phase: &str) -> Result<(), String> {
    let port = std::env::var("THALION_SMOKE_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|port| *port != 0)
        .ok_or("missing-loopback-fixture")?;
    if phase != "model-check"
        && std::env::var("RUNNER_ENVIRONMENT").as_deref() != Ok("github-hosted")
    {
        return Err("model-save-requires-disposable-runner".into());
    }
    let script = include_str!("../../tests/native_model.js");
    let launch = format!("{script}\nvoid runModelProbe({port}, '{phase}'); true");
    if evaluate(window, &launch).as_deref() != Some("true") {
        return Err("launch-model-probe".into());
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(60) {
        if let Some(value) = evaluate(window, "window.modelProbeResult || 'pending'") {
            let code = value.trim_matches('"');
            match code {
                "passed" => return Ok(()),
                "pending" => {}
                stage
                    if stage.starts_with("model-")
                        && stage.len() < 60
                        && stage
                            .bytes()
                            .all(|byte| byte.is_ascii_lowercase() || byte == b'-') =>
                {
                    return Err(stage.into());
                }
                _ => return Err("invalid-model-receipt".into()),
            }
        }
        thread::sleep(Duration::from_millis(80));
    }
    Err("model-probe-timeout".into())
}

fn main() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let temporary = tempfile::tempdir()?;
    let mut args = std::env::args().skip(1);
    let phase = args.next().unwrap_or_else(|| "round-trip".to_owned());
    let focus_window = match args.next().as_deref() {
        None => false,
        Some("--focus-window") if cfg!(windows) && args.next().is_none() => true,
        _ => return Err("unsupported probe window option".into()),
    };
    let home = if let Some(requested) = std::env::var_os("THALION_SMOKE_HOME") {
        let home = PathBuf::from(requested).canonicalize()?;
        let root = std::env::temp_dir().canonicalize()?;
        if !home.starts_with(&root)
            || home == root
            || std::fs::read(home.join(".thalion-language-smoke"))?
                != b"temporary-language-probe-v1\n"
        {
            return Err("a provisioned temporary language profile is required".into());
        }
        home
    } else {
        temporary.path().to_path_buf()
    };
    if matches!(phase.as_str(), "model-check" | "model-save") {
        use thalion_core::store::{LanguagePreferences, SavedLanguage, UiLanguage};
        let preferences = LanguagePreferences::open_at(&home)?;
        match preferences.read()? {
            SavedLanguage::Missing
                if preferences.compare_and_swap(None, UiLanguage::English)? => {}
            SavedLanguage::Present(UiLanguage::English) => {}
            _ => return Err("expected an isolated English model fixture".into()),
        }
    }
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    let renderer = temporary.path().join("renderer");
    let passed = Arc::new(AtomicBool::new(false));
    let receipt = Arc::clone(&passed);
    let (builder, folder) = if matches!(
        phase.as_str(),
        "organizer-en"
            | "organizer-zh"
            | "organizer-advice"
            | "organizer-partial-undo"
            | "organizer-parallel-reads"
    ) {
        let (builder, folder) = organizer_probe::setup(temporary.path(), false)?;
        (builder, Some(folder))
    } else if matches!(
        phase.as_str(),
        "organizer-diagnostics-en" | "organizer-diagnostics-zh"
    ) {
        let (builder, folder) = organizer_probe::setup(&home, true)?;
        (builder, Some(folder))
    } else {
        (thalion_desktop::desktop_builder(home), None)
    };
    if phase == "organizer-parallel-reads" {
        let folder = folder.as_ref().ok_or("organizer-folder")?;
        for letter in ['a', 'b', 'c', 'd'] {
            let directory = folder.join(format!("parallel-{letter}"));
            std::fs::create_dir(&directory)?;
            std::fs::write(directory.join(format!("marker-{letter}.txt")), b"fixture")?;
        }
    }
    let app =
        builder
            .setup(move |app| {
                #[cfg(target_os = "macos")]
                app.set_activation_policy(tauri::ActivationPolicy::Prohibited);
                let config =
                    app.config().app.windows.first().ok_or_else(|| {
                        std::io::Error::other("missing desktop window configuration")
                    })?;
                let builder = WebviewWindowBuilder::from_config(app, config)?;
                #[cfg(any(target_os = "linux", target_os = "windows"))]
                let builder = builder.data_directory(renderer);
                let window = builder
                    .visible(false)
                    .focused(false)
                    .devtools(false)
                    .on_navigation(|url| {
                        let origin = if cfg!(windows) {
                            "http://tauri.localhost"
                        } else {
                            "tauri://localhost"
                        };
                        matches!(
                            url.as_str().strip_prefix(origin),
                            Some("" | "/" | "/index.html")
                        )
                    })
                    .build()?;
                thread::Builder::new()
                    .name("language-route-check".into())
                    .spawn(move || {
                        let result = run(&window, &phase, focus_window, folder.as_deref());
                        let ok = result.is_ok();
                        let _ = writeln!(
                            stderr().lock(),
                            "thalion-language-test:{}",
                            result.err().as_deref().unwrap_or("passed")
                        );
                        receipt.store(ok, Ordering::Release);
                        window.app_handle().exit(i32::from(!ok));
                    })?;
                Ok(())
            })
            .build(tauri::generate_context!())?;
    let status = app.run_return(|_, _| {});
    Ok(if status == 0 && passed.load(Ordering::Acquire) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

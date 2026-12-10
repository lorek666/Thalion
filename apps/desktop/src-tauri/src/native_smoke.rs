use std::io::{Write, stderr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use tauri::{Manager, WebviewWindow, WebviewWindowBuilder};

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

fn evaluate(window: &WebviewWindow, script: &'static str) -> Option<String> {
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

fn run(window: &WebviewWindow, phase: &str) -> Result<(), String> {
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
    once(INSTALL, "observer")?;
    match phase {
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
        once("languageRouteTest.back()", "back")?;
        wait(window, "languageRouteTest.focused()", "return-focus")?;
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

fn main() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let temporary = tempfile::tempdir()?;
    let phase = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "round-trip".to_owned());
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
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    let renderer = temporary.path().join("renderer");
    let passed = Arc::new(AtomicBool::new(false));
    let receipt = Arc::clone(&passed);
    let app =
        thalion_desktop::desktop_builder(home)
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
                        let result = run(&window, &phase);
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

use tauri::{Url, WebviewWindowBuilder};

fn is_internal_app_url(url: &Url) -> bool {
    let (scheme, host) = if cfg!(windows) {
        ("http", "tauri.localhost")
    } else {
        ("tauri", "localhost")
    };
    url.scheme() == scheme
        && url.host_str() == Some(host)
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
}

fn main() -> tauri::Result<()> {
    thalion_desktop::desktop_builder(thalion_core::store::thalion_home())
        .setup(|app| {
            let config = app
                .config()
                .app
                .windows
                .first()
                .ok_or_else(|| std::io::Error::other("desktop window config missing"))?;
            WebviewWindowBuilder::from_config(app, config)?
                .on_navigation(is_internal_app_url)
                .devtools(false)
                .build()?;
            Ok(())
        })
        .run(tauri::generate_context!())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_navigation_accepts_only_this_platforms_internal_origin()
    -> Result<(), Box<dyn std::error::Error>> {
        let (local, other) = if cfg!(windows) {
            ("http://tauri.localhost", "tauri://localhost")
        } else {
            ("tauri://localhost", "http://tauri.localhost")
        };
        assert!(is_internal_app_url(&Url::parse(&format!(
            "{local}/index.html"
        ))?));
        assert!(is_internal_app_url(&Url::parse(&format!(
            "{local}/assets/locale.js"
        ))?));
        assert!(!is_internal_app_url(&Url::parse(&format!(
            "{local}:8000/index.html"
        ))?));
        for source in [other, "https://example.invalid/index.html"] {
            assert!(!is_internal_app_url(&Url::parse(source)?));
        }
        Ok(())
    }
}

use tauri::WebviewWindowBuilder;
use thalion_desktop::is_internal_app_url;

fn main() -> tauri::Result<()> {
    let home = thalion_core::store::thalion_home();
    thalion_desktop::desktop_builder(home.clone())
        .setup(move |app| {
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
            thalion_desktop::setup_tray(app, home.clone());
            Ok(())
        })
        .run(tauri::generate_context!())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::Url;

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

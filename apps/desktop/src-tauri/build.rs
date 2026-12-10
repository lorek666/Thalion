use std::io::Write;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var_os("TAURI_CONFIG").is_some() {
        return Err(
            std::io::Error::other("desktop build requires its checked-in configuration").into(),
        );
    }
    tauri_build::try_build(tauri_build::Attributes::new())?;
    if cfg!(feature = "native-smoke")
        && std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
    {
        let output =
            std::path::PathBuf::from(std::env::var_os("OUT_DIR").ok_or("missing OUT_DIR")?);
        let resources: Vec<_> = ["resource.lib", "libresource.a"]
            .map(|name| output.join(name))
            .into_iter()
            .filter(|path| path.is_file())
            .collect();
        let [resource] = resources.as_slice() else {
            return Err("expected exactly one compiled Tauri Windows application resource".into());
        };
        writeln!(
            std::io::stdout().lock(),
            "cargo:rustc-link-arg-examples={}",
            resource.display()
        )?;
    }
    Ok(())
}

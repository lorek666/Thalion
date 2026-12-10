fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var_os("TAURI_CONFIG").is_some() {
        return Err(
            std::io::Error::other("desktop build requires its checked-in configuration").into(),
        );
    }
    tauri_build::try_build(tauri_build::Attributes::new())?;
    Ok(())
}

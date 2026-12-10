use super::*;

const ENDPOINT: &str = "https://selection-smoke.invalid/";
const KEY: &str = "sk-test-bookmark";
const MODEL: &str = "smoke-model";

pub fn run(phase: &str, home: &Path) -> Result<(), &'static str> {
    let root = std::env::temp_dir()
        .canonicalize()
        .map_err(|_| "fixture root unavailable")?;
    let home = home
        .canonicalize()
        .map_err(|_| "fixture directory unavailable")?;
    if home.parent() != Some(root.as_path())
        || !home
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("thalion-vault-smoke-"))
    {
        return Err("not a temporary vault probe directory");
    }
    let setup = ModelSetup::open(&home).map_err(|_| "could not open fixture selection")?;
    let choice = ModelChoice {
        preset: "relay".into(),
        address: Some(ENDPOINT.into()),
        model: MODEL.into(),
    };
    match phase {
        "save-selection" if matches!(setup.view(), SavedChoice::Missing) => {
            setup
                .publish(&choice, &SecretKey::new(KEY), &NativeRecords)
                .map_err(|_| "fixture publication failed")?;
        }
        "reopen-selection" | "clear-selection" if matches!(setup.view(), SavedChoice::Present(saved) if saved == &choice) =>
        {
            let (_, key) = setup
                .resolve("relay", Some(ENDPOINT), None, &NativeRecords)
                .map_err(|_| "could not reopen fixture")?;
            if key.expose() != KEY {
                return Err("unexpected fixture credential");
            }
            if phase == "clear-selection" {
                let previous = setup.baseline.ok_or("fixture reference missing")?;
                let (_, bound) = setup.prior.as_ref().ok_or("fixture binding missing")?;
                if !records::retire(
                    &records::account(&setup.scope, previous),
                    Some(bound),
                    &NativeRecords,
                ) {
                    return Err("fixture cleanup failed");
                }
            } else if !matches!(
                setup.resolve("openai", None, None, &NativeRecords),
                Err(ConnectionError::MissingKey)
            ) {
                return Err("fixture endpoint isolation failed");
            }
        }
        "missing-selection" if matches!(setup.view(), SavedChoice::Unavailable) => {}
        _ => return Err("unexpected fixture state"),
    }
    Ok(())
}

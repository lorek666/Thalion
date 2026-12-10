//! Opt-in cross-process QA for a synthetic account. Never accepts an endpoint or a secret.

pub use super::selection::probe::run as run_selection_phase;
use super::{BoundKey, ConnectionError, ConnectionProfile, NativeVault, SERVICE};
use crate::openai::KeySource;

const FIXTURE: &str = "sk-test-vault";

/// Exercise one operation in a separate process on the same OS credential store.
pub fn run_phase(phase: &str, account: &str) -> Result<(), &'static str> {
    if account.len() != 64 || !account.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("invalid test account");
    }
    let profile = |endpoint| {
        ConnectionProfile::new("relay", Some(endpoint), account)
            .map_err(|_| "invalid fixture profile")
    };
    let fixture = profile("https://native-vault-smoke.invalid")?;
    let absent = |choice: &ConnectionProfile| {
        matches!(
            BoundKey::resolve(choice, None, &NativeVault),
            Err(ConnectionError::MissingKey)
        )
        .then_some(())
        .ok_or("expected an empty fixture slot")
    };
    match phase {
        "write" => {
            absent(&fixture)?;
            BoundKey::resolve(&fixture, Some(FIXTURE.into()), &NativeVault)
                .and_then(|key| key.save_if_new(&NativeVault))
                .map_err(|_| "native fixture write failed")
        }
        "read" | "clear" => {
            let key = BoundKey::resolve(&fixture, None, &NativeVault)
                .map_err(|_| "native fixture read failed")?;
            if key
                .load(SERVICE, &fixture.slot)
                .map_err(|_| "wrong binding")?
                .expose()
                != FIXTURE
            {
                return Err("unexpected fixture value");
            }
            if phase == "clear" {
                keyring::Entry::new(SERVICE, &fixture.slot)
                    .and_then(|entry| entry.delete_credential())
                    .map_err(|_| "native fixture cleanup failed")?;
            } else {
                absent(&profile("https://another-native-vault-smoke.invalid")?)?;
            }
            Ok(())
        }
        "absent" => absent(&fixture),
        _ => Err("unknown fixture phase"),
    }
}

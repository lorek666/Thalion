use std::collections::BTreeMap;

use super::job::Settings;

fn manual_env() -> BTreeMap<&'static str, &'static str> {
    BTreeMap::from([
        ("GITHUB_ACTIONS", "true"),
        ("GITHUB_EVENT_NAME", "workflow_dispatch"),
        ("GITHUB_REF", "refs/heads/main"),
        ("GITHUB_REF_PROTECTED", "true"),
        ("THALION_SMOKE_PROVIDER", "relay"),
        ("THALION_SMOKE_ACCOUNT_PROVIDER", "relay"),
        ("THALION_SMOKE_MODEL", "synthetic-model"),
        ("THALION_SMOKE_RELAY_BASE", "https://relay.example/v1"),
        ("THALION_SMOKE_KEY", "sk-test-D25-local"),
    ])
}

#[test]
fn manual_smoke_rejects_nonmanual_or_misbound_input_before_reading_a_key() {
    for (name, invalid) in [
        ("GITHUB_ACTIONS", "false"),
        ("GITHUB_EVENT_NAME", "pull_request"),
        ("GITHUB_REF", "refs/heads/test"),
        ("GITHUB_REF_PROTECTED", "false"),
        ("THALION_SMOKE_ACCOUNT_PROVIDER", "gemini"),
        ("THALION_SMOKE_MODEL", ""),
        ("THALION_SMOKE_RELAY_BASE", "http://relay.example/v1"),
        ("THALION_SMOKE_RELAY_BASE", "https://relay.example/v1?q=1"),
    ] {
        let mut env = manual_env();
        env.insert(name, invalid);
        let settings = Settings::read(|key| {
            assert_ne!(key, "THALION_SMOKE_KEY");
            env.get(key).map(ToString::to_string)
        });
        assert!(settings.is_err(), "{name}");
    }
}

#[test]
fn manual_smoke_official_plans_require_the_matching_account_and_no_relay_override() {
    for provider in ["relay", "anthropic", "gemini"] {
        let mut env = manual_env();
        env.insert("THALION_SMOKE_PROVIDER", provider);
        env.insert("THALION_SMOKE_ACCOUNT_PROVIDER", provider);
        if provider != "relay" {
            assert!(
                Settings::read(|key| {
                    assert_ne!(key, "THALION_SMOKE_KEY");
                    env.get(key).map(ToString::to_string)
                })
                .is_err()
            );
            env.remove("THALION_SMOKE_RELAY_BASE");
        }
        assert!(Settings::read(|key| env.get(key).map(ToString::to_string)).is_ok());
        env.remove("THALION_SMOKE_KEY");
        assert!(Settings::read(|key| env.get(key).map(ToString::to_string)).is_err());
    }
}

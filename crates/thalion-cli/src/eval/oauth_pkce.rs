//! Offline Eval for OAuth PKCE callback and endpoint safeguards.

use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    path::Path,
    time::Duration,
};

use anyhow::{Context, anyhow, ensure};
use serde_json::json;
use thalion_mcp::{
    OAuthAuthorizationCode, OAuthError, OAuthLoopbackListener, OAuthPkce, OAuthState,
    exchange_authorization_code,
};

pub(super) const ID: &str = "z21-mcp-oauth-pkce-security";
const CLIENT_ID: &str = "fixture-oauth-client";
const FIRST_CODE: &str = "fixture-oauth-code-never-persist";
const SECOND_CODE: &str = "fixture-oauth-redirect-code-never-persist";
const MISMATCH_CODE: &str = "fixture-oauth-mismatch-code-never-persist";
const WRONG_STATE: &str = "fixture-oauth-wrong-state-never-persist";

fn query_value(url: &str, key: &str) -> Option<String> {
    url.split_once('?')?.1.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        (name == key).then(|| value.to_owned())
    })
}

async fn callback(
    listener: OAuthLoopbackListener,
    expected_state: OAuthState,
    sent_state: String,
    code: String,
    empty_preconnection: bool,
) -> anyhow::Result<(Result<OAuthAuthorizationCode, OAuthError>, String)> {
    let redirect_uri = listener.redirect_uri().to_owned();
    let authority = redirect_uri
        .strip_prefix("http://")
        .and_then(|value| value.split('/').next())
        .context("loopback redirect URI was malformed")?
        .to_owned();
    let waiting = tokio::spawn(async move {
        listener
            .wait_for_callback(&expected_state, Duration::from_secs(3))
            .await
    });
    let client_authority = authority.clone();
    let response = std::thread::spawn(move || -> std::io::Result<String> {
        if empty_preconnection {
            drop(TcpStream::connect(&client_authority)?);
        }
        let mut stream = TcpStream::connect(&client_authority)?;
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        let request = format!(
            "GET /callback?state={sent_state}&code={code} HTTP/1.1\r\nHost: {client_authority}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes())?;
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes)?;
        String::from_utf8(bytes).map_err(std::io::Error::other)
    })
    .join()
    .map_err(|_| anyhow!("loopback callback client panicked"))??;
    let result = waiting.await.context("loopback callback task failed")?;
    Ok((result, response))
}

pub(super) async fn run(output: &Path) -> anyhow::Result<()> {
    let pkce = OAuthPkce::generate()?;
    let listener = OAuthLoopbackListener::bind_with_success_page(
        "Fixture <OAuth title>",
        "Return to the application & close this page.",
    )
    .await?;
    let redirect_uri = listener.redirect_uri().to_owned();
    let authorization_url = pkce.authorization_url(
        "https://auth.example.com/authorize",
        CLIENT_ID,
        &redirect_uri,
        Some("calendar read"),
        None,
    )?;
    let authorization_url = authorization_url.as_str();
    let state_value =
        query_value(authorization_url, "state").context("authorization URL omitted its state")?;
    let challenge = query_value(authorization_url, "code_challenge")
        .context("authorization URL omitted its PKCE challenge")?;
    let method = query_value(authorization_url, "code_challenge_method")
        .context("authorization URL omitted its PKCE method")?;
    let pkce_method_s256 = method == "S256";
    let challenge_shape = challenge.len() == 43
        && challenge
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte));
    ensure!(pkce_method_s256 && challenge_shape);

    let pkce_debug = format!("{pkce:?}");
    let verifier_debug = format!("{:?}", pkce.verifier());
    let state_debug = format!("{:?}", pkce.state());
    let pkce_debug_redacted = !pkce_debug.contains(&state_value)
        && verifier_debug.contains("<redacted>")
        && state_debug.contains("<redacted>")
        && !state_debug.contains(&state_value);
    ensure!(pkce_debug_redacted);

    let expected_state = pkce.state().clone();
    let (first_result, success_response) = callback(
        listener,
        expected_state.clone(),
        state_value.clone(),
        FIRST_CODE.into(),
        true,
    )
    .await?;
    let first_code = first_result.context("valid loopback callback was rejected")?;
    let first_code_debug = format!("{first_code:?}");
    let callback_code_redacted = !first_code_debug.contains(FIRST_CODE);
    ensure!(callback_code_redacted);

    let mismatch_listener = OAuthLoopbackListener::bind().await?;
    let (mismatch_result, mismatch_response) = callback(
        mismatch_listener,
        expected_state.clone(),
        WRONG_STATE.into(),
        MISMATCH_CODE.into(),
        false,
    )
    .await?;
    let state_mismatch_rejected = matches!(mismatch_result, Err(OAuthError::StateMismatch));
    ensure!(state_mismatch_rejected);

    let second_listener = OAuthLoopbackListener::bind().await?;
    let (second_result, _) = callback(
        second_listener,
        expected_state,
        state_value.clone(),
        SECOND_CODE.into(),
        false,
    )
    .await?;
    let second_code = second_result.context("second valid callback was rejected")?;
    let private_error = exchange_authorization_code(
        "https://127.0.0.1/token",
        CLIENT_ID,
        first_code,
        pkce.verifier(),
        &redirect_uri,
        None,
    )
    .await
    .err()
    .context("private token endpoint unexpectedly passed validation")?;
    let private_endpoint_rejected = private_error == OAuthError::InvalidEndpoint;
    let redirect_error = exchange_authorization_code(
        "https://8.8.8.8/token",
        CLIENT_ID,
        second_code,
        pkce.verifier(),
        "https://8.8.8.8/callback",
        None,
    )
    .await
    .err()
    .context("non-loopback redirect unexpectedly passed validation")?;
    let redirect_rejected = redirect_error == OAuthError::InvalidParameter;
    ensure!(private_endpoint_rejected && redirect_rejected);

    let callback_headers_safe = [
        "Content-Type: text/html; charset=utf-8",
        "Cache-Control: no-store",
        "Referrer-Policy: no-referrer",
        "X-Content-Type-Options: nosniff",
        "Content-Security-Policy: default-src 'none'",
    ]
    .iter()
    .all(|header| success_response.contains(header));
    let success_page_escaped = success_response.contains("Fixture &lt;OAuth title&gt;")
        && success_response.contains("Return to the application &amp; close this page.");
    let callback_data_not_echoed = !success_response.contains(FIRST_CODE)
        && !success_response.contains(&state_value)
        && !mismatch_response.contains(MISMATCH_CODE)
        && !mismatch_response.contains(WRONG_STATE);
    let exchange_error_redacted = [private_error, redirect_error]
        .iter()
        .map(ToString::to_string)
        .all(|message| {
            !message.contains(FIRST_CODE)
                && !message.contains(SECOND_CODE)
                && !message.contains(&state_value)
                && !message.contains(WRONG_STATE)
        });
    ensure!(callback_headers_safe && success_page_escaped && callback_data_not_echoed);
    ensure!(exchange_error_redacted);

    let proof = json!({
        "pkce_method_s256": pkce_method_s256,
        "challenge_shape": challenge_shape,
        "pkce_debug_redacted": pkce_debug_redacted,
        "callback_completed": true,
        "empty_preconnection_tolerated": true,
        "callback_code_redacted": callback_code_redacted,
        "callback_headers_safe": callback_headers_safe,
        "success_page_escaped": success_page_escaped,
        "callback_data_not_echoed": callback_data_not_echoed,
        "state_mismatch_rejected": state_mismatch_rejected,
        "private_endpoint_rejected": private_endpoint_rejected,
        "redirect_rejected": redirect_rejected,
        "exchange_error_redacted": exchange_error_redacted,
        "exchange_network_skipped": true
    });
    fs::write(
        output.join("oauth-pkce.json"),
        serde_json::to_vec_pretty(&proof)?,
    )?;
    Ok(())
}

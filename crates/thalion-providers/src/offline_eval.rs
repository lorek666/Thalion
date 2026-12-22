//! Debug-only deterministic request construction used by the offline Eval suite.

use serde_json::{Value, json};
use thalion_core::provider::{ChatRequest, ModelCapabilities};

/// Serialize each real provider's request body without keyring access or network I/O.
pub fn request_bodies(
    request: ChatRequest,
    capabilities: ModelCapabilities,
) -> Result<Value, &'static str> {
    let anthropic =
        crate::anthropic::offline_eval_wire_body(request.clone(), capabilities.clone())?;
    let openai = crate::openai::offline_eval_wire_body(request.clone(), capabilities.clone())?;
    let gemini = crate::gemini::offline_eval_wire_body(request, capabilities)?;
    Ok(json!({
        "anthropic": anthropic,
        "openai": openai,
        "gemini": gemini
    }))
}

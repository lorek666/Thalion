//! Model providers (Anthropic, OpenAI-compatible, Gemini), capability table and self-check.
//!
//! M0 implements the OpenAI-compatible provider; M1 adds the Anthropic and
//! Gemini official providers.

pub mod anthropic;
pub mod catalog;
#[cfg(feature = "desktop-connections")]
pub mod desktop;
pub mod gemini;
pub mod mcp_credentials;
#[cfg(debug_assertions)]
pub mod offline_eval;
pub mod openai;
pub(crate) mod registry;
pub(crate) mod selfcheck;

#[cfg(any(test, feature = "manual-smoke"))]
pub mod manual_smoke;

#[cfg(any(test, feature = "mock"))]
pub mod mock;

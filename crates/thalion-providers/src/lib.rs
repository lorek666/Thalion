//! Model providers (Anthropic, OpenAI-compatible, Gemini), capability table and self-check.
//!
//! M0 implements the OpenAI-compatible provider; M1 adds the Anthropic Messages API.

pub mod anthropic;
pub mod openai;
pub(crate) mod registry;
pub(crate) mod selfcheck;

#[cfg(any(test, feature = "mock"))]
pub mod mock;

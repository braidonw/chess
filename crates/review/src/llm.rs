//! Natural-language move explanations via the Claude API.
//!
//! Rust has no official Anthropic SDK, so we call the Messages API directly
//! over HTTPS (`POST /v1/messages`) with `ureq`. We hand Claude the position,
//! the move the player made, and the engine's preferred move and line, and ask
//! for a short, instructive explanation of *why* — turning Stockfish's numbers
//! into something a human can learn from.
//!
//! The API key is read from `ANTHROPIC_API_KEY`. This is the Anthropic API
//! (pay-per-token, separate from any Claude.ai subscription).

use serde_json::Value;

const ENDPOINT: &str = "https://api.anthropic.com/v1/messages";
const API_VERSION: &str = "2023-06-01";

/// Everything Claude needs to explain one move.
pub struct MoveContext {
    pub fen: String,
    /// "White" or "Black" — the side that just moved.
    pub side_to_move: String,
    pub played_san: String,
    pub played_eval: String,
    pub best_san: String,
    /// The engine's recommended line, e.g. "Bb5 a6 Bxc6 dxc6".
    pub best_line: String,
    pub best_eval: String,
}

/// Why an explanation request failed.
#[derive(Debug)]
pub enum LlmError {
    /// `ANTHROPIC_API_KEY` isn't set.
    NoApiKey,
    /// The API returned an error status (e.g. 401 bad key, 429 rate limit).
    Http(u16, String),
    /// A transport-level problem.
    Network(String),
    /// The response wasn't the shape we expected.
    Parse(String),
}

impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LlmError::NoApiKey => {
                write!(f, "ANTHROPIC_API_KEY is not set (run: set -Ux ANTHROPIC_API_KEY ...)")
            }
            LlmError::Http(401, _) => write!(f, "invalid API key (401)"),
            LlmError::Http(code, msg) if msg.is_empty() => write!(f, "Claude API error {code}"),
            LlmError::Http(code, msg) => write!(f, "Claude API error {code}: {msg}"),
            LlmError::Network(e) => write!(f, "network error: {e}"),
            LlmError::Parse(e) => write!(f, "unexpected response: {e}"),
        }
    }
}

impl std::error::Error for LlmError {}

const SYSTEM_PROMPT: &str = "You are a chess coach explaining engine analysis to an \
improving player. You are given a position, the move the player made, and the engine's \
preferred move with its main line. Explain in 2-4 sentences why the engine's move is \
better (or why the played move was weak). Be concrete and instructive: name the tactical \
or positional idea — a hanging piece, a fork or pin, a weak square, king safety, a tempo, \
pawn structure — and refer to specific squares and pieces. Don't just restate the \
evaluation numbers. Respond with only the explanation, no preamble or sign-off.";

/// Ask Claude to explain a move. Blocking — call from a worker thread.
pub fn explain_move(model: &str, ctx: &MoveContext) -> Result<String, LlmError> {
    let api_key = std::env::var("ANTHROPIC_API_KEY").map_err(|_| LlmError::NoApiKey)?;

    let user = format!(
        "Position (FEN): {fen}\n{side} has just moved.\n\
         The player played {played} (evaluation {played_eval}).\n\
         The engine prefers {best} (evaluation {best_eval}), with the line: {line}.\n\n\
         Why is the engine's move better?",
        fen = ctx.fen,
        side = ctx.side_to_move,
        played = ctx.played_san,
        played_eval = ctx.played_eval,
        best = ctx.best_san,
        best_eval = ctx.best_eval,
        line = ctx.best_line,
    );

    let body = serde_json::json!({
        "model": model,
        "max_tokens": 400,
        "system": SYSTEM_PROMPT,
        "messages": [{ "role": "user", "content": user }],
    });

    let response = ureq::post(ENDPOINT)
        .set("x-api-key", &api_key)
        .set("anthropic-version", API_VERSION)
        .set("content-type", "application/json")
        .send_json(body);

    match response {
        Ok(resp) => {
            let json: Value = resp.into_json().map_err(|e| LlmError::Parse(e.to_string()))?;
            extract_text(&json)
        }
        Err(ureq::Error::Status(code, resp)) => {
            // Surface the API's error message if we can read it.
            let message = resp
                .into_json::<Value>()
                .ok()
                .and_then(|j| j["error"]["message"].as_str().map(String::from))
                .unwrap_or_default();
            Err(LlmError::Http(code, message))
        }
        Err(ureq::Error::Transport(t)) => Err(LlmError::Network(t.to_string())),
    }
}

/// Pull the first text block out of a Messages API response.
fn extract_text(json: &Value) -> Result<String, LlmError> {
    json["content"]
        .as_array()
        .and_then(|blocks| blocks.iter().find(|b| b["type"] == "text"))
        .and_then(|b| b["text"].as_str())
        .map(|t| t.trim().to_string())
        .ok_or_else(|| LlmError::Parse("no text block in response".into()))
}

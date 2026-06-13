//! Smoke-test the Claude move-explanation request.
//!
//! Usage: `cargo run -p review --example explain`
//! With a real ANTHROPIC_API_KEY set, prints an explanation. With a dummy key,
//! a clean "invalid API key (401)" confirms the request is well-formed.

use review::{explain_move, MoveContext};

fn main() {
    let ctx = MoveContext {
        fen: "r1bqkbnr/pppp1ppp/2n5/4p3/2B1P3/8/PPPP1PPP/RNBQK1NR w KQkq - 4 3".into(),
        side_to_move: "White".into(),
        played_san: "Qh5".into(),
        played_eval: "-0.50".into(),
        best_san: "Nf3".into(),
        best_line: "Nf3 Nf6 Nc3 Bc5".into(),
        best_eval: "+0.30".into(),
    };

    match explain_move("claude-opus-4-8", &ctx) {
        Ok(text) => println!("{text}"),
        Err(e) => println!("error: {e}"),
    }
}

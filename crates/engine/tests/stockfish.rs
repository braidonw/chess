//! End-to-end checks of the Stockfish UCI wrapper.
//!
//! These spawn the real `stockfish` binary, so they're `#[ignore]`d by default.
//! Run them with `cargo test -p engine -- --ignored`.

use chess_core::{legal_moves, Board};
use engine::Stockfish;

#[test]
#[ignore = "requires the stockfish binary on PATH"]
fn returns_a_legal_move_from_the_start() {
    let mut sf = Stockfish::new().expect("stockfish should launch");
    let board = Board::starting_position();

    let best = sf
        .best_move(&board.to_fen(), 200)
        .expect("engine should answer")
        .expect("the start position has legal moves");

    // The reply must be one of the position's legal moves, in UCI form.
    let legal: Vec<String> = legal_moves(&board).iter().map(|m| m.to_uci()).collect();
    assert!(
        legal.contains(&best),
        "engine returned `{best}`, which is not a legal move",
    );
}

#[test]
#[ignore = "requires the stockfish binary on PATH"]
fn reports_no_move_in_checkmate() {
    // Fool's mate: Black has delivered mate, White (to move) has no reply.
    let mated = "rnb1kbnr/pppp1ppp/8/4p3/6Pq/5P2/PPPPP2P/RNBQKBNR w KQkq - 1 3";
    let mut sf = Stockfish::new().expect("stockfish should launch");
    let best = sf.best_move(mated, 200).expect("engine should answer");
    assert_eq!(best, None, "a mated position has no best move");
}

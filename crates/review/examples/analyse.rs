//! Analyse a game (a hardcoded sample, or a Chess.com user's latest game) and
//! print a per-move review.
//!
//! Usage:
//!   cargo run -p review --example analyse                # sample game
//!   cargo run -p review --example analyse -- <username>  # user's latest game

use chess_core::parse_pgn;
use engine::Stockfish;
use review::{analyse_game, recent_games};

const SAMPLE: &str = "[White \"Sample\"]\n[Black \"Sample\"]\n[Result \"1-0\"]\n\n\
1. e4 e5 2. Bc4 Nc6 3. Qh5 Nf6 4. Qxf7# 1-0\n";

fn main() {
    let pgn = match std::env::args().nth(1) {
        Some(user) => {
            let games = recent_games(&user, 1).expect("fetch latest game");
            games[0].pgn.clone()
        }
        None => SAMPLE.to_string(),
    };

    let game = parse_pgn(&pgn).expect("parse pgn").remove(0);
    let start = game.start_position().expect("start position");
    println!("{} vs {} — {} moves\n", game.white(), game.black(), game.moves.len());

    let mut engine = Stockfish::new().expect("launch stockfish");
    let review = analyse_game(&mut engine, start, &game.moves, 200, |done, total| {
        eprint!("\ranalysing {done}/{total}");
    })
    .expect("analyse");
    eprintln!();

    for (i, m) in review.moves.iter().enumerate() {
        let mover = if i % 2 == 0 { "W" } else { "B" };
        let mut line = format!(
            "{:>2}{} {:7} {:>+5}cp  {}",
            i / 2 + 1,
            mover,
            m.san,
            m.eval_white,
            m.judgment.label(),
        );
        if matches!(
            m.judgment,
            review::Judgment::Inaccuracy | review::Judgment::Mistake | review::Judgment::Blunder
        ) {
            if let Some(best) = &m.best_san {
                line.push_str(&format!("  (best: {best}, lost {}cp)", m.centipawn_loss));
            }
            if !m.best_line.is_empty() {
                line.push_str(&format!("  line: {}", m.best_line.join(" ")));
            }
        }
        println!("{line}");
    }
}

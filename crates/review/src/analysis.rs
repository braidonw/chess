//! Turning a game into a per-move review with Stockfish.
//!
//! We evaluate every position once (the eval after one move is the eval before
//! the next, so N+1 positions cover N moves). Each move is then judged by its
//! **centipawn loss**: how much worse the position became, from the mover's
//! point of view, compared to the engine's best line. Small loss = a good move;
//! a large swing = a blunder.

use chess_core::{in_check, legal_moves, san, Board, Color, Move};
use engine::{Score, Stockfish};

/// How good a move was, by centipawn loss versus the engine's best.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Judgment {
    Best,
    Good,
    Inaccuracy,
    Mistake,
    Blunder,
}

impl Judgment {
    pub fn label(self) -> &'static str {
        match self {
            Judgment::Best => "Best",
            Judgment::Good => "Good",
            Judgment::Inaccuracy => "Inaccuracy",
            Judgment::Mistake => "Mistake",
            Judgment::Blunder => "Blunder",
        }
    }
}

/// The review of a single move.
#[derive(Clone, Debug)]
pub struct MoveReview {
    pub san: String,
    pub played_uci: String,
    /// Engine's preferred move at this position, in SAN (if any).
    pub best_san: Option<String>,
    /// Engine's preferred move in UCI form (for matching against user input).
    pub best_uci: Option<String>,
    /// The engine's recommended continuation in SAN from the position before
    /// this move (its first entry corresponds to `best_san`). Used to explain
    /// why the engine's move is better.
    pub best_line: Vec<String>,
    pub judgment: Judgment,
    pub centipawn_loss: i32,
    /// White-POV evaluation *after* the move, for an eval bar/graph.
    pub eval_white: i32,
}

/// The full review of a game: the evaluation at each position (length =
/// moves + 1) and a judgment per move.
#[derive(Clone, Debug)]
pub struct GameReview {
    pub evals_white: Vec<i32>,
    pub moves: Vec<MoveReview>,
}

/// A mate is scored as a huge centipawn value, reduced slightly by distance so
/// faster mates look better. Evals are clamped to this for loss math.
const MATE_VALUE: i32 = 100_000;
const CLAMP: i32 = 1_000;

/// Analyse a whole game. `progress(done, total)` is called as each position is
/// evaluated, so a UI can show a progress bar. `movetime_ms` is the engine
/// think time per position (e.g. 200–400ms for a quick review).
pub fn analyse_game(
    engine: &mut Stockfish,
    start: Board,
    moves: &[Move],
    movetime_ms: u32,
    mut progress: impl FnMut(usize, usize),
) -> std::io::Result<GameReview> {
    // Replay to get every position and the SAN of every move up front.
    let mut boards = Vec::with_capacity(moves.len() + 1);
    let mut sans = Vec::with_capacity(moves.len());
    let mut board = start;
    boards.push(board);
    for &mv in moves {
        sans.push(san(&board, mv));
        board.make_move(mv);
        boards.push(board);
    }

    let total = boards.len();
    let mut evals_white = Vec::with_capacity(total);
    let mut best_uci = Vec::with_capacity(total);
    let mut pvs: Vec<Vec<String>> = Vec::with_capacity(total);
    for (i, position) in boards.iter().enumerate() {
        // A terminal position (mate/stalemate) has no move to search, and
        // Stockfish's "mate 0" there is ambiguous — score it ourselves.
        if legal_moves(position).is_empty() {
            let cp = if in_check(position) {
                // The side to move is checkmated, so they have lost.
                match position.side_to_move {
                    Color::White => -MATE_VALUE,
                    Color::Black => MATE_VALUE,
                }
            } else {
                0 // stalemate
            };
            evals_white.push(cp);
            best_uci.push(None);
            pvs.push(Vec::new());
        } else {
            let analysis = engine.analyse(&position.to_fen(), movetime_ms)?;
            evals_white.push(white_centipawns(analysis.score, position.side_to_move));
            best_uci.push(analysis.best_move);
            pvs.push(analysis.pv);
        }
        progress(i + 1, total);
    }

    // Judge each move from the eval before vs. after.
    let mut reviews = Vec::with_capacity(moves.len());
    for (i, &mv) in moves.iter().enumerate() {
        let mover = boards[i].side_to_move;
        // Best the mover could do (eval of the position they moved from, which
        // is already from their perspective) vs. what they got (eval after).
        let best_for_mover = clamp(to_mover(evals_white[i], mover));
        let actual_for_mover = clamp(to_mover(evals_white[i + 1], mover));
        let loss = (best_for_mover - actual_for_mover).max(0);

        let best_san = best_uci[i]
            .as_deref()
            .and_then(|uci| uci_to_san(&boards[i], uci));
        let best_line = pv_to_san(&boards[i], &pvs[i], 6);
        let played_uci = mv.to_uci();
        let played_is_best = best_uci[i].as_deref() == Some(played_uci.as_str());

        reviews.push(MoveReview {
            san: sans[i].clone(),
            played_uci,
            best_san,
            best_uci: best_uci[i].clone(),
            best_line,
            judgment: judge(loss, played_is_best),
            centipawn_loss: loss,
            eval_white: evals_white[i + 1],
        });
    }

    Ok(GameReview {
        evals_white,
        moves: reviews,
    })
}

/// Convert a side-to-move score into White-POV centipawns.
fn white_centipawns(score: Score, side_to_move: Color) -> i32 {
    let from_mover = match score {
        Score::Cp(cp) => cp,
        Score::Mate(n) if n >= 0 => MATE_VALUE - n.abs(),
        Score::Mate(n) => -(MATE_VALUE - n.abs()),
    };
    match side_to_move {
        Color::White => from_mover,
        Color::Black => -from_mover,
    }
}

/// Re-express a White-POV centipawn value from `mover`'s perspective.
fn to_mover(white_cp: i32, mover: Color) -> i32 {
    match mover {
        Color::White => white_cp,
        Color::Black => -white_cp,
    }
}

fn clamp(cp: i32) -> i32 {
    cp.clamp(-CLAMP, CLAMP)
}

fn judge(loss: i32, played_is_best: bool) -> Judgment {
    if played_is_best || loss <= 15 {
        Judgment::Best
    } else if loss < 50 {
        Judgment::Good
    } else if loss < 120 {
        Judgment::Inaccuracy
    } else if loss < 300 {
        Judgment::Mistake
    } else {
        Judgment::Blunder
    }
}

/// Render a UCI move as SAN in the given position (for showing the best move).
fn uci_to_san(board: &Board, uci: &str) -> Option<String> {
    legal_moves(board)
        .into_iter()
        .find(|m| m.to_uci() == uci)
        .map(|m| san(board, m))
}

/// Convert up to `limit` plies of a UCI principal variation into SAN, replaying
/// from `board`. Stops early if a move doesn't apply (truncated/odd PV).
fn pv_to_san(board: &Board, pv_uci: &[String], limit: usize) -> Vec<String> {
    let mut current = *board;
    let mut line = Vec::new();
    for uci in pv_uci.iter().take(limit) {
        let Some(mv) = legal_moves(&current).into_iter().find(|m| m.to_uci() == *uci) else {
            break;
        };
        line.push(san(&current, mv));
        current.make_move(mv);
    }
    line
}

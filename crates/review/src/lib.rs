//! `review` — importing games and analysing them.
//!
//! Two halves, usable independently:
//! - [`chesscom`] fetches a player's games from Chess.com's public API.
//! - [`analysis`] runs Stockfish over a game to judge each move (blunder /
//!   mistake / inaccuracy / good / best) by centipawn loss.

pub mod aggregate;
pub mod analysis;
pub mod chesscom;
pub mod llm;

pub use aggregate::{build_report, GameMeta, Outcome, Phase, PlayerMove, PlayerReport};
pub use analysis::{analyse_game, GameReview, Judgment, MoveReview};
pub use chesscom::{recent_games, ChessComGame, FetchError};
pub use llm::{explain_move, LlmError, MoveContext};

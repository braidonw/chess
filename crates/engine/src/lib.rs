//! `engine` — the analysis layer.
//!
//! Per the project plan, this crate is where the two engines live behind one
//! interface: a strong external engine (Stockfish, via [`Stockfish`] and the
//! UCI protocol) used for trustworthy play and game review, and — later — our
//! own hand-rolled search. The [`eval`] module already holds a simple
//! evaluation that the future home-grown search will build on.

mod eval;
mod uci;

pub use eval::evaluate;
pub use uci::{Analysis, Score, Stockfish};

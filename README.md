# chess

A chess engine and board in Rust, built toward one goal: **reviewing my own
games to understand my strengths and weaknesses as a player.**

The plan is "both, in sequence" — a hand-rolled engine for the learning, with
[Stockfish](https://stockfishchess.org/) wired in over UCI so game reviews are
trustworthy from day one. Both will sit behind one analysis interface.

## Workspace layout

| Crate | What it is | Status |
|-------|------------|--------|
| `crates/chess-core` | Pure rules: bitboard board, legal move generation, FEN. No UI, no AI. | ✅ Done, perft-validated |
| `crates/chess-gui`  | Bevy board with drag-and-drop, legal-move enforcement. | ✅ Playable |
| `engine` *(planned)* | `Analyzer` trait: own search/eval + Stockfish UCI wrapper. | ⬜ Not started |
| `review` *(planned)* | PGN import → per-move analysis → strengths/weaknesses. | ⬜ Not started |

## Running

```sh
# Play on the board
cargo run -p chess-gui

# Validate the move generator (fast perft suite)
cargo test -p chess-core

# Deep perft (119M nodes from the start position, etc.)
cargo test -p chess-core --release -- --ignored
```

## Notes

- **Board representation** uses the little-endian rank-file (LERF) mapping
  (a1 = 0, h8 = 63), the standard for bitboard engines.
- **Move generation** is the simple, provably-correct scheme — generate
  pseudo-legal moves, filter out those that leave the king in check — validated
  against the published [perft](https://www.chessprogramming.org/Perft_Results)
  node counts. A faster make/unmake + magic-bitboard path comes when search
  needs it.
- **Pieces** use the [Cburnett](crates/chess-gui/assets/pieces/CREDITS.md) sprite
  set (lichess's default), rasterized from SVG to PNG. Swapping styles is just
  replacing the PNGs — see the credits file.

## Requirements

- Rust 1.89+ (for Bevy 0.18)

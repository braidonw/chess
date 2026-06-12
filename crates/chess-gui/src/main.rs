//! Bevy front-end for the chess engine: a draggable board backed by
//! `chess-core`'s legal move generation.
//!
//! Run with `cargo run -p chess-gui`. Pieces only move where the rules allow;
//! illegal drags snap back. This is the visual foundation we'll later hang
//! engine analysis and game review onto.

mod board_view;
mod puzzle_mode;
mod review_mode;
mod stockfish;
mod ui;

use bevy::prelude::*;
use bevy::window::WindowResolution;

fn main() {
    App::new()
        .add_plugins(
            DefaultPlugins.set(WindowPlugin {
                primary_window: Some(Window {
                    title: "Chess".into(),
                    resolution: WindowResolution::new(1180, 920),
                    ..default()
                }),
                ..default()
            }),
        )
        // A calm dark backdrop so the board pops.
        .insert_resource(ClearColor(Color::srgb(0.10, 0.10, 0.12)))
        .add_plugins(board_view::ChessBoardPlugin)
        .add_plugins(review_mode::ReviewPlugin)
        .add_plugins(puzzle_mode::PuzzlePlugin)
        .run();
}

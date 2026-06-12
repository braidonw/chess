//! Bevy-side glue for the Stockfish engine.
//!
//! Stockfish thinking is blocking, but Bevy's update loop must never block or
//! the window freezes. So the engine lives on its own thread that owns the
//! process; the UI sends it commands over a channel and later picks up the
//! chosen move from another channel, without ever waiting.
//!
//! Commands are processed in order. A strength change or new-game sent while
//! the engine is mid-think simply applies once the current search finishes —
//! the channel queues it.

use bevy::prelude::*;
use engine::Stockfish;
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::Mutex;
use std::thread;

/// How strong the engine should play.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Strength {
    /// Limit to roughly this Elo (Stockfish floor is ~1320).
    Elo(u32),
    /// Full strength, no limit.
    Max,
}

/// Milliseconds the engine spends choosing each move.
const MOVETIME_MS: u32 = 500;

/// A command for the engine worker thread.
enum Command {
    /// Find the best move for this FEN.
    Think(String),
    /// Change playing strength for subsequent moves.
    SetStrength(Strength),
    /// Reset the engine's internal game state.
    NewGame,
}

/// Handle to the engine worker thread. Insert as a Bevy resource.
#[derive(Resource)]
pub struct EngineLink {
    to_engine: Sender<Command>,
    // `Receiver` is `Send` but not `Sync`; a `Mutex` makes the resource `Sync`
    // as Bevy requires. Systems hold it exclusively, so the lock never contends.
    from_engine: Mutex<Receiver<Option<String>>>,
    /// True while a position is out for analysis.
    pub thinking: bool,
    /// False if Stockfish couldn't be launched — the app falls back to free play.
    pub available: bool,
}

impl EngineLink {
    /// Start the worker at an initial strength. If Stockfish can't be launched,
    /// returns a link with `available == false` and no thread, so the rest of
    /// the app degrades to human-vs-human rather than crashing.
    pub fn spawn(initial: Strength) -> EngineLink {
        let (to_engine, command_rx) = channel::<Command>();
        let (move_tx, from_engine) = channel::<Option<String>>();

        let available = match Stockfish::new() {
            Ok(mut engine) => {
                let _ = engine.new_game();
                apply_strength(&mut engine, initial);
                // The thread owns `engine`; dropping the channel ends the loop,
                // which drops `engine`, which quits the Stockfish process.
                thread::spawn(move || {
                    while let Ok(command) = command_rx.recv() {
                        match command {
                            Command::Think(fen) => {
                                let best = engine.best_move(&fen, MOVETIME_MS).ok().flatten();
                                if move_tx.send(best).is_err() {
                                    break;
                                }
                            }
                            Command::SetStrength(strength) => apply_strength(&mut engine, strength),
                            Command::NewGame => {
                                let _ = engine.new_game();
                            }
                        }
                    }
                });
                true
            }
            Err(err) => {
                warn!("Stockfish unavailable ({err}); playing without an engine.");
                false
            }
        };

        EngineLink {
            to_engine,
            from_engine: Mutex::new(from_engine),
            thinking: false,
            available,
        }
    }

    /// Ask the engine to analyze a position. No-op if it's unavailable.
    pub fn request(&mut self, fen: String) {
        if self.available && self.to_engine.send(Command::Think(fen)).is_ok() {
            self.thinking = true;
        }
    }

    /// Change playing strength, effective from the engine's next move.
    pub fn set_strength(&mut self, strength: Strength) {
        if self.available {
            let _ = self.to_engine.send(Command::SetStrength(strength));
        }
    }

    /// Tell the engine a fresh game has begun.
    pub fn new_game(&mut self) {
        if self.available {
            let _ = self.to_engine.send(Command::NewGame);
        }
    }

    /// Non-blocking check for a finished move.
    ///
    /// Returns `None` if the engine is still thinking, `Some(Some(uci))` for a
    /// chosen move, or `Some(None)` if there was no legal move to make.
    pub fn poll(&mut self) -> Option<Option<String>> {
        let receiver = self.from_engine.get_mut().expect("engine channel mutex");
        match receiver.try_recv() {
            Ok(best) => {
                self.thinking = false;
                Some(best)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.thinking = false;
                self.available = false;
                Some(None)
            }
        }
    }
}

fn apply_strength(engine: &mut Stockfish, strength: Strength) {
    let _ = match strength {
        Strength::Elo(elo) => engine.set_elo(elo),
        Strength::Max => engine.set_full_strength(),
    };
}

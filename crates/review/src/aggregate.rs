//! Aggregating many games into a strengths-and-weaknesses report for one
//! player.
//!
//! We analyse each game (as in [`crate::analysis`]) but keep only the player's
//! own moves, tagged with game phase and the position they were played from.
//! Pooling those across games surfaces patterns a single game can't: which
//! phase you bleed the most centipawns in, how you do with each color and time
//! control, your results by opening, and your worst individual moves — which
//! double as practice positions.

use chess_core::{parse_pgn, Board, Color, PieceType};
use engine::Stockfish;

use crate::analysis::{analyse_game, Judgment};
use crate::chesscom::ChessComGame;

/// Coarse game phase, decided by material and move number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Opening,
    Middlegame,
    Endgame,
}

impl Phase {
    pub const ALL: [Phase; 3] = [Phase::Opening, Phase::Middlegame, Phase::Endgame];
    pub fn label(self) -> &'static str {
        match self {
            Phase::Opening => "Opening",
            Phase::Middlegame => "Middlegame",
            Phase::Endgame => "Endgame",
        }
    }
}

/// The player's outcome in a game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Win,
    Loss,
    Draw,
}

/// One of the player's moves, with everything needed to judge and revisit it.
#[derive(Clone, Debug)]
pub struct PlayerMove {
    pub game_index: usize,
    pub fullmove: u32,
    pub phase: Phase,
    pub san: String,
    pub best_san: Option<String>,
    /// Engine's best move in UCI form — the puzzle solution.
    pub best_uci: Option<String>,
    pub judgment: Judgment,
    pub centipawn_loss: i32,
    /// FEN of the position the move was played from — a ready-made puzzle.
    pub fen_before: String,
}

/// Per-game context for grouping (color, result, opening, time control).
#[derive(Clone, Debug)]
pub struct GameMeta {
    pub white: String,
    pub black: String,
    pub url: String,
    pub date: String,
    pub time_class: String,
    pub opening: String,
    pub player_color: Color,
    pub outcome: Outcome,
}

/// The full data set behind a report: per-game context plus the player's moves.
pub struct PlayerReport {
    pub username: String,
    pub games: Vec<GameMeta>,
    pub moves: Vec<PlayerMove>,
}

/// Analyse a batch of the player's games into a [`PlayerReport`].
///
/// `progress(done, total)` is called per game (analysis is the slow part).
/// Games where the player isn't a participant, or that fail to parse, are
/// skipped.
pub fn build_report(
    engine: &mut Stockfish,
    username: &str,
    games: &[ChessComGame],
    movetime_ms: u32,
    mut progress: impl FnMut(usize, usize),
) -> std::io::Result<PlayerReport> {
    let user = username.trim().to_lowercase();
    let mut metas = Vec::new();
    let mut moves = Vec::new();

    for (game_index, game) in games.iter().enumerate() {
        progress(game_index, games.len());

        let Ok(mut parsed) = parse_pgn(&game.pgn) else {
            continue;
        };
        if parsed.is_empty() {
            continue;
        }
        let pgn = parsed.remove(0);
        let Ok(start) = pgn.start_position() else {
            continue;
        };

        // Which color is the player? Skip games they aren't in.
        let player_color = if game.white.to_lowercase() == user {
            Color::White
        } else if game.black.to_lowercase() == user {
            Color::Black
        } else {
            continue;
        };

        let review = analyse_game(engine, start, &pgn.moves, movetime_ms, |_, _| {})?;

        let game_meta_index = metas.len();
        metas.push(GameMeta {
            white: game.white.clone(),
            black: game.black.clone(),
            url: game.url.clone(),
            date: pgn.header("UTCDate").or(pgn.header("Date")).unwrap_or("?").to_string(),
            time_class: game.time_class.clone(),
            opening: opening_name(&pgn),
            player_color,
            outcome: outcome_for(&pgn.result, player_color),
        });

        // Walk the game, keeping the player's own moves.
        let mut board = start;
        for (ply, move_review) in review.moves.iter().enumerate() {
            let mover = if ply % 2 == 0 { Color::White } else { Color::Black };
            if mover == player_color {
                moves.push(PlayerMove {
                    game_index: game_meta_index,
                    fullmove: u32::from(board.fullmove_number),
                    phase: phase_of(&board),
                    san: move_review.san.clone(),
                    best_san: move_review.best_san.clone(),
                    best_uci: move_review.best_uci.clone(),
                    judgment: move_review.judgment,
                    centipawn_loss: move_review.centipawn_loss,
                    fen_before: board.to_fen(),
                });
            }
            board.make_move(pgn.moves[ply]);
        }
    }
    progress(games.len(), games.len());

    Ok(PlayerReport {
        username: user,
        games: metas,
        moves,
    })
}

impl PlayerReport {
    /// Render the human-readable strengths/weaknesses report.
    pub fn render(&self) -> String {
        use std::fmt::Write;
        let mut out = String::new();
        let n_games = self.games.len();
        let _ = writeln!(
            out,
            "Strengths & weaknesses for {} — {} games\n",
            self.username, n_games
        );
        if n_games == 0 || self.moves.is_empty() {
            out.push_str("No analysable games found.\n");
            return out;
        }

        // --- Record & overall ----------------------------------------------
        let (w, l, d) = self.record();
        let winrate = 100.0 * (w as f32 + 0.5 * d as f32) / n_games as f32;
        let _ = writeln!(out, "Record: {w}W / {l}L / {d}D  ({winrate:.0}% score)");
        let _ = writeln!(
            out,
            "Average centipawn loss: {:.0}  (lower is sharper; <30 is strong)",
            mean(self.moves.iter().map(|m| m.centipawn_loss))
        );
        let blunders = self.count(|m| m.judgment == Judgment::Blunder);
        let mistakes = self.count(|m| m.judgment == Judgment::Mistake);
        let _ = writeln!(
            out,
            "Blunders: {blunders} ({:.1}/game)   Mistakes: {mistakes} ({:.1}/game)",
            blunders as f32 / n_games as f32,
            mistakes as f32 / n_games as f32,
        );
        let _ = writeln!(out, "\nMove quality (your moves):");
        for j in [
            Judgment::Best,
            Judgment::Good,
            Judgment::Inaccuracy,
            Judgment::Mistake,
            Judgment::Blunder,
        ] {
            let pct = 100.0 * self.count(|m| m.judgment == j) as f32 / self.moves.len() as f32;
            let _ = writeln!(out, "  {:11} {:4.0}%", j.label(), pct);
        }

        // --- By phase ------------------------------------------------------
        let _ = writeln!(out, "\nBy phase (where you lose ground):");
        let mut worst_phase = (Phase::Opening, -1.0f32);
        for phase in Phase::ALL {
            let in_phase: Vec<_> = self.moves.iter().filter(|m| m.phase == phase).collect();
            if in_phase.is_empty() {
                continue;
            }
            let acpl = mean(in_phase.iter().map(|m| m.centipawn_loss));
            let blund = in_phase.iter().filter(|m| m.judgment == Judgment::Blunder).count();
            let _ = writeln!(
                out,
                "  {:11} avg loss {:4.0}   blunders {}",
                phase.label(),
                acpl,
                blund
            );
            if acpl > worst_phase.1 {
                worst_phase = (phase, acpl);
            }
        }
        let _ = writeln!(out, "  → weakest phase: {}", worst_phase.0.label());

        // --- By color ------------------------------------------------------
        let _ = writeln!(out, "\nBy color:");
        for color in [Color::White, Color::Black] {
            let games: Vec<_> = self.games.iter().filter(|g| g.player_color == color).collect();
            if games.is_empty() {
                continue;
            }
            let (cw, cl, cd) = record_of(&games);
            let acpl = mean(
                self.moves
                    .iter()
                    .filter(|m| self.games[m.game_index].player_color == color)
                    .map(|m| m.centipawn_loss),
            );
            let _ = writeln!(
                out,
                "  {:5} {cw}W/{cl}L/{cd}D   avg loss {:.0}",
                if color == Color::White { "White" } else { "Black" },
                acpl
            );
        }

        // --- By time control ----------------------------------------------
        let _ = writeln!(out, "\nBy time control:");
        for class in self.distinct(|g| g.time_class.clone()) {
            let games: Vec<_> = self.games.iter().filter(|g| g.time_class == class).collect();
            let (cw, cl, cd) = record_of(&games);
            let _ = writeln!(out, "  {:6} {cw}W/{cl}L/{cd}D", class);
        }

        // --- Openings ------------------------------------------------------
        let _ = writeln!(out, "\nMost-played openings:");
        let mut openings = self.distinct(|g| g.opening.clone());
        openings.sort_by_key(|o| std::cmp::Reverse(self.games.iter().filter(|g| &g.opening == o).count()));
        for opening in openings.into_iter().take(6) {
            let games: Vec<_> = self.games.iter().filter(|g| g.opening == opening).collect();
            let (cw, cl, cd) = record_of(&games);
            let _ = writeln!(out, "  {cw}W/{cl}L/{cd}D  {opening}");
        }

        // --- Worst moments (also: practice positions) ----------------------
        let _ = writeln!(out, "\nBiggest mistakes to review:");
        let mut worst: Vec<&PlayerMove> = self.moves.iter().collect();
        worst.sort_by_key(|m| std::cmp::Reverse(m.centipawn_loss));
        for m in worst.iter().take(8).filter(|m| m.judgment == Judgment::Blunder) {
            let g = &self.games[m.game_index];
            let best = m.best_san.as_deref().unwrap_or("?");
            let _ = writeln!(
                out,
                "  move {:>2}: played {:6} (lost {:.1})  better: {:6}  [{} vs {}]",
                m.fullmove,
                m.san,
                m.centipawn_loss as f32 / 100.0,
                best,
                g.white,
                g.black,
            );
        }

        out
    }

    fn record(&self) -> (usize, usize, usize) {
        record_of(&self.games.iter().collect::<Vec<_>>())
    }

    fn count(&self, pred: impl Fn(&PlayerMove) -> bool) -> usize {
        self.moves.iter().filter(|m| pred(m)).count()
    }

    /// Distinct values of a per-game key, in first-seen order.
    fn distinct(&self, key: impl Fn(&GameMeta) -> String) -> Vec<String> {
        let mut seen = Vec::new();
        for g in &self.games {
            let k = key(g);
            if !seen.contains(&k) {
                seen.push(k);
            }
        }
        seen
    }
}

fn record_of(games: &[&GameMeta]) -> (usize, usize, usize) {
    let mut w = 0;
    let mut l = 0;
    let mut d = 0;
    for g in games {
        match g.outcome {
            Outcome::Win => w += 1,
            Outcome::Loss => l += 1,
            Outcome::Draw => d += 1,
        }
    }
    (w, l, d)
}

fn mean(values: impl Iterator<Item = i32>) -> f32 {
    let mut sum = 0i64;
    let mut count = 0i64;
    for v in values {
        sum += v as i64;
        count += 1;
    }
    if count == 0 {
        0.0
    } else {
        sum as f32 / count as f32
    }
}

fn outcome_for(result: &str, player_color: Color) -> Outcome {
    match (result, player_color) {
        ("1-0", Color::White) | ("0-1", Color::Black) => Outcome::Win,
        ("1-0", Color::Black) | ("0-1", Color::White) => Outcome::Loss,
        _ => Outcome::Draw,
    }
}

/// Phase heuristic: low material → endgame; else the first ten moves are the
/// opening; everything between is the middlegame.
fn phase_of(board: &Board) -> Phase {
    if non_pawn_material(board) <= 13 {
        Phase::Endgame
    } else if board.fullmove_number <= 10 {
        Phase::Opening
    } else {
        Phase::Middlegame
    }
}

fn non_pawn_material(board: &Board) -> i32 {
    let mut total = 0;
    for color in [Color::White, Color::Black] {
        for (kind, points) in [
            (PieceType::Knight, 3),
            (PieceType::Bishop, 3),
            (PieceType::Rook, 5),
            (PieceType::Queen, 9),
        ] {
            total += points * board.pieces(color, kind).count() as i32;
        }
    }
    total
}

/// Pull a readable opening name from Chess.com's `ECOUrl`, falling back to the
/// `ECO` code.
fn opening_name(pgn: &chess_core::PgnGame) -> String {
    if let Some(url) = pgn.header("ECOUrl") {
        if let Some(segment) = url.rsplit('/').next() {
            if !segment.is_empty() {
                return segment.replace('-', " ");
            }
        }
    }
    pgn.header("ECO").unwrap_or("Unknown").to_string()
}

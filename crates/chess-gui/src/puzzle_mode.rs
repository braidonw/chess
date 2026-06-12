//! Puzzle mode: practice against your own blunders.
//!
//! It analyses your recent Chess.com games (same pipeline as the report),
//! pulls out the positions where you blundered, and presents each as a puzzle:
//! the position is set up with you to move, and you have to find the move the
//! engine preferred. Get it right and move on; get it wrong and retry or reveal.
//!
//! The board is the shared one from `board_view`; we drive it via [`Game`] and
//! handle dragging here (a small, self-contained version of the play-mode drag).

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Mutex;
use std::thread;

use chess_core::{legal_moves, Board, Color as ChessColor, Move, PieceType, Square};
use engine::Stockfish;
use review::{build_report, recent_games, Judgment};

use crate::board_view::{
    cursor_world_position, square_at, square_center, AppMode, Game, NeedsRedraw, Perspective,
    PieceView,
};
use crate::ui::{spawn_button, spawn_text, ACCENT, BAD, GOOD, MUTED, PANEL_BG, TEXT};

/// Games to analyse when hunting for blunders, engine time per position, and
/// the most puzzles to keep (biggest blunders first).
const GAMES_TO_SCAN: usize = 8;
const MOVETIME_MS: u32 = 130;
const MAX_PUZZLES: usize = 12;
/// Lift a dragged piece above the rest.
const Z_DRAGGED: f32 = 2.0;

pub struct PuzzlePlugin;

impl Plugin for PuzzlePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<PuzzleData>()
            .init_resource::<PuzzleJobs>()
            .init_resource::<PuzzleDrag>()
            .init_resource::<PuzzleDirty>()
            .add_systems(OnEnter(AppMode::Puzzle), enter_puzzle)
            .add_systems(OnExit(AppMode::Puzzle), exit_puzzle)
            .add_systems(
                Update,
                (
                    puzzle_text_input,
                    handle_puzzle_buttons,
                    poll_generation,
                    puzzle_input,
                    puzzle_drag_follow,
                    rebuild_panel,
                )
                    .run_if(in_state(AppMode::Puzzle)),
            );
    }
}

// --- State ------------------------------------------------------------------

enum Phase {
    Input,
    Loading { done: usize, total: usize },
    Solving,
    NoPuzzles,
    Finished,
    Error(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Unsolved,
    Correct,
    Revealed,
}

struct Puzzle {
    board: Board,
    side: ChessColor,
    solution: Move,
    solution_san: String,
    your_san: String,
    context: String,
}

#[derive(Resource)]
struct PuzzleData {
    phase: Phase,
    username: String,
    puzzles: Vec<Puzzle>,
    index: usize,
    solved: usize,
    attempts: u32,
    status: Status,
    feedback: String,
}

impl Default for PuzzleData {
    fn default() -> PuzzleData {
        PuzzleData {
            phase: Phase::Input,
            username: String::new(),
            puzzles: Vec::new(),
            index: 0,
            solved: 0,
            attempts: 0,
            status: Status::Unsolved,
            feedback: String::new(),
        }
    }
}

impl PuzzleData {
    fn current(&self) -> Option<&Puzzle> {
        self.puzzles.get(self.index)
    }
}

/// Raw puzzle data shipped from the worker thread (parsed into `Puzzle` on
/// arrival, on the main thread).
struct RawPuzzle {
    fen: String,
    solution_uci: String,
    solution_san: String,
    your_san: String,
    context: String,
    loss: i32,
}

enum GenMsg {
    Progress(usize, usize),
    Done(Vec<RawPuzzle>),
    Failed(String),
}

#[derive(Resource, Default)]
struct PuzzleJobs {
    gen: Option<Mutex<Receiver<GenMsg>>>,
}

#[derive(Resource, Default)]
struct PuzzleDrag {
    entity: Option<Entity>,
    from: Option<Square>,
}

#[derive(Resource, Default)]
struct PuzzleDirty(bool);

// --- Components --------------------------------------------------------------

#[derive(Component)]
struct PuzzleUi;
#[derive(Component)]
struct PuzzlePanel;

#[derive(Component, Clone, Copy)]
enum PuzzleButton {
    Load,
    Reveal,
    Next,
    Skip,
    Restart,
    Back,
}

// --- Enter / exit -----------------------------------------------------------

fn enter_puzzle(mut commands: Commands, mut dirty: ResMut<PuzzleDirty>) {
    let root = commands
        .spawn((
            PuzzleUi,
            Node {
                position_type: PositionType::Absolute,
                right: Val::Px(0.0),
                top: Val::Px(0.0),
                width: Val::Px(360.0),
                height: Val::Percent(100.0),
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(8.0),
                padding: UiRect::all(Val::Px(16.0)),
                ..default()
            },
            BackgroundColor(PANEL_BG),
        ))
        .id();
    spawn_text(&mut commands, root, "Puzzles from your blunders", 20.0, Color::srgb(0.86, 0.88, 0.93));
    commands.spawn((
        PuzzlePanel,
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(6.0),
            flex_grow: 1.0,
            ..default()
        },
        ChildOf(root),
    ));
    spawn_button(&mut commands, root, "Back to Play", PuzzleButton::Back, 130.0, ACCENT);
    dirty.0 = true;
}

fn exit_puzzle(
    mut commands: Commands,
    puzzle_ui: Query<Entity, With<PuzzleUi>>,
    mut drag: ResMut<PuzzleDrag>,
) {
    for entity in &puzzle_ui {
        commands.entity(entity).despawn();
    }
    drag.entity = None;
    drag.from = None;
}

// --- Generation -------------------------------------------------------------

fn puzzle_text_input(
    keys: Res<ButtonInput<KeyCode>>,
    mut data: ResMut<PuzzleData>,
    mut jobs: ResMut<PuzzleJobs>,
    mut dirty: ResMut<PuzzleDirty>,
) {
    if !matches!(
        data.phase,
        Phase::Input | Phase::Error(_) | Phase::NoPuzzles | Phase::Finished
    ) {
        return;
    }
    let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    for key in keys.get_just_pressed() {
        match key {
            KeyCode::Backspace => {
                data.username.pop();
                dirty.0 = true;
            }
            KeyCode::Enter | KeyCode::NumpadEnter => {
                if !data.username.trim().is_empty() {
                    start_generation(&mut data, &mut jobs);
                    dirty.0 = true;
                }
            }
            other => {
                if let Some(c) = key_to_char(*other, shift) {
                    if data.username.len() < 30 {
                        data.username.push(c);
                        dirty.0 = true;
                    }
                }
            }
        }
    }
}

fn start_generation(data: &mut PuzzleData, jobs: &mut PuzzleJobs) {
    let user = data.username.trim().to_string();
    data.phase = Phase::Loading { done: 0, total: GAMES_TO_SCAN };
    data.puzzles.clear();
    data.index = 0;
    data.solved = 0;

    let (tx, rx) = channel();
    thread::spawn(move || {
        let games = match recent_games(&user, GAMES_TO_SCAN) {
            Ok(g) => g,
            Err(e) => {
                let _ = tx.send(GenMsg::Failed(e.to_string()));
                return;
            }
        };
        let mut engine = match Stockfish::new() {
            Ok(e) => e,
            Err(e) => {
                let _ = tx.send(GenMsg::Failed(e.to_string()));
                return;
            }
        };
        let progress_tx = tx.clone();
        let report = build_report(&mut engine, &user, &games, MOVETIME_MS, |done, total| {
            let _ = progress_tx.send(GenMsg::Progress(done, total));
        });
        let report = match report {
            Ok(r) => r,
            Err(e) => {
                let _ = tx.send(GenMsg::Failed(e.to_string()));
                return;
            }
        };

        // Keep blunders with a known solution; biggest first.
        let mut raws: Vec<RawPuzzle> = report
            .moves
            .iter()
            .filter(|m| m.judgment == Judgment::Blunder)
            .filter_map(|m| {
                let solution_uci = m.best_uci.clone()?;
                let game = &report.games[m.game_index];
                let opponent = if game.player_color == ChessColor::White {
                    &game.black
                } else {
                    &game.white
                };
                Some(RawPuzzle {
                    fen: m.fen_before.clone(),
                    solution_uci,
                    solution_san: m.best_san.clone().unwrap_or_default(),
                    your_san: m.san.clone(),
                    context: format!("your move {} vs {}", m.fullmove, opponent),
                    loss: m.centipawn_loss,
                })
            })
            .collect();
        raws.sort_by_key(|r| std::cmp::Reverse(r.loss));
        raws.truncate(MAX_PUZZLES);

        let _ = tx.send(GenMsg::Done(raws));
    });
    jobs.gen = Some(Mutex::new(rx));
}

#[allow(clippy::too_many_arguments)]
fn poll_generation(
    mut data: ResMut<PuzzleData>,
    mut jobs: ResMut<PuzzleJobs>,
    mut dirty: ResMut<PuzzleDirty>,
    mut game: ResMut<Game>,
    mut redraw: ResMut<NeedsRedraw>,
    mut perspective: ResMut<Perspective>,
) {
    let mut messages = Vec::new();
    if let Some(rx) = &jobs.gen {
        let guard = rx.lock().expect("gen mutex");
        loop {
            match guard.try_recv() {
                Ok(msg) => messages.push(msg),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
    }
    for msg in messages {
        match msg {
            GenMsg::Progress(done, total) => data.phase = Phase::Loading { done, total },
            GenMsg::Failed(e) => {
                data.phase = Phase::Error(e);
                jobs.gen = None;
            }
            GenMsg::Done(raws) => {
                jobs.gen = None;
                data.puzzles = raws.into_iter().filter_map(build_puzzle).collect();
                if data.puzzles.is_empty() {
                    data.phase = Phase::NoPuzzles;
                } else {
                    data.phase = Phase::Solving;
                    data.index = 0;
                    load_current(&mut data, &mut game, &mut redraw, &mut perspective);
                }
            }
        }
        dirty.0 = true;
    }
}

/// Parse a raw puzzle into a usable one (resolving the solution against the
/// board); discard any that don't parse.
fn build_puzzle(raw: RawPuzzle) -> Option<Puzzle> {
    let board = Board::from_fen(&raw.fen).ok()?;
    let solution = legal_moves(&board)
        .into_iter()
        .find(|m| m.to_uci() == raw.solution_uci)?;
    Some(Puzzle {
        side: board.side_to_move,
        board,
        solution,
        solution_san: raw.solution_san,
        your_san: raw.your_san,
        context: raw.context,
    })
}

/// Show the current puzzle's position and reset per-puzzle state.
fn load_current(
    data: &mut PuzzleData,
    game: &mut Game,
    redraw: &mut NeedsRedraw,
    perspective: &mut Perspective,
) {
    data.status = Status::Unsolved;
    data.attempts = 0;
    data.feedback.clear();
    if let Some(puzzle) = data.puzzles.get(data.index) {
        game.board = puzzle.board;
        game.last_move = None;
        perspective.0 = puzzle.side;
        redraw.0 = true;
    }
}

// --- Buttons & navigation ---------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn handle_puzzle_buttons(
    buttons: Query<(&Interaction, &PuzzleButton), Changed<Interaction>>,
    mut data: ResMut<PuzzleData>,
    mut jobs: ResMut<PuzzleJobs>,
    mut dirty: ResMut<PuzzleDirty>,
    mut next_mode: ResMut<NextState<AppMode>>,
    mut game: ResMut<Game>,
    mut redraw: ResMut<NeedsRedraw>,
    mut perspective: ResMut<Perspective>,
) {
    for (interaction, button) in &buttons {
        if *interaction != Interaction::Pressed {
            continue;
        }
        match button {
            PuzzleButton::Back => {
                next_mode.set(AppMode::Play);
                return;
            }
            PuzzleButton::Load | PuzzleButton::Restart => {
                if !data.username.trim().is_empty() {
                    start_generation(&mut data, &mut jobs);
                    dirty.0 = true;
                }
            }
            PuzzleButton::Reveal => {
                reveal_solution(&mut data, &mut game, &mut redraw);
                dirty.0 = true;
            }
            PuzzleButton::Next | PuzzleButton::Skip => {
                advance(&mut data, &mut game, &mut redraw, &mut perspective);
                dirty.0 = true;
            }
        }
    }
}

fn reveal_solution(data: &mut PuzzleData, game: &mut Game, redraw: &mut NeedsRedraw) {
    if let Some(puzzle) = data.current() {
        let mut board = puzzle.board;
        board.make_move(puzzle.solution);
        let last = puzzle.solution;
        let san = puzzle.solution_san.clone();
        game.board = board;
        game.last_move = Some(last);
        redraw.0 = true;
        data.status = Status::Revealed;
        data.feedback = format!("Solution: {san}");
    }
}

fn advance(
    data: &mut PuzzleData,
    game: &mut Game,
    redraw: &mut NeedsRedraw,
    perspective: &mut Perspective,
) {
    if data.index + 1 >= data.puzzles.len() {
        data.phase = Phase::Finished;
    } else {
        data.index += 1;
        load_current(data, game, redraw, perspective);
    }
}

// --- Solving: board dragging ------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn puzzle_input(
    mouse: Res<ButtonInput<MouseButton>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    cameras: Query<(&Camera, &GlobalTransform)>,
    mut data: ResMut<PuzzleData>,
    mut drag: ResMut<PuzzleDrag>,
    mut game: ResMut<Game>,
    mut redraw: ResMut<NeedsRedraw>,
    mut dirty: ResMut<PuzzleDirty>,
    perspective: Res<Perspective>,
    mut pieces: Query<(Entity, &mut Transform), With<PieceView>>,
) {
    if !matches!(data.phase, Phase::Solving) || data.status != Status::Unsolved {
        return;
    }
    let cursor = cursor_world_position(&windows, &cameras);

    // Pick up.
    if mouse.just_pressed(MouseButton::Left) && drag.entity.is_none() {
        let Some(square) = cursor.and_then(|p| square_at(p, perspective.0)) else {
            return;
        };
        let Some(piece) = game.board.piece_at(square) else {
            return;
        };
        if piece.color != game.board.side_to_move {
            return;
        }
        let (cx, cy) = square_center(square, perspective.0);
        let Some(entity) = pieces
            .iter()
            .find(|(_, xf)| (xf.translation.x - cx).abs() < 1.0 && (xf.translation.y - cy).abs() < 1.0)
            .map(|(e, _)| e)
        else {
            return;
        };
        if let Ok((_, mut xf)) = pieces.get_mut(entity) {
            xf.translation.z = Z_DRAGGED;
        }
        drag.entity = Some(entity);
        drag.from = Some(square);
        return;
    }

    // Drop.
    if mouse.just_released(MouseButton::Left) {
        let (Some(_entity), Some(from)) = (drag.entity.take(), drag.from.take()) else {
            return;
        };
        if let Some(to) = cursor.and_then(|p| square_at(p, perspective.0)) {
            if let Some(mv) = pick_move(&game.board, from, to) {
                check_answer(&mut data, mv, &mut game);
            }
        }
        redraw.0 = true; // snap back (or show the played solution)
        dirty.0 = true;
    }
}

/// Choose the legal move for a from/to drag, preferring an exact match to the
/// puzzle solution, then a queen promotion, then any.
fn pick_move(board: &Board, from: Square, to: Square) -> Option<Move> {
    let candidates: Vec<Move> = legal_moves(board)
        .into_iter()
        .filter(|m| m.from == from && m.to == to)
        .collect();
    candidates
        .iter()
        .find(|m| m.promotion() == Some(PieceType::Queen))
        .or_else(|| candidates.first())
        .copied()
}

fn check_answer(data: &mut PuzzleData, played: Move, game: &mut Game) {
    let Some(puzzle) = data.current() else {
        return;
    };
    if played.to_uci() == puzzle.solution.to_uci() {
        let san = puzzle.solution_san.clone();
        let mut board = puzzle.board;
        board.make_move(puzzle.solution);
        game.board = board;
        game.last_move = Some(puzzle.solution);
        data.status = Status::Correct;
        data.solved += 1;
        data.feedback = format!("Correct! {san}");
    } else {
        data.attempts += 1;
        data.feedback = "Not the best move — try again.".to_string();
    }
}

fn puzzle_drag_follow(
    drag: Res<PuzzleDrag>,
    windows: Query<&Window, With<PrimaryWindow>>,
    cameras: Query<(&Camera, &GlobalTransform)>,
    mut pieces: Query<&mut Transform, With<PieceView>>,
) {
    let Some(entity) = drag.entity else {
        return;
    };
    let Some(pos) = cursor_world_position(&windows, &cameras) else {
        return;
    };
    if let Ok(mut xf) = pieces.get_mut(entity) {
        xf.translation.x = pos.x;
        xf.translation.y = pos.y;
    }
}

// --- Panel UI ---------------------------------------------------------------

fn rebuild_panel(
    mut commands: Commands,
    mut dirty: ResMut<PuzzleDirty>,
    data: Res<PuzzleData>,
    panel: Query<Entity, With<PuzzlePanel>>,
    children: Query<&Children>,
) {
    if !dirty.0 {
        return;
    }
    dirty.0 = false;
    let Ok(panel) = panel.single() else {
        return;
    };
    if let Ok(kids) = children.get(panel) {
        for &child in kids {
            commands.entity(child).despawn();
        }
    }

    match &data.phase {
        Phase::Input => build_input(&mut commands, panel, &data),
        Phase::Loading { done, total } => {
            spawn_text(&mut commands, panel, "Finding your mistakes...", 16.0, TEXT);
            spawn_text(
                &mut commands,
                panel,
                &format!("analysing game {done}/{total}"),
                14.0,
                MUTED,
            );
        }
        Phase::Solving => build_solving(&mut commands, panel, &data),
        Phase::NoPuzzles => {
            spawn_text(&mut commands, panel, "No blunders found — nicely played!", 15.0, GOOD);
            spawn_text(&mut commands, panel, "Try a different name:", 13.0, MUTED);
            build_input(&mut commands, panel, &data);
        }
        Phase::Finished => {
            spawn_text(
                &mut commands,
                panel,
                &format!("Done! Solved {}/{}.", data.solved, data.puzzles.len()),
                17.0,
                GOOD,
            );
            spawn_button(&mut commands, panel, "Again", PuzzleButton::Restart, 90.0, ACCENT);
        }
        Phase::Error(e) => {
            spawn_text(&mut commands, panel, &format!("Error: {e}"), 15.0, BAD);
            build_input(&mut commands, panel, &data);
        }
    }
}

fn build_input(commands: &mut Commands, panel: Entity, data: &PuzzleData) {
    spawn_text(commands, panel, "Chess.com username:", 15.0, MUTED);
    let shown = if data.username.is_empty() {
        "_".to_string()
    } else {
        format!("{}_", data.username)
    };
    spawn_text(commands, panel, &shown, 20.0, TEXT);
    spawn_button(commands, panel, "Find puzzles", PuzzleButton::Load, 130.0, ACCENT);
    spawn_text(commands, panel, "(or press Enter)", 12.0, MUTED);
}

fn build_solving(commands: &mut Commands, panel: Entity, data: &PuzzleData) {
    let Some(puzzle) = data.current() else {
        return;
    };
    spawn_text(
        commands,
        panel,
        &format!("Puzzle {}/{}   Solved {}", data.index + 1, data.puzzles.len(), data.solved),
        16.0,
        TEXT,
    );
    spawn_text(commands, panel, &puzzle.context, 13.0, MUTED);
    let to_move = if puzzle.side == ChessColor::White { "White" } else { "Black" };
    spawn_text(commands, panel, &format!("{to_move} to move — find the best move."), 15.0, TEXT);

    if !data.feedback.is_empty() {
        let color = match data.status {
            Status::Correct => GOOD,
            Status::Revealed => MUTED,
            Status::Unsolved => BAD,
        };
        spawn_text(commands, panel, &data.feedback, 16.0, color);
    }

    // Action buttons appropriate to the state.
    match data.status {
        Status::Unsolved => {
            if data.attempts >= 2 {
                spawn_button(commands, panel, "Reveal", PuzzleButton::Reveal, 90.0, Color::srgb(0.40, 0.34, 0.22));
            }
        }
        Status::Correct | Status::Revealed => {
            spawn_button(commands, panel, "Next puzzle", PuzzleButton::Next, 130.0, ACCENT);
        }
    }
    spawn_button(commands, panel, "Skip", PuzzleButton::Skip, 90.0, Color::srgb(0.24, 0.26, 0.32));
}

fn key_to_char(key: KeyCode, shift: bool) -> Option<char> {
    let name = format!("{key:?}");
    if let Some(letter) = name.strip_prefix("Key") {
        if letter.len() == 1 {
            return letter.chars().next().map(|c| c.to_ascii_lowercase());
        }
    }
    if let Some(digit) = name.strip_prefix("Digit") {
        if digit.len() == 1 {
            return digit.chars().next();
        }
    }
    match key {
        KeyCode::Minus => Some(if shift { '_' } else { '-' }),
        _ => None,
    }
}

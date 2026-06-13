//! Review mode: import games from Chess.com and walk through them with
//! Stockfish analysis.
//!
//! Flow: type a username → fetch recent games → pick one → analyse it on a
//! background thread (progress shown) → step through it on the board with an
//! eval bar, per-move judgments, and the engine's better moves.
//!
//! The board itself is the shared one from `board_view`; we drive it by writing
//! the current position into [`Game`] and flagging a redraw. All review UI
//! lives in a right-hand panel that is rebuilt from [`ReviewState`] whenever it
//! changes (flagged via [`PanelDirty`]).

use bevy::prelude::*;
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Mutex;
use std::thread;

use chess_core::{legal_moves, parse_pgn, san, Board, Color as ChessColor, Move};
use engine::Stockfish;
use review::{analyse_game, explain_move, recent_games, ChessComGame, GameReview, Judgment, MoveContext};

use crate::board_view::{AppMode, BoardInput, Game, NeedsRedraw, Perspective};
use crate::ui::{
    any_pressed as pressed, spawn_button, spawn_text, ACCENT, BAD, GOOD, MUTED, PANEL_BG, TEXT,
};

/// Engine think-time per position when reviewing (ms). Lower = faster review.
const ANALYSIS_MOVETIME_MS: u32 = 180;
/// How many games to fetch, and how many move rows to show around the current.
const GAMES_TO_FETCH: usize = 20;
const MOVE_WINDOW: usize = 9;
/// Claude model used for move explanations.
const EXPLAIN_MODEL: &str = "claude-opus-4-8";

pub struct ReviewPlugin;

impl Plugin for ReviewPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ReviewState>()
            .init_resource::<Jobs>()
            .init_resource::<PanelDirty>()
            .add_systems(OnEnter(AppMode::Review), enter_review)
            .add_systems(OnExit(AppMode::Review), exit_review)
            .add_systems(
                Update,
                (
                    text_input,
                    handle_review_buttons,
                    nav_keys,
                    review_board_input,
                    apply_review_move,
                    poll_fetch,
                    poll_analysis,
                    poll_explanation,
                    rebuild_panel,
                )
                    .run_if(in_state(AppMode::Review)),
            );
    }
}

// --- State ------------------------------------------------------------------

/// Where the review flow currently is.
enum Phase {
    /// Typing a username.
    Input,
    /// Fetching the user's games.
    Loading,
    /// Choosing which game to review.
    Picking,
    /// Analysing the chosen game.
    Analysing { done: usize, total: usize },
    /// Stepping through an analysed game.
    Walkthrough,
    /// Something went wrong; show a message and let the user retry.
    Error(String),
}

#[derive(Resource)]
struct ReviewState {
    phase: Phase,
    username: String,
    games: Vec<ChessComGame>,
    /// Loaded game, once one is chosen:
    title: String,
    /// Which color the user played (orients the board).
    user_color: ChessColor,
    boards: Vec<Board>,
    moves: Vec<Move>,
    review: Option<GameReview>,
    ply: usize,
    /// An analysis line the user is exploring off the mainline, if any.
    exploring: Option<Variation>,
    /// AI explanation of the current move (reset when the ply changes).
    explanation: Explanation,
}

/// A side line the user is playing out from a mainline position — either by
/// moving pieces on the board or by loading the engine's recommended line. The
/// board shows `boards[view - 1]`; `view` walks the (possibly pre-filled) line.
struct Variation {
    /// The mainline ply this line branches from.
    base_ply: usize,
    /// Positions after each half-move of the line.
    boards: Vec<Board>,
    moves: Vec<Move>,
    sans: Vec<String>,
    /// How many half-moves into the line are currently shown (1..=boards.len()).
    view: usize,
}

impl Variation {
    fn current_board(&self) -> Board {
        self.boards[self.view - 1]
    }
    fn current_move(&self) -> Move {
        self.moves[self.view - 1]
    }
}

/// State of the on-demand AI explanation for the current move.
enum Explanation {
    Idle,
    Loading,
    Ready(String),
    Failed(String),
}

impl Default for ReviewState {
    fn default() -> ReviewState {
        ReviewState {
            phase: Phase::Input,
            username: String::new(),
            games: Vec::new(),
            title: String::new(),
            user_color: ChessColor::White,
            boards: Vec::new(),
            moves: Vec::new(),
            review: None,
            ply: 0,
            exploring: None,
            explanation: Explanation::Idle,
        }
    }
}

impl ReviewState {
    fn last_ply(&self) -> usize {
        self.boards.len().saturating_sub(1)
    }
}

/// Background fetch/analysis channels, polled each frame. `Mutex` makes the
/// (`Send` but not `Sync`) receivers usable as a Bevy resource.
#[derive(Resource, Default)]
struct Jobs {
    fetch: Option<Mutex<Receiver<Result<Vec<ChessComGame>, String>>>>,
    analysis: Option<Mutex<Receiver<AnalysisMsg>>>,
    explain: Option<Mutex<Receiver<Result<String, String>>>>,
}

enum AnalysisMsg {
    Progress(usize, usize),
    Done(Box<GameReview>),
    Failed(String),
}

/// Set when the review panel needs rebuilding from [`ReviewState`].
#[derive(Resource, Default)]
struct PanelDirty(bool);

// --- Components --------------------------------------------------------------

#[derive(Component)]
struct ReviewUi;
#[derive(Component)]
struct ReviewPanel;
#[derive(Component)]
struct BackButton;
#[derive(Component)]
struct LoadButton;
#[derive(Component)]
struct GameButton(usize);
#[derive(Component)]
struct NavButton(Nav);
#[derive(Component)]
struct ExplainButton;
#[derive(Component)]
struct RePickButton;
/// Load the engine's recommended line as an exploration variation.
#[derive(Component)]
struct FollowLineButton;
/// Leave the current exploration line and return to the mainline.
#[derive(Component)]
struct ExitLineButton;

#[derive(Clone, Copy)]
enum Nav {
    Start,
    Prev,
    Next,
    End,
}

// --- Enter / exit -----------------------------------------------------------

fn enter_review(mut commands: Commands, mut dirty: ResMut<PanelDirty>) {
    let root = commands
        .spawn((
            ReviewUi,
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

    spawn_text(&mut commands, root, "Review games", 22.0, Color::srgb(0.86, 0.88, 0.93));

    // Content container, rebuilt per phase; grows to fill the panel.
    commands.spawn((
        ReviewPanel,
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(6.0),
            flex_grow: 1.0,
            ..default()
        },
        ChildOf(root),
    ));

    let back = spawn_button(
        &mut commands,
        root,
        "Back to Play",
        BackButton,
        130.0,
        Color::srgb(0.20, 0.38, 0.55),
    );
    let _ = back;

    dirty.0 = true;
}

fn exit_review(mut commands: Commands, review_ui: Query<Entity, With<ReviewUi>>) {
    for entity in &review_ui {
        commands.entity(entity).despawn();
    }
}

// --- Input ------------------------------------------------------------------

fn text_input(
    keys: Res<ButtonInput<KeyCode>>,
    mut state: ResMut<ReviewState>,
    mut jobs: ResMut<Jobs>,
    mut dirty: ResMut<PanelDirty>,
) {
    if !matches!(state.phase, Phase::Input | Phase::Error(_)) {
        return;
    }
    let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    for key in keys.get_just_pressed() {
        match key {
            KeyCode::Backspace => {
                state.username.pop();
                dirty.0 = true;
            }
            KeyCode::Enter | KeyCode::NumpadEnter => {
                if !state.username.trim().is_empty() {
                    start_fetch(&mut state, &mut jobs);
                    dirty.0 = true;
                }
            }
            other => {
                if let Some(c) = key_to_char(*other, shift) {
                    if state.username.len() < 30 {
                        state.username.push(c);
                        dirty.0 = true;
                    }
                }
            }
        }
    }
}

fn start_fetch(state: &mut ReviewState, jobs: &mut Jobs) {
    let user = state.username.trim().to_string();
    state.phase = Phase::Loading;
    let (tx, rx) = channel();
    thread::spawn(move || {
        let _ = tx.send(recent_games(&user, GAMES_TO_FETCH).map_err(|e| e.to_string()));
    });
    jobs.fetch = Some(Mutex::new(rx));
}

fn poll_fetch(mut state: ResMut<ReviewState>, mut jobs: ResMut<Jobs>, mut dirty: ResMut<PanelDirty>) {
    let received = match &jobs.fetch {
        Some(rx) => match rx.lock().expect("fetch mutex").try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("fetch failed".into())),
        },
        None => None,
    };
    if let Some(result) = received {
        jobs.fetch = None;
        match result {
            Ok(games) => {
                state.games = games;
                state.phase = Phase::Picking;
            }
            Err(e) => state.phase = Phase::Error(e),
        }
        dirty.0 = true;
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_review_buttons(
    mut state: ResMut<ReviewState>,
    mut jobs: ResMut<Jobs>,
    mut dirty: ResMut<PanelDirty>,
    mut next_mode: ResMut<NextState<AppMode>>,
    mut game: ResMut<Game>,
    mut redraw: ResMut<NeedsRedraw>,
    mut perspective: ResMut<Perspective>,
    back: Query<&Interaction, (Changed<Interaction>, With<BackButton>)>,
    load: Query<&Interaction, (Changed<Interaction>, With<LoadButton>)>,
    game_buttons: Query<(&Interaction, &GameButton), Changed<Interaction>>,
    nav_buttons: Query<(&Interaction, &NavButton), Changed<Interaction>>,
    explain: Query<&Interaction, (Changed<Interaction>, With<ExplainButton>)>,
    repick: Query<&Interaction, (Changed<Interaction>, With<RePickButton>)>,
    follow: Query<&Interaction, (Changed<Interaction>, With<FollowLineButton>)>,
    exit_line: Query<&Interaction, (Changed<Interaction>, With<ExitLineButton>)>,
) {
    if pressed(back.iter()) {
        next_mode.set(AppMode::Play);
        return;
    }
    if pressed(repick.iter()) {
        // Return to the (cached) game list to review a different game.
        state.phase = Phase::Picking;
        state.exploring = None;
        state.explanation = Explanation::Idle;
        dirty.0 = true;
    }
    if pressed(follow.iter()) {
        follow_engine_line(&mut state);
        show_position(&state, &mut game, &mut redraw);
        dirty.0 = true;
    }
    if pressed(exit_line.iter()) {
        state.exploring = None;
        show_position(&state, &mut game, &mut redraw);
        dirty.0 = true;
    }
    if pressed(explain.iter()) {
        start_explanation(&mut state, &mut jobs);
        dirty.0 = true;
    }
    if pressed(load.iter()) && !state.username.trim().is_empty() {
        start_fetch(&mut state, &mut jobs);
        dirty.0 = true;
    }
    for (interaction, button) in &game_buttons {
        if *interaction == Interaction::Pressed {
            start_analysis(button.0, &mut state, &mut jobs, &mut perspective);
            show_position(&state, &mut game, &mut redraw);
            dirty.0 = true;
        }
    }
    for (interaction, nav) in &nav_buttons {
        if *interaction == Interaction::Pressed {
            apply_nav(nav.0, &mut state);
            show_position(&state, &mut game, &mut redraw);
            dirty.0 = true;
        }
    }
}

/// Enable click-to-move on the review board only while stepping through a game,
/// so the user can play out their own analysis lines.
fn review_board_input(state: Res<ReviewState>, mut input: ResMut<BoardInput>) {
    input.enabled = matches!(state.phase, Phase::Walkthrough);
    input.locked_color = None;
}

/// Apply a move the user played on the review board, branching (or extending) an
/// exploration line off the current position.
fn apply_review_move(
    mut input: ResMut<BoardInput>,
    mut state: ResMut<ReviewState>,
    mut game: ResMut<Game>,
    mut redraw: ResMut<NeedsRedraw>,
    mut dirty: ResMut<PanelDirty>,
) {
    let Some(mv) = input.completed.take() else {
        return;
    };
    if !matches!(state.phase, Phase::Walkthrough) {
        return;
    }
    // The move is legal on whatever position the board is showing.
    let base = match &state.exploring {
        Some(v) => v.current_board(),
        None => match state.boards.get(state.ply) {
            Some(board) => *board,
            None => return,
        },
    };
    let move_san = san(&base, mv);
    let mut next = base;
    next.make_move(mv);

    match &mut state.exploring {
        Some(v) => {
            // Truncate anything ahead of where we are, then append the new move.
            v.boards.truncate(v.view);
            v.moves.truncate(v.view);
            v.sans.truncate(v.view);
            v.boards.push(next);
            v.moves.push(mv);
            v.sans.push(move_san);
            v.view += 1;
        }
        None => {
            state.exploring = Some(Variation {
                base_ply: state.ply,
                boards: vec![next],
                moves: vec![mv],
                sans: vec![move_san],
                view: 1,
            });
        }
    }
    state.explanation = Explanation::Idle;
    show_position(&state, &mut game, &mut redraw);
    dirty.0 = true;
}

/// Load the engine's recommended line for the current move as an exploration
/// variation, ready to step through with the nav controls.
fn follow_engine_line(state: &mut ReviewState) {
    let Some(review) = &state.review else {
        return;
    };
    // The recommended line belongs to the move that produced the current ply.
    let Some(idx) = state.ply.checked_sub(1) else {
        return;
    };
    let (Some(mr), Some(start)) = (review.moves.get(idx), state.boards.get(idx)) else {
        return;
    };
    if mr.best_line.is_empty() {
        return;
    }

    // Replay the SAN line against the board to recover the moves.
    let start = *start;
    let mut board = start;
    let mut boards = Vec::new();
    let mut moves = Vec::new();
    let mut sans = Vec::new();
    for want in &mr.best_line {
        let Some(mv) = legal_moves(&board)
            .into_iter()
            .find(|m| san(&board, *m) == *want)
        else {
            break;
        };
        board.make_move(mv);
        boards.push(board);
        moves.push(mv);
        sans.push(want.clone());
    }
    if boards.is_empty() {
        return;
    }
    state.exploring = Some(Variation {
        base_ply: idx,
        boards,
        moves,
        sans,
        view: 1,
    });
    state.explanation = Explanation::Idle;
}

fn start_analysis(
    index: usize,
    state: &mut ReviewState,
    jobs: &mut Jobs,
    perspective: &mut Perspective,
) {
    let Some(chesscom) = state.games.get(index).cloned() else {
        return;
    };
    let parsed = match parse_pgn(&chesscom.pgn) {
        Ok(mut games) if !games.is_empty() => games.remove(0),
        _ => {
            state.phase = Phase::Error("could not parse that game".into());
            return;
        }
    };
    let start = match parsed.start_position() {
        Ok(board) => board,
        Err(e) => {
            state.phase = Phase::Error(e.to_string());
            return;
        }
    };

    // Replay to capture every position.
    let mut boards = vec![start];
    let mut board = start;
    for &mv in &parsed.moves {
        board.make_move(mv);
        boards.push(board);
    }

    // Orient the board to the side the user played.
    let user = state.username.trim().to_lowercase();
    state.user_color = if chesscom.black.to_lowercase() == user {
        ChessColor::Black
    } else {
        ChessColor::White
    };
    perspective.0 = state.user_color;

    state.title = format!(
        "{} ({}) - {} ({})",
        chesscom.white, chesscom.white_rating, chesscom.black, chesscom.black_rating
    );
    state.moves = parsed.moves.clone();
    state.ply = 0;
    state.exploring = None;
    state.review = None;
    state.explanation = Explanation::Idle;
    state.phase = Phase::Analysing {
        done: 0,
        total: boards.len(),
    };
    state.boards = boards;

    // Analyse on a worker thread (a fresh full-strength engine), streaming
    // progress and the final review back over a channel.
    let moves = parsed.moves;
    let (tx, rx) = channel();
    thread::spawn(move || {
        let mut engine = match Stockfish::new() {
            Ok(e) => e,
            Err(e) => {
                let _ = tx.send(AnalysisMsg::Failed(e.to_string()));
                return;
            }
        };
        let progress_tx = tx.clone();
        let result = analyse_game(&mut engine, start, &moves, ANALYSIS_MOVETIME_MS, |done, total| {
            let _ = progress_tx.send(AnalysisMsg::Progress(done, total));
        });
        let _ = match result {
            Ok(review) => tx.send(AnalysisMsg::Done(Box::new(review))),
            Err(e) => tx.send(AnalysisMsg::Failed(e.to_string())),
        };
    });
    jobs.analysis = Some(Mutex::new(rx));
}

fn poll_analysis(
    mut state: ResMut<ReviewState>,
    mut jobs: ResMut<Jobs>,
    mut dirty: ResMut<PanelDirty>,
) {
    let mut messages = Vec::new();
    if let Some(rx) = &jobs.analysis {
        let guard = rx.lock().expect("analysis mutex");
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
            AnalysisMsg::Progress(done, total) => state.phase = Phase::Analysing { done, total },
            AnalysisMsg::Done(review) => {
                state.review = Some(*review);
                state.phase = Phase::Walkthrough;
                jobs.analysis = None;
            }
            AnalysisMsg::Failed(e) => {
                state.phase = Phase::Error(e);
                jobs.analysis = None;
            }
        }
        dirty.0 = true;
    }
}

/// Kick off an AI explanation of the current move on a worker thread.
fn start_explanation(state: &mut ReviewState, jobs: &mut Jobs) {
    if !matches!(state.explanation, Explanation::Idle | Explanation::Failed(_)) {
        return;
    }
    let Some(review) = &state.review else {
        return;
    };
    // The move that produced the current position is at index ply - 1.
    let Some(index) = state.ply.checked_sub(1) else {
        return;
    };
    let (Some(mr), Some(board)) = (review.moves.get(index), state.boards.get(index)) else {
        return;
    };

    let side = if board.side_to_move == ChessColor::White { "White" } else { "Black" };
    let ctx = MoveContext {
        fen: board.to_fen(),
        side_to_move: side.to_string(),
        played_san: mr.san.clone(),
        // White-POV evals: before the move (best achievable) and after it.
        played_eval: fmt_eval(review.evals_white.get(index + 1).copied().unwrap_or(0)),
        best_san: mr.best_san.clone().unwrap_or_else(|| "—".to_string()),
        best_line: if mr.best_line.is_empty() {
            mr.best_san.clone().unwrap_or_default()
        } else {
            mr.best_line.join(" ")
        },
        best_eval: fmt_eval(review.evals_white.get(index).copied().unwrap_or(0)),
    };

    let (tx, rx) = channel();
    thread::spawn(move || {
        let result = explain_move(EXPLAIN_MODEL, &ctx).map_err(|e| e.to_string());
        let _ = tx.send(result);
    });
    jobs.explain = Some(Mutex::new(rx));
    state.explanation = Explanation::Loading;
}

fn poll_explanation(
    mut state: ResMut<ReviewState>,
    mut jobs: ResMut<Jobs>,
    mut dirty: ResMut<PanelDirty>,
) {
    let received = match &jobs.explain {
        Some(rx) => match rx.lock().expect("explain mutex").try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("explanation thread stopped".into())),
        },
        None => None,
    };
    if let Some(result) = received {
        jobs.explain = None;
        state.explanation = match result {
            Ok(text) => Explanation::Ready(text),
            Err(e) => Explanation::Failed(e),
        };
        dirty.0 = true;
    }
}

fn nav_keys(
    keys: Res<ButtonInput<KeyCode>>,
    mut state: ResMut<ReviewState>,
    mut game: ResMut<Game>,
    mut redraw: ResMut<NeedsRedraw>,
    mut dirty: ResMut<PanelDirty>,
) {
    if !matches!(state.phase, Phase::Walkthrough) {
        return;
    }
    let nav = if keys.just_pressed(KeyCode::ArrowRight) {
        Some(Nav::Next)
    } else if keys.just_pressed(KeyCode::ArrowLeft) {
        Some(Nav::Prev)
    } else if keys.just_pressed(KeyCode::Home) {
        Some(Nav::Start)
    } else if keys.just_pressed(KeyCode::End) {
        Some(Nav::End)
    } else {
        None
    };
    if let Some(nav) = nav {
        apply_nav(nav, &mut state);
        show_position(&state, &mut game, &mut redraw);
        dirty.0 = true;
    }
}

fn apply_nav(nav: Nav, state: &mut ReviewState) {
    // The explanation is per-move; clear it whenever we move.
    state.explanation = Explanation::Idle;

    // While exploring a side line, nav walks (and unwinds) that line instead of
    // the mainline. Start/End leave the line and jump on the mainline.
    if state.exploring.is_some() {
        match nav {
            Nav::Next => {
                let v = state.exploring.as_mut().unwrap();
                if v.view < v.boards.len() {
                    v.view += 1;
                }
                return;
            }
            Nav::Prev => {
                let v = state.exploring.as_mut().unwrap();
                v.view -= 1;
                if v.view == 0 {
                    state.exploring = None;
                }
                return;
            }
            Nav::Start | Nav::End => state.exploring = None,
        }
    }

    let last = state.last_ply();
    state.ply = match nav {
        Nav::Start => 0,
        Nav::Prev => state.ply.saturating_sub(1),
        Nav::Next => (state.ply + 1).min(last),
        Nav::End => last,
    };
}

/// Write the position currently in view (mainline ply, or the active
/// exploration line) onto the shared board.
fn show_position(state: &ReviewState, game: &mut Game, redraw: &mut NeedsRedraw) {
    let (board, last) = if let Some(v) = &state.exploring {
        (v.current_board(), Some(v.current_move()))
    } else if let Some(board) = state.boards.get(state.ply) {
        (
            *board,
            state.ply.checked_sub(1).and_then(|i| state.moves.get(i).copied()),
        )
    } else {
        return;
    };
    game.board = board;
    game.last_move = last;
    redraw.0 = true;
}

// --- Panel UI ---------------------------------------------------------------

fn rebuild_panel(
    mut commands: Commands,
    mut dirty: ResMut<PanelDirty>,
    state: Res<ReviewState>,
    panel: Query<Entity, With<ReviewPanel>>,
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

    match &state.phase {
        Phase::Input => build_input(&mut commands, panel, &state),
        Phase::Loading => {
            spawn_text(&mut commands, panel, "Fetching games...", 16.0, TEXT);
        }
        Phase::Picking => build_picker(&mut commands, panel, &state),
        Phase::Analysing { done, total } => {
            spawn_text(&mut commands, panel, &state.title, 14.0, MUTED);
            spawn_text(
                &mut commands,
                panel,
                &format!("Analysing... {done}/{total}"),
                16.0,
                TEXT,
            );
        }
        Phase::Walkthrough => build_walkthrough(&mut commands, panel, &state),
        Phase::Error(e) => {
            spawn_text(&mut commands, panel, &format!("Error: {e}"), 15.0, BAD);
            spawn_text(&mut commands, panel, "Edit the name and press Enter.", 13.0, MUTED);
            build_input(&mut commands, panel, &state);
        }
    }
}

fn build_input(commands: &mut Commands, panel: Entity, state: &ReviewState) {
    spawn_text(commands, panel, "Chess.com username:", 15.0, MUTED);
    let shown = if state.username.is_empty() {
        "_".to_string()
    } else {
        format!("{}_", state.username)
    };
    spawn_text(commands, panel, &shown, 20.0, TEXT);
    spawn_button(commands, panel, "Load", LoadButton, 90.0, ACCENT);
    spawn_text(commands, panel, "(or press Enter)", 12.0, MUTED);
}

fn build_picker(commands: &mut Commands, panel: Entity, state: &ReviewState) {
    spawn_text(
        commands,
        panel,
        &format!("{} games - pick one:", state.games.len()),
        15.0,
        MUTED,
    );
    let user = state.username.trim().to_lowercase();
    for (i, g) in state.games.iter().enumerate() {
        let user_is_white = g.white.to_lowercase() == user;
        let (result_str, opponent) = if user_is_white {
            (g.white_result.as_str(), &g.black)
        } else {
            (g.black_result.as_str(), &g.white)
        };
        let (tag, tint) = match outcome_of(result_str) {
            Outcome::Win => ("Win ", Color::srgb(0.18, 0.34, 0.22)),
            Outcome::Loss => ("Loss", Color::srgb(0.36, 0.20, 0.20)),
            Outcome::Draw => ("Draw", Color::srgb(0.26, 0.26, 0.20)),
        };
        let label = format!(
            "{tag}  vs {opponent}  {moves}m  {class}",
            moves = g.moves,
            class = short_class(&g.time_class),
        );
        spawn_button(commands, panel, &label, GameButton(i), 320.0, tint);
    }
}

/// The player's outcome from a Chess.com per-side result string.
enum Outcome {
    Win,
    Loss,
    Draw,
}

fn outcome_of(result: &str) -> Outcome {
    match result {
        "win" => Outcome::Win,
        // Chess.com's draw result strings.
        "agreed" | "stalemate" | "repetition" | "insufficient" | "50move"
        | "timevsinsufficient" => Outcome::Draw,
        // Everything else (resigned, checkmated, timeout, abandoned, ...) is a loss.
        _ => Outcome::Loss,
    }
}

fn build_walkthrough(commands: &mut Commands, panel: Entity, state: &ReviewState) {
    let Some(review) = &state.review else {
        return;
    };

    spawn_text(commands, panel, &state.title, 14.0, MUTED);

    // When exploring a side line, the panel shows that line and its controls
    // instead of the mainline review.
    if let Some(v) = &state.exploring {
        spawn_text(commands, panel, "Exploring line", 17.0, ACCENT);
        let base = &state.boards[v.base_ply];
        let line = format_pv(base, &v.sans[..v.view]);
        spawn_text(commands, panel, &line, 16.0, TEXT);
        spawn_text(
            commands,
            panel,
            "Click pieces to add moves. < undo · > step the line.",
            12.0,
            MUTED,
        );
        spawn_nav_row(commands, panel);
        spawn_button(commands, panel, "Back to game", ExitLineButton, 150.0, ACCENT);
        return;
    }

    // Eval readout + bar (white advantage).
    let eval = review.evals_white.get(state.ply).copied().unwrap_or(0);
    spawn_text(commands, panel, &format!("Eval: {}", fmt_eval(eval)), 16.0, TEXT);
    spawn_eval_bar(commands, panel, white_fraction(eval));

    // The move that produced the current position, with its judgment.
    if state.ply > 0 {
        if let Some(m) = review.moves.get(state.ply - 1) {
            let color = judgment_color(m.judgment);
            spawn_text(
                commands,
                panel,
                &format!("{}  -  {}", m.san, m.judgment.label()),
                16.0,
                color,
            );
            if !matches!(m.judgment, Judgment::Best | Judgment::Good) {
                // Show the engine's better move and its continuation.
                let line = match state.boards.get(state.ply - 1) {
                    Some(board) if !m.best_line.is_empty() => format_pv(board, &m.best_line),
                    _ => m.best_san.clone().unwrap_or_default(),
                };
                if !line.is_empty() {
                    spawn_text(commands, panel, &format!("Better: {line}"), 14.0, GOOD);
                    spawn_text(
                        commands,
                        panel,
                        &format!("(your move lost {:.1})", m.centipawn_loss as f32 / 100.0),
                        12.0,
                        MUTED,
                    );
                    if !m.best_line.is_empty() {
                        spawn_button(
                            commands,
                            panel,
                            "Play this line",
                            FollowLineButton,
                            150.0,
                            Color::srgb(0.20, 0.45, 0.32),
                        );
                    }
                }
            }
        }

        // On-demand AI explanation of this move.
        const EXPLAIN_COL: Color = Color::srgb(0.34, 0.28, 0.50);
        match &state.explanation {
            Explanation::Idle => {
                spawn_button(commands, panel, "Explain (AI)", ExplainButton, 130.0, EXPLAIN_COL);
            }
            Explanation::Loading => {
                spawn_text(commands, panel, "Asking Claude...", 14.0, MUTED);
            }
            Explanation::Ready(text) => {
                spawn_text(commands, panel, text, 14.0, Color::srgb(0.80, 0.84, 0.92));
            }
            Explanation::Failed(e) => {
                spawn_text(commands, panel, &format!("Explain failed: {e}"), 13.0, BAD);
                spawn_button(commands, panel, "Retry", ExplainButton, 90.0, EXPLAIN_COL);
            }
        }
    } else {
        spawn_text(commands, panel, "Starting position", 15.0, MUTED);
    }

    // Move list windowed around the current move.
    let current = state.ply.saturating_sub(1);
    let start = current.saturating_sub(MOVE_WINDOW);
    let end = (current + MOVE_WINDOW + 1).min(review.moves.len());
    for i in start..end {
        let m = &review.moves[i];
        let number = i / 2 + 1;
        let dots = if i % 2 == 0 { "." } else { "..." };
        let prefix = if i % 2 == 0 { format!("{number}{dots}") } else { format!("{number}{dots}") };
        let text = format!("{prefix} {}  {}", m.san, judgment_tag(m.judgment));
        let color = if i + 1 == state.ply {
            Color::srgb(1.0, 1.0, 1.0)
        } else {
            judgment_color(m.judgment)
        };
        spawn_text(commands, panel, &text, 14.0, color);
    }

    // Navigation row.
    spawn_nav_row(commands, panel);
    spawn_text(commands, panel, "(arrow keys work too)", 12.0, MUTED);
    spawn_text(commands, panel, "Click a piece to try your own line.", 12.0, MUTED);

    spawn_button(commands, panel, "Pick another game", RePickButton, 170.0, ACCENT);
}

/// The |< · < · > · >| navigation row, shared by the mainline and exploration
/// views (the buttons mean "step the line" while a variation is active).
fn spawn_nav_row(commands: &mut Commands, panel: Entity) {
    let nav_row = commands
        .spawn((
            Node {
                flex_direction: FlexDirection::Row,
                column_gap: Val::Px(6.0),
                margin: UiRect::top(Val::Px(8.0)),
                ..default()
            },
            ChildOf(panel),
        ))
        .id();
    spawn_button(commands, nav_row, "|<", NavButton(Nav::Start), 44.0, NAVCOL);
    spawn_button(commands, nav_row, "<", NavButton(Nav::Prev), 44.0, NAVCOL);
    spawn_button(commands, nav_row, ">", NavButton(Nav::Next), 44.0, NAVCOL);
    spawn_button(commands, nav_row, ">|", NavButton(Nav::End), 44.0, NAVCOL);
}

/// Format a SAN line with move numbers, starting from `start`, e.g.
/// "12.Bb5 a6 13.Bxc6 dxc6".
fn format_pv(start: &Board, line: &[String]) -> String {
    let mut out = String::new();
    let mut number = start.fullmove_number;
    let mut white_to_move = start.side_to_move == ChessColor::White;
    for (i, san) in line.iter().enumerate() {
        if white_to_move {
            out.push_str(&format!("{number}.{san} "));
        } else {
            // A line that opens with Black's move needs the "12..." marker.
            if i == 0 {
                out.push_str(&format!("{number}...{san} "));
            } else {
                out.push_str(&format!("{san} "));
            }
            number += 1;
        }
        white_to_move = !white_to_move;
    }
    out.trim_end().to_string()
}

fn spawn_eval_bar(commands: &mut Commands, parent: Entity, white_fraction: f32) {
    let bar = commands
        .spawn((
            Node {
                width: Val::Percent(100.0),
                height: Val::Px(14.0),
                ..default()
            },
            BackgroundColor(Color::srgb(0.12, 0.12, 0.14)),
            ChildOf(parent),
        ))
        .id();
    commands.spawn((
        Node {
            width: Val::Percent(white_fraction * 100.0),
            height: Val::Percent(100.0),
            ..default()
        },
        BackgroundColor(Color::srgb(0.92, 0.92, 0.94)),
        ChildOf(bar),
    ));
}

// --- Small helpers ----------------------------------------------------------

const NAVCOL: Color = Color::srgb(0.24, 0.26, 0.32);

fn judgment_color(j: Judgment) -> Color {
    match j {
        Judgment::Best => Color::srgb(0.40, 0.74, 0.46),
        Judgment::Good => Color::srgb(0.72, 0.76, 0.72),
        Judgment::Inaccuracy => Color::srgb(0.88, 0.78, 0.34),
        Judgment::Mistake => Color::srgb(0.92, 0.58, 0.27),
        Judgment::Blunder => Color::srgb(0.88, 0.34, 0.34),
    }
}

fn judgment_tag(j: Judgment) -> &'static str {
    match j {
        Judgment::Best => "",
        Judgment::Good => "",
        Judgment::Inaccuracy => "?!",
        Judgment::Mistake => "?",
        Judgment::Blunder => "??",
    }
}

fn fmt_eval(white_cp: i32) -> String {
    if white_cp.abs() >= 90_000 {
        let plies = (100_000 - white_cp.abs()).max(0);
        let moves = (plies + 1) / 2;
        let sign = if white_cp > 0 { "+" } else { "-" };
        format!("{sign}M{moves}")
    } else {
        format!("{:+.2}", white_cp as f32 / 100.0)
    }
}

/// White win fraction (0..1) for the eval bar, via a logistic of the eval.
fn white_fraction(white_cp: i32) -> f32 {
    let cp = (white_cp.clamp(-2000, 2000)) as f32;
    1.0 / (1.0 + 10f32.powf(-cp / 400.0))
}

fn short_class(time_class: &str) -> &str {
    match time_class {
        "bullet" => "[bul]",
        "blitz" => "[blz]",
        "rapid" => "[rpd]",
        "daily" => "[day]",
        _ => "[?]",
    }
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

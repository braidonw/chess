//! The interactive chess board, as a Bevy plugin.
//!
//! The board is rendered in world space, shifted left of center so a UI side
//! panel (move list + captured pieces) can sit on the right. Each square is
//! [`SQUARE_SIZE`] pixels; [`Perspective`] decides which color sits at the
//! bottom, so the board can flip when you play Black.
//!
//! Interaction is click-to-move (click a piece, then click its destination),
//! with a selected-square highlight, legal-move dots, last-move and check
//! highlights, and a promotion picker when a pawn reaches the last rank.
//! Stockfish plays the other side at a selectable strength. The shared
//! [`board_clicks`] handler serves every mode, driven by [`BoardInput`].
//!
//! The board ([`Game`]) is the single source of truth; one [`sync_board`]
//! system rebuilds piece and highlight entities whenever it changes, and
//! [`update_panel`] rebuilds the side panel. At most ~32 pieces, so a full
//! rebuild is trivially cheap and can never desync.
//!
//! Controls: click to move · New Game / Play White / Play Black / Flip ·
//! difficulty buttons · `E` toggles the engine · `R` starts a new game.

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use chess_core::{in_check, legal_moves, Board, Color as ChessColor, Move, PieceType, Square};

use crate::stockfish::{EngineLink, Strength};

/// Edge length of one board square, in world units (pixels at default zoom).
const SQUARE_SIZE: f32 = 84.0;
/// Center the board left of the window origin to leave room for the side panel.
const BOARD_OFFSET_X: f32 = -180.0;
// Sit the board a little above center so the file labels below it have room
// to clear the bottom control bar.
const BOARD_OFFSET_Y: f32 = 48.0;

// Z layers, low to high, so the right things draw on top.
const Z_SQUARE: f32 = 0.0;
const Z_HIGHLIGHT: f32 = 0.25;
const Z_HINT: f32 = 0.5;
const Z_PIECE: f32 = 1.0;
const Z_PROMO_BG: f32 = 3.0;
const Z_PROMO_PIECE: f32 = 3.1;

/// Inset the piece sprite within its square so pieces don't touch the edges.
const PIECE_SIZE: f32 = SQUARE_SIZE * 0.92;

/// Coordinate-label font size, and where the label rows/columns sit just
/// outside the board's bottom and left edges.
const COORD_FONT: f32 = 16.0;
const FILE_LABEL_Y: f32 = BOARD_OFFSET_Y - SQUARE_SIZE * 4.0 - 16.0;
const RANK_LABEL_X: f32 = BOARD_OFFSET_X - SQUARE_SIZE * 4.0 - 14.0;

/// Selectable engine strengths, weakest first. The last is full strength.
const DIFFICULTIES: [(&str, Strength); 5] = [
    ("Easy", Strength::Elo(1320)),
    ("Medium", Strength::Elo(1700)),
    ("Hard", Strength::Elo(2100)),
    ("Expert", Strength::Elo(2500)),
    ("Max", Strength::Max),
];
const DEFAULT_DIFFICULTY: usize = 1;

/// Most recent move-pairs shown in the move list.
const MOVE_ROWS_SHOWN: usize = 16;

/// Which screen the app is showing: live play, or reviewing an imported game.
#[derive(States, Default, Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum AppMode {
    #[default]
    Play,
    Review,
    Puzzle,
}

pub struct ChessBoardPlugin;

impl Plugin for ChessBoardPlugin {
    fn build(&self, app: &mut App) {
        app.init_state::<AppMode>()
            .init_resource::<ClickSelection>()
            .init_resource::<BoardInput>()
            .init_resource::<NeedsRedraw>()
            .init_resource::<NewGamePending>()
            .init_resource::<Promotion>()
            .add_systems(Startup, setup)
            // Play-mode UI is spawned/torn down on entering/leaving Play.
            .add_systems(OnEnter(AppMode::Play), enter_play)
            .add_systems(OnExit(AppMode::Play), exit_play)
            .add_systems(
                Update,
                (
                    keyboard_controls,
                    handle_buttons,
                    handle_new_game,
                    play_board_input,
                    apply_play_move,
                    drive_engine,
                    update_status_text,
                    update_panel,
                )
                    .chain()
                    .run_if(in_state(AppMode::Play)),
            )
            // Board rendering, layout, and click-to-move are shared by all modes.
            .add_systems(
                Update,
                (sync_board, button_visuals, reposition_squares, reposition_coords, board_clicks),
            );
    }
}

// --- Resources & state ------------------------------------------------------

/// The authoritative game: position, the move that produced it (for the
/// last-move highlight), and the SAN move history.
#[derive(Resource)]
pub(crate) struct Game {
    pub(crate) board: Board,
    pub(crate) last_move: Option<Move>,
    history: Vec<String>,
}

impl Game {
    fn new() -> Game {
        Game {
            board: Board::starting_position(),
            last_move: None,
            history: Vec::new(),
        }
    }

    /// Play a (legal) move, recording its SAN before the position changes.
    fn play(&mut self, mv: Move) {
        self.history.push(chess_core::san(&self.board, mv));
        self.board.make_move(mv);
        self.last_move = Some(mv);
    }
}

/// Which color the engine plays, or `None` for human-vs-human free play.
#[derive(Resource)]
struct EngineSide(Option<ChessColor>);

/// Which color sits at the bottom of the board.
#[derive(Resource)]
pub(crate) struct Perspective(pub(crate) ChessColor);

/// Index into [`DIFFICULTIES`] of the engine's current strength.
#[derive(Resource)]
struct Difficulty(usize);

/// An in-progress pawn promotion: the player must click one of the offered
/// pieces. Each entry is a picker cell's center and the move it plays.
#[derive(Resource, Default)]
struct Promotion(Option<Vec<(Vec2, Move)>>);

/// Set whenever the board view needs rebuilding from [`Game`].
#[derive(Resource, Default)]
pub(crate) struct NeedsRedraw(pub(crate) bool);

/// Set to request a fresh game (New Game button or `R`); consumed by
/// [`handle_new_game`]. A plain flag avoids Bevy's message API.
#[derive(Resource, Default)]
struct NewGamePending(bool);

/// Shared asset handles, created once so the rebuild paths stay cheap.
#[derive(Resource)]
struct BoardAssets {
    /// Piece sprites, indexed `[color][piece_kind]`.
    pieces: [[Handle<Image>; 6]; 2],
    move_dot: Handle<Mesh>,
    move_hint: Handle<ColorMaterial>,
}

/// The piece the player has clicked to select, and its legal moves. Empty when
/// nothing is selected. Shared across modes via [`board_clicks`].
#[derive(Resource, Default)]
struct ClickSelection {
    selected: Option<Square>,
    legal: Vec<Move>,
}

/// How the shared click-to-move handler should behave this frame. Each mode
/// sets these every frame while active; the handler writes the completed move
/// back for the mode to apply (play it, branch a variation, check a puzzle...).
#[derive(Resource, Default)]
pub(crate) struct BoardInput {
    /// Whether board clicks should select / move pieces at all.
    pub(crate) enabled: bool,
    /// A color the human may not move (the engine's side, in play mode).
    pub(crate) locked_color: Option<ChessColor>,
    /// A legal move the user just completed, awaiting the mode to apply it.
    pub(crate) completed: Option<Move>,
}

// --- Components --------------------------------------------------------------

/// A background board square, tagged with which square so it can be repositioned
/// when the board flips.
#[derive(Component)]
struct BoardSquare(Square);

/// A rendered piece.
#[derive(Component)]
pub(crate) struct PieceView;

/// A transient legal-move dot, despawned on drop.
#[derive(Component)]
struct MoveHint;

/// A square tint for the last move or a king in check; rebuilt on every redraw.
#[derive(Component)]
struct SquareHighlight;

/// The highlight under the currently selected piece (click-to-move).
#[derive(Component)]
struct SelectionHighlight;

/// A file (a-h) coordinate label below the board; repositioned on flip.
#[derive(Component)]
struct FileLabel(u8);

/// A rank (1-8) coordinate label left of the board; repositioned on flip.
#[derive(Component)]
struct RankLabel(u8);

/// A promotion-picker cell sprite (background or piece).
#[derive(Component)]
struct PromotionPicker;

/// The status line above the board.
#[derive(Component)]
struct StatusText;

/// Marks all Play-mode UI (control bar + side panel) so it can be torn down
/// when switching to Review mode.
#[derive(Component)]
struct PlayUi;

/// Side-panel containers, rebuilt on each move.
#[derive(Component)]
struct MaterialText;
#[derive(Component)]
struct CapturedRow(ChessColor);
#[derive(Component)]
struct MoveListBox;

/// A control-bar button and the action it performs.
#[derive(Component)]
enum UiAction {
    NewGame,
    PlayWhite,
    PlayBlack,
    Flip,
    Difficulty(usize),
    EnterReview,
    EnterPuzzles,
}

// --- Setup ------------------------------------------------------------------

fn setup(
    mut commands: Commands,
    asset_server: Res<AssetServer>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<ColorMaterial>>,
) {
    commands.spawn(Camera2d);

    // Preload the Cburnett piece sprites, keyed by color and kind ("wN.png").
    let pieces = std::array::from_fn(|color| {
        std::array::from_fn(|kind| {
            let color_char = if color == ChessColor::White.index() { 'w' } else { 'b' };
            let kind_letter = PieceType::ALL[kind].to_char().to_ascii_uppercase();
            asset_server.load(format!("pieces/{color_char}{kind_letter}.png"))
        })
    });
    let assets = BoardAssets {
        pieces,
        move_dot: meshes.add(Circle::new(SQUARE_SIZE * 0.16)),
        move_hint: materials.add(Color::srgba(0.10, 0.10, 0.10, 0.32)),
    };

    // Static checkerboard (positions set by reposition_squares for the
    // starting White-at-bottom perspective).
    let light = Color::srgb(0.94, 0.85, 0.71);
    let dark = Color::srgb(0.71, 0.53, 0.39);
    for rank in 0..8u8 {
        for file in 0..8u8 {
            let square = Square::from_file_rank(file, rank);
            let color = if (file + rank) % 2 == 0 { dark } else { light };
            let (x, y) = square_center(square, ChessColor::White);
            commands.spawn((
                BoardSquare(square),
                Sprite::from_color(color, Vec2::splat(SQUARE_SIZE)),
                Transform::from_xyz(x, y, Z_SQUARE),
            ));
        }
    }

    // Coordinate labels: files a-h below the board, ranks 1-8 to its left.
    // Positions track the perspective via reposition_coords.
    let coord_color = Color::srgb(0.56, 0.58, 0.64);
    for file in 0..8u8 {
        let (x, _) = square_center(Square::from_file_rank(file, 0), ChessColor::White);
        commands.spawn((
            FileLabel(file),
            Text2d::new(((b'a' + file) as char).to_string()),
            TextFont { font_size: COORD_FONT, ..default() },
            TextColor(coord_color),
            Transform::from_xyz(x, FILE_LABEL_Y, Z_PIECE),
        ));
    }
    for rank in 0..8u8 {
        let (_, y) = square_center(Square::from_file_rank(0, rank), ChessColor::White);
        commands.spawn((
            RankLabel(rank),
            Text2d::new(((b'1' + rank) as char).to_string()),
            TextFont { font_size: COORD_FONT, ..default() },
            TextColor(coord_color),
            Transform::from_xyz(RANK_LABEL_X, y, Z_PIECE),
        ));
    }

    commands.spawn((
        StatusText,
        Text2d::new("White to move"),
        TextFont {
            font_size: 28.0,
            ..default()
        },
        TextColor(Color::srgb(0.9, 0.9, 0.92)),
        Transform::from_xyz(BOARD_OFFSET_X, SQUARE_SIZE * 4.0 + 30.0 + BOARD_OFFSET_Y, Z_PIECE),
    ));

    let game = Game::new();
    spawn_pieces(&mut commands, &game.board, &assets, ChessColor::White);

    commands.insert_resource(game);
    commands.insert_resource(assets);
    commands.insert_resource(EngineSide(Some(ChessColor::Black)));
    commands.insert_resource(Perspective(ChessColor::White));
    commands.insert_resource(Difficulty(DEFAULT_DIFFICULTY));
    commands.insert_resource(EngineLink::spawn(DIFFICULTIES[DEFAULT_DIFFICULTY].1));
}

/// Spawn the Play-mode UI when entering Play (also on startup).
fn enter_play(mut commands: Commands) {
    spawn_controls(&mut commands);
    spawn_side_panel(&mut commands);
}

/// Tear down the Play-mode UI when leaving Play.
fn exit_play(mut commands: Commands, play_ui: Query<Entity, With<PlayUi>>) {
    for entity in &play_ui {
        commands.entity(entity).despawn();
    }
}

/// Spawn the bottom control bar: a game-control row and a difficulty row.
fn spawn_controls(commands: &mut Commands) {
    let game_row: Vec<(&str, UiAction, f32)> = vec![
        ("New Game", UiAction::NewGame, 70.0),
        ("Play White", UiAction::PlayWhite, 64.0),
        ("Play Black", UiAction::PlayBlack, 64.0),
        ("Flip", UiAction::Flip, 40.0),
        ("Review Games", UiAction::EnterReview, 84.0),
        ("Puzzles", UiAction::EnterPuzzles, 54.0),
    ];
    let level_row: Vec<(&str, UiAction, f32)> = DIFFICULTIES
        .iter()
        .enumerate()
        .map(|(i, (label, _))| (*label, UiAction::Difficulty(i), 52.0))
        .collect();

    commands
        .spawn((
            PlayUi,
            Node {
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            position_type: PositionType::Absolute,
            flex_direction: FlexDirection::Column,
            justify_content: JustifyContent::FlexEnd,
            align_items: AlignItems::FlexStart,
            row_gap: Val::Px(6.0),
            // Sit under the board (which is shifted left) and clear of the Dock.
            padding: UiRect {
                left: Val::Px(74.0),
                bottom: Val::Px(40.0),
                ..default()
            },
            ..default()
            },
        ))
        .with_children(|root| {
            for entries in [game_row, level_row] {
                root.spawn(Node {
                    flex_direction: FlexDirection::Row,
                    column_gap: Val::Px(6.0),
                    align_items: AlignItems::Center,
                    ..default()
                })
                .with_children(|row| {
                    for (label, action, width) in entries {
                        row.spawn((
                            Button,
                            Interaction::default(),
                            Node {
                                width: Val::Px(width),
                                height: Val::Px(24.0),
                                justify_content: JustifyContent::Center,
                                align_items: AlignItems::Center,
                                ..default()
                            },
                            BackgroundColor(Color::srgb(0.22, 0.22, 0.27)),
                            action,
                        ))
                        .with_child((
                            Text::new(label),
                            TextFont {
                                font_size: 11.0,
                                ..default()
                            },
                            TextColor(Color::srgb(0.92, 0.92, 0.95)),
                        ));
                    }
                });
            }
        });
}

/// Spawn the right-hand panel skeleton: material readout, captured-piece rows,
/// and the move list. Contents are filled in by [`update_panel`].
fn spawn_side_panel(commands: &mut Commands) {
    let heading = |text: &str| {
        (
            Text::new(text.to_string()),
            TextFont {
                font_size: 18.0,
                ..default()
            },
            TextColor(Color::srgb(0.75, 0.78, 0.85)),
        )
    };

    commands
        .spawn((
            PlayUi,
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
            BackgroundColor(Color::srgba(0.08, 0.08, 0.11, 0.92)),
        ))
        .with_children(|panel| {
            panel.spawn(heading("Captured"));
            panel.spawn((
                MaterialText,
                Text::new("Material: even"),
                TextFont {
                    font_size: 15.0,
                    ..default()
                },
                TextColor(Color::srgb(0.85, 0.85, 0.9)),
            ));
            for color in [ChessColor::White, ChessColor::Black] {
                panel.spawn((
                    CapturedRow(color),
                    Node {
                        flex_direction: FlexDirection::Row,
                        align_items: AlignItems::Center,
                        column_gap: Val::Px(2.0),
                        min_height: Val::Px(28.0),
                        ..default()
                    },
                ));
            }
            panel.spawn(heading("Moves"));
            panel.spawn((
                MoveListBox,
                Node {
                    flex_direction: FlexDirection::Column,
                    row_gap: Val::Px(3.0),
                    ..default()
                },
            ));
        });
}

// --- Input: keyboard & buttons ----------------------------------------------

fn keyboard_controls(
    keys: Res<ButtonInput<KeyCode>>,
    mut engine_side: ResMut<EngineSide>,
    mut new_game: ResMut<NewGamePending>,
) {
    if keys.just_pressed(KeyCode::KeyR) {
        new_game.0 = true;
    }
    if keys.just_pressed(KeyCode::KeyE) {
        engine_side.0 = match engine_side.0 {
            Some(_) => None,
            None => Some(ChessColor::Black),
        };
    }
}

fn handle_buttons(
    buttons: Query<(&Interaction, &UiAction), Changed<Interaction>>,
    mut difficulty: ResMut<Difficulty>,
    mut engine_side: ResMut<EngineSide>,
    mut perspective: ResMut<Perspective>,
    mut link: ResMut<EngineLink>,
    mut new_game: ResMut<NewGamePending>,
    mut redraw: ResMut<NeedsRedraw>,
    mut next_mode: ResMut<NextState<AppMode>>,
) {
    for (interaction, action) in &buttons {
        if *interaction != Interaction::Pressed {
            continue;
        }
        match action {
            UiAction::NewGame => new_game.0 = true,
            UiAction::PlayWhite => {
                engine_side.0 = Some(ChessColor::Black);
                perspective.0 = ChessColor::White;
                new_game.0 = true;
            }
            UiAction::PlayBlack => {
                engine_side.0 = Some(ChessColor::White);
                perspective.0 = ChessColor::Black;
                new_game.0 = true;
            }
            UiAction::Flip => {
                perspective.0 = perspective.0.flip();
                redraw.0 = true;
            }
            UiAction::Difficulty(index) => {
                difficulty.0 = *index;
                link.set_strength(DIFFICULTIES[*index].1);
            }
            UiAction::EnterReview => next_mode.set(AppMode::Review),
            UiAction::EnterPuzzles => next_mode.set(AppMode::Puzzle),
        }
    }
}

/// Repaint buttons each frame to reflect hover, press, and selected state.
fn button_visuals(
    difficulty: Res<Difficulty>,
    engine_side: Res<EngineSide>,
    mut buttons: Query<(&Interaction, &UiAction, &mut BackgroundColor)>,
) {
    for (interaction, action, mut background) in &mut buttons {
        let selected = match action {
            UiAction::Difficulty(i) => *i == difficulty.0,
            UiAction::PlayWhite => engine_side.0 == Some(ChessColor::Black),
            UiAction::PlayBlack => engine_side.0 == Some(ChessColor::White),
            _ => false,
        };
        let (base, hover) = match action {
            UiAction::NewGame | UiAction::EnterReview | UiAction::EnterPuzzles => {
                (Color::srgb(0.20, 0.38, 0.55), Color::srgb(0.27, 0.47, 0.66))
            }
            _ => (Color::srgb(0.22, 0.22, 0.27), Color::srgb(0.30, 0.30, 0.37)),
        };
        background.0 = if selected {
            Color::srgb(0.20, 0.45, 0.32)
        } else {
            match interaction {
                Interaction::Pressed => Color::srgb(0.16, 0.16, 0.20),
                Interaction::Hovered => hover,
                Interaction::None => base,
            }
        };
    }
}

fn handle_new_game(
    mut pending: ResMut<NewGamePending>,
    mut commands: Commands,
    mut game: ResMut<Game>,
    mut selection: ResMut<ClickSelection>,
    mut promotion: ResMut<Promotion>,
    mut redraw: ResMut<NeedsRedraw>,
    mut link: ResMut<EngineLink>,
    transient: Query<Entity, Or<(With<MoveHint>, With<SelectionHighlight>, With<PromotionPicker>)>>,
) {
    if !pending.0 {
        return;
    }
    pending.0 = false;

    *game = Game::new();
    selection.selected = None;
    selection.legal.clear();
    promotion.0 = None;
    for entity in &transient {
        commands.entity(entity).despawn();
    }
    link.new_game();
    redraw.0 = true;
}

// --- Input: mouse / dragging ------------------------------------------------

/// Enable click-to-move for play mode each frame: the engine's pieces are
/// locked, everything else of the side to move is movable.
fn play_board_input(mut input: ResMut<BoardInput>, engine_side: Res<EngineSide>) {
    input.enabled = true;
    input.locked_color = engine_side.0;
}

/// Apply a move the player completed on the board.
fn apply_play_move(
    mut input: ResMut<BoardInput>,
    mut game: ResMut<Game>,
    mut redraw: ResMut<NeedsRedraw>,
) {
    if let Some(mv) = input.completed.take() {
        game.play(mv);
        redraw.0 = true;
    }
}

/// The shared click-to-move handler, running in every mode. It reads the
/// displayed position from [`Game`], shows a selection highlight and legal-move
/// dots, and on the second click records the chosen move in
/// [`BoardInput::completed`] for the active mode to apply. Promotions open the
/// picker; the chosen piece is then recorded the same way.
#[allow(clippy::too_many_arguments)]
fn board_clicks(
    mut commands: Commands,
    mouse: Res<ButtonInput<MouseButton>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    cameras: Query<(&Camera, &GlobalTransform)>,
    game: Res<Game>,
    mut input: ResMut<BoardInput>,
    mut selection: ResMut<ClickSelection>,
    mut promotion: ResMut<Promotion>,
    assets: Res<BoardAssets>,
    perspective: Res<Perspective>,
    hints: Query<Entity, With<MoveHint>>,
    selhi: Query<Entity, With<SelectionHighlight>>,
    pickers: Query<Entity, With<PromotionPicker>>,
) {
    let cursor = cursor_world_position(&windows, &cameras);

    // --- Promotion modal: a pending promotion captures all clicks ----------
    if promotion.0.is_some() {
        if mouse.just_pressed(MouseButton::Left) {
            let cells = promotion.0.take().unwrap();
            for picker in &pickers {
                commands.entity(picker).despawn();
            }
            if let Some(pos) = cursor {
                if let Some((_, mv)) = cells
                    .iter()
                    .find(|(center, _)| center.distance(pos) < SQUARE_SIZE * 0.5)
                {
                    input.completed = Some(*mv);
                }
            }
            clear_selection(&mut commands, &hints, &selhi, &mut selection);
        }
        return;
    }

    // If the board changed under us (engine move, navigation, a new puzzle),
    // drop any stale selection so dots and highlights don't linger.
    if game.is_changed() && selection.selected.is_some() {
        clear_selection(&mut commands, &hints, &selhi, &mut selection);
    }

    if !input.enabled {
        if selection.selected.is_some() {
            clear_selection(&mut commands, &hints, &selhi, &mut selection);
        }
        return;
    }
    if !mouse.just_pressed(MouseButton::Left) {
        return;
    }
    let Some(square) = cursor.and_then(|p| square_at(p, perspective.0)) else {
        clear_selection(&mut commands, &hints, &selhi, &mut selection);
        return;
    };

    // With a piece already selected, a click is the destination, a deselect, or
    // a switch to a different piece.
    if let Some(from) = selection.selected {
        if from == square {
            clear_selection(&mut commands, &hints, &selhi, &mut selection);
            return;
        }
        let matches: Vec<Move> = selection.legal.iter().copied().filter(|m| m.to == square).collect();
        if matches.len() > 1 {
            // Several moves to the same square means a promotion choice.
            begin_promotion(
                &mut commands,
                &mut promotion,
                &assets,
                perspective.0,
                game.board.side_to_move,
                square,
                &matches,
            );
            clear_selection(&mut commands, &hints, &selhi, &mut selection);
            return;
        } else if let Some(mv) = matches.first() {
            input.completed = Some(*mv);
            clear_selection(&mut commands, &hints, &selhi, &mut selection);
            return;
        }
        // Not a legal destination: fall through to (re)selecting a piece.
    }

    clear_selection(&mut commands, &hints, &selhi, &mut selection);

    let Some(piece) = game.board.piece_at(square) else {
        return;
    };
    if piece.color != game.board.side_to_move || input.locked_color == Some(piece.color) {
        return;
    }
    let legal: Vec<Move> = legal_moves(&game.board)
        .into_iter()
        .filter(|m| m.from == square)
        .collect();
    if legal.is_empty() {
        return;
    }

    // Highlight the selected square and dot each legal destination.
    let (sx, sy) = square_center(square, perspective.0);
    commands.spawn((
        SelectionHighlight,
        Sprite::from_color(Color::srgba(0.30, 0.62, 0.85, 0.50), Vec2::splat(SQUARE_SIZE)),
        Transform::from_xyz(sx, sy, Z_HIGHLIGHT),
    ));
    for mv in &legal {
        let (x, y) = square_center(mv.to, perspective.0);
        commands.spawn((
            MoveHint,
            Mesh2d(assets.move_dot.clone()),
            MeshMaterial2d(assets.move_hint.clone()),
            Transform::from_xyz(x, y, Z_HINT),
        ));
    }
    selection.selected = Some(square);
    selection.legal = legal;
}

/// Despawn the selection highlight and move dots, and clear the selection.
fn clear_selection(
    commands: &mut Commands,
    hints: &Query<Entity, With<MoveHint>>,
    selhi: &Query<Entity, With<SelectionHighlight>>,
    selection: &mut ClickSelection,
) {
    for entity in hints {
        commands.entity(entity).despawn();
    }
    for entity in selhi {
        commands.entity(entity).despawn();
    }
    selection.selected = None;
    selection.legal.clear();
}

/// Lay out the four promotion choices as clickable cells running from the
/// promotion square toward the board center.
fn begin_promotion(
    commands: &mut Commands,
    promotion: &mut Promotion,
    assets: &BoardAssets,
    perspective: ChessColor,
    mover: ChessColor,
    target: Square,
    matches: &[Move],
) {
    let (dest_x, dest_y) = square_center(target, perspective);
    // Cells march away from the edge, toward the board's center.
    let direction = if dest_y > BOARD_OFFSET_Y { -1.0 } else { 1.0 };

    let mut cells = Vec::new();
    for (i, kind) in [
        PieceType::Queen,
        PieceType::Rook,
        PieceType::Bishop,
        PieceType::Knight,
    ]
    .into_iter()
    .enumerate()
    {
        let Some(mv) = matches.iter().find(|m| m.promotion() == Some(kind)) else {
            continue;
        };
        let y = dest_y + direction * i as f32 * SQUARE_SIZE;
        commands.spawn((
            PromotionPicker,
            Sprite::from_color(Color::srgb(0.88, 0.88, 0.92), Vec2::splat(SQUARE_SIZE)),
            Transform::from_xyz(dest_x, y, Z_PROMO_BG),
        ));
        commands.spawn((
            PromotionPicker,
            Sprite {
                image: assets.pieces[mover.index()][kind.index()].clone(),
                custom_size: Some(Vec2::splat(PIECE_SIZE)),
                ..default()
            },
            Transform::from_xyz(dest_x, y, Z_PROMO_PIECE),
        ));
        cells.push((Vec2::new(dest_x, y), *mv));
    }
    promotion.0 = Some(cells);
}

// --- Engine -----------------------------------------------------------------

fn drive_engine(
    mut link: ResMut<EngineLink>,
    engine_side: Res<EngineSide>,
    selection: Res<ClickSelection>,
    promotion: Res<Promotion>,
    mut game: ResMut<Game>,
    mut redraw: ResMut<NeedsRedraw>,
) {
    let Some(side) = engine_side.0 else {
        if link.thinking {
            let _ = link.poll();
        }
        return;
    };
    if !link.available {
        return;
    }

    if link.thinking {
        if let Some(result) = link.poll() {
            if let Some(uci) = result {
                if let Some(mv) = legal_moves(&game.board)
                    .into_iter()
                    .find(|m| m.to_uci() == uci)
                {
                    game.play(mv);
                    redraw.0 = true;
                }
            }
        }
        return;
    }

    if selection.selected.is_none()
        && promotion.0.is_none()
        && game.board.side_to_move == side
        && !legal_moves(&game.board).is_empty()
    {
        link.request(game.board.to_fen());
    }
}

// --- Rendering --------------------------------------------------------------

/// Reposition the static squares when the board flips.
fn reposition_squares(
    perspective: Res<Perspective>,
    mut squares: Query<(&BoardSquare, &mut Transform)>,
) {
    if !perspective.is_changed() {
        return;
    }
    for (square, mut xf) in &mut squares {
        let (x, y) = square_center(square.0, perspective.0);
        xf.translation.x = x;
        xf.translation.y = y;
    }
}

/// Slide the coordinate labels to follow the board when it flips. Files move
/// along the bottom edge, ranks along the left edge.
fn reposition_coords(
    perspective: Res<Perspective>,
    mut files: Query<(&FileLabel, &mut Transform), Without<RankLabel>>,
    mut ranks: Query<(&RankLabel, &mut Transform), Without<FileLabel>>,
) {
    if !perspective.is_changed() {
        return;
    }
    for (label, mut xf) in &mut files {
        let (x, _) = square_center(Square::from_file_rank(label.0, 0), perspective.0);
        xf.translation.x = x;
    }
    for (label, mut xf) in &mut ranks {
        let (_, y) = square_center(Square::from_file_rank(0, label.0), perspective.0);
        xf.translation.y = y;
    }
}

/// Rebuild pieces and square highlights from the board whenever it changed.
fn sync_board(
    mut commands: Commands,
    mut redraw: ResMut<NeedsRedraw>,
    perspective: Res<Perspective>,
    pieces: Query<Entity, With<PieceView>>,
    highlights: Query<Entity, With<SquareHighlight>>,
    game: Res<Game>,
    assets: Res<BoardAssets>,
) {
    if !redraw.0 {
        return;
    }
    redraw.0 = false;

    for entity in &pieces {
        commands.entity(entity).despawn();
    }
    for entity in &highlights {
        commands.entity(entity).despawn();
    }

    if let Some(mv) = game.last_move {
        for square in [mv.from, mv.to] {
            spawn_highlight(
                &mut commands,
                square,
                perspective.0,
                Color::srgba(0.95, 0.80, 0.25, 0.45),
            );
        }
    }
    if in_check(&game.board) {
        let king = game.board.king_square(game.board.side_to_move);
        spawn_highlight(
            &mut commands,
            king,
            perspective.0,
            Color::srgba(0.90, 0.15, 0.15, 0.50),
        );
    }

    spawn_pieces(&mut commands, &game.board, &assets, perspective.0);
}

fn update_status_text(
    game: Res<Game>,
    engine_side: Res<EngineSide>,
    difficulty: Res<Difficulty>,
    link: Res<EngineLink>,
    mut status: Query<&mut Text2d, With<StatusText>>,
) {
    if !game.is_changed() && !engine_side.is_changed() && !difficulty.is_changed() {
        return;
    }

    let legal = legal_moves(&game.board);
    let mut message = if legal.is_empty() {
        if in_check(&game.board) {
            format!("Checkmate — {} wins", color_name(game.board.side_to_move.flip()))
        } else {
            "Stalemate — draw".to_string()
        }
    } else {
        let side = color_name(game.board.side_to_move);
        let check = if in_check(&game.board) { " (check)" } else { "" };
        format!("{side} to move{check}")
    };

    if !link.available {
        message.push_str("   ·   free play");
    } else if engine_side.0.is_some() {
        message.push_str(&format!("   ·   vs Stockfish · {}", DIFFICULTIES[difficulty.0].0));
    } else {
        message.push_str("   ·   free play — press E for engine");
    }

    for mut text in &mut status {
        text.0 = message.clone();
    }
}

/// Rebuild the side panel (material, captured pieces, move list) on each move.
fn update_panel(
    game: Res<Game>,
    assets: Res<BoardAssets>,
    mut commands: Commands,
    mut material: Query<&mut Text, With<MaterialText>>,
    captured_rows: Query<(Entity, &CapturedRow)>,
    move_box: Query<Entity, With<MoveListBox>>,
    children: Query<&Children>,
) {
    if !game.is_changed() {
        return;
    }

    // Material balance, in pawns.
    let advantage = material_points(&game.board, ChessColor::White)
        - material_points(&game.board, ChessColor::Black);
    let summary = match advantage {
        0 => "even".to_string(),
        d if d > 0 => format!("White +{d}"),
        d => format!("Black +{}", -d),
    };
    for mut text in &mut material {
        text.0 = format!("Material: {summary}");
    }

    // Captured-piece rows: each color's row shows the opponent pieces it took.
    for (row_entity, row) in &captured_rows {
        clear_children(&mut commands, row_entity, &children);
        let victim = row.0.flip();
        commands.entity(row_entity).with_children(|parent| {
            parent.spawn((
                Text::new(format!("{}: ", color_name(row.0))),
                TextFont {
                    font_size: 14.0,
                    ..default()
                },
                TextColor(Color::srgb(0.7, 0.72, 0.78)),
            ));
            for kind in CAPTURE_ORDER {
                for _ in 0..captured_count(&game.board, victim, kind) {
                    parent.spawn((
                        Node {
                            width: Val::Px(24.0),
                            height: Val::Px(24.0),
                            ..default()
                        },
                        ImageNode::new(assets.pieces[victim.index()][kind.index()].clone()),
                    ));
                }
            }
        });
    }

    // Move list: the most recent pairs, newest at the bottom.
    if let Ok(box_entity) = move_box.single() {
        clear_children(&mut commands, box_entity, &children);
        let rows = move_list_rows(&game.history);
        let skipped = rows.len().saturating_sub(MOVE_ROWS_SHOWN);
        commands.entity(box_entity).with_children(|parent| {
            if skipped > 0 {
                parent.spawn((
                    Text::new("…".to_string()),
                    TextFont {
                        font_size: 15.0,
                        ..default()
                    },
                    TextColor(Color::srgb(0.6, 0.6, 0.65)),
                ));
            }
            for row in &rows[skipped..] {
                parent.spawn((
                    Text::new(row.clone()),
                    TextFont {
                        font_size: 15.0,
                        ..default()
                    },
                    TextColor(Color::srgb(0.86, 0.87, 0.9)),
                ));
            }
        });
    }
}

// --- Helpers ----------------------------------------------------------------

/// Capture/display order: most valuable first.
const CAPTURE_ORDER: [PieceType; 5] = [
    PieceType::Queen,
    PieceType::Rook,
    PieceType::Bishop,
    PieceType::Knight,
    PieceType::Pawn,
];

fn starting_count(kind: PieceType) -> u32 {
    match kind {
        PieceType::Pawn => 8,
        PieceType::Knight | PieceType::Bishop | PieceType::Rook => 2,
        PieceType::Queen | PieceType::King => 1,
    }
}

fn piece_points(kind: PieceType) -> i32 {
    match kind {
        PieceType::Pawn => 1,
        PieceType::Knight | PieceType::Bishop => 3,
        PieceType::Rook => 5,
        PieceType::Queen => 9,
        PieceType::King => 0,
    }
}

/// How many pieces of `kind` `color` has lost (i.e. been captured).
fn captured_count(board: &Board, color: ChessColor, kind: PieceType) -> u32 {
    starting_count(kind).saturating_sub(board.pieces(color, kind).count())
}

fn material_points(board: &Board, color: ChessColor) -> i32 {
    PieceType::ALL
        .iter()
        .map(|&kind| piece_points(kind) * board.pieces(color, kind).count() as i32)
        .sum()
}

/// Format the move history into "N. white black" rows.
fn move_list_rows(history: &[String]) -> Vec<String> {
    (0..history.len())
        .step_by(2)
        .map(|i| {
            let number = i / 2 + 1;
            let white = &history[i];
            let black = history.get(i + 1).map(String::as_str).unwrap_or("");
            format!("{number}. {white} {black}")
        })
        .collect()
}

/// Despawn the current children of an entity (used before rebuilding a row).
fn clear_children(commands: &mut Commands, entity: Entity, children: &Query<&Children>) {
    if let Ok(kids) = children.get(entity) {
        for &child in kids {
            commands.entity(child).despawn();
        }
    }
}

fn color_name(color: ChessColor) -> &'static str {
    match color {
        ChessColor::White => "White",
        ChessColor::Black => "Black",
    }
}

/// World-space center of a square, given which color is at the bottom.
pub(crate) fn square_center(square: Square, perspective: ChessColor) -> (f32, f32) {
    let (file_i, rank_i) = match perspective {
        ChessColor::White => (square.file() as f32, square.rank() as f32),
        ChessColor::Black => (7.0 - square.file() as f32, 7.0 - square.rank() as f32),
    };
    let x = (file_i - 3.5) * SQUARE_SIZE + BOARD_OFFSET_X;
    let y = (rank_i - 3.5) * SQUARE_SIZE + BOARD_OFFSET_Y;
    (x, y)
}

/// Which square (if any) a world-space point falls in, given the perspective.
pub(crate) fn square_at(pos: Vec2, perspective: ChessColor) -> Option<Square> {
    let fx = ((pos.x - BOARD_OFFSET_X) / SQUARE_SIZE + 4.0).floor();
    let fy = ((pos.y - BOARD_OFFSET_Y) / SQUARE_SIZE + 4.0).floor();
    if !(0.0..8.0).contains(&fx) || !(0.0..8.0).contains(&fy) {
        return None;
    }
    let (file, rank) = match perspective {
        ChessColor::White => (fx as u8, fy as u8),
        ChessColor::Black => (7 - fx as u8, 7 - fy as u8),
    };
    Some(Square::from_file_rank(file, rank))
}

pub(crate) fn cursor_world_position(
    windows: &Query<&Window, With<PrimaryWindow>>,
    cameras: &Query<(&Camera, &GlobalTransform)>,
) -> Option<Vec2> {
    let window = windows.single().ok()?;
    let cursor = window.cursor_position()?;
    let (camera, cam_transform) = cameras.single().ok()?;
    camera.viewport_to_world_2d(cam_transform, cursor).ok()
}

fn spawn_highlight(commands: &mut Commands, square: Square, perspective: ChessColor, color: Color) {
    let (x, y) = square_center(square, perspective);
    commands.spawn((
        SquareHighlight,
        Sprite::from_color(color, Vec2::splat(SQUARE_SIZE)),
        Transform::from_xyz(x, y, Z_HIGHLIGHT),
    ));
}

fn spawn_pieces(commands: &mut Commands, board: &Board, assets: &BoardAssets, perspective: ChessColor) {
    for index in 0..64u8 {
        let square = Square::from_index(index);
        let Some(piece) = board.piece_at(square) else {
            continue;
        };
        let image = assets.pieces[piece.color.index()][piece.kind.index()].clone();
        let (x, y) = square_center(square, perspective);
        commands.spawn((
            PieceView,
            Sprite {
                image,
                custom_size: Some(Vec2::splat(PIECE_SIZE)),
                ..default()
            },
            Transform::from_xyz(x, y, Z_PIECE),
        ));
    }
}

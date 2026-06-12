//! Small shared helpers for the mode panels (review, puzzles): spawning text
//! and buttons as children, plus the panel color palette.

use bevy::prelude::*;

pub(crate) const TEXT: Color = Color::srgb(0.88, 0.89, 0.92);
pub(crate) const MUTED: Color = Color::srgb(0.62, 0.64, 0.70);
pub(crate) const ACCENT: Color = Color::srgb(0.20, 0.38, 0.55);
pub(crate) const GOOD: Color = Color::srgb(0.40, 0.74, 0.46);
pub(crate) const BAD: Color = Color::srgb(0.86, 0.34, 0.34);
pub(crate) const PANEL_BG: Color = Color::srgba(0.08, 0.08, 0.11, 0.94);

/// Spawn a text line as a child of `parent`, returning its entity.
pub(crate) fn spawn_text(
    commands: &mut Commands,
    parent: Entity,
    text: &str,
    size: f32,
    color: Color,
) -> Entity {
    commands
        .spawn((
            Text::new(text.to_string()),
            TextFont {
                font_size: size,
                ..default()
            },
            TextColor(color),
            ChildOf(parent),
        ))
        .id()
}

/// Spawn a labelled button (carrying `marker`) as a child of `parent`.
pub(crate) fn spawn_button<M: Bundle>(
    commands: &mut Commands,
    parent: Entity,
    label: &str,
    marker: M,
    width: f32,
    color: Color,
) -> Entity {
    let button = commands
        .spawn((
            Button,
            Interaction::default(),
            marker,
            Node {
                width: Val::Px(width),
                height: Val::Px(32.0),
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                margin: UiRect::vertical(Val::Px(1.0)),
                ..default()
            },
            BackgroundColor(color),
            ChildOf(parent),
        ))
        .id();
    spawn_text(commands, button, label, 14.0, TEXT);
    button
}

/// True if any interaction in the iterator was just pressed.
pub(crate) fn any_pressed<'a>(mut interactions: impl Iterator<Item = &'a Interaction>) -> bool {
    interactions.any(|i| *i == Interaction::Pressed)
}

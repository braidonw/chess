//! Fetching games from Chess.com's public API.
//!
//! Chess.com exposes a player's games as monthly archives, no auth needed:
//! `GET /pub/player/{user}/games/archives` lists the month URLs, and each month
//! URL returns that month's games (with their PGN inline). We walk the months
//! newest-first and collect standard-chess games up to a cap.
//!
//! The API requires a descriptive `User-Agent` or it rejects the request.

use serde_json::Value;

/// One game pulled from Chess.com, with the metadata we display in a list.
#[derive(Clone, Debug)]
pub struct ChessComGame {
    pub pgn: String,
    pub white: String,
    pub white_rating: u32,
    pub black: String,
    pub black_rating: u32,
    /// Chess.com per-side result strings, e.g. "win", "resigned", "checkmated",
    /// "agreed", "stalemate", "timeout". Exactly one side is "win" unless drawn.
    pub white_result: String,
    pub black_result: String,
    /// Number of full moves in the game (0 if the PGN couldn't be parsed).
    pub moves: u32,
    /// "bullet" | "blitz" | "rapid" | "daily".
    pub time_class: String,
    pub url: String,
    /// Unix timestamp the game ended (for ordering/display).
    pub end_time: u64,
}

/// Why fetching failed.
#[derive(Debug)]
pub enum FetchError {
    /// A transport-level problem (DNS, TLS, connection).
    Network(String),
    /// An HTTP error status; 404 usually means "no such user".
    Http(u16),
    /// The response wasn't the JSON shape we expected.
    Parse(String),
    /// The user exists but has no standard games to review.
    NoGames,
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FetchError::Network(e) => write!(f, "network error: {e}"),
            FetchError::Http(404) => write!(f, "no such Chess.com user (404)"),
            FetchError::Http(code) => write!(f, "Chess.com returned HTTP {code}"),
            FetchError::Parse(e) => write!(f, "unexpected response: {e}"),
            FetchError::NoGames => write!(f, "no standard games found for that user"),
        }
    }
}

impl std::error::Error for FetchError {}

const USER_AGENT: &str = "chess-review/0.1 (personal game-review tool)";

/// Fetch up to `max_games` of a user's most recent standard-chess games.
pub fn recent_games(username: &str, max_games: usize) -> Result<Vec<ChessComGame>, FetchError> {
    let user = username.trim().to_lowercase();
    let archives = get_json(&format!(
        "https://api.chess.com/pub/player/{user}/games/archives"
    ))?;
    let months = archives["archives"]
        .as_array()
        .ok_or_else(|| FetchError::Parse("missing 'archives' list".into()))?;

    let mut games = Vec::new();
    // Newest month first.
    for month_url in months.iter().rev() {
        if games.len() >= max_games {
            break;
        }
        let Some(url) = month_url.as_str() else {
            continue;
        };
        let month = get_json(url)?;
        let Some(month_games) = month["games"].as_array() else {
            continue;
        };
        // Newest game first within the month.
        for game in month_games.iter().rev() {
            if games.len() >= max_games {
                break;
            }
            // Skip variants (chess960 etc.) — our parser is standard chess.
            if game["rules"].as_str() != Some("chess") {
                continue;
            }
            let pgn = game["pgn"].as_str().unwrap_or_default();
            if pgn.is_empty() {
                continue;
            }
            games.push(ChessComGame {
                pgn: pgn.to_string(),
                white: side_field(game, "white", "username"),
                white_rating: side_rating(game, "white"),
                black: side_field(game, "black", "username"),
                black_rating: side_rating(game, "black"),
                white_result: side_field(game, "white", "result"),
                black_result: side_field(game, "black", "result"),
                moves: move_count(pgn),
                time_class: game["time_class"].as_str().unwrap_or_default().to_string(),
                url: game["url"].as_str().unwrap_or_default().to_string(),
                end_time: game["end_time"].as_u64().unwrap_or(0),
            });
        }
    }

    if games.is_empty() {
        return Err(FetchError::NoGames);
    }
    Ok(games)
}

fn side_field(game: &Value, side: &str, field: &str) -> String {
    game[side][field].as_str().unwrap_or("?").to_string()
}

fn side_rating(game: &Value, side: &str) -> u32 {
    game[side]["rating"].as_u64().unwrap_or(0) as u32
}

/// Count full moves by parsing the PGN; 0 if it doesn't parse.
fn move_count(pgn: &str) -> u32 {
    match chess_core::parse_pgn(pgn) {
        Ok(games) if !games.is_empty() => ((games[0].moves.len() + 1) / 2) as u32,
        _ => 0,
    }
}

fn get_json(url: &str) -> Result<Value, FetchError> {
    match ureq::get(url).set("User-Agent", USER_AGENT).call() {
        Ok(response) => response
            .into_json()
            .map_err(|e| FetchError::Parse(e.to_string())),
        Err(ureq::Error::Status(code, _)) => Err(FetchError::Http(code)),
        Err(ureq::Error::Transport(t)) => Err(FetchError::Network(t.to_string())),
    }
}

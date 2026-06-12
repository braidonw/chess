//! Generate a strengths-and-weaknesses report for a Chess.com player.
//!
//! Usage: `cargo run -p review --bin report -- <username> [games] [movetime_ms]`
//!
//! Analysis is the slow part (every position of every game), so it prints
//! per-game progress. Fewer games / lower movetime = faster but rougher.

use engine::Stockfish;
use review::{build_report, recent_games};

fn main() {
    let mut args = std::env::args().skip(1);
    let username = args.next().unwrap_or_else(|| {
        eprintln!("usage: report <username> [games] [movetime_ms]");
        std::process::exit(2);
    });
    let games_wanted: usize = args.next().and_then(|s| s.parse().ok()).unwrap_or(15);
    let movetime: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(150);

    eprintln!("Fetching up to {games_wanted} games for {username}...");
    let games = match recent_games(&username, games_wanted) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("fetch failed: {e}");
            std::process::exit(1);
        }
    };

    let mut engine = Stockfish::new().expect("launch stockfish");
    let report = build_report(&mut engine, &username, &games, movetime, |done, total| {
        eprint!("\ranalysing game {done}/{total}   ");
    })
    .expect("analysis");
    eprintln!("\n");

    print!("{}", report.render());
}

//! Fetch and list a Chess.com user's recent games.
//!
//! Usage: `cargo run -p review --example fetch -- <username> [count]`

use review::recent_games;

fn main() {
    let mut args = std::env::args().skip(1);
    let username = args.next().unwrap_or_else(|| {
        eprintln!("usage: fetch <username> [count]");
        std::process::exit(2);
    });
    let count: usize = args.next().and_then(|s| s.parse().ok()).unwrap_or(10);

    match recent_games(&username, count) {
        Ok(games) => {
            println!("{} recent games for {username}:\n", games.len());
            for (i, g) in games.iter().enumerate() {
                println!(
                    "{:>2}. [{}] {} ({}) [{}] vs {} ({}) [{}]  {} moves",
                    i + 1,
                    g.time_class,
                    g.white,
                    g.white_rating,
                    g.white_result,
                    g.black,
                    g.black_rating,
                    g.black_result,
                    g.moves,
                );
            }
        }
        Err(e) => {
            eprintln!("fetch failed: {e}");
            std::process::exit(1);
        }
    }
}

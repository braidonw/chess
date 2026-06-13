//! A thin client for a UCI engine — in practice, Stockfish.
//!
//! UCI (Universal Chess Interface) is a line-based text protocol over a child
//! process's stdin/stdout. We send commands like `position fen ...` and
//! `go movetime 500`; the engine streams back `info ...` lines and finally
//! `bestmove e2e4`. This wrapper hides the handshake and line-reading so the
//! rest of the app just asks "best move for this FEN?".
//!
//! Calls here are **blocking** — `best_move` waits for the engine to finish
//! thinking. Callers that can't block (like the Bevy UI thread) should drive
//! this from a worker thread.

use std::io::{self, BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

/// An engine evaluation, from the **side-to-move's** perspective: positive is
/// good for whoever is on move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Score {
    /// Centipawns (100 = a pawn).
    Cp(i32),
    /// Forced mate in this many moves (positive = side to move is mating,
    /// negative = side to move is getting mated).
    Mate(i32),
}

/// The result of analysing a position: its evaluation and the engine's choice.
#[derive(Clone, Debug)]
pub struct Analysis {
    pub score: Score,
    /// Best move in UCI form, or `None` at a terminal position.
    pub best_move: Option<String>,
    /// The principal variation (the engine's expected best line) in UCI moves.
    pub pv: Vec<String>,
}

/// A running UCI engine process.
pub struct Stockfish {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Stockfish {
    /// Launch `stockfish` from `PATH` and complete the UCI handshake.
    pub fn new() -> io::Result<Stockfish> {
        Stockfish::with_path("stockfish")
    }

    /// Launch a UCI engine at an explicit path and complete the handshake.
    pub fn with_path(path: &str) -> io::Result<Stockfish> {
        let mut child = Command::new(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = child
            .stdin
            .take()
            .expect("child spawned with piped stdin");
        let stdout = BufReader::new(
            child
                .stdout
                .take()
                .expect("child spawned with piped stdout"),
        );
        let mut engine = Stockfish {
            child,
            stdin,
            stdout,
        };
        engine.handshake()?;
        Ok(engine)
    }

    /// Cap engine strength to a "skill level" (0 = weakest, 20 = full strength).
    /// Handy for a fun, beatable opponent.
    pub fn set_skill_level(&mut self, level: u8) -> io::Result<()> {
        self.set_option("Skill Level", &level.min(20).to_string())
    }

    /// Limit the engine to roughly a target Elo rating.
    ///
    /// Note: Stockfish clamps this to its supported range (its floor is around
    /// 1320 Elo), so values below that won't make it play weaker — use
    /// [`set_skill_level`](Self::set_skill_level) for a genuinely weak opponent.
    pub fn set_elo(&mut self, elo: u32) -> io::Result<()> {
        self.set_option("UCI_LimitStrength", "true")?;
        self.set_option("UCI_Elo", &elo.to_string())
    }

    /// Remove any strength limit and play at full power.
    pub fn set_full_strength(&mut self) -> io::Result<()> {
        self.set_option("UCI_LimitStrength", "false")?;
        self.set_option("Skill Level", "20")
    }

    /// Tell the engine a fresh game is starting (clears its internal caches).
    pub fn new_game(&mut self) -> io::Result<()> {
        self.send("ucinewgame")?;
        self.sync()
    }

    /// Best move for `fen`, thinking for `movetime_ms` milliseconds.
    ///
    /// Returns the move in UCI long algebraic form (`"e2e4"`, `"e7e8q"`), or
    /// `None` when there is no legal move (checkmate/stalemate — the engine
    /// replies `bestmove (none)`).
    pub fn best_move(&mut self, fen: &str, movetime_ms: u32) -> io::Result<Option<String>> {
        self.send(&format!("position fen {fen}"))?;
        self.send(&format!("go movetime {movetime_ms}"))?;
        loop {
            let line = self.read_line()?;
            if let Some(rest) = line.strip_prefix("bestmove ") {
                let token = rest.split_whitespace().next().unwrap_or("(none)");
                return Ok(if token == "(none)" {
                    None
                } else {
                    Some(token.to_string())
                });
            }
        }
    }

    /// Evaluate a position: the score (side-to-move POV) and the best move.
    ///
    /// Reads the engine's streamed `info ... score ...` lines, keeping the last
    /// one (the deepest), and returns once `bestmove` arrives.
    pub fn analyse(&mut self, fen: &str, movetime_ms: u32) -> io::Result<Analysis> {
        self.send(&format!("position fen {fen}"))?;
        self.send(&format!("go movetime {movetime_ms}"))?;
        let mut score = Score::Cp(0);
        let mut pv = Vec::new();
        loop {
            let line = self.read_line()?;
            if let Some(parsed) = parse_score(&line) {
                score = parsed;
            }
            if let Some(line_pv) = parse_pv(&line) {
                pv = line_pv;
            }
            if let Some(rest) = line.strip_prefix("bestmove ") {
                let token = rest.split_whitespace().next().unwrap_or("(none)");
                let best_move = (token != "(none)").then(|| token.to_string());
                return Ok(Analysis {
                    score,
                    best_move,
                    pv,
                });
            }
        }
    }

    // --- Protocol plumbing --------------------------------------------------

    fn handshake(&mut self) -> io::Result<()> {
        self.send("uci")?;
        self.wait_for("uciok")?;
        self.sync()
    }

    /// Set a UCI option, then resync so the change has definitely taken effect.
    fn set_option(&mut self, name: &str, value: &str) -> io::Result<()> {
        self.send(&format!("setoption name {name} value {value}"))?;
        self.sync()
    }

    /// `isready`/`readyok` round-trip: a barrier that the engine has processed
    /// everything sent so far.
    fn sync(&mut self) -> io::Result<()> {
        self.send("isready")?;
        self.wait_for("readyok")
    }

    fn send(&mut self, command: &str) -> io::Result<()> {
        self.stdin.write_all(command.as_bytes())?;
        self.stdin.write_all(b"\n")?;
        self.stdin.flush()
    }

    fn read_line(&mut self) -> io::Result<String> {
        let mut line = String::new();
        if self.stdout.read_line(&mut line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "engine closed its output stream",
            ));
        }
        Ok(line.trim_end().to_string())
    }

    /// Read and discard lines until one whose first token is `token`.
    fn wait_for(&mut self, token: &str) -> io::Result<()> {
        loop {
            let line = self.read_line()?;
            if line.split_whitespace().next() == Some(token) {
                return Ok(());
            }
        }
    }
}

impl Drop for Stockfish {
    /// Ask the engine to quit and reap the process so we don't leak it.
    fn drop(&mut self) {
        let _ = self.send("quit");
        let _ = self.child.wait();
    }
}

/// Pull the principal variation (UCI moves after the `pv` token) from an
/// `info ... pv e2e4 e7e5 ...` line.
fn parse_pv(line: &str) -> Option<Vec<String>> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let i = tokens.iter().position(|&t| t == "pv")?;
    let moves: Vec<String> = tokens[i + 1..].iter().map(|s| s.to_string()).collect();
    (!moves.is_empty()).then_some(moves)
}

/// Pull a `Score` out of an `info ... score cp N` / `score mate N` line.
fn parse_score(line: &str) -> Option<Score> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let i = tokens.iter().position(|&t| t == "score")?;
    match (tokens.get(i + 1), tokens.get(i + 2)) {
        (Some(&"cp"), Some(value)) => value.parse().ok().map(Score::Cp),
        (Some(&"mate"), Some(value)) => value.parse().ok().map(Score::Mate),
        _ => None,
    }
}

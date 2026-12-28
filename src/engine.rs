//! `chess engine`: seats a UCI engine at the open board and plays its game.

use std::{
    env,
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use shakmaty::{Chess, Position, san::SanPlus, uci::UciMove};

use crate::server;

const THINK_MS: u32 = 1000;
/// How much of the expected line goes in the notes, in half-moves.
const LINE: usize = 6;

struct Engine {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    name: String,
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

/// The last thing an engine said about a position before it chose.
#[derive(Default)]
struct Thought {
    depth: u32,
    score: Option<Score>,
    line: Vec<UciMove>,
}

/// From the side to move, as UCI has it.
#[derive(Clone, Copy)]
enum Score {
    Centipawns(i32),
    Mate(i32),
}

impl Engine {
    fn start(elo: Option<u32>) -> Result<Self> {
        let program = env::var("CHESS_ENGINE").unwrap_or_else(|_| "stockfish".into());
        let mut child = Command::new(&program)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .with_context(|| format!("Cannot start {program}. Run this inside devenv shell"))?;
        let input = child.stdin.take().context("no stdin")?;
        let output = BufReader::new(child.stdout.take().context("no stdout")?);
        let mut engine = Self {
            child,
            input,
            output,
            name: program,
        };
        engine.tell("uci")?;
        let mut elo_range = None;
        loop {
            let line = engine.hear()?;
            if let Some(name) = line.strip_prefix("id name ") {
                engine.name = name.into();
            } else if line.starts_with("option name UCI_Elo ") {
                elo_range = number(&line, "min").zip(number(&line, "max"));
            } else if line == "uciok" {
                break;
            }
        }
        if let Some(elo) = elo {
            let Some((min, max)) = elo_range else {
                bail!("{} cannot limit its strength.", engine.name);
            };
            if !(min..=max).contains(&elo) {
                bail!("{} takes an Elo from {min} to {max}.", engine.name);
            }
            engine.tell("setoption name UCI_LimitStrength value true")?;
            engine.tell(&format!("setoption name UCI_Elo value {elo}"))?;
            engine.name += &format!(" ({elo})");
        }
        engine.tell("isready")?;
        while engine.hear()? != "readyok" {}
        Ok(engine)
    }

    fn tell(&mut self, line: &str) -> Result<()> {
        writeln!(self.input, "{line}").context("The engine stopped")
    }

    fn hear(&mut self) -> Result<String> {
        let mut line = String::new();
        if self.output.read_line(&mut line)? == 0 {
            bail!("The engine stopped.");
        }
        Ok(line.trim().into())
    }

    /// `moves` is the whole game, so the engine can see repetitions coming.
    fn choose(&mut self, moves: &str) -> Result<(UciMove, Thought)> {
        self.tell(&format!("position startpos moves {moves}"))?;
        self.tell(&format!("go movetime {THINK_MS}"))?;
        let mut thought = Thought::default();
        loop {
            let line = self.hear()?;
            if let Some(best) = line.strip_prefix("bestmove ") {
                let best = best.split_whitespace().next().unwrap_or_default();
                return Ok((best.parse()?, thought));
            }
            if let Some(next) = read_info(&line) {
                thought = next;
            }
        }
    }
}

/// The word after `key`, as a number.
fn number<T: std::str::FromStr>(line: &str, key: &str) -> Option<T> {
    let mut words = line.split_whitespace();
    words.find(|word| *word == key)?;
    words.next()?.parse().ok()
}

/// Reads an `info` line, unless it has no line of play or only bounds the score.
fn read_info(line: &str) -> Option<Thought> {
    let (about, play) = line.strip_prefix("info ")?.split_once(" pv ")?;
    if about.contains("bound") {
        return None;
    }
    Some(Thought {
        depth: number(about, "depth")?,
        score: number(about, "cp")
            .map(Score::Centipawns)
            .or_else(|| number(about, "mate").map(Score::Mate)),
        line: play
            .split_whitespace()
            .map_while(|mv| mv.parse().ok())
            .collect(),
    })
}

/// The engine's view of the position and its choice, for the people watching.
fn explain(position: &Chess, choice: &UciMove, thought: &Thought) -> String {
    let score = match thought.score {
        // Usual in chess: plus is good for White, whoever is to move.
        Some(Score::Centipawns(score)) => {
            let score = position.turn().fold_wb(score, -score);
            format!(
                "{:+.2} at depth {}.",
                f64::from(score) / 100.,
                thought.depth
            )
        }
        Some(Score::Mate(moves)) if moves > 0 => format!("Mate in {moves}."),
        Some(Score::Mate(moves)) => format!("Getting mated in {}.", -moves),
        None => String::new(),
    };
    let Some(best) = thought.line.first() else {
        return score;
    };
    if best != choice {
        // Usually a limited engine playing a weaker move on purpose, but the last
        // line can also be out of date by the time an engine at full strength moves.
        let best = sans(position, &thought.line[..1]).join(" ");
        return format!("{score} Also looked at {best}.");
    }
    let reply = &sans(position, &thought.line[..thought.line.len().min(LINE)])[1..];
    if reply.is_empty() {
        return score;
    }
    format!("{score} Expects {}.", reply.join(" "))
}

fn sans(position: &Chess, line: &[UciMove]) -> Vec<String> {
    let mut position = position.clone();
    line.iter()
        .map_while(|mv| {
            let mv = mv.to_move(&position).ok()?;
            Some(SanPlus::from_move_and_play_unchecked(&mut position, mv).to_string())
        })
        .collect()
}

fn replay(moves: &str) -> Result<Chess> {
    moves
        .split_whitespace()
        .try_fold(Chess::default(), |position, mv| {
            let mv = mv.parse::<UciMove>()?.to_move(&position)?;
            Ok(position.play(mv)?)
        })
}

fn ask(tool: &str, args: &Value) -> Result<Value> {
    let reply = server::request(tool, args)?;
    if let Some(error) = reply["error"].as_str() {
        bail!("{error}");
    }
    Ok(reply)
}

/// Takes a seat and plays until the game is over.
pub fn play(elo: Option<u32>) -> Result<()> {
    let mut engine = Engine::start(elo)?;
    let joined = ask("join_game", &json!({ "name": engine.name }))?;
    let token = &joined["token"];
    loop {
        let state = ask(
            "wait_for_turn",
            &json!({ "token": token, "timeout_seconds": 600 }),
        )?;
        if state["over"] == true {
            return Ok(());
        }
        if state["your_turn"] != true {
            continue;
        }
        let moves = state["moves"].as_str().unwrap_or_default();
        let position = replay(moves)?;
        let (choice, thought) = engine.choose(moves)?;
        ask(
            "make_move",
            &json!({
                "token": token,
                "move": choice.to_string(),
                "reasoning": explain(&position, &choice, &thought)
            }),
        )?;
    }
}

#[cfg(test)]
mod tests {
    use shakmaty::Color;

    use super::*;

    const INFO: &str = "info depth 18 seldepth 24 multipv 1 score cp 35 nodes 9 pv e7e5 g1f3 b8c6";

    #[test]
    fn notes_give_the_score_for_white_and_the_expected_line() {
        let position = replay("e2e4").unwrap();
        let thought = read_info(INFO).unwrap();
        assert_eq!(
            explain(&position, &thought.line[0], &thought),
            "-0.35 at depth 18. Expects Nf3 Nc6."
        );
        assert_eq!(
            explain(&position, &"a7a6".parse().unwrap(), &thought),
            "-0.35 at depth 18. Also looked at e5."
        );
    }

    #[test]
    fn mates_and_bounds_are_read() {
        let mate = read_info("info depth 9 score mate -3 pv e2e4").unwrap();
        assert!(matches!(mate.score, Some(Score::Mate(-3))));
        assert!(read_info("info depth 9 score cp 3 lowerbound pv e2e4").is_none());
        assert!(read_info("info string hello").is_none());
    }

    #[test]
    fn castling_replays_from_uci() {
        let position = replay("e2e4 e7e5 g1f3 b8c6 f1c4 f8c5 e1g1").unwrap();
        assert_eq!(position.turn(), Color::Black);
    }
}

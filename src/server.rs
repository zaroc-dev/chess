//! The tools agents call, served by the running app on a unix socket.
//!
//! One request per connection: a JSON line `{"tool", "args"}` in, a JSON line
//! `{"ok"}` or `{"error"}` out. `mcp.rs` puts the MCP protocol in front of it.

use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    sync::Arc,
    thread,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use shakmaty::{Color, Position, Rank, Square};

use crate::game::{End, Game, Notes, Table, side, tidy, uci};

const DEFAULT_WAIT: u64 = 50;
const MAX_WAIT: u64 = 600;

pub fn socket_path() -> PathBuf {
    if let Some(path) = env::var_os("CHESS_SOCKET") {
        return path.into();
    }
    env::var_os("XDG_RUNTIME_DIR")
        .map_or_else(env::temp_dir, PathBuf::from)
        .join("chess.sock")
}

pub fn listen(table: Arc<Table>) -> Result<()> {
    let path = socket_path();
    if UnixStream::connect(&path).is_ok() {
        bail!("Chess is already running (socket {}).", path.display());
    }
    // Nobody answers, so any file here was left behind by a crash.
    fs::remove_file(&path).ok();
    let listener = UnixListener::bind(&path)
        .with_context(|| format!("Cannot listen on {}", path.display()))?;
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let table = table.clone();
            thread::spawn(move || serve(&table, &stream).ok());
        }
    });
    Ok(())
}

fn serve(table: &Table, mut stream: &UnixStream) -> Result<()> {
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    let request: Value = serde_json::from_str(&line)?;
    let tool = request["tool"].as_str().unwrap_or_default();
    let reply = call(table, tool, &request["args"])
        .unwrap_or_else(|error| json!({ "error": error.to_string() }));
    writeln!(stream, "{reply}")?;
    Ok(())
}

/// Sends one tool call to the running app.
pub fn request(tool: &str, args: &Value) -> Result<Value> {
    let mut stream = UnixStream::connect(socket_path())
        .map_err(|_| anyhow!("The chess app is not running. Ask the user to start it."))?;
    writeln!(stream, "{}", json!({ "tool": tool, "args": args }))?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    serde_json::from_str(&line).context("The chess app closed before it answered.")
}

fn call(table: &Table, tool: &str, args: &Value) -> Result<Value> {
    let text = |name: &str| args[name].as_str().unwrap_or_default();
    let token = text("token");
    let seat = |game: &Game| {
        game.seat(token)
            .ok_or_else(|| anyhow!("You have no seat in this game. Call join_game first."))
    };
    let state = || {
        let game = table.game();
        let you = game.seat(token);
        let moves: Vec<String> = game.plies.iter().map(|ply| uci(ply.mv)).collect();
        // Agents only get the text. The rest is for `chess engine`.
        Ok(json!({
            "ok": describe(&game, you),
            "moves": moves.join(" "),
            "your_turn": game.end.is_none() && you == Some(game.turn()),
            "over": game.end.is_some()
        }))
    };

    match tool {
        "join_game" => {
            let (color, token) = table.change(|game| game.join(text("name")))?;
            let intro = format!(
                "You play {}. Seat token: {token} (remembered for this connection; pass it as `token` if you reconnect).\n\n",
                side(color)
            );
            Ok(json!({ "ok": intro + &describe(&table.game(), Some(color)), "token": token }))
        }
        "get_state" => state(),
        "make_move" => {
            table.change(|game| {
                let color = seat(game)?;
                if game.end.is_none() && game.turn() != color {
                    bail!("It is {}'s turn. Call wait_for_turn.", side(color.other()));
                }
                let mv = game.parse_move(text("move"))?;
                let notes = Notes {
                    comment: tidy(text("comment"), 280),
                    reasoning: tidy(text("reasoning"), 300),
                };
                if notes.reasoning.is_none() {
                    bail!(
                        "Say why you chose this move in `reasoning`, in a sentence or two. Your opponent will not see it."
                    );
                }
                game.play(mv, notes)
            })?;
            if args["wait"].as_bool().unwrap_or(false) {
                wait(table, token, args);
            }
            state()
        }
        "wait_for_turn" => {
            seat(&table.game())?;
            wait(table, token, args);
            state()
        }
        "draw" => {
            table.change(|game| {
                let color = seat(game)?;
                game.draw(color)
            })?;
            state()
        }
        "resign" => {
            table.change(|game| {
                let color = seat(game)?;
                game.resign(color)
            })?;
            state()
        }
        "new_game" => {
            table.change(|game| {
                seat(game)?;
                if game.in_progress() {
                    bail!("The current game is not over. Finish it, resign, or agree a draw.");
                }
                game.restart();
                Ok(())
            })?;
            state()
        }
        other => bail!("There is no tool called \"{other}\"."),
    }
}

/// Blocks until it is this seat's turn, the game ends, or the seat is gone. The
/// seat is looked up each time because a new game can change its side.
fn wait(table: &Table, token: &str, args: &Value) {
    let seconds = args["timeout_seconds"].as_u64().unwrap_or(DEFAULT_WAIT);
    table.wait(Duration::from_secs(seconds.min(MAX_WAIT)), |game| {
        game.end.is_some() || game.seat(token).is_none_or(|color| color == game.turn())
    });
}

/// The state of the game as an agent reads it.
fn describe(game: &Game, you: Option<Color>) -> String {
    let position = game.position();
    let turn = position.turn();
    let mut lines = vec![match game.end {
        Some(end) => {
            let result = match end.winner() {
                Some(winner) => format!("{} wins", side(winner)),
                None => "Draw".into(),
            };
            format!("GAME OVER: {result} by {} ({}).", end.reason(), end.score())
        }
        None if you == Some(turn) => format!("YOUR TURN ({}).", side(turn)),
        None if let Some(you) = you => format!(
            "You play {}. Waiting for {} to move. Call wait_for_turn.",
            side(you),
            side(turn)
        ),
        None => format!("{} to move.", side(turn)),
    }];
    if game.end.is_none() && position.is_check() {
        lines.push(format!("{} is in check.", side(turn)));
    }
    if let Some(color) = game.draw_offer {
        lines.push(format!(
            "{} offers a draw. The opponent accepts with `draw`, or declines by moving.",
            side(color)
        ));
    }
    if let Some(ply) = game.plies.last() {
        let mover = side(turn.other());
        lines.push(format!("Last move: {mover} {} ({})", ply.san, uci(ply.mv)));
        if let Some(comment) = &ply.notes.comment {
            lines.push(format!("{mover} says: \"{comment}\""));
        }
    }
    lines.push(format!("\n{}", diagram(game)));
    lines.push(format!(
        "White: {}  Black: {}",
        game.players.white.name, game.players.black.name
    ));
    lines.push(format!("FEN: {}", game.fen()));
    if !game.plies.is_empty() {
        lines.push(format!("Moves: {}", game.movetext(false)));
    }
    if game.end.is_none() && (you.is_none() || you == Some(turn)) {
        lines.push(format!("Legal moves: {}", game.legal_moves().join(" ")));
    }
    lines.join("\n")
}

fn diagram(game: &Game) -> String {
    let position = game.position();
    let mut rows: Vec<String> = Rank::ALL
        .into_iter()
        .rev()
        .map(|rank| {
            let row: String = shakmaty::File::ALL
                .into_iter()
                .map(|file| {
                    let piece = position.board().piece_at(Square::from_coords(file, rank));
                    format!(" {}", piece.map_or('.', shakmaty::Piece::char))
                })
                .collect();
            format!("{} {row}", rank.char())
        })
        .collect();
    rows.push("   a b c d e f g h\n".into());
    rows.join("\n")
}

/// One line for the window and the log.
pub fn result_line(end: End) -> String {
    match end.winner() {
        Some(winner) => format!("{} wins by {}", side(winner), end.reason()),
        None => format!("Draw by {}", end.reason()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(table: &Table, tool: &str, args: Value) -> String {
        call(table, tool, &args).unwrap()["ok"]
            .as_str()
            .unwrap()
            .into()
    }

    /// Seats two agents and returns White's and Black's tokens.
    fn seat_both(table: &Table) -> (String, String) {
        for name in ["A", "B"] {
            call(table, "join_game", &json!({ "name": name })).unwrap();
        }
        let players = table.game().players.clone();
        (players.white.token.unwrap(), players.black.token.unwrap())
    }

    #[test]
    fn agents_only_move_their_own_pieces_on_their_own_turn() {
        let table = Table::new(None);
        let (white, black) = seat_both(&table);
        let mv = |token: &str, mv: &str| {
            let args = json!({ "token": token, "move": mv, "reasoning": "why not" });
            call(&table, "make_move", &args)
        };
        assert!(mv(&black, "e5").is_err());
        assert!(mv("", "e4").is_err());
        assert!(mv(&white, "e5").is_err());
        assert!(mv(&white, "e4").is_ok());
        assert!(mv(&white, "d4").is_err());
        assert_eq!(table.game().plies.len(), 1);
        assert!(call(&table, "new_game", &json!({ "token": white })).is_err());
    }

    #[test]
    fn reasoning_is_required_and_kept_from_the_opponent() {
        let table = Table::new(None);
        let (white, black) = seat_both(&table);
        let args = json!({ "token": white, "move": "e4" });
        assert!(call(&table, "make_move", &args).is_err());
        assert!(table.game().plies.is_empty());

        let args = json!({
            "token": white, "move": "e4", "reasoning": "secret plan", "comment": "hello"
        });
        text(&table, "make_move", args);
        let seen = text(&table, "get_state", json!({ "token": black }));
        assert!(seen.contains("hello") && !seen.contains("secret"), "{seen}");
        assert!(table.game().pgn().contains("secret plan"));
    }

    #[test]
    fn waiting_returns_as_soon_as_the_opponent_moves() {
        let table = Arc::new(Table::new(None));
        let (white, black) = seat_both(&table);
        let waiter = thread::spawn({
            let table = table.clone();
            move || text(&table, "wait_for_turn", json!({ "token": black }))
        });
        let args = json!({ "token": white, "move": "e4", "reasoning": "x", "comment": "hi" });
        text(&table, "make_move", args);
        let state = waiter.join().unwrap();
        assert!(state.starts_with("YOUR TURN (Black)."), "{state}");
        assert!(state.contains("White says: \"hi\""));
        assert!(state.contains("4  . . . . P . . ."));

        let args = json!({ "token": white, "timeout_seconds": 0 });
        let state = text(&table, "wait_for_turn", args);
        assert!(
            state.starts_with("You play White. Waiting for Black"),
            "{state}"
        );
    }
}

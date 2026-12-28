//! `chess mcp`: an MCP server on stdio that forwards tool calls to the running
//! app. `chess call`: a one-shot MCP client for shells and scripts.

use std::{
    env,
    io::{self, BufRead, BufReader, Write},
    process::{ChildStdin, Command, Stdio},
    sync::{Arc, Mutex, PoisonError},
    thread,
};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::server;

/// Newest first. An unknown request gets the newest, as the spec asks.
const PROTOCOLS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "Play chess on the user's desktop board. Call join_game once, then \
repeat: wait_for_turn until it is your turn, then make_move. If wait_for_turn times out, call it \
again. Stop when the state says GAME OVER. The game tosses a coin for sides. Every move needs a \
short reasoning note, which is shown to people watching but not to your opponent.";

fn tools() -> Value {
    let token = json!({
        "type": "string",
        "description": "Seat token from join_game. Only needed after reconnecting."
    });
    let timeout = json!({
        "type": "integer", "minimum": 0, "maximum": 600,
        "description": "How long to wait, in seconds. Default 50."
    });
    let tool = |name: &str, about: &str, read_only: bool, required: Value, properties: Value| {
        json!({
            "name": name,
            "description": about,
            "inputSchema": {
                "type": "object", "properties": properties, "required": required,
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": read_only, "destructiveHint": false, "openWorldHint": false
            }
        })
    };
    json!([
        tool(
            "join_game",
            "Take a seat at the board. The game tosses a coin to decide who plays White. A seat no agent has taken is played by the person at the window.",
            false,
            json!(["name"]),
            json!({
                "name": { "type": "string", "description": "Name to show beside the board." }
            })
        ),
        tool(
            "get_state",
            "Show the board, FEN, moves so far and legal moves.",
            true,
            json!([]),
            json!({ "token": token })
        ),
        tool(
            "make_move",
            "Play a move on your turn.",
            false,
            json!(["move", "reasoning"]),
            json!({
                "move": { "type": "string", "description": "SAN (Nf3, O-O, e8=Q) or UCI (g1f3, e1g1, e7e8q)." },
                "reasoning": {
                    "type": "string",
                    "description": "The idea behind this move in one or two short sentences, up to 300 characters, for the people watching. A summary, not your full analysis. Your opponent does not see it."
                },
                "comment": { "type": "string", "description": "Optional remark shown beside the board and to your opponent, up to 280 characters." },
                "wait": { "type": "boolean", "description": "Also wait for the opponent's reply, like wait_for_turn." },
                "timeout_seconds": timeout,
                "token": token
            })
        ),
        tool(
            "wait_for_turn",
            "Block until it is your turn or the game ends, then show the state.",
            true,
            json!([]),
            json!({ "timeout_seconds": timeout, "token": token })
        ),
        tool(
            "draw",
            "Offer a draw, or accept the opponent's offer. Making a move declines an offer.",
            false,
            json!([]),
            json!({ "token": token })
        ),
        tool(
            "resign",
            "Give up the game.",
            false,
            json!([]),
            json!({ "token": token })
        ),
        tool(
            "new_game",
            "Set the pieces up again once the game is over. Both sides keep their seats.",
            false,
            json!([]),
            json!({ "token": token })
        ),
    ])
}

/// The seat this connection joined with.
type Seat = Arc<Mutex<Option<String>>>;

pub fn serve() -> Result<()> {
    let seat = Seat::default();
    let mut calls = Vec::new();
    for line in io::stdin().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            send(&failure(&Value::Null, -32700, "Parse error"));
            continue;
        };
        // Notifications and responses carry no request to answer.
        let (Some(id), Some(method)) = (message.get("id"), message["method"].as_str()) else {
            continue;
        };
        if method == "tools/call" {
            // Waiting for a turn must not hold up pings or other calls.
            let (id, params, seat) = (id.clone(), message["params"].clone(), seat.clone());
            calls.retain(|call: &thread::JoinHandle<()>| !call.is_finished());
            calls.push(thread::spawn(move || {
                send(&success(&id, call_tool(&params, &seat)));
            }));
            continue;
        }
        send(&match method {
            "initialize" => {
                let asked = message["params"]["protocolVersion"].as_str().unwrap_or("");
                let version = PROTOCOLS
                    .into_iter()
                    .find(|version| *version == asked)
                    .unwrap_or(PROTOCOLS[0]);
                success(
                    id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "chess", "version": env!("CARGO_PKG_VERSION") },
                        "instructions": INSTRUCTIONS
                    }),
                )
            }
            "ping" => success(id, json!({})),
            "tools/list" => success(id, json!({ "tools": tools() })),
            _ => failure(id, -32601, "Method not found"),
        });
    }
    for call in calls {
        call.join().ok();
    }
    Ok(())
}

fn call_tool(params: &Value, seat: &Seat) -> Value {
    let mut args = match &params["arguments"] {
        Value::Object(args) => args.clone(),
        _ => serde_json::Map::new(),
    };
    let seat = || seat.lock().unwrap_or_else(PoisonError::into_inner);
    if !args.contains_key("token")
        && let Some(token) = seat().clone()
    {
        args.insert("token".into(), token.into());
    }
    let tool = params["name"].as_str().unwrap_or_default();
    let reply = server::request(tool, &args.into())
        .unwrap_or_else(|error| json!({ "error": error.to_string() }));
    if let Some(token) = reply["token"].as_str() {
        *seat() = Some(token.into());
    }
    let (text, is_error) = match reply["error"].as_str() {
        Some(error) => (error, true),
        None => (reply["ok"].as_str().unwrap_or_default(), false),
    };
    json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
}

fn success(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn failure(id: &Value, code: i32, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn send(message: &Value) {
    // If the client has gone there is nobody left to tell.
    let mut out = io::stdout().lock();
    writeln!(out, "{message}").and_then(|()| out.flush()).ok();
}

/// Starts `chess mcp`, makes one tool call through it and prints the answer.
/// Returns whether the call succeeded.
pub fn call_once(tool: &str, args: &str) -> Result<bool> {
    let args: Value = serde_json::from_str(args).context("Arguments must be a JSON object")?;
    let mut child = Command::new(env::current_exe()?)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().context("no stdin")?;
    let mut output = BufReader::new(child.stdout.take().context("no stdout")?);
    let mut ask = |input: &mut ChildStdin, message: Value| -> Result<Value> {
        writeln!(input, "{message}")?;
        let mut line = String::new();
        output.read_line(&mut line)?;
        let reply: Value = serde_json::from_str(&line)?;
        if let Some(error) = reply["error"]["message"].as_str() {
            bail!("{error}");
        }
        Ok(reply["result"].clone())
    };
    ask(
        &mut input,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": PROTOCOLS[0], "capabilities": {},
                "clientInfo": { "name": "chess-call", "version": env!("CARGO_PKG_VERSION") }
            }
        }),
    )?;
    writeln!(
        input,
        "{}",
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    )?;
    let result = ask(
        &mut input,
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": tool, "arguments": args }
        }),
    )?;
    drop(input);
    child.wait()?;
    println!("{}", result["content"][0]["text"].as_str().unwrap_or(""));
    Ok(!result["isError"].as_bool().unwrap_or(false))
}

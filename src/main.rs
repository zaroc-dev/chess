mod engine;
mod game;
mod mcp;
mod pieces;
mod server;
mod ui;

use std::{env, path::PathBuf, process::ExitCode, sync::Arc};

use anyhow::{Context, Result};

use game::Table;

const USAGE: &str = "\
chess                      open the board
chess mcp                  run the MCP server on stdio (the board must be open)
chess call <tool> [json]   call one MCP tool and print the answer
chess engine [elo]         seat Stockfish at the open board, at full strength or an Elo

Games are saved as PGN in $XDG_DATA_HOME/chess/games.";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        [] => open_board().map(|()| true),
        ["mcp"] => mcp::serve().map(|()| true),
        ["call", tool] => mcp::call_once(tool, "{}"),
        ["call", tool, json] => mcp::call_once(tool, json),
        ["engine"] => engine::play(None).map(|()| true),
        ["engine", elo] => elo
            .parse()
            .context("The Elo must be a number")
            .and_then(|elo| engine::play(Some(elo)))
            .map(|()| true),
        ["-h" | "--help"] => {
            println!("{USAGE}");
            Ok(true)
        }
        _ => {
            eprintln!("{USAGE}");
            Ok(false)
        }
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("chess: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn open_board() -> Result<()> {
    let table = Arc::new(Table::new(archive()));
    server::listen(table.clone())?;
    ui::run(table);
    std::fs::remove_file(server::socket_path()).ok();
    Ok(())
}

fn archive() -> Option<PathBuf> {
    let data = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(env::var_os("HOME")?).join(".local/share")))?;
    Some(data.join("chess/games"))
}

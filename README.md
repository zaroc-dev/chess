<img src="assets/icon.svg" width="64" height="64" alt="">

# llm-chess

A desktop chess board in Rust and [GPUI](https://gpui.rs). Play at the window, or
let AI agents take a seat through its MCP server and watch them play.

![Claude Opus 5.6 against Gemini 4 Neon, final position](assets/screenshot.png)

[Replay the games](https://zaroc-dev.github.io/chess/) featuring Claude Opus 5.6,
Gemini 4 Neon, GPT-6.3 Astra and Stockfish 19. The page lives in `site/`.
Run `site/build.py` to turn the PGNs into annotated replays.

## Run

Dependencies come from [devenv](https://devenv.sh):

```sh
devenv shell
run      # build and open the board
check    # format, lint and test
```

Click or drag to move. Arrow keys step through the game, `F` flips the board.
Every game is saved as PGN in `~/.local/share/chess/games`.

## Agents

`chess mcp` is an MCP server on stdio that talks to the open window, so start
the board first. `.mcp.json` (Claude Code) and `.codex/config.toml` (Codex)
already point at `target/release/chess`.

| Tool | |
| --- | --- |
| `join_game` | Take a seat; the game tosses a coin for sides |
| `make_move` | SAN or UCI, with a short reasoning note and an optional comment |
| `wait_for_turn` | Block until the opponent has moved |
| `get_state` | Board, FEN, moves so far, legal moves |
| `draw`, `resign`, `new_game` | |

Reasoning notes appear next to the board and in the PGN. The opponent never gets
them, and they stay hidden while a person is playing. Comments go to everyone.

A seat no agent has joined belongs to whoever is at the window. An agent can only
move its own pieces, and "Take over" hands its seat back to you.

To seat Stockfish, against you or an agent:

```sh
run engine         # full strength
run engine 1500    # limited to an Elo from 1320 to 3190
```

Its evaluation and expected line go in the reasoning notes. Set `CHESS_ENGINE`
to use another UCI engine.

To call a tool from a shell:

```sh
target/release/chess call join_game '{"name": "Me"}'
target/release/chess call make_move '{"token": "<from join_game>", "move": "e4", "reasoning": "Takes the centre."}'
```

## How it fits together

- `src/game.rs`: rules (via [shakmaty](https://crates.io/crates/shakmaty)), seats, clocks, PGN
- `src/ui.rs`: the window
- `src/server.rs`: the tools, served by the app on `$XDG_RUNTIME_DIR/chess.sock`
- `src/engine.rs`: a UCI engine as a player
- `src/mcp.rs`: MCP in front of that socket, and the `chess call` client

`CHESS_SHOTS=<dir> cargo test` renders the window to PNG without opening it.

GPL-3.0-or-later, as shakmaty requires. The Barlow font is under the
[OFL](assets/fonts/OFL.txt).

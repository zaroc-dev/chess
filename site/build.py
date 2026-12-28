"""Turns pgn/*.pgn into games.js, with a Stockfish evaluation of every position.

nix shell --impure --expr 'with import <nixpkgs> {}; [ stockfish (python3.withPackages (p: [ p.chess ])) ]' -c python3 site/build.py
"""

import io
import json
import math
import re
from pathlib import Path

import chess.engine
import chess.pgn

HERE = Path(__file__).parent
ORDER = ["neon-astra", "stockfish", "neon", "astra"]
THINK = chess.engine.Limit(time=0.6)


def chance(cp):
    """White's winning chances in percent, by Lichess's formula."""
    return 100 / (1 + math.exp(-0.00368208 * max(-1000, min(1000, cp))))


def notes(comment):
    said, _, why = comment.partition("Reasoning: ")
    return " ".join(said.split()), " ".join(why.split())


def look(engine, board):
    if board.is_checkmate():
        return (-10000 if board.turn else 10000), None
    info = engine.analyse(board, THINK)
    best = board.san(info["pv"][0]) if info.get("pv") else None
    return info["score"].white().score(mate_score=10000), best


def read(engine, name):
    text = (HERE / f"pgn/{name}.pgn").read_text()
    # One comment per move, so that python-chess keeps the two parts together.
    game = chess.pgn.read_game(io.StringIO(re.sub(r"\} \{", " ", text)))
    board = game.board()
    score, best = look(engine, board)
    plies = [{"fen": board.board_fen(), "cp": score}]
    for node in game.mainline():
        white, san = board.turn, board.san(node.move)
        board.push(node.move)
        after, reply = look(engine, board)
        lost = (chance(score) - chance(after)) * (1 if white else -1)
        ply = {
            "san": san,
            "uci": node.move.uci(),
            "fen": board.board_fen(),
            "check": board.is_check(),
            "cp": after,
        }
        said, why = notes(node.comment)
        if said:
            ply["said"] = said
        if why:
            ply["why"] = why
        if lost >= 10 and best != san:
            ply["slip"] = "blunder" if lost >= 30 else "mistake" if lost >= 20 else "inaccuracy"
            ply["best"] = best
        plies.append(ply)
        score, best = after, reply
    head = game.headers
    keep = "".join(f'[{key} "{head[key]}"]\n' for key in ("Date", "White", "Black", "Result"))
    moves = game.accept(chess.pgn.StringExporter(headers=False, comments=False, columns=None))
    return {
        "id": name,
        "white": head["White"],
        "black": head["Black"],
        "result": head["Result"],
        "pgn": f"{keep}\n{moves}",
        "plies": plies,
    }


with chess.engine.SimpleEngine.popen_uci("stockfish") as engine:
    engine.configure({"Threads": 4, "Hash": 256})
    games = [read(engine, name) for name in ORDER]
(HERE / "games.js").write_text(
    "const GAMES = " + json.dumps(games, ensure_ascii=False, separators=(",", ":")) + ";\n"
)
for game in games:
    print(game["id"], len(game["plies"]) - 1)
    for index, ply in enumerate(game["plies"][1:]):
        if "slip" in ply:
            print(f"  {index // 2 + 1}{'...' if index % 2 else '.'}{ply['san']} {ply['slip']}, {ply['best']}, now {ply['cp'] / 100:+.2f}")

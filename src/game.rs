//! The game itself: rules, seats, clocks and the record of play.
//!
//! `Table` is the one shared copy. The window and the socket server both change
//! it through `Table::change`, which wakes agents waiting for a turn and redraws
//! the board.

use std::{
    fmt::Write as _,
    fs,
    hash::{BuildHasher, Hasher, RandomState},
    path::PathBuf,
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Result, anyhow, bail};
use futures::channel::mpsc::UnboundedSender;
use shakmaty::{
    ByColor, CastlingMode, CastlingSide, Chess, Color, EnPassantMode, File, KnownOutcome, Move,
    Outcome, Position, Square,
    fen::{Epd, Fen},
    san::SanPlus,
    uci::UciMove,
};

/// Whoever sits on one side. A seat without a token is played in the window.
#[derive(Clone)]
pub struct Player {
    pub name: String,
    pub token: Option<String>,
    pub spent: Duration,
}

impl Player {
    fn local(color: Color) -> Self {
        Self {
            name: side(color).into(),
            token: None,
            spent: Duration::ZERO,
        }
    }

    pub fn is_agent(&self) -> bool {
        self.token.is_some()
    }
}

/// What a player says about a move.
#[derive(Clone, Default)]
pub struct Notes {
    /// Table talk, for the opponent as well.
    pub comment: Option<String>,
    /// Why the move was chosen. For whoever is watching, never the opponent.
    pub reasoning: Option<String>,
}

#[derive(Clone)]
pub struct Ply {
    pub mv: Move,
    pub san: String,
    pub notes: Notes,
    pub after: Chess,
    /// Identifies the position for the repetition rule.
    key: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum End {
    Checkmate(Color),
    Resignation(Color),
    Stalemate,
    Material,
    Threefold,
    FiftyMoves,
    Agreement,
}

impl End {
    pub fn winner(self) -> Option<Color> {
        match self {
            End::Checkmate(color) | End::Resignation(color) => Some(color),
            _ => None,
        }
    }

    pub fn score(self) -> &'static str {
        match self.winner() {
            Some(Color::White) => "1-0",
            Some(Color::Black) => "0-1",
            None => "1/2-1/2",
        }
    }

    pub fn reason(self) -> &'static str {
        match self {
            End::Checkmate(_) => "checkmate",
            End::Resignation(_) => "resignation",
            End::Stalemate => "stalemate",
            End::Material => "insufficient material",
            End::Threefold => "threefold repetition",
            End::FiftyMoves => "the fifty-move rule",
            End::Agreement => "agreement",
        }
    }
}

#[derive(Clone)]
pub struct Game {
    pub players: ByColor<Player>,
    pub plies: Vec<Ply>,
    pub end: Option<End>,
    pub draw_offer: Option<Color>,
    pub started: SystemTime,
    /// Set once the first move is played.
    turn_since: Option<Instant>,
}

impl Default for Game {
    fn default() -> Self {
        Self {
            players: ByColor {
                white: Player::local(Color::White),
                black: Player::local(Color::Black),
            },
            plies: Vec::new(),
            end: None,
            draw_offer: None,
            started: SystemTime::now(),
            turn_since: None,
        }
    }
}

impl Game {
    pub fn position(&self) -> Chess {
        self.position_after(self.plies.len())
    }

    /// The position once `plies` half-moves have been played.
    pub fn position_after(&self, plies: usize) -> Chess {
        match plies.checked_sub(1) {
            Some(last) => self.plies[last].after.clone(),
            None => Chess::default(),
        }
    }

    pub fn turn(&self) -> Color {
        self.position().turn()
    }

    pub fn in_progress(&self) -> bool {
        self.end.is_none() && !self.plies.is_empty()
    }

    pub fn elapsed(&self, color: Color) -> Duration {
        let running = match self.turn_since {
            Some(since) if self.end.is_none() && self.turn() == color => since.elapsed(),
            _ => Duration::ZERO,
        };
        self.players.get(color).spent + running
    }

    /// Reads SAN ("Nf3", "O-O", "e8=Q") or UCI ("g1f3", "e7e8q").
    pub fn parse_move(&self, text: &str) -> Result<Move> {
        let position = self.position();
        let text = text.trim();
        if let Ok(uci) = text.parse::<UciMove>()
            && let Ok(mv) = uci.to_move(&position)
        {
            return Ok(mv);
        }
        let san: SanPlus = text
            .parse()
            .map_err(|_| anyhow!("\"{text}\" is not a move. Use SAN (Nf3) or UCI (g1f3)."))?;
        san.san.to_move(&position).map_err(|_| {
            anyhow!(
                "{text} is not legal here. Legal moves: {}",
                self.legal_moves().join(" ")
            )
        })
    }

    pub fn legal_moves(&self) -> Vec<String> {
        if self.end.is_some() {
            return Vec::new();
        }
        let position = self.position();
        position
            .legal_moves()
            .iter()
            .map(|mv| SanPlus::from_move(position.clone(), *mv).to_string())
            .collect()
    }

    pub fn play(&mut self, mv: Move, notes: Notes) -> Result<()> {
        if self.end.is_some() {
            bail!("The game is over.");
        }
        let before = self.position();
        let color = before.turn();
        let after = before
            .clone()
            .play(mv)
            .map_err(|_| anyhow!("That move is not legal here."))?;
        if self.plies.is_empty() {
            self.started = SystemTime::now();
        }
        self.players.get_mut(color).spent = self.elapsed(color);
        self.turn_since = Some(Instant::now());
        self.plies.push(Ply {
            mv,
            san: SanPlus::from_move(before, mv).to_string(),
            notes,
            key: key(&after),
            after,
        });
        // Moving declines the opponent's draw offer.
        if self.draw_offer == Some(color.other()) {
            self.draw_offer = None;
        }
        self.end = self.find_end();
        Ok(())
    }

    fn find_end(&self) -> Option<End> {
        let position = self.position();
        match position.outcome() {
            Outcome::Known(KnownOutcome::Decisive { winner }) => {
                return Some(End::Checkmate(winner));
            }
            Outcome::Known(KnownOutcome::Draw) if position.is_stalemate() => {
                return Some(End::Stalemate);
            }
            Outcome::Known(KnownOutcome::Draw) => return Some(End::Material),
            Outcome::Unknown => {}
        }
        let current = key(&position);
        let seen = self.plies.iter().filter(|ply| ply.key == current).count()
            + usize::from(key(&Chess::default()) == current);
        if seen >= 3 {
            Some(End::Threefold)
        } else if position.halfmoves() >= 100 {
            Some(End::FiftyMoves)
        } else {
            None
        }
    }

    fn finish(&mut self, end: End) {
        let turn = self.turn();
        self.players.get_mut(turn).spent = self.elapsed(turn);
        self.draw_offer = None;
        self.end = Some(end);
    }

    pub fn resign(&mut self, color: Color) -> Result<()> {
        if self.end.is_some() {
            bail!("The game is over.");
        }
        self.finish(End::Resignation(color.other()));
        Ok(())
    }

    /// Offers a draw, or accepts the one the opponent has offered.
    pub fn draw(&mut self, color: Color) -> Result<()> {
        if self.end.is_some() {
            bail!("The game is over.");
        }
        if self.draw_offer == Some(color.other()) {
            self.finish(End::Agreement);
        } else {
            self.draw_offer = Some(color);
        }
        Ok(())
    }

    /// Sets the pieces up again and tosses a coin for sides. Agents stay seated.
    pub fn restart(&mut self) {
        let mut players = self.players.clone();
        if coin() {
            players.swap();
        }
        for (color, player) in players.as_mut().zip_color() {
            player.spent = Duration::ZERO;
            if !player.is_agent() {
                *player = Player::local(color);
            }
        }
        *self = Self {
            players,
            ..Self::default()
        };
    }

    /// Seats an agent and returns its token. A coin decides the side, unless the
    /// other seat is taken or the person at the window has already moved.
    pub fn join(&mut self, name: &str) -> Result<(Color, String)> {
        let name = tidy(name, 32).ok_or_else(|| anyhow!("Give a name to play under."))?;
        let free = |color: Color| !self.players.get(color).is_agent();
        let color = match (free(Color::White), free(Color::Black)) {
            (true, true) if self.plies.is_empty() => Color::from_white(coin()),
            (true, true) => self.turn(),
            (true, false) => Color::White,
            (false, true) => Color::Black,
            (false, false) => bail!("Both seats are taken."),
        };
        let token = format!("{:08x}", random() >> 32);
        let player = self.players.get_mut(color);
        player.name = name;
        player.token = Some(token.clone());
        Ok((color, token))
    }

    /// Hands an agent's seat back to the window.
    pub fn release(&mut self, color: Color) {
        let player = self.players.get_mut(color);
        player.name = side(color).into();
        player.token = None;
    }

    pub fn seat(&self, token: &str) -> Option<Color> {
        Color::ALL
            .into_iter()
            .find(|color| self.players.get(*color).token.as_deref() == Some(token))
    }

    pub fn fen(&self) -> String {
        Fen::from_position(&self.position(), EnPassantMode::Legal).to_string()
    }

    /// The moves in PGN, with everything the players said about them if `notes`.
    pub fn movetext(&self, notes: bool) -> String {
        let mut text = String::new();
        let mut number_next = true;
        for (index, ply) in self.plies.iter().enumerate() {
            if index > 0 {
                text.push(' ');
            }
            if index % 2 == 0 {
                let _ = write!(text, "{}. ", index / 2 + 1);
            } else if number_next {
                let _ = write!(text, "{}... ", index / 2 + 1);
            }
            text.push_str(&ply.san);
            number_next = false;
            if !notes {
                continue;
            }
            let said = [
                ("", &ply.notes.comment),
                ("Reasoning: ", &ply.notes.reasoning),
            ];
            for (label, note) in said {
                if let Some(note) = note {
                    let _ = write!(text, " {{{label}{}}}", note.replace(['{', '}'], ""));
                    number_next = true;
                }
            }
        }
        text
    }

    pub fn pgn(&self) -> String {
        let score = self.end.map_or("*", End::score);
        let quote = |text: &str| text.replace('\\', "\\\\").replace('"', "\\\"");
        let mut pgn = format!(
            "[Event \"Casual game\"]\n[Site \"?\"]\n[Date \"{}\"]\n[Round \"-\"]\n[White \"{}\"]\n[Black \"{}\"]\n[Result \"{score}\"]\n",
            pgn_date(self.started),
            quote(&self.players.white.name),
            quote(&self.players.black.name),
        );
        if let Some(end) = self.end {
            let _ = writeln!(pgn, "[Termination \"{}\"]", end.reason());
        }
        let moves = self.movetext(true);
        let gap = if moves.is_empty() { "" } else { " " };
        let _ = writeln!(pgn, "\n{moves}{gap}{score}");
        pgn
    }
}

pub struct Table {
    game: Mutex<Game>,
    changed: Condvar,
    redraw: Mutex<Option<UnboundedSender<()>>>,
    /// Where finished and running games are kept as PGN.
    archive: Option<PathBuf>,
}

impl Table {
    pub fn new(archive: Option<PathBuf>) -> Self {
        Self {
            game: Mutex::new(Game::default()),
            changed: Condvar::new(),
            redraw: Mutex::new(None),
            archive,
        }
    }

    pub fn on_change(&self, redraw: UnboundedSender<()>) {
        *lock(&self.redraw) = Some(redraw);
    }

    pub fn game(&self) -> MutexGuard<'_, Game> {
        lock(&self.game)
    }

    pub fn change<R>(&self, change: impl FnOnce(&mut Game) -> R) -> R {
        let mut game = self.game();
        let result = change(&mut game);
        self.save(&game);
        drop(game);
        self.changed.notify_all();
        if let Some(redraw) = &*lock(&self.redraw) {
            redraw.unbounded_send(()).ok();
        }
        result
    }

    /// Blocks until `ready` holds or the timeout passes.
    pub fn wait(&self, timeout: Duration, ready: impl Fn(&Game) -> bool) {
        drop(
            self.changed
                .wait_timeout_while(self.game(), timeout, |game| !ready(game)),
        );
    }

    fn save(&self, game: &Game) {
        let Some(dir) = &self.archive else { return };
        if game.plies.is_empty() {
            return;
        }
        let path = dir.join(format!("{}.pgn", unix_seconds(game.started)));
        if let Err(error) = fs::create_dir_all(dir).and_then(|()| fs::write(&path, game.pgn())) {
            eprintln!("chess: could not save {}: {error}", path.display());
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn key(position: &Chess) -> String {
    Epd::from_position(position, EnPassantMode::Legal).to_string()
}

pub fn side(color: Color) -> &'static str {
    color.fold_wb("White", "Black")
}

/// The square the moving piece lands on. Shakmaty records castling as the king
/// taking its own rook; players expect the king two squares over.
pub fn destination(mv: Move) -> Square {
    match mv {
        Move::Castle { king, rook } => {
            let side = CastlingSide::from_queen_side(rook < king);
            Square::from_coords(side.king_to_file(), king.rank())
        }
        _ => mv.to(),
    }
}

/// Where the rook goes when castling: from, to.
pub fn castling_rook(mv: Move) -> Option<(Square, Square)> {
    let Move::Castle { king, rook } = mv else {
        return None;
    };
    let file = if rook < king { File::D } else { File::F };
    Some((rook, Square::from_coords(file, king.rank())))
}

pub fn uci(mv: Move) -> String {
    UciMove::from_move(mv, CastlingMode::Standard).to_string()
}

/// Collapses whitespace and limits length. `None` if nothing is left.
pub fn tidy(text: &str, limit: usize) -> Option<String> {
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = words.chars().take(limit).collect();
    (!short.is_empty()).then_some(short)
}

fn coin() -> bool {
    random() & 1 == 0
}

fn random() -> u64 {
    RandomState::new().build_hasher().finish()
}

fn unix_seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs())
}

/// Days since 1970 to a civil date, after Howard Hinnant's `civil_from_days`.
fn pgn_date(time: SystemTime) -> String {
    let days = unix_seconds(time) / 86_400 + 719_468;
    let era = days / 146_097;
    let doe = days % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!("{year:04}.{month:02}.{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn play(moves: &str) -> Game {
        let mut game = Game::default();
        for text in moves.split_whitespace() {
            let mv = game.parse_move(text).unwrap();
            game.play(mv, Notes::default()).unwrap();
        }
        game
    }

    #[test]
    fn checkmate_ends_the_game() {
        let mut game = play("f3 e5 g4 Qh4");
        assert_eq!(game.end, Some(End::Checkmate(Color::Black)));
        assert_eq!(game.plies[3].san, "Qh4#");
        assert!(game.legal_moves().is_empty());
        assert!(game.resign(Color::White).is_err());
        assert!(game.pgn().contains("1. f3 e5 2. g4 Qh4# 0-1"));
    }

    #[test]
    fn san_and_uci_reach_the_same_position() {
        assert_eq!(
            play("e4 e5 Nf3 Nc6 Bb5 a6 O-O").fen(),
            play("e2e4 e7e5 g1f3 b8c6 f1b5 a7a6 e1g1").fen()
        );
    }

    #[test]
    fn castling_and_promotion_squares() {
        let game = play("e4 e5 Nf3 Nc6 Bb5 a6 O-O");
        let mv = game.plies.last().unwrap().mv;
        assert_eq!(destination(mv), Square::G1);
        assert_eq!(castling_rook(mv), Some((Square::H1, Square::F1)));
        assert_eq!(uci(mv), "e1g1");
        assert_eq!(
            play("a4 b5 axb5 a6 bxa6 Bb7 axb7 Nc6 bxa8=N").plies[8].san,
            "bxa8=N"
        );
    }

    #[test]
    fn repetition_counts_the_starting_position() {
        let game = play("Nf3 Nf6 Ng1 Ng8 Nf3 Nf6 Ng1");
        assert_eq!(game.end, None);
        assert_eq!(
            play("Nf3 Nf6 Ng1 Ng8 Nf3 Nf6 Ng1 Ng8").end,
            Some(End::Threefold)
        );
    }

    #[test]
    fn illegal_moves_change_nothing() {
        let game = play("e4");
        assert!(game.parse_move("e4").is_err());
        assert!(game.parse_move("e2e4").is_err());
        assert!(game.parse_move("hello").is_err());
        assert_eq!(game.turn(), Color::Black);
    }

    #[test]
    fn draw_offers_lapse_when_the_opponent_moves() {
        let mut game = play("e4");
        game.draw(Color::White).unwrap();
        let mv = game.parse_move("e5").unwrap();
        game.play(mv, Notes::default()).unwrap();
        assert_eq!(game.draw_offer, None);
        game.draw(Color::White).unwrap();
        game.draw(Color::Black).unwrap();
        assert_eq!(game.end, Some(End::Agreement));
    }

    #[test]
    fn seats_are_exclusive_and_survive_a_restart() {
        let mut game = Game::default();
        let (first, ada) = game.join("  Ada \n L ").unwrap();
        assert_eq!(game.players.get(first).name, "Ada L");
        let (second, bob) = game.join("Bob").unwrap();
        assert_eq!(second, first.other());
        assert!(game.join("Eve").is_err());
        game.restart();
        let color = game.seat(&ada).unwrap();
        assert_eq!(game.players.get(color).name, "Ada L");
        assert_eq!(game.seat(&bob), Some(color.other()));
        game.release(color);
        assert_eq!(game.seat(&ada), None);
        assert_eq!(game.players.get(color).name, side(color));
    }

    #[test]
    fn a_coin_decides_the_sides() {
        let mut joined = [0; 2];
        let mut swapped = [0; 2];
        for _ in 0..400 {
            let mut game = Game::default();
            let (color, token) = game.join("Ada").unwrap();
            joined[usize::from(color.is_white())] += 1;
            game.restart();
            let now = game.seat(&token).unwrap();
            swapped[usize::from(now == color)] += 1;
            assert_eq!(game.players.get(now.other()).name, side(now.other()));
        }
        // Six standard deviations either way.
        assert!(joined.iter().all(|n| (140..=260).contains(n)), "{joined:?}");
        assert!(
            swapped.iter().all(|n| (140..=260).contains(n)),
            "{swapped:?}"
        );
    }

    #[test]
    fn joining_after_a_move_takes_the_side_to_move() {
        for _ in 0..20 {
            assert_eq!(play("e4").join("Ada").unwrap().0, Color::Black);
            assert_eq!(play("e4 e5").join("Ada").unwrap().0, Color::White);
        }
    }

    #[test]
    fn dates() {
        let date = |days: u64| pgn_date(UNIX_EPOCH + Duration::from_secs(days * 86_400));
        assert_eq!(date(0), "1970.01.01");
        assert_eq!(date(19_782), "2024.02.29");
        assert_eq!(date(20_454), "2026.01.01");
    }

    #[test]
    fn comments_reach_the_pgn() {
        let mut game = Game::default();
        let mv = game.parse_move("e4").unwrap();
        let notes = Notes {
            comment: Some("best by {test}".into()),
            reasoning: Some("Takes the centre.".into()),
        };
        game.play(mv, notes).unwrap();
        let mv = game.parse_move("c5").unwrap();
        game.play(mv, Notes::default()).unwrap();
        assert_eq!(
            game.movetext(true),
            "1. e4 {best by test} {Reasoning: Takes the centre.} 1... c5"
        );
        assert_eq!(game.movetext(false), "1. e4 c5");
    }
}

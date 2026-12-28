//! Drives the real view, headless, with mouse events.
//!
//! Set CHESS_SHOTS to a directory to also render it to PNG (needs a GPU driver).

use std::path::Path;

use gpui::{HeadlessAppContext, Modifiers, PlatformInput, WindowHandle};

use super::*;

struct Rig {
    cx: HeadlessAppContext,
    window: WindowHandle<Board>,
    table: Arc<Table>,
}

impl Rig {
    fn new(moves: &str) -> Self {
        Self::sized(moves, 1180., 800.)
    }

    fn sized(moves: &str, width: f32, height: f32) -> Self {
        let shots = std::env::var_os("CHESS_SHOTS").is_some();
        let mut cx = HeadlessAppContext::with_platform(
            gpui_platform::current_platform(true).text_system(),
            Arc::new(Assets),
            move || {
                if shots {
                    gpui_platform::current_headless_renderer()
                } else {
                    Ok(None)
                }
            },
        );
        cx.update(|cx| load_fonts(cx));
        let table = Arc::new(Table::new(None));
        let window = cx
            .open_window(size(px(width), px(height)), {
                let table = table.clone();
                |window, cx| cx.new(|cx| Board::new(table, window, cx))
            })
            .unwrap();
        let rig = Self { cx, window, table };
        for text in moves.split_whitespace() {
            rig.play(text, None);
            rig.cx.run_until_parked();
        }
        rig
    }

    /// Seats an agent without the coin toss.
    fn seat(&self, color: Color, name: &str) {
        self.table.change(|game| {
            let player = game.players.get_mut(color);
            player.name = name.into();
            player.token = Some(name.into());
        });
        self.cx.run_until_parked();
    }

    fn play(&self, text: &str, comment: Option<&str>) {
        self.table.change(|game| {
            let mv = game.parse_move(text).unwrap();
            let notes = Notes {
                comment: comment.map(Into::into),
                reasoning: None,
            };
            game.play(mv, notes).unwrap();
        });
        self.cx.run_until_parked();
    }

    fn send(&mut self, event: impl Fn(Point<Pixels>) -> PlatformInput, square: Square) {
        let view = self.window.entity(&self.cx).unwrap();
        self.cx
            .update_window(self.window.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
                let layout = {
                    let board = view.read(cx);
                    board.layout(&board.table.game(), window)
                };
                let half = px(layout.square / 2.);
                let at = layout.origin + layout.corner(square) + point(half, half);
                window.dispatch_event(event(at), cx);
            })
            .unwrap();
        self.cx.run_until_parked();
    }

    fn press(&mut self, square: Square) {
        self.send(
            |position| {
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                })
            },
            square,
        );
    }

    fn hover(&mut self, square: Square) {
        self.send(
            |position| {
                PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::default(),
                })
            },
            square,
        );
    }

    fn lift(&mut self, square: Square) {
        self.send(
            |position| {
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                })
            },
            square,
        );
    }

    fn click(&mut self, square: Square) {
        self.press(square);
        self.lift(square);
    }

    fn drag(&mut self, from: Square, to: Square) {
        self.press(from);
        self.hover(to);
        self.lift(to);
    }

    fn moves(&self) -> String {
        self.table.game().movetext(false)
    }

    fn shot(&mut self, name: &str) {
        let Some(dir) = std::env::var_os("CHESS_SHOTS") else {
            return;
        };
        self.cx
            .update_window(self.window.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(400));
        self.cx.advance_clock(Duration::from_millis(400));
        self.cx
            .update_window(self.window.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
            })
            .unwrap();
        self.cx
            .capture_screenshot(self.window.into())
            .unwrap()
            .save(Path::new(&dir).join(name))
            .unwrap();
    }
}

#[test]
fn pieces_move_by_click_and_by_drag() {
    let mut rig = Rig::new("");
    rig.click(Square::E2);
    rig.click(Square::E4);
    rig.drag(Square::E7, Square::E5);
    rig.drag(Square::G1, Square::G5); // Illegal: nothing happens.
    rig.drag(Square::G1, Square::F3);
    assert_eq!(rig.moves(), "1. e4 e5 2. Nf3");
}

#[test]
fn castling_is_a_two_square_king_move() {
    let mut rig = Rig::new("e4 e5 Nf3 Nc6 Bc4 Bc5");
    rig.drag(Square::E1, Square::G1);
    assert!(rig.moves().ends_with("O-O"), "{}", rig.moves());
}

#[test]
fn promotion_asks_for_a_piece() {
    let mut rig = Rig::new("a4 b5 axb5 a6 bxa6 Bb7 axb7 Nc6");
    rig.click(Square::B7);
    rig.shot("select.png");
    rig.click(Square::A8);
    assert!(rig.moves().ends_with("Nc6"));
    rig.shot("promotion.png");
    rig.click(Square::A7); // Second in the picker: a knight.
    assert!(rig.moves().ends_with("bxa8=N"), "{}", rig.moves());
}

#[test]
fn an_agents_pieces_cannot_be_moved_from_the_window() {
    let mut rig = Rig::new("");
    rig.seat(Color::White, "Agent");
    rig.drag(Square::E2, Square::E4);
    assert_eq!(rig.moves(), "");
    rig.play("e4", None);
    // Black is at the bottom now, and is ours to move.
    rig.drag(Square::E7, Square::E5);
    assert_eq!(rig.moves(), "1. e4 e5");
}

#[test]
fn looking_back_does_not_change_the_game() {
    let mut rig = Rig::new("e4 e5 Nf3");
    let view = rig.window.entity(&rig.cx).unwrap();
    rig.cx
        .update(|cx| view.update(cx, |board, cx| board.view(1, cx)));
    rig.drag(Square::D7, Square::D5); // Returns to the game instead of moving.
    assert_eq!(rig.moves(), "1. e4 e5 2. Nf3");
    rig.drag(Square::B8, Square::C6);
    assert_eq!(rig.moves(), "1. e4 e5 2. Nf3 Nc6");
}

#[test]
fn reasoning_shows_to_watchers_but_not_to_an_opponent_at_the_window() {
    let rig = Rig::new("e4");
    rig.seat(Color::Black, "Agent");
    assert!(is_spoiler(&rig.table.game()));
    rig.table.change(|game| game.resign(Color::White)).unwrap();
    assert!(!is_spoiler(&rig.table.game()));

    let rig = Rig::new("e4");
    rig.seat(Color::White, "Agent");
    rig.seat(Color::Black, "Other");
    assert!(!is_spoiler(&rig.table.game()));
}

#[test]
fn the_board_and_notes_fit_every_window() {
    for (width, height) in [(820., 560.), (1180., 800.), (1262., 1372.), (2560., 1080.)] {
        let mut rig = Rig::sized("", width, height);
        rig.seat(Color::White, "Agent");
        rig.cx
            .update_window(rig.window.into(), |_, window, _| {
                let layout = Layout::new(window, false, true);
                let notes = layout.notes.unwrap();
                let board = Bounds {
                    origin: layout.origin - point(px(BORDER), px(BORDER)),
                    size: size(px(layout.square * 8. + 2. * BORDER), px(1.)),
                };
                for area in [notes, layout.panel] {
                    assert!(area.right() <= px(width) && area.bottom() <= px(height));
                    assert!(!area.intersects(&board), "{width}x{height}");
                }
                assert!(!notes.intersects(&layout.panel));
                assert!(notes.size.height >= px(NOTES_HEIGHT - 1.));
            })
            .unwrap();
    }
}

#[test]
fn screenshots() {
    let mut rig = Rig::new("");
    rig.shot("start.png");
    rig.seat(Color::White, "GPT-6.3 Astra");
    rig.seat(Color::Black, "Claude Opus 5.6");
    // The first game played through the MCP server.
    let moves = "d4 Nf6 c4 e6 Nf3 d5 Nc3 Be7 Bf4 O-O e3 c5 dxc5 Bxc5 Qc2 Nc6 a3 Qa5 Rd1 Be7 Be2 dxc4 Bxc4 Nh5 Bd6 Bxd6 Rxd6 Nf6 O-O e5 Ng5 h6 Nge4 Nxe4 Qxe4 Ne7 Rfd1 Nf5 R6d5 Qb6 Rb5 Nd6 Rxb6 Nxe4 Nxe4 axb6 Nd6 Be6 Bxe6 fxe6 Nxb7 Rfb8 Rd7 Ra7 Rd8+ Rxd8 Nxd8 Rd7 Kf1 Rxd8";
    for (index, text) in moves.split(' ').enumerate() {
        let comment = match index {
            57 => Some("The knight may leave, but d1 is mate if it does."),
            _ => None,
        };
        rig.play(text, comment);
    }
    rig.table.change(|game| game.resign(Color::White)).unwrap();
    rig.shot("agents.png");

    let mut rig = Rig::new("e4 e5 Bc4 Nc6 Qh5 Nf6 Qxf7");
    rig.shot("mate.png");
    assert_eq!(rig.table.game().end, Some(End::Checkmate(Color::White)));
}

/// Long notes, in a window tall enough to put them below the board and in the
/// default one.
#[test]
fn reasoning_screenshots() {
    for (name, width, height) in [("tall.png", 1262., 1372.), ("wide.png", 1400., 900.)] {
        let mut rig = Rig::sized("", width, height);
        rig.seat(Color::White, "White agent");
        rig.seat(Color::Black, "Black agent");
        rig.shot(&format!("empty-{name}"));
        for (text, reasoning) in [
            (
                "e4",
                "Takes the centre and opens lines for the bishop and queen.",
            ),
            (
                "e5",
                &"I looked at the threats first, then at every capture and check. ".repeat(20),
            ),
            (
                "Nf3",
                "Attacks e5 and prepares to castle. Nc3 was slower, and f4 loosens my king before I know where it belongs. If Nc6, I expect Bb5 with pressure on the defender of e5.",
            ),
        ] {
            rig.table.change(|game| {
                let mv = game.parse_move(text).unwrap();
                let notes = Notes {
                    comment: Some("Your move.".into()),
                    reasoning: Some(reasoning.into()),
                };
                game.play(mv, notes).unwrap();
            });
        }
        rig.cx.run_until_parked();
        rig.shot(name);
    }
}

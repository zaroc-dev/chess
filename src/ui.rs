//! The window: a board you can play on, and a scoresheet beside it.

use std::{borrow::Cow, sync::Arc, time::Duration};

use futures::{StreamExt, channel::mpsc};
use gpui::{
    Animation, AnimationExt, AnyElement, App, Bounds, ClipboardItem, Context, Div, FocusHandle,
    FontFeatures, FontWeight, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, Rgba, ScrollHandle, SharedString, Stateful, TitlebarOptions,
    Window, WindowBounds, WindowOptions, div, ease_out_quint, point, prelude::*, px, rgb, rgba,
    size, svg,
};
use shakmaty::{Color, File, Piece, Position, Rank, Role, Square};

use crate::{
    game::{End, Game, Notes, Player, Table, castling_rook, destination, side},
    pieces::{self, Assets},
    server::result_line,
};

const PANEL: f32 = 340.;
/// The least room the reasoning pane gets, beside or below the board.
const NOTES_WIDTH: f32 = 300.;
const NOTES_HEIGHT: f32 = 200.;
const GAP: f32 = 28.;
/// The board's printed border, which carries the coordinates.
const BORDER: f32 = 26.;

// A roll-up tournament board on dark baize.
const BAIZE: u32 = 0x18221d;
const RAISED: u32 = 0x212e27;
const RULE: u32 = 0x33443a;
const TEXT: u32 = 0xe9ecdf;
const MUTED: u32 = 0x9fb0a3;
const BUFF: u32 = 0xead9b0;
const GREEN: u32 = 0x5a8a69;
const BUFF_MARKED: u32 = 0xf0c95c;
const GREEN_MARKED: u32 = 0xc09f3a;
const BRASS: u32 = 0xf0c95c;
const CHECK: u32 = 0xd2553f;

const PROMOTIONS: [Role; 4] = [Role::Queen, Role::Knight, Role::Rook, Role::Bishop];

struct Drag {
    from: Square,
    at: Point<Pixels>,
    /// Set once the pointer leaves the square, so a plain click stays a click.
    moved: bool,
}

pub struct Board {
    table: Arc<Table>,
    focus: FocusHandle,
    /// Half-moves shown, when looking back. `None` follows the game.
    viewing: Option<usize>,
    /// `None` puts the person at the window at the bottom.
    flipped: Option<bool>,
    selected: Option<Square>,
    drag: Option<Drag>,
    promoting: Option<(Square, Square)>,
    confirming_new: bool,
    copied: bool,
    /// Half-moves in the game when it was last drawn.
    seen: usize,
    /// The half-move whose piece slides into place.
    sliding: Option<usize>,
    dropped: bool,
    scroll: ScrollHandle,
}

struct Layout {
    origin: Point<Pixels>,
    square: f32,
    flipped: bool,
    panel: Bounds<Pixels>,
    notes: Option<Bounds<Pixels>>,
    /// Whether the two sides' notes sit side by side.
    columns: bool,
}

impl Layout {
    fn new(window: &Window, flipped: bool, notes: bool) -> Self {
        let view = window.viewport_size();
        // Room for the board and the notes together.
        let width = f32::from(view.width) - PANEL - 3. * GAP;
        let height = f32::from(view.height) - 2. * GAP;
        let fit = |width: f32, height: f32| {
            let square = ((width.min(height) - 2. * BORDER) / 8.).floor();
            square.max(24.)
        };
        // The notes go wherever they leave the larger board.
        let beside = fit(width - GAP - NOTES_WIDTH, height);
        let below = fit(width, height - GAP - NOTES_HEIGHT);
        let columns = below > beside;
        let square = match (notes, columns) {
            (false, _) => fit(width, height),
            (true, true) => below,
            (true, false) => beside,
        };
        let outer = square * 8. + 2. * BORDER;
        let area = |left: f32, top: f32, width: f32, height: f32| Bounds {
            origin: point(px(left), px(top)),
            size: size(px(width), px(height)),
        };

        let mut left = GAP;
        let mut top = GAP;
        let mut panel_height = height;
        let notes = if !notes {
            left += ((width - outer) / 2.).max(0.).floor();
            top += ((height - outer) / 2.).max(0.).floor();
            panel_height = outer;
            None
        } else if columns {
            left += ((width - outer) / 2.).max(0.).floor();
            let notes_top = GAP + outer + GAP;
            Some(area(GAP, notes_top, width, height + GAP - notes_top))
        } else {
            // Lines longer than this are tiring to read.
            let room = (width - outer - GAP).min(480.);
            left += ((width - outer - GAP - room) / 2.).max(0.).floor();
            Some(area(left + outer + GAP, GAP, room, height))
        };
        Self {
            origin: point(px(left + BORDER), px(top + BORDER)),
            square,
            flipped,
            panel: area(width + 2. * GAP, top, PANEL, panel_height),
            notes,
            columns,
        }
    }

    /// Column and row on screen, from the top left.
    fn cell(&self, square: Square) -> (u32, u32) {
        let (file, rank) = (u32::from(square.file()), u32::from(square.rank()));
        if self.flipped {
            (7 - file, rank)
        } else {
            (file, 7 - rank)
        }
    }

    /// The square's top left corner within the board.
    fn corner(&self, square: Square) -> Point<Pixels> {
        let (column, row) = self.cell(square);
        point(
            px(column as f32 * self.square),
            px(row as f32 * self.square),
        )
    }

    fn square_at(&self, position: Point<Pixels>) -> Option<Square> {
        let column = (f32::from(position.x - self.origin.x) / self.square).floor();
        let row = (f32::from(position.y - self.origin.y) / self.square).floor();
        if !(0. ..8.).contains(&column) || !(0. ..8.).contains(&row) {
            return None;
        }
        let (column, row) = (column as u32, row as u32);
        Some(if self.flipped {
            Square::from_coords(File::new(7 - column), Rank::new(row))
        } else {
            Square::from_coords(File::new(column), Rank::new(7 - row))
        })
    }

    /// The squares the promotion picker covers: from the last rank inwards.
    fn picker(&self, to: Square) -> impl Iterator<Item = (Square, Role)> {
        PROMOTIONS
            .into_iter()
            .enumerate()
            .map(move |(index, role)| {
                let rank = if to.rank() == Rank::Eighth {
                    7 - index as u32
                } else {
                    index as u32
                };
                (Square::from_coords(to.file(), Rank::new(rank)), role)
            })
    }
}

impl Board {
    pub fn new(table: Arc<Table>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (sender, mut changes) = mpsc::unbounded();
        table.on_change(sender);
        cx.spawn(async move |this, cx| {
            while changes.next().await.is_some() {
                if this.update(cx, |this, cx| this.game_changed(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        // Keeps the running clock current.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let tick = this.update(cx, |this, cx| {
                    if this.table.game().in_progress() {
                        cx.notify();
                    }
                });
                if tick.is_err() {
                    break;
                }
            }
        })
        .detach();

        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            table,
            focus,
            viewing: None,
            flipped: None,
            selected: None,
            drag: None,
            promoting: None,
            confirming_new: false,
            copied: false,
            seen: 0,
            sliding: None,
            dropped: false,
            scroll: ScrollHandle::new(),
        }
    }

    fn game_changed(&mut self, cx: &mut Context<Self>) {
        let plies = self.table.game().plies.len();
        if plies == self.seen + 1 && self.viewing.is_none() && !self.dropped {
            self.sliding = Some(plies - 1);
        }
        if plies != self.seen {
            self.selected = None;
            self.drag = None;
            self.promoting = None;
            self.copied = false;
            self.confirming_new = false;
        }
        if plies < self.seen {
            self.viewing = None;
            self.sliding = None;
            self.flipped = None;
        }
        // Also when no move was played: a result line leaves the list less room.
        if self.viewing.is_none() {
            self.scroll.scroll_to_bottom();
        }
        self.dropped = false;
        self.seen = plies;
        cx.notify();
    }

    fn is_flipped(&self, game: &Game) -> bool {
        self.flipped
            .unwrap_or(game.players.white.is_agent() && !game.players.black.is_agent())
    }

    fn layout(&self, game: &Game, window: &Window) -> Layout {
        let notes = [Color::White, Color::Black]
            .iter()
            .any(|color| game.players.get(*color).is_agent())
            || game.plies.iter().any(|ply| ply.notes.reasoning.is_some());
        Layout::new(window, self.is_flipped(game), notes)
    }

    /// The side the person at the window may move now, if any.
    fn hand(game: &Game) -> Option<Color> {
        let turn = game.turn();
        (game.end.is_none() && !game.players.get(turn).is_agent()).then_some(turn)
    }

    fn view(&mut self, plies: usize, cx: &mut Context<Self>) {
        let total = self.table.game().plies.len();
        let shown = self.viewing.unwrap_or(total);
        let plies = plies.min(total);
        self.sliding = (plies == shown + 1).then_some(shown);
        self.viewing = (plies < total).then_some(plies);
        self.selected = None;
        self.drag = None;
        self.promoting = None;
        if plies > 0 {
            self.scroll.scroll_to_item((plies - 1) / 2);
        }
        cx.notify();
    }

    fn press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        let layout = self.layout(&self.table.game(), window);
        let Some(square) = layout.square_at(event.position) else {
            self.selected = None;
            self.promoting = None;
            cx.notify();
            return;
        };
        if let Some((from, to)) = self.promoting.take() {
            let choice = layout.picker(to).find(|(at, _)| *at == square);
            if let Some((_, role)) = choice {
                self.play(from, to, Some(role), false);
            }
            self.selected = None;
            cx.notify();
            return;
        }
        if self.viewing.is_some() {
            self.view(usize::MAX, cx);
            return;
        }
        let game = self.table.game().clone();
        let own = Self::hand(&game)
            .is_some_and(|color| game.position().board().color_at(square) == Some(color));
        if own {
            self.selected = Some(square);
            self.drag = Some(Drag {
                from: square,
                at: event.position,
                moved: false,
            });
        } else if let Some(from) = self.selected.take() {
            self.try_move(from, square, false);
        }
        cx.notify();
    }

    fn drag_to(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.drag.is_none() {
            return;
        }
        let over = self
            .layout(&self.table.game(), window)
            .square_at(event.position);
        if let Some(drag) = &mut self.drag {
            drag.at = event.position;
            drag.moved |= over != Some(drag.from);
            cx.notify();
        }
    }

    fn release(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else { return };
        let over = self
            .layout(&self.table.game(), window)
            .square_at(event.position);
        if drag.moved
            && let Some(to) = over
            && to != drag.from
        {
            self.selected = None;
            self.try_move(drag.from, to, true);
        }
        cx.notify();
    }

    fn try_move(&mut self, from: Square, to: Square, dropped: bool) {
        let promotes = targets(&self.table.game(), from)
            .iter()
            .any(|mv| destination(*mv) == to && mv.is_promotion());
        if promotes {
            self.promoting = Some((from, to));
        } else {
            self.play(from, to, None, dropped);
        }
    }

    fn play(&mut self, from: Square, to: Square, promotion: Option<Role>, dropped: bool) {
        let mv = targets(&self.table.game(), from)
            .into_iter()
            .find(|mv| destination(*mv) == to && mv.promotion() == promotion);
        if let Some(mv) = mv {
            // The piece is already under the pointer; sliding it again would jar.
            self.dropped = dropped;
            self.table
                .change(|game| game.play(mv, Notes::default()))
                .ok();
        }
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let total = self.table.game().plies.len();
        let shown = self.viewing.unwrap_or(total);
        match event.keystroke.key.as_str() {
            "left" => self.view(shown.saturating_sub(1), cx),
            "right" => self.view(shown + 1, cx),
            "home" | "up" => self.view(0, cx),
            "end" | "down" => self.view(total, cx),
            "f" => self.flip(cx),
            "escape" => {
                self.selected = None;
                self.drag = None;
                self.promoting = None;
                self.confirming_new = false;
                cx.notify();
            }
            _ => {}
        }
    }

    fn flip(&mut self, cx: &mut Context<Self>) {
        let flipped = self.is_flipped(&self.table.game());
        self.flipped = Some(!flipped);
        self.sliding = None;
        cx.notify();
    }

    fn new_game(&mut self, cx: &mut Context<Self>) {
        if self.table.game().in_progress() && !self.confirming_new {
            self.confirming_new = true;
        } else {
            self.confirming_new = false;
            self.table.change(Game::restart);
        }
        cx.notify();
    }

    fn render_board(&self, game: &Game, layout: &Layout) -> Div {
        let shown = self.viewing.unwrap_or(game.plies.len());
        let position = game.position_after(shown);
        let cell = px(layout.square);
        let last = shown.checked_sub(1).map(|index| &game.plies[index]);
        let marked = last.map(|ply| (ply.mv.from(), destination(ply.mv)));
        let checked = position
            .is_check()
            .then(|| position.board().king_of(position.turn()))
            .flatten();
        let legal = match self.selected {
            Some(from) if self.viewing.is_none() => targets(game, from),
            _ => Vec::new(),
        };

        let squares = Square::ALL.into_iter().map(|square| {
            let corner = layout.corner(square);
            let is_marked = self.selected == Some(square)
                || marked.is_some_and(|(from, to)| from == Some(square) || to == square);
            let color = match (checked == Some(square), square.is_light(), is_marked) {
                (true, ..) => CHECK,
                (_, true, true) => BUFF_MARKED,
                (_, true, false) => BUFF,
                (_, false, true) => GREEN_MARKED,
                (_, false, false) => GREEN,
            };
            div()
                .absolute()
                .left(corner.x)
                .top(corner.y)
                .size(cell)
                .bg(rgb(color))
        });

        let slides = self
            .sliding
            .filter(|index| index + 1 == shown)
            .map(|index| {
                let mv = game.plies[index].mv;
                let king = mv.from().map(|from| (from, destination(mv)));
                (index, [king, castling_rook(mv)])
            });
        let dragged = self
            .drag
            .as_ref()
            .filter(|drag| drag.moved)
            .map(|drag| drag.from);
        let promoted = self.promoting.map(|(from, _)| from);

        let mut resting = Vec::new();
        let mut moving = Vec::new();
        for (square, piece) in position.board() {
            if Some(square) == dragged || Some(square) == promoted {
                continue;
            }
            let to = layout.corner(square);
            let element = piece_element(piece, layout.square).left(to.x).top(to.y);
            let slide = slides.and_then(|(index, slides)| {
                let from = slides
                    .into_iter()
                    .flatten()
                    .find(|(_, to)| *to == square)?
                    .0;
                Some((index, layout.corner(from)))
            });
            let Some((index, from)) = slide else {
                resting.push(element.into_any_element());
                continue;
            };
            moving.push(
                element
                    .with_animation(
                        ("slide", index * 64 + usize::from(square)),
                        Animation::new(Duration::from_millis(260)).with_easing(ease_out_quint()),
                        move |element, progress| {
                            element
                                .left(from.x + (to.x - from.x) * progress)
                                .top(from.y + (to.y - from.y) * progress)
                        },
                    )
                    .into_any_element(),
            );
        }

        let hints = legal.iter().map(|mv| {
            let corner = layout.corner(destination(*mv));
            let hint = div().rounded_full();
            let hint = if mv.is_capture() {
                hint.size(cell * 0.94)
                    .border(cell * 0.08)
                    .border_color(rgba(0x18221d66))
            } else {
                hint.size(cell * 0.28).bg(rgba(0x18221d66))
            };
            div()
                .absolute()
                .left(corner.x)
                .top(corner.y)
                .size(cell)
                .flex()
                .items_center()
                .justify_center()
                .child(hint)
        });

        let held = self
            .drag
            .as_ref()
            .filter(|drag| drag.moved)
            .and_then(|drag| {
                let piece = position.board().piece_at(drag.from)?;
                let at = drag.at - layout.origin - point(cell / 2., cell / 2.);
                Some(piece_element(piece, layout.square).left(at.x).top(at.y))
            });

        let picker = self.promoting.map(|(_, to)| {
            let color = position.turn();
            div()
                .absolute()
                .size_full()
                .bg(rgba(0x18221d99))
                .children(layout.picker(to).map(|(square, role)| {
                    let corner = layout.corner(square);
                    div()
                        .absolute()
                        .left(corner.x)
                        .top(corner.y)
                        .size(cell)
                        .bg(rgb(BUFF_MARKED))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(BUFF)))
                        .child(piece_element(Piece { color, role }, layout.square))
                }))
        });

        let field = div()
            .absolute()
            .left(px(BORDER))
            .top(px(BORDER))
            .size(cell * 8.)
            .children(squares)
            .children(hints)
            .children(resting)
            .children(moving)
            .children(held)
            .children(picker);

        div()
            .absolute()
            .left(layout.origin.x - px(BORDER))
            .top(layout.origin.y - px(BORDER))
            .size(px(layout.square * 8. + 2. * BORDER))
            .rounded(px(5.))
            .bg(rgb(BUFF))
            .child(
                div()
                    .absolute()
                    .left(px(BORDER - 2.))
                    .top(px(BORDER - 2.))
                    .size(cell * 8. + px(4.))
                    .bg(rgb(GREEN)),
            )
            .children(coordinates(layout))
            .child(field)
    }

    fn render_player(&self, game: &Game, color: Color, cx: &mut Context<Self>) -> Div {
        let player: &Player = game.players.get(color);
        let shown = self.viewing.unwrap_or(game.plies.len());
        let to_move = game.end.is_none() && game.turn() == color;
        let status = match game.end {
            Some(end) if end.winner() == Some(color) => "Won",
            Some(end) if end.winner().is_some() => "Lost",
            Some(_) => "Drew",
            None if to_move && player.is_agent() => "Thinking",
            None if to_move => "To move",
            None if game.draw_offer == Some(color) => "Offered a draw",
            None => "Waiting",
        };
        let remark = game.plies[..shown]
            .iter()
            .enumerate()
            .rev()
            .find(|(index, _)| Color::from_white(index % 2 == 0) == color)
            .and_then(|(_, ply)| ply.notes.comment.clone());
        let (taken, lead) = captures(&game.position_after(shown), color);

        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_4()
            .rounded(px(5.))
            .bg(rgb(RAISED))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_none()
                            .size(px(14.))
                            .rounded_full()
                            .border_1()
                            .border_color(rgb(MUTED))
                            .bg(rgb(color.fold_wb(0xfbf6e8, 0x0d1210))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(17.))
                                    .line_height(px(22.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(SharedString::from(player.name.clone())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .text_size(px(13.))
                                    .line_height(px(18.))
                                    .text_color(rgb(if to_move { BRASS } else { MUTED }))
                                    .child(status)
                                    .when(player.is_agent(), |row| {
                                        row.child(
                                            div()
                                                .id(("release", usize::from(color.is_white())))
                                                .text_color(rgb(MUTED))
                                                .underline()
                                                .cursor_pointer()
                                                .hover(|style| style.text_color(rgb(TEXT)))
                                                .child("Take over")
                                                .on_click(cx.listener(move |this, _, _, _| {
                                                    this.table.change(|game| game.release(color));
                                                })),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .font_family("Barlow Condensed")
                            .font_weight(FontWeight::SEMIBOLD)
                            .font_features(tabular())
                            .text_size(px(30.))
                            .line_height(px(34.))
                            .text_color(rgb(if to_move { BRASS } else { MUTED }))
                            .child(clock(game.elapsed(color))),
                    ),
            )
            .when(!taken.is_empty(), |card| {
                card.child(
                    div()
                        .flex()
                        .items_center()
                        .h(px(20.))
                        .children(taken.into_iter().map(|role| {
                            // Black needs a light outline to show on the dark card.
                            let (outline, fill) = color.fold_wb((MUTED, BAIZE), (BAIZE, 0xfbf6e8));
                            div().relative().w(px(14.)).h(px(20.)).child(
                                tinted_piece(role, 20., rgb(outline), rgb(fill)).left(px(-3.)),
                            )
                        }))
                        .when(lead > 0, |row| {
                            row.child(
                                div()
                                    .ml_2()
                                    .text_size(px(13.))
                                    .text_color(rgb(MUTED))
                                    .child(format!("+{lead}")),
                            )
                        }),
                )
            })
            .when_some(remark, |card, remark| {
                card.child(
                    div()
                        .text_size(px(14.))
                        .line_height(px(20.))
                        .line_clamp(5)
                        .child(SharedString::from(remark)),
                )
            })
    }

    /// Both sides' reasoning for their latest move up to the one shown.
    fn render_notes(&self, game: &Game, layout: &Layout) -> Option<Div> {
        let area = layout.notes?;
        let shown = self.viewing.unwrap_or(game.plies.len());
        let spoiler = is_spoiler(game);
        let top = if layout.columns {
            Color::White
        } else {
            Color::from_white(layout.flipped)
        };
        let notes = [top, top.other()].into_iter().filter_map(|color| {
            // White's half-moves have even indexes, Black's odd.
            let index = (0..shown)
                .rev()
                .find(|index| Color::from_white(index % 2 == 0) == color);
            let reasoning = index.and_then(|index| game.plies[index].notes.reasoning.clone());
            let player = game.players.get(color);
            if !player.is_agent() && reasoning.is_none() {
                return None;
            }
            let title = index.map_or_else(
                || side(color).to_owned(),
                |index| {
                    let dots = if color.is_white() { "." } else { "..." };
                    format!("{}{dots} {}", index / 2 + 1, game.plies[index].san)
                },
            );
            let (text, quiet) = match reasoning {
                _ if index.is_none() => ("No move yet.".into(), true),
                _ if spoiler => ("Shown once the game is over.".into(), true),
                Some(reasoning) => (reasoning, false),
                None => ("No reasoning given.".into(), true),
            };
            let latest = index.is_some_and(|index| index + 1 == shown);
            Some(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_4()
                    .rounded(px(5.))
                    .bg(rgb(RAISED))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .justify_between()
                            .items_baseline()
                            .gap_3()
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(17.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(if latest { BRASS } else { TEXT }))
                                    .child(title),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(13.))
                                    .text_color(rgb(MUTED))
                                    .child(SharedString::from(player.name.clone())),
                            ),
                    )
                    .child(
                        div()
                            // A new id per move starts each text at the top.
                            .id(("reasoning", index.map_or(0, |index| index + 2)))
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .text_size(px(15.))
                            .line_height(px(22.))
                            .when(quiet, |text| text.text_color(rgb(MUTED)))
                            .child(SharedString::from(text)),
                    ),
            )
        });
        Some(
            div()
                .absolute()
                .left(area.origin.x)
                .top(area.origin.y)
                .w(area.size.width)
                .h(area.size.height)
                .flex()
                .when(!layout.columns, Styled::flex_col)
                .gap_4()
                .children(notes),
        )
    }

    fn render_moves(&self, game: &Game, cx: &mut Context<Self>) -> Stateful<Div> {
        let shown = self.viewing.unwrap_or(game.plies.len());
        let sheet = div()
            .id("moves")
            .flex_1()
            .min_h(px(60.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .text_size(px(15.));
        if game.plies.is_empty() {
            let players = &game.players;
            let hint = if players.white.is_agent() || players.black.is_agent() {
                format!("The coin gave White to {}.", player_name(&players.white))
            } else {
                "White moves first. Drag a piece, or let an agent take a seat through the chess MCP server.".into()
            };
            return sheet.child(
                div()
                    .py_4()
                    .text_color(rgb(MUTED))
                    .line_height(px(22.))
                    .child(hint),
            );
        }
        sheet.children(game.plies.chunks(2).enumerate().map(|(row, pair)| {
            div()
                .flex()
                .items_center()
                .h(px(30.))
                .border_b_1()
                .border_color(rgb(RULE))
                .child(
                    div()
                        .w(px(40.))
                        .text_color(rgb(MUTED))
                        .font_features(tabular())
                        .child(format!("{}", row + 1)),
                )
                .children(pair.iter().enumerate().map(|(column, ply)| {
                    let index = row * 2 + column;
                    let current = index + 1 == shown;
                    div()
                        .id(("ply", index))
                        .w(px(128.))
                        .px_2()
                        .rounded(px(3.))
                        .cursor_pointer()
                        .font_weight(FontWeight::MEDIUM)
                        .when(current, |cell| cell.bg(rgb(BRASS)).text_color(rgb(BAIZE)))
                        .when(!current, |cell| cell.hover(|style| style.bg(rgb(RULE))))
                        .child(SharedString::from(ply.san.clone()))
                        .on_click(cx.listener(move |this, _, _, cx| this.view(index + 1, cx)))
                }))
        }))
    }

    fn render_actions(&self, game: &Game, cx: &mut Context<Self>) -> Div {
        // Whoever is at the window acts for the side to move if they hold both.
        let turn = game.turn();
        let me = [turn, turn.other()]
            .into_iter()
            .find(|color| !game.players.get(*color).is_agent());
        let alone = Color::ALL.iter().all(|c| !game.players.get(*c).is_agent());
        let playing = me.filter(|_| game.in_progress());
        let draw_label = match game.draw_offer {
            Some(color) if Some(color) != me => "Accept draw",
            Some(_) => "Draw offered",
            None if alone => "Agree draw",
            None => "Offer draw",
        };

        let play = div()
            .flex()
            .gap_2()
            .child(
                button(
                    "new",
                    if self.confirming_new {
                        "Abandon this game?"
                    } else {
                        "New game"
                    },
                )
                .on_click(cx.listener(|this, _, _, cx| this.new_game(cx))),
            )
            .when_some(playing, |row, me| {
                row.child(
                    button("draw", draw_label).on_click(cx.listener(move |this, _, _, _| {
                        this.table.change(|game| {
                            game.draw(me).ok();
                            if alone {
                                game.draw(me.other()).ok();
                            }
                        });
                    })),
                )
                .child(
                    button("resign", "Resign").on_click(cx.listener(move |this, _, _, _| {
                        this.table.change(|game| game.resign(me)).ok();
                    })),
                )
            });
        let board = div()
            .flex()
            .gap_2()
            .child(button("flip", "Flip").on_click(cx.listener(|this, _, _, cx| this.flip(cx))))
            .when(!game.plies.is_empty(), |row| {
                let label = if self.copied { "Copied" } else { "Copy PGN" };
                row.child(
                    button("copy", label).on_click(cx.listener(|this, _, _, cx| {
                        let pgn = this.table.game().pgn();
                        cx.write_to_clipboard(ClipboardItem::new_string(pgn));
                        this.copied = true;
                        cx.notify();
                    })),
                )
            });
        div().flex().flex_wrap().gap_2().child(play).child(board)
    }
}

impl Render for Board {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let game = self.table.game().clone();
        let layout = self.layout(&game, window);
        let bottom = Color::from_white(!layout.flipped);

        div()
            .relative()
            .size_full()
            .bg(rgb(BAIZE))
            .text_color(rgb(TEXT))
            .font_family("Barlow")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::press))
            .on_mouse_move(cx.listener(Self::drag_to))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::release))
            .child(self.render_board(&game, &layout))
            .children(self.render_notes(&game, &layout))
            .child(
                div()
                    .absolute()
                    .left(layout.panel.origin.x)
                    .top(layout.panel.origin.y)
                    .w(layout.panel.size.width)
                    .h(layout.panel.size.height)
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(self.render_player(&game, bottom.other(), cx))
                    .child(self.render_moves(&game, cx))
                    .children(game.end.map(render_result))
                    .child(self.render_player(&game, bottom, cx))
                    .child(self.render_actions(&game, cx)),
            )
    }
}

/// Whether an agent's plans would give the game away to a person playing it.
fn is_spoiler(game: &Game) -> bool {
    game.end.is_none() && !(game.players.white.is_agent() && game.players.black.is_agent())
}

fn player_name(player: &Player) -> &str {
    if player.is_agent() {
        &player.name
    } else {
        "you"
    }
}

fn render_result(end: End) -> Div {
    div()
        .flex()
        .justify_between()
        .text_size(px(17.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(BRASS))
        .child(result_line(end))
        .child(end.score().replace("1/2", "½"))
}

/// Legal moves for the piece on `from`, when the person at the window may move it.
fn targets(game: &Game, from: Square) -> Vec<shakmaty::Move> {
    if Board::hand(game).is_none() {
        return Vec::new();
    }
    game.position()
        .legal_moves()
        .into_iter()
        .filter(|mv| mv.from() == Some(from))
        .collect()
}

fn piece_element(piece: Piece, side: f32) -> Div {
    let (outline, fill) = match piece.color {
        Color::White => (0x23302a, 0xfbf6e8),
        Color::Black => (0x0b0f0d, 0x36423d),
    };
    tinted_piece(piece.role, side, rgb(outline), rgb(fill))
}

fn tinted_piece(role: Role, side: f32, outline: Rgba, fill: Rgba) -> Div {
    let layer = |path, color| svg().path(path).absolute().size_full().text_color(color);
    div()
        .absolute()
        .size(px(side))
        .child(layer(pieces::base_path(role), outline))
        .child(layer(pieces::body_path(role), fill))
}

fn coordinates(layout: &Layout) -> Vec<AnyElement> {
    let end = BORDER + layout.square * 8.;
    let label = |text: char| {
        div()
            .absolute()
            .flex()
            .items_center()
            .justify_center()
            .font_family("Barlow Condensed")
            .font_weight(FontWeight::SEMIBOLD)
            .text_size(px(15.))
            .text_color(rgb(0x3d6a4c))
            .child(SharedString::from(text.to_string()))
    };
    (0..8u32)
        .flat_map(|index| {
            let along = BORDER + index as f32 * layout.square;
            let index = if layout.flipped { 7 - index } else { index };
            let file = File::new(index).char();
            let rank = Rank::new(7 - index).char();
            [0., end].into_iter().flat_map(move |edge| {
                [
                    label(file)
                        .left(px(along))
                        .top(px(edge))
                        .w(px(layout.square))
                        .h(px(BORDER))
                        .into_any_element(),
                    label(rank)
                        .left(px(edge))
                        .top(px(along))
                        .w(px(BORDER))
                        .h(px(layout.square))
                        .into_any_element(),
                ]
            })
        })
        .collect()
}

fn button(id: &'static str, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py(px(6.))
        .rounded(px(4.))
        .border_1()
        .border_color(rgb(RULE))
        .text_size(px(14.))
        .line_height(px(18.))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .hover(|style| style.bg(rgb(RAISED)))
        .active(|style| style.bg(rgb(RULE)))
        .child(label)
}

/// What `color` has taken, cheapest first, and their lead in pawns if ahead.
fn captures(position: &shakmaty::Chess, color: Color) -> (Vec<Role>, i32) {
    let sides = position.board().material();
    let full = [
        (Role::Pawn, 8, 1),
        (Role::Knight, 2, 3),
        (Role::Bishop, 2, 3),
        (Role::Rook, 2, 5),
        (Role::Queen, 1, 9),
    ];
    let mut taken = Vec::new();
    let mut lead = 0;
    for (role, count, value) in full {
        let theirs = *sides.get(color.other()).get(role);
        let mine = *sides.get(color).get(role);
        // Promotions can leave more than the starting number.
        taken.extend((theirs..count).map(|_| role));
        lead += (i32::from(mine) - i32::from(theirs)) * value;
    }
    (taken, lead)
}

fn clock(time: Duration) -> String {
    let seconds = time.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn tabular() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".into(), 1)]))
}

fn load_fonts(cx: &App) {
    let fonts: [&'static [u8]; 4] = [
        include_bytes!("../assets/fonts/Barlow-Regular.ttf"),
        include_bytes!("../assets/fonts/Barlow-Medium.ttf"),
        include_bytes!("../assets/fonts/Barlow-SemiBold.ttf"),
        include_bytes!("../assets/fonts/BarlowCondensed-SemiBold.ttf"),
    ];
    if let Err(error) = cx
        .text_system()
        .add_fonts(fonts.into_iter().map(Cow::Borrowed).collect())
    {
        eprintln!("chess: could not load fonts: {error}");
    }
}

pub fn run(table: Arc<Table>) {
    gpui_platform::application()
        .with_assets(Assets)
        .run(move |cx: &mut App| {
            load_fonts(cx);
            cx.on_window_closed(|cx, _| cx.quit()).detach();
            let bounds = Bounds::centered(None, size(px(1400.), px(900.)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(820.), px(560.))),
                    app_id: Some("chess".into()),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Chess".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                |window, cx| cx.new(|cx| Board::new(table, window, cx)),
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}

#[cfg(test)]
mod tests;

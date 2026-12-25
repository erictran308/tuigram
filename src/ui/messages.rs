//! The message pane: chat bubbles, yours on the right, newest at the bottom.

use std::collections::HashMap;
use std::ops::Range;
use std::time::{Duration, SystemTime};

use chrono::{Datelike, Local, TimeZone};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui_image::FontSize;
use ratatui_image::sliced::SignedPosition;
use unicode_width::UnicodeWidthStr;

use super::truncate;
use crate::buttons::Keyboard;
use crate::chats::{Chats, Presence, Seen};
use crate::global_search;
use crate::images::Images;
use crate::lang;
use crate::messages::{
    Card, Fetched, Format, ImageFile, Light, LineLayout, Look, Msg, OpenChat, Origin, Preview,
    Replied, ReplyTo, SPOILER, ScrollAnchor, SendState, Sender, Styled,
};
use crate::reactions::{self, Reaction};
use crate::search;
use crate::secret::{self, SecretState};
use crate::service::Part;
use crate::term;
use crate::theme::Colors;
use crate::topics::Topic;
use crate::voice::{self, Playback, Voice};

/// Bubbles take at most this share of the pane width.
const BUBBLE_WIDTH_PERCENT: usize = 75;
/// What comes after a closed topic's name in the title.
fn closed() -> &'static str {
    lang::t(" · closed")
}
/// Columns a topic's name brings to the title besides itself: " › " and
/// " · closed".
fn topic_marks() -> usize {
    " › ".width() + closed().width()
}
/// Largest inline photo, in terminal cells.
const MAX_PHOTO_COLS: usize = 40;
const MAX_PHOTO_ROWS: usize = 16;
/// Stickers are smaller, as in Telegram, and an emoji sent on its own
/// smaller still.
const MAX_STICKER_COLS: usize = 20;
const MAX_STICKER_ROWS: usize = 10;
const MAX_EMOJI_COLS: usize = 10;
const MAX_EMOJI_ROWS: usize = 5;
/// Least space between a message's last line and the time beside it.
const META_GAP: usize = 3;
/// Space between two reactions under a bubble, and two of a bot's buttons.
const CHIP_GAP: usize = 1;
/// Before the words of a bot's reply buttons, under its message.
const REPLY_BUTTONS: &str = "⌨ ";
/// Before the time of a pinned message, and the bar of pinned messages.
const PIN: &str = "📌";
const COMMENTS: &str = "💬";

/// Resolves message senders to display names.
pub struct Names<'a> {
    pub users: &'a HashMap<i64, String>,
    pub chats: &'a Chats,
}

impl Names<'_> {
    pub(super) fn get(&self, sender: Sender) -> String {
        let name = match sender {
            Sender::User(id) => self.users.get(&id).cloned(),
            Sender::Chat(id) => self.chats.get(id).map(|c| c.title.clone()),
        };
        name.unwrap_or_else(|| lang::t("Unknown").into())
    }

    /// Who a forwarded message first came from: "Alice", or "News (Bob)"
    /// for a channel post Bob signed.
    pub(super) fn origin(&self, origin: &Origin) -> String {
        match origin {
            Origin::User(id) => self.get(Sender::User(*id)),
            Origin::Hidden(name) => name.clone(),
            Origin::Chat { chat_id, signature } => {
                let title = self.get(Sender::Chat(*chat_id));
                if signature.is_empty() {
                    title
                } else {
                    format!("{title} ({signature})")
                }
            }
        }
    }

    /// Who sent a message, with "(me)" on your own.
    pub(super) fn author(&self, sender: Sender, outgoing: bool) -> String {
        let mut name = self.get(sender);
        if outgoing {
            name.push_str(lang::t(" (me)"));
        }
        name
    }
}

/// The lines at the top of a reply: who it answers, then what they said.
struct Quote {
    name: String,
    /// For the bar and the name. `None` while the answered message loads or
    /// if it's gone, which draws them faded.
    color: Option<Color>,
    text: Option<String>,
}

/// What sits above a message's photo and text.
struct Header {
    name: Option<(String, Color)>,
    /// "Forwarded from Alice".
    forward: Option<String>,
    quote: Option<Quote>,
}

impl Header {
    fn rows(&self) -> usize {
        let quote = self
            .quote
            .as_ref()
            .map_or(0, |q| 1 + usize::from(q.text.is_some()));
        usize::from(self.name.is_some()) + usize::from(self.forward.is_some()) + quote
    }
}

/// Where one message landed in the laid-out lines.
#[derive(Clone)]
struct Placed {
    id: i64,
    /// First line, including the date separator and gap above the bubble.
    start: usize,
    bubble_start: usize,
    end: usize,
    /// Where the first message of its day is placed, which has the date.
    day: usize,
}

/// Rows reserved inside a bubble where a photo gets drawn after the text.
pub(super) struct PhotoSlot {
    /// First line of the reserved rows.
    pub line: usize,
    /// Column where the photo starts, from the left of the message area.
    pub x: u16,
    pub cols: u16,
    pub rows: u16,
    pub photo: Preview,
    /// The message it's in, whose video message or video sticker plays
    /// here; 0 on a link preview's picture, which no player draws over.
    pub id: i64,
    /// Cut to a circle: a video message's still.
    pub round: bool,
    /// What shows in its place until the picture is drawn: a lone emoji
    /// itself.
    pub stand_in: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn draw(
    frame: &mut Frame,
    area: Rect,
    open: &mut OpenChat,
    topic: Option<&Topic>,
    names: &Names,
    images: &mut Images,
    focused: bool,
    covered: bool,
    colors: &Colors,
    block_gaps: bool,
    playing: Option<Playback>,
    glowing: &[(i64, Duration)],
    inline: &mut Option<crate::video::Inline>,
    mouse: &mut crate::mouse::Map,
    about: Option<(i64, Color)>,
) {
    let chat = names.chats.get(open.chat_id);
    let secret = names.chats.secret(open.chat_id);
    let mut title = vec![Span::from(" ")];
    let is_secret = names.chats.is_secret(open.chat_id);
    if is_secret {
        title.extend(super::lock_spans(colors));
    }
    // Names are cut to fit, so Telegram's verdict on the chat (SCAM, FAKE,
    // ✓) is never pushed out of sight; a topic's name gets at most half.
    let badge = names.chats.badge(open.chat_id);
    let room = usize::from(area.width.saturating_sub(4))
        .saturating_sub(if is_secret { super::LOCK_WIDTH } else { 0 })
        .saturating_sub(badge.map_or(0, |b| b.mark().width()));
    let topic_name = topic.map(|t| truncate(&t.name, room.saturating_sub(topic_marks()) / 2));
    let topic_w = topic_name.as_ref().map_or(0, |n| n.width() + topic_marks());
    let chat_title = names.chats.title(open.chat_id).unwrap_or_default();
    title.push(
        Span::from(truncate(chat_title, room.saturating_sub(topic_w))).style(super::title_style(
            names.chats,
            open.chat_id,
            colors,
        )),
    );
    if let Some(badge) = badge {
        title.push(super::badge_span(badge, colors));
    }
    // A forum's topic, after the forum's name.
    if let (Some(topic), Some(name)) = (topic, topic_name) {
        title.push(Span::from(" › ").fg(colors.muted));
        let color = match topic.general {
            true => colors.fg,
            false => colors.names[topic.accent()],
        };
        title.push(Span::from(name).fg(color).bold());
        if topic.closed {
            title.push(Span::from(closed()).fg(colors.muted));
        }
    }
    title.push(Span::from(" "));
    // How long messages last, in a secret chat.
    let timer = names.chats.auto_delete(open.chat_id);
    if secret.is_some() && timer > 0 {
        let label = format!("· 🔥 {} ", secret::timer_label(timer));
        title.push(Span::from(label).fg(colors.secret));
    }
    // A secret chat not yet accepted, or ended, can't be written in, which
    // says more than anything else.
    if let Some(secret) = secret.filter(|s| s.state != SecretState::Ready) {
        let (label, color) = match secret.state {
            // A secret chat's title is the other person's name.
            SecretState::Pending => {
                let them = names.chats.title(open.chat_id).unwrap_or(lang::t("them"));
                let label = lang::f("· waiting for {name} to come online ", &[("name", &them)]);
                (label, colors.warning)
            }
            _ => (lang::t("· ended ").into(), colors.muted),
        };
        title.push(Span::from(label).fg(color));
    } else if let Some(doing) = chat
        // TDLib's typing in a group isn't kept by thread, so a post's comments
        // would say who types anywhere in it.
        .filter(|_| open.thread.is_none())
        .and_then(|c| super::activity(c, names, topic))
    {
        // What they're doing says more than when they were last seen.
        title.push(Span::from(format!("· {doing} ")).fg(colors.activity));
    } else if let Some(seen) = names.chats.seen(open.chat_id) {
        let (label, online) = seen_label(seen, Local::now().timestamp());
        let color = if online {
            colors.activity
        } else {
            colors.muted
        };
        title.push(Span::from(format!("· {label} ")).fg(color));
    }
    if let Some(search) = &open.search {
        title.push(Span::from(format!(
            "· /{} {} ",
            search.query,
            search.position()
        )));
    }
    if open.loading.is_some() {
        title.push(Span::from(lang::t("· loading… ")));
    }
    let border = super::border(focused, colors);
    let block = super::bordered(colors)
        .title(Line::from(title))
        .border_style(border);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let inner = match open.pinned.first() {
        Some(newest) => {
            let [bar, rule, rest] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Fill(1),
            ])
            .areas(inner);
            let line = pinned_bar(newest, open.pinned.len(), bar.width.into(), colors);
            frame.render_widget(line, bar);
            // Across the pane, meeting the border on both sides.
            let rule_line = format!("├{}┤", "─".repeat(rule.width.into()));
            let rule = Rect {
                x: area.x,
                width: rule.width + 2,
                ..rule
            };
            frame.render_widget(Line::styled(rule_line, border), rule);
            rest
        }
        None => inner,
    };
    history(
        frame, inner, open, names, images, focused, covered, colors, block_gaps, playing, glowing,
        inline, mouse, about, None,
    );
}

/// The rows a bubble of `open` takes `width` columns wide, inside the
/// gutters [`history`] keeps: as tall as a box for one has to be.
pub fn rows(
    open: &OpenChat,
    names: &Names,
    width: u16,
    images: &Images,
    colors: &Colors,
    block_gaps: bool,
) -> usize {
    let width = usize::from(width.saturating_sub(2));
    let show_names = names.chats.get(open.chat_id).is_none_or(|c| !c.is_channel);
    let font = images.font_size();
    let photos = images.draws_photos();
    measure(
        open,
        names,
        show_names,
        block_gaps,
        width,
        usize::MAX,
        font,
        photos,
        colors,
        None,
        None,
    )
    .total
}

/// The messages of `open`, in `inner`: the bubbles, the cursor's marks in
/// the gutters either side, and the pictures over them. `about` is a post
/// whose comments are open, marked in the color given. With `top`, they
/// show from that row, as the post over its comments, which has no cursor.
#[allow(clippy::too_many_arguments)]
pub fn history(
    frame: &mut Frame,
    inner: Rect,
    open: &mut OpenChat,
    names: &Names,
    images: &mut Images,
    focused: bool,
    covered: bool,
    colors: &Colors,
    block_gaps: bool,
    playing: Option<Playback>,
    glowing: &[(i64, Duration)],
    inline: &mut Option<crate::video::Inline>,
    mouse: &mut crate::mouse::Map,
    about: Option<(i64, Color)>,
    top: Option<usize>,
) {
    if open.messages.is_empty() {
        let text = if open.loading.is_some() {
            lang::t("Loading…")
        } else {
            lang::t("No messages yet")
        };
        frame.render_widget(Paragraph::new(text).fg(colors.muted).centered(), inner);
        return;
    }

    // One-column gutters either side hold the cursor marker.
    let [left, body, right] = Layout::horizontal([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    let show_names = names.chats.get(open.chat_id).is_none_or(|c| !c.is_channel);
    let font = images.font_size();
    // A video message playing inline at the bigger size reserves twice the
    // cells each way, pushing the messages around it apart. Set by z, so it
    // holds while the file downloads and after it played out, not only while
    // the decoder runs.
    let medium = inline.as_ref().filter(|i| i.medium()).map(|i| i.message_id);
    let mut laid = measure(
        open,
        names,
        show_names,
        block_gaps,
        body.width as usize,
        body.height as usize,
        font,
        images.draws_photos(),
        colors,
        playing,
        medium,
    );

    let height = body.height as usize;
    let placed = laid.placed.clone();
    let selected = match open.selected {
        Some(id) => placed.iter().find(|p| p.id == id),
        None => placed.last(),
    };
    let (top, anchor) = match top {
        Some(top) => (top.min(laid.total.saturating_sub(height)), None),
        None => scroll_top(open, &placed, selected, laid.found, laid.total, height),
    };
    // Once the date of the day at the top has scrolled away, it stays on the
    // first row, in place of the row there; or above it, when that's where
    // the cursor's message starts, so the date never hides it.
    let date = (height > 3).then(|| laid.date_above(top)).flatten();
    let (first, rows) = match (&date, selected) {
        (None, _) => (top, height),
        (Some(_), Some(sel)) if sel.start == top => (top, height - 1),
        (Some(_), _) => (top + 1, height - 1),
    };
    let photos = std::mem::take(&mut laid.photos);
    let visible = laid.lines(first, rows, block_gaps, colors);
    open.scroll = anchor;
    // Whatever moved the cursor off it, the wheel's view is left behind.
    if open.wheeled != open.selected {
        open.wheeled = None;
    }
    // The wheel scrolls by this layout ([`OpenChat::scroll_lines`]).
    open.layout = Some(LineLayout {
        spans: placed.iter().map(|p| (p.id, p.start, p.end)).collect(),
        height,
    });
    if let Some(date) = date {
        let row = Rect { height: 1, ..body };
        frame.render_widget(Line::from(date).fg(colors.muted).centered(), row);
    }
    // Short chats sit at the bottom of the pane, like in Telegram.
    let pad = (rows - visible.len()) as u16 + (height - rows) as u16;
    let shift = |r: Rect| Rect {
        y: r.y + pad,
        height: r.height - pad,
        ..r
    };
    let shown_rows = visible.len();
    frame.render_widget(Paragraph::new(visible), shift(body));
    // Bubbles glow, but not where pictures go. Only the pictures in sight
    // are looked at, since every cell of a glowing bubble asks.
    let pane = shift(body);
    let in_sight: Vec<&PhotoSlot> = photos
        .iter()
        .filter(|p| p.line < first + shown_rows && p.line + usize::from(p.rows) > first)
        .collect();
    let picture = |x: u16, y: u16| {
        let (row, col) = (first + usize::from(y - pane.y), x - pane.x);
        in_sight.iter().any(|p| {
            (p.line..p.line + usize::from(p.rows)).contains(&row)
                && (p.x..p.x + p.cols).contains(&col)
        })
    };
    // Each photo of an album glows the same bubble: the last to come, or to
    // be gone to, is the one drawn.
    let mut glowed = Vec::new();
    for &(id, elapsed) in glowing.iter().rev() {
        let Some(Range { start, end }) = bubble_rows(open, &placed, id) else {
            continue;
        };
        if glowed.contains(&start) {
            continue;
        }
        glowed.push(start);
        let on_screen = start.max(first)..end.min(first + shown_rows);
        if on_screen.is_empty() {
            continue;
        }
        let rows = Rect {
            y: pane.y + (on_screen.start - first) as u16,
            height: on_screen.len() as u16,
            ..pane
        };
        super::motion::glow(frame.buffer_mut(), rows, picture, elapsed, colors);
    }
    draw_photos(frame, pane, &photos, first, images, inline, covered, colors);
    // Where each visible message's rows are, for the mouse.
    for p in &placed {
        let start = p.start.max(first);
        let end = p.end.min(first + shown_rows);
        if start < end {
            let from = pane.y + (start - first) as u16;
            mouse
                .message_rows
                .push((from, pane.y + (end - first) as u16, p.id));
        }
    }

    let gutters = [shift(left), shift(right)];
    if let Some((post, color)) = about
        && let Some(target) = placed.iter().find(|p| p.id == post)
    {
        mark(frame, gutters, target, first, color);
    }
    // The message being answered or edited stays marked while writing.
    if let Some(reply) = &open.reply
        && let Some(target) = placed.iter().find(|p| p.id == reply.id)
    {
        mark(frame, gutters, target, first, colors.reply);
    }
    if let Some(editing) = &open.editing
        && let Some(target) = placed.iter().find(|p| p.id == editing.id)
    {
        mark(frame, gutters, target, first, colors.edit);
    }
    if focused && let Some(sel) = selected {
        mark(frame, gutters, sel, first, colors.accent);
    }
}

/// "online", "last seen 5 minutes ago", "bot"… for a chat's title, and
/// whether they're online. `now` is a unix timestamp.
pub(super) fn seen_label(seen: Seen, now: i64) -> (String, bool) {
    let long_ago = || (lang::t("last seen a long time ago").into(), false);
    let presence = match seen {
        Seen::Bot => return (lang::t("bot").into(), false),
        Seen::Person(presence) => presence,
    };
    let was_online = match presence {
        Presence::Online(until) if i64::from(until) > now => {
            return (lang::t("online").into(), true);
        }
        // Telegram didn't say it again, so they went offline then.
        Presence::Online(at) | Presence::Offline(at) => i64::from(at),
        Presence::Recently => return (lang::t("last seen recently").into(), false),
        Presence::LastWeek => {
            return (lang::t("last seen within a week").into(), false);
        }
        Presence::LastMonth => {
            return (lang::t("last seen within a month").into(), false);
        }
        Presence::LongAgo => return long_ago(),
    };
    let ago = (now - was_online).max(0);
    let label = match ago {
        0..60 => lang::t("last seen just now").into(),
        60..120 => lang::t("last seen a minute ago").into(),
        120..3600 => lang::n(
            ago / 60,
            "last seen {n} minute ago",
            "last seen {n} minutes ago",
            &[],
        ),
        _ => {
            let (Some(then), Some(today)) = (
                Local.timestamp_opt(was_online, 0).single(),
                Local.timestamp_opt(now, 0).single(),
            ) else {
                return long_ago();
            };
            let days = (today.date_naive() - then.date_naive()).num_days();
            let time = then.format("%H:%M");
            match days {
                0 => lang::f("last seen today at {time}", &[("time", &time)]),
                1 => lang::f("last seen yesterday at {time}", &[("time", &time)]),
                _ => {
                    let date = match then.year() == today.year() {
                        true => lang::day_month(&then),
                        false => lang::day_month_year(&then),
                    };
                    lang::f("last seen {date}", &[("date", &date)])
                }
            }
        }
    };
    (label, false)
}

/// Bars in both gutters beside a message's bubble, for its visible rows.
fn mark(frame: &mut Frame, gutters: [Rect; 2], msg: &Placed, top: usize, color: Color) {
    let height = usize::from(gutters[0].height);
    let rows = msg.bubble_start.max(top)..msg.end.min(top + height);
    if rows.is_empty() {
        return;
    }
    let offset = (rows.start - top) as u16;
    for (gutter, bar) in gutters.into_iter().zip(["▌", "▐"]) {
        let area = Rect {
            y: gutter.y + offset,
            height: rows.len() as u16,
            ..gutter
        };
        frame.render_widget(
            Paragraph::new(vec![Line::from(bar); rows.len()]).fg(color),
            area,
        );
    }
}

/// Paints photos over the rows reserved for them. `SlicedImage` draws just
/// the visible rows of a photo that's partly scrolled out. A video message
/// playing inline takes its slot: kitty's placeholder cells, which the
/// newest frame sent after the draw lands in.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_photos(
    frame: &mut Frame,
    area: Rect,
    photos: &[PhotoSlot],
    top: usize,
    images: &mut Images,
    inline: &mut Option<crate::video::Inline>,
    covered: bool,
    colors: &Colors,
) {
    for slot in photos {
        let y = slot.line as i64 - top as i64;
        if y >= i64::from(area.height) || y + i64::from(slot.rows) <= 0 {
            continue;
        }
        let (skip, shown) = visible_rows(slot.rows, y, area.height);
        // A slot scrolled off the top keeps its still: the picture can only
        // be cut from below, so from above it would paint over the border.
        if let Some(player) = inline
            .as_mut()
            .filter(|i| i.message_id == slot.id && i.started())
            .filter(|_| skip == 0)
        {
            // Kitty draws the picture whole from its first cell, unclipped:
            // only the rows the pane shows keep it off the border below.
            let (cols, rows) = picture_cells(slot.cols, slot.rows, shown);
            player.placement = Some((cols, rows));
            let rect = Rect {
                x: area.x + slot.x,
                y: (i64::from(area.y) + y.max(0)) as u16,
                width: slot.cols.min(area.width.saturating_sub(slot.x)),
                height: rows,
            };
            if rect.height > 0 {
                if player.in_pepper() {
                    // Pepper's box goes over these cells, not over a popup.
                    frame.render_widget(super::Cover, rect);
                    player.area = (!covered).then_some(rect);
                } else {
                    frame.render_widget(crate::video::InlineImage { skip }, rect);
                }
                player.seen = true;
            }
            continue;
        }
        // A video sticker stopped while out of sight plays once it's back.
        if let Some(sticker) = inline
            .as_mut()
            .filter(|i| i.message_id == slot.id && i.resumes() && skip == 0)
        {
            sticker.seen = true;
        }
        // A video message cut at the top shows its still but plays on, heard.
        if let Some(player) = inline
            .as_mut()
            .filter(|i| i.message_id == slot.id && i.started() && !i.is_sticker())
        {
            player.seen = true;
            player.area = None;
        }
        images.want(&slot.photo, slot.cols, slot.rows, slot.round);
        // Sixel and iTerm2 images are painted from one cell outside the
        // popup, and a later repaint would cover the popup's text, which
        // isn't sent again. So under a popup they wait until it closes.
        if covered && images.paints_over() {
            continue;
        }
        let position = SignedPosition::from((slot.x as i16, y as i16));
        if images.draw(frame, area, position, |i| {
            i.get(&slot.photo, slot.cols, slot.rows, slot.round)
        }) {
            continue;
        }
        let label = match &slot.stand_in {
            Some(text) => text.as_str(),
            None if images.unavailable(&slot.photo, slot.cols, slot.rows, slot.round) => {
                lang::t("Preview unavailable")
            }
            None => lang::t("Loading…"),
        };
        // A link preview's picture is too small to say so.
        let middle = y + i64::from(slot.rows / 2);
        if label.width() <= usize::from(slot.cols) && (0..i64::from(area.height)).contains(&middle)
        {
            let row = Rect {
                x: area.x + slot.x,
                y: area.y + middle as u16,
                width: slot.cols.min(area.width.saturating_sub(slot.x)),
                height: 1,
            };
            frame.render_widget(Line::from(label).fg(colors.subtle).centered(), row);
        }
    }
}

/// The part of a photo slot's `rows` visible in a pane `height` rows tall,
/// the slot starting at `y` (negative once its top scrolled past): the first
/// visible row, and how many rows show. The placeholder cells kitty's
/// protocol gives an inline player's frame must cover the slot exactly — a
/// row without one shows nothing, cutting the frame's bottom off.
fn visible_rows(rows: u16, y: i64, height: u16) -> (u16, u16) {
    let skip = (-y).max(0);
    let shown = (y + i64::from(rows)).min(i64::from(height)) - y.max(0);
    (skip as u16, shown.max(0) as u16)
}

/// The cells an inline picture is fit into: the slot's own while the pane
/// shows all of it, else shrunk to the rows it shows — both ways, so a note
/// stays round. The terminal draws the picture whole from its first
/// placeholder cell and doesn't clip it to the pane, so a picture sized to
/// a slot the pane cuts paints over the border and the status line below.
fn picture_cells(cols: u16, rows: u16, shown: u16) -> (u16, u16) {
    if shown == 0 || shown >= rows {
        return (cols, rows);
    }
    let shrunk = f64::from(cols) * f64::from(shown) / f64::from(rows.max(1));
    (shrunk.round().max(1.0) as u16, shown)
}

/// Size of a photo in cells: as wide as allowed (but not past its own pixels),
/// with rows from the aspect ratio, since cells are taller than wide.
fn photo_cells(photo: &Preview, max_cols: usize, font: FontSize) -> (u16, u16) {
    let (fw, fh) = (f64::from(font.width.max(1)), f64::from(font.height.max(1)));
    let (pw, ph) = (f64::from(photo.width), f64::from(photo.height));
    let (limit_cols, limit_rows) = match photo.look {
        Look::Photo => (MAX_PHOTO_COLS, MAX_PHOTO_ROWS),
        Look::Sticker => (MAX_STICKER_COLS, MAX_STICKER_ROWS),
        Look::Emoji => (MAX_EMOJI_COLS, MAX_EMOJI_ROWS),
    };
    let mut cols = (max_cols.min(limit_cols) as f64).min(pw / fw);
    let mut rows = cols * fw * ph / pw / fh;
    if rows > limit_rows as f64 {
        rows = limit_rows as f64;
        cols = rows * fh * pw / ph / fw;
    }
    (cols.round().max(1.0) as u16, rows.round().max(1.0) as u16)
}

/// Cells for a video message playing inline at the bigger size: twice the
/// thumbnail's each way, but capped together, so the box stays square in
/// pixels (a note is round; an oblong box would squash it) and fits the
/// pane: more rows than it has would cut the bottom off.
fn medium_cells(
    small_cols: u16,
    small_rows: u16,
    max_cols: usize,
    pane_rows: usize,
    font: FontSize,
) -> (u16, u16) {
    let (fw, fh) = (f64::from(font.width.max(1)), f64::from(font.height.max(1)));
    // The name, the time and the gap above the bubble take rows too.
    let limit_rows = (2 * MAX_PHOTO_ROWS).min(pane_rows.saturating_sub(3)).max(2);
    let mut cols = f64::from(small_cols) * 2.0;
    let mut rows = f64::from(small_rows) * 2.0;
    if cols > max_cols as f64 {
        cols = max_cols as f64;
        rows = cols * fw / fh;
    }
    if rows > limit_rows as f64 {
        rows = limit_rows as f64;
        cols = rows * fh / fw;
    }
    (cols.round().max(1.0) as u16, rows.round().max(1.0) as u16)
}

/// The rows of the bubble message `id` is in: an album of photos is one,
/// caption and all, but in one of files each has its own.
fn bubble_rows(open: &OpenChat, placed: &[Placed], id: i64) -> Option<Range<usize>> {
    let bubble = open.bubble(id);
    placed
        .iter()
        .filter(|p| bubble.iter().any(|&(m, _)| m == p.id))
        .map(|p| p.bubble_start..p.end)
        .reduce(|a, b| a.start.min(b.start)..a.end.max(b.end))
}

/// Picks the first visible line: stick to the bottom while following new
/// messages, otherwise scroll as little as possible to keep the cursor in view.
/// The message a jump landed on goes in the middle, its main word found on
/// row `found`.
fn scroll_top(
    open: &OpenChat,
    placed: &[Placed],
    selected: Option<&Placed>,
    found: Option<usize>,
    total: usize,
    height: usize,
) -> (usize, Option<ScrollAnchor>) {
    let max_top = total.saturating_sub(height);
    let mut top = match (open.selected, open.scroll) {
        (Some(_), Some(anchor)) => placed
            .iter()
            .find(|p| p.id == anchor.msg_id)
            .map_or(max_top, |p| p.start + anchor.offset),
        _ => max_top,
    };
    let landed = (open.landed.as_ref())
        .filter(|l| open.selected == Some(l.id))
        .and_then(|l| bubble_rows(open, placed, l.id))
        .zip(selected);
    if let Some((bubble, sel)) = landed {
        // A row to spare on each side, which the day's date may take. Too
        // tall for that, an album still shows the photo gone to.
        let fits = |rows: &Range<usize>| rows.len() + 2 <= height;
        let own = sel.bubble_start..sel.end;
        let middle = match found {
            _ if fits(&bubble) => (bubble.start + bubble.end) / 2,
            Some(row) => row,
            None if fits(&own) => (own.start + own.end) / 2,
            None => own.start + (height / 2).saturating_sub(1),
        };
        top = middle.saturating_sub(height / 2);
    } else if let Some(sel) = selected {
        // Part way down a bubble taller than the pane under the cursor:
        // only a wheel turn leaves the view there ([`OpenChat::scroll_lines`]).
        let through = open.selected == Some(sel.id)
            && open.wheeled == Some(sel.id)
            && sel.end - sel.start > height
            && open
                .scroll
                .is_some_and(|a| a.msg_id == sel.id && a.offset > 0);
        if sel.start < top && !through {
            top = sel.start;
        } else if sel.end > top + height && !through {
            // A bubble taller than the pane shows from its top.
            top = if sel.end - sel.start > height {
                sel.start
            } else {
                sel.end - height
            };
        }
    }
    let top = top.min(max_top);
    let anchor = placed
        .iter()
        .rev()
        .find(|p| p.start <= top)
        .map(|p| ScrollAnchor {
            msg_id: p.id,
            offset: top - p.start,
        });
    (top, anchor)
}

/// Measures every loaded message and works out where each goes. With
/// `gaps`, messages in a block have a row of their bubble's background
/// between them. Link previews and lone emoji get their picture only with
/// `thumbnails`: half blocks are too coarse for a few cells. `playing` is the
/// voice message playing, if it's in this chat.
#[allow(clippy::too_many_arguments)]
fn measure<'a>(
    open: &'a OpenChat,
    names: &Names,
    show_names: bool,
    gaps: bool,
    width: usize,
    // Rows the pane has: the bigger size of an inline player is capped to
    // fit, so its bottom is never cut off.
    pane_rows: usize,
    font: FontSize,
    thumbnails: bool,
    colors: &Colors,
    playing: Option<Playback>,
    // The message whose video plays inline at twice the size, if any.
    medium: Option<i64>,
) -> Laid<'a> {
    // Text width inside a bubble, after one column of padding each side.
    let max_text = (width * BUBBLE_WIDTH_PERCENT / 100)
        .max(12)
        .min(width)
        .saturating_sub(2)
        .max(1);
    // Only the words are found in the text, not the filters.
    let query = open.search.as_ref().map_or("", |s| s.ask.words.as_str());
    // How far your messages have been read, for their ticks. None in
    // channels and Saved Messages, where nobody reads them.
    let read_outbox = names
        .chats
        .get(open.chat_id)
        .filter(|c| !c.is_channel && !names.chats.is_saved(open.chat_id))
        .map(|c| c.read_outbox);

    // For the countdowns of messages that self-destruct.
    let now = SystemTime::now();
    // Measure every bubble first, so the ones in a block can share a width.
    let mut measured = Vec::with_capacity(open.messages.len());
    let mut prev_day = None;
    let mut prev_sender = None;
    let mut prev_sticker = false;
    // "Unread messages" goes over the first one, once it's loaded.
    let first_unread = open.unread_line.and_then(|read| open.first_unread(read));
    let messages: Vec<(i64, &Msg)> = open.messages.iter().map(|(&id, m)| (id, m)).collect();
    let albums = albums(&messages);
    for ((id, msg), album) in messages.into_iter().zip(albums) {
        let time = Local.timestamp_opt(i64::from(msg.date), 0).single();
        let day = time.map(|t| t.date_naive());
        let separator = (day != prev_day).then(|| {
            prev_sender = None;
            time.map_or(String::new(), |t| format!(" {} ", lang::full_date(&t)))
        });
        // Like a date, it breaks a block: the sender is named again.
        let unread = Some(id) == first_unread;
        if unread {
            prev_sender = None;
        }

        // Like Telegram: name only on the first of several messages in a row.
        let name = (show_names && prev_sender != Some(msg.sender)).then(|| {
            (
                names.author(msg.sender, msg.outgoing),
                name_color(msg.sender, colors),
            )
        });
        // Every photo of an album was forwarded from, and answers, the same
        // place; it's said once.
        let header = Header {
            name,
            forward: msg
                .forwarded
                .as_ref()
                .filter(|_| album.is_none_or(|a| a.first))
                .map(|origin| {
                    let from = lang::t("Forwarded from");
                    format!("{from} {}", names.origin(origin))
                }),
            quote: open
                .quoted(msg)
                .filter(|_| album.is_none_or(|a| a.first))
                .map(|reply| quote(open, id, reply, names, colors)),
        };
        // An album's caption goes under its last photo, as in Telegram,
        // though it belongs to the photo that was sent with it.
        let (caption_id, caption) = match album {
            Some(InAlbum {
                caption: Some((holder_id, holder)),
                last,
                ..
            }) => {
                if last {
                    (holder_id, Some(holder))
                } else {
                    (id, (holder_id != id).then_some(msg))
                }
            }
            _ => (id, Some(msg)),
        };
        let preview = msg.shown_preview(thumbnails);
        let caption = caption.filter(|_| preview.is_none_or(|p| p.look != Look::Emoji));
        let edited = msg.edited || caption.is_some_and(|c| c.edited);
        let pinned = msg.pinned || caption.is_some_and(|c| c.pinned);
        // An album has one time, at the bottom; a photo still on its way, or
        // that didn't make it, says so under itself.
        let meta = match msg.state {
            _ if msg.state == SendState::Sent && album.is_some_and(|a| !a.last) => None,
            SendState::Sent => Some(time.map_or(String::new(), |at| {
                let time = at.format("%H:%M");
                let mut meta = if edited {
                    format!("{} {time}", lang::t("edited"))
                } else {
                    time.to_string()
                };
                if pinned {
                    meta = format!("{PIN} {meta}");
                }
                // A channel post that takes comments: `c` lists them.
                match album.map_or(msg.comments, |a| a.comments) {
                    Some(0) => meta = format!("{COMMENTS} {meta}"),
                    Some(n) => meta = format!("{COMMENTS} {n} {meta}"),
                    None => {}
                }
                // How long it lasts, or has left.
                if let Some(destruct) = msg.destruct {
                    meta = format!("{} {meta}", destruct.label(now));
                }
                // One tick once it's sent, two once it's been read.
                if msg.outgoing
                    && let Some(read) = read_outbox
                {
                    meta.push_str(if id <= read { " ✓✓" } else { " ✓" });
                }
                meta
            })),
            SendState::Pending => Some(match open.upload_progress(msg) {
                Some(done) => format!("{} {done}%", lang::t("sending")),
                None => lang::t("sending…").into(),
            }),
            SendState::Failed { .. } => Some(lang::t("not sent").into()),
        };
        let photo = preview.map(|p| {
            let (cols, rows) = photo_cells(p, max_text, font);
            // The inline player's bigger size, capped to fit the pane.
            if medium == Some(id) && msg.video.is_some() {
                medium_cells(cols, rows, max_text, pane_rows, font)
            } else {
                (cols, rows)
            }
        });
        let landed = open.landed.as_ref().filter(|l| caption_id == l.id);
        let found_at = landed.and_then(|l| l.at.flatten());
        let found = landed.zip(caption).and_then(|(l, c)| match &l.light {
            Light::Words(words) => {
                let words = global_search::matches_after(&c.text, c.label, words);
                Some((in_sight(c, words), l.lit))
            }
            _ => None,
        });
        let matches = caption.map_or(Vec::new(), |c| in_sight(c, search::find(&c.text, query)));
        // An album's reactions go under it, where its time is, whichever
        // photos they're on.
        let reactions = match album {
            Some(a) if a.last => reactions::merge(
                open.messages
                    .values()
                    .filter(|m| m.album == msg.album)
                    .map(|m| m.reactions.as_slice()),
            ),
            Some(_) => Vec::new(),
            None => msg.reactions.clone(),
        };
        let chips = chip_rows(&reactions, max_text);
        let card_photo = caption
            .and_then(|c| c.card.as_ref())
            .and_then(|card| card.image.as_ref())
            .filter(|_| thumbnails);
        let card_image = card_photo.map(|p| (p, thumbnail_cells(p, font)));
        let voice = msg.voice.as_ref().map(|v| {
            let playback = playing.filter(|p| p.message_id == id);
            VoiceRow::new(v, msg.outgoing, playback, max_text)
        });
        let mut bubble = Bubble::new(
            msg, caption, header, photo, voice, card_image, meta, chips, matches, max_text,
        );
        // A post's comments are a list, read down its left side.
        bubble.right &= open.thread.is_none();
        (bubble.found, bubble.lit) = found.unwrap_or_default();
        // "Alice added Bob", in the middle like a date. It breaks a block:
        // the next message says who it's from again.
        let service = msg.service.as_ref().map(|service| {
            let actor = match msg.outgoing {
                true => Part::You,
                false => Part::Name(names.get(msg.sender)),
            };
            let me = names.chats.my_id();
            let parts = service.sentence(msg.sender, actor, me, |who| names.get(who));
            service_lines(&parts, max_text, colors)
        });
        // Messages in a row from one sender form a block, with no gap between
        // them. Not in channels, where every post has the same sender, and
        // not for stickers, which have no bubble to join up.
        let sticker = bubble.sticker();
        let joined = show_names
            && prev_sender == Some(msg.sender)
            && !sticker
            && !prev_sticker
            && service.is_none();
        prev_sender = service.is_none().then_some(msg.sender);
        measured.push(Measured {
            id,
            separator,
            unread,
            joined,
            bubble,
            service,
            found_at,
        });
        prev_day = day;
        prev_sticker = sticker;
    }

    // Every bubble in a block is as wide as the widest, so they line up.
    let mut widths = Vec::with_capacity(measured.len());
    for block in measured.chunk_by(|_, next| next.joined) {
        let widest = block.iter().map(|m| m.bubble.width).max().unwrap_or(0);
        widths.extend(std::iter::repeat_n(widest, block.len()));
    }

    // Where everything goes, counted without building the rows: only the
    // messages on screen are built (see [`Laid::lines`]). A sender decides
    // how many rows a message takes, up to thousands of line breaks.
    let mut laid = Laid {
        messages: Vec::with_capacity(measured.len()),
        placed: Vec::with_capacity(measured.len()),
        photos: Vec::new(),
        found: None,
        total: 0,
        width,
    };
    let mut day = 0;
    for (m, inner) in measured.into_iter().zip(widths) {
        let start = laid.total;
        if m.separator.is_some() {
            day = laid.placed.len();
        }
        let mut bubble_start = start + usize::from(!m.joined || gaps);
        if m.separator.is_some() {
            bubble_start += 1 + usize::from(start > 0);
        }
        if m.unread {
            bubble_start += 1 + usize::from(start > 0 && m.separator.is_none());
        }
        let msg = m.bubble.msg;
        // Rows are right-aligned for own messages, so measure from the right.
        let bubble_x = if m.bubble.right {
            width.saturating_sub(inner + 2)
        } else {
            0
        };
        let photo_rows = m.bubble.photo.map_or(0, |(_, rows)| usize::from(rows));
        if let (Some(photo), Some((cols, rows))) = (&msg.preview, m.bubble.photo) {
            laid.photos.push(PhotoSlot {
                line: bubble_start + m.bubble.header.rows(),
                x: (bubble_x + 1) as u16,
                cols,
                rows,
                photo: photo.clone(),
                id: m.id,
                round: msg.video.is_some(),
                stand_in: (photo.look == Look::Emoji).then(|| msg.text.clone()),
            });
        }
        let under_photo = usize::from(m.bubble.voice.is_some() || m.bubble.file_row.is_some());
        let text_start = bubble_start + m.bubble.header.rows() + photo_rows + under_photo;
        if let Some(at) = m.found_at {
            let line = m.bubble.text.iter().rposition(|&(_, start)| start <= at);
            laid.found = line.map(|line| text_start + line);
        }
        // A link preview's picture sits after its bar, under the text.
        if let Some((photo, (cols, rows))) = m.bubble.card_image {
            laid.photos.push(PhotoSlot {
                line: text_start + m.bubble.text.len(),
                x: (bubble_x + 3) as u16,
                cols,
                rows,
                photo: photo.clone(),
                id: 0,
                round: false,
                stand_in: None,
            });
        }
        let end = bubble_start + m.service.as_ref().map_or(m.bubble.height(), Vec::len);
        laid.placed.push(Placed {
            id: m.id,
            start,
            bubble_start,
            end,
            day,
        });
        laid.messages.push((m, inner));
        laid.total = end;
    }
    laid
}

/// The chat measured for drawing: where each message goes, and what it takes
/// to build its rows.
struct Laid<'a> {
    messages: Vec<(Measured<'a>, usize)>,
    placed: Vec<Placed>,
    photos: Vec<PhotoSlot>,
    /// The row with the main word found in the message `S` went to.
    found: Option<usize>,
    /// Rows in all.
    total: usize,
    /// Columns the messages have.
    width: usize,
}

impl Laid<'_> {
    /// The date of the day row `line` is in, if its date is above that row,
    /// scrolled out of sight.
    fn date_above(&self, line: usize) -> Option<String> {
        let at = self.placed.iter().position(|p| p.end > line)?;
        let first = self.placed[at].day;
        let start = self.placed[first].start;
        // A blank row comes before every date but the first.
        let date_row = start + usize::from(start > 0);
        (date_row < line)
            .then(|| self.messages[first].0.separator.clone())
            .flatten()
    }

    /// Rows `top..top + height`, building only the messages they show.
    fn lines(self, top: usize, height: usize, gaps: bool, colors: &Colors) -> Vec<Line<'static>> {
        let bottom = top.saturating_add(height);
        let mut out = Vec::new();
        for ((m, inner), placed) in self.messages.into_iter().zip(&self.placed) {
            if placed.end <= top || placed.start >= bottom {
                continue;
            }
            let mut lines = Vec::with_capacity(placed.end - placed.start);
            let dated = m.separator.is_some();
            if let Some(label) = m.separator {
                if placed.start > 0 {
                    lines.push(Line::default());
                }
                lines.push(Line::from(label).fg(colors.muted).centered());
            }
            if m.unread {
                if placed.start > 0 && !dated {
                    lines.push(Line::default());
                }
                lines.push(unread_line(self.width, colors));
            }
            // Inside a block the gap keeps the bubble's background, so the
            // messages read as one block but still apart.
            if !m.joined {
                lines.push(Line::default());
            } else if gaps {
                lines.push(m.bubble.gap(inner, colors));
            }
            match m.service {
                Some(rows) => lines.extend(rows.into_iter().map(Line::centered)),
                None => lines.extend(m.bubble.rows(inner, colors)),
            }
            debug_assert_eq!(lines.len(), placed.end - placed.start, "measured right");
            let from = top.saturating_sub(placed.start);
            let to = bottom.min(placed.end) - placed.start;
            out.extend(lines.into_iter().take(to).skip(from));
        }
        out
    }
}

/// Every row of the chat, built: what [`draw`] would show if the pane were
/// tall enough.
#[cfg(test)]
fn layout(
    open: &OpenChat,
    names: &Names,
    show_names: bool,
    gaps: bool,
    width: usize,
    font: FontSize,
    colors: &Colors,
) -> (Vec<Line<'static>>, Vec<Placed>, Vec<PhotoSlot>) {
    let mut laid = measure(
        open, names, show_names, gaps, width, 1000, font, true, colors, None, None,
    );
    let placed = laid.placed.clone();
    let photos = std::mem::take(&mut laid.photos);
    let total = laid.total;
    (laid.lines(0, total, gaps, colors), placed, photos)
}

/// Where a message sits in an album, which is drawn as one bubble: the
/// photos in order, then the caption and the time.
#[derive(Clone, Copy)]
struct InAlbum<'a> {
    first: bool,
    last: bool,
    /// The one photo sent with a caption, and its id. `None` if none or
    /// several were, which then show under their own photos.
    caption: Option<(i64, &'a Msg)>,
    /// Its comments, which Telegram counts on one of its photos.
    comments: Option<i32>,
}

/// For each message, where it sits in an album of photos or videos, or
/// `None`. Albums of files show each file's caption under it, like Telegram.
fn albums<'a>(messages: &[(i64, &'a Msg)]) -> Vec<Option<InAlbum<'a>>> {
    let mut out = Vec::with_capacity(messages.len());
    for run in messages.chunk_by(|(_, a), (_, b)| a.album != 0 && a.album == b.album) {
        let media = run.len() > 1 && run.iter().all(|(_, m)| m.joins_album());
        if !media {
            out.extend(run.iter().map(|_| None));
            continue;
        }
        // The caption as sent, not a video's length.
        let mut captioned = run.iter().filter(|(_, m)| !m.source_text.is_empty());
        let caption = match (captioned.next(), captioned.next()) {
            (Some(&(id, msg)), None) => Some((id, msg)),
            _ => None,
        };
        let comments = crate::messages::commented(run).map(|(_, n)| n);
        out.extend((0..run.len()).map(|i| {
            Some(InAlbum {
                first: i == 0,
                last: i + 1 == run.len(),
                caption,
                comments,
            })
        }));
    }
    out
}

/// A message measured in the first pass of [`layout`].
struct Measured<'a> {
    id: i64,
    /// The date to show above it, when it's the first message of a day.
    separator: Option<String>,
    /// "Unread messages" goes over it: it's the first unread one.
    unread: bool,
    /// Whether it continues the block above, with no gap between.
    joined: bool,
    bubble: Bubble<'a>,
    /// A service message's sentence, wrapped, drawn in the middle instead of
    /// the bubble.
    service: Option<Vec<Line<'static>>>,
    /// Where the main word `S` found is in the bubble's text.
    found_at: Option<usize>,
}

/// The line over the first unread message, across the pane, on a
/// background of its own: a sender's name over a sticker has none, and a
/// bubble is never as wide, so neither can pass for it.
fn unread_line(width: usize, colors: &Colors) -> Line<'static> {
    let label = lang::t(" Unread messages ");
    let side = width.saturating_sub(label.width());
    let style = Style::new().fg(colors.primary).bg(colors.selection);
    let rule = |n| Span::styled("─".repeat(n), style);
    Line::from(vec![
        rule(side / 2),
        Span::styled(label, style.bold()),
        rule(side - side / 2),
    ])
}

/// A service message's sentence, wrapped: tuigram's own words muted, like a
/// date, and the names and titles people picked in colors of their own, so
/// a name can't pass for a date or for something that happened.
fn service_lines(parts: &[Part], width: usize, colors: &Colors) -> Vec<Line<'static>> {
    let mut text = String::new();
    let mut styles: Vec<(Range<usize>, Style)> = Vec::new();
    for part in parts {
        let style = match part {
            Part::Words(_) => Style::new().fg(colors.muted),
            Part::Name(_) => Style::new().fg(colors.fg),
            Part::You => Style::new().fg(colors.primary),
            Part::Quote(_) => Style::new().fg(colors.fg).italic(),
        };
        let start = text.len();
        // On one line, whatever the name: a line of its own would be
        // drawn as one of tuigram's.
        text.push_str(&part.text().replace(['\n', '\t'], " "));
        styles.push((start..text.len(), style));
    }
    wrap(&text, width)
        .into_iter()
        .map(|(line, at)| {
            let end = at + line.len();
            if text.get(at..end) != Some(line.as_str()) {
                // Not where it was expected: drawn as someone else's words.
                return Line::from(term::spaced(&line).into_owned()).fg(colors.fg);
            }
            let spans: Vec<Span> = styles
                .iter()
                .filter_map(|(range, style)| {
                    let (from, to) = (range.start.max(at), range.end.min(end));
                    let piece = text.get(from..to).filter(|p| !p.is_empty())?;
                    Some(Span::styled(term::spaced(piece).into_owned(), *style))
                })
                .collect();
            Line::from(spans)
        })
        .collect()
}

/// Each sender keeps one of the theme's name colors.
fn name_color(sender: Sender, colors: &Colors) -> Color {
    let id = match sender {
        Sender::User(id) | Sender::Chat(id) => id,
    };
    colors.names[id.rem_euclid(colors.names.len() as i64) as usize]
}

/// What reply `id` answers: the loaded message if it's there, else what
/// TDLib sent for it. A quote the sender picked replaces the message's text.
fn quote(open: &OpenChat, id: i64, reply: &ReplyTo, names: &Names, colors: &Colors) -> Quote {
    let fetched = open.replied.get(&id);
    let replied = reply
        .message_id
        .and_then(|answered| open.messages.get_key_value(&answered))
        .map(|(&answered, msg)| Replied::new(answered, msg))
        .or_else(|| match fetched {
            Some(Fetched::Found(replied)) => Some(replied.clone()),
            _ => None,
        });
    match replied {
        Some(replied) => Quote {
            name: names.author(replied.sender, replied.outgoing),
            color: Some(name_color(replied.sender, colors)),
            text: Some(reply.quote.clone().unwrap_or(replied.snippet)),
        },
        None => Quote {
            name: match fetched {
                Some(Fetched::Missing) => lang::t("Deleted message").into(),
                _ => lang::t("Loading…").into(),
            },
            color: None,
            text: reply.quote.clone(),
        },
    }
}

/// A reaction under a bubble: the emoji and how many added it.
struct Chip {
    label: String,
    /// You added it.
    chosen: bool,
}

impl Chip {
    /// Columns it takes, with a space of padding each side.
    fn width(&self) -> usize {
        self.label.width() + 2
    }
}

/// Columns a row of reactions takes.
fn chips_width(row: &[Chip]) -> usize {
    let gaps = row.len().saturating_sub(1) * CHIP_GAP;
    row.iter().map(Chip::width).sum::<usize>() + gaps
}

/// Reactions in rows that fit in `max` columns.
fn chip_rows(reactions: &[Reaction], max: usize) -> Vec<Vec<Chip>> {
    let mut rows: Vec<Vec<Chip>> = Vec::new();
    let mut used = 0;
    for reaction in reactions {
        let chip = Chip {
            label: format!(
                "{} {}",
                reaction.kind.label(),
                reactions::count_label(reaction.count)
            ),
            chosen: reaction.chosen,
        };
        let w = chip.width();
        match rows.last_mut() {
            Some(row) if used + CHIP_GAP + w <= max => {
                used += CHIP_GAP + w;
                row.push(chip);
            }
            _ => {
                used = w;
                rows.push(vec![chip]);
            }
        }
    }
    rows
}

/// Lines of a link preview's description shown under a message.
const CARD_LINES: usize = 3;

/// What a row of a link preview shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CardRow {
    Host,
    Title,
    Description,
}

/// A link preview's picture is this many rows tall, or less if it's wide.
const THUMBNAIL_ROWS: u16 = 4;
/// And at most this many columns wide.
const THUMBNAIL_MAX_COLS: u16 = 15;

/// Cells for a link preview's picture: [`THUMBNAIL_ROWS`] tall, as wide as
/// its shape makes that, up to [`THUMBNAIL_MAX_COLS`]; a wider picture is
/// less tall instead, so it fills its cells.
pub(super) fn thumbnail_cells(photo: &Preview, font: FontSize) -> (u16, u16) {
    let (fw, fh) = (f64::from(font.width.max(1)), f64::from(font.height.max(1)));
    let (pw, ph) = (f64::from(photo.width), f64::from(photo.height));
    let rows = f64::from(THUMBNAIL_ROWS);
    let cols = rows * fh * pw / ph / fw;
    if cols <= f64::from(THUMBNAIL_MAX_COLS) {
        return (cols.round().max(1.0) as u16, THUMBNAIL_ROWS);
    }
    let cols = f64::from(THUMBNAIL_MAX_COLS);
    let rows = cols * fw * ph / pw / fh;
    (THUMBNAIL_MAX_COLS, rows.round().max(1.0) as u16)
}

/// A link preview's rows, `width` columns wide after its bar. With a
/// picture, its text goes to the right of it, and there are at least as
/// many rows as the picture is tall.
fn card_rows(card: &Card, width: usize, image: Option<(u16, u16)>) -> Vec<(String, CardRow)> {
    let width = width.saturating_sub(image.map_or(0, |(cols, _)| usize::from(cols) + 1));
    let mut rows = vec![(truncate_spaced(&card.host, width), CardRow::Host)];
    if !card.title.is_empty() {
        rows.push((truncate_spaced(&card.title, width), CardRow::Title));
    }
    let lines = wrap(&card.description, width);
    let more = lines.len() > CARD_LINES;
    for (i, (line, _)) in lines.into_iter().take(CARD_LINES).enumerate() {
        let line = term::spaced(&line);
        let line = if more && i + 1 == CARD_LINES {
            // `truncate` adds the "…" once the line can't take another.
            truncate(&format!("{line} …"), width)
        } else {
            line.into_owned()
        };
        rows.push((line, CardRow::Description));
    }
    let tall = image.map_or(0, |(_, rows)| usize::from(rows));
    while rows.len() < tall {
        rows.push((String::new(), CardRow::Description));
    }
    rows
}

/// [`truncate`]d, with room for each grapheme as wide as a terminal may draw
/// it ([`term::spaced`]).
fn truncate_spaced(text: &str, max: usize) -> String {
    truncate(&term::spaced(text), max)
}

/// The bar over a chat with pinned messages: the newest one, how many
/// there are, and the key that lists them.
fn pinned_bar(
    newest: &crate::pins::Pinned,
    count: usize,
    width: usize,
    colors: &Colors,
) -> Line<'static> {
    let label = match count {
        1 => format!(" {PIN} {} ", lang::t("Pinned")),
        n => format!(
            " {PIN} {} ",
            lang::n(n as i64, "{n} pinned", "{n} pinned", &[])
        ),
    };
    let (key, more) = (" gp ", lang::t("list "));
    let room = width.saturating_sub(label.width() + key.width() + more.width() + 2);
    let snippet = truncate(&newest.snippet, room);
    let pad = room.saturating_sub(snippet.width());
    Line::from(vec![
        Span::from(label).fg(colors.accent).bold(),
        Span::from(snippet),
        Span::from(" ".repeat(pad + 2)),
        Span::from(key).fg(colors.accent).bold(),
        Span::from(more).fg(colors.muted),
    ])
}

/// Columns a bot's buttons want under its message, up to `max`: each row
/// of inline buttons side by side, or reply buttons' words on one line.
fn keyboard_width(keyboard: &Keyboard, max: usize) -> usize {
    let wanted = if keyboard.reply {
        reply_buttons_line(keyboard).width()
    } else {
        keyboard
            .rows
            .iter()
            .map(|row| {
                let gaps = row.len().saturating_sub(1) * CHIP_GAP;
                row.iter().map(|b| b.label.width() + 2).sum::<usize>() + gaps
            })
            .max()
            .unwrap_or(0)
    };
    wanted.min(max)
}

/// Reply buttons as their bubble shows them: their words on one line. They
/// work like a keyboard, not on the message, so they take little room.
fn reply_buttons_line(keyboard: &Keyboard) -> String {
    let words: Vec<String> = keyboard
        .rows
        .iter()
        .flatten()
        .map(|b| format!("[{}]", b.label))
        .collect();
    format!("{REPLY_BUTTONS}{}", words.join(" "))
}

/// Rows a bot's buttons take under its message.
fn keyboard_rows(keyboard: Option<&Keyboard>) -> usize {
    match keyboard {
        Some(k) if k.reply => 1,
        Some(k) => k.rows.len(),
        None => 0,
    }
}

/// A voice message's row: ▶ (▌▌ while it plays), its waveform, and its
/// length, or how much has played; then a dot if you haven't played it.
struct VoiceRow {
    playing: bool,
    bars: String,
    /// Columns of the waveform heard, while it's playing or paused.
    heard: Option<usize>,
    time: String,
    unheard: bool,
}

impl VoiceRow {
    fn new(voice: &Voice, outgoing: bool, playback: Option<Playback>, max: usize) -> Self {
        let length = crate::messages::duration(voice.duration);
        // As long as the length, so the bubble keeps its width.
        let time = match playback {
            Some(p) => {
                let at = crate::messages::duration(p.at.as_secs().min(i32::MAX as u64) as i32);
                format!("{at:>0$}", length.width())
            }
            None => length,
        };
        let unheard = !outgoing && !voice.listened;
        let around = 4 + time.width() + if unheard { 2 } else { 0 };
        let columns = voice.columns().min(max.saturating_sub(around)).max(1);
        let heard = playback.map(|p| {
            let part = p.at.as_secs_f64() / f64::from(voice.duration.max(1));
            ((part * columns as f64) as usize).min(columns)
        });
        Self {
            playing: playback.is_some_and(|p| !p.paused),
            bars: voice::bars(&voice.levels, columns),
            heard,
            time,
            unheard,
        }
    }

    fn width(&self) -> usize {
        4 + self.bars.chars().count() + self.time.width() + if self.unheard { 2 } else { 0 }
    }

    fn spans(self, style: Style, faded: Color, accent: Color) -> Vec<Span<'static>> {
        let icon = if self.playing { "▌▌" } else { "▶ " };
        let heard = self.heard.unwrap_or(0);
        let split = self
            .bars
            .char_indices()
            .nth(heard)
            .map_or(self.bars.len(), |(i, _)| i);
        let mut spans = vec![
            Span::styled(format!("{icon} "), style.fg(accent)),
            Span::styled(self.bars[..split].to_string(), style.fg(accent)),
            Span::styled(self.bars[split..].to_string(), style.fg(faded)),
            Span::styled(format!(" {}", self.time), style.fg(faded)),
        ];
        if self.unheard {
            spans.push(Span::styled(" •", style.fg(accent)));
        }
        spans
    }
}

/// Comes before the name of an image sent as a file, as before a file the
/// composer will send.
const CLIP: &str = "📎 ";

/// The row under an image sent as a file: 📎, its name and its size, so
/// it isn't taken for a photo.
struct FileRow {
    /// Cut to fit, keeping its extension.
    name: String,
    /// " · 3.2 MB", or nothing if Telegram doesn't say.
    size: String,
}

impl FileRow {
    fn new(file: &ImageFile, max: usize) -> Self {
        let size = match file.size {
            0 => String::new(),
            bytes => format!(" · {}", crate::attach::size_label(bytes)),
        };
        let room = max.saturating_sub(CLIP.width() + size.width());
        Self {
            name: cut_keeping_extension(&file.name, room),
            size,
        }
    }

    fn width(&self) -> usize {
        CLIP.width() + self.name.width() + self.size.width()
    }
}

/// `name` cut to `max` columns, keeping its extension, which says what
/// the file is.
fn cut_keeping_extension(name: &str, max: usize) -> String {
    if name.width() <= max {
        return name.to_string();
    }
    match name.rfind('.') {
        Some(dot) if dot > 0 && name[dot..].width() < max => {
            let extension = &name[dot..];
            let stem = truncate(&name[..dot], max - extension.width());
            format!("{stem}{extension}")
        }
        _ => truncate(name, max),
    }
}

/// Where a bubble's time goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MetaAt {
    /// After the last line of text.
    Text,
    /// After a voice message's waveform, with no text under it.
    Voice,
    /// After an image file's name, with no text under it.
    File,
    /// After the last row of reactions.
    Reactions,
    /// On a row of its own.
    Own,
}

/// One message's bubble, measured but not yet drawn, so the bubbles in a
/// block can all be drawn as wide as the widest.
struct Bubble<'a> {
    msg: &'a Msg,
    /// On the right, as your own messages are in a chat.
    right: bool,
    /// Byte ranges of the text that are links.
    links: &'a [Range<usize>],
    /// The text's formatting.
    styles: &'a [Styled],
    /// Enter showed the text's spoilers.
    revealed: bool,
    header: Header,
    /// Columns and rows of the photo.
    photo: Option<(u16, u16)>,
    /// A voice message's waveform, under the photo's place.
    voice: Option<VoiceRow>,
    /// An image sent as a file's name, under the photo's place.
    file_row: Option<FileRow>,
    /// The time, or the send status. `None` inside an album, which has one
    /// time at the bottom.
    meta: Option<String>,
    /// Reactions, in rows, under the text.
    chips: Vec<Vec<Chip>>,
    /// Byte ranges of the text to highlight for a `/` search.
    matches: Vec<Range<usize>>,
    /// Those of the words `S` found, and how lit they are, from 1 down to 0
    /// as they fade out.
    found: Vec<Range<usize>>,
    lit: f32,
    /// Wrapped lines, each with the byte offset where it starts in the text.
    text: Vec<(String, usize)>,
    /// The link preview under the text, cut to fit: where the link goes,
    /// the page's title, and a few lines of its description.
    card: Vec<(String, CardRow)>,
    /// The preview's picture, and the columns and rows it takes on the
    /// left of the preview's text.
    card_image: Option<(&'a Preview, (u16, u16))>,
    meta_at: MetaAt,
    /// Columns the contents need, inside the padding.
    width: usize,
}

impl<'a> Bubble<'a> {
    /// Wraps the text of `caption` (usually `msg` itself, but an album's
    /// caption goes with its last photo) and shortens the header to fit
    /// `max_text` columns.
    #[allow(clippy::too_many_arguments)]
    fn new(
        msg: &'a Msg,
        caption: Option<&'a Msg>,
        header: Header,
        photo: Option<(u16, u16)>,
        voice: Option<VoiceRow>,
        card_image: Option<(&'a Preview, (u16, u16))>,
        meta: Option<String>,
        chips: Vec<Vec<Chip>>,
        matches: Vec<Range<usize>>,
        max_text: usize,
    ) -> Self {
        let source = caption.map_or("", |c| c.text.as_str());
        let file_row = msg.image_file.as_ref().map(|f| FileRow::new(f, max_text));
        // A photo inside an album has no row under it at all, one with
        // reactions has its time beside them, and a voice message or an
        // image file beside its row.
        let text = if source.is_empty()
            && (meta.is_none() || !chips.is_empty() || voice.is_some() || file_row.is_some())
        {
            Vec::new()
        } else {
            wrap(source, max_text)
        };
        // The preview's bar takes two columns, and its picture its own and
        // one more.
        let image = card_image.map(|(_, cells)| cells);
        let card = caption
            .and_then(|c| c.card.as_ref())
            .map_or(Vec::new(), |card| {
                card_rows(card, max_text.saturating_sub(2), image)
            });
        let card_indent = 2 + image.map_or(0, |(cols, _)| usize::from(cols) + 1);
        let meta_w = meta.as_ref().map_or(0, |m| m.width());
        // The time goes beside the last row of reactions, else the last line
        // of text, if it fits. Under a link preview it has a row of its own.
        let under_photo = voice
            .as_ref()
            .map(VoiceRow::width)
            .or(file_row.as_ref().map(FileRow::width));
        let last_w = match (chips.last(), text.last(), under_photo) {
            (Some(row), _, _) => chips_width(row),
            (None, Some((l, _)), _) => term::columns(l),
            (None, None, Some(w)) => w,
            (None, None, None) => 0,
        };
        let meta_at = match () {
            _ if meta.is_none() || last_w + META_GAP + meta_w > max_text => MetaAt::Own,
            _ if chips.is_empty() && !card.is_empty() => MetaAt::Own,
            _ if chips.is_empty() && text.is_empty() && voice.is_some() => MetaAt::Voice,
            _ if chips.is_empty() && text.is_empty() && file_row.is_some() => MetaAt::File,
            _ if chips.is_empty() => MetaAt::Text,
            _ => MetaAt::Reactions,
        };

        let mut width = text
            .iter()
            .map(|(l, _)| term::columns(l))
            .chain(under_photo)
            .chain(chips.iter().map(|row| chips_width(row)))
            .chain(card.iter().map(|(l, _)| card_indent + l.width()))
            .max()
            .unwrap_or(0)
            .max(meta_w);
        if meta_at != MetaAt::Own {
            width = width.max(last_w + META_GAP + meta_w);
        }
        let name = header
            .name
            .map(|(n, color)| (truncate_spaced(&n, max_text), color));
        if let Some((n, _)) = &name {
            width = width.max(n.width());
        }
        let forward = header.forward.map(|f| truncate_spaced(&f, max_text));
        if let Some(f) = &forward {
            width = width.max(f.width());
        }
        // The quote's bar takes two columns.
        let quote = header.quote.map(|q| Quote {
            name: truncate_spaced(&q.name, max_text.saturating_sub(2)),
            text: q
                .text
                .map(|t| truncate_spaced(&t, max_text.saturating_sub(2))),
            ..q
        });
        if let Some(q) = &quote {
            let text_w = q.text.as_ref().map_or(0, |t| t.width());
            width = width.max(2 + q.name.width().max(text_w));
        }
        if let Some((cols, _)) = photo {
            width = width.max(usize::from(cols));
        }
        if let Some(keyboard) = &msg.keyboard {
            width = width.max(keyboard_width(keyboard, max_text));
        }
        Bubble {
            msg,
            right: msg.outgoing,
            links: caption.map_or(&[], |c| c.link_ranges.as_slice()),
            styles: caption.map_or(&[], |c| c.styles.as_slice()),
            revealed: caption.is_some_and(|c| c.revealed),
            header: Header {
                name,
                forward,
                quote,
            },
            photo,
            voice,
            file_row,
            meta,
            chips,
            matches,
            found: Vec::new(),
            lit: 0.0,
            text,
            card,
            card_image,
            meta_at,
            width,
        }
    }

    /// Rows [`Bubble::rows`] makes.
    fn height(&self) -> usize {
        self.header.rows()
            + self.photo.map_or(0, |(_, rows)| usize::from(rows))
            + usize::from(self.voice.is_some())
            + usize::from(self.file_row.is_some())
            + self.text.len()
            + self.card.len()
            + self.chips.len()
            + usize::from(self.meta_at == MetaAt::Own && self.meta.is_some())
            + keyboard_rows(self.msg.keyboard.as_ref())
    }

    /// Stickers float on the pane, without a bubble behind them.
    fn sticker(&self) -> bool {
        self.photo.is_some() && self.msg.preview.as_ref().is_some_and(|p| p.is_sticker())
    }

    /// A blank row in the bubble's background, `inner` columns wide inside
    /// the padding: the gap above it when it continues a block.
    fn gap(&self, inner: usize, colors: &Colors) -> Line<'static> {
        let (bg, _) = bubble_colors(self.msg.outgoing, colors);
        let row = " ".repeat(inner.max(self.width) + 2);
        let line = Line::from(Span::styled(row, Style::new().bg(bg)));
        if self.right {
            line.right_aligned()
        } else {
            line
        }
    }

    /// The message as padded, colored lines, `inner` columns wide inside the
    /// padding (at least its own `width`). Reactions go under the text, and
    /// `meta` at the bottom right, beside the last row if it fits. A photo
    /// gets blank rows right under the header, for [`draw_photos`] to fill.
    fn rows(self, inner: usize, colors: &Colors) -> Vec<Line<'static>> {
        let sticker = self.sticker();
        let Bubble {
            msg,
            right,
            links,
            styles,
            revealed,
            header,
            photo,
            voice,
            file_row,
            meta,
            chips,
            matches,
            found,
            lit,
            text,
            card,
            card_image,
            meta_at,
            width,
        } = self;
        let inner = inner.max(width);
        let (bg, meta_fg) = bubble_colors(msg.outgoing, colors);
        let style = if sticker {
            Style::new()
        } else {
            Style::new().fg(colors.fg).bg(bg)
        };
        // Secondary text that still reads on the bubble.
        let faded = if sticker { colors.muted } else { meta_fg };
        let meta_color = match msg.state {
            SendState::Failed { .. } => colors.error,
            _ => faded,
        };
        let meta_style = style.fg(meta_color);
        let meta_w = meta.as_ref().map_or(0, |m| m.width());
        let paint = Paint {
            links,
            matches: &matches,
            fading: &found,
            lit,
            styles,
            revealed,
            style,
            found: super::match_style(colors),
            code: colors.code,
            mention: colors.mention,
            faded,
        };
        let spans = |line: &str, start: usize| line_spans(line, start, &paint);

        // Pads a row to the bubble width (one column of padding each side) and
        // puts own messages on the right.
        let row = |mut spans: Vec<Span<'static>>, used: usize| {
            spans.insert(0, Span::styled(" ", style));
            spans.push(Span::styled(" ".repeat(inner - used + 1), style));
            let line = Line::from(spans);
            if right { line.right_aligned() } else { line }
        };

        let mut out = Vec::new();
        if let Some((n, color)) = header.name {
            let w = n.width();
            out.push(row(vec![Span::styled(n, style.fg(color).bold())], w));
        }
        if let Some(forward) = header.forward {
            let w = forward.width();
            out.push(row(
                vec![Span::styled(forward, style.fg(faded).italic())],
                w,
            ));
        }
        if let Some(q) = header.quote {
            let accent = style.fg(q.color.unwrap_or(faded));
            let bar = || Span::styled("▎ ", accent);
            let w = q.name.width();
            out.push(row(vec![bar(), Span::styled(q.name, accent.bold())], 2 + w));
            if let Some(text) = q.text {
                let w = text.width();
                out.push(row(vec![bar(), Span::styled(text, style.fg(faded))], 2 + w));
            }
        }
        if let Some((cols, rows)) = photo {
            for _ in 0..rows {
                let blank = " ".repeat(usize::from(cols));
                out.push(row(vec![Span::styled(blank, style)], usize::from(cols)));
            }
        }
        if let Some(voice) = voice {
            let w = voice.width();
            let mut spans = voice.spans(style, faded, colors.accent);
            if meta_at == MetaAt::Voice
                && let Some(meta) = &meta
            {
                spans.push(Span::styled(" ".repeat(inner - w - meta_w), style));
                spans.push(Span::styled(meta.clone(), meta_style));
                out.push(row(spans, inner));
            } else {
                out.push(row(spans, w));
            }
        }
        if let Some(file) = file_row {
            let w = file.width();
            let mut spans = vec![
                Span::styled(CLIP, style.fg(faded)),
                Span::styled(file.name, style),
                Span::styled(file.size, style.fg(faded)),
            ];
            if meta_at == MetaAt::File
                && let Some(meta) = &meta
            {
                spans.push(Span::styled(" ".repeat(inner - w - meta_w), style));
                spans.push(Span::styled(meta.clone(), meta_style));
                out.push(row(spans, inner));
            } else {
                out.push(row(spans, w));
            }
        }
        let count = text.len();
        for (i, (line, start)) in text.into_iter().enumerate() {
            let w = term::columns(&line);
            let mut line_spans = spans(&line, start);
            if i + 1 == count
                && meta_at == MetaAt::Text
                && let Some(meta) = &meta
            {
                line_spans.push(Span::styled(" ".repeat(inner - w - meta_w), style));
                line_spans.push(Span::styled(meta.clone(), meta_style));
                out.push(row(line_spans, inner));
            } else {
                out.push(row(line_spans, w));
            }
        }
        // Blank under the picture, for `draw_photos` to paint.
        let image_cols = card_image.map_or(0, |(_, (cols, _))| usize::from(cols) + 1);
        for (line, kind) in card {
            let w = line.width();
            let text_style = match kind {
                CardRow::Host => style.fg(faded),
                CardRow::Title => style.bold(),
                CardRow::Description => style,
            };
            let spans = vec![
                Span::styled("▎ ", style.fg(faded)),
                Span::styled(" ".repeat(image_cols), style),
                Span::styled(line, text_style),
            ];
            out.push(row(spans, 2 + image_cols + w));
        }
        let chip_style = |chosen| {
            if chosen {
                Style::new().fg(colors.bg).bg(colors.your_reaction)
            } else if msg.outgoing {
                Style::new().fg(colors.fg).bg(colors.own_reaction)
            } else {
                Style::new().fg(colors.fg).bg(colors.other_reaction)
            }
        };
        let count = chips.len();
        for (i, chips) in chips.into_iter().enumerate() {
            let w = chips_width(&chips);
            let mut spans = Vec::new();
            for (j, chip) in chips.into_iter().enumerate() {
                if j > 0 {
                    spans.push(Span::styled(" ".repeat(CHIP_GAP), style));
                }
                // On the bubble: its background shows around round ends.
                let chip = Span::styled(format!(" {} ", chip.label), chip_style(chip.chosen));
                spans.extend(super::pill(chip, style, colors));
            }
            if i + 1 == count
                && meta_at == MetaAt::Reactions
                && let Some(meta) = &meta
            {
                spans.push(Span::styled(" ".repeat(inner - w - meta_w), style));
                spans.push(Span::styled(meta.clone(), meta_style));
                out.push(row(spans, inner));
            } else {
                out.push(row(spans, w));
            }
        }
        if meta_at == MetaAt::Own
            && let Some(meta) = meta
        {
            out.push(row(
                vec![
                    Span::styled(" ".repeat(inner - meta_w), style),
                    Span::styled(meta, meta_style),
                ],
                inner,
            ));
        }
        // A bot's buttons come last, under the time, as in Telegram.
        match &msg.keyboard {
            Some(keyboard) if keyboard.reply => {
                let line = truncate(&reply_buttons_line(keyboard), inner);
                let w = line.width();
                out.push(row(vec![Span::styled(line, style.fg(faded))], w));
            }
            Some(keyboard) => {
                let look = |_, _: &_| (style.fg(faded), style);
                for buttons in &keyboard.rows {
                    out.push(row(button_row(buttons, inner, style, look), inner));
                }
            }
            None => {}
        }
        out
    }
}

/// A row of a bot's buttons, `[ like this ]`, sharing `width` columns
/// evenly, each one's words in the middle of its brackets. `look` gives the
/// button at each place in the row the style of its brackets and of its
/// words; `gap` goes between buttons.
pub(super) fn button_row(
    buttons: &[crate::buttons::Button],
    width: usize,
    gap: Style,
    look: impl Fn(usize, &crate::buttons::Button) -> (Style, Style),
) -> Vec<Span<'static>> {
    let count = buttons.len().max(1);
    let free = width.saturating_sub((count - 1) * CHIP_GAP);
    let (each, extra) = (free / count, free % count);
    let mut spans = Vec::new();
    for (i, b) in buttons.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" ".repeat(CHIP_GAP), gap));
        }
        let (brackets, words) = look(i, b);
        let cell = each + usize::from(i < extra);
        let label = truncate(&b.label, cell.saturating_sub(2));
        let pad = cell.saturating_sub(label.width() + 2);
        let (left, right) = (pad / 2, pad - pad / 2);
        spans.push(Span::styled(format!("[{}", " ".repeat(left)), brackets));
        spans.push(Span::styled(label, words));
        spans.push(Span::styled(format!("{}]", " ".repeat(right)), brackets));
    }
    spans
}

/// A bubble's background and the color of its time and send status.
fn bubble_colors(outgoing: bool, colors: &Colors) -> (Color, Color) {
    if outgoing {
        (colors.own_bubble, colors.own_meta)
    } else {
        (colors.other_bubble, colors.other_meta)
    }
}

/// Word-wraps text to `width` columns, keeping the message's own line breaks.
/// Each line comes with the byte offset where it starts in `text`, so link
/// ranges can be matched up after wrapping.
pub(super) fn wrap(text: &str, width: usize) -> Vec<(String, usize)> {
    let options = textwrap::Options::new(width)
        .break_words(true)
        .word_separator(textwrap::WordSeparator::Custom(words));
    let mut out = Vec::new();
    let mut line_start = 0;
    for line in text.split('\n') {
        if line.is_empty() {
            out.push((String::new(), line_start));
        } else {
            let mut cursor = 0;
            for piece in textwrap::wrap(line, &options) {
                // Pieces are slices of `line` in order, with only the spaces
                // wrapping dropped in between.
                let at = line[cursor..]
                    .find(piece.as_ref())
                    .map_or(cursor, |i| cursor + i);
                cursor = (at + piece.len()).min(line.len());
                out.push((piece.into_owned(), line_start + at));
            }
        }
        line_start += line.len() + 1;
    }
    out
}

/// A line's words, with the spaces after them: where it may break, as ICU4X's
/// dictionaries find it in Thai, Lao, Khmer and Burmese, written without
/// spaces. A script it has no words of breaks only where the line is full.
fn words(line: &str) -> Box<dyn Iterator<Item = textwrap::core::Word<'_>> + '_> {
    thread_local! {
        // textwrap's own uses ICU4X's LSTM model, which took 77 ms a frame
        // (3.7 s in a development build) for a chat of Khmer.
        static LINES: icu_segmenter::LineSegmenterBorrowed<'static> =
            icu_segmenter::LineSegmenter::new_dictionary(Default::default());
    }
    // As in textwrap's own: it breaks at hyphens itself, and can't at soft ones.
    let ends: Vec<usize> = LINES.with(|lines| {
        (lines.segment_str(line))
            .filter(|&end| 0 < end && end < line.len())
            .filter(|&end| !line[..end].ends_with(['-', '\u{AD}']))
            .collect()
    });
    let mut start = 0;
    Box::new(ends.into_iter().chain([line.len()]).map(move |end| {
        let word = textwrap::core::Word::from(&line[start..end]);
        start = end;
        word
    }))
}

/// What decides how each part of a bubble's text looks. Ranges are byte
/// ranges of the whole text.
struct Paint<'a> {
    /// Underlined.
    links: &'a [Range<usize>],
    /// Search matches, in `found`.
    matches: &'a [Range<usize>],
    /// The words `S` found, and how much of `found` they have, from 1 down
    /// to 0.
    fading: &'a [Range<usize>],
    lit: f32,
    /// The formatting the sender picked.
    styles: &'a [Styled],
    /// Spoilers are shown, not blotted out.
    revealed: bool,
    /// The bubble's text.
    style: Style,
    /// Laid over a search match.
    found: Style,
    /// Code.
    code: Color,
    /// Mentions of people.
    mention: Color,
    /// What's quieter than the text on the bubble: quotes, hidden spoilers.
    faded: Color,
}

impl Paint<'_> {
    /// `style` with the sender's formatting.
    fn format(&self, style: Style, format: Format) -> Style {
        let mut style = style;
        if format.bold {
            style = style.bold();
        }
        if format.italic || format.quote {
            style = style.italic();
        }
        if format.underline {
            style = style.underlined();
        }
        if format.strike {
            style = style.crossed_out();
        }
        if format.code {
            style = style.fg(self.code);
        }
        let hidden = format.spoiler && !self.revealed;
        if format.quote || hidden {
            style = style.fg(self.faded);
        }
        // In a quote too, but a hidden spoiler gives nothing away.
        if format.mention && !hidden {
            style = style.fg(self.mention);
        }
        style
    }
}

/// The words found in `msg`'s text that no hidden spoiler has any part of:
/// lit, or gone to, the others would tell what it hides.
fn in_sight(msg: &Msg, mut found: Vec<Range<usize>>) -> Vec<Range<usize>> {
    if !msg.revealed {
        found.retain(|f| {
            let over = overlapping(&msg.styles, f.start, f.end, |s| &s.range);
            !over.iter().any(|s| s.format.spoiler)
        });
    }
    found
}

/// Where in `msg`'s text the first match of `/` in plain sight is.
pub fn match_in_sight(msg: &Msg, query: &str) -> Option<usize> {
    let found = in_sight(msg, search::find(&msg.text, query));
    Some(found.first()?.start)
}

/// Where in `msg`'s text the main one of `words` in plain sight is.
pub fn main_in_sight(msg: &Msg, words: &str) -> Option<usize> {
    let found = global_search::matches_after(&msg.text, msg.label, words);
    let found = in_sight(msg, found);
    Some(global_search::main_match(&msg.text, &found)?.start)
}

/// Splits one wrapped line, which starts at byte `start` of the text, into
/// spans painted as `paint` says.
fn line_spans(line: &str, start: usize, paint: &Paint) -> Vec<Span<'static>> {
    let end = start + line.len();
    // Only the ranges on this line: a message can have thousands, and each
    // of its lines is drawn on every frame.
    let links = overlapping(paint.links, start, end, |r| r);
    let matches = overlapping(paint.matches, start, end, |r| r);
    let fading = overlapping(paint.fading, start, end, |r| r);
    let styles = overlapping(paint.styles, start, end, |s| &s.range);
    // Every offset in the line where the style can change.
    let mut cuts = vec![0, line.len()];
    let edges = links
        .iter()
        .chain(matches)
        .chain(fading)
        .chain(styles.iter().map(|s| &s.range));
    for range in edges {
        for at in [range.start, range.end] {
            if at > start && at < end {
                cuts.push(at - start);
            }
        }
    }
    cuts.sort_unstable();
    cuts.dedup();
    let inside = |ranges: &[Range<usize>], at: usize| ranges.iter().any(|r| r.contains(&at));
    let mut spans: Vec<Span<'static>> = cuts
        .windows(2)
        .map(|w| {
            let at = start + w[0];
            let mut text = term::spaced(&line[w[0]..w[1]]).into_owned();
            let mut s = paint.style;
            if let Some(styled) = styles.iter().find(|s| s.range.contains(&at)) {
                s = paint.format(s, styled.format);
                // As wide as the words it hides, so revealing them moves nothing.
                if styled.format.spoiler && !paint.revealed {
                    text = SPOILER.repeat(text.width());
                }
            }
            if inside(links, at) {
                s = s.underlined();
            }
            let lit = match inside(matches, at) {
                true => 1.0,
                false if inside(fading, at) => paint.lit,
                false => 0.0,
            };
            if lit > 0.0 {
                let fade = |from: Option<Color>, to: Option<Color>| match (from, to) {
                    (Some(from), Some(to)) => Some(super::motion::blend(from, to, lit)),
                    _ => to.or(from),
                };
                s.fg = fade(s.fg, paint.found.fg);
                s.bg = fade(s.bg, paint.found.bg);
            }
            Span::styled(text, s)
        })
        .collect();
    if spans.is_empty() {
        spans.push(Span::styled(String::new(), paint.style));
    }
    spans
}

/// The items whose ranges overlap `start..end`, out of items in order whose
/// ranges don't overlap each other (links, search matches and formatting).
fn overlapping<T>(
    items: &[T],
    start: usize,
    end: usize,
    range: impl Fn(&T) -> &Range<usize>,
) -> &[T] {
    let first = items.partition_point(|i| range(i).end <= start);
    let count = items[first..].partition_point(|i| range(i).start < end);
    &items[first..first + count]
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui_image::picker::Picker;

    #[cfg(unix)]
    #[test]
    fn a_video_message_scrolled_partly_off_the_top_plays_on_behind_its_still() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (_, mut msg) = crate::messages::tests::page([1]).remove(0);
        let photo = Preview {
            file_id: 51,
            width: 240,
            height: 240,
            thumbnail: None,
            look: Look::Photo,
        };
        msg.preview = Some(photo.clone());
        msg.video = Some(crate::video::Note {
            file_id: 50,
            size: 1000,
            duration: 5,
            length: 240,
        });
        let colors = Colors::default();
        // A pepper-play that quits at once still makes a player that started.
        let play = Some(std::path::PathBuf::from("/bin/sh"));
        let mut inline = crate::video::Inline::of(1, 1, &msg, tx, false, play, &colors);
        let player = inline.as_mut().unwrap();
        player.downloaded("/nowhere/note.mp4".into()).unwrap();
        assert!(player.started());
        player.area = Some(Rect::new(1, 0, 10, 5));
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ratatui_image::picker::ProtocolType::Kitty);
        let mut images = Images::new(picker, tokio::sync::mpsc::unbounded_channel().0);
        let slot = PhotoSlot {
            line: 0,
            x: 1,
            cols: 10,
            rows: 5,
            photo,
            id: 1,
            round: true,
            stand_in: None,
        };
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        terminal
            .draw(|f| {
                let slots = [slot];
                draw_photos(
                    f,
                    f.area(),
                    &slots,
                    2,
                    &mut images,
                    &mut inline,
                    false,
                    &colors,
                );
            })
            .unwrap();
        let player = inline.as_ref().unwrap();
        assert!(player.seen, "its top two rows are gone, not all of it");
        assert!(player.area.is_none(), "nothing for Pepper's box to cover");
    }

    use super::*;
    use crate::images::Key;
    use crate::messages::Editable;
    use crate::settings::Settings;

    /// Halfblocks need no terminal query, and their cells are easy to assert on.
    fn images() -> Images {
        Images::new(
            Picker::halfblocks(),
            tokio::sync::mpsc::unbounded_channel().0,
        )
    }

    fn msg(outgoing: bool, date: i32, text: &str) -> Msg {
        Msg {
            sender: Sender::User(if outgoing { 1 } else { 2 }),
            outgoing,
            date,
            text: text.into(),
            source_text: text.into(),
            quotable: None,
            preview: None,
            file: None,
            photo: None,
            links: Vec::new(),
            link_ranges: Vec::new(),
            styles: Vec::new(),
            revealed: false,
            forwarded: None,
            poll: None,
            card: None,
            state: SendState::Sent,
            reply_to: None,
            editable: Editable::Text,
            formatted: false,
            edited: false,
            album: 0,
            reactions: Vec::new(),
            can_list_reactions: false,
            comments: None,
            channel_post: false,
            keyboard: None,
            via_bot: 0,
            game: None,
            pinned: false,
            destruct: None,
            hidden: None,
            saveable: true,
            voice: None,
            video: None,
            video_sticker: None,
            service: None,
            mention: false,
            unread_reactions: false,
            unplayed: false,
            voice_or_video_note: false,
            image_file: None,
            label: 0,
        }
    }

    /// Renders a chat into a 60x24 buffer and returns its rows as strings.
    fn render(open: &mut OpenChat, focused: bool) -> Vec<String> {
        render_with(open, focused, &mut images())
    }

    fn render_with(open: &mut OpenChat, focused: bool, images: &mut Images) -> Vec<String> {
        let buf = render_buffer(open, focused, images);
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    fn render_buffer(
        open: &mut OpenChat,
        focused: bool,
        images: &mut Images,
    ) -> ratatui::buffer::Buffer {
        render_in(open, &Chats::default(), focused, images)
    }

    fn render_in(
        open: &mut OpenChat,
        chats: &Chats,
        focused: bool,
        images: &mut Images,
    ) -> ratatui::buffer::Buffer {
        render_playing(open, chats, focused, images, None)
    }

    fn render_playing(
        open: &mut OpenChat,
        chats: &Chats,
        focused: bool,
        images: &mut Images,
        playing: Option<Playback>,
    ) -> ratatui::buffer::Buffer {
        render_colored(open, chats, focused, images, playing, &Colors::default())
    }

    fn render_colored(
        open: &mut OpenChat,
        chats: &Chats,
        focused: bool,
        images: &mut Images,
        playing: Option<Playback>,
        colors: &Colors,
    ) -> ratatui::buffer::Buffer {
        let users = HashMap::new();
        let names = Names {
            users: &users,
            chats,
        };
        let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
        terminal
            .draw(|f| {
                draw(
                    f,
                    f.area(),
                    open,
                    None,
                    &names,
                    images,
                    focused,
                    false,
                    colors,
                    Settings::default().block_gaps,
                    playing,
                    &[],
                    &mut None,
                    &mut Default::default(),
                    None,
                )
            })
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn sample() -> OpenChat {
        let mut open = OpenChat::new(42);
        let day1 = 1_790_000_000;
        let day2 = day1 + 86_400;
        open.messages.insert(1, msg(false, day1, "hi there"));
        open.messages
            .insert(2, msg(true, day1 + 60, "hello from me"));
        open.messages.insert(
            3,
            msg(
                false,
                day2,
                "a much longer message that has to wrap onto more than one line inside its bubble",
            ),
        );
        open.messages.insert(4, msg(true, day2 + 60, "ok"));
        open
    }

    #[test]
    fn unread_messages_start_under_a_line_that_says_so() {
        let mut open = sample();
        let line = |rows: &[String]| rows.iter().position(|r| r.contains("Unread messages"));
        assert_eq!(line(&render(&mut open, true)), None);

        // The first unread one starts a day: the date, then the line.
        open.unread_line = Some(1);
        let rows = render(&mut open, true);
        let at = line(&rows).unwrap();
        assert!(rows[at - 1].contains("2026"), "{rows:#?}");
        // A gap, then whom it's from, named again.
        assert!(rows[at + 2].contains("Unknown"), "{rows:#?}");
        assert!(rows[at + 3].contains("a much longer"), "{rows:#?}");
        assert!(rows[at].contains("─── Unread messages ───"), "{rows:#?}");
        // On a background no sender's row has, across the pane.
        let buf = render_buffer(&mut open, true, &mut images());
        let colors = Colors::default();
        for x in [2, 30, 57] {
            assert_eq!(buf[(x, at as u16)].bg, colors.selection);
        }

        // Within a day, a blank row above it, and none over your own.
        open.messages
            .insert(5, msg(false, 1_790_086_520, "and one more"));
        open.unread_line = Some(4);
        let rows = render(&mut open, true);
        let at = line(&rows).unwrap();
        assert!(
            rows[at - 1].trim_matches(['│', ' ']).is_empty(),
            "{rows:#?}"
        );
        assert!(rows[at + 2].contains("Unknown"), "{rows:#?}");
        assert!(rows[at + 3].contains("and one more"), "{rows:#?}");
        open.messages.remove(&5);
        open.unread_line = Some(3);
        assert_eq!(line(&render(&mut open, true)), None, "only yours after it");
    }

    #[test]
    fn own_messages_sit_on_the_right_and_others_on_the_left() {
        let rows = render(&mut sample(), false);
        let row = |needle: &str| rows.iter().find(|r| r.contains(needle)).unwrap().clone();

        // Inner columns: border (1) + gutter (1) on each side.
        let mine = row("hello from me");
        let theirs = row("hi there");
        // Border, gutter, padding, then text.
        assert_eq!(
            theirs.chars().position(|c| c == 'h'),
            Some(3),
            "incoming bubble starts at the left edge"
        );
        let mine: Vec<char> = mine.chars().collect();
        let end = mine.len() - 2; // before gutter + border
        assert_eq!(mine[end - 1], ' ', "own bubble has right padding");
        assert!(mine[end - 2].is_ascii_digit(), "time is flush right");
    }

    #[test]
    fn the_time_keeps_its_distance_from_the_text() {
        let rows = render(&mut sample(), false);
        let row = rows.iter().find(|r| r.contains("hi there")).unwrap();
        let after = &row[row.find("hi there").unwrap() + "hi there".len()..];
        assert!(
            after.starts_with("   ") && after[3..].starts_with(char::is_numeric),
            "{row}"
        );
    }

    #[test]
    fn pending_messages_show_sending() {
        let mut open = sample();
        open.messages.insert(
            5,
            Msg {
                state: SendState::Pending,
                ..msg(true, 1_790_086_500, "on its way")
            },
        );
        let rows = render(&mut open, false);
        let at = |needle: &str| rows.iter().position(|r| r.contains(needle)).unwrap();

        assert!(rows[at("on its way")].contains("sending…"));
    }

    #[test]
    fn group_names_mark_own_messages_with_me() {
        let users = HashMap::from([(1, "Eric".to_string()), (2, "Chardy".to_string())]);
        let chats = Chats::default();
        let names = Names {
            users: &users,
            chats: &chats,
        };
        let font = FontSize {
            width: 10,
            height: 20,
        };
        let colors = Colors::default();
        let (lines, _, _) = layout(&sample(), &names, true, true, 58, font, &colors);
        let text: Vec<String> = lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert!(text.iter().any(|l| l.contains("Eric (me)")));
        assert!(
            text.iter()
                .any(|l| l.contains("Chardy") && !l.contains("(me)"))
        );
    }

    #[test]
    fn names_show_once_per_run_and_not_in_channels() {
        let users = HashMap::from([(1, "Eric".to_string()), (2, "Chardy".to_string())]);
        let chats = Chats::default();
        let names = Names {
            users: &users,
            chats: &chats,
        };
        let font = FontSize {
            width: 10,
            height: 20,
        };
        let colors = Colors::default();
        let mut open = sample();
        // A second message from Chardy right after the first.
        open.messages
            .insert(0, msg(false, 1_790_000_000 - 60, "first"));
        let text = |show_names| -> Vec<String> {
            let (lines, _, _) = layout(&open, &names, show_names, true, 58, font, &colors);
            lines
                .iter()
                .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
                .collect()
        };
        let chat = text(true);
        let count = |name: &str| chat.iter().filter(|l| l.contains(name)).count();
        // Chardy: "first" + "hi there", then after a day break. Eric: two runs.
        assert_eq!(count("Chardy"), 2, "once per run of messages");
        assert_eq!(count("Eric (me)"), 2);

        let channel = text(false);
        assert!(
            !channel
                .iter()
                .any(|l| l.contains("Chardy") || l.contains("Eric"))
        );
    }

    #[test]
    fn your_messages_get_one_tick_when_sent_and_two_once_read() {
        let mut open = OpenChat::new(1);
        open.messages.insert(1, msg(true, 1_790_000_000, "seen it"));
        open.messages.insert(2, msg(false, 1_790_000_060, "answer"));
        open.messages.insert(3, msg(true, 1_790_000_120, "not yet"));
        let render = |chats: &Chats, open: &mut OpenChat| -> Vec<String> {
            let buf = render_in(open, chats, false, &mut images());
            (0..buf.area.height)
                .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
                .collect()
        };
        let row =
            |rows: &[String], text: &str| rows.iter().find(|r| r.contains(text)).cloned().unwrap();

        let mut chats = Chats::default();
        chats.add_local(1, "Chardy", None).read_outbox = 2;
        let rows = render(&chats, &mut open);
        assert!(row(&rows, "seen it").contains(" ✓✓"), "{rows:#?}");
        let unread = row(&rows, "not yet");
        assert!(unread.contains(" ✓") && !unread.contains("✓✓"), "{unread}");
        assert!(!row(&rows, "answer").contains('✓'), "not on theirs");

        chats.add_local(1, "News", None).is_channel = true;
        assert!(!render(&chats, &mut open).iter().any(|r| r.contains('✓')));
        let mut saved = Chats::default();
        saved.add_local(1, "Saved Messages", None);
        saved.set_my_id(1);
        assert!(!render(&saved, &mut open).iter().any(|r| r.contains('✓')));
    }

    #[test]
    fn a_secret_chats_title_has_a_lock_its_timer_and_whether_it_can_be_written_in() {
        use crate::chats::Peer;
        use crate::secret::Secret;
        let mut chats = Chats::default();
        let chat = chats.add_local(42, "Chardy", None);
        (chat.is_private, chat.secret_id, chat.peer) = (true, Some(7), Some(Peer::User(2)));
        let secret = |state| Secret {
            user_id: 2,
            state,
            outbound: true,
            key_hash: Vec::new(),
        };
        chats.set_secret(7, secret(SecretState::Pending));
        chats.set_auto_delete(42, 30);
        // An emoji's second cell is blank in the test buffer.
        let title = |chats: &Chats| -> String {
            let buf = render_in(&mut sample(), chats, false, &mut images());
            let row: String = (0..buf.area.width).map(|x| buf[(x, 0)].symbol()).collect();
            row.replace("🔒 ", "🔒").replace("🔥 ", "🔥")
        };
        let pending = title(&chats);
        assert!(pending.contains("🔒 Chardy"), "{pending}");
        assert!(pending.contains("🔥 30s"), "{pending}");
        assert!(
            pending.contains("waiting for Chardy to come online"),
            "{pending}"
        );
        chats.set_secret(7, secret(SecretState::Ready));
        assert!(!title(&chats).contains("waiting"));
        chats.set_secret(7, secret(SecretState::Closed));
        assert!(title(&chats).contains("· ended"));
        // Without a timer, nothing says so.
        chats.set_auto_delete(42, 0);
        assert!(!title(&chats).contains('🔥'));

        chats.set_secret(7, secret(SecretState::Pending));
        crate::lang::set(crate::lang::Lang::Ru);
        let pending = title(&chats);
        assert!(
            pending.contains("ждём, когда Chardy появится в сети"),
            "{pending}"
        );
        crate::lang::set(crate::lang::Lang::Vi);
        let pending = title(&chats);
        assert!(pending.contains("đang chờ Chardy trực tuyến"), "{pending}");
        crate::lang::set(crate::lang::Lang::En);
    }

    #[test]
    fn messages_that_self_destruct_show_how_long_they_last_by_the_time() {
        use crate::secret::Destruct;
        let mut open = OpenChat::new(42);
        let timer = Destruct {
            after: 30,
            on_open: false,
            ends: None,
        };
        open.messages.insert(
            1,
            Msg {
                destruct: Some(timer),
                ..msg(false, 1_790_000_000, "gone soon")
            },
        );
        let rows = render(&mut open, false);
        let row = rows.iter().find(|r| r.contains("gone soon")).unwrap();
        // An emoji's second cell is blank in the test buffer.
        assert!(row.contains("🔥  30s"), "{row}");
    }

    #[test]
    fn the_title_says_when_the_other_person_is_typing() {
        let mut chats = Chats::default();
        chats.add_local(42, "Chardy", None).is_private = true;
        let typing = tdlib_rs::enums::ChatAction::Typing;
        let chardy =
            tdlib_rs::enums::MessageSender::User(tdlib_rs::types::MessageSenderUser { user_id: 2 });
        chats.set_action(42, None, &chardy, &typing);
        let buf = render_in(&mut sample(), &chats, false, &mut images());
        let title: String = (0..buf.area.width).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(title.contains(" Chardy · typing… "), "{title}");
    }

    #[test]
    fn messages_in_a_row_from_one_sender_form_one_even_block() {
        let mut open = OpenChat::new(42);
        let day = 1_790_000_000;
        open.messages.insert(1, msg(false, day, "short"));
        open.messages
            .insert(2, msg(false, day + 60, "a somewhat longer message"));
        open.messages
            .insert(3, msg(true, day + 120, "a longer one of mine"));
        open.messages.insert(4, msg(true, day + 180, "ok"));
        let colors = Colors::default();
        let buf = render_buffer(&mut open, false, &mut images());
        let row = |needle: &str| {
            (0..buf.area.height)
                .find(|&y| {
                    let text: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
                    text.contains(needle)
                })
                .unwrap()
        };
        // Columns painted with a bubble's background on row `y`.
        let painted = |y: u16, bg: Color| -> Vec<u16> {
            (0..buf.area.width)
                .filter(|&x| buf[(x, y)].bg == bg)
                .collect()
        };

        let (short, longer) = (row("short"), row("somewhat"));
        assert_eq!(longer, short + 2, "a row between them");
        let bubble = painted(longer, colors.other_bubble);
        assert_eq!(
            painted(short, colors.other_bubble),
            bubble,
            "as wide as the widest"
        );
        assert_eq!(
            painted(short + 1, colors.other_bubble),
            bubble,
            "the row between keeps the background"
        );

        let (mine, ok) = (row("one of mine"), row("ok "));
        assert!(
            painted(longer + 1, colors.other_bubble).is_empty(),
            "a blank gap between blocks"
        );
        assert_eq!(ok, mine + 2);
        let bubble = painted(ok, colors.own_bubble);
        assert_eq!(painted(mine, colors.own_bubble), bubble);
        assert_eq!(painted(mine + 1, colors.own_bubble), bubble);
    }

    #[test]
    fn the_gap_inside_a_block_can_be_turned_off() {
        let users = HashMap::new();
        let chats = Chats::default();
        let names = Names {
            users: &users,
            chats: &chats,
        };
        let font = FontSize {
            width: 10,
            height: 20,
        };
        let colors = Colors::default();
        let mut open = OpenChat::new(42);
        open.messages.insert(1, msg(false, 1_790_000_000, "one"));
        open.messages.insert(2, msg(false, 1_790_000_060, "two"));
        let rows = |gaps| layout(&open, &names, true, gaps, 58, font, &colors).0.len();
        assert_eq!(rows(true), rows(false) + 1);
    }

    #[test]
    fn an_album_is_one_bubble_with_the_caption_and_time_under_the_last_photo() {
        let users = HashMap::new();
        let chats = Chats::default();
        let names = Names {
            users: &users,
            chats: &chats,
        };
        let font = FontSize {
            width: 10,
            height: 20,
        };
        let colors = Colors::default();
        let photo = |file_id, caption: &str| Msg {
            preview: Some(Preview {
                file_id,
                width: 800,
                height: 600,
                thumbnail: None,
                look: Look::Photo,
            }),
            album: 5,
            ..msg(true, 1_790_000_000, caption)
        };
        let mut open = OpenChat::new(42);
        open.messages.insert(1, photo(7, "Sunrise at the top"));
        open.messages.insert(2, photo(8, ""));
        open.messages.insert(3, photo(9, ""));
        open.messages
            .insert(4, msg(true, 1_790_000_000, "and a text after"));
        let (lines, placed, photos) = layout(&open, &names, true, true, 58, font, &colors);
        let text: Vec<String> = lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        let time = Local
            .timestamp_opt(1_790_000_000, 0)
            .unwrap()
            .format("%H:%M")
            .to_string();

        assert_eq!(photos.len(), 3);
        let caption = text.iter().position(|l| l.contains("Sunrise")).unwrap();
        let last = &photos[2];
        assert_eq!(
            caption,
            last.line + usize::from(last.rows),
            "right under the last photo"
        );
        assert!(
            placed[2].start <= caption && caption < placed[2].end,
            "drawn with the last photo"
        );
        assert_eq!(
            placed[0].end,
            photos[0].line + usize::from(photos[0].rows),
            "nothing under the first"
        );
        assert!(
            text[caption].contains(&time),
            "the time once, after the caption"
        );
        assert_eq!(
            text.iter().filter(|l| l.contains(&time)).count(),
            2,
            "and once for the text after"
        );
    }

    #[test]
    fn an_image_sent_as_a_file_is_named_under_its_picture() {
        let users = HashMap::new();
        let chats = Chats::default();
        let names = Names {
            users: &users,
            chats: &chats,
        };
        let font = FontSize {
            width: 10,
            height: 20,
        };
        let colors = Colors::default();
        let file = |name: &str, caption: &str| Msg {
            preview: Some(Preview {
                file_id: 7,
                width: 320,
                height: 240,
                thumbnail: None,
                look: Look::Photo,
            }),
            image_file: Some(ImageFile {
                name: name.into(),
                size: 3_355_443,
            }),
            ..msg(false, 1_790_000_000, caption)
        };
        let mut open = OpenChat::new(42);
        open.messages.insert(1, file("IMG_2041.PNG", ""));
        open.messages
            .insert(2, file("IMG_2042.PNG", "the original"));
        open.messages
            .insert(3, file(&format!("{}.png", "a".repeat(80)), ""));
        let (lines, _, photos) = layout(&open, &names, true, true, 58, font, &colors);
        let text: Vec<String> = lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        let time = Local
            .timestamp_opt(1_790_000_000, 0)
            .unwrap()
            .format("%H:%M")
            .to_string();
        let under = |i: usize| &text[photos[i].line + usize::from(photos[i].rows)];

        assert_eq!(photos.len(), 3, "each its own bubble, with its picture");
        assert!(
            under(0).contains("📎 IMG_2041.PNG · 3.2 MB") && under(0).contains(&time),
            "named, with the time beside: {}",
            under(0)
        );
        assert!(under(1).contains("📎 IMG_2042.PNG · 3.2 MB"));
        assert!(!under(1).contains(&time), "the time goes after the caption");
        let caption = &text[photos[1].line + usize::from(photos[1].rows) + 1];
        assert!(caption.contains("the original") && caption.contains(&time));
        assert!(
            under(2).contains("aaa….png · 3.2 MB"),
            "a long name keeps its extension: {}",
            under(2)
        );
    }

    #[test]
    fn cut_file_names_keep_their_extension() {
        assert_eq!(cut_keeping_extension("holiday.png", 20), "holiday.png");
        assert_eq!(cut_keeping_extension("holiday.png", 8), "hol….png");
        assert_eq!(cut_keeping_extension("README", 4), "REA…");
        assert_eq!(cut_keeping_extension(".bashrc", 4), ".ba…");
        assert_eq!(cut_keeping_extension("a.verylong", 5), "a.ve…");
    }

    #[test]
    fn sixel_photos_wait_while_a_popup_is_over_them() {
        use ratatui_image::picker::ProtocolType;
        let mut open = sample();
        let photo = Preview {
            file_id: 7,
            width: 800,
            height: 600,
            thumbnail: None,
            look: Look::Photo,
        };
        open.messages.insert(
            5,
            Msg {
                preview: Some(photo.clone()),
                ..msg(true, 1_790_086_500, "look")
            },
        );
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ProtocolType::Sixel);
        let mut images = Images::new(picker, tokio::sync::mpsc::unbounded_channel().0);
        let (cols, rows) = photo_cells(&photo, 56, images.font_size());
        let key = Key {
            file_id: 7,
            cols,
            rows,
            thumbnail: false,
            avatar: false,
            round: false,
        };
        let red = image::RgbImage::from_pixel(80, 60, image::Rgb([255, 0, 0]));
        images.insert_ready(key, red.into());
        let mut painted = |covered| {
            let users = HashMap::new();
            let chats = Chats::default();
            let names = Names {
                users: &users,
                chats: &chats,
            };
            let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
            terminal
                .draw(|f| {
                    let colors = Colors::default();
                    draw(
                        f,
                        f.area(),
                        &mut open,
                        None,
                        &names,
                        &mut images,
                        false,
                        covered,
                        &colors,
                        true,
                        None,
                        &[],
                        &mut None,
                        &mut Default::default(),
                        None,
                    )
                })
                .unwrap();
            let buf = terminal.backend().buffer().clone();
            buf.content().iter().any(|c| c.symbol().contains('\x1b'))
        };
        assert!(painted(false), "drawn as usual");
        assert!(!painted(true), "held back under a popup");
    }

    #[test]
    fn photos_show_a_placeholder_then_the_image() {
        let mut open = sample();
        let photo = Preview {
            file_id: 7,
            width: 800,
            height: 600,
            thumbnail: None,
            look: Look::Photo,
        };
        open.messages.insert(
            5,
            Msg {
                preview: Some(photo.clone()),
                ..msg(true, 1_790_086_500, "look")
            },
        );
        let mut images = images();
        let rows = render_with(&mut open, false, &mut images);
        assert!(rows.iter().any(|r| r.contains("Loading…")));
        let caption = rows.iter().position(|r| r.contains("look")).unwrap();
        assert!(
            rows[caption - 1].contains("    "),
            "photo rows sit above the caption"
        );

        // 40 cols max, 800x600 at 10x20 px cells -> 40 x 15.
        let (cols, rows_) = photo_cells(&photo, 56, images.font_size());
        assert_eq!((cols, rows_), (40, 15));
        let red = image::RgbImage::from_pixel(80, 60, image::Rgb([255, 0, 0]));
        let key = Key {
            file_id: 7,
            cols,
            rows: rows_,
            thumbnail: false,
            avatar: false,
            round: false,
        };
        images.insert_ready(key, red.into());
        let buf = render_buffer(&mut open, false, &mut images);
        let red_cells = buf
            .content()
            .iter()
            .filter(|c| c.bg == Color::Rgb(255, 0, 0) || c.fg == Color::Rgb(255, 0, 0))
            .count();
        assert_eq!(red_cells, 40 * 15, "the whole 40x15 photo is drawn");
    }

    #[test]
    fn a_video_message_playing_big_reserves_twice_the_cells() {
        let mut open = OpenChat::new(42);
        open.messages.insert(
            1,
            Msg {
                preview: Some(Preview {
                    file_id: 7,
                    width: 240,
                    height: 240,
                    thumbnail: None,
                    look: Look::Photo,
                }),
                video: Some(crate::video::Note {
                    file_id: 7,
                    size: 1000,
                    duration: 10,
                    length: 240,
                }),
                ..msg(false, 1_790_000_000, "")
            },
        );
        let users = HashMap::new();
        let chats = Chats::default();
        let names = Names {
            users: &users,
            chats: &chats,
        };
        let font = images().font_size();
        let colors = Colors::default();
        let small = measure(
            &open, &names, true, false, 80, 1000, font, true, &colors, None, None,
        );
        let big = measure(
            &open,
            &names,
            true,
            false,
            80,
            1000,
            font,
            true,
            &colors,
            None,
            Some(1),
        );
        let (small, big) = (&small.photos[0], &big.photos[0]);
        assert_eq!(
            (big.cols, big.rows),
            (small.cols * 2, small.rows * 2),
            "twice each way"
        );
    }

    #[test]
    fn photos_cut_off_at_the_top_show_their_visible_rows() {
        let photo = Preview {
            file_id: 7,
            width: 800,
            height: 600,
            thumbnail: None,
            look: Look::Photo,
        };
        let mut open = OpenChat::new(42);
        open.messages.insert(
            1,
            Msg {
                preview: Some(photo.clone()),
                ..msg(false, 1_790_000_000, "")
            },
        );
        for i in 2..6 {
            open.messages
                .insert(i, msg(i % 2 == 0, 1_790_000_000 + i as i32, "text"));
        }
        let mut images = images();
        let (cols, rows) = photo_cells(&photo, 56, images.font_size());
        let red = image::RgbImage::from_pixel(80, 60, image::Rgb([255, 0, 0]));
        let key = Key {
            file_id: 7,
            cols,
            rows,
            thumbnail: false,
            avatar: false,
            round: false,
        };
        images.insert_ready(key, red.into());

        // Following the newest message pushes the top of the photo off screen.
        let buf = render_buffer(&mut open, false, &mut images);
        let red_rows = (0..buf.area.height)
            .filter(|&y| (0..buf.area.width).any(|x| buf[(x, y)].bg == Color::Rgb(255, 0, 0)))
            .count();
        assert!(
            red_rows > 0 && red_rows < usize::from(rows),
            "partly visible: {red_rows} rows"
        );
    }

    #[test]
    fn wrapped_lines_know_where_they_start() {
        let text = "one two three\n\nfour";
        let lines = wrap(text, 8);
        let starts: Vec<(&str, usize)> = lines.iter().map(|(l, s)| (l.as_str(), *s)).collect();
        assert_eq!(
            starts,
            [("one two", 0), ("three", 8), ("", 14), ("four", 15)]
        );
        for (line, start) in &lines {
            assert_eq!(&text[*start..*start + line.len()], line);
        }
    }

    #[test]
    fn thai_lao_khmer_and_burmese_wrap_between_the_words_they_write_without_spaces() {
        // Two words in each; the second is too wide to start on the first
        // line, so a line cut mid-word would take part of it.
        for (first, second) in [
            ("สวัสดี", "ครับ"),
            ("ຂອບໃຈ", "ຫຼາຍ"),
            ("អរគុណ", "ច្រើន"),
            ("ကျေးဇူးတင်", "ပါတယ်"),
        ] {
            let lines = wrap(&format!("{first}{second}"), first.width() + 1);
            assert_eq!(lines[0].0, first, "{first}{second}");
        }
    }

    #[test]
    fn a_script_with_no_words_known_or_no_font_is_cut_at_the_edge_losing_nothing() {
        // Tai Tham, New Tai Lue and Tai Viet are written without spaces too,
        // with no word list to break them by; then Balinese, a private-use
        // character no font has, one Unicode hasn't assigned yet, and
        // Chinese, Japanese and Tibetan, which break by rules of their own.
        for first in [
            '\u{1A20}', '\u{1980}', '\u{AA80}', '\u{1B13}', '\u{E000}', '\u{2FE0}', '\u{4E00}',
            '\u{3042}', '\u{0F40}',
        ] {
            let text: String = (0..20)
                .filter_map(|i| char::from_u32(first as u32 + i % 18))
                .collect();
            let lines = wrap(&text, 7);
            assert!(lines.len() >= 3, "{text:?} in {lines:?}");
            for (line, start) in &lines {
                assert!(line.width() <= 7, "{line:?} of {text:?}");
                assert_eq!(&text[*start..*start + line.len()], line);
            }
            let rejoined: String = lines.iter().map(|(line, _)| line.as_str()).collect();
            assert_eq!(rejoined, text);
        }
    }

    /// Plain text with these links, search matches (on yellow) and formatting.
    fn paint<'a>(
        links: &'a [Range<usize>],
        matches: &'a [Range<usize>],
        styles: &'a [Styled],
    ) -> Paint<'a> {
        Paint {
            links,
            matches,
            fading: &[],
            lit: 0.0,
            styles,
            revealed: false,
            style: Style::new(),
            found: Style::new().bg(Color::Yellow),
            code: Color::Green,
            mention: Color::Blue,
            faded: Color::Gray,
        }
    }

    #[test]
    fn mentions_have_a_color_of_their_own_but_not_in_a_hidden_spoiler() {
        let mention = Format {
            mention: true,
            ..Format::default()
        };
        let styles = [
            Styled {
                range: 3..9,
                format: mention,
            },
            Styled {
                range: 14..17,
                format: Format {
                    spoiler: true,
                    ..mention
                },
            },
        ];
        let spans = line_spans("hi @alice and Bob", 0, &paint(&[], &[], &styles));
        let fg = |part: &str| spans.iter().find(|s| s.content == part).map(|s| s.style.fg);
        assert_eq!(fg("@alice"), Some(Some(Color::Blue)));
        assert_eq!(fg("hi "), Some(None));
        assert_eq!(
            fg("⠿⠿⠿"),
            Some(Some(Color::Gray)),
            "nothing says it hides a name"
        );
    }

    #[test]
    fn links_are_underlined_even_across_a_wrap() {
        let text = "see https://example.com/a/long/path ok";
        let link = 4..text.find(" ok").unwrap();
        let mut underlined = String::new();
        for (line, start) in wrap(text, 20) {
            let links = std::slice::from_ref(&link);
            for span in line_spans(&line, start, &paint(links, &[], &[])) {
                if span
                    .style
                    .add_modifier
                    .contains(ratatui::style::Modifier::UNDERLINED)
                {
                    underlined.push_str(&span.content);
                }
            }
        }
        assert_eq!(underlined, "https://example.com/a/long/path");
    }

    #[test]
    fn a_link_preview_sits_under_the_text_with_the_links_real_host() {
        let mut open = OpenChat::new(42);
        let mut m = msg(false, 1_790_000_000, "look https://example.com/a");
        m.card = Some(Card {
            host: "example.com".into(),
            title: "Example Domain".into(),
            description: "word ".repeat(60),
            image: None,
        });
        open.messages.insert(1, m);
        let rows = render(&mut open, false);
        let at = |needle: &str| {
            rows.iter()
                .position(|r| r.contains(needle))
                .unwrap_or_else(|| panic!("{needle}: {rows:#?}"))
        };
        let (text, host, title) = (
            at("look https"),
            at("▎ example.com"),
            at("▎ Example Domain"),
        );
        assert!(text < host && host < title);
        let description = rows.iter().filter(|r| r.contains("▎ word")).count();
        assert_eq!(description, CARD_LINES, "a few lines of it");
        assert!(rows[title + CARD_LINES].contains('…'), "then it stops");
    }

    #[test]
    fn a_link_previews_picture_sits_left_of_its_text() {
        let mut open = OpenChat::new(42);
        let mut m = msg(false, 1_790_000_000, "look");
        let square = Preview {
            file_id: 9,
            width: 300,
            height: 300,
            thumbnail: None,
            look: Look::Photo,
        };
        m.card = Some(Card {
            host: "example.com".into(),
            title: "Example Domain".into(),
            description: "Short".into(),
            image: Some(square),
        });
        open.messages.insert(1, m);
        let users = HashMap::new();
        let chats = Chats::default();
        let names = Names {
            users: &users,
            chats: &chats,
        };
        let font = FontSize {
            width: 10,
            height: 20,
        };
        let colors = Colors::default();
        let (lines, _, photos) = layout(&open, &names, false, true, 58, font, &colors);
        let rows: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        let [slot] = photos.as_slice() else {
            panic!("one picture: {}", photos.len());
        };
        // Square, so twice as many columns as rows (cells are twice as tall).
        assert_eq!((slot.cols, slot.rows), (8, 4));
        assert_eq!(slot.x, 3, "after the bubble's padding and the bar");
        assert!(
            rows[slot.line].contains("▎          example.com"),
            "{rows:#?}"
        );
        assert!(rows[slot.line + 1].contains("Example Domain"));
        assert!(
            rows[slot.line + 3].trim_end().ends_with('▎'),
            "as tall as the picture"
        );

        let wide = Preview {
            width: 1200,
            height: 300,
            ..slot.photo.clone()
        };
        assert_eq!(
            thumbnail_cells(&wide, font),
            (15, 2),
            "a wide one is less tall"
        );
        let page = Preview {
            width: 1200,
            height: 630,
            ..slot.photo.clone()
        };
        assert_eq!(
            thumbnail_cells(&page, font),
            (15, 4),
            "a web page's picture"
        );
    }

    #[test]
    fn the_title_says_when_the_other_person_was_last_seen() {
        let now = Local
            .with_ymd_and_hms(2026, 10, 6, 15, 0, 0)
            .unwrap()
            .timestamp();
        let ago = |seconds: i64| (now - seconds) as i32;
        let seen = |presence| seen_label(Seen::Person(presence), now).0;
        assert_eq!(
            seen_label(Seen::Person(Presence::Online(ago(-60))), now),
            ("online".into(), true)
        );
        assert_eq!(
            seen(Presence::Online(ago(30))),
            "last seen just now",
            "online ran out"
        );
        assert_eq!(seen(Presence::Offline(ago(90))), "last seen a minute ago");
        assert_eq!(
            seen(Presence::Offline(ago(5 * 60))),
            "last seen 5 minutes ago"
        );
        assert_eq!(
            seen(Presence::Offline(ago(3 * 3600))),
            "last seen today at 12:00"
        );
        assert_eq!(
            seen(Presence::Offline(ago(20 * 3600))),
            "last seen yesterday at 19:00"
        );
        assert_eq!(seen(Presence::Offline(ago(10 * 86400))), "last seen 26 Sep");
        assert_eq!(
            seen(Presence::Offline(ago(400 * 86400))),
            "last seen 1 Sep 2025"
        );
        assert_eq!(seen(Presence::Recently), "last seen recently");
        assert_eq!(seen_label(Seen::Bot, now), ("bot".into(), false));
    }

    #[test]
    fn in_russian_dates_last_seen_and_edits_read_in_russian() {
        crate::lang::set(crate::lang::Lang::Ru);
        let now = Local
            .with_ymd_and_hms(2026, 10, 6, 15, 0, 0)
            .unwrap()
            .timestamp();
        let ago = |seconds: i64| (now - seconds) as i32;
        let seen = |presence| seen_label(Seen::Person(presence), now).0;
        assert_eq!(
            seen_label(Seen::Person(Presence::Online(ago(-60))), now),
            ("в сети".into(), true)
        );
        assert_eq!(
            seen(Presence::Offline(ago(2 * 60))),
            "был(а) 2 минуты назад"
        );
        assert_eq!(seen(Presence::Offline(ago(5 * 60))), "был(а) 5 минут назад");
        assert_eq!(
            seen(Presence::Offline(ago(3 * 3600))),
            "был(а) сегодня в 12:00"
        );
        assert_eq!(
            seen(Presence::Offline(ago(10 * 86400))),
            "был(а) 26 сентября"
        );

        let mut open = sample();
        open.set_edited(2);
        open.unread_line = Some(1);
        let rows = render(&mut open, true);
        // 21 September 2026 was a Monday; far east of Greenwich, already the 22nd.
        let day = Local.timestamp_opt(1_790_000_000, 0).unwrap();
        let date = match day.day() {
            21 => " пн, 21 сентября 2026 ",
            _ => " вт, 22 сентября 2026 ",
        };
        assert!(rows.iter().any(|r| r.contains(date)), "{rows:#?}");
        let row = |needle: &str| rows.iter().find(|r| r.contains(needle)).unwrap();
        assert!(row("hello from me").contains("изменено "), "{rows:#?}");
        assert!(row("─ Непрочитанные сообщения ─").contains('─'));
        assert!(row("Неизвестный").contains('│'), "a sender's name");
        crate::lang::set(crate::lang::Lang::En);
    }

    #[test]
    fn in_vietnamese_dates_last_seen_and_edits_read_in_vietnamese() {
        crate::lang::set(crate::lang::Lang::Vi);
        let now = Local
            .with_ymd_and_hms(2026, 10, 6, 15, 0, 0)
            .unwrap()
            .timestamp();
        let ago = |seconds: i64| (now - seconds) as i32;
        let seen = |presence| seen_label(Seen::Person(presence), now).0;
        assert_eq!(
            seen_label(Seen::Person(Presence::Online(ago(-60))), now),
            ("trực tuyến".into(), true)
        );
        assert_eq!(
            seen(Presence::Offline(ago(5 * 60))),
            "truy cập 5 phút trước"
        );
        assert_eq!(
            seen(Presence::Offline(ago(3 * 3600))),
            "truy cập lúc 12:00 hôm nay"
        );
        assert_eq!(
            seen(Presence::Offline(ago(10 * 86400))),
            "truy cập ngày 26 tháng 9"
        );
        assert_eq!(
            seen(Presence::Offline(ago(400 * 86400))),
            "truy cập ngày 1 tháng 9, 2025"
        );

        let mut open = sample();
        open.set_edited(2);
        open.unread_line = Some(1);
        let rows = render(&mut open, true);
        let day = Local.timestamp_opt(1_790_000_000, 0).unwrap();
        let date = match day.day() {
            21 => " T2, 21 tháng 9, 2026 ",
            _ => " T3, 22 tháng 9, 2026 ",
        };
        assert!(rows.iter().any(|r| r.contains(date)), "{rows:#?}");
        let row = |needle: &str| rows.iter().find(|r| r.contains(needle)).unwrap();
        assert!(row("hello from me").contains("đã chỉnh sửa "), "{rows:#?}");
        assert!(row("─ Tin nhắn chưa đọc ─").contains('─'));
        assert!(row("Không rõ").contains('│'), "a sender's name");
        crate::lang::set(crate::lang::Lang::En);
    }

    #[test]
    fn the_pinned_bar_counts_its_messages_in_the_language_set() {
        let newest = crate::pins::Pinned {
            id: 1,
            sender: Sender::User(1),
            outgoing: false,
            date: 0,
            snippet: "see you".into(),
        };
        let bar = |count| -> String {
            let line = pinned_bar(&newest, count, 60, &Colors::default());
            line.spans.iter().map(|s| s.content.as_ref()).collect()
        };
        assert!(bar(1).starts_with(" 📌 Pinned see you"), "{}", bar(1));
        assert!(bar(3).starts_with(" 📌 3 pinned see you"), "{}", bar(3));
        crate::lang::set(crate::lang::Lang::Ru);
        assert!(bar(21).starts_with(" 📌 Закреплено: 21 see"), "{}", bar(21));
        crate::lang::set(crate::lang::Lang::Vi);
        assert!(bar(1).starts_with(" 📌 Tin nhắn đã ghim see"), "{}", bar(1));
        assert!(
            bar(3).starts_with(" 📌 3 tin nhắn đã ghim see"),
            "{}",
            bar(3)
        );
        crate::lang::set(crate::lang::Lang::En);
    }

    #[test]
    fn formatting_shows_in_the_bubble_and_spoilers_only_once_revealed() {
        let mut open = OpenChat::new(42);
        let mut m = msg(false, 1_790_000_000, "bold code secret");
        let styled = |range, format| Styled { range, format };
        m.styles = vec![
            styled(
                0..4,
                Format {
                    bold: true,
                    ..Format::default()
                },
            ),
            styled(
                5..9,
                Format {
                    code: true,
                    ..Format::default()
                },
            ),
            styled(
                10..16,
                Format {
                    spoiler: true,
                    ..Format::default()
                },
            ),
        ];
        open.messages.insert(1, m);
        let rows = |buf: &ratatui::buffer::Buffer| -> Vec<String> {
            (0..buf.area.height)
                .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
                .collect()
        };
        let buf = render_buffer(&mut open, false, &mut images());
        assert!(
            rows(&buf).iter().any(|r| r.contains("bold code ⠿⠿⠿⠿⠿⠿")),
            "{:#?}",
            rows(&buf)
        );
        assert!(!rows(&buf).iter().any(|r| r.contains("secret")));
        let cell = |buf: &ratatui::buffer::Buffer, symbol: &str| {
            buf.content()
                .iter()
                .find(|c| c.symbol() == symbol)
                .cloned()
                .unwrap()
        };
        assert!(
            cell(&buf, "b")
                .modifier
                .contains(ratatui::style::Modifier::BOLD)
        );
        assert_eq!(cell(&buf, "c").fg, Colors::default().code);

        // What a search finds in it isn't lit until it's shown, nor is the
        // part of it in plain sight.
        let ask = search::parse("code secret").unwrap();
        open.search = Some(crate::search::MessageSearch::new("code secret".into(), ask));
        let lit = |buf: &ratatui::buffer::Buffer| {
            let found = Colors::default().search;
            buf.content().iter().filter(|c| c.bg == found).count()
        };
        assert_eq!(lit(&render_buffer(&mut open, false, &mut images())), 0);

        open.messages.get_mut(&1).unwrap().revealed = true;
        let buf = render_buffer(&mut open, false, &mut images());
        assert!(
            rows(&buf).iter().any(|r| r.contains("bold code secret")),
            "the same width, so nothing moves"
        );
        assert_eq!(lit(&buf), 11);
    }

    #[test]
    fn forwarded_messages_say_where_from_once_per_album() {
        let mut open = OpenChat::new(42);
        let mut m = msg(true, 1_790_000_000, "look at this");
        m.forwarded = Some(Origin::Hidden("Bob".into()));
        open.messages.insert(1, m);
        let mut post = msg(false, 1_790_000_100, "news");
        post.forwarded = Some(Origin::Chat {
            chat_id: 5,
            signature: "Ann".into(),
        });
        open.messages.insert(2, post);
        let rows = render(&mut open, false);
        assert!(
            rows.iter().any(|r| r.contains("Forwarded from Bob")),
            "{rows:#?}"
        );
        assert!(
            rows.iter()
                .any(|r| r.contains("Forwarded from Unknown (Ann)")),
            "a signed post from a chat that isn't loaded"
        );

        let mut album = OpenChat::new(42);
        for id in 1..=2 {
            let mut photo = msg(false, 1_790_000_000, "");
            photo.album = 9;
            photo.forwarded = Some(Origin::Hidden("Bob".into()));
            photo.preview = Some(Preview {
                file_id: id as i32,
                width: 100,
                height: 100,
                thumbnail: None,
                look: Look::Photo,
            });
            album.messages.insert(id, photo);
        }
        let rows = render(&mut album, false);
        let said = rows.iter().filter(|r| r.contains("Forwarded from")).count();
        assert_eq!(said, 1, "{rows:#?}");
    }

    #[test]
    fn a_flood_of_line_breaks_draws_only_what_is_on_screen() {
        let mut open = OpenChat::new(42);
        let text = format!("a{}b", "\n".repeat(4094));
        for id in 1..=200 {
            open.messages.insert(id, msg(false, 1_790_000_000, &text));
        }
        let started = std::time::Instant::now();
        let buf = render_buffer(&mut open, false, &mut images());
        let took = started.elapsed();
        let rows: Vec<String> = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        // A bubble taller than the pane shows from its top.
        assert!(
            rows.iter().any(|r| r.contains("│  a ")),
            "the newest message: {rows:#?}"
        );
        eprintln!("200 messages of 4095 rows: {took:?}");
        assert!(took < std::time::Duration::from_secs(5), "{took:?}");
    }

    #[test]
    fn a_chat_of_khmer_draws_a_frame_in_good_time() {
        let mut open = OpenChat::new(42);
        let sentence = "ព្រះរាជាណាចក្រកម្ពុជាជាប្រទេសមួយនៅអាស៊ីអាគ្នេយ៍ ";
        let text = sentence.repeat(12);
        for id in 1..=50 {
            open.messages.insert(id, msg(false, 1_790_000_000, &text));
        }
        let started = std::time::Instant::now();
        render_buffer(&mut open, false, &mut images());
        let took = started.elapsed();
        // ICU4X's LSTM model took 3.7 s here in a development build, and
        // English text of the same length 35 ms.
        eprintln!("a frame of 50 Khmer messages: {took:?}");
        assert!(took < std::time::Duration::from_secs(1), "{took:?}");
    }

    #[test]
    fn a_khmer_bubble_lays_out_the_columns_its_letters_are_drawn_in() {
        let mut open = OpenChat::new(42);
        let text = "ក្នុង ប្រព័ន្ធ កិច្ចការ";
        // The widest line, with the time beside the last.
        open.messages
            .insert(1, msg(false, 1_790_000_000, &format!("{text}\nok")));
        let buf = render_buffer(&mut open, false, &mut images());
        // One column each to ratatui, two to terminals, which drew the
        // letter after each over its second and Ghostty then erased it.
        let mut wide = Vec::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width - 1 {
                let (cell, next) = (&buf[(x, y)], &buf[(x + 1, y)]);
                if ["ក្នុ", "ន្ធ", "ច្ច"].contains(&cell.symbol()) {
                    assert_eq!(next.symbol(), "\u{a0}", "after {}", cell.symbol());
                    assert_eq!(next.bg, cell.bg, "in the bubble");
                    wide.push(cell.symbol().to_string());
                }
            }
        }
        assert_eq!(wide, ["ក្នុ", "ន្ធ", "ច្ច"]);
        let read = |y| {
            let mut row = String::new();
            let mut x = 0;
            while x < buf.area.width {
                let symbol = buf[(x, y)].symbol();
                row.push_str(symbol);
                x += u16::try_from(symbol.width().max(1)).unwrap();
            }
            row.replace('\u{a0}', "")
        };
        assert!(
            (0..buf.area.height).any(|y| read(y).contains(text)),
            "all of it"
        );
    }

    #[test]
    fn thousands_of_links_in_one_message_are_drawn_quickly() {
        let text = "ab".repeat(2048);
        let links: Vec<_> = (0..2048).map(|i| 2 * i..2 * i + 1).collect();
        let started = std::time::Instant::now();
        let mut underlined = 0;
        for (line, start) in wrap(&text, 71) {
            for span in line_spans(&line, start, &paint(&links, &[], &[])) {
                if span
                    .style
                    .add_modifier
                    .contains(ratatui::style::Modifier::UNDERLINED)
                {
                    underlined += span.content.len();
                }
            }
        }
        assert_eq!(underlined, 2048, "every 'a', and nothing else");
        // Quadratic work took seconds; a loaded machine still does this in far
        // less than one.
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn search_matches_are_highlighted_and_counted_in_the_title() {
        let mut open = sample();
        let ask = crate::search::parse("HELLO").unwrap();
        let mut search = crate::search::MessageSearch::new("HELLO".into(), ask);
        search.results = vec![2];
        search.current = Some(0);
        open.search = Some(search);
        let buf = render_buffer(&mut open, false, &mut images());
        let rows: Vec<String> = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        assert!(rows[0].contains("/HELLO 1 of 1"), "title: {}", rows[0]);

        let colors = Colors::default();
        let lit: String = buf
            .content()
            .iter()
            .filter(|c| c.bg == colors.search)
            .map(|c| c.symbol())
            .collect();
        assert_eq!(lit, "hello", "only the match, in the message's own case");
    }

    #[test]
    fn a_letters_marks_are_still_drawn_where_a_match_ends_before_them() {
        let text = "say tra\u{309} loi";
        let found = crate::search::find(text, "tra");
        let line = Line::from(line_spans(text, 0, &paint(&[], &found, &[])));
        let mut buffer = ratatui::buffer::Buffer::empty(Rect::new(0, 0, 20, 1));
        ratatui::widgets::Widget::render(Paragraph::new(line), buffer.area, &mut buffer);
        let row: String = buffer.content.iter().map(|c| c.symbol()).collect();
        assert_eq!(row.trim_end(), text);
    }

    #[test]
    fn a_match_inside_a_link_is_both_highlighted_and_underlined() {
        let text = "see https://hello.dev now";
        let link = 4..text.find(" now").unwrap();
        let matches = crate::search::find(text, "hello");
        let spans = line_spans(text, 0, &paint(&[link], &matches, &[]));
        let parts: Vec<(&str, bool, bool)> = spans
            .iter()
            .map(|s| {
                let underlined = s
                    .style
                    .add_modifier
                    .contains(ratatui::style::Modifier::UNDERLINED);
                (
                    s.content.as_ref(),
                    s.style.bg == Some(Color::Yellow),
                    underlined,
                )
            })
            .collect();
        assert_eq!(
            parts,
            [
                ("see ", false, false),
                ("https://", false, true),
                ("hello", true, true),
                (".dev", false, true),
                (" now", false, false),
            ]
        );
    }

    #[test]
    fn stickers_have_no_bubble() {
        let mut open = OpenChat::new(42);
        let sticker = Preview {
            file_id: 3,
            width: 512,
            height: 512,
            thumbnail: None,
            look: Look::Sticker,
        };
        open.messages.insert(
            1,
            Msg {
                preview: Some(sticker.clone()),
                ..msg(true, 1_790_000_000, "")
            },
        );
        let mut images = images();
        // 512x512 at 10x20 px cells: 20 cols by 10 rows.
        assert_eq!(photo_cells(&sticker, 56, images.font_size()), (20, 10));
        let buf = render_buffer(&mut open, false, &mut images);
        let own = Colors::default().own_bubble;
        assert!(
            buf.content().iter().all(|c| c.bg != own),
            "no bubble color anywhere"
        );
    }

    #[test]
    fn a_lone_emoji_is_half_a_sticker_drawn_in_place_of_its_text() {
        let mut open = OpenChat::new(42);
        open.messages.insert(
            1,
            Msg {
                preview: Some(Preview {
                    file_id: 3,
                    width: 512,
                    height: 512,
                    thumbnail: None,
                    look: Look::Emoji,
                }),
                ..msg(true, 1_790_000_000, "😂")
            },
        );
        let users = HashMap::new();
        let chats = Chats::default();
        let names = Names {
            users: &users,
            chats: &chats,
        };
        let colors = Colors::default();
        // 10x20 px cells, where a sticker takes 20 columns by 10 rows.
        let font = images().font_size();
        let laid = |pictures| {
            measure(
                &open, &names, true, false, 80, 1000, font, pictures, &colors, None, None,
            )
        };
        let text = |laid: &Laid| -> String {
            let bubble = &laid.messages[0].0.bubble;
            bubble.text.iter().map(|(line, _)| line.as_str()).collect()
        };

        let drawn = laid(true);
        let slot = &drawn.photos[0];
        assert_eq!((slot.cols, slot.rows), (10, 5));
        assert_eq!(text(&drawn), "", "the picture, not the emoji too");
        assert!(drawn.messages[0].0.bubble.sticker(), "no bubble");

        // Half blocks would make it a blur of a few cells.
        let blocks = laid(false);
        assert!(blocks.photos.is_empty());
        assert_eq!(text(&blocks), "😂");
        assert!(
            !blocks.messages[0].0.bubble.sticker(),
            "a bubble, as for text"
        );
    }

    #[test]
    fn a_lone_emoji_stays_itself_until_its_sticker_is_drawn() {
        let emoji = Preview {
            file_id: 3,
            width: 512,
            height: 512,
            thumbnail: None,
            look: Look::Emoji,
        };
        let mut open = OpenChat::new(42);
        open.messages.insert(
            1,
            Msg {
                preview: Some(emoji.clone()),
                ..msg(true, 1_790_000_000, "😂")
            },
        );
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ratatui_image::picker::ProtocolType::Kitty);
        let mut images = Images::new(picker, tokio::sync::mpsc::unbounded_channel().0);
        let mut shown = |images: &mut Images| -> String {
            let buf = render_buffer(&mut open, false, images);
            buf.content().iter().map(|c| c.symbol()).collect()
        };
        let loading = shown(&mut images);
        assert!(loading.contains("😂"), "while it downloads");
        assert!(!loading.contains("Loading"));

        let (cols, rows) = photo_cells(&emoji, 56, images.font_size());
        let key = Key {
            file_id: 3,
            cols,
            rows,
            thumbnail: false,
            avatar: false,
            round: false,
        };
        images.insert_ready(key, image::RgbaImage::new(8, 8).into());
        assert!(
            !shown(&mut images).contains("😂"),
            "the sticker in its place"
        );
    }

    #[test]
    fn replies_show_who_and_what_they_answer() {
        let users = HashMap::from([(1, "Eric".to_string()), (2, "Chardy".to_string())]);
        let chats = Chats::default();
        let names = Names {
            users: &users,
            chats: &chats,
        };
        let font = FontSize {
            width: 10,
            height: 20,
        };
        let colors = Colors::default();
        let reply = |message_id, quote: Option<&str>| {
            Some(ReplyTo {
                message_id,
                quote: quote.map(Into::into),
            })
        };
        let at = 1_790_086_500;
        let mut open = sample();
        // Answers "hi there", which is loaded.
        open.messages.insert(
            5,
            Msg {
                reply_to: reply(Some(1), None),
                ..msg(true, at, "yes!")
            },
        );
        // Quotes part of a message TDLib says is gone.
        open.messages.insert(
            6,
            Msg {
                reply_to: reply(Some(0), Some("the plan")),
                ..msg(false, at, "and you?")
            },
        );
        open.replied.insert(6, Fetched::Missing);
        // A photo answering a message in another chat, not fetched yet.
        open.messages.insert(
            7,
            Msg {
                reply_to: reply(None, None),
                preview: Some(Preview {
                    file_id: 7,
                    width: 800,
                    height: 600,
                    thumbnail: None,
                    look: Look::Photo,
                }),
                ..msg(false, at, "")
            },
        );

        let (lines, _, photos) = layout(&open, &names, true, true, 58, font, &colors);
        let text: Vec<String> = lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        let at = |needle: &str| text.iter().position(|l| l.contains(needle)).unwrap();

        let yes = at("yes!");
        assert!(text[yes - 2].contains("▎ Chardy"), "{}", text[yes - 2]);
        assert!(text[yes - 1].contains("▎ hi there"), "{}", text[yes - 1]);
        let bar = &lines[yes - 2].spans[1];
        assert_eq!(bar.content, "▎ ");
        assert_eq!(bar.style.fg, Some(name_color(Sender::User(2), &colors)));

        let and_you = at("and you?");
        assert!(text[and_you - 2].contains("▎ Deleted message"));
        assert!(
            text[and_you - 1].contains("▎ the plan"),
            "the quote, not the text"
        );
        let faded = &lines[and_you - 2].spans[1];
        assert_eq!(faded.style.fg, Some(colors.other_meta));

        assert_eq!(
            photos[0].line,
            at("▎ Loading…") + 1,
            "the photo goes under the quote"
        );
    }

    #[test]
    fn the_message_being_replied_to_stays_marked_while_typing() {
        let mut open = sample();
        open.reply = Some(crate::messages::Replied::new(1, &open.messages[&1]));
        // Typing the reply: the message pane isn't focused.
        let buf = render_buffer(&mut open, false, &mut images());
        let colors = Colors::default();
        let y = (0..buf.area.height)
            .find(|&y| {
                let row: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
                row.contains("hi there")
            })
            .unwrap();
        let (left, right) = (buf[(1, y)].clone(), buf[(buf.area.width - 2, y)].clone());
        assert_eq!((left.symbol(), left.fg), ("▌", colors.reply));
        assert_eq!((right.symbol(), right.fg), ("▐", colors.reply));

        open.reply = None;
        let buf = render_buffer(&mut open, false, &mut images());
        assert_eq!(buf[(1, y)].symbol(), " ", "no marker without a reply");
    }

    #[test]
    fn edited_messages_say_so_and_the_one_being_edited_is_marked() {
        let mut open = sample();
        open.set_edited(2);
        open.editing = Some(crate::messages::Editing {
            id: 2,
            snippet: "hello from me".into(),
            original: "hello from me".into(),
            editable: Editable::Text,
            draft: String::new(),
            reply: None,
            attachments: Vec::new(),
        });
        let buf = render_buffer(&mut open, false, &mut images());
        let colors = Colors::default();
        let (y, row) = (0..buf.area.height)
            .map(|y| {
                let row: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
                (y, row)
            })
            .find(|(_, row)| row.contains("hello from me"))
            .unwrap();
        assert!(row.contains("edited "), "{row}");
        let left = &buf[(1, y)];
        assert_eq!((left.symbol(), left.fg), ("▌", colors.edit));
    }

    fn reaction(emoji: &str, count: i32, chosen: bool) -> Reaction {
        Reaction {
            kind: crate::reactions::ReactionKind::Emoji(emoji.into()),
            count,
            chosen,
        }
    }

    #[test]
    fn reactions_sit_under_the_text_with_the_time_beside_them_and_yours_filled_in() {
        let mut open = sample();
        open.messages.get_mut(&1).unwrap().reactions =
            vec![reaction("👍", 3, true), reaction("❤", 1, false)];
        let buf = render_buffer(&mut open, false, &mut images());
        let colors = Colors::default();
        let rows: Vec<String> = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        let text = rows.iter().position(|r| r.contains("hi there")).unwrap();
        let time = Local
            .timestamp_opt(1_790_000_000, 0)
            .unwrap()
            .format("%H:%M")
            .to_string();
        let chips = &rows[text + 1];
        assert!(!rows[text].contains(&time), "{}", rows[text]);
        assert!(chips.contains('👍') && chips.contains(&time), "{chips}");

        let y = (text + 1) as u16;
        let at = |symbol: &str| (0..buf.area.width).find(|&x| buf[(x, y)].symbol() == symbol);
        let thumbs = at("👍").unwrap();
        assert_eq!(buf[(thumbs, y)].bg, colors.your_reaction);
        let heart = at("❤\u{FE0F}").expect("❤ drawn two columns wide");
        assert_eq!(buf[(heart, y)].bg, colors.other_reaction);
        assert_eq!(buf[(heart + 3, y)].symbol(), "1");
    }

    #[test]
    fn reactions_get_round_ends_with_a_nerd_font_in_the_same_columns() {
        let mut open = sample();
        open.messages.get_mut(&1).unwrap().reactions = vec![reaction("👍", 3, true)];
        let draw = |open: &mut OpenChat, pills| {
            let colors = Colors {
                pills,
                ..Colors::default()
            };
            render_colored(open, &Chats::default(), false, &mut images(), None, &colors)
        };
        let text = |buf: &ratatui::buffer::Buffer| -> Vec<String> {
            (0..buf.area.height)
                .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
                .collect()
        };
        let (plain, round) = (draw(&mut open, false), draw(&mut open, true));
        let y = text(&plain).iter().position(|r| r.contains('👍')).unwrap() as u16;
        let thumbs = (0..plain.area.width)
            .find(|&x| plain[(x, y)].symbol() == "👍")
            .unwrap();
        // Where the padding was: the left end, then after "👍 3" the right.
        let colors = Colors::default();
        let (left, right) = (&round[(thumbs - 1, y)], &round[(thumbs + 4, y)]);
        assert_eq!(plain[(thumbs - 1, y)].symbol(), " ");
        assert_eq!(left.symbol(), "\u{e0b6}");
        assert_eq!(right.symbol(), "\u{e0b4}");
        for end in [left, right] {
            assert_eq!(end.fg, colors.your_reaction, "in the pill's color");
            assert_eq!(end.bg, colors.other_bubble, "on the bubble");
        }
        // Nothing else moves.
        let (a, b) = (text(&plain), text(&round));
        let y = usize::from(y);
        assert_eq!(
            a[y].replace(' ', "").width() + 2,
            b[y].replace(' ', "").width()
        );
        assert_eq!(a[y].width(), b[y].width());
        assert_eq!(a[..y], b[..y]);
    }

    #[test]
    fn a_bots_buttons_go_under_its_message_sharing_the_bubbles_width() {
        use crate::buttons::{Button, Keyboard, Press};
        let button = |label: &str| Button {
            label: label.into(),
            press: Press::Callback(label.into()),
        };
        let colors = Colors::default();
        let mut open = OpenChat::new(42);
        let mut pick = msg(false, 1_790_000_000, "Pick a size");
        pick.keyboard = Some(Keyboard {
            rows: vec![
                vec![button("Small"), button("Large")],
                vec![button("Cancel the whole order")],
            ],
            reply: false,
        });
        open.messages.insert(1, pick);
        let buf = render_buffer(&mut open, false, &mut images());
        let rows: Vec<String> = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        let text = rows.iter().position(|r| r.contains("Pick a size")).unwrap();
        let (sizes, cancel) = (&rows[text + 1], &rows[text + 2]);
        // The widest row sets the width, and the others share it evenly.
        assert!(sizes.contains("[  Small   ] [  Large  ]"), "{sizes}");
        assert!(cancel.contains("[Cancel the whole order]"), "{cancel}");
        let col = |row: &str, s: &str| row.chars().take(row.find(s).unwrap()).count() as u16;
        let y = (text + 1) as u16;
        let (bracket, small) = (col(sizes, "["), col(sizes, "Small"));
        assert_eq!(buf[(bracket, y)].fg, colors.other_meta, "faded brackets");
        assert_eq!(buf[(small, y)].fg, colors.fg);
        assert_eq!(buf[(small, y)].bg, colors.other_bubble, "on the bubble");
    }

    #[test]
    fn a_channel_post_counts_its_comments_by_its_time() {
        let mut open = sample();
        let row = |open: &mut OpenChat| {
            let rows = render(open, false);
            rows.iter()
                .rfind(|r| r.contains("hi there"))
                .cloned()
                .unwrap()
        };
        assert!(
            !row(&mut open).contains('💬'),
            "none where there are no comments"
        );
        open.messages.get_mut(&1).unwrap().comments = Some(12);
        let shown = row(&mut open);
        // A wide character's second cell is blank.
        assert!(shown.contains("💬  12 "), "{shown}");
        open.messages.get_mut(&1).unwrap().comments = Some(0);
        let shown = row(&mut open);
        assert!(shown.contains('💬') && !shown.contains(" 0 "), "{shown}");
    }

    #[test]
    fn an_album_post_counts_its_comments_whichever_photo_telegram_gave_them() {
        let mut open = OpenChat::new(42);
        for id in [1, 2] {
            let mut photo = msg(false, 1_790_000_000, "");
            photo.album = 7;
            photo.preview = Some(Preview {
                file_id: id as i32,
                width: 100,
                height: 100,
                thumbnail: None,
                look: Look::Photo,
            });
            open.messages.insert(id, photo);
        }
        open.messages.get_mut(&2).unwrap().comments = Some(5);
        let rows = render(&mut open, false);
        assert!(rows.iter().any(|r| r.contains("💬  5 ")), "{rows:#?}");
        // One left behind at nothing doesn't hide the other's.
        open.messages.get_mut(&1).unwrap().comments = Some(0);
        let rows = render(&mut open, false);
        assert!(rows.iter().any(|r| r.contains("💬  5 ")), "{rows:#?}");
        assert_eq!(open.commented(), Some(2), "`c` opens the one counted");
    }

    #[test]
    fn pinned_messages_show_in_a_bar_over_the_chat_and_by_their_time() {
        let mut open = sample();
        open.set_pinned(1, true);
        let rows = render(&mut open, false);
        assert!(
            rows[1].contains("📌") && rows[1].contains(" Pinned hi there"),
            "{}",
            rows[1]
        );
        assert!(rows[1].trim_end().ends_with("gp list │"), "{}", rows[1]);
        assert!(
            rows[2].starts_with('├') && rows[2].ends_with('┤'),
            "{}",
            rows[2]
        );
        let text = rows.iter().rposition(|r| r.contains("hi there")).unwrap();
        assert!(rows[text].contains("📌 "), "by its time: {}", rows[text]);

        open.set_pinned(4, true);
        let rows = render(&mut open, false);
        assert!(rows[1].contains(" 2 pinned ok"), "the newest: {}", rows[1]);
    }

    #[test]
    fn reply_buttons_are_one_line_of_their_words() {
        use crate::buttons::{Button, Keyboard, Press};
        let button = |label: &str| Button {
            label: label.into(),
            press: Press::Send(label.into()),
        };
        let mut open = OpenChat::new(42);
        let mut menu = msg(false, 1_790_000_000, "What next?");
        menu.keyboard = Some(Keyboard {
            rows: vec![vec![button("Yes"), button("No")], vec![button("Later")]],
            reply: true,
        });
        open.messages.insert(1, menu);
        let rows = render(&mut open, false);
        let text = rows.iter().position(|r| r.contains("What next?")).unwrap();
        assert!(rows[text + 1].contains("⌨ [Yes] [No] [Later]"), "{rows:#?}");
    }

    #[test]
    fn reactions_wrap_onto_more_rows_when_they_dont_fit() {
        // Each takes " 👍 12 ", seven columns, and two fit with the gap.
        let list = [
            reaction("👍", 12, false),
            reaction("🔥", 12, false),
            reaction("🎉", 12, false),
        ];
        let rows = chip_rows(&list, 15);
        assert_eq!(rows.iter().map(Vec::len).collect::<Vec<_>>(), [2, 1]);
    }

    #[test]
    fn an_album_shows_the_reactions_of_all_its_photos_once_under_the_last() {
        let mut open = OpenChat::new(42);
        for id in [1, 2] {
            let mut photo = msg(false, 1_790_000_000, "");
            photo.album = 7;
            photo.preview = Some(Preview {
                file_id: id as i32,
                width: 100,
                height: 100,
                thumbnail: None,
                look: Look::Photo,
            });
            photo.reactions = vec![reaction("🔥", 1, false)];
            open.messages.insert(id, photo);
        }
        let rows = render(&mut open, false);
        let fire: Vec<&String> = rows.iter().filter(|r| r.contains('🔥')).collect();
        assert_eq!(fire.len(), 1, "{rows:#?}");
        let words: Vec<&str> = fire[0].split_whitespace().collect();
        assert!(words.windows(2).any(|w| w == ["🔥", "2"]), "{}", fire[0]);
    }

    #[test]
    fn cursor_moves_scroll_the_view() {
        let mut open = OpenChat::new(42);
        for i in 0..40 {
            open.messages.insert(
                i,
                msg(
                    i % 2 == 0,
                    1_790_000_000 + i as i32,
                    &format!("message {i}"),
                ),
            );
        }
        let rows = render(&mut open, true);
        assert!(
            rows.iter().any(|r| r.contains("message 39")),
            "starts at the newest"
        );
        assert!(!rows.iter().any(|r| r.contains("message 0 ")));

        open.move_cursor(isize::MIN);
        let rows = render(&mut open, true);
        assert!(
            rows.iter().any(|r| r.contains("message 0 ")),
            "gg shows the oldest"
        );
        assert!(
            rows.iter()
                .any(|r| r.contains("▌") && r.contains("message 0 ")),
            "cursor marks it"
        );
    }

    /// The first line of the history on screen, from the anchor and layout
    /// the last render wrote.
    fn top_of(open: &OpenChat) -> usize {
        let layout = open.layout.as_ref().unwrap();
        let max_top = (layout.spans.last().unwrap().2).saturating_sub(layout.height);
        open.scroll.map_or(max_top, |anchor| {
            let (_, start, _) = layout
                .spans
                .iter()
                .find(|span| span.0 == anchor.msg_id)
                .unwrap();
            start + anchor.offset
        })
    }

    #[test]
    fn the_wheel_scrolls_lines_not_messages() {
        let mut open = OpenChat::new(42);
        for i in 0..40 {
            open.messages.insert(
                i,
                msg(
                    i % 2 == 0,
                    1_790_000_000 + i as i32,
                    &format!("message {i}"),
                ),
            );
        }
        let rows = render(&mut open, true);
        assert!(rows.iter().any(|r| r.contains("message 39")));
        let bottom = top_of(&open);
        // A turn scrolls a few lines, not whole messages, out of following.
        assert!(open.scroll_lines(-3).is_some());
        assert_eq!(top_of(&open), bottom - 3);
        assert!(open.selected.is_some(), "leaves following");
        // The next frame keeps just that, instead of snapping back.
        render(&mut open, true);
        assert_eq!(top_of(&open), bottom - 3);
        // Back at the bottom it follows again.
        open.scroll_lines(3);
        let rows = render(&mut open, true);
        assert!(open.selected.is_none());
        assert!(rows.iter().any(|r| r.contains("message 39")));
    }

    #[test]
    fn the_wheel_scrolls_part_way_through_a_tall_message() {
        let mut open = OpenChat::new(42);
        let text: String = (0..30).map(|i| format!("line {i}\n")).collect();
        open.messages.insert(0, msg(false, 1_790_000_000, &text));
        for i in 1..11i32 {
            open.messages.insert(
                i as i64,
                msg(false, 1_790_000_000 + i, &format!("after {i}")),
            );
        }
        open.selected = Some(0);
        let rows = render(&mut open, true);
        assert_eq!(top_of(&open), 0, "a tall bubble shows from its top");
        assert!(rows.iter().any(|r| r.contains("line 0")));
        // Part way down it: the frame keeps the offset instead of snapping
        // back to the top of the bubble.
        open.scroll_lines(3);
        render(&mut open, true);
        assert_eq!(top_of(&open), 3);
        // And back up to its top.
        open.scroll_lines(-3);
        let rows = render(&mut open, true);
        assert_eq!(top_of(&open), 0);
        assert!(rows.iter().any(|r| r.contains("line 0")));
    }

    #[test]
    fn k_onto_a_tall_message_shows_it_from_its_top_wherever_the_view_was() {
        let mut open = OpenChat::new(42);
        let text: String = (0..30).map(|i| format!("line {i}\n")).collect();
        open.messages.insert(0, msg(false, 1_790_000_000, &text));
        open.messages.insert(1, msg(false, 1_790_000_001, "after"));
        // The cursor under it, the view at the bottom: its top is part way
        // down the tall one, which the anchor the frame writes says.
        open.selected = Some(1);
        render(&mut open, true);
        let anchor = open.scroll.unwrap();
        assert!(anchor.msg_id == 0 && anchor.offset > 0);
        open.move_cursor(-1);
        let rows = render(&mut open, true);
        assert_eq!(top_of(&open), 0, "from its top: {rows:#?}");

        // Left there by the wheel, a key's move shows its top too.
        open.scroll_lines(3);
        render(&mut open, true);
        assert_eq!(top_of(&open), 3);
        open.move_cursor(-1);
        render(&mut open, true);
        assert_eq!(top_of(&open), 0, "k on the oldest");
    }
    fn voice_message(outgoing: bool, caption: &str) -> Msg {
        Msg {
            voice: Some(Voice {
                file_id: 9,
                size: 0,
                duration: 7,
                levels: vec![0, 8, 16, 31, 16, 8, 0, 4],
                ogg: true,
                listened: false,
            }),
            ..msg(outgoing, 1_790_086_500, caption)
        }
    }

    fn rows_of(buf: &ratatui::buffer::Buffer) -> Vec<String> {
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn a_voice_message_shows_its_waveform_and_length_with_the_time_beside_them() {
        let mut open = sample();
        open.messages.insert(5, voice_message(false, ""));
        let rows = render(&mut open, false);
        let row = rows.iter().find(|r| r.contains('▶')).unwrap();
        let time = Local
            .timestamp_opt(1_790_086_500, 0)
            .unwrap()
            .format("%H:%M")
            .to_string();
        assert!(row.contains("█") && row.contains("0:07 •"), "{row}");
        assert!(row.contains(&time), "on one row: {row}");

        // Played: no dot. Yours: none either, whoever played it.
        open.messages
            .get_mut(&5)
            .unwrap()
            .voice
            .as_mut()
            .unwrap()
            .listened = true;
        open.messages.insert(6, voice_message(true, ""));
        let rows = render(&mut open, false);
        let voices: Vec<&String> = rows.iter().filter(|r| r.contains('▶')).collect();
        assert_eq!(voices.len(), 2);
        assert!(voices.iter().all(|r| !r.contains('•')), "{voices:?}");
    }

    #[test]
    fn a_voice_messages_caption_goes_under_its_waveform() {
        let mut open = sample();
        open.messages
            .insert(5, voice_message(false, "listen to this"));
        let rows = render(&mut open, false);
        let waveform = rows.iter().position(|r| r.contains('▶')).unwrap();
        assert!(rows[waveform + 1].contains("listen to this"), "{rows:#?}");
    }

    #[test]
    fn the_voice_message_playing_shows_how_far_it_got() {
        let mut open = sample();
        open.messages.insert(5, voice_message(false, ""));
        let playing = |at: f64, paused| Playback {
            message_id: 5,
            at: std::time::Duration::from_secs_f64(at),
            paused,
        };
        let draw = |open: &mut OpenChat, playback| {
            render_playing(
                open,
                &Chats::default(),
                false,
                &mut images(),
                Some(playback),
            )
        };
        let colors = Colors::default();
        let buf = draw(&mut open, playing(3.5, false));
        let rows = rows_of(&buf);
        let y = rows
            .iter()
            .position(|r| r.contains("▌▌"))
            .expect("pause shown");
        let row = &rows[y];
        assert!(row.contains("0:03"), "{row}");
        assert!(
            !row.contains("0:07"),
            "the time played replaces the length: {row}"
        );
        // Half of it heard: the first bars in the accent color, the rest
        // faded.
        let bars: Vec<u16> = (0..buf.area.width)
            .filter(|&x| ('▁'..='█').any(|c| buf[(x, y as u16)].symbol() == c.to_string()))
            .collect();
        let accent = bars
            .iter()
            .filter(|&&x| buf[(x, y as u16)].fg == colors.accent);
        assert_eq!(accent.count(), bars.len() / 2, "{row}");

        let rows = rows_of(&draw(&mut open, playing(3.5, true)));
        assert!(rows.iter().any(|r| r.contains("▶ ") && r.contains("0:03")));
        let rows = rows_of(&draw(
            &mut open,
            Playback {
                message_id: 4,
                ..playing(1.0, false)
            },
        ));
        assert!(
            !rows.iter().any(|r| r.contains("▌▌")),
            "only on its own message"
        );
    }
    #[test]
    fn service_messages_sit_in_the_middle_like_a_date_without_a_bubble() {
        use crate::service::Service;
        let mut open = sample();
        let at = 1_790_086_500;
        open.messages.insert(
            5,
            Msg {
                service: Some(Service::Did("pinned a message".into())),
                ..msg(false, at, "Pinned a message")
            },
        );
        open.messages.insert(6, msg(false, at + 60, "see above"));
        let buf = render_buffer(&mut open, false, &mut images());
        let rows = rows_of(&buf);
        let y = rows
            .iter()
            .position(|r| r.contains("Unknown pinned a message"))
            .expect("a sentence, with who did it");
        let row = &rows[y];
        let (left, right) = (
            row.len() - row.trim_start().len(),
            row.len() - row.trim_end().len(),
        );
        assert!(left.abs_diff(right) <= 2, "in the middle: {row:?}");
        let time = Local
            .timestamp_opt(i64::from(at), 0)
            .unwrap()
            .format("%H:%M")
            .to_string();
        assert!(!row.contains(&time), "no time, like a date");
        let x = row.find("pinned").unwrap() as u16;
        let colors = Colors::default();
        assert_ne!(buf[(x, y as u16)].bg, colors.other_bubble, "no bubble");
        assert_eq!(buf[(x, y as u16)].fg, colors.muted);
        // What comes next says who it's from again.
        assert!(rows[y + 2].contains("Unknown"), "{:?}", &rows[y..]);
    }
    #[test]
    fn a_name_in_a_service_message_cant_pass_for_a_date() {
        use crate::chats::Peer;
        use crate::service::Service;
        let mut open = OpenChat::new(42);
        let at = 1_790_086_500;
        open.messages.insert(
            5,
            Msg {
                service: Some(Service::Added(vec![7])),
                ..msg(false, at, "Joined the group")
            },
        );
        let mut chats = Chats::default();
        chats.add_local(42, "Group", None).peer = Some(Peer::Supergroup(1));
        let users = HashMap::from([(7, "Thu 8 Oct 2026".to_string())]);
        let names = Names {
            users: &users,
            chats: &chats,
        };
        // The message is from user 0 ("Unknown"), who added user 7.
        let colors = Colors::default();
        let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
        terminal
            .draw(|f| {
                draw(
                    f,
                    f.area(),
                    &mut open,
                    None,
                    &names,
                    &mut images(),
                    false,
                    false,
                    &colors,
                    true,
                    None,
                    &[],
                    &mut None,
                    &mut Default::default(),
                    None,
                )
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let rows = rows_of(buf);
        let y = rows
            .iter()
            .position(|r| r.contains("added Thu 8 Oct 2026"))
            .expect("the sentence");
        let date = rows[y].find("Thu").unwrap() as u16;
        let words = rows[y].find("added").unwrap() as u16;
        assert_eq!(buf[(words, y as u16)].fg, colors.muted, "tuigram's words");
        assert_ne!(buf[(date, y as u16)].fg, colors.muted, "someone's name");
    }

    #[test]
    fn a_proximity_alert_names_the_traveler_and_says_you_for_you() {
        use crate::chats::Peer;
        use crate::service::Service;
        use tdlib_rs::enums::{MessageContent, MessageSender};
        use tdlib_rs::types;
        let user = |user_id| MessageSender::User(types::MessageSenderUser { user_id });
        let alert =
            MessageContent::MessageProximityAlertTriggered(types::MessageProximityAlertTriggered {
                traveler_id: user(7),
                watcher_id: user(9),
                distance: 50,
            });
        let mut open = OpenChat::new(42);
        open.messages.insert(
            5,
            Msg {
                service: Service::of(&alert),
                ..msg(false, 1_790_086_500, "")
            },
        );
        let mut chats = Chats::default();
        chats.add_local(42, "Group", None).peer = Some(Peer::Supergroup(1));
        chats.set_my_id(9);
        let users = HashMap::from([(7, "Thu 8 Oct 2026".to_string())]);
        let names = Names {
            users: &users,
            chats: &chats,
        };
        let colors = Colors::default();
        let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
        terminal
            .draw(|f| {
                draw(
                    f,
                    f.area(),
                    &mut open,
                    None,
                    &names,
                    &mut images(),
                    false,
                    false,
                    &colors,
                    true,
                    None,
                    &[],
                    &mut None,
                    &mut Default::default(),
                    None,
                )
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let rows = rows_of(buf);
        let y = rows
            .iter()
            .position(|r| r.contains("Thu 8 Oct 2026 is now within 50 meters of you"))
            .unwrap_or_else(|| panic!("the sentence in {rows:#?}"));
        let name = rows[y].find("Thu").unwrap() as u16;
        let words = rows[y].find("is now").unwrap() as u16;
        assert_eq!(buf[(words, y as u16)].fg, colors.muted, "tuigram's words");
        assert_ne!(buf[(name, y as u16)].fg, colors.muted, "someone's name");
    }

    #[test]
    fn a_message_that_just_came_glows_and_the_others_dont() {
        let mut open = OpenChat::new(42);
        let at = 1_790_086_500;
        open.messages.insert(1, msg(false, at, "older one"));
        open.messages.insert(2, msg(false, at + 60, "just came"));
        let chats = Chats::default();
        let users = HashMap::new();
        let names = Names {
            users: &users,
            chats: &chats,
        };
        let colors = Colors::default();
        let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
        terminal
            .draw(|f| {
                draw(
                    f,
                    f.area(),
                    &mut open,
                    None,
                    &names,
                    &mut images(),
                    false,
                    false,
                    &colors,
                    true,
                    None,
                    &[(2, Duration::ZERO)],
                    &mut None,
                    &mut Default::default(),
                    None,
                )
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let rows = rows_of(buf);
        let bg_at = |text: &str| {
            let y = rows.iter().position(|r| r.contains(text)).unwrap();
            buf[(rows[y].find(text).unwrap() as u16, y as u16)].bg
        };
        assert_eq!(bg_at("older one"), colors.other_bubble);
        assert_ne!(bg_at("just came"), colors.other_bubble, "glowing");
    }

    #[test]
    fn a_whole_album_glows_caption_and_all() {
        let mut open = OpenChat::new(42);
        for id in [1, 2] {
            let caption = if id == 2 { "our trip" } else { "" };
            let mut photo = msg(false, 1_790_000_000, caption);
            photo.album = 7;
            photo.preview = Some(Preview {
                file_id: id as i32,
                width: 100,
                height: 100,
                thumbnail: None,
                look: Look::Photo,
            });
            open.messages.insert(id, photo);
        }
        let chats = Chats::default();
        let users = HashMap::new();
        let names = Names {
            users: &users,
            chats: &chats,
        };
        let colors = Colors::default();
        let mut behind_caption = |glowing: &[(i64, Duration)]| {
            let mut terminal = Terminal::new(TestBackend::new(60, 30)).unwrap();
            terminal
                .draw(|f| {
                    draw(
                        f,
                        f.area(),
                        &mut open,
                        None,
                        &names,
                        &mut images(),
                        false,
                        false,
                        &colors,
                        true,
                        None,
                        glowing,
                        &mut None,
                        &mut Default::default(),
                        None,
                    )
                })
                .unwrap();
            let buf = terminal.backend().buffer();
            let rows = rows_of(buf);
            let y = rows.iter().position(|r| r.contains("our trip")).unwrap();
            let x = rows[y].find("our trip").unwrap() as u16;
            buf[(x, y as u16)].bg
        };
        // The first photo came first; the caption is the last's.
        let starting = behind_caption(&[(1, Duration::ZERO)]);
        assert_ne!(starting, colors.other_bubble);
        // Gone to its second photo while the first still glows.
        let nearly = crate::motion::GLOW * 9 / 10;
        let again = behind_caption(&[(1, nearly), (2, Duration::ZERO)]);
        assert_eq!(again, starting, "from the start");
    }

    #[test]
    fn a_long_chat_name_is_cut_so_telegrams_verdict_still_shows() {
        use crate::chats::{Badge, Peer};
        let mut open = sample();
        let mut chats = Chats::default();
        let name = "Official Wallet Support and Refunds for Every Customer Worldwide";
        chats.add_local(42, name, None).peer = Some(Peer::Supergroup(1));
        chats.set_badge(Peer::Supergroup(1), Some(Badge::Scam));
        let buf = render_in(&mut open, &chats, false, &mut images());
        let rows = rows_of(&buf);
        assert!(rows[0].contains("… SCAM"), "{:?}", rows[0]);
    }

    /// A chat of one long day: 40 messages, a minute apart.
    fn long_day() -> (OpenChat, String) {
        let mut open = OpenChat::new(42);
        let day = 1_790_000_000;
        for i in 0..40 {
            let text = format!("message {i}");
            open.messages
                .insert(i, msg(false, day + i as i32 * 60, &text));
        }
        let date = Local.timestamp_opt(i64::from(day), 0).unwrap();
        (open, date.format("%a %-d %b %Y").to_string())
    }

    #[test]
    fn the_date_stays_on_top_while_a_long_day_scrolls_by() {
        let (mut open, date) = long_day();
        let rows = render(&mut open, false);
        // Row 0 is the pane's border.
        assert_eq!(rows[1].trim_matches(['│', ' ']), date, "{rows:#?}");
        assert!(rows.iter().any(|r| r.contains("message 39")), "the newest");
        assert_eq!(rows.iter().filter(|r| r.contains(&date)).count(), 1, "once");

        // The cursor's message at the top isn't hidden behind it.
        open.selected = Some(5);
        open.scroll = None;
        let rows = render(&mut open, true);
        assert_eq!(rows[1].trim_matches(['│', ' ']), date);
        let at = rows.iter().position(|r| r.contains("message 5 ")).unwrap();
        // Its own blank row first, as under any date.
        assert_eq!(at, 3, "right under the date: {rows:#?}");
        assert_eq!(rows[2].trim_matches(['│', ' ']), "");
    }

    #[test]
    fn a_date_already_on_screen_isnt_repeated_on_top() {
        let rows = render(&mut sample(), false);
        let day1 = Local.timestamp_opt(1_790_000_000, 0).unwrap();
        let date = day1.format("%a %-d %b %Y").to_string();
        assert_eq!(rows.iter().filter(|r| r.contains(&date)).count(), 1);
    }

    #[test]
    fn an_inline_players_visible_rows_cover_the_whole_slot() {
        // All of it: nothing scrolled away, nothing past the bottom.
        assert_eq!(visible_rows(20, 8, 40), (0, 20));
        // The slot fills the pane from its top row.
        assert_eq!(visible_rows(20, 0, 40), (0, 20));
        // Five rows scrolled past the top: the rest shows.
        assert_eq!(visible_rows(20, -5, 40), (5, 15));
        // Only up to the pane's bottom row.
        assert_eq!(visible_rows(20, 30, 40), (0, 10));
        // Scrolled past the top and reaching past the bottom at once.
        assert_eq!(visible_rows(60, -5, 40), (5, 40));
    }

    #[test]
    fn an_inline_picture_stays_within_the_pane_that_shows_it() {
        // The pane shows the whole slot: the picture keeps its cells.
        assert_eq!(picture_cells(30, 20, 20), (30, 20));
        // Ten rows fall past the pane's bottom: the picture takes what
        // shows, the same each way, so a note stays round.
        assert_eq!(picture_cells(30, 20, 10), (15, 10));
        // Never past the rows the pane has, and never wider than a line.
        assert_eq!(picture_cells(4, 20, 2), (1, 2));
        // Nothing of it shows: left as it was, the frame isn't sent at all.
        assert_eq!(picture_cells(30, 20, 0), (30, 20));
    }
}

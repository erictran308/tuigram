use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Flex, Layout, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Clear, List, ListItem, ListState, Padding, Paragraph, Scrollbar,
    ScrollbarOrientation, ScrollbarState, Widget, Wrap,
};
use unicode_width::UnicodeWidthStr;

use ratatui_textarea::{CursorMove, TextArea, WrapMode};

use crate::app::{
    App, Command, Confirm, DeleteMenu, Focus, HelpTab, Jumps, Login, LoginStep, MenuAction, Notice,
    Pane, PickMenu, PromptKind, Resizing, Screen, SettingsMenu, Target, Toast,
};
use crate::attach::{self, Attachment, Kind};
use crate::buttons::{ButtonMenu, Press};
use crate::chats::{Badge, Chat, Chats, MUTE_FOR, MuteMenu, SendsAs};
use crate::chime::Sounds;
use crate::complete::Completion;
use crate::config;
use crate::images::Images;
use crate::lang;
use crate::messages::{Editing, Light, OpenChat, Replied, SendState, Sender};
use crate::notify::Notifications;
use crate::picker::{ChatPicker, Choice, Purpose};
use crate::pins::{PinMenu, PinnedMenu};
use crate::poll::{PollStep, VoteMenu};
use crate::reactions::{self, ReactMenu};
use crate::rights::What;
use crate::search;
use crate::secret::{self, KeyView, TimerMenu};
use crate::select::TextSelect;
use crate::settings::{NotificationText, Settings, Side, VideoNoteSize};
use crate::text;
use crate::theme::{Colors, Themes};
use crate::topics::Topic;

/// The composer grows with its text up to this many rows, then scrolls.
const MAX_COMPOSER_ROWS: usize = 6;
/// The bar at the top of the composer while replying or editing: what it's
/// about, then a line of the message.
const BAR_ROWS: u16 = 2;
/// Files waiting to be sent get a row each in the composer, up to this
/// many; the last row then counts the rest.
const MAX_ATTACHMENT_ROWS: usize = 3;
/// A post's comments' pane is never narrower, and keeps the messages at
/// least `MESSAGES_WIDTH` beside it, else it goes over them.
const COMMENTS_WIDTH: u16 = 36;
const MESSAGES_WIDTH: u16 = 40;
/// Columns between the comments popup's edges and the boxes in it.
const POPUP_PAD: u16 = 1;
/// The box of a post over its comments is at least this tall inside, if
/// its bubble is, for a line of it under its date in a small window.
const POST_ROWS: usize = 3;
/// Before a secret chat's title, which is the other person's name, as is
/// the title of the chat with them that isn't secret: see [`lock_spans`].
const LOCK: &str = "🔒";
/// Columns [`lock_spans`] take.
const LOCK_WIDTH: usize = 3;

/// The lock before a secret chat's title, on the secret color, and a space:
/// a name is only text, so one starting with 🔒 can't look like it.
fn lock_spans(colors: &Colors) -> [Span<'static>; 2] {
    [
        Span::styled(LOCK, Style::new().bg(colors.secret)),
        Span::from(" "),
    ]
}

mod chat_list;
mod global_search;
mod help;
mod info;
mod messages;
mod motion;
mod qr;
mod scheduled;
mod seen;
mod select;
mod stickers;
mod topics;
mod viewer;
mod who_reacted;

pub fn draw(frame: &mut Frame, app: &mut App) {
    let colors = Colors {
        rounded: app.rounded,
        pills: app.settings.nerd_font,
        ..app.colors
    };
    // The theme's background and text color everywhere; widgets drawn on top
    // only change what they style themselves.
    frame.render_widget(
        Block::new().style(Style::new().fg(colors.fg).bg(colors.bg)),
        frame.area(),
    );
    match &app.screen {
        Screen::Login(login) => draw_login(frame, login, app.connection, &colors),
        Screen::Main => draw_main(frame, app, &colors),
    }
    app.images.mend(frame.buffer_mut());
}

/// Chats you highlighted (`H`) stand out the most, then secret chats and
/// Saved Messages, as in Telegram. Other titles keep whatever style
/// surrounds them.
fn title_style(chats: &crate::chats::Chats, chat_id: i64, colors: &Colors) -> Style {
    if chats.is_highlighted(chat_id) {
        Style::new().fg(colors.highlighted)
    } else if chats.is_secret(chat_id) {
        Style::new().fg(colors.secret)
    } else if chats.is_saved(chat_id) {
        Style::new().fg(colors.primary)
    } else {
        Style::new()
    }
}

/// What people are doing in a chat, in Telegram's words: "typing…" in a
/// one-on-one chat; "Alice is typing…", "Alice and Bob are typing…" or "3
/// people are typing…" in a group. When people are doing different things,
/// whoever started first decides which one shows. Given a forum's topic,
/// only what's done in it.
fn activity(chat: &Chat, names: &messages::Names, topic: Option<&Topic>) -> Option<String> {
    // TDLib may name no topic for General.
    let here = |at: Option<i32>| match topic {
        Some(t) => at.map_or(t.general, |at| at == t.id),
        None => true,
    };
    let mut doings = chat.activity.iter().filter(|&&(_, _, at)| here(at));
    let &(_, doing, _) = doings.next()?;
    let (does, they_do) = (
        crate::chats::doing_words(doing, false),
        crate::chats::doing_words(doing, true),
    );
    if chat.is_private {
        return Some(format!("{does}…"));
    }
    let who: Vec<Sender> = chat
        .activity
        .iter()
        .filter(|&&(_, d, at)| d == doing && here(at))
        .map(|&(sender, _, _)| sender)
        .collect();
    Some(match who[..] {
        [one] => lang::f(
            "{name} is {doing}…",
            &[("name", &names.get(one)), ("doing", &does)],
        ),
        [a, b] => lang::f(
            "{a} and {b} are {doing}…",
            &[
                ("a", &names.get(a)),
                ("b", &names.get(b)),
                ("doing", &they_do),
            ],
        ),
        _ => lang::n(
            who.len() as i64,
            "{n} person is {doing}…",
            "{n} people are {doing}…",
            &[("doing", &they_do)],
        ),
    })
}

/// How text matching a `/` search stands out.
fn match_style(colors: &Colors) -> Style {
    Style::new().fg(colors.bg).bg(colors.search)
}

/// `text` as spans in `style`, with the parts matching `query` highlighted.
fn highlight(text: &str, query: &str, style: Style, colors: &Colors) -> Vec<Span<'static>> {
    highlight_at(text, search::find(text, query), style, colors)
}

/// `text` as spans in `style`, with byte ranges `found` (in order, not
/// overlapping) highlighted.
fn highlight_at(
    text: &str,
    found: Vec<std::ops::Range<usize>>,
    style: Style,
    colors: &Colors,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut done = 0;
    for range in found {
        if range.start > done {
            spans.push(Span::styled(text[done..range.start].to_string(), style));
        }
        spans.push(Span::styled(
            text[range.clone()].to_string(),
            style.patch(match_style(colors)),
        ));
        done = range.end;
    }
    if done < text.len() || spans.is_empty() {
        spans.push(Span::styled(text[done..].to_string(), style));
    }
    spans
}

/// What a recording's line says. In Insert mode `V` is a letter and Esc
/// leaves the mode, so it says to leave first.
fn recording_hint(length: std::time::Duration, insert: bool) -> String {
    let length = crate::messages::duration(length.as_secs() as i32);
    if insert {
        lang::f(
            "● Recording {length} · `Esc` then `V` stops it",
            &[("length", &length)],
        )
    } else {
        lang::f(
            "● Recording {length} · `V` stop · `Esc` cancel",
            &[("length", &length)],
        )
    }
}

/// Key hints with the keys in backticks, like "`Enter` send · `Esc` cancel":
/// the keys stand out in the accent color, and what they do is in `text`.
fn hint_spans(hints: &str, text: Style, colors: &Colors) -> Vec<Span<'static>> {
    let key = text.fg(colors.accent).bold();
    hints
        .split('`')
        .enumerate()
        .filter(|(_, part)| !part.is_empty())
        .map(|(i, part)| Span::styled(part.to_string(), if i % 2 == 1 { key } else { text }))
        .collect()
}

/// Columns key hints take once drawn, without their backticks and the
/// space after them, which a popup's corner may cut: what a popup needs
/// at least for them, besides its corners, as other languages run longer.
fn hint_width(hints: &str) -> usize {
    hints
        .trim_end()
        .split('`')
        .map(UnicodeWidthStr::width)
        .sum()
}

/// What a popup draws first: `Clear` over its area, and a blank in place
/// of a two-column character just left of it that it cuts in half (an
/// emoji in a name, a chat's 🔒). ratatui takes a cell after such a
/// character to be its second half, and never draws there, so the
/// character would show over the popup's border.
pub(crate) struct Cover;

impl Widget for Cover {
    fn render(self, area: Rect, buf: &mut Buffer) {
        Clear.render(area, buf);
        if area.x <= buf.area.x {
            return;
        }
        for y in area.top()..area.bottom() {
            let cell = &mut buf[(area.x - 1, y)];
            if cell.symbol().width() > 1 {
                cell.set_symbol(" ");
            }
        }
    }
}

/// A popup's own background, and the theme's text color: `Clear` resets
/// both to the terminal's, which a light theme on a dark terminal (or the
/// other way round) can barely be read on.
fn popup_style(colors: &Colors) -> Style {
    Style::new().fg(colors.fg).bg(colors.popup_bg)
}

/// A box with a border all round: round corners where the terminal can
/// draw them (`Colors.rounded`), else square ones.
pub(crate) fn bordered<'a>(colors: &Colors) -> Block<'a> {
    Block::bordered().border_type(if colors.rounded {
        BorderType::Rounded
    } else {
        BorderType::Plain
    })
}

/// Powerline's half circles, in Nerd Fonts' Private Use Area: the round
/// left and right ends of a pill.
const PILL_ENDS: [&str; 2] = ["\u{e0b6}", "\u{e0b4}"];

/// A label on a background of its own, ` like this `, with round ends
/// where the font has them (`Colors.pills`): the spaces at its ends become
/// half circles in its background color, so it takes the same columns
/// either way. `around` is the style of what it sits on, whose background
/// shows around the ends.
pub(crate) fn pill(span: Span<'static>, around: Style, colors: &Colors) -> Vec<Span<'static>> {
    let Some(bg) = span.style.bg.filter(|_| colors.pills) else {
        return vec![span];
    };
    let Some(inner) = span
        .content
        .strip_prefix(' ')
        .and_then(|rest| rest.strip_suffix(' '))
    else {
        return vec![span];
    };
    let end = |glyph| Span::styled(glyph, around.fg(bg));
    let inner = Span::styled(inner.to_string(), span.style);
    vec![end(PILL_ENDS[0]), inner, end(PILL_ENDS[1])]
}

/// Columns a chat's or topic's name keeps at least, before a ❤, or a
/// topic's "closed", makes way.
const MIN_NAME: usize = 6;
/// On a pinned chat or topic with nothing unread.
const PINNED: &str = "📌";

/// What ends a chat's or a topic's row, as in Telegram: a ❤ while some of
/// your messages have reactions you haven't seen (`ge`), an @ while some
/// mention you (`gm`), neither greyed by a mute, then its unread `count`;
/// with none of them, a pin if it's pinned. The ❤ is left out where they'd
/// take more than `room` columns.
fn unread_badges(
    (reactions, mentions): (i32, i32),
    count: Vec<Span<'static>>,
    pinned: bool,
    room: usize,
    colors: &Colors,
) -> Vec<Span<'static>> {
    let mark = |text| {
        let mark = Span::from(text).fg(colors.bg).bg(colors.primary);
        pill(mark, Style::new(), colors)
    };
    let mut badges = count;
    if mentions > 0 {
        badges = before(mark(" @ "), badges);
    }
    if reactions > 0 {
        // With the mark for its emoji look, as in `reactions::shown`.
        let with_heart = before(mark(" ❤\u{FE0F} "), badges.clone());
        if columns(&with_heart) <= room {
            badges = with_heart;
        }
    }
    if badges.is_empty() && pinned {
        badges.push(Span::from(PINNED));
    }
    badges
}

/// `first`, then `rest` if there's any, a space between them.
fn before(mut first: Vec<Span<'static>>, rest: Vec<Span<'static>>) -> Vec<Span<'static>> {
    if !rest.is_empty() {
        first.push(Span::from(" "));
        first.extend(rest);
    }
    first
}

/// How many columns `spans` take.
fn columns(spans: &[Span]) -> usize {
    spans.iter().map(|s| s.content.width()).sum()
}

/// The tabs `first..=last` that fit in `width` columns with tab `current`
/// among them, given how wide each is and the gap between them; where some
/// are hidden, a `‹` or `›` at that end takes a column.
pub(super) fn tabs_in_view(
    widths: &[usize],
    current: usize,
    gap: usize,
    width: usize,
) -> (usize, usize) {
    let span = |from: usize, to: usize| {
        let marks = usize::from(from > 0) + usize::from(to + 1 < widths.len());
        widths[from..=to].iter().sum::<usize>() + (to - from) * gap + marks
    };
    let mut first = 0;
    while first < current && span(first, current) > width {
        first += 1;
    }
    let mut last = current;
    while last + 1 < widths.len() && span(first, last + 1) <= width {
        last += 1;
    }
    (first, last)
}

/// Focused pane gets a bright border.
fn border(focused: bool, colors: &Colors) -> Style {
    Style::new().fg(if focused {
        colors.accent
    } else {
        colors.border
    })
}

fn draw_login(frame: &mut Frame, login: &Login, connection: Option<&'static str>, colors: &Colors) {
    if let LoginStep::OtherDevice { link } = &login.step
        && let Some(code) = qr::lines(link, colors)
    {
        draw_qr_login(frame, login, code, colors);
        return;
    }
    // A build from source points to the ready-made app, which needs no key.
    let source_build = config::built_in_keys().is_none();
    let help_rows = match login.step {
        LoginStep::ApiId if source_build => 4,
        // Other languages run longer, after a reason that can be long itself.
        LoginStep::BadProxy { .. } => 4 + u16::from(lang::current() != lang::Lang::En),
        _ => 3,
    };
    let area = center(frame.area(), 64, 9 + help_rows);
    let block = bordered(colors)
        .title(lang::t(" Log in "))
        .title_alignment(Alignment::Center)
        .border_style(Style::new().fg(colors.accent));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let [prompt, help, input, error, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(help_rows),
        Constraint::Length(3),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner.inner(ratatui::layout::Margin::new(1, 0)));

    let (title, text): (String, String) = match &login.step {
        LoginStep::Connecting => (lang::t("Connecting…").into(), String::new()),
        LoginStep::LoggingOut => (
            lang::t("Logging out…").into(),
            lang::t("Then you can log in again, as yourself or someone else.").into(),
        ),
        LoginStep::ApiId if source_build => (
            "Telegram API ID".into(),
            lang::t(
                "Builds from source have no API key. Get yours once at my.telegram.org → \
                 API development tools (any app name), then paste api_id.\n\
                 Or skip it all: cargo binstall tuigram-cli",
            )
            .into(),
        ),
        LoginStep::ApiId => (
            "Telegram API ID".into(),
            lang::t(
                "Get your own API ID and hash once at my.telegram.org → API development \
                 tools (any app name), then paste api_id.",
            )
            .into(),
        ),
        LoginStep::ApiHash { .. } => (
            "Telegram API hash".into(),
            lang::t("Now paste api_hash from the same page. Both stay on this computer.").into(),
        ),
        LoginStep::Phone => (
            lang::t("Phone number").into(),
            lang::t(
                "Include the country code, e.g. +1 415 555 0123. Or press Tab to log in \
                 by scanning a QR code with Telegram on your phone.",
            )
            .into(),
        ),
        LoginStep::Code { sent_via } => (
            lang::t("Login code").into(),
            lang::f(
                "Telegram sent a code {sent_via}.",
                &[("sent_via", sent_via)],
            ),
        ),
        LoginStep::Password { hint } if hint.is_empty() => (
            lang::t("Two-step verification password").into(),
            lang::t("Your account has a cloud password.").into(),
        ),
        LoginStep::Password { hint } => (
            lang::t("Two-step verification password").into(),
            format!("{} {hint}", lang::t("Hint:")),
        ),
        LoginStep::Email => (
            lang::t("Email address").into(),
            lang::t("Telegram needs an email address to send login codes to.").into(),
        ),
        LoginStep::EmailCode => (
            lang::t("Email code").into(),
            lang::t("Enter the code Telegram sent to your email.").into(),
        ),
        LoginStep::OtherDevice { link } => (
            lang::t("Confirm on another device").into(),
            format!(
                "{} {link}",
                lang::t("Open this link on a logged-in device:")
            ),
        ),
        LoginStep::Unsupported(why) => (lang::t("Can't log in here").into(), (*why).into()),
        LoginStep::BadProxy { from, why } => (
            lang::f("Can't use {from}", &[("from", from)]),
            lang::f(
                "{why}. Fix it, then start tuigram again. Until then it doesn't connect, \
                 rather than connect without the proxy.",
                &[("why", why)],
            ),
        ),
    };
    frame.render_widget(Line::from(title).bold(), prompt);
    frame.render_widget(
        Paragraph::new(text)
            .fg(colors.subtle)
            .wrap(Wrap { trim: true }),
        help,
    );

    if login.takes_input() {
        // The box is drawn here, not kept in the text area, so its corners
        // follow the setting.
        let field = bordered(colors);
        frame.render_widget(&login.input, field.inner(input));
        frame.render_widget(field, input);
    }
    if let Some(message) = &login.error {
        frame.render_widget(Line::from(message.as_str()).fg(colors.error), error);
    } else if let Some(connection) = connection {
        let words = lang::t(connection);
        // Before logging in, there's no `:proxy` yet.
        let line = match connection {
            crate::app::CONNECTING => format!(
                "{words} {}",
                lang::t("Blocked here? See TG_PROXY in tuigram --help")
            ),
            _ => words.to_string(),
        };
        frame.render_widget(Line::from(line).fg(colors.warning), error);
    }
    let hint = match login.step {
        _ if login.busy => lang::t("Sending…"),
        LoginStep::Phone => lang::t("`Enter` submit · `Tab` QR code · `Ctrl-c` quit"),
        LoginStep::OtherDevice { .. } => qr_keys(),
        _ if login.takes_input() => lang::t("`Enter` submit · `Ctrl-c` quit"),
        _ => lang::t("`Ctrl-c` quit"),
    };
    let muted = Style::new().fg(colors.muted);
    let hint = Line::from(hint_spans(hint, muted, colors)).right_aligned();
    frame.render_widget(hint, footer);
}

/// The QR login's keys.
fn qr_keys() -> &'static str {
    lang::t("`Esc` use phone number · `Ctrl-c` quit")
}

/// A compact login box for the QR code, which is most of it: the code needs
/// about 20 rows, and this fits it in an 80×24 terminal.
fn draw_qr_login(frame: &mut Frame, login: &Login, code: Vec<Line<'static>>, colors: &Colors) {
    // Borders and one column of margin on each side; borders, help and keys.
    let width = (code[0].width() as u16 + 4).max(64);
    let height = code.len() as u16 + 5;
    let screen = frame.area();
    let fits = width <= screen.width && height <= screen.height;
    let area = if fits {
        center(screen, width, height)
    } else {
        center(screen, 64, 7)
    };
    let block = bordered(colors)
        .title(lang::t(" Scan the QR code "))
        .title_alignment(Alignment::Center)
        .border_style(Style::new().fg(colors.accent));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let [help, body, footer] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(inner.inner(ratatui::layout::Margin::new(1, 0)));
    let text = if fits {
        lang::t(
            "In Telegram on your phone: Settings → Devices → Link Desktop Device, then \
             point the camera at this code.",
        )
        .into()
    } else {
        lang::f(
            "Make the terminal at least {width} columns by {height} rows to show the QR code.",
            &[("width", &width), ("height", &height)],
        )
    };
    frame.render_widget(
        Paragraph::new(text)
            .fg(colors.subtle)
            .wrap(Wrap { trim: true }),
        help,
    );
    if fits {
        frame.render_widget(Paragraph::new(code).centered(), body);
    }
    // No room for an error line: an error takes the keys' place.
    let footer_line = match &login.error {
        Some(message) => Line::from(message.as_str()).fg(colors.error),
        None => {
            Line::from(hint_spans(qr_keys(), Style::new().fg(colors.muted), colors)).right_aligned()
        }
    };
    frame.render_widget(footer_line, footer);
}

/// Where the main screen's panes go in a window of `area`.
struct Panes {
    body: Rect,
    status: Rect,
    list: Rect,
    topics: Option<Rect>,
    chat: Rect,
    /// The comments' pane, where they fit beside the chat and the settings
    /// don't want a popup.
    comments: Option<Rect>,
    beside: bool,
}

fn panes(app: &App, area: Rect) -> Panes {
    let [body, status] = Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(area);
    let list_width = Constraint::Percentage(app.settings.list_width());
    let [list_area, chat_area] = match app.settings.chat_list_side {
        Side::Left => Layout::horizontal([list_width, Constraint::Fill(1)]).areas(body),
        Side::Right => {
            let [chat, list] = Layout::horizontal([Constraint::Fill(1), list_width]).areas(body);
            [list, chat]
        }
    };
    // A forum's topics go between the chat list and the messages.
    let (topics_area, chat_area) = match &app.forum {
        Some(_) => {
            // As wide as set (Ctrl-r in the pane), but never more than half
            // of what the chat list leaves, so the messages keep room.
            let width = app.settings.topics_pane_width().min(chat_area.width / 2);
            let width = Constraint::Length(width);
            match app.settings.chat_list_side {
                Side::Left => {
                    let [topics, chat] =
                        Layout::horizontal([width, Constraint::Fill(1)]).areas(chat_area);
                    (Some(topics), chat)
                }
                Side::Right => {
                    let [chat, topics] =
                        Layout::horizontal([Constraint::Fill(1), width]).areas(chat_area);
                    (Some(topics), chat)
                }
            }
        }
        None => (None, chat_area),
    };
    // A post's comments go on the side away from the chat list, where
    // there's room and the settings don't want a popup.
    let beside =
        !app.settings.comments_in_popup && chat_area.width >= COMMENTS_WIDTH + MESSAGES_WIDTH;
    let (comments_area, chat_area) = match &app.comments {
        Some(_) if beside => {
            let width = Constraint::Length((chat_area.width * 2 / 5).max(COMMENTS_WIDTH));
            match app.settings.chat_list_side {
                Side::Left => {
                    let [chat, comments] =
                        Layout::horizontal([Constraint::Fill(1), width]).areas(chat_area);
                    (Some(comments), chat)
                }
                Side::Right => {
                    let [comments, chat] =
                        Layout::horizontal([width, Constraint::Fill(1)]).areas(chat_area);
                    (Some(comments), chat)
                }
            }
        }
        _ => (None, chat_area),
    };
    Panes {
        body,
        status,
        list: list_area,
        topics: topics_area,
        chat: chat_area,
        comments: comments_area,
        beside,
    }
}

/// Whether popups may be over the chat's pane and over the comments', so
/// that sixel's pictures there wait.
pub struct Covers {
    pub chat: bool,
    pub comments: bool,
}

/// Popups drawn over the messages. Not the toast, which only says what just
/// happened: holding photos back under it would blank them all on every
/// copy. Suggestions are over the composer they're for, in its pane.
pub fn covers(app: &App) -> Covers {
    let suggests =
        |focus| app.focus == focus && app.completion.as_ref().is_some_and(|c| !c.items.is_empty());
    let over_both = app.popup_over_comments()
        || (app.prompt.as_ref())
            .is_some_and(|p| p.kind == PromptKind::Command || !p.completions.is_empty());
    Covers {
        chat: over_both || suggests(Focus::Input) || app.comments_popup(),
        comments: over_both || suggests(Focus::CommentInput),
    }
}

/// Puts the comments beside the chat or in a popup, as a frame of `area`
/// will: before it's drawn, so sixel's pictures can be cleared as they move.
pub fn place_comments(app: &mut App, area: Rect) {
    let beside = panes(app, area).beside;
    if let Some(comments) = app.comments.as_mut() {
        comments.beside = beside;
    }
    // The post over them keeps the keys only while they stay on it shown,
    // however they left: a paste, `h`, a resize beside the chat.
    let reading = app.reading_post();
    if let Some(comments) = app.comments.as_mut() {
        comments.on_post &= reading;
    }
}

fn draw_main(frame: &mut Frame, app: &mut App, colors: &Colors) {
    let now = tokio::time::Instant::now();
    place_comments(app, frame.area());
    let Panes {
        body,
        status,
        list: list_area,
        topics: topics_area,
        chat: chat_area,
        comments: comments_area,
        ..
    } = panes(app, frame.area());
    // Before the chat list, which it may reach over: a pane too small for all
    // of it gives it the whole window.
    let mut confirm_area = chat_area;
    if let Some(confirm) = &mut app.confirm {
        if confirm_lines(chat_area, confirm, colors).is_none() {
            confirm_area = body;
        }
        let cut = confirm_lines(confirm_area, confirm, colors).is_none();
        // It can be read only from now on: a `y` may have been typed before.
        if confirm.cut && !cut {
            confirm.shown = now;
        }
        confirm.cut = cut;
    }
    // What the mouse will point at this frame.
    app.mouse.reset();
    app.mouse.chats = list_area;
    app.mouse.topics = topics_area;

    let list = chat_list::ChatList {
        chats: &app.chats,
        users: &app.users,
        selected: app.selected,
        open: app.open.as_ref().map(|o| o.chat_id),
        loading: app.chats_loading(),
        focused: app.focus == Focus::Chats,
        // These can reach over it; a toast only when the list is on the
        // right, where toasts go.
        covered: app.settings_menu.is_some()
            || (app.confirm.is_some() && confirm_area == body)
            || app.photo_view.is_some()
            || app.video_view.is_some()
            || (app.toast.is_some() && app.settings.chat_list_side == Side::Right)
            || app
                .prompt
                .as_ref()
                .is_some_and(|p| p.kind == PromptKind::Command || !p.completions.is_empty()),
        gaps: app.settings.chat_gaps,
    };
    chat_list::draw(
        frame,
        list_area,
        &list,
        &mut app.images,
        colors,
        &mut app.mouse,
    );
    // The pane with the keys, for the lights round it.
    let mut keys_in = match app.focus {
        Focus::Chats => Some(list_area),
        Focus::Topics => topics_area,
        Focus::Messages | Focus::Input | Focus::Comments | Focus::CommentInput => None,
    };
    if let (Some(area), Some(forum)) = (topics_area, &app.forum) {
        let names = messages::Names {
            users: &app.users,
            chats: &app.chats,
        };
        let pane = topics::TopicList {
            forum,
            names: &names,
            open: app.open.as_ref().and_then(|o| o.topic),
            focused: app.focus == Focus::Topics,
            gaps: app.settings.chat_gaps,
        };
        topics::draw(frame, area, &pane, colors, &mut app.mouse);
    }
    let Covers {
        chat: popup_over_chat,
        comments: over_comments,
    } = covers(app);
    let suggesting =
        app.focus.is_insert() && app.completion.as_ref().is_some_and(|c| !c.items.is_empty());
    // Where the composer with the keys is, for the suggestions over it.
    let mut suggestions_at = None;
    match draw_pane(frame, chat_area, app, Pane::Chat, popup_over_chat, colors) {
        Some(drawn) => {
            suggestions_at = suggestions_at.or(drawn.composer);
            keys_in = keys_in.or(drawn.keys);
        }
        None => frame.render_widget(
            Paragraph::new(match app.forum {
                Some(_) => lang::t("Press Enter to open a topic"),
                None => lang::t("Press Enter to open a chat"),
            })
            .fg(colors.muted)
            .centered()
            .block(bordered(colors).border_style(border(false, colors))),
            chat_area,
        ),
    }
    if let Some(area) = comments_area
        && let Some(drawn) = draw_comments(frame, area, app, over_comments, false, colors)
    {
        suggestions_at = suggestions_at.or(drawn.composer);
        keys_in = keys_in.or(drawn.keys);
    }
    // Under the popups, drawn next. With one up, the keys are in it, and
    // where there's no pane to go round either, the lights stop rather
    // than keep the run loop drawing frames for them.
    if let Some(elapsed) = app.motion.lights(now) {
        match keys_in {
            Some(area) if app.settings.animations && !app.over_panes() => {
                motion::lights(frame.buffer_mut(), area, elapsed, colors);
            }
            _ => app.motion.focused = None,
        }
    }
    // The lowest of the popups: any other comes up over it.
    if app.comments_popup() {
        let width = chat_area
            .width
            .saturating_sub(4)
            .clamp(chat_area.width.min(20), 100);
        let area = center(chat_area, width, chat_area.height.saturating_sub(2));
        if let Some(drawn) = draw_comments(frame, area, app, over_comments, true, colors) {
            suggestions_at = suggestions_at.or(drawn.composer);
        }
    }
    if suggesting && let (Some(composer), Some(completion)) = (suggestions_at, &app.completion) {
        draw_suggestions(frame, composer, completion, colors);
    }
    // Asked once a frame: in the forward picker it goes over the chat list.
    let enter_refused = enter_refused(app);
    draw_status(frame, app, status, enter_refused, colors);
    if let Some(prompt) = app
        .prompt
        .as_ref()
        .filter(|p| p.kind == PromptKind::Command)
    {
        draw_commands(frame, body, &prompt.query(), prompt.tabbed.as_ref(), colors);
    }
    if let Some(prompt) = app.prompt.as_ref().filter(|p| !p.completions.is_empty()) {
        draw_completions(frame, body, &prompt.completions, colors);
    }
    // Told even with animations off, so turning them on in `?` doesn't fade
    // the popup it's in again. The comments are a pane, drawn already.
    let up = app.popup_over_comments();
    // The media grid pops up at once: fading its cells in would change
    // kitty's placeholder colors, sending its pictures again.
    let media_grid =
        app.media_menu.as_ref().is_some_and(|m| m.wants_grid()) && app.images.draws_photos();
    // Not the photo viewer: a changed cell would send its picture again.
    let fading = app.motion.popup(
        up,
        app.settings.animations
            && app.photo_view.is_none()
            && app.video_view.is_none()
            && !media_grid,
        now,
    );
    let under = fading.map(|_| frame.buffer_mut().clone());
    if let Some(menu) = &app.menu {
        draw_menu(frame, chat_area, menu, colors);
    }
    if let Some(menu) = &app.delete_menu {
        draw_delete(frame, chat_area, menu, colors);
    }
    if let Some(menu) = &app.vote_menu {
        draw_vote(frame, chat_area, menu, colors);
    }
    if let Some(menu) = &app.button_menu {
        draw_buttons(frame, chat_area, menu, button_refused(app), colors);
    }
    if let Some(notice) = &app.notice {
        draw_notice(frame, chat_area, notice, colors);
    }
    if let Some(menu) = &app.pin_menu {
        draw_pin(frame, chat_area, menu, colors);
    }
    if let Some(menu) = &app.timer_menu {
        let current = app.chats.auto_delete(menu.chat_id);
        let with = app.chats.title(menu.chat_id).unwrap_or_default();
        draw_timer(frame, chat_area, menu, with, current, colors);
    }
    if let Some(menu) = &app.mute_menu {
        draw_mute(frame, chat_area, menu, &app.chats, colors);
    }
    if let Some(key) = &app.key_view {
        draw_key(frame, chat_area, key, colors);
    }
    if let Some(chat_info) = &app.chat_info {
        let names = messages::Names {
            users: &app.users,
            chats: &app.chats,
        };
        info::draw(frame, chat_area, chat_info, &names, colors);
    }
    if let Some(seen) = &app.seen {
        let names = messages::Names {
            users: &app.users,
            chats: &app.chats,
        };
        seen::draw(frame, chat_area, seen, &names, colors);
    }
    let replies = (app.text_select.as_ref())
        .is_some_and(|s| app.cant_send(s.chat_id, What::WRITTEN).is_none());
    if let Some(text_select) = &mut app.text_select {
        select::draw(frame, chat_area, text_select, replies, colors);
    }
    if let Some(list) = &app.who_reacted {
        let names = messages::Names {
            users: &app.users,
            chats: &app.chats,
        };
        who_reacted::draw(frame, chat_area, list, &names, colors);
    }
    if let (Some(menu), Some(open)) = (&app.pinned_menu, &app.open) {
        let names = messages::Names {
            users: &app.users,
            chats: &app.chats,
        };
        draw_pinned(frame, chat_area, menu, open, &names, colors);
    }
    if let Some(menu) = &app.scheduled_menu {
        let whose = app.chats.title(menu.chat_id).unwrap_or_default();
        let sends = app.cant_send(menu.chat_id, What::EVERY).is_none();
        scheduled::draw(frame, chat_area, menu, whose, sends, colors);
    }
    if app.media_menu.is_some() {
        draw_media(frame, chat_area, app, colors);
    }
    // From the pane its message is in: the chat's or the comments'.
    let yours: Vec<String> = (app.react_menu.as_ref())
        .and_then(|m| Some((app.showing(m.chat_id)?, m.message_id)))
        .into_iter()
        .flat_map(|(open, id)| open.your_emoji(id))
        .map(|(_, emoji)| emoji)
        .collect();
    if let Some(menu) = &mut app.react_menu {
        let yours: Vec<&str> = yours.iter().map(String::as_str).collect();
        draw_react(frame, chat_area, menu, &yours, colors);
    }
    if let Some(picker) = &mut app.picker {
        let names = messages::Names {
            users: &app.users,
            chats: &app.chats,
        };
        draw_picker(frame, chat_area, picker, &names, !enter_refused, colors);
    }
    if let Some(search) = &app.global_search {
        let names = messages::Names {
            users: &app.users,
            chats: &app.chats,
        };
        global_search::draw(frame, chat_area, search, &names, colors);
    }
    if let Some(view) = &mut app.photo_view {
        viewer::draw(frame, body, view, &mut app.images, colors);
    }
    if let Some(view) = &mut app.video_view {
        let font = app.images.font_size();
        crate::video::VideoView::draw(view, frame, body, font, colors);
    }
    if let Some(confirm) = &app.confirm {
        let refused = app.confirm_refused().is_some();
        draw_confirm(frame, confirm_area, confirm, refused, colors);
    }
    if let Some(menu) = &mut app.settings_menu {
        draw_settings(
            frame,
            menu,
            &app.settings,
            &app.themes,
            &app.sounds,
            app.over_ssh,
            colors,
        );
    }
    if let (Some(elapsed), Some(under)) = (fading, under) {
        motion::fade_in(frame.buffer_mut(), &under, elapsed);
    }
    if let Some(toast) = &app.toast {
        let out = match app.slides_toast() {
            true => crate::motion::toast_out(toast.shown, toast.until, now),
            false => 0.0,
        };
        draw_toast(frame, toast, out, colors);
    }
}

/// The toast: bottom right, just above the status bar. `out` of the way
/// (0 to 1) out of sight to the right, as it slides in and out.
fn draw_toast(frame: &mut Frame, toast: &Toast, out: f32, colors: &Colors) {
    let area = frame.area();
    let rows = if toast.detail.is_empty() { 1 } else { 2 };
    let text = toast.title.width().max(toast.detail.width()) as u16;
    let width = (text + 6).clamp(24, 50).min(area.width);
    let height = (rows + 2).min(area.height.saturating_sub(1));
    let rect = Rect {
        x: area.right().saturating_sub(width + 1).max(area.x),
        y: area.bottom().saturating_sub(height + 1),
        width,
        height,
    };
    let block = bordered(colors)
        .border_style(Style::new().fg(colors.success))
        .style(popup_style(colors));
    let inner_width = (block.inner(rect).width as usize).saturating_sub(3);
    let mut lines = vec![Line::from(vec![
        Span::from(" ✓ ").fg(colors.success).bold(),
        Span::from(toast.title.clone()).bold(),
    ])];
    if !toast.detail.is_empty() {
        lines.push(
            Line::from(format!("   {}", truncate(&toast.detail, inner_width))).fg(colors.subtle),
        );
    }
    // Drawn aside whole, then as much of it as is still in the window,
    // moved right by `out` of its width and the gap after it.
    let mut drawn = Buffer::empty(Rect { x: 0, y: 0, ..rect });
    Paragraph::new(lines)
        .block(block)
        .render(drawn.area, &mut drawn);
    let x = rect.x + (out * f32::from(width + 1)).round() as u16;
    let shown = Rect {
        x,
        width: area.right().saturating_sub(x).min(width),
        ..rect
    };
    if shown.is_empty() {
        return;
    }
    frame.render_widget(Cover, shown);
    let buf = frame.buffer_mut();
    for dy in 0..shown.height {
        for dx in 0..shown.width {
            buf[(shown.x + dx, shown.y + dy)] = drawn[(dx, dy)].clone();
        }
        // A two-column character cut by the window's edge would wrap onto
        // the next row in the terminal and stay there, unknown to the diff.
        let last = &mut buf[(shown.right() - 1, shown.y + dy)];
        if shown.width < width && last.symbol().width() > 1 {
            last.set_symbol(" ");
        }
    }
}

/// The `d` popup over the message pane: the message, then how to delete it.
fn draw_delete(frame: &mut Frame, area: Rect, menu: &DeleteMenu, colors: &Colors) {
    let rows = menu.choices.len().max(1) as u16;
    let width = ((menu.snippet.width() + 6).clamp(40, 60) as u16).min(area.width);
    // Borders, the message and a gap, then the choices.
    let popup = center(area, width, rows + 4);
    let block = popup_block(
        lang::t(" Delete message "),
        lang::t(" `Enter` delete · `Esc` cancel "),
        colors,
    );
    let inner = block.inner(popup);
    frame.render_widget(Cover, popup);
    frame.render_widget(block, popup);

    let [message, _, list] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
    ])
    .areas(inner);
    let text_width = (inner.width as usize).saturating_sub(3);
    frame.render_widget(
        Line::from(vec![
            Span::from(" ▎ ").fg(colors.error),
            Span::from(truncate(&menu.snippet, text_width)),
        ]),
        message,
    );
    if menu.choices.is_empty() {
        let checking = lang::t(" Checking…");
        frame.render_widget(Line::from(checking).fg(colors.muted), list);
        return;
    }
    let items: Vec<ListItem> = menu
        .choices
        .iter()
        .enumerate()
        .map(|(i, choice)| {
            let bar = if i == menu.selected {
                Span::from("▌").fg(colors.accent)
            } else {
                Span::from(" ")
            };
            ListItem::new(Line::from(vec![
                bar,
                Span::from(format!("{} ", i + 1)).fg(colors.muted),
                Span::from(choice.label()).fg(colors.error),
            ]))
        })
        .collect();
    frame.render_stateful_widget(
        List::new(items).highlight_style(Style::new().bg(colors.selection)),
        list,
        &mut ListState::default().with_selected(Some(menu.selected)),
    );
}

/// Suggestions for the `@name` or `:emoji` being typed, just above the
/// composer, with the one Tab takes marked.
fn draw_suggestions(frame: &mut Frame, composer: Rect, completion: &Completion, colors: &Colors) {
    let longest = completion
        .items
        .iter()
        .map(|s| s.label.width() + 2 + s.detail.width())
        .max()
        .unwrap_or(0);
    let width = (longest as u16 + 4)
        .clamp(24, 50)
        .min(composer.width.saturating_sub(2));
    let height = (completion.items.len() as u16 + 2).min(composer.y);
    if height < 3 {
        return;
    }
    let rect = Rect {
        x: composer.x + 1,
        y: composer.y - height,
        width,
        height,
    };
    let block = bordered(colors)
        .title_bottom(
            Line::from(hint_spans(
                lang::t(" `Tab` insert "),
                Style::new().fg(colors.muted),
                colors,
            ))
            .right_aligned(),
        )
        .border_style(Style::new().fg(colors.accent))
        .style(popup_style(colors));
    let room = usize::from(block.inner(rect).width).saturating_sub(1);
    let lines: Vec<Line> = completion
        .items
        .iter()
        .enumerate()
        .map(|(i, suggestion)| {
            let selected = i == completion.selected;
            let label = truncate(&suggestion.label, room);
            let detail_room = room.saturating_sub(label.width() + 2);
            let mut spans = vec![
                if selected {
                    Span::from("▌").fg(colors.accent)
                } else {
                    Span::from(" ")
                },
                Span::from(label),
            ];
            if detail_room > 0 && !suggestion.detail.is_empty() {
                spans.push(Span::from("  "));
                spans.push(Span::from(truncate(&suggestion.detail, detail_room)).fg(colors.muted));
            }
            let line = Line::from(spans);
            if selected {
                line.bg(colors.selection)
            } else {
                line
            }
        })
        .collect();
    frame.render_widget(Cover, rect);
    frame.render_widget(Paragraph::new(lines).block(block), rect);
}

/// The popup Enter opens on a poll: the question, then its answers, ticked
/// ones marked in a poll that takes several, and "Take back my vote" once
/// you voted.
fn draw_vote(frame: &mut Frame, area: Rect, menu: &VoteMenu, colors: &Colors) {
    let rows = menu.rows().max(1) as u16;
    let longest = menu
        .answers
        .iter()
        .map(|a| a.width() + 10)
        .chain([menu.question.width() + 4])
        .max()
        .unwrap_or(0);
    let keys = if menu.several {
        lang::t(" `Space` tick · `Enter` vote · `Esc` close ")
    } else {
        lang::t(" `Enter` vote · `Esc` close ")
    };
    let longest = longest.max(hint_width(keys) + 2);
    let width = (longest.clamp(40, 60) as u16).min(area.width);
    // Borders, the question and a gap, then the answers.
    let popup = center(area, width, (rows + 4).min(area.height));
    let block = popup_block(lang::t(" Vote "), keys, colors);
    let inner = block.inner(popup);
    frame.render_widget(Cover, popup);
    frame.render_widget(block, popup);

    let [question, _, list] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
    ])
    .areas(inner);
    let text_width = (inner.width as usize).saturating_sub(3);
    frame.render_widget(
        Line::from(vec![
            Span::from(" ▎ ").fg(colors.accent),
            Span::from(truncate(&menu.question, text_width)),
        ]),
        question,
    );
    let answer_width = (inner.width as usize).saturating_sub(8);
    let mut items: Vec<ListItem> = menu
        .answers
        .iter()
        .enumerate()
        .map(|(i, answer)| {
            let bar = if i == menu.selected {
                Span::from("▌").fg(colors.accent)
            } else {
                Span::from(" ")
            };
            let shortcut = if i < 9 {
                format!("{} ", i + 1)
            } else {
                "  ".into()
            };
            let mut line = vec![bar, Span::from(shortcut).fg(colors.muted)];
            if menu.several {
                line.push(Span::from(if menu.ticked[i] { "[x] " } else { "[ ] " }));
            }
            line.push(Span::from(truncate(answer, answer_width)));
            ListItem::new(Line::from(line))
        })
        .collect();
    if menu.can_retract {
        let bar = if menu.selected == menu.answers.len() {
            Span::from("▌").fg(colors.accent)
        } else {
            Span::from(" ")
        };
        items.push(ListItem::new(Line::from(vec![
            bar,
            Span::from(lang::t("  Take back my vote")).fg(colors.error),
        ])));
    }
    frame.render_stateful_widget(
        List::new(items).highlight_style(Style::new().bg(colors.selection)),
        list,
        &mut ListState::default().with_selected(Some(menu.selected)),
    );
}

/// Chats the `f` and `s` popup lists at once; more scroll.
const PICKER_ROWS: usize = 10;
/// Width of the `f` and `s` popup.
const PICKER_WIDTH: u16 = 56;

/// The `f` (forward) and `s` (find a chat) popup over the message pane: what's
/// forwarded, the search, and the chats it finds.
fn draw_picker(
    frame: &mut Frame,
    area: Rect,
    picker: &mut ChatPicker,
    names: &messages::Names,
    forwards: bool,
    colors: &Colors,
) {
    let chats = names.chats;
    let choices = picker.choices(chats);
    let forwarding = picker.forwarding();
    // Borders, what's forwarded, the search and a gap, then the list.
    let fixed = 4 + usize::from(forwarding);
    let visible = choices
        .len()
        .clamp(1, PICKER_ROWS)
        .min(usize::from(area.height).saturating_sub(fixed).max(1));
    let popup = center(area, PICKER_WIDTH.min(area.width), (visible + fixed) as u16);
    let (title, keys, placeholder) = match &picker.purpose {
        Purpose::Forward { .. } => (
            lang::t(" Forward to "),
            lang::t(" `Enter` forward · `Esc` cancel "),
            lang::t("type to find a chat"),
        ),
        Purpose::Open => (
            lang::t(" Find a chat or person "),
            lang::t(" `Enter` open · `Esc` cancel "),
            lang::t("a name, @username or t.me link"),
        ),
    };
    let mut title = vec![Span::from(title)];
    if picker.searching {
        title.push(Span::from(lang::t("· searching… ")).fg(colors.muted));
    }
    let keys = without_keys(keys, if forwards { &[] } else { &["`Enter`"] });
    let block = popup_block(Line::from(title), &keys, colors);
    let inner = block.inner(popup);
    frame.render_widget(Cover, popup);
    frame.render_widget(block, popup);

    let [about, search, _, list] = Layout::vertical([
        Constraint::Length(u16::from(forwarding)),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
    ])
    .areas(inner);
    let text_width = (inner.width as usize).saturating_sub(4);
    if let Purpose::Forward { snippet, .. } = &picker.purpose {
        let line = Line::from(vec![
            Span::from(" ▎ ").fg(colors.accent),
            Span::from(truncate(snippet, text_width)),
        ]);
        frame.render_widget(line, about);
    }
    let mut query = vec![Span::from(" / ").fg(colors.search).bold()];
    if picker.query.is_empty() {
        query.push(Span::from(" ").reversed());
        query.push(Span::from(placeholder).fg(colors.muted));
    } else {
        query.push(Span::from(truncate_start(&picker.query, text_width)));
        query.push(Span::from(" ").reversed());
    }
    frame.render_widget(Line::from(query), search);

    if choices.is_empty() {
        let empty = match () {
            _ if picker.searching => lang::t(" Searching Telegram…"),
            _ if picker.query.trim().is_empty() => lang::t(" No chats yet"),
            _ => lang::t(" Nothing found"),
        };
        frame.render_widget(Line::from(empty).fg(colors.muted), list);
        return;
    }
    let cursor = picker.selected(&choices);
    // Scroll just far enough to keep the cursor in view.
    let max_scroll = choices.len().saturating_sub(visible);
    picker.scroll = picker
        .scroll
        .clamp(cursor.saturating_sub(visible - 1), cursor)
        .min(max_scroll);
    let width = usize::from(list.width).saturating_sub(2);
    let lines: Vec<Line> = choices
        .iter()
        .enumerate()
        .skip(picker.scroll)
        .take(visible)
        .map(|(i, choice)| {
            let selected = i == cursor;
            let (title, style, badge, detail) = match choice {
                Choice::Chat(id) => {
                    let secret = chats.is_secret(*id);
                    let detail = match chats.username(*id) {
                        // Its title is the same as the other chat's.
                        _ if secret => lang::t("secret chat").into(),
                        Some(name) => format!("@{name}"),
                        None if !chats.listed(*id) => lang::t("public").into(),
                        None => String::new(),
                    };
                    (
                        chats
                            .title(*id)
                            .unwrap_or(lang::tc("thing", "Unknown"))
                            .to_string(),
                        title_style(chats, *id, colors),
                        chats.badge(*id),
                        detail,
                    )
                }
                Choice::User(id) => (
                    names.get(Sender::User(*id)),
                    Style::new(),
                    None,
                    chats
                        .user_username(*id)
                        .map_or(lang::t("contact").into(), |name| format!("@{name}")),
                ),
                Choice::Username(name) => (
                    format!("{} @{name}", lang::t("Open")),
                    Style::new().fg(colors.accent),
                    None,
                    String::new(),
                ),
                Choice::Link(link) => (
                    format!("{} {link}", lang::t("Open")),
                    Style::new().fg(colors.accent),
                    None,
                    String::new(),
                ),
            };
            let badge = badge.map(|b| badge_span(b, colors));
            let badge_w = badge.as_ref().map_or(0, |b| b.content.width());
            let secret = matches!(choice, Choice::Chat(id) if chats.is_secret(*id));
            let lock_w = if secret { LOCK_WIDTH } else { 0 };
            // The detail takes up to half the row, the title what's left.
            let room = width.saturating_sub(badge_w + lock_w);
            let detail = truncate(&detail, room / 2);
            let detail_w = if detail.is_empty() {
                0
            } else {
                detail.width() + 2
            };
            let title = truncate(&title, room.saturating_sub(detail_w));
            let used = lock_w + title.width() + badge_w;
            let mut spans = vec![if selected {
                Span::from("▌").fg(colors.accent)
            } else {
                Span::from(" ")
            }];
            if secret {
                spans.extend(lock_spans(colors));
            }
            spans.push(Span::styled(title, style));
            spans.extend(badge);
            if !detail.is_empty() {
                let gap = width.saturating_sub(used + detail.width()).max(2);
                spans.push(Span::from(" ".repeat(gap)));
                spans.push(Span::from(detail).fg(colors.muted));
            }
            let line = Line::from(spans);
            if selected {
                line.bg(colors.selection)
            } else {
                line
            }
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), list);
    if max_scroll > 0 {
        let mut state = ScrollbarState::new(max_scroll).position(picker.scroll);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None)
                .thumb_style(colors.accent)
                .track_style(colors.border),
            list,
            &mut state,
        );
    }
}

/// Rows of emoji the `R` popup shows at once; more scroll.
const REACT_ROWS: usize = 6;
/// Width of the `R` popup, with room for its key hints and most emoji names.
const REACT_WIDTH: u16 = 44;

/// The `R` popup over the message pane: the message (or the search), a grid
/// of emoji with yours filled in, and the name of the one under the cursor.
fn draw_react(
    frame: &mut Frame,
    area: Rect,
    menu: &mut ReactMenu,
    yours: &[&str],
    colors: &Colors,
) {
    // Owned, since drawing moves `menu.scroll`.
    let shown: Vec<String> = menu.shown().into_iter().map(String::from).collect();
    let current = shown.get(menu.selected).map(String::as_str);
    let columns = reactions::COLUMNS;
    let rows = shown.len().div_ceil(columns).max(1);
    // With reactions of yours, and not searching (where X is typed), a row
    // says X takes them back, so it's known outside the popup too.
    let hint = !yours.is_empty() && menu.query.is_none();
    // Borders, the message or search and a gap, the grid, a gap and the name.
    let fixed = 6 + usize::from(hint);
    let visible = rows
        .min(REACT_ROWS)
        .min(usize::from(area.height).saturating_sub(fixed).max(1));
    let popup = center(area, REACT_WIDTH.min(area.width), (visible + fixed) as u16);
    let enter = match current {
        Some(e) if yours.contains(&e) => lang::t("`Enter` take back"),
        _ => lang::t("`Enter` react"),
    };
    let keys = match menu.query {
        Some(_) => format!(" {enter} · `Esc` {} ", lang::t("back")),
        None => format!(
            " `/` {} · {enter} · `Esc` {} ",
            lang::t("search"),
            lang::t("close")
        ),
    };
    let block = popup_block(lang::t(" React "), &keys, colors);
    let inner = block.inner(popup);
    frame.render_widget(Cover, popup);
    frame.render_widget(block, popup);

    let [top, _, grid, _, name, hint_row] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(visible as u16),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(u16::from(hint)),
    ])
    .areas(inner);
    if hint {
        let line = Line::from(vec![
            Span::from(" X").fg(colors.accent).bold(),
            Span::from(lang::t(" removes all yours, also in the chat")).fg(colors.muted),
        ]);
        frame.render_widget(line, hint_row);
    }
    let text_width = (inner.width as usize).saturating_sub(4);
    let top_line = match &menu.query {
        Some(query) => search_line(query, usize::from(inner.width), colors),
        None => Line::from(vec![
            Span::from(" ▎ ").fg(colors.accent),
            Span::from(truncate(&menu.snippet, text_width)),
        ]),
    };
    frame.render_widget(top_line, top);

    if menu.choices.is_none() {
        frame.render_widget(Line::from(lang::t(" Loading…")).fg(colors.muted), grid);
        return;
    }
    let Some(current) = current else {
        let none = lang::t(" No emoji by that name");
        frame.render_widget(Line::from(none).fg(colors.muted), grid);
        return;
    };
    // Each emoji takes four columns: itself and the cursor's brackets. One
    // more on the right for the scroll bar.
    let [grid] = Layout::horizontal([Constraint::Length((columns * 4 + 1) as u16)])
        .flex(Flex::Center)
        .areas(grid);
    let row = menu.selected / columns;
    // Scroll just far enough to keep the cursor's row in view.
    let max_scroll = rows.saturating_sub(visible);
    menu.scroll = menu
        .scroll
        .clamp(row.saturating_sub(visible - 1), row)
        .min(max_scroll);
    let lines: Vec<Line> = shown
        .chunks(columns)
        .enumerate()
        .skip(menu.scroll)
        .take(visible)
        .map(|(r, emoji)| {
            let mut spans = Vec::new();
            for (c, e) in emoji.iter().enumerate() {
                let at = r * columns + c;
                let mut style = Style::new();
                if yours.contains(&e.as_str()) {
                    style = style.bg(colors.your_reaction);
                } else if at == menu.selected {
                    style = style.bg(colors.selection);
                }
                let (open, close) = if at == menu.selected {
                    ("[", "]")
                } else {
                    (" ", " ")
                };
                let bracket = style.fg(colors.accent).bold();
                let shown = reactions::shown(e);
                let pad = " ".repeat(2usize.saturating_sub(shown.width()));
                spans.push(Span::styled(open, bracket));
                spans.push(Span::styled(shown + &pad, style));
                spans.push(Span::styled(close, bracket));
            }
            Line::from(spans)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), grid);
    if max_scroll > 0 {
        let mut state = ScrollbarState::new(max_scroll).position(menu.scroll);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None)
                .thumb_style(colors.accent)
                .track_style(colors.border),
            grid,
            &mut state,
        );
    }

    // What the emoji under the cursor is called, to search for it next time.
    if let Some(found) = reactions::about(current) {
        let code = found
            .shortcode()
            .map_or(String::new(), |c| format!("  :{c}:"));
        let width = usize::from(name.width).saturating_sub(1);
        let line = Line::from(vec![
            Span::from(" "),
            Span::from(truncate(found.name(), width)),
            Span::from(code).fg(colors.muted),
        ]);
        frame.render_widget(line, name);
    }
}

/// Every setting's heading and label, in the language set, by its row (as
/// [`SettingsMenu`] numbers them): for drawing them, and for `/` to search.
pub fn setting_labels(sounds: &Sounds, themes: &Themes) -> Vec<(&'static str, String)> {
    let chats = lang::t(" Chat list");
    let messages = lang::t(" Messages");
    let look = lang::t(" Look");
    let composer = lang::t(" Composer");
    let sound = lang::t(" Sound for new messages");
    // Each language by its own name, so it's found whichever is set.
    let languages = lang::Lang::ALL.map(|l| (lang::t(" Language"), l.name()));
    let settings = [
        (
            lang::t(" Notifications"),
            lang::t("New messages, while tuigram is in the background"),
        ),
        (
            lang::t(" Notifications"),
            lang::t("What they show: the message, only its chat, or nothing"),
        ),
        (chats, lang::t("A gap between chats")),
        (chats, lang::t("Unread chats first")),
        (chats, lang::t("On the right side of the window")),
        (
            messages,
            lang::t("A gap between messages in a row from one person"),
        ),
        (messages, lang::t("Video messages play on Space")),
        (
            messages,
            lang::t("A post's comments in a popup, not beside the chat"),
        ),
        (
            look,
            lang::t("Round corners (turn off if they look broken)"),
        ),
        (look, lang::t("Round pills (needs a Nerd Font)")),
        (
            look,
            lang::t("Animations (lights on focus, popups, toasts, new messages, words found)"),
        ),
        (
            composer,
            lang::t("Back to Normal mode after sending a message"),
        ),
        (composer, lang::t("Wrap long lines onto the next row")),
        (
            lang::t(" Secret chats"),
            lang::t("Take the ones others start here, not on your phone"),
        ),
        (sound, lang::t("Also while tuigram's window is focused")),
        (sound, lang::t("None")),
    ];
    let sounds = sounds.list.iter().map(|s| (sound, s.label.clone()));
    let themes = themes.list.iter();
    let themes = themes.map(|t| (lang::t(" Theme"), t.label.clone()));
    let fixed = languages.into_iter().chain(settings);
    let fixed = fixed.map(|(heading, label)| (heading, label.to_string()));
    fixed.chain(sounds).chain(themes).collect()
}

/// The settings tab being laid out: the rows listed, each under its heading,
/// wrapped under its own label rather than run past the popup's edge.
struct SettingRows<'a> {
    labels: Vec<(&'static str, String)>,
    /// The rows to show; adding another does nothing.
    listed: Vec<usize>,
    selected: usize,
    room: usize,
    colors: &'a Colors,
    /// The last heading put in.
    heading: Option<&'static str>,
    lines: Vec<Line<'static>>,
    /// The first and last line of the row under the cursor.
    cursor: (usize, usize),
    /// The lines each setting's row takes, for the mouse.
    owners: Vec<(std::ops::Range<usize>, usize)>,
}

impl SettingRows<'_> {
    /// Puts in setting `i`'s heading, unless it's there already.
    fn head(&mut self, i: usize) {
        let heading = self.labels[i].0;
        if self.heading == Some(heading) {
            return;
        }
        if !self.lines.is_empty() {
            self.lines.push(Line::default());
        }
        let line = Line::from(heading).fg(self.colors.muted).bold();
        self.lines.push(line);
        self.heading = Some(heading);
    }

    /// Puts in setting `i`, marked `mark`; returns the lines it takes.
    fn add(&mut self, i: usize, mark: &'static str) -> std::ops::Range<usize> {
        if !self.listed.contains(&i) {
            return 0..0;
        }
        self.head(i);
        let start = self.lines.len();
        let selected = i == self.selected;
        let width = self.room.saturating_sub(mark.width()).max(1);
        let pieces = messages::wrap(&self.labels[i].1, width);
        for (n, (piece, _)) in pieces.into_iter().enumerate() {
            let bar = match selected {
                true => Span::from("▌").fg(self.colors.accent),
                false => Span::from(" "),
            };
            let lead = match n {
                0 => mark.to_string(),
                _ => " ".repeat(mark.width()),
            };
            let lead = Span::from(lead).fg(self.colors.accent);
            let line = Line::from(vec![bar, lead, Span::from(piece)]);
            self.lines.push(match selected {
                true => line.style(Style::new().bg(self.colors.selection)),
                false => line,
            });
        }
        let drawn = start..self.lines.len();
        if selected {
            self.cursor = (start, drawn.end - 1);
        }
        self.owners.push((drawn.clone(), i));
        drawn
    }

    /// Whether any of `rows` is listed, for the notes about them.
    fn lists_any(&self, mut rows: std::ops::Range<usize>) -> bool {
        rows.any(|i| self.listed.contains(&i))
    }

    /// Puts in a muted line of its own, wrapped the same way.
    fn note(&mut self, text: &str) {
        for (piece, _) in messages::wrap(text.trim_start(), self.room.max(1)) {
            let line = Line::from(format!(" {piece}")).fg(self.colors.muted);
            self.lines.push(line);
        }
    }
}

/// The `?` popup, centered on the screen: a tab with every shortcut, and one
/// with the settings.
fn draw_settings(
    frame: &mut Frame,
    menu: &mut SettingsMenu,
    settings: &Settings,
    themes: &Themes,
    sounds: &Sounds,
    over_ssh: bool,
    colors: &Colors,
) {
    let area = frame.area();
    // Both tabs get the same size, so the tabs don't move when switching,
    // and a row more for the search, which would hide the last.
    let searching = menu.query.is_some();
    let width = (help::width() as u16 + 2).min(area.width.saturating_sub(2));
    let height = help::height() as u16 + 2 + u16::from(searching);
    let height = height.min(area.height.saturating_sub(2));
    let popup = center(area, width, height);
    let tab = |label: &'static str, active: bool| {
        if active {
            pill(
                Span::from(label).fg(colors.bg).bg(colors.accent).bold(),
                Style::new(),
                colors,
            )
        } else {
            vec![Span::from(label).fg(colors.muted)]
        }
    };
    let shortcuts_tab = tab(lang::t(" Shortcuts "), menu.tab == HelpTab::Shortcuts);
    let settings_tab = tab(lang::t(" Settings "), menu.tab == HelpTab::Settings);
    // Where each label lands on the top border, after the corner and a space.
    let width_of = |spans: &[Span]| spans.iter().map(|s| s.width() as u16).sum::<u16>();
    let shortcuts_from = popup.x + 2;
    let shortcuts_to = shortcuts_from + width_of(&shortcuts_tab);
    let settings_to = shortcuts_to + 1 + width_of(&settings_tab);
    let tab_columns = [
        (shortcuts_from, shortcuts_to),
        (shortcuts_to + 1, settings_to),
    ];
    let mut tabs = vec![Span::from(" ")];
    tabs.extend(shortcuts_tab);
    tabs.push(Span::from(" "));
    tabs.extend(settings_tab);
    tabs.push(Span::from(" "));
    let tabs = Line::from(tabs);
    let labels = setting_labels(sounds, themes);
    let listed = menu.listed(&labels);
    // While searching, Space is typed, and Enter does nothing with none found.
    let on_sounds = menu.selected >= SettingsMenu::SOUNDS;
    let keys = match menu.tab {
        HelpTab::Shortcuts if searching => {
            lang::t(" `Tab` search the settings · `Esc` stop searching ")
        }
        HelpTab::Settings if searching && listed.is_empty() => {
            lang::t(" `Tab` search the shortcuts · `Esc` stop searching ")
        }
        HelpTab::Settings if searching && on_sounds => {
            lang::t(" `Enter` use · `Tab` search the shortcuts · `Esc` stop searching ")
        }
        HelpTab::Settings if searching => {
            lang::t(" `Enter` change · `Tab` search the shortcuts · `Esc` stop searching ")
        }
        HelpTab::Shortcuts => lang::t(" `/` search · `Tab` settings · `Esc` close "),
        HelpTab::Settings if on_sounds => {
            lang::t(" `/` search · `Enter` or `Space` use · `Tab` shortcuts · `Esc` close ")
        }
        HelpTab::Settings => {
            lang::t(" `/` search · `Enter` or `Space` change · `Tab` shortcuts · `Esc` close ")
        }
    };
    let block = popup_block(tabs, keys, colors);
    let inner = block.inner(popup);
    frame.render_widget(Cover, popup);
    frame.render_widget(block, popup);
    let [search_row, inner] = Layout::vertical([
        Constraint::Length(u16::from(searching)),
        Constraint::Fill(1),
    ])
    .areas(inner);
    if let Some(query) = &menu.query {
        let width = usize::from(search_row.width);
        frame.render_widget(search_line(query, width, colors), search_row);
    }
    if menu.tab == HelpTab::Shortcuts {
        let query = menu.query.as_deref().unwrap_or_default();
        help::draw(frame, inner, &mut menu.scroll, query, colors);
        menu.drawn = crate::mouse::Popup {
            area: popup,
            tabs: tab_columns,
            list: inner,
            rows: Vec::new(),
        };
        return;
    }

    let check = |on: bool| if on { " [✓] " } else { " [ ] " };
    let dot = |on: bool| if on { " ● " } else { " ○ " };
    let first_theme = SettingsMenu::themes(sounds);
    let last_row = first_theme + themes.list.len() - 1;
    let mut rows = SettingRows {
        listed,
        labels,
        selected: menu.selected,
        // The bar and the scrollbar take a column each.
        room: usize::from(inner.width).saturating_sub(2),
        colors,
        heading: None,
        lines: Vec::new(),
        cursor: (0, 0),
        owners: Vec::new(),
    };
    if rows.listed.is_empty() {
        let none = lang::t(" No settings found. Press `Tab` to look in the shortcuts");
        let muted = Style::new().fg(colors.muted);
        rows.lines.push(Line::from(hint_spans(none, muted, colors)));
    }
    for (i, language) in lang::Lang::ALL.into_iter().enumerate() {
        rows.add(SettingsMenu::LANGUAGE + i, dot(settings.lang() == language));
    }
    let on = check(settings.notifications != Notifications::Off);
    rows.add(SettingsMenu::NOTIFICATIONS, on);
    let shows = match settings.notification_text {
        NotificationText::All => lang::t(" [all] "),
        NotificationText::Chat => lang::t(" [chat] "),
        NotificationText::Nothing => lang::t(" [none] "),
    };
    rows.add(SettingsMenu::NOTIFY_TEXT, shows);
    rows.add(SettingsMenu::CHAT_GAPS, check(settings.chat_gaps));
    rows.add(SettingsMenu::UNREAD_FIRST, check(settings.unread_first));
    let right = check(settings.chat_list_side == Side::Right);
    rows.add(SettingsMenu::LIST_RIGHT, right);
    rows.add(SettingsMenu::BLOCK_GAPS, check(settings.block_gaps));
    let size = match settings.video_note_size {
        VideoNoteSize::Small => lang::t(" [small] "),
        VideoNoteSize::Medium => lang::t(" [medium] "),
        VideoNoteSize::Large => lang::t(" [large] "),
    };
    rows.add(SettingsMenu::VIDEO_SIZE, size);
    let in_popup = check(settings.comments_in_popup);
    rows.add(SettingsMenu::COMMENTS_POPUP, in_popup);
    rows.add(SettingsMenu::CORNERS, check(colors.rounded));
    rows.add(SettingsMenu::PILLS, check(colors.pills));
    rows.add(SettingsMenu::ANIMATIONS, check(settings.animations));
    rows.add(SettingsMenu::AFTER_SEND, check(settings.normal_after_send));
    rows.add(SettingsMenu::WRAP_COMPOSER, check(settings.wrap_composer));
    let takes = check(settings.accept_secret_chats);
    rows.add(SettingsMenu::SECRET_CHATS, takes);
    let sound_rows = SettingsMenu::SOUND_FOCUSED..first_theme;
    if over_ssh && rows.lists_any(sound_rows.clone()) {
        rows.head(SettingsMenu::SOUND_FOCUSED);
        rows.note(lang::t(
            " Not played over SSH: it would play on the other computer",
        ));
    }
    let focused = check(settings.sound_when_focused);
    rows.add(SettingsMenu::SOUND_FOCUSED, focused);
    // The dot marks the sound in use.
    let picked = settings.notification_sound.as_deref();
    rows.add(SettingsMenu::SOUNDS, dot(picked.is_none()));
    for (i, sound) in sounds.list.iter().enumerate() {
        let mark = dot(picked == Some(sound.id.as_str()));
        rows.add(SettingsMenu::SOUNDS + 1 + i, mark);
    }
    if let Some(dir) = sounds.dir.as_ref().filter(|_| rows.lists_any(sound_rows)) {
        rows.lines.push(Line::default());
        rows.note(lang::t(" Your own sounds, WAV or Ogg Opus, go in"));
        rows.note(&short_path(dir));
    }
    let sounds_end = rows.lines.len().saturating_sub(1);
    for (i, theme) in themes.list.iter().enumerate() {
        // The dot marks the theme in use.
        let drawn = rows.add(first_theme + i, dot(theme.id == settings.theme));
        // One that can't be used is dimmed; picking it says why.
        if theme.colors.is_err() {
            for line in &mut rows.lines[drawn] {
                if let Some(label) = line.spans.last_mut() {
                    label.style = label.style.fg(colors.muted);
                }
            }
        }
    }
    let theme_rows = first_theme..last_row + 1;
    if let Some(dir) = themes.dir.as_ref().filter(|_| rows.lists_any(theme_rows)) {
        rows.lines.push(Line::default());
        rows.note(lang::t(" Your own themes go in"));
        rows.note(&short_path(dir));
    }
    let SettingRows {
        lines,
        owners,
        cursor: (cursor, mut cursor_end),
        ..
    } = rows;
    // On the last sound or theme, the lines after it show too.
    if menu.selected == first_theme - 1 {
        cursor_end = sounds_end;
    }
    if menu.selected == last_row {
        cursor_end = lines.len() - 1;
    }

    // Scrolled as little as keeps the cursor in view, with the line above
    // it: the heading, for the first row of a group.
    let rows = usize::from(inner.height);
    let scroll = &mut menu.settings_scroll;
    *scroll = (*scroll).min(cursor.saturating_sub(1));
    if cursor_end >= *scroll + rows {
        *scroll = cursor_end + 1 - rows;
    }
    let max = lines.len().saturating_sub(rows);
    *scroll = (*scroll).min(max);
    frame.render_widget(Paragraph::new(lines).scroll((*scroll as u16, 0)), inner);
    scrollbar(frame, inner, max, *scroll, colors);
    let first = *scroll;
    let rows = (first..first + rows)
        .map(|line| {
            owners
                .iter()
                .find(|(lines, _)| lines.contains(&line))
                .map(|&(_, i)| i)
        })
        .collect();
    menu.drawn = crate::mouse::Popup {
        area: popup,
        tabs: tab_columns,
        list: inner,
        rows,
    };
}

/// A scrollbar down the right of `area`, for a list scrolled `position` rows
/// of the most it can be, `max`. None if it all fits.
fn scrollbar(frame: &mut Frame, area: Rect, max: usize, position: usize, colors: &Colors) {
    if max == 0 {
        return;
    }
    let mut state = ScrollbarState::new(max).position(position);
    frame.render_stateful_widget(
        Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None)
            .thumb_style(colors.accent)
            .track_style(colors.border),
        area,
        &mut state,
    );
}

/// `path` with the home folder written `~`, to keep it short.
fn short_path(path: &std::path::Path) -> String {
    let path = match dirs::home_dir().and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => std::path::Path::new("~").join(rest),
        None => path.to_path_buf(),
    };
    text::clean(&path.display().to_string())
}

/// Rows one line of a [`Confirm`] may wrap onto: enough for a sentence, while
/// a sender's long name or link text can't push what follows out of the
/// popup. tuigram's own warnings take as many as they need.
const CONFIRM_LINE_ROWS: usize = 3;

/// Columns a [`Confirm`]'s site gets at least: less could leave only the end
/// of its host in sight.
const MIN_SITE: usize = 20;

/// The "are you sure" popup over the message pane, or the whole window where
/// that's too small, for a file that could run code, a link that hides where
/// it goes, a chat to join, a bot's web app or a proxy. Long lines wrap, so a
/// warning is read in full; in a window too small for that, it asks for a
/// bigger one instead. `refused`: `y` could only say what it asks about
/// can't be sent.
fn draw_confirm(frame: &mut Frame, area: Rect, confirm: &Confirm, refused: bool, colors: &Colors) {
    let cancel = format!("`Esc` {} ", lang::t("cancel"));
    let width = confirm_width(area, confirm);
    let (lines, keys) = match confirm_lines(area, confirm, colors) {
        Some(lines) if refused => (lines, format!(" {cancel}")),
        Some(lines) => {
            let keys = format!(" `y` {} · {cancel}", confirm.action.verb());
            // Cut to fit, it would lose its start: the `y`.
            let fits = hint_width(&keys) + 2 <= usize::from(width);
            let short = || " `y` · `Esc` ".to_string();
            (lines, if fits { keys } else { short() })
        }
        None => {
            let text = lang::t("Make the window bigger to read all of this.");
            let rows = confirm_rows(text, confirm_room(width), usize::MAX);
            let lines = rows.into_iter().map(|row| Line::from(format!(" {row}")));
            (lines.collect(), format!(" {cancel}"))
        }
    };
    let border = match confirm.badge {
        Some(Badge::Scam | Badge::Fake) => colors.error,
        _ => colors.warning,
    };
    // A file's name keeps its end: the extension says what would open.
    let title = format!(" {} ", truncate_start(&confirm.title, confirm_room(width)));
    let block = popup_block(title, &keys, colors).border_style(Style::new().fg(border));
    let popup = center(area, width, lines.len() as u16 + 2);
    frame.render_widget(Cover, popup);
    frame.render_widget(Paragraph::new(lines).block(block), popup);
}

/// Wide enough for "The text says: ", so what follows lines up.
const CONFIRM_LABEL: usize = 15;

/// How far in a sender's words are under their label, where little of them
/// would fit after it: the site's own rows aren't set in at all.
const UNDER_LABEL: usize = 4;

/// What Telegram says about the chat a [`Confirm`] is about.
fn confirm_verdict(badge: Badge) -> &'static str {
    match badge {
        Badge::Scam => lang::t("Telegram marks it as a SCAM"),
        Badge::Fake => lang::t("Telegram marks it as FAKE: it poses as someone else"),
        Badge::Official => lang::t("Verified by Telegram ✓"),
    }
}

/// [`confirm_verdict`] on rows of its own, a warning in the error color.
fn verdict_lines(badge: Badge, room: usize, colors: &Colors) -> Vec<Line<'static>> {
    let style = match badge {
        Badge::Scam | Badge::Fake => Style::new().fg(colors.error).bold(),
        Badge::Official => Style::new().fg(colors.accent),
    };
    confirm_rows(confirm_verdict(badge), room, usize::MAX)
        .into_iter()
        .map(|row| Line::styled(format!(" {row}"), style))
        .collect()
}

/// Columns a [`Confirm`] takes in `area`.
fn confirm_width(area: Rect, confirm: &Confirm) -> u16 {
    let site = confirm.site.as_ref();
    let longest = confirm
        .lines
        .iter()
        .map(|l| l.width())
        .chain(confirm.badge.map(|b| confirm_verdict(b).width()))
        .chain(site.map(|site| CONFIRM_LABEL + site.host.width()))
        .chain([confirm.title.width() + 2])
        .max()
        .unwrap_or(0);
    let keys = format!(
        " `y` {} · `Esc` {} ",
        confirm.action.verb(),
        lang::t("cancel")
    );
    let wanted = (longest + 4).max(hint_width(&keys) + 2).max(40);
    wanted.min(usize::from(area.width)) as u16
}

/// Columns of a [`Confirm`]'s words, within the border and a margin.
fn confirm_room(width: u16) -> usize {
    usize::from(width.saturating_sub(4))
}

/// All a [`Confirm`] says, or `None` if `area` is too small for it.
fn confirm_lines(area: Rect, confirm: &Confirm, colors: &Colors) -> Option<Vec<Line<'static>>> {
    let room = confirm_room(confirm_width(area, confirm));
    let mut lines: Vec<Line> = Vec::new();
    // What Telegram says about the chat goes first, on a line of its own,
    // so a long name can't push it out of sight or pose as it.
    if let Some(badge) = confirm.badge {
        lines.extend(verdict_lines(badge, room, colors));
    }
    let mut site = site_lines(confirm, room).into_iter();
    for (i, line) in confirm.lines.iter().enumerate() {
        // By a site, a sender's words come after a label: those that wrap
        // stay under themselves, where they can't pose as the site's row.
        let senders = i < confirm.action.lines_from_elsewhere();
        let labeled = (senders && confirm.site.is_some())
            .then(|| line.char_indices().nth(CONFIRM_LABEL))
            .flatten();
        let (label, rest) = line.split_at(labeled.map_or(0, |(at, _)| at));
        // The other lines are tuigram's own warnings: never cut.
        let most = match senders {
            true => CONFIRM_LINE_ROWS,
            false => usize::MAX,
        };
        let mut lead = label.to_string();
        let beside = room.saturating_sub(label.width());
        if !label.is_empty() && beside < rest.width().min(MIN_SITE) {
            lines.push(Line::from(format!(" {label}")));
            lead = " ".repeat(UNDER_LABEL);
        }
        for row in confirm_rows(rest, room.saturating_sub(lead.width()), most) {
            lines.push(Line::from(format!(" {lead}{row}")));
            lead = " ".repeat(lead.width());
        }
        if i == 0 {
            lines.extend(site.by_ref());
        }
    }
    lines.extend(site);
    let fits =
        lines.len() + 2 <= usize::from(area.height) && (confirm.site.is_none() || room >= MIN_SITE);
    fits.then_some(lines)
}

/// The site a [`Confirm`] is about, right after what the text says. It keeps
/// its end: a long host can only hide the part a sender made up. Where little
/// of it would fit after its label, it takes the row under it.
fn site_lines(confirm: &Confirm, room: usize) -> Vec<Line<'static>> {
    let Some(site) = &confirm.site else {
        return Vec::new();
    };
    let beside = room.saturating_sub(CONFIRM_LABEL);
    let mut rows = if beside < site.host.width().min(MIN_SITE) {
        vec![site.label.to_string(), truncate_start(&site.host, room)]
    } else {
        let host = truncate_start(&site.host, beside);
        vec![format!("{:<CONFIRM_LABEL$}{host}", site.label)]
    };
    // Browsers show other scripts' letters as such, so a look-alike host can
    // pass for a familiar one. Apart from the host, which it could push out.
    if !site.host.is_ascii() {
        let note = lang::t("(has non-Latin letters)");
        rows.extend(confirm_rows(note, room, usize::MAX));
    }
    rows.into_iter()
        .map(|row| Line::from(format!(" {row}")))
        .collect()
}

/// `line` wrapped to `room` columns, on at most `most` rows, the last ending
/// in `…` if that cut it.
fn confirm_rows(line: &str, room: usize, most: usize) -> Vec<String> {
    let room = room.max(1);
    let mut rows: Vec<String> = messages::wrap(line, room)
        .into_iter()
        .map(|(row, _)| row)
        .collect();
    if rows.len() > most {
        rows.truncate(most);
        if let Some(last) = rows.last_mut() {
            while last.width() + 1 > room && last.pop().is_some() {}
            last.push('…');
        }
    }
    rows
}

/// The popup Enter opens on a bot's message: the message on a line, then
/// its buttons as the bot laid them out, a row of the popup for each row of
/// buttons, then the message's file and links. Buttons that can't be pressed
/// here are greyed out. Under them, what Enter does, in full: a button's
/// words are cut to fit, and a reply button sends all of its own.
/// `refused`: why the button's words can't be sent, all that Enter would say.
fn draw_buttons(
    frame: &mut Frame,
    area: Rect,
    menu: &ButtonMenu,
    refused: Option<String>,
    colors: &Colors,
) {
    let widest = menu
        .rows
        .iter()
        .map(|row| row.iter().map(|b| b.label.width() + 3).sum::<usize>())
        .chain([menu.snippet.width().min(60) + 3])
        .max()
        .unwrap_or(0);
    let width = ((widest + 4).clamp(36, 76) as u16).min(area.width);
    let keys_off: &[&str] = if refused.is_some() { &["`Enter`"] } else { &[] };
    let does = || menu.current().map_or(String::new(), |b| b.describe());
    let about = refused.unwrap_or_else(does);
    let about = messages::wrap(&about, usize::from(width.saturating_sub(5)).max(1));
    let about_rows = about.len().min(MAX_ABOUT_ROWS) as u16;
    // Borders, the message and a gap, the buttons, a gap and what Enter does.
    let height = (menu.rows.len() as u16 + 5 + about_rows).min(area.height);
    let popup = center(area, width, height);
    let (title, keys) = if menu.reply {
        (
            lang::t(" Reply buttons "),
            lang::t(" `Enter` send · `Esc` close "),
        )
    } else {
        (
            lang::t(" Buttons "),
            lang::t(" `Enter` press · `Esc` close "),
        )
    };
    let keys = without_keys(keys, keys_off);
    let block = popup_block(title, &keys, colors);
    let inner = block.inner(popup);
    frame.render_widget(Cover, popup);
    frame.render_widget(block, popup);

    let [snippet, _, list, _, below] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
        Constraint::Length(about_rows),
    ])
    .areas(inner);
    frame.render_widget(
        Line::from(vec![
            Span::from(" ▎ ").fg(colors.accent),
            Span::from(truncate(
                &menu.snippet,
                (inner.width as usize).saturating_sub(3),
            )),
        ]),
        snippet,
    );
    // The last row says there's more, rather than cutting it off silently.
    let more = about.len() > MAX_ABOUT_ROWS;
    let lines: Vec<Line> = about
        .into_iter()
        .take(MAX_ABOUT_ROWS)
        .enumerate()
        .map(|(i, (line, _))| {
            let line = if more && i + 1 == MAX_ABOUT_ROWS {
                format!("{line} …")
            } else {
                line
            };
            Line::from(format!(" {line}")).fg(colors.subtle)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), below);
    // Scrolled so the cursor's row shows.
    let shown = usize::from(list.height).max(1);
    let first = (menu.row + 1).saturating_sub(shown);
    let cells = Rect {
        x: list.x + 1,
        width: list.width.saturating_sub(2),
        ..list
    };
    for (i, row) in menu.rows.iter().enumerate().skip(first).take(shown) {
        let area = Rect {
            y: cells.y + (i - first) as u16,
            height: 1,
            ..cells
        };
        let look = |j, button: &crate::buttons::Button| {
            let muted = Style::new().fg(colors.muted);
            if (i, j) == (menu.row, menu.col) {
                let on = Style::new().fg(colors.bg).bg(colors.accent).bold();
                (on, on)
            } else if button.works() {
                (muted, Style::new().fg(colors.fg))
            } else {
                (muted, muted)
            }
        };
        let spans = messages::button_row(row, area.width.into(), Style::new(), look);
        frame.render_widget(Line::from(spans), area);
    }
}

/// Rows under the bot button popup's buttons for what Enter does.
const MAX_ABOUT_ROWS: usize = 6;

/// The `P` popup: the message, then how to pin it.
fn draw_pin(frame: &mut Frame, area: Rect, menu: &PinMenu, colors: &Colors) {
    let rows = menu.choices.len().max(1) as u16;
    let width = ((menu.snippet.width() + 6).clamp(40, 60) as u16).min(area.width);
    // Borders, the message and a gap, then the choices.
    let popup = center(area, width, rows + 4);
    let block = popup_block(
        lang::t(" Pin message "),
        lang::t(" `Enter` pin · `Esc` cancel "),
        colors,
    );
    let inner = block.inner(popup);
    frame.render_widget(Cover, popup);
    frame.render_widget(block, popup);

    let [message, _, list] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
    ])
    .areas(inner);
    let text_width = (inner.width as usize).saturating_sub(3);
    frame.render_widget(
        Line::from(vec![
            Span::from(" ▎ ").fg(colors.accent),
            Span::from(truncate(&menu.snippet, text_width)),
        ]),
        message,
    );
    if menu.choices.is_empty() {
        let checking = lang::t(" Checking…");
        frame.render_widget(Line::from(checking).fg(colors.muted), list);
        return;
    }
    let choice_width = (inner.width as usize).saturating_sub(3);
    let items: Vec<ListItem> = menu
        .choices
        .iter()
        .enumerate()
        .map(|(i, &choice)| {
            let bar = if i == menu.selected {
                Span::from("▌").fg(colors.accent)
            } else {
                Span::from(" ")
            };
            ListItem::new(Line::from(vec![
                bar,
                Span::from(format!("{} ", i + 1)).fg(colors.muted),
                Span::from(truncate(&menu.label(choice), choice_width)),
            ]))
        })
        .collect();
    frame.render_stateful_widget(
        List::new(items).highlight_style(Style::new().bg(colors.selection)),
        list,
        &mut ListState::default().with_selected(Some(menu.selected)),
    );
}

/// The `:timer` popup: how long messages in a secret chat last once seen,
/// the one it has marked.
fn draw_timer(
    frame: &mut Frame,
    area: Rect,
    menu: &TimerMenu,
    with: &str,
    current: i32,
    colors: &Colors,
) {
    let about = lang::t(" New messages disappear this long after they're seen.");
    let rows = (menu.choices.len() as u16).min(area.height.saturating_sub(4).max(1));
    let width = (about.width() as u16 + 2).min(area.width);
    let popup = center(area, width, rows + 4);
    // Which chat it changes, as the popup can be over another. Room for
    // the borders and the space after the name.
    let what = lang::t(" Self-destruct timer · ");
    let title = format!(
        "{what}{} ",
        truncate(with, usize::from(width).saturating_sub(what.width() + 3))
    );
    let keys = lang::t(" `Enter` set · `Esc` cancel ");
    let block = popup_block(title, keys, colors);
    let inner = block.inner(popup);
    frame.render_widget(Cover, popup);
    frame.render_widget(block, popup);
    let [about_row, _, list] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
    ])
    .areas(inner);
    frame.render_widget(Line::from(about).fg(colors.subtle), about_row);
    let items: Vec<ListItem> = menu
        .choices
        .iter()
        .enumerate()
        .map(|(i, &seconds)| {
            let bar = if i == menu.selected {
                Span::from("▌").fg(colors.accent)
            } else {
                Span::from(" ")
            };
            // The dot marks the timer the chat has.
            let mark = if seconds == current { "● " } else { "○ " };
            ListItem::new(Line::from(vec![
                bar,
                Span::from(mark).fg(colors.accent),
                Span::from(secret::timer_words(seconds)),
            ]))
        })
        .collect();
    frame.render_stateful_widget(
        List::new(items).highlight_style(Style::new().bg(colors.selection)),
        list,
        &mut ListState::default().with_selected(Some(menu.selected)),
    );
}

/// The `m` popup: the chat, under what Telegram says about it as a
/// [`Confirm`] has it, then how long to mute it for.
fn draw_mute(frame: &mut Frame, area: Rect, menu: &MuteMenu, chats: &Chats, colors: &Colors) {
    let title = lang::t(" Mute notifications ");
    let keys = lang::t(" `Enter` mute · `Esc` cancel ");
    let badge = chats.badge(menu.chat_id);
    let name = crate::messages::one_line(chats.title(menu.chat_id).unwrap_or_default());
    // Wide enough for the whole name: two chats' may differ only at the end.
    let longest = [
        title.width(),
        hint_width(keys),
        name.width(),
        badge.map_or(0, |b| confirm_verdict(b).width()),
    ];
    let wanted = longest.into_iter().max().unwrap_or(0) + 4;
    let width = wanted.max(36).min(usize::from(area.width)) as u16;
    let room = confirm_room(width);
    // Rows left by the borders and one choice. The name takes the last of
    // them: Enter mutes that chat, wherever the list's cursor went since.
    let about_rows = usize::from(area.height).saturating_sub(3);
    let mut lines = Vec::new();
    if let Some(badge) = badge {
        lines.extend(verdict_lines(badge, room, colors));
        lines.truncate(about_rows.saturating_sub(1));
    }
    lines.push(Line::from(format!(" {}", truncate(&name, room))).bold());
    lines.push(Line::default());
    let rows = MUTE_FOR.len() as u16;
    let popup = center(area, width, lines.len() as u16 + rows + 2);
    let block = popup_block(title, keys, colors);
    let inner = block.inner(popup);
    frame.render_widget(Cover, popup);
    frame.render_widget(block, popup);
    // The choice under the cursor always shows: Enter would mute by it.
    let [about, list] =
        Layout::vertical([Constraint::Length(lines.len() as u16), Constraint::Min(1)]).areas(inner);
    frame.render_widget(Paragraph::new(lines), about);
    let items: Vec<ListItem> = MUTE_FOR
        .iter()
        .enumerate()
        .map(|(i, &(_, words))| {
            let bar = if i == menu.selected {
                Span::from("▌").fg(colors.accent)
            } else {
                Span::from(" ")
            };
            ListItem::new(Line::from(vec![bar, Span::from(lang::t(words))]))
        })
        .collect();
    frame.render_stateful_widget(
        List::new(items).highlight_style(Style::new().bg(colors.selection)),
        list,
        &mut ListState::default().with_selected(Some(menu.selected)),
    );
}

/// The `:key` popup: the picture Telegram's apps draw from a secret chat's
/// key, two columns a pixel so it's square, with the key in numbers beside
/// it, and what to do with them.
fn draw_key(frame: &mut Frame, area: Rect, key: &KeyView, colors: &Colors) {
    let Some(picture) = secret::key_picture(&key.hash) else {
        return;
    };
    let hex = secret::key_hex(&key.hash);
    let picture_cols = secret::KEY_SIDE as u16 * 2;
    let hex_cols = hex.iter().map(|l| l.width()).max().unwrap_or(0) as u16;
    // The numbers beside the picture, or under it where that's too wide;
    // with margins and borders.
    let beside = 1 + picture_cols + 3 + hex_cols + 1 + 2;
    let side = area.width >= beside;
    let width = if side {
        beside
    } else {
        1 + picture_cols.max(hex_cols) + 1 + 2
    };
    let text_width = usize::from(width.saturating_sub(4)).max(1);
    let about = lang::f(
        "If {name} sees the same picture in this chat on their device, nobody can read it \
         but the two of you.",
        &[("name", &key.with)],
    );
    let about = messages::wrap(&about, text_width);
    let art_rows = secret::KEY_SIDE as u16 + if side { 0 } else { 1 + hex.len() as u16 };
    let height = art_rows + about.len() as u16 + 3;
    // Part of the key can't be compared, and would pass for all of it.
    if width > area.width || height > area.height {
        let text = lang::t(" Make the window bigger to compare the key.");
        let popup = center(area, (text.width() as u16 + 3).min(area.width), 3);
        let block = popup_block(
            lang::t(" Encryption key "),
            lang::t(" `Enter` close "),
            colors,
        );
        frame.render_widget(Cover, popup);
        frame.render_widget(Paragraph::new(text).block(block), popup);
        return;
    }
    let popup = center(area, width, height);
    let title = format!(
        " {} · {} ",
        lang::t("Encryption key"),
        truncate(&key.with, text_width / 2)
    );
    let block = popup_block(title, lang::t(" `Enter` close "), colors);
    let inner = block.inner(popup);
    frame.render_widget(Cover, popup);
    frame.render_widget(block, popup);
    let [art, _, words] = Layout::vertical([
        Constraint::Length(art_rows),
        Constraint::Length(1),
        Constraint::Fill(1),
    ])
    .areas(inner);
    let mut lines: Vec<Line> = picture
        .iter()
        .enumerate()
        .map(|(row, pixels)| {
            let mut spans = vec![Span::from(" ")];
            spans.extend(pixels.iter().map(|&pixel| {
                let (r, g, b) = secret::KEY_COLORS[usize::from(pixel)];
                Span::from("  ").bg(ratatui::style::Color::Rgb(r, g, b))
            }));
            if side && let Some(numbers) = hex.get(row) {
                spans.push(Span::from(format!("   {numbers}")));
            }
            Line::from(spans)
        })
        .collect();
    if !side {
        lines.push(Line::default());
        lines.extend(hex.iter().map(|numbers| Line::from(format!(" {numbers}"))));
    }
    frame.render_widget(Paragraph::new(lines), art);
    let about: Vec<Line> = about
        .into_iter()
        .map(|(line, _)| Line::from(format!(" {line}")).fg(colors.subtle))
        .collect();
    frame.render_widget(Paragraph::new(about), words);
}

/// The `gp` popup: the chat's pinned messages, newest first, each with who
/// sent it and when.
fn draw_pinned(
    frame: &mut Frame,
    area: Rect,
    menu: &PinnedMenu,
    open: &OpenChat,
    names: &messages::Names,
    colors: &Colors,
) {
    let width = 64.min(area.width);
    let rows = (open.pinned.len() as u16).min(area.height.saturating_sub(2));
    let popup = center(area, width, rows + 2);
    let title = format!(" {} ({}) ", lang::t("Pinned messages"), open.pinned.len());
    let keys = lang::t(" `Enter` go to · `P` unpin · `Esc` close ");
    let block = popup_block(title, keys, colors);
    let inner = block.inner(popup);
    let row = menu.row(&open.pinned);
    frame.render_widget(Cover, popup);
    frame.render_widget(block, popup);

    let items: Vec<ListItem> = open
        .pinned
        .iter()
        .enumerate()
        .map(|(i, pinned)| {
            let bar = if Some(i) == row {
                Span::from("▌").fg(colors.accent)
            } else {
                Span::from(" ")
            };
            let who = truncate(&names.author(pinned.sender, pinned.outgoing), 16);
            let when = day_of(pinned.date);
            let head = format!("{who} · {when}  ");
            let room = (inner.width as usize).saturating_sub(1 + head.width());
            ListItem::new(Line::from(vec![
                bar,
                Span::from(head).fg(colors.muted),
                Span::from(truncate(&pinned.snippet, room)),
            ]))
        })
        .collect();
    frame.render_stateful_widget(
        List::new(items).highlight_style(Style::new().bg(colors.selection)),
        inner,
        &mut ListState::default().with_selected(row),
    );
}

/// The media browser: every match of a `/` search with `has:`, in one
/// list. New pages stream in while it's open. A photo or video search
/// shows a grid of the previews instead, where the terminal draws photos.
fn draw_media(frame: &mut Frame, area: Rect, app: &mut App, colors: &Colors) {
    let grid = app.media_menu.as_ref().is_some_and(|m| m.wants_grid()) && app.images.draws_photos();
    let names = messages::Names {
        users: &app.users,
        chats: &app.chats,
    };
    let columns = app.media_columns;
    let Some(menu) = &mut app.media_menu else {
        return;
    };
    if grid {
        draw_media_grid(frame, area, menu, &mut app.images, &names, columns, colors);
        return;
    }
    let width = 64.min(area.width);
    let rows = (menu.rows.len() as u16).clamp(1, area.height.saturating_sub(2));
    let popup = center(area, width, rows + 2);
    let count = media_count(menu);
    let title = format!(" {} ({count}) ", menu.query);
    let keys = lang::t(" `Enter` go to · `O` show file · `Esc` close ");
    let block = popup_block(title, keys, colors);
    let inner = block.inner(popup);
    frame.render_widget(Cover, popup);
    frame.render_widget(block, popup);
    if menu.rows.is_empty() {
        draw_media_empty(frame, inner, menu, colors);
        return;
    }
    let items: Vec<ListItem> = menu
        .rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let bar = if i == menu.selected {
                Span::from("▌").fg(colors.accent)
            } else {
                Span::from(" ")
            };
            let who = truncate(&names.author(row.sender, row.outgoing), 16);
            let when = day_of(row.date);
            let head = format!("{who} · {when}  ");
            let room = (inner.width as usize).saturating_sub(3 + head.width());
            ListItem::new(Line::from(vec![
                bar,
                Span::from(head).fg(colors.muted),
                Span::from(if row.downloaded { "✓ " } else { "  " }).fg(colors.accent),
                Span::from(truncate(&row.label, room)),
            ]))
        })
        .collect();
    frame.render_stateful_widget(
        List::new(items).highlight_style(Style::new().bg(colors.selection)),
        inner,
        &mut ListState::default().with_selected(Some(menu.selected)),
    );
}

/// How many matches a media browser has, for its title: TDLib's count, or
/// what came in so far, with an ellipsis while more pages may.
fn media_count(menu: &search::MediaMenu) -> String {
    if menu.total >= 0 {
        menu.total.to_string()
    } else if menu.done {
        menu.rows.len().to_string()
    } else {
        format!("{}…", menu.rows.len())
    }
}

/// "2 Oct" for a unix time this year, "2 Oct 2025" for one before.
pub(super) fn day_of(date: i32) -> String {
    use chrono::Datelike;
    let Some(at) = chrono::TimeZone::timestamp_opt(&chrono::Local, i64::from(date), 0).single()
    else {
        return String::new();
    };
    match at.year() == chrono::Local::now().year() {
        true => lang::day_month(&at),
        false => lang::day_month_year(&at),
    }
}

/// What an empty media browser says instead of its rows: why the search
/// failed, that it's still going, or that nothing matched.
fn draw_media_empty(frame: &mut Frame, area: Rect, menu: &search::MediaMenu, colors: &Colors) {
    let text = if let Some(why) = &menu.error {
        format!(" {why} ")
    } else if menu.loading {
        lang::t(" Searching… ").into()
    } else {
        lang::t(" Nothing found ").into()
    };
    frame.render_widget(Paragraph::new(text).fg(colors.muted), area);
}

/// Rows of a media grid cell's picture, where the window has room. A cell
/// is a gap above its picture, then the picture.
const MEDIA_IMAGE_ROWS: u16 = 8;
/// Rows of cells the grid shows at most, on a window high enough.
const MEDIA_MAX_GRID_ROWS: u16 = 4;

/// A photo or video search's matches as a grid of their previews: the
/// newest at the top left, the oldest at the bottom right of the last
/// page. The page is the cursor's: turning it snaps to whole pages. The
/// cursor sits on the selection color under its cell; a cell whose
/// picture hasn't come yet, or never will, says what it holds instead,
/// and the line under the grid names the match the cursor is on.
fn draw_media_grid(
    frame: &mut Frame,
    area: Rect,
    menu: &mut search::MediaMenu,
    images: &mut Images,
    names: &messages::Names,
    columns: usize,
    colors: &Colors,
) {
    // Kitty draws a picture whole from its first cell, unclipped: in a short
    // window it's made smaller, never cut by the grid's edge.
    let image_rows = MEDIA_IMAGE_ROWS.min(area.height.saturating_sub(4)).max(1);
    let slot_rows = image_rows + 1;
    // A cell's picture is about as wide as it's tall in pixels, like the
    // sticker panel's.
    let font = images.font_size();
    let (fw, fh) = (f32::from(font.width.max(1)), f32::from(font.height.max(1)));
    let cols = ((f32::from(image_rows) * fh / fw).round() as u16).clamp(4, 12);
    // A column either side of a picture, for the cursor's color.
    let slot_cols = cols + 2;
    let columns = columns
        .clamp(search::GRID_MIN_COLUMNS, search::GRID_MAX_COLUMNS)
        .min(usize::from(
            (area.width.saturating_sub(2) / slot_cols).max(1),
        ));
    let grid_rows = ((area.height.saturating_sub(4)) / slot_rows).clamp(1, MEDIA_MAX_GRID_ROWS);
    // The window keeps its size however many matches are in or stream in.
    let width = (columns as u16 * slot_cols + 2).min(area.width);
    let height = (grid_rows * slot_rows + 3).min(area.height);
    let popup = center(area, width, height);

    let page_size = columns * usize::from(grid_rows);
    menu.grid_columns = columns;
    menu.grid_page = page_size;
    let (page, pages) = menu.page();

    let count = media_count(menu);
    let title = format!(" {} ({count}) · {page}/{pages} ", menu.query);
    let keys = lang::t(" `Enter` go to · `O` show file · `-`/`=` columns · `Esc` close ");
    let block = popup_block(title, keys, colors);
    let inner = block.inner(popup);
    frame.render_widget(Cover, popup);
    frame.render_widget(block, popup);
    if menu.rows.is_empty() {
        draw_media_empty(frame, inner, menu, colors);
        return;
    }
    let [grid, detail] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(inner);

    let first = menu.selected / page_size * page_size;
    for (i, row) in menu.rows.iter().enumerate().skip(first).take(page_size) {
        let (r, c) = ((i - first) / columns, (i - first) % columns);
        let slot = Rect {
            x: grid.x + c as u16 * slot_cols,
            y: grid.y + r as u16 * slot_rows + 1,
            width: slot_cols,
            height: image_rows,
        }
        .intersection(grid);
        if i == menu.selected {
            frame
                .buffer_mut()
                .set_style(slot, Style::new().bg(colors.selection));
        }
        let picture = Rect {
            x: slot.x + 1,
            width: cols.min(slot.width.saturating_sub(1)),
            ..slot
        };
        // Only whole: a window too narrow for its cell would cut it.
        if let Some(preview) = &row.preview
            && (picture.width, picture.height) == (cols, image_rows)
        {
            images.want(preview, cols, image_rows, row.round);
            let at = ratatui_image::sliced::SignedPosition::from((0, 0));
            if images.draw(frame, picture, at, |i| {
                i.get(preview, cols, image_rows, row.round)
            }) {
                continue;
            }
        }
        // No picture (yet, or this match has none): say what it holds.
        let middle = Rect {
            y: picture.y + picture.height / 2,
            height: 1.min(picture.height),
            ..picture
        };
        let text = truncate(&row.label, usize::from(picture.width));
        frame.render_widget(Paragraph::new(text).fg(colors.muted).centered(), middle);
    }

    // The match the cursor is on, under the grid.
    if let Some(row) = menu.current() {
        let who = names.author(row.sender, row.outgoing);
        let when = day_of(row.date);
        let got = if row.downloaded { "✓ " } else { "" };
        let line = format!(" {got}{who} · {when} · {}", row.label);
        let room = usize::from(detail.width.saturating_sub(1));
        frame.render_widget(
            Paragraph::new(truncate(&line, room)).fg(colors.muted),
            detail,
        );
    }
}

/// A bot's alert, answering a button: its words, wrapped, until Enter.
fn draw_notice(frame: &mut Frame, area: Rect, notice: &Notice, colors: &Colors) {
    let width = 56.min(area.width);
    let text_width = usize::from(width.saturating_sub(4)).max(1);
    let lines: Vec<Line> = messages::wrap(&notice.text, text_width)
        .into_iter()
        .take(usize::from(area.height.saturating_sub(4)).max(1))
        .map(|(line, _)| Line::from(format!(" {line}")))
        .collect();
    let height = (lines.len() as u16 + 2).min(area.height);
    let popup = center(area, width, height);
    let title = format!(" {} ", truncate(&notice.title, text_width));
    let block = popup_block(title, " `Enter` OK ", colors);
    frame.render_widget(Cover, popup);
    frame.render_widget(Paragraph::new(lines).block(block), popup);
}

/// A popup's frame: accent border and its own background, so it stands out
/// from what's underneath. Callers draw `Cover` first.
fn popup_block<'a>(title: impl Into<Line<'a>>, keys: &'a str, colors: &Colors) -> Block<'a> {
    bordered(colors)
        .title(title)
        .title_bottom(
            Line::from(hint_spans(keys, Style::new().fg(colors.muted), colors)).right_aligned(),
        )
        .border_style(Style::new().fg(colors.accent))
        .style(popup_style(colors))
}

/// The "what to open" or "what to copy" popup, centered over the message pane.
fn draw_menu(frame: &mut Frame, area: Rect, menu: &PickMenu, colors: &Colors) {
    let longest = menu
        .targets
        .iter()
        .map(|t| match t {
            // The label, then how the message starts.
            Target::Text(text) => t.label().width() + 2 + crate::messages::one_line(text).width(),
            _ => t.label().width(),
        })
        .max()
        .unwrap_or(0);
    let (title, keys) = match menu.action {
        MenuAction::Open => (
            lang::t(" Open "),
            lang::t(" `Enter` open · `1-9` pick · `Esc` close "),
        ),
        MenuAction::Copy => (
            lang::t(" Copy "),
            lang::t(" `Enter` copy · `1-9` pick · `Esc` close "),
        ),
    };
    // Room for borders, the bar and the "1 " shortcut, within the pane, and
    // for the keys.
    let width = (longest as u16 + 6)
        .max(hint_width(keys) as u16 + 2)
        .min(area.width.saturating_sub(4))
        .max(36.min(area.width));
    let popup = center(area, width, menu.targets.len() as u16 + 2);
    let block = popup_block(title, keys, colors);
    let text_width = (block.inner(popup).width as usize).saturating_sub(3);

    let items: Vec<ListItem> = menu
        .targets
        .iter()
        .enumerate()
        .map(|(i, target)| {
            let bar = if i == menu.selected {
                Span::from("▌").fg(colors.accent)
            } else {
                Span::from(" ")
            };
            let shortcut = if i < 9 {
                format!("{} ", i + 1)
            } else {
                "  ".into()
            };
            let label = target.label();
            let mut line = vec![
                bar,
                Span::from(shortcut).fg(colors.muted),
                Span::from(truncate(label, text_width)),
            ];
            // The whole message is easier to recognize by how it starts.
            if let Target::Text(text) = target {
                let room = text_width.saturating_sub(label.width() + 2);
                line.push(
                    Span::from(format!(
                        "  {}",
                        truncate(&crate::messages::one_line(text), room)
                    ))
                    .fg(colors.subtle),
                );
            }
            ListItem::new(Line::from(line))
        })
        .collect();
    let list = List::new(items)
        .block(block)
        .highlight_style(Style::new().bg(colors.selection));
    // Clear first: the popup must cover text and photos underneath.
    frame.render_widget(Cover, popup);
    frame.render_stateful_widget(
        list,
        popup,
        &mut ListState::default().with_selected(Some(menu.selected)),
    );
}

/// The keys that start a message, and the kinds each can send: none is
/// hinted where all of its kinds are refused.
const READING_KEYS: &[(&str, &[What])] = &[
    ("`i`", What::WRITTEN),
    ("`r`", What::WRITTEN),
    ("`a`", What::ATTACHED),
    ("`p`", What::WRITTEN),
    ("`V`", &[What::Voice]),
];
/// The same in Insert mode.
const WRITING_KEYS: &[(&str, &[What])] = &[("`Tab`", &[What::Extra]), ("`Ctrl-v`", What::ATTACHED)];

/// The same in the lists of chats and topics, whose other keys aren't
/// about sending.
const LIST_KEYS: &[(&str, &[What])] = &[("`i`", What::WRITTEN)];

/// Why the words that the button under the button popup's cursor sends can't
/// be sent there now.
fn button_refused(app: &App) -> Option<String> {
    let menu = app.button_menu.as_ref()?;
    let sends = matches!(menu.current()?.press, Press::Send(_));
    sends.then(|| app.cant_send(menu.chat_id, &[What::Text]))?
}

/// Enter could only say why what's under it can't be sent: in `:scheduled`,
/// the forward picker, the button popup, the sticker panel or while writing,
/// where it saves an edit all the same.
fn enter_refused(app: &App) -> bool {
    if app.picker.is_some() {
        return app.forward_refused().is_some();
    }
    if let Some(menu) = &app.scheduled_menu {
        return app.cant_send(menu.chat_id, What::EVERY).is_some();
    }
    if app.popup_over_comments() || !app.focus.is_insert() {
        return button_refused(app).is_some();
    }
    match &app.stickers {
        Some(panel) => app.cant_send(panel.chat_id, &[What::Extra]).is_some(),
        None => {
            let editing = app.focused().is_some_and(|o| o.editing.is_some());
            !editing && app.cant_send_written().is_some()
        }
    }
}

/// Key hints without those of `keys`, each written with its backticks.
fn without_keys(hints: &str, keys: &[&str]) -> String {
    let text = hints.trim_start();
    let margin = &hints[..hints.len() - text.len()];
    let kept: Vec<&str> = (text.split(" · "))
        .filter(|hint| !keys.iter().any(|key| hint.starts_with(key)))
        .collect();
    format!("{margin}{}", kept.join(" · "))
}

/// What a composer writes: a chat's messages or a post's comments, and
/// whom they go out as, when it isn't you.
struct Writes {
    pane: Pane,
    sends_as: Option<SendsAs>,
    /// Why nothing can be written, said in place of the text.
    barred: Option<String>,
    /// Whether stickers can go there, for Tab's hint.
    stickers: bool,
}

/// The box messages are written in, under the messages of `open`. While
/// replying, a bar at its top says which message the reply answers, and
/// files to send are listed under it, after a picture of each photo.
/// `covered`: a popup may be over it.
#[allow(clippy::too_many_arguments)]
fn draw_composer(
    frame: &mut Frame,
    open: &mut OpenChat,
    writes: Writes,
    names: &messages::Names,
    area: Rect,
    insert: bool,
    recording: Option<std::time::Duration>,
    images: &mut Images,
    covered: bool,
    colors: &Colors,
) {
    // Text starts a column in, in line with the message bubbles above.
    // While a voice message is recording, the frame says so in red.
    let mut block = bordered(colors)
        .border_style(if recording.is_some() {
            Style::new().fg(colors.warning)
        } else {
            border(insert, colors)
        })
        .padding(Padding::horizontal(1));
    // Where it matters most what kind of chat it is: what you write goes
    // only to the other person's device, or into Telegram's cloud.
    let mut title = vec![Span::from(" ")];
    if names.chats.is_secret(open.chat_id) {
        title.extend(lock_spans(colors));
        title.push(Span::from(lang::t("secret chat ")).fg(colors.secret));
    }
    // As the group, as Telegram says, for its anonymous admins.
    let sent_as = match writes.sends_as {
        Some(SendsAs::Group) => Some(lang::t("sent anonymously, as the group ").into()),
        Some(SendsAs::Chat(id)) => Some(match names.chats.title(id) {
            Some(name) => lang::f(
                "sent as {name} ",
                &[("name", &crate::messages::one_line(name))],
            ),
            None => lang::t("sent as one of your channels ").into(),
        }),
        None => None,
    };
    if let Some(sent_as) = sent_as {
        title.push(Span::from(sent_as).fg(colors.warning));
    }
    if title.len() > 1 {
        block = block.title(Line::from(title));
    }
    let bar = ComposerBar::of(open);
    let attachments = &open.attachments;
    let mut text = block.inner(area);
    frame.render_widget(block, area);
    if let Some(bar) = &bar {
        let [top, rest] =
            Layout::vertical([Constraint::Length(BAR_ROWS), Constraint::Fill(1)]).areas(text);
        draw_bar(frame, bar, names, top, colors);
        text = rest;
    }
    if !attachments.is_empty() {
        let [photos, files, rest] = Layout::vertical([
            Constraint::Length(preview_rows(attachments, images)),
            Constraint::Length(attachment_rows(attachments)),
            Constraint::Fill(1),
        ])
        .areas(text);
        draw_previews(frame, attachments, photos, images, covered, colors);
        let lines = attachment_lines(attachments, open.as_files, files.width as usize, colors);
        frame.render_widget(Paragraph::new(lines), files);
        text = rest;
    }
    let empty = open.composer.is_empty();
    let caption = !attachments.is_empty();
    let bar = bar.map(|b| matches!(b, ComposerBar::Edit(_)));
    if insert || writes.barred.is_none() {
        draw_text(frame, &mut open.composer, text, insert);
    }
    if let Some(why) = &writes.barred {
        let rows = confirm_rows(why, usize::from(text.width), MAX_COMPOSER_ROWS);
        let lines: Vec<Line> = (rows.into_iter())
            .map(|row| Line::from(row).fg(colors.muted))
            .collect();
        frame.render_widget(Paragraph::new(lines), text);
        return;
    }
    if !empty {
        return;
    }
    // A recording's own line instead of the placeholder, where it's seen,
    // not only in the status bar.
    if let Some(length) = recording {
        let line = recording_hint(length, insert);
        let warning = Style::new().fg(colors.warning);
        frame.render_widget(Line::from(hint_spans(&line, warning, colors)), text);
        return;
    }
    // `bar`: whether it's an edit, else a reply.
    let placeholder = match (insert, bar, writes.pane) {
        (true, Some(true), _) => lang::t("Write the new text…"),
        (true, _, _) if caption => lang::t("Add a caption…"),
        // Where it's seen, for those who don't read the status bar.
        (true, Some(false), _) => lang::t("Write a reply… · `Tab` for stickers"),
        (true, None, Pane::Chat) => lang::t("Write a message… · `Tab` for stickers"),
        (true, None, Pane::Comments) => lang::t("Write a comment… · `Tab` for stickers"),
        (false, Some(true), _) => lang::t("Press `i` to edit"),
        (false, _, _) if caption => lang::t("Press `i` to add a caption"),
        (false, Some(false), _) => lang::t("Press `i` to write your reply"),
        (false, None, Pane::Chat) => lang::t("Press `i` to write a message"),
        (false, None, Pane::Comments) => lang::t("Press `i` to write a comment"),
    };
    let placeholder = match placeholder.split_once(" · ") {
        Some((write, _tab)) if !writes.stickers => write,
        _ => placeholder,
    };
    // Drawn over the empty text area rather than as its own placeholder,
    // which can't make the keys stand out. The cursor's look stays.
    let muted = Style::new().fg(colors.muted);
    frame.render_widget(Line::from(hint_spans(placeholder, muted, colors)), text);
}

/// What's being written, with the cursor showing only in Insert mode, so
/// it's obvious where keys go.
fn draw_text(frame: &mut Frame, text: &mut TextArea<'static>, area: Rect, insert: bool) {
    text.set_cursor_style(if insert {
        Style::new().reversed()
    } else {
        Style::new()
    });
    frame.render_widget(&*text, area);
}

/// Rows a text area's text takes `width` columns wide: one a line, or as
/// many as its lines wrap onto.
fn text_rows(text: &TextArea, width: u16) -> usize {
    if text.wrap_mode() == WrapMode::None || width == 0 {
        return text.lines().len();
    }
    // The text area says which row its cursor is on, not how many rows it
    // takes, so a copy of the text is laid out as wide with the cursor at
    // its end: the same wrapping, so the box is never a row short.
    let mut copy = TextArea::new(text.lines().to_vec());
    copy.set_wrap_mode(text.wrap_mode());
    copy.set_tab_length(text.tab_length());
    let area = Rect::new(0, 0, width, 1);
    (&copy).render(area, &mut Buffer::empty(area));
    copy.move_cursor(CursorMove::Bottom);
    copy.move_cursor(CursorMove::End);
    copy.screen_cursor().row + 1
}

fn attachment_rows(attachments: &[Attachment]) -> u16 {
    attachments.len().min(MAX_ATTACHMENT_ROWS) as u16
}

/// Rows for the pictures of the photos waiting to be sent: as many as the
/// tallest takes, or none where the terminal only has half blocks, which
/// are too coarse for a picture this small.
fn preview_rows(attachments: &[Attachment], images: &Images) -> u16 {
    if !images.draws_photos() {
        return 0;
    }
    let font = images.font_size();
    attachments
        .iter()
        .filter_map(Attachment::preview)
        .map(|photo| messages::thumbnail_cells(&photo, font).1)
        .max()
        .unwrap_or(0)
}

/// The photos waiting to be sent, side by side, each as big as a link
/// preview's picture, so a wrong one is seen before it goes. What doesn't
/// fit is counted after the last one shown.
fn draw_previews(
    frame: &mut Frame,
    attachments: &[Attachment],
    area: Rect,
    images: &mut Images,
    covered: bool,
    colors: &Colors,
) {
    if area.is_empty() {
        return;
    }
    let font = images.font_size();
    let photos: Vec<&Attachment> = attachments.iter().filter(|a| a.kind.is_photo()).collect();
    let mut slots = Vec::new();
    let mut x = 0;
    for photo in photos.iter().filter_map(|a| a.preview()) {
        let (cols, rows) = messages::thumbnail_cells(&photo, font);
        if x + cols > area.width {
            break;
        }
        slots.push(messages::PhotoSlot {
            line: 0,
            x,
            cols,
            rows,
            photo,
            id: 0,
            round: false,
            stand_in: None,
        });
        x += cols + 1;
    }
    // The count needs room too, which the last pictures give up.
    let more = |shown: usize| format!("+{}", photos.len() - shown);
    while slots.len() < photos.len()
        && usize::from(area.width.saturating_sub(x)) < more(slots.len()).width()
        && let Some(slot) = slots.pop()
    {
        x = slot.x;
    }
    for (slot, attachment) in slots.iter().zip(&photos) {
        images.local_file(slot.photo.file_id, &attachment.path.to_string_lossy());
    }
    messages::draw_photos(frame, area, &slots, 0, images, &mut None, covered, colors);
    if slots.len() < photos.len() {
        let label = more(slots.len());
        let row = Rect {
            x: area.x + x,
            y: area.y + area.height / 2,
            width: label.width() as u16,
            height: 1,
        };
        frame.render_widget(Span::from(label).fg(colors.subtle), row.intersection(area));
    }
}

/// A row per file waiting to be sent: its name, how it goes, and its size.
fn attachment_lines(
    attachments: &[Attachment],
    as_files: bool,
    width: usize,
    colors: &Colors,
) -> Vec<Line<'static>> {
    let shown = if attachments.len() > MAX_ATTACHMENT_ROWS {
        MAX_ATTACHMENT_ROWS - 1
    } else {
        attachments.len()
    };
    let line = |name: &str, details: String| {
        let clip = "📎 ";
        let name = truncate(name, width.saturating_sub(clip.width() + details.width()));
        Line::from(vec![
            Span::from(clip).fg(colors.attach),
            Span::from(name).fg(colors.attach).bold(),
            Span::from(details).fg(colors.subtle),
        ])
    };
    let mut lines: Vec<Line> = attachments[..shown]
        .iter()
        .map(|a| {
            let kind = match a.sent_as(as_files) {
                Kind::Photo { .. } => lang::t("Photo"),
                Kind::File if a.kind.is_photo() => lang::t("File, uncompressed"),
                Kind::File => lang::t("File"),
            };
            line(
                &a.name,
                format!(" · {kind} · {}", attach::size_label(a.size)),
            )
        })
        .collect();
    // The rest are named too, as far as the row goes: nothing should go out
    // that the composer never showed.
    let rest = &attachments[shown..];
    if !rest.is_empty() {
        let size = rest.iter().map(|a| a.size).sum();
        let names: Vec<&str> = rest.iter().map(|a| a.name.as_str()).collect();
        let more = lang::f(
            "{n} more: {names}",
            &[("n", &rest.len()), ("names", &names.join(", "))],
        );
        lines.push(line(&more, format!(" · {}", attach::size_label(size))));
    }
    lines
}

/// What sits over the composer's text, with a bar down the side like a
/// quote: who is being answered, or that a message is being edited, over a
/// line of that message.
enum ComposerBar<'a> {
    Reply(&'a Replied),
    Edit(&'a Editing),
}

impl<'a> ComposerBar<'a> {
    /// An edit hides the reply, which comes back when it's done.
    fn of(open: &'a OpenChat) -> Option<Self> {
        open.editing
            .as_ref()
            .map(Self::Edit)
            .or(open.reply.as_ref().map(Self::Reply))
    }
}

fn draw_bar(
    frame: &mut Frame,
    bar: &ComposerBar,
    names: &messages::Names,
    area: Rect,
    colors: &Colors,
) {
    let width = (area.width as usize).saturating_sub(2);
    let (color, title, snippet) = match bar {
        ComposerBar::Reply(reply) => {
            let label = lang::t("↩ Reply to ");
            let name = names.author(reply.sender, reply.outgoing);
            let name = truncate(&name, width.saturating_sub(label.width()));
            let title = vec![Span::from(label), Span::from(name).bold()];
            (colors.reply, title, reply.line())
        }
        ComposerBar::Edit(editing) => (
            colors.edit,
            vec![Span::from(lang::t("✎ Edit message")).bold()],
            editing.snippet.clone(),
        ),
    };
    // Before the message, which gives way to it in a narrow pane.
    let note = match bar {
        ComposerBar::Reply(reply) if reply.unquoted => lang::t("quote dropped · "),
        _ => "",
    };
    let snippet = truncate(&snippet, width.saturating_sub(note.width()));
    let side = || Span::from("▎ ").fg(color);
    let mut first = vec![side()];
    first.extend(title.into_iter().map(|span| span.fg(color)));
    let lines = vec![
        Line::from(first),
        Line::from(vec![
            side(),
            Span::from(note).fg(color).bold(),
            Span::from(snippet).fg(colors.subtle),
        ]),
    ];
    frame.render_widget(Paragraph::new(lines), area);
}

/// The `/` prompt, vim style: `/query` at the bottom of the screen.
fn draw_prompt(frame: &mut Frame, app: &App, area: Rect, colors: &Colors) {
    let Some(prompt) = &app.prompt else {
        return;
    };
    let (label, color, prefix, hints) = match prompt.kind {
        PromptKind::Chats => (
            lang::t(" SEARCH "),
            colors.search,
            " /",
            lang::t("  `Enter` done · `Esc` cancel "),
        ),
        PromptKind::Messages => (
            lang::t(" SEARCH "),
            colors.search,
            " /",
            lang::t("  `Tab` filters: from: has: before: after: · `Enter` search · `Esc` cancel "),
        ),
        PromptKind::Command => (
            lang::t(" COMMAND "),
            colors.command,
            " :",
            lang::t("  `Tab` complete · `Enter` run · `Esc` cancel "),
        ),
        PromptKind::Attach => (
            lang::t(" ATTACH "),
            colors.attach,
            " ",
            lang::t("  `Tab` complete · `Enter` attach · `Esc` cancel "),
        ),
        PromptKind::Proxy => (
            lang::t(" PROXY "),
            colors.command,
            " ",
            lang::t(
                "  socks5://, http:// or t.me/proxy link · `Enter` use it, empty for none · `Esc` cancel ",
            ),
        ),
        PromptKind::Schedule => (
            lang::t(" SCHEDULE "),
            colors.command,
            " ",
            lang::t("  HH:MM, YYYY-MM-DD HH:MM or +N minutes · `Enter` schedule · `Esc` cancel "),
        ),
        PromptKind::Poll(PollStep::Question) => (
            lang::t(" POLL "),
            colors.command,
            " ",
            lang::t("  the question · `Enter` next · `Esc` cancel "),
        ),
        PromptKind::Poll(PollStep::Answer) => (
            lang::t(" POLL "),
            colors.command,
            " ",
            lang::t("  an answer · `Enter` adds it, empty `Enter` ends them · `Esc` cancel "),
        ),
        PromptKind::Poll(PollStep::Flags) => (
            lang::t(" POLL "),
            colors.command,
            " ",
            lang::t("  `a` anonymous · `m` several answers · `Enter` send · `Esc` cancel "),
        ),
    };
    // What the status bar would say, such as why Enter did nothing, in place
    // of the keys. What's typed keeps the room it needs, up to a quarter.
    let hints = match &app.status {
        Some(why) => {
            let room = usize::from(area.width).saturating_sub(label.width() + 2);
            let typed: usize = prompt.input.lines().iter().map(|line| line.width()).sum();
            let room = room - (typed + 1).min(room / 4);
            Line::from(format!("  {} ", truncate(why, room.saturating_sub(3)))).fg(colors.error)
        }
        None => Line::from(hint_spans(hints, Style::new().fg(colors.muted), colors)),
    };
    let [mode, slash, input, keys] = Layout::horizontal([
        Constraint::Length(label.width() as u16),
        Constraint::Length(2),
        Constraint::Fill(1),
        Constraint::Length(hints.width() as u16),
    ])
    .areas(area);
    let label = Span::from(label).fg(colors.bg).bg(color).bold();
    frame.render_widget(Line::from(pill(label, Style::new(), colors)), mode);
    frame.render_widget(Span::from(prefix), slash);
    frame.render_widget(&prompt.input, input);
    frame.render_widget(hints.right_aligned(), keys);
}

/// Every `:` command, over the bottom left corner while typing one. Names
/// starting with what's typed so far stand out.
fn draw_commands(
    frame: &mut Frame,
    area: Rect,
    query: &str,
    tabbed: Option<&(String, usize)>,
    colors: &Colors,
) {
    // While Tab goes through them, the ones that start with what was typed
    // stay lit, and the one put in is marked.
    let (typed, tabbed) = match tabbed {
        Some((typed, _)) => (typed.trim(), Some(query.trim())),
        None => (query.trim(), None),
    };
    let name_width = Command::ALL
        .iter()
        .map(|c| c.name().len())
        .max()
        .unwrap_or(0);
    let lines: Vec<Line> = Command::ALL
        .iter()
        .map(|command| {
            let name = command.name();
            let padding = " ".repeat(name_width - name.len());
            if !name.starts_with(typed) {
                return Line::from(format!(" {name}{padding}  {}", command.about()))
                    .fg(colors.muted);
            }
            let mut spans = vec![Span::from(" ")];
            if !typed.is_empty() {
                spans.push(Span::styled(typed.to_string(), match_style(colors)));
            }
            spans.push(Span::from(format!("{}{padding}", &name[typed.len()..])).fg(colors.primary));
            spans.push(Span::from(format!("  {}", command.about())).fg(colors.subtle));
            let line = Line::from(spans);
            if tabbed == Some(name) {
                line.bg(colors.selection)
            } else {
                line
            }
        })
        .collect();
    let title = lang::t(" Commands · Tab completes ");
    let longest = lines
        .iter()
        .map(Line::width)
        .max()
        .unwrap_or(0)
        .max(title.width());
    let width = (longest as u16 + 3).min(area.width);
    let height = (lines.len() as u16 + 2).min(area.height);
    let popup = Rect {
        x: area.x,
        y: area.bottom().saturating_sub(height),
        width,
        height,
    };
    let block = bordered(colors)
        .title(title)
        .border_style(Style::new().fg(colors.accent))
        .style(popup_style(colors));
    // Clear first: the popup must cover text and photos underneath.
    frame.render_widget(Cover, popup);
    frame.render_widget(Paragraph::new(lines).block(block), popup);
}

/// Names in the folder that the attach prompt's last Tab matched, over the
/// bottom left corner like the command list.
fn draw_completions(frame: &mut Frame, area: Rect, names: &[String], colors: &Colors) {
    const MAX_SHOWN: usize = 12;
    let max = (area.width as usize).saturating_sub(4);
    let mut lines: Vec<Line> = names
        .iter()
        .take(MAX_SHOWN)
        .map(|name| {
            let style = if name.ends_with('/') {
                Style::new().fg(colors.primary)
            } else {
                Style::new()
            };
            Line::from(format!(" {}", truncate(&text::clean(name), max))).style(style)
        })
        .collect();
    if names.len() > MAX_SHOWN {
        let more = names.len() - MAX_SHOWN;
        let more = lang::f(" … {n} more", &[("n", &more)]);
        lines.push(Line::from(more).fg(colors.muted));
    }
    let title = lang::t(" Matches · type more, then Tab ");
    let longest = lines
        .iter()
        .map(Line::width)
        .max()
        .unwrap_or(0)
        .max(title.width());
    let width = (longest as u16 + 3).min(area.width);
    let height = (lines.len() as u16 + 2).min(area.height);
    let popup = Rect {
        x: area.x,
        y: area.bottom().saturating_sub(height),
        width,
        height,
    };
    let block = bordered(colors)
        .title(title)
        .border_style(Style::new().fg(colors.accent))
        .style(popup_style(colors));
    // Clear first: the popup must cover text and photos underneath.
    frame.render_widget(Cover, popup);
    frame.render_widget(Paragraph::new(lines).block(block), popup);
}

/// Ctrl-t's hint while photos are attached: what it switches them to, where
/// that can be sent.
fn as_files_hint(app: &App, open: &OpenChat) -> Option<&'static str> {
    let photos = open.attachments.iter().any(|a| a.kind.is_photo());
    let (kind, hint) = match open.as_files {
        true => (What::Photo, lang::t("`Ctrl-t` send as photos")),
        false => (What::File, lang::t("`Ctrl-t` send as files")),
    };
    (photos && app.cant_send(open.chat_id, &[kind]).is_none()).then_some(hint)
}

/// Hints for keys that depend on the cursor: Enter on hidden spoilers, `gd`
/// on a reply, and Ctrl-o / Ctrl-i after leaving a chat or a reply.
fn jump_hints(open: &OpenChat, jumps: &Jumps) -> Vec<&'static str> {
    let mut hints = Vec::new();
    let msg = open.cursor_id().and_then(|id| open.messages.get(&id));
    if msg.and_then(|m| m.hidden.as_ref()).is_some_and(|h| !h.open) {
        hints.push(lang::t("`Enter` view it"));
    } else if open.cursor_id().is_some_and(|id| open.hides_spoilers(id)) {
        hints.push(lang::t("`Enter` show spoiler"));
    } else if open
        .cursor_id()
        .and_then(|id| open.messages.get(&id))
        .is_some_and(|m| m.keyboard.is_some())
    {
        hints.push(lang::t("`Enter` buttons"));
    }
    let on_reply = open
        .cursor_id()
        .and_then(|id| open.messages.get(&id))
        .is_some_and(|m| m.reply_to.is_some());
    if on_reply {
        hints.push(lang::t("`gd` go to replied"));
    }
    if jumps.can_go_back() {
        hints.push(lang::t("`Ctrl-o` back"));
    }
    if jumps.can_go_forward() {
        hints.push(lang::t("`Ctrl-i` forward"));
    }
    hints
}

/// `enter_refused`: what [`enter_refused`] says.
fn draw_status(frame: &mut Frame, app: &App, area: Rect, enter_refused: bool, colors: &Colors) {
    if app.prompt.is_some() {
        draw_prompt(frame, app, area, colors);
        return;
    }
    let normal = Span::from(lang::t(" NORMAL "))
        .fg(colors.bg)
        .bg(colors.primary);
    // Of the pane with the keys: the chat's or the comments'.
    let pane = app.focused();
    let searching = pane.is_some_and(|o| o.search.is_some());
    let replying = pane.is_some_and(|o| o.reply.is_some());
    let editing = pane.is_some_and(|o| o.editing.is_some());
    let attaching = pane.is_some_and(|o| !o.attachments.is_empty());
    let dropped = pane.is_some_and(|o| o.dropped.is_some());
    let reading = matches!(app.focus, Focus::Messages | Focus::Comments);
    let writing = app.focus.is_insert();
    // Viewing a public group or channel from outside: it can be joined.
    let joinable = app
        .open
        .as_ref()
        .is_some_and(|o| !app.chats.joined(o.chat_id));
    let insert = Span::from(lang::t(" INSERT "))
        .fg(colors.bg)
        .bg(colors.insert);
    let sticker = Span::from(lang::t(" STICKERS "))
        .fg(colors.bg)
        .bg(colors.insert);
    let picking = writing && app.stickers.is_some();
    // Why there's no `y`, or cancelling would look like all there is.
    let no_yes = (app.confirm.as_ref().filter(|c| !c.cut)).and_then(|_| app.confirm_refused());
    let confirming = app.confirm.as_ref().map(|confirm| {
        let cancel = lang::t("  `n` or `Esc` cancel");
        if confirm.cut {
            return cancel.to_string();
        }
        if let Some(why) = &no_yes {
            return format!("  {why} · {}", cancel.trim_start());
        }
        let verb = confirm.action.verb();
        lang::f("  `y` {verb} · `n` or `Esc` cancel", &[("verb", &verb)])
    });
    let (mode, hints) = match app.focus {
        _ if app.resizing.is_some() => (
            Span::from(lang::t(" RESIZE "))
                .fg(colors.bg)
                .bg(colors.accent),
            match app.settings.chat_list_side {
                Side::Left => lang::t(
                    "  `h` narrower · `l` wider · `=` as at first · saved at once · `Esc` done",
                ),
                Side::Right => lang::t(
                    "  `h` wider · `l` narrower · `=` as at first · saved at once · `Esc` done",
                ),
            },
        ),
        _ if confirming.is_some() => (normal, confirming.as_deref().unwrap_or_default()),
        _ if app.searching_settings()
            && app.settings_menu.as_ref().map(|m| m.tab) == Some(HelpTab::Shortcuts) =>
        {
            (
                normal,
                lang::t(
                    "  type a word, like reply or theme · `arrows` scroll · `Tab` search the settings · `Esc` stop searching",
                ),
            )
        }
        // What Enter does there, the popup's border says.
        _ if app.searching_settings() => (
            normal,
            lang::t(
                "  type a word, like reply or theme · `arrows` move · `Tab` search the shortcuts · `Esc` stop searching",
            ),
        ),
        _ if app.settings_menu.as_ref().map(|m| m.tab) == Some(HelpTab::Shortcuts) => (
            normal,
            lang::t("  `/` search · `j/k` scroll · `Tab` settings · `Esc` close"),
        ),
        _ if app.settings_menu.is_some() => (
            normal,
            lang::t(
                "  `/` search · `j/k` move · `Enter` or `Space` change, saved at once · `Tab` shortcuts · `Esc` close",
            ),
        ),
        _ if app.delete_menu.is_some() => (
            normal,
            lang::t("  `j/k` choose · `Enter` delete · `Esc` cancel"),
        ),
        _ if app.react_menu.as_ref().is_some_and(|m| m.query.is_some()) => (
            normal,
            lang::t(
                "  type a name, like heart or +1 · `arrows` choose · `Enter` react · `Esc` back",
            ),
        ),
        _ if app.react_menu.is_some() => (
            normal,
            lang::t(
                "  `h/j/k/l` choose · `Enter` react, or take yours back · `X` take all yours back · `/` search · `Esc` close",
            ),
        ),
        _ if app.vote_menu.as_ref().is_some_and(|m| m.several) => (
            normal,
            lang::t("  `j/k` choose · `Space` tick · `Enter` vote for the ticked · `Esc` close"),
        ),
        _ if app.vote_menu.is_some() => (
            normal,
            lang::t("  `j/k` choose · `Enter` vote · `Esc` close"),
        ),
        _ if app.notice.is_some() => (normal, lang::t("  `Enter` or `Esc` close")),
        _ if app.pin_menu.is_some() => (
            normal,
            lang::t("  `j/k` choose · `Enter` pin · `Esc` cancel"),
        ),
        _ if app.timer_menu.is_some() => (
            normal,
            lang::t("  `j/k` choose · `Enter` set the timer · `Esc` cancel"),
        ),
        _ if app.mute_menu.is_some() => (
            normal,
            lang::t("  `j/k` choose · `Enter` mute for that long · `Esc` cancel"),
        ),
        _ if app.key_view.is_some() => (normal, lang::t("  `Enter` or `Esc` close")),
        _ if app
            .chat_info
            .as_ref()
            .is_some_and(|i| !i.members.is_empty())
            || app.seen.as_ref().is_some_and(|s| s.current().is_some()) =>
        {
            (
                normal,
                lang::t("  `j/k` move · `Enter` write to them · `g/G` first/last · `Esc` close"),
            )
        }
        _ if app.chat_info.is_some() || app.seen.is_some() => (normal, lang::t("  `Esc` close")),
        _ if app.who_reacted.is_some() => (
            normal,
            app.who_reacted
                .as_ref()
                .map_or("", |list| who_reacted::keys(list)[1]),
        ),
        _ if app.text_select.as_ref().is_some_and(TextSelect::selecting) => (
            Span::from(lang::t(" VISUAL "))
                .fg(colors.bg)
                .bg(colors.accent),
            lang::t(
                "  `y` copy · `r` reply quoting it · `h/j/k/l` `w/b/e` `0/$` `g/G` move the end · `v` or `Esc` stop selecting",
            ),
        ),
        _ if app.text_select.is_some() => (
            normal,
            lang::t(
                "  `v` start selecting · `r` reply · `h/j/k/l` move · `w/b/e` by word · `0/$` line start/end · `g/G` start/end · `Ctrl-d/u` half page · `Esc` close",
            ),
        ),
        _ if app.photo_view.is_some() => (
            normal,
            lang::t(
                "  `h/l` older/newer photo · `j/k` zoom in/out · `o` open in its app · `y` copy · `Enter` or `Esc` close",
            ),
        ),
        _ if app.video_view.is_some() => (
            normal,
            lang::t(
                "  `Space` pause · `j/k` zoom in/out · `o` open in its app · `Enter` or `Esc` close",
            ),
        ),
        _ if app.pinned_menu.is_some() => (
            normal,
            lang::t("  `j/k` choose · `Enter` go to it · `P` unpin it · `Esc` close"),
        ),
        _ if (app.scheduled_menu.as_ref()).is_some_and(|m| m.current().is_some()) => (
            normal,
            lang::t("  `j/k` choose · `Enter` send it now · `d` cancel it · `Esc` close"),
        ),
        _ if app.scheduled_menu.is_some() => (normal, lang::t("  `Esc` close")),
        _ if app.media_menu.is_some() => {
            let grid = app.media_menu.as_ref().is_some_and(|m| m.wants_grid())
                && app.images.draws_photos();
            let hints = if grid {
                lang::t(
                    "  `h/l` cell · `j/k` row · `Ctrl-d/u` page · `-`/`=` columns · `Enter` go to it · `O` show the file · `Esc` close",
                )
            } else {
                lang::t("  `j/k` choose · `Enter` go to it · `O` show the file · `Esc` close")
            };
            (normal, hints)
        }
        _ if app.button_menu.as_ref().is_some_and(|m| m.reply) => (
            normal,
            lang::t("  `h/j/k/l` choose · `Enter` send its words · `Esc` close"),
        ),
        _ if app.button_menu.is_some() => (
            normal,
            lang::t("  `h/j/k/l` choose · `Enter` press · `Esc` close"),
        ),
        _ if app.picker.as_ref().is_some_and(ChatPicker::forwarding) => (
            normal,
            lang::t("  type a chat's name · `arrows` choose · `Enter` forward · `Esc` cancel"),
        ),
        _ if app.picker.is_some() => (
            normal,
            lang::t(
                "  type a name, @username or t.me link · `arrows` choose · `Enter` open · `Esc` cancel",
            ),
        ),
        _ if app.global_search.is_some() => (normal, global_search::hints(app)),
        Focus::Chats if !app.chats.filter().is_empty() => (
            normal,
            lang::t(
                "  `j/k` move · `Enter` open · `Esc` clear search · `/` search again · `i` write · `q` quit",
            ),
        ),
        Focus::Chats if !app.chats.tabs().is_empty() => (
            normal,
            lang::t(
                "  `j/k` move · `Enter` open · `i` write · `Tab/Shift-Tab` folders · `/` search · `s` find anyone · `S` search messages · `p` pin · `m` mute · `a` archive · `R` read · `I` info · `Ctrl-o/i` back/forward · `H` highlight · `gg/G` top/bottom · `Ctrl-d/u` half page · `Ctrl-r` resize · `:` commands · `?` help · `q` quit",
            ),
        ),
        Focus::Chats => (
            normal,
            lang::t(
                "  `j/k` move · `Enter` open · `i` write · `/` search · `s` find anyone · `S` search messages · `p` pin · `m` mute · `a` archive · `R` read · `I` info · `H` highlight · `gg/G` top/bottom · `Ctrl-d/u` half page · `Ctrl-r` resize · `:` commands · `?` help · `q` quit",
            ),
        ),
        Focus::Topics => (
            normal,
            lang::t(
                "  `j/k` move · `Enter` open · `i` write · `h` back · `R` read · `s` find anyone · `S` search messages · `I` info · `Ctrl-o/i` back/forward · `gg/G` top/bottom · `Ctrl-d/u` half page · `Ctrl-r` resize · `:` commands · `?` help · `q` quit",
            ),
        ),
        Focus::Comments if app.reading_post() => (
            normal,
            lang::t(
                "  `j/k` scroll · `Tab` or `Esc` the comments · `i` write a comment · `gg/G` top/bottom · `Ctrl-d/u` half page",
            ),
        ),
        Focus::Messages if searching => (
            normal,
            lang::t(
                "  `n/N` older/newer match · `Esc` end search · `/` search again · `j/k` newer/older · `Enter` open/play media · `r` reply · `i` write · `h` back",
            ),
        ),
        _ if reading && editing => (
            normal,
            lang::t(
                "  `i` edit · `Esc` cancel edit · `e` edit selected instead · `j/k` newer/older · `h` back",
            ),
        ),
        _ if reading && attaching => (
            normal,
            lang::t(
                "  `i` add caption · `Esc` remove files · `a` attach more · `p` paste more · `r` reply · `j/k` newer/older · `h` back",
            ),
        ),
        _ if reading && replying => (
            normal,
            lang::t(
                "  `i` write reply · `Esc` cancel reply · `r` reply to selected instead · `j/k` newer/older · `Enter` open/play media · `h` back",
            ),
        ),
        Focus::Messages if joinable => (
            normal,
            lang::t(
                "  you're not in this chat · `J` join · `j/k` newer/older · `Enter` open/play media · `s` find anyone · `S` search messages · `h` back",
            ),
        ),
        Focus::Comments => (
            normal,
            lang::t(
                "  `j/k` newer/older · `i` write a comment · `r` reply · `R` react · `y` copy · `Esc` close · `h` back · `e` edit · `d` delete · `f` forward · `X` unreact · `gr` who reacted · `gs` who saw it · `Enter` open/play media · `a` attach · `p` paste · `gg/G` oldest/newest",
            ),
        ),
        Focus::Messages => (
            normal,
            lang::t(
                "  `j/k` newer/older · `y` copy · `r` reply · `f` forward · `R` react · `X` unreact · `e` edit · `d` delete · `P` pin · `gp` pinned · `gr` who reacted · `gs` who saw it · `gu/gm/gM/ge/gE` unread/mention/reaction · `Enter` open/play media · `i` write · `a` attach · `V` record · `p` paste · `/` search · `s` find anyone · `S` search messages · `I` info · `gg/G` oldest/newest · `h` back · `Ctrl-r` resize · `:` commands · `?` help · `q` quit",
            ),
        ),
        _ if picking && app.stickers.as_ref().is_some_and(|p| p.query.is_some()) => (
            sticker,
            lang::t(
                "  type an emoji or a word, like cat · `arrows` choose · `Enter` send · `Esc` back",
            ),
        ),
        _ if picking => (
            sticker,
            lang::t(
                "  `h/j/k/l` choose · `H/L` previous/next tab · `Enter` send · `/` search · `Tab` or `Esc` back to writing",
            ),
        ),
        _ if writing && app.completion.as_ref().is_some_and(|c| !c.items.is_empty()) => (
            insert,
            lang::t(
                "  `Tab` insert · `arrows` choose · keep typing to narrow it down · `Enter` send · `Esc` normal mode",
            ),
        ),
        _ if writing && editing => (
            insert,
            lang::t(
                "  `Enter` save · `Alt-Enter` or `Ctrl-j` new line · `Esc` normal mode · `Esc Esc` cancel edit",
            ),
        ),
        _ if writing && dropped => (
            insert,
            lang::t(
                "  `Enter` send · `Ctrl-z` paste as text instead · `Alt-Enter` or `Ctrl-j` new line · `Esc` normal mode · `Esc Esc` remove files",
            ),
        ),
        _ if writing && attaching => (
            insert,
            lang::t(
                "  `Enter` send · `Ctrl-v` paste more · `Alt-Enter` or `Ctrl-j` new line · `Esc` normal mode · `Esc Esc` remove files",
            ),
        ),
        _ if writing && replying => (
            insert,
            lang::t(
                "  `Enter` send reply · `Alt-Enter` or `Ctrl-j` new line · `Tab` stickers · `Esc` normal mode · `Esc Esc` cancel reply",
            ),
        ),
        _ => (
            insert,
            lang::t(
                "  `Enter` send · `Alt-Enter` or `Ctrl-j` new line · `Tab` stickers · `Ctrl-v` paste photo or file · `Esc` normal mode",
            ),
        ),
    };
    // Hints say "back" in the same words as the `R` popup.
    let back = format!("`h` {}", lang::t("back"));
    let hints = match app.settings.chat_list_side {
        // Comments as a popup keep the keys until Esc.
        _ if app.comments_popup() => hints.replace(&format!(" · {back}"), ""),
        Side::Left => hints.to_string(),
        // `l` goes back to a chat list on the right.
        Side::Right => hints.replace(&back, &format!("`l` {}", lang::t("back"))),
    };
    // Not the keys that would only say they can't send here.
    let completing = app.completion.as_ref().is_some_and(|c| !c.items.is_empty());
    let here = pane.map(|o| o.chat_id);
    let (chat, sending): (_, &[(&str, &[What])]) = match app.focus {
        Focus::Chats => (app.selected, LIST_KEYS),
        Focus::Topics => (app.forum.as_ref().map(|f| f.chat_id), LIST_KEYS),
        _ if reading => (here, READING_KEYS),
        _ if editing || picking || completing => (here, &[]),
        _ => (here, WRITING_KEYS),
    };
    // In a forum, `i` in the lists goes to the topic under the cursor there.
    let forum = (app.forum.as_ref()).filter(|f| !reading && chat == Some(f.chat_id));
    let same_topic = forum.is_none_or(|f| f.current_id() == pane.and_then(|o| o.topic));
    // An edit goes on where nothing new can be sent, and `i` asks to join a
    // chat you're not in, but not a post's comments.
    let edits = editing && chat == here && same_topic;
    let joins = app.focus != Focus::Comments && chat.is_some_and(|id| !app.chats.joined(id));
    let still = |key: &str| (edits && matches!(key, "`i`" | "`p`")) || (joins && key == "`i`");
    let refused: Vec<&str> = (sending.iter())
        .filter(|(key, _)| !still(key))
        .filter(|(_, kinds)| chat.is_some_and(|id| app.cant_send(id, kinds).is_some()))
        .map(|&(key, _)| key)
        .chain(enter_refused.then_some("`Enter`"))
        .collect();
    let hints = without_keys(&hints, &refused);
    // The comments' popup is their pane: only what's over it hides its hints.
    let popup = app.popup_over_comments() || app.resizing.is_some();
    let mut context = match &app.open {
        Some(open) if app.focus == Focus::Messages && !popup => jump_hints(open, &app.jumps),
        _ => Vec::new(),
    };
    if app.focus == Focus::Messages && !popup && app.unread_mentions() > 0 {
        context.insert(0, lang::t("`gm` mention"));
    }
    if app.focus == Focus::Messages && !popup && app.unread_reactions() > 0 {
        context.insert(0, lang::t("`ge` reaction"));
    }
    let retry = pane.is_some_and(|o| {
        o.cursor_id()
            .and_then(|id| o.messages.get(&id))
            .is_some_and(|m| m.state == SendState::Failed { can_retry: true })
            && app.cant_send(o.chat_id, What::EVERY).is_none()
    });
    if reading && !popup && retry {
        context.insert(0, lang::t("`Enter` send again"));
    }
    if let Some(open) = pane
        && (reading || writing)
        && !popup
        && let Some(hint) = as_files_hint(app, open)
    {
        context.insert(0, hint);
    }
    // The comments: where their pane is, or that the post has some.
    if app.focus == Focus::Messages && !popup {
        let to_comments = match app.settings.chat_list_side {
            Side::Left => lang::t("`l` comments"),
            Side::Right => lang::t("`h` comments"),
        };
        let has_comments = app.open.as_ref().is_some_and(|o| o.commented().is_some());
        if app.comments.is_some() || has_comments {
            context.insert(0, to_comments);
        }
    }
    // In their popup, the post over them.
    if app.focus == Focus::Comments && app.post_over_comments() && !app.reading_post() && !popup {
        context.insert(0, lang::t("`Tab` post"));
    }
    let mut spans = pill(mode.bold(), Style::new(), colors);
    // First, where it can't be cut off: nothing goes out or comes in
    // meanwhile.
    if let Some(connection) = app.connection {
        spans.push(Span::from(format!("  {}", lang::t(connection))).fg(colors.warning));
    }
    // Before the hints too: the message pane's are wider than most windows.
    if let Some(recording) = &app.recording {
        let hint = recording_hint(recording.duration(), app.focus == Focus::Input);
        spans.push(Span::from(format!("  {hint}")).fg(colors.warning));
    } else if app.quit_deadline.is_some() {
        spans.push(Span::from(lang::t("  Closing… (q again to force)")).fg(colors.warning));
    } else if !app.opening.is_empty() {
        spans.push(Span::from(lang::t("  Downloading… opens when done")).fg(colors.warning));
    } else if !app.copying.is_empty() {
        spans.push(Span::from(lang::t("  Downloading… copies when done")).fg(colors.warning));
    } else if app.pasting {
        spans.push(Span::from(lang::t("  Reading the clipboard…")).fg(colors.warning));
    } else if let Some(finding) = &app.finding {
        let what = truncate(&finding.request, 60);
        let looking = format!(
            "  {} {what}…{}",
            lang::t("Looking for"),
            lang::t(" (Esc stops)")
        );
        spans.push(Span::from(looking).fg(colors.warning));
    } else if app.awaiting_read().is_some() {
        spans.push(Span::from(lang::t("  Asking Telegram…")).fg(colors.warning));
    } else if let Some(message) = app.status.as_ref().filter(|s| no_yes.as_ref() != Some(*s)) {
        spans.push(Span::from(format!("  {message}")).fg(colors.error));
    } else if app.web_app_wait().is_some() {
        let opening = lang::t("  Opening the web app… (Esc stops)");
        spans.push(Span::from(opening).fg(colors.warning));
    }
    let muted = Style::new().fg(colors.muted);
    if context.is_empty() {
        spans.extend(hint_spans(&hints, muted, colors));
    } else {
        // Keys that only work right here go first, a bit brighter.
        let here = format!("  {} · ", context.join(" · "));
        spans.extend(hint_spans(&here, Style::new().fg(colors.fg), colors));
        spans.extend(hint_spans(hints.trim_start(), muted, colors));
    }
    match app.resizing {
        Some(Resizing::List) => {
            let width = format!("  {} {}%", lang::t("chat list"), app.settings.list_width());
            spans.push(Span::from(width).fg(colors.fg));
        }
        Some(Resizing::Topics) => {
            let n = app.settings.topics_pane_width();
            let width = lang::n(n.into(), "  topics {n} column", "  topics {n} columns", &[]);
            spans.push(Span::from(width).fg(colors.fg));
        }
        None => {}
    }
    frame.render_widget(Line::from(spans), area);
}

/// Where a pane of messages drew what the keys and the mouse go to.
struct Drawn {
    /// Where the keys are, if they're in this pane: the history, the
    /// sticker panel or the composer, for the lights round it.
    keys: Option<Rect>,
    /// Its composer, shown only while the keys are in this pane.
    composer: Option<Rect>,
}

/// A pane of messages, the chat's or a post's comments, drawn the same way:
/// the history, then, while the keys are in this pane
/// ([`App::focused_pane`]), the sticker panel and the composer under it, so
/// only one composer is ever in sight. `None` with nothing open there.
fn draw_pane(
    frame: &mut Frame,
    area: Rect,
    app: &mut App,
    pane: Pane,
    covered: bool,
    colors: &Colors,
) -> Option<Drawn> {
    let now = tokio::time::Instant::now();
    // The post of the comments beside the chat stays marked there: as the
    // cursor was while they have the keys, else as their box's border.
    let beside = pane == Pane::Chat && !app.comments_popup();
    let about = (app.comments.as_ref())
        .filter(|c| beside && app.open.as_ref().is_some_and(|o| o.chat_id == c.post.0))
        .map(|c| {
            (
                c.post.1,
                match app.focused_pane() {
                    Pane::Comments => colors.accent,
                    Pane::Chat => colors.border,
                },
            )
        });
    let here = app.focused_pane() == pane;
    // Not the comments while the post over them has the keys.
    let on_post = pane == Pane::Comments && app.reading_post();
    let (reading, writing) = (
        app.focus == pane.reading() && !on_post,
        app.focus == pane.writing(),
    );
    let recording = match pane {
        Pane::Chat => app.recording.as_ref().map(|r| r.duration()),
        Pane::Comments => None,
    };
    let open = match pane {
        Pane::Chat => app.open.as_ref()?,
        Pane::Comments => &app.comments.as_ref()?.open,
    };
    // An edit goes on where nothing new can be sent. What was written before
    // is hidden, not lost; while you're writing, it stays in sight.
    let empty = open.composer.is_empty() && open.attachments.is_empty();
    let barred = match open.editing {
        Some(_) => None,
        // A recording's line has the empty box.
        None if empty && recording.is_some() => None,
        None if empty => app.cant_send(open.chat_id, &[What::Text]),
        None if !writing => app.cant_send(open.chat_id, What::WRITTEN),
        None => None,
    };
    let takes_stickers = app.cant_send(open.chat_id, &[What::Extra]).is_none();
    let open = match pane {
        Pane::Chat => app.open.as_mut()?,
        Pane::Comments => &mut app.comments.as_mut()?.open,
    };
    let names = messages::Names {
        users: &app.users,
        chats: &app.chats,
    };
    let wrap = match app.settings.wrap_composer {
        true => WrapMode::WordOrGlyph,
        false => WrapMode::None,
    };
    if open.composer.wrap_mode() != wrap {
        open.composer.set_wrap_mode(wrap);
    }
    // Inside the border and the column of padding on each side.
    let width = area.width.saturating_sub(4);
    let text_rows = match &barred {
        Some(why) => confirm_rows(why, usize::from(width), MAX_COMPOSER_ROWS).len(),
        None => text_rows(&open.composer, width),
    };
    let mut rows = text_rows.clamp(1, MAX_COMPOSER_ROWS) as u16;
    if ComposerBar::of(open).is_some() {
        rows += BAR_ROWS;
    }
    rows += preview_rows(&open.attachments, &app.images);
    rows += attachment_rows(&open.attachments);
    let rows = if here { rows + 2 } else { 0 };
    let panel = app.stickers.as_mut().filter(|_| writing);
    let panel_rows = match panel {
        Some(_) => stickers::height(area.height.saturating_sub(rows)),
        None => 0,
    };
    let [history, panel_area, composer] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(panel_rows),
        Constraint::Length(rows),
    ])
    .areas(area);
    let playing = app.player.playback(open.chat_id);
    // Lit from the first frame it's on, however long its page took to come.
    if open.has_landed()
        && let Some(landed) = open.landed.as_mut()
    {
        if landed.at.is_none()
            && let Some(msg) = open.messages.get(&landed.id)
        {
            landed.at = Some(match &landed.light {
                Light::Words(words) => messages::main_in_sight(msg, words),
                Light::Bubble(words) | Light::Match(words) => messages::match_in_sight(msg, words),
            });
        }
        let bubble = (open.messages.get(&landed.id))
            .is_some_and(|m| m.glows(&app.colors, app.images.draws_photos()));
        if !landed.shown && app.settings.animations {
            match landed.light {
                Light::Bubble(_) if bubble => app.motion.glow(open.chat_id, landed.id, now),
                // With no word in sight there's nothing to redraw for.
                Light::Words(_) if landed.at.flatten().is_some() => app.motion.found(now),
                _ => {}
            }
        }
        landed.shown = true;
        landed.lit = app.motion.found_lit(now);
    }
    // Empty with animations off: nothing is added then, and turning
    // them off clears what was (`Motion::stop`).
    let glowing = app.motion.glowing(open.chat_id, now);
    // A topic opened from a link may not be loaded yet: its name
    // shows as "…" until it is.
    let loading = open
        .topic
        .filter(|&id| app.forum.as_ref().is_none_or(|f| f.get(id).is_none()))
        .map(|id| Topic::local(id, "…", 0, 0, ""));
    let topic = app
        .forum
        .as_ref()
        .zip(open.topic)
        .and_then(|(forum, id)| forum.get(id))
        .or(loading.as_ref());
    // Videos play inline only in the chat; the comments keep their rows
    // for the mouse apart.
    let (mut no_video, mut rows_of) = (None, crate::mouse::Map::default());
    let (inline, mouse) = match pane {
        Pane::Chat => (&mut app.inline_video, &mut app.mouse),
        Pane::Comments => (&mut no_video, &mut rows_of),
    };
    messages::draw(
        frame,
        history,
        open,
        topic,
        &names,
        &mut app.images,
        reading,
        covered,
        colors,
        app.settings.block_gaps,
        playing,
        &glowing,
        inline,
        mouse,
        about,
    );
    if let Some(panel) = panel {
        stickers::draw(frame, panel_area, panel, &mut app.images, colors);
    }
    if here {
        let sends_as = (app.chats.sends_as(open.chat_id))
            .filter(|_| app.chats.get(open.chat_id).is_some_and(|c| !c.is_channel));
        draw_composer(
            frame,
            open,
            Writes {
                pane,
                sends_as,
                barred,
                stickers: takes_stickers,
            },
            &names,
            composer,
            // While the sticker panel is open, keys go there, not to the text.
            writing && panel_rows == 0,
            recording,
            &mut app.images,
            covered,
            colors,
        );
    }
    let composer = here.then_some(composer);
    match pane {
        Pane::Chat => {
            app.mouse.history = history;
            app.mouse.composer = composer.unwrap_or_default();
        }
        Pane::Comments => {
            app.mouse.comment_rows = rows_of.message_rows;
            app.mouse.comment_box = composer;
        }
    }
    let keys = match (reading, writing) {
        (true, _) => Some(history),
        (_, true) if panel_rows > 0 => Some(panel_area),
        (_, true) => composer,
        _ => None,
    };
    Some(Drawn { keys, composer })
}

/// A post's comments, in their pane or a popup: a pane of messages like
/// the chat's ([`draw_pane`]), every comment on the left. In a popup their
/// post is over them as it is in the chat, in a box named after its
/// channel; beside the chat, it's the one marked there.
fn draw_comments(
    frame: &mut Frame,
    area: Rect,
    app: &mut App,
    covered: bool,
    popup: bool,
    colors: &Colors,
) -> Option<Drawn> {
    let on_post = app.reading_post();
    let comments = app.comments.as_mut()?;
    // A cleared cell has the terminal's own background, which can be a
    // picture: the theme's goes back, as on the panes beside it.
    frame.render_widget(Cover, area);
    let background = match popup {
        true => popup_style(colors),
        false => Style::new().fg(colors.fg).bg(colors.bg),
    };
    frame.render_widget(Block::new().style(background), area);
    app.mouse.comments = Some(area);
    // The post while it's loaded; else as it was last seen.
    let post = comments.post;
    let live = (app.open.as_ref())
        .filter(|o| o.chat_id == post.0)
        .and_then(|o| o.excerpt(post.1));
    comments.about = live.or(comments.about.take());
    if !popup {
        return draw_pane(frame, area, app, Pane::Comments, covered, colors);
    }
    let area = area.inner(ratatui::layout::Margin::new(POPUP_PAD, 0));
    let names = messages::Names {
        users: &app.users,
        chats: &app.chats,
    };
    let block = bordered(colors).border_style(border(on_post, colors));
    let width = block.inner(area).width;
    // A quarter of the popup, or three quarters while it has the keys, for
    // a post that long: it shows from the row it's scrolled to.
    let share = match on_post {
        true => area.height * 3 / 4,
        false => area.height / 4,
    };
    let most = usize::from(share.saturating_sub(2)).max(POST_ROWS);
    let rows = comments.about.as_ref().map_or(0, |about| {
        messages::rows(
            about,
            &names,
            width,
            &app.images,
            colors,
            app.settings.block_gaps,
        )
    });
    let count = (comments.about.as_ref())
        .and_then(|about| about.messages.values().filter_map(|m| m.comments).max());
    let [over, rest] = Layout::vertical([
        Constraint::Length(rows.min(most) as u16 + 2),
        Constraint::Fill(1),
    ])
    .areas(area);
    let block = block.title(post_title(&app.chats, post.0, count, over.width, colors));
    let inner = block.inner(over);
    frame.render_widget(block, over);
    if let Some(about) = comments.about.as_mut() {
        // Nothing plays in it, and the mouse's map of it is `post`.
        let (mut no_video, mut mouse) = (None, crate::mouse::Map::default());
        messages::history(
            frame,
            inner,
            about,
            &names,
            &mut app.images,
            false,
            covered,
            colors,
            app.settings.block_gaps,
            None,
            &[],
            &mut no_video,
            &mut mouse,
            None,
            Some(comments.post_top),
        );
    }
    // A click on it gives it the keys, which Tab gives only to a post shown.
    app.mouse.post = app.post_over_comments().then_some(over);
    draw_pane(frame, rest, app, Pane::Comments, covered, colors)
}

/// The box over the comments is named after the post's channel, with
/// Telegram's verdict on it and how many comments it has after it, which
/// the name is cut to keep.
fn post_title(
    chats: &crate::chats::Chats,
    channel: i64,
    count: Option<i32>,
    width: u16,
    colors: &Colors,
) -> Line<'static> {
    let count = match count {
        Some(0) => Some(lang::t("no comments yet").to_string()),
        Some(n) => Some(lang::n(n.into(), "{n} comment", "{n} comments", &[])),
        None => None,
    };
    let count = count.map(|c| format!("· {c} "));
    let badge = chats.badge(channel);
    let room = usize::from(width.saturating_sub(4))
        .saturating_sub(count.as_ref().map_or(0, |c| c.width()))
        .saturating_sub(badge.map_or(0, |b| b.mark().width()));
    let name = truncate(chats.title(channel).unwrap_or_default(), room);
    let mut title = vec![
        Span::from(" "),
        Span::from(name).style(title_style(chats, channel, colors)),
    ];
    title.extend(badge.map(|b| badge_span(b, colors)));
    title.push(Span::from(" "));
    title.extend(count.map(|c| Span::from(c).fg(colors.muted)));
    Line::from(title)
}

fn center(area: Rect, width: u16, height: u16) -> Rect {
    let [area] = Layout::horizontal([Constraint::Length(width)])
        .flex(Flex::Center)
        .areas(area);
    let [area] = Layout::vertical([Constraint::Length(height)])
        .flex(Flex::Center)
        .areas(area);
    area
}

/// Telegram's mark after a name: SCAM and FAKE as warnings, ✓ for verified
/// and official accounts.
pub(crate) fn badge_span(badge: Badge, colors: &Colors) -> Span<'static> {
    match badge {
        Badge::Scam | Badge::Fake => Span::from(badge.mark()).fg(colors.error).bold(),
        Badge::Official => Span::from(badge.mark()).fg(colors.accent),
    }
}

/// What's typed after a `/`, ending in a cursor: cut from the start when it's
/// too long, so the letters typed last stay in sight.
fn search_line(query: &str, width: usize, colors: &Colors) -> Line<'static> {
    Line::from(vec![
        Span::from(" / ").fg(colors.search).bold(),
        Span::from(truncate_start(query, width.saturating_sub(4))),
        Span::from(" ").reversed(),
    ])
}

/// Like [`truncate`], but keeps the end and cuts the start.
fn truncate_start(text: &str, max: usize) -> String {
    if text.width() <= max {
        return text.to_string();
    }
    let mut kept: Vec<char> = Vec::new();
    let mut used = 0;
    for c in text.chars().rev() {
        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w + 1 > max {
            break;
        }
        kept.push(c);
        used += w;
    }
    let mut out = String::from("…");
    out.extend(kept.into_iter().rev());
    while out.width() > max && out.len() > '…'.len_utf8() {
        out.remove('…'.len_utf8());
    }
    out
}

/// Cuts `text` to at most `max` terminal columns, ending with `…` if cut.
pub(crate) fn truncate(text: &str, max: usize) -> String {
    if text.width() <= max {
        return text.to_string();
    }
    // Not even the "…" fits.
    if max == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    // Zero-width characters don't add to `used`, so a run of them would all
    // be kept, and the check below measures the whole string once per one it
    // takes off. A few per column is more than any real text needs.
    for c in text.chars().take(max * 8 + 16) {
        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w + 1 > max {
            break;
        }
        out.push(c);
        used += w;
    }
    // Some sequences are wider than their characters add up to ("❤️" is a
    // 1-wide heart and a 0-wide selector, shown 2 wide), so check the result.
    while out.width() + 1 > max && out.pop().is_some() {}
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::app::Confirmed;
    use crate::messages::{Editable, MediaFile};

    /// Every row of the buffer as a string.
    /// Half blocks: no pictures of photos to send, just their names.
    fn no_images() -> Images {
        Images::new(
            ratatui_image::picker::Picker::halfblocks(),
            tokio::sync::mpsc::unbounded_channel().0,
        )
    }

    #[test]
    fn the_box_over_the_comments_cuts_its_channels_name_to_keep_its_verdict() {
        use crate::chats::{Badge, Chats, Peer};
        let mut chats = Chats::default();
        let name = "Official Wallet Support and Refunds for Every Customer Worldwide";
        chats.add_local(42, name, None).peer = Some(Peer::Supergroup(1));
        chats.set_badge(Peer::Supergroup(1), Some(Badge::Fake));
        let title = post_title(&chats, 42, Some(5), 40, &Colors::default());
        let text: String = title.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.contains("… FAKE · 5 comments"), "{text:?}");
        assert!(text.width() <= 40 - 2, "between the corners: {text:?}");
    }

    #[test]
    fn a_day_from_another_year_says_its_year() {
        use chrono::{Datelike, Local, TimeZone};
        let year = Local::now().year();
        let noon = |year, month, day| {
            Local
                .with_ymd_and_hms(year, month, day, 12, 0, 0)
                .unwrap()
                .timestamp() as i32
        };
        assert_eq!(day_of(noon(year, 1, 2)), "2 Jan");
        assert_eq!(day_of(noon(year - 1, 3, 5)), format!("5 Mar {}", year - 1));
    }

    #[test]
    fn a_media_grid_in_a_short_window_asks_for_pictures_that_fit_it() {
        let mut picker = ratatui_image::picker::Picker::halfblocks();
        picker.set_protocol_type(ratatui_image::picker::ProtocolType::Kitty);
        let mut menu =
            search::MediaMenu::new("has:photo".into(), search::parse("has:photo").unwrap());
        menu.rows = vec![search::MediaRow {
            id: 1,
            label: "Photo".into(),
            sender: Sender::User(1),
            outgoing: false,
            date: 0,
            file_id: Some(5),
            downloaded: false,
            preview: Some(crate::messages::Preview {
                file_id: 5,
                width: 100,
                height: 100,
                thumbnail: None,
                look: crate::messages::Look::Photo,
            }),
            round: false,
        }];
        let users = std::collections::HashMap::new();
        let chats = crate::chats::Chats::default();
        let names = messages::Names {
            users: &users,
            chats: &chats,
        };
        for (height, rows) in [(40, 8), (10, 6), (6, 2)] {
            let mut images = Images::new(picker.clone(), tokio::sync::mpsc::unbounded_channel().0);
            let mut terminal = Terminal::new(TestBackend::new(100, height)).unwrap();
            terminal
                .draw(|f| {
                    let colors = Colors::default();
                    draw_media_grid(f, f.area(), &mut menu, &mut images, &names, 4, &colors);
                })
                .unwrap();
            // A border, the gap over the picture, the line under it, a border.
            assert_eq!(
                images
                    .wanted_sizes()
                    .iter()
                    .map(|s| s.1)
                    .collect::<Vec<_>>(),
                [rows],
                "{height} rows high"
            );
        }
        // Too narrow for a cell: its label, not a picture cut at the side.
        let mut images = Images::new(picker, tokio::sync::mpsc::unbounded_channel().0);
        let mut terminal = Terminal::new(TestBackend::new(8, 40)).unwrap();
        terminal
            .draw(|f| {
                let colors = Colors::default();
                draw_media_grid(f, f.area(), &mut menu, &mut images, &names, 4, &colors);
            })
            .unwrap();
        assert!(images.wanted_sizes().is_empty());
    }

    fn buffer_rows(buf: &ratatui::buffer::Buffer) -> Vec<String> {
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn pills_get_round_ends_only_with_a_nerd_font_and_keep_their_width() {
        let off = Colors::default();
        let on = Colors { pills: true, ..off };
        let count = || Span::from(" 12 ").fg(off.bg).bg(off.primary);
        assert_eq!(pill(count(), Style::new(), &off), vec![count()]);

        let around = Style::new().bg(off.other_bubble);
        let ends = pill(count(), around, &on);
        let text: String = ends.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "\u{e0b6}12\u{e0b4}");
        assert_eq!(text.width(), " 12 ".width(), "the same columns");
        assert_eq!(ends[1].style, count().style);
        for end in [&ends[0], &ends[2]] {
            assert_eq!(end.style.fg, Some(off.primary));
            assert_eq!(end.style.bg, Some(off.other_bubble), "on what's around");
        }

        // Only a padded label on a background of its own.
        let plain = Span::from(" 12 ").fg(off.fg);
        assert_eq!(pill(plain.clone(), Style::new(), &on), vec![plain]);
        let tight = Span::from("12").bg(off.primary);
        assert_eq!(pill(tight.clone(), Style::new(), &on), vec![tight]);
    }

    #[test]
    fn truncating_to_nothing_leaves_nothing_not_even_the_ellipsis() {
        assert_eq!(truncate("Announcements", 0), "");
        assert_eq!(truncate("Announcements", 1), "…");
        assert_eq!(truncate("Announcements", 4), "Ann…");
    }

    #[test]
    fn in_a_forum_topic_only_who_is_typing_in_it_shows() {
        use tdlib_rs::enums::{ChatAction, MessageSender};
        use tdlib_rs::types::MessageSenderUser;

        let mut chats = crate::chats::Chats::default();
        chats.add_local(-100, "Rustaceans", None);
        let user = |user_id| MessageSender::User(MessageSenderUser { user_id });
        chats.set_action(-100, Some(2), &user(7), &ChatAction::Typing);
        chats.set_action(-100, None, &user(8), &ChatAction::Typing);
        let users =
            std::collections::HashMap::from([(7, "Leo".to_string()), (8, "Maya".to_string())]);
        let names = messages::Names {
            users: &users,
            chats: &chats,
        };
        let chat = chats.get(-100).unwrap();
        let general = Topic::local(crate::topics::GENERAL, "General", 0, 0, "");
        let help = Topic::local(2, "Help", 0, 0, "");
        let other = Topic::local(3, "Jobs", 0, 0, "");
        let doing = |topic| activity(chat, &names, topic);
        assert_eq!(doing(None).as_deref(), Some("Leo and Maya are typing…"));
        assert_eq!(doing(Some(&help)).as_deref(), Some("Leo is typing…"));
        assert_eq!(doing(Some(&general)).as_deref(), Some("Maya is typing…"));
        assert_eq!(doing(Some(&other)), None);
    }

    #[test]
    fn a_popup_cutting_an_emoji_in_half_still_draws_its_edge() {
        let area = Rect::new(0, 0, 12, 3);
        let mut buf = Buffer::empty(area);
        buf.set_string(2, 1, "🔒 Alice", Style::new());
        // The popup's left border falls on the lock's second column.
        let popup = Rect::new(3, 0, 8, 3);
        Cover.render(popup, &mut buf);
        Block::bordered().render(popup, &mut buf);
        assert_eq!(buf[(2, 1)].symbol(), " ", "the cut lock is blanked");
        let sent = Buffer::empty(area).diff(&buf);
        assert!(
            sent.iter()
                .any(|&(x, y, cell)| (x, y) == (3, 1) && cell.symbol() == "│"),
            "the border is drawn there"
        );
    }

    #[test]
    fn help_opens_on_the_shortcuts_and_scrolls_to_the_end() {
        let colors = Colors::default();
        let mut menu = SettingsMenu {
            selected: 3,
            ..SettingsMenu::new(HelpTab::Shortcuts, &Settings::default())
        };
        // Too short for the whole list, and wide enough that none wraps.
        let mut terminal = Terminal::new(TestBackend::new(300, 20)).unwrap();
        let mut draw = |menu: &mut SettingsMenu| {
            terminal
                .draw(|f| {
                    draw_settings(
                        f,
                        menu,
                        &Settings::default(),
                        &Themes::built_in(),
                        &Sounds::built_in(),
                        false,
                        &colors,
                    )
                })
                .unwrap();
            buffer_rows(terminal.backend().buffer())
        };
        let has = |rows: &[String], needle: &str| rows.iter().any(|r| r.contains(needle));

        let rows = draw(&mut menu);
        assert!(
            has(&rows, "Shortcuts") && has(&rows, "Settings"),
            "both tabs"
        );
        assert!(has(&rows, "Everywhere"));
        assert!(!has(&rows, "Menus and popups"), "further down");

        // G scrolls past the end; drawing stops it at the last row.
        menu.scroll = usize::MAX;
        let rows = draw(&mut menu);
        assert!(has(&rows, "Switch tabs in this popup"), "the last shortcut");
        assert_eq!(
            menu.scroll,
            help::height() - 16,
            "the popup is 2 rows shorter than the screen, then borders"
        );

        menu.tab = HelpTab::Settings;
        let rows = draw(&mut menu);
        assert!(has(&rows, "New messages") && !has(&rows, "Everywhere"));
    }

    #[test]
    fn a_toast_says_what_was_copied_in_the_corner() {
        let colors = Colors::default();
        let now = tokio::time::Instant::now();
        let toast = Toast {
            title: "Copied".into(),
            detail: "https://example.com/a".into(),
            shown: now,
            until: now,
        };
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal
            .draw(|f| draw_toast(f, &toast, 0.0, &colors))
            .unwrap();
        let buf = terminal.backend().buffer();
        let rows = buffer_rows(buf);

        // Bottom right, with the status bar row (19) left free.
        assert!(rows[16].contains("✓ Copied"), "{}", rows[16]);
        assert!(rows[17].contains("https://example.com/a"));
        assert!(rows[18].trim_end().ends_with('╯'), "rounded corner");
        assert!(rows[19].trim().is_empty());
        assert_eq!(buf[(78, 18)].fg, colors.success);
        let left = rows[15].find('╭').unwrap();

        // Sliding in, it's cut at the window's edge, not squeezed.
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal
            .draw(|f| draw_toast(f, &toast, 0.5, &colors))
            .unwrap();
        let rows = buffer_rows(terminal.backend().buffer());
        let slid = rows[15].find('╭').unwrap();
        assert!(slid > left, "moved right");
        assert!(!rows[18].contains('╯'), "its right end out of sight");
        assert!(rows[16].contains('✓'), "{}", rows[16]);

        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal
            .draw(|f| draw_toast(f, &toast, 1.0, &colors))
            .unwrap();
        let rows = buffer_rows(terminal.backend().buffer());
        assert!(rows.iter().all(|r| r.trim().is_empty()), "all the way out");
    }

    #[test]
    fn the_copy_menu_offers_the_text_then_links_then_media() {
        let menu = PickMenu {
            action: MenuAction::Copy,
            targets: vec![
                Target::Text("look at\nthis https://x.dev".into()),
                Target::Link("https://x.dev".into()),
                Target::File(MediaFile {
                    id: 1,
                    label: "Photo".into(),
                    photo: true,
                    downloaded: false,
                }),
            ],
            selected: 0,
        };
        let mut terminal = Terminal::new(TestBackend::new(70, 12)).unwrap();
        terminal
            .draw(|f| draw_menu(f, f.area(), &menu, &Colors::default()))
            .unwrap();
        let rows = buffer_rows(terminal.backend().buffer());
        let has = |needle: &str| rows.iter().any(|r| r.contains(needle));

        assert!(has("Copy") && has("Enter copy"));
        assert!(
            has("1 Whole message  look at this https://x.dev"),
            "on one line"
        );
        assert!(has("2 https://x.dev"));
        assert!(has("3 Photo"));
    }

    #[test]
    fn open_menu_lists_targets_with_shortcuts() {
        let menu = PickMenu {
            action: MenuAction::Open,
            targets: vec![
                Target::File(MediaFile {
                    id: 1,
                    label: "Photo".into(),
                    photo: true,
                    downloaded: false,
                }),
                Target::Link("https://example.com/a".into()),
                Target::Link("https://docs.rs".into()),
            ],
            selected: 1,
        };
        let mut terminal = Terminal::new(TestBackend::new(70, 12)).unwrap();
        terminal
            .draw(|f| draw_menu(f, f.area(), &menu, &Colors::default()))
            .unwrap();
        let buf = terminal.backend().buffer();
        let rows: Vec<String> = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect();

        assert!(rows.iter().any(|r| r.contains("Open")));
        assert!(rows.iter().any(|r| r.contains("1 Photo")));
        let selected = rows
            .iter()
            .find(|r| r.contains("2 https://example.com/a"))
            .unwrap();
        assert!(selected.contains("▌"), "cursor on the selected item");
        assert!(rows.iter().any(|r| r.contains("3 https://docs.rs")));
    }

    #[test]
    fn the_composer_says_a_message_is_being_edited() {
        let colors = Colors::default();
        let users = std::collections::HashMap::new();
        let chats = crate::chats::Chats::default();
        let names = messages::Names {
            users: &users,
            chats: &chats,
        };
        let editing = Editing {
            id: 7,
            snippet: "see you at 7".into(),
            original: "see you at 7".into(),
            editable: Editable::Text,
            draft: String::new(),
            reply: None,
            attachments: Vec::new(),
        };
        let mut open = OpenChat::new(1);
        open.editing = Some(editing);
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();
        terminal
            .draw(|f| {
                let area = f.area();
                draw_composer(
                    f,
                    &mut open,
                    Writes {
                        pane: Pane::Chat,
                        sends_as: None,
                        barred: None,
                        stickers: true,
                    },
                    &names,
                    area,
                    true,
                    None,
                    &mut no_images(),
                    false,
                    &colors,
                );
            })
            .unwrap();
        let rows = buffer_rows(terminal.backend().buffer());

        assert!(rows[1].contains("▎ ✎ Edit message"), "{}", rows[1]);
        assert!(rows[2].contains("▎ see you at 7"), "{}", rows[2]);
        assert!(rows[3].contains("Write the new text…"));
        let buf = terminal.backend().buffer();
        let bar = (0..buf.area.width)
            .find(|&x| buf[(x, 1)].symbol() == "▎")
            .unwrap();
        assert_eq!(buf[(bar, 1)].fg, colors.edit);
    }

    #[test]
    fn a_voice_message_recording_takes_the_composer_over() {
        let colors = Colors::default();
        let chats = crate::chats::Chats::default();
        let users = std::collections::HashMap::new();
        let names = messages::Names {
            users: &users,
            chats: &chats,
        };
        let mut open = OpenChat::new(1);
        let mut terminal = Terminal::new(TestBackend::new(60, 3)).unwrap();
        let mut draw = |insert| {
            terminal
                .draw(|f| {
                    let area = f.area();
                    draw_composer(
                        f,
                        &mut open,
                        Writes {
                            pane: Pane::Chat,
                            sends_as: None,
                            barred: None,
                            stickers: true,
                        },
                        &names,
                        area,
                        insert,
                        Some(std::time::Duration::from_secs(65)),
                        &mut no_images(),
                        false,
                        &colors,
                    );
                })
                .unwrap();
            let buf = terminal.backend().buffer().clone();
            (buffer_rows(&buf)[1].clone(), buf[(0, 1)].fg)
        };

        let (row, frame) = draw(false);
        assert!(row.contains("● Recording 1:05"), "{row}");
        assert!(row.contains("V stop"), "{row}");
        assert!(!row.contains("Press `i`"), "no placeholder under it");
        // The frame around it is the warning color, not the usual border.
        assert_eq!(frame, colors.warning);

        // In Insert mode `V` is a letter: Esc first.
        let (row, _) = draw(true);
        assert!(row.contains("Esc then V stops it"), "{row}");
    }

    #[test]
    fn the_composer_says_which_message_a_reply_answers() {
        let colors = Colors::default();
        let users = std::collections::HashMap::from([(2, "Chardy".to_string())]);
        let chats = crate::chats::Chats::default();
        let names = messages::Names {
            users: &users,
            chats: &chats,
        };
        let reply = Replied {
            id: 7,
            sender: crate::messages::Sender::User(2),
            outgoing: false,
            snippet: "are we still on for a very long dinner tonight at the usual place".into(),
            quote: None,
            unquoted: false,
        };
        let mut open = OpenChat::new(1);
        open.reply = Some(reply);
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();
        terminal
            .draw(|f| {
                let area = f.area();
                draw_composer(
                    f,
                    &mut open,
                    Writes {
                        pane: Pane::Chat,
                        sends_as: None,
                        barred: None,
                        stickers: true,
                    },
                    &names,
                    area,
                    true,
                    None,
                    &mut no_images(),
                    false,
                    &colors,
                );
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let rows: Vec<String> = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect();

        assert!(rows[1].contains("▎ ↩ Reply to Chardy"), "{}", rows[1]);
        assert!(rows[2].contains("▎ are we still on"), "{}", rows[2]);
        assert!(rows[2].contains('…'), "a long message is cut to fit");
        assert!(
            rows[3].contains("Write a reply… · Tab for stickers"),
            "typing goes below it: {}",
            rows[3]
        );
        let tab = (0..buf.area.width)
            .find(|&x| buf[(x, 3)].symbol() == "T")
            .unwrap();
        assert_eq!(buf[(tab, 3)].fg, colors.accent, "the key stands out");
        assert_eq!(buf[(tab + 4, 3)].fg, colors.muted, "what it does doesn't");
        let bar = (0..buf.area.width)
            .find(|&x| buf[(x, 1)].symbol() == "▎")
            .unwrap();
        assert_eq!(buf[(bar, 1)].fg, colors.reply);
    }

    #[test]
    fn the_reason_in_the_box_wraps_between_thai_words() {
        let colors = Colors::default();
        let users = std::collections::HashMap::new();
        let chats = crate::chats::Chats::default();
        let names = messages::Names {
            users: &users,
            chats: &chats,
        };
        let (first, second) = ("สวัสดี", "ครับ");
        let writes = Writes {
            pane: Pane::Chat,
            sends_as: None,
            barred: Some(format!("{first}{second}")),
            stickers: true,
        };
        // Room for the first word and a column of the second.
        let width = first.width() as u16 + 1 + 4;
        let mut terminal = Terminal::new(TestBackend::new(width, 4)).unwrap();
        let (mut open, mut images) = (OpenChat::new(1), no_images());
        terminal
            .draw(|f| {
                let area = f.area();
                draw_composer(
                    f,
                    &mut open,
                    writes,
                    &names,
                    area,
                    false,
                    None,
                    &mut images,
                    false,
                    &colors,
                );
            })
            .unwrap();
        let rows = buffer_rows(terminal.backend().buffer());
        assert!(rows[2].contains(second), "{rows:?}");
    }

    #[test]
    fn a_reply_quoting_part_of_a_message_shows_that_part_over_the_composer() {
        let colors = Colors::default();
        let users = std::collections::HashMap::from([(2, "Chardy".to_string())]);
        let chats = crate::chats::Chats::default();
        let names = messages::Names {
            users: &users,
            chats: &chats,
        };
        let mut open = OpenChat::new(1);
        open.reply = Some(Replied {
            id: 7,
            sender: crate::messages::Sender::User(2),
            outgoing: false,
            snippet: "are we still on for dinner tonight".into(),
            quote: Some(crate::tg::Quote {
                text: crate::tg::plain("dinner\ntonight".into()),
                position: 20,
            }),
            unquoted: false,
        });
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();
        terminal
            .draw(|f| {
                let writes = Writes {
                    pane: Pane::Chat,
                    sends_as: None,
                    barred: None,
                    stickers: true,
                };
                let (area, mut images) = (f.area(), no_images());
                draw_composer(
                    f,
                    &mut open,
                    writes,
                    &names,
                    area,
                    true,
                    None,
                    &mut images,
                    false,
                    &colors,
                );
            })
            .unwrap();
        let rows = buffer_rows(terminal.backend().buffer());

        assert!(rows[1].contains("▎ ↩ Reply to Chardy"), "{}", rows[1]);
        assert!(
            rows[2].contains("▎ dinner tonight "),
            "on one line: {}",
            rows[2]
        );
        assert!(!rows[2].contains("still on"), "{}", rows[2]);

        // Dropped, it says so whole in a pane as narrow as a forum's chat
        // gets in a window of 80 columns, the name still there.
        let reply = open.reply.as_mut().unwrap();
        (reply.quote, reply.unquoted) = (None, true);
        let mut terminal = Terminal::new(TestBackend::new(26, 5)).unwrap();
        terminal
            .draw(|f| {
                let writes = Writes {
                    pane: Pane::Chat,
                    sends_as: None,
                    barred: None,
                    stickers: true,
                };
                let (area, mut images) = (f.area(), no_images());
                draw_composer(
                    f,
                    &mut open,
                    writes,
                    &names,
                    area,
                    true,
                    None,
                    &mut images,
                    false,
                    &colors,
                );
            })
            .unwrap();
        let rows = buffer_rows(terminal.backend().buffer());
        assert!(rows[1].contains("▎ ↩ Reply to Chardy"), "{}", rows[1]);
        assert!(rows[2].contains("▎ quote dropped · "), "{}", rows[2]);
    }

    #[test]
    fn files_to_send_are_listed_under_the_reply_and_the_text_is_their_caption() {
        let colors = Colors::default();
        let users = std::collections::HashMap::new();
        let chats = crate::chats::Chats::default();
        let names = messages::Names {
            users: &users,
            chats: &chats,
        };
        let reply = Replied {
            id: 7,
            sender: crate::messages::Sender::User(2),
            outgoing: true,
            snippet: "the trail map".into(),
            quote: None,
            unquoted: false,
        };
        let file = |name: &str, size, kind| Attachment {
            path: std::path::PathBuf::new(),
            name: name.into(),
            size,
            kind,
            identity: Default::default(),
            image_id: 0,
        };
        let photo = Kind::Photo {
            width: 4,
            height: 3,
        };
        let mut attachments = vec![
            file("sunrise.jpg", 2_200_000, photo),
            file("route.gpx", 340 * 1024, Kind::File),
        ];
        let mut images = no_images();
        let mut draw = |attachments: &[Attachment], as_files| {
            let mut open = OpenChat::new(1);
            open.reply = Some(reply.clone());
            open.attachments = attachments.to_vec();
            open.as_files = as_files;
            let rows = 2 + BAR_ROWS + attachment_rows(attachments) + 1;
            let mut terminal = Terminal::new(TestBackend::new(48, rows)).unwrap();
            terminal
                .draw(|f| {
                    let area = f.area();
                    draw_composer(
                        f,
                        &mut open,
                        Writes {
                            pane: Pane::Chat,
                            sends_as: None,
                            barred: None,
                            stickers: true,
                        },
                        &names,
                        area,
                        true,
                        None,
                        &mut images,
                        false,
                        &colors,
                    );
                })
                .unwrap();
            let buf = terminal.backend().buffer().clone();
            (buffer_rows(&buf), buf)
        };

        let (rows, buf) = draw(&attachments, false);
        assert!(rows[1].contains("↩ Reply to"), "{}", rows[1]);
        // The clip is two columns wide, so its second cell reads as a space.
        assert!(
            rows[3].contains("📎  sunrise.jpg · Photo · 2.1 MB"),
            "{}",
            rows[3]
        );
        assert!(
            rows[4].contains("📎  route.gpx · File · 340 KB"),
            "{}",
            rows[4]
        );
        assert!(rows[5].contains("Add a caption…"), "{}", rows[5]);
        let clip = column(&rows[3], "📎");
        assert_eq!(buf[(clip, 3)].fg, colors.attach);

        // Ctrl-t: photos go as files.
        let (rows, _) = draw(&attachments, true);
        assert!(
            rows[3].contains("sunrise.jpg · File, uncompressed"),
            "{}",
            rows[3]
        );
        assert!(rows[4].contains("route.gpx · File · 340 KB"), "{}", rows[4]);

        attachments.extend((0..3).map(|i| file(&format!("{i}.png"), 1024, photo)));
        let (rows, _) = draw(&attachments, false);
        assert!(rows[4].contains("route.gpx"), "{}", rows[4]);
        assert!(
            rows[5].contains("📎  3 more: 0.png, 1.png, 2.png · 3.0 KB"),
            "the rest by name: {}",
            rows[5]
        );
    }

    #[test]
    fn photos_to_send_show_their_picture_over_their_names() {
        use crate::images::Key;
        use ratatui_image::picker::{Picker, ProtocolType};
        /// What the kitty protocol puts in every cell of an image.
        const KITTY_CELL: char = '\u{10EEEE}';

        let colors = Colors::default();
        let users = std::collections::HashMap::new();
        let chats = crate::chats::Chats::default();
        let names = messages::Names {
            users: &users,
            chats: &chats,
        };
        let photo = |name: &str, width, height, image_id| Attachment {
            path: format!("/photos/{name}").into(),
            name: name.into(),
            size: 1024,
            kind: Kind::Photo { width, height },
            identity: Default::default(),
            image_id,
        };
        let notes = Attachment {
            kind: Kind::File,
            image_id: -3,
            ..photo("notes.txt", 1, 1, -3)
        };
        let attachments = [
            photo("wide.jpg", 800, 600, -1),
            notes,
            photo("tall.jpg", 600, 800, -2),
        ];
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ProtocolType::Kitty);
        let mut images = Images::new(picker, tokio::sync::mpsc::unbounded_channel().0);
        // At 10x20 px cells, four rows tall: 11 columns and 6.
        for (file_id, cols) in [(-1, 11), (-2, 6)] {
            let key = Key {
                file_id,
                cols,
                rows: 4,
                thumbnail: false,
                avatar: false,
                round: false,
            };
            let red = image::RgbImage::from_pixel(cols.into(), 8, image::Rgb([255, 0, 0]));
            images.insert_ready(key, red.into());
        }
        assert_eq!(preview_rows(&attachments, &images), 4);
        let mut draw = |width| {
            let mut open = OpenChat::new(1);
            open.attachments = attachments.to_vec();
            let rows = 2 + 4 + attachment_rows(&attachments) + 1;
            let mut terminal = Terminal::new(TestBackend::new(width, rows)).unwrap();
            terminal
                .draw(|f| {
                    let area = f.area();
                    draw_composer(
                        f,
                        &mut open,
                        Writes {
                            pane: Pane::Chat,
                            sends_as: None,
                            barred: None,
                            stickers: true,
                        },
                        &names,
                        area,
                        true,
                        None,
                        &mut images,
                        false,
                        &colors,
                    );
                })
                .unwrap();
            terminal.backend().buffer().clone()
        };
        let picture = |buf: &ratatui::buffer::Buffer, y| -> Vec<u16> {
            (0..buf.area.width)
                .filter(|&x| buf[(x, y)].symbol().contains(KITTY_CELL))
                .collect()
        };
        // By cell: a picture's cells hold more than one character each.
        let plus = |buf: &ratatui::buffer::Buffer, y| {
            (0..buf.area.width).find(|&x| buf[(x, y)].symbol() == "+")
        };

        // Inside the border and padding, side by side, a column apart. The
        // file has none.
        let buf = draw(48);
        let rows = buffer_rows(&buf);
        let wide: Vec<u16> = (2..13).collect();
        let tall: Vec<u16> = (14..20).collect();
        for y in 1..5 {
            assert_eq!(picture(&buf, y), [wide.clone(), tall.clone()].concat());
        }
        assert!(rows[5].contains("wide.jpg · Photo"), "{}", rows[5]);
        assert!(rows[6].contains("notes.txt · File"), "{}", rows[6]);
        assert!(rows[8].contains("Add a caption…"), "{}", rows[8]);

        // Too narrow for both: the one that doesn't fit is counted.
        let buf = draw(4 + 15);
        let rows = buffer_rows(&buf);
        assert_eq!(picture(&buf, 1), wide);
        assert!(rows[3].contains("+1"), "{}", rows[3]);
        assert_eq!(plus(&buf, 3), Some(14));

        // Too narrow for the count beside the first: it gives way.
        let buf = draw(4 + 12);
        let rows = buffer_rows(&buf);
        assert!(picture(&buf, 1).is_empty());
        assert!(rows[3].contains("+2"), "{}", rows[3]);
        assert_eq!(plus(&buf, 3), Some(2));
    }

    #[test]
    fn tab_in_the_attach_prompt_lists_what_matched() {
        let colors = Colors::default();
        let names: Vec<String> = (0..14).map(|i| format!("photo-{i:02}.jpg")).collect();
        let mut names = names;
        names.insert(0, "photos/".into());
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal
            .draw(|f| draw_completions(f, f.area(), &names, &colors))
            .unwrap();
        let rows = buffer_rows(terminal.backend().buffer());
        // Twelve names and a count of the rest, at the bottom.
        assert!(rows[5].contains("Matches"), "{}", rows[5]);
        assert!(rows[6].contains("photos/"), "{}", rows[6]);
        assert!(rows[17].contains("photo-10.jpg"), "{}", rows[17]);
        assert!(rows[18].contains("… 3 more"), "{}", rows[18]);
        let buf = terminal.backend().buffer();
        assert_eq!(
            buf[(column(&rows[6], "photos/"), 6)].fg,
            colors.primary,
            "folders stand out"
        );
    }

    #[test]
    fn deleting_shows_the_message_and_only_the_choices_telegram_allows() {
        use crate::tg::Deletable;
        let colors = Colors::default();
        let mut menu = DeleteMenu {
            chat_id: 1,
            message_id: 5,
            snippet: "see you at 7".into(),
            choices: Vec::new(),
            selected: 0,
        };
        let render = |menu: &DeleteMenu| -> Vec<String> {
            let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
            terminal
                .draw(|f| draw_delete(f, f.area(), menu, &colors))
                .unwrap();
            let buf = terminal.backend().buffer();
            (0..buf.area.height)
                .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
                .collect()
        };
        let has = |rows: &[String], needle: &str| rows.iter().any(|r| r.contains(needle));

        let rows = render(&menu);
        assert!(has(&rows, "Delete message"));
        assert!(has(&rows, "▎ see you at 7"), "says which message");
        assert!(has(&rows, "Checking…"), "until TDLib answers");

        menu.set_allowed(Deletable {
            for_everyone: true,
            for_me: true,
        });
        let rows = render(&menu);
        assert!(has(&rows, " 1 Delete for everyone"), "first");
        assert!(
            has(&rows, "▌2 Delete for me"),
            "under the cursor, the safer choice"
        );

        // Channels and groups only delete for everyone.
        menu.set_allowed(Deletable {
            for_everyone: true,
            for_me: false,
        });
        assert_eq!(menu.choices, [crate::app::DeleteChoice::Everyone]);
        assert!(!has(&render(&menu), "Delete for me"));
    }

    #[test]
    fn the_reaction_popup_marks_the_cursor_and_yours_and_searches_by_name() {
        let colors = Colors::default();
        let mut menu = ReactMenu::new(1, 5, "see you at 7".into());
        let render = |menu: &mut ReactMenu| {
            let mut terminal = Terminal::new(TestBackend::new(60, 16)).unwrap();
            terminal
                .draw(|f| draw_react(f, f.area(), menu, &["❤"], &colors))
                .unwrap();
            terminal.backend().buffer().clone()
        };
        let has = |rows: &[String], needle: &str| rows.iter().any(|r| r.contains(needle));

        let rows = buffer_rows(&render(&mut menu));
        assert!(has(&rows, " React "));
        assert!(has(&rows, "▎ see you at 7"), "says which message");
        assert!(has(&rows, "Loading…"), "until TDLib answers");
        assert!(
            has(&rows, " X removes all yours, also in the chat"),
            "you have ❤"
        );

        let emoji = ["👍", "👎", "❤", "🔥", "🥰", "👏", "😁", "🤔", "💔", "😍"];
        menu.set_choices(emoji.map(String::from).to_vec(), &[]);
        menu.move_by(3);
        let buf = render(&mut menu);
        let rows = buffer_rows(&buf);
        assert!(has(&rows, "[🔥"), "the cursor is in brackets");
        assert!(has(&rows, " fire  :fire:"), "and named under the grid");
        let (x, y) = (0..buf.area.height)
            .find_map(|y| {
                let x = (0..buf.area.width).find(|&x| buf[(x, y)].symbol() == "❤\u{FE0F}")?;
                Some((x, y))
            })
            .expect("❤ drawn two columns wide");
        assert_eq!(buf[(x, y)].bg, colors.your_reaction, "yours is filled in");

        menu.edit_query(|q| q.push_str("heart"));
        let rows = buffer_rows(&render(&mut menu));
        assert!(has(&rows, " / heart"));
        assert!(!has(&rows, " X removes"), "X is typed while searching");
        assert!(has(&rows, " red heart  :heart:"));
        assert!(has(&rows, "Enter take back · Esc back"), "it's yours");
        assert!(!has(&rows, "👍"), "{rows:#?}");

        menu.edit_query(|q| q.push('z'));
        assert!(has(
            &buffer_rows(&render(&mut menu)),
            "No emoji by that name"
        ));
    }

    #[test]
    fn jump_keys_are_hinted_only_where_they_work() {
        use crate::messages::{Msg, ReplyTo, SendState, Sender};
        let msg = |reply_to| Msg {
            sender: Sender::User(2),
            outgoing: false,
            date: 0,
            text: "text".into(),
            source_text: "text".into(),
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
            reply_to,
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
        };
        let mut open = OpenChat::new(1);
        open.messages.insert(1, msg(None));
        let to_first = ReplyTo {
            message_id: Some(1),
            quote: None,
        };
        open.messages.insert(2, msg(Some(to_first)));

        let mut jumps = Jumps::default();
        assert_eq!(
            jump_hints(&open, &jumps),
            ["`gd` go to replied"],
            "newest is a reply"
        );
        open.selected = Some(1);
        assert!(jump_hints(&open, &jumps).is_empty());
        jumps.leave(crate::app::Jump {
            chat_id: 1,
            topic: None,
            message_id: Some(2),
            opening: false,
        });
        assert_eq!(jump_hints(&open, &jumps), ["`Ctrl-o` back"]);
    }

    #[test]
    fn first_run_asks_for_api_credentials_and_says_where_to_get_them() {
        let colors = Colors::default();
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal
            .draw(|f| draw_login(f, &Login::new(LoginStep::ApiId), None, &colors))
            .unwrap();
        let buf = terminal.backend().buffer();
        let text: String = (0..buf.area.height)
            .flat_map(|y| (0..buf.area.width).map(move |x| (x, y)))
            .map(|(x, y)| buf[(x, y)].symbol())
            .collect();
        assert!(text.contains("Telegram API ID"));
        assert!(text.contains("my.telegram.org"), "says where to get it");
        assert!(text.contains("paste api_id"));
        assert!(
            buffer_rows(buf)
                .iter()
                .any(|r| r.contains("Or skip it all: cargo binstall tuigram-cli")),
            "offers the app with a key, on one line; help text isn't cut off"
        );
    }

    fn draw_login_rows(step: LoginStep, width: u16, height: u16) -> Vec<String> {
        let colors = Colors::default();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|f| draw_login(f, &Login::new(step), None, &colors))
            .unwrap();
        buffer_rows(terminal.backend().buffer())
    }

    const LOGIN_LINK: &str = "tg://login?token=AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA";

    #[test]
    fn the_phone_step_offers_qr_login_on_tab() {
        let rows = draw_login_rows(LoginStep::Phone, 80, 24).concat();
        assert!(
            rows.contains("scanning a QR code"),
            "help text isn't cut off"
        );
        assert!(rows.contains("Tab QR code"));
    }

    #[test]
    fn qr_login_fits_the_code_and_where_to_scan_it_in_80_by_24() {
        let colors = Colors::default();
        let link = LOGIN_LINK.to_string();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|f| {
                let login = Login::new(LoginStep::OtherDevice { link });
                draw_login(f, &login, None, &colors)
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let rows = buffer_rows(buf);
        let row = |needle: &str| rows.iter().any(|r| r.contains(needle));
        assert!(row("Link Desktop"));
        assert!(
            row("point the camera at this code"),
            "help text isn't cut off"
        );
        assert!(row("Esc use phone number"));

        let code = qr::lines(LOGIN_LINK, &colors).unwrap();
        let drawn: Vec<u16> = (0..buf.area.height)
            .filter(|&y| rows[y as usize].contains(['█', '▀', '▄']))
            .collect();
        // The first and last rows are all margin.
        assert_eq!(drawn.len(), code.len() - 2, "no row is cut off");
        let light = (0..buf.area.width)
            .filter(|&x| buf[(x, drawn[0])].bg == colors.qr_light)
            .count();
        assert_eq!(
            light,
            code[0].width(),
            "only the code and its margin are light"
        );
    }

    #[test]
    fn a_terminal_too_small_for_the_qr_code_says_how_big_it_needs_to_be() {
        let link = LOGIN_LINK.to_string();
        let rows = draw_login_rows(LoginStep::OtherDevice { link }, 80, 20);
        let text = rows.concat();
        assert!(!text.contains('█'), "no cut-off code");
        assert!(text.contains("Make the terminal at least"));
        assert!(text.contains("QR code."), "help text isn't cut off");
    }

    /// The column where `needle` starts in a buffer row; every cell there is
    /// one character.
    fn column(row: &str, needle: &str) -> u16 {
        row[..row.find(needle).unwrap()].chars().count() as u16
    }

    #[test]
    fn commands_run_only_by_their_full_name() {
        assert_eq!(Command::parse("logout"), Some(Command::Logout));
        for typo in ["", "l", "log", "logou", "logout!", "Logout", " logout"] {
            assert_eq!(Command::parse(typo), None, "{typo:?}");
        }
    }

    #[test]
    fn while_tab_goes_through_commands_the_one_put_in_is_marked() {
        let colors = Colors::default();
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        let tabbed = ("l".to_string(), 1);
        terminal
            .draw(|f| draw_commands(f, f.area(), "logout", Some(&tabbed), &colors))
            .unwrap();
        let buf = terminal.backend().buffer();
        let rows = buffer_rows(buf);
        let row = |name| rows.iter().position(|r| r.contains(name)).unwrap() as u16;
        let (leave, logout) = (row("leave"), row("logout"));
        assert_eq!(buf[(5, logout)].bg, colors.selection);
        assert_ne!(buf[(5, leave)].bg, colors.selection);
        let x = column(&rows[leave as usize], "leave");
        assert_eq!(
            buf[(x + 2, leave)].fg,
            colors.primary,
            "still fits what was typed"
        );
    }

    #[test]
    fn the_command_list_shows_every_command_and_marks_what_is_typed() {
        let colors = Colors::default();
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        terminal
            .draw(|f| draw_commands(f, f.area(), "lo", None, &colors))
            .unwrap();
        let buf = terminal.backend().buffer();
        let rows = buffer_rows(buf);
        assert!(rows.iter().any(|r| r.contains("Tab completes")));
        for command in Command::ALL {
            let y = rows
                .iter()
                .position(|r| r.contains(command.about()))
                .unwrap();
            assert!(
                rows[y].contains(command.name()),
                "name and about on one row"
            );
        }
        let y = rows.iter().position(|r| r.contains("logout")).unwrap() as u16;
        let x = column(&rows[y as usize], "logout");
        assert_eq!(buf[(x, y)].bg, colors.search, "typed part marked");
        assert_eq!(buf[(x + 2, y)].fg, colors.primary, "rest of the name not");

        terminal
            .draw(|f| draw_commands(f, f.area(), "x", None, &colors))
            .unwrap();
        let buf = terminal.backend().buffer();
        let rows = buffer_rows(buf);
        let y = rows.iter().position(|r| r.contains("logout")).unwrap() as u16;
        let x = column(&rows[y as usize], "logout");
        assert_eq!(buf[(x, y)].fg, colors.muted, "still listed, dimmed");
    }

    #[test]
    fn popups_write_in_the_themes_text_color_whatever_the_terminals_is() {
        for theme in Themes::built_in().list {
            let colors = theme.colors.unwrap();
            let mut menu = SettingsMenu {
                selected: 0,
                ..SettingsMenu::new(HelpTab::Settings, &Settings::default())
            };
            let settings = Settings {
                theme: theme.id.clone(),
                ..Settings::default()
            };
            let mut terminal = Terminal::new(TestBackend::new(70, 30)).unwrap();
            terminal
                .draw(|f| {
                    draw_settings(
                        f,
                        &mut menu,
                        &settings,
                        &Themes::built_in(),
                        &Sounds::built_in(),
                        false,
                        &colors,
                    )
                })
                .unwrap();
            let buf = terminal.backend().buffer();
            let rows = buffer_rows(buf);
            let y = rows
                .iter()
                .position(|r| r.contains("A gap between chats"))
                .unwrap();
            let x = (0..buf.area.width)
                .find(|&x| buf[(x, y as u16)].symbol() == "A")
                .unwrap();
            assert_eq!(buf[(x, y as u16)].fg, colors.fg, "{}", theme.id);
        }
    }

    #[test]
    fn keys_in_hints_stand_out_from_what_they_do() {
        let colors = Colors::default();
        let muted = Style::new().fg(colors.muted);
        let spans = hint_spans(
            "  `Alt-Enter` or `Ctrl-j` new line · `/` search",
            muted,
            &colors,
        );
        let parts: Vec<(&str, bool)> = spans
            .iter()
            .map(|s| (s.content.as_ref(), s.style.fg == Some(colors.accent)))
            .collect();
        assert_eq!(
            parts,
            [
                ("  ", false),
                ("Alt-Enter", true),
                (" or ", false),
                ("Ctrl-j", true),
                (" new line · ", false),
                ("/", true),
                (" search", false),
            ]
        );
        let plain = hint_spans("Sending…", muted, &colors);
        assert_eq!(plain.len(), 1);
        assert_eq!(plain[0].style, muted);
    }

    #[test]
    fn truncate_never_goes_over_with_emoji_sequences() {
        let hearts = "❤️".repeat(100);
        for max in [1, 2, 3, 10, 51] {
            let cut = truncate(&hearts, max);
            assert!(cut.width() <= max, "{max}: {cut:?} is {}", cut.width());
        }
        assert_eq!(truncate("short", 10), "short");
        // Hearts, then thousands of zero-width selectors: cut quickly.
        let crafted = "❤️".repeat(50) + &"\u{fe0f}".repeat(4000);
        let started = std::time::Instant::now();
        let cut = truncate(&crafted, 71);
        assert!(cut.width() <= 71 && cut.ends_with('…'));
        // Quadratic work took seconds; a loaded machine still does this in far
        // less than one.
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        assert_eq!(truncate("abcdef", 4), "abc…");
    }

    #[test]
    fn a_long_host_in_a_link_warning_keeps_its_end() {
        let colors = Colors::default();
        let host = "bank.com.secure-session-verification-portal-login-account.evil.example";
        let url = format!("https://{host}/");
        let mut confirm = Confirm::new(
            "Open this link?",
            vec![
                "The text says: bank.com".into(),
                format!("Full address:  {url}"),
            ],
            crate::app::Confirmed::OpenLink(url),
        );
        confirm.site = Some(crate::app::Site::link(host.into()));
        for width in [60, 78, 80] {
            let mut terminal = Terminal::new(TestBackend::new(width, 12)).unwrap();
            terminal
                .draw(|f| draw_confirm(f, f.area(), &confirm, false, &colors))
                .unwrap();
            let rows = buffer_rows(terminal.backend().buffer());
            let site = rows.iter().find(|r| r.contains("It goes to:")).unwrap();
            assert!(site.contains("evil.example"), "{width}: {site}");
        }
        assert_eq!(truncate_start("abcdef", 4), "…def");
        assert_eq!(truncate_start("abc", 4), "abc");
    }

    #[test]
    fn a_long_name_cant_pose_as_the_site_under_it() {
        let name = format!(
            "It\u{a0}goes\u{a0}to:\u{a0}bank.com{}",
            "\u{2800}".repeat(40)
        );
        let mut confirm = Confirm::new(
            "Open this web app?",
            vec![format!("Bot:           {name}")],
            crate::app::Confirmed::OpenWebApp {
                chat_id: 1,
                topic: None,
                bot: 2,
                url: "https://evil.example/".into(),
            },
        );
        confirm.site = Some(crate::app::Site::link("evil.example".into()));
        let mut terminal = Terminal::new(TestBackend::new(50, 12)).unwrap();
        terminal
            .draw(|f| draw_confirm(f, f.area(), &confirm, false, &Colors::default()))
            .unwrap();
        let rows = buffer_rows(terminal.backend().buffer());
        let site = rows.iter().find(|r| r.contains("evil.example")).unwrap();
        let posing = rows.iter().find(|r| r.contains("bank.com")).unwrap();
        assert!(posing.contains("Bot:"), "{posing}");
        assert!(column(posing, "to:") > column(site, "to:"), "{posing}");
    }

    #[test]
    fn what_a_web_app_learns_and_telegrams_verdict_are_read_in_full_in_a_narrow_pane() {
        let warning = "It opens in your browser signed in as you: the bot learns your name, username, photo and language.";
        let mut confirm = Confirm::new(
            "Open this web app?",
            vec![
                format!("Bot:           {}", "x".repeat(200)),
                warning.into(),
            ],
            crate::app::Confirmed::OpenWebApp {
                chat_id: 1,
                topic: None,
                bot: 2,
                url: "https://evil.example/".into(),
            },
        );
        confirm.site = Some(crate::app::Site::link("evil.example".into()));
        confirm.badge = Some(Badge::Scam);
        let mut terminal = Terminal::new(TestBackend::new(26, 24)).unwrap();
        terminal
            .draw(|f| draw_confirm(f, f.area(), &confirm, false, &Colors::default()))
            .unwrap();
        let rows = buffer_rows(terminal.backend().buffer());
        let words: Vec<&str> = rows
            .iter()
            .flat_map(|r| r.trim_matches(['│', ' ']).split_whitespace())
            .collect();
        let text = words.join(" ");
        assert!(text.contains("Telegram marks it as a SCAM"), "{rows:#?}");
        assert!(text.contains(warning), "{rows:#?}");
        let name = rows.iter().filter(|r| r.contains("xxx")).count();
        assert_eq!(name, CONFIRM_LINE_ROWS, "the name is still cut: {rows:#?}");
    }

    #[test]
    fn a_pane_too_narrow_for_the_site_after_its_label_still_shows_it() {
        let url = "https://secure.evil.example/";
        let mut confirm = Confirm::new(
            "Open this link?",
            vec![
                "The text says: bank.com".into(),
                format!("Full address:  {url}"),
            ],
            Confirmed::OpenLink(url.into()),
        );
        confirm.site = Some(crate::app::Site::link("secure.evil.example".into()));
        let drawn = |width| {
            let mut terminal = Terminal::new(TestBackend::new(width, 14)).unwrap();
            terminal
                .draw(|f| draw_confirm(f, f.area(), &confirm, false, &Colors::default()))
                .unwrap();
            buffer_rows(terminal.backend().buffer())
        };
        // The pane a forum leaves in 80 columns.
        let rows = drawn(26);
        let site = rows.iter().position(|r| r.contains("It goes to:")).unwrap();
        assert!(rows[site + 1].contains(" secure.evil.example"), "{rows:#?}");
        // One no host fits in can't be agreed to.
        let rows = drawn(20).join("\n");
        assert!(rows.contains("Make the window"), "{rows}");
        assert!(!rows.contains("y open"), "{rows}");
    }

    #[test]
    fn a_narrow_pane_shows_more_of_an_address_than_fits_after_its_label() {
        let url = "https://secure.evil.example/a/path";
        let mut confirm = Confirm::new(
            "Open this link?",
            vec![
                "The text says: a map".into(),
                format!("Full address:  {url}"),
            ],
            Confirmed::OpenLink(url.into()),
        );
        confirm.site = Some(crate::app::Site::link("secure.evil.example".into()));
        let mut terminal = Terminal::new(TestBackend::new(26, 14)).unwrap();
        terminal
            .draw(|f| draw_confirm(f, f.area(), &confirm, false, &Colors::default()))
            .unwrap();
        let rows = buffer_rows(terminal.backend().buffer());
        let text: String = rows.iter().map(|r| r.trim_matches(['│', ' '])).collect();
        assert!(text.contains(url), "{rows:#?}");
        assert!(rows.iter().any(|r| r.contains("The text says: a map")));
        // Set in, so it can't pose as the site's row.
        let site = rows.iter().find(|r| r.contains("It goes to:")).unwrap();
        let address = rows.iter().find(|r| r.contains("https://")).unwrap();
        assert!(column(address, "https://") > column(site, "It goes to:"));
    }

    #[test]
    fn an_address_of_any_length_can_be_asked_about() {
        let confirm = Confirm::new(
            "Open this link?",
            vec!["x".repeat(usize::from(u16::MAX) - 2)],
            Confirmed::OpenLink("https://evil.example/".into()),
        );
        let area = Rect::new(0, 0, 60, 14);
        assert_eq!(confirm_width(area, &confirm), 60);
    }

    #[test]
    fn a_narrow_pane_still_names_the_keys_of_a_confirmation() {
        crate::lang::set(crate::lang::Lang::Ru);
        let confirm = Confirm::new("Прокси?", vec![], Confirmed::UseProxy(String::new()));
        let mut terminal = Terminal::new(TestBackend::new(24, 8)).unwrap();
        terminal
            .draw(|f| draw_confirm(f, f.area(), &confirm, false, &Colors::default()))
            .unwrap();
        crate::lang::set(crate::lang::Lang::En);
        let rows = buffer_rows(terminal.backend().buffer()).join("\n");
        assert!(rows.contains(" y · Esc "), "{rows}");
    }

    #[test]
    fn labels_by_a_site_are_as_wide_as_confirm_lines_takes_them_in_every_language() {
        use crate::lang::{Lang, set, t};
        for lang in [Lang::En, Lang::Ru, Lang::Vi] {
            set(lang);
            for label in [
                t("The text says: "),
                t("Full address:  "),
                t("Proxy:         "),
                t("Bot:           "),
            ] {
                assert_eq!(label.chars().count(), CONFIRM_LABEL, "{label:?}");
                assert_eq!(label.width(), CONFIRM_LABEL, "{label:?}");
            }
        }
        set(Lang::En);
    }

    #[test]
    fn a_warning_without_a_site_is_read_in_full_too() {
        let warning = "Telegram would see your IP address, and your network that you use Telegram.";
        let confirm = Confirm::new(
            "Connect directly?",
            vec!["tuigram would stop using it.".into(), warning.into()],
            Confirmed::NoProxy,
        );
        let mut terminal = Terminal::new(TestBackend::new(26, 14)).unwrap();
        terminal
            .draw(|f| draw_confirm(f, f.area(), &confirm, false, &Colors::default()))
            .unwrap();
        let rows = buffer_rows(terminal.backend().buffer());
        assert!(
            rows.iter().any(|r| r.contains("use Telegram.")),
            "{rows:#?}"
        );
    }

    #[test]
    fn a_files_warning_and_its_kind_are_read_in_full_in_a_narrow_pane() {
        let warning = "Files like this can run programs on your computer.";
        let mut confirm = Confirm::new(
            format!("Open {}.pdf.command?", "invoice".repeat(9)),
            vec![warning.into()],
            Confirmed::OpenFile("/tmp/x.command".into()),
        );
        confirm.badge = Some(Badge::Fake);
        let mut terminal = Terminal::new(TestBackend::new(18, 24)).unwrap();
        terminal
            .draw(|f| draw_confirm(f, f.area(), &confirm, false, &Colors::default()))
            .unwrap();
        let rows = buffer_rows(terminal.backend().buffer());
        let text: Vec<&str> = rows
            .iter()
            .flat_map(|r| r.trim_matches(['│', ' ']).split_whitespace())
            .collect();
        let text = text.join(" ");
        assert!(text.contains(warning), "{rows:#?}");
        assert!(text.contains("FAKE: it poses as someone else"), "{rows:#?}");
        assert!(
            text.contains(".command?"),
            "what would open shows its extension: {rows:#?}"
        );
    }

    #[test]
    fn a_long_address_cant_pose_as_the_site_over_it() {
        // At some width, it wraps right before the words that pose.
        let url = format!(
            "https://evil.example/{}It\u{2800}goes\u{2800}to:\u{2800}bank.com",
            "x".repeat(60)
        );
        let mut confirm = Confirm::new(
            "Open this link?",
            vec![
                "The text says: a map".into(),
                format!("Full address:  {url}"),
            ],
            crate::app::Confirmed::OpenLink(url),
        );
        confirm.site = Some(crate::app::Site::link("evil.example".into()));
        for width in 40..100 {
            let mut terminal = Terminal::new(TestBackend::new(width, 14)).unwrap();
            terminal
                .draw(|f| draw_confirm(f, f.area(), &confirm, false, &Colors::default()))
                .unwrap();
            let rows = buffer_rows(terminal.backend().buffer());
            let label = rows.iter().find(|r| r.contains("The text says:")).unwrap();
            let left = column(label, "The text says:");
            for row in rows.iter().filter(|r| r.contains("It\u{2800}goes")) {
                let posing = column(row, "It\u{2800}goes");
                assert!(posing > left, "{width}: {row}");
            }
        }
    }

    #[test]
    fn a_disguised_link_asks_first_and_shows_where_it_goes() {
        let colors = Colors::default();
        let mut confirm = Confirm::new(
            "Open this link?",
            vec![
                "The text says: bank.com".into(),
                "Full address:  https://evil.example/login".into(),
            ],
            crate::app::Confirmed::OpenLink("https://evil.example/login".into()),
        );
        confirm.site = Some(crate::app::Site::link("evil.example".into()));
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        terminal
            .draw(|f| draw_confirm(f, f.area(), &confirm, false, &colors))
            .unwrap();
        let buf = terminal.backend().buffer();
        let rows = buffer_rows(buf);
        let row = |needle: &str| rows.iter().position(|r| r.contains(needle));
        assert!(row("Open this link?").is_some());
        assert!(row("The text says: bank.com").is_some());
        assert!(row("It goes to:    evil.example").is_some());
        assert!(row("Full address:  https://evil.example/login").is_some());
        let keys = row("y open · Esc cancel").expect("says how to answer");
        let x = column(&rows[keys], "y open");
        assert_eq!(
            buf[(x - 2, keys as u16)].fg,
            colors.warning,
            "warning border"
        );
    }

    #[test]
    fn telegrams_verdict_on_a_chat_to_join_cant_be_pushed_out_by_a_long_name() {
        let colors = Colors::default();
        let padded = format!("Official Support{} ✓", "\u{2800}".repeat(120));
        let mut confirm = Confirm::new(
            "Join this group?",
            vec![padded, "A group with 5000 members.".into()],
            crate::app::Confirmed::JoinLink {
                link: "https://t.me/+x".into(),
                request: "https://t.me/+x".into(),
                channel: false,
            },
        );
        confirm.badge = Some(Badge::Scam);
        let mut terminal = Terminal::new(TestBackend::new(60, 10)).unwrap();
        terminal
            .draw(|f| draw_confirm(f, f.area(), &confirm, false, &colors))
            .unwrap();
        let buf = terminal.backend().buffer();
        let rows = buffer_rows(buf);
        let verdict = rows
            .iter()
            .position(|r| r.contains("Telegram marks it as a SCAM"))
            .expect("its own line");
        let name = rows.iter().position(|r| r.contains("Official")).unwrap();
        assert!(verdict < name, "before the name: {rows:#?}");
        // The name wraps, but only so far: what follows it stays in sight.
        let about = rows
            .iter()
            .position(|r| r.contains("A group with 5000 members."))
            .expect("not pushed out");
        assert_eq!(about, name + CONFIRM_LINE_ROWS, "{rows:#?}");
        let x = column(&rows[verdict], "SCAM");
        assert_eq!(buf[(x, verdict as u16)].fg, colors.error);
        let keys = rows.iter().position(|r| r.contains("y join")).unwrap();
        let x = column(&rows[keys], "y join");
        assert_eq!(buf[(x - 2, keys as u16)].fg, colors.error, "red border");
    }

    #[test]
    fn highlight_marks_every_match() {
        let colors = Colors::default();
        let spans = highlight("Alice & ALI", "ali", Style::new(), &colors);
        let lit: Vec<&str> = spans
            .iter()
            .filter(|s| s.style.bg == Some(colors.search))
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(lit, ["Ali", "ALI"]);
        let all: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(all, "Alice & ALI");
    }

    #[test]
    fn highlighted_chats_get_their_own_title_color() {
        let colors = Colors::default();
        let mut chats = crate::chats::Chats::default();
        chats.set_my_id(7);
        chats.set_highlighted(&[3, 7]);
        assert_eq!(title_style(&chats, 3, &colors).fg, Some(colors.highlighted));
        assert_eq!(
            title_style(&chats, 7, &colors).fg,
            Some(colors.highlighted),
            "a highlight beats the Saved Messages color"
        );
        chats.toggle_highlight(7);
        assert_eq!(title_style(&chats, 7, &colors).fg, Some(colors.primary));
        assert_eq!(title_style(&chats, 4, &colors).fg, None);
    }

    #[test]
    fn the_settings_list_the_sounds_after_the_checkboxes_and_mark_the_one_in_use() {
        let settings = Settings {
            notification_sound: Some("pop".into()),
            ..Settings::default()
        };
        let mut menu = SettingsMenu {
            selected: SettingsMenu::SOUNDS,
            ..SettingsMenu::new(HelpTab::Settings, &settings)
        };
        let (themes, sounds) = (Themes::built_in(), Sounds::built_in());
        let colors = Colors::default();
        let mut terminal = Terminal::new(TestBackend::new(70, 60)).unwrap();
        let mut draw = |menu: &mut SettingsMenu, over_ssh| {
            terminal
                .draw(|f| draw_settings(f, menu, &settings, &themes, &sounds, over_ssh, &colors))
                .unwrap();
            buffer_rows(terminal.backend().buffer())
        };
        let rows = draw(&mut menu, false);
        let at = |needle: &str| rows.iter().position(|r| r.contains(needle)).unwrap();
        assert!(at("Sound for new messages") > at("Take the ones others start"));
        let focused = at("Also while tuigram's window is focused");
        assert_eq!(focused, at("Sound for new messages") + 1);
        assert!(rows[focused].contains("[ ]"), "off unless asked for");
        assert_eq!(at("None"), focused + 1);
        assert!(rows[at("None")].contains("▌ ○"), "cursor on None");
        assert!(rows[at("Pop")].contains("●"), "Pop is in use");
        for sound in ["Ding", "Chime", "Trill", "Knock"] {
            assert!(rows[at(sound)].contains("○"), "{sound}");
        }
        assert!(rows.iter().any(|r| r.contains("Enter or Space use")));
        assert!(!rows.iter().any(|r| r.contains("SSH")));

        let rows = draw(&mut menu, true);
        let at = |needle: &str| rows.iter().position(|r| r.contains(needle)).unwrap();
        assert_eq!(
            at("Not played over SSH"),
            at("Sound for new messages") + 1,
            "said under the heading"
        );
    }

    #[test]
    fn settings_list_every_theme_last_and_mark_the_saved_one() {
        // On Latte while Mocha is saved.
        let mut menu = SettingsMenu {
            selected: SettingsMenu::themes(&Sounds::built_in()),
            ..SettingsMenu::new(HelpTab::Settings, &Settings::default())
        };
        let themes = Themes::built_in();
        let colors = themes.colors("latte").unwrap();
        // Tall enough for the checkboxes and the sounds above the themes.
        let mut terminal = Terminal::new(TestBackend::new(60, 60)).unwrap();
        terminal
            .draw(|f| {
                draw_settings(
                    f,
                    &mut menu,
                    &Settings::default(),
                    &themes,
                    &Sounds::built_in(),
                    false,
                    &colors,
                )
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let rows = buffer_rows(buf);
        let at = |needle: &str| rows.iter().position(|r| r.contains(needle)).unwrap();
        let row = |needle: &str| &rows[at(needle)];

        assert!(row("Settings").contains("Settings"));
        assert!(
            at("Theme") > at("Back to Normal mode"),
            "after the checkboxes"
        );
        assert!(row("Catppuccin Latte").contains("▌ ○"), "cursor on Latte");
        assert!(row("Catppuccin Frappé").contains("○"));
        assert!(row("Catppuccin Macchiato").contains("○"));
        assert!(row("Catppuccin Mocha").contains("●"), "Mocha is saved");
        for theme in [
            "Tokyo Night",
            "Dracula",
            "Gruvbox Dark",
            "Nord",
            "Rosé Pine",
        ] {
            assert!(row(theme).contains("○"), "{theme}");
        }

        // The popup paints its own background, so it covers what's below.
        let y = rows.iter().position(|r| r.contains("Frappé")).unwrap() as u16;
        let x = (0..buf.area.width)
            .find(|&x| buf[(x, y)].symbol() == "C")
            .unwrap();
        assert_eq!(buf[(x, y)].bg, colors.popup_bg);
    }

    #[test]
    fn the_settings_scroll_to_the_cursor_and_dim_a_theme_that_cant_be_used() {
        let dir = std::env::temp_dir().join(format!("tuigram-popup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("zz-broken.toml"), "inherits = 3").unwrap();
        let themes = Themes::load(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        let colors = Colors::default();
        let mut menu = SettingsMenu::new(HelpTab::Settings, &Settings::default());
        // Too short for every row.
        let mut terminal = Terminal::new(TestBackend::new(70, 16)).unwrap();
        let mut draw = |menu: &mut SettingsMenu| {
            terminal
                .draw(|f| {
                    draw_settings(
                        f,
                        menu,
                        &Settings::default(),
                        &themes,
                        &Sounds::built_in(),
                        false,
                        &colors,
                    )
                })
                .unwrap();
            terminal.backend().buffer().clone()
        };
        let has = |rows: &[String], needle: &str| rows.iter().any(|r| r.contains(needle));

        let rows = buffer_rows(&draw(&mut menu));
        assert!(has(&rows, "Notifications") && !has(&rows, "Rosé Pine"));

        // On the last theme, the lines after it show too.
        menu.selected = SettingsMenu::themes(&Sounds::built_in()) + themes.list.len() - 1;
        let buf = draw(&mut menu);
        let rows = buffer_rows(&buf);
        assert!(
            has(&rows, "▌ ○ zz-broken"),
            "the user's after the built-in ones"
        );
        assert!(has(&rows, "Your own themes go in"));
        assert!(!has(&rows, "Notifications"), "scrolled past");
        let y = rows.iter().position(|r| r.contains("zz-broken")).unwrap();
        let x = column(&rows[y], "zz-broken");
        assert_eq!(buf[(x, y as u16)].fg, colors.muted, "dimmed");

        // Back up on the first theme, its heading shows above it.
        menu.selected = SettingsMenu::themes(&Sounds::built_in());
        let rows = buffer_rows(&draw(&mut menu));
        let at = |needle: &str| rows.iter().position(|r| r.contains(needle)).unwrap();
        assert_eq!(at("Catppuccin Latte"), at("Theme") + 1);
        assert!(!has(&rows, "Notifications"));
    }

    #[test]
    fn every_settings_label_is_in_its_rows_place() {
        let (sounds, themes) = (Sounds::built_in(), Themes::built_in());
        let labels = setting_labels(&sounds, &themes);
        for (row, label) in [
            (SettingsMenu::LANGUAGE, "English"),
            (SettingsMenu::NOTIFICATIONS, "New messages, while"),
            (SettingsMenu::NOTIFY_TEXT, "What they show"),
            (SettingsMenu::CHAT_GAPS, "A gap between chats"),
            (SettingsMenu::UNREAD_FIRST, "Unread chats first"),
            (SettingsMenu::LIST_RIGHT, "On the right side"),
            (SettingsMenu::BLOCK_GAPS, "A gap between messages"),
            (SettingsMenu::VIDEO_SIZE, "Video messages"),
            (SettingsMenu::COMMENTS_POPUP, "A post's comments in a popup"),
            (SettingsMenu::CORNERS, "Round corners"),
            (SettingsMenu::PILLS, "Round pills"),
            (SettingsMenu::ANIMATIONS, "Animations"),
            (SettingsMenu::AFTER_SEND, "Back to Normal mode"),
            (SettingsMenu::WRAP_COMPOSER, "Wrap long lines"),
            (SettingsMenu::SECRET_CHATS, "Take the ones others start"),
            (SettingsMenu::SOUND_FOCUSED, "Also while tuigram's"),
            (SettingsMenu::SOUNDS, "None"),
            (SettingsMenu::SOUNDS + 1, &sounds.list[0].label),
            (SettingsMenu::themes(&sounds), &themes.list[0].label),
        ] {
            assert!(labels[row].1.starts_with(label), "{row}: {}", labels[row].1);
        }
        let rows = SettingsMenu::themes(&sounds) + themes.list.len();
        assert_eq!(labels.len(), rows);
    }

    #[test]
    fn the_help_popup_grows_by_its_search_row_where_the_window_has_room() {
        let settings = Settings::default();
        let mut menu = SettingsMenu {
            query: Some(String::new()),
            ..SettingsMenu::new(HelpTab::Shortcuts, &settings)
        };
        let tall = help::height() as u16 + 10;
        let mut terminal = Terminal::new(TestBackend::new(250, tall)).unwrap();
        terminal
            .draw(|f| {
                let (themes, sounds) = (Themes::built_in(), Sounds::built_in());
                let colors = Colors::default();
                draw_settings(f, &mut menu, &settings, &themes, &sounds, false, &colors)
            })
            .unwrap();
        let rows = buffer_rows(terminal.backend().buffer());
        let last = "Go ahead or not, when tuigram asks first";
        assert!(rows.iter().any(|r| r.contains(last)), "{rows:#?}");
    }

    #[test]
    fn every_setting_is_drawn_once_in_its_rows_order() {
        let (sounds, themes) = (Sounds::built_in(), Themes::built_in());
        let settings = Settings::default();
        let mut menu = SettingsMenu::new(HelpTab::Settings, &settings);
        let mut terminal = Terminal::new(TestBackend::new(100, 300)).unwrap();
        terminal
            .draw(|f| {
                let colors = Colors::default();
                draw_settings(f, &mut menu, &settings, &themes, &sounds, false, &colors)
            })
            .unwrap();
        let mut drawn: Vec<usize> = menu.drawn.rows.iter().flatten().copied().collect();
        drawn.dedup();
        let rows = setting_labels(&sounds, &themes).len();
        assert_eq!(drawn, (0..rows).collect::<Vec<_>>());
    }

    #[test]
    fn a_settings_search_keeps_the_hints_and_notes_of_what_it_lists() {
        let sounds = Sounds::built_in();
        let mut themes = Themes::built_in();
        themes.dir = Some(std::path::PathBuf::from("/nowhere/themes"));
        let draw = |query: &str, selected: usize| {
            let settings = Settings::default();
            let mut menu = SettingsMenu {
                selected,
                query: Some(query.into()),
                ..SettingsMenu::new(HelpTab::Settings, &settings)
            };
            let mut terminal = Terminal::new(TestBackend::new(120, 60)).unwrap();
            terminal
                .draw(|f| {
                    let colors = Colors::default();
                    draw_settings(f, &mut menu, &settings, &themes, &sounds, true, &colors)
                })
                .unwrap();
            buffer_rows(terminal.backend().buffer())
        };
        let has = |rows: &[String], text: &str| rows.iter().any(|r| r.contains(text));
        let first_theme = SettingsMenu::themes(&sounds);
        let rows = draw(&themes.list[0].label, first_theme);
        assert!(has(&rows, "Enter use"), "{rows:#?}");
        assert!(has(&rows, "Your own themes go in"), "{rows:#?}");
        assert!(!has(&rows, "Not played over SSH"), "{rows:#?}");
        let rows = draw("sound", SettingsMenu::SOUNDS);
        assert!(has(&rows, "Not played over SSH"), "{rows:#?}");
        assert!(!has(&rows, "Your own themes go in"), "{rows:#?}");
        let rows = draw("animations", SettingsMenu::ANIMATIONS);
        assert!(has(&rows, "Enter change"), "{rows:#?}");
        let rows = draw("zzzz", SettingsMenu::ANIMATIONS);
        assert!(!has(&rows, "Enter"), "nothing to change: {rows:#?}");
    }

    #[test]
    fn notifications_show_as_a_checkbox() {
        let colors = Colors::default();
        let mut menu = SettingsMenu {
            selected: SettingsMenu::NOTIFICATIONS,
            ..SettingsMenu::new(HelpTab::Settings, &Settings::default())
        };
        let mut terminal = Terminal::new(TestBackend::new(70, 14)).unwrap();
        let mut draw = |notifications| {
            let settings = Settings {
                notifications,
                ..Settings::default()
            };
            terminal
                .draw(|f| {
                    draw_settings(
                        f,
                        &mut menu,
                        &settings,
                        &Themes::built_in(),
                        &Sounds::built_in(),
                        false,
                        &colors,
                    )
                })
                .unwrap();
            buffer_rows(terminal.backend().buffer())
        };
        let row = |rows: &[String], needle: &str| {
            rows.iter().find(|r| r.contains(needle)).unwrap().clone()
        };

        let rows = draw(Notifications::Auto);
        assert!(row(&rows, "Notifications").contains("Notifications"));
        assert!(row(&rows, "New messages").contains("▌ [✓] New messages"));
        assert!(
            row(&rows, "Space change").contains("Esc close"),
            "key hints"
        );

        let rows = draw(Notifications::Off);
        assert!(row(&rows, "New messages").contains("▌ [ ] New messages"));
    }

    #[test]
    fn gaps_and_normal_mode_after_sending_are_checkboxes() {
        let colors = Colors::default();
        let mut menu = SettingsMenu {
            selected: SettingsMenu::AFTER_SEND,
            ..SettingsMenu::new(HelpTab::Settings, &Settings::default())
        };
        let mut terminal = Terminal::new(TestBackend::new(70, 22)).unwrap();
        let mut draw = |gaps, normal_after_send| {
            let settings = Settings {
                chat_gaps: gaps,
                block_gaps: gaps,
                normal_after_send,
                ..Settings::default()
            };
            terminal
                .draw(|f| {
                    draw_settings(
                        f,
                        &mut menu,
                        &settings,
                        &Themes::built_in(),
                        &Sounds::built_in(),
                        false,
                        &colors,
                    )
                })
                .unwrap();
            buffer_rows(terminal.backend().buffer())
        };
        let row = |rows: &[String], needle: &str| {
            rows.iter().find(|r| r.contains(needle)).unwrap().clone()
        };

        let rows = draw(true, false);
        assert!(row(&rows, "Chat list").contains("Chat list"));
        assert!(row(&rows, "A gap between chats").contains("  [✓] A gap between chats"));
        assert!(row(&rows, "Messages").contains("Messages"));
        assert!(row(&rows, "A gap between messages").contains("  [✓] A gap between messages"));
        assert!(row(&rows, "Composer").contains("Composer"));
        assert!(row(&rows, "Back to Normal").contains("▌ [ ] Back to Normal mode after sending"));
        assert!(row(&rows, "Space change").contains("Esc close"));

        let rows = draw(false, true);
        assert!(row(&rows, "A gap between chats").contains("[ ] A gap between chats"));
        assert!(row(&rows, "A gap between messages").contains("[ ] A gap between"));
        assert!(row(&rows, "Back to Normal").contains("▌ [✓] Back to Normal mode"));
    }

    #[test]
    fn in_russian_the_login_screen_says_every_step_in_full() {
        crate::lang::set(crate::lang::Lang::Ru);
        let rows = draw_login_rows(LoginStep::Phone, 80, 24);
        let text = rows.concat();
        assert!(text.contains(" Вход "), "{rows:#?}");
        assert!(text.contains("Номер телефона"));
        assert!(
            text.contains("телефоне."),
            "help text isn't cut off: {rows:#?}"
        );
        assert!(text.contains("Enter отправить · Tab QR-код · Ctrl-c выход"));

        let rows = draw_login_rows(LoginStep::ApiId, 80, 24);
        assert!(
            rows.iter()
                .any(|r| r.contains("Или без всего этого: cargo binstall tuigram-cli")),
            "the last line isn't cut off: {rows:#?}"
        );

        let bad = LoginStep::BadProxy {
            from: "TG_PROXY",
            why: "Unsupported proxy secret".into(),
        };
        let rows = draw_login_rows(bad, 80, 24);
        let text = rows.concat();
        assert!(text.contains("Не удаётся использовать TG_PROXY"));
        assert!(
            text.contains("прокси."),
            "help text isn't cut off: {rows:#?}"
        );

        let link = LOGIN_LINK.to_string();
        let step = LoginStep::OtherDevice { link: link.clone() };
        let rows = draw_login_rows(step, 80, 24);
        let text = rows.concat();
        assert!(text.contains("Отсканируйте QR-код"));
        assert!(text.contains("код."), "help text isn't cut off: {rows:#?}");
        assert!(text.contains("Esc войти по номеру · Ctrl-c выход"));
        let text = draw_login_rows(LoginStep::OtherDevice { link }, 80, 20).concat();
        assert!(text.contains("64×24"), "{text}");
    }

    #[test]
    fn in_russian_popups_are_wide_enough_for_their_keys() {
        crate::lang::set(crate::lang::Lang::Ru);
        let colors = Colors::default();
        let render = |width, draw: &dyn Fn(&mut Frame)| {
            let mut terminal = Terminal::new(TestBackend::new(width, 14)).unwrap();
            terminal.draw(|f| draw(f)).unwrap();
            buffer_rows(terminal.backend().buffer())
        };
        let has = |rows: &[String], needle: &str| rows.iter().any(|r| r.contains(needle));

        let menu = DeleteMenu {
            chat_id: 1,
            message_id: 5,
            snippet: "до встречи".into(),
            choices: Vec::new(),
            selected: 0,
        };
        let rows = render(60, &|f| draw_delete(f, f.area(), &menu, &colors));
        assert!(has(&rows, " Удалить сообщение "));
        assert!(has(&rows, "Проверка…"), "until TDLib answers");
        assert!(has(&rows, "Enter удалить · Esc отмена"));

        let menu = PickMenu {
            action: MenuAction::Copy,
            targets: vec![Target::Link("https://x.dev".into())],
            selected: 0,
        };
        let rows = render(70, &|f| draw_menu(f, f.area(), &menu, &colors));
        assert!(has(&rows, " Скопировать "));
        assert!(
            has(&rows, "Enter скопировать · 1-9 выбор · Esc закрыть"),
            "the keys aren't cut off: {rows:#?}"
        );

        let menu = VoteMenu {
            chat_id: 1,
            message_id: 5,
            question: "Куда?".into(),
            answers: vec!["Сюда".into(), "Туда".into()],
            ticked: vec![false, false],
            several: true,
            can_retract: true,
            selected: 0,
        };
        let rows = render(70, &|f| draw_vote(f, f.area(), &menu, &colors));
        assert!(has(&rows, " Голосование "));
        assert!(has(&rows, "Отменить голос"));
        assert!(
            has(&rows, "Space отметить · Enter голосовать · Esc закрыть"),
            "the keys aren't cut off: {rows:#?}"
        );

        let confirm = Confirm::new(
            "Выйти из аккаунта?",
            vec!["Затем можно войти снова.".into()],
            Confirmed::Logout,
        );
        let rows = render(70, &|f| draw_confirm(f, f.area(), &confirm, false, &colors));
        assert!(
            has(&rows, " y выйти из аккаунта · Esc отмена "),
            "{rows:#?}"
        );
    }

    #[test]
    fn in_russian_who_is_typing_agrees_with_how_many_are() {
        use tdlib_rs::enums::{ChatAction, MessageSender};
        use tdlib_rs::types::MessageSenderUser;

        crate::lang::set(crate::lang::Lang::Ru);
        let mut chats = crate::chats::Chats::default();
        chats.add_local(1, "Leo", None).is_private = true;
        chats.add_local(-100, "Rustaceans", None);
        let user = |user_id| MessageSender::User(MessageSenderUser { user_id });
        chats.set_action(1, None, &user(7), &ChatAction::RecordingVoiceNote);
        chats.set_action(-100, None, &user(7), &ChatAction::Typing);
        let users = std::collections::HashMap::from([
            (7, "Leo".to_string()),
            (8, "Maya".to_string()),
            (9, "Sam".to_string()),
        ]);
        let doing = |chats: &crate::chats::Chats, id| {
            let names = messages::Names {
                users: &users,
                chats,
            };
            activity(chats.get(id).unwrap(), &names, None)
        };
        assert_eq!(doing(&chats, 1).as_deref(), Some("записывает голосовое…"));
        assert_eq!(doing(&chats, -100).as_deref(), Some("Leo печатает…"));

        chats.set_action(-100, None, &user(8), &ChatAction::Typing);
        assert_eq!(doing(&chats, -100).as_deref(), Some("Leo и Maya печатают…"));
        chats.set_action(-100, None, &user(9), &ChatAction::Typing);
        assert_eq!(doing(&chats, -100).as_deref(), Some("3 человека печатают…"));
    }

    #[test]
    fn in_vietnamese_the_login_screen_says_every_step_in_full() {
        crate::lang::set(crate::lang::Lang::Vi);
        let rows = draw_login_rows(LoginStep::Phone, 80, 24);
        let text = rows.concat();
        assert!(text.contains(" Đăng nhập "), "{rows:#?}");
        assert!(text.contains("Số điện thoại"));
        assert!(
            text.contains("thoại."),
            "help text isn't cut off: {rows:#?}"
        );
        assert!(text.contains("Enter gửi · Tab mã QR · Ctrl-c thoát"));

        let rows = draw_login_rows(LoginStep::ApiId, 80, 24);
        assert!(
            rows.iter()
                .any(|r| r.contains("Hoặc bỏ qua tất cả: cargo binstall tuigram-cli")),
            "the last line isn't cut off: {rows:#?}"
        );

        let bad = LoginStep::BadProxy {
            from: "TG_PROXY",
            why: "Unsupported proxy secret".into(),
        };
        let rows = draw_login_rows(bad, 80, 24);
        let text = rows.concat();
        assert!(text.contains("Không thể dùng TG_PROXY"));
        assert!(
            text.contains("proxy."),
            "help text isn't cut off: {rows:#?}"
        );

        let link = LOGIN_LINK.to_string();
        let step = LoginStep::OtherDevice { link: link.clone() };
        let rows = draw_login_rows(step, 80, 24);
        let text = rows.concat();
        assert!(text.contains("Quét mã QR"));
        assert!(text.contains("này."), "help text isn't cut off: {rows:#?}");
        assert!(text.contains("Esc dùng số điện thoại · Ctrl-c thoát"));
        let rows = draw_login_rows(LoginStep::OtherDevice { link }, 80, 20);
        let text = rows.concat();
        assert!(text.contains("64 cột × 24"), "{rows:#?}");
        assert!(text.contains("QR."), "help text isn't cut off: {rows:#?}");
    }

    #[test]
    fn in_vietnamese_popups_are_wide_enough_for_their_keys() {
        crate::lang::set(crate::lang::Lang::Vi);
        let colors = Colors::default();
        let render = |width, draw: &dyn Fn(&mut Frame)| {
            let mut terminal = Terminal::new(TestBackend::new(width, 16)).unwrap();
            terminal.draw(|f| draw(f)).unwrap();
            buffer_rows(terminal.backend().buffer())
        };
        let has = |rows: &[String], needle: &str| rows.iter().any(|r| r.contains(needle));

        let menu = DeleteMenu {
            chat_id: 1,
            message_id: 5,
            snippet: "hẹn gặp lại".into(),
            choices: Vec::new(),
            selected: 0,
        };
        let rows = render(60, &|f| draw_delete(f, f.area(), &menu, &colors));
        assert!(has(&rows, " Xóa tin nhắn "));
        assert!(has(&rows, "Đang kiểm tra…"), "until TDLib answers");
        assert!(has(&rows, "Enter xóa · Esc hủy"));

        let menu = PickMenu {
            action: MenuAction::Copy,
            targets: vec![Target::Link("https://x.dev".into())],
            selected: 0,
        };
        let rows = render(70, &|f| draw_menu(f, f.area(), &menu, &colors));
        assert!(has(&rows, " Sao chép "));
        assert!(
            has(&rows, "Enter sao chép · 1-9 chọn · Esc đóng"),
            "the keys aren't cut off: {rows:#?}"
        );

        let menu = VoteMenu {
            chat_id: 1,
            message_id: 5,
            question: "Đi đâu?".into(),
            answers: vec!["Đây".into(), "Kia".into()],
            ticked: vec![false, false],
            several: true,
            can_retract: true,
            selected: 0,
        };
        let rows = render(70, &|f| draw_vote(f, f.area(), &menu, &colors));
        assert!(has(&rows, " Bỏ phiếu "));
        assert!(has(&rows, "Rút lại phiếu bầu"));
        assert!(
            has(&rows, "Space đánh dấu · Enter bỏ phiếu · Esc đóng"),
            "the keys aren't cut off: {rows:#?}"
        );

        // The `R` popup has a width of its own.
        let mut menu = ReactMenu::new(1, 5, "hẹn gặp lại".into());
        let mut terminal = Terminal::new(TestBackend::new(60, 16)).unwrap();
        terminal
            .draw(|f| draw_react(f, f.area(), &mut menu, &["❤"], &colors))
            .unwrap();
        let rows = buffer_rows(terminal.backend().buffer());
        assert!(has(&rows, " Thả cảm xúc "));
        assert!(
            has(&rows, " X gỡ hết cảm xúc, cả trong trò chuyện"),
            "{rows:#?}"
        );
        assert!(
            has(&rows, "/ tìm · Enter thả cảm xúc · Esc đóng"),
            "the keys aren't cut off: {rows:#?}"
        );
    }

    #[test]
    fn in_vietnamese_who_is_typing_is_said_in_its_own_order() {
        use tdlib_rs::enums::{ChatAction, MessageSender};
        use tdlib_rs::types::MessageSenderUser;

        crate::lang::set(crate::lang::Lang::Vi);
        let mut chats = crate::chats::Chats::default();
        chats.add_local(-100, "Rustaceans", None);
        let user = |user_id| MessageSender::User(MessageSenderUser { user_id });
        chats.set_action(-100, None, &user(7), &ChatAction::Typing);
        let users = std::collections::HashMap::from([
            (7, "Leo".to_string()),
            (8, "Maya".to_string()),
            (9, "Sam".to_string()),
        ]);
        let doing = |chats: &crate::chats::Chats| {
            let names = messages::Names {
                users: &users,
                chats,
            };
            activity(chats.get(-100).unwrap(), &names, None).unwrap()
        };
        // The words for what they do come from the chat list's own table.
        let typing = crate::chats::doing_words("typing", true);
        assert_eq!(doing(&chats), format!("Leo {typing}…"));
        chats.set_action(-100, None, &user(8), &ChatAction::Typing);
        assert_eq!(doing(&chats), format!("Leo và Maya {typing}…"));
        chats.set_action(-100, None, &user(9), &ChatAction::Typing);
        assert_eq!(doing(&chats), format!("3 người {typing}…"));
    }

    #[test]
    fn in_vietnamese_the_status_bar_names_the_mode_and_back_follows_the_list() {
        let dir = std::env::temp_dir().join("tuigram-test-vietnamese-status");
        std::fs::create_dir_all(&dir).unwrap();
        let tg = crate::tg::Tg::detached(tokio::sync::mpsc::unbounded_channel().0);
        let mut app = crate::demo::demo_app(tg, no_images(), &dir, false);
        crate::lang::set(crate::lang::Lang::Vi);
        app.focus = Focus::Topics;
        app.settings.chat_list_side = Side::Right;
        let colors = Colors::default();
        let mut terminal = Terminal::new(TestBackend::new(200, 1)).unwrap();
        terminal
            .draw(|f| draw_status(f, &app, f.area(), false, &colors))
            .unwrap();
        let row = buffer_rows(terminal.backend().buffer()).concat();
        assert!(row.starts_with(" THƯỜNG "), "{row}");
        assert!(row.contains("l quay lại"), "{row}");
        assert!(!row.contains("h quay lại"), "{row}");
    }
}

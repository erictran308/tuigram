//! The `gr` popup: who reacted to a message, newest first.

use chrono::{Local, TimeZone};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState};
use unicode_width::UnicodeWidthStr;

use super::messages::Names;
use super::{Cover, badge_span, center, popup_block, truncate};
use crate::lang;
use crate::messages::Sender;
use crate::theme::Colors;
use crate::who_reacted::{Added, WhoReacted};

/// The popup's width at most, borders included.
const WIDTH: u16 = 56;

pub(super) fn draw(
    frame: &mut Frame,
    area: Rect,
    list: &WhoReacted,
    names: &Names,
    colors: &Colors,
) {
    let width = WIDTH.min(area.width);
    let rows = u16::try_from(list.rows.len()).unwrap_or(u16::MAX).max(1);
    // Borders, the tabs and a row under them, blank unless a page failed.
    let height = rows.saturating_add(4).min(area.height);
    let popup = center(area, width, height);
    let keys = keys(list)[0];
    let block = popup_block(lang::t(" Reactions "), keys, colors);
    let inner = block.inner(popup);
    frame.render_widget(Cover, popup);
    frame.render_widget(block, popup);
    let [tabs_area, note_area, rows_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
    ])
    .areas(inner);
    frame.render_widget(tabs(list, usize::from(tabs_area.width), colors), tabs_area);
    if list.rows.is_empty() {
        let text = if list.loading() {
            lang::t("Loading…")
        } else if list.failed() {
            lang::t("Telegram didn't send them · j tries again")
        } else {
            lang::t("Nobody to show")
        };
        frame.render_widget(Line::from(format!(" {text}")).fg(colors.muted), rows_area);
        return;
    }
    if list.failed() {
        let note = lang::t("Telegram didn't send the rest · j tries again");
        frame.render_widget(Line::from(format!(" {note}")).fg(colors.error), note_area);
    }
    let row_w = usize::from(rows_area.width).saturating_sub(2);
    let items: Vec<ListItem> = list
        .rows
        .iter()
        .enumerate()
        .map(|(i, added)| {
            let bar = match i == list.selected {
                true => Span::from("▌").fg(colors.accent),
                false => Span::from(" "),
            };
            let mut spans = vec![bar];
            spans.extend(row(list, added, names, row_w, colors));
            ListItem::new(Line::from(spans))
        })
        .collect();
    frame.render_stateful_widget(
        List::new(items).highlight_style(Style::new().bg(colors.selection)),
        rows_area,
        &mut ListState::default().with_selected(Some(list.selected)),
    );
}

/// What the keys do, for the popup's border and then the status bar: moving
/// and Enter only with someone listed, Tab only with tabs to go to, and `j`
/// to ask again for a first page TDLib didn't send.
pub(super) fn keys(list: &WhoReacted) -> [&'static str; 2] {
    if list.rows.is_empty() && list.failed() {
        return [
            lang::t(" `j` try again · `Esc` close "),
            lang::t("  `j` try again · `Esc` close"),
        ];
    }
    let [border, status] = match (list.rows.is_empty(), list.has_tabs()) {
        (false, true) => [
            lang::key(" `Tab` reaction · `Enter` write to · `Esc` close "),
            lang::key(
                "  `j/k` move · `Tab` or `h/l` reaction · `Enter` write to them · `g/G` first/last · `Esc` close",
            ),
        ],
        (false, false) => [
            lang::key(" `Enter` write to · `Esc` close "),
            lang::key("  `j/k` move · `Enter` write to them · `g/G` first/last · `Esc` close"),
        ],
        (true, true) => [
            lang::key(" `Tab` reaction · `Esc` close "),
            lang::key("  `Tab` or `h/l` reaction · `Esc` close"),
        ],
        (true, false) => [lang::key(" `Esc` close "), lang::key("  `Esc` close")],
    };
    [lang::t(border), lang::t(status)]
}

/// " All 12  ❤️ 8  👍 4 ", the one picked in the accent. When they don't all
/// fit, they scroll so it does, with `‹` / `›` where more are hidden.
fn tabs(list: &WhoReacted, width: usize, colors: &Colors) -> Line<'static> {
    let labels: Vec<String> = list
        .tabs
        .iter()
        .map(|(kind, count)| match kind {
            None => format!(" {} {count} ", lang::tc("reactions", "All")),
            Some(kind) => format!(" {} {count} ", list.label(kind)),
        })
        .collect();
    let widths: Vec<usize> = labels.iter().map(|l| l.width()).collect();
    let (first, last) = super::tabs_in_view(&widths, list.tab, 0, width);
    let mut spans = Vec::new();
    if first > 0 {
        spans.push(Span::from("‹").fg(colors.muted));
    }
    for (i, label) in labels.into_iter().enumerate().take(last + 1).skip(first) {
        spans.push(match i == list.tab {
            true => Span::from(label).fg(colors.accent).bold(),
            false => Span::from(label).fg(colors.muted),
        });
    }
    if last + 1 < list.tabs.len() {
        spans.push(Span::from("›").fg(colors.muted));
    }
    Line::from(spans)
}

/// Their reaction, their name with Telegram's verdict, and when, on the
/// right. You're in your own color, with "(me)" apart, as in the members.
fn row(
    list: &WhoReacted,
    added: &Added,
    names: &Names,
    width: usize,
    colors: &Colors,
) -> Vec<Span<'static>> {
    let chats = names.chats;
    let me = matches!(added.who, Sender::User(id) if chats.my_id() == Some(id));
    let badge = match added.who {
        Sender::User(id) => chats.user_badge(id),
        Sender::Chat(id) => chats.badge(id),
    };
    // Custom emoji are one column, the rest two.
    let label = list.label(&added.kind);
    let emoji = format!(
        "{label}{} ",
        " ".repeat(2usize.saturating_sub(label.width()))
    );
    let when = when(added.date);
    let mine = if me { lang::t(" (me)") } else { "" };
    let badge_w = badge.map_or(0, |b| b.mark().width());
    let room = width.saturating_sub(emoji.width() + mine.width() + badge_w + when.width() + 1);
    let name = truncate(&names.get(added.who), room);
    let pad =
        width.saturating_sub(emoji.width() + name.width() + mine.width() + badge_w + when.width());
    let mut spans = vec![Span::from(emoji)];
    match me {
        true => {
            spans.push(Span::from(name).fg(colors.primary));
            spans.push(Span::from(mine).fg(colors.muted));
        }
        false => spans.push(Span::from(name)),
    }
    if let Some(badge) = badge {
        spans.push(badge_span(badge, colors));
    }
    spans.push(Span::from(" ".repeat(pad)));
    spans.push(Span::from(when).fg(colors.muted));
    spans
}

/// The time today, else the day.
fn when(date: i32) -> String {
    let Some(at) = Local.timestamp_opt(date.into(), 0).single() else {
        return String::new();
    };
    match at.date_naive() == Local::now().date_naive() {
        true => at.format("%H:%M").to_string(),
        false => super::day_of(date),
    }
}

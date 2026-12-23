//! The `:scheduled` popup: the messages waiting to be sent, soonest first,
//! each with when it goes.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph};
use unicode_width::UnicodeWidthStr;

use super::{Cover, center, confirm_rows, hint_width, popup_block, truncate, without_keys};
use crate::lang;
use crate::schedule::ScheduledMenu;
use crate::theme::Colors;

/// The popup's width at most, borders included.
const WIDTH: u16 = 64;

/// The columns a message's text needs beside its time, else it goes under it,
/// and those the title keeps of the chat's name.
const MIN_TEXT: usize = 16;

/// `whose` messages they are: the chat's name.
pub(super) fn draw(
    frame: &mut Frame,
    area: Rect,
    menu: &ScheduledMenu,
    whose: &str,
    sends: bool,
    colors: &Colors,
) {
    let rows = menu.rows.as_deref().unwrap_or_default();
    let now = chrono::Local::now();
    let width = WIDTH.min(area.width);
    // Inside the borders, after the cursor's bar.
    let room = usize::from(width).saturating_sub(3);
    let longest = rows.iter().map(|s| s.when(&now).width() + 2).max();
    let stacked = longest.unwrap_or(0) + MIN_TEXT > room;
    let none = match menu.rows {
        None => lang::t("Loading…"),
        Some(_) => lang::t("No messages are waiting to be sent here"),
    };
    let none = confirm_rows(none, room, usize::MAX);
    let height = match rows.len() {
        0 => none.len(),
        count if stacked => count * 2,
        count => count,
    };
    let height = u16::try_from(height)
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .min(area.height);
    let popup = center(area, width, height);
    // The chat first, as the list's cursor may be on another. It's cut first,
    // but in a narrow pane keeps enough to tell whose they are.
    let what = lang::t("Scheduled messages");
    let what = match rows.len() {
        0 => format!(" · {what}"),
        count => format!(" · {what} ({count})"),
    };
    let left = room.saturating_sub(1 + what.width()).max(MIN_TEXT);
    let title = format!("{}{what}", truncate(whose, left));
    let title = format!(" {} ", truncate(&title, room.saturating_sub(1)));
    let keys = match rows.is_empty() {
        true => lang::t(" `Esc` close "),
        false => lang::t(" `Enter` send now · `d` cancel · `Esc` close "),
    };
    let refused: &[&str] = if sends { &[] } else { &["`Enter`"] };
    let keys = without_keys(keys, refused);
    // Cut to fit, it would lose its start: the `Enter`.
    let keys = match hint_width(&keys) + 2 <= usize::from(width) {
        true => keys,
        false => without_keys(" `Enter` · `d` · `Esc` ", refused),
    };
    let block = popup_block(title, &keys, colors);
    let inner = block.inner(popup);
    frame.render_widget(Cover, popup);
    frame.render_widget(block, popup);
    if rows.is_empty() {
        let lines: Vec<Line> = (none.iter())
            .map(|row| Line::from(format!(" {row}")).fg(colors.muted))
            .collect();
        frame.render_widget(Paragraph::new(lines), inner);
        return;
    }
    let row = menu.row();
    let items: Vec<ListItem> = rows
        .iter()
        .enumerate()
        .map(|(i, scheduled)| {
            let bar = match Some(i) == row {
                true => Span::from("▌").fg(colors.accent),
                false => Span::from(" "),
            };
            let when = scheduled.when(&now);
            let text = &scheduled.snippet;
            if stacked {
                let when = Span::from(truncate(&when, room)).fg(colors.muted);
                return ListItem::new(vec![
                    Line::from(vec![bar.clone(), when]),
                    Line::from(vec![bar, Span::from(truncate(text, room))]),
                ]);
            }
            let left = room.saturating_sub(when.width() + 2);
            ListItem::new(Line::from(vec![
                bar,
                Span::from(when).fg(colors.muted),
                Span::from("  "),
                Span::from(truncate(text, left)),
            ]))
        })
        .collect();
    frame.render_stateful_widget(
        List::new(items).highlight_style(Style::new().bg(colors.selection)),
        inner,
        &mut ListState::default().with_selected(row),
    );
}

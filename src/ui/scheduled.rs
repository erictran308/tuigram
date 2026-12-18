//! The `:scheduled` popup: the messages waiting to be sent, soonest first,
//! each with when it goes.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState};
use unicode_width::UnicodeWidthStr;

use super::{Cover, center, popup_block, truncate};
use crate::lang;
use crate::schedule::ScheduledMenu;
use crate::theme::Colors;

/// The popup's width at most, borders included.
const WIDTH: u16 = 64;

pub(super) fn draw(frame: &mut Frame, area: Rect, menu: &ScheduledMenu, colors: &Colors) {
    let rows = menu.rows.as_deref().unwrap_or_default();
    let height = u16::try_from(rows.len())
        .unwrap_or(u16::MAX)
        .max(1)
        .saturating_add(2)
        .min(area.height);
    let popup = center(area, WIDTH.min(area.width), height);
    let title = match rows.len() {
        0 => format!(" {} ", lang::t("Scheduled messages")),
        count => format!(" {} ({count}) ", lang::t("Scheduled messages")),
    };
    let keys = match rows.is_empty() {
        true => lang::t(" `Esc` close "),
        false => lang::t(" `Enter` send now · `d` cancel · `Esc` close "),
    };
    let block = popup_block(title, keys, colors);
    let inner = block.inner(popup);
    frame.render_widget(Cover, popup);
    frame.render_widget(block, popup);
    if rows.is_empty() {
        let text = match menu.rows {
            None => lang::t("Loading…"),
            Some(_) => lang::t("No messages are waiting to be sent here"),
        };
        frame.render_widget(Line::from(format!(" {text}")).fg(colors.muted), inner);
        return;
    }
    let now = chrono::Local::now();
    let row = menu.row();
    let items: Vec<ListItem> = rows
        .iter()
        .enumerate()
        .map(|(i, scheduled)| {
            let bar = match Some(i) == row {
                true => Span::from("▌").fg(colors.accent),
                false => Span::from(" "),
            };
            let when = format!("{}  ", scheduled.when(&now));
            let room = usize::from(inner.width).saturating_sub(1 + when.width());
            ListItem::new(Line::from(vec![
                bar,
                Span::from(when).fg(colors.muted),
                Span::from(truncate(&scheduled.snippet, room)),
            ]))
        })
        .collect();
    frame.render_stateful_widget(
        List::new(items).highlight_style(Style::new().bg(colors.selection)),
        inner,
        &mut ListState::default().with_selected(row),
    );
}

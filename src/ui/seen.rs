//! The `gs` popup: who has seen a message of yours, the latest first.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState};

use super::info::person_spans;
use super::messages::Names;
use super::{Cover, center, popup_block};
use crate::lang;
use crate::messages::Sender;
use crate::seen::{SeenBy, when};
use crate::theme::Colors;

/// The popup's width at most, borders included.
const WIDTH: u16 = 56;

pub(super) fn draw(frame: &mut Frame, area: Rect, seen: &SeenBy, names: &Names, colors: &Colors) {
    let viewers = seen.viewers.as_deref().unwrap_or_default();
    let rows = u16::try_from(viewers.len()).unwrap_or(u16::MAX).max(1);
    let height = rows.saturating_add(2).min(area.height);
    let popup = center(area, WIDTH.min(area.width), height);
    let count = viewers.len();
    let title = match (seen.played, count) {
        (true, 0) => lang::t("Played by").to_string(),
        (false, 0) => lang::t("Seen by").to_string(),
        (true, _) => lang::f("Played by ({count})", &[("count", &count)]),
        (false, _) => lang::f("Seen by ({count})", &[("count", &count)]),
    };
    let title = format!(" {title} ");
    let keys = match viewers.is_empty() {
        true => lang::t(" `Esc` close "),
        false => lang::t(" `j/k` move · `Enter` write to them · `Esc` close "),
    };
    let block = popup_block(title, keys, colors);
    let inner = block.inner(popup);
    frame.render_widget(Cover, popup);
    frame.render_widget(block, popup);
    if viewers.is_empty() {
        let text = match seen.viewers {
            None => lang::t("Loading…"),
            Some(_) => lang::t("Nobody yet"),
        };
        frame.render_widget(Line::from(format!(" {text}")).fg(colors.muted), inner);
        return;
    }
    let row_w = usize::from(inner.width).saturating_sub(2);
    let items: Vec<ListItem> = viewers
        .iter()
        .enumerate()
        .map(|(i, viewer)| {
            let bar = match i == seen.selected {
                true => Span::from("▌").fg(colors.accent),
                false => Span::from(" "),
            };
            let who = Sender::User(viewer.user_id);
            let mut spans = vec![bar];
            spans.extend(person_spans(
                who,
                None,
                when(viewer.date),
                names,
                row_w,
                colors,
            ));
            ListItem::new(Line::from(spans))
        })
        .collect();
    frame.render_stateful_widget(
        List::new(items).highlight_style(Style::new().bg(colors.selection)),
        inner,
        &mut ListState::default().with_selected(Some(seen.selected)),
    );
}

//! The `S` popup: what's typed, then the messages found in every chat,
//! newest first, each under its chat's title, the words found lit.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::messages::Names;
use super::{
    Cover, LOCK_WIDTH, badge_span, center, day_of, highlight_at, lock_spans, popup_block,
    search_line, title_style, truncate,
};
use crate::app::App;
use crate::global_search::{self, GlobalSearch, Hit};
use crate::lang;
use crate::messages::one_line;
use crate::theme::Colors;

/// The popup's width at most, borders included.
const WIDTH: u16 = 72;
/// Messages shown at once, two rows each; more scroll.
const SHOWN: usize = 8;
/// Characters shown before a word found far into a message.
const LEAD: usize = 12;

pub(super) fn draw(
    frame: &mut Frame,
    area: Rect,
    search: &GlobalSearch,
    names: &Names,
    colors: &Colors,
) {
    // Borders, the search and a gap, then two rows a message.
    let room = usize::from(area.height).saturating_sub(4) / 2;
    let shown = search.rows.len().clamp(1, SHOWN).min(room.max(1));
    let popup = center(area, WIDTH.min(area.width), (shown * 2 + 4) as u16);
    let mut title = vec![Span::from(lang::t(" Search all chats "))];
    if search.searching() {
        title.push(Span::from(lang::t("· searching… ")).fg(colors.muted));
    } else if !search.rows.is_empty() {
        let more = if search.done() { "" } else { "+" };
        title.push(Span::from(format!("({}{more}) ", search.rows.len())).fg(colors.muted));
    }
    let keys = match search.rows.is_empty() {
        true => lang::t(" `Esc` close "),
        false => lang::t(" `Enter` open · `Esc` close "),
    };
    let block = popup_block(Line::from(title), keys, colors);
    let inner = block.inner(popup);
    frame.render_widget(Cover, popup);
    frame.render_widget(block, popup);

    let [typed, _, list] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
    ])
    .areas(inner);
    let width = usize::from(inner.width);
    if search.query.is_empty() {
        let line = Line::from(vec![
            Span::from(" / ").fg(colors.search).bold(),
            Span::from(" ").reversed(),
            Span::from(lang::t("words, has:photo, after:2025-10-01")).fg(colors.muted),
        ]);
        frame.render_widget(line, typed);
    } else {
        frame.render_widget(search_line(&search.query, width, colors), typed);
    }

    if search.rows.is_empty() {
        let (text, color) = match &search.error {
            Some(why) => (format!(" {why}"), colors.error),
            None if search.searching() => (format!(" {}", lang::t("Searching…")), colors.muted),
            None if search.query.trim().is_empty() => (
                format!(" {}", lang::t("Every chat but secret ones")),
                colors.muted,
            ),
            None => (lang::t(" Nothing found").to_string(), colors.muted),
        };
        frame.render_widget(Line::from(truncate(&text, width)).fg(color), list);
        return;
    }
    let items: Vec<ListItem> = search
        .rows
        .iter()
        .enumerate()
        .map(|(i, hit)| {
            let bar = || match i == search.selected {
                true => Span::from("▌").fg(colors.accent),
                false => Span::from(" "),
            };
            // The bar, and a column clear of the border.
            let row_w = width.saturating_sub(2);
            let mut head = vec![bar()];
            head.extend(chat_spans(hit, names, row_w, colors));
            let mut body = vec![bar(), Span::from("  ")];
            body.extend(message_spans(
                hit,
                search.words(),
                names,
                row_w.saturating_sub(2),
                colors,
            ));
            let item = ListItem::new(vec![Line::from(head), Line::from(body)]);
            // Under the text, not over it as a highlight style would be, so
            // the words found stay lit on the row picked.
            match i == search.selected {
                true => item.style(Style::new().bg(colors.selection)),
                false => item,
            }
        })
        .collect();
    frame.render_stateful_widget(
        List::new(items),
        list,
        &mut ListState::default().with_selected(Some(search.selected)),
    );
}

/// The status bar's hints: only keys that do something now.
pub(super) fn hints(app: &App) -> &'static str {
    match &app.global_search {
        Some(search) if !search.rows.is_empty() => lang::t(
            "  type words to find in every chat · `arrows` choose · `Enter` go to it · `Esc` close",
        ),
        Some(search) if search.failed() => lang::t("  `arrows` try again · `Esc` close"),
        _ => lang::t("  type words to find in every chat · `Esc` close"),
    }
}

/// The chat a message is in, as everywhere: its 🔒 and Telegram's verdict
/// kept whole, the title cut to leave room for them, and the day on the
/// right.
fn chat_spans(hit: &Hit, names: &Names, width: usize, colors: &Colors) -> Vec<Span<'static>> {
    let chats = names.chats;
    let secret = chats.is_secret(hit.chat_id);
    let badge = chats.badge(hit.chat_id).map(|b| badge_span(b, colors));
    let day = day_of(hit.date);
    let fixed = usize::from(secret) * LOCK_WIDTH
        + badge.as_ref().map_or(0, |b| b.content.width())
        + day.width()
        + 2;
    let title = one_line(
        chats
            .title(hit.chat_id)
            .unwrap_or(lang::tc("thing", "Unknown")),
    );
    let title = truncate(&title, width.saturating_sub(fixed));
    let mut spans = Vec::new();
    if secret {
        spans.extend(lock_spans(colors));
    }
    let used = fixed - day.width() - 2 + title.width();
    spans.push(Span::styled(
        title,
        title_style(chats, hit.chat_id, colors).bold(),
    ));
    spans.extend(badge);
    let gap = width.saturating_sub(used + day.width()).max(2);
    spans.push(Span::from(" ".repeat(gap)));
    spans.push(Span::from(day).fg(colors.muted));
    spans
}

/// Who sent the message, where the chat's title doesn't say, then the
/// message, from a little before the first word found when that would be
/// cut off.
fn message_spans(
    hit: &Hit,
    words: &str,
    names: &Names,
    width: usize,
    colors: &Colors,
) -> Vec<Span<'static>> {
    let chat = names.chats.get(hit.chat_id);
    let named = chat.is_some_and(|c| !c.is_private && !c.is_channel);
    let mut spans = Vec::new();
    let mut used = 0;
    // You in your own color, so someone named "You" doesn't pass for you.
    let who = match () {
        _ if hit.outgoing => Some((lang::t("You").to_string(), colors.primary)),
        _ if named => Some((truncate(&names.get(hit.sender), 20), colors.muted)),
        _ => None,
    };
    if let Some((who, color)) = who {
        used = who.width() + 2;
        spans.push(Span::from(who).fg(color));
        spans.push(Span::from(": ").fg(colors.muted));
    }
    let text = around_match(&hit.snippet, words, width.saturating_sub(used));
    let found = global_search::matches(&text, words);
    spans.extend(highlight_at(&text, found, Style::new(), colors));
    spans
}

/// `text` cut to `width` columns: from its start, or from [`LEAD`]
/// characters before the first word found, if that would be cut off.
fn around_match(text: &str, words: &str, width: usize) -> String {
    let first = global_search::matches(text, words).into_iter().next();
    let start = match first {
        Some(first) if text[..first.end].width() >= width => text[..first.start]
            .grapheme_indices(true)
            .rev()
            .nth(LEAD - 1)
            .map_or(0, |(i, _)| i),
        _ => 0,
    };
    match start {
        0 => truncate(text, width),
        _ => truncate(&format!("…{}", &text[start..]), width),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_found_far_into_a_message_is_shown_with_a_little_before_it() {
        let text = format!("{} the tokyo trip", "x".repeat(60));
        // Twelve characters before it.
        assert_eq!(around_match(&text, "tokyo", 30), "…xxxxxxx the tokyo trip");
        assert_eq!(around_match(&text, "tokyo", 20), "…xxxxxxx the tokyo …");
        assert_eq!(
            around_match("the tokyo trip", "tokyo", 30),
            "the tokyo trip",
            "in sight already"
        );
        assert_eq!(around_match(&text, "osaka", 10), "xxxxxxxxx…");
    }
}

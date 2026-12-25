//! The `S` popup: what's typed, then the messages found in every chat,
//! newest first, each under its chat's title, the words found lit.

use std::ops::Range;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, Paragraph, Wrap};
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
/// Columns shown before a word found far into a message, if there's room.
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
        if let Some(why) = &search.error {
            // Over the two rows there are: `has:` lists all it takes.
            let text = Paragraph::new(why.as_str()).wrap(Wrap { trim: true });
            frame.render_widget(text.fg(colors.error), list.inner(Margin::new(1, 0)));
            return;
        }
        let (text, color) = match () {
            _ if search.searching() => (format!(" {}", lang::t("Searching…")), colors.muted),
            _ if search.query.trim().is_empty() => (
                format!(" {}", lang::t("Every chat but secret and archived ones")),
                colors.muted,
            ),
            _ => (lang::t(" Nothing found").to_string(), colors.muted),
        };
        frame.render_widget(Line::from(truncate(&text, width)).fg(color), list);
        return;
    }
    // Only the rows on screen: there may be hundreds.
    let visible = usize::from(list.height / 2).max(1);
    let first = (search.selected + 1).saturating_sub(visible);
    let rows = search.rows.iter().enumerate().skip(first).take(visible);
    let items: Vec<ListItem> = rows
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
            body.extend(message_spans(hit, names, row_w.saturating_sub(2), colors));
            let item = ListItem::new(vec![Line::from(head), Line::from(body)]);
            // Under the text, not over it as a highlight style would be, so
            // the words found stay lit on the row picked.
            match i == search.selected {
                true => item.style(Style::new().bg(colors.selection)),
                false => item,
            }
        })
        .collect();
    frame.render_widget(List::new(items), list);
}

/// The status bar's hints: only keys that do something now.
pub(super) fn hints(app: &App) -> &'static str {
    match &app.global_search {
        Some(search) if search.failed() && !search.rows.is_empty() => {
            lang::t("  `arrows` choose, and try again · `Enter` go to it · `Esc` close")
        }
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
/// message, from a little before the main word found when that would be
/// cut off.
fn message_spans(hit: &Hit, names: &Names, width: usize, colors: &Colors) -> Vec<Span<'static>> {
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
    let room = width.saturating_sub(used);
    let (text, found) = around_match(&hit.snippet, &hit.found, room);
    spans.extend(highlight_at(&text, found, Style::new(), colors));
    spans
}

/// `text` cut to `width` columns: from its start, or from [`LEAD`] columns
/// before the main word found, if that would be cut off. Fewer in a narrow
/// pane, so the word still fits. With it, where those of `found` still in it
/// are.
fn around_match(text: &str, found: &[Range<usize>], width: usize) -> (String, Vec<Range<usize>>) {
    let start = match global_search::main_match(text, found) {
        Some(main) if text.width() > width && text[..main.end].width() >= width => {
            // Beside it, the "…" at either end.
            let room = width.saturating_sub(text[main.clone()].width() + 2);
            let mut lead = 0;
            text[..main.start]
                .grapheme_indices(true)
                .rev()
                .take_while(|(_, g)| {
                    lead += g.width();
                    lead <= room.min(LEAD)
                })
                .last()
                .map_or(main.start, |(i, _)| i)
        }
        _ => 0,
    };
    let mark = if start > 0 { "…" } else { "" };
    let line = format!("{mark}{}", &text[start..]);
    let cut = truncate(&line, width);
    // Without the "…" at its end.
    let kept = match cut == line {
        true => cut.len(),
        false => cut.len().saturating_sub("…".len()),
    };
    let kept = start..start + kept.saturating_sub(mark.len());
    let found = global_search::kept_matches(found, kept, mark.len());
    (cut, found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_found_far_into_a_message_is_shown_with_a_little_before_it() {
        // Only what was found is lit in what's left: not in the label, nor
        // the "a"s in words once the one typed is cut off.
        let lit = |text: &str, label, words, width| {
            let found = global_search::matches_after(text, label, words);
            let (cut, found) = around_match(text, &found, width);
            let lit = found.into_iter().map(|f| cut[f].to_string());
            (cut.clone(), lit.collect::<Vec<_>>())
        };
        let line = "[Voice message] a message from me";
        let (cut, words) = lit(line, "[Voice message] ".len(), "message", 24);
        assert_eq!(cut, "… message] a message fr…");
        assert_eq!(words, ["message"]);
        let (cut, words) = lit("a trip to Tokyo", 0, "a tokyo", 1);
        assert_eq!((cut.as_str(), words.len()), ("…", 0));
        let (cut, words) = lit("Tokyo a b c", 0, "tokyo a", 7);
        assert_eq!((cut.as_str(), words), ("Tokyo …", vec!["Tokyo".into()]));
        let (cut, words) = lit("Tokyo trip", 0, "tokyo trip", 8);
        assert_eq!((cut.as_str(), words), ("Tokyo t…", vec!["Tokyo".into()]));
        let long = format!("{} tokyo is on", "x".repeat(60));
        let (cut, words) = lit(&long, 0, "tokyo is on", 21);
        assert_eq!(
            (cut.as_str(), words),
            ("…xxxxxxxxxxx tokyo i…", vec!["tokyo".into()])
        );
        let line = "a plan that Barbara had near Tokyo";
        let (cut, words) = lit(line, 0, "a tokyo", 20);
        assert_eq!(cut, "…ra had near Tokyo");
        assert_eq!(words, ["Tokyo"]);

        let around_match = |text: &str, words: &str, width| {
            around_match(text, &global_search::matches(text, words), width).0
        };
        let text = format!("{} the tokyo trip", "x".repeat(60));
        // Twelve columns before it.
        assert_eq!(around_match(&text, "tokyo", 30), "…xxxxxxx the tokyo trip");
        let after_a = format!("a {text}");
        let shown = around_match(&after_a, "a tokyo", 30);
        assert_eq!(shown, "…xxxxxxx the tokyo trip");
        assert_eq!(around_match(&text, "tokyo", 20), "…xxxxxxx the tokyo …");
        assert_eq!(
            around_match("the tokyo trip", "tokyo", 30),
            "the tokyo trip",
            "in sight already"
        );
        assert_eq!(around_match(&text, "osaka", 10), "xxxxxxxxx…");
        assert_eq!(
            around_match("the tokyo", "tokyo", 9),
            "the tokyo",
            "it fits"
        );
        // The word comes before what's before it.
        assert_eq!(around_match(&text, "tokyo", 11), "…the tokyo…");
        assert_eq!(around_match(&text, "tokyo", 7), "…tokyo…");
        let wide = format!("{}東京 trip", "日".repeat(40));
        assert_eq!(around_match(&wide, "東京", 30), "…日日日日日日東京 trip");
        assert_eq!(around_match(&wide, "東京", 12), "…日日日東京…");
    }
}

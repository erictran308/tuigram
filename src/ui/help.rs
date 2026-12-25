//! The shortcuts tab of the `?` popup.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::lang;
use crate::search::has_words;
use crate::theme::Colors;

/// Every keyboard shortcut, grouped by where it works, in English: titles,
/// descriptions and keys written in words are put in the language set where
/// they're drawn. Keep this in step with the key handling in `app.rs` (and
/// the status bar hints).
const SHORTCUTS: &[(&str, &[(&str, &str)])] = &[
    (
        lang::key("Everywhere"),
        &[
            ("?", lang::key("This help, and settings")),
            (
                ":",
                lang::key(
                    "Type a command: info, poll, secret, key, timer, schedule, scheduled, leave, proxy or logout",
                ),
            ),
            (
                "s",
                lang::key("Find a chat or person: a name, @username or t.me link"),
            ),
            (
                "S",
                lang::key(
                    "Search every chat's messages, with has:, before: and after: too; Enter goes to one",
                ),
            ),
            (
                "I",
                lang::key("What the chat is, and who's in it: Enter on someone writes to them"),
            ),
            ("H", lang::key("Highlight or unhighlight the selected chat")),
            (
                "Ctrl-o / Ctrl-i",
                lang::key("Back to the chat or reply you left / forward again"),
            ),
            (
                "Ctrl-r",
                lang::key(
                    "Resize the panes: h / l, = as at first, saved at once; Esc or Enter is done",
                ),
            ),
            ("q", lang::key("Quit (press again to stop waiting)")),
            ("Ctrl-c", lang::key("Quit, except while typing")),
            (
                "",
                lang::key(
                    "Keys work in the Cyrillic layout too: н is y, р is h; typing takes letters as they are",
                ),
            ),
        ],
    ),
    (
        lang::key("Chat list"),
        &[
            ("j / k", lang::key("Move down / up")),
            ("gg / G", lang::key("First / last chat")),
            ("Ctrl-d / Ctrl-u", lang::key("Half a page down / up")),
            (
                "Enter / l",
                lang::key(
                    "Open the chat, at its first unread message (Enter / h with the list on the right)",
                ),
            ),
            ("i", lang::key("Open the chat and write")),
            (
                "gm",
                lang::key("Open the chat at a message that mentions you"),
            ),
            (
                "ge",
                lang::key("Open the chat at a message of yours with reactions"),
            ),
            (
                "Tab / Shift-Tab",
                lang::key("Next / previous folder, then the archive"),
            ),
            ("/", lang::key("Filter chats by name")),
            (
                "p",
                lang::key("Pin or unpin the chat (on all your devices)"),
            ),
            (
                "m",
                lang::key("Mute the chat (asks for how long), or unmute it"),
            ),
            (
                "a",
                lang::key("Archive the chat, or move it out of the archive"),
            ),
            (
                "R",
                lang::key(
                    "Mark the whole chat as read (asks first), and go to the next unread one",
                ),
            ),
            ("Esc", lang::key("Clear the filter")),
        ],
    ),
    (
        lang::key("Forum topics"),
        &[
            ("j / k", lang::key("Move down / up")),
            ("gg / G", lang::key("First / last topic")),
            (
                "Enter / l",
                lang::key("Open the topic's messages (Enter / h with the list on the right)"),
            ),
            ("i", lang::key("Open the topic and write")),
            (
                "gm",
                lang::key("Open the topic at a message that mentions you"),
            ),
            (
                "ge",
                lang::key("Open the topic at a message of yours with reactions"),
            ),
            ("R", lang::key("Mark the topic as read (asks first)")),
            (
                "Ctrl-r",
                lang::key("Resize the topics pane: h / l, = as at first"),
            ),
            (
                "h / Esc",
                lang::key("Back to the chat list (l with the list on the right)"),
            ),
        ],
    ),
    (
        lang::key("Messages"),
        &[
            ("j / k", lang::key("Newer / older message")),
            ("gg / G", lang::key("Oldest / newest message")),
            ("Ctrl-d / Ctrl-u", lang::key("Half a page newer / older")),
            (
                "Enter",
                lang::key(
                    "Send a message that wasn't sent again, show spoilers, view a photo shown only while open, play or pause a voice message, vote in a poll, list a bot's buttons, show the photo, or open the file or link",
                ),
            ),
            (
                "y",
                lang::key("Copy the text, a link, or the photo or file"),
            ),
            (
                "Y",
                lang::key(
                    "Copy a link to the message, which opens it in Telegram's apps, even one tuigram can't show",
                ),
            ),
            ("O", lang::key("Show the file in the file manager")),
            (
                "c",
                lang::key(
                    "A channel post's comments (💬 by its time; l too, h if the list is on the right), beside the chat or in a popup: h/l go between, and the chat's keys work on them (i, r, R, e, d, v, y…); Esc closes",
                ),
            ),
            (
                "Tab / Ctrl-k / Ctrl-j",
                lang::key(
                    "In a post's comments as a popup: go between the post over them, which j/k then scroll, and the comments",
                ),
            ),
            (
                "v",
                lang::key("Show the text to select part of it, to copy or reply quoting it"),
            ),
            ("r", lang::key("Reply")),
            (
                "f",
                lang::key("Forward to another chat (an album goes whole)"),
            ),
            ("e", lang::key("Edit your message")),
            (
                "R",
                lang::key(
                    "React, or take your reaction back (/ finds an emoji by name; Esc or Ctrl-c stops searching)",
                ),
            ),
            ("X", lang::key("Take back all your reactions")),
            (
                "J",
                lang::key("Join the public group or channel you're viewing"),
            ),
            ("d", lang::key("Delete")),
            ("P", lang::key("Pin the message (asks how), or unpin it")),
            (
                "gp",
                lang::key("Pinned messages: Enter goes to one, P unpins it"),
            ),
            ("gd", lang::key("Go to the message a reply answers")),
            (
                "gs",
                lang::key(
                    "Who has seen your message, in a small group, or when they read it, in a chat with one person",
                ),
            ),
            (
                "gr",
                lang::key(
                    "List who reacted to the message, a tab per reaction (Enter writes to them)",
                ),
            ),
            (
                "gu",
                lang::key("Go to the first unread message, under the \"Unread messages\" line"),
            ),
            (
                "gm / gM",
                lang::key(
                    "Go to the oldest unread message that mentions you or answers yours (@ in the chat list), and seeing it reads it; once you've seen them all, to the one before / after the cursor",
                ),
            ),
            (
                "ge / gE",
                lang::key(
                    "Go to the oldest message of yours with reactions you haven't seen (❤ in the chat list), and seeing it reads them; once you've seen them all, to the one before / after the cursor",
                ),
            ),
            (
                "Tab",
                lang::key("Forward again, as Ctrl-i (most terminals send Ctrl-i as Tab)"),
            ),
            ("i", lang::key("Write a message")),
            (
                "a",
                lang::key("Attach a file by its path (Tab completes it)"),
            ),
            (
                "V",
                lang::key("Record a voice message: V again stops it, y sends it"),
            ),
            (
                "p",
                lang::key("Paste a photo, files or text from the clipboard"),
            ),
            (
                "/",
                lang::key(
                    "Search the whole chat; a has: search lists every match in a media browser, photos, videos and video notes as a grid of previews",
                ),
            ),
            (
                "- / =",
                lang::key("In the media grid: fewer / more columns of previews (3 to 5)"),
            ),
            (
                "from: has:",
                lang::key(
                    "In a search: from:@alice, from:me, from:this or from:a name; has:photo (video, media, file, link, voice, note, gif, audio)",
                ),
            ),
            (
                "before: after:",
                lang::key("In a search: before:2025-10-01, after:2025-09-01 (that day counts)"),
            ),
            ("n / N", lang::key("Next older / newer match")),
            (
                ":poll",
                lang::key("Make a poll in this chat: question, answers, flags"),
            ),
            ("Q", lang::key("Close the chat, leaving only the chat list")),
            (
                "Esc",
                lang::key(
                    "End the search, cancel the edit, remove the files, cancel the reply, or go back",
                ),
            ),
            (
                "h",
                lang::key(
                    "Back to the chat list, or a forum's topics (l with the list on the right)",
                ),
            ),
        ],
    ),
    (
        lang::key("Writing"),
        &[
            ("Enter", lang::key("Send, or save the edit")),
            (
                ":schedule",
                lang::key("Send what's written later: HH:MM, YYYY-MM-DD HH:MM or +N minutes"),
            ),
            ("Alt-Enter / Ctrl-j", lang::key("New line")),
            ("Ctrl-u", lang::key("Delete back to the start of the line")),
            (
                lang::key("**bold**"),
                lang::key(
                    "Formatting: __italic__ ~~strike~~ ||spoiler|| `code` ```block``` [text](url)",
                ),
            ),
            (
                lang::key("@name / :smile"),
                lang::key("Suggests people in the group, or emoji; Tab puts one in"),
            ),
            (
                lang::key("/command"),
                lang::key("Starting a message: the bots' commands"),
            ),
            (
                "Ctrl-v",
                lang::key("Paste a photo, files or text from the clipboard"),
            ),
            (
                lang::key("Drop a file"),
                lang::key("Attach it; the text you write is its caption"),
            ),
            (
                "Ctrl-z",
                lang::key("Turn files just pasted back into their path as text"),
            ),
            (
                "Ctrl-t",
                lang::key("Send attached photos as files, uncompressed, or back"),
            ),
            ("Tab", lang::key("Stickers")),
            (
                "Esc / Ctrl-c",
                lang::key(
                    "Back to Normal mode; what's written stays as the chat's draft, on your other devices too",
                ),
            ),
        ],
    ),
    (
        lang::key("Scheduled messages (:scheduled)"),
        &[
            ("j / k", lang::key("Move")),
            ("g / G", lang::key("First / last")),
            ("Ctrl-d / Ctrl-u", lang::key("Half a page down / up")),
            ("Enter", lang::key("Send it now (asks first)")),
            (
                "d",
                lang::key("Cancel it: it's deleted unsent (asks first)"),
            ),
            ("Esc / q", lang::key("Close")),
        ],
    ),
    (
        lang::key("Selecting text (v)"),
        &[
            (
                "h / j / k / l",
                lang::key("Move a character, or a row on screen"),
            ),
            (
                "w / b / e",
                lang::key("Next word / word before / end of the word"),
            ),
            ("0 / $", lang::key("Start / end of the line")),
            ("g / G", lang::key("Start / end of the text")),
            ("Ctrl-d / Ctrl-u", lang::key("Half a page down / up")),
            (
                "v",
                lang::key(
                    "Start selecting where the cursor is, or stop; it takes in both ends, as in vim",
                ),
            ),
            ("y", lang::key("Copy what's selected and close")),
            (
                "r",
                lang::key("Reply quoting what's selected, or with nothing selected, the message"),
            ),
            ("Esc", lang::key("Stop selecting, then close")),
        ],
    ),
    (
        lang::key("Stickers"),
        &[
            ("h / j / k / l", lang::key("Move")),
            (
                "H / L",
                lang::key("Previous / next tab: Recent, Favorites, your sets"),
            ),
            (
                "Enter",
                lang::key("Send the sticker (as the reply, if you're replying)"),
            ),
            (
                "/",
                lang::key("Find stickers by emoji or word; Esc or Ctrl-c stops searching"),
            ),
            ("Tab / Esc", lang::key("Back to writing")),
        ],
    ),
    (
        lang::key("Photo viewer"),
        &[
            (
                "h / l",
                lang::key("The photo before / after it in the chat"),
            ),
            (
                "j / k",
                lang::key("Zoom in / out (also + / -), up to filling the window"),
            ),
            ("o", lang::key("Open the photo in your computer's viewer")),
            ("y", lang::key("Copy the photo")),
            ("Enter / Esc / q", lang::key("Close")),
        ],
    ),
    (
        lang::key("Video player"),
        &[
            (
                "Space",
                lang::key("Play (once) or pause, right in the message (size in Settings)"),
            ),
            ("z", lang::key("Twice as big in the chat, or back")),
            ("j / k", lang::key("Zoom in / out, on the whole window")),
            ("o", lang::key("Open the video in your computer's player")),
            ("Enter", lang::key("Fill the window; it closes once played")),
            ("Esc / q", lang::key("Close")),
        ],
    ),
    (
        lang::key("Bot buttons"),
        &[
            (
                "h / j / k / l",
                lang::key("Move, as the buttons are laid out"),
            ),
            ("Tab / Shift-Tab", lang::key("Next / previous button")),
            (
                "Enter",
                lang::key(
                    "Press it: the bot answers; a link, game or web app opens (asking first outside tuigram); a reply button sends its words",
                ),
            ),
            ("Esc / q", lang::key("Close")),
            ("Esc", lang::key("Stop a web app still opening")),
        ],
    ),
    (
        lang::key("Secret chats"),
        &[
            (
                ":secret",
                lang::key(
                    "Start one with the person in this chat (asks first); it's kept on this computer only",
                ),
            ),
            (
                ":key",
                lang::key("Its key as a picture, to compare with the other person's"),
            ),
            (
                ":timer",
                lang::key("How long new messages last once they're seen"),
            ),
            (
                ":leave",
                lang::key("End it for both of you, and delete it here (asks first)"),
            ),
            (
                "Enter",
                lang::key("On a 🔥 photo: view it; it's covered again when you move on"),
            ),
        ],
    ),
    (
        lang::key("Search and command prompts"),
        &[
            (
                "Enter",
                lang::key("Search, keep the chat filter, or run the command"),
            ),
            (
                "Tab / Shift-Tab",
                lang::key(
                    "Complete a command or a search filter (again for the next one), or the path of a file to attach",
                ),
            ),
            ("Esc / Ctrl-c", lang::key("Cancel")),
        ],
    ),
    (
        lang::key("Forward and find popups"),
        &[
            (
                lang::key("Type"),
                lang::key("Search chats by name, or @username"),
            ),
            ("Up / Down", lang::key("Move (also Ctrl-p / Ctrl-n, Tab)")),
            ("Enter", lang::key("Forward there, or open it")),
            ("Esc", lang::key("Cancel")),
        ],
    ),
    (
        lang::key("Menus and popups"),
        &[
            ("j / k", lang::key("Move")),
            ("Enter", lang::key("Choose")),
            ("1-9", lang::key("Choose by number")),
            (
                "Space",
                lang::key("Tick a setting, or use a sound or a theme (Enter too); saved at once"),
            ),
            ("Esc / q", lang::key("Close")),
            (
                "/",
                lang::key(
                    "Find a shortcut or setting by typing a word, like reply or theme. The arrow keys (or Ctrl-n / Ctrl-p) move, Ctrl-u clears the search, Esc stops searching",
                ),
            ),
            ("Tab / h / l", lang::key("Switch tabs in this popup")),
            (
                "y / n",
                lang::key("Go ahead or not, when tuigram asks first"),
            ),
        ],
    ),
];

/// A key as the language set writes it: only keys written in words, such as
/// "Drop a file", have other words; the rest are looked up and stay as they are.
fn key_text(key: &'static str) -> &'static str {
    lang::t(key)
}

/// The longest key, which sets where the descriptions start.
fn key_width() -> usize {
    SHORTCUTS
        .iter()
        .flat_map(|(_, keys)| keys.iter())
        .map(|&(key, _)| key_text(key).width())
        .max()
        .unwrap_or(0)
}

/// The shortcuts as lines, in the language set: a heading per group, then
/// each key and what it does, wrapped to `width` columns under where the
/// descriptions start. Only those with the words of `query`, if any, in
/// their key, what they do and their group's title, as a setting's heading
/// counts for it.
fn lines(colors: &Colors, width: usize, query: &str) -> Vec<Line<'static>> {
    let key_width = key_width();
    // Indent, the keys and a gap before each description.
    let indent = 3 + key_width + 2;
    let room = width.saturating_sub(indent).max(1);
    let mut lines = Vec::new();
    for &(group, keys) in SHORTCUTS {
        let found = |&&(key, what): &&(&'static str, &'static str)| {
            let text = format!("{} {} {}", lang::t(group), key_text(key), lang::t(what));
            has_words(&text, query)
        };
        let keys: Vec<_> = keys.iter().filter(found).collect();
        if keys.is_empty() {
            continue;
        }
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        lines.push(
            Line::from(format!(" {}", lang::t(group)))
                .fg(colors.accent)
                .bold(),
        );
        for &(key, what) in keys {
            let key = key_text(key);
            let pad = " ".repeat(key_width - key.width());
            let pieces = super::messages::wrap(lang::t(what), room);
            for (n, (piece, _)) in pieces.into_iter().enumerate() {
                let lead = match n {
                    0 => format!("   {key}{pad}  "),
                    _ => " ".repeat(indent),
                };
                lines.push(Line::from(vec![
                    Span::from(lead).fg(colors.primary),
                    Span::from(piece),
                ]));
            }
        }
    }
    lines
}

/// Columns the widest line takes in the language set, plus one for the
/// scrollbar, for sizing the popup.
pub fn width() -> usize {
    let what = SHORTCUTS
        .iter()
        .flat_map(|(_, keys)| keys.iter())
        .map(|&(_, what)| lang::t(what).width())
        .max()
        .unwrap_or(0);
    // Indent, the keys, a gap, then the descriptions.
    3 + key_width() + 2 + what + 1
}

/// Rows the list takes unwrapped, for sizing the popup.
pub fn height() -> usize {
    SHORTCUTS
        .iter()
        .map(|(_, keys)| keys.len() + 2)
        .sum::<usize>()
        - 1
}

/// Draws the list, or what `query` finds in it, from row `scroll`, first
/// pulling `scroll` back if it's past the end.
pub fn draw(frame: &mut Frame, area: Rect, scroll: &mut usize, query: &str, colors: &Colors) {
    // The scrollbar takes the last column.
    let lines = lines(colors, usize::from(area.width).saturating_sub(1), query);
    if lines.is_empty() {
        let none = lang::t(" No shortcuts found. Press `Tab` to look in the settings");
        let line = Line::from(super::hint_spans(
            none,
            Style::new().fg(colors.muted),
            colors,
        ));
        frame.render_widget(line, area);
        return;
    }
    let max = lines.len().saturating_sub(usize::from(area.height));
    *scroll = (*scroll).min(max);
    frame.render_widget(Paragraph::new(lines).scroll((*scroll as u16, 0)), area);
    super::scrollbar(frame, area, max, *scroll, colors);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::Lang;

    #[test]
    fn shortcuts_name_keys_without_backticks_in_every_language() {
        // Drawn as they are, unlike the status bar's hints.
        let keys: Vec<&str> = (SHORTCUTS.iter())
            .flat_map(|(_, keys)| keys.iter().flat_map(|(key, _)| key.split([' ', '/'])))
            .filter(|key| !key.is_empty())
            .collect();
        for language in Lang::ALL {
            lang::set(language);
            for (_, rows) in SHORTCUTS {
                for (_, what) in *rows {
                    let shown = lang::t(what);
                    for quoted in shown.split('`').skip(1).step_by(2) {
                        assert!(!keys.contains(&quoted), "{language:?}: {shown}");
                    }
                }
            }
        }
    }

    #[test]
    fn height_counts_every_line_in_every_language() {
        for language in Lang::ALL {
            lang::set(language);
            let lines = lines(&Colors::default(), usize::MAX, "");
            assert_eq!(height(), lines.len(), "{language:?}");
        }
    }

    #[test]
    fn width_leaves_room_for_every_line_and_the_scrollbar_in_every_language() {
        for language in Lang::ALL {
            lang::set(language);
            let widest = lines(&Colors::default(), usize::MAX, "")
                .iter()
                .map(Line::width)
                .max()
                .unwrap();
            assert_eq!(width(), widest + 1, "{language:?}");
        }
    }

    #[test]
    fn a_search_finds_a_group_by_its_title() {
        lang::set(Lang::En);
        let found = |query: &str| -> Vec<String> {
            let lines = lines(&Colors::default(), usize::MAX, query);
            let text = |l: &Line| l.spans.iter().map(|s| s.content.as_ref()).collect();
            lines.iter().map(text).collect()
        };
        let has = |lines: &[String], text: &str| lines.iter().any(|l| l.contains(text));
        let stickers = found("stickers");
        assert!(has(&stickers, "Back to writing"), "{stickers:#?}");
        let moves = found("stickers move");
        assert!(
            has(&moves, "Move") && !has(&moves, "Back to writing"),
            "{moves:#?}"
        );
    }

    #[test]
    fn long_descriptions_wrap_under_where_descriptions_start() {
        let text = |l: &Line| -> String { l.spans.iter().map(|s| s.content.as_ref()).collect() };
        let wide = lines(&Colors::default(), usize::MAX, "");
        let narrow = lines(&Colors::default(), 60, "");
        assert!(narrow.len() > wide.len(), "some wrap");
        assert!(narrow.iter().all(|l| l.width() <= 60), "none runs past");
        // Every letter is still there, in order, the rest of a description
        // under its start, after the keys' column. Lines may also break
        // after punctuation, as in `||spoiler||`.
        let letters = |lines: &[Line]| -> String {
            let all: String = lines.iter().map(text).collect();
            all.chars().filter(|c| !c.is_whitespace()).collect()
        };
        assert_eq!(letters(&narrow), letters(&wide));
        let indent = 3 + key_width() + 2;
        let continued = narrow
            .iter()
            .map(text)
            .find(|l| l.starts_with(&" ".repeat(indent)));
        assert!(continued.is_some_and(|l| !l[indent..].starts_with(' ')));
    }

    #[test]
    fn keys_written_in_words_are_translated_and_the_rest_stay() {
        let text = |l: &Line| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        };
        let row = |key: &str| {
            let lines = lines(&Colors::default(), usize::MAX, "");
            lines.iter().map(text).find(|l| l.contains(key)).unwrap()
        };
        lang::set(Lang::Ru);
        assert!(row("Перетащить файл").contains("Прикрепить его"));
        assert!(row("Alt-Enter / Ctrl-j").contains("Новая строка"));

        lang::set(Lang::Vi);
        assert_eq!(row("Mọi nơi"), " Mọi nơi");
        assert!(row("Alt-Enter / Ctrl-j").contains("Xuống dòng"));
    }
}

//! `v`: a message's text in a popup, to pick out part of it and copy that,
//! the way vim's Visual mode does, or reply quoting it.

use std::ops::Range;

use crossterm::event::KeyCode;
use ratatui::style::Style;
use ratatui_textarea::{CursorMove, DataCursor, TextArea, WrapMode};
use unicode_segmentation::UnicodeSegmentation;

/// The `v` popup over the messages: the text of one message, with a cursor
/// that moves as in vim, `v` starting a selection, `y` copying it and `r`
/// replying quoting it.
pub struct TextSelect {
    pub chat_id: i64,
    pub message_id: i64,
    /// The text as it came, to tell whether an edit changed it.
    pub source: String,
    /// The text, never changed here: only its cursor and selection move.
    pub text: TextArea<'static>,
    /// The rows of text the popup showed when last drawn.
    pub rows: u16,
    /// Where `v` was pressed, while selecting.
    anchor: Option<DataCursor>,
    /// The column on screen going up and down keeps to, past lines too
    /// short to have it.
    column: Option<usize>,
}

/// Where a key moves the cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Left,
    Right,
    /// A row up or down on screen, so a long paragraph can be gone through.
    Up,
    Down,
    WordForward,
    WordBack,
    /// The last character of the word, which a selection then takes in.
    WordEnd,
    LineStart,
    LineEnd,
    /// The text's first character, or its last: past it while selecting,
    /// so the selection takes in the last one too.
    Start,
    End,
    HalfPageDown,
    HalfPageUp,
}

/// The motion a key in the popup stands for, as in vim.
pub fn motion(code: KeyCode, ctrl: bool) -> Option<Motion> {
    Some(match code {
        KeyCode::Char('d') if ctrl => Motion::HalfPageDown,
        KeyCode::Char('u') if ctrl => Motion::HalfPageUp,
        _ if ctrl => return None,
        KeyCode::Char('h') | KeyCode::Left => Motion::Left,
        KeyCode::Char('l') | KeyCode::Right => Motion::Right,
        KeyCode::Char('k') | KeyCode::Up => Motion::Up,
        KeyCode::Char('j') | KeyCode::Down => Motion::Down,
        KeyCode::Char('w') => Motion::WordForward,
        KeyCode::Char('b') => Motion::WordBack,
        KeyCode::Char('e') => Motion::WordEnd,
        KeyCode::Char('0' | '^') | KeyCode::Home => Motion::LineStart,
        KeyCode::Char('$') | KeyCode::End => Motion::LineEnd,
        // `gg` in vim: a second `g` stays there.
        KeyCode::Char('g') => Motion::Start,
        KeyCode::Char('G') => Motion::End,
        _ => return None,
    })
}

/// Where the characters of `line` start, as they're read, and where the last
/// one ends; counted as the text area's cursor is.
fn stops(line: &str) -> impl Iterator<Item = usize> {
    let ends = line.graphemes(true).scan(0, |end, character| {
        *end += character.chars().count();
        Some(*end)
    });
    std::iter::once(0).chain(ends)
}

impl TextSelect {
    /// `text` is a message's `source_text`, already cleaned.
    pub fn new(chat_id: i64, message_id: i64, text: String) -> Self {
        let mut area = TextArea::new(text.split('\n').map(String::from).collect());
        area.set_wrap_mode(WrapMode::WordOrGlyph);
        area.set_cursor_line_style(Style::default());
        Self {
            chat_id,
            message_id,
            source: text,
            text: area,
            rows: 0,
            anchor: None,
            column: None,
        }
    }

    pub fn selecting(&self) -> bool {
        self.anchor.is_some()
    }

    /// `v`: starts a selection where the cursor is, or drops the one there
    /// is.
    pub fn toggle(&mut self) {
        self.anchor = match self.anchor {
            Some(_) => None,
            None => Some(self.text.cursor()),
        };
        self.settle();
        self.mark();
    }

    pub fn cancel(&mut self) {
        self.anchor = None;
        self.settle();
        self.mark();
    }

    pub fn go(&mut self, motion: Motion) {
        // From the cursor alone: `mark` puts the selection back after.
        self.text.cancel_selection();
        let moves: &[CursorMove] = match motion {
            Motion::Left => &[CursorMove::Back],
            Motion::Right => &[CursorMove::Forward],
            Motion::Up | Motion::HalfPageUp => &[CursorMove::Up],
            Motion::Down | Motion::HalfPageDown => &[CursorMove::Down],
            Motion::WordForward => &[CursorMove::WordForward],
            Motion::WordBack => &[CursorMove::WordBack],
            Motion::WordEnd => &[CursorMove::WordEnd],
            Motion::LineStart => &[CursorMove::Head],
            Motion::LineEnd => &[CursorMove::End],
            Motion::Start => &[CursorMove::Top, CursorMove::Head],
            Motion::End => &[CursorMove::Bottom, CursorMove::End],
        };
        // Half a page moves the cursor, the view following it: the text
        // area's own scrolling moves the view, past the end of a text that
        // fits in it, and the cursor only to keep it in sight.
        let times = match motion {
            Motion::HalfPageDown | Motion::HalfPageUp => (self.rows / 2).max(1),
            _ => 1,
        };
        // What's read as one character, the cursor takes as one, though the
        // text area has several in it (an emoji joined of others, a letter
        // and its accent): one it stopped inside, it's at the start of, and
        // going on from its start, past it.
        let vertical = matches!(
            motion,
            Motion::Up | Motion::Down | Motion::HalfPageUp | Motion::HalfPageDown
        );
        self.column = vertical.then(|| self.column.unwrap_or(self.text.screen_cursor().col));
        let from = self.text.cursor();
        let past = self.after(from);
        let mut to = from;
        loop {
            match motion {
                // In one step: a sender can put thousands in one character.
                Motion::Right if past.0 == from.0 => {
                    to = past;
                    break;
                }
                // As in vim, neither leaves its line.
                Motion::Right => break,
                Motion::Left if from.1 == 0 => break,
                _ => {}
            }
            let before = to;
            for _ in 0..times {
                for &m in moves {
                    self.text.move_cursor(m);
                }
            }
            to = self.text.cursor();
            // Back over the start of a line, the text area stops at the end
            // of the line before, not at its last word; and again, if it's
            // only spaces.
            let mut row = before.0;
            while motion == Motion::WordBack && to.0 < row && to.1 > 0 {
                row = to.0;
                self.text.move_cursor(CursorMove::WordBack);
                to = self.text.cursor();
            }
            if to == before || to <= from || to >= past {
                break;
            }
        }
        let to = self.start(to);
        if to != self.text.cursor() {
            self.jump(to);
        }
        if let Some(column) = self.column.filter(|_| to != from) {
            self.reach(column);
        }
        self.settle();
        self.mark();
    }

    /// Moves right to `column` on screen, as far as the row goes.
    fn reach(&mut self, column: usize) {
        let row = self.text.screen_cursor().row;
        while self.text.screen_cursor().col < column {
            let at = self.text.cursor();
            let next = self.after(at);
            if next.0 != at.0 {
                return;
            }
            self.jump(next);
            let there = self.text.screen_cursor();
            if there.row != row || there.col > column {
                self.jump(at);
                return;
            }
        }
    }

    /// Out of a selection the cursor is on a character, as in vim's Normal
    /// mode, not past the end of a line where `$` and `G` leave it: `v`
    /// there then takes in that last character, not nothing. While
    /// selecting, past the end takes in the line's break, as `v$` does.
    fn settle(&mut self) {
        if self.anchor.is_some() {
            return;
        }
        let DataCursor(row, col) = self.text.cursor();
        let len = self.text.lines()[row].chars().count();
        if len > 0 && col >= len {
            self.jump(self.start(DataCursor(row, len - 1)));
        }
    }

    /// What's selected, both ends included, as `y` copies it.
    pub fn selected(&self) -> Option<String> {
        self.selected_range()
            .map(|range| self.source[range].to_string())
    }

    /// Where what's selected is in [`Self::source`], in bytes.
    pub fn selected_range(&self) -> Option<Range<usize>> {
        let anchor = self.anchor?;
        let cursor = self.text.cursor();
        let (start, end) = if cursor < anchor {
            (cursor, anchor)
        } else {
            (anchor, cursor)
        };
        let end = self.after(end);
        let lines = self.text.lines();
        // Positions count characters in a line; the source is its lines
        // joined by line breaks, in bytes.
        let byte = |DataCursor(row, col): DataCursor| {
            let line = &lines[row];
            let before: usize = lines[..row].iter().map(|l| l.len() + 1).sum();
            before + line.char_indices().nth(col).map_or(line.len(), |(i, _)| i)
        };
        let range = byte(start)..byte(end);
        (!range.is_empty()).then_some(range)
    }

    /// Has the text area highlight the selection from where `v` was pressed
    /// to the cursor, both included as in vim. The text area's own leaves
    /// out where it ends, so going forward the cursor, drawn over the
    /// character it's on, ends it, and going back it starts just past
    /// where `v` was pressed.
    fn mark(&mut self) {
        self.text.cancel_selection();
        let Some(anchor) = self.anchor else {
            return;
        };
        let cursor = self.text.cursor();
        let from = if cursor < anchor {
            self.after(anchor)
        } else {
            anchor
        };
        self.jump(from);
        self.text.start_selection();
        self.jump(cursor);
    }

    /// Where the character at `at` starts, as it's read.
    fn start(&self, at: DataCursor) -> DataCursor {
        let DataCursor(row, col) = at;
        let start = stops(&self.text.lines()[row]).take_while(|&s| s <= col);
        DataCursor(row, start.last().unwrap_or(0))
    }

    /// The position just past `at`: the next character, or past the end of
    /// a line, the start of the next, taking in the line break.
    fn after(&self, at: DataCursor) -> DataCursor {
        let lines = self.text.lines();
        let DataCursor(row, col) = at;
        if let Some(next) = stops(&lines[row]).find(|&stop| stop > col) {
            DataCursor(row, next)
        } else if row + 1 < lines.len() {
            DataCursor(row + 1, 0)
        } else {
            at
        }
    }

    fn jump(&mut self, to: DataCursor) {
        // Telegram's messages are far shorter than this.
        let n = |v: usize| u16::try_from(v).unwrap_or(u16::MAX);
        self.text.move_cursor(CursorMove::Jump(n(to.0), n(to.1)));
    }
}

#[cfg(test)]
mod tests {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::widgets::Widget;

    use super::*;

    fn select(text: &str) -> TextSelect {
        TextSelect::new(1, 2, text.into())
    }

    /// Draws it `width` columns wide, which is how the text area learns
    /// where its lines wrap.
    fn draw(select: &TextSelect, width: u16) {
        let area = Rect::new(0, 0, width, 10);
        (&select.text).render(area, &mut Buffer::empty(area));
    }

    #[test]
    fn v_e_y_copies_the_whole_word_as_in_vim() {
        let mut s = select("see you tomorrow");
        s.go(Motion::WordForward);
        s.toggle();
        s.go(Motion::WordEnd);
        assert_eq!(s.selected().as_deref(), Some("you"));
    }

    #[test]
    fn v_alone_selects_the_character_under_the_cursor() {
        let mut s = select("abc");
        s.go(Motion::Right);
        assert_eq!(s.selected(), None, "nothing before v");
        s.toggle();
        assert_eq!(s.selected().as_deref(), Some("b"));
        s.toggle();
        assert_eq!(s.selected(), None, "v again drops it");
    }

    #[test]
    fn going_back_from_where_v_was_pressed_keeps_that_character() {
        let mut s = select("one two three");
        s.go(Motion::WordForward);
        s.go(Motion::WordEnd);
        s.toggle();
        s.go(Motion::WordBack);
        assert_eq!(s.selected().as_deref(), Some("two"));
        assert_eq!(
            s.text.selection_range(),
            Some(((0, 4), (0, 7))),
            "highlighted as copied"
        );
    }

    #[test]
    fn a_selection_across_lines_keeps_their_breaks() {
        let mut s = select("first line\nsecond\nthird one");
        s.go(Motion::WordForward);
        s.toggle();
        s.go(Motion::Down);
        s.go(Motion::Down);
        s.go(Motion::LineStart);
        s.go(Motion::WordEnd);
        assert_eq!(s.selected().as_deref(), Some("line\nsecond\nthird"));
    }

    #[test]
    fn the_end_of_a_line_takes_in_its_break_and_the_end_of_the_text_nothing_more() {
        let mut s = select("ab\ncd");
        s.toggle();
        s.go(Motion::LineEnd);
        assert_eq!(s.selected().as_deref(), Some("ab\n"));
        s.go(Motion::End);
        assert_eq!(s.selected().as_deref(), Some("ab\ncd"));
        s.cancel();
        s.go(Motion::Start);
        s.toggle();
        s.go(Motion::End);
        assert_eq!(s.selected().as_deref(), Some("ab\ncd"), "g to G: all of it");
    }

    #[test]
    fn dollar_or_g_then_v_y_copies_the_last_character_as_in_vim() {
        let mut s = select("ab\ncd");
        s.go(Motion::LineEnd);
        s.toggle();
        assert_eq!(s.selected().as_deref(), Some("b"));
        s.cancel();
        s.go(Motion::End);
        s.toggle();
        assert_eq!(s.selected().as_deref(), Some("d"));
        // Esc out of `v$` puts the cursor back on the last character.
        s.cancel();
        s.go(Motion::Start);
        s.toggle();
        s.go(Motion::LineEnd);
        s.cancel();
        assert_eq!(s.text.cursor(), (0, 1));
    }

    #[test]
    fn an_empty_last_line_selects_nothing_rather_than_an_empty_text() {
        let mut s = select("ab\n");
        s.go(Motion::End);
        s.toggle();
        assert_eq!(s.selected(), None, "y copies nothing");
    }

    #[test]
    fn j_and_k_go_a_row_at_a_time_through_a_long_paragraph() {
        let mut s = select("aaaa bbbb cccc dddd");
        draw(&s, 10);
        s.toggle();
        s.go(Motion::Down);
        assert_eq!(s.text.cursor(), (0, 10), "the second row, not the end");
        assert_eq!(s.selected().as_deref(), Some("aaaa bbbb c"));
        s.go(Motion::Up);
        assert_eq!(s.selected().as_deref(), Some("a"));
    }

    #[test]
    fn joined_emoji_and_accented_letters_are_taken_whole() {
        // A family, an England flag, a thumb with a skin tone, a decomposed
        // é and a keycap.
        for one in [
            "👨\u{200d}👩\u{200d}👧",
            "🏴\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}",
            "👍🏽",
            "e\u{301}",
            "#\u{fe0f}\u{20e3}",
        ] {
            let mut s = select(&format!("a{one}b{one}"));
            s.go(Motion::Right);
            s.toggle();
            assert_eq!(s.selected().as_deref(), Some(one));
            s.go(Motion::Right);
            assert_eq!(s.selected(), Some(format!("{one}b")));
            s.go(Motion::Left);
            assert_eq!(s.selected().as_deref(), Some(one));
            // Back from the end, where the last one is whole too.
            s.cancel();
            s.go(Motion::End);
            s.toggle();
            assert_eq!(s.selected().as_deref(), Some(one));
            s.go(Motion::Left);
            assert_eq!(s.selected(), Some(format!("b{one}")));

            // No motion gets stuck in one.
            for motion in [Motion::Right, Motion::WordForward, Motion::WordEnd] {
                let mut s = select(&format!("{one} x"));
                for _ in 0..3 {
                    s.go(motion);
                }
                s.toggle();
                assert_eq!(s.selected().as_deref(), Some("x"), "{motion:?} {one:?}");
            }
        }
    }

    #[test]
    fn j_and_k_keep_their_column_past_shorter_lines() {
        let mut s = select("hello world\n\nsecond line\n日本\nlast of all");
        for _ in 0..8 {
            s.go(Motion::Right);
        }
        for (motion, to) in [
            (Motion::Down, (1, 0)),
            (Motion::Down, (2, 8)),
            (Motion::Down, (3, 1)),
            (Motion::Down, (4, 8)),
            (Motion::Down, (4, 8)),
            (Motion::Up, (3, 1)),
            (Motion::Up, (2, 8)),
            // Any other motion starts over from where it goes.
            (Motion::Up, (1, 0)),
            (Motion::LineEnd, (1, 0)),
            (Motion::Up, (0, 0)),
        ] {
            s.go(motion);
            assert_eq!(s.text.cursor(), to, "{motion:?}");
        }
        // Wrapped, it keeps to the row on screen.
        let mut s = select("one two three four\n\nfive six seven");
        let area = ratatui::layout::Rect::new(0, 0, 9, 8);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        ratatui::widgets::Widget::render(&s.text, area, &mut buf);
        for _ in 0..6 {
            s.go(Motion::Right);
        }
        let columns: Vec<usize> = (0..4)
            .map(|_| {
                s.go(Motion::Down);
                s.text.screen_cursor().col
            })
            .collect();
        // "three ", "four", "" and "five six ".
        assert_eq!(columns, [5, 3, 0, 6]);
    }

    #[test]
    fn h_and_l_stay_on_their_line() {
        let mut s = select("ab\n\ncd");
        for (motion, to) in [
            (Motion::Left, (0, 0)),
            (Motion::Right, (0, 1)),
            (Motion::Right, (0, 1)),
            (Motion::Down, (1, 0)),
            (Motion::Right, (1, 0)),
            (Motion::Left, (1, 0)),
            (Motion::Down, (2, 0)),
            (Motion::Left, (2, 0)),
        ] {
            s.go(motion);
            assert_eq!(s.text.cursor(), to, "{motion:?}");
        }
        // Selecting, `l` takes in the line's break, as `$` does.
        let mut s = select("ab\ncd");
        s.toggle();
        for _ in 0..4 {
            s.go(Motion::Right);
        }
        assert_eq!(s.selected().as_deref(), Some("ab\n"));
    }

    #[test]
    fn a_letter_under_thousands_of_accents_holds_nothing_up() {
        let pile = format!("a{}", "\u{301}".repeat(30_000));
        let family = vec!["👩"; 8_000].join("\u{200d}");
        for one in [&pile, &family] {
            for motion in [
                Motion::Right,
                Motion::WordForward,
                Motion::WordEnd,
                Motion::LineEnd,
            ] {
                let mut s = select(&format!("{one} x"));
                let began = std::time::Instant::now();
                s.go(motion);
                assert_ne!(s.text.cursor(), (0, 0), "{motion:?}");
                s.go(Motion::Left);
                s.go(Motion::WordBack);
                let took = began.elapsed();
                assert!(took.as_secs() < 5, "{motion:?} took {took:?}");
                assert_eq!(s.text.cursor(), (0, 0), "{motion:?}");
            }
        }
    }

    #[test]
    fn b_at_the_start_of_a_line_goes_to_the_last_word_of_the_one_before() {
        let mut s = select("foo bar\nbaz\n\nqux");
        s.go(Motion::Down);
        s.toggle();
        s.go(Motion::WordBack);
        assert_eq!(s.selected().as_deref(), Some("bar\nb"));
        // An empty line is a stop of its own.
        s.cancel();
        s.go(Motion::End);
        s.go(Motion::WordBack);
        assert_eq!(s.text.cursor(), (3, 0));
        s.go(Motion::WordBack);
        assert_eq!(s.text.cursor(), (2, 0));
        s.go(Motion::WordBack);
        assert_eq!(s.text.cursor(), (1, 0));
        // One of only spaces isn't.
        let mut s = select("one foo\n   \n \nbar");
        s.go(Motion::End);
        s.go(Motion::WordBack);
        s.go(Motion::WordBack);
        assert_eq!(s.text.cursor(), (0, 4));
    }

    #[test]
    fn ctrl_d_and_ctrl_u_move_the_cursor_half_the_popup() {
        let mut s = select("a\nb\nc\nd\ne\nf\ng\nh\ni\nj");
        draw(&s, 10);
        s.rows = 10;
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 10));
        s.go(Motion::HalfPageDown);
        assert_eq!(s.text.cursor(), (5, 0));
        (&s.text).render(buf.area, &mut buf);
        assert_eq!(buf[(0, 0)].symbol(), "a", "it all still shows");
        s.toggle();
        s.go(Motion::HalfPageDown);
        s.go(Motion::HalfPageDown);
        assert_eq!(s.selected().as_deref(), Some("f\ng\nh\ni\nj"));
        s.go(Motion::HalfPageUp);
        assert_eq!(s.text.cursor(), (4, 0));

        // A popup of one row: a row at a time.
        let mut s = select("a");
        s.rows = 1;
        s.go(Motion::HalfPageDown);
        assert_eq!(s.text.cursor(), (0, 0));
    }

    #[test]
    fn wide_characters_are_cut_on_their_boundaries() {
        let mut s = select("héllo 👋 wörld");
        s.go(Motion::WordForward);
        s.toggle();
        s.go(Motion::LineEnd);
        assert_eq!(s.selected().as_deref(), Some("👋 wörld"));
    }

    #[test]
    fn keys_are_vim_motions_and_ctrl_only_pages() {
        assert_eq!(motion(KeyCode::Char('e'), false), Some(Motion::WordEnd));
        assert_eq!(motion(KeyCode::Char('d'), true), Some(Motion::HalfPageDown));
        assert_eq!(motion(KeyCode::Char('j'), true), None);
        assert_eq!(motion(KeyCode::Char('y'), false), None);
    }
}

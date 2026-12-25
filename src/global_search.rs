//! `S`: searching every chat's messages at once, as Telegram's global
//! search does. TDLib's `searchMessages` searches the main list, newest
//! first, a page at a time; secret chats aren't on Telegram's servers, so
//! they're never searched.

use std::collections::BTreeSet;
use std::ops::Range;

use tdlib_rs::enums::{MessageContent, MessageTopic};
use tdlib_rs::types::Message;
use tokio::time::Instant;
use unicode_segmentation::UnicodeSegmentation;

use crate::lang;
use crate::messages::Sender;
use crate::picker::SEARCH_AFTER;
use crate::search::{self, Query};
use crate::text;

/// Messages asked for at once; TDLib may send fewer.
pub const PAGE: i32 = 50;
/// Once this many matches are listed, no more are asked for: a narrower
/// search finds it sooner.
pub const MAX_ROWS: usize = 500;
/// More are asked for once the cursor is this close to the last one.
const LOAD_AHEAD: usize = 10;
/// Pages in a row with nothing new before the search gives up: TDLib may
/// send some with more after them, but not without end.
const EMPTY_PAGES: usize = 3;
/// Characters a search holds at most: each word of a long paste would be
/// looked for in every row on every frame.
const MAX_QUERY: usize = 200;
/// Characters of a message its row keeps, as it's drawn every frame.
const SNIPPET_CHARS: usize = 300;
/// Characters kept before the main word found, when it's far in.
const SNIPPET_LEAD: usize = 40;

/// A message found, as its row shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub chat_id: i64,
    pub message_id: i64,
    /// Its forum topic, where TDLib names one.
    pub topic: Option<i32>,
    pub sender: Sender,
    pub outgoing: bool,
    /// Unix timestamp.
    pub date: i32,
    /// The part of the message with the main word found, on one line as
    /// the chat list shows one, spoilers hidden.
    pub snippet: String,
    /// Where the words found are in `snippet`: byte ranges, in order.
    pub found: Vec<Range<usize>>,
}

impl Hit {
    /// `message`, found by a search for `words`.
    pub fn of(message: &Message, words: &str) -> Self {
        let topic = match &message.topic_id {
            Some(MessageTopic::Forum(t)) => Some(t.forum_topic_id),
            _ => None,
        };
        let sender = Sender::from(&message.sender_id);
        let line = crate::chats::whole_line(&message.content, sender, message.is_outgoing);
        let label = crate::chats::label_len(&message.content, &line);
        let (snippet, found) = excerpt(&line, label, words);
        Self {
            chat_id: message.chat_id,
            message_id: message.id,
            topic,
            sender,
            outgoing: message.is_outgoing,
            date: message.date,
            snippet,
            found,
        }
    }

    /// The message's words were edited to `content`.
    fn edited(&mut self, content: &MessageContent, words: &str) {
        let line = crate::chats::whole_line(content, self.sender, self.outgoing);
        let label = crate::chats::label_len(content, &line);
        (self.snippet, self.found) = excerpt(&line, label, words);
    }
}

/// [`SNIPPET_CHARS`] of `line`: its start, or from a little before the main
/// one of `words` in it ([`main_match`]), if that's further in; and where
/// they are in that, none in its label, `label` long.
fn excerpt(line: &str, label: usize, words: &str) -> (String, Vec<Range<usize>>) {
    let found = matches_after(line, label, words);
    let start = main_match(line, &found)
        .filter(|found| text::first_chars(line, SNIPPET_CHARS).len() < found.end)
        .map_or(0, |found| {
            // Whole graphemes, but counted in characters: a few with
            // hundreds of accents each would leave no room for the word.
            let mut lead = 0;
            line[..found.start]
                .grapheme_indices(true)
                .rev()
                .take_while(|(_, g)| {
                    lead += g.chars().count();
                    lead <= SNIPPET_LEAD
                })
                .last()
                .map_or(found.start, |(at, _)| at)
        });
    let kept = text::first_chars(&line[start..], SNIPPET_CHARS);
    let mark = if start > 0 { "…" } else { "" };
    let found = kept_matches(&found, start..start + kept.len(), mark.len());
    (format!("{mark}{kept}"), found)
}

/// Where `found` are once only `kept` of their text is, with `before` bytes
/// put in front of it. Those cut, whole or in part, are left out.
pub fn kept_matches(
    found: &[Range<usize>],
    kept: Range<usize>,
    before: usize,
) -> Vec<Range<usize>> {
    let moved = |at: usize| at - kept.start + before;
    (found.iter())
        .filter(|f| f.start >= kept.start && f.end <= kept.end)
        .map(|f| moved(f.start)..moved(f.end))
        .collect()
}

/// [`matches`] in `line` after its label, `label` long.
pub fn matches_after(line: &str, label: usize, words: &str) -> Vec<Range<usize>> {
    matches(line.get(label..).unwrap_or_default(), words)
        .into_iter()
        .map(|f| f.start + label..f.end + label)
        .collect()
}

/// Of the words `found` in `text`, the one to show when not all fit: the
/// longest, as an "a" or "to" says little, and the first of those.
pub fn main_match<'a>(text: &str, found: &'a [Range<usize>]) -> Option<&'a Range<usize>> {
    let letters = |f: &&Range<usize>| text[(*f).clone()].graphemes(true).count();
    found.iter().rev().max_by_key(letters)
}

/// A search being sent: its number, the search as typed, what TDLib is
/// asked, and where the page starts (empty for the newest).
pub struct Ask {
    pub request: u32,
    pub query: String,
    pub ask: Query,
    pub offset: String,
}

/// The `S` popup: what's typed, and the messages found for it.
pub struct GlobalSearch {
    pub query: String,
    /// When to search, once typing pauses.
    search_at: Option<Instant>,
    /// The search the rows are of, as typed and as asked.
    searched: Option<(String, Query)>,
    pub rows: Vec<Hit>,
    pub selected: usize,
    /// The page on its way, by its request's number: answers to anything
    /// else (an older search, a closed popup) are dropped.
    asking: Option<u32>,
    /// Where the next page starts; `None` once there are no more.
    next: Option<String>,
    /// How many of the last pages in a row had nothing new.
    empty: usize,
    /// TDLib refused the last page, which is asked again once the cursor
    /// moves, not at once, so a flood wait isn't asked into again.
    failed: bool,
    /// Why the search can't be made, or why TDLib refused it.
    pub error: Option<String>,
}

impl GlobalSearch {
    pub fn new() -> Self {
        Self {
            query: String::new(),
            search_at: None,
            searched: None,
            rows: Vec::new(),
            selected: 0,
            asking: None,
            next: None,
            empty: 0,
            failed: false,
            error: None,
        }
    }

    /// Changes the query; it's searched once typing pauses.
    pub fn edit_query(&mut self, edit: impl FnOnce(&mut String), now: Instant) {
        edit(&mut self.query);
        let kept = text::first_chars(&self.query, MAX_QUERY).len();
        self.query.truncate(kept);
        let wanted = self.query.trim();
        if wanted.is_empty() {
            *self = Self::new();
        } else if self
            .searched
            .as_ref()
            .is_none_or(|(typed, _)| typed != wanted)
        {
            self.search_at = Some(now + SEARCH_AFTER);
        } else {
            self.search_at = None;
        }
    }

    /// Enter before typing paused: it's searched now. `false` if the search
    /// typed was made already.
    pub fn search_now(&mut self, now: Instant) -> bool {
        let waiting = self.search_at.is_some();
        if waiting {
            self.search_at = Some(now);
        }
        waiting
    }

    /// When to wake up to search.
    pub fn search_at(&self) -> Option<Instant> {
        self.search_at
    }

    /// A search is waiting for typing to pause, or a page is on its way.
    pub fn searching(&self) -> bool {
        self.search_at.is_some() || self.asking.is_some()
    }

    /// The words searched for, which the rows highlight.
    pub fn words(&self) -> &str {
        self.searched
            .as_ref()
            .map_or("", |(_, ask)| ask.words.as_str())
    }

    /// The page to ask for now, numbered `request`: the first of a search
    /// once typing has paused, or the next as the cursor nears the end.
    pub fn page_to_ask(&mut self, request: u32, now: Instant) -> Option<Ask> {
        if self.search_at.is_some_and(|at| at <= now) {
            self.start();
        }
        if self.search_at.is_some()
            || self.asking.is_some()
            || self.failed
            || self.rows.len() >= MAX_ROWS
            || !self.near_end()
        {
            return None;
        }
        let offset = self.next.clone()?;
        let (query, ask) = self.searched.clone()?;
        self.asking = Some(request);
        self.error = None;
        Some(Ask {
            request,
            query,
            ask,
            offset,
        })
    }

    /// Starts over with what's typed, dropping the rows of the last search
    /// and any page of it on its way.
    fn start(&mut self) {
        let typed = self.query.trim().to_string();
        let query = std::mem::take(&mut self.query);
        *self = Self::new();
        self.query = query;
        // `from:this` too, which leaves no sender in what's read.
        let from = (typed.split_whitespace()).any(|t| t.to_lowercase().starts_with("from:"));
        match search::read(&typed) {
            // TDLib's search of every chat takes no sender.
            _ if from => {
                self.error = Some(lang::t("from: only works in a chat's own / search").into());
            }
            Ok(ask) if ask.words.is_empty() && ask.has.is_none() => {
                self.error = Some(lang::t("Add words or has: to search for").into());
            }
            Ok(ask) => {
                self.searched = Some((typed, ask));
                self.next = Some(String::new());
            }
            Err(why) => self.error = Some(why),
        }
    }

    /// A page TDLib sent for request `request` of search `query`, and where
    /// the next starts; else why it couldn't. `false` if it wasn't the page
    /// awaited.
    pub fn add_page(
        &mut self,
        request: u32,
        query: &str,
        page: Result<(Vec<Hit>, String), String>,
    ) -> bool {
        let searched = self.searched.as_ref().map(|(typed, _)| typed.as_str());
        if self.asking != Some(request) || searched != Some(query) {
            return false;
        }
        self.asking = None;
        let asked = self.next.take();
        match page {
            Ok((hits, next)) => {
                let before = self.rows.len();
                for hit in hits {
                    let known = self
                        .rows
                        .iter()
                        .any(|r| (r.chat_id, r.message_id) == (hit.chat_id, hit.message_id));
                    if !known {
                        self.rows.push(hit);
                    }
                }
                self.empty = match self.rows.len() > before {
                    true => 0,
                    false => self.empty + 1,
                };
                // Only an empty offset is the end, but one that comes back,
                // or page after page of nothing new, would go on forever.
                let more =
                    !next.is_empty() && asked.as_ref() != Some(&next) && self.empty < EMPTY_PAGES;
                self.next = more.then_some(next);
            }
            Err(why) => {
                self.next = asked;
                self.failed = true;
                self.error = Some(why);
            }
        }
        true
    }

    /// The cursor is close enough to the last row to ask for more.
    fn near_end(&self) -> bool {
        self.selected + LOAD_AHEAD >= self.rows.len()
    }

    /// TDLib refused the last page asked for, which moving asks again, as
    /// typing or being far from the last row doesn't.
    pub fn failed(&self) -> bool {
        self.failed && self.search_at.is_none() && self.near_end()
    }

    /// No more pages will come: every match is in, or the search can't be
    /// made.
    pub fn done(&self) -> bool {
        self.next.is_none() && self.asking.is_none() && self.search_at.is_none()
    }

    /// Messages of chat `chat_id` were deleted for good: their rows go, and
    /// the cursor stays on its message, or goes to the next one with it.
    pub fn deleted(&mut self, chat_id: i64, ids: &[i64]) {
        let gone = |r: &Hit| r.chat_id == chat_id && ids.contains(&r.message_id);
        let above = self.rows.iter().take(self.selected);
        self.selected -= above.filter(|r| gone(r)).count();
        self.rows.retain(|r| !gone(r));
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
    }

    /// A message listed was edited: its row says what it says now.
    pub fn edited(&mut self, chat_id: i64, message_id: i64, content: &MessageContent) {
        let words = self.words().to_owned();
        if let Some(hit) =
            (self.rows.iter_mut()).find(|r| (r.chat_id, r.message_id) == (chat_id, message_id))
        {
            hit.edited(content, &words);
        }
    }

    pub fn move_by(&mut self, delta: isize) {
        self.failed = false;
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(self.rows.len().saturating_sub(1));
    }

    /// The row under the cursor, what Enter opens.
    pub fn current(&self) -> Option<&Hit> {
        self.rows.get(self.selected)
    }
}

/// Where the words of `words` are in `text`: byte ranges, in order, not
/// overlapping, each word found on its own ([`search::find_word`]).
pub fn matches(text: &str, words: &str) -> Vec<Range<usize>> {
    // Each once, however often a long paste has it.
    let words: BTreeSet<&str> = words.split_whitespace().collect();
    let mut found: Vec<Range<usize>> = (words.into_iter())
        .flat_map(|word| search::find_word(text, word))
        .collect();
    found.sort_by_key(|r| r.start);
    let mut out: Vec<Range<usize>> = Vec::new();
    for range in found {
        match out.last_mut() {
            Some(last) if range.start < last.end => last.end = last.end.max(range.end),
            _ => out.push(range),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_typed_without_accents_is_found_with_them_unless_its_there_as_typed() {
        let found = |text: &'static str, words| {
            let ranges = matches(text, words);
            ranges.into_iter().map(|r| &text[r]).collect::<Vec<_>>()
        };
        assert_eq!(found("Chờ ANH Trả lời", "tra loi"), ["Trả", "lời"]);
        assert_eq!(found("Да, ещё раз", "еще"), ["ещё"]);
        assert_eq!(found("mà ma má", "ma"), ["ma"]);
        assert!(found("trả lời", "trà").is_empty(), "another word");
        assert_eq!(found("trả lời", "tra\u{309}"), ["trả"], "typed apart");
        // Nor is it there as typed in tuigram's own label.
        let line = "[Video] vídeo mới";
        let after = matches_after(line, "[Video] ".len(), "video");
        assert_eq!(
            after.into_iter().map(|r| &line[r]).collect::<Vec<_>>(),
            ["vídeo"]
        );
    }

    fn hit(chat_id: i64, message_id: i64) -> Hit {
        Hit {
            chat_id,
            message_id,
            topic: None,
            sender: Sender::User(2),
            outgoing: false,
            date: 0,
            snippet: format!("message {message_id}"),
            found: Vec::new(),
        }
    }

    /// A search for `typed`, its typing paused, and its first page asked
    /// for as request 1.
    fn searched(typed: &str) -> GlobalSearch {
        let now = Instant::now();
        let mut search = GlobalSearch::new();
        search.edit_query(|q| q.push_str(typed), now);
        assert!(search.page_to_ask(1, now).is_none(), "typing hasn't paused");
        let ask = search.page_to_ask(1, now + SEARCH_AFTER).unwrap();
        assert_eq!((ask.request, ask.offset.as_str()), (1, ""));
        search
    }

    #[test]
    fn a_search_is_asked_for_once_typing_pauses_and_pages_follow_the_cursor() {
        let mut search = searched("tokyo");
        let now = Instant::now() + SEARCH_AFTER;
        assert!(search.page_to_ask(2, now).is_none(), "one page at a time");
        let page = (1..=20).map(|id| hit(-1, id)).collect();
        assert!(search.add_page(1, "tokyo", Ok((page, "next".into()))));
        assert!(
            search.page_to_ask(2, now).is_none(),
            "the cursor is far from the end"
        );
        search.move_by(12);
        let ask = search.page_to_ask(2, now).unwrap();
        assert_eq!(ask.offset, "next");
        assert_eq!(ask.ask.words, "tokyo");
    }

    #[test]
    fn a_search_holds_only_so_much_of_a_long_paste() {
        let mut search = searched("tokyo ");
        search.edit_query(|q| q.push_str(&"é".repeat(100_000)), Instant::now());
        assert_eq!(search.query, format!("tokyo {}", "é".repeat(194)));
    }

    #[test]
    fn an_answer_to_another_request_or_search_is_dropped() {
        let mut search = searched("tokyo");
        assert!(!search.add_page(7, "tokyo", Ok((vec![hit(-1, 1)], String::new()))));
        assert!(!search.add_page(1, "kyoto", Ok((vec![hit(-1, 1)], String::new()))));
        assert!(search.rows.is_empty());

        // Typing again starts a new search, which the old answer isn't of.
        let now = Instant::now();
        search.edit_query(|q| q.push_str(" trip"), now);
        assert!(search.page_to_ask(2, now + SEARCH_AFTER).is_some());
        assert!(!search.add_page(1, "tokyo", Ok((vec![hit(-1, 1)], String::new()))));
        assert!(search.add_page(2, "tokyo trip", Ok((vec![hit(-1, 2)], String::new()))));
        assert_eq!(search.rows, [hit(-1, 2)]);
    }

    #[test]
    fn paging_goes_on_past_an_empty_page_but_not_without_end() {
        let mut search = searched("tokyo");
        let now = Instant::now() + SEARCH_AFTER;
        assert!(search.add_page(1, "tokyo", Ok((vec![hit(-1, 1)], "a".into()))));
        assert!(search.page_to_ask(2, now).is_some());
        assert!(search.add_page(2, "tokyo", Ok((vec![hit(-1, 2)], "a".into()))));
        assert!(
            search.page_to_ask(3, now).is_none(),
            "the same offset again"
        );
        assert!(search.done());

        let mut search = searched("tokyo");
        assert!(search.add_page(1, "tokyo", Ok((Vec::new(), "b".into()))));
        assert_eq!(search.page_to_ask(2, now).unwrap().offset, "b");
        assert!(search.add_page(2, "tokyo", Ok((vec![hit(-1, 1)], "c".into()))));
        // Offsets going round, with only what's listed already.
        for (request, next) in [(3, "b"), (4, "c"), (5, "b")] {
            assert!(search.page_to_ask(request, now).is_some(), "{request}");
            let page = Ok((vec![hit(-1, 1)], next.to_string()));
            assert!(search.add_page(request, "tokyo", page));
        }
        assert!(search.page_to_ask(6, now).is_none());
        assert!(search.done());

        let mut search = searched("tokyo");
        assert!(search.add_page(1, "tokyo", Ok((vec![hit(-1, 1)], String::new()))));
        assert!(search.page_to_ask(2, now).is_none(), "TDLib says no more");
    }

    #[test]
    fn a_refused_page_is_asked_again_once_the_cursor_moves_from_where_it_was() {
        let mut search = searched("tokyo");
        let now = Instant::now() + SEARCH_AFTER;
        assert!(search.add_page(1, "tokyo", Ok((vec![hit(-1, 1)], "a".into()))));
        assert!(search.page_to_ask(2, now).is_some());
        assert!(search.add_page(2, "tokyo", Err("Too Many Requests".into())));
        assert_eq!(search.error.as_deref(), Some("Too Many Requests"));
        assert!(search.page_to_ask(3, now).is_none(), "not at once");
        assert!(!search.done(), "more to come");
        search.move_by(0);
        let ask = search.page_to_ask(3, now).unwrap();
        assert_eq!(ask.offset, "a", "the page refused");
        assert!(search.error.is_none());
    }

    #[test]
    fn rows_follow_their_messages_being_deleted_or_edited() {
        let mut search = searched("tokyo");
        let page = vec![hit(-1, 1), hit(-2, 1), hit(-1, 2)];
        assert!(search.add_page(1, "tokyo", Ok((page, String::new()))));
        search.move_by(2);
        search.deleted(-1, &[2, 1]);
        assert_eq!(search.rows, [hit(-2, 1)], "only that chat's");
        assert_eq!(search.selected, 0);
        let content = tdlib_rs::enums::MessageContent::MessageText(tdlib_rs::types::MessageText {
            text: tdlib_rs::types::FormattedText {
                text: "Tokyo\nat  nine".into(),
                ..Default::default()
            },
            link_preview: None,
            link_preview_options: None,
        });
        search.edited(-1, 1, &content);
        assert_eq!(
            search.rows[0].snippet, "message 1",
            "another chat's message 1"
        );
        search.edited(-2, 1, &content);
        assert_eq!(search.rows[0].snippet, "Tokyo at  nine", "spaced as sent");
    }

    #[test]
    fn the_cursor_stays_on_its_message_when_one_above_is_deleted() {
        let mut search = searched("tokyo");
        let page = (1..=4).map(|id| hit(-1, id)).collect();
        assert!(search.add_page(1, "tokyo", Ok((page, String::new()))));
        search.move_by(2);
        search.deleted(-1, &[1]);
        assert_eq!(search.current(), Some(&hit(-1, 3)));
        search.deleted(-1, &[3]);
        assert_eq!(search.current(), Some(&hit(-1, 4)), "the next one");
        search.deleted(-1, &[4]);
        assert_eq!(search.current(), Some(&hit(-1, 2)));
    }

    #[test]
    fn a_word_far_into_a_long_message_is_in_its_row() {
        let excerpt = |line: &str, words: &str| excerpt(line, 0, words).0;
        let line = format!("{}tokyo{}", "a".repeat(600), "b".repeat(600));
        let kept = excerpt(&line, "tokyo");
        assert_eq!(kept, format!("…{}tokyo{}", "a".repeat(40), "b".repeat(255)));
        // Letters and their accents stay together: 40 characters back would
        // split one.
        let accented = format!("{}xtokyo", "e\u{301}".repeat(400));
        let lead = "e\u{301}".repeat(19);
        assert_eq!(excerpt(&accented, "tokyo"), format!("…{lead}xtokyo"));
        // However many accents, the word is still there.
        let zalgo = format!("{}tokyo", format!("e{}", "\u{301}".repeat(99)).repeat(20));
        assert_eq!(excerpt(&zalgo, "tokyo"), "…tokyo");
        assert_eq!(excerpt("in tokyo", "tokyo"), "in tokyo");
        // Not from the first "a" or "to", which say little.
        let long = format!("A plan to {}a flight to Tokyo", "x ".repeat(200));
        assert!(excerpt(&long, "a flight to tokyo").ends_with("a flight to Tokyo"));
        // The first of two, and letters count, not bytes.
        let twice = format!("{}tokyo 1{} tokyo 2", "x ".repeat(200), " x".repeat(200));
        assert!(excerpt(&twice, "tokyo").contains("tokyo 1"));
        let emoji = format!("👩‍👩‍👧‍👦 {}tea", "x ".repeat(200));
        assert!(excerpt(&emoji, "👩 tea").ends_with("tea"));
        let mixed = format!("билет для {}Tokyo", "x ".repeat(200));
        assert!(excerpt(&mixed, "для tokyo").ends_with("Tokyo"));
        assert_eq!(excerpt(&line, "osaka"), "a".repeat(300));
        assert_eq!(excerpt(&"é".repeat(400), "tokyo"), "é".repeat(300));
    }

    #[test]
    fn the_word_found_is_the_senders_not_the_labels() {
        let line = format!("[Photo] {}photo", "a".repeat(600));
        let (kept, found) = excerpt(&line, 8, "photo");
        assert_eq!(kept, format!("…{}photo", "a".repeat(40)));
        assert_eq!((found.len(), &kept[found[0].clone()]), (1, "photo"));
        let (_, found) = excerpt("[Photo] a photo", 8, "photo");
        assert_eq!((found.len(), found[0].start), (1, 10));
        // Nothing new is found in what's left of a text that was cut.
        let long = format!("a {}Barbara Tokyo", "x ".repeat(200));
        let (kept, found) = excerpt(&long, 0, "a tokyo");
        assert_eq!(found.len(), 1);
        assert_eq!(&kept[found[0].clone()], "Tokyo");
        // Nor kept from past its end, or from a word cut at its start.
        let far = format!("tokyo {}tokyo", "x ".repeat(200));
        assert_eq!(excerpt(&far, 0, "tokyo").1.len(), 1);
        let kept = kept_matches(&[0..4, 4..6, 8..12], 2..10, 3);
        assert_eq!((kept.len(), kept[0].clone()), (1, 5..7));

        let label = |content, line| crate::chats::label_len(&content, line);
        let media = MessageContent::MessageExpiredPhoto;
        assert_eq!(label(media.clone(), "[Photo] a [b] c"), 8);
        assert_eq!(label(media, "[Photo]"), 7);
        // Typed by someone, it's no label.
        let text = "[photo] a";
        let typed = MessageContent::MessageText(tdlib_rs::types::MessageText {
            text: tdlib_rs::types::FormattedText {
                text: text.into(),
                ..Default::default()
            },
            link_preview: None,
            link_preview_options: None,
        });
        assert_eq!(label(typed, text), 0);
    }

    #[test]
    fn a_search_stops_asking_at_its_most_rows() {
        let mut search = searched("a");
        let now = Instant::now() + SEARCH_AFTER;
        let page = (0..MAX_ROWS as i64).map(|id| hit(-1, id)).collect();
        assert!(search.add_page(1, "a", Ok((page, "more".into()))));
        search.move_by(isize::MAX);
        assert!(search.page_to_ask(2, now).is_none());
    }

    #[test]
    fn a_refusal_says_to_move_again_only_where_moving_asks() {
        let mut search = searched("tokyo");
        let rows = (0..50).map(|id| hit(1, id)).collect();
        assert!(search.add_page(1, "tokyo", Ok((rows, "more".into()))));
        search.move_by(45);
        assert!(search.page_to_ask(2, Instant::now()).is_some());
        // Gone back up while the page was on its way.
        search.move_by(-30);
        assert!(search.add_page(2, "tokyo", Err("no".into())));
        assert!(!search.failed());
        search.selected = 45;
        assert!(search.failed());
    }

    #[test]
    fn has_and_dates_go_to_tdlib_but_from_is_refused() {
        let mut search = searched("has:photo after:2025-01-01 sunset");
        let now = Instant::now() + SEARCH_AFTER;
        assert_eq!(search.words(), "sunset");
        assert!(search.error.is_none());

        search.edit_query(|q| *q = "from:@maya sunset".into(), now);
        assert!(search.page_to_ask(2, now + SEARCH_AFTER).is_none());
        assert_eq!(
            search.error.as_deref(),
            Some("from: only works in a chat's own / search")
        );
        search.edit_query(|q| *q = "from:this sunset".into(), now);
        assert!(search.page_to_ask(2, now + SEARCH_AFTER).is_none());
        search.edit_query(|q| *q = "after:2025-01-01".into(), now);
        assert!(search.page_to_ask(2, now + SEARCH_AFTER).is_none());
        assert_eq!(
            search.error.as_deref(),
            Some("Add words or has: to search for"),
            "not from:, which it wouldn't take"
        );
        search.edit_query(|q| *q = "has:sticker".into(), now);
        assert!(search.page_to_ask(2, now + SEARCH_AFTER).is_none());
        assert!(search.error.as_deref().unwrap().starts_with("has: takes"));
    }

    #[test]
    fn emptying_the_query_drops_what_was_found() {
        let mut search = searched("tokyo");
        assert!(search.add_page(1, "tokyo", Ok((vec![hit(-1, 1)], String::new()))));
        search.edit_query(String::clear, Instant::now());
        assert!(search.rows.is_empty() && search.search_at().is_none());
        assert!(!search.add_page(1, "tokyo", Ok((vec![hit(-1, 1)], String::new()))));
    }

    #[test]
    fn each_word_is_highlighted_wherever_it_is() {
        let text = "Trip to Tokyo: the tokyo trip";
        let found: Vec<&str> = matches(text, "tokyo TRIP")
            .into_iter()
            .map(|r| &text[r])
            .collect();
        assert_eq!(found, ["Trip", "Tokyo", "tokyo", "trip"]);
        let merged: Vec<&str> = (matches("banana", "ana nan").into_iter())
            .map(|r| &"banana"[r])
            .collect();
        assert_eq!(merged, ["anan"], "overlaps are merged");
        assert!(matches("abc", "").is_empty());
    }
}

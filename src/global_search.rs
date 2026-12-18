//! `S`: searching every chat's messages at once, as Telegram's global
//! search does. TDLib's `searchMessages` searches the main list, newest
//! first, a page at a time; secret chats aren't on Telegram's servers, so
//! they're never searched.

use std::ops::Range;

use tdlib_rs::enums::{MessageContent, MessageTopic};
use tdlib_rs::types::Message;
use tokio::time::Instant;

use crate::lang;
use crate::messages::{Sender, one_line};
use crate::picker::SEARCH_AFTER;
use crate::search::{self, Query};

/// Messages asked for at once; TDLib may send fewer.
pub const PAGE: i32 = 50;
/// Matches listed at most: past these, a narrower search finds it sooner.
pub const MAX_ROWS: usize = 500;
/// More are asked for once the cursor is this close to the last one.
const LOAD_AHEAD: usize = 10;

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
    /// The message on one line as the chat list shows one, spoilers hidden.
    pub snippet: String,
}

impl Hit {
    pub fn of(message: &Message) -> Self {
        let topic = match &message.topic_id {
            Some(MessageTopic::Forum(t)) => Some(t.forum_topic_id),
            _ => None,
        };
        Self {
            chat_id: message.chat_id,
            message_id: message.id,
            topic,
            sender: Sender::from(&message.sender_id),
            outgoing: message.is_outgoing,
            date: message.date,
            snippet: crate::chats::snippet(message),
        }
    }

    /// The message's words were edited to `content`.
    fn edited(&mut self, content: &MessageContent) {
        self.snippet = one_line(&crate::chats::content_text(content, self.outgoing));
    }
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
            failed: false,
            error: None,
        }
    }

    /// Changes the query; it's searched once typing pauses.
    pub fn edit_query(&mut self, edit: impl FnOnce(&mut String), now: Instant) {
        edit(&mut self.query);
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
            || self.selected + LOAD_AHEAD < self.rows.len()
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
        match search::parse(&typed) {
            // TDLib's search of every chat takes no sender.
            Ok(ask) if ask.from.is_some() => {
                self.error = Some(lang::t("from: only works in a chat's own / search").into());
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
                // An empty page, or an offset that comes back, would go on
                // forever.
                let more = !hits.is_empty() && !next.is_empty() && asked.as_ref() != Some(&next);
                for hit in hits {
                    let known = self
                        .rows
                        .iter()
                        .any(|r| (r.chat_id, r.message_id) == (hit.chat_id, hit.message_id));
                    if !known {
                        self.rows.push(hit);
                    }
                }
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

    /// TDLib refused the last page asked for, which moving asks again.
    pub fn failed(&self) -> bool {
        self.failed
    }

    /// No more pages will come: every match is in, or the search can't be
    /// made.
    pub fn done(&self) -> bool {
        self.next.is_none() && self.asking.is_none() && self.search_at.is_none()
    }

    /// Messages of chat `chat_id` were deleted for good: their rows go.
    pub fn deleted(&mut self, chat_id: i64, ids: &[i64]) {
        self.rows
            .retain(|r| r.chat_id != chat_id || !ids.contains(&r.message_id));
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
    }

    /// A message listed was edited: its row says what it says now.
    pub fn edited(&mut self, chat_id: i64, message_id: i64, content: &MessageContent) {
        if let Some(hit) =
            (self.rows.iter_mut()).find(|r| (r.chat_id, r.message_id) == (chat_id, message_id))
        {
            hit.edited(content);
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
/// overlapping, each word found on its own, as Telegram finds them.
pub fn matches(text: &str, words: &str) -> Vec<Range<usize>> {
    let mut found: Vec<Range<usize>> = words
        .split_whitespace()
        .flat_map(|word| search::find(text, word))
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

    fn hit(chat_id: i64, message_id: i64) -> Hit {
        Hit {
            chat_id,
            message_id,
            topic: None,
            sender: Sender::User(2),
            outgoing: false,
            date: 0,
            snippet: format!("message {message_id}"),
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
    fn paging_stops_at_an_empty_page_or_an_offset_that_comes_back() {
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
        assert!(search.page_to_ask(2, now).is_none(), "nothing on the page");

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
                text: "Tokyo\nat nine".into(),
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
        assert_eq!(search.rows[0].snippet, "Tokyo at nine");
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

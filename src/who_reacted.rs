//! Who reacted to a message: `gr` lists them, newest first, with a tab for
//! all the reactions and one for each. TDLib gives them a page at a time
//! (`getMessageAddedReactions`), only where Telegram shows them
//! (`can_get_added_reactions`): not in channels or very large groups, as
//! in its apps.

use crate::messages::Sender;
use crate::reactions::{Reaction, ReactionKind};

/// People asked for at once, TDLib's most.
pub const PAGE: i32 = 100;

/// More are asked for once the cursor is this close to the last one loaded.
const LOAD_AHEAD: usize = 20;

/// Someone's reaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Added {
    pub who: Sender,
    pub kind: ReactionKind,
    /// When, as a unix time.
    pub date: i32,
}

pub struct WhoReacted {
    pub chat_id: i64,
    pub message_id: i64,
    /// All the reactions first, then each, with how many added it.
    pub tabs: Vec<(Option<ReactionKind>, i32)>,
    pub tab: usize,
    pub rows: Vec<Added>,
    pub selected: usize,
    /// The page on its way, by its request's number: answers to anything
    /// else (another tab, a closed popup) are dropped.
    pub asking: Option<u32>,
    /// Where the next page starts, as TDLib gave it; `None` once every
    /// reaction is in.
    next: Option<String>,
}

impl WhoReacted {
    /// For message `message_id` with `reactions`; paid ones are left out, as
    /// `getMessageAddedReactions` doesn't support them.
    pub fn new(chat_id: i64, message_id: i64, reactions: &[Reaction]) -> Self {
        let listed = reactions.iter().filter(|r| r.kind != ReactionKind::Paid);
        let total = listed.clone().map(|r| r.count).sum();
        let each = listed.map(|r| (Some(r.kind.clone()), r.count));
        Self {
            chat_id,
            message_id,
            tabs: std::iter::once((None, total)).chain(each).collect(),
            tab: 0,
            rows: Vec::new(),
            selected: 0,
            asking: None,
            next: Some(String::new()),
        }
    }

    /// The next page to ask for, if one is wanted: the first, or more once
    /// the cursor nears the end. Marks it asked, as request `request`.
    pub fn page_to_ask(&mut self, request: u32) -> Option<(Option<ReactionKind>, String)> {
        if self.asking.is_some() || self.selected + LOAD_AHEAD < self.rows.len() {
            return None;
        }
        let offset = self.next.clone()?;
        self.asking = Some(request);
        Some((self.tabs[self.tab].0.clone(), offset))
    }

    /// A page TDLib sent for request `request`, and where the next starts;
    /// `None` if it couldn't, which stops asking. A page that adds nobody
    /// ends it too, so an offset going in circles can't ask forever.
    pub fn add_page(&mut self, request: u32, page: Option<(Vec<Added>, String)>) {
        if self.asking != Some(request) {
            return;
        }
        self.asking = None;
        let Some((added, next)) = page else {
            self.next = None;
            return;
        };
        let more = !added.is_empty() && !next.is_empty();
        self.rows.extend(added);
        self.next = more.then_some(next);
    }

    /// Another tab: its people are asked for afresh.
    pub fn switch(&mut self, delta: isize) {
        let count = self.tabs.len() as isize;
        self.tab = (self.tab as isize + delta).rem_euclid(count) as usize;
        self.rows.clear();
        self.selected = 0;
        self.asking = None;
        self.next = Some(String::new());
    }

    /// Moves the cursor `delta` rows, stopping at either end.
    pub fn move_cursor(&mut self, delta: isize) {
        let last = self.rows.len().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(delta).min(last);
    }

    pub fn current(&self) -> Option<&Added> {
        self.rows.get(self.selected)
    }

    /// Still waiting for the first people of the tab.
    pub fn loading(&self) -> bool {
        self.rows.is_empty() && self.next.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heart() -> ReactionKind {
        ReactionKind::Emoji("❤️".into())
    }

    fn added(user: i64) -> Added {
        Added {
            who: Sender::User(user),
            kind: heart(),
            date: 0,
        }
    }

    #[test]
    fn people_page_in_per_tab_and_stale_pages_are_dropped() {
        let reactions = [
            Reaction {
                kind: heart(),
                count: 30,
                chosen: false,
            },
            Reaction {
                kind: ReactionKind::Paid,
                count: 2,
                chosen: false,
            },
        ];
        let mut list = WhoReacted::new(-100, 7, &reactions);
        assert_eq!(
            list.tabs,
            [(None, 30), (Some(heart()), 30)],
            "paid ones aren't listed, so they're neither a tab nor counted"
        );
        assert!(list.loading());
        assert_eq!(list.page_to_ask(1), Some((None, String::new())));
        assert_eq!(list.page_to_ask(2), None, "one at a time");

        list.add_page(9, Some((vec![added(1)], "x".into())));
        assert!(list.rows.is_empty(), "an answer to another request");
        list.add_page(1, Some(((1..=25).map(added).collect(), "next".into())));
        assert_eq!(list.page_to_ask(3), None, "the cursor is far from the end");
        list.move_cursor(10);
        assert_eq!(list.page_to_ask(3), Some((None, "next".into())));

        // Another tab asks afresh, for its reaction; the old page is stale.
        list.switch(1);
        assert!(list.rows.is_empty() && list.selected == 0);
        list.add_page(3, Some((vec![added(99)], String::new())));
        assert!(list.rows.is_empty(), "the old tab's page");
        assert_eq!(list.page_to_ask(4), Some((Some(heart()), String::new())));
        list.add_page(4, Some((vec![added(5)], String::new())));
        assert_eq!(list.rows, [added(5)]);
        assert_eq!(list.page_to_ask(5), None, "all in");
        list.switch(1);
        assert_eq!(list.tab, 0, "round again");
    }
}

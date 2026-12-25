//! Who reacted to a message: `gr` lists them, newest first, with a tab for
//! all the reactions and one for each. TDLib gives them a page at a time
//! (`getMessageAddedReactions`), only where Telegram shows them
//! (`can_get_added_reactions`): not in channels or very large groups, as
//! in its apps. An album is one bubble, so its photos' are listed one
//! photo after another.

use crate::messages::Sender;
use crate::reactions::{self, Reaction, ReactionKind};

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
    /// The message `gr` was pressed on.
    pub message_id: i64,
    /// The messages of its bubble that have reactions, oldest first, with
    /// theirs.
    parts: Vec<(i64, Vec<Reaction>)>,
    /// All the reactions first, then each, with how many added it.
    pub tabs: Vec<(Option<ReactionKind>, i32)>,
    pub tab: usize,
    pub rows: Vec<Added>,
    pub selected: usize,
    /// The page on its way, by its request's number: answers to anything
    /// else (another tab, a closed popup) are dropped.
    pub asking: Option<u32>,
    /// The message being paged, and where its next page starts, as TDLib
    /// gave it; `None` once every reaction is in.
    next: Option<(i64, String)>,
    /// TDLib couldn't give the last page asked for, which is asked again
    /// once the cursor moves, not at once.
    failed: bool,
}

impl WhoReacted {
    /// For message `message_id`, whose bubble's messages with reactions are
    /// `parts`.
    pub fn new(chat_id: i64, message_id: i64, parts: Vec<(i64, Vec<Reaction>)>) -> Self {
        let mut list = Self {
            chat_id,
            message_id,
            parts: Vec::new(),
            tabs: Vec::new(),
            tab: 0,
            rows: Vec::new(),
            selected: 0,
            asking: None,
            next: None,
            failed: false,
        };
        list.set_parts(parts);
        list.restart();
        list
    }

    /// The reactions changed while it's up: the counts follow, and the
    /// people listed stay, unless the reaction shown is gone.
    pub fn update(&mut self, parts: Vec<(i64, Vec<Reaction>)>) {
        let shown = self.kind().cloned();
        self.set_parts(parts);
        match self.tabs.iter().position(|(kind, _)| *kind == shown) {
            Some(tab) => self.tab = tab,
            None => {
                self.tab = 0;
                self.restart();
            }
        }
    }

    /// Paid reactions are left out, as TDLib can't list them, and a lone
    /// reaction has no tab of its own, which would list the same people.
    fn set_parts(&mut self, parts: Vec<(i64, Vec<Reaction>)>) {
        let listed: Vec<Reaction> = reactions::merge(parts.iter().map(|(_, r)| r.as_slice()))
            .into_iter()
            .filter(|r| r.kind != ReactionKind::Paid)
            .collect();
        let total = listed.iter().map(|r| r.count).sum();
        let each = match listed.len() {
            0 | 1 => Vec::new(),
            _ => listed,
        };
        self.tabs = std::iter::once((None, total))
            .chain(each.into_iter().map(|r| (Some(r.kind), r.count)))
            .collect();
        self.parts = parts;
    }

    /// The reaction the tab shows, `None` for all of them.
    fn kind(&self) -> Option<&ReactionKind> {
        self.tabs[self.tab].0.as_ref()
    }

    /// The first message after `after` with the tab's reaction.
    fn part_after(&self, after: Option<i64>) -> Option<i64> {
        let kind = self.kind();
        self.parts
            .iter()
            .filter(|(id, _)| after.is_none_or(|after| *id > after))
            .find(|(_, reactions)| {
                reactions.iter().any(|r| {
                    r.kind != ReactionKind::Paid && kind.is_none_or(|kind| r.kind == *kind)
                })
            })
            .map(|&(id, _)| id)
    }

    /// The tab's people are asked for afresh.
    fn restart(&mut self) {
        self.rows.clear();
        self.selected = 0;
        self.asking = None;
        self.failed = false;
        self.next = self.part_after(None).map(|id| (id, String::new()));
    }

    /// The next page to ask for, if one is wanted: the first, or more once
    /// the cursor nears the end, with the message it's of. Marks it asked,
    /// as request `request`.
    pub fn page_to_ask(&mut self, request: u32) -> Option<(i64, Option<ReactionKind>, String)> {
        if self.asking.is_some() || self.failed || !self.near_end() {
            return None;
        }
        let (message_id, offset) = self.next.clone()?;
        self.asking = Some(request);
        Some((message_id, self.kind().cloned(), offset))
    }

    /// A page TDLib sent for request `request`, and where the next starts,
    /// empty once there's none; `None` if it couldn't send it. `false` if
    /// it wasn't the page awaited.
    pub fn add_page(&mut self, request: u32, page: Option<(Vec<Added>, String)>) -> bool {
        if self.asking != Some(request) {
            return false;
        }
        self.asking = None;
        let Some((added, next)) = page else {
            self.failed = true;
            return true;
        };
        let Some((message_id, asked)) = self.next.take() else {
            return true;
        };
        // An offset that comes back would go in circles.
        let more = !next.is_empty() && next != asked;
        self.rows.extend(added);
        self.next = match more {
            true => Some((message_id, next)),
            false => self
                .part_after(Some(message_id))
                .map(|id| (id, String::new())),
        };
        true
    }

    /// Another tab: its people are asked for afresh.
    pub fn switch(&mut self, delta: isize) {
        if !self.has_tabs() {
            return;
        }
        let count = self.tabs.len() as isize;
        self.tab = (self.tab as isize + delta).rem_euclid(count) as usize;
        self.restart();
    }

    /// Moves the cursor `delta` rows, stopping at either end. A page TDLib
    /// couldn't give is asked for again.
    pub fn move_cursor(&mut self, delta: isize) {
        let last = self.rows.len().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(delta).min(last);
        self.failed = false;
    }

    pub fn current(&self) -> Option<&Added> {
        self.rows.get(self.selected)
    }

    /// There's more than "All" to go to: a lone reaction has no tab.
    pub fn has_tabs(&self) -> bool {
        self.tabs.len() > 1
    }

    /// The cursor is close enough to the last row to ask for more.
    fn near_end(&self) -> bool {
        self.selected + LOAD_AHEAD >= self.rows.len()
    }

    /// TDLib couldn't give the last page asked for, which moving asks
    /// again, though not far from the last row.
    pub fn failed(&self) -> bool {
        self.failed && self.near_end()
    }

    /// Still waiting for the first people of the tab.
    pub fn loading(&self) -> bool {
        self.rows.is_empty() && self.next.is_some() && !self.failed
    }

    /// Message `message_id` of chat `chat_id` is the one `gr` was pressed
    /// on, or one whose reactions it lists.
    pub fn is_about(&self, chat_id: i64, message_id: i64) -> bool {
        chat_id == self.chat_id
            && (message_id == self.message_id || self.parts.iter().any(|(id, _)| *id == message_id))
    }

    /// How reaction `kind` looks here: custom emoji all look alike, so with
    /// several they're numbered, in their tabs' order.
    pub fn label(&self, kind: &ReactionKind) -> String {
        let custom: Vec<&ReactionKind> = self
            .tabs
            .iter()
            .filter_map(|(kind, _)| kind.as_ref())
            .filter(|kind| matches!(kind, ReactionKind::Custom(_)))
            .collect();
        match custom.iter().position(|k| *k == kind) {
            Some(i) if custom.len() > 1 => format!("{}{}", kind.label(), i + 1),
            _ => kind.label(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heart() -> ReactionKind {
        ReactionKind::Emoji("❤️".into())
    }

    fn fire() -> ReactionKind {
        ReactionKind::Emoji("🔥".into())
    }

    fn of(kind: ReactionKind, count: i32) -> Reaction {
        Reaction {
            kind,
            count,
            chosen: false,
        }
    }

    fn added(user: i64) -> Added {
        Added {
            who: Sender::User(user),
            kind: heart(),
            date: 0,
        }
    }

    fn page(users: std::ops::RangeInclusive<i64>, next: &str) -> Option<(Vec<Added>, String)> {
        Some((users.map(added).collect(), next.into()))
    }

    #[test]
    fn a_refusal_says_to_move_again_only_where_moving_asks() {
        let mut list = WhoReacted::new(-100, 7, vec![(7, vec![of(heart(), 90)])]);
        assert!(list.page_to_ask(1).is_some());
        list.add_page(1, page(1..=50, "next"));
        list.move_cursor(45);
        assert!(list.page_to_ask(2).is_some());
        // Gone back up while the page was on its way.
        list.move_cursor(-30);
        list.add_page(2, None);
        assert!(!list.failed());
        list.selected = 45;
        assert!(list.failed());
    }

    #[test]
    fn people_page_in_per_tab_and_stale_pages_are_dropped() {
        let reactions = vec![of(heart(), 30), of(ReactionKind::Paid, 2), of(fire(), 5)];
        let mut list = WhoReacted::new(-100, 7, vec![(7, reactions)]);
        assert_eq!(
            list.tabs,
            [(None, 35), (Some(heart()), 30), (Some(fire()), 5)],
            "paid ones neither have a tab nor count, as TDLib lists none"
        );
        assert!(list.loading());
        assert_eq!(list.page_to_ask(1), Some((7, None, String::new())));
        assert_eq!(list.page_to_ask(2), None, "one at a time");

        list.add_page(9, page(1..=1, "x"));
        assert!(list.rows.is_empty(), "an answer to another request");
        list.add_page(1, page(1..=25, "next"));
        assert_eq!(list.page_to_ask(3), None, "the cursor is far from the end");
        list.move_cursor(10);
        assert_eq!(list.page_to_ask(3), Some((7, None, "next".into())));

        // Another tab asks afresh, for its reaction; the old page is stale.
        list.switch(1);
        assert!(list.rows.is_empty() && list.selected == 0);
        list.add_page(3, page(99..=99, ""));
        assert!(list.rows.is_empty(), "the old tab's page");
        assert_eq!(list.page_to_ask(4), Some((7, Some(heart()), String::new())));
        list.add_page(4, page(5..=5, ""));
        assert_eq!(list.rows, [added(5)]);
        assert_eq!(list.page_to_ask(5), None, "all in");
        list.switch(2);
        assert_eq!(list.tab, 0, "round again");
    }

    #[test]
    fn a_lone_reaction_has_one_tab_that_switching_keeps() {
        let mut list = WhoReacted::new(-100, 7, vec![(7, vec![of(heart(), 3)])]);
        assert_eq!(list.tabs, [(None, 3)], "its own would list the same people");
        list.page_to_ask(1);
        list.add_page(1, page(1..=3, ""));
        list.move_cursor(2);
        list.switch(1);
        assert_eq!(
            (list.rows.len(), list.selected),
            (3, 2),
            "nowhere to switch to"
        );
    }

    #[test]
    fn an_albums_photos_are_listed_one_after_another() {
        let parts = vec![
            (7, vec![of(heart(), 2)]),
            (8, vec![of(fire(), 1)]),
            (9, vec![of(heart(), 1), of(fire(), 1)]),
        ];
        let mut list = WhoReacted::new(-100, 8, parts);
        assert_eq!(
            list.tabs,
            [(None, 5), (Some(heart()), 3), (Some(fire()), 2)],
            "as the bubble adds them up"
        );
        let ask = |list: &mut WhoReacted, request| {
            let asked = list
                .page_to_ask(request)
                .map(|(id, _, offset)| (id, offset));
            list.add_page(request, page(1..=1, ""));
            asked
        };
        assert_eq!(ask(&mut list, 1), Some((7, String::new())));
        assert_eq!(ask(&mut list, 2), Some((8, String::new())));
        assert_eq!(ask(&mut list, 3), Some((9, String::new())));
        assert_eq!(ask(&mut list, 4), None, "all in");
        assert_eq!(list.rows.len(), 3);

        // A photo without the tab's reaction isn't asked about.
        list.switch(1);
        assert_eq!(ask(&mut list, 5), Some((7, String::new())));
        assert_eq!(ask(&mut list, 6), Some((9, String::new())));
        assert_eq!(ask(&mut list, 7), None);
        assert!(list.is_about(-100, 9) && list.is_about(-100, 8));
        assert!(!list.is_about(-100, 10) && !list.is_about(-200, 9));
    }

    #[test]
    fn custom_emoji_are_numbered_when_there_are_several() {
        let (a, b) = (ReactionKind::Custom(11), ReactionKind::Custom(22));
        let list = WhoReacted::new(-100, 7, vec![(7, vec![of(a.clone(), 4), of(heart(), 1)])]);
        assert_eq!(list.label(&a), "✦", "one looks like no other");
        let reactions = vec![of(a.clone(), 4), of(heart(), 3), of(b.clone(), 2)];
        let list = WhoReacted::new(-100, 7, vec![(7, reactions)]);
        assert_eq!((list.label(&a), list.label(&b)), ("✦1".into(), "✦2".into()));
        assert_eq!(list.label(&heart()), heart().label());
    }

    #[test]
    fn an_offset_that_comes_back_ends_the_paging() {
        let mut list = WhoReacted::new(-100, 7, vec![(7, vec![of(heart(), 3)])]);
        list.page_to_ask(1);
        list.add_page(1, page(1..=1, "a"));
        assert_eq!(list.page_to_ask(2), Some((7, None, "a".into())));
        list.add_page(2, page(2..=2, "a"));
        assert_eq!(list.page_to_ask(3), None, "it would go in circles");
    }

    #[test]
    fn a_page_of_reactions_none_of_which_can_be_named_still_leads_to_the_next() {
        let mut list = WhoReacted::new(-100, 7, vec![(7, vec![of(heart(), 3)])]);
        list.page_to_ask(1);
        list.add_page(1, Some((Vec::new(), "next".into())));
        assert_eq!(list.page_to_ask(2), Some((7, None, "next".into())));
    }

    #[test]
    fn a_page_telegram_refuses_is_asked_again_once_the_cursor_moves() {
        let mut list = WhoReacted::new(-100, 7, vec![(7, vec![of(heart(), 3), of(fire(), 1)])]);
        assert_eq!(list.page_to_ask(1), Some((7, None, String::new())));
        list.add_page(1, None);
        assert!(!list.loading() && list.failed());
        assert_eq!(list.page_to_ask(2), None, "not again at once");
        list.move_cursor(1);
        assert!(!list.failed());
        assert_eq!(
            list.page_to_ask(2),
            Some((7, None, String::new())),
            "the same page"
        );
    }

    #[test]
    fn changed_reactions_keep_the_people_listed_unless_their_tab_goes() {
        let mut list = WhoReacted::new(-100, 7, vec![(7, vec![of(heart(), 3), of(fire(), 1)])]);
        list.switch(1);
        list.page_to_ask(1);
        list.add_page(1, page(1..=3, ""));
        list.update(vec![(7, vec![of(fire(), 2), of(heart(), 4)])]);
        assert_eq!(list.kind(), Some(&heart()), "the same tab, moved");
        assert_eq!(list.tabs[0], (None, 6));
        assert_eq!(list.rows.len(), 3, "a list, not a feed");

        list.update(vec![(
            7,
            vec![of(fire(), 2), of(ReactionKind::Custom(1), 1)],
        )]);
        assert_eq!(list.tab, 0, "back to them all");
        assert!(list.rows.is_empty() && list.loading(), "asked afresh");
    }
}

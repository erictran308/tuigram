//! Forum topics. A forum is a group whose messages are split into topics,
//! each a conversation of its own. Opening one shows its topics in a pane
//! between the chat list and the messages, and Enter on a topic opens its
//! messages there.
//!
//! `getForumTopics` gives the topics a page at a time, pinned ones first,
//! then the most recently active. Only some changes come as updates
//! (`updateForumTopicInfo` for the name and icon, `updateForumTopic` for
//! pins and reading), so a new message moves its topic up here, and an
//! unread count only TDLib can work out is asked for again
//! (`getForumTopic`).

use std::collections::{HashMap, HashSet};

use tdlib_rs::enums::MessageTopic;
use tdlib_rs::types::{self, Message};

use crate::chats;
use crate::draft::Draft;
use crate::messages::{Sender, one_line};

/// TDLib's id for the General topic, which every forum has. Messages sent
/// before the group had topics are in it.
pub const GENERAL: i32 = 1;

/// Topics asked for at once, TDLib's most.
pub const PAGE: i32 = 100;

/// More topics are asked for once the cursor is this close to the last one
/// loaded.
const LOAD_AHEAD: usize = 20;

/// Telegram's blue, for an icon that has no color.
const DEFAULT_COLOR: u32 = 0x6F_B9_F0;

pub struct Topic {
    pub id: i32,
    pub name: String,
    pub general: bool,
    /// Only admins and whoever started it can write in it.
    pub closed: bool,
    /// The icon's color, as 0xRRGGBB.
    pub color: u32,
    pub pinned: bool,
    /// TDLib's order: topics are listed by it, highest first.
    order: i64,
    pub unread: i32,
    /// Unread messages that mention you or answer yours.
    pub mentions: i32,
    /// Messages of yours with reactions you haven't seen.
    pub reactions: i32,
    /// Who sent the newest message, unless it was you, and one line of it.
    pub from: Option<Sender>,
    /// You sent the newest message.
    pub yours: bool,
    pub preview: String,
    /// What was left written in it.
    pub draft: Option<Draft>,
    /// The newest message that was sent (not one still on its way), to
    /// tell when reading reached it; 0 if it isn't known.
    pub newest: i64,
    read_inbox: i64,
}

impl Topic {
    /// How many reactions and mentions in it you haven't seen. Never more
    /// than its forum (`chat`) counts: when those are all seen at once,
    /// TDLib leaves its topics' counts as they were.
    pub fn unseen(&self, chat: Option<&chats::Chat>) -> (i32, i32) {
        let (reactions, mentions) =
            chat.map_or((i32::MAX, i32::MAX), |c| (c.reactions, c.mentions));
        (self.reactions.min(reactions), self.mentions.min(mentions))
    }

    pub fn of(topic: &types::ForumTopic) -> Self {
        let mut new = Self {
            id: topic.info.forum_topic_id,
            name: String::new(),
            general: false,
            closed: false,
            color: DEFAULT_COLOR,
            pinned: topic.is_pinned,
            order: topic.order,
            unread: topic.unread_count,
            mentions: topic.unread_mention_count,
            reactions: topic.unread_reaction_count,
            from: None,
            yours: false,
            preview: String::new(),
            draft: Draft::of(topic.draft_message.as_ref(), None),
            newest: 0,
            read_inbox: topic.last_read_inbox_message_id,
        };
        new.set_info(&topic.info);
        if let Some(message) = &topic.last_message {
            new.set_last(&Arrived::of(message, new.id));
        }
        new
    }

    /// The id of its newest message that was sent; 0 if not known.
    pub fn newest(&self) -> i64 {
        self.newest
    }

    /// The last message read in it, before the unread ones.
    pub fn read_inbox(&self) -> i64 {
        self.read_inbox
    }

    /// A topic made up for the demo and tests.
    pub fn local(id: i32, name: &str, color: u32, unread: i32, preview: &str) -> Self {
        Self {
            id,
            name: name.into(),
            general: id == GENERAL,
            closed: false,
            color,
            pinned: false,
            order: 0,
            unread,
            mentions: 0,
            reactions: 0,
            from: None,
            yours: false,
            preview: preview.into(),
            draft: None,
            newest: 0,
            read_inbox: 0,
        }
    }

    /// Which of the theme's seven name colors (red, orange, violet, green,
    /// cyan, blue, pink) the icon is drawn in: the one nearest the six
    /// Telegram picks topic colors from.
    pub fn accent(&self) -> usize {
        match self.color {
            0xFB_6F_5F => 0,
            0xFF_D6_7E => 1,
            0xCB_86_DB => 2,
            0x8E_EE_98 => 3,
            0xFF_93_B2 => 6,
            _ => 5,
        }
    }

    fn set_info(&mut self, info: &types::ForumTopicInfo) {
        self.name = one_line(&info.name);
        self.general = info.is_general;
        self.closed = info.is_closed;
        if info.icon.color != 0 {
            self.color = info.icon.color as u32 & 0xFF_FF_FF;
        }
    }

    fn set_last(&mut self, message: &Arrived) {
        self.from = (!message.outgoing).then_some(message.sender);
        self.yours = message.outgoing;
        self.preview = message.preview.clone();
        if message.sent {
            self.newest = self.newest.max(message.id);
        }
    }
}

/// What a topic's row needs of a message: the newest in it.
pub struct Arrived {
    pub id: i64,
    pub topic: i32,
    pub outgoing: bool,
    /// Sent, not still on its way, whose id is for now a stand-in.
    pub sent: bool,
    pub sender: Sender,
    /// One line of it, without who sent it.
    pub preview: String,
}

impl Arrived {
    fn of(message: &Message, topic: i32) -> Self {
        Self {
            id: message.id,
            topic,
            outgoing: message.is_outgoing,
            sent: message.sending_state.is_none(),
            sender: Sender::from(&message.sender_id),
            preview: chats::snippet(message),
        }
    }
}

/// Where the next page of topics starts, as TDLib gave it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Offset {
    pub date: i32,
    pub message_id: i64,
    pub topic_id: i32,
}

/// Whether a topic is read, from what TDLib said of it.
#[derive(Debug, PartialEq)]
pub enum TopicRead {
    /// Unread, and its newest message is named: read up to it.
    Now(i64),
    /// Read up to its newest message already.
    Done,
    /// Can't tell: no newest message, or the unread count of a forum never
    /// opened, which comes as zero. `getForumTopic` does say.
    Ask,
}

pub fn topic_read(unread: i32, newest: Option<i64>, read_up_to: i64) -> TopicRead {
    match newest {
        Some(newest) if unread > 0 => TopicRead::Now(newest),
        Some(newest) if read_up_to >= newest => TopicRead::Done,
        _ => TopicRead::Ask,
    }
}

/// A topic asked about with `getForumTopic`, until TDLib answers.
#[derive(Clone, Copy, PartialEq)]
enum Asked {
    /// Nothing changed in it since.
    Once,
    /// It changed while the answer was on its way, which may be from
    /// before: it's asked again once that comes.
    Again,
    /// Asked again. Nothing coming meanwhile asks a third time, or a busy
    /// topic, or deletions in a busy forum, would have it asked about for
    /// as long as they go on.
    Twice,
}

impl Asked {
    /// Something changed in the topic, which an answer on its way may be
    /// from before.
    fn changed(&mut self) {
        if *self == Asked::Once {
            *self = Asked::Again;
        }
    }
}

/// The topics of the forum open, for the pane.
pub struct Forum {
    pub chat_id: i64,
    /// Pinned first, then by TDLib's order.
    topics: Vec<Topic>,
    /// The topic under the cursor, by id, so it stays put as topics move.
    pub selected: Option<i32>,
    /// The page asked for: its request's number, counted across every forum
    /// opened so an answer from an earlier visit can't pass for one of this
    /// visit's, and where it starts. Answers to anything else are dropped.
    pub loading: Option<(u32, Offset)>,
    /// Where the next page starts; `None` once no more are asked for.
    next: Option<Offset>,
    /// TDLib said the last page was the last, not just that asking stopped
    /// (a page it couldn't send, or one going in circles).
    whole: bool,
    /// There are as many topics as TDLib counted, though it named a next
    /// page: that page, which tells whether it's the end, is asked for at
    /// once rather than when the cursor nears the end.
    end_unsure: bool,
    /// Topics asked for one by one, not to ask again before the answer.
    asking: HashMap<i32, Asked>,
    /// Where the chat was last read up to for its row ([`Forum::recount`]).
    pub recounted: i64,
    /// Messages deleted for good, which a page or answer TDLib made before
    /// can still name as a topic's newest.
    gone: HashSet<i64>,
}

impl Forum {
    pub fn new(chat_id: i64) -> Self {
        Self {
            chat_id,
            topics: Vec::new(),
            selected: None,
            loading: None,
            next: Some(Offset::default()),
            whole: false,
            end_unsure: false,
            asking: HashMap::new(),
            recounted: 0,
            gone: HashSet::new(),
        }
    }

    pub fn topics(&self) -> &[Topic] {
        &self.topics
    }

    pub fn get(&self, id: i32) -> Option<&Topic> {
        self.topics.iter().find(|t| t.id == id)
    }

    /// Keeps what's left written in a topic as its draft at once, rather
    /// than when TDLib says it's saved.
    pub fn keep_draft(&mut self, id: i32, draft: Option<Draft>) {
        if let Some(topic) = self.topics.iter_mut().find(|t| t.id == id) {
            topic.draft = draft;
        }
    }

    /// The topic under the cursor: the one selected, else the first. One
    /// selected that isn't loaded yet (opened from a link) is none, not
    /// another topic.
    pub fn current(&self) -> Option<&Topic> {
        match self.selected {
            Some(id) => self.get(id),
            None => self.topics.first(),
        }
    }

    /// The topic Enter opens. It may not be loaded yet: one opened from a
    /// link.
    pub fn current_id(&self) -> Option<i32> {
        self.selected.or(self.topics.first().map(|topic| topic.id))
    }

    /// The topic a message is in. Messages TDLib gives no topic are in
    /// General.
    pub fn topic_of(&self, message: &Message) -> i32 {
        match &message.topic_id {
            Some(MessageTopic::Forum(t)) => t.forum_topic_id,
            _ => self.general(),
        }
    }

    /// What the topics pane needs of a new message in the forum.
    pub fn arrived(&self, message: &Message) -> Arrived {
        Arrived::of(message, self.topic_of(message))
    }

    /// The id of the General topic.
    pub fn general(&self) -> i32 {
        self.topics
            .iter()
            .find(|t| t.general)
            .map_or(GENERAL, |t| t.id)
    }

    /// No more pages are asked for.
    pub fn all_loaded(&self) -> bool {
        self.next.is_none()
    }

    /// Where every message of the forum after `chat_read`, where the chat
    /// itself is read, is read up to, once that's known: TDLib said every
    /// topic, none is asked about, and each with messages after it is read
    /// up to a newest message it names, as `R` decides ([`topic_read`]):
    /// the newest of those, which `R` would view too. Only those messages
    /// count in the chat's row; TDLib may not even say how far the other
    /// topics are read, but none of them may count unread ones, which a
    /// read of the chat might read.
    pub fn read_through(&self, chat_read: i64) -> Option<i64> {
        if !self.whole || !self.asking.is_empty() {
            return None;
        }
        let mut up_to = 0;
        for t in &self.topics {
            if t.newest != 0 && t.newest <= chat_read && t.unread == 0 {
                continue;
            }
            let newest = (t.newest != 0).then_some(t.newest);
            if topic_read(t.unread, newest, t.read_inbox) != TopicRead::Done {
                return None;
            }
            up_to = up_to.max(t.newest);
        }
        (up_to > 0).then_some(up_to)
    }

    /// Where to read the whole chat up to, which TDLib needs to recount its
    /// row: [`Forum::read_through`], past where the chat is read
    /// (`chat_read_to`). Each place once, so a read TDLib doesn't take
    /// isn't sent again on every change in the forum. Not while a topic has
    /// an unread mention, or that message is yours and its topic or the
    /// chat (`chat_reactions`) has unread reactions: viewing it could read
    /// them, unseen.
    pub fn recount(&mut self, chat_read_to: i64, chat_reactions: i32) -> Option<i64> {
        let up_to = self
            .read_through(chat_read_to)
            .filter(|&up_to| up_to > chat_read_to.max(self.recounted))?;
        // Either count: TDLib raises the topic's first, and an older answer
        // about the topic may have put it back.
        let reactions = |t: &Topic| t.reactions.max(chat_reactions);
        let reacted = |t: &Topic| t.newest == up_to && t.yours && reactions(t) > 0;
        let could_read = |t: &Topic| t.mentions > 0 || reacted(t);
        if self.topics.iter().any(could_read) {
            return None;
        }
        self.recounted = up_to;
        Some(up_to)
    }

    /// The next page to ask for, if one is wanted: the first, or more once
    /// the cursor nears the end. Marks it as asked, as request `request`.
    pub fn page_to_ask(&mut self, request: u32) -> Option<Offset> {
        let next = self.next.filter(|_| self.loading.is_none())?;
        let at = self
            .selected
            .and_then(|id| self.topics.iter().position(|t| t.id == id))
            .unwrap_or(0);
        if !self.end_unsure && !self.topics.is_empty() && at + LOAD_AHEAD < self.topics.len() {
            return None;
        }
        self.loading = Some((request, next));
        Some(next)
    }

    /// A page of topics TDLib sent for request `request`; `None` if it
    /// couldn't, which stops asking for more. Returns the topics to ask
    /// TDLib about: those whose newest message it names was deleted.
    pub fn add_page(&mut self, request: u32, page: Option<&types::ForumTopics>) -> Vec<i32> {
        let Some((_, from)) = self.loading.filter(|&(asked, _)| asked == request) else {
            return Vec::new();
        };
        self.loading = None;
        let Some(page) = page else {
            self.next = None;
            return Vec::new();
        };
        let before = self.topics.len();
        let gone: Vec<i32> = page
            .topics
            .iter()
            .filter(|topic| self.upsert(topic))
            .map(|topic| topic.info.forum_topic_id)
            .collect();
        let next = Offset {
            date: page.next_offset_date,
            message_id: page.next_offset_message_id,
            topic_id: page.next_offset_forum_topic_id,
        };
        self.whole = next == Offset::default();
        // A page that adds nothing new ends it too, so paging that goes in
        // circles can't ask forever.
        let done =
            self.whole || page.topics.is_empty() || self.topics.len() == before || next == from;
        self.next = (!done).then_some(next);
        let total = page.total_count.max(0) as usize;
        self.end_unsure = !done && before < total && self.topics.len() >= total;
        // Not one asked about already, whose answer is asked for again if
        // it may be from before.
        gone.into_iter()
            .filter(|id| !self.asking.contains_key(id))
            .collect()
    }

    /// Puts in a topic as TDLib has it now, new or not, unless what's known
    /// of it is newer: a page or an answer TDLib sent before a message came,
    /// or before it was read, can reach here after, and would count it read
    /// or unread again. Returns whether its newest message is now unknown,
    /// the one named being gone.
    pub fn upsert(&mut self, topic: &types::ForumTopic) -> bool {
        let mut new = Topic::of(topic);
        let gone = self.gone.contains(&new.newest);
        if gone {
            new.newest = 0;
        }
        match self.topics.iter_mut().find(|t| t.id == new.id) {
            Some(old) => {
                // Naming none sent (yours still sending, say), it says
                // nothing of it.
                if new.newest == 0 && !gone {
                    new.newest = old.newest;
                    // Unless that's unknown too, it having been deleted.
                    if topic.last_message.is_none() && old.newest != 0 {
                        (new.from, new.yours) = (old.from, old.yours);
                        new.preview = old.preview.clone();
                    }
                }
                if old.newest > new.newest || old.read_inbox > new.read_inbox {
                    return false;
                }
                // A draft saved from here keeps its text as typed.
                new.draft = Draft::of(topic.draft_message.as_ref(), old.draft.as_ref());
                *old = new;
            }
            None => self.topics.push(new),
        }
        self.sort();
        gone
    }

    /// Topic `id` is one the pane shows, or asked TDLib about.
    pub fn wants(&self, id: i32) -> bool {
        self.asking.contains_key(&id) || self.topics.iter().any(|t| t.id == id)
    }

    /// TDLib answered about topic `id` (`getForumTopic`). A page bringing
    /// it doesn't count, as TDLib may have made the page before what was
    /// asked about. Returns whether to ask again now, as it changed while
    /// the answer was on its way.
    pub fn answered(&mut self, id: i32) -> bool {
        if self.asking.remove(&id) != Some(Asked::Again) {
            return false;
        }
        self.asking.insert(id, Asked::Twice);
        true
    }

    #[cfg(test)]
    pub fn asking(&self, id: i32) -> bool {
        self.asking.contains_key(&id)
    }

    /// Whether to ask TDLib for topic `id` itself (`getForumTopic`): not
    /// while an answer is on its way, though then once more after it.
    pub fn ask(&mut self, id: i32) -> bool {
        if let Some(asked) = self.asking.get_mut(&id) {
            asked.changed();
            return false;
        }
        self.asking.insert(id, Asked::Once);
        true
    }

    /// `updateForumTopicInfo`: a topic was renamed, closed or reopened.
    /// One not loaded is left for its page, or for its first message to
    /// bring: TDLib announces every topic a page brings before the page,
    /// and asking for each would be a request per topic.
    pub fn set_info(&mut self, info: &types::ForumTopicInfo) {
        if let Some(topic) = self.topics.iter_mut().find(|t| t.id == info.forum_topic_id) {
            topic.set_info(info);
        }
    }

    /// `updateForumTopic`: a topic was pinned or unpinned, or read. Returns
    /// the id of a topic to ask TDLib for, when reading went partway and
    /// only TDLib knows how many are left. Not for anything else it
    /// carries, which others change at will (reactions, mentions).
    pub fn set_state(&mut self, update: &types::UpdateForumTopic) -> Option<i32> {
        let topic = self
            .topics
            .iter_mut()
            .find(|t| t.id == update.forum_topic_id)?;
        topic.mentions = update.unread_mention_count;
        topic.reactions = update.unread_reaction_count;
        topic.draft = Draft::of(update.draft_message.as_ref(), topic.draft.as_ref());
        let read_before = topic.read_inbox;
        topic.read_inbox = update.last_read_inbox_message_id;
        let pinned = topic.pinned != update.is_pinned;
        topic.pinned = update.is_pinned;
        let ask = if topic.newest != 0 && topic.read_inbox >= topic.newest {
            topic.unread = 0;
            None
        } else {
            (topic.read_inbox > read_before).then_some(topic.id)
        };
        if pinned {
            self.sort();
        }
        ask
    }

    /// The chat was read from `before` up to `read`, as when it's marked as
    /// read on another device, which TDLib says only of the chat: topics
    /// whose newest message it newly reached have nothing unread. One it had
    /// passed already may still count some, as TDLib said.
    pub fn chat_read(&mut self, before: i64, read: i64) {
        for topic in &mut self.topics {
            if topic.newest > before && topic.newest <= read {
                topic.unread = 0;
            }
        }
    }

    /// The whole forum has no unseen mentions left, so no topic has: TDLib
    /// doesn't say so of each.
    pub fn mentions_seen(&mut self) {
        self.topics.iter_mut().for_each(|t| t.mentions = 0);
    }

    /// As [`Forum::mentions_seen`], for reactions to your messages.
    pub fn reactions_seen(&mut self) {
        self.topics.iter_mut().for_each(|t| t.reactions = 0);
    }

    /// A new message in the forum: its topic moves up, with one more
    /// unread if someone else sent it. Returns the id of a topic to ask
    /// TDLib for, one not loaded yet.
    pub fn add_message(&mut self, message: &Arrived) -> Option<i32> {
        if let Some(asked) = self.asking.get_mut(&message.topic) {
            asked.changed();
        }
        let top = self.topics.iter().map(|t| t.order).max().unwrap_or(0);
        let Some(topic) = self.topics.iter_mut().find(|t| t.id == message.topic) else {
            return Some(message.topic);
        };
        if !message.outgoing && message.id > topic.read_inbox && message.id > topic.newest {
            topic.unread += 1;
        }
        topic.set_last(message);
        topic.order = top.saturating_add(1);
        self.sort();
        None
    }

    /// Topics with their newest message gone ask TDLib how they are now,
    /// their newest unknown until it says. `permanent`: deleted, not just
    /// dropped from TDLib's memory.
    pub fn deleted(&mut self, message_ids: &[i64], permanent: bool) -> Vec<i32> {
        if permanent {
            self.gone.extend(message_ids);
            // An answer on its way may name one as its topic's newest.
            self.asking.values_mut().for_each(Asked::changed);
        }
        let mut ask = Vec::new();
        for topic in &mut self.topics {
            if message_ids.contains(&topic.newest) {
                topic.newest = 0;
                ask.push(topic.id);
            }
        }
        ask
    }

    /// `j`/`k` and the like: moves the cursor `delta` topics, stopping at
    /// either end.
    pub fn move_cursor(&mut self, delta: isize) {
        if self.topics.is_empty() {
            return;
        }
        let last = self.topics.len() - 1;
        // Nothing selected is the first topic.
        let at = self
            .selected
            .and_then(|id| self.topics.iter().position(|t| t.id == id))
            .unwrap_or(0)
            .saturating_add_signed(delta)
            .min(last);
        self.selected = Some(self.topics[at].id);
    }

    /// Adds a topic made up for the demo and tests, after the ones there.
    pub fn add_local(&mut self, mut topic: Topic) {
        topic.order = -(self.topics.len() as i64);
        self.topics.push(topic);
        self.next = None;
    }

    fn sort(&mut self) {
        self.topics
            .sort_by_key(|t| std::cmp::Reverse((t.pinned, t.order, t.id)));
    }
}

#[cfg(test)]
mod tests {
    use tdlib_rs::enums::MessageSender;
    use tdlib_rs::types::{
        ChatNotificationSettings, ForumTopicIcon, ForumTopicInfo, MessageSenderUser,
    };

    use super::*;

    fn info(id: i32, name: &str) -> ForumTopicInfo {
        ForumTopicInfo {
            chat_id: -100,
            forum_topic_id: id,
            name: name.into(),
            icon: ForumTopicIcon {
                color: 0xFF_93_B2,
                custom_emoji_id: 0,
            },
            creation_date: 0,
            creator_id: MessageSender::User(MessageSenderUser { user_id: 2 }),
            is_general: id == GENERAL,
            is_outgoing: false,
            is_closed: false,
            is_hidden: false,
            is_name_implicit: false,
        }
    }

    fn topic(id: i32, name: &str, order: i64, unread: i32) -> types::ForumTopic {
        types::ForumTopic {
            info: info(id, name),
            last_message: None,
            order,
            is_pinned: false,
            unread_count: unread,
            last_read_inbox_message_id: 0,
            last_read_outbox_message_id: 0,
            unread_mention_count: 0,
            unread_reaction_count: 0,
            notification_settings: ChatNotificationSettings::default(),
            draft_message: None,
        }
    }

    fn page(topics: Vec<types::ForumTopic>, next: Offset, total: i32) -> types::ForumTopics {
        types::ForumTopics {
            total_count: total,
            topics,
            next_offset_date: next.date,
            next_offset_message_id: next.message_id,
            next_offset_forum_topic_id: next.topic_id,
        }
    }

    fn message(id: i64, topic: i32, outgoing: bool) -> Arrived {
        Arrived {
            id,
            topic,
            outgoing,
            sent: true,
            sender: Sender::User(2),
            preview: "hello".into(),
        }
    }

    /// `updateForumTopic` for topic `id`, read up to `up_to`.
    fn state(id: i32, up_to: i64, reactions: i32) -> types::UpdateForumTopic {
        types::UpdateForumTopic {
            chat_id: -100,
            forum_topic_id: id,
            is_pinned: false,
            last_read_inbox_message_id: up_to,
            last_read_outbox_message_id: 0,
            unread_mention_count: 0,
            unread_reaction_count: reactions,
            notification_settings: ChatNotificationSettings::default(),
            draft_message: None,
        }
    }

    fn names(forum: &Forum) -> Vec<&str> {
        forum.topics().iter().map(|t| t.name.as_str()).collect()
    }

    #[test]
    fn topics_are_listed_pinned_first_then_by_tdlibs_order() {
        let mut forum = Forum::new(-100);
        assert!(forum.page_to_ask(1).is_some(), "the first page");
        let mut pinned = topic(3, "Rules", 1, 0);
        pinned.is_pinned = true;
        let topics = vec![topic(2, "Help", 50, 0), pinned, topic(1, "General", 90, 0)];
        forum.add_page(1, Some(&page(topics, Offset::default(), 3)));
        assert_eq!(names(&forum), ["Rules", "General", "Help"]);
        assert!(forum.all_loaded());
    }

    #[test]
    fn a_forum_is_read_through_only_once_every_topic_is_known_and_read() {
        let next = Offset {
            date: 5,
            message_id: 6,
            topic_id: 2,
        };
        let mut forum = Forum::new(-100);
        forum.page_to_ask(1);
        forum.add_page(1, Some(&page(vec![topic(1, "t", 2, 0)], next, 2)));
        forum.add_message(&message(30, 1, false));
        forum.set_state(&state(1, 30, 0));
        assert_eq!(
            forum.read_through(0),
            None,
            "a topic not loaded may be unread"
        );

        forum.move_cursor(isize::MAX);
        forum.page_to_ask(2);
        forum.add_page(
            2,
            Some(&page(vec![topic(2, "t", 1, 0)], Offset::default(), 2)),
        );
        assert_eq!(
            forum.read_through(0),
            None,
            "a page's zero unread says nothing without the topic's newest message"
        );
        forum.add_message(&message(20, 2, false));
        assert_eq!(forum.read_through(0), None, "one is unread");
        forum.set_state(&state(2, 20, 0));
        assert_eq!(forum.read_through(0), Some(30));
        // A new message in it: unread until read.
        forum.add_message(&message(40, 2, false));
        assert_eq!(forum.read_through(0), None);
        forum.set_state(&state(2, 40, 0));
        assert_eq!(forum.read_through(0), Some(40));
        // A topic only TDLib can tell about leaves it unknown.
        assert!(forum.ask(1));
        assert_eq!(forum.read_through(0), None);
    }

    #[test]
    fn a_forum_whose_paging_stopped_short_of_the_end_is_never_read_through() {
        let next = Offset {
            date: 5,
            message_id: 6,
            topic_id: 1,
        };
        let after = |second: Option<&types::ForumTopics>| {
            let mut forum = Forum::new(-100);
            forum.page_to_ask(1);
            forum.add_page(1, Some(&page(vec![topic(1, "t", 2, 0)], next, 40)));
            forum.move_cursor(isize::MAX);
            assert!(forum.page_to_ask(2).is_some());
            forum.add_page(2, second);
            assert!(forum.page_to_ask(3).is_none(), "nothing more is asked");
            // Every topic loaded is read up to a newest message it names.
            let ids: Vec<i32> = forum.topics().iter().map(|t| t.id).collect();
            for id in ids {
                let newest = 10 * i64::from(id);
                forum.add_message(&message(newest, id, false));
                forum.set_state(&state(id, newest, 0));
            }
            forum.read_through(0)
        };
        assert_eq!(after(None), None, "a page TDLib couldn't send");
        let nothing_new = page(vec![topic(1, "t", 2, 0)], Offset { date: 9, ..next }, 40);
        assert_eq!(after(Some(&nothing_new)), None, "a page with nothing new");
        let same_place = page(vec![topic(2, "t", 1, 0)], next, 40);
        assert_eq!(after(Some(&same_place)), None, "paging in circles");
        let last = page(vec![topic(2, "t", 1, 0)], Offset::default(), 40);
        assert_eq!(after(Some(&last)), Some(20), "TDLib says it's the last");
        let empty = page(Vec::new(), Offset { date: 9, ..next }, 40);
        assert_eq!(after(Some(&empty)), None, "an empty page naming another");
        let end = page(Vec::new(), Offset::default(), 40);
        assert_eq!(after(Some(&end)), Some(10), "none after the last");
    }

    #[test]
    fn once_there_are_as_many_topics_as_tdlib_counted_the_next_page_is_asked_at_once() {
        let next = |topic_id| Offset {
            date: 5,
            message_id: 6,
            topic_id,
        };
        let topics = |ids: std::ops::Range<i32>| ids.map(|id| topic(id, "t", 0, 0)).collect();
        let mut forum = Forum::new(-100);
        forum.page_to_ask(1);
        // As a real forum's came: 23 topics, counted as 22, naming a next page.
        forum.add_page(1, Some(&page(topics(1..24), next(23), 22)));
        assert!(!forum.whole);
        assert!(forum.page_to_ask(2).is_some(), "the cursor is at the top");
        // More: TDLib's count was off, and paging waits for the cursor again.
        forum.add_page(2, Some(&page(topics(24..50), next(49), 22)));
        assert_eq!(forum.page_to_ask(3), None);
        forum.move_cursor(isize::MAX);
        assert!(forum.page_to_ask(3).is_some());
        // As it ended: an empty page naming no other.
        forum.add_page(3, Some(&page(Vec::new(), Offset::default(), 22)));
        assert!(forum.whole);
        assert!(forum.all_loaded());
    }

    #[test]
    fn only_topics_with_messages_after_where_the_chat_is_read_or_unread_ones_hold_its_row() {
        let mut forum = Forum::new(-100);
        forum.page_to_ask(1);
        let topics = vec![
            topic(1, "Old", 3, 0),
            topic(2, "New", 2, 0),
            topic(3, "Unknown", 1, 0),
        ];
        forum.add_page(1, Some(&page(topics, Offset::default(), 3)));
        forum.add_message(&message(30, 1, false));
        forum.add_message(&message(50, 2, false));
        forum.set_state(&state(2, 50, 0));
        assert_eq!(
            forum.read_through(40),
            None,
            "a topic without a newest message may have one after it"
        );
        forum.add_message(&message(20, 3, true));
        assert_eq!(
            forum.read_through(40),
            None,
            "topic 1 counts one unread before it, which a read of the chat might read"
        );
        // Read on another device, which TDLib says only of the chat.
        forum.chat_read(0, 40);
        // Topic 3 counts none, though nothing says how far it's read.
        assert_eq!(forum.read_through(40), Some(50));
        assert_eq!(
            forum.read_through(0),
            None,
            "from the start, they may be unread"
        );
        forum.add_message(&message(60, 1, false));
        assert_eq!(forum.read_through(40), None, "one after it, unread");
    }

    #[test]
    fn a_forum_is_read_through_up_to_the_newest_message_known() {
        let mut forum = Forum::new(-100);
        forum.page_to_ask(1);
        forum.add_page(
            1,
            Some(&page(vec![topic(2, "Help", 50, 0)], Offset::default(), 1)),
        );
        forum.add_message(&message(50, 2, false));
        // Read past it: up to a message not heard of yet, or one TDLib lacks.
        forum.set_state(&state(2, 60, 0));
        assert_eq!(forum.read_through(0), Some(50));
    }

    #[test]
    fn a_page_or_answer_from_before_what_is_known_of_a_topic_is_left_out() {
        let mut forum = Forum::new(-100);
        forum.page_to_ask(1);
        forum.add_page(
            1,
            Some(&page(vec![topic(2, "Help", 50, 0)], Offset::default(), 1)),
        );
        forum.add_message(&message(50, 2, false));
        forum.set_state(&state(2, 50, 0));
        let later = |name, up_to, unread| types::ForumTopic {
            last_read_inbox_message_id: up_to,
            ..topic(2, name, 50, unread)
        };
        // From before the read: it would count message 50 unread again.
        forum.upsert(&later("Old", 40, 1));
        let help = forum.get(2).unwrap();
        assert_eq!((help.name.as_str(), help.unread), ("Help", 0));
        // Naming no sent newest message (yours still sending, say), one
        // from after is taken all the same.
        forum.upsert(&later("Renamed", 50, 0));
        let help = forum.get(2).unwrap();
        assert_eq!((help.name.as_str(), help.newest()), ("Renamed", 50));
    }

    #[test]
    fn the_chat_is_read_up_to_each_place_once() {
        let mut forum = Forum::new(-100);
        forum.page_to_ask(1);
        forum.add_page(
            1,
            Some(&page(vec![topic(1, "t", 1, 0)], Offset::default(), 1)),
        );
        forum.add_message(&message(30, 1, false));
        forum.set_state(&state(1, 30, 0));
        assert_eq!(forum.recount(30, 0), None, "the chat is read that far");
        assert_eq!(forum.recount(10, 0), Some(30));
        assert_eq!(
            forum.recount(10, 0),
            None,
            "TDLib didn't take it: not again"
        );
        forum.add_message(&message(40, 1, false));
        forum.set_state(&state(1, 40, 0));
        assert_eq!(forum.recount(10, 0), Some(40), "read further");
    }

    #[test]
    fn the_chat_isnt_read_for_its_row_while_a_topic_has_an_unread_mention() {
        let mut forum = Forum::new(-100);
        forum.page_to_ask(1);
        forum.add_page(
            1,
            Some(&page(vec![topic(1, "t", 1, 0)], Offset::default(), 1)),
        );
        forum.add_message(&message(30, 1, false));
        // Read on another device past a message that mentions you, which
        // Telegram reads only when that message is viewed.
        let mentioned = types::UpdateForumTopic {
            unread_mention_count: 1,
            ..state(1, 30, 0)
        };
        forum.set_state(&mentioned);
        assert_eq!(
            forum.recount(10, 0),
            None,
            "viewing it would read the mention"
        );
        forum.set_state(&state(1, 30, 0));
        assert_eq!(forum.recount(10, 0), Some(30));
    }

    #[test]
    fn the_chat_isnt_read_for_its_row_while_a_topic_has_unread_reactions() {
        let mut forum = Forum::new(-100);
        forum.page_to_ask(1);
        forum.add_page(
            1,
            Some(&page(vec![topic(1, "t", 1, 0)], Offset::default(), 1)),
        );
        forum.add_message(&message(30, 1, true));
        // The newest is yours, and may be reacted to: viewing it reads them.
        forum.set_state(&state(1, 30, 1));
        assert_eq!(forum.recount(10, 0), None, "viewing it would read them");
        forum.set_state(&state(1, 30, 0));
        assert_eq!(forum.recount(10, 0), Some(30));
        // Someone else's has none: they're on one of yours further up.
        forum.add_message(&message(40, 1, false));
        forum.set_state(&state(1, 40, 1));
        assert_eq!(forum.recount(10, 0), Some(40));

        // An answer naming no newest message, made before someone reacted,
        // doesn't make yours someone else's, and the chat counts it still.
        forum.add_message(&message(50, 1, true));
        forum.upsert(&types::ForumTopic {
            last_read_inbox_message_id: 50,
            ..topic(1, "t", 1, 0)
        });
        assert_eq!(forum.recount(10, 1), None);
        assert_eq!(forum.recount(10, 0), Some(50));
    }

    #[test]
    fn a_deleted_newest_messages_words_go_once_tdlib_names_none() {
        let mut forum = Forum::new(-100);
        forum.page_to_ask(1);
        let empty = topic(1, "t", 1, 0);
        forum.add_page(1, Some(&page(vec![empty.clone()], Offset::default(), 1)));
        forum.add_message(&message(30, 1, false));
        forum.upsert(&empty);
        assert_eq!(forum.get(1).unwrap().preview, "hello", "still its newest");
        forum.deleted(&[30], true);
        forum.upsert(&empty);
        let topic = forum.get(1).unwrap();
        assert!(topic.preview.is_empty() && topic.from.is_none());
    }

    #[test]
    fn a_topic_whose_newest_message_isnt_known_keeps_its_count_until_tdlib_says() {
        let mut forum = Forum::new(-100);
        forum.page_to_ask(1);
        let help = types::ForumTopic {
            last_read_inbox_message_id: 10,
            ..topic(2, "Help", 50, 4)
        };
        forum.add_page(1, Some(&page(vec![help], Offset::default(), 1)));
        // Someone reacting in it says nothing about what's read.
        assert_eq!(forum.set_state(&state(2, 10, 1)), None);
        assert_eq!(forum.get(2).unwrap().unread, 4);
        // Reading further: only TDLib knows how far that is.
        assert_eq!(forum.set_state(&state(2, 15, 1)), Some(2));
        assert_eq!(forum.get(2).unwrap().unread, 4);
    }

    #[test]
    fn more_topics_load_as_the_cursor_nears_the_end() {
        let mut forum = Forum::new(-100);
        assert!(forum.page_to_ask(1).is_some());
        assert_eq!(forum.page_to_ask(2), None, "one page at a time");
        let topics: Vec<_> = (1..=30)
            .map(|i| topic(i, "t", 100 - i64::from(i), 0))
            .collect();
        let next = Offset {
            date: 5,
            message_id: 6,
            topic_id: 30,
        };
        forum.add_page(1, Some(&page(topics, next, 200)));
        assert_eq!(forum.page_to_ask(2), None, "the cursor is far from the end");
        forum.move_cursor(isize::MAX);
        assert_eq!(forum.page_to_ask(3), Some(next));
        // An answer to an earlier request is dropped, even one for the
        // same page (from an earlier visit to the forum).
        forum.add_page(1, Some(&page(vec![topic(99, "late", 0, 0)], next, 200)));
        assert!(forum.get(99).is_none());
        // A page that brings nothing new ends the paging, whatever its
        // offset says.
        let again: Vec<_> = (1..=5).map(|i| topic(i, "t", 0, 0)).collect();
        let elsewhere = Offset { date: 9, ..next };
        forum.add_page(3, Some(&page(again, elsewhere, 200)));
        assert!(forum.all_loaded());
        assert_eq!(forum.page_to_ask(4), None);
    }

    #[test]
    fn a_new_message_moves_its_topic_up_and_counts_as_unread_unless_yours() {
        let mut forum = Forum::new(-100);
        forum.page_to_ask(1);
        let topics = vec![topic(1, "General", 90, 0), topic(2, "Help", 50, 0)];
        forum.add_page(1, Some(&page(topics, Offset::default(), 2)));

        assert_eq!(forum.add_message(&message(10, 2, false)), None);
        assert_eq!(names(&forum), ["Help", "General"]);
        let help = forum.get(2).unwrap();
        assert_eq!((help.unread, help.preview.as_str()), (1, "hello"));
        assert_eq!(help.from, Some(Sender::User(2)));

        forum.add_message(&message(11, 1, true));
        assert_eq!(names(&forum), ["General", "Help"]);
        let general = forum.get(1).unwrap();
        assert_eq!(general.unread, 0, "your own");
        assert!(general.yours && general.from.is_none());

        assert_eq!(
            forum.add_message(&message(12, 7, false)),
            Some(7),
            "not loaded"
        );
    }

    #[test]
    fn a_topic_that_changes_while_tdlib_is_asked_about_it_is_asked_again() {
        let mut forum = Forum::new(-100);
        forum.page_to_ask(1);
        forum.add_page(
            1,
            Some(&page(vec![topic(2, "Help", 50, 0)], Offset::default(), 1)),
        );
        assert!(forum.ask(2));
        assert!(!forum.answered(2), "nothing changed meanwhile");
        // A message in it while the answer is on its way asks again, and
        // nothing then asks a third time.
        assert!(forum.ask(2));
        forum.add_message(&message(60, 2, false));
        assert!(forum.answered(2));
        forum.add_message(&message(61, 2, false));
        assert!(!forum.ask(2));
        forum.deleted(&[100], true);
        assert!(!forum.answered(2));
        // As does wanting it again meanwhile, as when read partway.
        assert!(forum.ask(2));
        assert!(!forum.ask(2));
        assert!(forum.answered(2));
        assert!(!forum.answered(2));
        // Or a deletion: it may have been its newest message.
        assert!(forum.ask(31));
        forum.deleted(&[101], true);
        assert!(forum.answered(31));
    }

    #[test]
    fn a_read_of_the_chat_clears_only_the_topics_it_newly_reaches() {
        let mut forum = Forum::new(-100);
        forum.page_to_ask(1);
        let topics = vec![topic(1, "Old", 2, 0), topic(2, "New", 1, 0)];
        forum.add_page(1, Some(&page(topics, Offset::default(), 2)));
        forum.add_message(&message(30, 1, false));
        forum.add_message(&message(45, 2, false));
        // The chat was read up to 40 already, though topic 1 counts message 30.
        forum.chat_read(40, 50);
        let unread = |forum: &Forum, id| forum.get(id).unwrap().unread;
        assert_eq!(unread(&forum, 1), 1, "not this read's to clear");
        assert_eq!(unread(&forum, 2), 0);
    }

    #[test]
    fn reading_up_to_the_newest_message_clears_the_count_else_tdlib_is_asked() {
        let mut forum = Forum::new(-100);
        forum.page_to_ask(1);
        forum.add_page(
            1,
            Some(&page(vec![topic(2, "Help", 50, 0)], Offset::default(), 1)),
        );
        forum.add_message(&message(10, 2, false));
        forum.add_message(&message(11, 2, false));
        let read = |up_to, reactions| state(2, up_to, reactions);
        assert_eq!(forum.set_state(&read(10, 0)), Some(2));
        // Someone reacting changes nothing that needs asking.
        assert_eq!(forum.set_state(&read(10, 1)), None);
        assert_eq!(forum.set_state(&read(10, 0)), None);
        assert_eq!(forum.set_state(&read(11, 0)), None);
        assert_eq!(forum.get(2).unwrap().unread, 0);
        // Nor does a topic that isn't loaded.
        let other = types::UpdateForumTopic {
            forum_topic_id: 9,
            ..read(11, 0)
        };
        assert_eq!(forum.set_state(&other), None);
    }

    #[test]
    fn names_are_cleaned_onto_one_line() {
        let mut forum = Forum::new(-100);
        // Not known yet: left for its page or its first message.
        forum.set_info(&info(4, "New"));
        assert!(forum.get(4).is_none());
        forum.upsert(&topic(4, "Bugs\u{202E}\nand more", 1, 0));
        assert!(forum.ask(4));
        assert!(!forum.ask(4), "already asked");
        assert_eq!(forum.get(4).unwrap().name, "Bugs and more");
    }

    #[test]
    fn the_cursor_stays_on_its_topic_as_topics_move() {
        let mut forum = Forum::new(-100);
        forum.add_local(Topic::local(1, "General", 0, 0, ""));
        forum.add_local(Topic::local(2, "Help", 0, 0, ""));
        forum.move_cursor(1);
        assert_eq!(forum.current().map(|t| t.id), Some(2));
        forum.add_message(&message(10, 2, false));
        assert_eq!(names(&forum), ["Help", "General"]);
        assert_eq!(forum.current().map(|t| t.id), Some(2));
        // A topic opened from a link, not loaded yet, isn't stood in for by
        // another.
        forum.selected = Some(7);
        assert!(forum.current().is_none());
        forum.move_cursor(1);
        assert_eq!(forum.current().map(|t| t.id), Some(1));
    }
}

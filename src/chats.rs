//! The chat list, rebuilt from TDLib updates.
//!
//! TDLib gives every chat an `order` per chat list: the main one, the archive
//! and each of your folders. The list shown is the chats with a non-zero
//! order in it, sorted by (order, chat id) descending. On top of that, chats
//! with unread messages come first. A `/` search narrows the list to chats
//! whose title matches.

use std::collections::{HashMap, HashSet};

use tdlib_rs::enums::{
    ChatAction, ChatList, ChatMemberStatus, ChatSource, ChatType, MessageContent, MessageSender,
    NotificationSettingsScope, UserStatus,
};
use tdlib_rs::types::{
    self, AccentColor, Audio, ChatFolderInfo, ChatNotificationSettings, ChatPermissions,
    ChatPhotoInfo, ChatPosition, DraftMessage, FormattedText, Message,
};

use crate::draft::Draft;
use crate::images::Thumbnail;
use crate::lang;
use crate::messages::{Sender, decode_minithumbnail, one_line, without_spoilers};
use crate::rights::{self, Own, What};
use crate::search;
use crate::secret::Secret;
use crate::service::Service;
use crate::text;

/// Muted for good: TDLib takes anything past a year as forever.
pub const MUTE_FOREVER: i32 = i32::MAX;

/// What `m` offers, as Telegram's apps do: seconds, and their words.
pub const MUTE_FOR: [(i32, &str); 4] = [
    (3600, lang::key("For 1 hour")),
    (8 * 3600, lang::key("For 8 hours")),
    (2 * 24 * 3600, lang::key("For 2 days")),
    (MUTE_FOREVER, lang::key("Forever")),
];

/// `m` on a chat that isn't muted: how long to mute it for.
pub struct MuteMenu {
    /// The chat it mutes, whatever the list's cursor is on by then.
    pub chat_id: i64,
    /// Index into [`MUTE_FOR`].
    pub selected: usize,
}

impl MuteMenu {
    /// On "Forever", what one tap on mute does in Telegram's apps, so `m`
    /// and Enter out of habit mute as `m` alone used to.
    pub fn new(chat_id: i64) -> Self {
        Self {
            chat_id,
            selected: MUTE_FOR.len() - 1,
        }
    }

    /// The chat to mute, and for how many seconds.
    pub fn choice(&self) -> (i64, i32) {
        (self.chat_id, MUTE_FOR[self.selected].0)
    }
}

pub struct Chat {
    pub title: String,
    /// Channel posts all come from the channel, so they show no sender name.
    pub is_channel: bool,
    /// A one-on-one chat, where only the other person can be typing.
    pub is_private: bool,
    pub unread: i32,
    /// Unread messages that mention you or answer yours, which `gm` goes
    /// through.
    pub mentions: i32,
    /// Messages of yours with reactions you haven't seen, which `ge` goes
    /// through.
    pub reactions: i32,
    /// Your messages up to this id have been read: by the other person, or
    /// by anyone in a group.
    pub read_outbox: i64,
    /// You read the messages up to this id.
    read_inbox: i64,
    /// One-line summary of the last message, e.g. "You: see you at 5".
    pub preview: String,
    /// What was left written in it, which the list shows instead.
    pub draft: Option<Draft>,
    /// Marked as unread on another device, though nothing in it may be.
    pub marked_unread: bool,
    /// The id of the chat's newest message; 0 if it has none, or it isn't
    /// known.
    pub last_message: i64,
    /// Where the chat is in each list it's in: the main list or the archive,
    /// and any of your folders.
    positions: HashMap<List, Position>,
    pub photo: Option<ChatPhoto>,
    /// Telegram's accent color id, which colors the chat's badge when it has
    /// no photo.
    accent: i32,
    /// Who is typing (or recording, sending a photo, …) right now, in the
    /// order they started, with what they're doing in English, e.g. "typing"
    /// ([`doing_words`] words it in the language set), and in a forum the
    /// topic they're doing it in.
    pub activity: Vec<(Sender, &'static str, Option<i32>)>,
    /// The person or group the chat is with, for its [`Badge`].
    pub peer: Option<Peer>,
    /// How the chat notifies, which `m` changes the mute of.
    pub notifications: ChatNotificationSettings,
    /// TDLib's id for the secret chat this is; see [`Chats::secret`].
    pub secret_id: Option<i32>,
    /// Seconds messages last: once seen in a secret chat, once sent in
    /// others; 0 for as long as anyone keeps them.
    auto_delete: i32,
    /// What a group lets its members do.
    members_may: ChatPermissions,
    /// Who you send as there, if TDLib picked: you, a channel of yours, or
    /// the group itself.
    send_as: Option<Sender>,
}

/// A list of chats: the main one, the archive, or one of your folders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum List {
    #[default]
    Main,
    Archive,
    Folder(i32),
}

impl List {
    pub fn of(list: &ChatList) -> Self {
        match list {
            ChatList::Main => List::Main,
            ChatList::Archive => List::Archive,
            ChatList::Folder(f) => List::Folder(f.chat_folder_id),
        }
    }

    /// The list as TDLib takes it.
    pub fn tdlib(self) -> ChatList {
        match self {
            List::Main => ChatList::Main,
            List::Archive => ChatList::Archive,
            List::Folder(id) => ChatList::Folder(types::ChatListFolder { chat_folder_id: id }),
        }
    }
}

/// Where a chat is in a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Position {
    order: i64,
    /// Pinned to the top of the list.
    pinned: bool,
    /// Put there by the MTProto proxy in use (`chatSourceMtprotoProxy`).
    sponsored: bool,
}

/// A tab over the chat list: a folder, all chats, or the archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tab {
    pub list: List,
    pub name: String,
    /// Unread chats in it that aren't muted, as Telegram counts them.
    pub unread: i32,
}

/// What the tab of the main list is called, as in Telegram.
fn all_chats() -> &'static str {
    lang::t("All")
}
/// And the archive's.
fn archive() -> &'static str {
    lang::t("Archive")
}

impl Chat {
    /// It has unread messages, or was marked as unread by hand.
    pub fn is_unread(&self) -> bool {
        self.unread > 0 || self.marked_unread
    }

    /// TDLib's order of the chat in a list; 0 if it isn't in it.
    fn order(&self, list: List) -> i64 {
        self.positions.get(&list).map_or(0, |p| p.order)
    }

    /// Pinned to the top of a list.
    pub fn pinned(&self, list: List) -> bool {
        self.positions.get(&list).is_some_and(|p| p.pinned)
    }

    fn set_position(&mut self, position: &ChatPosition) {
        let list = List::of(&position.list);
        if position.order == 0 {
            self.positions.remove(&list);
        } else {
            let place = Position {
                order: position.order,
                pinned: position.is_pinned,
                sponsored: matches!(position.source, Some(ChatSource::MtprotoProxy)),
            };
            self.positions.insert(list, place);
        }
    }

    /// Put in a list by the MTProto proxy in use, whose owner promotes it:
    /// not a chat you joined.
    pub fn sponsored(&self) -> bool {
        self.positions.values().any(|p| p.sponsored)
    }

    /// Pins the chat in a list it's in, or unpins it, for tests.
    #[cfg(test)]
    pub fn set_pinned(&mut self, list: List, pinned: bool) {
        if let Some(place) = self.positions.get_mut(&list) {
            place.pinned = pinned;
        }
    }
}

/// Whom a chat is with: a person, or a group or channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Peer {
    User(i64),
    BasicGroup(i64),
    Supergroup(i64),
}

/// What Telegram itself says about an account or group, shown after its
/// name, as Telegram's apps do. A private chat's name and photo are the other
/// person's choice, so without these an account named "Telegram" would look
/// like the one login codes come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Badge {
    Scam,
    Fake,
    /// Verified, or Telegram's own (support and service notifications).
    Official,
}

impl Badge {
    pub fn of(status: Option<&types::VerificationStatus>, official: bool) -> Option<Self> {
        match status {
            Some(s) if s.is_scam => Some(Badge::Scam),
            Some(s) if s.is_fake => Some(Badge::Fake),
            Some(s) if s.is_verified => Some(Badge::Official),
            _ => official.then_some(Badge::Official),
        }
    }

    /// The mark after the name, with its leading space.
    pub fn mark(self) -> &'static str {
        match self {
            Badge::Scam => lang::t(" SCAM"),
            Badge::Fake => lang::t(" FAKE"),
            Badge::Official => " ✓",
        }
    }
}

/// A chat's photo, for its avatar in the list.
#[derive(Clone)]
pub struct ChatPhoto {
    /// The small (160 px) version.
    pub file_id: i32,
    /// Where TDLib already has it on disk, if it does.
    pub path: Option<String>,
    /// The blurry version embedded in the chat, shown until the photo is ready.
    pub thumbnail: Option<Thumbnail>,
}

impl ChatPhoto {
    fn new(info: &ChatPhotoInfo) -> Self {
        let local = &info.small.local;
        Self {
            file_id: info.small.id,
            path: local.is_downloading_completed.then(|| local.path.clone()),
            thumbnail: decode_minithumbnail(info.minithumbnail.as_ref()),
        }
    }
}

/// What Telegram calls your chat with yourself.
fn saved_messages() -> &'static str {
    lang::t("Saved Messages")
}

/// Whom you send as where it isn't you ([`Chats::sends_as`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendsAs {
    Group,
    Chat(i64),
}

#[derive(Default)]
pub struct Chats {
    by_id: HashMap<i64, Chat>,
    sorted: Vec<i64>,
    dirty: bool,
    /// Your own user id. Your chat with yourself has the same id.
    my_id: Option<i64>,
    /// An unread chat that was opened. It stays with the unread chats after
    /// it's read, until another chat is opened, so it doesn't jump away while
    /// you read it.
    held: Option<i64>,
    /// Unread chats are listed before the rest, after the pinned ones.
    /// Off, the list is in Telegram's order, as in its apps.
    unread_first: bool,
    /// Chats you highlighted with `H`. Saved in the settings file.
    highlighted: HashSet<i64>,
    /// Only chats whose title contains this, in any case, are listed.
    filter: String,
    /// Chats in the main list, before the filter.
    total: usize,
    /// Accent color ids past the seven built-in ones, mapped to the built-in
    /// one they look like.
    accent_colors: HashMap<i32, i32>,
    /// The list shown: the main one, the archive or a folder.
    shown: List,
    /// Your folders, by id and name, in your order.
    folders: Vec<(i32, String)>,
    /// Where the main list's tab goes among the folders.
    main_at: usize,
    /// Unread unmuted chats in each list, from `updateUnreadChatCount`.
    unread_in: HashMap<List, i32>,
    /// What Telegram says about the people and groups chats are with.
    badges: HashMap<Peer, Badge>,
    /// The @username of people and groups that have one.
    usernames: HashMap<Peer, String>,
    /// Groups and channels you're not in: public ones opened with `s`.
    left: HashSet<i64>,
    /// Channels you only read, by supergroup id: not their owner, nor an
    /// admin who may post.
    read_only: HashSet<i64>,
    /// Groups where your status changes what you may send: anything as the
    /// owner or an admin, less than other members when restricted.
    own_rights: HashMap<Peer, Own>,
    /// Whether you boosted a supergroup enough that what it lets its
    /// members do doesn't hold you back, once TDLib said.
    boosted: HashMap<i64, bool>,
    /// Groups you're an anonymous admin of: what you send there goes out as
    /// the group.
    anonymous: HashSet<Peer>,
    /// Groups split into topics, by supergroup id.
    forums: HashSet<i64>,
    /// How long chats of each kind are muted for unless they say
    /// otherwise: private chats, groups, channels.
    default_mute: [i32; 3],
    /// When people were last on Telegram, by user id.
    presence: HashMap<i64, Presence>,
    /// User ids of bots, which have no last seen.
    bots: HashSet<i64>,
    /// Why Telegram restricts someone for you, by user id, in its words.
    restrictions: HashMap<i64, String>,
    /// Secret chats, by TDLib's secret chat id.
    secrets: HashMap<i32, Secret>,
}

/// When someone was last on Telegram, as far as their privacy settings
/// tell. Times are unix timestamps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    /// Online, until this time unless Telegram says it again.
    Online(i32),
    Offline(i32),
    Recently,
    LastWeek,
    LastMonth,
    /// They hide it, or haven't been on in a long time.
    LongAgo,
}

impl Presence {
    pub fn of(status: &UserStatus) -> Self {
        match status {
            UserStatus::Online(s) => Presence::Online(s.expires),
            UserStatus::Offline(s) => Presence::Offline(s.was_online),
            UserStatus::Recently(_) => Presence::Recently,
            UserStatus::LastWeek(_) => Presence::LastWeek,
            UserStatus::LastMonth(_) => Presence::LastMonth,
            UserStatus::Empty => Presence::LongAgo,
        }
    }
}

/// What the title of a chat with one person says about them: online, when
/// they were last seen, or that it's a bot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    Bot,
    Person(Presence),
}

impl Chats {
    pub fn insert(&mut self, chat: types::Chat) {
        let is_channel = matches!(&chat.r#type, ChatType::Supergroup(s) if s.is_channel);
        let is_private = matches!(chat.r#type, ChatType::Private(_) | ChatType::Secret(_));
        let peer = match &chat.r#type {
            ChatType::Private(p) => Some(Peer::User(p.user_id)),
            ChatType::Secret(s) => Some(Peer::User(s.user_id)),
            ChatType::Supergroup(s) => Some(Peer::Supergroup(s.supergroup_id)),
            ChatType::BasicGroup(b) => Some(Peer::BasicGroup(b.basic_group_id)),
        };
        let secret_id = match &chat.r#type {
            ChatType::Secret(s) => Some(s.secret_chat_id),
            _ => None,
        };
        let entry = Chat {
            title: text::clean(&chat.title),
            is_channel,
            is_private,
            unread: chat.unread_count,
            mentions: chat.unread_mention_count,
            reactions: chat.unread_reaction_count,
            read_outbox: chat.last_read_outbox_message_id,
            read_inbox: chat.last_read_inbox_message_id,
            preview: chat.last_message.as_ref().map(preview).unwrap_or_default(),
            draft: Draft::of(chat.draft_message.as_ref(), None),
            marked_unread: chat.is_marked_as_unread,
            last_message: chat.last_message.as_ref().map_or(0, |m| m.id),
            positions: HashMap::new(),
            photo: chat.photo.as_ref().map(ChatPhoto::new),
            accent: chat.accent_color_id,
            activity: Vec::new(),
            peer,
            notifications: chat.notification_settings,
            secret_id,
            auto_delete: chat.message_auto_delete_time,
            members_may: chat.permissions,
            send_as: chat.message_sender_id.as_ref().map(Sender::from),
        };
        let entry = self.by_id.entry(chat.id).insert_entry(entry).into_mut();
        for position in &chat.positions {
            entry.set_position(position);
        }
        self.dirty = true;
    }

    pub fn set_position(&mut self, chat_id: i64, position: &ChatPosition) {
        if let Some(chat) = self.by_id.get_mut(&chat_id) {
            chat.set_position(position);
            self.dirty = true;
        }
    }

    pub fn set_last_message(
        &mut self,
        chat_id: i64,
        message: Option<&Message>,
        positions: &[ChatPosition],
    ) {
        if let Some(chat) = self.by_id.get_mut(&chat_id) {
            chat.preview = message.map(preview).unwrap_or_default();
            chat.last_message = message.map_or(0, |m| m.id);
            for position in positions {
                chat.set_position(position);
                self.dirty = true;
            }
        }
    }

    /// Telegram's draft of a chat, from `updateChatDraftMessage`, which
    /// may move the chat. One saved from here keeps its text as typed.
    pub fn set_draft(
        &mut self,
        chat_id: i64,
        draft: Option<&DraftMessage>,
        positions: &[ChatPosition],
    ) {
        if let Some(chat) = self.by_id.get_mut(&chat_id) {
            chat.draft = Draft::of(draft, chat.draft.as_ref());
            for position in positions {
                chat.set_position(position);
                self.dirty = true;
            }
        }
    }

    /// Keeps what's left written in a chat as its draft at once, rather
    /// than when TDLib says it's saved.
    pub fn keep_draft(&mut self, chat_id: i64, draft: Option<Draft>) {
        if let Some(chat) = self.by_id.get_mut(&chat_id) {
            chat.draft = draft;
        }
    }

    pub fn draft(&self, chat_id: i64) -> Option<&Draft> {
        self.by_id.get(&chat_id)?.draft.as_ref()
    }

    /// Marked as unread (`updateChatIsMarkedAsUnread`), which lists it with
    /// the unread chats.
    pub fn set_marked_unread(&mut self, chat_id: i64, marked: bool) {
        if let Some(chat) = self.by_id.get_mut(&chat_id) {
            chat.marked_unread = marked;
            self.dirty = true;
        }
    }

    /// Someone started or stopped typing (or recording, …), in a forum's
    /// `topic` or the whole chat. TDLib sends the stop itself when the
    /// message arrives, or when the action isn't repeated within about 5
    /// seconds.
    pub fn set_action(
        &mut self,
        chat_id: i64,
        topic: Option<i32>,
        sender: &MessageSender,
        action: &ChatAction,
    ) {
        let Some(chat) = self.by_id.get_mut(&chat_id) else {
            return;
        };
        let sender = Sender::from(sender);
        let at = chat.activity.iter().position(|(s, _, _)| *s == sender);
        match (at, activity(action)) {
            (Some(i), Some(doing)) => chat.activity[i] = (sender, doing, topic),
            (Some(i), None) => {
                chat.activity.remove(i);
            }
            (None, Some(doing)) => chat.activity.push((sender, doing, topic)),
            (None, None) => {}
        }
    }

    pub fn set_title(&mut self, chat_id: i64, title: String) {
        if let Some(chat) = self.by_id.get_mut(&chat_id) {
            chat.title = text::clean(&title);
            // It may match the filter now, or no longer.
            self.dirty = true;
        }
    }

    pub fn set_unread(&mut self, chat_id: i64, unread: i32) {
        if let Some(chat) = self.by_id.get_mut(&chat_id) {
            chat.unread = unread;
            self.dirty = true;
        }
    }

    /// How many unread messages mention you, from
    /// `updateChatUnreadMentionCount` and `updateMessageMentionRead`.
    pub fn set_mentions(&mut self, chat_id: i64, count: i32) {
        if let Some(chat) = self.by_id.get_mut(&chat_id) {
            chat.mentions = count;
        }
    }

    /// How many messages of yours have reactions you haven't seen, from
    /// `updateChatUnreadReactionCount` and `updateMessageUnreadReactions`.
    pub fn set_reactions(&mut self, chat_id: i64, count: i32) {
        if let Some(chat) = self.by_id.get_mut(&chat_id) {
            chat.reactions = count;
        }
    }

    pub fn set_read_inbox(&mut self, chat_id: i64, message_id: i64) {
        if let Some(chat) = self.by_id.get_mut(&chat_id) {
            chat.read_inbox = message_id;
        }
    }

    /// The id of a chat's newest message; 0 if it has none, or it isn't
    /// known.
    pub fn last_message(&self, chat_id: i64) -> i64 {
        self.by_id.get(&chat_id).map_or(0, |c| c.last_message)
    }

    /// The last message you read in a chat.
    pub fn read_inbox(&self, chat_id: i64) -> i64 {
        self.by_id.get(&chat_id).map_or(0, |c| c.read_inbox)
    }

    pub fn set_read_outbox(&mut self, chat_id: i64, message_id: i64) {
        if let Some(chat) = self.by_id.get_mut(&chat_id) {
            chat.read_outbox = message_id;
        }
    }

    pub fn set_photo(&mut self, chat_id: i64, photo: Option<&ChatPhotoInfo>) {
        if let Some(chat) = self.by_id.get_mut(&chat_id) {
            chat.photo = photo.map(ChatPhoto::new);
        }
    }

    pub fn set_accent(&mut self, chat_id: i64, accent_color_id: i32) {
        if let Some(chat) = self.by_id.get_mut(&chat_id) {
            chat.accent = accent_color_id;
        }
    }

    /// Takes TDLib's list of the accent colors past the built-in ones.
    pub fn set_accent_colors(&mut self, colors: &[AccentColor]) {
        self.accent_colors = colors
            .iter()
            .map(|c| (c.id, c.built_in_accent_color_id))
            .collect();
    }

    /// Which of Telegram's seven colors (red, orange, violet, green, cyan,
    /// blue, pink) the chat's badge has.
    pub fn accent(&self, chat_id: i64) -> usize {
        let id = self.by_id.get(&chat_id).map_or(0, |c| c.accent);
        let built_in = match id {
            0..7 => id,
            _ => self.accent_colors.get(&id).copied().unwrap_or(id),
        };
        built_in.rem_euclid(7) as usize
    }

    /// Whether unread chats are listed first (`Settings.unread_first`).
    pub fn set_unread_first(&mut self, on: bool) {
        if self.unread_first != on {
            self.unread_first = on;
            self.dirty = true;
        }
    }

    /// Call when a chat is opened, before it's marked as read.
    pub fn opened(&mut self, chat_id: i64) {
        self.held = Some(chat_id).filter(|id| self.by_id.get(id).is_some_and(Chat::is_unread));
        self.dirty = true;
    }

    /// Re-sorts after updates. Call once per batch, before reading `ids`.
    pub fn refresh(&mut self) {
        if !self.dirty {
            return;
        }
        let list = self.shown;
        self.sorted = self
            .by_id
            .iter()
            .filter(|(_, chat)| chat.order(list) != 0)
            .map(|(&id, _)| id)
            .collect();
        self.total = self.sorted.len();
        if !self.filter.is_empty() {
            let mut sorted = std::mem::take(&mut self.sorted);
            sorted.retain(|&id| {
                let title = self.title(id).unwrap_or_default();
                !search::find(title, &self.filter).is_empty()
            });
            self.sorted = sorted;
        }
        let mut sorted = std::mem::take(&mut self.sorted);
        sorted.sort_unstable_by_key(|&id| {
            let unread = self.by_id[&id].is_unread();
            std::cmp::Reverse(self.rank(id, unread))
        });
        self.sorted = sorted;
        self.dirty = false;
    }

    /// A chat's place in the list shown, highest first: pinned chats stay on
    /// top, as you put them; unread ones come next if they come first.
    fn rank(&self, id: i64, unread: bool) -> (bool, bool, i64, i64) {
        let chat = &self.by_id[&id];
        let unread = self.unread_first && (unread || self.held == Some(id));
        (chat.pinned(self.shown), unread, chat.order(self.shown), id)
    }

    /// Once a chat in the list is read, the one listed after it takes its
    /// row.
    pub fn drops_once_read(&self, chat_id: i64) -> bool {
        let mut from = self.sorted.iter().skip_while(|&&id| id != chat_id);
        let (Some(&chat), Some(&next)) = (from.next(), from.next()) else {
            return false;
        };
        self.rank(next, self.by_id[&next].is_unread()) > self.rank(chat, false)
    }

    /// Lists only chats whose title contains `query`; empty lists them all.
    pub fn set_filter(&mut self, query: &str) {
        if self.filter != query {
            self.filter = query.to_string();
            self.dirty = true;
        }
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// How many chats are in the list shown, filtered out or not.
    pub fn total(&self) -> usize {
        self.total
    }

    /// The list shown: the main one, the archive or a folder.
    pub fn shown(&self) -> List {
        self.shown
    }

    /// Shows another list. The `/` filter stays.
    pub fn show(&mut self, list: List) {
        if self.shown != list {
            self.shown = list;
            self.dirty = true;
        }
    }

    /// The chat is pinned to the top of the list shown.
    pub fn pinned(&self, chat_id: i64) -> bool {
        self.by_id
            .get(&chat_id)
            .is_some_and(|c| c.pinned(self.shown))
    }

    /// Your folders, from `updateChatFolders`, and where the main list goes
    /// among them. A folder that's gone can't stay shown.
    pub fn set_folders(&mut self, folders: &[ChatFolderInfo], main_at: i32) {
        self.folders = folders
            .iter()
            .map(|f| (f.id, text::flat(&f.name.text.text)))
            .collect();
        self.main_at = usize::try_from(main_at).unwrap_or(0);
        if !self.tabs().iter().any(|t| t.list == self.shown) {
            self.show(List::Main);
        }
    }

    /// Unread unmuted chats in a list, for its tab.
    pub fn set_unread_in(&mut self, list: List, count: i32) {
        self.unread_in.insert(list, count);
    }

    /// The tabs over the list, in Telegram's order: your folders with all
    /// chats among them where you put it, then the archive once it has
    /// chats. With neither folders nor an archive there are none.
    pub fn tabs(&self) -> Vec<Tab> {
        let tab = |list, name: &str| Tab {
            list,
            name: name.to_string(),
            unread: self.unread_in.get(&list).copied().unwrap_or(0),
        };
        let mut tabs: Vec<Tab> = self
            .folders
            .iter()
            .map(|(id, name)| tab(List::Folder(*id), name))
            .collect();
        tabs.insert(self.main_at.min(tabs.len()), tab(List::Main, all_chats()));
        let archived = self
            .by_id
            .values()
            .any(|c| c.positions.contains_key(&List::Archive));
        if archived || self.shown == List::Archive {
            tabs.push(tab(List::Archive, archive()));
        }
        if tabs.len() == 1 { Vec::new() } else { tabs }
    }

    /// The list `step` tabs away from the one shown, round the end.
    pub fn next_list(&self, step: isize) -> List {
        let tabs = self.tabs();
        let Some(at) = tabs.iter().position(|t| t.list == self.shown) else {
            return List::Main;
        };
        let at = (at as isize + step).rem_euclid(tabs.len() as isize);
        tabs[at as usize].list
    }

    /// The chat is in a list.
    pub fn in_list(&self, chat_id: i64, list: List) -> bool {
        self.by_id.get(&chat_id).is_some_and(|c| c.order(list) != 0)
    }

    pub fn set_my_id(&mut self, id: i64) {
        self.my_id = Some(id);
    }

    /// Your own user id, once TDLib said.
    pub fn my_id(&self) -> Option<i64> {
        self.my_id
    }

    /// True for the chat with yourself, which Telegram shows as Saved Messages.
    pub fn is_saved(&self, chat_id: i64) -> bool {
        self.my_id == Some(chat_id)
    }

    pub fn is_highlighted(&self, chat_id: i64) -> bool {
        self.highlighted.contains(&chat_id)
    }

    /// Highlights the chat, or removes its highlight. Returns all highlighted
    /// chats, sorted, for saving.
    pub fn toggle_highlight(&mut self, chat_id: i64) -> Vec<i64> {
        if !self.highlighted.remove(&chat_id) {
            self.highlighted.insert(chat_id);
        }
        let mut ids: Vec<i64> = self.highlighted.iter().copied().collect();
        ids.sort_unstable();
        ids
    }

    pub fn set_highlighted(&mut self, chat_ids: &[i64]) {
        self.highlighted = chat_ids.iter().copied().collect();
    }

    /// The title to show: "Saved Messages" for your own chat, else the chat's title.
    /// Telegram's word on someone a chat is with, from `updateUser` or
    /// `updateSupergroup`.
    pub fn set_badge(&mut self, peer: Peer, badge: Option<Badge>) {
        match badge {
            Some(badge) => self.badges.insert(peer, badge),
            None => self.badges.remove(&peer),
        };
    }

    /// The badge after a chat's title, if Telegram gave one.
    pub fn badge(&self, chat_id: i64) -> Option<Badge> {
        let peer = self.by_id.get(&chat_id)?.peer?;
        self.badges.get(&peer).copied()
    }

    /// A person's or group's first active username, from `updateUser` or
    /// `updateSupergroup`.
    pub fn set_username(&mut self, peer: Peer, usernames: Option<&types::Usernames>) {
        let first = usernames.and_then(|u| u.active_usernames.first());
        match first {
            Some(name) => self.usernames.insert(peer, text::clean(name)),
            None => self.usernames.remove(&peer),
        };
    }

    /// Telegram's word on a person, whether or not you have a chat with
    /// them.
    pub fn user_badge(&self, user_id: i64) -> Option<Badge> {
        self.badges.get(&Peer::User(user_id)).copied()
    }

    /// The @username of a chat, without the @.
    pub fn username(&self, chat_id: i64) -> Option<&str> {
        let peer = self.by_id.get(&chat_id)?.peer?;
        self.usernames.get(&peer).map(String::as_str)
    }

    /// The person with this @username (without the @), ignoring case, if
    /// TDLib told about them. `None` if two people had it (one gave it up,
    /// and TDLib hasn't said so yet), so TDLib is asked who has it now.
    pub fn user_by_username(&self, username: &str) -> Option<i64> {
        let mut found = self.usernames.iter().filter_map(|(peer, name)| match peer {
            Peer::User(id) if name.eq_ignore_ascii_case(username) => Some(*id),
            _ => None,
        });
        let first = found.next()?;
        found.next().is_none().then_some(first)
    }

    /// The @username of a person, without the @, whether or not you have a
    /// chat with them.
    pub fn user_username(&self, user_id: i64) -> Option<&str> {
        self.usernames.get(&Peer::User(user_id)).map(String::as_str)
    }

    pub fn set_notifications(&mut self, chat_id: i64, settings: ChatNotificationSettings) {
        if let Some(chat) = self.by_id.get_mut(&chat_id) {
            chat.notifications = settings;
        }
    }

    /// How long chats of a kind are muted for by default, from
    /// `updateScopeNotificationSettings`.
    pub fn set_default_mute(&mut self, scope: &NotificationSettingsScope, mute_for: i32) {
        self.default_mute[scope_index(scope)] = mute_for;
    }

    /// The chat's notifications are off, by its own setting or the default
    /// for its kind.
    pub fn muted(&self, chat_id: i64) -> bool {
        let Some(chat) = self.by_id.get(&chat_id) else {
            return false;
        };
        let mute_for = if chat.notifications.use_default_mute_for {
            let scope = match () {
                _ if chat.is_private => NotificationSettingsScope::PrivateChats,
                _ if chat.is_channel => NotificationSettingsScope::ChannelChats,
                _ => NotificationSettingsScope::GroupChats,
            };
            self.default_mute[scope_index(&scope)]
        } else {
            chat.notifications.mute_for
        };
        mute_for > 0
    }

    /// The chat's notification settings with it muted for `mute_for`
    /// seconds (0 unmutes it, [`MUTE_FOREVER`] mutes it for good),
    /// everything else as it was.
    pub fn with_mute(&self, chat_id: i64, mute_for: i32) -> Option<ChatNotificationSettings> {
        let chat = self.by_id.get(&chat_id)?;
        Some(ChatNotificationSettings {
            use_default_mute_for: false,
            mute_for,
            ..chat.notifications.clone()
        })
    }

    /// When someone was last on Telegram, from `updateUser` and
    /// `updateUserStatus`.
    pub fn set_presence(&mut self, user_id: i64, presence: Presence) {
        self.presence.insert(user_id, presence);
    }

    pub fn set_bot(&mut self, user_id: i64, bot: bool) {
        if bot {
            self.bots.insert(user_id);
        } else {
            self.bots.remove(&user_id);
        }
    }

    pub fn is_bot(&self, user_id: i64) -> bool {
        self.bots.contains(&user_id)
    }

    /// Telegram's restriction on someone, from `updateUser`. One without a
    /// reason only covers their media, as 18+.
    pub fn set_restriction(&mut self, user_id: i64, info: Option<&types::RestrictionInfo>) {
        match info.filter(|i| !i.restriction_reason.is_empty()) {
            Some(info) => self
                .restrictions
                .insert(user_id, one_line(&info.restriction_reason)),
            None => self.restrictions.remove(&user_id),
        };
    }

    /// Why Telegram restricts someone for you, if it does.
    pub fn restriction(&self, user_id: i64) -> Option<&str> {
        self.restrictions.get(&user_id).map(String::as_str)
    }

    /// What to say about anyone, as for a chat with them: that they're a
    /// bot, or when they were last on Telegram, if TDLib told.
    pub fn user_seen(&self, user_id: i64) -> Option<Seen> {
        if self.bots.contains(&user_id) {
            return Some(Seen::Bot);
        }
        self.presence.get(&user_id).copied().map(Seen::Person)
    }

    /// What to say about the person a one-on-one chat is with; `None` for
    /// groups, channels and Saved Messages.
    pub fn seen(&self, chat_id: i64) -> Option<Seen> {
        if self.is_saved(chat_id) {
            return None;
        }
        let Some(Peer::User(user_id)) = self.by_id.get(&chat_id)?.peer else {
            return None;
        };
        self.user_seen(user_id)
    }

    /// Whether you're in a group or channel, from `updateSupergroup`.
    pub fn set_member(&mut self, supergroup_id: i64, member: bool) {
        if member {
            self.left.remove(&supergroup_id);
        } else {
            self.left.insert(supergroup_id);
        }
    }

    /// Whether a channel is one you only read, from `updateSupergroup`.
    pub fn set_read_only(&mut self, supergroup_id: i64, read_only: bool) {
        if read_only {
            self.read_only.insert(supergroup_id);
        } else {
            self.read_only.remove(&supergroup_id);
        }
    }

    /// What a group lets its members do, from `updateChatPermissions`.
    pub fn set_permissions(&mut self, chat_id: i64, permissions: &ChatPermissions) {
        if let Some(chat) = self.by_id.get_mut(&chat_id) {
            chat.members_may = permissions.clone();
        }
    }

    /// Your boosts of a supergroup and how many lift its members' limits, 0
    /// for never, from its full info.
    pub fn set_boosts(&mut self, supergroup_id: i64, mine: i32, needed: i32) {
        self.boosted
            .insert(supergroup_id, needed > 0 && mine >= needed);
    }

    /// Whether [`Chats::set_boosts`] was told of the supergroup.
    pub fn boosts_known(&self, supergroup_id: i64) -> bool {
        self.boosted.contains_key(&supergroup_id)
    }

    /// Who what you send in chat `chat_id` goes out as: TDLib's pick, from
    /// `updateChatMessageSender`. `None` where it's for TDLib to decide.
    pub fn set_send_as(&mut self, chat_id: i64, sender: Option<Sender>) {
        if let Some(chat) = self.by_id.get_mut(&chat_id) {
            chat.send_as = sender;
        }
    }

    /// Whom what you send in chat `chat_id` goes out as, when it isn't you:
    /// the group, as one of its anonymous admins or picked to send as, or
    /// a channel of yours you picked in another app.
    pub fn sends_as(&self, chat_id: i64) -> Option<SendsAs> {
        let chat = self.by_id.get(&chat_id)?;
        match chat.send_as {
            Some(Sender::Chat(id)) if id == chat_id => Some(SendsAs::Group),
            Some(Sender::Chat(id)) => Some(SendsAs::Chat(id)),
            Some(Sender::User(_)) => None,
            None => (chat.peer)
                .is_some_and(|group| self.anonymous.contains(&group))
                .then_some(SendsAs::Group),
        }
    }

    /// Your status in a group, from `updateSupergroup` or `updateBasicGroup`.
    pub fn set_status(&mut self, group: Peer, status: &ChatMemberStatus) {
        let rights = match status {
            ChatMemberStatus::Creator(_) | ChatMemberStatus::Administrator(_) => {
                Some(Own::Anything)
            }
            ChatMemberStatus::Restricted(r) => Some(Own::Only {
                permissions: r.permissions.clone(),
                until: r.restricted_until_date,
            }),
            ChatMemberStatus::Banned(b) => Some(Own::Only {
                permissions: ChatPermissions::default(),
                until: b.banned_until_date,
            }),
            _ => None,
        };
        match rights {
            Some(rights) => self.own_rights.insert(group, rights),
            None => self.own_rights.remove(&group),
        };
        let anonymous = match status {
            ChatMemberStatus::Creator(c) => c.is_anonymous,
            ChatMemberStatus::Administrator(a) => a.rights.is_anonymous,
            _ => false,
        };
        match anonymous {
            true => self.anonymous.insert(group),
            false => self.anonymous.remove(&group),
        };
    }

    /// Why you can send none of `kinds` in the chat, or `None` if you can:
    /// a channel you only read, or a group whose admins keep them from its
    /// members or from you.
    pub fn cant_send(&self, chat_id: i64, kinds: &[What]) -> Option<String> {
        // Until your boosts are known, Telegram decides, as TDLib lets it.
        self.barred(chat_id, kinds, false)
    }

    /// Whether a sticker or a die is sure to be taken in the chat. Until
    /// your boosts of a group are known, what its members may send decides.
    pub fn takes_extras(&self, chat_id: i64) -> bool {
        self.barred(chat_id, &[What::Extra], true).is_none()
    }

    /// `unknown`: whether its members' limits hold you back in a supergroup
    /// whose boosts aren't known.
    fn barred(&self, chat_id: i64, kinds: &[What], unknown: bool) -> Option<String> {
        if self.read_only(chat_id) {
            return Some(lang::t("Only the channel's admins post in it").into());
        }
        let chat = self.by_id.get(&chat_id).filter(|c| !c.is_channel)?;
        let group =
            (chat.peer).filter(|peer| matches!(peer, Peer::BasicGroup(_) | Peer::Supergroup(_)))?;
        let held_back = match group {
            Peer::Supergroup(id) => self.boosted.get(&id).map_or(unknown, |boosted| !boosted),
            _ => true,
        };
        let members = held_back.then_some(&chat.members_may);
        let now = chrono::Utc::now().timestamp();
        rights::barred(members, self.own_rights.get(&group), kinds, now)
    }

    /// Telegram makes links to messages only in supergroups and channels.
    pub fn has_message_links(&self, chat_id: i64) -> bool {
        let peer = self.by_id.get(&chat_id).and_then(|c| c.peer);
        matches!(peer, Some(Peer::Supergroup(_)))
    }

    /// The chat is a channel you only read; posting is refused.
    pub fn read_only(&self, chat_id: i64) -> bool {
        match self.by_id.get(&chat_id).and_then(|c| c.peer) {
            Some(Peer::Supergroup(id)) => self.read_only.contains(&id),
            _ => false,
        }
    }

    /// Whether a group is split into topics, from `updateSupergroup`.
    pub fn set_forum(&mut self, supergroup_id: i64, forum: bool) {
        if forum {
            self.forums.insert(supergroup_id);
        } else {
            self.forums.remove(&supergroup_id);
        }
    }

    /// The chat is a forum: a group whose messages are in topics, which
    /// open one at a time.
    pub fn is_forum(&self, chat_id: i64) -> bool {
        match self.by_id.get(&chat_id).and_then(|c| c.peer) {
            Some(Peer::Supergroup(id)) => self.forums.contains(&id),
            _ => false,
        }
    }

    /// You're in the chat: always for private chats and basic groups, which
    /// can't be read from outside.
    pub fn joined(&self, chat_id: i64) -> bool {
        match self.by_id.get(&chat_id).and_then(|c| c.peer) {
            Some(Peer::Supergroup(id)) => !self.left.contains(&id),
            _ => true,
        }
    }

    /// A secret chat's state, from `updateSecretChat`, which TDLib sends
    /// before the chat itself.
    pub fn set_secret(&mut self, secret_id: i32, secret: Secret) {
        self.secrets.insert(secret_id, secret);
    }

    /// The secret chat this is, once TDLib said how it is.
    pub fn secret(&self, chat_id: i64) -> Option<&Secret> {
        let id = self.by_id.get(&chat_id)?.secret_id?;
        self.secrets.get(&id)
    }

    /// Any secret chats are known, which logging out loses.
    pub fn has_secret_chats(&self) -> bool {
        !self.secrets.is_empty()
    }

    /// The chat is a secret chat, kept on this computer only.
    pub fn is_secret(&self, chat_id: i64) -> bool {
        self.by_id
            .get(&chat_id)
            .is_some_and(|c| c.secret_id.is_some())
    }

    /// How long messages last, from `updateChatMessageAutoDeleteTime`.
    pub fn set_auto_delete(&mut self, chat_id: i64, seconds: i32) {
        if let Some(chat) = self.by_id.get_mut(&chat_id) {
            chat.auto_delete = seconds;
        }
    }

    /// Seconds new messages in the chat last; 0 if they stay.
    pub fn auto_delete(&self, chat_id: i64) -> i32 {
        self.by_id.get(&chat_id).map_or(0, |c| c.auto_delete)
    }

    /// The person a chat with one person is with, secret or not: not
    /// yourself, in Saved Messages.
    pub fn person(&self, chat_id: i64) -> Option<i64> {
        match self.by_id.get(&chat_id)?.peer? {
            Peer::User(id) if !self.is_saved(chat_id) => Some(id),
            _ => None,
        }
    }

    /// The chat is in the main list, not e.g. a public channel found with
    /// `s`, or one the proxy put there.
    pub fn listed(&self, chat_id: i64) -> bool {
        self.in_list(chat_id, List::Main) && !self.sponsored(chat_id)
    }

    /// The MTProto proxy in use put the chat in the list, to promote it.
    pub fn sponsored(&self, chat_id: i64) -> bool {
        self.by_id.get(&chat_id).is_some_and(Chat::sponsored)
    }

    /// Chats in the main list whose name or username contains `query`, in
    /// Telegram's order (pinned, then by the last message), for the chat
    /// picker. Unread chats don't go first, unlike in the list, and one the
    /// proxy put there isn't one of yours. An empty query matches them all.
    pub fn matching(&self, query: &str) -> Vec<i64> {
        let query = query.trim();
        let username = query.strip_prefix('@').unwrap_or(query);
        let mut ids: Vec<i64> = self
            .by_id
            .iter()
            .filter(|(_, chat)| chat.order(List::Main) != 0 && !chat.sponsored())
            .map(|(&id, _)| id)
            .filter(|&id| {
                username.is_empty()
                    || !search::find(self.title(id).unwrap_or_default(), query).is_empty()
                    || self
                        .username(id)
                        .is_some_and(|name| !search::find(name, username).is_empty())
            })
            .collect();
        ids.sort_unstable_by_key(|&id| std::cmp::Reverse((self.by_id[&id].order(List::Main), id)));
        ids
    }

    pub fn title(&self, chat_id: i64) -> Option<&str> {
        if self.is_saved(chat_id) {
            return Some(saved_messages());
        }
        self.by_id.get(&chat_id).map(|c| c.title.as_str())
    }

    /// Chat ids in display order.
    pub fn ids(&self) -> &[i64] {
        &self.sorted
    }

    pub fn get(&self, chat_id: i64) -> Option<&Chat> {
        self.by_id.get(&chat_id)
    }
}

impl Chats {
    /// Adds a chat that didn't come from TDLib, below the others, for
    /// `--demo` and tests: TDLib's `Chat` is too big to build by hand.
    pub fn add_local(&mut self, id: i64, title: &str, photo: Option<ChatPhoto>) -> &mut Chat {
        let order = 1000 - self.by_id.len() as i64;
        self.dirty = true;
        let mut chat = Chat::local(title, &[(List::Main, order)]);
        chat.photo = photo;
        self.by_id.entry(id).insert_entry(chat).into_mut()
    }

    /// Puts a chat added with [`Chats::add_local`] in another list too,
    /// where it keeps its place.
    pub fn add_local_to(&mut self, list: List, chat_id: i64) {
        if let Some(chat) = self.by_id.get_mut(&chat_id) {
            let order = chat.order(List::Main);
            chat.positions.insert(
                list,
                Position {
                    order,
                    pinned: false,
                    sponsored: false,
                },
            );
            self.dirty = true;
        }
    }
}

impl Chat {
    /// A chat with nothing in it yet, in these lists at these orders.
    fn local(title: &str, lists: &[(List, i64)]) -> Self {
        let positions = lists
            .iter()
            .map(|&(list, order)| {
                let place = Position {
                    order,
                    pinned: false,
                    sponsored: false,
                };
                (list, place)
            })
            .collect();
        Chat {
            title: title.into(),
            is_channel: false,
            is_private: false,
            unread: 0,
            mentions: 0,
            reactions: 0,
            read_outbox: 0,
            read_inbox: 0,
            preview: String::new(),
            draft: None,
            marked_unread: false,
            last_message: 0,
            positions,
            photo: None,
            accent: 0,
            activity: Vec::new(),
            peer: None,
            notifications: ChatNotificationSettings::default(),
            secret_id: None,
            auto_delete: 0,
            members_may: ChatPermissions {
                can_send_basic_messages: true,
                can_send_audios: true,
                can_send_documents: true,
                can_send_photos: true,
                can_send_videos: true,
                can_send_video_notes: true,
                can_send_voice_notes: true,
                can_send_polls: true,
                can_send_other_messages: true,
                can_add_link_previews: true,
                ..Default::default()
            },
            send_as: None,
        }
    }
}

fn scope_index(scope: &NotificationSettingsScope) -> usize {
    match scope {
        NotificationSettingsScope::PrivateChats => 0,
        NotificationSettingsScope::GroupChats => 1,
        NotificationSettingsScope::ChannelChats => 2,
    }
}

/// What a chat action shows as, in Telegram's words: "Alice is
/// *typing*". `None` to stop showing one. Watching an emoji's animation shows
/// nothing, as in Telegram, which plays it instead. In English here;
/// [`doing_words`] words it in the language set.
fn activity(action: &ChatAction) -> Option<&'static str> {
    Some(match action {
        ChatAction::Typing => lang::key("typing"),
        ChatAction::RecordingVideo => lang::key("recording a video"),
        ChatAction::UploadingVideo(_) => lang::key("sending a video"),
        ChatAction::RecordingVoiceNote => lang::key("recording a voice message"),
        ChatAction::UploadingVoiceNote(_) => lang::key("sending a voice message"),
        ChatAction::UploadingPhoto(_) => lang::key("sending a photo"),
        ChatAction::UploadingDocument(_) => lang::key("sending a file"),
        ChatAction::ChoosingSticker => lang::key("choosing a sticker"),
        ChatAction::ChoosingLocation => lang::key("choosing a location"),
        ChatAction::ChoosingContact => lang::key("choosing a contact"),
        ChatAction::StartPlayingGame => lang::key("playing a game"),
        ChatAction::RecordingVideoNote => lang::key("recording a video message"),
        ChatAction::UploadingVideoNote(_) => lang::key("sending a video message"),
        ChatAction::WatchingAnimations(_) | ChatAction::Cancel => return None,
    })
}

/// `doing`, a chat action's English words from [`activity`], in the language
/// set: for one person, or for `several`, whose verb differs in Russian
/// ("печатает", "печатают"). English's "is"/"are" go around it.
pub fn doing_words(doing: &'static str, several: bool) -> &'static str {
    if !several {
        return lang::t(doing);
    }
    match doing {
        "typing" => lang::tc("several", "typing"),
        "recording a video" => lang::tc("several", "recording a video"),
        "sending a video" => lang::tc("several", "sending a video"),
        "recording a voice message" => lang::tc("several", "recording a voice message"),
        "sending a voice message" => lang::tc("several", "sending a voice message"),
        "sending a photo" => lang::tc("several", "sending a photo"),
        "sending a file" => lang::tc("several", "sending a file"),
        "choosing a sticker" => lang::tc("several", "choosing a sticker"),
        "choosing a location" => lang::tc("several", "choosing a location"),
        "choosing a contact" => lang::tc("several", "choosing a contact"),
        "playing a game" => lang::tc("several", "playing a game"),
        "recording a video message" => lang::tc("several", "recording a video message"),
        "sending a video message" => lang::tc("several", "sending a video message"),
        _ => lang::t(doing),
    }
}

/// How much of the last message a chat list row keeps.
const PREVIEW_CHARS: usize = 300;

/// One line of a message for the chat list: "You: see you at 5".
fn preview(message: &Message) -> String {
    let text = snippet(message);
    if message.is_outgoing {
        format!("{}: {text}", lang::t("You"))
    } else {
        text
    }
}

/// One line of a message for a list, without who sent it.
pub fn snippet(message: &Message) -> String {
    // Only the start fits in a list row, and it's drawn every frame.
    let sender = Sender::from(&message.sender_id);
    let line = whole_line(&message.content, sender, message.is_outgoing);
    text::first_chars(&line, PREVIEW_CHARS).to_string()
}

/// [`snippet`] of `content`, sent by `sender` (`outgoing` if that's you),
/// with all of it, however long.
pub fn whole_line(content: &MessageContent, sender: Sender, outgoing: bool) -> String {
    let text = match Service::of(content) {
        Some(service) => format!("[{}]", service.label(sender)),
        None => text::clean(&content_text(content, outgoing)),
    };
    text.replace(['\n', '\t'], " ")
}

/// Plain-text rendering of a message body, `outgoing` if you sent it; media
/// becomes a `[Label]`. Spoilers are blotted out, as in Telegram's chat list.
pub fn content_text(content: &MessageContent, outgoing: bool) -> String {
    labeled_text(content, outgoing, without_spoilers)
}

/// [`content_text`] with spoilers as they were sent, for the message's own
/// bubble, which hides them itself.
pub fn content_text_as_sent(content: &MessageContent, outgoing: bool) -> String {
    labeled_text(content, outgoing, |text| text.text.clone())
}

fn labeled_text(
    content: &MessageContent,
    outgoing: bool,
    text: impl Fn(&FormattedText) -> String,
) -> String {
    let labeled = |label: &str, words: &str| {
        if words.is_empty() {
            format!("[{label}]")
        } else {
            format!("[{label}] {words}")
        }
    };
    let words = caption(content).map(&text).unwrap_or_default();
    match content {
        MessageContent::MessageText(_) => words,
        MessageContent::MessagePhoto(_) => labeled(lang::t("Photo"), &words),
        MessageContent::MessageVideo(_) => labeled(lang::t("Video"), &words),
        MessageContent::MessageAnimation(_) => labeled("GIF", &words),
        MessageContent::MessageDocument(m) => labeled(
            &format!("{}: {}", lang::t("File"), m.document.file_name),
            &words,
        ),
        MessageContent::MessageAudio(m) => match song_name(&m.audio) {
            name if name.is_empty() => labeled(lang::t("Audio"), &words),
            name => labeled(&format!("{}: {name}", lang::t("Audio")), &words),
        },
        MessageContent::MessageVoiceNote(_) => labeled(lang::t("Voice message"), &words),
        MessageContent::MessageVideoNote(_) => {
            format!("[{}]", lang::t("Video message"))
        }
        MessageContent::MessageSticker(m) => {
            format!("[{} {}]", lang::t("Sticker"), m.sticker.emoji)
        }
        MessageContent::MessagePoll(m) => labeled(lang::t("Poll"), &text(&m.poll.question)),
        MessageContent::MessageGame(m) => format!("[{}] {}", lang::t("Game"), m.game.title),
        MessageContent::MessageLocation(_) => format!("[{}]", lang::t("Location")),
        MessageContent::MessageContact(_) => format!("[{}]", lang::t("Contact")),
        MessageContent::MessageExpiredPhoto => {
            format!("[{}]", lang::t("Photo expired"))
        }
        MessageContent::MessageExpiredVideo => {
            format!("[{}]", lang::t("Video expired"))
        }
        MessageContent::MessageExpiredVideoNote => {
            format!("[{}]", lang::t("Video message expired"))
        }
        MessageContent::MessageExpiredVoiceNote => {
            format!("[{}]", lang::t("Voice message expired"))
        }
        // An emoji sent on its own.
        MessageContent::MessageAnimatedEmoji(m) => m.emoji.clone(),
        MessageContent::MessageDice(m) => dice(&m.emoji, m.value),
        MessageContent::MessageStakeDice(m) => dice("🎲", m.value),
        MessageContent::MessageCall(m) => call_text(m, outgoing),
        MessageContent::MessageGroupCall(_) => format!("[{}]", lang::t("Group call")),
        MessageContent::MessageStory(_) => format!("[{}]", lang::t("Story")),
        MessageContent::MessageVenue(m) => labeled(lang::t("Location"), &m.venue.title),
        MessageContent::MessageInvoice(m) => labeled(lang::t("Invoice"), &m.product_info.title),
        MessageContent::MessagePaidMedia(_) => labeled(lang::t("Paid media"), &words),
        MessageContent::MessageChecklist(_) => labeled(lang::t("Checklist"), &words),
        MessageContent::MessageChecklistTasksAdded(_)
        | MessageContent::MessageChecklistTasksDone(_) => {
            format!("[{}]", lang::t("Checklist"))
        }
        MessageContent::MessageGift(_)
        | MessageContent::MessageGiftedPremium(_)
        | MessageContent::MessageGiftedStars(_)
        | MessageContent::MessageGiftedTon(_)
        | MessageContent::MessagePremiumGiftCode(_)
        | MessageContent::MessageUpgradedGift(_)
        | MessageContent::MessageRefundedUpgradedGift(_)
        | MessageContent::MessageUpgradedGiftPurchaseOffer(_)
        | MessageContent::MessageUpgradedGiftPurchaseOfferRejected(_) => {
            format!("[{}]", lang::t("Gift"))
        }
        MessageContent::MessageGiveaway(_)
        | MessageContent::MessageGiveawayCreated(_)
        | MessageContent::MessageGiveawayCompleted(_)
        | MessageContent::MessageGiveawayWinners(_)
        | MessageContent::MessageGiveawayPrizeStars(_) => format!("[{}]", lang::t("Giveaway")),
        MessageContent::MessagePaymentSuccessful(_)
        | MessageContent::MessagePaymentSuccessfulBot(_)
        | MessageContent::MessagePaymentRefunded(_)
        | MessageContent::MessagePaidMessagesRefunded(_) => {
            format!("[{}]", lang::t("Payment"))
        }
        // Newer than TDLib: Telegram's own apps may show it.
        MessageContent::MessageUnsupported => format!("[{}]", lang::t("Unsupported message")),
        _ => format!("[{}]", lang::t("Message")),
    }
}

/// A song's name as Telegram's apps show it, "Performer – Title", or
/// whichever of the two it has, else its file's name. Empty with none.
pub fn song_name(audio: &Audio) -> String {
    match (audio.performer.as_str(), audio.title.as_str()) {
        ("", "") => audio.file_name.clone(),
        ("", name) | (name, "") => name.into(),
        (performer, title) => format!("{performer} – {title}"),
    }
}

/// How much of `line`, `content` as [`content_text`] has it, is tuigram's
/// own words before the sender's: `[Photo] `, `[File: ` or `[Audio: ` before
/// a name, or all it says of an event.
pub fn label_len(content: &MessageContent, line: &str) -> usize {
    match content {
        MessageContent::MessageText(_) | MessageContent::MessageAnimatedEmoji(_) => 0,
        MessageContent::MessageDocument(_) => format!("[{}: ", lang::t("File")).len(),
        MessageContent::MessageAudio(m) if !song_name(&m.audio).is_empty() => {
            format!("[{}: ", lang::t("Audio")).len()
        }
        // An event is told in tuigram's words, brackets in a title or not.
        _ if Service::of(content).is_some() => line.len(),
        _ => line.find("] ").map_or(line.len(), |end| end + 2),
    }
}

/// What the sender wrote in a message, with its formatting: the text, a
/// caption or a checklist's title, shown last in its bubble, which formats
/// it, and what `e` edits.
pub fn caption(content: &MessageContent) -> Option<&FormattedText> {
    use MessageContent as C;
    match content {
        C::MessageText(m) => Some(&m.text),
        C::MessagePhoto(m) => Some(&m.caption),
        C::MessageVideo(m) => Some(&m.caption),
        C::MessageAnimation(m) => Some(&m.caption),
        C::MessageDocument(m) => Some(&m.caption),
        C::MessageAudio(m) => Some(&m.caption),
        C::MessageVoiceNote(m) => Some(&m.caption),
        C::MessagePaidMedia(m) => Some(&m.caption),
        C::MessageChecklist(m) => Some(&m.list.title),
        _ => None,
    }
}

/// A die's emoji, with what it rolled once that's known.
fn dice(emoji: &str, value: i32) -> String {
    match rolled(emoji, value) {
        Some(value) => format!("{emoji} {value}"),
        None => emoji.to_string(),
    }
}

/// What a die rolled, once that's known (0 until then). Other games'
/// values are codes for how they landed, not scores.
pub fn rolled(emoji: &str, value: i32) -> Option<i32> {
    (emoji == crate::dice::EMOJI && value != 0).then_some(value)
}

/// A call, as Telegram's apps name it: one you got missed or declined, one
/// you made cancelled, else how long it lasted.
fn call_text(call: &types::MessageCall, outgoing: bool) -> String {
    use tdlib_rs::enums::CallDiscardReason as Why;
    let kind = match (outgoing, &call.discard_reason, call.is_video) {
        (true, Why::Missed, false) => lang::t("Cancelled call"),
        (true, Why::Missed, true) => lang::t("Cancelled video call"),
        (false, Why::Missed, false) => lang::t("Missed call"),
        (false, Why::Missed, true) => lang::t("Missed video call"),
        (false, Why::Declined, false) => lang::t("Declined call"),
        (false, Why::Declined, true) => lang::t("Declined video call"),
        (_, _, false) => lang::t("Call"),
        (_, _, true) => lang::t("Video call"),
    };
    match call.duration {
        0 => format!("[{kind}]"),
        secs => format!("[{kind}] {}", crate::messages::duration(secs)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_anonymous_admin_sends_as_the_group_unless_they_picked_themselves() {
        let mut chats = Chats::default();
        let group = Peer::Supergroup(5);
        chats.add_local(-5, "Group", None).peer = Some(group);
        assert_eq!(chats.sends_as(-5), None);
        let admin = |is_anonymous| {
            ChatMemberStatus::Administrator(types::ChatMemberStatusAdministrator {
                custom_title: String::new(),
                can_be_edited: false,
                rights: types::ChatAdministratorRights {
                    is_anonymous,
                    ..Default::default()
                },
            })
        };
        chats.set_status(group, &admin(true));
        assert_eq!(chats.sends_as(-5), Some(SendsAs::Group));
        chats.set_send_as(-5, Some(Sender::User(1)));
        assert_eq!(chats.sends_as(-5), None, "picked themselves");
        chats.set_send_as(-5, None);
        chats.set_status(group, &admin(false));
        assert_eq!(chats.sends_as(-5), None, "no longer anonymous");
    }

    #[test]
    fn messages_say_what_they_hold_rather_than_just_message() {
        use tdlib_rs::enums::CallDiscardReason;
        let call = |is_video, discard_reason, duration| {
            MessageContent::MessageCall(types::MessageCall {
                is_video,
                discard_reason,
                duration,
            })
        };
        let words = |text: &str| FormattedText {
            text: text.into(),
            ..Default::default()
        };
        let cases = [
            (
                MessageContent::MessageAnimatedEmoji(types::MessageAnimatedEmoji {
                    animated_emoji: types::AnimatedEmoji {
                        sticker: None,
                        sticker_width: 0,
                        sticker_height: 0,
                        fitzpatrick_type: 0,
                        sound: None,
                    },
                    emoji: "👍".into(),
                }),
                "👍",
            ),
            (
                MessageContent::MessageDice(types::MessageDice {
                    emoji: "🎲".into(),
                    value: 4,
                    ..Default::default()
                }),
                "🎲 4",
            ),
            (
                MessageContent::MessageDice(types::MessageDice {
                    emoji: "🎯".into(),
                    value: 0,
                    ..Default::default()
                }),
                "🎯",
            ),
            // Only a die's value is a score: others' are codes for how they
            // landed, 🎰's 1 to 64 for its reels.
            (
                MessageContent::MessageDice(types::MessageDice {
                    emoji: "🎰".into(),
                    value: 43,
                    ..Default::default()
                }),
                "🎰",
            ),
            (
                MessageContent::MessageDice(types::MessageDice {
                    emoji: "🏀".into(),
                    value: 2,
                    ..Default::default()
                }),
                "🏀",
            ),
            (
                MessageContent::MessageStakeDice(types::MessageStakeDice {
                    value: 5,
                    ..Default::default()
                }),
                "🎲 5",
            ),
            (
                MessageContent::MessageStakeDice(types::MessageStakeDice {
                    value: 0,
                    prize_toncoin_amount: -1,
                    ..Default::default()
                }),
                "🎲",
            ),
            (call(false, CallDiscardReason::Missed, 0), "[Missed call]"),
            (
                call(true, CallDiscardReason::Declined, 0),
                "[Declined video call]",
            ),
            (call(false, CallDiscardReason::HungUp, 151), "[Call] 2:31"),
            (
                MessageContent::MessageStory(types::MessageStory::default()),
                "[Story]",
            ),
            (
                MessageContent::MessageVenue(types::MessageVenue {
                    venue: types::Venue {
                        title: "Cafe Giang".into(),
                        ..Default::default()
                    },
                }),
                "[Location] Cafe Giang",
            ),
            (
                MessageContent::MessageChecklist(types::MessageChecklist {
                    list: types::Checklist {
                        title: words("Trip"),
                        ..Default::default()
                    },
                }),
                "[Checklist] Trip",
            ),
            (
                MessageContent::MessagePaidMedia(types::MessagePaidMedia {
                    caption: words("preview"),
                    ..Default::default()
                }),
                "[Paid media] preview",
            ),
            (MessageContent::MessageUnsupported, "[Unsupported message]"),
        ];
        for (content, shown) in cases {
            assert_eq!(content_text(&content, false), shown);
        }
        // Missed is also a call its caller gave up on: on yours, Telegram's
        // apps say you cancelled it.
        let yours = |call| content_text(&call, true);
        assert_eq!(
            yours(call(false, CallDiscardReason::Missed, 0)),
            "[Cancelled call]"
        );
        assert_eq!(
            yours(call(true, CallDiscardReason::Missed, 0)),
            "[Cancelled video call]"
        );
        assert_eq!(
            yours(call(false, CallDiscardReason::HungUp, 151)),
            "[Call] 2:31"
        );
        // Declined by whoever you called: only a call you got is yours to
        // decline.
        assert_eq!(yours(call(false, CallDiscardReason::Declined, 0)), "[Call]");
        assert_eq!(
            yours(call(true, CallDiscardReason::Declined, 0)),
            "[Video call]"
        );
    }

    /// Chats with the given (id, order, unread), as TDLib would report them.
    fn chats(list: &[(i64, i64, i32)]) -> Chats {
        let mut chats = Chats::default();
        for &(id, order, unread) in list {
            let lists: &[(List, i64)] = if order == 0 {
                &[]
            } else {
                &[(List::Main, order)]
            };
            let mut chat = Chat::local(&format!("chat {id}"), lists);
            chat.unread = unread;
            chats.by_id.insert(id, chat);
        }
        chats.dirty = true;
        chats.refresh();
        chats
    }

    fn user(user_id: i64) -> MessageSender {
        MessageSender::User(types::MessageSenderUser { user_id })
    }

    #[test]
    fn in_russian_media_saved_messages_and_typing_have_russian_words() {
        crate::lang::set(crate::lang::Lang::Ru);
        let mut list = chats(&[(1, 50, 0)]);
        list.set_action(1, None, &user(7), &ChatAction::Typing);
        let doing = list.get(1).unwrap().activity[0].1;
        assert_eq!(doing_words(doing, false), "печатает");
        assert_eq!(doing_words(doing, true), "печатают", "for several");
        let photo = MessageContent::MessagePhoto(types::MessagePhoto {
            caption: FormattedText {
                text: "закат".into(),
                ..Default::default()
            },
            ..Default::default()
        });
        assert_eq!(content_text(&photo, false), "[Фото] закат");
        assert_eq!(
            content_text(&MessageContent::MessageExpiredVoiceNote, false),
            "[Срок действия голосового сообщения истёк]"
        );
        list.set_my_id(1);
        assert_eq!(list.title(1), Some("Избранное"));
        crate::lang::set(crate::lang::Lang::En);
        assert_eq!(doing_words(doing, false), "typing", "back in English");
    }

    #[test]
    fn in_vietnamese_media_saved_messages_and_typing_have_vietnamese_words() {
        crate::lang::set(crate::lang::Lang::Vi);
        let mut list = chats(&[(1, 50, 0)]);
        list.set_action(1, None, &user(7), &ChatAction::RecordingVoiceNote);
        let doing = list.get(1).unwrap().activity[0].1;
        assert_eq!(doing_words(doing, false), "đang ghi âm");
        assert_eq!(
            doing_words(doing, true),
            "đang ghi âm",
            "the same for several"
        );
        let photo = MessageContent::MessagePhoto(types::MessagePhoto {
            caption: FormattedText {
                text: "hoàng hôn".into(),
                ..Default::default()
            },
            ..Default::default()
        });
        assert_eq!(content_text(&photo, false), "[Ảnh] hoàng hôn");
        assert_eq!(
            content_text(&MessageContent::MessageExpiredVoiceNote, false),
            "[Tin nhắn thoại đã hết hạn]"
        );
        list.set_my_id(1);
        assert_eq!(list.title(1), Some("Tin nhắn đã lưu"));
        crate::lang::set(crate::lang::Lang::En);
    }

    #[test]
    fn activity_lasts_until_tdlib_says_it_stopped() {
        let mut list = chats(&[(1, 50, 0)]);
        let activity = |list: &Chats| list.get(1).unwrap().activity.clone();
        list.set_action(1, None, &user(7), &ChatAction::Typing);
        list.set_action(1, None, &user(8), &ChatAction::ChoosingSticker);
        assert_eq!(
            activity(&list),
            [
                (Sender::User(7), "typing", None),
                (Sender::User(8), "choosing a sticker", None)
            ]
        );

        // Someone doing something else keeps their place.
        let photo = types::ChatActionUploadingPhoto { progress: 10 };
        list.set_action(1, None, &user(7), &ChatAction::UploadingPhoto(photo));
        assert_eq!(
            activity(&list)[0],
            (Sender::User(7), "sending a photo", None)
        );

        list.set_action(1, None, &user(7), &ChatAction::Cancel);
        assert_eq!(
            activity(&list),
            [(Sender::User(8), "choosing a sticker", None)]
        );
        // An emoji animation being watched shows nothing.
        let watching = types::ChatActionWatchingAnimations {
            emoji: "🎉".into()
        };
        list.set_action(1, None, &user(9), &ChatAction::WatchingAnimations(watching));
        assert_eq!(activity(&list).len(), 1);
    }

    #[test]
    fn chats_are_in_telegram_order_unless_unread_ones_come_first() {
        let mut list = chats(&[(1, 50, 0), (2, 40, 3), (3, 30, 0), (4, 20, 1)]);
        assert_eq!(list.ids(), [1, 2, 3, 4], "as in Telegram's apps");
        // Read, a chat keeps its place.
        list.set_unread(2, 0);
        list.refresh();
        assert_eq!(list.ids(), [1, 2, 3, 4]);
        assert!(!list.drops_once_read(1));

        list.set_unread_first(true);
        list.refresh();
        assert_eq!(list.ids(), [4, 1, 2, 3]);
        list.set_unread_first(false);
        list.refresh();
        assert_eq!(list.ids(), [1, 2, 3, 4], "and back");
    }

    #[test]
    fn unread_chats_come_first_in_telegram_order() {
        let mut list = chats(&[(1, 50, 0), (2, 40, 3), (3, 30, 0), (4, 20, 1), (5, 0, 9)]);
        list.set_unread_first(true);
        list.refresh();
        // 5 has order 0: not in the main list (e.g. archived).
        assert_eq!(list.ids(), [2, 4, 1, 3]);

        list.set_unread(3, 2);
        list.refresh();
        assert_eq!(list.ids(), [2, 3, 4, 1], "a new message moves it up");
    }

    #[test]
    fn pinned_chats_stay_on_top_then_unread_ones() {
        let mut list = chats(&[(1, 50, 0), (2, 40, 3), (3, 30, 0)]);
        list.set_unread_first(true);
        list.by_id.get_mut(&3).unwrap().set_pinned(List::Main, true);
        list.dirty = true;
        list.refresh();
        assert_eq!(list.ids(), [3, 2, 1]);
    }

    #[test]
    fn a_chat_is_muted_by_its_own_setting_or_its_kinds_default() {
        let mut list = chats(&[(1, 50, 0), (2, 40, 0)]);
        let own = |mute_for| ChatNotificationSettings {
            mute_for,
            ..ChatNotificationSettings::default()
        };
        let default = || ChatNotificationSettings {
            use_default_mute_for: true,
            ..ChatNotificationSettings::default()
        };
        list.set_notifications(1, own(3600));
        list.set_notifications(2, default());
        assert!(list.muted(1));
        assert!(!list.muted(2));
        list.set_default_mute(&NotificationSettingsScope::GroupChats, i32::MAX);
        assert!(list.muted(2), "groups are muted by default now");

        let unmute = list.with_mute(1, 0).unwrap();
        assert!(!unmute.use_default_mute_for && unmute.mute_for == 0);
        let for_good = list.with_mute(2, MUTE_FOREVER).unwrap();
        assert!(!for_good.use_default_mute_for && for_good.mute_for == i32::MAX);
        assert_eq!(list.with_mute(2, 28800).unwrap().mute_for, 28800);
    }

    #[test]
    fn an_opened_chat_keeps_its_place_until_another_is_opened() {
        let mut list = chats(&[(1, 50, 0), (2, 40, 3), (3, 30, 1)]);
        list.set_unread_first(true);
        list.opened(3);
        list.set_unread(3, 0); // read while open
        list.refresh();
        assert_eq!(list.ids(), [2, 3, 1], "stays with the unread chats");

        list.opened(2);
        list.refresh();
        assert_eq!(list.ids(), [2, 1, 3], "drops to its place once you move on");
    }

    #[test]
    fn the_filter_keeps_matching_titles_in_order() {
        let mut list = chats(&[(1, 50, 0), (2, 40, 3), (3, 30, 0)]);
        list.set_unread_first(true);
        list.set_title(1, "Alice".into());
        list.set_title(2, "Bob".into());
        list.set_title(3, "alina".into());
        list.set_my_id(4);
        let mut me = Chat::local("Eric", &[(List::Main, 10)]);
        me.is_private = true;
        list.by_id.insert(4, me);

        list.set_filter("ALI");
        list.refresh();
        assert_eq!(list.ids(), [1, 3]);
        assert_eq!(list.total(), 4);

        list.set_filter("saved");
        list.refresh();
        assert_eq!(list.ids(), [4], "Saved Messages matches by its shown name");

        list.set_filter("");
        list.refresh();
        assert_eq!(list.ids(), [2, 1, 3, 4]);
    }

    #[test]
    fn accent_colors_past_the_built_in_seven_map_to_one_of_them() {
        let mut list = chats(&[(1, 50, 0), (2, 40, 0), (3, 30, 0)]);
        list.set_accent(1, 3);
        list.set_accent(2, 9);
        list.set_accent(3, 12);
        list.set_accent_colors(&[AccentColor {
            id: 9,
            built_in_accent_color_id: 5,
            light_theme_colors: Vec::new(),
            dark_theme_colors: Vec::new(),
            min_channel_chat_boost_level: 0,
        }]);
        assert_eq!(list.accent(1), 3);
        assert_eq!(list.accent(2), 5);
        assert_eq!(list.accent(3), 5, "an unknown id still gets a color");
    }

    fn folder(id: i32, name: &str) -> ChatFolderInfo {
        ChatFolderInfo {
            id,
            name: types::ChatFolderName {
                text: FormattedText {
                    text: name.into(),
                    entities: Vec::new(),
                },
                animate_custom_emoji: false,
            },
            ..ChatFolderInfo::default()
        }
    }

    fn position(list: List, order: i64, pinned: bool) -> ChatPosition {
        ChatPosition {
            list: list.tdlib(),
            order,
            is_pinned: pinned,
            source: None,
        }
    }

    #[test]
    fn a_folder_lists_its_own_chats_pinned_then_unread_first() {
        let mut list = chats(&[(1, 50, 0), (2, 40, 3), (3, 30, 0), (4, 20, 1)]);
        list.set_unread_first(true);
        let work = List::Folder(7);
        list.set_position(1, &position(work, 10, false));
        list.set_position(3, &position(work, 30, true));
        list.set_position(4, &position(work, 20, false));
        list.show(work);
        list.refresh();
        assert_eq!(list.ids(), [3, 4, 1], "its own order and pins");
        assert_eq!(list.total(), 3);
        assert!(list.pinned(3) && !list.pinned(1));

        // Taken out of the folder, as TDLib says with an order of 0.
        list.set_position(4, &position(work, 0, false));
        list.refresh();
        assert_eq!(list.ids(), [3, 1]);

        list.show(List::Main);
        list.refresh();
        assert_eq!(list.ids(), [2, 4, 1, 3], "the main list as it was");
        assert!(!list.pinned(3), "pinned only in the folder");
    }

    #[test]
    fn tabs_put_all_chats_where_telegram_says_and_the_archive_last() {
        let mut list = chats(&[(1, 50, 0), (2, 40, 0)]);
        assert!(list.tabs().is_empty(), "no folders, no archive: no tabs");

        list.set_folders(&[folder(7, "Work"), folder(8, "Fam\u{202e}ily  ")], 1);
        list.set_unread_in(List::Folder(8), 2);
        let tabs = list.tabs();
        let names: Vec<&str> = tabs.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["Work", "All", "Family"], "names are cleaned");
        assert_eq!(tabs[2].unread, 2);

        list.set_position(2, &position(List::Archive, 5, false));
        let tabs = list.tabs();
        assert_eq!(tabs.last().unwrap().list, List::Archive);

        assert_eq!(list.next_list(1), List::Folder(8));
        assert_eq!(list.next_list(-1), List::Folder(7));
        list.show(List::Archive);
        assert_eq!(list.next_list(1), List::Folder(7), "round the end");

        // A folder deleted while shown leaves the main list shown.
        list.show(List::Folder(8));
        list.set_folders(&[folder(7, "Work")], 0);
        assert_eq!(list.shown(), List::Main);
    }

    #[test]
    fn highlights_toggle() {
        let mut list = chats(&[(1, 50, 0), (2, 40, 0)]);
        assert_eq!(list.toggle_highlight(2), [2]);
        assert_eq!(list.toggle_highlight(1), [1, 2]);
        assert!(list.is_highlighted(2));
        assert_eq!(list.toggle_highlight(2), [1]);
        assert!(!list.is_highlighted(2));
    }
}

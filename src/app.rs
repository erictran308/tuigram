use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{self, Stdio};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::Result;
use crossterm::event::{
    Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use futures::StreamExt;
use ratatui::style::Style;
use ratatui_textarea::{DataCursor, TextArea};
use tdlib_rs::enums::{
    AuthenticationCodeType, AuthorizationState, ChatMemberStatus, ConnectionState, MessageContent,
    MessageReplyTo, MessageSender, MessageTopic, NotificationType, OptionValue, ProxyType, Update,
    UserType,
};
use tdlib_rs::types::{ForumTopic, ForumTopics, Message, Proxy, UpdateNotificationGroup};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::time::{Instant, sleep_until};

use crate::attach::{self, Attachment, Dropped};
use crate::buttons::{self, ButtonMenu, Press};
use crate::chats::{Badge, Chat, Chats, List, Peer, Presence};
use crate::chime::{Sounds, Stamp};
use crate::clipboard::{Clipboard, ClipboardEvent, Copied, Decoded, Paste, Pasted};
use crate::complete::{self, Commands, Completion, Kind, Suggestion};
use crate::config::{self, ApiKeys};
use crate::draft::{self, Draft};
use crate::images::{self, ImageEvent, Images};
use crate::info::ChatInfo;
use crate::lang;
use crate::messages::{
    Editable, Editing, Link, MediaFile, Msg, OpenChat, Replied, ScrollAnchor, SendState, Sender,
    https_url, link_host, one_line, web_url,
};
use crate::motion::{self, Motion};
use crate::notify::{self, Note, Notifications, Notifier};
use crate::picker::{self, ChatPicker, Choice, Purpose};
use crate::pins::{PinMenu, Pinned, PinnedMenu, Place};
use crate::poll::{PollDraft, PollFlags, PollStep, Vote, VoteMenu};
use crate::proxy;
use crate::reactions::{self, ReactMenu, ReactionKind};
use crate::record::{Recorder, Take};
use crate::schedule;
use crate::search::{self, MediaMenu, MessageSearch, Who};
use crate::secret::{KeyView, Secret, SecretState, TimerMenu};
use crate::seen::{Seen, SeenBy};
use crate::select::{self, TextSelect};
use crate::settings::{self, NotificationText, Settings, Side, VideoNoteSize};
use crate::stickers::{self, Source, StickerPanel};
use crate::term::Terminal;
use crate::text;
use crate::tg::{
    Deletable, EditText, Found, Invite, Mentions, Missed, Page, Tagged, Tg, TgEvent, Topic, Unsent,
};
use crate::theme::{Colors, Corners, Themes};
use crate::tmux;
use crate::topics::{self, Forum, TopicRead, topic_read};
use crate::ui;
use crate::video::{Inline, VideoEvent, VideoView};
use crate::viewer::{self, PhotoView};
use crate::voice::{Happened, Player, VoiceEvent};

/// Chats requested per `loadChats` call.
const CHAT_PAGE: i32 = 50;
/// Messages requested per `getChatHistory` call.
const HISTORY_PAGE: i32 = 50;
/// Search results requested per `searchChatMessages` call.
const SEARCH_PAGE: i32 = 50;
/// The most the media browser pages in: a chat's whole history of files
/// can be tens of thousands, and past this a `before:` search narrows it.
const MEDIA_ROWS_MAX: usize = 500;
/// Keep requesting history until at least this many messages are loaded.
/// TDLib often answers the first request with only what it has cached.
const MIN_LOADED: usize = 30;
/// Start loading the next page when the cursor gets this close to the end.
const LOAD_AHEAD: usize = 10;
/// Rows moved by Ctrl-d / Ctrl-u.
const HALF_PAGE: isize = 10;
/// Lines a wheel tick scrolls the message history by.
const WHEEL_LINES: isize = 3;
/// How long to wait for TDLib to flush its database on quit.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(3);
/// How long a toast stays up.
const TOAST_TIME: Duration = Duration::from_secs(2);
/// A confirmation ignores `y` for this long after it comes up, or after a
/// window too small for it got big enough.
const CONFIRM_GRACE: Duration = Duration::from_millis(500);
/// A web app opens only this soon after `y`: a browser coming up later
/// would be a surprise.
const WEB_APP_PATIENCE: Duration = Duration::from_secs(15);
/// Without a key press for this long, you're no longer shown as online.
const IDLE_AFTER: Duration = Duration::from_secs(60);
/// Even in a window the terminal says has focus, nothing is marked read
/// after this long without a key: the screen can be left showing while
/// nobody is at it, or the connection behind it can be gone without the
/// terminal saying so.
const AWAY_AFTER: Duration = Duration::from_secs(5 * 60);
/// tmux is asked which client shows the pane once resizing has stopped for
/// this long: dragging an edge sends dozens of resizes.
const TMUX_SETTLE: Duration = Duration::from_millis(300);
/// While typing, the chat is told again this often: others' apps stop
/// showing it after 5.5 s without a repeat.
const TYPING_EVERY: Duration = Duration::from_secs(5);
/// The sound for new messages plays at most this often, so a burst of them
/// rings once.
const RING_GAP: Duration = Duration::from_secs(1);

/// Where the API key TDLib was given came from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum KeySource {
    Env,
    Saved,
    BuiltIn,
}

/// A proxy change asked of TDLib.
enum ProxyChange {
    /// Starting with the proxy set in `TG_PROXY` or settings.toml.
    Start,
    /// From `:proxy` or a link: the link to save once TDLib takes it, or
    /// none for connecting directly.
    Set(Option<String>),
}

pub enum Screen {
    Login(Box<Login>),
    Main,
}
/// How what has the keys takes them, from `App::typing`.
struct Typing {
    /// Ctrl-c ends what's typed into rather than quitting.
    own_ctrl_c: bool,
    /// Letters come as they are, not as the QWERTY keys they sit on.
    as_typed: bool,
}

/// What takes the keys, from `App::layer`.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Layer {
    Login,
    Confirm,
    Notice,
    KeyView,
    PhotoView,
    VideoView,
    Settings,
    Delete,
    React,
    Vote,
    Buttons,
    Pin,
    Media,
    Pinned,
    Scheduled,
    Timer,
    Info,
    Seen,
    WhoReacted,
    Select,
    Menu,
    Picker,
    Resize,
    Prompt,
    Stickers,
    Insert,
    Normal,
}

pub enum LoginStep {
    Connecting,
    LoggingOut,
    /// First run without API credentials: ask for them, ID then hash.
    ApiId,
    ApiHash {
        id: i32,
    },
    Phone,
    Code {
        sent_via: &'static str,
    },
    Password {
        hint: String,
    },
    Email,
    EmailCode,
    OtherDevice {
        link: String,
    },
    /// A state this client can't finish; the text says what to do instead.
    Unsupported(&'static str),
    /// The proxy set (`from`: `TG_PROXY` or settings.toml) can't be used,
    /// for this reason. TDLib isn't started, so nothing connects without
    /// it, and only quitting is left.
    BadProxy {
        from: &'static str,
        why: String,
    },
}

pub struct Login {
    pub step: LoginStep,
    pub input: TextArea<'static>,
    pub error: Option<String>,
    /// A request is in flight; Enter is ignored until TDLib answers.
    pub busy: bool,
}

impl Login {
    pub fn new(step: LoginStep) -> Self {
        let mut input = TextArea::default();
        input.set_cursor_line_style(Style::default());
        if let LoginStep::Password { .. } = step {
            input.set_mask_char('•');
        }
        Self {
            step,
            input,
            error: None,
            busy: false,
        }
    }

    pub fn takes_input(&self) -> bool {
        !matches!(
            self.step,
            LoginStep::Connecting
                | LoginStep::LoggingOut
                | LoginStep::OtherDevice { .. }
                | LoginStep::Unsupported(_)
                | LoginStep::BadProxy { .. }
        )
    }
}

/// Something in a message that Enter opens or `y` copies.
pub enum Target {
    File(MediaFile),
    /// Message `message_id`'s voice, which tuigram plays itself; only ever
    /// opened. It names its chat and message: the cursor may have moved
    /// since, or the keys to another pane.
    Voice {
        chat_id: i64,
        message_id: i64,
        file: MediaFile,
    },
    /// Message `message_id`'s photo, which opens in the viewer.
    Photo {
        chat_id: i64,
        message_id: i64,
        file: MediaFile,
    },
    /// Message `message_id`'s video message, which plays in the terminal.
    Video {
        chat_id: i64,
        message_id: i64,
        file: MediaFile,
    },
    Link(Link),
    /// The whole text or caption; only copied.
    Text(String),
}

/// What `App::open_externally` hands to another app.
#[derive(Clone, Copy)]
enum Outside<'a> {
    Link(&'a str),
    /// A downloaded file, by its path.
    File(&'a str),
}

impl Target {
    pub fn label(&self) -> &str {
        match self {
            Target::File(file)
            | Target::Voice { file, .. }
            | Target::Photo { file, .. }
            | Target::Video { file, .. } => &file.label,
            Target::Link(link) => &link.url,
            Target::Text(_) => lang::t("Whole message"),
        }
    }
}

/// Asks before opening something that could hurt: a file that may run code,
/// or a link whose words say something other than where it goes.
pub struct Confirm {
    pub title: String,
    /// Why it asks, and what exactly would open.
    pub lines: Vec<String>,
    /// For a link or a web app, the site it goes to; for a proxy, its server.
    pub site: Option<Site>,
    /// For a chat to join, or a web app's bot: what Telegram says about it,
    /// on a line of its own at the top.
    pub badge: Option<Badge>,
    pub action: Confirmed,
    /// When it came up, or could first be read in full. A `y` in the first
    /// moments was typed for whatever was on screen before, so it doesn't
    /// count.
    pub shown: Instant,
    /// The window, as last drawn, is too small for all of it: what can't be
    /// read can't be agreed to, so `y` waits for a bigger one.
    pub cut: bool,
}

impl Confirm {
    pub fn new(title: impl Into<String>, lines: Vec<String>, action: Confirmed) -> Self {
        Self {
            title: title.into(),
            lines,
            site: None,
            badge: None,
            action,
            shown: Instant::now(),
            cut: false,
        }
    }
}

/// Where a [`Confirm`] would connect, on a line of its own after its first.
/// A site's name is at the end of its host, so a long one is cut from the
/// left: a long host can only hide the part a sender made up.
pub struct Site {
    /// What it is, in front: "It goes to:".
    pub label: &'static str,
    pub host: String,
}

impl Site {
    /// The site a link goes to.
    pub fn link(host: String) -> Self {
        Self {
            label: lang::t("It goes to:"),
            host,
        }
    }

    /// A proxy's server, `host:port`.
    pub fn server(address: String) -> Self {
        Self {
            label: lang::t("Server:"),
            host: address,
        }
    }
}

/// A voice message being recorded, to send to the chat it was started in.
pub struct Recording {
    recorder: Recorder,
    chat_id: i64,
    topic: Option<i32>,
}

impl Recording {
    /// How much has been recorded, for the status bar.
    pub fn duration(&self) -> std::time::Duration {
        self.recorder.duration()
    }
}

/// What `y` does in a [`Confirm`].
pub enum Confirmed {
    OpenFile(String),
    OpenLink(String),
    /// Edit this message of chat `chat_id`, starting from this text,
    /// losing the formatting Markdown can't write.
    Edit {
        chat_id: i64,
        id: i64,
        text: String,
    },
    /// Join this public group or channel, to write in it.
    Join {
        chat_id: i64,
        channel: bool,
    },
    /// Join the chat this invite link leads to, then open it.
    JoinLink {
        link: String,
        request: String,
        channel: bool,
    },
    /// Leave this group or channel.
    Leave(i64),
    /// Read everything in this chat without opening it, or in this topic
    /// of a forum: viewing its newest message reads the chat up to it.
    ReadChat {
        chat_id: i64,
        /// The forum topic read; `None` for a whole chat.
        topic: Option<i32>,
    },
    /// Read every topic of this forum. The chat list knows one topic's
    /// newest message only, so `ReadChat` can't read a forum whole: its
    /// topics are read one by one, page by page as TDLib sends them, even
    /// with the forum open, whose pane may not have them all.
    ReadForum {
        chat_id: i64,
    },
    /// Log out of Telegram on this computer.
    Logout,
    /// Start a secret chat with this person, named `with`.
    StartSecret {
        user_id: i64,
        with: String,
    },
    /// End this secret chat, and delete it from this computer.
    EndSecret {
        chat_id: i64,
        secret_id: i32,
    },
    /// Connect through the proxy this link gives, from now on.
    UseProxy(String),
    /// Stop using the saved proxy, and connect directly from now on.
    NoProxy,
    /// Send the voice message recorded for this chat.
    Voice {
        chat_id: i64,
        topic: Option<i32>,
        take: Take,
    },
    /// Open this bot's web app in the browser, signed in as you.
    OpenWebApp {
        chat_id: i64,
        topic: Option<i32>,
        bot: i64,
        url: String,
    },
    /// Delete this scheduled message of chat `chat_id`, unsent.
    CancelScheduled {
        chat_id: i64,
        row: schedule::Scheduled,
    },
    /// Send this scheduled message of chat `chat_id` now.
    SendScheduled {
        chat_id: i64,
        row: schedule::Scheduled,
        /// The lines shown about what else goes out
        /// ([`schedule::ScheduledMenu::goes_along`]).
        along: Vec<&'static str>,
    },
}

impl Confirmed {
    /// The scheduled message it's about, as it was named, and its chat.
    fn scheduled(&mut self) -> Option<(i64, &mut schedule::Scheduled)> {
        match self {
            Confirmed::CancelScheduled { chat_id, row }
            | Confirmed::SendScheduled { chat_id, row, .. } => Some((*chat_id, row)),
            _ => None,
        }
    }

    /// If it's about a scheduled message, `menu` lists that as it was named,
    /// and no more would go out with it than was said.
    fn still_scheduled(&self, menu: Option<&schedule::ScheduledMenu>) -> bool {
        let lists = |chat_id, row| menu.is_some_and(|m| m.still_lists(chat_id, row));
        match self {
            Confirmed::CancelScheduled { chat_id, row } => lists(*chat_id, row),
            Confirmed::SendScheduled {
                chat_id,
                row,
                along,
            } => {
                lists(*chat_id, row)
                    && menu.is_some_and(|m| m.goes_along(row).iter().all(|l| along.contains(l)))
            }
            _ => true,
        }
    }

    /// How many of its [`Confirm`]'s lines, from the first, hold words from
    /// elsewhere, such as a name or a link, so long ones are cut. The rest
    /// are tuigram's own warnings, which never are.
    pub fn lines_from_elsewhere(&self) -> usize {
        match self {
            Confirmed::OpenFile(_) | Confirmed::Edit { .. } | Confirmed::Logout => 0,
            // What its text says, and its address.
            Confirmed::OpenLink(_) => 2,
            Confirmed::Join { .. }
            | Confirmed::JoinLink { .. }
            | Confirmed::Leave(_)
            | Confirmed::ReadChat { .. }
            | Confirmed::ReadForum { .. }
            | Confirmed::StartSecret { .. }
            | Confirmed::EndSecret { .. }
            | Confirmed::UseProxy(_)
            | Confirmed::NoProxy
            | Confirmed::Voice { .. }
            | Confirmed::OpenWebApp { .. }
            | Confirmed::CancelScheduled { .. }
            | Confirmed::SendScheduled { .. } => 1,
        }
    }

    /// What `y` does, for the key hints.
    pub fn verb(&self) -> &'static str {
        match self {
            Confirmed::OpenFile(_) | Confirmed::OpenLink(_) | Confirmed::OpenWebApp { .. } => {
                lang::t("open")
            }
            Confirmed::Edit { .. } => lang::t("edit"),
            // Joining a channel is subscribing to it, in Russian too.
            Confirmed::Join { channel: true, .. } | Confirmed::JoinLink { channel: true, .. } => {
                lang::tc("channel", "join")
            }
            Confirmed::Join { .. } | Confirmed::JoinLink { .. } => lang::t("join"),
            Confirmed::Leave(_) => lang::t("leave"),
            Confirmed::ReadChat { .. } | Confirmed::ReadForum { .. } => lang::t("mark it read"),
            Confirmed::Logout => lang::t("log out"),
            Confirmed::StartSecret { .. } => lang::t("start it"),
            Confirmed::EndSecret { .. } => lang::t("end it"),
            Confirmed::UseProxy(_) => lang::t("use it"),
            Confirmed::NoProxy => lang::t("connect directly"),
            Confirmed::Voice { .. } => lang::t("send"),
            Confirmed::CancelScheduled { .. } => lang::t("delete it"),
            Confirmed::SendScheduled { .. } => lang::t("send it now"),
        }
    }
}

/// File types that open in a viewer or player, never as a program. Anything
/// else asks first: `.exe`, `.bat`, `.command`, `.jar`, `.terminal`, `.html`
/// and many more can run code when opened.
const SAFE_TO_OPEN: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "avif", "bmp", "tif", "tiff", "mp4",
    "m4v", "mov", "mkv", "webm", "avi", "3gp", "mpg", "mpeg", "mp3", "m4a", "aac", "ogg", "oga",
    "opus", "wav", "flac", "pdf", "txt", "md", "epub", "docx", "xlsx", "pptx", "odt", "ods", "odp",
    "zip", "rar", "7z", "tar", "gz", "tgz",
];

/// The message holds media its sender wants seen only while it's open: its
/// timer starts once it's opened, so it isn't handed to another app, which
/// would keep it.
fn opens_once(msg: &crate::messages::Msg) -> bool {
    msg.destruct.is_some_and(|d| d.on_open)
}

/// Your place in a channel lets you post in it: its owner, or an admin
/// given the right to.
fn posts_in_channel(status: &ChatMemberStatus) -> bool {
    match status {
        ChatMemberStatus::Creator(_) => true,
        ChatMemberStatus::Administrator(admin) => admin.rights.can_post_messages,
        _ => false,
    }
}

/// The file Enter may open from `msg`. Media seen only while open (a voice
/// message whose timer starts once it's played) isn't handed to another
/// app, which would keep it; a voice message tuigram plays itself is fine.
pub(crate) fn openable_file(msg: &crate::messages::Msg) -> Option<&MediaFile> {
    msg.file
        .as_ref()
        .filter(|_| !opens_once(msg) || msg.voice.is_some())
}

/// Opening message `id`'s `file`: its voice plays here, its photo shows in
/// the viewer, anything else opens in its app.
fn file_target(chat_id: i64, id: i64, msg: &crate::messages::Msg, file: MediaFile) -> Target {
    if msg.voice.as_ref().is_some_and(|v| v.file_id == file.id) {
        Target::Voice {
            chat_id,
            message_id: id,
            file,
        }
    } else if msg.photo.as_ref().is_some_and(|p| p.file_id == file.id) {
        Target::Photo {
            chat_id,
            message_id: id,
            file,
        }
    } else if msg.video.as_ref().is_some_and(|v| v.file_id == file.id) {
        Target::Video {
            chat_id,
            message_id: id,
            file,
        }
    } else {
        Target::File(file)
    }
}

/// Whether a file opens in a viewer or player, never as a program; see
/// [`SAFE_TO_OPEN`].
fn safe_to_open(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| SAFE_TO_OPEN.contains(&e.to_ascii_lowercase().as_str()))
}

/// What picking from a [`PickMenu`] does.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    Open,
    Copy,
}

/// Menu for picking what to open or copy when a message holds several things.
pub struct PickMenu {
    pub action: MenuAction,
    pub targets: Vec<Target>,
    pub selected: usize,
}

/// A bot's alert, answering a button: shown until Enter or Esc.
pub struct Notice {
    /// The button's words.
    pub title: String,
    pub text: String,
    /// The link that came with it, which asks once the alert is closed.
    pub link: Option<Link>,
}

/// A note in the corner that something worked, gone after [`TOAST_TIME`].
pub struct Toast {
    pub title: String,
    /// What it was about, e.g. what got copied.
    pub detail: String,
    /// When it came up, to slide in from the right.
    pub shown: Instant,
    pub until: Instant,
}

/// One way to delete a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteChoice {
    Everyone,
    OnlyMe,
}

impl DeleteChoice {
    pub fn label(self) -> &'static str {
        match self {
            DeleteChoice::Everyone => lang::t("Delete for everyone"),
            DeleteChoice::OnlyMe => lang::t("Delete for me"),
        }
    }
}

/// The `d` popup, confirming which message goes and for whom.
pub struct DeleteMenu {
    /// The chat the message is in, and the message.
    pub chat_id: i64,
    pub message_id: i64,
    /// The message on one line, so it's clear which one is deleted.
    pub snippet: String,
    /// What TDLib allows, for everyone first as Telegram lists it. Empty
    /// until TDLib answers.
    pub choices: Vec<DeleteChoice>,
    pub selected: usize,
}

impl DeleteMenu {
    pub fn set_allowed(&mut self, deletable: Deletable) {
        self.choices = [
            (deletable.for_everyone, DeleteChoice::Everyone),
            (deletable.for_me, DeleteChoice::OnlyMe),
        ]
        .into_iter()
        .filter_map(|(allowed, choice)| allowed.then_some(choice))
        .collect();
        // The cursor starts on the choice that's easy to live with, as in
        // Telegram, and also lands there if keys typed while TDLib was still
        // answering went nowhere.
        self.selected = self
            .choices
            .iter()
            .position(|&c| c == DeleteChoice::OnlyMe)
            .unwrap_or(0);
    }
}

/// The tabs of the `?` popup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelpTab {
    Shortcuts,
    Settings,
}

/// The `?` popup: every keyboard shortcut, and the settings. On the settings
/// tab, Enter or Space ticks a checkbox (notifications, gaps in the chat list
/// and in message blocks, Normal mode after sending, taking secret chats, the
/// sound while focused too),
/// picks the sound for new messages, which plays it, or picks a theme, and
/// saves it at once.
pub struct SettingsMenu {
    pub tab: HelpTab,
    /// First row shown on the shortcuts tab. Drawing keeps it in range.
    pub scroll: usize,
    /// Row on the settings tab: one of the checkboxes, then the sounds from
    /// [`SettingsMenu::SOUNDS`] on and the themes from
    /// [`SettingsMenu::themes`] on.
    pub selected: usize,
    /// First line shown on the settings tab. Drawing moves it to show the
    /// selected row.
    pub settings_scroll: usize,
    /// How notifications went out when the popup opened, so turning them
    /// off and on again keeps the way, e.g. "bell".
    pub saved_notifications: Notifications,
    /// What's typed after `/`, which both tabs list only matches of; `None`
    /// when not searching.
    pub query: Option<String>,
    /// Where its tabs and rows were drawn last frame, for the mouse.
    pub drawn: crate::mouse::Popup,
}

impl SettingsMenu {
    /// The first of the interface language rows, one per [`crate::lang::Lang::ALL`].
    pub const LANGUAGE: usize = 0;
    /// The notifications row.
    pub const NOTIFICATIONS: usize = Self::LANGUAGE + crate::lang::Lang::ALL.len();
    /// The "what notifications show" row.
    pub const NOTIFY_TEXT: usize = Self::NOTIFICATIONS + 1;
    /// The "gap between chats" row.
    pub const CHAT_GAPS: usize = Self::NOTIFY_TEXT + 1;
    /// The "unread chats first" row.
    pub const UNREAD_FIRST: usize = Self::CHAT_GAPS + 1;
    /// The "chat list on the right" row.
    pub const LIST_RIGHT: usize = Self::UNREAD_FIRST + 1;
    /// The "gap between messages" row.
    pub const BLOCK_GAPS: usize = Self::LIST_RIGHT + 1;
    /// The "video message size on Space" row.
    pub const VIDEO_SIZE: usize = Self::BLOCK_GAPS + 1;
    /// The "comments in a popup" row.
    pub const COMMENTS_POPUP: usize = Self::VIDEO_SIZE + 1;
    /// The "round corners" row.
    pub const CORNERS: usize = Self::COMMENTS_POPUP + 1;
    /// The "round pills, with a Nerd Font" row.
    pub const PILLS: usize = Self::CORNERS + 1;
    /// The "animations" row.
    pub const ANIMATIONS: usize = Self::PILLS + 1;
    /// The "Normal mode after sending" row.
    pub const AFTER_SEND: usize = Self::ANIMATIONS + 1;
    /// The "wrap long lines in the composer" row.
    pub const WRAP_COMPOSER: usize = Self::AFTER_SEND + 1;
    /// The "take secret chats others start" row.
    pub const SECRET_CHATS: usize = Self::WRAP_COMPOSER + 1;
    /// The "sound while focused too" row, first under the sound's heading.
    pub const SOUND_FOCUSED: usize = Self::SECRET_CHATS + 1;
    /// The "no sound" row, the first of the sounds: the built-in ones and
    /// the user's follow it.
    pub const SOUNDS: usize = Self::SOUND_FOCUSED + 1;

    /// The first theme's row, after the sounds. The themes come last, since
    /// the user's own can make a long list.
    pub fn themes(sounds: &Sounds) -> usize {
        Self::SOUNDS + 1 + sounds.list.len()
    }

    /// Opens on `tab` with the cursor on the first setting.
    pub fn new(tab: HelpTab, settings: &Settings) -> Self {
        Self {
            tab,
            scroll: 0,
            selected: 0,
            settings_scroll: 0,
            saved_notifications: settings.notifications,
            query: None,
            drawn: crate::mouse::Popup::default(),
        }
    }

    /// The rows the settings tab lists: all, or those whose heading and
    /// label have the words searched for.
    pub fn listed(&self, labels: &[(&str, String)]) -> Vec<usize> {
        let query = self.query.as_deref().unwrap_or_default();
        let found = |(heading, label): &(&str, String)| {
            search::has_words(&format!("{heading} {label}"), query)
        };
        (0..labels.len()).filter(|&i| found(&labels[i])).collect()
    }

    /// Most a search holds: a long paste would be looked for in every row
    /// on every frame.
    pub const MAX_QUERY: usize = 100;

    /// Adds `text` to the search, as far as it has room.
    fn search_for(&mut self, text: &str) {
        if let Some(query) = self.query.as_mut() {
            let room = Self::MAX_QUERY.saturating_sub(query.chars().count());
            query.extend(text.chars().take(room));
        }
    }

    /// Ends the search; the shortcuts' scroll was counted in what it found.
    fn end_search(&mut self) {
        self.query = None;
        self.scroll = 0;
    }
}

/// Places Ctrl-o and Ctrl-i go back to at most.
const MAX_JUMPS: usize = 100;

/// A place to come back to: a chat (and a forum's topic), and the message
/// the cursor was on (`None` for the newest, following new ones).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Jump {
    pub chat_id: i64,
    pub topic: Option<i32>,
    pub message_id: Option<i64>,
}

/// Where Ctrl-o goes back to and Ctrl-i forward to again, as vim's jump
/// list: chats you left for another, and replies `gd` left.
#[derive(Default)]
pub struct Jumps {
    back: Vec<Jump>,
    forward: Vec<Jump>,
}

impl Jumps {
    /// Leaving `from` for somewhere new: Ctrl-o comes back to it, and the
    /// places Ctrl-o had come back from are forgotten.
    pub fn leave(&mut self, from: Jump) {
        self.forward.clear();
        if self.back.last() != Some(&from) {
            self.back.push(from);
        }
        if self.back.len() > MAX_JUMPS {
            self.back.remove(0);
        }
    }

    /// Ctrl-o (`back`) or Ctrl-i: where to go from `here`, which the other
    /// one then comes back to.
    fn go(&mut self, back: bool, here: Option<Jump>) -> Option<Jump> {
        let (from, to) = if back {
            (&mut self.back, &mut self.forward)
        } else {
            (&mut self.forward, &mut self.back)
        };
        let next = from.pop()?;
        to.extend(here);
        Some(next)
    }

    /// Ctrl-o has somewhere to go.
    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    /// Ctrl-i has somewhere to go.
    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }
}

/// What the status bar prompt is for: a `/` search through chat titles or the
/// open chat's messages, a `:` command, or the path of a file to attach (`a`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    Chats,
    Messages,
    Command,
    Attach,
    /// `:proxy`: the link of the proxy to connect through.
    Proxy,
    /// `:schedule`: when to send what the composer holds.
    Schedule,
    /// `:poll`: a line of the poll being made.
    Poll(PollStep),
}

/// The prompt in the status bar. Searching chats filters the list as you
/// type; searching messages asks TDLib on Enter, and so does a command.
pub struct Prompt {
    pub kind: PromptKind,
    pub input: TextArea<'static>,
    /// What the last Tab found in the attach prompt, when it was more than
    /// one name. Typing clears it.
    pub completions: Vec<String>,
    /// In the `:` prompt, Tab goes through the commands that start with
    /// what was typed: this is what was typed, and which of them Tab put
    /// in. Typing clears it.
    pub tabbed: Option<(String, usize)>,
    /// The chat filter and cursor from before, which Esc puts back.
    previous_filter: String,
    previous_selected: Option<i64>,
    /// `:poll`: what's gathered so far, kept between the wizard's prompts.
    poll: Option<PollDraft>,
}

impl Prompt {
    pub fn query(&self) -> String {
        self.input.lines().concat()
    }

    /// What was typed before the Tabs that went through completions.
    fn typed(&self) -> String {
        match &self.tabbed {
            Some((typed, _)) => typed.clone(),
            None => self.query(),
        }
    }

    /// Tab (`step` 1) or Shift-Tab (-1): puts in the next or previous of
    /// `options`, the ways to finish what was typed, round the end, as vim
    /// does. Enter still runs it.
    fn tab(&mut self, step: isize, typed: String, options: Vec<String>) {
        let at = self.tabbed.take().map(|(_, at)| at);
        let count = options.len() as isize;
        if count == 0 {
            return;
        }
        let next = match at {
            Some(at) => (at as isize + step).rem_euclid(count),
            None if step > 0 => 0,
            None => count - 1,
        } as usize;
        self.input = prompt_input(&options[next]);
        self.tabbed = Some((typed, next));
    }

    /// Tab in the `:` prompt: the commands that start with what was typed.
    fn complete_command(&mut self, step: isize) {
        let typed = self.typed();
        let options = Command::ALL
            .into_iter()
            .map(Command::name)
            .filter(|name| name.starts_with(typed.trim()))
            .map(String::from)
            .collect();
        self.tab(step, typed, options);
    }
}

/// A chat being looked up to open, with `s` or from a t.me link.
pub struct Finding {
    /// What's looked up (a username, a link, a contact's name), for the
    /// status bar and to match TDLib's answer.
    pub request: String,
    /// The link in a message it came from, which a browser opens instead
    /// if tuigram can't.
    pub link: Option<Link>,
}

impl Finding {
    fn new(request: &str) -> Self {
        Self {
            request: request.to_string(),
            link: None,
        }
    }
}

/// What `:` runs. There are no abbreviations: only the full name runs, so a
/// typo can't log you out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Info,
    Key,
    Leave,
    Logout,
    Poll,
    Proxy,
    Schedule,
    Scheduled,
    Secret,
    Timer,
}

impl Command {
    pub const ALL: [Command; 10] = [
        Command::Info,
        Command::Key,
        Command::Leave,
        Command::Logout,
        Command::Poll,
        Command::Proxy,
        Command::Schedule,
        Command::Scheduled,
        Command::Secret,
        Command::Timer,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Command::Info => "info",
            Command::Key => "key",
            Command::Leave => "leave",
            Command::Logout => "logout",
            Command::Poll => "poll",
            Command::Proxy => "proxy",
            Command::Schedule => "schedule",
            Command::Scheduled => "scheduled",
            Command::Secret => "secret",
            Command::Timer => "timer",
        }
    }

    pub fn about(self) -> &'static str {
        match self {
            Command::Info => lang::t("Show what this chat is, and who's in it (also I)"),
            Command::Key => lang::t("Show a secret chat's key, to compare with the other person's"),
            Command::Leave => {
                lang::t("Leave this group or channel, or end a secret chat (asks first)")
            }
            Command::Logout => lang::t("Log out of Telegram on this computer (asks first)"),
            Command::Poll => lang::t("Make a poll in this chat: question, answers, flags"),
            Command::Proxy => {
                lang::t("Connect through a proxy where Telegram is blocked, or directly")
            }
            Command::Schedule => lang::t("Send what's written later, at a time you set"),
            Command::Scheduled => {
                lang::t("Messages waiting to be sent: cancel one, or send it now")
            }
            Command::Secret => lang::t("Start a secret chat with this person (asks first)"),
            Command::Timer => lang::t("Set how long messages in a secret chat last once seen"),
        }
    }

    pub fn parse(text: &str) -> Option<Command> {
        Command::ALL.into_iter().find(|c| c.name() == text)
    }
}

/// Ctrl-r's resize mode: the pane whose edge `h` and `l` move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resizing {
    /// The chat list, in percent of the window.
    List,
    /// A forum's topics pane, in columns.
    Topics,
}

/// The two panes of messages: the chat open, and a channel post's comments
/// beside it. Each is an [`OpenChat`], its composer under it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    Chat,
    Comments,
}

impl Pane {
    /// Normal mode in it.
    pub fn reading(self) -> Focus {
        match self {
            Pane::Chat => Focus::Messages,
            Pane::Comments => Focus::Comments,
        }
    }

    /// Insert mode in its composer.
    pub fn writing(self) -> Focus {
        match self {
            Pane::Chat => Focus::Input,
            Pane::Comments => Focus::CommentInput,
        }
    }
}

/// Where a chat's cursor and view are, or are on their way to: the message
/// under it, the one the wheel left it part way down, the top, and the page
/// loading.
type MessageView = (Option<i64>, Option<i64>, Option<ScrollAnchor>, Option<Page>);
/// What `gm`, `ge` and the like wait for, in which chat, or topic.
type MentionAwaited = ((i64, Option<i32>), Mentions);

/// Where keys go. `Input` and `CommentInput` are Insert mode; the others
/// are Normal mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Chats,
    /// A forum's topics, in the pane between the chats and the messages.
    Topics,
    Messages,
    /// A channel post's comments, in the pane beside its messages.
    Comments,
    Input,
    /// Insert mode in the comments' own box.
    CommentInput,
}

impl Focus {
    /// Insert mode: a composer has the keys, the chat's or the comments'.
    pub fn is_insert(self) -> bool {
        matches!(self, Focus::Input | Focus::CommentInput)
    }

    /// The comments have the keys, to read them or to write in their box.
    pub fn in_comments(self) -> bool {
        matches!(self, Focus::Comments | Focus::CommentInput)
    }
}

/// A forum read topic by topic after `R` in the chat list: the page of
/// topics still owed and the offset it was asked at, plus the topics whose
/// newest message the page didn't say — `GetForumTopics` leaves it null,
/// and only `getForumTopic` loads it. Those are asked for a few at a time
/// ([`FORUM_READ_ASKS`]). The read ends when all of them run dry.
pub struct ForumRead {
    pub chat_id: i64,
    page: Option<(u32, topics::Offset)>,
    /// Topics asked for, whose answers are owed.
    topics: HashSet<(i64, i32)>,
    /// Topics still to ask for.
    waiting: VecDeque<i32>,
}

/// The most topics a forum read asks TDLib about at once: a forum can
/// have thousands, each a request to Telegram.
const FORUM_READ_ASKS: usize = 8;

pub struct App {
    tg: Tg,
    pub screen: Screen,
    pub focus: Focus,
    pub chats: Chats,
    /// Display names by user id, for message senders in groups.
    pub users: HashMap<i64, String>,
    /// Selected chat id, not index, so the cursor stays put when chats reorder.
    pub selected: Option<i64>,
    pub open: Option<OpenChat>,
    /// The forum open, whose topics show in a pane of their own; `open`
    /// is then one of its topics, if any.
    pub forum: Option<Forum>,
    /// A forum read topic by topic after `R` in the chat list, until TDLib
    /// has answered every page and every topic it had to ask about.
    read_forum: Option<ForumRead>,
    pub images: Images,
    /// Plays voice messages.
    pub player: Player,
    /// A voice message being recorded for the chat it was started in;
    /// `V` starts and stops it.
    pub recording: Option<Recording>,
    /// Files being downloaded to open in their default app when done.
    pub opening: HashSet<i32>,
    /// Files being downloaded to show in the file manager when done.
    pub revealing: HashSet<i32>,
    clipboard: Clipboard,
    /// Files being downloaded to copy when done, by file id.
    pub copying: HashMap<i32, MediaFile>,
    /// Copies asked for, counted: a photo still decoding for an older one
    /// isn't copied.
    copies: u64,
    /// The clipboard is being read for `p`.
    pub pasting: bool,
    pub toast: Option<Toast>,
    /// Shown over everything when Enter or `y` finds several things.
    pub menu: Option<PickMenu>,
    pub delete_menu: Option<DeleteMenu>,
    pub react_menu: Option<ReactMenu>,
    /// Enter on a poll: its answers to vote for.
    pub vote_menu: Option<VoteMenu>,
    /// Enter on a bot's message with buttons: them, to press.
    pub button_menu: Option<ButtonMenu>,
    /// A bot's alert, answering a button.
    pub notice: Option<Notice>,
    /// `P`: how to pin the message under the cursor.
    pub pin_menu: Option<PinMenu>,
    /// `gp`: the chat's pinned messages, to go to.
    pub pinned_menu: Option<PinnedMenu>,
    /// `:scheduled`: the messages waiting to be sent in the open chat, or in
    /// all of a forum.
    pub scheduled_menu: Option<schedule::ScheduledMenu>,
    /// The number of the latest `:scheduled` list asked for, across popups.
    scheduled_asked: u32,
    /// Scheduled messages being sent now, by chat: until TDLib answers, their
    /// rows, and those of what may go with them, take no keys.
    sending_scheduled: Vec<(i64, schedule::Scheduled)>,
    /// The media browser a `/` search with `has:` opens.
    pub media_menu: Option<MediaMenu>,
    /// Columns in the media browser's grid of previews; `-` and `=`
    /// change them (search::GRID_MIN_COLUMNS..=GRID_MAX_COLUMNS), kept
    /// between its windows.
    pub media_columns: usize,
    /// `:timer`: how long messages in a secret chat last.
    pub timer_menu: Option<TimerMenu>,
    /// `:key`: a secret chat's key, to compare.
    pub key_view: Option<KeyView>,
    /// Enter on a photo: it, as big as the window allows.
    pub photo_view: Option<PhotoView>,
    /// Enter on a video message: it plays in the terminal.
    pub video_view: Option<VideoView>,
    /// Space on a video message: it plays where its thumbnail is.
    pub inline_video: Option<Inline>,
    /// Where the panes and their rows are, for the mouse: the ui fills it
    /// every frame.
    pub mouse: crate::mouse::Map,
    /// The decoder thread's word reaches the app through here.
    video_tx: UnboundedSender<VideoEvent>,
    /// Where what became of showing a file in the file manager comes back.
    /// None until [`App::run`], so tests and the demo bring up no windows.
    reveal_tx: Option<UnboundedSender<std::io::Result<()>>>,
    /// `I`: what a chat is, and who's in it.
    pub chat_info: Option<ChatInfo>,
    /// Who has seen a message of yours, in a group (`gs`).
    pub seen: Option<SeenBy>,
    /// The message `gs` asked the read time of, in a chat with one person,
    /// by chat, id and request, until it's said.
    asking_read: Option<(i64, i64, u32)>,
    /// Each `gs` asked, counted so an answer to an earlier one is dropped.
    seen_asked: u32,
    /// Who reacted to a message (`gr`).
    pub who_reacted: Option<crate::who_reacted::WhoReacted>,
    /// Pages of who reacted asked for, counted so an answer to an earlier
    /// one, or for another tab, is dropped.
    who_reacted_asked: u32,
    /// `v`: a message's text, to select part of it and copy that.
    pub text_select: Option<TextSelect>,
    /// `f` to forward a message, or `s` to find a chat to open.
    pub picker: Option<ChatPicker>,
    /// A chat being looked up to open. Opening another chat meanwhile
    /// drops the answer.
    pub finding: Option<Finding>,
    /// When you agreed to open the web app Telegram is getting ready. Esc,
    /// leaving its chat, or another one meanwhile, drops the answer.
    pub opening_web_app: Option<SystemTime>,
    /// The launch of the web app opened last, which TDLib keeps alive.
    web_app: Option<i64>,
    /// Suggestions for the `@name` or `:emoji` being typed; only in Insert
    /// mode.
    pub completion: Option<Completion>,
    /// Opened with Tab while writing; only open in Insert mode.
    pub stickers: Option<StickerPanel>,
    /// In resize mode (Ctrl-r): which pane `h` and `l` resize, and its
    /// width before, which Esc puts back.
    pub resizing: Option<Resizing>,
    pub confirm: Option<Confirm>,
    pub settings: Settings,
    settings_path: PathBuf,
    /// Every theme, read again whenever `?` opens, so changes to a file show.
    pub themes: Themes,
    /// Every sound for new messages, read again whenever `?` opens.
    pub sounds: Sounds,
    /// The sound for new messages, ready to play; `None` for none.
    sound: Option<Arc<[i16]>>,
    /// What `sound` was made from, so opening `?` decodes it again only if
    /// its file changed.
    sound_stamp: Option<Stamp>,
    /// When the sound for new messages last played, for [`RING_GAP`].
    rang_at: Option<Instant>,
    /// tuigram runs over SSH, so its sound would play on the other computer.
    /// `images` is told too, at the start; tests set both with `set_over_ssh`.
    pub over_ssh: bool,
    /// Pepper's player, where video messages play through it (see
    /// [`crate::pepper`]): never over SSH, nor in tests.
    pub pepper: Option<PathBuf>,
    /// The colors of the theme in use.
    pub colors: Colors,
    /// Corners are drawn round (`Settings.corners`, `Auto` decided).
    pub rounded: bool,
    /// You have Telegram Premium, so Premium stickers can be sent.
    premium: bool,
    /// API credentials from the environment, which win over saved ones.
    env_keys: Option<ApiKeys>,
    /// The key TDLib has; `None` until it gets one.
    keys_source: Option<KeySource>,
    /// Telegram refused the built-in key, so it isn't offered to TDLib again.
    built_in_rejected: bool,
    pub settings_menu: Option<SettingsMenu>,
    /// Shown in the status bar while typing a `/` search.
    pub prompt: Option<Prompt>,
    /// Pages of forum topics asked for, counted, so an answer from an
    /// earlier visit to a forum can't pass for the visit now.
    topics_asked: u32,
    /// Chat lists with a `loadChats` call on its way.
    loading_lists: HashSet<List>,
    /// Chat lists with every chat loaded.
    loaded_lists: HashSet<List>,
    /// Chat lists loaded in the background until every chat is in, since
    /// unread chats go first wherever Telegram has them: the main list, and
    /// the folders shown.
    wanted_lists: HashSet<List>,
    /// Where Ctrl-o and Ctrl-i go.
    pub jumps: Jumps,
    /// Last error, shown in the status bar until the next key press.
    pub status: Option<String>,
    /// What TDLib's connection to Telegram is doing, while it isn't
    /// working, e.g. "Connecting…", in English: put in the language set
    /// where it's shown, so a switch says it in the new one.
    pub connection: Option<&'static str>,
    /// Proxy changes TDLib hasn't answered yet, by their number.
    proxy_changes: BTreeMap<u64, ProxyChange>,
    /// First `g` of `gg` was pressed.
    pending_g: bool,
    /// The message whose link `Y` asked for, by chat and id, until it comes.
    linking: Option<(i64, i64)>,
    /// A channel post's comments, over the messages (`c`).
    pub comments: Option<crate::comments::Comments>,
    /// What was left written in a post's comments as they closed, by post,
    /// for `c` on it again: they keep no drafts on Telegram.
    comment_drafts: HashMap<(i64, i64), String>,
    /// Set once quitting started; we exit at this time even if TDLib never answers.
    pub quit_deadline: Option<Instant>,
    /// The terminal window has focus. Terminals that don't report focus
    /// changes leave this on.
    terminal_focused: bool,
    /// The terminal has reported a focus change, so `terminal_focused` can
    /// be trusted.
    focus_reported: bool,
    /// The last key press or paste, or the window getting focus.
    last_input: Instant,
    /// The same moment by the wall clock. `Instant` stops while the computer
    /// sleeps, so after a wake only this one shows how long you were away.
    last_input_wall: SystemTime,
    /// What TDLib was last told: shown as online to others.
    online: bool,
    /// Where TDLib was last told you're typing (a chat, and its forum topic
    /// or comments thread), and when. `None` once it was told you stopped.
    typing: Option<((i64, Option<Topic>), Instant)>,
    /// Tells the user about new messages while they're away from tuigram.
    notifier: Notifier,
    /// How notifications reach this terminal (never `Auto`).
    notify_with: Notifications,
    /// Inside tmux, which passes codes on only when they're wrapped.
    in_tmux: bool,
    /// Inside tmux with kitty's protocol, the clients showing the session
    /// (`tmux::clients`): images go again once one comes that wasn't there.
    tmux_clients: Option<tmux::Clients>,
    /// The one kind of terminal they were when tuigram started, which the
    /// terminal query reached (`tmux::Clients::kind`).
    tmux_asked: Option<String>,
    /// When to ask tmux for those clients again, after a resize.
    tmux_check_at: Option<Instant>,
    /// Counts notifications sent, to tell them apart.
    notifications_sent: u64,
    /// Messages from before this (unix time) aren't announced: they came in
    /// while tuigram wasn't running.
    notify_since: i32,
    /// Unmuted chats with unread messages, shown in the window title.
    unread_chats: i32,
    /// The message whose photo, shown only while open, the last frame
    /// showed.
    shown_viewing: Option<i64>,
    /// The photo the last frame showed in the viewer, by file id, the size
    /// it was zoomed to, and its size in pixels, which an image sent as a
    /// file has only once it's decoded.
    shown_in_viewer: Option<(i32, Option<usize>, (u32, u32))>,
    /// The media grid the last frame showed, by its page and columns, when
    /// the terminal can draw it (Images::draws_photos).
    shown_media_grid: Option<(usize, usize)>,
    /// Where the last frame showed comments ([`App::comments_shown`]): their
    /// coming, going, post or place moves pictures beside or under them.
    shown_comments: Option<((i64, i64), bool, bool)>,
    /// The terminal's cells changed size in pixels, so the next frame is
    /// drawn on a cleared screen: sixel and iTerm2 pictures drawn the old
    /// size would stay on it.
    cells_resized: bool,
    /// When what's animated started (`Settings.animations`).
    pub motion: Motion,
    /// TDLib is logging out (`:logout`, the session ended elsewhere, or
    /// leaving a QR login), and a new client takes over once it has closed.
    relogin: bool,
    exit: bool,
}

impl App {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        tg: Tg,
        mut images: Images,
        player: Player,
        clipboard: Clipboard,
        settings: Settings,
        settings_path: PathBuf,
        env_keys: Option<ApiKeys>,
        video_tx: UnboundedSender<VideoEvent>,
        over_ssh: bool,
    ) -> Self {
        images.send_fewer_pixels(over_ssh);
        crate::lang::set(settings.lang());
        let mut chats = Chats::default();
        chats.set_highlighted(&settings.highlighted_chats);
        chats.set_unread_first(settings.unread_first);
        let notify_with = settings
            .notifications
            .resolve(|name| std::env::var(name).ok());
        let rounded = settings.corners.rounded(|name| std::env::var(name).ok());
        let mut app = Self {
            tg,
            screen: login_screen(LoginStep::Connecting),
            focus: Focus::Chats,
            chats,
            users: HashMap::new(),
            selected: None,
            open: None,
            forum: None,
            read_forum: None,
            images,
            player,
            recording: None,
            opening: HashSet::new(),
            revealing: HashSet::new(),
            clipboard,
            copying: HashMap::new(),
            copies: 0,
            pasting: false,
            toast: None,
            menu: None,
            delete_menu: None,
            react_menu: None,
            vote_menu: None,
            button_menu: None,
            notice: None,
            pin_menu: None,
            pinned_menu: None,
            scheduled_menu: None,
            scheduled_asked: 0,
            sending_scheduled: Vec::new(),
            media_menu: None,
            media_columns: search::GRID_DEFAULT_COLUMNS,
            timer_menu: None,
            key_view: None,
            photo_view: None,
            video_view: None,
            inline_video: None,
            mouse: crate::mouse::Map::default(),
            video_tx,
            reveal_tx: None,
            chat_info: None,
            seen: None,
            asking_read: None,
            text_select: None,
            picker: None,
            finding: None,
            opening_web_app: None,
            web_app: None,
            completion: None,
            stickers: None,
            resizing: None,
            confirm: None,
            settings,
            themes: Themes::load(&settings_path.with_file_name("themes")),
            sounds: Sounds::load(&settings_path.with_file_name("sounds")),
            sound: None,
            sound_stamp: None,
            rang_at: None,
            over_ssh,
            pepper: (!cfg!(test) && !over_ssh)
                .then(crate::pepper::player)
                .flatten(),
            settings_path,
            colors: Colors::default(),
            rounded,
            premium: false,
            env_keys,
            keys_source: None,
            built_in_rejected: false,
            settings_menu: None,
            prompt: None,
            topics_asked: 0,
            loading_lists: HashSet::new(),
            loaded_lists: HashSet::new(),
            wanted_lists: HashSet::new(),
            jumps: Jumps::default(),
            // Only development builds read `.env`; someone expecting it to
            // pick a separate session should know this one didn't.
            status: config::dotenv_ignored()
                .then(|| lang::t("./.env is ignored: only development builds read it").into()),
            connection: None,
            pending_g: false,
            who_reacted: None,
            who_reacted_asked: 0,
            seen_asked: 0,
            linking: None,
            comments: None,
            comment_drafts: HashMap::new(),
            quit_deadline: None,
            terminal_focused: true,
            focus_reported: false,
            last_input: Instant::now(),
            last_input_wall: SystemTime::now(),
            online: false,
            typing: None,
            notifier: Notifier::default(),
            notify_with,
            in_tmux: std::env::var_os("TMUX").is_some(),
            tmux_clients: None,
            tmux_asked: None,
            tmux_check_at: None,
            notifications_sent: 0,
            notify_since: i32::MAX,
            unread_chats: 0,
            shown_viewing: None,
            shown_in_viewer: None,
            shown_media_grid: None,
            shown_comments: None,
            cells_resized: false,
            motion: Motion::default(),
            relogin: false,
            proxy_changes: BTreeMap::new(),
            exit: false,
        };
        app.use_saved_theme();
        app.use_saved_sound();
        // Recordings of a tuigram that was killed before sending them.
        crate::record::clean_stale(&app.outbox(), SystemTime::now());
        app
    }

    /// Uses the theme the settings name, or the default one, saying why, if
    /// it can't be used: a broken file never leaves the app unreadable. The
    /// setting stays, so fixing the file is enough.
    fn use_saved_theme(&mut self) {
        match self.themes.colors(&self.settings.theme) {
            Ok(colors) => self.colors = colors,
            Err(e) => {
                self.colors = Colors::default();
                self.status = Some(format!("{}{e}", lang::t("Theme not used: ")));
            }
        }
    }

    /// Gets the sound for new messages the settings name ready to play, or
    /// says why it can't be, leaving none. The setting stays, so fixing the
    /// file is enough. One already decoded is kept unless its file changed:
    /// a long one takes a moment, on the thread that draws.
    fn use_saved_sound(&mut self) {
        let Some(id) = &self.settings.notification_sound else {
            (self.sound, self.sound_stamp) = (None, None);
            return;
        };
        let stamp = self.sounds.stamp(id);
        if self.sound.is_some() && stamp.is_some() && stamp == self.sound_stamp {
            return;
        }
        (self.sound, self.sound_stamp) = (None, None);
        match self.sounds.samples(id) {
            Ok(samples) => (self.sound, self.sound_stamp) = (Some(samples), stamp),
            Err(e) => self.status = Some(format!("{}{e}", lang::t("Sound not used: "))),
        }
    }

    /// `tmux_asked`: inside tmux, the one kind of terminal the startup
    /// query reached (`tmux::asked`).
    #[allow(clippy::too_many_arguments)]
    pub async fn run(
        mut self,
        terminal: &mut Terminal,
        tmux_asked: Option<String>,
        mut events: UnboundedReceiver<Tagged>,
        mut image_events: UnboundedReceiver<ImageEvent>,
        mut clipboard: UnboundedReceiver<ClipboardEvent>,
        mut voice_events: UnboundedReceiver<VoiceEvent>,
        mut video_events: UnboundedReceiver<VideoEvent>,
    ) -> Result<()> {
        let mut keys =
            EventStream::new().filter(|event| futures::future::ready(!mouse_moved(event)));
        let mut signals = quit_signals();
        let (reveal_tx, mut reveals) = tokio::sync::mpsc::unbounded_channel();
        self.reveal_tx = Some(reveal_tx);
        // What broke the terminal, if it went away: the app then closes as
        // `q` closes it, without drawing, and returns this.
        let mut failed: Option<anyhow::Error> = None;
        self.asked_in_tmux(tmux_asked);
        // Asked off this thread, before a video sticker asks for it.
        std::thread::spawn(|| crate::video::ffmpeg().is_some());
        std::thread::spawn(|| crate::big_emoji::font().is_some());
        while !self.exit {
            if self
                .toast
                .as_ref()
                .is_some_and(|t| t.until <= Instant::now())
            {
                self.toast = None;
            }
            self.chats.refresh();
            if self
                .selected
                .is_none_or(|id| !self.chats.ids().contains(&id))
            {
                self.selected = self.chats.ids().first().copied();
            }
            self.cover_unseen();
            // Sixel and iTerm2 pictures stay on screen until every cell of
            // them is drawn over, which tmux may skip for blank ones: the
            // viewer's photo once it closes, changes size or makes way for
            // another, and the bubbles' under its blank edges once it opens.
            let viewing = self.open.as_ref().and_then(|o| o.viewing);
            let in_viewer = self.photo_view.as_ref().map(|v| {
                let photo = self.images.measured_photo(&v.photo);
                (v.photo.file_id, v.zoom, (photo.width, photo.height))
            });
            // The media grid's pictures too: its page or columns changing,
            // or it opening or closing, leaves the old ones behind.
            let media_grid = self
                .media_menu
                .as_ref()
                .filter(|m| m.wants_grid() && self.images.draws_photos())
                .map(|m| (m.selected / m.grid_page.max(1), self.media_columns));
            // The comments as this frame will lay them out, not as the last did.
            if let Ok(size) = terminal.size() {
                ui::place_comments(
                    &mut self,
                    ratatui::layout::Rect::new(0, 0, size.width, size.height),
                );
            }
            let comments = self.comments_shown();
            if ((self.shown_viewing.is_some() && viewing != self.shown_viewing)
                || in_viewer != self.shown_in_viewer
                || media_grid != self.shown_media_grid
                || comments != self.shown_comments)
                && self.images.paints_over()
            {
                let _ = terminal.clear();
            }
            self.shown_viewing = viewing;
            self.shown_in_viewer = in_viewer;
            self.shown_media_grid = media_grid;
            self.shown_comments = comments;
            if std::mem::take(&mut self.cells_resized) {
                let _ = terminal.clear();
            }
            self.mark_seen();
            self.update_online();
            self.send_notification();
            if let Some(query) = self
                .picker
                .as_mut()
                .and_then(|p| p.due_search(Instant::now()))
            {
                self.tg.find_chats(query);
            }
            if let Some(chat_id) = self.focused().map(|o| o.chat_id)
                && let Some(query) = self
                    .completion
                    .as_mut()
                    .and_then(|c| c.due_search(Instant::now()))
            {
                self.tg.find_members(chat_id, query);
            }
            if self.tmux_check_at.is_some_and(|at| at <= Instant::now()) {
                self.tmux_check_at = None;
                if self.tmux_client_came() && self.images.terminal_changed() {
                    self.cells_resized = true;
                }
            }
            // Before the frame, which may send images in their place, and
            // like it, not once writing to the terminal failed.
            if failed.is_none() {
                self.images.send_deletions(terminal);
                // Images encoded since the last frame reach the terminal
                // ahead of the frame drawing their placeholders.
                self.images.prime_transmits(terminal);
            }
            // The inline player's `seen` says its bubble was drawn: reset
            // before the frame, checked after it.
            if let Some(inline) = self.inline_video.as_mut() {
                inline.seen = false;
            }
            // A video sticker under the cursor plays; one left behind stops.
            self.update_sticker_focus();
            if failed.is_none()
                && let Err(e) = crate::term::draw(terminal, |frame| ui::draw(frame, &mut self))
            {
                failed = Some(e.into());
                self.hang_up();
            }
            // After it: the images it drew for the first time.
            if failed.is_none() {
                self.images.send_pictures(terminal);
            }
            // And the video frame waiting, over the overlay's blank cells.
            if failed.is_none()
                && let Some(view) = self.video_view.as_mut()
            {
                if let Some(why) = view.error.take() {
                    self.status = Some(format!(
                        "{}{why}",
                        lang::t("Can't play this video message: ")
                    ));
                    self.video_view = None;
                } else {
                    view.send_frame(terminal);
                }
            }
            // The inline player's newest frame goes to the terminal; one
            // whose bubble wasn't drawn this frame is stopped. One still
            // waiting for its download has nothing drawn to see: it stays.
            if failed.is_none() && self.inline_video.is_some() {
                let (seen, started) = self
                    .inline_video
                    .as_ref()
                    .map_or((false, false), |i| (i.seen, i.started()));
                if seen {
                    if let Some(inline) = self.inline_video.as_mut() {
                        inline.resume();
                        inline.send_frame(terminal);
                    }
                } else if started && !self.inline_video.as_mut().is_some_and(Inline::stop_unseen) {
                    self.inline_video = None;
                }
            }
            // Start downloads/encodes for photos the frame showed but didn't have.
            self.images.fetch(&self.tg);
            self.ask_replied();

            let deadline = self.quit_deadline;
            // Wakes up to take the toast down, to go offline when idle, to
            // send notifications that had to wait, to search Telegram once
            // typing in the `s` picker pauses, to count down messages that
            // self-destruct, to follow a voice message playing, and to move
            // what's animated on.
            let countdown = self
                .open
                .as_ref()
                .and_then(|o| o.next_tick(SystemTime::now()))
                .map(|left| Instant::now() + left);
            let playing = self.player.next_tick().map(|soon| Instant::now() + soon);
            // And to count a recording up in the status bar.
            let recording = self
                .recording
                .as_ref()
                .map(|_| Instant::now() + Duration::from_millis(500));
            let open = self.open.as_ref().map(|o| o.chat_id);
            let moving = self.motion.next_frame(Instant::now(), open);
            let sliding = self
                .toast
                .as_ref()
                .filter(|_| self.slides_toast())
                .and_then(|t| motion::toast_frame(t.shown, t.until, Instant::now()));
            // And to cover what's shown only while open, once you're away.
            let away = self
                .open
                .as_ref()
                .filter(|o| o.viewing.is_some())
                .map(|_| self.last_input + self.away_after());
            let wake = [
                countdown,
                playing,
                recording,
                moving,
                sliding,
                away,
                self.toast.as_ref().map(|t| t.until),
                self.online.then_some(self.last_input + IDLE_AFTER),
                self.notifier.next_at(),
                self.picker.as_ref().and_then(ChatPicker::search_at),
                self.completion.as_ref().and_then(Completion::search_at),
                self.tmux_check_at,
                // The status bar stops saying a web app is opening.
                self.web_app_wait().map(|left| Instant::now() + left),
            ]
            .into_iter()
            .flatten()
            .min();
            tokio::select! {
                Some(event) = events.recv() => {
                    self.on_tagged(event);
                    // Drain the backlog so a burst of updates costs one redraw.
                    while let Ok(event) = events.try_recv() {
                        self.on_tagged(event);
                    }
                }
                Some(event) = image_events.recv() => self.images.on_built(event),
                Some(event) = clipboard.recv() => self.on_clipboard(event),
                Some(event) = voice_events.recv() => self.on_voice(event),
                Some(event) = video_events.recv() => self.on_video(event),
                Some(shown) = reveals.recv() => self.on_revealed(shown),
                Some(event) = keys.next(), if failed.is_none() => match event {
                    Ok(event) => self.on_terminal_event(event),
                    Err(e) => {
                        failed = Some(e.into());
                        self.hang_up();
                    }
                },
                Some(()) = signals.recv() => self.hang_up(),
                _ = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => break,
                _ = sleep_until(wake.unwrap_or_else(Instant::now)), if wake.is_some() => {}
                else => break,
            }
            // A recorder whose device went away says so, and is dropped.
            if let Some(why) = self.recording.as_ref().and_then(|r| r.recorder.failed()) {
                self.recording = None;
                self.status = Some(format!("{}{why}", lang::t("Can't record: ")));
            }
        }
        // The terminal would keep the images after tuigram is gone.
        self.images.drop_all();
        if failed.is_none() {
            self.images.send_deletions(terminal);
        }
        match failed {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// The terminal is gone (a closed window, a dropped SSH connection), or
    /// tuigram was told to stop: nobody is reading any more, so nothing more
    /// is marked read, and it quits as `q` does, going offline first.
    fn hang_up(&mut self) {
        self.terminal_focused = false;
        self.focus_reported = true;
        if self.quit_deadline.is_none() {
            self.quit();
        }
    }

    /// Who the startup query reached inside tmux (`tmux::asked`): kitty's
    /// images go compressed only while every terminal showing the pane is of
    /// that one kind, as one of another may not inflate them.
    fn asked_in_tmux(&mut self, tmux_asked: Option<String>) {
        if self.in_tmux && self.images.kitty() {
            self.tmux_clients = tmux::clients();
        }
        self.tmux_asked = tmux_asked;
        // Every terminal showing the pane gets the images: one may have come
        // since the query, or tmux can't say, as when it's another computer's.
        let asked = self.tmux_asked.as_deref();
        if self.images.through_tmux() && !tmux::all_asked(asked, self.tmux_clients.as_ref()) {
            self.images.stop_compressing();
        }
    }

    /// A resize inside tmux may be another client coming to the session,
    /// another terminal, which lacks the images kitty's placeholders name.
    /// One of another kind than was asked at startup may not inflate them
    /// compressed either.
    fn tmux_client_came(&mut self) -> bool {
        if !self.in_tmux || !self.images.kitty() {
            return false;
        }
        let now = tmux::clients();
        if !tmux::all_asked(self.tmux_asked.as_deref(), now.as_ref()) {
            self.images.stop_compressing();
        }
        let Some(now) = now else {
            return false;
        };
        let came = tmux::newcomer(self.tmux_clients.as_ref(), &now);
        self.tmux_clients = Some(now);
        came
    }

    fn on_terminal_event(&mut self, event: Event) {
        if matches!(
            event,
            Event::Key(_) | Event::Paste(_) | Event::FocusGained | Event::Mouse(_)
        ) {
            self.last_input = Instant::now();
            self.last_input_wall = SystemTime::now();
        }
        // A window moved to another screen may have cells of another size
        // in pixels without changing its rows and columns. The terminal
        // then says it was resized, or at least, once it's clicked on,
        // that it has focus.
        if matches!(event, Event::Resize(..) | Event::FocusGained)
            && self.images.measured(images::measure_cells())
        {
            self.cells_resized = true;
        }
        // A client coming resizes the pane or focuses its window; losing focus,
        // it may be hidden: who still shows it is noted before anything's sent.
        if self.in_tmux && self.images.kitty() {
            match event {
                Event::Resize(..) | Event::FocusGained => {
                    self.tmux_check_at = Some(Instant::now() + TMUX_SETTLE);
                }
                Event::FocusLost => self.tmux_check_at = Some(Instant::now()),
                _ => {}
            }
        }
        match event {
            Event::Key(_) | Event::Mouse(_) => {
                let before = self.mention_awaited();
                match event {
                    Event::Key(key) => self.on_key(key),
                    Event::Mouse(mouse) => self.on_mouse(mouse),
                    _ => {}
                }
                self.drop_mention_if_moved(before);
            }
            Event::FocusGained => {
                self.terminal_focused = true;
                self.focus_reported = true;
                // Back at tuigram: what was waiting is on screen.
                self.notifier.clear();
                // And where the keys are, shown by lights round the pane,
                // unless a popup has them.
                if self.settings.animations
                    && matches!(self.screen, Screen::Main)
                    && !self.over_panes()
                {
                    self.motion.focused = Some(Instant::now());
                }
            }
            Event::FocusLost => {
                self.terminal_focused = false;
                self.focus_reported = true;
            }
            Event::Paste(text) if matches!(self.screen, Screen::Login(_)) => {
                if let Screen::Login(login) = &mut self.screen
                    && login.takes_input()
                {
                    login.input.insert_str(text.trim());
                }
            }
            Event::Paste(text) if self.picker.is_some() => {
                // A pasted link or name goes into the search, on one line.
                let text = text::clean(&text).replace(['\n', '\t'], " ");
                if let Some(picker) = self.picker.as_mut() {
                    picker.edit_query(|q| q.push_str(text.trim()), Instant::now());
                }
            }
            Event::Paste(text) if self.prompt.is_some() => {
                if let Some(prompt) = self.prompt.as_mut() {
                    prompt.input.insert_str(text.replace(['\r', '\n'], " "));
                }
                self.on_prompt_edit();
            }
            Event::Paste(text) if self.searching_settings() => {
                let text = text::clean(&text).replace(['\n', '\t'], " ");
                if let Some(menu) = self.settings_menu.as_mut() {
                    menu.search_for(&text);
                }
                self.settings_searched();
            }
            // Files attached and Insert mode under a popup would go out with
            // the next Enter or two, meant for the popup.
            Event::Paste(_) if self.over_comments() => {
                self.status = Some(lang::t("Close what's open to paste").into());
            }
            Event::Paste(text) if self.in_pane() => self.on_paste(text),
            _ => {}
        }
    }

    /// Late events from a client replaced after logging out are dropped: a
    /// download or error from the old session would land in the new one.
    fn on_tagged(&mut self, (client_id, event): Tagged) {
        if client_id == self.tg.client_id() {
            self.on_tg(event);
        }
    }

    fn on_tg(&mut self, event: TgEvent) {
        match event {
            TgEvent::Update(update) => self.on_update(*update),
            TgEvent::ProxyApplied { number, result } => self.on_proxy_applied(number, result),
            // Telegram's own names for refusing the key, whole: tuigram's
            // sentences can quote what was typed, like `@API_ID_bot`.
            TgEvent::Error(message)
                if matches!(
                    message.as_str(),
                    "API_ID_INVALID" | "API_ID_PUBLISHED_FLOOD"
                ) =>
            {
                self.reject_api_keys()
            }
            TgEvent::Error(message) => match &mut self.screen {
                Screen::Login(login) => {
                    login.busy = false;
                    login.error = Some(message);
                }
                Screen::Main => self.status = Some(message),
            },
            TgEvent::ChatsLoaded { list, all, failed } => {
                self.loading_lists.remove(&list);
                if all {
                    self.loaded_lists.insert(list);
                }
                // Unread chats go first wherever Telegram has them, so every
                // chat of a list shown has to be loaded. After an error,
                // scrolling to the end of the list tries again.
                if !failed && self.wanted_lists.contains(&list) {
                    self.load_more_chats(list);
                }
                // A first page of the archive says whether there is one,
                // for its tab.
                if all && list == List::Main {
                    self.load_more_chats(List::Archive);
                }
            }
            TgEvent::History {
                chat_id,
                topic,
                page,
                messages,
            } => self.on_history((chat_id, topic), page, messages),
            TgEvent::Found {
                chat_id,
                topic,
                query,
                found,
            } => self.on_found((chat_id, topic), &query, found),
            TgEvent::CommentThread {
                chat_id,
                message_id,
                thread,
            } => self.on_comment_thread(chat_id, message_id, thread),
            TgEvent::Refused {
                chat_id,
                topic,
                unsent,
                why,
            } => self.give_back((chat_id, topic), *unsent, &why),
            TgEvent::Topics {
                chat_id,
                request,
                page,
            } => {
                // A forum read from the chat list takes the pages it asked
                // for: what arrives is read rather than shown.
                let read_asked = self.read_forum.as_ref().is_some_and(|r| {
                    r.chat_id == chat_id && r.page.is_some_and(|(asked, _)| asked == request)
                });
                if read_asked {
                    self.read_forum_page(chat_id, request, page.as_ref());
                } else if let Some(forum) = self.forum.as_mut().filter(|f| f.chat_id == chat_id) {
                    for id in forum.add_page(request, page.as_ref()) {
                        self.ask_topic(id);
                    }
                    // A forum's topics start with its first page; the cursor
                    // may already be near the end of a short one.
                    self.ask_topics();
                    self.topic_known();
                    self.recount_read_forum();
                }
            }
            TgEvent::Topic {
                chat_id,
                topic_id,
                topic,
            } => {
                // A topic a forum read asked for itself, because its page
                // didn't name the newest message: read up to it now.
                let read_asked = self
                    .read_forum
                    .as_ref()
                    .is_some_and(|r| r.topics.contains(&(chat_id, topic_id)));
                if read_asked {
                    self.read_forum_topic(chat_id, topic_id, topic.as_deref());
                }
                // The pane takes it too if it shows or asked about it; others are
                // left for its pages, which end at one that adds nothing new.
                if let Some(forum) = self
                    .forum
                    .as_mut()
                    .filter(|f| f.chat_id == chat_id && (!read_asked || f.wants(topic_id)))
                {
                    let again = forum.answered(topic_id);
                    if let Some(topic) = topic {
                        forum.upsert(&topic);
                    }
                    if again {
                        self.tg.forum_topic(chat_id, topic_id);
                    }
                    self.topic_known();
                    self.recount_read_forum();
                }
            }
            TgEvent::Replied {
                chat_id,
                message_id,
                replied,
            } => {
                let replied = replied.map(|m| *m);
                for open in self.shown_of(chat_id) {
                    open.set_replied(message_id, replied.clone());
                }
            }
            TgEvent::DraftReply {
                chat_id,
                topic,
                message_id,
                message,
            } => self.on_draft_reply((chat_id, topic), message_id, message.map(|m| *m)),
            TgEvent::Deletable {
                chat_id,
                message_id,
                deletable,
            } => self.on_deletable(chat_id, message_id, deletable),
            TgEvent::Pinned {
                chat_id,
                topic,
                request,
                messages,
            } => self.on_pinned((chat_id, topic), request, messages),
            TgEvent::Scheduled {
                chat_id,
                request,
                messages,
            } => self.on_scheduled(chat_id, request, messages),
            TgEvent::ScheduledSent {
                chat_id,
                message_id,
            } => self.on_scheduled_sent(chat_id, message_id),
            TgEvent::Pinnable {
                chat_id,
                message_id,
                pinnable,
            } => self.on_pinnable(chat_id, message_id, pinnable),
            TgEvent::Editable {
                chat_id,
                message_id,
                editable,
                text,
            } => self.on_editable(chat_id, message_id, editable, text),
            TgEvent::Reactions {
                chat_id,
                message_id,
                available,
            } => self.on_available_reactions(chat_id, message_id, available),
            TgEvent::AddedReactions {
                chat_id,
                request,
                page,
            } => {
                if let Some(list) = self.who_reacted.as_mut().filter(|r| r.chat_id == chat_id) {
                    let (page, refused) = match page {
                        Ok(page) => (Some(page), None),
                        Err(why) => (None, Some(why)),
                    };
                    // By the request alone: the photo it's about may have
                    // lost its reactions, and its place in the list, since.
                    if list.add_page(request, page)
                        && let Some(why) = refused
                    {
                        self.status = Some(why);
                    }
                    // A short page leaves the cursor near its end.
                    self.ask_reacted();
                }
            }
            TgEvent::MessageLink {
                chat_id,
                message_id,
                link,
            } => self.on_message_link(chat_id, message_id, link),
            TgEvent::Seen { request, seen } => self.on_seen(request, seen),
            TgEvent::Stickers { source, stickers } => self.on_stickers(source, stickers),
            TgEvent::StickerSets(sets) => {
                if let Some(panel) = self.stickers.as_mut() {
                    panel.set_sets(sets.unwrap_or_default());
                    self.load_sticker_set();
                }
            }
            TgEvent::StickersFound { query, stickers } => {
                let premium = self.premium;
                if let Some(panel) = self.stickers.as_mut() {
                    // After an error, TDLib's message is in the status bar.
                    let found = stickers::convert(&stickers.unwrap_or_default(), premium);
                    panel.set_found(&query, found);
                }
            }
            TgEvent::Downloaded { file_id, path } => {
                if let Some(open) = self.open.as_mut()
                    && let Some((id, _)) = open.opening.filter(|&(_, f)| f == file_id)
                {
                    open.opening = None;
                    // Not if the cursor left it before it could be seen.
                    if path.is_some() && open.viewing == Some(id) {
                        self.tg.open_content(open.chat_id, id);
                        open.start_timer(id, SystemTime::now());
                    }
                }
                if self.opening.remove(&file_id) {
                    match &path {
                        Some(path) => self.open_downloaded(path.clone()),
                        None => self.status = Some(lang::t("Download failed").into()),
                    }
                }
                if self.revealing.remove(&file_id) {
                    match &path {
                        // Marked as from the internet first: from the file
                        // manager it can be opened as Enter would.
                        Some(path) => {
                            mark_downloaded(path);
                            self.reveal_downloaded(path);
                        }
                        None => self.status = Some(lang::t("Download failed").into()),
                    }
                }
                if let Some(file) = self.copying.remove(&file_id) {
                    match &path {
                        // Pasted in a file manager, the copy keeps the mark,
                        // as the file would if opened with Enter.
                        Some(path) => {
                            mark_downloaded(path);
                            self.copy_downloaded(file, path)
                        }
                        None => self.status = Some(lang::t("Download failed").into()),
                    }
                }
                if self.player.waits_for(file_id) {
                    match &path {
                        // Not to an empty room: playing it tells the sender,
                        // and one that plays once would be gone unheard.
                        Some(_) if !self.present() => {
                            self.player.stop();
                            self.status =
                                Some(lang::t("Voice message downloaded: Enter plays it").into());
                        }
                        Some(path) => self.player.start(PathBuf::from(path)),
                        None => {
                            self.player.stop();
                            self.status = Some(lang::t("Download failed").into());
                        }
                    }
                }
                // Not to an empty room either: playing a video message tells
                // its sender, once a frame of it shows (`App::on_video`).
                let present = self.present();
                if let Some(view) = self.video_view.as_mut()
                    && view.waits_for(file_id)
                {
                    match &path {
                        Some(_) if !present => {
                            self.status =
                                Some(lang::t("Video message downloaded: Enter plays it").into());
                            self.video_view = None;
                        }
                        Some(path) => view.downloaded(PathBuf::from(path)),
                        None => {
                            self.status = Some(lang::t("Download failed").into());
                            self.video_view = None;
                        }
                    }
                }
                if let Some(inline) = self.inline_video.as_mut()
                    && inline.waits_for(file_id)
                {
                    match &path {
                        // A sticker starts again once someone's there and the
                        // cursor's still on it.
                        Some(_) if !present => {
                            if !inline.is_sticker() {
                                self.status = Some(
                                    lang::t("Video message downloaded: Space plays it").into(),
                                );
                            }
                            self.inline_video = None;
                        }
                        // A video sticker that can't play keeps its still, and
                        // stays, so the cursor still on it doesn't fetch it again.
                        Some(path) => {
                            if let Err(why) = inline.downloaded(PathBuf::from(path))
                                && !inline.is_sticker()
                            {
                                self.status = Some(format!(
                                    "{}{why}",
                                    lang::t("Can't play this video message: ")
                                ));
                                self.inline_video = None;
                            }
                        }
                        None => {
                            if !inline.is_sticker() {
                                self.status = Some(lang::t("Download failed").into());
                                self.inline_video = None;
                            }
                        }
                    }
                }
                self.images.on_downloaded(file_id, path);
            }

            TgEvent::Members {
                chat_id,
                query,
                user_ids,
            } => {
                let here = self.focused().is_some_and(|o| o.chat_id == chat_id);
                let Some(completion) = self.completion.as_mut().filter(|_| here) else {
                    return;
                };
                if completion.set_found(&query, user_ids) {
                    let (query, found) = (completion.word.query.clone(), completion.found.clone());
                    let items = self.mention_items(&query, &found);
                    if let Some(completion) = self.completion.as_mut() {
                        completion.set_items(items);
                    }
                }
            }
            TgEvent::Commands { chat_id, commands } => {
                for open in self.shown_of(chat_id) {
                    open.commands = Commands::Known(commands.clone());
                }
                let query = self
                    .completion
                    .as_ref()
                    .filter(|c| c.word.kind == Kind::Command)
                    .map(|c| c.word.query.clone());
                if let Some(query) = query {
                    let items = self.command_items(&query);
                    if let Some(completion) = self.completion.as_mut() {
                        completion.set_items(items);
                    }
                }
            }
            TgEvent::ChatsFound {
                query,
                chat_ids,
                user_ids,
            } => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.set_found(&query, chat_ids, user_ids);
                }
            }
            TgEvent::ChatFound { request, found } => {
                // Dropped if another chat was opened meanwhile.
                if self.finding.as_ref().is_none_or(|f| f.request != request) {
                    return;
                }
                let link = self.finding.take().and_then(|f| f.link);
                // Not while the keys go somewhere (writing, a popup): what
                // was typed would land in the other chat, or a popup act
                // on it.
                if self.busy() {
                    if found.is_ok() {
                        self.status = Some(lang::f(
                            "Found {request}: press s to open it",
                            &[("request", &request)],
                        ));
                    }
                    return;
                }
                match (found, link) {
                    (Ok(spot), _) => {
                        self.open_chat(spot.chat_id);
                        if let Some(topic) = spot.topic
                            && self
                                .forum
                                .as_ref()
                                .is_some_and(|f| f.chat_id == spot.chat_id)
                        {
                            self.open_topic(topic);
                        }
                        if let Some(id) = spot.message_id {
                            self.jump_to_message(Pane::Chat, id);
                        }
                    }
                    (Err(Missed::Quiet), _) => {}
                    (Err(Missed::Said(why)), _) => self.status = Some(why),
                    // A link in a message goes to the browser, as before.
                    (Err(Missed::Elsewhere), Some(link)) => self.open_link_outside(link),
                    (Err(Missed::Elsewhere), None) => {
                        self.status = Some(lang::t("tuigram can't open this kind of link").into());
                    }
                }
            }
            TgEvent::Forwarded { chat_id } => {
                let title = self.chats.title(chat_id).unwrap_or_default().to_string();
                // Forwards into a forum go to its General topic.
                // General is the topic's name as Telegram gives it.
                let to = lang::t("to");
                let to = match self.chats.is_forum(chat_id) {
                    true => format!("{to} {title} › General"),
                    false => format!("{to} {title}"),
                };
                self.show_toast(lang::t("Forwarded"), &to);
            }
            TgEvent::Joined { chat_id } => {
                let title = self.chats.title(chat_id).unwrap_or_default().to_string();
                let joined = match self.chats.get(chat_id).is_some_and(|c| c.is_channel) {
                    true => lang::tc("channel", "Joined"),
                    false => lang::t("Joined"),
                };
                self.show_toast(joined, &title);
            }
            TgEvent::Left { chat_id } => {
                let title = self.chats.title(chat_id).unwrap_or_default().to_string();
                if self.chats.is_secret(chat_id) {
                    let with = format!("{} {title}", lang::t("with"));
                    self.show_toast(lang::t("Ended the secret chat"), &with);
                } else {
                    self.show_toast(lang::t("Left"), &title);
                }
            }
            TgEvent::BotAnswer {
                chat_id,
                topic,
                label,
                text,
                alert,
                url,
            } => self.on_bot_answer((chat_id, topic), label, &text, alert, &url),
            TgEvent::WebApp {
                chat_id,
                topic,
                asked,
                since,
                launch_id,
                url,
            } => {
                let place = (chat_id, topic);
                // With no browser to show it, TDLib needn't keep it alive.
                if let Some(url) = self.web_app_to_open(place, &asked, since, launch_id, &url)
                    && !self.open_externally(Outside::Link(&url))
                    && let Some(launch) = self.web_app.take()
                {
                    self.tg.close_web_app(launch);
                }
            }
            // One you no longer wait for has nothing to say.
            TgEvent::WebAppFailed { since, why } => {
                if self.opening_web_app.take_if(|at| *at == since).is_some() {
                    self.status = Some(why);
                }
            }
            TgEvent::Invite {
                request,
                link,
                invite,
            } => {
                if self.finding.as_ref().is_some_and(|f| f.request == request) && !self.busy() {
                    self.confirm_invite(link, request, invite);
                }
            }
            TgEvent::Mentions {
                chat_id,
                topic,
                ask,
                ids,
                cut,
            } => match cut {
                true => self.on_mentions_cut((chat_id, topic), ask),
                false => self.on_mentions((chat_id, topic), ask, ids),
            },
            TgEvent::ChatInfo { chat_id, about } => {
                if let Some(info) = self
                    .chat_info
                    .as_mut()
                    .filter(|i| i.chat_id == chat_id && i.about.is_none())
                {
                    match about {
                        Some(about) => info.set_about(*about),
                        // Why is in the status bar.
                        None => info.failed = true,
                    }
                    self.ask_members();
                }
            }
            TgEvent::ChatMembers {
                chat_id,
                offset,
                members,
            } => {
                if let Some(info) = self.chat_info.as_mut().filter(|i| i.chat_id == chat_id) {
                    info.add_page(offset, members);
                    self.ask_members();
                }
            }
        }
    }

    fn on_history(
        &mut self,
        place: (i64, Option<Topic>),
        page: Page,
        messages: Option<Vec<tdlib_rs::types::Message>>,
    ) {
        // Not a page for a chat, topic or comments since closed, or for a
        // request since replaced (by jumping elsewhere, say).
        let Some(pane) = self.pane_showing(place.0) else {
            return;
        };
        let wants = |open: &OpenChat| open.destination() == place && open.loading == Some(page);
        if !self.pane(pane).is_some_and(wants) {
            return;
        }
        let Some(open) = pane_of(&mut self.open, &mut self.comments, pane) else {
            return;
        };
        open.loading = None;
        let Some(messages) = messages else {
            return;
        };
        // A topic or the comments hold only their own: `gd` to another's
        // message would land near it instead, so the view stays.
        if let Page::Around(target) = page
            && place.1.is_some()
            && open.unread_after.is_none()
            && !messages.iter().any(|m| m.id == target)
        {
            self.status = Some(match pane {
                Pane::Chat => lang::t("That message isn't in this topic").into(),
                Pane::Comments => lang::t("That message isn't among these comments").into(),
            });
            return;
        }
        open.add_page(
            page,
            messages.into_iter().map(|m| (m.id, m.into())).collect(),
        );
        // TDLib names no thread's newest comment: a newest page takes it.
        let newest = match place.1 {
            Some(Topic::Forum(topic)) => self
                .forum
                .as_ref()
                .and_then(|f| f.get(topic))
                .map_or(0, |t| t.newest()),
            Some(Topic::Thread(_)) => 0,
            None => self.chats.last_message(open.chat_id),
        };
        open.reached(newest);
        open.go_to_unread();
        if open.messages.len() < MIN_LOADED {
            self.load_older_messages(pane);
        }
    }

    fn on_found(
        &mut self,
        place: (i64, Option<i32>),
        query: &str,
        found: Result<Box<Found>, String>,
    ) {
        // A page the media browser asked for goes to it.
        if self
            .media_menu
            .as_ref()
            .is_some_and(|m| m.loading && m.query == query)
        {
            self.on_media_found(place, found);
            return;
        }
        // Ignore results for a search that was replaced or ended meanwhile.
        let Some(open) = self.open.as_mut().filter(|o| o.place() == place) else {
            return;
        };
        let Some(search) = open
            .search
            .as_mut()
            .filter(|s| s.query == query && s.loading)
        else {
            return;
        };
        search.loading = false;
        let wanted = search.wanted.take();
        match found {
            Ok(found) => {
                search.add(*found);
                if let Some(index) = wanted {
                    self.go_to_match(index);
                }
            }
            // The error is in the status bar. Without a match, end the search.
            Err(why) => {
                self.status = Some(why);
                if open.search.as_ref().is_some_and(|s| s.results.is_empty()) {
                    open.search = None;
                }
            }
        }
    }

    /// A page of the media browser's search: the rows are listed, and the
    /// next page is asked for until there are no more (or MEDIA_ROWS_MAX).
    fn on_media_found(&mut self, place: (i64, Option<i32>), found: Result<Box<Found>, String>) {
        let Some(open) = self.open.as_ref().filter(|o| o.place() == place) else {
            // The chat the search was in is gone: the list means nothing.
            self.media_menu = None;
            return;
        };
        let (chat_id, topic) = (open.chat_id, open.topic);
        let secret = self.chats.is_secret(chat_id);
        let next = {
            let Some(menu) = self.media_menu.as_mut() else {
                return;
            };
            menu.loading = false;
            match found {
                Ok(found) => {
                    menu.add(*found);
                    if !menu.done && menu.rows.len() < MEDIA_ROWS_MAX {
                        menu.loading = true;
                        Some((
                            menu.query.clone(),
                            menu.ask.clone(),
                            menu.next_from,
                            menu.next_offset.clone(),
                        ))
                    } else {
                        None
                    }
                }
                // The window stays, saying why: an error only in the status
                // bar, with the window closing at once, was too easy to miss.
                Err(why) => {
                    menu.error = Some(why.clone());
                    self.status = Some(why);
                    None
                }
            }
        };
        if let Some((query, ask, from, offset)) = next {
            self.tg.search_messages(
                chat_id,
                topic,
                secret,
                query,
                ask,
                from,
                offset,
                SEARCH_PAGE,
            );
        }
    }

    fn on_update(&mut self, update: Update) {
        match update {
            Update::AuthorizationState(u) => self.on_auth_state(u.authorization_state),
            Update::NewChat(u) => self.chats.insert(u.chat),
            Update::ChatPosition(u) => self.chats.set_position(u.chat_id, &u.position),
            Update::ChatLastMessage(u) => {
                self.chats
                    .set_last_message(u.chat_id, u.last_message.as_ref(), &u.positions)
            }
            Update::ChatTitle(u) => self.chats.set_title(u.chat_id, u.title),
            Update::ConnectionState(u) => self.connection = connection_words(&u.state),
            Update::ChatDraftMessage(u) => {
                self.chats
                    .set_draft(u.chat_id, u.draft_message.as_ref(), &u.positions)
            }
            Update::ChatIsMarkedAsUnread(u) => self
                .chats
                .set_marked_unread(u.chat_id, u.is_marked_as_unread),
            Update::ChatNotificationSettings(u) => self
                .chats
                .set_notifications(u.chat_id, u.notification_settings),
            Update::ScopeNotificationSettings(u) => self
                .chats
                .set_default_mute(&u.scope, u.notification_settings.mute_for),
            Update::ChatAction(u) => {
                let topic = match u.topic_id {
                    Some(MessageTopic::Forum(t)) => Some(t.forum_topic_id),
                    _ => None,
                };
                self.chats
                    .set_action(u.chat_id, topic, &u.sender_id, &u.action);
            }
            Update::NotificationGroup(u) => self.on_notifications(u),
            Update::UnreadChatCount(u) => {
                let list = List::of(&u.chat_list);
                self.chats.set_unread_in(list, u.unread_unmuted_count);
                if list == List::Main {
                    self.set_unread_chats(u.unread_unmuted_count);
                }
            }
            Update::ChatFolders(u) => self
                .chats
                .set_folders(&u.chat_folders, u.main_chat_list_position),
            Update::ChatPhoto(u) => self.chats.set_photo(u.chat_id, u.photo.as_ref()),
            Update::ChatAccentColors(u) => self.chats.set_accent(u.chat_id, u.accent_color_id),
            Update::AccentColors(u) => self.chats.set_accent_colors(&u.colors),
            Update::ChatReadInbox(u) => {
                let before = self.chats.read_inbox(u.chat_id);
                self.chats.set_unread(u.chat_id, u.unread_count);
                self.chats
                    .set_read_inbox(u.chat_id, u.last_read_inbox_message_id);
                if let Some(forum) = self.forum.as_mut().filter(|f| f.chat_id == u.chat_id) {
                    forum.chat_read(before, u.last_read_inbox_message_id);
                    self.recount_read_forum();
                }
            }
            Update::ChatUnreadMentionCount(u) => {
                self.set_mentions(u.chat_id, u.unread_mention_count);
                // Read all at once, elsewhere: TDLib may not say so of each.
                if u.unread_mention_count == 0 {
                    for open in self.shown_of(u.chat_id) {
                        open.messages.values_mut().for_each(|m| m.mention = false);
                    }
                }
            }
            Update::MessageMentionRead(u) => {
                self.set_mentions(u.chat_id, u.unread_mention_count);
                for open in self.shown_of(u.chat_id) {
                    open.set_mention_read(u.message_id);
                }
            }
            Update::ChatUnreadReactionCount(u) => {
                self.set_reactions(u.chat_id, u.unread_reaction_count);
                // Read all at once, elsewhere: TDLib may not say so of each.
                if u.unread_reaction_count == 0 {
                    for open in self.shown_of(u.chat_id) {
                        let all = open.messages.values_mut();
                        all.for_each(|m| m.unread_reactions = false);
                    }
                }
            }
            Update::MessageUnreadReactions(u) => {
                self.set_reactions(u.chat_id, u.unread_reaction_count);
                let unread = !u.unread_reactions.is_empty();
                for open in self.shown_of(u.chat_id) {
                    open.set_unread_reactions(u.message_id, unread);
                }
            }
            Update::ChatReadOutbox(u) => {
                self.chats
                    .set_read_outbox(u.chat_id, u.last_read_outbox_message_id);
                // Read, your messages' self-destruct timers start.
                if let Some(open) = self.open.as_mut().filter(|o| o.chat_id == u.chat_id) {
                    open.start_timers(true, u.last_read_outbox_message_id, SystemTime::now());
                }
            }
            Update::SecretChat(u) => {
                self.chats
                    .set_secret(u.secret_chat.id, Secret::of(&u.secret_chat));
                // A key compared must be the chat's key now.
                if let Some(view) = &self.key_view
                    && self
                        .chats
                        .secret(view.chat_id)
                        .is_none_or(|s| s.key_hash != view.hash || s.state == SecretState::Closed)
                {
                    self.key_view = None;
                }
            }
            Update::ChatMessageAutoDeleteTime(u) => self
                .chats
                .set_auto_delete(u.chat_id, u.message_auto_delete_time),
            Update::MessageContentOpened(u) => {
                for open in self.shown_of(u.chat_id) {
                    open.set_opened(u.message_id);
                    open.start_timer(u.message_id, SystemTime::now());
                }
            }
            // TDLib drops the option, rather than setting it false, when
            // Premium ends.
            Update::Option(u) if u.name == "is_premium" => {
                self.premium = matches!(u.value, OptionValue::Boolean(v) if v.value);
            }
            Update::Option(u) if u.name == "my_id" => {
                if let OptionValue::Integer(v) = u.value {
                    self.chats.set_my_id(v.value);
                }
            }
            Update::User(u) => {
                let name = format!("{} {}", u.user.first_name, u.user.last_name);
                self.users.insert(u.user.id, text::clean(name.trim()));
                let badge = Badge::of(u.user.verification_status.as_ref(), u.user.is_support);
                self.chats.set_badge(Peer::User(u.user.id), badge);
                self.chats
                    .set_username(Peer::User(u.user.id), u.user.usernames.as_ref());
                self.chats
                    .set_presence(u.user.id, Presence::of(&u.user.status));
                let bot = matches!(u.user.r#type, UserType::Bot(_));
                self.chats.set_bot(u.user.id, bot);
                self.chats
                    .set_restriction(u.user.id, u.user.restriction_info.as_ref());
            }
            Update::UserStatus(u) => {
                self.chats.set_presence(u.user_id, Presence::of(&u.status));
            }
            // The web app is done: TDLib leaves closing it to its clients.
            Update::WebAppMessageSent(u) => {
                if let Some(launch) = self.web_app.take_if(|l| *l == u.web_app_launch_id) {
                    self.tg.close_web_app(launch);
                }
            }
            Update::Supergroup(u) => {
                let group = &u.supergroup;
                let badge = Badge::of(group.verification_status.as_ref(), false);
                self.chats.set_badge(Peer::Supergroup(group.id), badge);
                self.chats
                    .set_username(Peer::Supergroup(group.id), group.usernames.as_ref());
                let member = !matches!(group.status, ChatMemberStatus::Left);
                self.chats.set_member(group.id, member);
                let read_only = group.is_channel && !posts_in_channel(&group.status);
                self.chats.set_read_only(group.id, read_only);
                self.chats.set_forum(group.id, group.is_forum);
                self.chats
                    .set_status(Peer::Supergroup(group.id), &group.status);
            }
            Update::BasicGroup(u) => {
                let group = &u.basic_group;
                self.chats
                    .set_status(Peer::BasicGroup(group.id), &group.status);
            }
            Update::ChatPermissions(u) => self.chats.set_permissions(u.chat_id, &u.permissions),
            Update::ChatMessageSender(u) => {
                let sender = u.message_sender_id.as_ref().map(Sender::from);
                self.chats.set_send_as(u.chat_id, sender);
            }
            // A scheduled message arrives again, as a new one, once it's sent.
            Update::NewMessage(u) if u.message.scheduling_state.is_some() => {
                self.scheduled_changed(u.message.chat_id)
            }
            Update::NewMessage(u)
                if self.comments.as_ref().is_some_and(|c| {
                    c.takes(u.message.chat_id, crate::comments::thread_of(&u.message))
                }) =>
            {
                if let Some(comments) = self.comments.as_mut()
                    && comments.open.at_newest
                {
                    comments.open.insert(u.message);
                }
            }
            Update::NewMessage(u) => {
                // In a forum, its topic moves up, and the message shows
                // only in it.
                let mut topic = None;
                let mut ask = None;
                if let Some(forum) = self
                    .forum
                    .as_mut()
                    .filter(|f| f.chat_id == u.message.chat_id)
                {
                    let arrived = forum.arrived(&u.message);
                    topic = Some(arrived.topic);
                    ask = forum.add_message(&arrived);
                }
                if let Some(id) = ask {
                    self.ask_topic(id);
                }
                // Nobody sees a message come in while they're away or a
                // popup is over the chat.
                let seen = self.present() && !self.popup_open();
                // While older messages are shown, new ones load with the rest.
                if let Some(open) = self.open.as_mut().filter(|o| {
                    o.chat_id == u.message.chat_id
                        && o.at_newest
                        && (o.topic.is_none() || o.topic == topic)
                }) {
                    let (id, theirs) = (u.message.id, !u.message.is_outgoing);
                    open.insert(u.message);
                    // Someone else's glows as it comes in, if it's in sight:
                    // seen, and the view following the newest messages.
                    let in_sight = seen && open.selected.is_none();
                    // A theme whose bubbles are the background has none to
                    // glow, so nothing wakes the run loop for it.
                    let bubbles = self.colors.other_bubble != self.colors.bg;
                    let glows = theirs && in_sight && bubbles && self.settings.animations;
                    if glows && open.messages.contains_key(&id) {
                        self.motion.arrived(open.chat_id, id, Instant::now());
                    }
                }
            }
            Update::ForumTopicInfo(u) => {
                if let Some(forum) = self.forum.as_mut().filter(|f| f.chat_id == u.info.chat_id) {
                    forum.set_info(&u.info);
                }
            }
            Update::ForumTopic(u) => {
                let ask = self
                    .forum
                    .as_mut()
                    .filter(|f| f.chat_id == u.chat_id)
                    .and_then(|f| f.set_state(&u));
                match ask {
                    Some(id) => self.ask_topic(id),
                    None => self.recount_read_forum(),
                }
            }
            Update::MessageSendSucceeded(u) => {
                // A recorded voice message's file goes once Telegram has it;
                // one whose send failed stays for Enter until `record::clean_stale`.
                if let MessageContent::MessageVoiceNote(v) = &u.message.content {
                    let path = Path::new(&v.voice_note.voice.local.path);
                    if crate::record::is_recording(path, &self.outbox()) {
                        let _ = std::fs::remove_file(path);
                    }
                }
                self.renumber(u.message.chat_id, u.old_message_id, u.message.id);
                match u.message.scheduling_state {
                    Some(_) => self.scheduled_changed(u.message.chat_id),
                    // An ordinary message, or a scheduled one whose time had
                    // come: `d` on its row would delete it for everyone.
                    None => {
                        let ids = [u.old_message_id, u.message.id];
                        self.scheduled_touched(u.message.chat_id, &ids);
                    }
                }
                for open in self.shown_of(u.message.chat_id) {
                    open.replace(u.old_message_id, u.message.clone());
                }
            }
            Update::MessageSendFailed(u) => {
                self.status = Some(format!(
                    "{}{}",
                    lang::t("Message not sent: "),
                    u.error.message
                ));
                // A scheduled message is in no history to send again from.
                if u.message.scheduling_state.is_some() {
                    self.give_back_scheduled(&u.message, &u.error.message);
                    self.scheduled_changed(u.message.chat_id);
                }
                self.renumber(u.message.chat_id, u.old_message_id, u.message.id);
                for open in self.shown_of(u.message.chat_id) {
                    open.replace(u.old_message_id, u.message.clone());
                }
            }
            Update::File(u) => {
                for open in self.shown() {
                    open.set_upload(&u.file);
                }
            }
            Update::MessageContent(u) => {
                self.scheduled_touched(u.chat_id, &[u.message_id]);
                for open in self.shown_of(u.chat_id) {
                    open.set_content(u.message_id, &u.new_content);
                }
                if let Some(open) = self.showing(u.chat_id) {
                    // Edited to another photo, or to no photo at all.
                    let msg = open.messages.get(&u.message_id);
                    let photo = (self.photo_view.as_ref())
                        .is_some_and(|v| v.lost(u.chat_id, u.message_id, msg));
                    let video = (self.video_view.as_ref())
                        .is_some_and(|v| v.lost(u.chat_id, u.message_id, msg));
                    let inline = (self.inline_video.as_ref())
                        .is_some_and(|v| v.lost(u.chat_id, u.message_id, msg));
                    // Edited: what's selected may not be in it any more.
                    let selected = self.text_select.as_ref().is_some_and(|s| {
                        s.chat_id == u.chat_id
                            && s.message_id == u.message_id
                            && msg.is_none_or(|m| m.source_text != s.source)
                    });
                    if photo {
                        self.photo_view = None;
                    }
                    if video {
                        self.video_view = None;
                    }
                    if inline {
                        self.inline_video = None;
                    }
                    if selected {
                        self.text_select = None;
                        self.status =
                            Some(lang::t("The message was edited: v selects again").into());
                    }
                }
            }
            Update::MessageEdited(u) => {
                self.scheduled_touched(u.chat_id, &[u.message_id]);
                for open in self.shown_of(u.chat_id) {
                    open.set_edited(u.message_id);
                    open.set_keyboard(u.message_id, u.reply_markup.as_ref());
                }
                // Its buttons may be other ones now.
                (self.button_menu)
                    .take_if(|m| (m.chat_id, m.message_id) == (u.chat_id, u.message_id));
            }
            // A scheduled message moved to another time gets another id: the
            // old one goes, but not for good.
            Update::DeleteMessages(u) if !u.is_permanent => {
                self.scheduled_touched(u.chat_id, &u.message_ids)
            }
            Update::MessageIsPinned(u) => {
                if let Some(open) = self.open.as_mut().filter(|o| o.chat_id == u.chat_id) {
                    open.set_pinned(u.message_id, u.is_pinned);
                    self.ask_pinned();
                }
                // The comments have no pinned bar, only the 📌 by a comment's time.
                let comments = self.comments.as_mut().map(|c| &mut c.open);
                if let Some(msg) = comments
                    .filter(|o| o.chat_id == u.chat_id)
                    .and_then(|o| o.messages.get_mut(&u.message_id))
                {
                    msg.pinned = u.is_pinned;
                }
            }
            Update::MessageInteractionInfo(u) => {
                for open in self.shown_of(u.chat_id) {
                    open.set_reactions(u.message_id, u.interaction_info.as_ref());
                }
                self.refresh_reacted(u.chat_id, u.message_id);
            }
            Update::DeleteMessages(u) => {
                // A scheduled one was sent (it comes back as a new message)
                // or cancelled.
                self.scheduled_touched(u.chat_id, &u.message_ids);
                if u.message_ids
                    .iter()
                    .any(|&id| self.player.is_on(u.chat_id, id))
                {
                    self.player.stop();
                }
                // A topic whose newest message went shows the one before.
                let stale = self
                    .forum
                    .as_mut()
                    .filter(|f| f.chat_id == u.chat_id)
                    .map(|f| f.deleted(&u.message_ids, u.is_permanent))
                    .unwrap_or_default();
                for id in stale {
                    self.ask_topic(id);
                }
                if self
                    .photo_view
                    .as_ref()
                    .is_some_and(|v| u.message_ids.iter().any(|&id| v.lost(u.chat_id, id, None)))
                {
                    self.photo_view = None;
                }
                if self
                    .video_view
                    .as_ref()
                    .is_some_and(|v| u.message_ids.iter().any(|&id| v.lost(u.chat_id, id, None)))
                {
                    self.video_view = None;
                }
                if self
                    .inline_video
                    .as_ref()
                    .is_some_and(|v| u.message_ids.iter().any(|&id| v.lost(u.chat_id, id, None)))
                {
                    self.inline_video = None;
                }
                if self.text_select.as_ref().is_some_and(|s| {
                    s.chat_id == u.chat_id && u.message_ids.contains(&s.message_id)
                }) {
                    self.text_select = None;
                }
                if self.who_reacted.as_ref().is_some_and(|list| {
                    u.message_ids.iter().any(|&id| list.is_about(u.chat_id, id))
                }) {
                    self.who_reacted = None;
                }
                let gone = |&(chat_id, id): &(i64, i64)| {
                    chat_id == u.chat_id && u.message_ids.contains(&id)
                };
                if self
                    .seen
                    .as_ref()
                    .is_some_and(|s| gone(&(s.chat_id, s.message_id)))
                {
                    self.seen = None;
                }
                self.asking_read.take_if(|&mut (c, m, _)| gone(&(c, m)));
                if self.comments.as_ref().is_some_and(|c| gone(&c.post)) {
                    self.post_gone();
                }
                for open in self.shown_of(u.chat_id) {
                    open.remove(&u.message_ids);
                }
                // A popup about one of them would act on a message that's gone.
                self.button_menu
                    .take_if(|m| gone(&(m.chat_id, m.message_id)));
                self.delete_menu
                    .take_if(|m| gone(&(m.chat_id, m.message_id)));
                self.react_menu
                    .take_if(|m| gone(&(m.chat_id, m.message_id)));
                self.vote_menu.take_if(|m| gone(&(m.chat_id, m.message_id)));
                // Pinning is the chat's only.
                let in_chat = self.open.as_ref().is_some_and(|o| o.chat_id == u.chat_id);
                self.pin_menu
                    .take_if(|m| in_chat && u.message_ids.contains(&m.message_id));
            }
            _ => {}
        }
    }

    fn on_auth_state(&mut self, state: AuthorizationState) {
        // TDLib got no parameters past a proxy that can't be used, so
        // nothing should come but its closing; if anything does, the
        // screen still says why tuigram doesn't connect.
        if let Screen::Login(login) = &self.screen
            && matches!(login.step, LoginStep::BadProxy { .. })
            && !matches!(
                state,
                AuthorizationState::Closing | AuthorizationState::Closed
            )
        {
            return;
        }
        let step = match state {
            AuthorizationState::WaitTdlibParameters => match self.api_keys() {
                Some((source, keys)) => {
                    self.keys_source = Some(source);
                    self.start_tdlib(keys);
                    return;
                }
                None => LoginStep::ApiId,
            },
            AuthorizationState::WaitPhoneNumber => LoginStep::Phone,
            AuthorizationState::WaitCode(s) => LoginStep::Code {
                sent_via: code_destination(&s.code_info.r#type),
            },
            AuthorizationState::WaitPassword(s) => LoginStep::Password {
                hint: s.password_hint,
            },
            AuthorizationState::WaitEmailAddress(_) => LoginStep::Email,
            AuthorizationState::WaitEmailCode(_) => LoginStep::EmailCode,
            AuthorizationState::WaitOtherDeviceConfirmation(s) => {
                LoginStep::OtherDevice { link: s.link }
            }
            AuthorizationState::WaitRegistration(_) => LoginStep::Unsupported(lang::t(
                "This number has no Telegram account. Sign up in the official app first.",
            )),
            AuthorizationState::WaitPremiumPurchase(_) => LoginStep::Unsupported(lang::t(
                "Telegram requires a Premium purchase to log in with this number. Use the official app.",
            )),
            AuthorizationState::Ready => {
                self.screen = Screen::Main;
                self.wanted_lists.insert(List::Main);
                self.load_more_chats(List::Main);
                // Even when they're off: they can be turned on any time.
                self.tg.enable_notifications();
                // Unless asked to, this computer doesn't take the secret
                // chats others start, which then go to your phone.
                self.tg
                    .accept_secret_chats(self.settings.accept_secret_chats);
                self.notify_since = unix_now();
                return;
            }
            // Also when the session was ended from another device: back to
            // the login screen instead of quitting.
            AuthorizationState::LoggingOut => {
                self.relogin = true;
                if let Screen::Login(_) = self.screen {
                    return;
                }
                LoginStep::LoggingOut
            }
            AuthorizationState::Closing => return,
            AuthorizationState::Closed if self.relogin && self.quit_deadline.is_none() => {
                self.relogin = false;
                self.keys_source = None;
                self.forget_session();
                self.tg.reopen();
                self.screen = login_screen(LoginStep::Connecting);
                return;
            }
            AuthorizationState::Closed => {
                self.exit = true;
                return;
            }
        };
        self.screen = login_screen(step);
    }

    fn on_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let typing = self.typing();
        if ctrl && key.code == KeyCode::Char('c') && !typing.own_ctrl_c {
            self.quit();
            return;
        }
        self.status = None;
        let key = match (typing.as_typed, key.code) {
            (false, KeyCode::Char(c)) => {
                // A terminal may report a shifted letter as the small one
                // with a Shift modifier: it's the capital it types.
                let c = match key.modifiers.contains(KeyModifiers::SHIFT) {
                    true => c.to_uppercase().next().unwrap_or(c),
                    false => c,
                };
                KeyEvent::new(KeyCode::Char(qwerty(c)), key.modifiers)
            }
            _ => key,
        };
        match self.layer() {
            Layer::Login => self.on_login_key(key),
            Layer::Confirm => self.on_confirm_key(key),
            Layer::Notice => {
                // Not any key: one typed for something else as it came up
                // would close it unread.
                if matches!(key.code, KeyCode::Enter | KeyCode::Esc | KeyCode::Char('q'))
                    && let Some(link) = self.notice.take().and_then(|n| n.link)
                {
                    self.open_link_outside(link);
                }
            }
            Layer::KeyView => {
                if matches!(key.code, KeyCode::Enter | KeyCode::Esc | KeyCode::Char('q')) {
                    self.key_view = None;
                }
            }
            Layer::PhotoView => self.on_viewer_key(key),
            Layer::VideoView => self.on_video_key(key),
            Layer::Settings => self.on_settings_key(key, ctrl),
            Layer::Delete => self.on_delete_key(key),
            Layer::React => self.on_react_key(key, ctrl),
            Layer::Vote => self.on_vote_key(key),
            Layer::Buttons => self.on_button_key(key),
            Layer::Pin => self.on_pin_key(key),
            Layer::Media => self.on_media_key(key, ctrl),
            Layer::Pinned => self.on_pinned_key(key),
            Layer::Scheduled => self.on_scheduled_key(key, ctrl),
            Layer::Timer => self.on_timer_key(key),
            Layer::Info => self.on_info_key(key, ctrl),
            Layer::Seen => self.on_seen_key(key, ctrl),
            Layer::WhoReacted => self.on_reacted_key(key),
            Layer::Select => self.on_select_key(key, ctrl),
            Layer::Menu => self.on_menu_key(key),
            Layer::Picker => self.on_picker_key(key, ctrl),
            Layer::Resize => self.on_resize_key(key, ctrl),
            Layer::Prompt => self.on_prompt_key(key, ctrl),
            Layer::Stickers => self.on_sticker_key(key, ctrl),
            Layer::Insert => self.on_insert_key(key, ctrl),
            Layer::Normal => self.on_normal_key(key, ctrl),
        }
        // The sticker panel and suggestions are part of Insert mode, and
        // close with it.
        if !self.focus.is_insert() {
            self.stickers = None;
            self.completion = None;
        }
        // Writing or a popup means you moved on: a chat still being looked
        // up won't open over it.
        if self.busy() {
            self.finding = None;
        }
        // Any Esc stops it: none should be followed by a browser coming up.
        if key.code == KeyCode::Esc {
            self.opening_web_app = None;
        }
    }

    fn on_login_key(&mut self, key: KeyEvent) {
        let Screen::Login(login) = &mut self.screen else {
            return;
        };
        match (&login.step, key.code) {
            (LoginStep::Phone, KeyCode::Tab) if !login.busy => {
                login.busy = true;
                login.error = None;
                self.tg.request_qr_code();
                return;
            }
            (LoginStep::OtherDevice { .. }, KeyCode::Esc) => {
                self.tg.log_out();
                self.relogin = true;
                self.screen = login_screen(LoginStep::Connecting);
                return;
            }
            _ => {}
        }
        if !login.takes_input() {
            return;
        }
        if key.code != KeyCode::Enter {
            login.input.input(key);
            return;
        }
        let value = login.input.lines().concat().trim().to_string();
        if value.is_empty() || login.busy {
            return;
        }
        // API credentials are checked here; TDLib only gets them once both are in.
        match login.step {
            LoginStep::ApiId => {
                match config::parse_api_id(&value) {
                    Some(id) => self.screen = login_screen(LoginStep::ApiHash { id }),
                    None => {
                        login.error = Some(lang::t("The API ID is a number, like 1234567").into())
                    }
                }
                return;
            }
            LoginStep::ApiHash { id } => {
                if !config::is_api_hash(&value) {
                    login.error = Some(lang::t("The API hash is 32 letters and digits").into());
                    return;
                }
                let keys = ApiKeys { id, hash: value };
                self.settings.api_keys = Some(keys.clone());
                if let Err(e) = self.settings.save(&self.settings_path) {
                    login.error = Some(format!("{}{e:#}", lang::t("Couldn't save them: ")));
                    return;
                }
                if self.keys_source.is_some() {
                    // TDLib only takes a key at startup, so a new client
                    // starts with the saved one.
                    self.relogin = true;
                    self.tg.close(None);
                    self.screen = login_screen(LoginStep::Connecting);
                } else {
                    self.keys_source = Some(KeySource::Saved);
                    self.screen = login_screen(LoginStep::Connecting);
                    self.start_tdlib(keys);
                }
                return;
            }
            _ => {}
        }
        login.busy = true;
        login.error = None;
        match login.step {
            LoginStep::Phone => self.tg.send_phone_number(value),
            LoginStep::Code { .. } => self.tg.send_code(value),
            LoginStep::Password { .. } => self.tg.send_password(value),
            LoginStep::Email => self.tg.send_email(value),
            LoginStep::EmailCode => self.tg.send_email_code(value),
            LoginStep::Connecting
            | LoginStep::LoggingOut
            | LoginStep::ApiId
            | LoginStep::ApiHash { .. }
            | LoginStep::OtherDevice { .. }
            | LoginStep::Unsupported(_)
            | LoginStep::BadProxy { .. } => {}
        }
    }

    /// The API key to start TDLib with: from the environment, else saved,
    /// else the one release binaries come with.
    fn api_keys(&self) -> Option<(KeySource, ApiKeys)> {
        let built_in = config::built_in_keys().filter(|_| !self.built_in_rejected);
        let env = self.env_keys.clone().map(|k| (KeySource::Env, k));
        env.or_else(|| {
            self.settings
                .api_keys
                .clone()
                .map(|k| (KeySource::Saved, k))
        })
        .or_else(|| built_in.map(|k| (KeySource::BuiltIn, k)))
    }

    /// Telegram refused the API credentials (`API_ID_INVALID`, or
    /// `API_ID_PUBLISHED_FLOOD` for a key it blocked). On the login screen,
    /// it asks for another key, which a new client then starts with.
    fn reject_api_keys(&mut self) {
        let message = match self.keys_source {
            Some(KeySource::Env) => {
                lang::t("Telegram rejected TG_API_ID / TG_API_HASH.").to_string()
            }
            Some(KeySource::BuiltIn) => {
                self.built_in_rejected = true;
                lang::t("Telegram rejected tuigram's built-in key. Use your own.").into()
            }
            Some(KeySource::Saved) | None => {
                self.settings.api_keys = None;
                match self.settings.save(&self.settings_path) {
                    Ok(()) => lang::t("Telegram rejected that API ID and hash.").into(),
                    Err(e) => format!(
                        "{}{e:#}",
                        lang::t("Telegram rejected the API key; can't forget it: ")
                    ),
                }
            }
        };
        match &mut self.screen {
            Screen::Login(_) if self.keys_source != Some(KeySource::Env) => {
                let mut login = Login::new(LoginStep::ApiId);
                login.error = Some(message);
                self.screen = Screen::Login(Box::new(login));
            }
            Screen::Login(login) => {
                login.busy = false;
                login.error = Some(message);
            }
            Screen::Main => self.status = Some(message),
        }
    }

    /// The mouse: the wheel scrolls the pane under it, a click focuses it —
    /// a chat or topic opens, a message becomes the cursor (and opens on a
    /// second click, as in Telegram's apps), the composer takes the keys.
    /// Popups and viewers keep their keys: clicks then do nothing, but in
    /// the `?` popup, which takes them ([`App::on_settings_mouse`]), and
    /// over the comments popup, as over their pane.
    fn on_mouse(&mut self, mouse: MouseEvent) {
        if self.settings_on_top() {
            self.on_settings_mouse(mouse);
            return;
        }
        let (x, y) = (mouse.column, mouse.row);
        let on_comments = self
            .mouse
            .comments
            .is_some_and(|r| r.contains((x, y).into()));
        if !matches!(self.screen, Screen::Main)
            || self.over_comments()
            || (self.comments_popup() && !on_comments)
            || self.photo_view.is_some()
            || self.video_view.is_some()
        {
            return;
        }
        match mouse.kind {
            MouseEventKind::ScrollDown => self.mouse_scroll(x, y, 1),
            MouseEventKind::ScrollUp => self.mouse_scroll(x, y, -1),
            MouseEventKind::Down(MouseButton::Left) => self.mouse_click(x, y),
            _ => {}
        }
    }

    /// What has the keys: the first of these that's up, in this order,
    /// is what `on_key` hands the next key to.
    fn layer(&self) -> Layer {
        if let Screen::Login(_) = self.screen {
            return Layer::Login;
        }
        let input = self.focus.is_insert();
        [
            (self.confirm.is_some(), Layer::Confirm),
            (self.notice.is_some(), Layer::Notice),
            (self.key_view.is_some(), Layer::KeyView),
            (self.photo_view.is_some(), Layer::PhotoView),
            (self.video_view.is_some(), Layer::VideoView),
            (self.settings_menu.is_some(), Layer::Settings),
            (self.delete_menu.is_some(), Layer::Delete),
            (self.react_menu.is_some(), Layer::React),
            (self.vote_menu.is_some(), Layer::Vote),
            (self.button_menu.is_some(), Layer::Buttons),
            (self.pin_menu.is_some(), Layer::Pin),
            (self.media_menu.is_some(), Layer::Media),
            (self.pinned_menu.is_some(), Layer::Pinned),
            (self.scheduled_menu.is_some(), Layer::Scheduled),
            (self.timer_menu.is_some(), Layer::Timer),
            (self.chat_info.is_some(), Layer::Info),
            (self.seen.is_some(), Layer::Seen),
            (self.who_reacted.is_some(), Layer::WhoReacted),
            (self.text_select.is_some(), Layer::Select),
            (self.menu.is_some(), Layer::Menu),
            (self.picker.is_some(), Layer::Picker),
            (self.resizing.is_some(), Layer::Resize),
            (self.prompt.is_some(), Layer::Prompt),
            (input && self.stickers.is_some(), Layer::Stickers),
            (input, Layer::Insert),
        ]
        .into_iter()
        .find_map(|(up, layer)| up.then_some(layer))
        .unwrap_or(Layer::Normal)
    }

    /// The `?` popup has the keys: nothing `on_key` hands them to first is up.
    fn settings_on_top(&self) -> bool {
        self.layer() == Layer::Settings
    }

    /// How what has the keys takes them. Ctrl-c quits, except where something
    /// is typed into, which it ends; letters are read as the QWERTY keys
    /// they sit on, so commands work in either layout, except in text.
    fn typing(&self) -> Typing {
        let searching_reactions = (self.react_menu.as_ref()).is_some_and(|m| m.query.is_some());
        let (own_ctrl_c, as_typed) = match self.layer() {
            // Ctrl-c is the way out of a login that can't go on.
            Layer::Login => (false, true),
            // The grid's keys are commands; its search is text.
            Layer::Stickers => (
                true,
                (self.stickers.as_ref()).is_some_and(|p| p.query.is_some()),
            ),
            // What comes up over the composer isn't answered by a word being
            // written as it does.
            _ if self.focus.is_insert() => (true, true),
            Layer::Prompt | Layer::Picker => (true, true),
            Layer::Settings if self.searching_settings() => (true, true),
            Layer::React if searching_reactions => (true, true),
            _ => (false, false),
        };
        Typing {
            own_ctrl_c,
            as_typed,
        }
    }

    /// The mouse in the `?` popup: the wheel over it moves as the arrows
    /// do, a click on a tab switches to it, and one on a setting puts the
    /// cursor there. Only a click on the setting already under the cursor
    /// changes it, as Enter does, so a stray click changes nothing.
    fn on_settings_mouse(&mut self, mouse: MouseEvent) {
        let Some(menu) = self.settings_menu.as_ref() else {
            return;
        };
        let (x, y) = (mouse.column, mouse.row);
        let drawn = &menu.drawn;
        let wheel = |code| drawn.contains(x, y).then_some(code);
        let code = match mouse.kind {
            // Not `j` and `k`, which a search would take as typed.
            MouseEventKind::ScrollDown => wheel(KeyCode::Down),
            MouseEventKind::ScrollUp => wheel(KeyCode::Up),
            MouseEventKind::Down(MouseButton::Left) => {
                let tab = drawn.tab_at(x, y);
                let on_settings = menu.tab == HelpTab::Settings;
                let row = drawn.setting_at(x, y).filter(|_| on_settings);
                let selected = menu.selected;
                match (tab, row) {
                    (Some(tab), _) => {
                        if let Some(menu) = self.settings_menu.as_mut() {
                            menu.tab = [HelpTab::Shortcuts, HelpTab::Settings][tab];
                        }
                    }
                    (None, Some(row)) if row == selected => self.change_setting(),
                    (None, Some(row)) => {
                        if let Some(menu) = self.settings_menu.as_mut() {
                            menu.selected = row;
                        }
                    }
                    (None, None) => {}
                }
                None
            }
            _ => None,
        };
        if let Some(code) = code {
            self.on_settings_key(KeyEvent::new(code, KeyModifiers::NONE), false);
        }
    }

    /// The wheel over the chats or topics moves the cursor, as `j` and `k`
    /// do. Over the messages it scrolls a few lines at a time instead, so a
    /// long message isn't skipped whole ([`App::wheel_messages`]).
    fn mouse_scroll(&mut self, x: u16, y: u16, delta: isize) {
        match self.mouse.pane_at(x, y) {
            Some(crate::mouse::Pane::Chats) => self.move_chat_cursor(delta),
            Some(crate::mouse::Pane::Topics) => self.move_topic_cursor(delta),
            Some(crate::mouse::Pane::Messages) => {
                self.wheel_messages(Pane::Chat, delta * WHEEL_LINES)
            }
            Some(crate::mouse::Pane::Comments) => {
                self.wheel_messages(Pane::Comments, delta * WHEEL_LINES)
            }
            Some(crate::mouse::Pane::Post) => self.scroll_post(delta * WHEEL_LINES),
            None => {}
        }
    }

    fn mouse_click(&mut self, x: u16, y: u16) {
        if let Some(chat_id) = self.mouse.chat_at(x, y) {
            self.focus_on(Focus::Chats);
            self.selected = Some(chat_id);
            if self.open.as_ref().is_none_or(|o| o.chat_id != chat_id) {
                self.open_chat(chat_id);
            }
            return;
        }
        if let Some(topic_id) = self.mouse.topic_at(x, y) {
            self.focus_on(Focus::Topics);
            if let Some(forum) = self.forum.as_mut() {
                forum.selected = Some(topic_id);
            }
            if self.open.as_ref().and_then(|o| o.topic) != Some(topic_id) {
                self.open_selected_topic();
            }
            return;
        }
        // Never what's under them, when they're a popup over the chat.
        if self
            .mouse
            .comments
            .is_some_and(|r| r.contains((x, y).into()))
        {
            if self.mouse.post.is_some_and(|r| r.contains((x, y).into())) {
                self.focus_on(Focus::Comments);
                self.keys_on_post(self.focus == Focus::Comments);
            } else if self.mouse.over_comment_box(x, y) && self.focus == Focus::Comments {
                self.start_writing();
            } else if let Some(comment_id) = self.mouse.comment_at(x, y) {
                self.click_message(Pane::Comments, comment_id);
            }
            return;
        }
        if let Some(message_id) = self.mouse.message_at(x, y) {
            self.click_message(Pane::Chat, message_id);
            return;
        }
        // Only the pane with the keys shows its composer.
        if self.mouse.over_composer(x, y) && self.focus != Focus::Input && self.open.is_some() {
            self.start_writing();
        }
    }

    /// A click on message `id` in `pane`: the keys go there, the cursor on
    /// it. On the message already under the cursor it opens it, as Enter
    /// would: photos, videos, files. In the chat a video message plays as
    /// Space plays it, at the size the settings pick.
    fn click_message(&mut self, pane: Pane, id: i64) {
        let again =
            self.focus == pane.reading() && self.pane(pane).and_then(|o| o.selected) == Some(id);
        self.focus_on(pane.reading());
        // The comments went as you left their box.
        if self.focus != pane.reading() {
            return;
        }
        let Some(open) = self.pane_mut(pane) else {
            return;
        };
        open.selected = Some(id);
        if !again {
            return;
        }
        let note = open.messages.get(&id).is_some_and(|m| m.video.is_some());
        match pane {
            Pane::Chat if note => self.toggle_inline_video(),
            _ => self.open_selected_message(),
        }
    }

    /// Normal mode: every key is a command, nothing is typed.
    fn on_normal_key(&mut self, key: KeyEvent, ctrl: bool) {
        let pending_g = std::mem::take(&mut self.pending_g);
        // `h` and `l` go toward the pane on that side of the screen, so they
        // swap when the chat list is on the right.
        let (to_chat, to_list) = match self.settings.chat_list_side {
            Side::Left => ('l', 'h'),
            Side::Right => ('h', 'l'),
        };
        // In the comments' popup, Tab goes between their post and them, as
        // Ctrl-k goes up to it and Ctrl-j down to them.
        if self.focus == Focus::Comments && self.post_over_comments() {
            let on_post = self.reading_post();
            let to_post = match key.code {
                _ if pending_g => None,
                KeyCode::Tab | KeyCode::BackTab => Some(!on_post),
                KeyCode::Char('k') if ctrl => Some(true),
                KeyCode::Char('j') if ctrl => Some(false),
                _ => None,
            };
            if let Some(on) = to_post {
                self.keys_on_post(on);
                return;
            }
            if on_post && self.on_post_key(key, ctrl, pending_g) {
                return;
            }
        }
        // Motions work the same in both panes. In the message pane, down
        // (`j`, `G`) is newer and up (`k`, `gg`) is older, as on screen.
        let motion = match key.code {
            KeyCode::Char('j') | KeyCode::Down => Some(1),
            KeyCode::Char('k') | KeyCode::Up => Some(-1),
            KeyCode::Char('d') if ctrl => Some(HALF_PAGE),
            KeyCode::Char('u') if ctrl => Some(-HALF_PAGE),
            KeyCode::Char('g') if pending_g => Some(isize::MIN),
            KeyCode::Char('G') => Some(isize::MAX),
            _ => None,
        };
        if let Some(delta) = motion {
            match self.focus {
                Focus::Chats => self.move_chat_cursor(delta),
                Focus::Topics => self.move_topic_cursor(delta),
                Focus::Messages => self.move_message_cursor(Pane::Chat, delta),
                Focus::Comments => self.move_message_cursor(Pane::Comments, delta),
                Focus::Input | Focus::CommentInput => {}
            }
            return;
        }
        match (self.focus, key.code) {
            // While recording, Esc cancels it rather than leave the pane. It
            // stops a lookup or a web app on its way too, even after a `g`.
            (_, KeyCode::Esc) if self.recording.is_some() => self.cancel_recording(),
            (_, KeyCode::Esc) if self.finding.is_some() => self.finding = None,
            (_, KeyCode::Esc) if self.web_app_wait().is_some() => self.opening_web_app = None,
            (_, KeyCode::Char('V')) if self.recording.is_some() => self.stop_recording(),
            // Before `r`, which replies.
            // In a forum's topics, the topics pane; else the chat list.
            (Focus::Topics, KeyCode::Char('r')) if ctrl && self.forum.is_some() => {
                self.resizing = Some(Resizing::Topics);
            }
            (_, KeyCode::Char('r')) if ctrl => {
                self.resizing = Some(Resizing::List);
            }
            (_, KeyCode::Char('g')) => self.pending_g = true,
            // From the chats or a forum's topics: opens the one under the
            // cursor first, rather than mute it (`m`).
            (Focus::Chats | Focus::Topics, KeyCode::Char(key @ ('m' | 'e'))) if pending_g => {
                let from_chats = self.focus == Focus::Chats;
                if from_chats {
                    self.open_selected_chat();
                } else {
                    self.open_selected_topic();
                }
                match self.focus {
                    Focus::Messages => self.go_to_mention(key, true),
                    // A forum, whose messages are in its topics.
                    Focus::Topics if from_chats => self.say_in_topics(key),
                    _ => {}
                }
            }
            (Focus::Messages | Focus::Comments, KeyCode::Char('s')) if pending_g => self.ask_seen(),
            (Focus::Messages | Focus::Comments, KeyCode::Char('r')) if pending_g => {
                self.open_reacted()
            }
            (Focus::Messages | Focus::Comments, KeyCode::Char('d')) if pending_g => {
                self.go_to_replied()
            }
            (Focus::Messages, KeyCode::Char('p')) if pending_g => self.open_pinned_menu(),
            (Focus::Messages, KeyCode::Char('u')) if pending_g => self.go_to_unread(),
            (Focus::Messages, KeyCode::Char(key @ ('m' | 'M' | 'e' | 'E'))) if pending_g => {
                self.go_to_mention(key, false)
            }
            // As in vim, `g` and a key it doesn't go with is nothing, not the key.
            _ if pending_g => {}
            (_, KeyCode::Char('q')) => self.quit(),
            (_, KeyCode::Char('H')) => self.toggle_highlight(),
            (_, KeyCode::Char('?')) => {
                if let Some(dir) = self.themes.dir.clone() {
                    self.themes = Themes::load(&dir);
                }
                self.use_saved_theme();
                if let Some(dir) = self.sounds.dir.clone() {
                    self.sounds = Sounds::load(&dir);
                }
                self.use_saved_sound();
                self.settings_menu = Some(SettingsMenu::new(HelpTab::Shortcuts, &self.settings));
            }
            (_, KeyCode::Char(':')) => self.open_prompt(PromptKind::Command),
            // Jumps are the chat's: from the comments, they'd close them.
            (Focus::Comments, KeyCode::Char('o' | 'i')) if ctrl => {}
            (_, KeyCode::Char('o')) if ctrl => self.jump(true),
            // Before `i`, which writes. Terminals without the kitty keyboard
            // protocol send Ctrl-i as Tab, which goes forward in the chat too.
            (_, KeyCode::Char('i')) if ctrl => self.jump(false),
            (Focus::Messages, KeyCode::Tab) => self.jump(false),
            (Focus::Chats, KeyCode::Tab) => self.switch_list(1),
            (Focus::Chats, KeyCode::BackTab) => self.switch_list(-1),
            (_, KeyCode::Char('s')) => self.picker = Some(ChatPicker::new(Purpose::Open)),
            (Focus::Chats, KeyCode::Char('/')) => self.open_prompt(PromptKind::Chats),
            (Focus::Messages, KeyCode::Char('/')) => self.open_prompt(PromptKind::Messages),
            (Focus::Messages, KeyCode::Char('n')) => self.next_match(1),
            (Focus::Messages, KeyCode::Char('N')) => self.next_match(-1),
            // Back to the comments from their post, before Esc ends anything
            // in them.
            (Focus::Comments, KeyCode::Esc) if self.reading_post() => self.keys_on_post(false),
            (Focus::Chats, KeyCode::Esc) => self.chats.set_filter(""),
            (Focus::Chats, KeyCode::Char('p')) if !ctrl => self.toggle_pin(),
            (Focus::Chats, KeyCode::Char('m')) if !ctrl => self.toggle_mute(),
            (Focus::Chats, KeyCode::Char('a')) if !ctrl => self.toggle_archive(),
            // `R` reads a chat without opening it; a forum's topic too.
            (Focus::Chats | Focus::Topics, KeyCode::Char('R')) if !ctrl => self.ask_to_read_chat(),
            // In either pane, Esc ends a search, an edit, the files and a
            // reply, one a press, before it leaves the pane.
            (Focus::Messages | Focus::Comments, KeyCode::Esc)
                if self.focused().is_some_and(|o| o.search.is_some()) =>
            {
                if let Some(open) = self.focused_mut() {
                    open.search = None;
                }
            }
            (Focus::Messages | Focus::Comments, KeyCode::Esc)
                if self.focused().is_some_and(|o| o.editing.is_some()) =>
            {
                self.end_edit();
            }
            (Focus::Messages | Focus::Comments, KeyCode::Esc)
                if self.focused().is_some_and(|o| !o.attachments.is_empty()) =>
            {
                if let Some(open) = self.focused_mut() {
                    open.attachments.clear();
                    open.dropped = None;
                    open.as_files = false;
                }
            }
            (Focus::Messages | Focus::Comments, KeyCode::Esc)
                if self.focused().is_some_and(|o| o.reply.is_some()) =>
            {
                if let Some(open) = self.focused_mut() {
                    open.reply = None;
                    open.draft_reply = None;
                }
            }
            (Focus::Messages | Focus::Comments, KeyCode::Char('r')) => self.reply_to_selected(),
            (Focus::Messages | Focus::Comments, KeyCode::Char('e')) => self.edit_selected(),
            (Focus::Messages | Focus::Comments, KeyCode::Char('y')) => self.copy_selected(),
            (Focus::Messages | Focus::Comments, KeyCode::Char('Y')) => self.copy_message_link(),
            (Focus::Messages, KeyCode::Char('c')) => self.open_comments(),
            (Focus::Messages | Focus::Comments, KeyCode::Char('O')) => self.reveal_selected_file(),
            (Focus::Messages | Focus::Comments, KeyCode::Char('v')) if !ctrl => {
                self.open_text_select()
            }
            (Focus::Messages | Focus::Comments, KeyCode::Char('a')) => {
                self.open_prompt(PromptKind::Attach)
            }
            (Focus::Messages, KeyCode::Char('V')) => self.toggle_recording(),
            (_, KeyCode::Char('I')) => self.open_chat_info(),
            (Focus::Messages | Focus::Comments, KeyCode::Char('p')) => self.paste_clipboard(),
            (Focus::Messages, KeyCode::Char('P')) => self.toggle_pin_message(),
            (Focus::Messages | Focus::Comments, KeyCode::Char('t')) if ctrl => {
                self.toggle_as_files()
            }
            (Focus::Messages | Focus::Comments, KeyCode::Char('d')) => self.open_delete_menu(),
            (Focus::Messages | Focus::Comments, KeyCode::Char('R')) => self.open_react_menu(),
            (Focus::Messages | Focus::Comments, KeyCode::Char('X')) => self.remove_reactions(),
            (Focus::Messages, KeyCode::Char('J')) => self.join_open_chat(),
            (Focus::Messages, KeyCode::Char('Q')) => self.close_open_chat(),
            (Focus::Messages | Focus::Comments, KeyCode::Char('f')) => self.forward_selected(),
            (Focus::Chats, KeyCode::Enter) => self.open_selected_chat(),
            (Focus::Chats, KeyCode::Char(c)) if c == to_chat => self.open_selected_chat(),
            (Focus::Chats, KeyCode::Char('i')) => {
                self.open_selected_chat();
                // A forum: the topic under the cursor there, as `i` in the
                // topics, not whichever was open.
                if self.focus == Focus::Topics {
                    self.open_selected_topic();
                }
                self.start_writing();
            }
            (Focus::Messages | Focus::Comments, KeyCode::Char('i')) => self.start_writing(),
            (Focus::Topics, KeyCode::Enter) => self.open_selected_topic(),
            (Focus::Topics, KeyCode::Char(c)) if c == to_chat => self.open_selected_topic(),
            (Focus::Topics, KeyCode::Char('i')) => {
                self.open_selected_topic();
                self.start_writing();
            }
            (Focus::Topics, KeyCode::Esc) => self.focus = Focus::Chats,
            (Focus::Topics, KeyCode::Char('Q')) => self.close_open_chat(),
            (Focus::Topics, KeyCode::Char(c)) if c == to_list => self.focus = Focus::Chats,
            (Focus::Messages | Focus::Comments, KeyCode::Enter) => self.open_selected_message(),
            (Focus::Messages, KeyCode::Char(' ')) => self.toggle_inline_video(),
            (Focus::Messages, KeyCode::Char('z')) => self.zoom_inline_video(),
            (Focus::Messages, KeyCode::Esc) => self.focus = self.left_of_messages(),
            (Focus::Messages, KeyCode::Char(c)) if c == to_list => {
                self.focus = self.left_of_messages();
            }
            // The comments are on the side away from the chat list: those of
            // the post under the cursor, as `c` opens them, else those open.
            (Focus::Messages, KeyCode::Char(c))
                if c == to_chat && self.open.as_ref().is_some_and(|o| o.commented().is_some()) =>
            {
                self.open_comments()
            }
            (Focus::Messages, KeyCode::Char(c)) if c == to_chat && self.comments.is_some() => {
                self.focus = Focus::Comments;
            }
            // A popup keeps the keys until it's closed.
            (Focus::Comments, KeyCode::Char(c)) if c == to_list && !self.comments_popup() => {
                self.focus = Focus::Messages;
            }
            (Focus::Comments, KeyCode::Esc) => self.close_comments(),
            _ => {}
        }
    }

    /// Insert mode: keys type into the composer.
    fn on_insert_key(&mut self, key: KeyEvent, ctrl: bool) {
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        // While there are suggestions, Tab takes one and the arrows move
        // through them. Enter still sends: a suggestion taken by accident
        // would change the message.
        if let Some(completion) = self.completion.as_mut().filter(|c| !c.items.is_empty()) {
            match key.code {
                KeyCode::Tab => {
                    self.accept_completion();
                    return;
                }
                KeyCode::Up | KeyCode::BackTab => {
                    completion.move_by(-1);
                    return;
                }
                KeyCode::Down => {
                    completion.move_by(1);
                    return;
                }
                KeyCode::Char('p') if ctrl => {
                    completion.move_by(-1);
                    return;
                }
                KeyCode::Char('n') if ctrl => {
                    completion.move_by(1);
                    return;
                }
                _ => {}
            }
        }
        match key.code {
            // Ctrl-c leaves Insert mode like in vim, instead of quitting mid-sentence.
            KeyCode::Esc => self.leave_insert(),
            KeyCode::Char('c') if ctrl => self.leave_insert(),
            // Shift-Enter only arrives on terminals with the kitty keyboard protocol;
            // Alt-Enter and Ctrl-j work everywhere.
            KeyCode::Enter if alt || shift => self.edit_composer(|c| {
                c.insert_newline();
                true
            }),
            KeyCode::Char('j') if ctrl => self.edit_composer(|c| {
                c.insert_newline();
                true
            }),
            KeyCode::Enter => self.send(None),
            // Ctrl-v pages down in the text area, which a composer this
            // small doesn't need.
            KeyCode::Char('v') if ctrl => self.paste_clipboard(),
            KeyCode::Char('z') if ctrl => self.undo_drop(),
            KeyCode::Char('t') if ctrl => self.toggle_as_files(),
            // Ctrl-u deletes back to the start of the line, as in a shell,
            // instead of the text area's undo.
            KeyCode::Char('u') if ctrl => self.edit_composer(|c| c.delete_line_by_head()),
            KeyCode::Tab => self.open_stickers(),
            _ => self.edit_composer(|c| c.input(key)),
        }
        self.update_completion();
    }

    /// Changes what's written in the pane with the keys, which `edit` says
    /// whether it did.
    fn edit_composer(&mut self, edit: impl FnOnce(&mut TextArea<'static>) -> bool) {
        if self.focused_mut().is_some_and(|o| edit(&mut o.composer)) {
            self.on_composer_edit();
        }
    }

    /// Looks at the word before the cursor after each key in Insert mode,
    /// and suggests ways to finish it: emoji for `:smi`, people in the
    /// group for `@al`.
    fn update_completion(&mut self) {
        let Some(open) = self.focused() else {
            self.completion = None;
            return;
        };
        let DataCursor(row, col) = open.composer.cursor();
        let word = (open.composer.lines())
            .get(row)
            .and_then(|line| complete::word_at(line, col));
        // Nobody to mention in a chat with one person, and a command only
        // starts a message.
        let group = self.chats.get(open.chat_id).is_some_and(|c| !c.is_private);
        let Some(word) = word.filter(|w| match w.kind {
            Kind::Emoji => true,
            Kind::Mention => group,
            Kind::Command => row == 0 && col == w.chars,
        }) else {
            self.completion = None;
            return;
        };
        if word.kind == Kind::Command {
            self.ask_bot_commands();
        }
        if self.completion.as_ref().is_some_and(|c| c.word == word) {
            return;
        }
        let completion = self
            .completion
            .get_or_insert_with(|| Completion::new(word.clone()));
        completion.retype(word.clone(), Instant::now());
        let items = match word.kind {
            Kind::Emoji => complete::emoji(&word.query),
            Kind::Mention => {
                let found = completion.found.clone();
                self.mention_items(&word.query, &found)
            }
            Kind::Command => self.command_items(&word.query),
        };
        if let Some(completion) = self.completion.as_mut() {
            completion.set_items(items);
        }
    }

    /// Asks once per open chat for the commands of its bots: the bot of a
    /// chat with one, or the bots in a group.
    fn ask_bot_commands(&mut self) {
        let here = self.focused().filter(|o| o.commands == Commands::NotAsked);
        let Some(chat_id) = here.map(|o| o.chat_id) else {
            return;
        };
        let commands = match self.chats.get(chat_id).and_then(|c| c.peer) {
            // A person takes no commands.
            Some(Peer::User(id)) if !self.chats.is_bot(id) => Commands::Known(Vec::new()),
            Some(peer) => {
                self.tg.bot_commands(chat_id, peer);
                Commands::Asked
            }
            None => Commands::Known(Vec::new()),
        };
        if let Some(open) = self.focused_mut() {
            open.commands = commands;
        }
    }

    /// Whom Tab offers after `from:` in a search: you, then the @usernames
    /// of the people whose messages are loaded, newest first, then of the
    /// chats in the list, so any of them is a few Tabs away.
    fn search_people(&self) -> Vec<String> {
        let mut people = vec!["me".to_string()];
        if let Some(open) = &self.open {
            for msg in open.messages.values().rev() {
                if let Sender::User(id) = msg.sender
                    && !self.chats.is_saved(id)
                    && let Some(name) = self.chats.user_username(id)
                {
                    let name = format!("@{name}");
                    if !people.contains(&name) {
                        people.push(name);
                    }
                }
            }
        }
        for &id in self.chats.ids() {
            let Some(name) = self.chats.username(id) else {
                continue;
            };
            let name = format!("@{name}");
            if !people.contains(&name) {
                people.push(name);
            }
        }
        people
    }

    /// Turns `from:me`, and `from:` a name or a username tuigram knows, into
    /// who sent it; TDLib looks up other usernames.
    fn resolve_sender(&self, mut ask: search::Query) -> Result<search::Query, String> {
        let sender = match &ask.from {
            Some(Who::Me) => {
                let me = self
                    .chats
                    .my_id()
                    .ok_or(lang::t("Your account isn't known yet"))?;
                Sender::User(me)
            }
            Some(Who::Username(name)) => match self.chats.user_by_username(name) {
                Some(id) => Sender::User(id),
                None => return Ok(ask),
            },
            Some(Who::Name(name)) => {
                // Names are anyone's to pick, so one that only some of
                // several match doesn't get to stand for them: a name
                // matching all of it wins, else there must be just one.
                let mut matching: Vec<(i64, &str)> = Vec::new();
                for msg in self.open.iter().flat_map(|o| o.messages.values()) {
                    let Sender::User(id) = msg.sender else {
                        continue;
                    };
                    if let Some(n) = self.users.get(&id)
                        && !search::find(n, name).is_empty()
                        && !matching.iter().any(|&(seen, _)| seen == id)
                    {
                        matching.push((id, n));
                    }
                }
                let exact: Vec<i64> = matching
                    .iter()
                    .filter(|(_, n)| n.to_lowercase() == name.to_lowercase())
                    .map(|&(id, _)| id)
                    .collect();
                match (exact.as_slice(), matching.as_slice()) {
                    ([id], _) | ([], [(id, _)]) => Sender::User(*id),
                    ([], []) => {
                        return Err(lang::f(
                            "Nobody called {name} wrote in the messages loaded: try from:@username",
                            &[("name", &name)],
                        ));
                    }
                    _ => {
                        let names: Vec<&str> = matching.iter().map(|&(_, n)| n).take(3).collect();
                        let names = names.join(", ");
                        return Err(lang::f(
                            "{name} could be {names}: use from:@username",
                            &[("name", &name), ("names", &names)],
                        ));
                    }
                }
            }
            Some(Who::Sender(_)) | None => return Ok(ask),
        };
        ask.from = Some(Who::Sender(sender));
        Ok(ask)
    }

    /// The commands of the open chat's bots that have `query` in them.
    fn command_items(&self, query: &str) -> Vec<Suggestion> {
        let Some(Commands::Known(list)) = self.focused().map(|o| &o.commands) else {
            return Vec::new();
        };
        complete::commands(list, query, |bot| {
            self.chats.user_username(bot).map(String::from)
        })
    }

    /// People in the open group whose name or username has `query` in it:
    /// the senders of the messages loaded, newest first, then members
    /// Telegram found. Not you.
    fn mention_items(&self, query: &str, found: &[i64]) -> Vec<Suggestion> {
        let Some(open) = self.focused() else {
            return Vec::new();
        };
        let senders = open.messages.values().rev().filter_map(|m| match m.sender {
            Sender::User(id) => Some(id),
            Sender::Chat(_) => None,
        });
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        for user_id in senders.chain(found.iter().copied()) {
            if self.chats.is_saved(user_id) || !seen.insert(user_id) {
                continue;
            }
            let Some(name) = self.users.get(&user_id) else {
                continue;
            };
            let username = self.chats.user_username(user_id);
            let matches = query.is_empty()
                || !search::find(name, query).is_empty()
                || username.is_some_and(|u| !search::find(u, query).is_empty());
            if matches {
                items.push(complete::mention(user_id, name, username));
            }
            if items.len() == complete::MAX_SUGGESTIONS {
                break;
            }
        }
        items
    }

    /// Tab with suggestions up: puts the one under the cursor in place of
    /// the word being typed.
    fn accept_completion(&mut self) {
        let Some(completion) = self.completion.take() else {
            return;
        };
        let Some(suggestion) = completion.current() else {
            return;
        };
        self.edit_composer(|c| {
            for _ in 0..completion.word.chars {
                c.delete_char();
            }
            c.insert_str(&suggestion.insert)
        });
    }

    /// `i`: Insert mode, in a chat you can write in. In a public group or
    /// channel you're not in, it asks to join first; comments go without
    /// joining their group, where Telegram lets them.
    fn start_writing(&mut self) {
        if self.comments_unplaced() {
            return;
        }
        let in_comments = self.in_comments();
        let Some(chat_id) = self.focused().map(|o| o.chat_id) else {
            return;
        };
        if let Some(why) = self.cant_send(chat_id) {
            self.status = Some(why);
            return;
        }
        if in_comments || self.chats.joined(chat_id) {
            self.focus_on(self.writing());
            return;
        }
        self.confirm_join(chat_id);
    }

    /// Asks to join the public group or channel `chat_id`, which joining
    /// a channel is subscribing to.
    fn confirm_join(&mut self, chat_id: i64) {
        let title = self.chats.title(chat_id);
        // Only a channel's admins write in it; joining one is following it.
        let channel = self.chats.get(chat_id).is_some_and(|c| c.is_channel);
        let (ask, why) = if channel {
            (
                lang::t("Join this channel?"),
                lang::t("Join it to have it in your chat list."),
            )
        } else {
            (
                lang::t("Join to write here?"),
                lang::t("Join it to write, and to have it in your chat list."),
            )
        };
        // Russian says it otherwise for a channel.
        let (not_in, this) = match channel {
            true => (
                lang::tc("channel", "You're not in {title}."),
                lang::tc("channel", "this chat"),
            ),
            false => (
                lang::t("You're not in {title}."),
                lang::tc("group", "this chat"),
            ),
        };
        let not_in = lang::fill(not_in, &[("title", &title.unwrap_or(this))]);
        let action = Confirmed::Join { chat_id, channel };
        let mut confirm = Confirm::new(ask, vec![not_in, why.into()], action);
        confirm.badge = self.chats.badge(chat_id);
        self.confirm = Some(confirm);
    }

    /// `J`: join the open public group or channel, as Telegram's Join
    /// button does.
    fn join_open_chat(&mut self) {
        let Some(open) = &self.open else {
            return;
        };
        if self.chats.joined(open.chat_id) {
            return;
        }
        self.confirm_join(open.chat_id);
    }

    /// Why nothing can be sent in a secret chat now: it waits for the
    /// other person, or it ended.
    fn cant_send(&self, chat_id: i64) -> Option<String> {
        let secret = self.chats.secret(chat_id)?;
        let name = self
            .users
            .get(&secret.user_id)
            .map_or(lang::t("them"), String::as_str);
        secret.cant_send(name)
    }

    fn leave_insert(&mut self) {
        let in_comments = self.in_comments();
        self.focus = self.reading();
        // They're part of Insert mode, which they close with.
        self.stickers = None;
        self.completion = None;
        self.set_typing(false);
        // Your other devices have it too, should you go on there. Comments
        // keep none.
        if !in_comments {
            self.keep_draft();
        }
        // Their post went while you wrote in their box: they go as you leave it.
        if self.comments.as_ref().is_some_and(|c| c.gone) {
            self.close_comments();
        }
    }

    /// The keys go to `focus`, out of the composer as Esc takes them: the
    /// chat is told you stopped typing, and the draft is kept.
    fn focus_on(&mut self, focus: Focus) {
        if self.focus.is_insert() && focus != self.focus {
            self.leave_insert();
        }
        // Not to comments that closed as you left their box.
        if self.comments.is_some() || !focus.in_comments() {
            self.focus = focus;
        }
        // Off the post over the comments: a click on it puts the keys back.
        self.keys_on_post(false);
    }

    /// The keys go to the post over the comments' popup, or back to them.
    fn keys_on_post(&mut self, on: bool) {
        if let Some(comments) = self.comments.as_mut() {
            comments.on_post = on;
        }
    }

    /// A key on the post over the comments' popup ([`App::reading_post`]):
    /// the motions scroll it and `i` writes a comment, as from them. Keys
    /// about a comment do nothing, and Esc's stops and those about nothing
    /// under the cursor go on as anywhere: the answer is whether it was taken.
    fn on_post_key(&mut self, key: KeyEvent, ctrl: bool, pending_g: bool) -> bool {
        let layout = (self.comments.as_ref()).and_then(|c| c.about.as_ref()?.layout.as_ref());
        let half = layout.map_or(1, |l| (l.height / 2).max(1)) as isize;
        match (key.code, ctrl) {
            (KeyCode::Esc, _) => return false,
            (KeyCode::Char('g'), false) if pending_g => self.scroll_post(isize::MIN),
            _ if pending_g => {}
            (KeyCode::Char('j'), false) | (KeyCode::Down, _) => self.scroll_post(1),
            (KeyCode::Char('k'), false) | (KeyCode::Up, _) => self.scroll_post(-1),
            (KeyCode::Char('d'), true) => self.scroll_post(half),
            (KeyCode::Char('u'), true) => self.scroll_post(-half),
            (KeyCode::Char('g'), false) => self.pending_g = true,
            (KeyCode::Char('G'), false) => self.scroll_post(isize::MAX),
            (KeyCode::Char('i'), false) => self.start_writing(),
            // About a recording, the window or the app, not a comment.
            (KeyCode::Char('q' | 'H' | '?' | ':' | 's' | 'I' | 'V'), false)
            | (KeyCode::Char('r'), true) => return false,
            _ => {}
        }
        true
    }

    /// Scrolls the post over the comments' popup `delta` rows, no further
    /// than the last frame laid it out.
    fn scroll_post(&mut self, delta: isize) {
        let Some(comments) = self.comments.as_mut() else {
            return;
        };
        let layout = comments.about.as_ref().and_then(|a| a.layout.as_ref());
        let last = layout.map_or(0, crate::messages::LineLayout::max_top);
        comments.post_top = (comments.post_top.min(last))
            .saturating_add_signed(delta)
            .min(last);
    }

    /// What's written in the open chat ([`OpenChat::written`]).
    fn written(&self) -> Option<(String, Option<i64>)> {
        self.open.as_ref().map(OpenChat::written)
    }

    /// Keeps what's written in the open chat as its draft, here at once,
    /// if it changed since the composer was filled or last kept. Returns
    /// what to tell Telegram.
    fn draft_to_keep(&mut self) -> Option<draft::Keep> {
        let written = self.written()?;
        let open = self.open.as_mut()?;
        if open.draft == written {
            return None;
        }
        let draft = Draft::new(&written.0, written.1);
        // A reply with nothing written yet isn't a draft, and there was none.
        let had_none = open.draft.0.is_empty();
        open.draft = written;
        if draft.is_none() && had_none {
            return None;
        }
        let (chat_id, topic) = open.place();
        match topic {
            Some(topic) => {
                if let Some(forum) = self.forum.as_mut().filter(|f| f.chat_id == chat_id) {
                    forum.keep_draft(topic, draft.clone());
                }
            }
            None => self.chats.keep_draft(chat_id, draft.clone()),
        }
        Some(draft::Keep {
            chat_id,
            topic,
            draft,
        })
    }

    /// A secret chat that's ending keeps no draft: not in the list, and not
    /// in the composer, which leaving would keep again.
    fn forget_draft(&mut self, chat_id: i64) {
        self.chats.keep_draft(chat_id, None);
        if let Some(open) = self.open.as_mut().filter(|o| o.chat_id == chat_id) {
            open.editing = None;
            open.reply = None;
            open.draft_reply = None;
            open.draft = Default::default();
            open.composer = new_composer();
        }
    }

    /// Keeps what's written in the open chat as its draft on Telegram.
    fn keep_draft(&mut self) {
        if let Some(keep) = self.draft_to_keep() {
            self.tg.set_draft(keep);
        }
    }

    /// The message the draft answers, fetched to show over the composer;
    /// `None` if it's gone, and the draft then answers nothing.
    fn on_draft_reply(
        &mut self,
        place: (i64, Option<i32>),
        message_id: i64,
        message: Option<Message>,
    ) {
        let Some(open) = self
            .open
            .as_mut()
            .filter(|o| o.place() == place && o.draft_reply == Some(message_id))
        else {
            return;
        };
        open.draft_reply = None;
        if let Some(message) = message
            && open.reply.is_none()
            && open.editing.is_none()
        {
            open.reply = Some(Replied::new(
                message_id,
                &crate::messages::Msg::from(message),
            ));
        }
    }

    /// You're typing while the composer has text, and stopped once it's empty.
    /// An edit to a sent message isn't typing.
    fn on_composer_edit(&mut self) {
        let typing = !self.in_gone_comments()
            && self.focused().is_some_and(|o| {
                o.editing.is_none() && o.composer.lines().iter().any(|l| !l.trim().is_empty())
            });
        self.set_typing(typing);
    }

    /// Tells the chat, or its topic or comments, written in whether you're
    /// typing: again every [`TYPING_EVERY`] while you are, and once when you
    /// stop.
    fn set_typing(&mut self, typing: bool) {
        let place = self.focused().map(OpenChat::destination);
        if typing && let Some(place) = place {
            let told = self
                .typing
                .is_some_and(|(at, when)| at == place && when.elapsed() < TYPING_EVERY);
            if !told {
                self.tg.send_typing(place.0, place.1, true);
                self.typing = Some((place, Instant::now()));
            }
        } else if let Some(((chat_id, topic), _)) = self.typing.take() {
            self.tg.send_typing(chat_id, topic, false);
        }
    }

    /// `V`: starts recording a voice message for the open chat, or stops
    /// the recording and asks whether to send it.
    fn toggle_recording(&mut self) {
        if self.recording.is_some() {
            self.stop_recording();
            return;
        }
        let Some(open) = &self.open else {
            return;
        };
        if self.over_ssh {
            self.status = Some(lang::t("Over SSH, the microphone would be the server's").into());
            return;
        }
        if let Some(why) = self.cant_send(open.chat_id) {
            self.status = Some(why);
            return;
        }
        let (chat_id, topic) = (open.chat_id, open.topic);
        match Recorder::start(&self.outbox()) {
            Ok(recorder) => {
                self.recording = Some(Recording {
                    recorder,
                    chat_id,
                    topic,
                });
            }
            Err(e) => {
                self.status = Some(format!("{}{e:#}", lang::t("Can't record: ")));
            }
        }
    }

    /// Ends the recording and asks whether to send it. A failed or
    /// empty one is said why instead.
    fn stop_recording(&mut self) {
        let Some(recording) = self.recording.take() else {
            return;
        };
        let take = match recording.recorder.stop() {
            Ok(take) => take,
            Err(e) => {
                self.status = Some(format!("{}{e:#}", lang::t("Can't record: ")));
                return;
            }
        };
        let length = crate::messages::duration(take.duration);
        let chat_id = recording.chat_id;
        let mut confirm = Confirm::new(
            lang::t("Send the voice message?"),
            vec![
                self.chats.title(chat_id).unwrap_or_default().to_string(),
                lang::f("Voice message, {length}", &[("length", &length)]),
            ],
            Confirmed::Voice {
                chat_id,
                topic: recording.topic,
                take,
            },
        );
        confirm.badge = self.chats.badge(chat_id);
        self.confirm = Some(confirm);
    }

    /// Where files made to be sent wait: pasted images and recorded voice
    /// messages, in the data folder, readable only by you.
    fn outbox(&self) -> PathBuf {
        self.settings_path.with_file_name("outbox")
    }

    /// Esc while recording: dropped unheard, its file deleted.
    fn cancel_recording(&mut self) {
        self.recording = None;
    }

    /// Sends the recording to the chat it was made in; its file is deleted
    /// once Telegram has it (`App::on_update`, `Update::MessageSendSucceeded`).
    /// Nothing is sent in a secret chat that ended meanwhile.
    fn send_voice(&mut self, chat_id: i64, topic: Option<i32>, take: Take) {
        if let Some(why) = self.cant_send(chat_id) {
            self.status = Some(why);
            return;
        }
        let (duration, waveform, temp) = (take.duration, take.waveform.clone(), take.into_path());
        self.tg
            .send_voice(chat_id, topic.map(Topic::Forum), temp, duration, waveform);
        if self.open.as_ref().is_some_and(|o| o.chat_id == chat_id) {
            // Jump to the bottom to watch it arrive.
            self.jump_to_newest(Pane::Chat);
        }
    }

    fn send(&mut self, schedule_at: Option<i32>) {
        if self.refused_post_gone() {
            return;
        }
        if self.focused().is_some_and(|o| o.editing.is_some()) {
            if schedule_at.is_none() {
                self.save_edit();
            }
            return;
        }
        let Some((chat_id, text)) = self
            .focused()
            .map(|o| (o.chat_id, o.composer.lines().join("\n")))
        else {
            return;
        };
        let cant_send = self.cant_send(chat_id);
        let secret = self.chats.is_secret(chat_id);
        let text = text.trim().to_string();
        let rolls = self.rolls_die(chat_id, &text);
        let (reading, here) = (self.reading(), self.focused_pane());
        let Some(open) = pane_of(&mut self.open, &mut self.comments, here) else {
            return;
        };
        if text.is_empty() && open.attachments.is_empty() {
            return;
        }
        if let Some(why) = cant_send {
            self.status = Some(why);
            return;
        }
        if let Some(changed) = open.attachments.iter().find(|a| a.swapped()) {
            self.status = Some(lang::f(
                "{name} changed since it was attached. Drop the files (Esc in Normal mode) and attach it again",
                &[("name", &changed.name)],
            ));
            return;
        }
        if schedule_at.is_some() && !open.attachments.is_empty() {
            self.status = Some(
                lang::t(
                    "Scheduled messages take text only: drop the files (Esc in Normal mode) first",
                )
                .into(),
            );
            return;
        }
        let reply_to = open.take_reply();
        let (chat_id, topic) = open.destination();
        if rolls && open.attachments.is_empty() {
            self.tg.send_dice(chat_id, topic, reply_to, schedule_at);
            open.draft = (String::new(), None);
        } else if open.attachments.is_empty() {
            self.tg
                .send_text(chat_id, topic, text, reply_to, secret, schedule_at);
            // Sending a text clears the draft.
            open.draft = (String::new(), None);
        } else {
            let as_files = open.as_files;
            let groups = attach::albums(&open.attachments, as_files)
                .into_iter()
                .map(|album| album.iter().map(|a| a.upload(as_files)).collect())
                .collect();
            (self.tg).send_files(chat_id, topic, groups, text, reply_to, as_files);
            open.attachments.clear();
            open.dropped = None;
            open.as_files = false;
        }
        open.composer = new_composer();
        if self.settings.normal_after_send {
            self.focus = reading;
        }
        if let Some(at) = schedule_at {
            // Nothing arrives now to end the typing status, or to watch, or
            // to show it went.
            self.set_typing(false);
            let when = schedule::describe(at, &chrono::Local::now());
            self.status = Some(lang::f("Scheduled for {when}", &[("when", &when)]));
        } else {
            // The message arriving ends the typing status for everyone.
            self.typing = None;
            // Jump to the bottom to watch it arrive.
            self.jump_to_newest(self.focused_pane());
        }
    }

    /// Whether Enter sends what's written in chat `chat_id` as a roll of
    /// the die: a lone 🎲, as Telegram's apps send it, where you may send
    /// dice: not in a secret chat, nor a group that keeps them from you
    /// (they go with stickers and GIFs). Elsewhere it's text.
    fn rolls_die(&self, chat_id: i64, text: &str) -> bool {
        crate::dice::rolls(text)
            && !self.chats.is_secret(chat_id)
            && self.chats.sends_other(chat_id)
    }

    /// A scheduled message Telegram refused: its text goes back in the
    /// composer, to schedule again, if that's empty and its chat or topic
    /// is open; else only the status bar says it wasn't sent.
    fn give_back_scheduled(&mut self, message: &Message, why: &str) {
        let written = match &message.content {
            MessageContent::MessageText(m) => m.text.clone(),
            MessageContent::MessageDice(die) => crate::tg::plain(text::clean(&die.emoji)),
            _ => return,
        };
        let topic = (self.forum.as_ref())
            .filter(|f| f.chat_id == message.chat_id)
            .map(|f| f.topic_of(message));
        let Some(open) = self.open.as_mut().filter(|o| {
            o.chat_id == message.chat_id
                && o.editing.is_none()
                && (o.topic.is_none() || o.topic == topic)
                && o.composer.is_empty()
        }) else {
            return;
        };
        let Some(written) = crate::tg::to_markdown(&written) else {
            return;
        };
        open.composer.insert_str(written.markdown);
        // Its reply too: at once if loaded, else fetched as a draft's is.
        if let Some(MessageReplyTo::Message(r)) = &message.reply_to
            && r.chat_id == message.chat_id
            && open.reply.is_none()
        {
            match open.messages.get(&r.message_id) {
                Some(msg) => open.reply = Some(Replied::new(r.message_id, msg)),
                None => {
                    open.draft_reply = Some(r.message_id);
                    self.tg.draft_reply(open.chat_id, open.topic, r.message_id);
                }
            }
        }
        self.status = Some(lang::f(
            "Scheduled message not sent ({why}): its text is back in the composer",
            &[("why", &why)],
        ));
    }

    /// A command that sends into the chat, or lists what will, refused with
    /// the keys in its comments, where it would be taken for theirs.
    fn refused_in_comments(&mut self, command: Command) -> bool {
        let refused = self.in_comments();
        if refused {
            let name = command.name();
            self.status = Some(lang::f(
                ":{name} is for the chat, not its comments",
                &[("name", &name)],
            ));
        }
        refused
    }

    /// `:schedule`: asks when to send what the composer holds, which
    /// [`App::schedule_send`] then sends at that time. The status bar says
    /// why not when there's nothing to schedule.
    fn open_schedule_prompt(&mut self) {
        if self.refused_in_comments(Command::Schedule) {
            return;
        }
        let Some(open) = self.open.as_ref() else {
            self.status = Some(lang::t("Open a chat to schedule a message in it").into());
            return;
        };
        if open.editing.is_some() {
            self.status =
                Some(lang::t("Scheduling sends a new message: finish the edit first").into());
            return;
        }
        if !open.attachments.is_empty() {
            self.status = Some(
                lang::t(
                    "Scheduled messages take text only: drop the files (Esc in Normal mode) first",
                )
                .into(),
            );
            return;
        }
        if open.composer.lines().join("\n").trim().is_empty() {
            self.status =
                Some(lang::t("Write the message first, then :schedule when to send it").into());
            return;
        }
        if let Some(why) = self.cant_send(open.chat_id) {
            self.status = Some(why);
            return;
        }
        if self.chats.is_secret(open.chat_id) {
            self.status = Some(lang::t("Messages can't be scheduled in secret chats").into());
            return;
        }
        self.open_prompt(PromptKind::Schedule);
    }

    /// The `:schedule` prompt's answer: the composer's message goes out
    /// scheduled for the time typed, or the status bar says what's wrong
    /// with it.
    fn schedule_send(&mut self, query: &str) {
        match schedule::parse(query, chrono::Local::now()) {
            Ok(at) => self.send(Some(at)),
            Err(why) => self.status = Some(why),
        }
    }

    fn open_prompt(&mut self, kind: PromptKind) {
        let input = prompt_input("");
        // Files go into a chat, so one has to be open.
        if kind == PromptKind::Attach && !self.can_attach() {
            return;
        }
        self.prompt = Some(Prompt {
            kind,
            input,
            completions: Vec::new(),
            tabbed: None,
            previous_filter: self.chats.filter().to_string(),
            previous_selected: self.selected,
            poll: None,
        });
    }

    /// The prompt takes all keys while it's up.
    fn on_prompt_key(&mut self, key: KeyEvent, ctrl: bool) {
        let Some(prompt) = self.prompt.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.close_prompt(false),
            KeyCode::Char('c') if ctrl => self.close_prompt(false),
            // Ctrl-m and Ctrl-j would add a line to the one-line prompt.
            KeyCode::Enter => self.close_prompt(true),
            KeyCode::Char('m' | 'j') if ctrl => self.close_prompt(true),
            // Like vim, backspace on an empty prompt closes it.
            KeyCode::Backspace if prompt.query().is_empty() => self.close_prompt(false),
            KeyCode::Tab if prompt.kind == PromptKind::Attach => {
                let completion = attach::complete(&prompt.query());
                prompt.input = prompt_input(&completion.text);
                prompt.completions = completion.matches;
            }
            KeyCode::Tab if prompt.kind == PromptKind::Command => prompt.complete_command(1),
            KeyCode::BackTab if prompt.kind == PromptKind::Command => prompt.complete_command(-1),
            KeyCode::Tab | KeyCode::BackTab if prompt.kind == PromptKind::Messages => {
                let step = if key.code == KeyCode::Tab { 1 } else { -1 };
                let typed = prompt.typed();
                let today = chrono::Local::now().format("%Y-%m-%d").to_string();
                let options = search::complete(&typed, &self.search_people(), &today);
                if let Some(prompt) = self.prompt.as_mut() {
                    prompt.tab(step, typed, options);
                }
            }
            _ => {
                prompt.input.input(key);
                prompt.completions.clear();
                prompt.tabbed = None;
                self.on_prompt_edit();
            }
        }
    }

    /// The chat list filters as you type, with the cursor on the top match.
    fn on_prompt_edit(&mut self) {
        let Some(prompt) = self.prompt.as_ref() else {
            return;
        };
        if prompt.kind == PromptKind::Chats {
            self.chats.set_filter(prompt.query().trim());
            self.chats.refresh();
            self.selected = self.chats.ids().first().copied();
        }
    }

    /// Enter (`submit`) runs the search; Esc puts things back as they were.
    fn close_prompt(&mut self, submit: bool) {
        let Some(prompt) = self.prompt.take() else {
            return;
        };
        let query = prompt.query().trim().to_string();
        match prompt.kind {
            PromptKind::Chats => {
                if submit && (query.is_empty() || !self.chats.ids().is_empty()) {
                    return;
                }
                if submit {
                    self.status = Some(lang::f("No chats match \"{query}\"", &[("query", &query)]));
                }
                self.chats.set_filter(&prompt.previous_filter);
                self.selected = prompt.previous_selected;
            }
            PromptKind::Messages => {
                if self.open.is_none() || !submit || query.is_empty() {
                    return;
                }
                let secret = self
                    .open
                    .as_ref()
                    .is_some_and(|o| self.chats.is_secret(o.chat_id));
                let ask = search::parse(&query)
                    .and_then(|ask| match ask.from {
                        // TDLib can't tell in a secret chat.
                        Some(_) if secret => {
                            Err(lang::t("from: doesn't work in secret chats").into())
                        }
                        _ => Ok(ask),
                    })
                    .and_then(|ask| self.resolve_sender(ask));
                match ask {
                    Ok(ask) if ask.has.is_some() => {
                        // A media filter opens the browser: every match in
                        // one list, as Telegram's "shared media" shows it.
                        self.open_media_menu(query, ask);
                    }
                    Ok(ask) => {
                        if let Some(open) = self.open.as_mut() {
                            open.search = Some(MessageSearch::new(query, ask));
                        }
                        self.go_to_match(0);
                    }
                    Err(why) => self.status = Some(why),
                }
            }
            PromptKind::Attach if !submit || query.is_empty() => {}
            PromptKind::Attach => {
                let path = attach::expand_home(&query);
                // A file dropped on the prompt comes quoted.
                let paths = match attach::pasted_paths(&query) {
                    Some(paths) if !path.exists() => paths,
                    _ => vec![path],
                };
                self.attach(paths, None);
            }
            PromptKind::Proxy if !submit => {}
            PromptKind::Proxy => self.ask_to_change_proxy(&query),
            PromptKind::Schedule if !submit || query.is_empty() => {}
            PromptKind::Schedule => self.schedule_send(&query),
            PromptKind::Poll(_) if !submit => {}
            PromptKind::Poll(step) => self.on_poll_step(step, prompt, &query),
            PromptKind::Command if !submit || query.is_empty() => {}
            PromptKind::Command => match Command::parse(&query) {
                Some(Command::Info) => self.open_chat_info(),
                Some(Command::Key) => self.show_key(),
                Some(Command::Leave) => self.ask_to_leave(),
                Some(Command::Logout) => self.ask_to_log_out(),
                Some(Command::Poll) => self.start_poll(),
                Some(Command::Proxy) => self.open_proxy_prompt(),
                Some(Command::Schedule) => self.open_schedule_prompt(),
                Some(Command::Scheduled) => self.open_scheduled_menu(),
                Some(Command::Secret) => self.ask_secret_chat(),
                Some(Command::Timer) => self.open_timer_menu(),
                None => self.status = Some(format!("{}{query}", lang::t("Not a command: "))),
            },
        }
    }

    /// Sends a read receipt for the newest incoming message (in Saved
    /// Messages, the newest) once you can see it: the chat pane and the terminal window have focus, and the view
    /// is on the newest message (see [`App::watching`]). Viewing it marks the
    /// whole chat as read. A message that mentions you, answers yours, or
    /// is yours with reactions you haven't seen, is read once the cursor is
    /// on it, or its album, with nothing over the chat, as Telegram's apps read it once
    /// it's on screen, and the chat up to it; not in a secret chat, where
    /// that would start the timers of the unread messages before it, unseen.
    fn mark_seen(&mut self) {
        let Some(chat_id) = self.open.as_ref().map(|o| o.chat_id) else {
            return;
        };
        let watching = self.watching(chat_id);
        let unread = self.seen_unread();
        let Some(open) = self.open.as_mut() else {
            return;
        };
        // In Saved Messages all is yours, and a scheduled one that went out,
        // a reminder, comes unread.
        let saved = self.chats.is_saved(chat_id);
        let reads = |m: &Msg| !m.outgoing || (saved && m.state == SendState::Sent);
        let newest = open.messages.iter().rev().find(|(_, m)| reads(m));
        if watching
            && let Some((&id, _)) = newest
            && id > open.seen
        {
            open.seen = id;
            open.viewed(id);
            self.tg.view_messages(open.chat_id, open.topic, vec![id]);
            // Read, their self-destruct timers start.
            open.start_timers(false, id, SystemTime::now());
        }
        // Unless one was it, just viewed.
        let unread: Vec<i64> = unread
            .into_iter()
            .filter(|id| open.messages.get(id).is_some_and(Msg::read_by_seeing))
            .collect();
        if let Some(&last) = unread.last() {
            unread.iter().for_each(|&id| open.viewed(id));
            open.seen = open.seen.max(last);
            self.tg.view_messages(open.chat_id, open.topic, unread);
        }
    }

    /// The messages of the bubble under the cursor (an album's every
    /// photo) with something on them unread that seeing reads
    /// ([`Msg::read_by_seeing`]), when it's in front of you: the keys are
    /// in the chat, with nothing over it, and it's not a secret chat (see
    /// [`App::mark_seen`]). Following the newest, the cursor is on it.
    fn seen_unread(&self) -> Vec<i64> {
        match &self.open {
            Some(open)
                if self.looking_at(open.chat_id)
                    && !self.busy()
                    && self.focus == Focus::Messages
                    && !self.chats.is_secret(open.chat_id) =>
            {
                open.read_by_seeing()
            }
            _ => Vec::new(),
        }
    }

    /// How long since the last key, by whichever clock says longer: the
    /// monotonic one doesn't count time the computer spent asleep.
    fn idle(&self) -> Duration {
        let wall = SystemTime::now()
            .duration_since(self.last_input_wall)
            .unwrap_or_default();
        self.last_input.elapsed().max(wall)
    }

    /// The chat is open in front of the user, on its newest message, so new
    /// ones are seen as they arrive. Where the terminal never says when its
    /// window loses focus (tmux without `focus-events`, a detached session),
    /// no key press for [`IDLE_AFTER`] counts as the user being away, so
    /// messages aren't marked read, and do notify, while nobody is there.
    /// A window the terminal says has focus gets [`AWAY_AFTER`].
    fn watching(&self, chat_id: i64) -> bool {
        self.looking_at(chat_id)
            && self
                .open
                .as_ref()
                .is_some_and(|o| o.at_newest && o.selected.is_none())
    }

    /// The chat's messages are in front of the user, wherever the cursor
    /// is in them: [`App::watching`], but for being on the newest.
    fn looking_at(&self, chat_id: i64) -> bool {
        matches!(self.screen, Screen::Main)
            && self.present()
            && matches!(self.focus, Focus::Messages | Focus::Input)
            // Any popup may be over the newest messages: the pinned list and
            // a bot's buttons can be as tall as the pane.
            && !self.popup_open()
            && self.open.as_ref().is_some_and(|o| {
                o.chat_id == chat_id
                    // Going to an older message: what arrives meanwhile
                    // isn't what's about to be on screen.
                    && !matches!(o.loading, Some(Page::Around(_)))
                    // A topic opened from a link opens at its first unread
                    // message once TDLib says where that is.
                    && o.topic.is_none_or(|t| {
                        self.forum.as_ref().is_some_and(|f| f.get(t).is_some())
                    })
            })
    }

    /// What's shown only while open is covered once you look away, or go
    /// away.
    fn cover_unseen(&mut self) {
        let looking = self.focus == Focus::Messages && self.present() && !self.popup_open();
        if let Some(open) = self.open.as_mut() {
            open.cover_unless_viewed(looking);
        }
    }

    /// Someone is at tuigram: its window has focus, and a key was pressed
    /// recently enough (see [`App::watching`]).
    fn present(&self) -> bool {
        self.terminal_focused && self.idle() < self.away_after()
    }

    /// How long without a key counts as away: [`IDLE_AFTER`] where the
    /// terminal never says when its window loses focus, [`AWAY_AFTER`]
    /// where it does.
    fn away_after(&self) -> Duration {
        if self.focus_reported {
            AWAY_AFTER
        } else {
            IDLE_AFTER
        }
    }

    /// The user would see a new message in this chat without being told:
    /// tuigram's window has focus. Where the terminal never reports focus,
    /// only the chat being read counts.
    /// In a forum, only the topic open is being read: `topic` is the one
    /// the message is in.
    fn sees(&self, chat_id: i64, topic: Option<i32>) -> bool {
        // The photo viewer and the video player hide every chat.
        if self.photo_view.is_some() || self.video_view.is_some() {
            return false;
        }
        if self.focus_reported {
            self.terminal_focused
        } else {
            self.watching(chat_id)
                && self
                    .open
                    .as_ref()
                    .is_some_and(|o| o.topic.is_none() || o.topic == topic)
        }
    }

    /// Online on Telegram while the user is at tuigram: logged in, its window
    /// focused, and a key pressed in the last [`IDLE_AFTER`].
    fn update_online(&mut self) {
        let online = matches!(self.screen, Screen::Main)
            && self.quit_deadline.is_none()
            && self.terminal_focused
            && self.idle() < IDLE_AFTER;
        if online != self.online {
            self.online = online;
            self.tg.set_online(online);
        }
    }

    /// New messages from TDLib, which already left out muted chats and
    /// messages read elsewhere. Those the user sees anyway, or that came in
    /// before tuigram started, are dropped.
    fn on_notifications(&mut self, update: UpdateNotificationGroup) {
        self.notifier.remove(&update.removed_notification_ids);
        // A secret chat someone started was taken here, though the setting
        // says not to: before it reached Telegram, or because it couldn't.
        let taken = update
            .added_notifications
            .iter()
            .any(|n| matches!(n.r#type, NotificationType::NewSecretChat));
        if taken && !self.settings.accept_secret_chats {
            let who = self
                .chats
                .title(update.chat_id)
                .unwrap_or(lang::t("Someone"));
            self.status = Some(lang::f(
                "{who} started a secret chat, which this computer took anyway: :leave ends it",
                &[("who", &who)],
            ));
        }
        let chat_id = update.chat_id;
        // No sound for these: the chat's is off, they were sent without one,
        // or they were shown before and come again.
        let no_sound = update.notification_sound_id == 0;
        for notification in update.added_notifications {
            let topic = match &notification.r#type {
                NotificationType::NewMessage(new) => self
                    .forum
                    .as_ref()
                    .filter(|f| f.chat_id == chat_id)
                    .map(|f| f.topic_of(&new.message)),
                _ => None,
            };
            if notification.date < self.notify_since {
                continue;
            }
            let seen = self.sees(chat_id, topic);
            if matches!(
                notification.r#type,
                NotificationType::NewMessage(_) | NotificationType::NewSecretChat
            ) {
                self.ring_for(notification.is_silent || no_sound, seen);
            }
            // The sound is a setting of its own, so it rang above even with
            // notifications off.
            if seen || self.notify_with == Notifications::Off {
                continue;
            }
            let new = match notification.r#type {
                NotificationType::NewMessage(new) => new,
                // Someone started one, and this computer took it.
                NotificationType::NewSecretChat => {
                    let note = self.note(
                        notification.id,
                        chat_id,
                        lang::t("Secret chat").into(),
                        lang::t("Someone started a secret chat with you").into(),
                        notification.is_silent || no_sound,
                    );
                    self.notifier.add(note, Instant::now());
                    continue;
                }
                _ => continue,
            };
            // Notifications stay in the system's list, so a secret chat's
            // say neither who nor what, as in Telegram's apps.
            if self.chats.is_secret(chat_id) {
                let note = self.note(
                    notification.id,
                    chat_id,
                    lang::t("Secret chat").into(),
                    lang::t("New message").into(),
                    notification.is_silent || no_sound,
                );
                self.notifier.add(note, Instant::now());
                continue;
            }
            let text = if new.show_preview {
                self.notification_text(&new.message)
            } else {
                lang::t("New message").into()
            };
            let chat = format!(
                "{}{}",
                self.chats.title(chat_id).unwrap_or("Telegram"),
                self.chats.badge(chat_id).map_or("", Badge::mark)
            );
            let note = self.note(
                notification.id,
                chat_id,
                chat,
                text,
                notification.is_silent || no_sound,
            );
            self.notifier.add(note, Instant::now());
        }
    }

    /// A notification about `chat` saying `text`, with as much of either as
    /// `Settings.notification_text` lets out.
    fn note(&self, id: i32, chat_id: i64, chat: String, text: String, silent: bool) -> Note {
        let (chat, text) = match self.settings.notification_text {
            NotificationText::All => (chat, text),
            NotificationText::Chat => (chat, lang::t("New message").into()),
            NotificationText::Nothing => ("Telegram".into(), lang::t("New message").into()),
        };
        Note {
            id,
            chat_id,
            chat,
            text,
            silent,
        }
    }

    /// "Alice: see you at 5" in groups; just the text in private chats,
    /// where the chat's name says who, and in channels.
    fn notification_text(&self, message: &Message) -> String {
        // "Alice joined the group", whatever the chat.
        if let Some(service) = crate::service::Service::of(&message.content) {
            let sender = Sender::from(&message.sender_id);
            let name = |who| match who {
                Sender::User(id) => {
                    (self.users.get(&id).cloned()).unwrap_or_else(|| lang::t("Someone").into())
                }
                Sender::Chat(id) => self.chats.title(id).unwrap_or(lang::t("Someone")).into(),
            };
            let actor = crate::service::Part::Name(name(sender));
            let parts = service.sentence(sender, actor, self.chats.my_id(), name);
            return crate::service::text(&parts);
        }
        let text = crate::chats::content_text(&message.content, message.is_outgoing);
        match &message.sender_id {
            MessageSender::User(sender) if sender.user_id != message.chat_id => {
                match self.users.get(&sender.user_id) {
                    Some(name) => format!("{name}: {text}"),
                    None => text,
                }
            }
            _ => text,
        }
    }

    /// Plays the sound for a new message Telegram tells of, as it comes,
    /// whatever its notification does: unless its chat makes no sound, or
    /// the user sees it come and didn't ask for one then. A burst rings
    /// once, at most once per [`RING_GAP`]. Over SSH it would play on the
    /// other computer, so it doesn't.
    fn ring_for(&mut self, silent: bool, seen: bool) {
        let now = Instant::now();
        if silent
            || (seen && !self.settings.sound_when_focused)
            || self.over_ssh
            || self.rang_at.is_some_and(|at| now < at + RING_GAP)
        {
            return;
        }
        let Some(sound) = &self.sound else {
            return;
        };
        self.rang_at = Some(now);
        self.player.ring(Arc::clone(sound));
    }

    fn send_notification(&mut self) {
        let Some(mut alert) = self.notifier.due(Instant::now()) else {
            return;
        };
        // tuigram's own sound went as the messages came (`App::ring_for`),
        // so the terminal makes none of its own.
        if self.sound.is_some() && !self.over_ssh {
            alert.silent = true;
        }
        self.notifications_sent += 1;
        let id = self.notifications_sent;
        let (with, in_tmux, over_ssh) = (self.notify_with, self.in_tmux, self.over_ssh);
        if notify::goes_to_desktop(with, in_tmux, over_ssh, tmux::any_client_attached) {
            notify::desktop(&alert);
            return;
        }
        if let Some(code) = notify::escape(self.notify_with, &alert, id, self.in_tmux) {
            notify::send(&code);
        }
    }

    fn set_unread_chats(&mut self, count: i32) {
        if count != self.unread_chats {
            self.unread_chats = count;
            notify::send(&notify::title(count));
        }
    }

    /// `:leave`: asks before leaving the chat the command is about
    /// ([`App::command_chat`]). Only groups and channels can be left.
    fn ask_to_leave(&mut self) {
        let chat_id = self.command_chat();
        let Some((chat_id, chat)) = chat_id.and_then(|id| Some((id, self.chats.get(id)?))) else {
            self.status = Some(lang::t("Open the group or channel to leave first").into());
            return;
        };
        if let Some(secret_id) = chat.secret_id {
            let title = self.chats.title(chat_id).unwrap_or_default();
            self.confirm = Some(Confirm::new(
                lang::t("End this secret chat?"),
                vec![
                    lang::f("With {name}.", &[("name", &title)]),
                    lang::t("Nothing more can be sent in it, by either of you,").into(),
                    lang::t("and its messages are deleted from this computer.").into(),
                ],
                Confirmed::EndSecret { chat_id, secret_id },
            ));
            return;
        }
        if chat.is_private {
            self.status = Some(lang::t("A chat with one person can't be left").into());
            return;
        }
        if !self.chats.joined(chat_id) {
            self.status = Some(lang::t("You're not in this chat").into());
            return;
        }
        let title = self.chats.title(chat_id).unwrap_or_default();
        let (ask, why) = if chat.is_channel {
            (
                lang::t("Leave this channel?"),
                lang::t("Its posts stop coming to you."),
            )
        } else {
            (
                lang::t("Leave this group?"),
                lang::t("Its messages stop coming to you."),
            )
        };
        let mut confirm = Confirm::new(
            ask,
            vec![title.to_string(), why.into()],
            Confirmed::Leave(chat_id),
        );
        confirm.badge = self.chats.badge(chat_id);
        self.confirm = Some(confirm);
    }

    /// `R` on a chat in the list, or on a topic in a forum's: asks before
    /// marking everything in it as read, without opening it. Viewing its
    /// newest message reads it up to that message; Telegram then sends
    /// `updateChatReadInbox`, and the unread count goes from the list. A
    /// forum's read inbox is per topic, and the list only knows the
    /// forum's newest message, which is one topic's — so a forum is read
    /// topic by topic, from its topics.
    fn ask_to_read_chat(&mut self) {
        // What `y` would read.
        let (chat_id, topic, name) = match self.focus {
            Focus::Topics => {
                let Some(forum) = self.forum.as_ref() else {
                    return;
                };
                let Some(topic) = forum.current() else {
                    return;
                };
                (forum.chat_id, Some(topic.id), topic.name.clone())
            }
            _ => {
                let Some(chat_id) = self.selected else {
                    return;
                };
                let Some(chat) = self.chats.get(chat_id) else {
                    return;
                };
                (chat_id, None, chat.title.clone())
            }
        };
        if let Some(why) = self.cant_read(chat_id, topic) {
            self.status = Some(why);
            return;
        }
        // Reading the chat would leave every topic but the newest's unread,
        // so its topics are read together.
        if topic.is_none() && self.chats.is_forum(chat_id) {
            self.ask_to_read_forum(chat_id);
            return;
        }
        let marked = topic.is_none() && self.chats.get(chat_id).is_some_and(|c| c.marked_unread);
        let mut lines = vec![
            name,
            lang::t("Everything in it shows as read,").into(),
            lang::t("on all your devices.").into(),
        ];
        // Set on another device, the marker goes with the rest.
        if marked {
            lines.push(lang::t("Its unread marker goes too.").into());
        }
        let mut confirm = Confirm::new(
            lang::t("Mark all messages as read?"),
            lines,
            Confirmed::ReadChat { chat_id, topic },
        );
        confirm.badge = self.chats.badge(chat_id);
        self.confirm = Some(confirm);
    }

    /// Why `R` won't read a chat, or a topic in it, for now, if it won't.
    fn cant_read(&self, chat_id: i64, topic: Option<i32>) -> Option<String> {
        if topic.is_none() && self.chats.is_forum(chat_id) {
            // A second read would drop the first's answers, leaving it partly
            // read; every read ends, answered or not.
            let read = self.read_forum.as_ref()?;
            let forum = self.chats.title(read.chat_id).unwrap_or_default();
            return Some(lang::f(
                "Still reading the topics of {forum}",
                &[("forum", &forum)],
            ));
        }
        // Read from the list, a secret chat's messages would start their
        // self-destruct timers unseen.
        if self.chats.is_secret(chat_id) {
            return Some(lang::t("Open a secret chat to read it").into());
        }
        let (unread, marked) = match topic {
            Some(id) => (self.forum.as_ref()?.get(id)?.unread, false),
            None => {
                let chat = self.chats.get(chat_id)?;
                (chat.unread, chat.marked_unread)
            }
        };
        if unread == 0 && !marked {
            return Some(lang::t("Nothing unread in it").into());
        }
        // viewMessages reads up to an id, which TDLib gives with the chat or
        // topic: without one, nothing would be read.
        if unread > 0 && self.read_newest(chat_id, topic) == 0 {
            return Some(lang::t("Its messages aren't loaded yet").into());
        }
        None
    }

    /// The ask for a forum picked in the chat list. Its topics aren't
    /// known here, so the ask names none: it says what reading does and
    /// reads them all once agreed ([`App::read_forum`]).
    fn ask_to_read_forum(&mut self, chat_id: i64) {
        let Some(chat) = self.chats.get(chat_id) else {
            return;
        };
        let mut lines = vec![
            chat.title.clone(),
            lang::t("Every topic in it shows as read,").into(),
            lang::t("on all your devices.").into(),
        ];
        if chat.marked_unread {
            lines.push(lang::t("Its unread marker goes too.").into());
        }
        let mut confirm = Confirm::new(
            lang::t("Mark all its topics as read?"),
            lines,
            Confirmed::ReadForum { chat_id },
        );
        confirm.badge = self.chats.badge(chat_id);
        self.confirm = Some(confirm);
    }

    /// Reads every topic of a forum, which one `viewMessages` can't do:
    /// it reads a single topic, while the chat's unread count is the sum
    /// of them all. TDLib is asked for the topics a page at a time, and
    /// then for every topic whose newest message the page didn't name
    /// ([`App::read_forum_page`], [`App::read_forum_topic`]).
    fn read_forum(&mut self, chat_id: i64) {
        let request = self.topics_asked.wrapping_add(1);
        self.topics_asked = request;
        let from = topics::Offset::default();
        self.read_forum = Some(ForumRead {
            chat_id,
            page: Some((request, from)),
            topics: HashSet::new(),
            waiting: VecDeque::new(),
        });
        self.tg.forum_topics(chat_id, request, from);
    }

    /// A page of topics for a read under way: the unread ones whose newest
    /// message the page names are read at once; the rest are asked for one
    /// by one, since only `getForumTopic` says what their newest is. A page
    /// naming nothing new, or the same place again, ends the paging: TDLib's
    /// offset going in circles would otherwise ask forever.
    fn read_forum_page(&mut self, chat_id: i64, request: u32, page: Option<&ForumTopics>) {
        let Some(read) = self.read_forum.as_mut() else {
            return;
        };
        if read.chat_id != chat_id || read.page.map(|(asked, _)| asked) != Some(request) {
            return;
        }
        // Kept for the next page's offset: TDLib naming the same place
        // again would page in circles.
        let from = read.page.map(|(_, from)| from).unwrap_or_default();
        read.page = None;
        let Some(page) = page else {
            // Not read whole, it isn't said to be, nor the chat marked read.
            self.read_forum = None;
            let forum = self.chats.title(chat_id).unwrap_or_default();
            self.status = Some(lang::f(
                "Couldn't read the topics of {forum}",
                &[("forum", &forum)],
            ));
            return;
        };
        let next = topics::Offset {
            date: page.next_offset_date,
            message_id: page.next_offset_message_id,
            topic_id: page.next_offset_forum_topic_id,
        };
        let more = !page.topics.is_empty() && next != topics::Offset::default() && next != from;
        let mut read_now = Vec::new();
        for topic in &page.topics {
            let id = topic.info.forum_topic_id;
            let newest = topic.last_message.as_ref().map(|m| m.id);
            match topic_read(topic.unread_count, newest, topic.last_read_inbox_message_id) {
                TopicRead::Now(newest) => read_now.push((id, newest)),
                TopicRead::Done => {}
                TopicRead::Ask => read.waiting.push_back(id),
            }
        }
        if more {
            let request = self.topics_asked.wrapping_add(1);
            self.topics_asked = request;
            read.page = Some((request, next));
        }
        let page_ask = read.page;
        for (id, newest) in read_now {
            self.read_up_to(chat_id, Some(id), newest);
        }
        if let Some((request, from)) = page_ask {
            self.tg.forum_topics(chat_id, request, from);
        }
        self.ask_read_topics();
        self.finish_forum_read();
    }

    /// Asks for the topics a forum read waits on, up to
    /// [`FORUM_READ_ASKS`] at a time.
    fn ask_read_topics(&mut self) {
        let Some(read) = self.read_forum.as_mut() else {
            return;
        };
        while read.topics.len() < FORUM_READ_ASKS
            && let Some(id) = read.waiting.pop_front()
        {
            read.topics.insert((read.chat_id, id));
            self.tg.forum_topic(read.chat_id, id);
        }
    }

    /// A topic asked for by [`App::read_forum_page`], now saying what its
    /// newest message is and whether anything in it is unread: read up to
    /// it when there's something to read. One that's gone reads nothing and
    /// isn't asked again.
    fn read_forum_topic(&mut self, chat_id: i64, topic_id: i32, topic: Option<&ForumTopic>) {
        if let Some(read) = self.read_forum.as_mut() {
            read.topics.remove(&(chat_id, topic_id));
        }
        if let Some(last) = topic
            .filter(|t| t.unread_count > 0)
            .and_then(|t| t.last_message.as_ref())
        {
            self.read_up_to(chat_id, Some(topic_id), last.id);
        }
        self.ask_read_topics();
        self.finish_forum_read();
    }

    /// A forum read whole, once TDLib has answered every page and every
    /// topic asked about: a marker set by hand goes with it, as it does
    /// when a chat is read the same way.
    fn finish_forum_read(&mut self) {
        if !self
            .read_forum
            .as_ref()
            .is_some_and(|r| r.page.is_none() && r.topics.is_empty() && r.waiting.is_empty())
        {
            return;
        }
        let Some(read) = self.read_forum.take() else {
            return;
        };
        // TDLib recounts the row only when the chat itself is viewed, so it's
        // read too, which also clears a mark set by hand.
        self.mark_chat_read(read.chat_id, None);
        let forum = self.chats.title(read.chat_id).unwrap_or_default();
        self.status = Some(lang::f(
            "Marked the topics of {forum} as read",
            &[("forum", &forum)],
        ));
    }

    /// A forum whose topics are all read, while its row still counts
    /// unread messages: TDLib recounts a forum's row only when the chat
    /// itself is read, never its topics, so it's read up to where the
    /// topics are, which reads nothing that wasn't. TDLib's
    /// `updateChatReadInbox` then clears the row.
    fn recount_read_forum(&mut self) {
        let Some(forum) = self.forum.as_mut() else {
            return;
        };
        let chat_id = forum.chat_id;
        // Viewing a message reads its mention.
        let Some(chat) = self
            .chats
            .get(chat_id)
            .filter(|c| c.unread > 0 && c.mentions == 0)
        else {
            return;
        };
        if let Some(up_to) = forum.recount(self.chats.read_inbox(chat_id), chat.reactions) {
            self.read_up_to(chat_id, None, up_to);
        }
    }

    /// How many unseen mentions TDLib counts in a chat; none in a forum
    /// means none in its topics.
    fn set_mentions(&mut self, chat_id: i64, count: i32) {
        self.chats.set_mentions(chat_id, count);
        if let Some(forum) = self.forum.as_mut().filter(|f| f.chat_id == chat_id)
            && count == 0
        {
            forum.mentions_seen();
        }
        self.recount_forum_of(chat_id);
    }

    /// As [`App::set_mentions`], for unseen reactions to your messages.
    fn set_reactions(&mut self, chat_id: i64, count: i32) {
        self.chats.set_reactions(chat_id, count);
        if let Some(forum) = self.forum.as_mut().filter(|f| f.chat_id == chat_id)
            && count == 0
        {
            forum.reactions_seen();
        }
        self.recount_forum_of(chat_id);
    }

    /// [`App::recount_read_forum`], if `chat_id` is the forum open.
    fn recount_forum_of(&mut self, chat_id: i64) {
        if self.forum.as_ref().is_some_and(|f| f.chat_id == chat_id) {
            self.recount_read_forum();
        }
    }

    /// The newest message of this chat, or of this topic in it, which
    /// viewing reads everything up to; 0 if it isn't known. Looked up at
    /// the ask and again at the `y`: what arrives between them reads too.
    fn read_newest(&self, chat_id: i64, topic: Option<i32>) -> i64 {
        match topic {
            Some(id) => self
                .forum
                .as_ref()
                .and_then(|f| f.get(id))
                .map_or(0, |t| t.newest()),
            None => self.chats.last_message(chat_id),
        }
    }

    /// The ask's `y`: views the chat's newest message, which reads
    /// everything up to it, on all devices. A chat marked as unread by
    /// hand loses its marker too — reading it is what the marker reminded
    /// of. As in [`App::mark_seen`], timers of the open chat's
    /// self-destructing messages start, so they go on time; a chat not
    /// open has them started by TDLib.
    fn mark_chat_read(&mut self, chat_id: i64, topic: Option<i32>) {
        let newest = self.read_newest(chat_id, topic);
        if newest != 0 {
            self.read_up_to(chat_id, topic, newest);
        }
        if topic.is_none() && self.chats.get(chat_id).is_some_and(|c| c.marked_unread) {
            self.unmark_unread(chat_id);
        }
    }

    /// `R`'s read receipt, sent only once its `Confirm` was agreed to, and
    /// never for a secret chat (see [`App::cant_read`]): views
    /// `newest`, which reads everything up to it. Also a forum's, once its
    /// topics are all read ([`App::recount_read_forum`]).
    fn read_up_to(&mut self, chat_id: i64, topic: Option<i32>, newest: i64) {
        self.tg.view_messages(chat_id, topic, vec![newest]);
        if let Some(open) = self
            .open
            .as_mut()
            .filter(|o| o.chat_id == chat_id && o.topic == topic)
        {
            open.seen = open.seen.max(newest);
            open.start_timers(false, newest, SystemTime::now());
        }
    }

    /// The chat a command is about: the selected one in the list, or else
    /// the one of the pane with the keys, the comments' group in them.
    fn command_chat(&self) -> Option<i64> {
        match self.focus {
            Focus::Chats => self.selected,
            _ => self.focused().map(|o| o.chat_id),
        }
    }

    /// `:secret`: asks before starting a secret chat with the person the
    /// chat the command is about is with.
    fn ask_secret_chat(&mut self) {
        let Some(user_id) = self.command_chat().and_then(|id| self.chats.person(id)) else {
            self.status =
                Some(lang::t("Open a chat with someone to start a secret chat with them").into());
            return;
        };
        if self.chats.is_bot(user_id) {
            self.status = Some(lang::t("Bots can't be in secret chats").into());
            return;
        }
        let with = self
            .users
            .get(&user_id)
            .cloned()
            .unwrap_or_else(|| lang::t("them").into());
        let lines = vec![
            lang::f("With {name}.", &[("name", &with)]),
            lang::t("It's end-to-end encrypted, and kept only").into(),
            lang::t("on this computer and on the device of theirs that").into(),
            lang::t("accepts it: your other devices won't have it.").into(),
        ];
        self.confirm = Some(Confirm::new(
            lang::t("Start a secret chat?"),
            lines,
            Confirmed::StartSecret { user_id, with },
        ));
        let badge = self.command_chat().and_then(|id| self.chats.badge(id));
        if let Some(confirm) = self.confirm.as_mut() {
            confirm.badge = badge;
        }
    }

    /// The open secret chat, with its state, for `:key` and `:timer`, whose
    /// popups go over it; or why there's none, said in the status bar.
    fn open_secret_chat(&mut self) -> Option<(i64, Secret)> {
        let found = self
            .open
            .as_ref()
            .map(|o| o.chat_id)
            .filter(|&id| self.chats.is_secret(id))
            .and_then(|id| Some((id, self.chats.secret(id)?.clone())));
        if found.is_none() {
            self.status = Some(lang::t("Open a secret chat first (:secret starts one)").into());
        }
        found
    }

    /// `:timer`: how long new messages in the secret chat last once seen.
    fn open_timer_menu(&mut self) {
        let Some((chat_id, _)) = self.open_secret_chat() else {
            return;
        };
        if let Some(why) = self.cant_send(chat_id) {
            self.status = Some(why);
            return;
        }
        self.timer_menu = Some(TimerMenu::new(chat_id, self.chats.auto_delete(chat_id)));
    }

    /// The timer popup takes all keys while it's up.
    fn on_timer_key(&mut self, key: KeyEvent) {
        let Some(menu) = self.timer_menu.as_mut() else {
            return;
        };
        let last = menu.choices.len() - 1;
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => menu.selected = (menu.selected + 1).min(last),
            KeyCode::Char('k') | KeyCode::Up => menu.selected = menu.selected.saturating_sub(1),
            KeyCode::Char('g') => menu.selected = 0,
            KeyCode::Char('G') => menu.selected = last,
            KeyCode::Enter | KeyCode::Char('l') => {
                let (chat_id, seconds) = (menu.chat_id, menu.choices[menu.selected]);
                self.timer_menu = None;
                if let Some(why) = self.cant_send(chat_id) {
                    self.status = Some(why);
                    return;
                }
                // Only if it changes: setting it again would send the chat a
                // message saying so. Kept at once, so a second Enter before
                // Telegram answers doesn't send another.
                if seconds != self.chats.auto_delete(chat_id) {
                    self.tg.set_timer(chat_id, seconds);
                    self.chats.set_auto_delete(chat_id, seconds);
                }
            }
            KeyCode::Esc | KeyCode::Char('q' | 'h') => self.timer_menu = None,
            _ => {}
        }
    }

    /// `:key`: the secret chat's key, as a picture and in numbers, for both
    /// sides to compare.
    fn show_key(&mut self) {
        let Some((chat_id, secret)) = self.open_secret_chat() else {
            return;
        };
        let with = self
            .chats
            .title(chat_id)
            .unwrap_or(lang::t("them"))
            .to_string();
        if crate::secret::key_picture(&secret.key_hash).is_none() {
            self.status = Some(match secret.state {
                SecretState::Pending => lang::f(
                    "The key is made once {with} accepts the secret chat",
                    &[("with", &with)],
                ),
                _ => lang::t("Telegram gave no key to compare for this chat").into(),
            });
            return;
        }
        self.key_view = Some(KeyView {
            chat_id,
            with,
            hash: secret.key_hash,
        });
    }

    /// `:logout` asks first: Tab can put it in, and logging in again takes a
    /// code, and maybe the password.
    fn ask_to_log_out(&mut self) {
        let mut lines: Vec<String> = vec![
            lang::t("This ends the session on Telegram and deletes what").into(),
            lang::t("tuigram keeps on this computer. Logging in again").into(),
            lang::t("takes a code, and your password if you have one.").into(),
        ];
        if self.chats.has_secret_chats() {
            lines.push(lang::t("Your secret chats go too: they're kept only here.").into());
        }
        self.confirm = Some(Confirm::new(lang::t("Log out?"), lines, Confirmed::Logout));
    }

    /// `:logout`, once asked: ends the session on Telegram's side and
    /// deletes what TDLib keeps on this computer. The login screen comes
    /// back once TDLib closes.
    fn log_out(&mut self) {
        self.tg.log_out();
        self.relogin = true;
        self.screen = login_screen(LoginStep::LoggingOut);
    }

    /// Drops everything from the old session before a new client starts, so
    /// nothing from it shows up after logging in again, maybe as someone else.
    fn forget_session(&mut self) {
        // Highlights are chat ids of the old account.
        self.settings.highlighted_chats.clear();
        if let Err(e) = self.settings.save(&self.settings_path) {
            self.status = Some(format!("{}{e:#}", lang::t("Couldn't save settings: ")));
        }
        self.chats = Chats::default();
        self.chats.set_unread_first(self.settings.unread_first);
        self.users.clear();
        self.selected = None;
        self.open = None;
        self.forum = None;
        self.sending_scheduled.clear();
        // A read agreed to by the old account mustn't go on in the next.
        self.read_forum = None;
        self.focus = Focus::Chats;
        self.images.forget_files();
        self.player.stop();
        self.recording = None;
        self.inline_video = None;
        self.opening.clear();
        self.revealing.clear();
        self.copying.clear();
        self.close_popups();
        // After the comments close, which keeps what's written in them.
        self.comment_drafts.clear();
        self.finding = None;
        self.asking_read = None;
        // Its launch went with the old client.
        self.opening_web_app = None;
        self.web_app = None;
        self.completion = None;
        self.stickers = None;
        // The next account says if it has Premium; one without may not.
        self.premium = false;
        self.prompt = None;
        self.resizing = None;
        self.loading_lists.clear();
        self.loaded_lists.clear();
        self.wanted_lists.clear();
        // Chats of the old account.
        self.jumps = Jumps::default();
        self.pending_g = false;
        // The client that knew about being online and typing is gone.
        self.online = false;
        self.typing = None;
        self.notifier.clear();
        self.notify_since = i32::MAX;
        self.set_unread_chats(0);
    }

    /// `n` (`step` 1) goes to the next older match, `N` (-1) to the next newer.
    fn next_match(&mut self, step: isize) {
        let Some(search) = self.open.as_ref().and_then(|o| o.search.as_ref()) else {
            return;
        };
        let Some(current) = search.current else {
            return;
        };
        match current.checked_add_signed(step) {
            Some(index) => self.go_to_match(index),
            None => self.status = Some(lang::t("No newer matches").into()),
        }
    }

    /// Moves the cursor to search match `index` (0 = newest), fetching more
    /// results first if it's past the ones fetched.
    fn go_to_match(&mut self, index: usize) {
        let Some(open) = self.open.as_mut() else {
            return;
        };
        let Some(search) = open.search.as_mut() else {
            return;
        };
        if let Some(&id) = search.results.get(index) {
            search.current = Some(index);
            self.jump_to_message(Pane::Chat, id);
        } else if !search.done {
            search.wanted = Some(index);
            if !search.loading {
                search.loading = true;
                let (query, ask) = (search.query.clone(), search.ask.clone());
                let (from, offset) = (search.next_from, search.next_offset.clone());
                let secret = self.chats.is_secret(open.chat_id);
                self.tg.search_messages(
                    open.chat_id,
                    open.topic,
                    secret,
                    query,
                    ask,
                    from,
                    offset,
                    SEARCH_PAGE,
                );
            }
        } else if search.results.is_empty() {
            self.status = Some(lang::f(
                "No messages match \"{query}\"",
                &[("query", &search.query)],
            ));
            open.search = None;
        } else {
            self.status = Some(lang::t("No older matches").into());
        }
    }

    /// Puts the cursor on a message in `pane`, loading the history around
    /// it if it's not loaded.
    fn jump_to_message(&mut self, pane: Pane, id: i64) {
        let Some(open) = self.pane_mut(pane) else {
            return;
        };
        open.mentions_asked = None;
        open.unread_after = None;
        if open.messages.contains_key(&id) {
            open.selected = Some(id);
            // A jump still loading elsewhere would move the cursor away.
            if matches!(open.loading, Some(Page::Around(_))) {
                open.loading = None;
            }
            return;
        }
        // The page replaces the loaded messages when it arrives.
        self.load(pane, Page::Around(id));
    }

    /// Back to following the newest message, reloading if an older part of
    /// what `pane` shows is.
    fn jump_to_newest(&mut self, pane: Pane) {
        let Some(open) = self.pane_mut(pane) else {
            return;
        };
        open.mentions_asked = None;
        open.unread_after = None;
        open.selected = None;
        // A page around an older message on its way would take the view
        // away again.
        if open.at_newest && !matches!(open.loading, Some(Page::Around(_))) {
            return;
        }
        open.messages.clear();
        open.scroll = None;
        open.layout = None;
        open.at_newest = true;
        open.all_loaded = false;
        open.loading = None;
        self.load_older_messages(pane);
    }

    fn open_selected_chat(&mut self) {
        if let Some(chat_id) = self.selected {
            self.open_chat(chat_id);
        }
    }

    /// Opens a chat, in the list or not: one found with `s` may be a
    /// public group you're not in. Ctrl-o comes back to the chat before.
    fn open_chat(&mut self, chat_id: i64) {
        if let Some(here) = self.here().filter(|h| h.chat_id != chat_id) {
            self.jumps.leave(here);
        }
        self.enter_chat(chat_id);
    }

    /// Where the cursor is: the open chat, and the message it's on.
    fn here(&self) -> Option<Jump> {
        self.open.as_ref().map(|o| Jump {
            chat_id: o.chat_id,
            topic: o.topic,
            message_id: o.selected,
        })
    }

    /// Ctrl-o (`back`) or Ctrl-i: to the chat or message left before, or
    /// forward again to where Ctrl-o came from.
    fn jump(&mut self, back: bool) {
        let here = self.here();
        match self.jumps.go(back, here) {
            Some(to) => {
                let entered = self
                    .open
                    .as_ref()
                    .is_none_or(|o| o.place() != (to.chat_id, to.topic));
                if entered {
                    self.enter_chat(to.chat_id);
                    if let Some(topic) = to.topic {
                        self.enter_topic(topic);
                    }
                }
                // A chat that became a forum shows its topics.
                if self
                    .open
                    .as_ref()
                    .is_none_or(|o| o.place() != (to.chat_id, to.topic))
                {
                    return;
                }
                self.focus = Focus::Messages;
                match to.message_id {
                    Some(id) => self.jump_to_message(Pane::Chat, id),
                    // Just opened, it's at its first unread message, or
                    // the newest if there's none: what came in since you
                    // left isn't read unseen.
                    None if entered => {}
                    None => self.jump_to_newest(Pane::Chat),
                }
            }
            None if back => self.status = Some(lang::t("Nothing to go back to").into()),
            None => self.status = Some(lang::t("Nothing to go forward to").into()),
        }
    }

    /// [`App::open_chat`], without Ctrl-o coming back to the chat before.
    fn enter_chat(&mut self, chat_id: i64) {
        match self.open.as_ref().is_some_and(|o| o.chat_id == chat_id) {
            // Back in the chat open: its comments stay beside it, and only
            // they do.
            true => {
                self.finding = None;
                self.close_pane_popups();
            }
            false => {
                // Their group, opened as the chat, stays open in TDLib: a close
                // and an open are tasks that could reach it in either order.
                if let Some(comments) = self.comments.as_mut()
                    && comments.group() == Some(chat_id)
                {
                    comments.forget_group();
                }
                self.close_chat_popups();
            }
        }
        if self.chats.in_list(chat_id, self.chats.shown()) && self.selected != Some(chat_id) {
            // The list's cursor goes to it, even if the filter hid it.
            if !self.chats.ids().contains(&chat_id) {
                self.chats.set_filter("");
            }
            self.selected = Some(chat_id);
        }
        if self.chats.is_forum(chat_id) {
            self.enter_forum(chat_id);
            return;
        }
        self.focus = Focus::Messages;
        // Even the chat open, marked meanwhile, is unmarked entering it
        // again. It's opened first, so it stays put among the unread.
        let marked = self.chats.get(chat_id).is_some_and(|c| c.marked_unread);
        if self.open.as_ref().is_some_and(|o| o.chat_id == chat_id) {
            if marked {
                self.chats.opened(chat_id);
                self.unmark_unread(chat_id);
            }
            return;
        }
        self.leave_chat();
        // TDLib only sends some updates (e.g. for channels) while a chat is open.
        self.tg.open_chat(chat_id);
        self.chats.opened(chat_id);
        if marked {
            self.unmark_unread(chat_id);
        }
        let mut open = OpenChat::new(chat_id);
        // With unread messages, it opens at the first of them, as in
        // Telegram, and nothing is read until you get to the newest. (In a
        // secret chat, reading them all at once would also start their
        // timers.)
        if self.chats.get(chat_id).is_some_and(|c| c.unread > 0) {
            open.open_at_unread(self.chats.read_inbox(chat_id));
        }
        self.show_messages(open);
    }

    /// Shows a forum's topics in a pane of their own, the keys there, to
    /// pick one to read.
    fn enter_forum(&mut self, chat_id: i64) {
        self.focus = Focus::Topics;
        let marked = self.chats.get(chat_id).is_some_and(|c| c.marked_unread);
        if self.forum.as_ref().is_some_and(|f| f.chat_id == chat_id) {
            if marked {
                self.chats.opened(chat_id);
                self.unmark_unread(chat_id);
            }
            return;
        }
        self.leave_chat();
        // Topics are only kept up to date while the forum is open.
        self.tg.open_chat(chat_id);
        self.chats.opened(chat_id);
        if marked {
            self.unmark_unread(chat_id);
        }
        self.forum = Some(Forum::new(chat_id));
        self.ask_topics();
    }

    /// Opens a topic of the forum shown, as [`App::open_chat`] opens a
    /// chat: Ctrl-o comes back to where the cursor was.
    fn open_topic(&mut self, topic_id: i32) {
        let Some(chat_id) = self.forum.as_ref().map(|f| f.chat_id) else {
            return;
        };
        if let Some(here) = self
            .here()
            .filter(|h| (h.chat_id, h.topic) != (chat_id, Some(topic_id)))
        {
            self.jumps.leave(here);
        }
        self.enter_topic(topic_id);
    }

    /// [`App::open_topic`], without Ctrl-o coming back.
    fn enter_topic(&mut self, topic_id: i32) {
        let Some(forum) = self.forum.as_mut() else {
            return;
        };
        forum.selected = Some(topic_id);
        let chat_id = forum.chat_id;
        // One opened from a link or Ctrl-o may not be loaded: its name is
        // asked for, rather than leaving it unnamed.
        if forum.get(topic_id).is_none() {
            self.ask_topic(topic_id);
        }
        self.focus = Focus::Messages;
        if self
            .open
            .as_ref()
            .is_some_and(|o| o.place() == (chat_id, Some(topic_id)))
        {
            return;
        }
        self.close_chat_popups();
        // The forum stays open in TDLib: it's the same chat.
        self.leave_messages();
        let mut open = OpenChat::new(chat_id);
        open.topic = Some(topic_id);
        // At its first unread message, as a chat opens. One not loaded yet
        // does once TDLib says how it is (`App::topic_known`).
        if let Some(read) = self
            .forum
            .as_ref()
            .and_then(|f| f.get(topic_id))
            .filter(|t| t.unread > 0)
            .map(|t| t.read_inbox())
        {
            open.open_at_unread(read);
        }
        self.show_messages(open);
    }

    /// The topic open was opened before TDLib said how it is (from a link,
    /// or Ctrl-o into a forum): now that it has, it goes to its first
    /// unread message, unless the cursor went somewhere already. Nothing
    /// was read meanwhile (`App::looking_at`).
    fn topic_known(&mut self) {
        let Some(open) = self.open.as_mut().filter(|o| {
            o.unread_line.is_none()
                && o.selected.is_none()
                && o.seen == 0
                && !matches!(o.loading, Some(Page::Around(_)))
        }) else {
            return;
        };
        let Some(read) = open
            .topic
            .and_then(|id| self.forum.as_ref()?.get(id))
            .filter(|t| t.unread > 0)
            .map(|t| t.read_inbox())
        else {
            return;
        };
        open.open_at_unread(read);
        match open.first_page() {
            Page::Latest => {}
            page => self.load(Pane::Chat, page),
        }
    }

    /// Enter on a topic in the pane.
    fn open_selected_topic(&mut self) {
        // The one selected may not be loaded yet: one opened from a link.
        let id = self
            .forum
            .as_ref()
            .and_then(|f| f.current().map(|t| t.id).or(f.selected));
        if let Some(id) = id {
            self.open_topic(id);
        }
    }

    /// Asks for the next page of the forum's topics, when one is wanted:
    /// the first, or more as the cursor nears the end.
    fn ask_topics(&mut self) {
        let request = self.topics_asked.wrapping_add(1);
        if let Some(forum) = self.forum.as_mut()
            && let Some(from) = forum.page_to_ask(request)
        {
            self.topics_asked = request;
            self.tg.forum_topics(forum.chat_id, request, from);
        }
    }

    /// Asks TDLib how one of the forum's topics is now, unless it was asked
    /// already.
    fn ask_topic(&mut self, topic_id: i32) {
        if let Some(forum) = self.forum.as_mut()
            && forum.ask(topic_id)
        {
            self.tg.forum_topic(forum.chat_id, topic_id);
        }
    }

    fn move_topic_cursor(&mut self, delta: isize) {
        if let Some(forum) = self.forum.as_mut() {
            forum.move_cursor(delta);
        }
        self.ask_topics();
    }

    /// Where `h` and Esc go from the messages: a forum topic's goes back to
    /// the topics.
    fn left_of_messages(&self) -> Focus {
        match (&self.open, &self.forum) {
            (Some(open), Some(_)) if open.topic.is_some() => Focus::Topics,
            _ => Focus::Chats,
        }
    }

    /// Popups about a message of the chat before are no use in another.
    fn close_chat_popups(&mut self) {
        // A lookup still on its way would open another chat over this one.
        self.finding = None;
        self.close_message_popups();
    }

    /// Closes every popup: those of [`App::popup_open`].
    fn close_popups(&mut self) {
        self.close_message_popups();
        self.confirm = None;
        self.notice = None;
        self.settings_menu = None;
        self.picker = None;
    }

    /// Closes the popups about the open chat and its messages, and the
    /// comments beside it.
    fn close_message_popups(&mut self) {
        self.close_pane_popups();
        self.close_comments();
    }

    /// Closes the popups about a pane's messages.
    fn close_pane_popups(&mut self) {
        self.menu = None;
        self.delete_menu = None;
        self.react_menu = None;
        self.vote_menu = None;
        self.button_menu = None;
        self.pin_menu = None;
        self.pinned_menu = None;
        self.scheduled_menu = None;
        self.media_menu = None;
        self.timer_menu = None;
        self.key_view = None;
        self.photo_view = None;
        self.video_view = None;
        self.chat_info = None;
        self.seen = None;
        self.text_select = None;
        self.who_reacted = None;
    }

    /// Leaves the chat open, or the forum shown, telling TDLib.
    fn leave_chat(&mut self) {
        self.leave_messages();
        let open = self.open.take().map(|o| o.chat_id);
        let forum = self.forum.take().map(|f| f.chat_id);
        if let Some(chat_id) = open.or(forum) {
            self.tg.close_chat(chat_id);
        }
    }

    /// `Q`: closes the open chat, leaving only the chat list on screen.
    fn close_open_chat(&mut self) {
        if self.open.is_none() && self.forum.is_none() {
            return;
        }
        self.close_chat_popups();
        self.leave_chat();
        self.focus = Focus::Chats;
    }

    /// Before the messages shown give way to others: you stop typing in
    /// them, and a voice message in them stops playing.
    fn leave_messages(&mut self) {
        self.keep_draft();
        self.set_typing(false);
        // A paste on its way was for these messages.
        self.pasting = false;
        // A voice message plays in its own chat, where it shows playing.
        self.player.stop();
        // So does a video message playing in its bubble.
        self.inline_video = None;
        // A recording is for these messages: talking on in another chat,
        // its `y` would send it where it wasn't meant to go.
        self.recording = None;
        // A web app on its way opens only where its button is.
        self.opening_web_app = None;
        // A link coming after the chat was left would replace what was copied since.
        self.linking = None;
        // Said once another chat is open, it would seem to be about that one.
        self.asking_read = None;
        if self.open.is_some() {
            self.images.clear();
        }
    }

    fn show_messages(&mut self, mut open: OpenChat) {
        let page = open.first_page();
        let draft = match open.topic {
            Some(topic) => self
                .forum
                .as_ref()
                .and_then(|f| f.get(topic))
                .and_then(|t| t.draft.as_ref()),
            None => self.chats.draft(open.chat_id),
        };
        if let Some(draft) = draft.cloned() {
            open.composer.insert_str(&draft.text);
            if let Some(id) = draft.reply_to {
                open.draft_reply = Some(id);
                self.tg.draft_reply(open.chat_id, open.topic, id);
            }
            open.draft = (draft.text, draft.reply_to);
        }
        self.open = Some(open);
        match page {
            Page::Latest => self.load_older_messages(Pane::Chat),
            page => self.load(Pane::Chat, page),
        }
        self.ask_pinned();
    }

    /// Asks for the open chat's pinned messages, again whenever one is
    /// pinned or unpinned.
    fn ask_pinned(&mut self) {
        // Nothing is pinned in a secret chat, and TDLib can't search one
        // that way.
        if let Some(open) = self
            .open
            .as_mut()
            .filter(|o| !self.chats.is_secret(o.chat_id))
        {
            open.pinned_asked += 1;
            self.tg
                .pinned_messages(open.chat_id, open.topic, open.pinned_asked);
        }
    }

    fn on_pinned(
        &mut self,
        place: (i64, Option<i32>),
        request: u32,
        messages: Option<Vec<Message>>,
    ) {
        // Only the last answer for the chat open: an older one may miss a
        // message pinned since.
        let Some(open) = self
            .open
            .as_mut()
            .filter(|o| o.place() == place && o.pinned_asked == request)
        else {
            return;
        };
        // On an error, TDLib's message is already in the status bar.
        let Some(messages) = messages else {
            return;
        };
        open.pinned = messages
            .into_iter()
            .map(|m| {
                let id = m.id;
                Pinned::new(id, &m.into())
            })
            .collect();
        if open.pinned.is_empty() {
            self.pinned_menu = None;
        }
    }

    /// What kind of chat `chat_id` is, for what `P` and `gs` offer in it.
    fn place_of(&self, chat_id: i64) -> Place {
        match self.chats.get(chat_id) {
            _ if self.chats.is_saved(chat_id) => Place::Saved,
            Some(c) if c.is_private => Place::Private,
            Some(c) if c.is_channel => Place::Channel,
            _ => Place::Group,
        }
    }

    /// `P`: pins the message under the cursor, asking how, or unpins it.
    /// The popup opens at once and fills in when TDLib says it can be.
    fn toggle_pin_message(&mut self) {
        let Some(open) = &self.open else {
            return;
        };
        let Some((&id, msg)) = open
            .cursor_id()
            .and_then(|id| open.messages.get_key_value(&id))
        else {
            return;
        };
        match msg.state {
            SendState::Pending => self.status = Some(lang::t("Wait until it's sent").into()),
            SendState::Failed { .. } => {
                self.status = Some(lang::t("This message wasn't sent").into())
            }
            SendState::Sent if msg.pinned => self.tg.unpin_message(open.chat_id, id),
            SendState::Sent => {
                let place = self.place_of(open.chat_id);
                let with = self
                    .chats
                    .title(open.chat_id)
                    .unwrap_or(lang::t("them"))
                    .to_string();
                self.pin_menu = Some(PinMenu::new(id, msg.snippet(), place, with));
                self.tg.check_pinnable(open.chat_id, id);
            }
        }
    }

    fn on_pinnable(&mut self, chat_id: i64, message_id: i64, pinnable: Option<bool>) {
        // Drop answers for a popup that closed, or a chat that changed.
        if self.open.as_ref().is_none_or(|o| o.chat_id != chat_id) {
            return;
        }
        let Some(menu) = self
            .pin_menu
            .as_mut()
            .filter(|m| m.message_id == message_id)
        else {
            return;
        };
        match pinnable {
            // On an error, TDLib's message is already in the status bar.
            None => self.pin_menu = None,
            Some(false) => {
                self.pin_menu = None;
                self.status = Some(lang::t("You can't pin messages here").into());
            }
            // A second answer (P pressed again) keeps the cursor.
            Some(true) if menu.choices.is_empty() => menu.allow(),
            Some(true) => {}
        }
    }

    /// The pin popup takes all keys while it's up.
    fn on_pin_key(&mut self, key: KeyEvent) {
        let Some(menu) = self.pin_menu.as_mut() else {
            return;
        };
        let last = menu.choices.len().saturating_sub(1);
        let pick = match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                menu.selected = (menu.selected + 1).min(last);
                None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                menu.selected = menu.selected.saturating_sub(1);
                None
            }
            KeyCode::Enter | KeyCode::Char('l') => Some(menu.selected),
            KeyCode::Char(c @ '1'..='9') => Some(c as usize - '1' as usize),
            KeyCode::Esc | KeyCode::Char('q' | 'h') => {
                self.pin_menu = None;
                return;
            }
            _ => None,
        };
        // Nothing to pick while TDLib hasn't answered.
        let Some(choice) = pick.and_then(|i| menu.choices.get(i).copied()) else {
            return;
        };
        let message_id = menu.message_id;
        self.pin_menu = None;
        if let Some(open) = &self.open {
            let (quietly, only_for_self) = choice.flags();
            self.tg
                .pin_message(open.chat_id, message_id, quietly, only_for_self);
        }
    }

    /// `gp`: the chat's pinned messages, newest first, to go to one.
    fn open_pinned_menu(&mut self) {
        let Some(open) = &self.open else {
            return;
        };
        self.pinned_menu = PinnedMenu::new(&open.pinned);
        if self.pinned_menu.is_none() {
            self.status = Some(lang::t("No pinned messages in this chat").into());
        }
    }

    /// A `/` search with `has:` opens the media browser: every
    /// match of the search in the open chat, in one list. Pages are asked
    /// for until Telegram says there are no more (or MEDIA_ROWS_MAX).
    fn open_media_menu(&mut self, query: String, ask: search::Query) {
        let Some(open) = self.open.as_ref() else {
            return;
        };
        let mut menu = MediaMenu::new(query, ask);
        menu.loading = true;
        let secret = self.chats.is_secret(open.chat_id);
        self.tg.search_messages(
            open.chat_id,
            open.topic,
            secret,
            menu.query.clone(),
            menu.ask.clone(),
            0,
            String::new(),
            SEARCH_PAGE,
        );
        self.media_menu = Some(menu);
    }

    /// The media browser takes all keys while it's up: Enter goes to the
    /// message under the cursor, where its file opens as any message's.
    /// The grid of previews a photo or video search shows moves by its
    /// rows and pages; its `-` and `=` change the columns.
    fn on_media_key(&mut self, key: KeyEvent, ctrl: bool) {
        let grid =
            self.media_menu.as_ref().is_some_and(|m| m.wants_grid()) && self.images.draws_photos();
        let Some(menu) = self.media_menu.as_mut() else {
            return;
        };
        // Enter goes to the message; `l` does too in the list, where it
        // has no cell to the right to move to.
        if matches!(key.code, KeyCode::Enter) || (matches!(key.code, KeyCode::Char('l')) && !grid) {
            let id = menu.current().map(|r| r.id);
            self.media_menu = None;
            if let Some(id) = id {
                // Ctrl-o comes back.
                if let Some(here) = self.here() {
                    self.jumps.leave(here);
                }
                self.jump_to_message(Pane::Chat, id);
            }
            return;
        }
        match key.code {
            KeyCode::Char('j') | KeyCode::Down if grid => menu.move_by_grid(menu.grid_columns, 1),
            KeyCode::Char('k') | KeyCode::Up if grid => menu.move_by_grid(menu.grid_columns, -1),
            KeyCode::Char('h') | KeyCode::Left if grid => menu.move_by(-1),
            KeyCode::Char('l') | KeyCode::Right if grid => menu.move_by(1),
            KeyCode::Char('d') if ctrl && grid => menu.move_by_grid(menu.grid_page, 1),
            KeyCode::Char('u') if ctrl && grid => menu.move_by_grid(menu.grid_page, -1),
            KeyCode::PageDown if grid => menu.move_by_grid(menu.grid_page, 1),
            KeyCode::PageUp if grid => menu.move_by_grid(menu.grid_page, -1),
            KeyCode::Char('-') if grid => {
                self.media_columns = self
                    .media_columns
                    .saturating_sub(1)
                    .max(search::GRID_MIN_COLUMNS)
            }
            KeyCode::Char('=') if grid => {
                self.media_columns = (self.media_columns + 1).min(search::GRID_MAX_COLUMNS)
            }
            KeyCode::Char('j') | KeyCode::Down => menu.move_by(1),
            KeyCode::Char('k') | KeyCode::Up => menu.move_by(-1),
            KeyCode::Char('d') if ctrl => menu.move_by(20),
            KeyCode::Char('u') if ctrl => menu.move_by(-20),
            KeyCode::Char('g') => menu.jump(false),
            KeyCode::Char('G') => menu.jump(true),
            KeyCode::Esc | KeyCode::Char('q') => self.media_menu = None,
            KeyCode::Char('h') if !grid => self.media_menu = None,
            // As `O` on its message: downloaded first if need be, then
            // shown in the file manager.
            KeyCode::Char('O') => {
                let file_id = menu.current().and_then(|r| r.file_id);
                match file_id {
                    Some(id) if self.revealing.insert(id) => {
                        self.tg.download(id);
                        self.status =
                            Some(lang::t("Downloading to show in the file manager…").into());
                    }
                    Some(_) => {}
                    None => self.status = Some(lang::t("No file in this message").into()),
                }
            }
            _ => {}
        }
    }

    /// The pinned messages popup takes all keys while it's up: Enter goes to
    /// the one under the cursor, and `P` unpins it.
    fn on_pinned_key(&mut self, key: KeyEvent) {
        let (Some(open), Some(menu)) = (&self.open, self.pinned_menu.as_mut()) else {
            self.pinned_menu = None;
            return;
        };
        let current = menu.current(&open.pinned).map(|p| p.id);
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => menu.move_by(&open.pinned, 1),
            KeyCode::Char('k') | KeyCode::Up => menu.move_by(&open.pinned, -1),
            KeyCode::Char('g') => menu.move_by(&open.pinned, isize::MIN),
            KeyCode::Char('G') => menu.move_by(&open.pinned, isize::MAX),
            KeyCode::Enter | KeyCode::Char('l') => {
                self.pinned_menu = None;
                if let Some(id) = current {
                    // Ctrl-o comes back.
                    if let Some(here) = self.here() {
                        self.jumps.leave(here);
                    }
                    self.jump_to_message(Pane::Chat, id);
                }
            }
            // The list follows once TDLib says it's unpinned.
            KeyCode::Char('P') => {
                if let Some(id) = current {
                    self.tg.unpin_message(open.chat_id, id);
                }
            }
            KeyCode::Esc | KeyCode::Char('q' | 'h') => self.pinned_menu = None,
            _ => {}
        }
    }

    /// `:scheduled`: the messages waiting to be sent in the open chat, or in
    /// all of a forum, to cancel one or send it now.
    fn open_scheduled_menu(&mut self) {
        if self.refused_in_comments(Command::Scheduled) {
            return;
        }
        let open = self.open.as_ref().map(|o| o.chat_id);
        let Some(chat_id) = open.or(self.forum.as_ref().map(|f| f.chat_id)) else {
            self.status = Some(lang::t("Open a chat to see its scheduled messages").into());
            return;
        };
        if self.chats.is_secret(chat_id) {
            self.status = Some(lang::t("Messages can't be scheduled in secret chats").into());
            return;
        }
        if self.chats.read_only(chat_id) {
            self.status = Some(lang::t("Only the channel's admins post in it").into());
            return;
        }
        self.scheduled_menu = Some(schedule::ScheduledMenu::new(chat_id));
        self.ask_scheduled();
    }

    /// Asks for the list `:scheduled` shows, again whenever it may have
    /// changed: only the answer to the latest question counts.
    fn ask_scheduled(&mut self) {
        let Some(menu) = self.scheduled_menu.as_mut() else {
            return;
        };
        self.scheduled_asked = self.scheduled_asked.wrapping_add(1);
        menu.asked(self.scheduled_asked);
        self.tg.scheduled_messages(menu.chat_id, menu.request);
    }

    /// A message of chat `chat_id` was scheduled, or one scheduled got its
    /// real id or was refused: the list up for that chat is asked for again.
    fn scheduled_changed(&mut self, chat_id: i64) {
        if self
            .scheduled_menu
            .as_ref()
            .is_some_and(|m| m.chat_id == chat_id)
        {
            self.ask_scheduled();
        }
    }

    /// Messages `ids` of chat `chat_id` changed or went: if the list shows
    /// one, it's asked for again, and until it comes nothing is done with
    /// that one, whose row may not say what `y` would act on.
    fn scheduled_touched(&mut self, chat_id: i64, ids: &[i64]) {
        let menu = self.scheduled_menu.as_mut();
        let Some(menu) = menu.filter(|m| m.chat_id == chat_id) else {
            return;
        };
        if menu.touch(ids) {
            self.ask_scheduled();
            self.check_scheduled_confirm();
        }
    }

    /// TDLib answered `y` to send scheduled message `message_id` now, or
    /// couldn't: it and those going with it take keys again, once the list
    /// says what's left.
    fn on_scheduled_sent(&mut self, chat_id: i64, message_id: i64) {
        let sent =
            |(chat, row): &(i64, schedule::Scheduled)| (*chat, row.id) == (chat_id, message_id);
        let Some(i) = self.sending_scheduled.iter().position(sent) else {
            return;
        };
        let (_, row) = self.sending_scheduled.remove(i);
        if self.sending_scheduled.is_empty() && self.status.as_deref() == Some(lang::t("Sending…"))
        {
            self.status = None;
        }
        let menu = self.scheduled_menu.as_mut();
        if let Some(menu) = menu.filter(|m| m.chat_id == chat_id) {
            menu.touch(&menu.ids_going(&row));
            // Even with none listed yet: that answer may be from before.
            self.ask_scheduled();
        }
    }

    /// Closes a `Confirm` about a scheduled message that no longer holds
    /// ([`Confirmed::still_scheduled`]), saying why.
    fn check_scheduled_confirm(&mut self) {
        let menu = self.scheduled_menu.as_ref();
        let stale = |c: &mut Confirm| !c.action.still_scheduled(menu);
        let Some(mut confirm) = self.confirm.take_if(stale) else {
            return;
        };
        let asked = confirm.action.scheduled();
        let same = asked.is_some_and(|(chat, row)| menu.is_some_and(|m| m.still_lists(chat, row)));
        self.status = Some(match same {
            true => lang::t("More would go out with it now: press Enter again").into(),
            false => {
                lang::t("That scheduled message was sent, cancelled or changed meanwhile").into()
            }
        });
    }

    /// TDLib's answer to `:scheduled`, kept only if it's the latest asked
    /// for the popup still up.
    fn on_scheduled(&mut self, chat_id: i64, request: u32, messages: Result<Vec<Message>, String>) {
        let Some(menu) =
            (self.scheduled_menu.as_mut()).filter(|m| (m.chat_id, m.request) == (chat_id, request))
        else {
            return;
        };
        let messages = match messages {
            Ok(messages) => messages,
            Err(why) => {
                if !menu.refused() {
                    self.scheduled_menu = None;
                }
                self.confirm.take_if(|c| c.action.scheduled().is_some());
                self.status = Some(lang::f(
                    "Couldn't list the scheduled messages: {why}",
                    &[("why", &why)],
                ));
                return;
            }
        };
        // A forum's all together: TDLib drops the topic of scheduled messages.
        let rows = messages
            .into_iter()
            .filter_map(schedule::Scheduled::of)
            .collect();
        if menu.set(rows) {
            self.ask_scheduled();
        } else if self.status.as_deref().is_some_and(|s| {
            s == lang::t("The list is loading again: press y in a moment")
                || s == lang::t("The list is loading again: try in a moment")
        }) {
            self.status = None;
        }
        self.check_scheduled_confirm();
    }

    /// The `:scheduled` popup takes all keys while it's up: `d` cancels the
    /// message under the cursor and Enter sends it now, each asking first.
    fn on_scheduled_key(&mut self, key: KeyEvent, ctrl: bool) {
        let Some(menu) = self.scheduled_menu.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => menu.move_by(1),
            KeyCode::Char('k') | KeyCode::Up => menu.move_by(-1),
            KeyCode::Char('g') => menu.move_by(isize::MIN),
            KeyCode::Char('G') => menu.move_by(isize::MAX),
            KeyCode::Char('d') if ctrl => menu.move_by(HALF_PAGE),
            KeyCode::Char('u') if ctrl => menu.move_by(-HALF_PAGE),
            KeyCode::Enter | KeyCode::Char('d') => {
                let Some(row) = menu.current().cloned() else {
                    return;
                };
                let chat_id = menu.chat_id;
                let going = |(chat, sent): &(i64, schedule::Scheduled)| {
                    *chat == chat_id && menu.ids_going(sent).contains(&row.id)
                };
                if self.sending_scheduled.iter().any(going) {
                    self.status = Some(lang::t("Sending…").into());
                    return;
                }
                if !menu.still_lists(chat_id, &row) {
                    // The last one asked for may have been refused.
                    if !menu.waiting {
                        self.ask_scheduled();
                    }
                    self.status =
                        Some(lang::t("The list is loading again: try in a moment").into());
                    return;
                }
                let when = match row.state {
                    SendState::Failed { .. } => lang::t("This message wasn't sent").into(),
                    _ => lang::f(
                        "Scheduled: {when}",
                        &[("when", &row.when(&chrono::Local::now()))],
                    ),
                };
                let mut lines = vec![row.snippet.clone(), when];
                let (title, action) = if key.code == KeyCode::Enter {
                    // TDLib sends now only what Telegram has.
                    let why = match row.state {
                        SendState::Sent => None,
                        SendState::Pending => Some(lang::t("It's still on its way to Telegram")),
                        SendState::Failed { .. } => Some(lang::t("This message wasn't sent")),
                    };
                    if let Some(why) = why {
                        self.status = Some(why.into());
                        return;
                    }
                    lines.push(lang::t("It goes out now instead.").into());
                    if row.repeats {
                        let next = lang::t("It repeats: Telegram then schedules the next one.");
                        lines.push(next.into());
                    }
                    let along = menu.goes_along(&row);
                    lines.extend(along.iter().map(|l| l.to_string()));
                    (
                        lang::t("Send this scheduled message now?"),
                        Confirmed::SendScheduled {
                            chat_id,
                            row,
                            along,
                        },
                    )
                } else {
                    lines.push(lang::t("It's deleted without being sent.").into());
                    if row.repeats {
                        lines.push(lang::t("It repeats: every later one is cancelled too.").into());
                    }
                    (
                        lang::t("Cancel this scheduled message?"),
                        Confirmed::CancelScheduled { chat_id, row },
                    )
                };
                if self.chats.is_forum(chat_id) {
                    lines.push(lang::t("It may be for any topic of this forum.").into());
                }
                self.confirm = Some(Confirm::new(title, lines, action));
            }
            KeyCode::Esc | KeyCode::Char('q') => self.scheduled_menu = None,
            _ => {}
        }
    }

    /// Enter on a message: shows its spoilers first, as a tap does in
    /// Telegram; pauses or plays on the voice message playing; votes in a
    /// poll; lists a bot's buttons; else opens its file or link (playing a
    /// voice message) right away, or shows a menu when there's more than one.
    fn open_selected_message(&mut self) {
        if self.resend_selected() {
            return;
        }
        let (in_comments, here) = (self.in_comments(), self.focused_pane());
        let Some(open) = pane_of(&mut self.open, &mut self.comments, here) else {
            return;
        };
        let chat_id = open.chat_id;
        // Shown only while open, in a chat (groups have none): once it can be
        // seen its timer starts and the sender's told; not yours, nor one sending.
        if let Some(id) = open.cursor_id().filter(|_| !in_comments)
            && open.uncover(id)
        {
            let photo = open
                .messages
                .get(&id)
                .filter(|m| !m.outgoing && m.state == SendState::Sent)
                .and_then(|m| m.preview.as_ref())
                .map(|p| p.file_id);
            if let Some(file_id) = photo {
                open.opening = Some((id, file_id));
                self.tg.download(file_id);
            }
            return;
        }
        if let Some(id) = open.cursor_id()
            && open.reveal_spoilers(id)
        {
            return;
        }
        if let Some(id) = open.cursor_id()
            && self.player.is_on(open.chat_id, id)
        {
            self.player.toggle();
            return;
        }
        if let Some((&id, msg)) = open
            .cursor_id()
            .and_then(|id| open.messages.get_key_value(&id))
            && let Some(poll) = &msg.poll
        {
            match (msg.state, poll.cant_vote()) {
                (SendState::Sent, None) => self.vote_menu = Some(VoteMenu::new(chat_id, id, poll)),
                (SendState::Sent, Some(why)) => self.status = Some(why.into()),
                _ => self.status = Some(lang::t("Wait until it's sent").into()),
            }
            return;
        }
        if let Some((&id, msg)) = open
            .cursor_id()
            .and_then(|id| open.messages.get_key_value(&id))
            && let Some(keyboard) = &msg.keyboard
        {
            match msg.state {
                SendState::Sent => {
                    // In an album, the caption and its links are on the
                    // photo sent with it, which may not be this one.
                    let Some((_, captioned)) = open.caption_holder() else {
                        return;
                    };
                    let mut menu = ButtonMenu::new(
                        chat_id,
                        id,
                        msg.snippet(),
                        keyboard,
                        openable_file(msg),
                        &captioned.links,
                    );
                    // Signed in as you, only from a chat, whose bot the
                    // `Confirm` names.
                    let refused = match in_comments {
                        true => Err(lang::t("Web apps open from a chat, not its comments").into()),
                        false => self.web_app_bot(id),
                    };
                    if let Err(why) = refused {
                        menu.refuse_web_apps(&why);
                    }
                    self.button_menu = Some(menu);
                }
                _ => self.status = Some(lang::t("Wait until it's sent").into()),
            }
            return;
        }
        let Some((&id, msg)) = open
            .cursor_id()
            .and_then(|id| open.messages.get_key_value(&id))
        else {
            return;
        };
        let file = openable_file(msg).map(|file| file_target(chat_id, id, msg, file.clone()));
        let mut targets: Vec<Target> = file.into_iter().collect();
        // In an album, the caption and its links are on the photo sent with
        // it, which may not be the one under the cursor.
        let Some((_, captioned)) = open.caption_holder() else {
            return;
        };
        targets.extend(captioned.links.iter().cloned().map(Target::Link));
        match targets.len() {
            0 if opens_once(msg) => {
                self.status = Some(format!(
                    "{}: {}",
                    lang::t("tuigram can't show this only while it's open"),
                    crate::messages::on_phone()
                ));
            }
            0 => self.status = Some(lang::t("Nothing to open in this message").into()),
            1 => self.open_target(targets.remove(0)),
            _ => {
                self.menu = Some(PickMenu {
                    action: MenuAction::Open,
                    targets,
                    selected: 0,
                })
            }
        }
    }

    /// The comments have the keys, in Normal or Insert mode.
    fn in_comments(&self) -> bool {
        self.focus.in_comments() && self.comments.is_some()
    }

    /// The keys are in a pane of messages, or its composer: the chat's or
    /// the comments'.
    fn in_pane(&self) -> bool {
        matches!(
            self.focus,
            Focus::Messages | Focus::Input | Focus::Comments | Focus::CommentInput
        )
    }

    /// The messages shown in `pane`, with what's written under them.
    fn pane(&self, pane: Pane) -> Option<&OpenChat> {
        match pane {
            Pane::Chat => self.open.as_ref(),
            Pane::Comments => self.comments.as_ref().and_then(|c| c.pane()),
        }
    }

    fn pane_mut(&mut self, pane: Pane) -> Option<&mut OpenChat> {
        pane_of(&mut self.open, &mut self.comments, pane)
    }

    /// The pane the keys are in, or last were: the comments while they have
    /// them, else the chat's. Only its composer shows.
    pub fn focused_pane(&self) -> Pane {
        match self.in_comments() {
            true => Pane::Comments,
            false => Pane::Chat,
        }
    }

    pub fn focused(&self) -> Option<&OpenChat> {
        self.pane(self.focused_pane())
    }

    /// The pane showing chat `chat_id`, for what's about one of its
    /// messages: a popup, a file, an answer from TDLib.
    fn pane_showing(&self, chat_id: i64) -> Option<Pane> {
        [Pane::Chat, Pane::Comments]
            .into_iter()
            .find(|&pane| self.pane(pane).is_some_and(|o| o.chat_id == chat_id))
    }

    pub fn showing(&self, chat_id: i64) -> Option<&OpenChat> {
        self.pane(self.pane_showing(chat_id)?)
    }

    fn focused_mut(&mut self) -> Option<&mut OpenChat> {
        self.pane_mut(self.focused_pane())
    }

    /// Normal mode in the pane with the keys.
    fn reading(&self) -> Focus {
        self.focused_pane().reading()
    }

    /// Insert mode in the pane with the keys.
    fn writing(&self) -> Focus {
        self.focused_pane().writing()
    }

    /// Enter on a message Telegram didn't take sends it again, with the
    /// rest of its album. Returns whether the cursor was on one.
    fn resend_selected(&mut self) -> bool {
        let Some(open) = self.focused() else {
            return false;
        };
        let Some((id, msg)) = open
            .cursor_id()
            .and_then(|id| open.messages.get_key_value(&id))
        else {
            return false;
        };
        let SendState::Failed { can_retry } = msg.state else {
            return false;
        };
        let (chat_id, ids) = (open.chat_id, open.retry_ids(*id));
        if !can_retry {
            let said = lang::t("Telegram won't take this message again: `d` deletes it");
            self.status = Some(said.into());
        } else if let Some(why) = self.cant_send(chat_id) {
            self.status = Some(why);
        } else {
            self.tg.resend(chat_id, ids);
        }
        true
    }

    /// `r`: answer the message under the cursor. Goes straight to Insert mode,
    /// keeping whatever was already typed.
    fn reply_to_selected(&mut self) {
        // Its draft and reply come back, and the new reply replaces that one.
        self.end_edit();
        let writing = self.writing();
        let Some(open) = self.focused_mut() else {
            return;
        };
        let Some((&id, msg)) = open
            .cursor_id()
            .and_then(|id| open.messages.get_key_value(&id))
        else {
            return;
        };
        if matches!(msg.state, SendState::Failed { .. }) {
            self.status = Some(lang::t("Can't reply to a message that wasn't sent").into());
            return;
        }
        open.reply = Some(Replied::new(id, msg));
        // The draft's reply, still being fetched, can't come back over it.
        open.draft_reply = None;
        self.focus = writing;
    }

    /// `e`: edits the message under the cursor in the composer, once TDLib
    /// says it can be.
    fn edit_selected(&mut self) {
        let Some(open) = self.focused() else {
            return;
        };
        let Some(id) = open.edit_target() else {
            return;
        };
        match open.cant_edit(id) {
            Some(why) => self.status = Some(why.into()),
            None => self.tg.check_editable(open.chat_id, id),
        }
    }

    fn on_editable(
        &mut self,
        chat_id: i64,
        message_id: i64,
        editable: Option<bool>,
        text: Option<EditText>,
    ) {
        // Only while the cursor is still on it, so a late answer can't take
        // over a composer.
        let Some(pane) = self.pane_showing(chat_id) else {
            return;
        };
        let Some(open) = (self.pane(pane)).filter(|o| o.edit_target() == Some(message_id)) else {
            return;
        };
        let Some(msg) = open.messages.get(&message_id) else {
            return;
        };
        // Nor once the keys went to another pane, or under a popup or a
        // prompt: the composer would take the keys, or lose a `Confirm`.
        if !self.in_pane() || self.focused_pane() != pane {
            self.status =
                Some(lang::t("The edit came after you left the messages: e edits again").into());
            return;
        }
        if self.over_comments() {
            self.status =
                Some(lang::t("The edit came while something else was open: e edits again").into());
            return;
        }
        // Without it as Markdown, it's edited as plain text, which loses
        // any formatting.
        let (text, loses) = match text {
            Some(text) => (text.markdown, text.loses),
            None => (msg.source_text.clone(), msg.formatted),
        };
        // On an error, TDLib's message is already in the status bar.
        match editable {
            None => {}
            Some(false) => self.status = Some(lang::t("You can't edit this message").into()),
            Some(true) if loses => {
                self.confirm = Some(Confirm::new(
                    lang::t("Edit and lose some formatting?"),
                    vec![
                        lang::t("Some of its formatting can't be written in Markdown").into(),
                        lang::t("(underline, custom emoji…), so an edit would lose it.").into(),
                    ],
                    Confirmed::Edit {
                        chat_id,
                        id: message_id,
                        text,
                    },
                ));
            }
            Some(true) => self.start_edit(message_id, text),
        }
    }

    /// Puts the message's text, as Markdown, in the composer, keeping what
    /// was there to give back when the edit is done.
    fn start_edit(&mut self, id: i64, text: String) {
        self.end_edit();
        self.set_typing(false);
        let writing = self.writing();
        let Some(open) = self.focused_mut() else {
            return;
        };
        let Some(msg) = open.messages.get(&id) else {
            return;
        };
        open.editing = Some(Editing {
            id,
            snippet: msg.snippet(),
            original: text.clone(),
            editable: msg.editable,
            draft: open.composer.lines().join("\n"),
            reply: open.reply.take(),
            attachments: std::mem::take(&mut open.attachments),
        });
        open.dropped = None;
        open.composer = new_composer();
        open.composer.insert_str(text);
        self.focus = writing;
    }

    /// Ends an edit in the pane with the keys, saved or not: the draft and
    /// reply from before come back.
    fn end_edit(&mut self) {
        let Some(open) = self.focused_mut() else {
            return;
        };
        let Some(editing) = open.editing.take() else {
            return;
        };
        open.composer = new_composer();
        open.composer.insert_str(editing.draft);
        open.reply = editing.reply;
        open.attachments = editing.attachments;
    }

    /// Enter while editing: sends the new text, unless nothing changed.
    fn save_edit(&mut self) {
        let Some(open) = self.focused() else {
            return;
        };
        let Some(editing) = &open.editing else {
            return;
        };
        let text = open.composer.lines().join("\n");
        let text = text.trim();
        if text.is_empty() && editing.editable == Editable::Text {
            self.status = Some(lang::t("A message can't be empty (d deletes it)").into());
            return;
        }
        if text != editing.original.trim() {
            let (chat_id, id, text) = (open.chat_id, editing.id, text.to_string());
            match editing.editable {
                Editable::Text => self.tg.edit_text(chat_id, id, text),
                Editable::Caption { above } => self.tg.edit_caption(chat_id, id, text, above),
                Editable::No => {}
            }
        }
        self.end_edit();
        if self.settings.normal_after_send {
            self.focus = self.reading();
        }
    }

    /// `d`: asks how to delete the message under the cursor. The popup opens
    /// at once and fills in when TDLib says what's allowed.
    fn open_delete_menu(&mut self) {
        let Some(open) = self.focused() else {
            return;
        };
        let Some((&message_id, msg)) = open
            .cursor_id()
            .and_then(|id| open.messages.get_key_value(&id))
        else {
            return;
        };
        let (chat_id, snippet) = (open.chat_id, msg.snippet());
        self.delete_menu = Some(DeleteMenu {
            chat_id,
            message_id,
            snippet,
            choices: Vec::new(),
            selected: 0,
        });
        self.tg.check_deletable(chat_id, message_id);
    }

    fn on_deletable(&mut self, chat_id: i64, message_id: i64, deletable: Option<Deletable>) {
        // Drop answers for a popup that closed, or another message's.
        let Some(menu) = self
            .delete_menu
            .as_mut()
            .filter(|m| (m.chat_id, m.message_id) == (chat_id, message_id))
        else {
            return;
        };
        // On an error, TDLib's message is already in the status bar.
        let Some(deletable) = deletable else {
            self.delete_menu = None;
            return;
        };
        menu.set_allowed(deletable);
        if menu.choices.is_empty() {
            self.delete_menu = None;
            self.status = Some(lang::t("You can't delete this message").into());
        }
    }

    /// The delete popup takes all keys while it's up.
    fn on_delete_key(&mut self, key: KeyEvent) {
        let Some(menu) = self.delete_menu.as_mut() else {
            return;
        };
        let last = menu.choices.len().saturating_sub(1);
        let pick = match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                menu.selected = (menu.selected + 1).min(last);
                None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                menu.selected = menu.selected.saturating_sub(1);
                None
            }
            KeyCode::Enter | KeyCode::Char('l') => Some(menu.selected),
            KeyCode::Char(c @ '1'..='9') => Some(c as usize - '1' as usize),
            KeyCode::Esc | KeyCode::Char('q' | 'h') => {
                self.delete_menu = None;
                return;
            }
            _ => None,
        };
        // Nothing to pick while TDLib hasn't answered.
        let Some(choice) = pick.and_then(|i| menu.choices.get(i).copied()) else {
            return;
        };
        let (chat_id, message_id) = (menu.chat_id, menu.message_id);
        self.delete_menu = None;
        let revoke = choice == DeleteChoice::Everyone;
        self.tg.delete_message(chat_id, message_id, revoke);
    }

    /// `R`: the emoji to react to the message under the cursor with. The
    /// popup opens at once and fills in when TDLib says which the chat allows.
    fn open_react_menu(&mut self) {
        let Some(open) = self.focused() else {
            return;
        };
        let Some((&message_id, msg)) = open
            .react_target()
            .and_then(|id| open.messages.get_key_value(&id))
        else {
            return;
        };
        match msg.state {
            SendState::Pending => self.status = Some(lang::t("Wait until it's sent").into()),
            SendState::Failed { .. } => {
                self.status = Some(lang::t("This message wasn't sent").into())
            }
            SendState::Sent => {
                let (chat_id, snippet) = (open.chat_id, msg.snippet());
                self.react_menu = Some(ReactMenu::new(chat_id, message_id, snippet));
                self.tg.available_reactions(chat_id, message_id);
            }
        }
    }

    fn on_available_reactions(
        &mut self,
        chat_id: i64,
        message_id: i64,
        available: Option<reactions::Available>,
    ) {
        // Drop answers for a popup that closed, or another message's.
        if (self.react_menu.as_ref())
            .is_none_or(|m| (m.chat_id, m.message_id) != (chat_id, message_id))
        {
            return;
        }
        // On an error, TDLib's message is already in the status bar.
        let Some(available) = available else {
            self.react_menu = None;
            return;
        };
        if available.emoji.is_empty() {
            self.react_menu = None;
            let reason = available
                .reason
                .unwrap_or(lang::t("Reactions are off in this chat"));
            self.status = Some(reason.into());
            return;
        }
        let yours: Vec<String> = self
            .showing(chat_id)
            .into_iter()
            .flat_map(|o| o.your_emoji(message_id))
            .map(|(_, emoji)| emoji)
            .collect();
        if let Some(menu) = self.react_menu.as_mut() {
            menu.set_choices(available.emoji, &yours);
        }
    }

    /// The reaction popup takes all keys while it's up. In the grid, `h/j/k/l`
    /// move; after `/`, keys type the search and the arrows move, Ctrl-c or
    /// Esc ends it, and other letters with Ctrl than Ctrl-n/p and Ctrl-u/w
    /// do nothing.
    fn on_react_key(&mut self, key: KeyEvent, ctrl: bool) {
        let Some(menu) = self.react_menu.as_mut() else {
            return;
        };
        let row = reactions::COLUMNS as isize;
        let searching = menu.query.is_some();
        let cancel = key.code == KeyCode::Esc || (ctrl && key.code == KeyCode::Char('c'));
        match key.code {
            KeyCode::Enter => self.react_with_selected(),
            KeyCode::Left => menu.move_by(-1),
            KeyCode::Right | KeyCode::Tab => menu.move_by(1),
            KeyCode::BackTab => menu.move_by(-1),
            KeyCode::Up => menu.move_by(-row),
            KeyCode::Down => menu.move_by(row),
            KeyCode::Char('n') if ctrl => menu.move_by(1),
            KeyCode::Char('p') if ctrl => menu.move_by(-1),
            // Esc or Ctrl-c, or Backspace on an empty search, leaves the
            // search first.
            _ if searching && cancel => menu.leave_search(),
            KeyCode::Backspace if menu.query.as_ref().is_some_and(|q| q.is_empty()) => {
                menu.leave_search();
            }
            KeyCode::Backspace if searching => menu.edit_query(|q| {
                q.pop();
            }),
            KeyCode::Char('u' | 'w') if ctrl && searching => menu.edit_query(String::clear),
            // The popup's own keys are letters, which are typed here.
            KeyCode::Char(c) if searching => {
                if !ctrl {
                    menu.edit_query(|q| q.push(c));
                }
            }
            KeyCode::Char('h') => menu.move_by(-1),
            KeyCode::Char('l') => menu.move_by(1),
            KeyCode::Char('k') => menu.move_by(-row),
            KeyCode::Char('j') => menu.move_by(row),
            KeyCode::Char('/') => menu.edit_query(|_| {}),
            KeyCode::Char('X') => {
                self.react_menu = None;
                self.remove_reactions();
            }
            KeyCode::Esc | KeyCode::Char('q' | 'R') => self.react_menu = None,
            _ => {}
        }
    }

    /// Enter in the reaction popup: adds the emoji under the cursor, or takes
    /// it back if it's already yours, and closes the popup.
    fn react_with_selected(&mut self) {
        // Nothing to pick while TDLib hasn't answered or nothing matches.
        let Some((chat_id, message_id, emoji)) = self
            .react_menu
            .as_ref()
            .and_then(|m| Some((m.chat_id, m.message_id, m.current()?.to_string())))
        else {
            return;
        };
        self.react_menu = None;
        let Some(open) = self.showing(chat_id) else {
            return;
        };
        // Yours already, on this photo or another of its album: taken back
        // from where it is, rather than added a second time here.
        let yours = open
            .your_emoji(message_id)
            .into_iter()
            .find(|(_, e)| *e == emoji);
        let kind = ReactionKind::Emoji(emoji);
        match yours {
            Some((on, _)) => self.tg.react(open.chat_id, on, &kind, false),
            None => self.tg.react(open.chat_id, message_id, &kind, true),
        }
    }

    /// The vote popup takes all keys while it's up.
    fn on_vote_key(&mut self, key: KeyEvent) {
        let Some(menu) = self.vote_menu.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => menu.move_by(1),
            KeyCode::Char('k') | KeyCode::Up => menu.move_by(-1),
            KeyCode::Char(' ') => menu.tick(),
            KeyCode::Char(c @ '1'..='9') => {
                let index = c as usize - '1' as usize;
                if index < menu.answers.len() {
                    menu.selected = index;
                    if menu.several {
                        menu.tick();
                    } else {
                        self.cast_vote();
                    }
                }
            }
            KeyCode::Enter | KeyCode::Char('l') => self.cast_vote(),
            KeyCode::Esc | KeyCode::Char('q' | 'h') => self.vote_menu = None,
            _ => {}
        }
    }

    /// Enter in the vote popup: votes, or takes your vote back. TDLib then
    /// sends the poll's new counts.
    fn cast_vote(&mut self) {
        let Some(menu) = self.vote_menu.take() else {
            return;
        };
        let answers = match menu.vote() {
            Vote::For(answers) => answers,
            Vote::Retract => Vec::new(),
        };
        self.tg.vote(menu.chat_id, menu.message_id, answers);
    }

    /// The button popup takes all keys while it's up: `h/j/k/l` move as the
    /// buttons are laid out, Tab goes through them in order.
    fn on_button_key(&mut self, key: KeyEvent) {
        let Some(menu) = self.button_menu.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => menu.move_rows(1),
            KeyCode::Char('k') | KeyCode::Up => menu.move_rows(-1),
            KeyCode::Char('h') | KeyCode::Left => menu.move_cols(-1),
            KeyCode::Char('l') | KeyCode::Right => menu.move_cols(1),
            KeyCode::Tab => menu.move_by(1),
            KeyCode::BackTab => menu.move_by(-1),
            KeyCode::Enter if menu.shown.elapsed() >= CONFIRM_GRACE => self.press_button(),
            KeyCode::Esc | KeyCode::Char('q') => self.button_menu = None,
            _ => {}
        }
    }

    /// Enter in the button popup: does what the button under the cursor
    /// does, and closes the popup. One greyed out, which tuigram can't press,
    /// says why, and the popup stays.
    fn press_button(&mut self) {
        let Some(menu) = &self.button_menu else {
            return;
        };
        let Some(button) = menu.current().cloned() else {
            return;
        };
        if let Press::Unsupported(why) = button.press {
            self.status = Some(why);
            return;
        }
        let (chat_id, message_id) = (menu.chat_id, menu.message_id);
        self.button_menu = None;
        let Some(here) = self.pane_showing(chat_id) else {
            return;
        };
        match button.press {
            Press::Callback(data) => {
                self.show_toast(lang::t("Pressed"), &button.label);
                let topic = self.pane(here).and_then(|o| o.destination().1);
                self.tg
                    .press_button(chat_id, topic, message_id, data, button.label);
            }
            Press::Open(link) => self.open_target(Target::Link(link)),
            Press::File(file) => {
                // By the menu's message, not the cursor's, which may have
                // moved. One that's no longer loaded isn't guessed at.
                let target = (self.pane(here))
                    .and_then(|o| o.messages.get(&message_id))
                    .map(|msg| file_target(chat_id, message_id, msg, file));
                match target {
                    Some(target) => self.open_target(target),
                    None => {
                        self.status = Some(lang::t("That message isn't loaded any more").into())
                    }
                }
            }
            Press::Game => {
                let game = self.pane(here).and_then(|o| o.messages.get(&message_id));
                match game.and_then(|m| m.game.clone()) {
                    Some(game) => {
                        self.show_toast(lang::t("Pressed"), &button.label);
                        let topic = self.pane(here).and_then(|o| o.destination().1);
                        self.tg
                            .play_game(chat_id, topic, message_id, game, button.label);
                    }
                    None => {
                        self.status = Some(lang::t("That message isn't loaded any more").into())
                    }
                }
            }
            // Signed in as you, only from a chat, whose bot the `Confirm` names.
            Press::WebApp(_) if here == Pane::Comments => {
                self.status = Some(lang::t("Web apps open from a chat, not its comments").into());
            }
            Press::WebApp(url) => self.ask_to_open_web_app(message_id, url),
            Press::Telegram(url) => {
                self.finding = Some(Finding::new(&url));
                self.tg.find_link(url.clone(), url);
            }
            Press::User(user_id) => {
                let name = self
                    .users
                    .get(&user_id)
                    .cloned()
                    .unwrap_or_else(|| button.label.clone());
                self.finding = Some(Finding::new(&name));
                self.tg.find_private_chat(user_id, name);
            }
            Press::Copy(text) => self.copy_target(Target::Text(text)),
            Press::Send(text) => {
                // In a group it answers the bot's message, as Telegram's
                // apps do, so the bot knows whose buttons they were.
                let private = self.chats.get(chat_id).is_some_and(|c| c.is_private);
                let reply_to = (!private).then_some(message_id);
                let topic = self.pane(here).and_then(|o| o.destination().1);
                self.tg.send_plain(chat_id, topic, text, reply_to);
                self.jump_to_newest(here);
            }
            Press::Unsupported(_) => {}
        }
    }

    /// A bot answered a button: a note goes in the corner, an alert in a
    /// popup. A link it sends opens only while its chat is open and nothing
    /// else holds the keys, and asks first, since nothing said where it goes.
    fn on_bot_answer(
        &mut self,
        place: (i64, Option<Topic>),
        label: String,
        text: &str,
        alert: bool,
        url: &str,
    ) {
        let text = one_line(text);
        // Still in the chat, and the topic or the comments, of the button.
        let here = self
            .showing(place.0)
            .is_some_and(|o| o.destination() == place);
        let free = !self.busy();
        let mut link = None;
        if here && !url.is_empty() {
            match web_url(url) {
                Some(_) if !free => {
                    self.status = Some(
                        lang::t("The bot sent a link: press its button again to open it").into(),
                    );
                }
                Some(url) => {
                    link = Some(Link {
                        url,
                        disguise: Some(label.clone()),
                    });
                }
                None => self.status = Some(lang::t("The bot's link isn't a web address").into()),
            }
        }
        if alert && here && free && !text.is_empty() {
            self.notice = Some(Notice {
                title: label,
                text,
                link,
            });
            return;
        }
        if !text.is_empty() {
            self.show_toast(&label, &text);
        }
        if let Some(link) = link {
            self.open_link_outside(link);
        }
    }

    /// The bot a web app on this message of the open chat signs you in to,
    /// or why it can't open here.
    fn web_app_bot(&self, message_id: i64) -> Result<i64, String> {
        let found = self
            .open
            .as_ref()
            .and_then(|o| Some((o.chat_id, o.messages.get(&message_id)?)));
        let Some((chat_id, msg)) = found else {
            return Err(lang::t("That message isn't loaded any more").into());
        };
        // Through another bot's inline results, or on a message you forwarded
        // here, the button's site would get what this bot signs.
        let own = |id: &i64| match msg.via_bot {
            0 => !msg.outgoing,
            via => via == *id,
        };
        let bot = self.chats.person(chat_id);
        let Some(bot) = bot.filter(|id| self.chats.is_bot(*id) && own(id)) else {
            return Err(buttons::elsewhere().into());
        };
        // TDLib leaves refusing a restricted bot's web app to its clients.
        match self.chats.restriction(bot) {
            Some(why) => Err(why.into()),
            None => Ok(bot),
        }
    }

    /// Asks before opening a bot's web app: unlike a link, it opens signed
    /// in as you, and the address the browser keeps signs you in again.
    fn ask_to_open_web_app(&mut self, message_id: i64, url: String) {
        let Some((chat_id, topic)) = self.open.as_ref().map(|o| o.place()) else {
            return;
        };
        // Its address signs you in, and would reach only the clipboard.
        if self.over_ssh {
            self.status =
                Some(lang::t("Web apps don't open over SSH: open it in Telegram's apps").into());
            return;
        }
        let bot = match self.web_app_bot(message_id) {
            Ok(bot) => bot,
            Err(why) => {
                self.status = Some(why);
                return;
            }
        };
        let name = self.chats.title(chat_id).unwrap_or_default();
        // As wide as the site's label, which a name without one could pose as.
        let named = format!("{}{name}", lang::t("Bot:           "));
        let mut confirm = Confirm::new(
            lang::t("Open this web app?"),
            vec![
                named,
                lang::t(
                    "It opens in your browser signed in as you: the bot learns your name, username, photo and language.",
                )
                .into(),
                lang::t(
                    "Your browser keeps its address, which signs you in to the bot for a while.",
                )
                .into(),
                lang::t(
                    "Parts that need Telegram's own apps, such as its main button, won't work.",
                )
                .into(),
            ],
            Confirmed::OpenWebApp {
                chat_id,
                topic,
                bot,
                url: url.clone(),
            },
        );
        confirm.site = link_host(&url).map(Site::link);
        confirm.badge = self.chats.badge(chat_id);
        self.confirm = Some(confirm);
    }

    /// Telegram made the web app's address: the browser gets it only while
    /// you still want it and are where you pressed its button, and only for
    /// the site you agreed to. The address to open, its launch kept; else the
    /// launch is closed. Apart from opening it, so tests don't start a browser.
    fn web_app_to_open(
        &mut self,
        place: (i64, Option<i32>),
        asked: &str,
        since: SystemTime,
        launch_id: i64,
        url: &str,
    ) -> Option<String> {
        // Logging out or quitting: the launch goes with the client.
        if !matches!(self.screen, Screen::Main) || self.quit_deadline.is_some() {
            return None;
        }
        if self.opening_web_app.take_if(|at| *at == since).is_none() {
            self.tg.close_web_app(launch_id);
            return None;
        }
        let here = self.open.as_ref().is_some_and(|o| o.place() == place);
        let soon = patience_left(since).is_some();
        match web_app_url(asked, url) {
            Some(url) if here && soon && !self.busy() => {
                // TDLib renews a launch every minute until it's closed, and a
                // browser never says its tab closed: only the newest is kept.
                if let Some(old) = self.web_app.replace(launch_id) {
                    self.tg.close_web_app(old);
                }
                return Some(url);
            }
            Some(_) if here => {
                self.status =
                    Some(lang::t("The web app is ready: press its button again to open it").into());
            }
            None if here => {
                self.status = Some(
                    lang::t(
                        "The web app's address isn't the one you agreed to, so it wasn't opened",
                    )
                    .into(),
                );
            }
            _ => {}
        }
        self.tg.close_web_app(launch_id);
        None
    }

    /// How much longer the web app on its way would open by itself. After
    /// that, its answer only says to press the button again.
    pub fn web_app_wait(&self) -> Option<Duration> {
        self.opening_web_app.and_then(patience_left)
    }

    /// `f`: forwards the message under the cursor, or its whole album, to a
    /// chat picked from your list.
    fn forward_selected(&mut self) {
        let Some(open) = self.focused() else {
            return;
        };
        if self.chats.is_secret(open.chat_id) {
            self.status = Some(lang::t("Messages in secret chats can't be forwarded").into());
            return;
        }
        let Some((&id, msg)) = open
            .cursor_id()
            .and_then(|id| open.messages.get_key_value(&id))
        else {
            return;
        };
        match msg.state {
            SendState::Pending => self.status = Some(lang::t("Wait until it's sent").into()),
            SendState::Failed { .. } => {
                self.status = Some(lang::t("This message wasn't sent").into())
            }
            SendState::Sent => {
                self.picker = Some(ChatPicker::new(Purpose::Forward {
                    from: open.chat_id,
                    message_ids: open.forward_ids(id),
                    snippet: msg.snippet(),
                }));
            }
        }
    }

    /// The picker takes all keys while it's up: they type the search, and
    /// the arrows (or Ctrl-n / Ctrl-p, Tab) move.
    fn on_picker_key(&mut self, key: KeyEvent, ctrl: bool) {
        let choices = self
            .picker
            .as_ref()
            .map_or(Vec::new(), |p| p.choices(&self.chats));
        let Some(picker) = self.picker.as_mut() else {
            return;
        };
        let now = Instant::now();
        match key.code {
            KeyCode::Enter => self.pick_chat(),
            KeyCode::Esc => self.picker = None,
            KeyCode::Char('c') if ctrl => self.picker = None,
            KeyCode::Up | KeyCode::BackTab => picker.move_by(-1, &choices),
            KeyCode::Down | KeyCode::Tab => picker.move_by(1, &choices),
            KeyCode::Char('p') if ctrl => picker.move_by(-1, &choices),
            KeyCode::Char('n') if ctrl => picker.move_by(1, &choices),
            KeyCode::PageUp => picker.move_by(-HALF_PAGE, &choices),
            KeyCode::PageDown => picker.move_by(HALF_PAGE, &choices),
            KeyCode::Backspace => picker.edit_query(
                |q| {
                    q.pop();
                },
                now,
            ),
            KeyCode::Char('u' | 'w') if ctrl => picker.edit_query(String::clear, now),
            KeyCode::Char(c) if !ctrl => picker.edit_query(|q| q.push(c), now),
            _ => {}
        }
    }

    /// Enter in the picker: forwards there, or opens it, looking it up
    /// first if it's a username, a link or a contact with no chat yet.
    fn pick_chat(&mut self) {
        let Some(picker) = self.picker.as_ref() else {
            return;
        };
        let Some(choice) = picker.current(&picker.choices(&self.chats)) else {
            return;
        };
        let Some(picker) = self.picker.take() else {
            return;
        };
        match (picker.purpose, choice) {
            (
                Purpose::Forward {
                    from, message_ids, ..
                },
                Choice::Chat(to),
            ) => match self.cant_send(to) {
                Some(why) => self.status = Some(why),
                None => self.tg.forward(to, from, message_ids),
            },
            (Purpose::Forward { .. }, _) => {}
            (Purpose::Open, Choice::Chat(id)) => self.open_chat(id),
            (Purpose::Open, Choice::User(user_id)) => {
                let name = self
                    .users
                    .get(&user_id)
                    .cloned()
                    .unwrap_or_else(|| lang::t("your contact").into());
                self.finding = Some(Finding::new(&name));
                self.tg.find_private_chat(user_id, name);
            }
            (Purpose::Open, Choice::Username(name)) => {
                let request = format!("@{name}");
                self.finding = Some(Finding::new(&request));
                self.tg.find_username(name, request);
            }
            (Purpose::Open, Choice::Link(link)) => {
                self.finding = Some(Finding::new(&link));
                self.tg.find_link(link.clone(), link);
            }
        }
    }

    /// Asks before joining the chat an invite link leads to, saying what it
    /// is and what Telegram thinks of it.
    fn confirm_invite(&mut self, link: String, request: String, invite: Invite) {
        let n = invite.members;
        let (about, title) = match invite.channel {
            true => (
                lang::n(
                    n.into(),
                    "A channel with {n} member.",
                    "A channel with {n} members.",
                    &[],
                ),
                match invite.by_request {
                    true => lang::t("Ask to join this channel?"),
                    false => lang::t("Join this channel?"),
                },
            ),
            false => (
                lang::n(
                    n.into(),
                    "A group with {n} member.",
                    "A group with {n} members.",
                    &[],
                ),
                match invite.by_request {
                    true => lang::t("Ask to join this group?"),
                    false => lang::t("Join this group?"),
                },
            ),
        };
        let mut lines = vec![invite.title, about];
        if invite.by_request {
            lines.push(lang::t("An admin has to let you in.").into());
        }
        let channel = invite.channel;
        let action = Confirmed::JoinLink {
            link,
            request,
            channel,
        };
        let mut confirm = Confirm::new(title, lines, action);
        confirm.badge = invite.badge;
        self.confirm = Some(confirm);
    }

    /// `X`: takes back all your reactions on the message under the cursor,
    /// without the popup.
    fn remove_reactions(&mut self) {
        let Some(open) = self.focused() else {
            return;
        };
        let yours = open.your_reactions();
        if yours.is_empty() {
            self.status = Some(lang::t("You haven't reacted to this message").into());
            return;
        }
        for (message_id, kind) in yours {
            self.tg.react(open.chat_id, message_id, &kind, false);
        }
    }

    /// Resize mode takes the keys: `h` and `l` move the line between the
    /// panes as you press them and `=` puts it back where it starts out, each
    /// saved at once; Enter, Esc or Ctrl-r leave.
    fn on_resize_key(&mut self, key: KeyEvent, ctrl: bool) {
        let Some(pane) = self.resizing else {
            return;
        };
        // `h` and `l` move the line between the panes that way: the chat
        // list's edge, or the topics pane's, which is beside the messages.
        let left = match self.settings.chat_list_side {
            Side::Left => -1,
            Side::Right => 1,
        };
        let widths = |s: &Settings| (s.chat_list_width, s.topics_width);
        let before = widths(&self.settings);
        let settings = &mut self.settings;
        match (pane, key.code) {
            (Resizing::List, KeyCode::Char('h') | KeyCode::Left) => settings.resize_list(left),
            (Resizing::List, KeyCode::Char('l') | KeyCode::Right) => settings.resize_list(-left),
            (Resizing::Topics, KeyCode::Char('h') | KeyCode::Left) => settings.resize_topics(left),
            (Resizing::Topics, KeyCode::Char('l') | KeyCode::Right) => {
                settings.resize_topics(-left)
            }
            (Resizing::List, KeyCode::Char('=')) => {
                settings.chat_list_width = settings::DEFAULT_LIST_WIDTH;
            }
            (Resizing::Topics, KeyCode::Char('=')) => {
                settings.topics_width = settings::DEFAULT_TOPICS_WIDTH;
            }
            (_, KeyCode::Enter | KeyCode::Esc) => self.resizing = None,
            (_, KeyCode::Char('r')) if ctrl => self.resizing = None,
            _ => {}
        }
        if widths(&self.settings) != before
            && let Err(e) = self.settings.save(&self.settings_path)
        {
            self.status = Some(format!("{}{e:#}", lang::t("Couldn't save settings: ")));
        }
    }

    /// Tab while writing: the sticker panel. It opens at once and fills in
    /// as TDLib sends your recent and favorite stickers and your sets.
    fn open_stickers(&mut self) {
        let Some(open) = self.focused() else {
            return;
        };
        if open.editing.is_some() {
            self.status = Some(lang::t("An edit can't change a message into a sticker").into());
            return;
        }
        self.stickers = Some(StickerPanel::new(open.chat_id));
        self.tg.stickers(Source::Recent);
        self.tg.stickers(Source::Favorites);
        self.tg.sticker_sets();
    }

    /// The sticker panel takes the keys while it's open. In the grid,
    /// `h/j/k/l` move and `H/L` switch tabs; after `/`, keys type the search
    /// and the arrows move, Ctrl-c or Esc ends it, and other letters with
    /// Ctrl than Ctrl-n/p and Ctrl-u/w do nothing.
    fn on_sticker_key(&mut self, key: KeyEvent, ctrl: bool) {
        let Some(panel) = self.stickers.as_mut() else {
            return;
        };
        let searching = panel.query.is_some();
        let cancel = key.code == KeyCode::Esc || (ctrl && key.code == KeyCode::Char('c'));
        let before = panel.search_query();
        match key.code {
            KeyCode::Enter => self.send_sticker(),
            KeyCode::Char('c') if ctrl && !searching => self.leave_insert(),
            KeyCode::Left => panel.move_by(-1),
            KeyCode::Right => panel.move_by(1),
            KeyCode::Up => panel.move_rows(-1),
            KeyCode::Down => panel.move_rows(1),
            KeyCode::Char('n') if ctrl => panel.move_by(1),
            KeyCode::Char('p') if ctrl => panel.move_by(-1),
            // Esc or Ctrl-c, or Backspace on an empty search, leaves the
            // search first.
            _ if searching && cancel => panel.leave_search(),
            KeyCode::Backspace if panel.query.as_ref().is_some_and(|q| q.is_empty()) => {
                panel.leave_search();
            }
            KeyCode::Backspace if searching => panel.edit_query(|q| {
                q.pop();
            }),
            KeyCode::Char('u' | 'w') if ctrl && searching => panel.edit_query(String::clear),
            // The panel's own keys are letters, which are typed here.
            KeyCode::Char(c) if searching => {
                if !ctrl {
                    panel.edit_query(|q| q.push(c));
                }
            }
            KeyCode::Char('h') => panel.move_by(-1),
            KeyCode::Char('l') => panel.move_by(1),
            KeyCode::Char('k') => panel.move_rows(-1),
            KeyCode::Char('j') => panel.move_rows(1),
            KeyCode::Char('H') => panel.switch(-1),
            KeyCode::Char('L') => panel.switch(1),
            KeyCode::Char('/') => panel.edit_query(|_| {}),
            // Back to writing.
            KeyCode::Esc | KeyCode::Tab | KeyCode::Char('i' | 'q') => self.stickers = None,
            _ => {}
        }
        self.find_stickers(before);
        self.load_sticker_set();
    }

    /// Asks TDLib for what the panel's search finds, if it's changed from
    /// `before`.
    fn find_stickers(&mut self, before: Option<String>) {
        if let Some(panel) = &self.stickers
            && let Some(query) = panel.search_query()
            && Some(&query) != before.as_ref()
        {
            self.tg.find_stickers(panel.chat_id, query);
        }
    }

    /// Asks for the stickers of the set the panel shows, the first time.
    fn load_sticker_set(&mut self) {
        if let Some(set_id) = self.stickers.as_mut().and_then(StickerPanel::pending_set) {
            self.tg.stickers(Source::Set(set_id));
        }
    }

    fn on_stickers(&mut self, source: Source, stickers: Option<Vec<tdlib_rs::types::Sticker>>) {
        let premium = self.premium;
        let Some(panel) = self.stickers.as_mut() else {
            return;
        };
        // After an error, TDLib's message is in the status bar, and the tab
        // shows no stickers.
        let stickers = stickers::convert(&stickers.unwrap_or_default(), premium);
        panel.set_stickers(source, stickers);
        // An empty Recent going away can show a set.
        self.load_sticker_set();
    }

    /// Enter in the sticker panel: sends the sticker under the cursor, as the
    /// reply if one is being written, and closes the panel. What's written
    /// in the composer stays there.
    fn send_sticker(&mut self) {
        if self.refused_post_gone() {
            return;
        }
        let Some(panel) = &self.stickers else {
            return;
        };
        // Nothing to send while it's loading or nothing was found.
        let Some(sticker) = panel.current().cloned() else {
            return;
        };
        if let Some(why) = self.cant_send(panel.chat_id) {
            self.status = Some(why);
            return;
        }
        let (reading, here) = (self.reading(), self.focused_pane());
        let here = pane_of(&mut self.open, &mut self.comments, here);
        let Some(open) = here.filter(|o| o.chat_id == panel.chat_id) else {
            return;
        };
        let reply_to = open.reply.take().map(|r| r.id);
        let (chat_id, topic) = open.destination();
        self.tg.send_sticker(chat_id, topic, &sticker, reply_to);
        self.stickers = None;
        // The message arriving ends the typing status for everyone.
        self.typing = None;
        if self.settings.normal_after_send {
            self.focus = reading;
        }
        self.jump_to_newest(self.focused_pane());
    }

    /// `gd`: from a reply to the message it answers, loading the history
    /// around it if needed. Ctrl-o comes back.
    fn go_to_replied(&mut self) {
        let pane = self.focused_pane();
        let Some(open) = self.pane(pane) else {
            return;
        };
        match open.replied_jump() {
            Ok((from, to)) => {
                // Ctrl-o goes between chats; the comments are beside one.
                if pane == Pane::Chat {
                    self.jumps.leave(Jump {
                        chat_id: open.chat_id,
                        topic: open.topic,
                        message_id: Some(from),
                    });
                }
                self.jump_to_message(pane, to);
            }
            Err(why) => self.status = Some(why.into()),
        }
    }

    /// `gu`: to the first unread message, where "Unread messages" shows,
    /// or the first unread one now if none were when the chat opened,
    /// loading the history around it if needed. Ctrl-o comes back.
    fn go_to_unread(&mut self) {
        let Some(open) = self.open.as_ref() else {
            return;
        };
        let unread_now = match open.topic {
            Some(topic) => self
                .forum
                .as_ref()
                .and_then(|f| f.get(topic))
                .filter(|t| t.unread > 0)
                .map(|t| t.read_inbox()),
            None => self
                .chats
                .get(open.chat_id)
                .filter(|c| c.unread > 0)
                .map(|_| self.chats.read_inbox(open.chat_id)),
        };
        let Some(read) = open.unread_line.or(unread_now) else {
            self.status = Some(lang::t("No unread messages").into());
            return;
        };
        // Just opened, and already on its way there.
        if open.unread_after == Some(read) && matches!(open.loading, Some(Page::Around(_))) {
            return;
        }
        if let Some(here) = self.here() {
            self.jumps.leave(here);
        }
        let Some(open) = self.open.as_mut() else {
            return;
        };
        open.unread_after = Some(read);
        if open.unread_loaded(read) {
            // A jump still loading elsewhere would move the cursor away.
            if matches!(open.loading, Some(Page::Around(_))) {
                open.loading = None;
            }
            open.go_to_unread();
            open.unread_after = None;
            return;
        }
        // The page replaces the loaded messages when it arrives, and the
        // cursor goes to the first unread one in it. With nothing read yet,
        // from the first message.
        self.load(Pane::Chat, Page::Around(read.max(1)));
    }

    /// `gm` (`key` is its `m`): to the oldest message that mentions you, or
    /// answers one of yours, that you haven't seen; seeing it there reads it
    /// (see [`App::mark_seen`]), so `gm` again goes on to the next. Once
    /// you've seen them all, to the one before the cursor, so `gm` goes back
    /// through them; `gM` to the one after it. `ge` and `gE` go the same way
    /// through messages of yours others reacted to. TDLib is asked which
    /// they are. Coming from the chat list or the topics (`entering`), the
    /// message the cursor is on is one to go to: only from there, up.
    fn go_to_mention(&mut self, key: char, entering: bool) {
        let (reactions, mentions) = self.unseen();
        // A topic TDLib hasn't described yet may have some unseen.
        let unknown = self.topic_undescribed();
        let Some(open) = self.open.as_mut() else {
            return;
        };
        // The last key counts, whether or not it asks anything.
        open.mentions_asked = None;
        open.mentions_entering = entering;
        let at = open.cursor_bound_for();
        let after = open.mentions_after().unwrap_or(0);
        let ask = match key {
            'm' if mentions > 0 || unknown => Mentions::Unread,
            'm' => Mentions::Before(open.mentions_before()),
            'M' => Mentions::After(after),
            'e' if reactions > 0 || unknown => Mentions::Reactions,
            'e' => Mentions::ReactedBefore(open.mentions_before()),
            _ => Mentions::ReactedAfter(after),
        };
        let reacted = matches!(ask, Mentions::ReactedBefore(_) | Mentions::ReactedAfter(_));
        // Secret chats have no reactions, and TDLib refuses to look for them.
        if reacted && self.chats.is_secret(open.chat_id) {
            self.status = Some(none_found(Mentions::ReactedBefore(0)).into());
            return;
        }
        // On the newest, following new ones, or with none loaded yet: there's
        // nothing newer to go to.
        let newer = matches!(ask, Mentions::After(_) | Mentions::ReactedAfter(_));
        let on_newest = open.selected.is_none() && open.at_newest && at == open.cursor_id();
        if newer && (on_newest || at.is_none()) {
            self.status = Some(none_found(ask).into());
            return;
        }
        self.ask_mentions(ask);
    }

    /// The open topic is one TDLib hasn't described yet, as one opened from
    /// a link: what it has unread, and unseen, isn't known.
    fn topic_undescribed(&self) -> bool {
        let topic = self.open.as_ref().and_then(|o| o.topic);
        topic.is_some_and(|t| self.forum.as_ref().is_none_or(|f| f.get(t).is_none()))
    }

    /// What `gm`, `ge` and the like still wait for, and where the open chat
    /// is meanwhile.
    fn mention_awaited(&self) -> Option<(MentionAwaited, MessageView)> {
        let open = self.open.as_ref()?;
        let view = (open.selected, open.wheeled, open.scroll, open.loading);
        Some(((open.place(), open.mentions_asked?), view))
    }

    /// You moved in the chat while `gm`, `ge` or the like was on its way:
    /// its answer mustn't take the cursor from where you went.
    fn drop_mention_if_moved(&mut self, before: Option<(MentionAwaited, MessageView)>) {
        let now = self.mention_awaited();
        if let (Some((was, from)), Some((ask, to))) = (before, now)
            && was == ask
            && from != to
            && let Some(open) = self.open.as_mut()
        {
            open.mentions_asked = None;
        }
    }

    /// `gm` or `ge` (`key`) on a forum in the chat list opened its topics:
    /// says it goes to a topic's messages from there.
    fn say_in_topics(&mut self, key: char) {
        let said = match key {
            'm' => lang::t("Press gm on a topic to go to its mentions"),
            _ => lang::t("Press ge on a topic to go to its reactions"),
        };
        self.status = Some(said.into());
    }

    /// Asks TDLib for the open chat's, or topic's, messages `ask` names,
    /// which [`App::on_mentions`] goes to.
    fn ask_mentions(&mut self, ask: Mentions) {
        let Some(open) = self.open.as_mut() else {
            return;
        };
        let Some(me) = self.chats.my_id() else {
            self.status = Some(lang::t("Your account isn't known yet").into());
            return;
        };
        open.mentions_asked = Some(ask);
        let general = self.forum.as_ref().map_or(topics::GENERAL, |f| f.general());
        self.tg.mentions(open.chat_id, open.topic, general, me, ask);
    }

    /// Messages in the open chat, or topic, that mention you or answer
    /// yours, unseen: what `gm` goes through.
    pub fn unread_mentions(&self) -> i32 {
        self.unseen().1
    }

    /// Messages of yours in the open chat, or topic, with reactions you
    /// haven't seen: what `ge` goes through.
    pub fn unread_reactions(&self) -> i32 {
        self.unseen().0
    }

    /// The open topic's, or else the open chat's, unseen reactions and
    /// mentions.
    fn unseen(&self) -> (i32, i32) {
        let Some(open) = &self.open else {
            return (0, 0);
        };
        let chat = self.chats.get(open.chat_id);
        match open.topic {
            Some(topic) => self
                .forum
                .as_ref()
                .and_then(|f| f.get(topic))
                .map_or((0, 0), |t| t.unseen(chat)),
            None => chat.map_or((0, 0), |c| (c.reactions, c.mentions)),
        }
    }

    /// `ge` or `gE` found nothing as far as it looks from the cursor, with
    /// more messages of yours past that: says so, if it's still awaited.
    fn on_mentions_cut(&mut self, place: (i64, Option<i32>), ask: Mentions) {
        let open = self.open.as_mut().filter(|o| o.place() == place);
        let Some(open) = open.filter(|o| o.mentions_asked == Some(ask)) else {
            return;
        };
        open.mentions_asked = None;
        if !self.busy() && self.focus == Focus::Messages {
            let far = crate::tg::REACTED_WITHIN.to_string();
            self.status = Some(lang::f(
                "No reactions on the nearest {count} of your messages",
                &[("count", &far)],
            ));
        }
    }

    /// TDLib's answer for `gm`, `gM`, `ge` or `gE`: the cursor goes to the
    /// message it asked for, unless the keys went elsewhere meanwhile.
    /// Ctrl-o comes back.
    fn on_mentions(&mut self, place: (i64, Option<i32>), ask: Mentions, ids: Option<Vec<i64>>) {
        let Some(open) = self
            .open
            .as_mut()
            .filter(|o| o.place() == place && o.mentions_asked == Some(ask))
        else {
            return;
        };
        open.mentions_asked = None;
        // After an error, TDLib's message is in the status bar.
        let Some(ids) = ids else {
            return;
        };
        // Telegram may still list one seen as it was asked: the others first.
        let unseen = |id: &i64| {
            open.messages.get(id).is_none_or(|m| match ask {
                Mentions::Unread => m.mention,
                Mentions::Reactions => m.unread_reactions,
                _ => true,
            })
        };
        let left: Vec<i64> = ids.iter().copied().filter(unseen).collect();
        let to = ask.pick(&left).or(ask.pick(&ids));
        // A count its topic still has is an old one, or newer than this.
        if ids.is_empty()
            && let Some(topic) = place.1
            && match ask {
                Mentions::Unread => self.unread_mentions() > 0,
                Mentions::Reactions => self.unread_reactions() > 0,
                _ => false,
            }
        {
            self.ask_topic(topic);
        }
        if self.busy() || self.focus != Focus::Messages {
            return;
        }
        let Some(to) = to else {
            // None unseen, whatever was counted: on to the seen ones.
            let from = self.open.as_ref().map_or(0, |o| o.mentions_before());
            match ask {
                Mentions::Unread => self.ask_mentions(Mentions::Before(from)),
                Mentions::Reactions => self.ask_mentions(Mentions::ReactedBefore(from)),
                _ => self.status = Some(none_found(ask).into()),
            }
            return;
        };
        let undescribed = self.topic_undescribed();
        // No message selected is the newest to go back to, which reads all
        // before it: not where some may be unread and nobody was there yet.
        let opening = self.open.as_ref().is_none_or(|o| {
            o.selected.is_none() && (!o.at_newest || o.unread_after.is_some() || undescribed)
        });
        // There already, it stays as it is: following new messages, if it was.
        let there = !opening && self.open.as_ref().is_some_and(|o| o.cursor_is_at(to));
        if !opening
            && !there
            && let Some(here) = self.here()
        {
            self.jumps.leave(here);
        }
        // What's loaded may be from before TDLib said it's unseen, and seeing
        // it must read it.
        let msg = self.open.as_mut().and_then(|o| o.messages.get_mut(&to));
        match (ask, msg) {
            (Mentions::Unread, Some(msg)) => msg.mention = true,
            (Mentions::Reactions, Some(msg)) => msg.unread_reactions = true,
            _ => {}
        }
        match self.open.as_mut().filter(|_| there) {
            // Nor does the search for the first unread message move it.
            Some(open) => open.unread_after = None,
            None => self.jump_to_message(Pane::Chat, to),
        }
    }

    /// `I` or `:info`: what the chat under the cursor is, or the one open,
    /// and who's in it.
    fn open_chat_info(&mut self) {
        let Some(chat_id) = self.info_chat() else {
            self.status = Some(lang::t("No chat selected").into());
            return;
        };
        let Some(peer) = self.chats.get(chat_id).and_then(|c| c.peer) else {
            return;
        };
        self.chat_info = Some(ChatInfo::new(chat_id));
        self.tg.chat_info(chat_id, peer);
    }

    /// The chat `I` is about: the one under the cursor in the chat list,
    /// the discussion group in the comments, else the one open.
    fn info_chat(&self) -> Option<i64> {
        match self.focus {
            Focus::Chats => self.selected,
            Focus::Topics => self.forum.as_ref().map(|f| f.chat_id),
            Focus::Messages | Focus::Input => self.open.as_ref().map(|o| o.chat_id),
            Focus::Comments | Focus::CommentInput => {
                // Not until TDLib said which group they're in.
                self.comments
                    .as_ref()
                    .and_then(|c| c.thread)
                    .map(|(chat, _)| chat)
            }
        }
    }

    /// The `I` popup takes all keys while it's up: they go through the
    /// members, and Enter writes to the one under the cursor.
    fn on_info_key(&mut self, key: KeyEvent, ctrl: bool) {
        let Some(info) = self.chat_info.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => info.move_cursor(1),
            KeyCode::Char('k') | KeyCode::Up => info.move_cursor(-1),
            KeyCode::Char('d') if ctrl => info.move_cursor(HALF_PAGE),
            KeyCode::Char('u') if ctrl => info.move_cursor(-HALF_PAGE),
            KeyCode::Char('g') => info.move_cursor(isize::MIN),
            KeyCode::Char('G') => info.move_cursor(isize::MAX),
            KeyCode::Enter => self.write_to_member(),
            KeyCode::Esc | KeyCode::Char('q' | 'I') => self.chat_info = None,
            _ => {}
        }
        self.ask_members();
    }

    /// Asks for the next page of a supergroup's members in the `I` popup,
    /// when one is wanted.
    fn ask_members(&mut self) {
        if let Some(info) = self.chat_info.as_mut()
            && let Some((supergroup_id, offset)) = info.page_to_ask()
        {
            self.tg.chat_members(info.chat_id, supergroup_id, offset);
        }
    }

    /// Enter on a member in the `I` popup: opens your chat with them,
    /// creating it if there's none, or the channel posting in the group.
    fn write_to_member(&mut self) {
        let Some(who) = self
            .chat_info
            .as_ref()
            .and_then(|i| i.current())
            .map(|m| m.who)
        else {
            return;
        };
        self.chat_info = None;
        self.write_to(who);
    }

    /// `gs`: who has seen the message under the cursor, if it's yours. In a
    /// group they're listed; with one person, when they read it is said.
    fn ask_seen(&mut self) {
        let Some(open) = self.focused() else {
            return;
        };
        let Some((&id, msg)) = open
            .cursor_id()
            .and_then(|id| open.messages.get_key_value(&id))
        else {
            return;
        };
        let (chat_id, played) = (open.chat_id, msg.voice_or_video_note);
        let place = self.place_of(chat_id);
        let refused = match (place, msg.state) {
            (Place::Saved, _) => Some(lang::t("Nobody else sees Saved Messages")),
            (Place::Channel, _) => Some(lang::t("A channel counts how many saw a post, not who")),
            (_, SendState::Pending) => Some(lang::t("Wait until it's sent")),
            (_, SendState::Failed { .. }) => Some(lang::t("This message wasn't sent")),
            (_, SendState::Sent) if !msg.outgoing => Some(lang::t(
                "Telegram says who saw it only of your own messages",
            )),
            (_, SendState::Sent) => None,
        };
        if let Some(why) = refused {
            self.status = Some(why.into());
            return;
        }
        let request = self.seen_asked.wrapping_add(1);
        if place == Place::Private {
            // The status bar says it's on its way meanwhile.
            if self
                .asking_read
                .is_some_and(|(c, m, _)| (c, m) == (chat_id, id))
            {
                return;
            }
            self.asking_read = Some((chat_id, id, request));
        } else {
            self.seen = Some(SeenBy::new(chat_id, id, played, request));
        }
        // Following the newest would take the cursor, and with it the answer,
        // to whatever comes meanwhile.
        if let Some(open) = self.focused_mut()
            && open.selected.is_none()
        {
            open.selected = Some(id);
        }
        self.seen_asked = request;
        self.tg.seen(chat_id, id, request);
    }

    /// The `gs` whose read time would be said if it came now: the cursor on
    /// its message, in the message pane with the keys, as the status bar
    /// doesn't name the message.
    pub fn awaiting_read(&self) -> Option<u32> {
        let (chat_id, message_id, request) = self.asking_read?;
        let open = self.open.as_ref()?;
        let on_it = open.chat_id == chat_id && open.cursor_id() == Some(message_id);
        (on_it && self.focus == Focus::Messages && !self.busy()).then_some(request)
    }

    /// What `gs` asked for, if it's still wanted.
    fn on_seen(&mut self, request: u32, seen: Result<Seen, String>) {
        let list = self.seen.as_mut().filter(|s| s.request == request);
        if let (Some(list), Ok(Seen::By(viewers))) = (list, &seen) {
            list.viewers = Some(viewers.clone());
            return;
        }
        let said = self.awaiting_read() == Some(request);
        let listing = self.seen.take_if(|s| s.request == request);
        let reading = self.asking_read.take_if(|&mut (_, _, r)| r == request);
        if listing.is_none() && !said {
            return;
        }
        let why = match seen {
            Ok(Seen::Read(date)) => {
                let when = crate::seen::when(date);
                lang::f("Read: {when}", &[("when", &when)])
            }
            Ok(Seen::No(why)) => lang::t(why).into(),
            Ok(Seen::Untold) => match reading {
                // As its ✓✓ says: a secret chat's, a bot's or an old one's.
                Some((chat_id, message_id, _)) => {
                    let chat = self.chats.get(chat_id);
                    match chat.is_some_and(|c| message_id <= c.read_outbox) {
                        true => lang::t("Read, but Telegram doesn't say when").into(),
                        false => lang::t("Not read yet").into(),
                    }
                }
                None => lang::t(
                    "Telegram only says who saw a message in small groups, and only for a while",
                )
                .into(),
            },
            Err(why) => why,
            // Telegram lists viewers only in groups, for the popup above.
            Ok(Seen::By(_)) => return,
        };
        self.status = Some(why);
    }

    fn on_seen_key(&mut self, key: KeyEvent, ctrl: bool) {
        let Some(seen) = self.seen.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => seen.move_cursor(1),
            KeyCode::Char('k') | KeyCode::Up => seen.move_cursor(-1),
            KeyCode::Char('d') if ctrl => seen.move_cursor(HALF_PAGE),
            KeyCode::Char('u') if ctrl => seen.move_cursor(-HALF_PAGE),
            KeyCode::Char('g') => seen.move_cursor(isize::MIN),
            KeyCode::Char('G') => seen.move_cursor(isize::MAX),
            KeyCode::Enter => {
                if let Some(user_id) = seen.current().map(|v| v.user_id) {
                    self.seen = None;
                    self.write_to(Sender::User(user_id));
                }
            }
            KeyCode::Esc | KeyCode::Char('q') => self.seen = None,
            _ => {}
        }
    }

    /// `gr`: who reacted to the message under the cursor, or to any photo
    /// of its album, where Telegram shows it.
    fn open_reacted(&mut self) {
        let Some(open) = self.focused() else {
            return;
        };
        let Some(id) = open.cursor_id() else {
            return;
        };
        match open.reactions_to_list(id) {
            Ok(parts) => {
                let list = crate::who_reacted::WhoReacted::new(open.chat_id, id, parts);
                self.who_reacted = Some(list);
                self.ask_reacted();
            }
            Err(why) => self.status = Some(why.into()),
        }
    }

    /// Reactions on message `message_id` changed: the `gr` popup about it
    /// follows, and closes once there's nobody to list.
    fn refresh_reacted(&mut self, chat_id: i64, message_id: i64) {
        let Some(list) = self.who_reacted.as_ref() else {
            return;
        };
        let comments = self.comments.as_ref().map(|c| &c.open);
        let shown = self.open.as_ref().into_iter().chain(comments);
        let Some(open) = shown.into_iter().find(|o| o.chat_id == list.chat_id) else {
            return;
        };
        let Some(list) = self.who_reacted.as_mut() else {
            return;
        };
        // What isn't loaded says nothing about its reactions.
        let loaded = open.messages.contains_key(&list.message_id);
        if open.chat_id != list.chat_id || chat_id != list.chat_id || !loaded {
            return;
        }
        let listed = open.reactions_to_list(list.message_id);
        let in_it = |parts: &Vec<(i64, _)>| parts.iter().any(|(id, _)| *id == message_id);
        if !list.is_about(chat_id, message_id) && !listed.as_ref().is_ok_and(in_it) {
            return;
        }
        match listed {
            Ok(parts) => list.update(parts),
            Err(_) => {
                self.who_reacted = None;
                return;
            }
        }
        self.ask_reacted();
    }

    /// Asks for the next page of who reacted, when one is wanted.
    fn ask_reacted(&mut self) {
        let request = self.who_reacted_asked.wrapping_add(1);
        if let Some(list) = self.who_reacted.as_mut()
            && let Some((message_id, kind, offset)) = list.page_to_ask(request)
        {
            self.who_reacted_asked = request;
            self.tg
                .added_reactions(list.chat_id, message_id, kind, offset, request);
        }
    }

    fn on_reacted_key(&mut self, key: KeyEvent) {
        let Some(list) = self.who_reacted.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.who_reacted = None,
            KeyCode::Char('j') | KeyCode::Down => list.move_cursor(1),
            KeyCode::Char('k') | KeyCode::Up => list.move_cursor(-1),
            KeyCode::Char('g') | KeyCode::Home => list.move_cursor(isize::MIN),
            KeyCode::Char('G') | KeyCode::End => list.move_cursor(isize::MAX),
            KeyCode::Tab | KeyCode::Char('l') | KeyCode::Right => list.switch(1),
            KeyCode::BackTab | KeyCode::Char('h') | KeyCode::Left => list.switch(-1),
            KeyCode::Enter => {
                if let Some(who) = list.current().map(|a| a.who) {
                    self.who_reacted = None;
                    self.write_to(who);
                }
                return;
            }
            _ => return,
        }
        self.ask_reacted();
    }

    /// Opens your chat with someone, or a chat itself; nothing is sent.
    fn write_to(&mut self, who: Sender) {
        match who {
            Sender::User(user_id) => {
                let name = self
                    .users
                    .get(&user_id)
                    .cloned()
                    .unwrap_or_else(|| lang::t("them").into());
                self.finding = Some(Finding::new(&name));
                self.tg.find_private_chat(user_id, name);
            }
            Sender::Chat(chat_id) => self.open_chat(chat_id),
        }
    }

    /// Files open in their default app once downloaded; links in the browser.
    fn open_target(&mut self, target: Target) {
        match target {
            Target::Voice {
                chat_id,
                message_id,
                file,
            } => self.play_voice(chat_id, message_id, file.id),
            Target::Photo {
                chat_id,
                message_id,
                file,
            } => self.view_photo(chat_id, message_id, file),
            Target::Video {
                chat_id,
                message_id,
                file,
            } => self.view_video(chat_id, message_id, file),
            Target::File(file) => {
                // TDLib answers at once if the file is already downloaded.
                if self.opening.insert(file.id) {
                    self.tg.download(file.id);
                }
            }
            // A chat, a message or an invite on Telegram opens here. Where
            // the link really goes decides, not its words, so it can't be
            // disguised; anything tuigram can't open goes to the browser.
            // A proxy, which all of tuigram's connection to Telegram would
            // go through: only once you say so, naming it.
            Target::Link(link) if proxy::is_link(&link.url) => self.ask_to_use_proxy(&link.url),
            Target::Link(link) if picker::telegram_link(&link.url) => {
                self.finding = Some(Finding {
                    request: link.url.clone(),
                    link: Some(link.clone()),
                });
                self.tg.find_link(link.url.clone(), link.url);
            }
            Target::Link(link) => self.open_link_outside(link),
            Target::Text(_) => {}
        }
    }

    /// Shows message `message_id`'s photo in the viewer; one that's no
    /// longer loaded opens in its app, as `o` in the viewer would.
    fn view_photo(&mut self, chat_id: i64, message_id: i64, file: MediaFile) {
        let over_ssh = self.over_ssh;
        let Some(here) = self.pane_showing(chat_id) else {
            return;
        };
        let Some(open) = pane_of(&mut self.open, &mut self.comments, here) else {
            return;
        };
        let view = match open.messages.get(&message_id) {
            Some(msg) => PhotoView::of(open.chat_id, message_id, msg),
            None => {
                self.open_target(Target::File(file));
                return;
            }
        };
        let Some(view) = view.map(|v| v.at_first_size(over_ssh)) else {
            self.status = Some(lang::t("This photo can't be shown here").into());
            return;
        };
        // The cursor stays on it rather than following new messages: what
        // arrives meanwhile is hidden under the photo, so it isn't marked
        // read, and an Enter after closing it isn't on something unseen.
        if open.selected.is_none() {
            open.selected = Some(message_id);
        }
        self.photo_view = Some(view);
    }

    /// The photo viewer takes all keys while it's up.
    fn on_viewer_key(&mut self, key: KeyEvent) {
        let Some(view) = self.photo_view.as_mut() else {
            return;
        };
        // Ctrl-o, out of habit for going back, isn't `o`, which hands the
        // photo to another app.
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return;
        }
        match key.code {
            KeyCode::Char('h') | KeyCode::Left => self.view_next_photo(false),
            KeyCode::Char('l') | KeyCode::Right => self.view_next_photo(true),
            KeyCode::Char('j' | '+' | '=') => view.zoom_in(),
            KeyCode::Char('k' | '-') => view.zoom_out(),
            // It closes first: the app comes up over tuigram anyway, and a
            // warning about the file mustn't come up under the photo.
            // What Telegram says can't be saved isn't handed to an app that
            // can save it: it's shown here instead.
            KeyCode::Char('o') if view.cant_copy.is_some() => {
                self.status =
                    Some(lang::t("This photo can't be saved, so it opens only here").into());
            }
            KeyCode::Char('o') => {
                let file = view.file.clone();
                self.photo_view = None;
                self.open_target(Target::File(file));
            }
            KeyCode::Char('y') => match view.cant_copy {
                Some(why) => self.status = Some(why.into()),
                None => {
                    let file = view.file.clone();
                    self.copy_target(Target::File(file));
                }
            },
            KeyCode::Enter | KeyCode::Esc | KeyCode::Char('q') => self.photo_view = None,
            _ => {}
        }
    }

    /// `h` / `l` in the viewer: the photo before or after the one shown,
    /// among the messages loaded. Past those, more are loaded, for `h` or
    /// `l` again.
    fn view_next_photo(&mut self, newer: bool) {
        let Some(view) = &self.photo_view else {
            return;
        };
        let Some(here) = self.pane_showing(view.chat_id) else {
            return;
        };
        let Some(open) = self.pane(here) else {
            return;
        };
        let id = view.message_id;
        let photo =
            |(&id, msg): (&i64, &crate::messages::Msg)| PhotoView::of(open.chat_id, id, msg);
        let next = match newer {
            true => open.messages.range(id + 1..).find_map(photo),
            false => open.messages.range(..id).rev().find_map(photo),
        };
        if next.is_some() {
            self.photo_view = next.map(|v| v.at_first_size(self.over_ssh));
            return;
        }
        match (newer, open.all_loaded, open.at_newest) {
            (false, false, _) => {
                self.status = Some(lang::t("Loading older messages…").into());
                self.load_older_messages(here);
            }
            (true, _, false) => {
                self.status = Some(lang::t("Loading newer messages…").into());
                self.load_newer_messages(here);
            }
            (false, true, _) => self.status = Some(lang::t("No older photos in this chat").into()),
            (true, _, true) => self.status = Some(lang::t("No newer photos in this chat").into()),
        }
    }

    /// Plays message `message_id`'s video message in the terminal; one
    /// that's no longer loaded, or where the terminal can't show it, opens
    /// in its app.
    fn view_video(&mut self, chat_id: i64, message_id: i64, file: MediaFile) {
        if self.pepper.is_none() && !self.images.kitty() {
            self.status = Some(
                lang::t("Video messages play in the terminal only with kitty's protocol").into(),
            );
            self.open_target(Target::File(file));
            return;
        }
        // kitty reads each frame from a file on its own computer.
        if self.over_ssh {
            self.status =
                Some(lang::t("Video messages play in the terminal only on this computer").into());
            self.open_target(Target::File(file));
            return;
        }
        let Some(here) = self.pane_showing(chat_id) else {
            return;
        };
        let Some(open) = pane_of(&mut self.open, &mut self.comments, here) else {
            return;
        };
        let view = match open.messages.get(&message_id) {
            Some(msg) => VideoView::of(
                chat_id,
                message_id,
                msg,
                self.video_tx.clone(),
                self.images.tmux(),
                self.pepper.clone(),
                &self.colors,
            ),
            None => {
                self.open_target(Target::File(file));
                return;
            }
        };
        let Some(mut view) = view else {
            self.status = Some(lang::t("This video message can't be played here").into());
            return;
        };
        if view.note.size > crate::video::MAX_FILE {
            self.status = Some(lang::t("Can't play this video message: it's too big").into());
            return;
        }
        // One playing inline grows to the whole window where it is; another
        // message's just stops.
        if let Some(inline) = self.inline_video.take()
            && inline.is_on(chat_id, message_id)
        {
            view.resume_at(inline.position());
        }
        if open.selected.is_none() {
            open.selected = Some(message_id);
        }
        view.tell = open.tells(message_id);
        self.tg.download(view.note.file_id);
        self.video_view = Some(view);
    }

    /// A video sticker plays on loop while the cursor is on its message,
    /// as in Telegram's apps; the cursor moving on stops it. A video
    /// message Space started is never touched until it has played out.
    fn update_sticker_focus(&mut self) {
        let under_cursor = self.open.as_ref().and_then(|open| {
            let id = open.cursor_id()?;
            let msg = open.messages.get(&id)?;
            msg.video_sticker.map(|_| (open.chat_id, id))
        });
        if let Some(inline) = &self.inline_video {
            let keep = if inline.is_sticker() {
                self.present() && under_cursor == Some((inline.chat_id, inline.message_id))
            } else {
                !inline.played_out() || under_cursor.is_none()
            };
            if keep {
                return;
            }
            self.inline_video = None;
        }
        let Some((chat_id, message_id)) = under_cursor else {
            return;
        };
        // Kitty frames only: a sticker is too small for Pepper's box, and
        // one started while nobody's there has nobody to play to.
        if !self.present() || self.over_ssh || !self.images.kitty() {
            return;
        }
        let Some(msg) = self
            .open
            .as_ref()
            .and_then(|open| open.messages.get(&message_id))
        else {
            return;
        };
        let Some(inline) = Inline::of_sticker(
            chat_id,
            message_id,
            msg,
            self.video_tx.clone(),
            self.images.tmux(),
        ) else {
            return;
        };
        // A sticker that can't play just shows its still, never an error.
        self.tg.download_quiet(inline.note.file_id);
        self.inline_video = Some(inline);
    }

    /// Space on a video message: it plays where its thumbnail is, or pauses
    /// if it's the one playing. The size comes from the settings: the
    /// bubble's, twice that, or the whole window, as Enter does. One
    /// without a thumbnail's cells to play in opens on the whole window
    /// too.
    fn toggle_inline_video(&mut self) {
        let Some(open) = self.open.as_mut() else {
            return;
        };
        let Some(message_id) = open.cursor_id() else {
            return;
        };
        let chat_id = open.chat_id;
        if self
            .inline_video
            .as_mut()
            .is_some_and(|i| i.plays_note(chat_id, message_id))
        {
            if let Some(inline) = self.inline_video.as_mut() {
                inline.toggle();
            }
            return;
        }
        let Some(msg) = open.messages.get(&message_id) else {
            return;
        };
        if msg.video.is_none() {
            return;
        }
        // Not what's seen only while open, which isn't handed to ffmpeg and mpv.
        let Some(file) = openable_file(msg).cloned() else {
            return;
        };
        let tell = open.tells(message_id);
        // The "large" size, and notes with no cells to play in, take the
        // whole window, as Enter does.
        if self.settings.video_note_size == VideoNoteSize::Large || msg.preview.is_none() {
            self.view_video(chat_id, message_id, file);
            return;
        }
        if self.pepper.is_none() && !self.images.kitty() {
            self.status = Some(
                lang::t("This terminal can't play video messages in the chat; Enter plays one on the whole window")
                .into(),
            );
            return;
        }
        if self.over_ssh {
            self.status =
                Some(lang::t("Video messages play in the terminal only on this computer").into());
            return;
        }
        let Some(mut inline) = Inline::of(
            chat_id,
            message_id,
            msg,
            self.video_tx.clone(),
            self.images.tmux(),
            self.pepper.clone(),
            &self.colors,
        ) else {
            return;
        };
        if inline.note.size > crate::video::MAX_FILE {
            self.status = Some(lang::t("Can't play this video message: it's too big").into());
            return;
        }
        // The "medium" size starts twice the thumbnail's cells each way.
        if self.settings.video_note_size == VideoNoteSize::Medium {
            inline.toggle_zoom();
        }
        inline.tell = tell;
        let file_id = inline.note.file_id;
        self.inline_video = None; // another message's, playing, stops
        self.tg.download(file_id);
        self.status = Some(lang::t("Downloading the video message…").into());
        self.inline_video = Some(inline);
    }

    /// z on a video message: it plays inline at twice the cells each way,
    /// pushing the messages around it apart; z again, back to the
    /// thumbnail's size. Works while it downloads and after it played out,
    /// not only mid-playback. Not playing yet: starts it, zoomed.
    fn zoom_inline_video(&mut self) {
        let Some(open) = self.open.as_ref() else {
            return;
        };
        let Some(message_id) = open.cursor_id() else {
            return;
        };
        let chat_id = open.chat_id;
        if let Some(inline) = self
            .inline_video
            .as_mut()
            .filter(|i| i.plays_note(chat_id, message_id))
        {
            inline.toggle_zoom();
            return;
        }
        if open
            .messages
            .get(&message_id)
            .is_none_or(|m| m.video.is_none())
        {
            return;
        }
        self.toggle_inline_video();
        // The "large" size opened the whole-window player instead; a "medium"
        // start is zoomed already.
        if let Some(inline) = self
            .inline_video
            .as_mut()
            .filter(|i| i.plays_note(chat_id, message_id) && !i.medium())
        {
            inline.toggle_zoom();
        }
    }

    /// The video player takes all keys while it's up.
    fn on_video_key(&mut self, key: KeyEvent) {
        let Some(view) = self.video_view.as_mut() else {
            return;
        };
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return;
        }
        match key.code {
            KeyCode::Char('j' | '+' | '=') => view.zoom_in(),
            KeyCode::Char('k' | '-') => view.zoom_out(),
            KeyCode::Char(' ') => view.toggle(),
            // What Telegram says can't be saved isn't handed to an app that
            // can save it.
            KeyCode::Char('o') if view.cant_copy.is_some() => {
                self.status = Some(
                    lang::t("This video message can't be saved, so it plays only here").into(),
                );
            }
            KeyCode::Char('o') => {
                let file = view.file.clone();
                self.video_view = None;
                self.open_target(Target::File(file));
            }
            KeyCode::Enter | KeyCode::Esc | KeyCode::Char('q') => self.video_view = None,
            _ => {}
        }
    }

    /// Word from the video decoder: a frame, the end (each plays once), or
    /// why it can't play — then the player closes. The tag says whose word
    /// it is. The first frame shown while someone's there tells the sender.
    fn on_video(&mut self, event: VideoEvent) {
        let present = self.present();
        if event.tag == crate::video::TAG_INLINE {
            let Some(inline) = self.inline_video.as_mut() else {
                return;
            };
            match inline.on_event(event) {
                Err(why) => {
                    self.status = Some(format!(
                        "{}{why}",
                        lang::t("Can't play this video message: ")
                    ));
                    self.inline_video = None;
                }
                Ok(()) if present && inline.tell_now() => {
                    let (chat_id, id) = (inline.chat_id, inline.message_id);
                    self.played_video(chat_id, id);
                }
                Ok(()) => {}
            }
            return;
        }
        let Some(view) = self.video_view.as_mut() else {
            return;
        };
        if let Err(why) = view.on_event(event) {
            self.status = Some(format!(
                "{}{why}",
                lang::t("Can't play this video message: ")
            ));
            self.video_view = None;
            return;
        }
        let tell = (present && view.tell_now()).then_some((view.chat_id, view.message_id));
        // Played out: it plays once, then the chat is back.
        if view.finished() {
            self.video_view = None;
        }
        if let Some((chat_id, id)) = tell {
            self.played_video(chat_id, id);
        }
    }

    /// Video message `message_id` of chat `chat_id` shows playing to
    /// someone: its sender sees it was, as in Telegram's apps.
    fn played_video(&mut self, chat_id: i64, message_id: i64) {
        self.tg.open_content(chat_id, message_id);
        for open in self.shown_of(chat_id) {
            open.set_opened(message_id);
        }
    }

    /// `O` on a message: its file shows in the file manager, picked where
    /// the manager takes the hint. Downloads it first if it isn't here yet.
    fn reveal_selected_file(&mut self) {
        let Some(open) = self.focused() else {
            return;
        };
        let msg = open.cursor_id().and_then(|id| open.messages.get(&id));
        let Some((msg, file)) = msg.and_then(|m| Some((m, openable_file(m)?.clone()))) else {
            self.status = Some(lang::t("No file in this message").into());
            return;
        };
        // Shown, it can be copied out of the file manager.
        if let Some(why) = crate::viewer::cant_copy(msg) {
            self.status = Some(why.into());
            return;
        }
        // TDLib answers at once if the file is already downloaded.
        if self.revealing.insert(file.id) {
            self.tg.download(file.id);
            self.status = Some(lang::t("Downloading to show in the file manager…").into());
        }
    }

    /// A file finished downloading for `O`. The file manager takes the keys
    /// as it comes up: not while they're going into a message or a popup.
    fn reveal_downloaded(&mut self, path: &str) {
        // The media browser has an `O` of its own, and stays up under it.
        let browser = self.media_menu.take();
        let busy = self.busy();
        self.media_menu = browser;
        if busy {
            self.status = Some(lang::f(
                "{name} downloaded: press O on it again to show it",
                &[("name", &file_name(path))],
            ));
            return;
        }
        if self.over_ssh {
            self.say_on_the_server(path);
            return;
        }
        if let Some(tell) = self.reveal_tx.clone() {
            let path = path.to_string();
            std::thread::spawn(move || tell.send(reveal_in_file_manager(&path)));
        }
    }

    /// Where a file is on the server, for one opened or shown over SSH.
    fn say_on_the_server(&mut self, path: &str) {
        self.status = Some(lang::f(
            "Over SSH, it's on the server: {path}",
            &[("path", &one_line(path))],
        ));
    }

    fn on_revealed(&mut self, shown: std::io::Result<()>) {
        self.status = Some(match shown {
            Ok(()) => lang::t("Shown in the file manager").into(),
            Err(e) => lang::f(
                "Couldn't show it in the file manager: {error}",
                &[("error", &e)],
            ),
        });
    }

    /// Plays voice message `message_id` of chat `chat_id`, in the chat or
    /// its comments, or pauses it if it's the one playing.
    fn play_voice(&mut self, chat_id: i64, message_id: i64, file_id: i32) {
        let Some(open) = self.showing(chat_id) else {
            return;
        };
        if self.over_ssh {
            self.status = Some(lang::t("Over SSH, voice messages would play on the server").into());
            return;
        }
        if self.player.is_on(open.chat_id, message_id) {
            self.player.toggle();
            return;
        }
        // Not downloaded only to be refused.
        let size = open
            .messages
            .get(&message_id)
            .and_then(|m| m.voice.as_ref())
            .map_or(0, |v| v.size);
        if size > crate::voice::MAX_FILE {
            self.status = Some(lang::t("Can't play this voice message: it's too long").into());
            return;
        }
        // Decided now, while it's surely loaded: it may not be once it plays.
        let tell = open.tells(message_id);
        self.player.play(open.chat_id, message_id, file_id, tell);
        // TDLib answers at once if it's downloaded already.
        self.tg.download(file_id);
    }

    /// Opens a link in the browser, asking first if its words say something
    /// other than where it goes.
    fn open_link_outside(&mut self, link: Link) {
        match link {
            Link {
                url,
                disguise: Some(shown),
            } => {
                // Each label is as wide as the site's, so what follows lines up.
                let (said, address) = (lang::t("The text says: "), lang::t("Full address:  "));
                let site = link_host(&url).map(Site::link);
                let mut confirm = Confirm::new(
                    lang::t("Open this link?"),
                    vec![format!("{said}{shown}"), format!("{address}{url}")],
                    Confirmed::OpenLink(url),
                );
                confirm.site = site;
                self.confirm = Some(confirm);
            }
            link => {
                self.open_externally(Outside::Link(&link.url));
            }
        }
    }

    /// A file finished downloading for Enter: opened at once if it's a
    /// type that can't run code, else only after a `y`.
    fn open_downloaded(&mut self, path: String) {
        mark_downloaded(&path);
        if safe_to_open(&path) {
            self.open_externally(Outside::File(&path));
            return;
        }
        let name = file_name(&path);
        // A slow download can finish while you're busy with something else:
        // a warning popping up then would take keys meant for that.
        if self.busy() {
            self.status = Some(lang::f(
                "{name} downloaded: press Enter on it again to open it",
                &[("name", &name)],
            ));
            return;
        }
        self.confirm = Some(Confirm::new(
            format!("{} {name}?", lang::t("Open")),
            vec![
                lang::t("Files like this can run programs on your computer.").into(),
                lang::t("Only open it if you trust whoever sent it.").into(),
            ],
            Confirmed::OpenFile(path),
        ));
    }

    /// A popup, a prompt or a box to write in is taking keys. The comments
    /// are the same pane in a popup as beside the chat: what has their keys
    /// is what's over them.
    fn busy(&self) -> bool {
        self.over_comments() || self.focus.is_insert()
    }

    /// The toast slides in and out. Not where sixel or iTerm2 pictures may
    /// be under it: a picture's cells uncovered a frame at a time would
    /// send it to the terminal again each frame, over the toast.
    pub fn slides_toast(&self) -> bool {
        self.settings.animations && !self.images.paints_over()
    }

    /// A popup, a prompt or resize mode takes keys before the panes.
    pub fn over_panes(&self) -> bool {
        self.comments_popup() || self.over_comments()
    }

    /// A popup other than the comments', a prompt or resize mode takes keys
    /// before the panes and the comments.
    fn over_comments(&self) -> bool {
        self.popup_over_comments() || self.prompt.is_some() || self.resizing.is_some()
    }

    /// A popup is up over the panes, taking keys first. Every popup is in
    /// this list and closes in [`App::close_popups`], so nothing that asks
    /// whether one is up can miss one.
    pub fn popup_open(&self) -> bool {
        self.comments_popup() || self.popup_over_comments()
    }

    /// Where the comments' pictures are on screen: their post, whether in
    /// a popup, and whether the post over them there has the keys, which
    /// makes its box bigger; `None` out of sight.
    pub fn comments_shown(&self) -> Option<((i64, i64), bool, bool)> {
        let comments = self.comments.as_ref()?;
        let popup = self.comments_popup();
        (comments.beside || popup).then_some((comments.post, popup, self.reading_post()))
    }

    /// The comments are a popup over the chat: they have the keys, and the
    /// window has no room for them beside it, or the settings want one.
    pub fn comments_popup(&self) -> bool {
        self.focus.in_comments() && self.comments.as_ref().is_some_and(|c| !c.beside)
    }

    /// The comments' popup shows their post over them, for Tab to give the
    /// keys to: once it was seen loaded ([`crate::comments::Comments::about`]).
    pub fn post_over_comments(&self) -> bool {
        self.comments_popup() && self.comments.as_ref().is_some_and(|c| c.about.is_some())
    }

    /// The keys are on the post over the comments' popup, which only it
    /// shows ([`crate::comments::Comments::on_post`]): they scroll it.
    pub fn reading_post(&self) -> bool {
        self.focus == Focus::Comments
            && self.post_over_comments()
            && self.comments.as_ref().is_some_and(|c| c.on_post)
    }

    /// A popup other than the comments' is up, over them if they're one.
    pub fn popup_over_comments(&self) -> bool {
        self.confirm.is_some()
            || self.notice.is_some()
            || self.settings_menu.is_some()
            || self.picker.is_some()
            || self.menu.is_some()
            || self.delete_menu.is_some()
            || self.react_menu.is_some()
            || self.vote_menu.is_some()
            || self.button_menu.is_some()
            || self.pin_menu.is_some()
            || self.pinned_menu.is_some()
            || self.scheduled_menu.is_some()
            || self.media_menu.is_some()
            || self.timer_menu.is_some()
            || self.key_view.is_some()
            || self.photo_view.is_some()
            || self.video_view.is_some()
            || self.chat_info.is_some()
            || self.seen.is_some()
            || self.text_select.is_some()
            || self.who_reacted.is_some()
    }

    /// `false` if nothing could be started to open it, which is then said.
    /// Over SSH this computer is the server: a link goes to the clipboard
    /// of the one you're at, through the terminal, and a file stays put.
    fn open_externally(&mut self, outside: Outside) -> bool {
        let (Outside::Link(target) | Outside::File(target)) = outside;
        if self.over_ssh {
            let Outside::Link(url) = outside else {
                self.say_on_the_server(target);
                return false;
            };
            return match self.clipboard.copy_text(url) {
                Ok(_) => {
                    self.show_toast(lang::t("Link copied: open it on your computer"), url);
                    true
                }
                Err(e) => {
                    self.status = Some(format!("{}{e}", lang::t("Couldn't copy: ")));
                    false
                }
            };
        }
        let opened = open_externally(target);
        if let Err(e) = &opened {
            self.status = Some(format!("{}{e}", lang::t("Couldn't open it: ")));
        }
        opened.is_ok()
    }

    /// The confirmation takes all keys while it's up. Only `y` goes ahead, so
    /// an Enter pressed out of habit can't.
    fn on_confirm_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('y')
                if self
                    .confirm
                    .as_ref()
                    .is_some_and(|c| c.shown.elapsed() >= CONFIRM_GRACE && !c.cut) =>
            {
                self.check_scheduled_confirm();
                // The list on its way may have more that would go out with it.
                let sends = |c: &Confirm| matches!(c.action, Confirmed::SendScheduled { .. });
                if self.confirm.as_ref().is_some_and(sends)
                    && self.scheduled_menu.as_ref().is_some_and(|m| m.waiting)
                {
                    self.status =
                        Some(lang::t("The list is loading again: press y in a moment").into());
                    return;
                }
                if let Some(confirm) = self.confirm.take() {
                    match confirm.action {
                        Confirmed::OpenFile(path) => {
                            self.open_externally(Outside::File(&path));
                        }
                        Confirmed::OpenLink(url) => {
                            self.open_externally(Outside::Link(&url));
                        }
                        // In the pane it was asked in, if it still has the keys.
                        Confirmed::Edit { chat_id, id, text } => {
                            if self.focused().is_some_and(|o| o.chat_id == chat_id) {
                                self.start_edit(id, text);
                            }
                        }
                        Confirmed::Join { chat_id, .. } => self.tg.join_chat(chat_id),
                        Confirmed::Leave(chat_id) => self.tg.leave_chat(chat_id),
                        Confirmed::ReadChat { chat_id, topic } => {
                            // Asked again: what it said may have changed.
                            if let Some(why) = self.cant_read(chat_id, topic) {
                                self.status = Some(why);
                            } else {
                                self.mark_chat_read(chat_id, topic);
                                self.move_past_read(chat_id);
                            }
                        }
                        Confirmed::ReadForum { chat_id } => {
                            self.read_forum(chat_id);
                            self.move_past_read(chat_id);
                        }
                        Confirmed::Logout => self.log_out(),
                        Confirmed::StartSecret { user_id, with } => {
                            let request = format!("{} {with}", lang::t("a secret chat with"));
                            self.finding = Some(Finding::new(&request));
                            self.tg.start_secret_chat(user_id, request);
                        }
                        Confirmed::EndSecret { chat_id, secret_id } => {
                            // One the other side ended can't be closed again.
                            let open = self
                                .chats
                                .secret(chat_id)
                                .is_some_and(|s| s.state != SecretState::Closed);
                            self.forget_draft(chat_id);
                            self.tg.end_secret_chat(chat_id, secret_id, open)
                        }
                        Confirmed::JoinLink { link, request, .. } => {
                            self.finding = Some(Finding::new(&request));
                            self.tg.join_by_link(link, request);
                        }
                        Confirmed::UseProxy(link) => self.set_proxy(&link),
                        Confirmed::NoProxy => self.set_proxy(""),
                        Confirmed::Voice {
                            chat_id,
                            topic,
                            take,
                        } => self.send_voice(chat_id, topic, take),
                        Confirmed::OpenWebApp {
                            chat_id,
                            topic,
                            bot,
                            url,
                        } => {
                            // It may have been restricted while this asked.
                            if let Some(why) = self.chats.restriction(bot) {
                                self.status = Some(why.into());
                                return;
                            }
                            let since = SystemTime::now();
                            self.opening_web_app = Some(since);
                            self.tg.open_web_app(chat_id, topic, bot, url, since);
                        }
                        Confirmed::CancelScheduled { chat_id, row } => {
                            self.tg.delete_message(chat_id, row.id, true)
                        }
                        Confirmed::SendScheduled { chat_id, row, .. } => {
                            self.tg.send_scheduled_now(chat_id, row.id);
                            self.sending_scheduled.push((chat_id, row));
                            self.status = Some(lang::t("Sending…").into());
                        }
                    }
                }
            }
            KeyCode::Char('n' | 'q') | KeyCode::Esc => self.confirm = None,
            _ => {}
        }
    }

    /// `y`: copies what's in the message under the cursor, like Telegram's
    /// Copy. With links or media as well as text, a menu asks which.
    fn copy_selected(&mut self) {
        let Some(open) = self.focused() else {
            return;
        };
        let Some(msg) = open.cursor_id().and_then(|id| open.messages.get(&id)) else {
            return;
        };
        // In an album, the caption and its links are on the photo sent with
        // it, which may not be the one under the cursor.
        let Some((_, captioned)) = open.caption_holder() else {
            return;
        };
        if let Some(why) = viewer::cant_copy(msg).or_else(|| viewer::cant_copy(captioned)) {
            // `Y` still copies a link to it, as Telegram's apps let one be.
            let linked = msg.destruct.is_none()
                && captioned.destruct.is_none()
                && self.chats.has_message_links(open.chat_id);
            self.status = Some(match linked {
                true => lang::f("{why}: Y copies a link to it", &[("why", &why)]),
                false => why.into(),
            });
            return;
        }
        let mut targets = Vec::new();
        if !captioned.source_text.is_empty() {
            targets.push(Target::Text(captioned.source_text.clone()));
        }
        targets.extend(captioned.links.iter().cloned().map(Target::Link));
        targets.extend(
            msg.file
                .clone()
                .filter(|_| !opens_once(msg))
                .map(Target::File),
        );
        match targets.len() {
            0 => self.status = Some(lang::t("Nothing to copy in this message").into()),
            1 => self.copy_target(targets.remove(0)),
            _ => {
                self.menu = Some(PickMenu {
                    action: MenuAction::Copy,
                    targets,
                    selected: 0,
                })
            }
        }
    }

    /// `Y`: asks Telegram for a link to the message under the cursor, to
    /// copy once it comes. A public chat's opens in any browser; others'
    /// open in Telegram's apps, for people in the chat.
    fn copy_message_link(&mut self) {
        let Some(open) = self.focused() else {
            return;
        };
        let Some(id) = open.cursor_id() else {
            return;
        };
        if self.chats.is_secret(open.chat_id) {
            self.status = Some(lang::t("Messages in secret chats have no links").into());
            return;
        }
        let unsent = match open.messages.get(&id).map(|m| &m.state) {
            Some(SendState::Pending) => Some(lang::t("Wait until it's sent")),
            Some(SendState::Failed { .. }) => Some(lang::t("This message wasn't sent")),
            _ => None,
        };
        if let Some(why) = unsent {
            self.status = Some(why.into());
            return;
        }
        let chat_id = open.chat_id;
        self.drop_copies_on_their_way();
        self.linking = Some((chat_id, id));
        self.tg.message_link(chat_id, id);
    }

    /// The link `Y` asked for: copied if it's still the one wanted.
    fn on_message_link(&mut self, chat_id: i64, message_id: i64, link: Result<String, String>) {
        if self.linking != Some((chat_id, message_id)) {
            return;
        }
        self.linking = None;
        match link {
            Ok(link) => self.copy_target(Target::Text(link)),
            Err(why) => {
                self.status = Some(format!("{}{why}", lang::t("No link to this message: ")));
            }
        }
    }

    /// Every pane of messages shown: the chat open, and the comments.
    fn shown(&mut self) -> impl Iterator<Item = &mut OpenChat> {
        let comments = self.comments.as_mut().and_then(|c| c.pane_mut());
        self.open.as_mut().into_iter().chain(comments)
    }

    /// Where chat `chat_id`'s messages are shown: the chat open, and the
    /// comments beside it, which are messages of the discussion group.
    fn shown_of(&mut self, chat_id: i64) -> impl Iterator<Item = &mut OpenChat> {
        self.shown().filter(move |o| o.chat_id == chat_id)
    }

    /// What the replies shown answer, where it isn't loaded: asked of TDLib
    /// once each, after the frame that showed them.
    fn ask_replied(&mut self) {
        let comments = self.comments.as_mut().map(|c| &mut c.open);
        for open in self.open.as_mut().into_iter().chain(comments) {
            for id in open.missing_replied() {
                self.tg.get_replied_message(open.chat_id, id);
            }
        }
    }

    /// `c`: a channel post's comments, in a pane beside its messages, once
    /// TDLib says where they are. The keys go there.
    fn open_comments(&mut self) {
        let Some(open) = &self.open else {
            return;
        };
        // In an album, the count is on whichever photo Telegram gave it.
        let Some(id) = open.commented() else {
            self.status = Some(lang::t("Only channel posts that take comments have them").into());
            return;
        };
        let post = (open.chat_id, id);
        if self.comments.as_ref().is_some_and(|c| c.post == post) {
            self.focus = Focus::Comments;
            // Their first page failed: it's asked for again.
            if self
                .comments
                .as_ref()
                .is_some_and(|c| c.thread.is_some() && c.open.messages.is_empty())
            {
                self.load_older_messages(Pane::Comments);
            }
            return;
        }
        // Another post's go, but not their group, which may be this one's.
        let kept = (self.comments.as_mut()).and_then(|c| c.group().inspect(|_| c.forget_group()));
        self.close_comments();
        self.focus = Focus::Comments;
        let beside = !self.settings.comments_in_popup;
        let mut comments = crate::comments::Comments::new(post, beside);
        comments.kept = kept;
        self.comments = Some(comments);
        self.tg.comment_thread(post.0, post.1);
    }

    /// The keys go back to the post's messages, and TDLib stops sending
    /// what happens in their group, which `on_comment_thread` asked for.
    fn close_comments(&mut self) {
        let comments = self.comments.take();
        // What's written in their box waits for `c` on their post again.
        if let Some(c) = comments.as_ref().filter(|c| c.thread.is_some()) {
            match c.open.written().0 {
                text if text.is_empty() || c.gone => self.comment_drafts.remove(&c.post),
                text => {
                    self.status = Some(
                        lang::t("What you wrote in the comments waits for c on their post").into(),
                    );
                    self.comment_drafts.insert(c.post, text)
                }
            };
        }
        // Nothing of theirs plays on with no bubble left to pause it from.
        if (comments.as_ref()).is_some_and(|c| self.player.playback(c.open.chat_id).is_some()) {
            self.player.stop();
        }
        if let Some(group) = comments.and_then(|c| c.group()) {
            self.tg.close_chat(group);
        }
        // A link coming after they closed would replace what was copied since.
        if self
            .linking
            .is_some_and(|(chat, _)| self.showing(chat).is_none())
        {
            self.linking = None;
        }
        if self.focus.in_comments() {
            // What's over them was opened from them; the files of an `a`
            // would go into the chat's composer.
            self.close_pane_popups();
            self.prompt.take_if(|p| p.kind == PromptKind::Attach);
            self.focus = Focus::Messages;
        }
    }

    /// The keys are in comments TDLib hasn't placed yet ([`Comments::pane`]),
    /// which it says: nothing can be written, attached or pasted there.
    fn comments_unplaced(&mut self) -> bool {
        let unplaced =
            self.in_comments() && self.comments.as_ref().is_some_and(|c| c.thread.is_none());
        if unplaced {
            self.status = Some(lang::t("Still asking Telegram where the comments are").into());
        }
        unplaced
    }

    /// The keys are in comments whose post was deleted ([`App::post_gone`]):
    /// nothing more goes out from their box, not even that you're typing.
    fn in_gone_comments(&self) -> bool {
        self.in_comments() && self.comments.as_ref().is_some_and(|c| c.gone)
    }

    /// [`App::in_gone_comments`], which it says.
    fn refused_post_gone(&mut self) -> bool {
        let gone = self.in_gone_comments();
        if gone {
            self.status = Some(lang::t("Its post was deleted: Esc closes the comments").into());
        }
        gone
    }

    /// Their post was deleted. Not while you write in their box: what you
    /// type would land in the chat as commands. They close as you leave it.
    fn post_gone(&mut self) {
        let Some(comments) = self.comments.as_mut() else {
            return;
        };
        comments.gone = true;
        match self.focus == Focus::CommentInput {
            true => {
                self.set_typing(false);
                self.status = Some(lang::t("Its post was deleted: Esc closes the comments").into())
            }
            false => self.close_comments(),
        }
    }

    /// Where the comments `c` asked for are: their newest page is asked for.
    fn on_comment_thread(
        &mut self,
        chat_id: i64,
        message_id: i64,
        thread: Result<(i64, i64), String>,
    ) {
        let Some(comments) = self
            .comments
            .as_mut()
            .filter(|c| c.post == (chat_id, message_id) && c.thread.is_none())
        else {
            return;
        };
        match thread {
            Ok((group, thread_id)) => {
                let kept = comments.kept.take();
                comments.found(group, thread_id);
                if let Some(text) = self.comment_drafts.remove(&comments.post) {
                    comments.open.composer.insert_str(text);
                }
                // TDLib sends what happens in a group you're not in, as new
                // comments, only while it's open.
                if kept != Some(group) {
                    if let Some(kept) = kept {
                        self.tg.close_chat(kept);
                    }
                    self.tg.open_chat(group);
                }
                self.load(Pane::Comments, Page::Latest);
            }
            Err(why) => {
                self.close_comments();
                self.status = Some(lang::f("No comments: {why}", &[("why", &why)]));
            }
        }
    }

    /// A message Telegram refused goes back where it was written, if that's
    /// still open and empty there, as it was before Telegram answered.
    fn give_back(&mut self, place: (i64, Option<Topic>), unsent: Unsent, why: &str) {
        // Listed again, by what's there now: they go only on another Enter.
        let files: Vec<Attachment> = (unsent.files.iter())
            .filter_map(|f| self.clipboard.attachment(Path::new(f)).ok())
            .collect();
        let missing = unsent.files.len() - files.len();
        let empty = |o: &OpenChat| o.composer.is_empty() && o.attachments.is_empty();
        let written = (self.shown_of(place.0))
            .find(|o| o.destination() == place && empty(o) && o.editing.is_none());
        let given = written.map(|open| {
            open.composer.insert_str(unsent.text);
            open.attachments.extend(files);
            open.as_files = unsent.as_files && !open.attachments.is_empty();
            // Answering it again only if it's still there, and nothing else was picked.
            if open.reply.is_none()
                && let Some(id) = unsent.reply_to
                && let Some(msg) = open.messages.get(&id)
            {
                open.reply = Some(Replied::new(id, msg));
            }
        });
        let given = given.is_some();
        self.status = Some(match given {
            true if missing > 0 => lang::n(
                missing as i64,
                "Not sent ({why}): it's back where you wrote it, but for {n} file that's gone",
                "Not sent ({why}): it's back where you wrote it, but for {n} files that are gone",
                &[("why", &why)],
            ),
            true => lang::f(
                "Not sent ({why}): it's back where you wrote it",
                &[("why", &why)],
            ),
            false => format!("{}{why}", lang::t("Message not sent: ")),
        });
    }

    /// A message's id changed, as it does once it's sent: what's open about
    /// it stays about it, so an edit or a deletion still closes it.
    fn renumber(&mut self, chat_id: i64, old_id: i64, id: i64) {
        let select = self.text_select.as_mut();
        let photo = self.photo_view.as_mut();
        let video = self.video_view.as_mut();
        let inline = self.inline_video.as_mut();
        let scheduled = self.confirm.as_mut().and_then(|c| c.action.scheduled());
        let open = [
            scheduled.map(|(chat, row)| (chat, &mut row.id)),
            select.map(|s| (s.chat_id, &mut s.message_id)),
            photo.map(|p| (p.chat_id, &mut p.message_id)),
            video.map(|v| (v.chat_id, &mut v.message_id)),
            inline.map(|i| (i.chat_id, &mut i.message_id)),
        ];
        for (chat, message) in open.into_iter().flatten() {
            if (chat, *message) == (chat_id, old_id) {
                *message = id;
            }
        }
        if let Some(menu) = self.scheduled_menu.as_mut() {
            menu.renumber(chat_id, old_id, id);
        }
    }

    /// `v`: the text of the message under the cursor in a popup, to select
    /// part of it with vim's motions and copy that. In an album, the photo
    /// sent with the caption, as for `e`.
    fn open_text_select(&mut self) {
        let Some(open) = self.focused_mut() else {
            return;
        };
        let Some((id, msg)) = open.caption_holder() else {
            return;
        };
        if let Some(why) = viewer::cant_copy(msg) {
            self.status = Some(why.into());
            return;
        }
        if msg.source_text.is_empty() {
            self.status = Some(lang::t("No text to select in this message").into());
            return;
        }
        let select = TextSelect::new(open.chat_id, id, msg.source_text.clone());
        // It's all there to read in the popup, spoilers too.
        open.reveal_spoilers(id);
        self.text_select = Some(select);
    }

    /// The `v` popup: vim's motions move the cursor, `v` starts or drops a
    /// selection, and `y` copies it and closes the popup.
    fn on_select_key(&mut self, key: KeyEvent, ctrl: bool) {
        let Some(select) = self.text_select.as_mut() else {
            return;
        };
        if let Some(motion) = select::motion(key.code, ctrl) {
            select.go(motion);
            return;
        }
        match key.code {
            _ if ctrl => {}
            KeyCode::Char('v') => select.toggle(),
            KeyCode::Esc if select.selecting() => select.cancel(),
            KeyCode::Esc | KeyCode::Char('q') => self.text_select = None,
            KeyCode::Char('y') => match select.selected() {
                Some(text) => {
                    self.text_select = None;
                    self.copy_target(Target::Text(text));
                }
                None => {
                    self.status = Some(lang::t("Nothing selected: v starts a selection").into())
                }
            },
            _ => {}
        }
    }

    /// A new copy: one still on its way, a link `Y` asked for or a file
    /// downloading or decoding, would replace it once it came.
    fn drop_copies_on_their_way(&mut self) {
        self.linking = None;
        self.copying.clear();
        self.copies += 1;
    }

    /// Text and links are copied at once. Media is downloaded first (TDLib
    /// answers at once if it already is), then copied by `copy_downloaded`.
    fn copy_target(&mut self, target: Target) {
        self.drop_copies_on_their_way();
        let text = match target {
            Target::Text(text) => text,
            Target::Link(link) => link.url,
            Target::File(file) | Target::Photo { file, .. } | Target::Video { file, .. } => {
                // Only text gets through the terminal to the user's own
                // computer.
                if self.clipboard.remote {
                    self.status = Some(
                        lang::t("Over SSH, only text reaches your computer's clipboard").into(),
                    );
                    return;
                }
                let id = file.id;
                if self.copying.insert(id, file).is_none() {
                    self.tg.download(id);
                }
                return;
            }
            // Only ever played.
            Target::Voice { .. } => return,
        };
        match self.clipboard.copy_text(&text) {
            Ok(Copied::System) => self.show_toast(lang::t("Copied"), &text),
            Ok(Copied::Terminal) => {
                self.show_toast(lang::t("Sent to the terminal's clipboard"), &text)
            }
            Err(e) => self.status = Some(format!("{}{e}", lang::t("Couldn't copy: "))),
        }
    }

    /// Photos are copied as images, after decoding off the UI thread; other
    /// files as files, so pasting attaches them.
    fn copy_downloaded(&mut self, file: MediaFile, path: &str) {
        if file.photo {
            self.clipboard
                .decode_image(path.to_string(), file.label, self.copies);
            return;
        }
        match self.clipboard.copy_file(Path::new(path)) {
            Ok(()) => self.show_toast(lang::t("Copied"), &file.label),
            Err(e) => self.status = Some(format!("{}{e}", lang::t("Couldn't copy: "))),
        }
    }

    /// Word from the voice message playing.
    fn on_voice(&mut self, event: VoiceEvent) {
        if let Some(why) = event.ring_failed() {
            self.status = Some(format!(
                "{}{why}",
                lang::t("Can't play the sound for new messages: ")
            ));
            return;
        }
        let Some(news) = self.player.on_event(event) else {
            return;
        };
        match news.happened {
            // As in Telegram's apps, the sender sees it was played once it
            // is, and one that self-destructs once played starts its timer;
            // even if it's no longer loaded, so it can't be played again
            // unannounced.
            Happened::Started if news.tell => {
                self.tg.open_content(news.chat_id, news.message_id);
                for open in self.shown_of(news.chat_id) {
                    open.set_opened(news.message_id);
                    open.start_timer(news.message_id, SystemTime::now());
                }
            }
            Happened::Started | Happened::Ended => {}
            Happened::Failed(why) => {
                self.status = Some(format!(
                    "{}{why}",
                    lang::t("Can't play this voice message: ")
                ));
            }
        }
    }

    fn on_clipboard(&mut self, event: ClipboardEvent) {
        match event {
            ClipboardEvent::Decoded(decoded) => self.on_decoded(decoded),
            ClipboardEvent::Pasted(pasted) => self.on_pasted(pasted),
        }
    }

    /// Whether files can go with the next message: a chat is open, and its
    /// composer isn't editing a message, which can't take any. Says why not
    /// in the status bar.
    fn can_attach(&mut self) -> bool {
        if self.comments_unplaced() {
            return false;
        }
        match self.focused() {
            None => false,
            Some(open) if open.editing.is_some() => {
                self.status = Some(lang::t("Files can't be added to an edit").into());
                false
            }
            Some(_) => true,
        }
    }

    /// Adds files to the next message and goes to Insert mode for the
    /// caption. `pasted` is the paste they came from, for Ctrl-z. Files that
    /// can't be sent are left out, and the status bar says why. Returns how
    /// many were added.
    fn attach(&mut self, paths: Vec<PathBuf>, pasted: Option<String>) -> usize {
        if !self.can_attach() {
            return 0;
        }
        let (writing, here) = (self.writing(), self.focused_pane());
        let Some(open) = pane_of(&mut self.open, &mut self.comments, here) else {
            return 0;
        };
        let mut added = 0;
        for path in paths {
            match self.clipboard.attachment(&path) {
                Ok(attachment) => {
                    open.attachments.push(attachment);
                    added += 1;
                }
                Err(e) => self.status = Some(e),
            }
        }
        if added == 0 {
            return 0;
        }
        open.dropped = pasted.map(|text| Dropped { text, count: added });
        self.focus = writing;
        added
    }

    /// A paste into the chat (Cmd-V, or files dropped on the window). Paths
    /// to files are attached, which Ctrl-z undoes; other text is typed in
    /// Insert mode. While editing, it's all text.
    fn on_paste(&mut self, text: String) {
        let editing = self.focused().is_some_and(|o| o.editing.is_some());
        if !editing && let Some(paths) = attach::pasted_paths(&text) {
            self.attach(paths, Some(text));
            return;
        }
        // In a secret chat, a paste meant for the message isn't sent to
        // Telegram's servers as a sticker search: it goes in the message.
        let writing = self.focus.is_insert();
        if writing
            && self
                .focused()
                .is_some_and(|o| self.chats.is_secret(o.chat_id))
        {
            self.stickers = None;
        }
        if writing && let Some(panel) = self.stickers.as_mut() {
            // Into the sticker search: pasting an emoji is a quick way to
            // find stickers for it.
            let before = panel.search_query();
            let line = text::flat(&text);
            panel.edit_query(|q| q.push_str(&line));
            self.find_stickers(before);
            return;
        }
        if writing {
            self.edit_composer(|c| c.insert_str(text.replace('\r', "")));
        }
    }

    /// `p` and Ctrl-v: what's on the system clipboard goes in the message,
    /// once it's been read off the UI thread (`on_pasted`).
    fn paste_clipboard(&mut self) {
        if self.comments_unplaced() {
            return;
        }
        let Some(open) = self.focused() else {
            return;
        };
        // Over SSH the system clipboard is the other computer's. The
        // terminal's own paste brings the user's, as a bracketed paste.
        if self.clipboard.remote {
            self.status = Some(
                lang::t("Over SSH, paste with your terminal's own paste key: the clipboard here is the other computer's")
                .into(),
            );
            return;
        }
        self.clipboard.paste(open.destination());
        self.pasting = true;
    }

    fn on_pasted(&mut self, pasted: Pasted) {
        self.pasting = false;
        // Not into another chat, topic or comments than it was meant for.
        if self
            .focused()
            .is_none_or(|o| o.destination() != pasted.place)
        {
            return;
        }
        // Nor into Insert mode once the keys went to the chats or topics,
        // where an Enter meant to open one would send it.
        if !self.in_pane() {
            self.status =
                Some(lang::t("The paste came after you left the messages: p pastes again").into());
            return;
        }
        // Nor under a popup or a prompt, out of sight or taking the Enter.
        if self.over_comments() {
            self.status = Some(
                lang::t("The paste came while something else was open: p pastes again").into(),
            );
            return;
        }
        match pasted.content {
            Ok(Paste::Files(paths)) => {
                // Copied files have absolute paths; anything else would be
                // looked for wherever tuigram was started.
                let (paths, relative): (Vec<_>, Vec<_>) =
                    paths.into_iter().partition(|p| p.is_absolute());
                if !relative.is_empty() {
                    self.status =
                        Some(lang::t("Copied files without a full path were left out").into());
                }
                self.attach(paths, None);
            }
            Ok(Paste::Image(path)) => {
                self.attach(vec![path], None);
            }
            Ok(Paste::Text(text)) => {
                self.focus = self.writing();
                self.on_paste(text);
            }
            Err(e) => self.status = Some(e),
        }
    }

    /// Ctrl-t: the attached photos go as files, uncompressed and with their
    /// names, or back to photos.
    fn toggle_as_files(&mut self) {
        let here = self.focused_pane();
        let Some(open) = pane_of(&mut self.open, &mut self.comments, here) else {
            return;
        };
        if open.attachments.iter().any(|a| a.kind.is_photo()) {
            open.as_files = !open.as_files;
        } else if !open.attachments.is_empty() {
            self.status =
                Some(lang::t("These go as files already: only photos can go either way").into());
        }
    }

    /// Ctrl-z: files a paste just attached go back to being the text that
    /// was pasted, for a path that was meant to be sent as words.
    fn undo_drop(&mut self) {
        let Some(text) = self.focused_mut().and_then(OpenChat::undo_drop) else {
            return;
        };
        self.edit_composer(|c| c.insert_str(text.replace('\r', "")));
    }

    fn on_decoded(&mut self, decoded: Decoded) {
        if decoded.copy != self.copies {
            return;
        }
        let result = decoded
            .image
            .and_then(|image| self.clipboard.copy_image(image).map_err(|e| e.to_string()));
        match result {
            Ok(()) => self.show_toast(lang::t("Copied"), &decoded.label),
            Err(e) => self.status = Some(format!("{}{e}", lang::t("Couldn't copy: "))),
        }
    }

    fn show_toast(&mut self, title: &str, detail: &str) {
        let now = Instant::now();
        // One already up stays where it is, rather than slide in again: in
        // place, or on its way out, from where it got to.
        let shown = self
            .toast
            .as_ref()
            .filter(|t| t.until > now)
            .map_or(now, |t| {
                let going = now.checked_sub(t.until - now).unwrap_or(t.shown);
                t.shown.max(going)
            });
        self.toast = Some(Toast {
            title: title.into(),
            detail: crate::messages::one_line(detail),
            shown,
            until: now + TOAST_TIME,
        });
    }

    /// The open menu takes all keys while it's up.
    fn on_menu_key(&mut self, key: KeyEvent) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        let last = menu.targets.len() - 1;
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => menu.selected = (menu.selected + 1).min(last),
            KeyCode::Char('k') | KeyCode::Up => menu.selected = menu.selected.saturating_sub(1),
            KeyCode::Enter | KeyCode::Char('l') => {
                let index = menu.selected;
                self.pick(index);
            }
            // 1-9 pick an item directly.
            KeyCode::Char(c @ '1'..='9') => {
                let index = c as usize - '1' as usize;
                if index <= last {
                    self.pick(index);
                }
            }
            KeyCode::Esc | KeyCode::Char('q' | 'h') => self.menu = None,
            _ => {}
        }
    }

    /// Opens or copies item `index` of the menu, and closes it.
    fn pick(&mut self, index: usize) {
        let Some(mut menu) = self.menu.take() else {
            return;
        };
        let target = menu.targets.swap_remove(index);
        match menu.action {
            MenuAction::Open => self.open_target(target),
            MenuAction::Copy => self.copy_target(target),
        }
    }

    /// Whether `/` in the `?` popup is taking what's typed: nothing is over
    /// the popup, which would take the keys first.
    pub fn searching_settings(&self) -> bool {
        self.settings_on_top() && (self.settings_menu.as_ref()).is_some_and(|m| m.query.is_some())
    }

    /// The `?` popup takes all keys while it's up. Tab (or h/l) switches
    /// between the shortcuts and the settings. On the settings, Enter or
    /// Space changes the one under the cursor and saves it at once. `/`
    /// searches both tabs; while it does, letters and Space are typed.
    fn on_settings_key(&mut self, key: KeyEvent, ctrl: bool) {
        let Some(menu) = self.settings_menu.as_mut() else {
            return;
        };
        let typed = menu.query.is_some() && !ctrl;
        let cancel = key.code == KeyCode::Esc || (ctrl && key.code == KeyCode::Char('c'));
        match (key.code, menu.query.as_mut()) {
            // Esc or Ctrl-c, or Backspace on an empty search, leaves the
            // search first.
            (_, Some(_)) if cancel => {
                menu.end_search();
                return;
            }
            (KeyCode::Backspace, Some(query)) => {
                if query.pop().is_none() {
                    menu.end_search();
                }
                self.settings_searched();
                return;
            }
            (KeyCode::Char('u' | 'w'), Some(query)) if ctrl => {
                query.clear();
                self.settings_searched();
                return;
            }
            (KeyCode::Char(c), Some(_)) if typed => {
                menu.search_for(c.encode_utf8(&mut [0; 4]));
                self.settings_searched();
                return;
            }
            // The popup's own keys are letters, which are typed here: with
            // Ctrl, only the moves below go on, not Ctrl-d, as Ctrl-u clears.
            (KeyCode::Char(c), Some(_)) if !matches!(c, 'n' | 'p') => return,
            (KeyCode::Char('/'), None) => {
                menu.query = Some(String::new());
                return;
            }
            _ => {}
        }
        let labels = ui::setting_labels(&self.sounds, &self.themes);
        let listed = menu.listed(&labels);
        let at = listed.iter().position(|&i| i == menu.selected);
        match key.code {
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Char('h' | 'l') => {
                menu.tab = match menu.tab {
                    HelpTab::Shortcuts => HelpTab::Settings,
                    HelpTab::Settings => HelpTab::Shortcuts,
                };
                return;
            }
            KeyCode::Enter | KeyCode::Char(' ') if menu.tab == HelpTab::Settings => {
                // Nothing found: the cursor's setting isn't on screen.
                if at.is_some() {
                    self.change_setting();
                }
                return;
            }
            KeyCode::Esc | KeyCode::Char('q' | '?') => {
                self.settings_menu = None;
                return;
            }
            _ => {}
        }
        let delta = match key.code {
            KeyCode::Char('j') | KeyCode::Down => 1,
            KeyCode::Char('k') | KeyCode::Up => -1,
            KeyCode::Char('n') if ctrl => 1,
            KeyCode::Char('p') if ctrl => -1,
            KeyCode::Char('d') if ctrl => HALF_PAGE,
            KeyCode::Char('u') if ctrl => -HALF_PAGE,
            KeyCode::Char('g') => isize::MIN,
            KeyCode::Char('G') => isize::MAX,
            _ => return,
        };
        match menu.tab {
            // Drawing stops it at the end of the list.
            HelpTab::Shortcuts => menu.scroll = menu.scroll.saturating_add_signed(delta),
            HelpTab::Settings => {
                if let Some(at) = at {
                    let to = at.saturating_add_signed(delta).min(listed.len() - 1);
                    menu.selected = listed[to];
                }
            }
        }
    }

    /// The `?` popup lists other rows now: the shortcuts show from the top,
    /// and the cursor goes to the first setting found, unless it's on one.
    fn settings_searched(&mut self) {
        let Some(menu) = self.settings_menu.as_mut() else {
            return;
        };
        menu.scroll = 0;
        let labels = ui::setting_labels(&self.sounds, &self.themes);
        let listed = menu.listed(&labels);
        if !listed.contains(&menu.selected)
            && let Some(&first) = listed.first()
        {
            menu.selected = first;
        }
    }

    /// Enter or Space on the settings tab: picks the theme under the cursor,
    /// or turns the setting under it on or off. Saved at once.
    fn change_setting(&mut self) {
        let Some(menu) = self.settings_menu.as_mut() else {
            return;
        };
        let settings = &mut self.settings;
        let themes = SettingsMenu::themes(&self.sounds);
        match menu.selected {
            i if i >= themes => {
                let Some(theme) = self.themes.list.get(i - themes) else {
                    return;
                };
                match &theme.colors {
                    Ok(colors) => {
                        self.colors = *colors;
                        settings.theme = theme.id.clone();
                    }
                    Err(e) => {
                        self.status = Some(format!("{}{e}", lang::t("Theme not used: ")));
                        return;
                    }
                }
            }
            i if i >= SettingsMenu::SOUNDS => match i
                .checked_sub(SettingsMenu::SOUNDS + 1)
                .and_then(|n| self.sounds.list.get(n))
            {
                // The first row: no sound.
                None => {
                    (self.sound, self.sound_stamp) = (None, None);
                    settings.notification_sound = None;
                }
                Some(sound) => match self.sounds.samples(&sound.id) {
                    Ok(samples) => {
                        // Played, to hear what it's like.
                        if self.over_ssh {
                            self.status = Some(
                                lang::t("Over SSH, tuigram plays no sound: it would play on the other computer")
                                .into(),
                            );
                        } else {
                            self.player.ring(Arc::clone(&samples));
                        }
                        self.sound_stamp = self.sounds.stamp(&sound.id);
                        self.sound = Some(samples);
                        settings.notification_sound = Some(sound.id.clone());
                    }
                    Err(e) => {
                        self.status = Some(format!("{}{e}", lang::t("Sound not used: ")));
                        return;
                    }
                },
            },
            i if i < SettingsMenu::NOTIFICATIONS => {
                let lang = crate::lang::Lang::ALL[i - SettingsMenu::LANGUAGE];
                settings.language = lang.code().into();
                crate::lang::set(lang);
                // Words of the language before would find nothing now.
                menu.end_search();
                // Their names and errors are worded as they're read.
                if let Some(dir) = self.themes.dir.clone() {
                    self.themes = Themes::load(&dir);
                }
                if let Some(dir) = self.sounds.dir.clone() {
                    self.sounds = Sounds::load(&dir);
                }
            }
            SettingsMenu::NOTIFICATIONS => {
                // Back on, they go out the way they did before, e.g. "bell".
                let on = match menu.saved_notifications {
                    Notifications::Off => Notifications::Auto,
                    saved => saved,
                };
                let next = match settings.notifications {
                    Notifications::Off => on,
                    _ => Notifications::Off,
                };
                self.set_notifications(next);
            }
            SettingsMenu::NOTIFY_TEXT => {
                settings.notification_text = settings.notification_text.next();
            }
            SettingsMenu::CHAT_GAPS => settings.chat_gaps = !settings.chat_gaps,
            SettingsMenu::UNREAD_FIRST => {
                settings.unread_first = !settings.unread_first;
                self.chats.set_unread_first(settings.unread_first);
            }
            SettingsMenu::LIST_RIGHT => {
                settings.chat_list_side = match settings.chat_list_side {
                    Side::Left => Side::Right,
                    Side::Right => Side::Left,
                };
            }
            SettingsMenu::BLOCK_GAPS => settings.block_gaps = !settings.block_gaps,
            SettingsMenu::VIDEO_SIZE => {
                settings.video_note_size = settings.video_note_size.next();
            }
            SettingsMenu::CORNERS => {
                // Picked for good either way: a terminal the guess got
                // wrong stays as the user set it.
                self.rounded = !self.rounded;
                settings.corners = match self.rounded {
                    true => Corners::Rounded,
                    false => Corners::Square,
                };
            }
            SettingsMenu::PILLS => settings.nerd_font = !settings.nerd_font,
            SettingsMenu::ANIMATIONS => {
                settings.animations = !settings.animations;
                // Nothing left moving to wake the run loop for.
                if !settings.animations {
                    self.motion.stop();
                }
            }
            SettingsMenu::AFTER_SEND => settings.normal_after_send = !settings.normal_after_send,
            SettingsMenu::WRAP_COMPOSER => settings.wrap_composer = !settings.wrap_composer,
            SettingsMenu::COMMENTS_POPUP => {
                settings.comments_in_popup = !settings.comments_in_popup;
            }
            SettingsMenu::SOUND_FOCUSED => {
                settings.sound_when_focused = !settings.sound_when_focused;
            }
            SettingsMenu::SECRET_CHATS => {
                settings.accept_secret_chats = !settings.accept_secret_chats;
                self.tg.accept_secret_chats(settings.accept_secret_chats);
            }
            _ => return,
        }
        if let Err(e) = self.settings.save(&self.settings_path) {
            self.status = Some(format!("{}{e:#}", lang::t("Settings not saved: ")));
        }
    }

    /// Takes effect at once; the settings popup saves it.
    fn set_notifications(&mut self, notifications: Notifications) {
        self.settings.notifications = notifications;
        self.notify_with = notifications.resolve(|name| std::env::var(name).ok());
        if notifications == Notifications::Off {
            self.notifier.clear();
        }
    }

    /// The page before the oldest message loaded in `pane`, or its newest
    /// page with none loaded, as one that failed.
    fn load_older_messages(&mut self, pane: Pane) {
        let Some(open) = self.pane_mut(pane) else {
            return;
        };
        if open.loading.is_some() || open.all_loaded {
            return;
        }
        let page = open.oldest_id().map_or(Page::Latest, Page::Older);
        self.load(pane, page);
    }

    /// Only needed after jumping to an old message, or once too many came
    /// in to take them all.
    fn load_newer_messages(&mut self, pane: Pane) {
        let Some(open) = self.pane_mut(pane) else {
            return;
        };
        if open.loading.is_some() || open.at_newest {
            return;
        }
        let Some(newest) = open.newest_id() else {
            return;
        };
        self.load(pane, Page::Newer(newest));
    }

    /// Asks for `page` of what `pane` shows, which the answer is then kept
    /// for ([`App::on_history`]).
    fn load(&mut self, pane: Pane, page: Page) {
        let Some(open) = self.pane_mut(pane) else {
            return;
        };
        open.loading = Some(page);
        let (chat_id, topic) = open.destination();
        self.tg.load_history(chat_id, topic, page, HISTORY_PAGE);
    }

    fn move_message_cursor(&mut self, pane: Pane, delta: isize) {
        let Some(open) = self.pane_mut(pane) else {
            return;
        };
        // Moved by hand: no page loading later takes the cursor away.
        open.unread_after = None;
        // `G` goes to the real newest message, not the newest loaded one.
        if delta == isize::MAX && (!open.at_newest || matches!(open.loading, Some(Page::Around(_))))
        {
            self.jump_to_newest(pane);
            return;
        }
        let Some(index) = open.move_cursor(delta) else {
            return;
        };
        let len = open.messages.len();
        if index < LOAD_AHEAD {
            self.load_older_messages(pane);
        }
        if index + LOAD_AHEAD >= len {
            self.load_newer_messages(pane);
        }
    }

    /// A wheel turn over the history: scrolls `lines` lines, the cursor and
    /// history loading following as after `j` and `k`
    /// ([`OpenChat::scroll_lines`]).
    fn wheel_messages(&mut self, pane: Pane, lines: isize) {
        let Some(open) = self.pane_mut(pane) else {
            return;
        };
        // Moved by hand: no page loading later takes the cursor away.
        open.unread_after = None;
        let Some((top, bottom)) = open.scroll_lines(lines) else {
            return;
        };
        let len = open.messages.len();
        if top < LOAD_AHEAD {
            self.load_older_messages(pane);
        }
        if bottom + LOAD_AHEAD >= len {
            self.load_newer_messages(pane);
        }
    }

    /// `R` agreed to in the chat list, and its read started: the cursor goes
    /// on to the next unread chat below that `R` can read
    /// ([`App::cant_read`]), so it can go down the list one chat after
    /// another, or else to the one that takes its row. It stops on a forum
    /// that waits for another's read to end, rather than leave it behind
    /// unread. It goes at once, not when the read lands, which can be seconds
    /// later for a forum, with the cursor or the list somewhere else.
    fn move_past_read(&mut self, chat_id: i64) {
        if self.focus != Focus::Chats || self.selected != Some(chat_id) {
            return;
        }
        let ids = self.chats.ids();
        let Some(row) = ids.iter().position(|&id| id == chat_id) else {
            return;
        };
        let reading = self.read_forum.as_ref().map(|r| r.chat_id);
        let next = (row + 1..ids.len())
            .find(|&i| {
                let id = ids[i];
                let waits = self.chats.is_forum(id) && reading != Some(id);
                self.chats.get(id).is_some_and(Chat::is_unread)
                    && (waits || self.cant_read(id, None).is_none())
            })
            .or_else(|| self.chats.drops_once_read(chat_id).then_some(row + 1));
        if let Some(next) = next {
            self.select_chat_at(next);
        }
    }

    /// Moves the chat list cursor by `delta` rows, clamped to the list.
    fn move_chat_cursor(&mut self, delta: isize) {
        let ids = self.chats.ids();
        if ids.is_empty() {
            return;
        }
        let last = ids.len() - 1;
        let index = match self
            .selected
            .and_then(|id| ids.iter().position(|&x| x == id))
        {
            Some(current) => current.saturating_add_signed(delta).min(last),
            None => 0,
        };
        self.select_chat_at(index);
    }

    /// Puts the chat list cursor on a row, loading more chats near the end.
    fn select_chat_at(&mut self, index: usize) {
        let ids = self.chats.ids();
        let near_end = index + LOAD_AHEAD >= ids.len() - 1;
        self.selected = Some(ids[index]);
        if near_end {
            self.load_more_chats(self.chats.shown());
        }
    }

    fn load_more_chats(&mut self, list: List) {
        if self.loading_lists.contains(&list) || self.loaded_lists.contains(&list) {
            return;
        }
        self.loading_lists.insert(list);
        self.tg.load_chats(list, CHAT_PAGE);
    }

    /// The list shown is still loading.
    pub fn chats_loading(&self) -> bool {
        self.loading_lists.contains(&self.chats.shown())
    }

    /// Tab (`step` 1) / Shift-Tab (-1) in the chat list: the next or
    /// previous folder, round the end, with the cursor on its first chat.
    fn switch_list(&mut self, step: isize) {
        if self.chats.tabs().is_empty() {
            self.status = Some(lang::t("No folders yet: Telegram's apps can make them").into());
            return;
        }
        let list = self.chats.next_list(step);
        self.chats.show(list);
        self.chats.refresh();
        self.selected = self.chats.ids().first().copied();
        self.wanted_lists.insert(list);
        self.load_more_chats(list);
    }

    /// `p` in the list: pins the selected chat to the top of the list
    /// shown, or unpins it, on Telegram, so your other devices show it too.
    fn toggle_pin(&mut self) {
        let Some(chat_id) = self.selected else {
            return;
        };
        let pinned = self.chats.pinned(chat_id);
        self.tg.pin_chat(self.chats.shown(), chat_id, !pinned);
    }

    /// `m` in the list: mutes the selected chat for good, or unmutes it, on
    /// Telegram.
    fn toggle_mute(&mut self) {
        let Some(chat_id) = self.selected else {
            return;
        };
        let mute = !self.chats.muted(chat_id);
        if let Some(settings) = self.chats.with_mute(chat_id, mute) {
            self.tg.set_notifications(chat_id, settings);
        }
    }

    /// Starts TDLib with `keys` and the proxy set. If that proxy can't be
    /// used, the login screen says why and TDLib isn't started: on a new
    /// database, or after logging out, it has no proxy of its own, and
    /// would connect directly, which may be what the proxy was there to
    /// avoid.
    fn start_tdlib(&mut self, keys: ApiKeys) {
        match self.proxy_setting() {
            Ok(proxy) => {
                let number = self.tg.set_tdlib_parameters(keys, proxy);
                self.proxy_changes.insert(number, ProxyChange::Start);
            }
            Err((from, why)) => self.screen = login_screen(LoginStep::BadProxy { from, why }),
        }
    }

    /// Where the proxy tuigram starts with is set.
    fn proxy_source(&self) -> &'static str {
        if self.tg.env_proxy().is_some() {
            "TG_PROXY"
        } else {
            lang::t("the proxy in settings.toml")
        }
    }

    /// The proxy to connect through, from `TG_PROXY` or the settings, or
    /// none; else where the one that can't be used is set, and why not.
    fn proxy_setting(&self) -> Result<Option<Proxy>, (&'static str, String)> {
        let (link, from) = match (self.tg.env_proxy(), &self.settings.proxy) {
            (Some(link), _) => (link, "TG_PROXY"),
            (None, Some(link)) => (link.as_str(), lang::t("the proxy in settings.toml")),
            (None, None) => return Ok(None),
        };
        proxy::parse(link).map(Some).map_err(|why| (from, why))
    }

    /// `:proxy`: the proxy's link in the prompt, to change, or empty for
    /// none. Its password or secret shows as `•••`, so the screen doesn't
    /// show it to whoever is looking.
    fn open_proxy_prompt(&mut self) {
        if self.tg.env_proxy().is_some() {
            self.status = Some(lang::t("TG_PROXY sets the proxy: change it there").into());
            return;
        }
        self.open_prompt(PromptKind::Proxy);
        let link = self
            .settings
            .proxy
            .as_deref()
            .map(proxy::masked)
            .unwrap_or_default();
        if let Some(prompt) = self.prompt.as_mut() {
            prompt.input = prompt_input(&link);
        }
    }

    /// `:poll`: starts the wizard that asks for the poll's question, then
    /// its answers one at a time, then its flags, in the status bar prompt.
    fn start_poll(&mut self) {
        if self.refused_in_comments(Command::Poll) {
            return;
        }
        let Some(open) = &self.open else {
            self.status = Some(lang::t("Open a chat to make a poll in").into());
            return;
        };
        if self.chats.is_secret(open.chat_id) {
            self.status = Some(lang::t("Polls can't be sent in secret chats").into());
            return;
        }
        // Telegram's rules, asked before the whole poll is typed.
        if (self.chats.person(open.chat_id)).is_some_and(|id| !self.chats.is_bot(id)) {
            self.status =
                Some(lang::t("Polls go to groups, channels, bots and Saved Messages").into());
            return;
        }
        if self.chats.read_only(open.chat_id) {
            self.status = Some(lang::t("Only the channel's admins post in it").into());
            return;
        }
        self.open_poll_prompt(PollStep::Question, PollDraft::default());
    }

    /// Asks for the next line of the poll, keeping what was gathered.
    fn open_poll_prompt(&mut self, step: PollStep, draft: PollDraft) {
        self.open_prompt(PromptKind::Poll(step));
        if let Some(prompt) = self.prompt.as_mut() {
            prompt.poll = Some(draft);
            // Anonymous to start with: delete the `a` for a public poll.
            if step == PollStep::Flags {
                prompt.input = prompt_input("a");
            }
        }
    }

    /// A line of the `:poll` wizard: on to the next step, or the poll sent
    /// at the last one. A line that doesn't fit keeps its step, saying
    /// why, with what's typed still there to fix.
    fn on_poll_step(&mut self, step: PollStep, mut prompt: Prompt, query: &str) {
        let mut draft = prompt.poll.take().unwrap_or_default();
        let channel = (self.open.as_ref())
            .and_then(|open| self.chats.get(open.chat_id))
            .is_some_and(|chat| chat.is_channel);
        let next = match step {
            PollStep::Question => draft.set_question(query),
            PollStep::Answer => draft.add_answer(query),
            PollStep::Flags => match PollFlags::parse(query, channel) {
                Ok(flags) => {
                    if let Some(open) = &self.open {
                        self.tg.send_poll(
                            open.chat_id,
                            open.topic.map(Topic::Forum),
                            draft.question,
                            draft.answers,
                            flags.anonymous,
                            flags.several,
                        );
                    }
                    // As for a message: down to watch it arrive.
                    self.jump_to_newest(Pane::Chat);
                    return;
                }
                Err(why) => Err(why),
            },
        };
        match next {
            Ok(next) => self.open_poll_prompt(next, draft),
            Err(why) => {
                self.status = Some(why);
                prompt.poll = Some(draft);
                self.prompt = Some(prompt);
            }
        }
    }

    /// Enter in `:proxy`: asks before changing the proxy, as for a link in a
    /// message, since a paste can arrive as keys (always on Windows, which
    /// has no bracketed paste) and type `:proxy`, a link and Enter.
    fn ask_to_change_proxy(&mut self, link: &str) {
        let link = link.trim();
        let saved = self.settings.proxy.clone();
        // Left as it was shown, it's the saved one, password and all.
        if let Some(saved) = saved.filter(|saved| link == proxy::masked(saved)) {
            self.ask_to_use_proxy(&saved);
            return;
        }
        // Changed, it doesn't take the old password along, to another server.
        if link.contains(proxy::MASK) {
            self.status = Some(lang::f(
                "The link still has {mask} for the hidden password or secret: write it out",
                &[("mask", &proxy::MASK)],
            ));
            return;
        }
        if !link.is_empty() {
            self.ask_to_use_proxy(link);
            return;
        }
        let Some(saved) = self.settings.proxy.as_deref() else {
            self.status = Some(lang::t("No proxy: tuigram connects to Telegram directly").into());
            return;
        };
        let what = proxy::parse(saved)
            .map(|proxy| proxy::describe(&proxy))
            .unwrap_or_else(|_| lang::t("the proxy").into());
        self.confirm = Some(Confirm::new(
            lang::t("Connect directly?"),
            vec![
                lang::f("tuigram would stop using {what}.", &[("what", &what)]),
                lang::t(
                    "Telegram would see your IP address, and your network that you use Telegram.",
                )
                .into(),
            ],
            Confirmed::NoProxy,
        ));
    }

    /// A proxy link in a message, or typed in `:proxy`: asks before
    /// connecting through it.
    fn ask_to_use_proxy(&mut self, link: &str) {
        if self.tg.env_proxy().is_some() {
            self.status = Some(lang::t("TG_PROXY sets the proxy: change it there").into());
            return;
        }
        match proxy::parse(link) {
            Ok(proxy) => {
                // The label is as wide as the server's, so what follows lines up.
                let mut lines = vec![
                    format!("{}{}", lang::t("Proxy:         "), proxy::kind(&proxy)),
                    lang::t(
                        "tuigram would connect to Telegram through it. It sees your IP address \
                         and when you use Telegram, not your messages.",
                    )
                    .into(),
                ];
                if matches!(proxy.r#type, ProxyType::Mtproto(_)) {
                    lines.push(
                        lang::t(
                            "It can also put a channel it promotes in your chat list, marked \
                             \"proxy sponsor\".",
                        )
                        .into(),
                    );
                }
                lines.push(
                    lang::t("`:proxy` changes it, or goes back to connecting directly.").into(),
                );
                let mut confirm = Confirm::new(
                    lang::t("Use this proxy?"),
                    lines,
                    Confirmed::UseProxy(link.to_string()),
                );
                confirm.site = Some(Site::server(proxy::address(&proxy)));
                self.confirm = Some(confirm);
            }
            Err(why) => self.status = Some(why),
        }
    }

    /// Connects through the proxy this link gives from now on, and next
    /// time; an empty one connects directly. It's saved, and said, once
    /// TDLib takes it ([`App::on_proxy_applied`]).
    fn set_proxy(&mut self, link: &str) {
        let link = link.trim();
        let proxy = if link.is_empty() {
            None
        } else {
            match proxy::parse(link) {
                Ok(proxy) => Some(proxy),
                Err(why) => {
                    self.status = Some(why);
                    return;
                }
            }
        };
        self.status = Some(match &proxy {
            Some(proxy) => format!("{} {}…", lang::t("Switching to"), proxy::describe(proxy)),
            None => lang::t("Switching to connecting directly…").into(),
        });
        let number = self.tg.use_proxy(proxy);
        let link = (!link.is_empty()).then(|| link.to_string());
        self.proxy_changes.insert(number, ProxyChange::Set(link));
    }

    /// TDLib took a proxy change, or refused it and kept the proxy it had.
    /// What it took is saved, even if a later change is still on its way,
    /// so the settings always say what TDLib does.
    fn on_proxy_applied(&mut self, number: u64, result: Result<(), String>) {
        let Some(change) = self.proxy_changes.remove(&number) else {
            return;
        };
        // Ones asked before it were skipped for it, and won't be answered.
        self.proxy_changes.retain(|&n, _| n > number);
        match (change, result) {
            (ProxyChange::Start, Ok(())) => {}
            // TDLib started with its network off, which stays off: logged
            // in or not, only quitting is left, as for a link tuigram can't
            // read. The main screen goes, and with it read receipts and
            // being online.
            (ProxyChange::Start, Err(why)) => {
                let from = self.proxy_source();
                self.screen = login_screen(LoginStep::BadProxy { from, why });
            }
            (ProxyChange::Set(link), Ok(())) => {
                let proxy = link.as_deref().and_then(|l| proxy::parse(l).ok());
                self.settings.proxy = link;
                self.status = None;
                if let Err(e) = self.settings.save(&self.settings_path) {
                    self.status = Some(format!(
                        "{}{e:#}",
                        lang::t("Proxy not saved for next time: ")
                    ));
                }
                match &proxy {
                    Some(proxy) => {
                        self.show_toast(lang::t("Connecting through"), &proxy::describe(proxy))
                    }
                    None => self.show_toast(
                        lang::t("No proxy"),
                        lang::t("Connecting to Telegram directly"),
                    ),
                }
            }
            (ProxyChange::Set(_), Err(why)) => {
                self.status = Some(format!("{}{why}", lang::t("The proxy wasn't changed: ")));
            }
        }
    }

    /// A chat marked as unread (on another device) isn't once it's opened,
    /// as in Telegram.
    fn unmark_unread(&mut self, chat_id: i64) {
        self.chats.set_marked_unread(chat_id, false);
        self.tg.mark_unread(chat_id, false);
    }

    /// `a` in the list: moves the chat under the cursor to the archive, or
    /// out of it to the main list, on Telegram. As it leaves the list
    /// shown, the cursor goes on to the next chat.
    fn toggle_archive(&mut self) {
        let Some(chat_id) = self.selected else {
            return;
        };
        let archived = self.chats.in_list(chat_id, List::Archive);
        // Folders keep archived chats.
        if matches!(self.chats.shown(), List::Main | List::Archive) {
            let ids = self.chats.ids();
            if let Some(i) = ids.iter().position(|&id| id == chat_id) {
                let next = ids
                    .get(i + 1)
                    .or_else(|| i.checked_sub(1).and_then(|i| ids.get(i)));
                self.selected = next.copied();
            }
        }
        self.tg.archive(chat_id, !archived);
        let title = self.chats.title(chat_id).unwrap_or_default().to_string();
        let done = if archived {
            lang::t("Moved out of the archive")
        } else {
            lang::t("Archived")
        };
        self.show_toast(done, &title);
    }

    /// `H`: marks the selected chat so it's easy to find, or unmarks it.
    fn toggle_highlight(&mut self) {
        let Some(chat_id) = self.selected else {
            return;
        };
        self.settings.highlighted_chats = self.chats.toggle_highlight(chat_id);
        if let Err(e) = self.settings.save(&self.settings_path) {
            self.status = Some(format!("{}{e:#}", lang::t("Highlight not saved: ")));
        }
    }

    fn quit(&mut self) {
        self.player.stop();
        // A recording on its way out is dropped unheard.
        self.recording = None;
        if self.quit_deadline.is_some() {
            // Second press: stop waiting for TDLib.
            self.exit = true;
            return;
        }
        let draft = self.draft_to_keep();
        self.tg.close(draft);
        self.quit_deadline = Some(Instant::now() + CLOSE_TIMEOUT);
    }
}

/// SIGHUP (the terminal closed, an SSH connection dropped) and SIGTERM, one
/// message each. They'd otherwise end tuigram on the spot, leaving the user
/// online on Telegram for minutes.
fn quit_signals() -> UnboundedReceiver<()> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    #[cfg(unix)]
    tokio::spawn(async move {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut hangup), Ok(mut terminate)) = (
            signal(SignalKind::hangup()),
            signal(SignalKind::terminate()),
        ) else {
            return;
        };
        loop {
            tokio::select! {
                _ = hangup.recv() => {}
                _ = terminate.recv() => {}
            }
            if tx.send(()).is_err() {
                return;
            }
        }
    });
    #[cfg(not(unix))]
    drop(tx);
    rx
}

/// What's left of the [`WEB_APP_PATIENCE`] a web app agreed to at `since` opens
/// within. By the wall clock, which goes on while the computer sleeps.
fn patience_left(since: SystemTime) -> Option<Duration> {
    let waited = since.elapsed().ok()?;
    WEB_APP_PATIENCE
        .checked_sub(waited)
        .filter(|left| !left.is_zero())
}

/// The web app's address TDLib gave, if it's on the site of the button's,
/// which the [`Confirm`] named, and https: it signs you in.
fn web_app_url(asked: &str, given: &str) -> Option<String> {
    let given = https_url(given)?;
    (link_host(&given)? == link_host(asked)?).then_some(given)
}

/// Hands a file path or web link to the system: the default app for a file
/// (Preview for images on macOS, QuickTime for video…), the browser for a link.
/// No shell is involved, so a `&` or `|` in a link stays part of it: Windows
/// uses ShellExecute rather than `cmd /C start`, which would run what follows.
fn open_externally(target: &str) -> std::io::Result<()> {
    // `open` on macOS waits for LaunchServices, which can take a moment, and
    // reports nothing useful, so it gets a thread of its own.
    if cfg!(target_os = "macos") {
        let target = target.to_string();
        std::thread::spawn(move || open::that_detached(target));
        Ok(())
    } else {
        open::that_detached(target)
    }
}

/// Mouse motion isn't anyone doing anything: it neither wakes the loop to
/// redraw nor counts as someone being there (see [`App::present`]).
fn mouse_moved(event: &std::io::Result<Event>) -> bool {
    matches!(
        event,
        Ok(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Moved | MouseEventKind::Drag(_),
            ..
        }))
    )
}

/// What the QWERTY key a Russian or Ukrainian keycap sits on types, with
/// Shift for a capital: `н` is `y`, `Ж` is `:`, so commands work without
/// switching layouts. Anything else is left alone.
fn qwerty(c: char) -> char {
    let lower = c.to_lowercase().next().unwrap_or(c);
    let mapped = match lower {
        'й' => 'q',
        'ц' => 'w',
        'у' => 'e',
        'к' => 'r',
        'е' => 't',
        'н' => 'y',
        'г' => 'u',
        'ш' => 'i',
        'щ' => 'o',
        'з' => 'p',
        'х' => '[',
        'ъ' | 'ї' => ']',
        'ё' => '`',
        'ф' => 'a',
        'ы' | 'і' => 's',
        'в' => 'd',
        'а' => 'f',
        'п' => 'g',
        'р' => 'h',
        'о' => 'j',
        'л' => 'k',
        'д' => 'l',
        'ж' => ';',
        'э' | 'є' => '\'',
        'я' => 'z',
        'ч' => 'x',
        'с' => 'c',
        'м' => 'v',
        'и' => 'b',
        'т' => 'n',
        'ь' => 'm',
        'б' => ',',
        'ю' => '.',
        _ => return c,
    };
    match mapped {
        _ if !c.is_uppercase() => mapped,
        '[' => '{',
        ']' => '}',
        '`' => '~',
        ';' => ':',
        '\'' => '"',
        ',' => '<',
        '.' => '>',
        letter => letter.to_ascii_uppercase(),
    }
}

/// The name of the file at `path`, to show: it's the sender's.
fn file_name(path: &str) -> String {
    let name = Path::new(path).file_name().unwrap_or_default();
    text::clean(&name.to_string_lossy())
}

/// Shows `path` in the file manager rather than opening it: the file itself
/// picked in Finder, in Explorer, and where the manager answers
/// org.freedesktop.FileManager1 (Nautilus, Dolphin, Nemo…); its folder
/// opened elsewhere. It can take a while: it's for a thread of its own.
fn reveal_in_file_manager(path: &str) -> std::io::Result<()> {
    let shown = if cfg!(target_os = "macos") {
        runs(process::Command::new("/usr/bin/open").arg("-R").arg(path))
    } else if cfg!(windows) {
        show_in_explorer(path)
    } else {
        show_over_dbus(path)
    };
    match Path::new(path).parent() {
        // Finder's `open` says whether it worked; others may not return
        // until the file manager is closed.
        Some(dir) if !shown && cfg!(target_os = "macos") => open::that(dir),
        Some(dir) if !shown => open::that_detached(dir),
        _ => Ok(()),
    }
}

/// Runs `command`, without a shell, to its end; whether it succeeded.
fn runs(command: &mut process::Command) -> bool {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Explorer reads its own quoting, not Rust's, and no path on Windows holds
/// a quote. It says it failed even when it showed the file, so only a
/// failure to start it counts.
#[cfg(windows)]
fn show_in_explorer(path: &str) -> bool {
    use std::os::windows::process::CommandExt;

    let select = format!("/select,\"{}\"", path.replace('/', "\\"));
    let explorer = process::Command::new("explorer").raw_arg(select).status();
    explorer.is_ok()
}

#[cfg(not(windows))]
fn show_in_explorer(_: &str) -> bool {
    false
}

/// A manager the bus has to start answers the call that woke it with a mere
/// "started", losing what it was told to show: so it's started first, then
/// told.
fn show_over_dbus(path: &str) -> bool {
    let dbus = |args: &[&str]| {
        runs(
            process::Command::new("dbus-send")
                .args(["--session", "--print-reply"])
                .args(args),
        )
    };
    dbus(&[
        "--dest=org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus.StartServiceByName",
        "string:org.freedesktop.FileManager1",
        "uint32:0",
    ]) && dbus(&[
        "--dest=org.freedesktop.FileManager1",
        "/org/freedesktop/FileManager1",
        "org.freedesktop.FileManager1.ShowItems",
        &format!("array:string:file://{}", percent_encode(path)),
        "string:",
    ])
}

/// The path part of a `file://` URI: bytes outside a small safe set as
/// %XX, since the file manager's DBus door takes a URI, not a path.
fn percent_encode(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for &b in path.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'.' | b'-' | b'_' | b'~' => {
                out.push(char::from(b));
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Marks a downloaded file as coming from the internet, as browsers do, so
/// the system's own checks apply when it's opened: Gatekeeper on macOS,
/// SmartScreen and Office's Protected View on Windows. Best effort.
fn mark_downloaded(path: &str) {
    #[cfg(target_os = "macos")]
    {
        use std::process::{Command, Stdio};
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let _ = Command::new("/usr/bin/xattr")
            .args([
                "-w",
                "com.apple.quarantine",
                &format!("0081;{now:x};tuigram;"),
                path,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(windows)]
    {
        let _ = std::fs::write(
            format!("{path}:Zone.Identifier"),
            "[ZoneTransfer]\r\nZoneId=3\r\n",
        );
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = path;
}

/// Trying to reach Telegram, directly: where it's blocked, that's all
/// that ever happens.
pub const CONNECTING: &str = lang::key("Connecting…");

/// What the connection to Telegram is doing, in English words, while it
/// isn't working.
fn connection_words(state: &ConnectionState) -> Option<&'static str> {
    Some(match state {
        ConnectionState::WaitingForNetwork => lang::key("Waiting for network…"),
        ConnectionState::ConnectingToProxy => lang::key("Connecting to the proxy…"),
        ConnectionState::Connecting => CONNECTING,
        ConnectionState::Updating => lang::key("Updating…"),
        ConnectionState::Ready => return None,
    })
}

/// A one-line prompt input holding `text`, with the cursor at its end.
fn prompt_input(text: &str) -> TextArea<'static> {
    let mut input = TextArea::new(vec![text.to_string()]);
    input.set_cursor_line_style(Style::default());
    input.set_cursor_style(Style::default().reversed());
    input.move_cursor(ratatui_textarea::CursorMove::End);
    input
}

fn login_screen(step: LoginStep) -> Screen {
    Screen::Login(Box::new(Login::new(step)))
}

/// [`App::pane_mut`], borrowing only these fields of the app, so the
/// others can be used alongside.
fn pane_of<'a>(
    open: &'a mut Option<OpenChat>,
    comments: &'a mut Option<crate::comments::Comments>,
    pane: Pane,
) -> Option<&'a mut OpenChat> {
    match pane {
        Pane::Chat => open.as_mut(),
        Pane::Comments => comments.as_mut().and_then(|c| c.pane_mut()),
    }
}

pub fn new_composer() -> TextArea<'static> {
    let mut composer = TextArea::default();
    composer.set_cursor_line_style(Style::default());
    composer
}

/// What the status bar says when there's no message `ask` could go to.
fn none_found(ask: Mentions) -> &'static str {
    match ask {
        Mentions::Unread | Mentions::Before(0) => lang::t("Nobody mentioned you here"),
        Mentions::Before(_) => lang::t("No older mentions"),
        Mentions::After(_) => lang::t("No newer mentions"),
        Mentions::Reactions | Mentions::ReactedBefore(0) => lang::t("Nobody reacted to you here"),
        Mentions::ReactedBefore(_) => lang::t("No older reactions"),
        Mentions::ReactedAfter(_) => lang::t("No newer reactions"),
    }
}

/// Where the code went, to end "Telegram sent a code …".
fn code_destination(kind: &AuthenticationCodeType) -> &'static str {
    match kind {
        AuthenticationCodeType::TelegramMessage(_) => {
            lang::t("to your Telegram app on another device")
        }
        AuthenticationCodeType::Sms(_)
        | AuthenticationCodeType::SmsWord(_)
        | AuthenticationCodeType::SmsPhrase(_) => lang::t("by SMS"),
        AuthenticationCodeType::Call(_) => lang::t("by phone call"),
        AuthenticationCodeType::MissedCall(_) | AuthenticationCodeType::FlashCall(_) => {
            lang::t("as a missed call: enter the last digits of the calling number")
        }
        AuthenticationCodeType::Fragment(_) => lang::t("to fragment.com"),
        _ => lang::t("to one of your devices"),
    }
}

/// Seconds since 1970, like the dates TDLib gives.
fn unix_now() -> i32 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i32)
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;
    use ratatui_image::picker::Picker;
    use tokio::sync::mpsc::unbounded_channel;

    use super::*;
    use crate::tg::Spot;

    fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
        app.on_key(KeyEvent::new(code, modifiers));
    }

    /// The screen's rows as text.
    fn screen(app: &mut App) -> Vec<String> {
        screen_of(app, 100)
    }

    fn screen_of(app: &mut App, width: u16) -> Vec<String> {
        screen_sized(app, width, 20)
    }

    fn screen_sized(app: &mut App, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| ui::draw(f, app)).unwrap();
        let buf = terminal.backend().buffer();
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    /// The screen's rows as text, twice as tall: the media grid's cells
    /// need the rows.
    fn screen_tall(app: &mut App) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
        terminal.draw(|f| ui::draw(f, app)).unwrap();
        let buf = terminal.backend().buffer();
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn the_look_rows_change_only_their_own_settings() {
        let dir = std::env::temp_dir().join(format!("tuigram-look-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let images = Images::new(Picker::halfblocks(), unbounded_channel().0);
        let tg = Tg::detached(unbounded_channel().0);
        let mut app = crate::demo::demo_app(tg, images, &dir, false);
        let none = KeyModifiers::NONE;
        let saved = || Settings::load(&settings::path(&dir)).unwrap();
        press(&mut app, KeyCode::Char('?'), none);
        press(&mut app, KeyCode::Tab, none);
        // In the order drawn, right before the secret chats' row, which
        // tells Telegram something when it changes.
        let selected = |app: &App| app.settings_menu.as_ref().unwrap().selected;
        app.settings_menu.as_mut().unwrap().selected = SettingsMenu::BLOCK_GAPS;
        press(&mut app, KeyCode::Char('j'), none);
        assert_eq!(selected(&app), SettingsMenu::VIDEO_SIZE);
        // The video message size cycles: small, medium, large, small again.
        press(&mut app, KeyCode::Enter, none);
        assert_eq!(
            saved().video_note_size,
            crate::settings::VideoNoteSize::Medium
        );
        press(&mut app, KeyCode::Char('j'), none);
        assert_eq!(selected(&app), SettingsMenu::COMMENTS_POPUP);
        press(&mut app, KeyCode::Enter, none);
        assert!(saved().comments_in_popup);
        press(&mut app, KeyCode::Char('j'), none);
        assert_eq!(selected(&app), SettingsMenu::CORNERS);
        let rounded = app.rounded;
        press(&mut app, KeyCode::Enter, none);
        assert_eq!(app.rounded, !rounded, "at once");
        let expected = if rounded {
            Corners::Square
        } else {
            Corners::Rounded
        };
        assert_eq!(saved().corners, expected, "kept, whatever the terminal");

        press(&mut app, KeyCode::Char('j'), none);
        assert_eq!(selected(&app), SettingsMenu::PILLS);
        press(&mut app, KeyCode::Enter, none);
        assert!(saved().nerd_font);
        let status = screen(&mut app).pop().unwrap();
        assert!(status.starts_with("\u{e0b6}NORMAL\u{e0b4}"), "{status}");

        let after = saved();
        assert!(!after.accept_secret_chats, "{after:?}");
        assert!(!after.normal_after_send, "{after:?}");
        assert!(after.block_gaps, "{after:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn getting_focus_back_runs_lights_round_the_pane_with_the_keys() {
        let dir = std::env::temp_dir().join(format!("tuigram-flash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let images = Images::new(Picker::halfblocks(), unbounded_channel().0);
        let tg = Tg::detached(unbounded_channel().0);
        let mut app = crate::demo::demo_app(tg, images, &dir, false);
        app.focus = Focus::Chats;
        // The chat list's bottom left corner, where no light starts.
        let corner = |app: &mut App| {
            let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
            terminal.draw(|f| ui::draw(f, app)).unwrap();
            terminal.backend().buffer()[(0, 18)].fg
        };
        assert_eq!(corner(&mut app), app.colors.accent);

        app.on_terminal_event(Event::FocusLost);
        assert_eq!(app.motion.focused, None);
        app.on_terminal_event(Event::FocusGained);
        assert!(app.motion.focused.is_some());
        // Held at its start, however slowly the test runs.
        app.motion.focused = Some(Instant::now() + Duration::from_secs(60));
        assert_eq!(corner(&mut app), app.colors.border, "not come round yet");

        // With a popup up, the keys are in it, and the pane stays as it is.
        press(&mut app, KeyCode::Char('?'), KeyModifiers::NONE);
        assert_eq!(corner(&mut app), app.colors.accent);
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);

        app.motion.focused = None;
        app.settings.animations = false;
        app.on_terminal_event(Event::FocusGained);
        assert_eq!(app.motion.focused, None, "turned off in ?");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_toast_replaced_while_up_stays_in_place() {
        let dir = std::env::temp_dir().join(format!("tuigram-toast-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let images = Images::new(Picker::halfblocks(), unbounded_channel().0);
        let tg = Tg::detached(unbounded_channel().0);
        let mut app = crate::demo::demo_app(tg, images, &dir, false);
        app.show_toast("Copied", "first");
        let shown = app.toast.as_ref().unwrap().shown;
        app.show_toast("Copied", "second");
        let toast = app.toast.as_ref().unwrap();
        assert_eq!(toast.detail, "second");
        assert_eq!(toast.shown, shown, "not sliding in again");

        // One on its way out comes back in from where it got to.
        let now = Instant::now();
        let until = now + motion::SLIDE / 2;
        app.toast.as_mut().unwrap().until = until;
        let out = motion::toast_out(shown, until, now);
        app.show_toast("Copied", "third");
        let back = motion::toast_out(app.toast.as_ref().unwrap().shown, until + TOAST_TIME, now);
        assert!((back - out).abs() < 0.1, "{out} then {back}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_chat_list_can_go_on_the_right_where_h_and_l_follow_it() {
        let dir = std::env::temp_dir().join(format!("tuigram-side-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let images = Images::new(Picker::halfblocks(), unbounded_channel().0);
        let tg = Tg::detached(unbounded_channel().0);
        let mut app = crate::demo::demo_app(tg, images, &dir, false);
        app.focus = Focus::Chats;
        let none = KeyModifiers::NONE;
        let saved = || Settings::load(&settings::path(&dir)).unwrap();
        // The text left and right of the first pane's top right corner,
        // round or square as the terminal running the tests has them.
        let halves = |app: &mut App| {
            let top = screen(app).remove(0);
            let (left, right) = top.split_once(['╮', '┐']).unwrap();
            (left.to_string(), right.to_string())
        };

        press(&mut app, KeyCode::Char('?'), none);
        press(&mut app, KeyCode::Tab, none);
        app.settings_menu.as_mut().unwrap().selected = SettingsMenu::LIST_RIGHT;
        press(&mut app, KeyCode::Char(' '), none);
        assert_eq!(saved().chat_list_side, Side::Right, "saved at once");
        press(&mut app, KeyCode::Enter, none);
        assert_eq!(saved().chat_list_side, Side::Left, "Enter toggles too");
        assert!(app.settings_menu.is_some(), "the popup stays open");
        press(&mut app, KeyCode::Enter, none);
        press(&mut app, KeyCode::Esc, none);
        assert!(app.settings_menu.is_none());
        assert_eq!(saved().chat_list_side, Side::Right, "Esc keeps it");
        let (left, right) = halves(&mut app);
        assert!(
            left.contains("Weekend Hike") && right.contains("Chats ("),
            "{left}╮{right}"
        );

        press(&mut app, KeyCode::Char('l'), none);
        assert!(app.focus == Focus::Chats, "l points away from the chat");
        press(&mut app, KeyCode::Char('h'), none);
        assert!(
            app.focus == Focus::Messages,
            "h goes to the chat, on the left"
        );
        // Wide enough for every hint.
        let status = screen_of(&mut app, 340).pop().unwrap();
        assert!(
            status.contains("l back") && !status.contains("h back"),
            "{status}"
        );
        press(&mut app, KeyCode::Char('h'), none);
        assert!(app.focus == Focus::Messages);
        press(&mut app, KeyCode::Char('l'), none);
        assert!(app.focus == Focus::Chats, "l goes back to the list");

        // h moves the line left, which widens a list on the right.
        press(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
        press(&mut app, KeyCode::Char('h'), none);
        assert_eq!(app.settings.list_width(), 40);
        press(&mut app, KeyCode::Esc, none);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn without_focus_reports_a_minute_without_a_key_counts_as_away() {
        let images = Images::new(Picker::halfblocks(), unbounded_channel().0);
        let tg = Tg::detached(unbounded_channel().0);
        let mut app = crate::demo::demo_app(tg, images, &std::env::temp_dir(), false);
        app.focus = Focus::Messages;
        let chat = app.open.as_ref().unwrap().chat_id;
        assert!(
            app.watching(chat) && app.sees(chat, None),
            "a key was just pressed"
        );

        // tmux without focus-events, or a detached session.
        // By the wall clock: Instant can't go back past boot on Windows.
        app.last_input_wall = SystemTime::now() - (IDLE_AFTER + Duration::from_secs(1));
        assert!(!app.watching(chat), "new messages aren't marked read");
        assert!(!app.sees(chat, None), "and they notify");

        // A terminal that reports focus is believed instead, for a while.
        app.focus_reported = true;
        assert!(app.watching(chat) && app.sees(chat, None));
        app.last_input_wall = SystemTime::now() - AWAY_AFTER;
        assert!(
            !app.watching(chat),
            "not for good: the screen may be left on"
        );
        assert!(
            app.sees(chat, None),
            "the window has focus, so no notification"
        );
        app.last_input_wall = SystemTime::now();
        app.terminal_focused = false;
        assert!(!app.watching(chat) && !app.sees(chat, None));
    }

    #[test]
    fn time_the_computer_slept_counts_as_time_away() {
        let mut app = test_app("sleep");
        app.focus = Focus::Messages;
        let chat = app.open.as_ref().unwrap().chat_id;
        // A key ten seconds before a two-hour sleep: the monotonic clock
        // didn't run while asleep, the wall clock did.
        app.last_input = Instant::now();
        app.last_input_wall = SystemTime::now() - Duration::from_secs(2 * 3600);
        assert!(!app.watching(chat), "nothing is marked read on waking");
        app.online = false;
        app.update_online();
        assert!(!app.online, "and you aren't shown online");

        // A wall clock set back doesn't make you away.
        app.last_input_wall = SystemTime::now() + Duration::from_secs(3600);
        assert!(app.watching(chat));
    }

    #[test]
    fn once_the_terminal_is_gone_nothing_more_is_marked_read() {
        let images = Images::new(Picker::halfblocks(), unbounded_channel().0);
        let tg = Tg::detached(unbounded_channel().0);
        let mut app = crate::demo::demo_app(tg, images, &std::env::temp_dir(), false);
        app.focus = Focus::Messages;
        let chat = app.open.as_ref().unwrap().chat_id;
        assert!(app.watching(chat));
        // Already closing, so the detached client gets no request.
        app.quit_deadline = Some(Instant::now() + CLOSE_TIMEOUT);
        app.hang_up();
        assert!(!app.watching(chat) && !app.sees(chat, None));
    }

    #[test]
    fn a_theme_is_used_and_saved_as_soon_as_it_is_picked() {
        let dir = std::env::temp_dir().join(format!("tuigram-theme-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let images = Images::new(Picker::halfblocks(), unbounded_channel().0);
        let tg = Tg::detached(unbounded_channel().0);
        let mut app = crate::demo::demo_app(tg, images, &dir, false);
        let none = KeyModifiers::NONE;
        press(&mut app, KeyCode::Char('?'), none);
        press(&mut app, KeyCode::Tab, none);
        // The themes are the last rows.
        press(&mut app, KeyCode::Char('G'), none);
        assert_eq!(app.settings.theme, "mocha", "moving doesn't change it");
        press(&mut app, KeyCode::Char(' '), none);
        assert_eq!(app.settings.theme, "rose-pine");
        assert_eq!(app.colors, app.themes.colors("rose-pine").unwrap());
        let saved = Settings::load(&settings::path(&dir)).unwrap();
        assert_eq!(saved.theme, "rose-pine");
        press(&mut app, KeyCode::Char('q'), none);
        assert_eq!(app.settings.theme, "rose-pine", "closing keeps it");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The screen at `width` columns, one char per cell, so a column is an
    /// index into its row.
    fn grid(app: &mut App, width: u16) -> Vec<Vec<char>> {
        grid_of(app, width, 20)
    }

    /// [`grid`], `height` rows tall.
    fn grid_of(app: &mut App, width: u16, height: u16) -> Vec<Vec<char>> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| ui::draw(f, app)).unwrap();
        let buf = terminal.backend().buffer();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().chars().next().unwrap_or(' '))
                    .collect()
            })
            .collect()
    }

    /// The cell `text` starts at, on the first of `rows` that has it.
    fn cell_of(grid: &[Vec<char>], rows: std::ops::Range<u16>, text: &str) -> (u16, u16) {
        let want: Vec<char> = text.chars().collect();
        rows.clone()
            .find_map(|y| {
                let row = &grid[usize::from(y)];
                let x = row.windows(want.len()).position(|w| w == want.as_slice())?;
                Some((x as u16, y))
            })
            .unwrap_or_else(|| panic!("{text} isn't on rows {rows:?}"))
    }

    fn mouse_at(kind: MouseEventKind, (x, y): (u16, u16)) -> MouseEvent {
        MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn slash_in_the_help_popup_finds_shortcuts_and_settings() {
        let none = KeyModifiers::NONE;
        let mut app = test_app("help-search");
        let typed = |app: &mut App, text: &str| {
            for c in text.chars() {
                press(app, KeyCode::Char(c), none);
            }
        };
        let screen = |app: &mut App| -> String {
            let rows = grid(app, 120).into_iter();
            rows.map(|r| r.into_iter().collect::<String>() + "\n")
                .collect()
        };
        press(&mut app, KeyCode::Char('?'), none);
        press(&mut app, KeyCode::Char('/'), none);
        // Words in any order and case, among letters that are keys here.
        typed(&mut app, "reply JUMP");
        assert!(screen(&mut app).contains("No shortcuts found"));
        typed(&mut app, "q");
        assert!(app.settings_menu.is_some(), "typed, not a key");
        press(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        typed(&mut app, "answers GO");
        let shown = screen(&mut app);
        assert!(
            shown.contains("Go to the message a reply answers"),
            "{shown}"
        );
        assert!(!shown.contains("Delete"), "only what's found: {shown}");

        // The same words look in the settings, where Enter changes the one
        // under the cursor, and only one that's listed.
        let animations = app.settings.animations;
        press(&mut app, KeyCode::Tab, none);
        assert!(screen(&mut app).contains("No settings found"));
        app.settings_menu.as_mut().unwrap().selected = SettingsMenu::ANIMATIONS;
        press(&mut app, KeyCode::Enter, none);
        assert_eq!(app.settings.animations, animations, "it isn't listed");
        app.settings_menu.as_mut().unwrap().selected = SettingsMenu::LANGUAGE;
        press(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        typed(&mut app, "look");
        press(&mut app, KeyCode::Down, none);
        press(&mut app, KeyCode::Down, none);
        press(&mut app, KeyCode::Down, none);
        let menu = app.settings_menu.as_ref().unwrap();
        assert_eq!(menu.selected, SettingsMenu::ANIMATIONS, "the last found");
        press(&mut app, KeyCode::Enter, none);
        assert_eq!(app.settings.animations, !animations);

        // The wheel moves it rather than typing; Esc leaves the search first.
        screen(&mut app);
        let area = app.settings_menu.as_ref().unwrap().drawn.area;
        let at = (area.x + 3, area.y + 3);
        app.on_mouse(mouse_at(MouseEventKind::ScrollUp, at));
        let menu = app.settings_menu.as_ref().unwrap();
        assert_eq!(menu.selected, SettingsMenu::PILLS);
        assert_eq!(menu.query.as_deref(), Some("look"));
        press(&mut app, KeyCode::Esc, none);
        let menu = app.settings_menu.as_ref().expect("still up");
        assert_eq!(menu.query, None);
        assert_eq!(menu.selected, SettingsMenu::PILLS, "the cursor stays");
        press(&mut app, KeyCode::Esc, none);
        assert!(app.settings_menu.is_none());
    }

    #[test]
    fn ctrl_c_in_the_help_popup_search_ends_the_search_rather_than_quitting() {
        let mut app = test_app("help-search-ctrl-c");
        press(&mut app, KeyCode::Char('?'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('/'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('r'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(app.quit_deadline.is_none(), "not quit mid-search");
        let menu = app.settings_menu.as_ref().expect("still up");
        assert_eq!(menu.query, None);
        // Out of the search, it quits as anywhere else.
        press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(app.quit_deadline.is_some());
    }

    #[test]
    fn ctrl_letters_in_the_help_popup_search_reach_none_of_its_commands() {
        let mut app = test_app("help-search-ctrl-letters");
        press(&mut app, KeyCode::Char('?'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('/'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('r'), KeyModifiers::NONE);
        // Ctrl-d too: Ctrl-u, its pair, empties the search here.
        for c in ['h', 'l', 'q', '?', 'g', 'd'] {
            press(&mut app, KeyCode::Char(c), KeyModifiers::CONTROL);
        }
        let menu = app.settings_menu.as_ref().expect("still up");
        assert_eq!(menu.tab, HelpTab::Shortcuts);
        assert_eq!(menu.query.as_deref(), Some("r"));
        assert_eq!(menu.scroll, 0, "not paged");
    }

    #[test]
    fn ctrl_letters_in_the_reaction_search_reach_none_of_its_commands() {
        let mut app = test_app("react-search-ctrl-letters");
        app.focus = Focus::Messages;
        let id = plain_message(&mut app);
        let mut menu = ReactMenu::new(1, id, "hi".into());
        menu.set_choices(vec!["👍".into(), "❤️".into(), "🔥".into()], &[]);
        app.react_menu = Some(menu);
        press(&mut app, KeyCode::Char('/'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('e'), KeyModifiers::NONE);
        // Ctrl-Shift-X is X with the kitty protocol: it would take your
        // reactions back.
        let ctrl_shift = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
        press(&mut app, KeyCode::Char('X'), ctrl_shift);
        press(&mut app, KeyCode::Char('R'), ctrl_shift);
        for c in ['q', 'l', 'j'] {
            press(&mut app, KeyCode::Char(c), KeyModifiers::CONTROL);
        }
        let menu = app.react_menu.as_ref().expect("still up");
        assert_eq!(menu.query.as_deref(), Some("e"));
        assert_eq!(menu.selected, 0, "not moved");
        // Out of the search, its keys work as before.
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('q'), KeyModifiers::NONE);
        assert!(app.react_menu.is_none());
    }

    #[test]
    fn ctrl_c_in_the_reaction_search_ends_the_search_rather_than_quitting() {
        let mut app = test_app("react-search-ctrl-c");
        app.focus = Focus::Messages;
        let id = plain_message(&mut app);
        app.react_menu = Some(ReactMenu::new(1, id, "hi".into()));
        press(&mut app, KeyCode::Char('/'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('h'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(app.quit_deadline.is_none(), "not quit mid-search");
        let menu = app.react_menu.as_ref().expect("still up");
        assert_eq!(menu.query, None);
        press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(app.quit_deadline.is_some());
    }

    #[test]
    fn a_popup_over_the_reaction_search_leaves_ctrl_c_to_quit() {
        let mut app = test_app("react-search-under-popup");
        app.focus = Focus::Messages;
        let id = plain_message(&mut app);
        app.react_menu = Some(ReactMenu::new(1, id, "hi".into()));
        press(&mut app, KeyCode::Char('/'), KeyModifiers::NONE);
        app.confirm = Some(Confirm::new("Log out?", Vec::new(), Confirmed::Logout));
        press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(app.quit_deadline.is_some());
    }

    #[test]
    fn what_is_written_in_the_composer_doesnt_answer_a_confirmation_over_it() {
        let mut app = test_app("confirm-over-composer");
        app.focus = Focus::Input;
        let mut confirm = Confirm::new("Leave?", Vec::new(), Confirmed::Leave(1));
        confirm.shown = Instant::now() - CONFIRM_GRACE;
        app.confirm = Some(confirm);
        // A Russian word, as it comes up mid-sentence: н sits where y is.
        press(&mut app, KeyCode::Char('н'), KeyModifiers::NONE);
        assert!(app.confirm.is_some(), "not taken as y");
        press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(app.quit_deadline.is_none(), "not quit while writing");
        // Out of Insert mode, н is y there as anywhere.
        app.focus = Focus::Messages;
        press(&mut app, KeyCode::Char('н'), KeyModifiers::NONE);
        assert!(app.confirm.is_none());
    }

    #[test]
    fn the_reaction_search_takes_letters_as_typed() {
        let mut app = test_app("react-search-cyrillic");
        app.focus = Focus::Messages;
        let id = plain_message(&mut app);
        app.react_menu = Some(ReactMenu::new(1, id, "hi".into()));
        press(&mut app, KeyCode::Char('/'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('с'), KeyModifiers::NONE);
        let menu = app.react_menu.as_ref().unwrap();
        assert_eq!(menu.query.as_deref(), Some("с"));
    }

    #[test]
    fn the_sticker_grid_reads_cyrillic_keycaps_as_qwerty_but_its_search_doesnt() {
        let mut app = test_app("sticker-grid-cyrillic");
        app.focus = Focus::Input;
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let cat = |file_id| stickers::Sticker {
            file_id,
            width: 512,
            height: 512,
            emoji: "🐱".into(),
            preview: None,
        };
        let mut panel = StickerPanel::new(chat_id);
        panel.set_stickers(Source::Recent, vec![cat(1), cat(2)]);
        app.stickers = Some(panel);
        // д is l.
        press(&mut app, KeyCode::Char('д'), KeyModifiers::NONE);
        assert_eq!(app.stickers.as_ref().unwrap().selected, 1);
        press(&mut app, KeyCode::Char('/'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('к'), KeyModifiers::NONE);
        let panel = app.stickers.as_ref().unwrap();
        assert_eq!(panel.query.as_deref(), Some("к"));
    }

    #[test]
    fn ctrl_letters_in_the_sticker_search_reach_none_of_the_panels_keys() {
        let mut app = test_app("sticker-search-ctrl-letters");
        app.focus = Focus::Input;
        let chat_id = app.open.as_ref().unwrap().chat_id;
        app.stickers = Some(StickerPanel::new(chat_id));
        press(&mut app, KeyCode::Char('/'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('c'), KeyModifiers::NONE);
        let cat = |file_id| stickers::Sticker {
            file_id,
            width: 512,
            height: 512,
            emoji: "🐱".into(),
            preview: None,
        };
        let found = vec![cat(1), cat(2), cat(3)];
        app.stickers.as_mut().unwrap().set_found("c", found);
        let ctrl_shift = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
        press(&mut app, KeyCode::Char('L'), ctrl_shift);
        for c in ['q', 'i', 'l', 'j'] {
            press(&mut app, KeyCode::Char(c), KeyModifiers::CONTROL);
        }
        let panel = app.stickers.as_ref().expect("still open");
        assert_eq!(panel.query.as_deref(), Some("c"));
        assert_eq!(panel.tab, 0, "no other tab");
        assert_eq!(panel.selected, 0, "not moved");
        assert_eq!(app.focus, Focus::Input);
        // Ctrl-c ends the search, as in the other popups' searches.
        press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
        let panel = app.stickers.as_ref().expect("still open");
        assert_eq!(panel.query, None);
        assert_eq!(app.focus, Focus::Input);
        // Out of the search, its keys work as before.
        press(&mut app, KeyCode::Char('L'), KeyModifiers::NONE);
        assert_eq!(app.stickers.as_ref().unwrap().tab, 1);
        press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(app.focus, Focus::Messages, "Ctrl-c stops writing");
    }

    #[test]
    fn a_paste_goes_into_the_help_popup_search_on_one_line() {
        let mut app = test_app("help-search-paste");
        press(&mut app, KeyCode::Char('?'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('/'), KeyModifiers::NONE);
        app.on_terminal_event(Event::Paste("tra\nloi".into()));
        let menu = app.settings_menu.as_ref().unwrap();
        assert_eq!(menu.query.as_deref(), Some("tra loi"));
        assert_eq!(app.status, None, "not refused");
    }

    #[test]
    fn a_long_paste_into_the_help_popup_search_is_cut() {
        let mut app = test_app("help-search-long-paste");
        press(&mut app, KeyCode::Char('?'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('/'), KeyModifiers::NONE);
        app.on_terminal_event(Event::Paste("x".repeat(100_000)));
        app.on_terminal_event(Event::Paste("y".repeat(100_000)));
        let query = app.settings_menu.as_ref().unwrap().query.clone().unwrap();
        assert_eq!(query, "x".repeat(SettingsMenu::MAX_QUERY));
    }

    #[test]
    fn leaving_the_help_popup_search_shows_the_shortcuts_from_the_top() {
        let mut app = test_app("help-search-leave");
        press(&mut app, KeyCode::Char('?'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('/'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('e'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(app.settings_menu.as_ref().unwrap().scroll, 2);
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(app.settings_menu.as_ref().unwrap().scroll, 0);
    }

    #[test]
    fn a_popup_over_the_help_popup_search_gets_keys_as_ever() {
        let mut app = test_app("help-search-under");
        press(&mut app, KeyCode::Char('?'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('/'), KeyModifiers::NONE);
        app.confirm = Some(Confirm::new("Log out?", Vec::new(), Confirmed::Logout));
        assert!(!app.searching_settings());
        press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(app.quit_deadline.is_some(), "Ctrl-c quits");
    }

    #[test]
    fn while_searching_the_status_bar_leaves_enter_to_the_popups_border() {
        let mut app = test_app("help-search-hints");
        press(&mut app, KeyCode::Char('?'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('/'), KeyModifiers::NONE);
        let status = |app: &mut App| screen_of(app, 200).pop().unwrap();
        assert!(!status(&mut app).contains("Enter"), "{}", status(&mut app));
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        for c in "zzzz".chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
        }
        assert!(!status(&mut app).contains("Enter"), "{}", status(&mut app));
    }

    #[test]
    fn the_help_popup_search_shows_the_end_of_what_is_typed() {
        let mut app = test_app("help-search-long");
        press(&mut app, KeyCode::Char('?'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('/'), KeyModifiers::NONE);
        let typed = format!("{}end", "x".repeat(80));
        for c in typed.chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
        }
        let rows = screen_of(&mut app, 60);
        let row = rows.iter().find(|r| r.contains(" / ")).expect("the search");
        assert!(row.contains("…xxx") && row.contains("end"), "{row}");
    }

    #[test]
    fn the_settings_popup_search_takes_letters_as_typed_and_ends_with_the_language() {
        let none = KeyModifiers::NONE;
        let mut app = test_app("help-search-ru");
        crate::lang::set(crate::lang::Lang::Ru);
        app.settings.language = "ru".into();
        press(&mut app, KeyCode::Char('?'), none);
        press(&mut app, KeyCode::Tab, none);
        press(&mut app, KeyCode::Char('/'), none);
        for c in "язык".chars() {
            press(&mut app, KeyCode::Char(c), none);
        }
        let menu = app.settings_menu.as_ref().unwrap();
        assert_eq!(menu.query.as_deref(), Some("язык"));
        let labels = ui::setting_labels(&app.sounds, &app.themes);
        assert_eq!(menu.listed(&labels), [0, 1, 2], "the languages");
        app.settings_menu.as_mut().unwrap().selected = SettingsMenu::LANGUAGE;
        press(&mut app, KeyCode::Enter, none);
        assert_eq!(app.settings.language, "en");
        assert_eq!(app.settings_menu.as_ref().unwrap().query, None);
    }

    #[test]
    fn in_vietnamese_the_help_popup_is_searched_without_accents() {
        let none = KeyModifiers::NONE;
        let mut app = test_app("help-search-vi");
        crate::lang::set(crate::lang::Lang::Vi);
        press(&mut app, KeyCode::Char('?'), none);
        press(&mut app, KeyCode::Char('/'), none);
        for c in "tra loi".chars() {
            press(&mut app, KeyCode::Char(c), none);
        }
        let rows = grid(&mut app, 120).into_iter();
        let shown: Vec<String> = rows.map(|r| r.into_iter().collect()).collect();
        assert!(
            shown
                .iter()
                .any(|r| r.contains("Đến tin nhắn được trả lời")),
            "{shown:#?}"
        );
        // The settings too: "giao dien" is the themes' heading.
        press(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        for c in "giao dien".chars() {
            press(&mut app, KeyCode::Char(c), none);
        }
        let labels = ui::setting_labels(&app.sounds, &app.themes);
        let listed = app.settings_menu.as_ref().unwrap().listed(&labels);
        assert!(listed.contains(&SettingsMenu::themes(&app.sounds)));
    }

    #[test]
    fn the_settings_popup_takes_the_mouse() {
        let dir = std::env::temp_dir().join(format!("tuigram-mouse-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let images = Images::new(Picker::halfblocks(), unbounded_channel().0);
        let tg = Tg::detached(unbounded_channel().0);
        let mut app = crate::demo::demo_app(tg, images, &dir, false);
        let click = |at| mouse_at(MouseEventKind::Down(MouseButton::Left), at);
        let menu = |app: &App| {
            let menu = app.settings_menu.as_ref().unwrap();
            (menu.tab, menu.selected)
        };
        press(&mut app, KeyCode::Char('?'), KeyModifiers::NONE);
        let screen = grid(&mut app, 120);
        let top = app.settings_menu.as_ref().unwrap().drawn.area.y;
        let settings_tab = cell_of(&screen, top..top + 1, "Settings");
        app.on_mouse(click(settings_tab));
        assert_eq!(menu(&app).0, HelpTab::Settings, "its tab");

        // A click puts the cursor on a setting; only one on the setting
        // under the cursor changes it.
        let gaps = app.settings.chat_gaps;
        let screen = grid(&mut app, 120);
        let row = cell_of(&screen, 0..20, "A gap between chats");
        app.on_mouse(click(row));
        assert_eq!(menu(&app).1, SettingsMenu::CHAT_GAPS);
        assert_eq!(app.settings.chat_gaps, gaps, "not yet");
        grid(&mut app, 120);
        app.on_mouse(click(row));
        assert_eq!(app.settings.chat_gaps, !gaps);
        let saved = Settings::load(&settings::path(&dir)).unwrap();
        assert_eq!(saved.chat_gaps, !gaps, "saved at once");

        // The wheel over it moves as j and k do; elsewhere it does nothing.
        app.on_mouse(mouse_at(MouseEventKind::ScrollDown, row));
        assert_eq!(menu(&app).1, SettingsMenu::UNREAD_FIRST);
        app.on_mouse(mouse_at(MouseEventKind::ScrollUp, (0, 0)));
        assert_eq!(menu(&app).1, SettingsMenu::UNREAD_FIRST);

        // Nothing while a popup over it has the keys.
        app.confirm = Some(Confirm::new("Log out?", Vec::new(), Confirmed::Logout));
        app.on_mouse(mouse_at(MouseEventKind::ScrollDown, row));
        app.on_mouse(click(settings_tab));
        assert_eq!(menu(&app).1, SettingsMenu::UNREAD_FIRST);
        app.confirm = None;

        let screen = grid(&mut app, 120);
        let shortcuts_tab = cell_of(&screen, top..top + 1, "Shortcuts");
        app.on_mouse(click(shortcuts_tab));
        assert_eq!(menu(&app).0, HelpTab::Shortcuts);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The first line of the history on screen, from the anchor and layout
    /// the last frame wrote.
    fn top_of(app: &App) -> usize {
        let open = app.open.as_ref().unwrap();
        let layout = open.layout.as_ref().unwrap();
        let max_top = (layout.spans.last().unwrap().2).saturating_sub(layout.height);
        open.scroll.map_or(max_top, |anchor| {
            let (_, start, _) = layout
                .spans
                .iter()
                .find(|span| span.0 == anchor.msg_id)
                .unwrap();
            start + anchor.offset
        })
    }

    #[test]
    fn the_wheel_scrolls_the_history_lines_at_a_time() {
        let mut app = test_app("wheel");
        // Drawn once, the mouse map and the layout the wheel uses are in place.
        grid(&mut app, 100);
        let history = app.mouse.history;
        let cell = (history.x + 2, history.y + 2);
        let bottom = top_of(&app);
        assert!(bottom >= WHEEL_LINES as usize, "enough history to scroll");
        // Over the history a tick scrolls lines, not whole messages, out of
        // following.
        app.on_mouse(mouse_at(MouseEventKind::ScrollUp, cell));
        assert_eq!(top_of(&app), bottom - WHEEL_LINES as usize);
        assert!(
            app.open.as_ref().unwrap().selected.is_some(),
            "leaves following"
        );
        // Back down to the bottom: following new messages again.
        app.on_mouse(mouse_at(MouseEventKind::ScrollDown, cell));
        assert_eq!(top_of(&app), bottom);
        assert!(app.open.as_ref().unwrap().selected.is_none());

        // Over the chat list it still moves the cursor chat by chat.
        let ids = app.chats.ids();
        let at = ids.iter().position(|id| Some(*id) == app.selected).unwrap();
        let next = ids[(at + 1).min(ids.len() - 1)];
        let row = app
            .mouse
            .chat_rows
            .iter()
            .find(|(_, _, id)| *id == ids[at])
            .map(|(from, _, _)| *from)
            .unwrap();
        let cell = (app.mouse.chats.x, row);
        app.on_mouse(mouse_at(MouseEventKind::ScrollDown, cell));
        assert_eq!(app.selected, Some(next));
    }

    #[test]
    fn a_long_setting_wraps_and_a_click_on_any_of_its_rows_picks_it() {
        let dir = std::env::temp_dir().join(format!("tuigram-wrap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let images = Images::new(Picker::halfblocks(), unbounded_channel().0);
        let tg = Tg::detached(unbounded_channel().0);
        let mut app = crate::demo::demo_app(tg, images, &dir, false);
        lang::set(lang::Lang::Vi);
        press(&mut app, KeyCode::Char('?'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        // Right under the secret chats' row, which then shows too.
        app.settings_menu.as_mut().unwrap().selected = SettingsMenu::SOUND_FOCUSED;
        let screen = grid(&mut app, 80);
        // Its whole sentence, to its last word, inside the popup.
        let first = cell_of(&screen, 0..20, "Nhận các cuộc");
        let last = cell_of(&screen, 0..20, "thoại");
        assert!(last.1 > first.1, "on rows of its own");
        let popup = app.settings_menu.as_ref().unwrap().drawn.area;
        assert!(last.0 + 5 < popup.right(), "inside the popup");
        app.on_mouse(mouse_at(MouseEventKind::Down(MouseButton::Left), last));
        let selected = app.settings_menu.as_ref().unwrap().selected;
        assert_eq!(selected, SettingsMenu::SECRET_CHATS);
        assert!(
            !app.settings.accept_secret_chats,
            "a first click only picks it"
        );
        lang::set(lang::Lang::En);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_language_picked_in_the_settings_speaks_at_once_and_is_saved() {
        let dir = std::env::temp_dir().join(format!("tuigram-language-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let images = Images::new(Picker::halfblocks(), unbounded_channel().0);
        let tg = Tg::detached(unbounded_channel().0);
        let mut app = crate::demo::demo_app(tg, images, &dir, false);
        let none = KeyModifiers::NONE;
        press(&mut app, KeyCode::Char('?'), none);
        press(&mut app, KeyCode::Tab, none);
        // A row for each language, by its own name, the one in use dotted.
        let rows = screen_of(&mut app, 140).join("\n");
        for row in [" ● English", " ○ Русский", " ○ Tiếng Việt"] {
            assert!(rows.contains(row), "{row}: {rows}");
        }
        app.settings_menu.as_mut().unwrap().selected = SettingsMenu::LANGUAGE + 2;
        press(&mut app, KeyCode::Enter, none);
        assert_eq!(lang::current(), lang::Lang::Vi, "at once");
        let saved = Settings::load(&settings::path(&dir)).unwrap();
        assert_eq!(saved.language, "vi");
        let rows = screen_of(&mut app, 140).join("\n");
        assert!(rows.contains(" ● Tiếng Việt"), "{rows}");
        assert!(rows.contains(lang::t(" Notifications").trim()), "{rows}");
        lang::set(lang::Lang::En);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_connection_is_said_in_the_language_picked_since() {
        let mut app = test_app("connection-words");
        app.on_update(Update::ConnectionState(
            tdlib_rs::types::UpdateConnectionState {
                state: ConnectionState::Connecting,
            },
        ));
        assert!(screen(&mut app)[19].contains("Connecting…"));
        lang::set(lang::Lang::Vi);
        let row = screen(&mut app)[19].clone();
        assert!(row.contains(lang::t("Connecting…")), "{row}");
        assert!(!row.contains("Connecting…"), "{row}");
        lang::set(lang::Lang::En);
    }

    #[test]
    fn a_sound_picked_in_the_settings_plays_and_is_saved() {
        let dir = std::env::temp_dir().join(format!("tuigram-sound-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sounds")).unwrap();
        std::fs::write(dir.join("sounds/broken.wav"), b"RIFF, and no more").unwrap();
        let images = Images::new(Picker::halfblocks(), unbounded_channel().0);
        let tg = Tg::detached(unbounded_channel().0);
        let mut app = crate::demo::demo_app(tg, images, &dir, false);
        app.set_over_ssh(false);
        let pick = |app: &mut App, row| {
            if app.settings_menu.is_none() {
                press(app, KeyCode::Char('?'), KeyModifiers::NONE);
                press(app, KeyCode::Tab, KeyModifiers::NONE);
            }
            app.settings_menu.as_mut().unwrap().selected = row;
            press(app, KeyCode::Enter, KeyModifiers::NONE);
        };
        app.player = Player::new(unbounded_channel().0, crate::voice::Output::Nowhere);
        // No sound, Ding, then Chime.
        pick(&mut app, SettingsMenu::SOUNDS + 2);
        assert_eq!(app.settings.notification_sound.as_deref(), Some("chime"));
        assert!(app.player.rang(), "played, to hear it");
        let saved = Settings::load(&settings::path(&dir)).unwrap();
        assert_eq!(saved.notification_sound.as_deref(), Some("chime"));

        // One that can't be used says why, and the last one stays.
        let broken = app.sounds.list.iter().position(|s| s.id == "broken");
        pick(&mut app, SettingsMenu::SOUNDS + 1 + broken.unwrap());
        let status = app.status.take().unwrap_or_default();
        assert!(
            status.starts_with("Sound not used: broken.wav: "),
            "{status}"
        );
        assert_eq!(app.settings.notification_sound.as_deref(), Some("chime"));
        assert!(app.sound.is_some());

        pick(&mut app, SettingsMenu::SOUNDS);
        assert_eq!(app.settings.notification_sound, None);
        assert!(app.sound.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn opening_the_settings_keeps_the_sound_decoded_unless_it_changed() {
        let mut app = test_app("keep-sound");
        app.settings.notification_sound = Some("chime".into());
        app.use_saved_sound();
        let marked: Arc<[i16]> = vec![1].into();
        app.sound = Some(Arc::clone(&marked));
        press(&mut app, KeyCode::Char('?'), KeyModifiers::NONE);
        assert!(
            app.sound.as_ref().is_some_and(|s| Arc::ptr_eq(s, &marked)),
            "not decoded again"
        );
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        app.settings.notification_sound = Some("ding".into());
        app.use_saved_sound();
        assert!(app.sound.as_ref().is_some_and(|s| !Arc::ptr_eq(s, &marked)));
        app.settings.notification_sound = None;
        app.use_saved_sound();
        assert!(app.sound.is_none());
    }

    #[test]
    fn the_sound_rings_for_each_new_message_at_most_once_a_second() {
        let mut app = test_app("ring");
        app.set_over_ssh(false);
        app.sound = Some(vec![100; 480].into());
        let quiet = || Player::new(unbounded_channel().0, crate::voice::Output::Nowhere);
        let ring = |app: &mut App, silent, seen| {
            app.player = quiet();
            app.rang_at = None;
            app.ring_for(silent, seen);
            app.player.rang()
        };
        assert!(ring(&mut app, false, false));
        assert!(!ring(&mut app, true, false), "a chat whose sound is off");
        assert!(!ring(&mut app, false, true), "seen while focused");
        app.settings.sound_when_focused = true;
        assert!(ring(&mut app, false, true), "asked for while focused too");
        app.set_over_ssh(true);
        assert!(
            !ring(&mut app, false, false),
            "it'd play on the other computer"
        );
        app.set_over_ssh(false);

        // A burst rings once.
        assert!(ring(&mut app, false, false));
        app.player = quiet();
        app.ring_for(false, false);
        assert!(!app.player.rang(), "within a second of the last");
        app.rang_at = app.rang_at.map(|at| at - RING_GAP);
        app.ring_for(false, false);
        assert!(app.player.rang());

        // Each of Telegram's notifications rings, though once a chat had
        // one, its next ones are held back for a while.
        use tdlib_rs::enums::NotificationGroupType;
        use tdlib_rs::types::Notification;
        app.notify_with = Notifications::Bell;
        app.notify_since = 0;
        (app.focus_reported, app.terminal_focused) = (true, false);
        // Telegram's id for the default sound is -1; 0 is none.
        let update = |id, sound| UpdateNotificationGroup {
            notification_group_id: 1,
            r#type: NotificationGroupType::SecretChat,
            chat_id: 1,
            notification_settings_chat_id: 1,
            notification_sound_id: sound,
            total_count: 1,
            added_notifications: vec![Notification {
                id,
                date: unix_now(),
                is_silent: false,
                r#type: NotificationType::NewSecretChat,
            }],
            removed_notification_ids: Vec::new(),
        };
        for id in [1, 2] {
            (app.player, app.rang_at) = (quiet(), None);
            app.on_notifications(update(id, -1));
            assert!(app.player.rang(), "notification {id}");
            assert!(app.notifier.due(Instant::now()).is_some() == (id == 1));
        }
        (app.player, app.rang_at) = (quiet(), None);
        app.on_notifications(update(3, 0));
        assert!(!app.player.rang(), "the chat's sound is off in Telegram");

        // Notifications off leaves the sound on.
        app.notify_with = Notifications::Off;
        (app.player, app.rang_at) = (quiet(), None);
        app.notifier = crate::notify::Notifier::default();
        app.on_notifications(update(4, -1));
        assert!(app.player.rang(), "a setting of its own");
        assert!(
            app.notifier.due(Instant::now()).is_none(),
            "no notification"
        );
    }

    #[test]
    fn themes_in_the_data_folder_are_read_again_when_the_popup_opens() {
        let dir = std::env::temp_dir().join(format!("tuigram-own-theme-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("themes")).unwrap();
        let images = Images::new(Picker::halfblocks(), unbounded_channel().0);
        let tg = Tg::detached(unbounded_channel().0);
        let mut app = crate::demo::demo_app(tg, images, &dir, false);
        let none = KeyModifiers::NONE;
        let file = dir.join("themes/mine.toml");
        app.settings.theme = "mine".into();
        std::fs::write(&file, "inherits = \"mocha\"\n[colors]\nbg = \"#000000\"").unwrap();
        press(&mut app, KeyCode::Char('?'), none);
        assert_eq!(app.colors.bg, Color::Rgb(0, 0, 0));
        assert_eq!(app.status, None);
        press(&mut app, KeyCode::Esc, none);

        // A broken file leaves the default theme in use, saying why.
        std::fs::write(&file, "inherits = 3").unwrap();
        press(&mut app, KeyCode::Char('?'), none);
        assert_eq!(app.colors, Colors::default());
        let status = app.status.clone().unwrap();
        assert!(status.contains("mine.toml: line 1"), "{status}");
        assert_eq!(app.settings.theme, "mine", "kept, for when it's fixed");

        // Picking it says why too, and changes nothing.
        press(&mut app, KeyCode::Tab, none);
        press(&mut app, KeyCode::Char('G'), none);
        press(&mut app, KeyCode::Enter, none);
        assert!(app.status.as_ref().unwrap().contains("mine.toml"));
        assert_eq!(app.colors, Colors::default());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ctrl_r_resizes_the_panes_and_each_press_is_kept_for_next_time() {
        let dir = std::env::temp_dir().join(format!("tuigram-resize-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let images = Images::new(Picker::halfblocks(), unbounded_channel().0);
        let tg = Tg::detached(unbounded_channel().0);
        let mut app = crate::demo::demo_app(tg, images, &dir, false);
        app.focus = Focus::Messages;
        // Where the chat list's top right corner is.
        let edge = |rows: &[String]| {
            rows[0]
                .chars()
                .position(|c| matches!(c, '╮' | '┐'))
                .unwrap()
        };
        let none = KeyModifiers::NONE;
        assert_eq!(edge(&screen(&mut app)), 34, "35% of 100 columns");

        press(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert!(app.open.as_ref().unwrap().reply.is_none(), "not a reply");
        press(&mut app, KeyCode::Char('l'), none);
        press(&mut app, KeyCode::Char('l'), none);
        let rows = screen(&mut app);
        assert_eq!(edge(&rows), 44, "wider as you press");
        let status = rows.last().unwrap();
        assert!(
            status.contains(" RESIZE ") && status.contains("chat list 45%"),
            "{status}"
        );
        let saved = || {
            Settings::load(&settings::path(&dir))
                .unwrap()
                .chat_list_width
        };
        assert_eq!(saved(), 45, "saved as it's pressed, no Enter needed");

        press(&mut app, KeyCode::Enter, none);
        assert!(app.resizing.is_none());

        press(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
        press(&mut app, KeyCode::Char('h'), none);
        assert_eq!(edge(&screen(&mut app)), 39);
        assert_eq!(saved(), 40);
        press(&mut app, KeyCode::Esc, none);
        assert!(app.resizing.is_none());
        assert_eq!(edge(&screen(&mut app)), 39, "Esc leaves it as it is");
        assert_eq!(saved(), 40);
        assert!(app.focus == Focus::Messages, "and stays in the chat");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_files_that_cant_run_code_open_without_asking() {
        for path in [
            "/d/photo.JPG",
            "/d/clip.mp4",
            "/d/report.pdf",
            "/d/notes.txt",
        ] {
            assert!(safe_to_open(path), "{path}");
        }
        for path in [
            "/d/setup.exe",
            "/d/run.bat",
            "/d/x.command",
            "/d/x.terminal",
            "/d/app.jar",
            "/d/page.html",
            "/d/invoice.pdf.exe",
            "/d/no-extension",
            "/d/data.csv",
        ] {
            assert!(!safe_to_open(path), "{path}");
        }
    }

    /// The demo app, with its data in a temp folder of its own.
    fn test_app(tag: &str) -> App {
        // One folder per test, reused by later runs rather than piling up.
        let dir = std::env::temp_dir().join(format!("tuigram-test-{tag}"));
        std::fs::create_dir_all(&dir).unwrap();
        let images = Images::new(Picker::halfblocks(), unbounded_channel().0);
        crate::demo::demo_app(Tg::detached(unbounded_channel().0), images, &dir, false)
    }

    impl App {
        /// Over SSH or not, as `App::new` would have started it: `images` too.
        fn set_over_ssh(&mut self, on: bool) {
            self.over_ssh = on;
            self.images.send_fewer_pixels(on);
        }
    }

    #[test]
    fn a_copy_on_its_way_never_replaces_one_asked_for_since() {
        let mut app = test_app("copy-since");
        app.focus = Focus::Messages;
        let id = plain_message(&mut app);
        let open = app.open.as_mut().unwrap();
        let chat_id = open.chat_id;
        let msg = open.messages.get_mut(&id).unwrap();
        (msg.links, msg.file, msg.keyboard) = (Vec::new(), None, None);
        let copied = |app: &App| app.toast.as_ref().map(|t| t.detail.clone());
        let set = |app: &mut App, text: &str, file: Option<MediaFile>| {
            let msg = app.open.as_mut().unwrap().messages.get_mut(&id).unwrap();
            (msg.source_text, msg.file) = (text.into(), file);
        };
        let copy_the_words = |app: &mut App| {
            set(app, "the words", None);
            (app.toast, app.status) = (None, None);
            press(app, KeyCode::Char('y'), KeyModifiers::NONE);
            assert_eq!(copied(app).as_deref(), Some("the words"));
        };

        // The link `Y` asked for.
        press(&mut app, KeyCode::Char('Y'), KeyModifiers::NONE);
        copy_the_words(&mut app);
        app.on_tg(TgEvent::MessageLink {
            chat_id,
            message_id: id,
            link: Ok("https://t.me/c/1/7".into()),
        });
        assert_eq!(copied(&app).as_deref(), Some("the words"), "not the link");

        // A file being downloaded to copy.
        let file = MediaFile {
            id: 31,
            label: "report.pdf".into(),
            photo: false,
            downloaded: false,
        };
        set(&mut app, "", Some(file));
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert!(app.copying.contains_key(&31), "downloading it");
        copy_the_words(&mut app);
        assert!(app.copying.is_empty());
        app.on_tg(TgEvent::Downloaded {
            file_id: 31,
            path: Some("/nowhere/report.pdf".into()),
        });
        assert_eq!(copied(&app).as_deref(), Some("the words"), "not the file");
        assert_eq!(app.status, None);

        // A photo decoding to copy.
        let decoded = |copy| {
            ClipboardEvent::Decoded(Decoded {
                copy,
                label: "Photo".into(),
                image: Err("no pixels".into()),
            })
        };
        let asked = app.copies;
        copy_the_words(&mut app);
        app.on_clipboard(decoded(asked));
        assert_eq!(app.status, None, "not the photo");
        app.on_clipboard(decoded(app.copies));
        assert!(app.status.is_some(), "the newest copy's is");
    }

    #[test]
    fn g_s_lists_who_has_seen_your_message_or_says_when_they_read_it() {
        use crate::seen::{Seen, Viewer};
        let mut app = test_app("seen-by");
        app.focus = Focus::Messages;
        let id = plain_message(&mut app);
        let chat_id = app.open.as_ref().unwrap().chat_id;
        app.chats.add_local(chat_id, "Hiking", None).peer = Some(Peer::Supergroup(5));
        app.users.insert(2, "Chardy".into());
        let yours = |app: &mut App, outgoing| {
            let open = app.open.as_mut().unwrap();
            open.messages.get_mut(&id).unwrap().outgoing = outgoing;
        };
        let g_s = |app: &mut App| {
            app.status = None;
            press(app, KeyCode::Char('g'), KeyModifiers::NONE);
            press(app, KeyCode::Char('s'), KeyModifiers::NONE);
        };
        let answer = |app: &App, seen| TgEvent::Seen {
            request: app.seen_asked,
            seen: Ok(seen),
        };
        let viewed = || {
            Seen::By(vec![Viewer {
                user_id: 2,
                date: 1_700_000_000,
            }])
        };

        yours(&mut app, false);
        g_s(&mut app);
        assert!(app.seen.is_none() && app.picker.is_none());
        let said = app.status.take().unwrap_or_default();
        assert!(said.contains("only of your own messages"), "{said}");

        // Your own: the list comes up at once, and fills in.
        yours(&mut app, true);
        g_s(&mut app);
        let listed = |app: &App| app.seen.as_ref().unwrap().viewers.as_ref().map(Vec::len);
        assert_eq!(listed(&app), None, "asked");
        let mut earlier = answer(&app, viewed());
        if let TgEvent::Seen { request, .. } = &mut earlier {
            *request -= 1;
        }
        app.on_tg(earlier);
        assert_eq!(listed(&app), None, "an earlier question's");
        app.on_tg(answer(&app, viewed()));
        let screen: Vec<String> = grid(&mut app, 120)
            .into_iter()
            .map(|r| r.into_iter().collect())
            .collect();
        let shows = |s: &str| screen.iter().any(|r| r.contains(s));
        assert!(shows("Seen by (1)") && shows("Chardy"), "{screen:#?}");
        assert!(screen.last().unwrap().contains("Enter write to them"));
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.seen.is_none() && app.finding.is_some());

        // Refused, it closes and says why; closed, a late list stays away.
        app.finding = None;
        g_s(&mut app);
        app.on_tg(answer(&app, Seen::No("Not read yet")));
        assert!(app.seen.is_none());
        assert_eq!(app.status.take().as_deref(), Some("Not read yet"));
        g_s(&mut app);
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        app.on_tg(answer(&app, viewed()));
        assert!(app.seen.is_none());

        // With one person there's no list: when they read it is said, unless
        // the chat was left meanwhile.
        let chat = app.chats.add_local(chat_id, "Chardy", None);
        (chat.is_private, chat.peer) = (true, Some(Peer::User(2)));
        g_s(&mut app);
        assert!(app.seen.is_none());
        app.on_tg(answer(&app, Seen::Read(1_700_000_000)));
        let said = app.status.take().unwrap_or_default();
        assert!(said.starts_with("Read: "), "{said}");
        g_s(&mut app);
        app.leave_messages();
        app.on_tg(answer(&app, Seen::Read(1_700_000_000)));
        assert_eq!(app.status, None, "not said");
    }

    /// The first plain message, made yours, in a group if `group`, else in a
    /// chat with one person.
    fn your_message_in(app: &mut App, group: bool) -> (i64, i64) {
        app.focus = Focus::Messages;
        let id = plain_message(app);
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let peer = if group {
            Peer::Supergroup(5)
        } else {
            Peer::User(2)
        };
        let chat = app.chats.add_local(chat_id, "Hiking", None);
        (chat.is_private, chat.peer) = (!group, Some(peer));
        app.open
            .as_mut()
            .unwrap()
            .messages
            .get_mut(&id)
            .unwrap()
            .outgoing = true;
        (chat_id, id)
    }

    /// TDLib's answer to the last `gs`.
    fn told(app: &App, seen: Result<Seen, String>) -> TgEvent {
        TgEvent::Seen {
            request: app.seen_asked,
            seen,
        }
    }

    fn press_g_s(app: &mut App) {
        app.status = None;
        press(app, KeyCode::Char('g'), KeyModifiers::NONE);
        press(app, KeyCode::Char('s'), KeyModifiers::NONE);
    }

    fn deleted(chat_id: i64, message_ids: Vec<i64>) -> TgEvent {
        TgEvent::Update(Box::new(Update::DeleteMessages(
            tdlib_rs::types::UpdateDeleteMessages {
                chat_id,
                message_ids,
                is_permanent: true,
                from_cache: false,
            },
        )))
    }

    #[test]
    fn seen_by_closes_once_its_message_is_deleted() {
        let mut app = test_app("seen-deleted");
        let (chat_id, id) = your_message_in(&mut app, true);
        press_g_s(&mut app);
        assert!(app.seen.is_some());
        app.on_tg(deleted(chat_id, vec![id + 1000]));
        assert!(app.seen.is_some(), "another message went");
        app.on_tg(deleted(chat_id, vec![id]));
        assert!(app.seen.is_none());

        // With one person, when it was read isn't said of a message gone.
        let mut app = test_app("seen-deleted-read");
        let (chat_id, id) = your_message_in(&mut app, false);
        press_g_s(&mut app);
        app.on_tg(deleted(chat_id, vec![id]));
        app.on_tg(told(&app, Ok(Seen::Read(1_700_000_000))));
        assert_eq!(app.status, None, "not said");
    }

    #[test]
    fn seen_by_says_played_by_for_a_voice_message_another_app_plays() {
        let mut app = test_app("seen-played");
        let (_, id) = your_message_in(&mut app, true);
        let msg = app.open.as_mut().unwrap().messages.get_mut(&id).unwrap();
        // An MP3 or M4A one: no waveform here.
        (msg.voice_or_video_note, msg.voice) = (true, None);
        press_g_s(&mut app);
        let rows = screen_rows(&mut app, 120);
        assert!(rows.iter().any(|r| r.contains("Played by")), "{rows:#?}");
    }

    #[test]
    fn gs_says_why_telegram_tells_nothing_for_the_kind_of_chat_its_in() {
        let mut app = test_app("seen-untold");
        let (chat_id, id) = your_message_in(&mut app, true);
        press_g_s(&mut app);
        app.on_tg(told(&app, Ok(Seen::Untold)));
        let said = app.status.take().unwrap_or_default();
        assert!(said.contains("small groups"), "{said}");
        assert!(!said.contains("week"), "Telegram's to change: {said}");

        let chat = app.chats.add_local(chat_id, "Chardy", None);
        (chat.is_private, chat.peer) = (true, Some(Peer::User(2)));
        press_g_s(&mut app);
        app.on_tg(told(&app, Ok(Seen::Untold)));
        assert_eq!(app.status.take().as_deref(), Some("Not read yet"), "no ✓✓");
        app.chats.set_read_outbox(chat_id, id);
        press_g_s(&mut app);
        app.on_tg(told(&app, Ok(Seen::Untold)));
        let said = app.status.take().unwrap_or_default();
        assert!(
            said.starts_with("Read") && said.contains("doesn't say when"),
            "{said}"
        );
    }

    #[test]
    fn gs_says_a_refusal_only_while_its_answer_is_awaited() {
        let mut app = test_app("seen-refused");
        your_message_in(&mut app, true);
        let why = "Too Many Requests: retry after 9";
        press_g_s(&mut app);
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        app.on_tg(told(&app, Err(why.into())));
        assert_eq!(app.status, None, "the popup was closed");
        press_g_s(&mut app);
        app.on_tg(told(&app, Err(why.into())));
        assert!(app.seen.is_none(), "nobody to list");
        assert_eq!(app.status.as_deref(), Some(why));
    }

    #[test]
    fn gs_says_why_saved_messages_and_channels_have_nobody_to_list() {
        // Whoever sent it: one forwarded there, another admin's post.
        let theirs = |app: &mut App, id| {
            let open = app.open.as_mut().unwrap();
            open.messages.get_mut(&id).unwrap().outgoing = false;
        };
        let mut app = test_app("seen-saved");
        let (chat_id, id) = your_message_in(&mut app, true);
        app.chats.set_my_id(chat_id);
        theirs(&mut app, id);
        press_g_s(&mut app);
        assert!(app.seen.is_none());
        let said = app.status.take().unwrap_or_default();
        assert!(said.contains("Saved Messages"), "{said}");

        let mut app = test_app("seen-channel");
        let (chat_id, id) = your_message_in(&mut app, true);
        app.chats.add_local(chat_id, "News", None).is_channel = true;
        theirs(&mut app, id);
        press_g_s(&mut app);
        assert!(app.seen.is_none());
        let said = app.status.take().unwrap_or_default();
        assert!(said.contains("channel"), "{said}");
    }

    #[test]
    fn logging_out_forgets_the_read_time_asked_for() {
        let mut app = test_app("seen-logout");
        your_message_in(&mut app, false);
        press_g_s(&mut app);
        assert!(app.asking_read.is_some());
        app.forget_session();
        assert_eq!(app.asking_read, None);
    }

    #[test]
    fn a_read_time_is_said_only_while_the_cursor_is_on_its_message_with_the_keys() {
        let mut app = test_app("seen-cursor-moved");
        let (_, id) = your_message_in(&mut app, false);
        let read = |app: &App| told(app, Ok(Seen::Read(1_700_000_000)));
        let said = |app: &App| app.status.clone().unwrap_or_default();
        press_g_s(&mut app);
        let open = app.open.as_mut().unwrap();
        let other = *open.messages.keys().find(|&&k| k != id).unwrap();
        open.selected = Some(other);
        app.on_tg(read(&app));
        assert!(!said(&app).starts_with("Read"), "{}", said(&app));

        app.open.as_mut().unwrap().selected = Some(id);
        press_g_s(&mut app);
        app.focus = Focus::Chats;
        app.on_tg(read(&app));
        assert!(
            !said(&app).starts_with("Read"),
            "keys elsewhere: {}",
            said(&app)
        );

        // A message of another chat, with the same id, isn't it.
        app.focus = Focus::Messages;
        press_g_s(&mut app);
        app.open.as_mut().unwrap().chat_id += 1;
        app.on_tg(read(&app));
        assert!(
            !said(&app).starts_with("Read"),
            "another chat: {}",
            said(&app)
        );
        app.open.as_mut().unwrap().chat_id -= 1;

        app.focus = Focus::Messages;
        press_g_s(&mut app);
        app.on_tg(read(&app));
        assert!(said(&app).starts_with("Read: "), "{}", said(&app));
    }

    #[test]
    fn gs_keeps_the_cursor_on_its_message_while_new_ones_come() {
        let mut app = test_app("seen-following");
        let (_, id) = your_message_in(&mut app, false);
        let open = app.open.as_mut().unwrap();
        let mut later = open.messages.split_off(&(id + 1));
        open.selected = None;
        press_g_s(&mut app);
        // Someone writes meanwhile.
        let (_, arrived) = later.pop_first().expect("a message after it");
        app.open.as_mut().unwrap().messages.insert(id + 1, arrived);
        app.on_tg(told(&app, Ok(Seen::Read(1_700_000_000))));
        let said = app.status.clone().unwrap_or_default();
        assert!(said.starts_with("Read: "), "{said}");
    }

    #[test]
    fn a_late_answer_to_an_earlier_gs_doesnt_fill_the_popup_opened_since() {
        use crate::seen::Viewer;
        let mut app = test_app("seen-reopened");
        your_message_in(&mut app, true);
        let by = |n: i64| {
            let date = 1_700_000_000;
            Ok(Seen::By(
                (1..=n).map(|user_id| Viewer { user_id, date }).collect(),
            ))
        };
        press_g_s(&mut app);
        let first = told(&app, by(2));
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        press_g_s(&mut app);
        app.on_tg(told(&app, by(3)));
        app.on_tg(first);
        let listed = app
            .seen
            .as_ref()
            .and_then(|s| s.viewers.as_ref())
            .map(Vec::len);
        assert_eq!(listed, Some(3));
    }

    #[test]
    fn gs_again_while_its_answer_is_on_its_way_asks_nothing_more() {
        let mut app = test_app("seen-again");
        your_message_in(&mut app, false);
        press_g_s(&mut app);
        let asked = app.seen_asked;
        press_g_s(&mut app);
        assert_eq!(app.seen_asked, asked, "asked once");
        let status = screen_rows(&mut app, 250).pop().unwrap();
        assert!(status.contains("Asking Telegram…"), "{status}");
    }

    #[test]
    fn the_status_bar_says_asking_only_while_the_answer_would_be_said() {
        let mut app = test_app("seen-asking");
        let (chat_id, id) = your_message_in(&mut app, false);
        let asking = |app: &mut App| {
            let status = screen_rows(app, 250).pop().unwrap();
            status.contains("Asking Telegram…")
        };
        press_g_s(&mut app);
        assert!(asking(&mut app));
        let open = app.open.as_mut().unwrap();
        let other = *open.messages.keys().find(|&&k| k != id).unwrap();
        open.selected = Some(other);
        assert!(!asking(&mut app), "moved off it");
        app.open.as_mut().unwrap().selected = Some(id);
        assert!(asking(&mut app), "back on it");
        app.on_tg(deleted(chat_id, vec![id]));
        assert!(!asking(&mut app), "deleted");
    }

    #[test]
    fn the_message_panes_hints_name_gs() {
        let mut app = test_app("seen-hint");
        app.focus = Focus::Messages;
        let status = screen_rows(&mut app, 250).pop().unwrap();
        assert!(status.contains("gs who saw it"), "{status}");
    }

    #[test]
    fn shift_y_copies_the_link_to_the_message_under_the_cursor() {
        let mut app = test_app("message-link");
        app.focus = Focus::Messages;
        app.toast = None;
        let open = app.open.as_mut().unwrap();
        let chat_id = open.chat_id;
        let id = *open.messages.keys().next().unwrap();
        open.selected = Some(id);
        let answer = |message_id, link: &str| TgEvent::MessageLink {
            chat_id,
            message_id,
            link: Ok(link.into()),
        };
        let copied = |app: &App| app.toast.as_ref().map(|t| t.detail.clone());

        press(&mut app, KeyCode::Char('Y'), KeyModifiers::NONE);
        app.on_tg(answer(id + 1000, "https://t.me/c/1/999"));
        assert_eq!(copied(&app), None, "another message's link");
        app.on_tg(answer(id, "https://t.me/c/1/7"));
        assert_eq!(copied(&app).as_deref(), Some("https://t.me/c/1/7"));

        // Once only, and never after leaving the chat.
        app.toast = None;
        app.on_tg(answer(id, "https://t.me/c/1/7"));
        assert_eq!(copied(&app), None, "a second answer");
        press(&mut app, KeyCode::Char('Y'), KeyModifiers::NONE);
        app.leave_messages();
        app.on_tg(answer(id, "https://t.me/c/1/7"));
        assert_eq!(copied(&app), None, "the chat was left");

        // A group that doesn't allow copying: `y` copies nothing, not even
        // its web links, and says `Y` copies a link to it, which it does.
        app.chats.add_local(chat_id, "Hiking", None).peer = Some(Peer::Supergroup(5));
        let open = app.open.as_mut().unwrap();
        let msg = open.messages.get_mut(&id).unwrap();
        msg.saveable = false;
        msg.links = vec![Link {
            url: "https://vnexpress.net/".into(),
            disguise: None,
        }];
        app.toast = None;
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert_eq!(copied(&app), None, "neither its words nor its link");
        assert!(app.menu.is_none());
        let said = app.status.take().unwrap_or_default();
        assert!(said.contains("Y copies a link to it"), "{said}");
        press(&mut app, KeyCode::Char('Y'), KeyModifiers::NONE);
        assert!(app.menu.is_none(), "only ever the message's link");
        app.on_tg(answer(id, "https://t.me/c/1/7"));
        assert_eq!(copied(&app).as_deref(), Some("https://t.me/c/1/7"));
        // Telegram makes no links to messages in other chats, nor to one
        // that destroys itself.
        let destruct = crate::secret::Destruct {
            after: 30,
            on_open: false,
            ends: None,
        };
        for (peer, destruct) in [
            (Peer::User(5), None),
            (Peer::BasicGroup(5), None),
            (Peer::Supergroup(5), Some(destruct)),
        ] {
            app.chats.add_local(chat_id, "Hiking", None).peer = Some(peer);
            let open = app.open.as_mut().unwrap();
            open.messages.get_mut(&id).unwrap().destruct = destruct;
            press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
            let said = app.status.take().unwrap_or_default();
            assert!(!said.is_empty() && !said.contains("Y copies"), "{said}");
        }
        let open = app.open.as_mut().unwrap();
        open.messages.get_mut(&id).unwrap().destruct = None;

        // Telegram's refusal is said.
        press(&mut app, KeyCode::Char('Y'), KeyModifiers::NONE);
        app.on_tg(TgEvent::MessageLink {
            chat_id,
            message_id: id,
            link: Err("Public message links are available only for messages in supergroups and channel chats".into()),
        });
        assert!(
            app.status
                .as_deref()
                .is_some_and(|s| s.contains("supergroups"))
        );
    }

    #[test]
    fn g_r_lists_who_reacted_where_telegram_shows_it() {
        use crate::reactions::{Reaction, ReactionKind};
        use crate::who_reacted::Added;
        let mut app = test_app("who-reacted");
        app.focus = Focus::Messages;
        let heart = ReactionKind::Emoji("❤️".into());
        let open = app.open.as_mut().unwrap();
        let chat_id = open.chat_id;
        let id = *open.messages.keys().next().unwrap();
        open.selected = Some(id);
        open.messages.get_mut(&id).unwrap().reactions.clear();
        let g_r = |app: &mut App| {
            press(app, KeyCode::Char('g'), KeyModifiers::NONE);
            press(app, KeyCode::Char('r'), KeyModifiers::NONE);
        };
        g_r(&mut app);
        assert!(app.who_reacted.is_none());
        assert_eq!(
            app.status.take().as_deref(),
            Some("No reactions on this message")
        );

        let msg = app.open.as_mut().unwrap().messages.get_mut(&id).unwrap();
        msg.reactions = vec![
            Reaction {
                kind: heart.clone(),
                count: 2,
                chosen: false,
            },
            reaction("🔥", 1),
        ];
        g_r(&mut app);
        assert!(app.who_reacted.is_none(), "where Telegram doesn't show it");
        assert!(
            app.status
                .take()
                .is_some_and(|s| s.contains("doesn't show who reacted"))
        );

        app.open
            .as_mut()
            .unwrap()
            .messages
            .get_mut(&id)
            .unwrap()
            .can_list_reactions = true;
        g_r(&mut app);
        let asked = app
            .who_reacted
            .as_ref()
            .and_then(|r| r.asking)
            .expect("the first page");
        let (user, name) = app
            .users
            .iter()
            .next()
            .map(|(&id, n)| (id, n.clone()))
            .unwrap();
        let page = |request| TgEvent::AddedReactions {
            chat_id,
            request,
            page: Ok((
                vec![Added {
                    who: Sender::User(user),
                    kind: heart.clone(),
                    date: 0,
                }],
                String::new(),
            )),
        };
        app.on_tg(page(asked + 7));
        assert!(
            app.who_reacted.as_ref().unwrap().rows.is_empty(),
            "another request's page"
        );
        app.on_tg(page(asked));
        let screen: Vec<String> = grid(&mut app, 120)
            .into_iter()
            .map(|r| r.into_iter().collect())
            .collect();
        assert!(screen.iter().any(|r| r.contains(&name)), "{screen:#?}");
        let status = screen.last().unwrap();
        assert!(
            status.contains("Tab or h/l reaction"),
            "its own keys: {status}"
        );

        // A tab per reaction asks for its own people.
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        let list = app.who_reacted.as_ref().unwrap();
        assert_eq!(list.tab, 1);
        assert!(list.asking.is_some_and(|a| a != asked));
        app.on_tg(page(list.asking.unwrap()));
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.who_reacted.is_none());
        assert!(app.finding.is_some(), "their chat is looked up");
    }

    fn reaction(emoji: &str, count: i32) -> crate::reactions::Reaction {
        crate::reactions::Reaction {
            kind: crate::reactions::ReactionKind::Emoji(emoji.into()),
            count,
            chosen: false,
        }
    }

    /// `gr` on the first message, which has `reactions`, where Telegram
    /// shows who added them.
    fn who_reacted_open(app: &mut App, reactions: Vec<crate::reactions::Reaction>) -> (i64, i64) {
        app.focus = Focus::Messages;
        let open = app.open.as_mut().unwrap();
        let chat_id = open.chat_id;
        let id = *open.messages.keys().next().unwrap();
        open.selected = Some(id);
        let msg = open.messages.get_mut(&id).unwrap();
        (msg.reactions, msg.can_list_reactions) = (reactions, true);
        press(app, KeyCode::Char('g'), KeyModifiers::NONE);
        press(app, KeyCode::Char('r'), KeyModifiers::NONE);
        assert!(app.who_reacted.is_some());
        (chat_id, id)
    }

    fn screen_rows(app: &mut App, width: u16) -> Vec<String> {
        grid(app, width)
            .into_iter()
            .map(|r| r.into_iter().collect())
            .collect()
    }

    /// TDLib's answer to the page `gr` asked for: `who`, with their
    /// reactions.
    fn who_reacted_answer(app: &mut App, who: Vec<(i64, crate::reactions::ReactionKind)>) {
        let list = app.who_reacted.as_ref().unwrap();
        let (chat_id, request) = (list.chat_id, list.asking.expect("a page asked for"));
        let added = who
            .into_iter()
            .map(|(id, kind)| crate::who_reacted::Added {
                who: Sender::User(id),
                kind,
                date: 0,
            })
            .collect();
        app.on_tg(TgEvent::AddedReactions {
            chat_id,
            request,
            page: Ok((added, String::new())),
        });
    }

    #[test]
    fn who_reacted_closes_once_its_message_is_deleted() {
        let mut app = test_app("who-reacted-deleted");
        let (chat_id, id) = who_reacted_open(&mut app, vec![reaction("👍", 2)]);
        let deleted = |message_ids| {
            TgEvent::Update(Box::new(Update::DeleteMessages(
                tdlib_rs::types::UpdateDeleteMessages {
                    chat_id,
                    message_ids,
                    is_permanent: true,
                    from_cache: false,
                },
            )))
        };
        app.on_tg(deleted(vec![id + 1000]));
        assert!(app.who_reacted.is_some(), "another message went");
        app.on_tg(deleted(vec![id]));
        assert!(app.who_reacted.is_none());
    }

    #[test]
    fn who_reacted_offers_only_the_keys_that_do_something() {
        let mut app = test_app("who-reacted-hints");
        app.focus = Focus::Messages;
        let status = screen_rows(&mut app, 250).pop().unwrap();
        assert!(status.contains("gr who reacted"), "{status}");
        // The popup's border, and the status bar.
        let hints = |app: &mut App| {
            let rows = screen_rows(app, 250);
            let top = rows.iter().position(|r| r.contains(" Reactions ")).unwrap();
            let bottom = top + rows[top..].iter().position(|r| r.contains('╯')).unwrap();
            [rows[bottom].clone(), rows.last().unwrap().clone()]
        };
        let user = *app.users.keys().next().unwrap();
        let thumbs = crate::reactions::ReactionKind::Emoji("👍".into());
        for reactions in [
            vec![reaction("👍", 2)],
            vec![reaction("👍", 2), reaction("🔥", 1)],
        ] {
            let tabs = reactions.len() > 1;
            app.who_reacted = None;
            who_reacted_open(&mut app, reactions);
            for hints in hints(&mut app) {
                assert_eq!(hints.contains("Tab"), tabs, "{hints}");
                assert!(!hints.contains("Enter"), "nobody to write to yet: {hints}");
                assert!(hints.contains("Esc") && !hints.contains("j/k"), "{hints}");
            }
            who_reacted_answer(&mut app, vec![(user, thumbs.clone())]);
            for hints in hints(&mut app) {
                assert_eq!(hints.contains("Tab"), tabs, "{hints}");
                assert!(hints.contains("Enter"), "{hints}");
            }
            let status = screen_rows(&mut app, 250).pop().unwrap();
            assert!(
                status.contains("write to them") && status.contains("j/k"),
                "{status}"
            );
            assert!(
                !status.contains("reply"),
                "not the messages' keys: {status}"
            );
        }
    }

    #[test]
    fn who_reacted_says_a_refusal_only_while_its_page_is_awaited() {
        let mut app = test_app("who-reacted-refused");
        let (chat_id, _) = who_reacted_open(&mut app, vec![reaction("👍", 2)]);
        let asked = app.who_reacted.as_ref().unwrap().asking.unwrap();
        let why = "Too Many Requests: retry after 9";
        let refused = |request| TgEvent::AddedReactions {
            chat_id,
            request,
            page: Err(why.into()),
        };
        app.status = None;
        app.on_tg(refused(asked + 7));
        assert_eq!(app.status, None, "another request's");
        app.on_tg(refused(asked));
        assert_eq!(app.status.as_deref(), Some(why));
        app.status = None;
        app.on_tg(refused(asked));
        assert_eq!(app.status, None, "said once");
        app.who_reacted = None;
        app.on_tg(refused(asked));
        assert_eq!(app.status, None, "the popup is gone");
    }

    #[test]
    fn who_reacted_offers_j_and_says_so_when_a_page_is_refused() {
        let mut app = test_app("who-reacted-refused-hints");
        let (chat_id, _) = who_reacted_open(&mut app, vec![reaction("👍", 2)]);
        let refuse = |app: &mut App| {
            let request = app.who_reacted.as_ref().unwrap().asking.unwrap();
            app.on_tg(TgEvent::AddedReactions {
                chat_id,
                request,
                page: Err("Too Many Requests: retry after 9".into()),
            });
        };
        // The popup's border, the row under its tabs, and the status bar.
        let shown = |app: &mut App| {
            let rows = screen_rows(app, 250);
            let top = rows.iter().position(|r| r.contains(" Reactions ")).unwrap();
            let bottom = top + rows[top..].iter().position(|r| r.contains('╯')).unwrap();
            let status = rows.last().unwrap().clone();
            (rows[bottom].clone(), rows[top + 2].clone(), status)
        };
        refuse(&mut app);
        let (border, _, status) = shown(&mut app);
        for hints in [border, status] {
            assert!(
                hints.contains("`j` try again") || hints.contains("j try again"),
                "{hints}"
            );
        }

        press(&mut app, KeyCode::Char('j'), KeyModifiers::NONE);
        let request = app
            .who_reacted
            .as_ref()
            .unwrap()
            .asking
            .expect("asked again");
        let user = *app.users.keys().next().unwrap();
        app.on_tg(TgEvent::AddedReactions {
            chat_id,
            request,
            page: Ok((
                vec![crate::who_reacted::Added {
                    who: Sender::User(user),
                    kind: crate::reactions::ReactionKind::Emoji("👍".into()),
                    date: 0,
                }],
                "more".into(),
            )),
        });
        refuse(&mut app);
        let (border, note, _) = shown(&mut app);
        assert!(note.contains("didn't send the rest"), "{note}");
        assert!(border.contains("Enter"), "{border}");
    }

    #[test]
    fn who_reacted_stays_up_while_its_message_is_unloaded() {
        let mut app = test_app("who-reacted-unloaded");
        let (chat_id, id) = who_reacted_open(&mut app, vec![reaction("👍", 2)]);
        app.open.as_mut().unwrap().messages.remove(&id);
        app.on_tg(TgEvent::Update(Box::new(Update::MessageInteractionInfo(
            tdlib_rs::types::UpdateMessageInteractionInfo {
                chat_id,
                message_id: id,
                interaction_info: None,
            },
        ))));
        assert!(app.who_reacted.is_some(), "nothing says its reactions went");
    }

    #[test]
    fn who_reacted_lines_names_up_after_reactions_of_any_width() {
        let mut app = test_app("who-reacted-columns");
        let custom = crate::reactions::ReactionKind::Custom(5);
        let reactions = vec![
            reaction("👍", 1),
            crate::reactions::Reaction {
                kind: custom.clone(),
                count: 1,
                chosen: false,
            },
        ];
        who_reacted_open(&mut app, reactions);
        let users: Vec<(i64, String)> = app
            .users
            .iter()
            .take(2)
            .map(|(&id, name)| (id, name.clone()))
            .collect();
        let thumbs = crate::reactions::ReactionKind::Emoji("👍".into());
        who_reacted_answer(&mut app, vec![(users[0].0, thumbs), (users[1].0, custom)]);
        let screen = grid(&mut app, 120);
        let top = screen_rows(&mut app, 120)
            .iter()
            .position(|r| r.contains(" Reactions "))
            .unwrap() as u16;
        let rows = top + 3..top + 5;
        let (first, _) = cell_of(&screen, rows.clone(), &users[0].1);
        let (second, _) = cell_of(&screen, rows, &users[1].1);
        assert_eq!(first, second, "{screen:?}");
    }

    #[test]
    fn who_reacted_calls_its_first_tab_all_of_them_in_russian() {
        let mut app = test_app("who-reacted-ru");
        who_reacted_open(&mut app, vec![reaction("👍", 2), reaction("🔥", 1)]);
        lang::set(lang::Lang::Ru);
        let rows = screen_rows(&mut app, 120);
        lang::set(lang::Lang::En);
        let top = rows.iter().position(|r| r.contains(" Реакции ")).unwrap();
        assert!(rows[top + 1].contains(" Все 3 "), "{rows:#?}");
    }

    #[test]
    fn who_reacted_keeps_the_tab_picked_in_sight() {
        let mut app = test_app("who-reacted-tabs");
        let emoji = [
            "👍", "🔥", "🎉", "😁", "😢", "🤔", "👏", "🙏", "😱", "🤯", "💯", "🥰",
        ];
        let reactions = emoji
            .iter()
            .zip(5001..)
            .map(|(e, n)| reaction(e, n))
            .collect();
        who_reacted_open(&mut app, reactions);
        for _ in 0..emoji.len() {
            press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        }
        assert_eq!(app.who_reacted.as_ref().unwrap().tab, emoji.len());
        let rows = screen_rows(&mut app, 120);
        let top = rows.iter().position(|r| r.contains(" Reactions ")).unwrap();
        assert!(rows[top + 1].contains("5012"), "{rows:#?}");
    }

    #[test]
    fn who_reacted_goes_on_to_the_next_photo_when_the_one_asked_about_loses_its_reactions() {
        let mut app = test_app("who-reacted-album");
        app.focus = Focus::Messages;
        let first = plain_message(&mut app);
        let ids: Vec<i64> = {
            let open = app.open.as_ref().unwrap();
            open.messages
                .range(first..)
                .take(3)
                .map(|(&id, _)| id)
                .collect()
        };
        for (&id, side) in ids.iter().zip([50, 60, 70]) {
            make_photo(&mut app, id, side);
        }
        let open = app.open.as_mut().unwrap();
        let chat_id = open.chat_id;
        for &id in &ids {
            let msg = open.messages.get_mut(&id).unwrap();
            (msg.album, msg.state, msg.can_list_reactions) = (7, SendState::Sent, true);
            msg.reactions.clear();
        }
        for id in [ids[0], ids[2]] {
            open.messages.get_mut(&id).unwrap().reactions = vec![reaction("👍", 1)];
        }
        open.selected = Some(ids[1]);
        press(&mut app, KeyCode::Char('g'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('r'), KeyModifiers::NONE);
        let asked = app.who_reacted.as_ref().and_then(|l| l.asking);
        let asked = asked.expect("the first photo's people");

        // Its 👍 is taken back while the page is on its way.
        app.on_tg(TgEvent::Update(Box::new(Update::MessageInteractionInfo(
            tdlib_rs::types::UpdateMessageInteractionInfo {
                chat_id,
                message_id: ids[0],
                interaction_info: None,
            },
        ))));
        assert!(app.who_reacted.is_some(), "the third photo still has one");
        app.on_tg(TgEvent::AddedReactions {
            chat_id,
            request: asked,
            page: Ok((Vec::new(), String::new())),
        });
        let list = app.who_reacted.as_ref().unwrap();
        assert!(
            list.asking.is_some_and(|a| a != asked),
            "the third's asked for"
        );
    }

    #[test]
    fn who_reacted_follows_the_reactions_and_closes_once_none_are_left() {
        use tdlib_rs::enums::ReactionType;
        use tdlib_rs::types::{
            MessageInteractionInfo, MessageReaction, MessageReactions, ReactionTypeEmoji,
            UpdateMessageInteractionInfo,
        };
        let mut app = test_app("who-reacted-follows");
        let (chat_id, id) = who_reacted_open(&mut app, vec![reaction("👍", 2), reaction("🔥", 1)]);
        let update = |counts: &[(&str, i32)]| {
            let reactions = counts
                .iter()
                .map(|&(emoji, count)| MessageReaction {
                    r#type: ReactionType::Emoji(ReactionTypeEmoji {
                        emoji: emoji.into(),
                    }),
                    total_count: count,
                    is_chosen: false,
                    used_sender_id: None,
                    recent_sender_ids: Vec::new(),
                })
                .collect();
            let info = MessageInteractionInfo {
                view_count: 0,
                forward_count: 0,
                reply_info: None,
                reactions: Some(MessageReactions {
                    reactions,
                    are_tags: false,
                    paid_reactors: Vec::new(),
                    can_get_added_reactions: true,
                }),
            };
            TgEvent::Update(Box::new(Update::MessageInteractionInfo(
                UpdateMessageInteractionInfo {
                    chat_id,
                    message_id: id,
                    interaction_info: Some(info),
                },
            )))
        };
        app.on_tg(update(&[("👍", 2), ("🔥", 1), ("🎉", 4)]));
        let list = app.who_reacted.as_ref().expect("still up");
        assert_eq!(list.tabs.len(), 4, "🎉 has a tab");
        assert_eq!(list.tabs[0].1, 7);
        app.on_tg(update(&[]));
        assert!(app.who_reacted.is_none(), "nobody left to list");
    }

    #[test]
    fn a_comment_follows_what_telegram_says_of_it_while_the_comments_are_up() {
        use tdlib_rs::{enums, types};
        let mut app = test_app("comments-updates");
        app.focus = Focus::Comments;
        let mut comments = crate::comments::Comments::new((-100, 7), true);
        comments.found(-500, 9);
        comments.open.loading = None;
        app.comments = Some(comments);
        let comment = |id, state| types::Message {
            is_outgoing: true,
            sending_state: state,
            topic_id: Some(enums::MessageTopic::Thread(types::MessageTopicThread {
                message_thread_id: 9,
            })),
            ..tdlib_text(-500, id, "nice post")
        };
        let state = |app: &App, id| {
            let open = &app.comments.as_ref().unwrap().open;
            open.messages.get(&id).map(|m| m.state)
        };
        let pending = || Some(enums::MessageSendingState::Pending(Default::default()));
        let error = || types::Error {
            code: 400,
            message: "CHAT_WRITE_FORBIDDEN".into(),
        };
        let failed = |can_retry| {
            Some(enums::MessageSendingState::Failed(
                types::MessageSendingStateFailed {
                    error: error(),
                    can_retry,
                    need_another_sender: false,
                    need_another_reply_quote: false,
                    need_drop_reply: false,
                    required_paid_message_star_count: 0,
                    retry_after: 0.0,
                },
            ))
        };
        let arrives = |app: &mut App, id| {
            app.on_update(Update::NewMessage(types::UpdateNewMessage {
                message: comment(id, pending()),
            }));
        };

        // Sent: it's no longer on its way, under its real id.
        arrives(&mut app, 50);
        assert_eq!(state(&app, 50), Some(SendState::Pending));
        app.on_update(Update::MessageSendSucceeded(
            types::UpdateMessageSendSucceeded {
                message: comment(51, None),
                old_message_id: 50,
            },
        ));
        assert_eq!(state(&app, 50), None);
        assert_eq!(state(&app, 51), Some(SendState::Sent));

        // Not sent: Enter sends it again, unless Telegram won't take it.
        for (id, can_retry) in [(60, true), (70, false)] {
            arrives(&mut app, id);
            app.on_update(Update::MessageSendFailed(types::UpdateMessageSendFailed {
                message: comment(id + 1, failed(can_retry)),
                old_message_id: id,
                error: error(),
            }));
            assert_eq!(state(&app, id), None);
            assert_eq!(state(&app, id + 1), Some(SendState::Failed { can_retry }));
            app.status = None;
            press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            let refused = app.status.take();
            assert_eq!(refused.is_none(), can_retry, "{refused:?}");
        }

        // Edited, reacted to, deleted.
        app.on_update(Update::MessageContent(types::UpdateMessageContent {
            chat_id: -500,
            message_id: 51,
            new_content: tdlib_text(-500, 51, "great post").content,
        }));
        app.on_update(Update::MessageEdited(types::UpdateMessageEdited {
            chat_id: -500,
            message_id: 51,
            edit_date: 1,
            reply_markup: None,
        }));
        let msg = &app.comments.as_ref().unwrap().open.messages[&51];
        assert_eq!((msg.text.as_str(), msg.edited), ("great post", true));
        app.on_update(Update::DeleteMessages(types::UpdateDeleteMessages {
            chat_id: -500,
            message_ids: vec![51],
            is_permanent: true,
            from_cache: false,
        }));
        assert_eq!(state(&app, 51), None);
        assert_eq!(state(&app, 61), Some(SendState::Failed { can_retry: true }));
    }

    #[test]
    fn y_copies_a_comment_unless_its_group_doesnt_allow_copying() {
        let mut app = test_app("comments-copy");
        app.focus = Focus::Comments;
        let mut comments = crate::comments::Comments::new((-100, 7), true);
        comments.found(-500, 9);
        comments.open.loading = None;
        comments
            .open
            .add_page(Page::Latest, crate::messages::tests::page(1..=3));
        app.comments = Some(comments);
        app.toast = None;
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        let copied = app.toast.take().map(|t| t.detail);
        assert_eq!(copied.as_deref(), Some("message 3"));

        let comments = app.comments.as_mut().unwrap();
        comments.open.messages.get_mut(&3).unwrap().saveable = false;
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert!(app.toast.is_none(), "nothing copied");
        assert_eq!(
            app.status.as_deref(),
            Some("This chat doesn't allow copying its messages")
        );
        assert!(app.comments.is_some(), "the comments stay up");

        // In an album, the caption is on the photo sent with it.
        let comments = app.comments.as_mut().unwrap();
        for id in [1, 2] {
            let msg = comments.open.messages.get_mut(&id).unwrap();
            msg.album = 7;
            msg.source_text.clear();
            msg.preview = Some(crate::messages::Preview {
                file_id: id as i32,
                width: 800,
                height: 600,
                thumbnail: None,
                look: crate::messages::Look::Photo,
            });
        }
        let captioned = comments.open.messages.get_mut(&1).unwrap();
        captioned.source_text = "the caption".into();
        comments.open.selected = Some(2);
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        let copied = app.toast.take().map(|t| t.detail);
        assert_eq!(copied.as_deref(), Some("the caption"));
    }

    #[test]
    fn c_shows_a_channel_posts_comments_beside_the_chat_and_i_writes_one() {
        let mut app = test_app("comments");
        app.focus = Focus::Messages;
        let open = app.open.as_mut().unwrap();
        let channel = open.chat_id;
        let post = *open.messages.keys().next().unwrap();
        open.selected = Some(post);
        press(&mut app, KeyCode::Char('c'), KeyModifiers::NONE);
        assert!(app.comments.is_none(), "a message that takes none");
        assert!(app.status.take().is_some());

        let open = app.open.as_mut().unwrap();
        open.messages.get_mut(&post).unwrap().comments = Some(3);
        press(&mut app, KeyCode::Char('c'), KeyModifiers::NONE);
        let thread = |app: &App| app.comments.as_ref().and_then(|c| c.thread);
        assert_eq!(thread(&app), None, "asked where they are");
        let found = |message_id| TgEvent::CommentThread {
            chat_id: channel,
            message_id,
            thread: Ok((-500, 9)),
        };
        app.on_tg(found(post + 1));
        assert_eq!(thread(&app), None, "another post's answer");
        app.on_tg(found(post));
        assert_eq!(thread(&app), Some((-500, 9)));
        assert_eq!(app.focus, Focus::Comments, "the keys go to them");
        assert_eq!(
            app.comments.as_ref().unwrap().open.loading,
            Some(Page::Latest)
        );

        // An answer to another page is dropped; the one asked for shows.
        app.on_tg(TgEvent::History {
            chat_id: -500,
            topic: Some(Topic::Thread(9)),
            page: Page::Older(1),
            messages: Some(Vec::new()),
        });
        let comments = app.comments.as_mut().unwrap();
        assert_eq!(comments.open.loading, Some(Page::Latest));
        comments.open.loading = None;
        comments
            .open
            .add_page(Page::Latest, crate::messages::tests::page(1..=3));
        let screen: Vec<String> = grid(&mut app, 120)
            .into_iter()
            .map(|r| r.into_iter().collect())
            .collect();
        assert!(
            screen.iter().any(|r| r.contains("message 3")),
            "{screen:#?}"
        );
        let status = screen.last().unwrap();
        assert!(status.contains("i write a comment"), "its keys: {status}");

        // `i` writes one in their own box, whose Esc leaves the comments up.
        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
        assert_eq!(app.focus, Focus::CommentInput);
        assert!(app.prompt.is_none(), "not in the status bar");
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.focus == Focus::Comments && app.comments.is_some());
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.comments.is_none());
        assert_eq!(app.focus, Focus::Messages, "back on the post");

        // Leaving the chat takes them away, and a late answer brings nothing.
        app.open
            .as_mut()
            .unwrap()
            .messages
            .get_mut(&post)
            .unwrap()
            .comments = Some(3);
        press(&mut app, KeyCode::Char('c'), KeyModifiers::NONE);
        app.close_message_popups();
        app.on_tg(found(post));
        assert!(app.comments.is_none());
    }

    /// `c` on the open chat's first message, a post with comments, and
    /// TDLib's answers: thread 9 of the group -500, "Discussion", whose
    /// newest page is `comments`. Returns the channel's id and the post's.
    fn open_comments_of_first(
        app: &mut App,
        comments: Vec<tdlib_rs::types::Message>,
    ) -> (i64, i64) {
        let post = *app.open.as_ref().unwrap().messages.keys().next().unwrap();
        open_comments_of(app, post, comments)
    }

    /// Opens the comments of `post` in the open chat, as `c` would, in a
    /// discussion group -500 whose thread is 9.
    fn open_comments_of(
        app: &mut App,
        post: i64,
        comments: Vec<tdlib_rs::types::Message>,
    ) -> (i64, i64) {
        app.focus = Focus::Messages;
        app.chats.add_local(-500, "Discussion", None);
        let open = app.open.as_mut().unwrap();
        let channel = open.chat_id;
        open.selected = Some(post);
        open.messages.get_mut(&post).unwrap().comments = Some(comments.len() as i32);
        press(app, KeyCode::Char('c'), KeyModifiers::NONE);
        app.on_tg(TgEvent::CommentThread {
            chat_id: channel,
            message_id: post,
            thread: Ok((-500, 9)),
        });
        app.on_tg(TgEvent::History {
            chat_id: -500,
            topic: Some(Topic::Thread(9)),
            page: Page::Latest,
            messages: Some(comments),
        });
        (channel, post)
    }

    /// A comment in thread 9 of group -500 answering message `to` there.
    fn comment_to(id: i64, to: i64, text: &str) -> tdlib_rs::types::Message {
        use tdlib_rs::{enums, types};
        types::Message {
            reply_to: Some(enums::MessageReplyTo::Message(
                types::MessageReplyToMessage {
                    chat_id: -500,
                    message_id: to,
                    ..Default::default()
                },
            )),
            ..tdlib_text(-500, id, text)
        }
    }

    #[test]
    fn comments_of_another_post_keep_their_group_open_in_tdlib_until_theirs_is_known() {
        let mut app = test_app("comments-group-kept");
        let ids: Vec<i64> = app
            .open
            .as_ref()
            .unwrap()
            .messages
            .keys()
            .copied()
            .collect();
        let (channel, _) = open_comments_of(&mut app, ids[0], vec![tdlib_text(-500, 1, "hi")]);
        let group = |app: &App| app.comments.as_ref().and_then(|c| c.group());
        assert_eq!(group(&app), Some(-500));
        let open = app.open.as_mut().unwrap();
        open.selected = Some(ids[1]);
        open.messages.get_mut(&ids[1]).unwrap().comments = Some(1);
        app.focus = Focus::Messages;
        press(&mut app, KeyCode::Char('c'), KeyModifiers::NONE);
        assert_eq!(app.comments.as_ref().unwrap().post, (channel, ids[1]));
        assert_eq!(group(&app), Some(-500), "not closed and opened again");
        let thread = |group| TgEvent::CommentThread {
            chat_id: channel,
            message_id: ids[1],
            thread: Ok((group, 10)),
        };
        app.on_tg(thread(-500));
        assert_eq!(group(&app), Some(-500));
        assert_eq!(app.comments.as_ref().unwrap().kept, None, "it's theirs now");
        // Kept for one that fails, which closes it.
        let open = app.open.as_mut().unwrap();
        open.selected = Some(ids[2]);
        open.messages.get_mut(&ids[2]).unwrap().comments = Some(1);
        app.focus = Focus::Messages;
        press(&mut app, KeyCode::Char('c'), KeyModifiers::NONE);
        assert_eq!(app.comments.as_ref().unwrap().post, (channel, ids[2]));
        assert_eq!(group(&app), Some(-500));
        app.on_tg(TgEvent::CommentThread {
            chat_id: channel,
            message_id: ids[2],
            thread: Err("MSG_ID_INVALID".into()),
        });
        assert!(app.comments.is_none());
    }

    #[test]
    fn the_comments_show_in_a_pane_beside_the_chat_yours_on_the_left_too() {
        let mut app = test_app("comments-pane");
        let mine = tdlib_rs::types::Message {
            is_outgoing: true,
            ..tdlib_text(-500, 2, "mine here")
        };
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "theirs here"), mine]);
        let screen = grid(&mut app, 160);
        let (theirs, _) = cell_of(&screen, 0..20, "theirs here");
        let (yours, _) = cell_of(&screen, 0..20, "mine here");
        assert_eq!(theirs, yours, "{screen:?}");
        // The chat stays in sight on their left; only the pane with the keys
        // has its composer.
        let (chat, _) = cell_of(&screen, 0..1, "Weekend Hike");
        let (pane, _) = cell_of(&screen, 0..20, "Discussion");
        let (composer, _) = cell_of(&screen, 0..20, "Press i to write a comment");
        assert!(
            chat < pane && pane < theirs && pane <= composer,
            "{screen:?}"
        );
        let text: Vec<String> = screen.iter().map(|r| r.iter().collect()).collect();
        let shows = |text: &[String], what| text.iter().any(|r: &String| r.contains(what));
        assert!(!shows(&text, "Press i to write a message"), "{text:#?}");
        // Back in the chat, the other way round.
        press(&mut app, KeyCode::Char('h'), KeyModifiers::NONE);
        let text = screen_rows(&mut app, 160);
        assert!(shows(&text, "Press i to write a message"), "{text:#?}");
        assert!(!shows(&text, "Press i to write a comment"), "{text:#?}");

        // With the chat list on the right, they go on the left.
        app.settings.chat_list_side = Side::Right;
        let screen = grid(&mut app, 160);
        let (chat, _) = cell_of(&screen, 0..20, "Press i to write a message");
        let (pane, _) = cell_of(&screen, 0..20, "Discussion");
        assert!(pane < chat, "{screen:?}");
    }

    #[test]
    fn h_and_l_go_between_the_chat_and_its_comments_and_only_the_chat_is_read() {
        let mut app = test_app("comments-focus");
        let (channel, _) = open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        assert_eq!(app.focus, Focus::Comments);
        assert!(!app.looking_at(channel), "the post's chat isn't looked at");
        press(&mut app, KeyCode::Char('h'), KeyModifiers::NONE);
        assert_eq!(app.focus, Focus::Messages);
        assert!(app.comments.is_some(), "they stay beside it");
        assert!(app.looking_at(channel), "nothing is over the chat");
        let status = screen_rows(&mut app, 250).pop().unwrap();
        assert!(status.contains("l comments"), "{status}");
        press(&mut app, KeyCode::Char('l'), KeyModifiers::NONE);
        assert_eq!(app.focus, Focus::Comments);
        let status = screen_rows(&mut app, 250).pop().unwrap();
        assert!(status.contains("i write a comment"), "{status}");

        // The other way round with the chat list on the right.
        app.settings.chat_list_side = Side::Right;
        press(&mut app, KeyCode::Char('l'), KeyModifiers::NONE);
        assert_eq!(app.focus, Focus::Messages);
        press(&mut app, KeyCode::Char('h'), KeyModifiers::NONE);
        assert_eq!(app.focus, Focus::Comments);
        let status = screen_rows(&mut app, 250).pop().unwrap();
        assert!(status.contains("l back"), "{status}");
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.comments.is_none());
        assert_eq!(app.focus, Focus::Messages);
    }

    #[test]
    fn a_comment_quotes_the_comment_it_answers_but_not_the_post() {
        let mut app = test_app("comments-replies");
        open_comments_of_first(
            &mut app,
            vec![
                comment_to(2, 9, "on the post"),
                comment_to(3, 1, "an answer"),
            ],
        );
        app.ask_replied();
        let replied = &app.comments.as_ref().unwrap().open.replied;
        assert!(replied.contains_key(&3), "what 3 answers is asked for");
        assert!(!replied.contains_key(&2), "the post isn't quoted");
        app.on_tg(TgEvent::Replied {
            chat_id: -500,
            message_id: 3,
            replied: Some(Box::new(tdlib_text(-500, 1, "the first comment"))),
        });
        let screen = screen_rows(&mut app, 160);
        assert!(
            screen.iter().any(|r| r.contains("the first comment")),
            "{screen:#?}"
        );
        assert!(
            !screen.iter().any(|r| r.contains("Loading…")),
            "{screen:#?}"
        );
    }

    #[test]
    fn the_comments_go_with_their_post() {
        let mut app = test_app("comments-post-deleted");
        let (channel, post) = open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        let deleted = |chat_id, message_ids| {
            Update::DeleteMessages(tdlib_rs::types::UpdateDeleteMessages {
                chat_id,
                message_ids,
                is_permanent: true,
                from_cache: false,
            })
        };
        app.on_update(deleted(channel, vec![post + 1000]));
        assert!(app.comments.is_some(), "another post went");
        app.on_update(deleted(channel, vec![post]));
        assert!(app.comments.is_none());
        assert_eq!(app.focus, Focus::Messages);
    }

    #[test]
    fn a_click_on_a_comment_takes_the_keys_there() {
        let mut app = test_app("comments-click");
        open_comments_of_first(
            &mut app,
            vec![
                tdlib_text(-500, 1, "first one"),
                tdlib_text(-500, 2, "second one"),
            ],
        );
        app.focus = Focus::Messages;
        let screen = grid(&mut app, 160);
        let click = |at| mouse_at(MouseEventKind::Down(MouseButton::Left), at);
        app.on_mouse(click(cell_of(&screen, 0..20, "first one")));
        assert_eq!(app.focus, Focus::Comments);
        let open = &app.comments.as_ref().unwrap().open;
        assert_eq!(open.selected, Some(1));
        // A second click on it opens it, as in the chat.
        let rows = |app: &App| app.mouse.comment_rows.clone();
        let (from, _, _) = rows(&app).into_iter().find(|r| r.2 == 1).unwrap();
        let comments = app.mouse.comments.unwrap();
        app.on_mouse(click((comments.x + 3, from)));
        assert_eq!(app.focus, Focus::Comments);
        let said = "Nothing to open in this message";
        assert_eq!(app.status.take().as_deref(), Some(said), "as Enter would");
        let (row, _, _) = app.mouse.message_rows[0];
        app.on_mouse(click((app.mouse.history.x + 3, row)));
        assert_eq!(app.focus, Focus::Messages, "back in the chat");
        // Their box shows with the keys in them, where a click writes one.
        grid(&mut app, 160);
        assert_eq!(
            app.mouse.comment_box, None,
            "hidden with the keys in the chat"
        );
        app.on_mouse(click((comments.x + 3, from)));
        grid(&mut app, 160);
        let box_at = app.mouse.comment_box.unwrap();
        app.on_mouse(click((box_at.x + 3, box_at.y + 1)));
        assert_eq!(app.focus, Focus::CommentInput);
    }

    #[test]
    fn in_a_narrow_window_or_when_set_the_comments_are_a_popup_over_the_chat() {
        let mut app = test_app("comments-popup");
        let (channel, _) = open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "a comment")]);
        let screen = screen_rows(&mut app, 100);
        assert!(app.popup_open(), "a popup like the others: {screen:#?}");
        assert!(!app.looking_at(channel));
        let (popup, chat) = (app.mouse.comments.unwrap(), app.mouse.history);
        assert!(
            popup.x > chat.x && popup.right() < chat.right(),
            "over the chat: {screen:#?}"
        );
        assert!(
            screen.iter().any(|r| r.contains("a comment")),
            "{screen:#?}"
        );
        let status = screen.last().unwrap();
        assert!(!status.contains("h back"), "{status}");
        // The keys stay with it until it's closed.
        press(&mut app, KeyCode::Char('h'), KeyModifiers::NONE);
        assert_eq!(app.focus, Focus::Comments);

        // Wide enough, it's beside the chat, unless the setting asks for a popup.
        screen_rows(&mut app, 160);
        assert!(!app.popup_open());
        press(&mut app, KeyCode::Char('?'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        app.settings_menu.as_mut().unwrap().selected = SettingsMenu::COMMENTS_POPUP;
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.settings.comments_in_popup);
        let saved = Settings::load(&app.settings_path).unwrap();
        assert!(saved.comments_in_popup, "saved");
        app.settings_menu = None;
        let screen = screen_rows(&mut app, 160);
        assert!(app.popup_open(), "{screen:#?}");
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.comments.is_none());
        assert_eq!(app.focus, Focus::Messages);
    }

    #[test]
    fn the_comments_are_on_the_themes_background_and_a_popups_as_a_popup() {
        let mut app = test_app("comments-background");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "a comment")]);
        let bg_at = |app: &mut App, width| {
            let mut terminal = Terminal::new(TestBackend::new(width, 20)).unwrap();
            terminal.draw(|f| ui::draw(f, app)).unwrap();
            let area = app.mouse.comments.unwrap();
            terminal.backend().buffer()[(area.x + 2, area.y + 2)].bg
        };
        assert_eq!(
            bg_at(&mut app, 160),
            app.colors.bg,
            "as the panes beside it"
        );
        assert_eq!(bg_at(&mut app, 100), app.colors.popup_bg, "as other popups");
    }

    #[test]
    fn i_writes_a_comment_in_the_comments_own_box_and_enter_sends_it() {
        let mut app = test_app("comments-box");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "a comment")]);
        let screen = grid(&mut app, 160);
        let (pane, _) = cell_of(&screen, 0..20, "Discussion");
        let (x, row) = cell_of(&screen, 0..20, "Press i to write a comment");
        assert!(x >= pane, "in their pane: {screen:?}");
        let typed = |app: &App| {
            app.comments
                .as_ref()
                .unwrap()
                .open
                .composer
                .lines()
                .join("\n")
        };

        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
        assert_eq!(app.focus, Focus::CommentInput);
        for c in "hey".chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
        }
        // Text, as typed in any layout: not the QWERTY key it sits on.
        press(&mut app, KeyCode::Char('ж'), KeyModifiers::NONE);
        app.on_terminal_event(Event::Paste(" there".into()));
        assert_eq!(typed(&app), "heyж there");
        assert!(
            app.open.as_mut().unwrap().composer.is_empty(),
            "not in the chat's composer"
        );
        let screen = screen_rows(&mut app, 160);
        assert!(
            screen[usize::from(row)].contains("heyж there"),
            "{screen:#?}"
        );
        assert!(screen.last().unwrap().contains("INSERT"), "{screen:#?}");

        // Ctrl-c, like Esc, leaves it for later rather than quitting.
        press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(app.focus, Focus::Comments);
        assert!(app.quit_deadline.is_none());
        assert_eq!(typed(&app), "heyж there", "kept");
        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(typed(&app), "", "sent");
        assert_eq!(app.focus, Focus::CommentInput, "ready for the next");
    }

    #[test]
    fn a_late_edit_waits_while_the_keys_are_out_of_the_messages() {
        let mut app = test_app("comments-late-edit");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        let open = app.open.as_ref().unwrap();
        let (chat_id, id) = (open.chat_id, open.edit_target().unwrap());
        for focus in [Focus::Comments, Focus::CommentInput, Focus::Chats] {
            app.focus = focus;
            app.on_editable(chat_id, id, Some(true), None);
            let status = app.status.take().unwrap_or_default();
            assert!(status.starts_with("The edit came after"), "{status}");
            assert_eq!(app.focus, focus, "the keys stay");
            assert!(
                app.open.as_mut().unwrap().composer.is_empty()
                    && app.open.as_ref().unwrap().editing.is_none()
            );
        }
        app.focus = Focus::Messages;
        app.on_editable(chat_id, id, Some(true), None);
        assert_eq!(app.focus, Focus::Input, "in the messages, it's edited");
    }

    #[test]
    fn a_click_out_of_the_composer_leaves_insert_mode_as_esc_does() {
        let mut app = test_app("click-out-of-insert");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        let chat_id = app.open.as_ref().unwrap().chat_id;
        grid(&mut app, 160);
        let click = |at| mouse_at(MouseEventKind::Down(MouseButton::Left), at);
        let typing = |app: &mut App| {
            app.focus = Focus::Input;
            app.typing = Some(((chat_id, None), Instant::now()));
        };
        typing(&mut app);
        let comments = app.mouse.comments.unwrap();
        let &(row, _, _) = app.mouse.comment_rows.first().unwrap();
        app.on_mouse(click((comments.x + 3, row)));
        assert_eq!(app.focus, Focus::Comments);
        assert!(app.typing.is_none(), "the chat is told you stopped");

        // So does one on the chat's own row in the list.
        typing(&mut app);
        let &(row, _, _) = app.mouse.chat_rows.iter().find(|r| r.2 == chat_id).unwrap();
        app.on_mouse(click((app.mouse.chats.x + 3, row)));
        assert_eq!(app.focus, Focus::Chats);
        assert!(app.typing.is_none());
    }

    #[test]
    fn comments_whose_first_page_fails_stay_up_and_c_asks_again() {
        let mut app = test_app("comments-failed");
        app.focus = Focus::Messages;
        let open = app.open.as_mut().unwrap();
        let (channel, post) = (open.chat_id, *open.messages.keys().next().unwrap());
        open.selected = Some(post);
        open.messages.get_mut(&post).unwrap().comments = Some(2);
        press(&mut app, KeyCode::Char('c'), KeyModifiers::NONE);
        app.on_tg(TgEvent::CommentThread {
            chat_id: channel,
            message_id: post,
            thread: Ok((-500, 9)),
        });
        let failed = |page| TgEvent::History {
            chat_id: -500,
            topic: Some(Topic::Thread(9)),
            page,
            messages: None,
        };
        // Writing one meanwhile, which can still be sent.
        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('o'), KeyModifiers::NONE);
        app.on_tg(failed(Page::Latest));
        assert_eq!(app.focus, Focus::CommentInput, "the keys stay in their box");
        let comments = app.comments.as_ref().expect("still up");
        assert_eq!(comments.open.composer.lines(), ["o"]);
        assert_eq!(comments.open.loading, None);
        // Back in the chat, `c` asks for them again.
        app.focus = Focus::Messages;
        press(&mut app, KeyCode::Char('c'), KeyModifiers::NONE);
        let comments = app.comments.as_ref().unwrap();
        assert_eq!(comments.open.loading, Some(Page::Latest), "asked again");

        // An older page that fails leaves them up, to be asked for again.
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        app.comments.as_mut().unwrap().open.loading = Some(Page::Older(1));
        app.on_tg(failed(Page::Older(1)));
        let comments = app.comments.as_ref().expect("still up");
        assert_eq!(comments.open.loading, None);
    }

    #[test]
    fn the_comments_title_doesnt_say_who_types_elsewhere_in_the_group() {
        use tdlib_rs::{enums, types};
        let mut app = test_app("comments-typing");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        let maya = enums::MessageSender::User(types::MessageSenderUser { user_id: 2 });
        let chat_id = app.open.as_ref().unwrap().chat_id;
        for chat in [-500, chat_id] {
            app.chats
                .set_action(chat, None, &maya, &enums::ChatAction::Typing);
        }
        let screen = grid(&mut app, 160);
        let (pane, top) = cell_of(&screen, 0..20, "Discussion");
        let title: String = screen[usize::from(top)][usize::from(pane)..]
            .iter()
            .collect();
        assert!(!title.contains("typing"), "{title}");
        let chat: String = screen[0][..usize::from(pane)].iter().collect();
        assert!(chat.contains("typing"), "the chat's own says so: {chat}");
    }

    #[test]
    fn a_chat_looked_up_from_the_comments_popup_opens_as_from_their_pane() {
        let mut app = test_app("comments-popup-find");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        screen_rows(&mut app, 100);
        assert!(app.comments_popup());
        let open = app.open.as_ref().map(|o| o.chat_id);
        let other = app.chats.ids().iter().copied().find(|&id| Some(id) != open);
        press(&mut app, KeyCode::Char('s'), KeyModifiers::NONE);
        for c in "@bob".chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
        }
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.finding.is_some(), "the comments don't drop it");
        app.on_tg(TgEvent::ChatFound {
            request: "@bob".into(),
            found: Ok(Spot::chat(other.unwrap())),
        });
        assert_eq!(app.open.as_ref().map(|o| o.chat_id), other);
        assert!(app.comments.is_none());
    }

    #[test]
    fn back_in_the_same_chat_its_comments_are_still_beside_it_but_not_its_popups() {
        let mut app = test_app("comments-reenter");
        let (channel, post) = open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        app.focus = Focus::Chats;
        app.selected = Some(channel);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(app.focus, Focus::Messages);
        assert!(app.comments.is_some(), "still there");
        // A popup about its messages closes, as entering any chat closes it.
        app.delete_menu = Some(DeleteMenu {
            chat_id: channel,
            message_id: post,
            snippet: "hi".into(),
            choices: Vec::new(),
            selected: 0,
        });
        app.open_chat(channel);
        assert!(app.delete_menu.is_none());
        assert!(app.comments.is_some());
        let other = app.chats.ids().iter().copied().find(|&id| id != channel);
        app.open_chat(other.unwrap());
        assert!(app.comments.is_none(), "another chat's aren't");
    }

    #[test]
    fn the_comments_say_where_their_pictures_are_for_sixel_to_clear() {
        let mut app = test_app("comments-shown");
        let (channel, post) = open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        screen_rows(&mut app, 160);
        assert_eq!(app.comments_shown(), Some(((channel, post), false, false)));
        screen_rows(&mut app, 100);
        assert_eq!(app.comments_shown(), Some(((channel, post), true, false)));
        // The post's box grows as the keys go to it, moving the comments.
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(app.comments_shown(), Some(((channel, post), true, true)));
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        app.focus = Focus::Messages;
        assert_eq!(app.comments_shown(), None, "out of sight");
    }

    #[test]
    fn the_comments_are_placed_as_the_next_frame_will_draw_them_before_it_is() {
        let mut app = test_app("comments-placed");
        let (channel, post) = open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        let window = |width| ratatui::layout::Rect::new(0, 0, width, 40);
        ui::place_comments(&mut app, window(160));
        assert_eq!(app.comments_shown(), Some(((channel, post), false, false)));
        app.settings.comments_in_popup = true;
        ui::place_comments(&mut app, window(160));
        assert_eq!(
            app.comments_shown(),
            Some(((channel, post), true, false)),
            "ticked in ?"
        );
        app.settings.comments_in_popup = false;
        ui::place_comments(&mut app, window(100));
        assert_eq!(
            app.comments_shown(),
            Some(((channel, post), true, false)),
            "too narrow"
        );
    }

    #[test]
    fn a_short_first_page_of_comments_asks_for_older_ones() {
        let mut app = test_app("comments-short");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 5, "hi")]);
        let loading = |app: &App| app.comments.as_ref().unwrap().open.loading;
        assert_eq!(loading(&app), Some(Page::Older(5)));
        app.on_tg(TgEvent::History {
            chat_id: -500,
            topic: Some(Topic::Thread(9)),
            page: Page::Older(5),
            messages: Some(Vec::new()),
        });
        assert_eq!(loading(&app), None, "none older");
    }

    #[test]
    fn the_comments_popup_takes_the_mouse_over_itself_only() {
        let mut app = test_app("comments-popup-mouse");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        screen_rows(&mut app, 100);
        assert!(app.comments_popup());
        let click = |at| mouse_at(MouseEventKind::Down(MouseButton::Left), at);
        let popup = app.mouse.comments.unwrap();
        let selected = app.open.as_ref().unwrap().selected;
        // A message of the chat under it, not one of the comments.
        let map = &app.mouse;
        let under = (popup.y..popup.bottom())
            .map(|y| (popup.x + 1, y))
            .find(|&(x, y)| {
                map.message_at(x, y).is_some()
                    && map.comment_at(x, y).is_none()
                    && !map.over_comment_box(x, y)
            })
            .expect("a message under it");
        app.on_mouse(click(under));
        assert_eq!(app.focus, Focus::Comments);
        assert_eq!(app.open.as_ref().unwrap().selected, selected);
        let &(row, _, _) = app.mouse.chat_rows.first().unwrap();
        app.on_mouse(click((app.mouse.chats.x + 3, row)));
        assert_eq!(app.focus, Focus::Comments, "nor beside it");
        let box_at = app.mouse.comment_box.unwrap();
        app.on_mouse(click((box_at.x + 3, box_at.y + 1)));
        assert_eq!(app.focus, Focus::CommentInput, "its box writes one");
    }

    #[test]
    fn keys_in_the_comments_before_their_thread_is_known_say_so() {
        let mut app = test_app("comments-info-early");
        app.focus = Focus::Messages;
        let open = app.open.as_mut().unwrap();
        let post = *open.messages.keys().next().unwrap();
        open.selected = Some(post);
        open.messages.get_mut(&post).unwrap().comments = Some(2);
        press(&mut app, KeyCode::Char('c'), KeyModifiers::NONE);
        assert_eq!(app.focus, Focus::Comments);
        press(&mut app, KeyCode::Char('I'), KeyModifiers::SHIFT);
        assert_eq!(app.status.as_deref(), Some("No chat selected"));
        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
        assert_eq!(app.focus, Focus::Comments, "nowhere to write yet");
        assert_eq!(
            app.status.as_deref(),
            Some("Still asking Telegram where the comments are")
        );
        app.status = None;
        press(&mut app, KeyCode::Char('a'), KeyModifiers::NONE);
        assert!(app.prompt.is_none(), "nowhere to attach to yet");
        assert!(app.status.is_some());
        press(&mut app, KeyCode::Char('p'), KeyModifiers::NONE);
        assert!(!app.pasting, "nor to paste into");
        let file = std::env::temp_dir().join("tuigram-test-comments-early.txt");
        std::fs::write(&file, b"hi").unwrap();
        app.on_terminal_event(Event::Paste(file.to_string_lossy().into_owned()));
        assert_eq!(app.focus, Focus::Comments, "nor files dropped");
    }

    #[test]
    fn c_on_any_photo_of_an_album_post_opens_its_comments() {
        let mut app = test_app("comments-album");
        app.focus = Focus::Messages;
        let open = app.open.as_mut().unwrap();
        let channel = open.chat_id;
        let ids: Vec<i64> = open.messages.keys().take(2).copied().collect();
        for (i, &id) in ids.iter().enumerate() {
            let msg = open.messages.get_mut(&id).unwrap();
            msg.album = 7;
            msg.image_file = None;
            msg.preview = Some(crate::messages::Preview {
                file_id: i as i32 + 1,
                width: 800,
                height: 600,
                thumbnail: None,
                look: crate::messages::Look::Photo,
            });
        }
        // Telegram's count is on one photo of it.
        open.messages.get_mut(&ids[0]).unwrap().comments = Some(3);
        open.selected = Some(ids[1]);
        let status = screen_rows(&mut app, 500).pop().unwrap();
        assert!(status.contains("l comments"), "{status}");
        press(&mut app, KeyCode::Char('c'), KeyModifiers::NONE);
        let post = app.comments.as_ref().map(|c| c.post);
        assert_eq!(post, Some((channel, ids[0])));
    }

    #[test]
    fn the_chats_keys_act_on_the_comment_under_the_cursor() {
        let mut app = test_app("comments-keys");
        let messages = vec![tdlib_text(-500, 1, "theirs"), tdlib_text(-500, 2, "below")];
        open_comments_of_first(&mut app, messages);
        app.comments.as_mut().unwrap().open.selected = Some(1);
        press(&mut app, KeyCode::Char('R'), KeyModifiers::NONE);
        let menu = app.react_menu.take().unwrap();
        assert_eq!((menu.chat_id, menu.message_id), (-500, 1));
        press(&mut app, KeyCode::Char('d'), KeyModifiers::NONE);
        let menu = app.delete_menu.take().unwrap();
        assert_eq!((menu.chat_id, menu.message_id), (-500, 1));
        press(&mut app, KeyCode::Char('v'), KeyModifiers::NONE);
        let select = app.text_select.take().unwrap();
        assert_eq!((select.chat_id, select.message_id), (-500, 1));
        assert_eq!(select.source, "theirs");

        // `r` answers it in their box, never the chat's.
        press(&mut app, KeyCode::Char('r'), KeyModifiers::NONE);
        assert_eq!(app.focus, Focus::CommentInput);
        let comments = &app.comments.as_ref().unwrap().open;
        assert_eq!(comments.reply.as_ref().map(|r| r.id), Some(1));
        assert!(app.open.as_ref().unwrap().reply.is_none());
        for c in "ok".chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
        }
        assert_eq!(app.comments.as_ref().unwrap().open.composer.lines(), ["ok"]);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let comments = &app.comments.as_ref().unwrap().open;
        assert!(
            comments.composer.is_empty() && comments.reply.is_none(),
            "sent"
        );
        assert!(app.open.as_ref().unwrap().composer.is_empty());
    }

    #[test]
    fn e_edits_your_comment_in_their_box_and_esc_puts_it_back() {
        let mut app = test_app("comments-edit");
        let mine = tdlib_rs::types::Message {
            is_outgoing: true,
            ..tdlib_text(-500, 2, "mine")
        };
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "theirs"), mine]);
        app.comments.as_mut().unwrap().open.selected = Some(2);
        press(&mut app, KeyCode::Char('e'), KeyModifiers::NONE);
        app.on_editable(-500, 2, Some(true), None);
        assert_eq!(app.focus, Focus::CommentInput);
        let comments = &app.comments.as_ref().unwrap().open;
        assert_eq!(comments.editing.as_ref().map(|e| e.id), Some(2));
        assert_eq!(comments.composer.lines(), ["mine"]);
        let chat = app.open.as_ref().unwrap();
        assert!(
            chat.editing.is_none() && chat.composer.is_empty(),
            "the chat's is untouched"
        );
        // An answer about the chat's message meanwhile doesn't take the keys.
        let chat_id = chat.chat_id;
        let theirs = chat.edit_target().unwrap();
        app.on_editable(chat_id, theirs, Some(true), None);
        assert_eq!(app.focus, Focus::CommentInput);
        assert!(app.open.as_ref().unwrap().editing.is_none());
        let comments = &app.comments.as_ref().unwrap().open;
        assert_eq!(
            comments.editing.as_ref().map(|e| e.id),
            Some(2),
            "still the comment"
        );
        assert_eq!(comments.composer.lines(), ["mine"]);

        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        let comments = &app.comments.as_ref().unwrap().open;
        assert!(
            comments.editing.is_none() && comments.composer.is_empty(),
            "cancelled"
        );
    }

    #[test]
    fn the_comments_popup_takes_edits_and_pastes_as_their_pane_does() {
        let mut app = test_app("comments-popup-takes");
        app.settings.comments_in_popup = true;
        let mine = tdlib_rs::types::Message {
            is_outgoing: true,
            ..tdlib_text(-500, 2, "mine")
        };
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "theirs"), mine]);
        screen_rows(&mut app, 160);
        assert!(app.comments_popup());
        app.comments.as_mut().unwrap().open.selected = Some(2);
        press(&mut app, KeyCode::Char('e'), KeyModifiers::NONE);
        app.on_editable(-500, 2, Some(true), None);
        assert_eq!(app.focus, Focus::CommentInput, "{:?}", app.status);
        let typed = |app: &App| {
            app.comments
                .as_ref()
                .unwrap()
                .open
                .composer
                .lines()
                .join("\n")
        };
        assert_eq!(typed(&app), "mine");
        app.on_terminal_event(Event::Paste(" pasted".into()));
        assert_eq!(typed(&app), "mine pasted", "{:?}", app.status);
        let place = app.comments.as_ref().unwrap().open.destination();
        app.on_pasted(Pasted {
            place,
            content: Ok(Paste::Text(" and copied".into())),
        });
        assert_eq!(typed(&app), "mine pasted and copied", "{:?}", app.status);
        // Under a popup over them, as under one over the chat, neither.
        app.confirm = Some(Confirm::new("Sure?", Vec::new(), Confirmed::Logout));
        app.on_terminal_event(Event::Paste(" more".into()));
        assert_eq!(typed(&app), "mine pasted and copied");
    }

    #[test]
    fn saving_an_edit_to_a_comment_leaves_the_keys_in_the_comments() {
        let mut app = test_app("comments-edit-saved");
        app.settings.normal_after_send = true;
        let mine = tdlib_rs::types::Message {
            is_outgoing: true,
            ..tdlib_text(-500, 2, "mine")
        };
        open_comments_of_first(&mut app, vec![mine]);
        press(&mut app, KeyCode::Char('e'), KeyModifiers::NONE);
        app.on_editable(-500, 2, Some(true), None);
        assert_eq!(app.focus, Focus::CommentInput);
        press(&mut app, KeyCode::Char('!'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(
            app.comments.as_ref().unwrap().open.editing.is_none(),
            "saved"
        );
        assert_eq!(app.focus, Focus::Comments);
    }

    #[test]
    fn no_edit_goes_out_from_the_comments_box_once_their_post_went() {
        let mut app = test_app("comments-gone-edit");
        let mine = tdlib_rs::types::Message {
            is_outgoing: true,
            ..tdlib_text(-500, 2, "mine")
        };
        let (channel, post) = open_comments_of_first(&mut app, vec![mine]);
        press(&mut app, KeyCode::Char('e'), KeyModifiers::NONE);
        app.on_editable(-500, 2, Some(true), None);
        press(&mut app, KeyCode::Char('!'), KeyModifiers::NONE);
        app.on_tg(deleted(channel, vec![post]));
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let comments = app.comments.as_ref().unwrap();
        assert!(comments.open.editing.is_some(), "not saved");
        assert_eq!(
            app.status.as_deref(),
            Some("Its post was deleted: Esc closes the comments")
        );
    }

    #[test]
    fn nobody_is_told_you_type_in_comments_whose_post_went() {
        let mut app = test_app("comments-gone-typing");
        let (channel, post) = open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('o'), KeyModifiers::NONE);
        let thread = (-500, Some(Topic::Thread(9)));
        assert_eq!(app.typing.map(|(at, _)| at), Some(thread), "typing");

        app.on_tg(deleted(channel, vec![post]));
        assert!(app.focus == Focus::CommentInput, "still writing");
        assert_eq!(app.typing, None, "stopped");
        press(&mut app, KeyCode::Char('k'), KeyModifiers::NONE);
        assert_eq!(app.typing, None, "nor typing again");
    }

    #[test]
    fn the_post_over_its_comments_is_drawn_as_its_bubble_with_what_it_answers() {
        let mut app = test_app("comments-post");
        let open = app.open.as_mut().unwrap();
        let ids: Vec<i64> = open.messages.keys().copied().collect();
        let (answered, post) = (ids[0], ids[1]);
        let reply = crate::messages::ReplyTo {
            message_id: Some(answered),
            quote: None,
        };
        open.messages.get_mut(&post).unwrap().reply_to = Some(reply);
        app.settings.comments_in_popup = true;
        open_comments_of(&mut app, post, vec![tdlib_text(-500, 1, "hi")]);
        let screen = grid_of(&mut app, 160, 40);
        let (title, top) = cell_of(&screen, 0..3, "1 comment");
        let x = screen[usize::from(top)][..usize::from(title)]
            .iter()
            .rposition(|&c| c == '╭')
            .unwrap() as u16;
        let (_, below) = cell_of(&screen, 0..40, "Discussion");
        let header: Vec<String> = (screen[usize::from(top) + 1..usize::from(below)].iter())
            .map(|row| row[usize::from(x)..].iter().collect())
            .collect();
        let row_of = |text| header.iter().position(|r: &String| r.contains(text));
        let quote = row_of("Sunny all");
        let text = row_of("I'm in");
        assert!(quote.is_some() && quote < text, "{header:#?}");
    }

    #[test]
    fn popups_opened_from_the_comments_close_with_them() {
        let mut app = test_app("comments-popups");
        let messages = || vec![tdlib_text(-500, 1, "hi"), tdlib_text(-500, 2, "there")];
        let (channel, post) = open_comments_of_first(&mut app, messages());
        let deleted = |id| {
            Update::DeleteMessages(tdlib_rs::types::UpdateDeleteMessages {
                chat_id: channel,
                message_ids: vec![id],
                is_permanent: true,
                from_cache: false,
            })
        };
        press(&mut app, KeyCode::Char('R'), KeyModifiers::NONE);
        assert_eq!(app.react_menu.as_ref().map(|m| m.chat_id), Some(-500));
        app.on_update(deleted(post));
        assert!(app.comments.is_none());
        assert!(app.react_menu.is_none(), "it was about a comment");
        assert_eq!(app.focus, Focus::Messages);

        // One opened from the chat beside them stays.
        let open = app.open.as_mut().unwrap();
        let post = *open.messages.keys().nth(1).unwrap();
        open.messages.get_mut(&post).unwrap().comments = Some(2);
        open.selected = Some(post);
        press(&mut app, KeyCode::Char('c'), KeyModifiers::NONE);
        app.on_tg(TgEvent::CommentThread {
            chat_id: channel,
            message_id: post,
            thread: Ok((-500, 9)),
        });
        press(&mut app, KeyCode::Char('h'), KeyModifiers::NONE);
        let other = *app.open.as_ref().unwrap().messages.keys().last().unwrap();
        app.open.as_mut().unwrap().selected = Some(other);
        press(&mut app, KeyCode::Char('R'), KeyModifiers::NONE);
        assert_eq!(app.react_menu.as_ref().map(|m| m.chat_id), Some(channel));
        app.on_update(deleted(post));
        assert!(app.comments.is_none());
        assert!(app.react_menu.is_some(), "it's about the chat");
    }

    #[test]
    fn a_post_deleted_while_you_write_its_comment_waits_for_you_to_leave_the_box() {
        let mut app = test_app("comments-deleted-writing");
        let (channel, post) = open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('o'), KeyModifiers::NONE);
        app.on_update(Update::DeleteMessages(
            tdlib_rs::types::UpdateDeleteMessages {
                chat_id: channel,
                message_ids: vec![post],
                is_permanent: true,
                from_cache: false,
            },
        ));
        assert_eq!(app.focus, Focus::CommentInput, "the keys stay");
        let said = "Its post was deleted: Esc closes the comments";
        assert_eq!(app.status.take().as_deref(), Some(said));
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let typed = app
            .comments
            .as_ref()
            .unwrap()
            .open
            .composer
            .lines()
            .join("\n");
        assert_eq!(typed, "o", "not sent");
        assert_eq!(app.status.as_deref(), Some(said));
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.comments.is_none());
        assert_eq!(app.focus, Focus::Messages);
    }

    #[test]
    fn a_click_on_the_chat_closes_comments_whose_post_went_as_you_wrote() {
        let mut app = test_app("comments-gone-click");
        let (channel, post) = open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
        grid(&mut app, 160);
        app.on_update(Update::DeleteMessages(
            tdlib_rs::types::UpdateDeleteMessages {
                chat_id: channel,
                message_ids: vec![post],
                is_permanent: true,
                from_cache: false,
            },
        ));
        let (from, _, _) = app.mouse.message_rows[0];
        let click = mouse_at(
            MouseEventKind::Down(MouseButton::Left),
            (app.mouse.history.x + 3, from),
        );
        app.on_mouse(click);
        assert_eq!(app.focus, Focus::Messages);
        assert!(app.comments.is_none(), "nothing left to show");
    }

    #[test]
    fn a_message_telegram_refuses_goes_back_where_it_was_written() {
        let mut app = test_app("refused");
        let chat = app.open.as_ref().unwrap().chat_id;
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        let refused = |chat_id, topic, text: &str| TgEvent::Refused {
            chat_id,
            topic,
            unsent: Box::new(Unsent {
                text: text.into(),
                ..Unsent::default()
            }),
            why: "CHAT_WRITE_FORBIDDEN".into(),
        };
        let thread = Some(Topic::Thread(9));
        let in_comments = |app: &App| {
            app.comments
                .as_ref()
                .unwrap()
                .open
                .composer
                .lines()
                .join("\n")
        };
        let in_chat = |app: &App| app.open.as_ref().unwrap().composer.lines().join("\n");
        app.on_tg(refused(-500, thread, "first"));
        assert_eq!(in_comments(&app), "first");
        assert_eq!(in_chat(&app), "");
        let said = "Not sent (CHAT_WRITE_FORBIDDEN): it's back where you wrote it";
        assert_eq!(app.status.as_deref(), Some(said));
        // Not over what's written since, nor into another thread's.
        app.on_tg(refused(-500, thread, "second"));
        assert_eq!(in_comments(&app), "first");
        assert_eq!(
            app.status.as_deref(),
            Some("Message not sent: CHAT_WRITE_FORBIDDEN")
        );
        app.comments.as_mut().unwrap().open.composer = new_composer();
        app.on_tg(refused(-500, Some(Topic::Thread(10)), "elsewhere"));
        assert_eq!(in_comments(&app), "");
        // The chat's own go back under its messages.
        app.on_tg(refused(chat, None, "to the channel"));
        assert_eq!(in_chat(&app), "to the channel");
        assert_eq!(in_comments(&app), "");
        // Files come back with their caption, listed as attached again.
        let file = std::env::temp_dir().join("tuigram-test-refused.txt");
        std::fs::write(&file, b"notes").unwrap();
        let files = |reply_to| TgEvent::Refused {
            chat_id: -500,
            topic: thread,
            unsent: Box::new(Unsent {
                text: "the caption".into(),
                files: vec![file.to_string_lossy().into_owned()],
                as_files: true,
                reply_to,
            }),
            why: "CHAT_SEND_MEDIA_FORBIDDEN".into(),
        };
        app.on_tg(files(Some(1)));
        let comments = &app.comments.as_ref().unwrap().open;
        assert_eq!(in_comments(&app), "the caption");
        let names: Vec<&str> = comments
            .attachments
            .iter()
            .map(|a| a.name.as_str())
            .collect();
        assert_eq!(names, ["tuigram-test-refused.txt"]);
        assert!(comments.as_files, "as Ctrl-t had them");
        assert_eq!(
            comments.reply.as_ref().map(|r| r.id),
            Some(1),
            "answering what it did"
        );
        // A reply to a message no longer there is dropped.
        let comments = &mut app.comments.as_mut().unwrap().open;
        (comments.composer, comments.attachments) = (new_composer(), Vec::new());
        comments.reply = None;
        app.on_tg(files(Some(77)));
        let comments = &app.comments.as_ref().unwrap().open;
        assert_eq!(in_comments(&app), "the caption");
        assert!(comments.reply.is_none());
        // A pasted image comes back named as it was pasted.
        let outbox = app.clipboard.outbox().to_path_buf();
        std::fs::create_dir_all(&outbox).unwrap();
        let pasted = outbox.join("pasted-1790000000000.png");
        std::fs::write(&pasted, b"not really a png").unwrap();
        let comments = &mut app.comments.as_mut().unwrap().open;
        (comments.composer, comments.attachments) = (new_composer(), Vec::new());
        app.on_tg(TgEvent::Refused {
            chat_id: -500,
            topic: thread,
            unsent: Box::new(Unsent {
                files: vec![pasted.to_string_lossy().into_owned()],
                ..Unsent::default()
            }),
            why: "CHAT_SEND_MEDIA_FORBIDDEN".into(),
        });
        let comments = &app.comments.as_ref().unwrap().open;
        let names: Vec<&str> = comments
            .attachments
            .iter()
            .map(|a| a.name.as_str())
            .collect();
        assert_eq!(names, ["Pasted image"]);
        // One that's gone since is said.
        let comments = &mut app.comments.as_mut().unwrap().open;
        (comments.composer, comments.attachments) = (new_composer(), Vec::new());
        let gone = outbox.join("gone.txt").to_string_lossy().into_owned();
        app.on_tg(TgEvent::Refused {
            chat_id: -500,
            topic: thread,
            unsent: Box::new(Unsent {
                files: vec![pasted.to_string_lossy().into_owned(), gone],
                ..Unsent::default()
            }),
            why: "CHAT_SEND_MEDIA_FORBIDDEN".into(),
        });
        let said = "Not sent (CHAT_SEND_MEDIA_FORBIDDEN): it's back where you wrote it, but for 1 file that's gone";
        assert_eq!(app.status.as_deref(), Some(said));
    }

    #[test]
    fn enter_on_a_comment_shows_its_spoilers() {
        let mut app = test_app("comments-spoiler");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "secret")]);
        let msg = app
            .comments
            .as_mut()
            .unwrap()
            .open
            .messages
            .get_mut(&1)
            .unwrap();
        msg.styles = vec![crate::messages::Styled {
            range: 0..6,
            format: crate::messages::Format {
                spoiler: true,
                ..Default::default()
            },
        }];
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let open = &app.comments.as_ref().unwrap().open;
        assert!(!open.messages[&1].hides_spoilers());
    }

    #[test]
    fn g_and_a_key_it_doesnt_go_with_does_nothing() {
        let mut app = test_app("g-alone");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        for focus in [Focus::Comments, Focus::Chats] {
            app.focus = focus;
            press(&mut app, KeyCode::Char('g'), KeyModifiers::NONE);
            press(&mut app, KeyCode::Char('s'), KeyModifiers::NONE);
            assert!(app.picker.is_none(), "{focus:?}: not `s`");
        }
        app.focus = Focus::Messages;
        press(&mut app, KeyCode::Char('g'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
        assert_eq!(app.focus, Focus::Messages, "not `i`");
    }

    /// The comments' rows on screen, as text, after a frame that decided
    /// whether they're beside the chat.
    fn comment_rows(app: &mut App) -> Vec<String> {
        grid(app, 160);
        let cells = grid(app, 160);
        let area = app.mouse.comments.unwrap();
        let (left, right) = (usize::from(area.x), usize::from(area.right()));
        (area.y..area.bottom())
            .map(|y| cells[usize::from(y)][left..right].iter().collect())
            .collect()
    }

    #[test]
    fn the_comments_show_their_post_over_them_only_in_a_popup() {
        let mut app = test_app("comments-post");
        let comments = vec![
            tdlib_text(-500, 1, "first one"),
            tdlib_text(-500, 2, "next"),
        ];
        let (channel, post) = open_comments_of_first(&mut app, comments);
        let msg = app.open.as_mut().unwrap().messages.get_mut(&post).unwrap();
        (msg.text, msg.styles) = ("Big news today".into(), Vec::new());
        let title: String = app.chats.title(channel).unwrap().chars().take(4).collect();

        // Beside the chat, the post is the one marked there.
        let rows = comment_rows(&mut app);
        assert!(!app.comments_popup());
        assert!(
            rows[0].contains("Discussion"),
            "their own box: {:?}",
            rows[0]
        );
        assert!(
            !rows.iter().any(|r| r.contains("Big news today")),
            "{rows:#?}"
        );
        assert!(rows.iter().any(|r| r.contains("first one")));

        app.settings.comments_in_popup = true;
        let (rows, _) = post_box(&mut app, 40);
        assert!(app.comments_popup());
        let top = &rows[0];
        assert!(top.contains(&title) && top.contains("2 comments"), "{top}");
        let at = |text: &str| rows.iter().position(|r| r.contains(text));
        let (said, first) = (at("Big news today"), at("first one"));
        assert!(
            said.is_some() && said < first,
            "the post, then the comments: {rows:#?}"
        );
    }

    #[test]
    fn the_comments_popup_keeps_its_boxes_off_its_edges() {
        let mut app = test_app("comments-padding");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "first one")]);
        let at = |rows: &[String], text: &str| {
            let row = rows.iter().find(|r| r.contains(text)).unwrap();
            row[..row.find(text).unwrap()].chars().count()
        };
        let rows = comment_rows(&mut app);
        assert!(!app.comments_popup());
        // The border, the cursor's column and the bubble's edge.
        let (beside, box_beside) = (at(&rows, "first one"), at(&rows, "Press"));
        assert_eq!((beside, box_beside), (3, 2));
        assert!(
            rows.iter()
                .all(|r| r.starts_with(['╭', '│', '╰', '┌', '└']))
        );
        app.settings.comments_in_popup = true;
        let rows = comment_rows(&mut app);
        assert!(app.comments_popup());
        assert_eq!(at(&rows, "first one"), beside + 1, "one more in a popup");
        assert_eq!(at(&rows, "Press"), box_beside + 1);
        let mut terminal = Terminal::new(TestBackend::new(160, 20)).unwrap();
        terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
        let (buf, popup) = (terminal.backend().buffer(), app.mouse.comments.unwrap());
        for y in popup.y..popup.bottom() {
            let cell = |x: u16| (buf[(x, y)].symbol(), buf[(x, y)].bg);
            let (left_gap, right_gap) = (popup.x, popup.right() - 1);
            for x in [left_gap, right_gap] {
                assert_eq!(cell(x), (" ", app.colors.popup_bg), "column {x} of row {y}");
            }
            // Its boxes' borders, then: the room is outside them.
            let (left, right) = (cell(left_gap + 1).0, cell(right_gap - 1).0);
            assert!(
                ["╭", "│", "╰", "┌", "└"].contains(&left),
                "row {y}: {left:?}"
            );
            assert!(
                ["╮", "│", "╯", "┐", "┘"].contains(&right),
                "row {y}: {right:?}"
            );
        }
    }

    /// The comments' popup at 160 × `height`, row by row, and how many rows
    /// their post's box takes, borders included.
    fn post_box(app: &mut App, height: u16) -> (Vec<String>, usize) {
        let cells = grid_of(app, 160, height);
        let area = app.mouse.comments.unwrap();
        let (left, right) = (usize::from(area.x), usize::from(area.right()));
        let rows: Vec<String> = (area.y..area.bottom())
            .map(|y| cells[usize::from(y)][left..right].iter().collect())
            .collect();
        let tall = rows.iter().position(|r| r.contains("Discussion")).unwrap();
        (rows, tall)
    }

    /// Opens, in a popup, the comments of a post of `lines` lines, "line 1"
    /// to the last.
    fn long_post_in_popup(app: &mut App, lines: usize) {
        app.settings.comments_in_popup = true;
        let (_, post) = open_comments_of_first(app, vec![tdlib_text(-500, 1, "first one")]);
        let msg = app.open.as_mut().unwrap().messages.get_mut(&post).unwrap();
        let text: Vec<String> = (1..=lines).map(|i| format!("line {i}")).collect();
        (msg.text, msg.styles) = (text.join("\n"), Vec::new());
    }

    /// Line `n` of [`long_post_in_popup`]'s post is in its box.
    fn shows_line(app: &mut App, n: usize) -> bool {
        let (rows, tall) = post_box(app, 40);
        rows[..tall]
            .iter()
            .any(|r| r.contains(&format!("line {n} ")))
    }

    #[test]
    fn the_post_over_the_comments_popup_takes_a_quarter_of_it_or_three_with_the_keys() {
        let mut app = test_app("comments-post-share");
        long_post_in_popup(&mut app, 60);
        let (rows, tall) = post_box(&mut app, 40);
        let popup = rows.len();
        assert!(tall <= popup / 4, "{tall} of {popup}: {rows:#?}");
        assert!(shows_line(&mut app, 1), "from its top");

        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        assert!(app.reading_post());
        let (rows, tall) = post_box(&mut app, 40);
        assert!(
            tall > popup / 2 && tall <= popup * 3 / 4,
            "{tall} of {popup}: {rows:#?}"
        );

        // A short one is only as tall as it is, with the keys or not.
        let post = app.comments.as_ref().unwrap().post.1;
        let msg = app.open.as_mut().unwrap().messages.get_mut(&post).unwrap();
        msg.text = "Big news today".into();
        let (_, reading) = post_box(&mut app, 40);
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        assert!(!app.reading_post());
        let (rows, tall) = post_box(&mut app, 40);
        assert_eq!(tall, reading, "{rows:#?}");
        assert!(tall < popup / 4, "{rows:#?}");
    }

    #[test]
    fn tab_and_ctrl_k_j_go_between_the_post_and_its_comments_which_j_k_then_scroll() {
        let mut app = test_app("comments-post-keys");
        long_post_in_popup(&mut app, 60);
        let (none, ctrl) = (KeyModifiers::NONE, KeyModifiers::CONTROL);
        post_box(&mut app, 40);
        let selected = app.comments.as_ref().unwrap().open.selected;
        for (code, mods, on) in [
            (KeyCode::Tab, none, true),
            (KeyCode::Tab, none, false),
            (KeyCode::BackTab, KeyModifiers::SHIFT, true),
            (KeyCode::Char('j'), ctrl, false),
            (KeyCode::Char('j'), ctrl, false),
            (KeyCode::Char('k'), ctrl, true),
            (KeyCode::Char('k'), ctrl, true),
        ] {
            press(&mut app, code, mods);
            assert_eq!(app.reading_post(), on, "{code:?} {mods:?}");
        }
        let comments = app.comments.as_ref().unwrap();
        assert_eq!(
            comments.open.selected, selected,
            "the comments' cursor stays"
        );

        // On the post, the motions scroll it.
        assert!(shows_line(&mut app, 1));
        press(&mut app, KeyCode::Char('G'), none);
        assert!(shows_line(&mut app, 60) && !shows_line(&mut app, 1));
        press(&mut app, KeyCode::Char('j'), none);
        assert!(shows_line(&mut app, 60), "no further");
        press(&mut app, KeyCode::Char('g'), none);
        press(&mut app, KeyCode::Char('g'), none);
        assert!(shows_line(&mut app, 1));
        for _ in 0..5 {
            press(&mut app, KeyCode::Char('j'), none);
        }
        assert!(!shows_line(&mut app, 1) && shows_line(&mut app, 20));
        for _ in 0..5 {
            press(&mut app, KeyCode::Char('k'), none);
        }
        assert!(shows_line(&mut app, 1));
        press(&mut app, KeyCode::Char('d'), ctrl);
        assert!(!shows_line(&mut app, 1));
        press(&mut app, KeyCode::Char('u'), ctrl);
        assert!(shows_line(&mut app, 1));
        let comments = app.comments.as_ref().unwrap();
        assert_eq!(
            comments.open.selected, selected,
            "the comments' cursor stays"
        );

        // Ctrl-i isn't `i` there, and keys about nothing under the cursor
        // go on as anywhere.
        press(&mut app, KeyCode::Char('i'), ctrl);
        assert_eq!(app.focus, Focus::Comments, "Ctrl-i isn't i");
        press(&mut app, KeyCode::Char('r'), ctrl);
        assert!(app.resizing.is_some(), "Ctrl-r resizes");
        app.resizing = None;
        assert!(app.reading_post());

        // Keys about a comment do nothing there. Esc stops what's on its
        // way first, as anywhere, then goes back to them.
        press(&mut app, KeyCode::Char('r'), none);
        assert!(app.comments.as_ref().unwrap().open.reply.is_none());
        app.finding = Some(Finding::new("@bob"));
        press(&mut app, KeyCode::Esc, none);
        assert!(app.finding.is_none() && app.reading_post());
        // `g` then Tab is nothing, as `g` then any key it doesn't go with.
        press(&mut app, KeyCode::Char('g'), none);
        press(&mut app, KeyCode::Tab, none);
        assert!(app.reading_post());
        press(&mut app, KeyCode::Esc, none);
        assert!(!app.reading_post() && app.comments.is_some());
        press(&mut app, KeyCode::Char('g'), none);
        press(&mut app, KeyCode::Tab, none);
        assert!(!app.reading_post());
        assert_eq!(app.focus, Focus::Comments);

        // `i` writes from either, and Esc then lands on the comments.
        press(&mut app, KeyCode::Tab, none);
        press(&mut app, KeyCode::Char('i'), none);
        assert_eq!(app.focus, Focus::CommentInput);
        press(&mut app, KeyCode::Esc, none);
        assert_eq!(app.focus, Focus::Comments);
        assert!(!app.reading_post());

        // Beside the chat, which shows the post, there's no post to go to.
        app.settings.comments_in_popup = false;
        grid_of(&mut app, 160, 40);
        press(&mut app, KeyCode::Tab, none);
        press(&mut app, KeyCode::Char('k'), ctrl);
        assert!(!app.comments.as_ref().unwrap().on_post);
    }

    #[test]
    fn the_keys_come_back_to_the_comments_not_to_the_post_over_them() {
        let mut app = test_app("comments-post-back");
        long_post_in_popup(&mut app, 60);
        let none = KeyModifiers::NONE;
        post_box(&mut app, 40);
        press(&mut app, KeyCode::Tab, none);
        assert!(app.reading_post());
        // Beside the chat, then the messages, then a popup again.
        app.settings.comments_in_popup = false;
        grid_of(&mut app, 160, 40);
        press(&mut app, KeyCode::Char('h'), none);
        assert_eq!(app.focus, Focus::Messages);
        app.settings.comments_in_popup = true;
        grid_of(&mut app, 160, 40);
        press(&mut app, KeyCode::Char('l'), none);
        assert_eq!(app.focus, Focus::Comments);
        assert!(app.comments_popup() && !app.reading_post());

        // Beside the chat and back, the keys in the comments all along.
        press(&mut app, KeyCode::Tab, none);
        assert!(app.reading_post());
        app.settings.comments_in_popup = false;
        grid_of(&mut app, 160, 40);
        app.settings.comments_in_popup = true;
        grid_of(&mut app, 160, 40);
        assert!(app.comments_popup() && !app.reading_post());

        // A file dropped on the terminal goes into their box, and Esc from
        // there lands on them.
        press(&mut app, KeyCode::Tab, none);
        let file = std::env::temp_dir().join("tuigram-test-comments-post-drop.txt");
        std::fs::write(&file, b"hi").unwrap();
        app.on_terminal_event(Event::Paste(file.to_string_lossy().into_owned()));
        assert_eq!(app.focus, Focus::CommentInput);
        grid_of(&mut app, 160, 40);
        press(&mut app, KeyCode::Esc, none);
        assert_eq!(app.focus, Focus::Comments);
        assert!(!app.reading_post());
    }

    #[test]
    fn tab_goes_to_the_post_over_the_comments_only_once_it_was_seen() {
        let mut app = test_app("comments-post-unseen");
        app.settings.comments_in_popup = true;
        let (_, post) = open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "first one")]);
        // Out of the stretch loaded before a frame showed it.
        app.open.as_mut().unwrap().messages.remove(&post);
        let said = screen_rows(&mut app, 160).pop().unwrap();
        assert!(!said.contains("Tab post"), "{said}");
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        assert!(!app.comments.as_ref().unwrap().on_post);
    }

    #[test]
    fn the_wheel_scrolls_the_post_over_the_comments_popup_and_a_click_gives_it_the_keys() {
        let mut app = test_app("comments-post-mouse");
        long_post_in_popup(&mut app, 60);
        post_box(&mut app, 40);
        let post = app.mouse.post.expect("drawn");
        let at = (post.x + 4, post.y + 2);
        app.on_mouse(mouse_at(MouseEventKind::ScrollDown, at));
        assert!(app.comments.as_ref().unwrap().post_top > 0);
        assert!(!app.reading_post(), "the wheel moves no keys");
        app.on_mouse(mouse_at(MouseEventKind::Down(MouseButton::Left), at));
        assert!(app.reading_post());

        post_box(&mut app, 40);
        let &(row, _, _) = app.mouse.comment_rows.first().unwrap();
        let x = app.mouse.comments.unwrap().x + 6;
        app.on_mouse(mouse_at(MouseEventKind::Down(MouseButton::Left), (x, row)));
        assert!(!app.reading_post());
        assert_eq!(app.focus, Focus::Comments);
    }

    #[test]
    fn the_status_bar_says_what_the_keys_do_on_the_post_over_the_comments() {
        let mut app = test_app("comments-post-hints");
        long_post_in_popup(&mut app, 60);
        let status = |app: &mut App| screen_rows(app, 160).pop().unwrap();
        let said = status(&mut app);
        assert!(said.contains("Tab post"), "{said}");
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        let said = status(&mut app);
        assert!(
            said.contains("j/k scroll") && said.contains("i write a comment"),
            "{said}"
        );
        assert!(!said.contains("r reply"), "{said}");
    }

    #[test]
    fn l_on_a_post_that_takes_comments_opens_them_as_c_does() {
        let mut app = test_app("comments-l");
        let none = KeyModifiers::NONE;
        app.focus = Focus::Messages;
        app.chats.add_local(-500, "Discussion", None);
        let open = app.open.as_mut().unwrap();
        let ids: Vec<i64> = open.messages.keys().copied().collect();
        open.selected = Some(ids[0]);
        press(&mut app, KeyCode::Char('l'), none);
        assert_eq!(app.focus, Focus::Messages, "no comments to go to");
        assert!(app.comments.is_none());

        let open = app.open.as_mut().unwrap();
        open.messages.get_mut(&ids[1]).unwrap().comments = Some(3);
        open.selected = Some(ids[1]);
        let said = screen_rows(&mut app, 160).pop().unwrap();
        assert!(said.contains("l comments"), "{said}");
        press(&mut app, KeyCode::Char('l'), none);
        assert_eq!(app.comments.as_ref().map(|c| c.post.1), Some(ids[1]));
        assert_eq!(app.focus, Focus::Comments);

        // From a message without, `l` goes to those open.
        press(&mut app, KeyCode::Char('h'), none);
        assert_eq!(app.focus, Focus::Messages);
        app.open.as_mut().unwrap().selected = Some(ids[0]);
        press(&mut app, KeyCode::Char('l'), none);
        assert_eq!(app.focus, Focus::Comments);
        assert_eq!(app.comments.as_ref().map(|c| c.post.1), Some(ids[1]));
    }

    /// The color of the bars beside the last row of message `id` in the
    /// chat, if it has them.
    fn bars_beside(app: &mut App, id: i64) -> Option<Color> {
        let mut terminal = Terminal::new(TestBackend::new(160, 40)).unwrap();
        terminal.draw(|f| ui::draw(f, app)).unwrap();
        let (buf, pane) = (terminal.backend().buffer(), app.mouse.history);
        let &(_, to, _) = app.mouse.message_rows.iter().find(|r| r.2 == id)?;
        let (left, right) = (&buf[(pane.x + 1, to - 1)], &buf[(pane.right() - 2, to - 1)]);
        assert_eq!(
            (left.symbol() == "▌", left.fg),
            (right.symbol() == "▐", right.fg)
        );
        (left.symbol() == "▌").then_some(left.fg)
    }

    #[test]
    fn the_post_whose_comments_are_open_stays_marked_in_the_chat() {
        let mut app = test_app("comments-post-marked");
        let ids: Vec<i64> = app
            .open
            .as_ref()
            .unwrap()
            .messages
            .keys()
            .copied()
            .collect();
        let (before, post) = (ids[ids.len() - 2], ids[ids.len() - 1]);
        open_comments_of(&mut app, post, vec![tdlib_text(-500, 1, "first one")]);
        assert_eq!(app.focus, Focus::Comments);
        let accent = app.colors.accent;
        assert_eq!(
            bars_beside(&mut app, post),
            Some(accent),
            "as the cursor was"
        );
        press(&mut app, KeyCode::Char('h'), KeyModifiers::NONE);
        assert_eq!(app.focus, Focus::Messages);
        assert_eq!(
            bars_beside(&mut app, post),
            Some(accent),
            "the cursor, on it"
        );
        press(&mut app, KeyCode::Char('k'), KeyModifiers::NONE);
        assert_eq!(app.open.as_ref().unwrap().selected, Some(before));
        assert_eq!(bars_beside(&mut app, before), Some(accent), "the cursor");
        let border = app.colors.border;
        assert_eq!(
            bars_beside(&mut app, post),
            Some(border),
            "as their pane's border"
        );
        app.settings.comments_in_popup = true;
        assert_eq!(
            bars_beside(&mut app, post),
            Some(border),
            "out of sight too"
        );
        press(&mut app, KeyCode::Char('l'), KeyModifiers::NONE);
        assert!(app.comments_popup());
        // It's in the popup, and they'd show beside it.
        assert_eq!(bars_beside(&mut app, post), None, "under their popup");
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.comments.is_none());
        assert_eq!(bars_beside(&mut app, post), None, "once they're closed");
    }

    #[test]
    fn the_comments_box_says_whom_comments_go_out_as_when_it_isnt_you() {
        let mut app = test_app("comments-anonymous");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "first one")]);
        let said = |app: &mut App| comment_rows(app).iter().any(|r| r.contains("anonymously"));
        assert!(!said(&mut app), "not as yourself");
        app.chats.set_send_as(-500, Some(Sender::Chat(-500)));
        assert!(said(&mut app), "as the group, like an anonymous admin");
        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
        assert!(said(&mut app), "writing");
        app.chats.set_send_as(-500, Some(Sender::User(1)));
        assert!(!said(&mut app));
        // As one of your channels, which it names.
        let says = |app: &mut App, words: &str| comment_rows(app).iter().any(|r| r.contains(words));
        app.chats.add_local(-77, "My Channel", None);
        app.chats.set_send_as(-500, Some(Sender::Chat(-77)));
        assert!(says(&mut app, "sent as My Channel"));
        app.chats.set_send_as(-500, Some(Sender::Chat(-78)));
        assert!(
            says(&mut app, "sent as one of your channels"),
            "one not loaded"
        );
    }

    #[test]
    fn the_comments_popup_comes_up_at_once_and_one_over_it_fades_in() {
        let mut app = test_app("comments-popup-fade");
        app.settings.animations = true;
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        screen_rows(&mut app, 100);
        assert!(app.comments_popup());
        let moving = |app: &mut App| app.motion.next_frame(Instant::now(), None).is_some();
        assert!(!moving(&mut app), "as their pane, nothing fades");
        press(&mut app, KeyCode::Char('?'), KeyModifiers::NONE);
        screen_rows(&mut app, 100);
        assert!(moving(&mut app), "`?` over them fades in");
    }

    #[test]
    fn y_in_the_comments_offers_a_comments_links_as_y_in_a_chat_does() {
        let mut app = test_app("comments-copy-links");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "see x.dev")]);
        let msg = app
            .comments
            .as_mut()
            .unwrap()
            .open
            .messages
            .get_mut(&1)
            .unwrap();
        msg.links = vec![Link {
            url: "https://x.dev".into(),
            disguise: None,
        }];
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        let menu = app.menu.take().expect("its text and its link");
        assert!(
            matches!(&menu.targets[..], [Target::Text(_), Target::Link(l)] if l.url == "https://x.dev")
        );
    }

    #[test]
    fn a_comment_pinned_read_or_played_shows_it_in_the_comments() {
        use tdlib_rs::types;
        let mut app = test_app("comments-flags");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        let msg = app
            .comments
            .as_mut()
            .unwrap()
            .open
            .messages
            .get_mut(&1)
            .unwrap();
        (msg.mention, msg.unplayed) = (true, true);
        app.on_update(Update::MessageIsPinned(types::UpdateMessageIsPinned {
            chat_id: -500,
            message_id: 1,
            is_pinned: true,
        }));
        app.on_update(Update::MessageMentionRead(
            types::UpdateMessageMentionRead {
                chat_id: -500,
                message_id: 1,
                unread_mention_count: 0,
            },
        ));
        app.on_update(Update::MessageContentOpened(
            types::UpdateMessageContentOpened {
                chat_id: -500,
                message_id: 1,
            },
        ));
        let open = &app.comments.as_ref().unwrap().open;
        let msg = &open.messages[&1];
        assert!(msg.pinned && !msg.mention && !msg.unplayed);
        assert!(open.pinned.is_empty(), "no pinned bar over them");
    }

    #[test]
    fn the_wheel_down_to_the_last_loaded_message_asks_for_newer_ones() {
        let mut app = test_app("wheel-newer");
        let open = app.open.as_mut().unwrap();
        let mut stretch = OpenChat::new(open.chat_id);
        stretch.add_page(Page::Around(20), crate::messages::tests::page(1..=40));
        stretch.at_newest = false;
        // A line each, 30 in sight: the top is far from the end.
        let spans = (1..=40)
            .map(|id| (id, id as usize - 1, id as usize))
            .collect();
        stretch.layout = Some(crate::messages::LineLayout { spans, height: 30 });
        stretch.scroll = Some(crate::messages::ScrollAnchor {
            msg_id: 1,
            offset: 0,
        });
        stretch.loading = None;
        *open = stretch;
        app.wheel_messages(Pane::Chat, 20);
        assert!(
            matches!(app.open.as_ref().unwrap().loading, Some(Page::Newer(_))),
            "the bottom of the view is at the last message loaded"
        );
    }

    #[test]
    fn a_recording_is_dropped_on_leaving_its_chat_or_the_account() {
        let mut app = test_app("record-leave");
        let (here, other) = two_chats(&app);
        let recording = |chat_id| {
            Some(Recording {
                recorder: Recorder::idle(),
                chat_id,
                topic: None,
            })
        };
        app.recording = recording(here);
        app.open_chat(other);
        assert!(
            app.recording.is_none(),
            "its y would send it to the chat left"
        );
        app.recording = recording(other);
        app.forget_session();
        assert!(app.recording.is_none(), "nor to another account");
    }

    #[test]
    fn v_stops_a_recording_from_whichever_pane_has_the_keys() {
        let mut app = test_app("record-stop-anywhere");
        let (here, _) = two_chats(&app);
        for focus in [Focus::Chats, Focus::Messages] {
            app.recording = Some(Recording {
                recorder: Recorder::idle(),
                chat_id: here,
                topic: None,
            });
            app.focus = focus;
            press(&mut app, KeyCode::Char('V'), KeyModifiers::NONE);
            assert!(app.recording.is_none(), "{focus:?}: the status bar says V");
        }
    }

    #[test]
    fn a_recorded_voice_message_goes_once_sent_and_stays_to_send_again() {
        use tdlib_rs::types;
        let mut app = test_app("record-upload");
        let outbox = app.outbox();
        std::fs::create_dir_all(&outbox).unwrap();
        let path = outbox.join("tuigram-voice-1-2.ogg");
        let elsewhere = outbox.with_file_name("tuigram-voice-1-3.ogg");
        for file in [&path, &elsewhere] {
            std::fs::write(file, b"x").unwrap();
        }
        // Telegram may still refuse it: Enter on "not sent" needs the file.
        let file = uploaded_file(&path);
        app.on_update(Update::File(types::UpdateFile { file }));
        assert!(path.exists(), "uploaded, not yet sent");
        app.on_update(voice_sent(&elsewhere));
        assert!(elsewhere.exists(), "not a recording in the outbox");
        app.on_update(voice_sent(&path));
        assert!(!path.exists(), "sent");
        std::fs::remove_file(&elsewhere).unwrap();
    }

    /// The file at `path`, uploaded.
    fn uploaded_file(path: &Path) -> tdlib_rs::types::File {
        use tdlib_rs::types;
        types::File {
            id: 5,
            local: types::LocalFile {
                path: path.to_string_lossy().into_owned(),
                ..Default::default()
            },
            remote: types::RemoteFile {
                is_uploading_completed: true,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// Telegram taking a voice message of the file at `path`.
    fn voice_sent(path: &Path) -> Update {
        use tdlib_rs::{enums, types};
        let mut message = tdlib_text(1, 9, "");
        message.content = enums::MessageContent::MessageVoiceNote(types::MessageVoiceNote {
            voice_note: types::VoiceNote {
                voice: uploaded_file(path),
                ..Default::default()
            },
            caption: types::FormattedText::default(),
            is_listened: false,
        });
        Update::MessageSendSucceeded(types::UpdateMessageSendSucceeded {
            message,
            old_message_id: 8,
        })
    }

    /// A text message from Chardy, user 2, as TDLib sends it.
    fn tdlib_text(chat_id: i64, id: i64, text: &str) -> tdlib_rs::types::Message {
        use tdlib_rs::{enums, types};
        types::Message {
            id,
            sender_id: enums::MessageSender::User(types::MessageSenderUser { user_id: 2 }),
            chat_id,
            sending_state: None,
            scheduling_state: None,
            is_outgoing: false,
            is_pinned: false,
            is_from_offline: false,
            can_be_saved: true,
            has_timestamped_media: false,
            is_channel_post: false,
            is_paid_star_suggested_post: false,
            is_paid_ton_suggested_post: false,
            contains_unread_mention: false,
            date: 1_800_000_000,
            edit_date: 0,
            forward_info: None,
            import_info: None,
            interaction_info: None,
            unread_reactions: Vec::new(),
            fact_check: None,
            suggested_post_info: None,
            reply_to: None,
            topic_id: None,
            self_destruct_type: None,
            self_destruct_in: 0.0,
            auto_delete_in: 0.0,
            via_bot_user_id: 0,
            sender_business_bot_user_id: 0,
            sender_boost_count: 0,
            paid_message_star_count: 0,
            author_signature: String::new(),
            media_album_id: 0,
            effect_id: 0,
            restriction_info: None,
            summary_language_code: String::new(),
            content: enums::MessageContent::MessageText(types::MessageText {
                text: types::FormattedText {
                    text: text.into(),
                    ..Default::default()
                },
                link_preview: None,
                link_preview_options: None,
            }),
            reply_markup: None,
        }
    }

    fn game() -> tdlib_rs::enums::MessageContent {
        use tdlib_rs::types;
        tdlib_rs::enums::MessageContent::MessageGame(types::MessageGame {
            game: types::Game {
                id: 3,
                short_name: "lumberjack".into(),
                title: "Lumber Jack".into(),
                text: types::FormattedText::default(),
                description: "Chop wood".into(),
                photo: types::Photo::default(),
                animation: None,
            },
        })
    }

    #[test]
    fn a_game_shows_its_title_and_its_play_button_asks_for_it_by_short_name() {
        use crate::messages::Msg;
        use tdlib_rs::{enums, types};
        let mut message = tdlib_text(1, 2, "");
        message.content = game();
        message.reply_markup = Some(enums::ReplyMarkup::InlineKeyboard(
            types::ReplyMarkupInlineKeyboard {
                rows: vec![vec![types::InlineKeyboardButton {
                    text: "Play Lumber Jack".into(),
                    icon_custom_emoji_id: 0,
                    style: enums::ButtonStyle::Default,
                    r#type: enums::InlineKeyboardButtonType::CallbackGame,
                }]],
            },
        ));
        let msg = Msg::from(message);
        assert_eq!(msg.text, "[Game] Lumber Jack");
        assert_eq!(
            msg.game.as_deref(),
            Some("lumberjack"),
            "what the bot knows it by"
        );
        assert_eq!(msg.keyboard.unwrap().rows[0][0].press, Press::Game);
    }

    #[test]
    fn a_scheduled_message_joins_the_history_only_once_its_sent() {
        use tdlib_rs::{enums, types};
        let mut app = test_app("scheduled-new");
        let open = app.open.as_ref().unwrap();
        let (chat_id, newest) = (open.chat_id, open.newest_id().unwrap());
        let arrive = |app: &mut App, message: &types::Message| {
            app.on_update(Update::NewMessage(types::UpdateNewMessage {
                message: message.clone(),
            }));
            app.open
                .as_ref()
                .unwrap()
                .messages
                .contains_key(&message.id)
        };
        let mut later = tdlib_text(chat_id, newest + 1, "later");
        later.is_outgoing = true;
        later.scheduling_state = Some(enums::MessageSchedulingState::SendAtDate(
            types::MessageSchedulingStateSendAtDate {
                send_date: 1_900_000_000,
                repeat_period: 0,
            },
        ));
        assert!(!arrive(&mut app, &later), "waits to be sent");
        later.id = newest + 2;
        later.scheduling_state = None;
        assert!(arrive(&mut app, &later), "sent");
    }

    #[test]
    fn a_scheduled_message_telegram_refuses_gives_its_text_back_to_an_empty_composer() {
        use tdlib_rs::{enums, types};
        crate::tg::quiet();
        let mut app = test_app("schedule-refused");
        let answered = plain_message(&mut app);
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let refused = |text: &str| {
            let mut message = tdlib_text(chat_id, 77, text);
            message.is_outgoing = true;
            message.reply_to = Some(enums::MessageReplyTo::Message(
                types::MessageReplyToMessage {
                    chat_id,
                    message_id: answered,
                    quote: None,
                    checklist_task_id: 0,
                    origin: None,
                    origin_send_date: 0,
                    content: None,
                },
            ));
            message.scheduling_state = Some(enums::MessageSchedulingState::SendAtDate(
                types::MessageSchedulingStateSendAtDate {
                    send_date: 1_900_000_000,
                    repeat_period: 0,
                },
            ));
            Update::MessageSendFailed(types::UpdateMessageSendFailed {
                message,
                old_message_id: 76,
                error: types::Error {
                    code: 400,
                    message: "SCHEDULE_TOO_MUCH".into(),
                },
            })
        };
        // It's in no history to send again from.
        app.on_update(refused("see you at 9"));
        assert_eq!(
            app.open.as_mut().unwrap().composer.lines(),
            ["see you at 9"]
        );
        let open = app.open.as_ref().unwrap();
        assert_eq!(
            open.reply.as_ref().map(|r| r.id),
            Some(answered),
            "still a reply"
        );
        let status = app.status.as_deref().unwrap_or_default();
        assert!(
            status.contains("SCHEDULE_TOO_MUCH") && status.contains("composer"),
            "{status}"
        );

        // What's written since stays as it is.
        app.open.as_mut().unwrap().composer = new_composer();
        app.open
            .as_mut()
            .unwrap()
            .composer
            .insert_str("something else");
        app.on_update(refused("see you at 9"));
        assert_eq!(
            app.open.as_mut().unwrap().composer.lines(),
            ["something else"]
        );

        // A die rolled for later, as the emoji that rolls it.
        app.open.as_mut().unwrap().composer = new_composer();
        let mut die = refused("");
        if let Update::MessageSendFailed(u) = &mut die {
            u.message.content = MessageContent::MessageDice(types::MessageDice {
                emoji: "🎲".into(),
                ..Default::default()
            });
        }
        app.on_update(die);
        assert_eq!(app.open.as_mut().unwrap().composer.lines(), ["🎲"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_recording_is_deleted_once_sent_though_its_folder_is_a_link() {
        let mut app = test_app("record-upload-link");
        let outbox = app.outbox();
        let real = outbox.with_file_name("real-outbox");
        std::fs::create_dir_all(&real).unwrap();
        let _ = std::fs::remove_file(&outbox);
        std::os::unix::fs::symlink(&real, &outbox).unwrap();
        // TDLib names a file by its real path.
        let path = std::fs::canonicalize(&real)
            .unwrap()
            .join("tuigram-voice-1-2.ogg");
        std::fs::write(&path, b"x").unwrap();
        app.on_update(voice_sent(&path));
        assert!(!path.exists());
    }

    /// The chat open in the demo, and another plain chat.
    fn two_chats(app: &App) -> (i64, i64) {
        let here = app.open.as_ref().unwrap().chat_id;
        let other = app
            .chats
            .ids()
            .iter()
            .copied()
            .find(|&id| id != here && !app.chats.is_forum(id) && !app.chats.is_secret(id))
            .unwrap();
        (here, other)
    }

    fn draft_text(app: &App, chat_id: i64) -> Option<&str> {
        app.chats.draft(chat_id).map(|d| d.text.as_str())
    }

    #[test]
    fn what_is_left_written_in_a_chat_is_its_draft_and_comes_back_when_it_opens() {
        crate::tg::quiet();
        let mut app = test_app("drafts");
        let none = KeyModifiers::NONE;
        let (here, other) = two_chats(&app);
        app.focus = Focus::Messages;
        press(&mut app, KeyCode::Char('i'), none);
        for c in "on my **way**".chars() {
            press(&mut app, KeyCode::Char(c), none);
        }
        // Esc keeps it, for your other devices.
        press(&mut app, KeyCode::Esc, none);
        assert_eq!(draft_text(&app, here), Some("on my **way**"));

        app.open_chat(other);
        assert_eq!(app.open.as_mut().unwrap().composer.lines().join("\n"), "");

        // Back, it's in the composer again, as it was typed.
        app.open_chat(here);
        assert_eq!(
            app.open.as_mut().unwrap().composer.lines().join("\n"),
            "on my **way**"
        );

        // Emptied, the draft goes once you leave.
        app.open.as_mut().unwrap().composer = new_composer();
        app.open_chat(other);
        assert_eq!(draft_text(&app, here), None);
    }

    #[test]
    fn a_draft_written_elsewhere_is_not_replaced_by_a_composer_nobody_touched() {
        crate::tg::quiet();
        let mut app = test_app("drafts-elsewhere");
        let (here, other) = two_chats(&app);
        // Written on the phone while the chat is open here.
        app.chats
            .keep_draft(here, Draft::new("from my phone", Some(7)));
        app.open_chat(other);
        assert_eq!(draft_text(&app, here), Some("from my phone"));
        // Opened again, it's in the composer, answering its message once
        // that's fetched.
        app.open_chat(here);
        assert_eq!(
            app.open.as_mut().unwrap().composer.lines().join("\n"),
            "from my phone"
        );
        let open = app.open.as_ref().unwrap();
        assert_eq!((open.draft_reply, open.reply.is_none()), (Some(7), true));
        // Left before the answer came, it still answers it.
        app.open_chat(other);
        assert_eq!(app.chats.draft(here).and_then(|d| d.reply_to), Some(7));
    }

    #[test]
    fn a_drafts_reply_that_is_not_shown_is_not_sent() {
        crate::tg::quiet();
        let mut app = test_app("drafts-hidden-reply");
        let none = KeyModifiers::NONE;
        let (here, other) = two_chats(&app);
        app.chats
            .keep_draft(here, Draft::new("from my phone", Some(7)));
        app.open_chat(other);
        app.open_chat(here);
        app.focus = Focus::Messages;
        // `r` on another message while message 7 is still being fetched,
        // then that reply cancelled: nothing shows over the composer.
        let open = app.open.as_mut().unwrap();
        assert_eq!(open.draft_reply, Some(7));
        open.add_page(Page::Latest, crate::messages::tests::page([1, 2, 3]));
        let another = 2;
        open.selected = Some(another);
        press(&mut app, KeyCode::Char('r'), none);
        let open = app.open.as_ref().unwrap();
        assert_eq!(open.reply.as_ref().map(|r| r.id), Some(another));
        assert_eq!(open.draft_reply, None, "message 7 can't come back over it");
        press(&mut app, KeyCode::Esc, none);
        press(&mut app, KeyCode::Esc, none);
        assert!(app.open.as_ref().unwrap().reply.is_none());
        assert_eq!(app.written().unwrap().1, None, "the draft answers nothing");

        // Sent before message 7 comes, the text doesn't answer it, and the
        // next message won't once it comes.
        app.open_chat(other);
        app.chats
            .keep_draft(here, Draft::new("from my phone", Some(7)));
        app.open_chat(here);
        let open = app.open.as_mut().unwrap();
        assert_eq!(open.draft_reply, Some(7));
        assert_eq!(open.take_reply(), None);
        assert_eq!(open.draft_reply, None);
        // A reply that's shown is sent.
        open.add_page(Page::Latest, crate::messages::tests::page([1, 2, 3]));
        open.selected = Some(2);
        press(&mut app, KeyCode::Char('r'), none);
        assert_eq!(app.open.as_mut().unwrap().take_reply(), Some(2));
    }

    #[test]
    fn the_status_bar_says_while_telegram_cant_be_reached() {
        let mut app = test_app("connection");
        let state =
            |state| Update::ConnectionState(tdlib_rs::types::UpdateConnectionState { state });
        app.on_update(state(ConnectionState::WaitingForNetwork));
        let rows = screen(&mut app);
        assert!(
            rows[19].starts_with(" NORMAL   Waiting for network…"),
            "{:?}",
            rows[19]
        );
        app.on_update(state(ConnectionState::ConnectingToProxy));
        assert!(screen(&mut app)[19].contains("Connecting to the proxy…"));
        app.on_update(state(ConnectionState::Ready));
        assert!(!screen(&mut app)[19].contains('…'));
    }

    #[test]
    fn ctrl_o_and_ctrl_i_go_back_and_forward_like_vims_jump_list() {
        let at = |chat_id, message_id| Jump {
            chat_id,
            topic: None,
            message_id,
        };
        let mut jumps = Jumps::default();
        jumps.leave(at(1, None));
        jumps.leave(at(2, Some(5)));
        jumps.leave(at(2, Some(5)));
        assert_eq!(jumps.go(true, Some(at(3, None))), Some(at(2, Some(5))));
        assert_eq!(jumps.go(true, Some(at(2, Some(5)))), Some(at(1, None)));
        assert_eq!(
            jumps.go(true, Some(at(1, None))),
            None,
            "the same place once"
        );
        assert_eq!(jumps.go(false, Some(at(1, None))), Some(at(2, Some(5))));
        assert!(jumps.can_go_back() && jumps.can_go_forward());

        // Going somewhere new forgets where Ctrl-i would have gone.
        jumps.leave(at(2, Some(5)));
        assert!(!jumps.can_go_forward());
        for id in 0..MAX_JUMPS as i64 * 2 {
            jumps.leave(at(id, None));
        }
        assert_eq!(jumps.back.len(), MAX_JUMPS);
    }

    #[test]
    fn gd_then_ctrl_o_and_ctrl_i_move_between_a_reply_and_what_it_answers() {
        let mut app = test_app("jumps");
        app.focus = Focus::Messages;
        let (none, ctrl) = (KeyModifiers::NONE, KeyModifiers::CONTROL);
        let reply = app
            .open
            .as_ref()
            .unwrap()
            .messages
            .iter()
            .find_map(|(&id, m)| {
                let to = m.reply_to.as_ref()?.message_id?;
                Some((id, to))
            });
        let (from, to) = reply.expect("the demo has a reply");
        let cursor = |app: &App| app.open.as_ref().unwrap().selected;
        app.open.as_mut().unwrap().selected = Some(from);

        press(&mut app, KeyCode::Char('g'), none);
        press(&mut app, KeyCode::Char('d'), none);
        assert_eq!(cursor(&app), Some(to));
        press(&mut app, KeyCode::Char('o'), ctrl);
        assert_eq!(cursor(&app), Some(from));
        // Ctrl-i, from a terminal with the kitty keyboard protocol.
        press(&mut app, KeyCode::Char('i'), ctrl);
        assert_eq!(cursor(&app), Some(to));
        assert!(app.focus == Focus::Messages, "not Insert mode");
        // And as most terminals send it.
        press(&mut app, KeyCode::Char('o'), ctrl);
        press(&mut app, KeyCode::Tab, none);
        assert_eq!(cursor(&app), Some(to));
        press(&mut app, KeyCode::Tab, none);
        assert_eq!(app.status.as_deref(), Some("Nothing to go forward to"));
    }

    #[test]
    fn h_and_l_go_from_the_chats_to_a_forums_topics_to_a_topics_messages_and_back() {
        let mut app = test_app("forum");
        crate::demo::show_forum(&mut app);
        let none = KeyModifiers::NONE;
        let topic = |app: &App| app.forum.as_ref().and_then(|f| f.current()).map(|t| t.id);
        assert!(app.focus == Focus::Topics);
        let open = topic(&app);
        assert_eq!(app.open.as_ref().and_then(|o| o.topic), open);

        press(&mut app, KeyCode::Char('j'), none);
        assert_ne!(topic(&app), open);
        press(&mut app, KeyCode::Char('k'), none);
        assert_eq!(topic(&app), open);
        // The topic open: nothing to load.
        press(&mut app, KeyCode::Char('l'), none);
        assert!(app.focus == Focus::Messages);
        press(&mut app, KeyCode::Char('h'), none);
        assert!(
            app.focus == Focus::Topics,
            "back to the topics, not the chats"
        );
        press(&mut app, KeyCode::Char('h'), none);
        assert!(app.focus == Focus::Chats);
        // The forum shown: its topics again, the one open kept.
        press(&mut app, KeyCode::Char('l'), none);
        assert!(app.focus == Focus::Topics);
        assert_eq!(app.open.as_ref().and_then(|o| o.topic), open);
        press(&mut app, KeyCode::Esc, none);
        assert!(app.focus == Focus::Chats);
        press(&mut app, KeyCode::Enter, none);
        press(&mut app, KeyCode::Enter, none);
        press(&mut app, KeyCode::Esc, none);
        assert!(
            app.focus == Focus::Topics,
            "Esc leaves a topic for the topics"
        );
    }

    #[test]
    fn whats_meant_for_one_topic_stays_out_of_another() {
        let mut app = test_app("forum-place");
        crate::demo::show_forum(&mut app);
        let (chat, topic) = app.open.as_ref().unwrap().destination();
        let Some(Topic::Forum(id)) = topic else {
            panic!("a topic is open");
        };
        let other = (chat, Some(Topic::Forum(id + 1)));
        app.focus = Focus::Messages;

        // A paste that comes back after another topic was opened.
        app.pasting = true;
        app.on_pasted(Pasted {
            place: other,
            content: Ok(Paste::Text("the screenshot".into())),
        });
        assert!(app.focus == Focus::Messages, "not Insert mode");
        assert!(!app.pasting);
        assert!(app.open.as_mut().unwrap().composer.is_empty());
        // Or once the keys went back to the topics.
        app.focus = Focus::Topics;
        app.on_pasted(Pasted {
            place: (chat, topic),
            content: Ok(Paste::Text("the screenshot".into())),
        });
        assert!(app.focus == Focus::Topics);
        assert!(app.open.as_mut().unwrap().composer.is_empty());
        app.focus = Focus::Messages;

        // A bot's alert, for a button pressed in another topic.
        app.on_bot_answer(
            (chat, Some(Topic::Forum(id + 1))),
            "Buy".into(),
            "Sold out",
            true,
            "",
        );
        assert!(app.notice.is_none());
        app.on_bot_answer(
            (chat, Some(Topic::Forum(id))),
            "Buy".into(),
            "Sold out",
            true,
            "",
        );
        assert!(app.notice.is_some());
        app.notice = None;

        // `gd` to a message of another topic keeps the view.
        let before: Vec<i64> = app
            .open
            .as_ref()
            .unwrap()
            .messages
            .keys()
            .copied()
            .collect();
        app.open.as_mut().unwrap().loading = Some(Page::Around(1));
        app.on_history((chat, topic), Page::Around(1), Some(Vec::new()));
        let after: Vec<i64> = app
            .open
            .as_ref()
            .unwrap()
            .messages
            .keys()
            .copied()
            .collect();
        assert_eq!(before, after);
        assert_eq!(
            app.status.as_deref(),
            Some("That message isn't in this topic")
        );

        // Reading one topic, a message in another still notifies, where the
        // terminal never says whether its window has focus.
        assert!(app.sees(chat, Some(id)));
        assert!(!app.sees(chat, Some(id + 1)));
    }

    #[test]
    fn ctrl_r_in_a_forums_topics_resizes_their_pane() {
        let mut app = test_app("forum-resize");
        crate::demo::show_forum(&mut app);
        let none = KeyModifiers::NONE;
        // Where the topics pane's top right corner is: the chat list's is
        // the first.
        let edge = |rows: &[String]| {
            let top: Vec<char> = rows[0].chars().collect();
            top.iter()
                .enumerate()
                .filter(|&(_, &c)| matches!(c, '╮' | '┐'))
                .map(|(i, _)| i)
                .nth(1)
                .unwrap()
        };
        let start = edge(&screen_of(&mut app, 140));
        let list = app.settings.chat_list_width;

        press(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert_eq!(app.resizing, Some(Resizing::Topics));
        press(&mut app, KeyCode::Char('l'), none);
        press(&mut app, KeyCode::Char('l'), none);
        let rows = screen_of(&mut app, 140);
        assert_eq!(edge(&rows), start + 4, "two columns a press");
        assert!(rows.last().unwrap().contains("topics 34 columns"));
        assert_eq!(app.settings.chat_list_width, list, "the chat list stays");
        let saved = |app: &App| Settings::load(&app.settings_path).unwrap().topics_width;
        assert_eq!(saved(&app), 34, "kept for next time as it's pressed");
        press(&mut app, KeyCode::Esc, none);
        assert_eq!(
            edge(&screen_of(&mut app, 140)),
            start + 4,
            "Esc leaves it as it is"
        );

        press(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
        press(&mut app, KeyCode::Char('h'), none);
        press(&mut app, KeyCode::Enter, none);
        assert!(app.resizing.is_none());
        assert_eq!(app.settings.topics_width, 32);
        assert_eq!(saved(&app), 32);

        // Elsewhere, Ctrl-r still resizes the chat list.
        app.focus = Focus::Messages;
        press(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert!(matches!(app.resizing, Some(Resizing::List)));
    }

    #[test]
    fn with_the_chat_list_on_the_right_the_topics_are_still_between_it_and_the_messages() {
        let mut app = test_app("forum-right");
        crate::demo::show_forum(&mut app);
        app.settings.chat_list_side = Side::Right;
        let rows = screen_of(&mut app, 140);
        let top = &rows[0];
        let messages = top.find("Rustaceans › Async").expect("the messages' title");
        let topics = top.find("Rustaceans · topics").expect("the topics' title");
        let chats = top.find("Chats (").expect("the chat list's title");
        assert!(messages < topics && topics < chats, "{top}");
        // `l` goes toward the list, now on the right.
        press(&mut app, KeyCode::Char('l'), KeyModifiers::NONE);
        assert!(app.focus == Focus::Chats);
        press(&mut app, KeyCode::Char('h'), KeyModifiers::NONE);
        assert!(app.focus == Focus::Topics);
        press(&mut app, KeyCode::Char('h'), KeyModifiers::NONE);
        assert!(app.focus == Focus::Messages);
    }

    #[test]
    fn tab_and_shift_tab_in_the_chat_list_go_round_the_folders() {
        let mut app = test_app("folders");
        app.focus = Focus::Chats;
        // The demo's folders, loaded already, so nothing is asked of TDLib.
        let (friends, work) = (List::Folder(1), List::Folder(2));
        app.loaded_lists.extend([List::Main, friends, work]);
        let none = KeyModifiers::NONE;
        let top = |app: &mut App| screen(app)[1].clone();
        assert!(top(&mut app).contains(" All 3 "), "{}", top(&mut app));

        press(&mut app, KeyCode::Tab, none);
        assert_eq!(app.chats.shown(), friends);
        app.chats.refresh();
        assert!(
            app.chats
                .ids()
                .iter()
                .all(|&id| app.chats.in_list(id, friends))
        );
        press(&mut app, KeyCode::Tab, none);
        assert_eq!(app.chats.shown(), work);
        press(&mut app, KeyCode::Tab, none);
        assert_eq!(app.chats.shown(), List::Main, "round the end");
        press(&mut app, KeyCode::BackTab, none);
        assert_eq!(app.chats.shown(), work);
        let first = app.chats.ids()[0];
        assert_eq!(app.selected, Some(first), "on the folder's first chat");
    }

    /// The id of a message in the demo chat that Enter does nothing else
    /// with, under the cursor.
    fn plain_message(app: &mut App) -> i64 {
        let open = app.open.as_mut().unwrap();
        let id = open
            .messages
            .iter()
            .find(|(_, m)| m.state == SendState::Sent && m.poll.is_none() && !m.hides_spoilers())
            .map(|(&id, _)| id)
            .unwrap();
        open.selected = Some(id);
        id
    }

    #[test]
    fn enter_on_a_message_that_was_not_sent_sends_it_again_if_telegram_can_take_it() {
        let mut app = test_app("resend");
        app.focus = Focus::Messages;
        let id = plain_message(&mut app);
        let set = |app: &mut App, can_retry| {
            let open = app.open.as_mut().unwrap();
            open.messages.get_mut(&id).unwrap().state = SendState::Failed { can_retry };
        };
        set(&mut app, true);
        let rows = screen(&mut app);
        assert!(rows[19].contains("Enter send again"), "{:?}", rows[19]);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(app.status, None);
        assert!(app.menu.is_none(), "nothing opens instead");

        set(&mut app, false);
        assert!(!screen(&mut app)[19].contains("Enter send again"));
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            app.status.as_deref(),
            Some("Telegram won't take this message again: `d` deletes it")
        );
    }

    #[test]
    fn a_chat_marked_unread_elsewhere_is_unmarked_once_opened_even_the_one_open() {
        let mut app = test_app("marked-unread");
        let (here, other) = two_chats(&app);
        app.chats.set_marked_unread(other, true);
        app.open_chat(other);
        assert!(!app.chats.get(other).unwrap().marked_unread);
        // Marked on the phone while it's open here: Enter on it again.
        app.chats.set_marked_unread(other, true);
        app.focus = Focus::Chats;
        app.selected = Some(other);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(!app.chats.get(other).unwrap().marked_unread);
        assert!(!app.chats.get(here).unwrap().marked_unread);
    }

    #[test]
    fn a_archives_the_chat_and_the_cursor_goes_on_to_the_next() {
        let mut app = test_app("archive");
        app.focus = Focus::Chats;
        app.chats.refresh();
        let ids = app.chats.ids().to_vec();
        app.selected = Some(ids[1]);
        // Ctrl-a isn't `a`.
        press(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
        assert!(app.toast.is_none() && app.selected == Some(ids[1]));
        press(&mut app, KeyCode::Char('a'), KeyModifiers::NONE);
        assert_eq!(app.selected, Some(ids[2]));
        assert_eq!(
            app.toast.as_ref().map(|t| t.title.as_str()),
            Some("Archived")
        );
        // The last one: the cursor goes up instead.
        let last = *ids.last().unwrap();
        app.selected = Some(last);
        press(&mut app, KeyCode::Char('a'), KeyModifiers::NONE);
        assert_eq!(app.selected, Some(ids[ids.len() - 2]));
    }

    #[test]
    fn tab_in_a_chats_search_finishes_filters_and_a_bad_one_says_why() {
        let mut app = test_app("search-filters");
        app.focus = Focus::Messages;
        let none = KeyModifiers::NONE;
        let typed = |app: &App| app.prompt.as_ref().unwrap().query();
        press(&mut app, KeyCode::Char('/'), none);
        for c in "trail h".chars() {
            press(&mut app, KeyCode::Char(c), none);
        }
        press(&mut app, KeyCode::Tab, none);
        assert_eq!(typed(&app), "trail has:");
        for c in "ph".chars() {
            press(&mut app, KeyCode::Char(c), none);
        }
        press(&mut app, KeyCode::Tab, none);
        assert_eq!(typed(&app), "trail has:photo");
        for c in " from:".chars() {
            press(&mut app, KeyCode::Char(c), none);
        }
        press(&mut app, KeyCode::Tab, none);
        assert_eq!(typed(&app), "trail has:photo from:me");

        for c in " has:video".chars() {
            press(&mut app, KeyCode::Char(c), none);
        }
        press(&mut app, KeyCode::Enter, none);
        assert_eq!(app.status.as_deref(), Some("Only one has: at a time"));
        assert!(app.open.as_ref().unwrap().search.is_none(), "nothing asked");
    }

    #[test]
    fn from_tab_offers_the_usernames_of_chats_in_the_list() {
        let mut app = test_app("from-tab-chats");
        app.focus = Focus::Messages;
        let none = KeyModifiers::NONE;
        let (_, other) = two_chats(&app);
        app.chats.add_local(other, "Hiking", None).peer = Some(Peer::Supergroup(9));
        app.chats.set_username(
            Peer::Supergroup(9),
            Some(&tdlib_rs::types::Usernames {
                active_usernames: vec!["hikingclub".into()],
                ..Default::default()
            }),
        );
        press(&mut app, KeyCode::Char('/'), none);
        for c in "from:@h".chars() {
            press(&mut app, KeyCode::Char(c), none);
        }
        press(&mut app, KeyCode::Tab, none);
        assert_eq!(app.prompt.as_ref().unwrap().query(), "from:@hikingclub");
    }

    #[test]
    fn a_search_with_a_media_filter_opens_the_media_browser() {
        let mut app = test_app("media-browser");
        app.focus = Focus::Messages;
        let none = KeyModifiers::NONE;
        press(&mut app, KeyCode::Char('/'), none);
        for c in "has:file".chars() {
            press(&mut app, KeyCode::Char(c), none);
        }
        press(&mut app, KeyCode::Enter, none);
        let menu = app.media_menu.as_ref().expect("the browser opened");
        assert_eq!(menu.query, "has:file");
        assert!(menu.loading, "the first page was asked for");
        assert!(app.open.as_ref().unwrap().search.is_none(), "no n/N search");
        press(&mut app, KeyCode::Esc, none);
        assert!(app.media_menu.is_none());

        // A text-only search stays the n/N kind.
        press(&mut app, KeyCode::Char('/'), none);
        for c in "hello".chars() {
            press(&mut app, KeyCode::Char(c), none);
        }
        press(&mut app, KeyCode::Enter, none);
        assert!(app.media_menu.is_none());
        assert!(app.open.as_ref().unwrap().search.is_some());
    }

    #[test]
    fn a_failed_media_search_says_so_in_its_window() {
        let mut app = test_app("media-error");
        app.focus = Focus::Messages;
        let none = KeyModifiers::NONE;
        press(&mut app, KeyCode::Char('/'), none);
        for c in "has:file".chars() {
            press(&mut app, KeyCode::Char(c), none);
        }
        press(&mut app, KeyCode::Enter, none);
        assert!(app.media_menu.is_some());
        let chat_id = app.open.as_ref().unwrap().chat_id;
        app.on_tg(TgEvent::Found {
            chat_id,
            topic: None,
            query: "has:file".into(),
            found: Err("Nobody on Telegram is called @x".into()),
        });
        assert!(app.media_menu.is_some(), "the window stays");
        let text = screen(&mut app).join("\n");
        assert!(text.contains("Nobody on Telegram"), "says why: {text}");
    }

    #[test]
    fn a_photo_search_shows_a_grid_of_previews() {
        use ratatui_image::picker::ProtocolType;

        let mut app = test_app("mediagrid");
        app.focus = Focus::Messages;
        let none = KeyModifiers::NONE;
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ProtocolType::Kitty);
        app.images = Images::new(picker, unbounded_channel().0);
        let row = |id: i64| crate::search::MediaRow {
            id,
            label: format!("photo {id}"),
            sender: crate::messages::Sender::User(1),
            outgoing: false,
            date: 0,
            file_id: None,
            downloaded: false,
            preview: Some(crate::messages::Preview {
                file_id: id as i32,
                width: 800,
                height: 600,
                thumbnail: None,
                look: crate::messages::Look::Photo,
            }),
            round: false,
        };
        let mut menu = crate::search::MediaMenu::new(
            "has:photo".into(),
            crate::search::parse("has:photo").unwrap(),
        );
        menu.rows = (1..=13).map(row).collect();
        menu.done = true;
        app.media_menu = Some(menu);

        // The grid's metrics come from its drawing, newest at the top
        // left: the first row is photos 1 to 4, photo 5 under photo 1.
        let shown = screen_tall(&mut app);
        let at = |needle: &str| {
            shown
                .iter()
                .enumerate()
                .find_map(|(y, line)| line.find(needle).map(|x| (y, x)))
                .unwrap_or_else(|| panic!("{needle} on screen: {}", shown.join("\n")))
        };
        let menu = app.media_menu.as_ref().unwrap();
        assert_eq!(menu.grid_columns, 4);
        let page = menu.grid_page;
        assert_eq!(page % 4, 0, "whole rows: {page}");
        let (one, five) = (at("photo 1"), at("photo 5"));
        assert_eq!(one.0, at("photo 2").0, "a row across");
        assert!(at("photo 2").1 > one.1, "newer on the left");
        assert!(five.0 > one.0, "the next row under it");
        let text = shown.join("\n");
        assert!(text.contains("has:photo (13) · 1/2"), "title: {text}");
        assert!(text.contains("· photo 1"), "the cursor's match: {text}");

        // The keys move by cells, rows and pages; h and l move, not close
        // or open.
        press(&mut app, KeyCode::Char('j'), none);
        assert_eq!(app.media_menu.as_ref().unwrap().selected, 4, "a row down");
        press(&mut app, KeyCode::Char('h'), none);
        assert_eq!(app.media_menu.as_ref().unwrap().selected, 3, "a cell left");
        assert!(app.media_menu.is_some(), "h moves in the grid");
        press(&mut app, KeyCode::Char('l'), none);
        assert_eq!(app.media_menu.as_ref().unwrap().selected, 4, "l moves too");
        press(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL);
        let wanted = (4 + page).min(12);
        assert_eq!(
            app.media_menu.as_ref().unwrap().selected,
            wanted,
            "a page down"
        );
        let text = screen_tall(&mut app).join("\n");
        assert!(text.contains("· 2/2"), "the second page: {text}");

        // - and = change the columns, 3 to 5.
        press(&mut app, KeyCode::Char('-'), none);
        assert_eq!(app.media_columns, 3);
        for _ in 0..3 {
            press(&mut app, KeyCode::Char('='), none);
        }
        assert_eq!(app.media_columns, 5, "no more than 5");
        for _ in 0..3 {
            press(&mut app, KeyCode::Char('-'), none);
        }
        assert_eq!(app.media_columns, 3, "no fewer than 3");

        press(&mut app, KeyCode::Esc, none);
        assert!(app.media_menu.is_none());
    }

    #[test]
    fn other_media_searches_keep_the_list() {
        use ratatui_image::picker::ProtocolType;

        let mut app = test_app("medialist");
        app.focus = Focus::Messages;
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ProtocolType::Kitty);
        app.images = Images::new(picker, unbounded_channel().0);
        let row = |id: i64| crate::search::MediaRow {
            id,
            label: format!("photo {id}"),
            sender: crate::messages::Sender::User(1),
            outgoing: false,
            date: 0,
            file_id: Some(id as i32),
            downloaded: true,
            preview: Some(crate::messages::Preview {
                file_id: id as i32,
                width: 800,
                height: 600,
                thumbnail: None,
                look: crate::messages::Look::Photo,
            }),
            round: false,
        };
        // A file search lists, even where photos would draw.
        let mut menu = crate::search::MediaMenu::new(
            "has:file".into(),
            crate::search::parse("has:file").unwrap(),
        );
        menu.rows = vec![row(1)];
        app.media_menu = Some(menu);
        let text = screen(&mut app).join("\n");
        assert!(text.contains("✓ photo 1"), "a list row: {text}");
        assert_eq!(
            app.media_menu.as_ref().unwrap().grid_columns,
            0,
            "no grid drawn"
        );

        // And a photo search lists where the terminal draws only blocks.
        app.images = Images::new(Picker::halfblocks(), unbounded_channel().0);
        let mut menu = crate::search::MediaMenu::new(
            "has:photo".into(),
            crate::search::parse("has:photo").unwrap(),
        );
        menu.rows = vec![row(1)];
        app.media_menu = Some(menu);
        let text = screen(&mut app).join("\n");
        assert!(text.contains("✓ photo 1"), "a list row: {text}");
        assert_eq!(
            app.media_menu.as_ref().unwrap().grid_columns,
            0,
            "no grid without photos"
        );
    }

    #[test]
    fn from_turns_me_a_name_or_a_known_username_into_a_sender() {
        let mut app = test_app("search-from");
        let resolve = |app: &App, typed: &str| {
            let ask = search::parse(typed).unwrap();
            app.resolve_sender(ask).map(|a| a.from)
        };
        let me = app.chats.my_id().unwrap();
        assert_eq!(
            resolve(&app, "from:me"),
            Ok(Some(Who::Sender(Sender::User(me))))
        );
        // A sender of the loaded messages, by part of their name.
        let (id, name) = app
            .open
            .as_ref()
            .unwrap()
            .messages
            .values()
            .find_map(|m| match m.sender {
                Sender::User(id) if id != me => Some((id, app.users.get(&id)?.clone())),
                _ => None,
            })
            .expect("someone else wrote");
        let first = name.split_whitespace().next().unwrap().to_lowercase();
        let found = resolve(&app, &format!("from:{first}"));
        assert_eq!(found, Ok(Some(Who::Sender(Sender::User(id)))));
        assert!(
            resolve(&app, "from:Zelda")
                .unwrap_err()
                .starts_with("Nobody called Zelda")
        );

        app.chats.set_username(
            Peer::User(id),
            Some(&tdlib_rs::types::Usernames {
                active_usernames: vec!["maya".into()],
                ..Default::default()
            }),
        );
        assert_eq!(
            resolve(&app, "from:@Maya"),
            Ok(Some(Who::Sender(Sender::User(id))))
        );
        assert_eq!(
            resolve(&app, "from:@stranger"),
            Ok(Some(Who::Username("stranger".into()))),
            "TDLib looks it up"
        );
    }

    #[test]
    fn tab_completes_a_command_and_goes_on_to_the_next_that_fits() {
        let mut app = test_app("command-tab");
        let none = KeyModifiers::NONE;
        let typed = |app: &App| app.prompt.as_ref().unwrap().query();
        press(&mut app, KeyCode::Char(':'), none);
        press(&mut app, KeyCode::Char('l'), none);
        press(&mut app, KeyCode::Tab, none);
        assert_eq!(typed(&app), "leave");
        let rows = screen(&mut app).join("\n");
        assert!(rows.contains("Commands · Tab completes"), "{rows}");
        press(&mut app, KeyCode::Tab, none);
        assert_eq!(typed(&app), "logout");
        press(&mut app, KeyCode::Tab, none);
        assert_eq!(typed(&app), "leave", "round the end");
        press(&mut app, KeyCode::BackTab, none);
        assert_eq!(typed(&app), "logout");

        // Typing starts over from what's there.
        for _ in 0.."logout".len() - 2 {
            press(&mut app, KeyCode::Backspace, none);
        }
        press(&mut app, KeyCode::Tab, none);
        assert_eq!(typed(&app), "logout", "the only one with lo");
        press(&mut app, KeyCode::Tab, none);
        assert_eq!(typed(&app), "logout");

        app.prompt = None;
        press(&mut app, KeyCode::Char(':'), none);
        press(&mut app, KeyCode::Char('x'), none);
        press(&mut app, KeyCode::Tab, none);
        assert_eq!(typed(&app), "x", "nothing fits");
        assert!(app.prompt.is_some(), "and nothing ran");
    }

    #[test]
    fn gp_lists_the_pinned_messages_and_enter_goes_to_one() {
        let mut app = test_app("pinned");
        app.focus = Focus::Messages;
        let (none, ctrl) = (KeyModifiers::NONE, KeyModifiers::CONTROL);
        let pinned = app.open.as_ref().unwrap().pinned[0].id;
        let cursor = |app: &App| app.open.as_ref().unwrap().selected;
        assert_eq!(cursor(&app), None, "on the newest");

        press(&mut app, KeyCode::Char('g'), none);
        press(&mut app, KeyCode::Char('p'), none);
        assert!(app.pinned_menu.is_some(), "not a paste");
        assert!(
            screen(&mut app)
                .join("\n")
                .contains(" Pinned messages (1) ")
        );
        press(&mut app, KeyCode::Enter, none);
        assert!(app.pinned_menu.is_none());
        assert_eq!(cursor(&app), Some(pinned));
        press(&mut app, KeyCode::Char('o'), ctrl);
        assert_eq!(cursor(&app), None, "Ctrl-o comes back");

        app.open.as_mut().unwrap().pinned.clear();
        press(&mut app, KeyCode::Char('g'), none);
        press(&mut app, KeyCode::Char('p'), none);
        assert!(app.pinned_menu.is_none());
        assert_eq!(
            app.status.as_deref(),
            Some("No pinned messages in this chat")
        );
    }

    #[test]
    fn the_pin_popup_fills_in_once_tdlib_says_and_old_lists_are_dropped() {
        let mut app = test_app("pin");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let menu = |id| PinMenu::new(id, "hi".into(), Place::Group, String::new());
        let pinnable = |message_id, pinnable| TgEvent::Pinnable {
            chat_id,
            message_id,
            pinnable: Some(pinnable),
        };
        app.pin_menu = Some(menu(4));
        app.on_tg(pinnable(5, true));
        assert!(
            app.pin_menu.as_ref().unwrap().choices.is_empty(),
            "another message"
        );
        app.on_tg(pinnable(4, true));
        assert_eq!(app.pin_menu.as_ref().unwrap().choices.len(), 2);
        app.pin_menu = Some(menu(4));
        app.on_tg(pinnable(4, false));
        assert!(app.pin_menu.is_none());
        assert_eq!(app.status.as_deref(), Some("You can't pin messages here"));

        // An answer to an older request misses what was pinned since.
        app.open.as_mut().unwrap().pinned_asked = 2;
        app.on_tg(TgEvent::Pinned {
            chat_id,
            topic: None,
            request: 1,
            messages: Some(Vec::new()),
        });
        assert_eq!(app.open.as_ref().unwrap().pinned.len(), 1);
        app.on_tg(TgEvent::Pinned {
            chat_id,
            topic: None,
            request: 2,
            messages: Some(Vec::new()),
        });
        assert!(app.open.as_ref().unwrap().pinned.is_empty());
    }

    #[test]
    fn enter_on_a_bots_message_lists_its_buttons_then_its_links() {
        use crate::buttons::{Button, Keyboard};
        let mut app = test_app("buttons");
        app.focus = Focus::Messages;
        let id = plain_message(&mut app);
        let none = KeyModifiers::NONE;
        let msg = app.open.as_mut().unwrap().messages.get_mut(&id).unwrap();
        msg.links = vec![Link::from("https://example.com/menu")];
        msg.keyboard = Some(Keyboard {
            rows: vec![vec![
                Button {
                    label: "Pay".into(),
                    press: Press::Unsupported("Payments only work in Telegram's own apps".into()),
                },
                Button {
                    label: "Our site".into(),
                    press: Press::Open(Link {
                        url: "https://shop.example/".into(),
                        disguise: Some("Our site".into()),
                    }),
                },
            ]],
            reply: false,
        });

        press(&mut app, KeyCode::Enter, none);
        let menu = app.button_menu.as_ref().expect("the buttons");
        assert_eq!(menu.rows.len(), 2, "and the message's link");
        let rows = screen(&mut app).join("\n");
        assert!(rows.contains(" Buttons "), "{rows}");
        assert!(rows.contains("Open link: example.com"), "{rows}");
        assert!(
            rows.contains("Payments only work in Telegram's own apps"),
            "what Enter does"
        );

        // A second Enter right after the first, or one held down, presses
        // nothing.
        press(&mut app, KeyCode::Enter, none);
        assert_eq!(app.status, None);
        let ago = Instant::now() - CONFIRM_GRACE;
        app.button_menu.as_mut().unwrap().shown = ago;
        press(&mut app, KeyCode::Enter, none);
        assert_eq!(
            app.status.as_deref(),
            Some("Payments only work in Telegram's own apps")
        );
        assert!(app.button_menu.is_some(), "stays up");
        press(&mut app, KeyCode::Char('l'), none);
        press(&mut app, KeyCode::Enter, none);
        assert!(app.button_menu.is_none());
        let confirm = app.confirm.as_ref().expect("its words aren't its address");
        assert!(matches!(&confirm.action, Confirmed::OpenLink(u) if u == "https://shop.example/"));

        // No number presses one: none are drawn.
        app.confirm = None;
        press(&mut app, KeyCode::Enter, none);
        app.button_menu.as_mut().unwrap().shown = ago;
        press(&mut app, KeyCode::Char('2'), none);
        assert!(app.confirm.is_none() && app.button_menu.is_some());
    }

    /// Makes the open chat one with a bot.
    fn open_with_bot(app: &mut App, bot: i64, name: &str) {
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let chat = app.chats.add_local(chat_id, name, None);
        (chat.is_private, chat.peer) = (true, Some(Peer::User(bot)));
        app.chats.set_bot(bot, true);
        let messages = app.open.as_mut().unwrap().messages.values_mut();
        messages.for_each(|m| m.outgoing = false);
    }

    /// Enter on a message with one button, then on the button.
    fn press_a_button(app: &mut App, button: Press) -> i64 {
        use crate::buttons::{Button, Keyboard};
        app.focus = Focus::Messages;
        let id = plain_message(app);
        let msg = app.open.as_mut().unwrap().messages.get_mut(&id).unwrap();
        msg.sender = Sender::User(1);
        msg.links.clear();
        msg.file = None;
        msg.keyboard = Some(Keyboard {
            rows: vec![vec![Button {
                label: "Open shop".into(),
                press: button,
            }]],
            reply: false,
        });
        app.button_menu = None;
        press(app, KeyCode::Enter, KeyModifiers::NONE);
        app.button_menu.as_mut().expect("the buttons").shown = Instant::now() - CONFIRM_GRACE;
        press(app, KeyCode::Enter, KeyModifiers::NONE);
        id
    }

    #[test]
    fn over_ssh_a_web_app_doesnt_open_since_its_address_signs_you_in() {
        let mut app = test_app("web-app-ssh");
        open_with_bot(&mut app, 7_700_001, "Shop Bot");
        app.set_over_ssh(true);
        app.toast = None;
        press_a_button(&mut app, Press::WebApp("https://shop.example/app".into()));
        assert!(app.confirm.is_none() && app.toast.is_none());
        let said = app.status.take().unwrap_or_default();
        assert!(said.contains("SSH"), "{said}");
    }

    #[test]
    fn a_web_app_asks_first_saying_whom_it_signs_you_in_to_and_where() {
        let mut app = test_app("web-app-ask");
        let bot = 7_700_001;
        let url = "https://shop.example/app";
        // Sixty-four wide characters, as long as Telegram takes a name.
        let name = format!("Shop Bot{}", "買".repeat(56));
        open_with_bot(&mut app, bot, &name);
        app.chats.set_badge(Peer::User(bot), Some(Badge::Scam));
        press_a_button(&mut app, Press::WebApp(url.into()));

        let confirm = app.confirm.as_ref().expect("asks first");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        assert!(matches!(
            &confirm.action,
            Confirmed::OpenWebApp { chat_id: c, topic: None, bot: b, url: u }
                if *c == chat_id && *b == bot && u == url
        ));
        assert_eq!(confirm.site.as_ref().unwrap().host, "shop.example");
        let rows = screen(&mut app).join("\n");
        assert!(rows.contains("Open this web app?"), "{rows}");
        assert!(rows.contains("Bot:           Shop"), "{rows}");
        assert!(rows.contains("Telegram marks it as a SCAM"), "{rows}");
        assert!(rows.contains("shop.example"), "{rows}");
        let narrow = screen_of(&mut app, 60).join("\n");
        assert!(narrow.contains("photo and language."), "{narrow}");
        // What you agree to is there to its last word, in every language.
        for lang in [lang::Lang::En, lang::Lang::Ru, lang::Lang::Vi] {
            lang::set(lang);
            app.confirm = None;
            press_a_button(&mut app, Press::WebApp(url.into()));
            let lines = app.confirm.as_ref().unwrap().lines.clone();
            let narrow = screen_of(&mut app, 60).join("\n");
            for line in &lines[1..] {
                let end = line.split_whitespace().last().unwrap();
                assert!(narrow.contains(end), "{line}\n{narrow}");
            }
        }
        lang::set(lang::Lang::En);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.confirm.is_some(), "only y goes ahead");
    }

    #[test]
    fn a_warning_the_window_is_too_small_for_cant_be_agreed_to() {
        let mut app = test_app("confirm-cut");
        open_with_bot(&mut app, 7_700_006, "Shop Bot");
        press_a_button(&mut app, Press::WebApp("https://shop.example/".into()));
        app.confirm.as_mut().unwrap().shown = Instant::now() - CONFIRM_GRACE;

        let rows = screen_sized(&mut app, 100, 8).join("\n");
        assert!(rows.contains("Make the window bigger"), "{rows}");
        assert!(!rows.contains("y open"), "nor in the status bar: {rows}");
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert!(app.confirm.is_some(), "what couldn't be read");

        let rows = screen_sized(&mut app, 100, 20).join("\n");
        assert!(rows.contains("y open · Esc"), "{rows}");
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        let confirm = app.confirm.as_mut().expect("it can only now be read");
        confirm.shown = Instant::now() - CONFIRM_GRACE;
        screen_sized(&mut app, 100, 20);
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert!(app.confirm.is_none());
        assert!(app.opening_web_app.is_some());
    }

    #[test]
    fn a_confirmation_too_big_for_the_message_pane_takes_the_whole_window() {
        let mut app = test_app("confirm-pane");
        // Leaves the messages 18 columns.
        app.settings.chat_list_width = 70;
        app.open_link_outside(Link {
            url: "https://evil.example/".into(),
            disguise: Some("a shop".into()),
        });
        let rows = screen_of(&mut app, 60).join("\n");
        assert!(rows.contains("It goes to:    evil.example"), "{rows}");
        assert!(rows.contains("y open · Esc"), "{rows}");
        assert!(!app.confirm.as_ref().unwrap().cut);
    }

    #[test]
    fn a_host_in_other_letters_says_so_without_hiding_itself() {
        let mut app = test_app("confirm-idn");
        app.open_link_outside(Link {
            url: "https://раураl.example/".into(),
            disguise: Some("a shop".into()),
        });
        for width in [60, 80] {
            let rows = screen_of(&mut app, width).join("\n");
            assert!(rows.contains("It goes to:    раураl.example"), "{rows}");
            assert!(rows.contains("(has non-Latin letters)"), "{rows}");
        }
    }

    #[test]
    fn a_web_app_anywhere_but_a_bots_own_chat_says_why_it_wont_open() {
        let mut app = test_app("web-app-group");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        app.chats.add_local(chat_id, "Hiking", None).peer = Some(Peer::Supergroup(9));
        press_a_button(&mut app, Press::WebApp("https://shop.example/".into()));
        assert!(app.confirm.is_none());
        let why = "Only Telegram's own apps can do this";
        assert_eq!(app.status.as_deref(), Some(why));
        let menu = app.button_menu.as_ref().expect("greyed out, so it stays");
        assert_eq!(menu.current().unwrap().describe(), why);
    }

    #[test]
    fn the_status_bar_says_what_y_does_as_the_popup_does() {
        let mut app = test_app("confirm-hints");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let topic = None;
        for (action, verb) in [
            (Confirmed::ReadChat { chat_id, topic }, "mark it read"),
            (Confirmed::ReadForum { chat_id }, "mark it read"),
            (Confirmed::NoProxy, "connect directly"),
            (Confirmed::Logout, "log out"),
        ] {
            app.confirm = Some(Confirm::new("Sure?", Vec::new(), action));
            let rows = screen(&mut app);
            let status = rows.last().unwrap();
            assert!(status.contains(&format!("y {verb} ·")), "{status}");
        }
    }

    #[test]
    fn another_bots_web_app_in_a_bots_chat_doesnt_sign_you_in_as_if_it_were_its_own() {
        let mut app = test_app("web-app-via");
        let (bot, other) = (7_700_004, 7_700_005);
        open_with_bot(&mut app, bot, "Shop Bot");
        let mut asks = |via: i64, outgoing: bool| {
            app.confirm = None;
            let open = app.open.as_mut().unwrap();
            let messages = open.messages.values_mut();
            messages.for_each(|m| (m.via_bot, m.outgoing) = (via, outgoing));
            press_a_button(&mut app, Press::WebApp("https://shop.example/".into()));
            app.confirm.is_some()
        };
        assert!(
            !asks(other, true),
            "signed as the chat's bot, for another's site"
        );
        assert!(!asks(0, true), "one you forwarded to it");
        assert!(asks(bot, true), "its own inline results");
        assert!(asks(0, false), "its own message");
    }

    #[test]
    fn a_bot_telegram_restricts_says_why_instead_of_opening_its_web_app() {
        let mut app = test_app("web-app-restricted");
        let bot = 7_700_003;
        open_with_bot(&mut app, bot, "Shop Bot");
        let restrict = |reason: &str| tdlib_rs::types::RestrictionInfo {
            restriction_reason: reason.into(),
            has_sensitive_content: true,
        };
        let shop = || Press::WebApp("https://shop.example/".into());

        let why = "This bot isn't available in your country.";
        app.chats.set_restriction(bot, Some(&restrict(why)));
        press_a_button(&mut app, shop());
        assert!(app.confirm.is_none());
        assert_eq!(app.status.as_deref(), Some(why));

        // Without a reason, only its media is covered.
        app.chats.set_restriction(bot, Some(&restrict("")));
        press_a_button(&mut app, shop());
        assert!(app.confirm.is_some());

        // Restricted while it asked.
        app.chats.set_restriction(bot, Some(&restrict(why)));
        app.confirm.as_mut().unwrap().shown = Instant::now() - CONFIRM_GRACE;
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert_eq!(app.opening_web_app, None);
        assert_eq!(app.status.as_deref(), Some(why));
    }

    #[test]
    fn a_web_app_opens_only_where_its_button_was_and_on_the_site_agreed_to() {
        let mut app = test_app("web-app-answer");
        let (here, other) = two_chats(&app);
        app.open_chat(here);
        app.focus = Focus::Messages;
        let good = "https://shop.example/app#tgWebAppData=x";
        let now = SystemTime::now();
        let answer = |app: &mut App, chat, since, launch, url: &str| {
            app.opening_web_app = Some(since);
            app.web_app_to_open((chat, None), "https://shop.example/app", since, launch, url)
        };

        // Somewhere else by the time Telegram answers: nothing opens, and
        // the status bar doesn't go on saying it will.
        assert_eq!(answer(&mut app, other, now, 5, good), None);
        assert_eq!((app.web_app, app.status.as_deref()), (None, None));
        assert_eq!(app.opening_web_app, None);

        let evil = "https://evil.example/#tgWebAppData=x";
        assert_eq!(answer(&mut app, here, now, 5, evil), None);
        assert_eq!(app.web_app, None);
        assert_eq!(
            app.status.as_deref(),
            Some("The web app's address isn't the one you agreed to, so it wasn't opened")
        );

        // Logging out or quitting by then: not even where its button was.
        app.status = None;
        let main = std::mem::replace(&mut app.screen, login_screen(LoginStep::LoggingOut));
        assert_eq!(answer(&mut app, here, now, 5, good), None);
        app.screen = main;
        app.quit_deadline = Some(Instant::now() + CLOSE_TIMEOUT);
        assert_eq!(answer(&mut app, here, now, 5, good), None);
        app.quit_deadline = None;
        assert_eq!((app.web_app, app.status.as_deref()), (None, None));

        // Writing by then, or long after: the browser doesn't come up.
        let ready = Some("The web app is ready: press its button again to open it");
        app.focus = Focus::Input;
        assert_eq!(answer(&mut app, here, now, 5, good), None);
        assert_eq!((app.web_app, app.status.as_deref()), (None, ready));
        app.focus = Focus::Messages;
        app.status = None;
        let late = now - Duration::from_secs(60);
        assert_eq!(answer(&mut app, here, late, 5, good), None);
        assert_eq!((app.web_app, app.status.as_deref()), (None, ready));

        for launch in [5, 6] {
            let opened = answer(&mut app, here, now, launch, good);
            assert_eq!(opened.as_deref(), Some(good));
            assert_eq!(app.opening_web_app, None, "it isn't still opening");
            assert_eq!(app.web_app, Some(launch), "the newest launch is kept");
        }

        app.status = Some("Download failed".into());
        assert!(answer(&mut app, here, now, 7, good).is_some());
        assert_eq!(app.status.as_deref(), Some("Download failed"));
    }

    #[test]
    fn what_just_happened_isnt_cut_off_by_the_key_hints() {
        let mut app = test_app("status-first");
        app.focus = Focus::Messages;
        app.status = Some("Download failed".into());
        let rows = screen_of(&mut app, 80);
        let status = rows.last().unwrap();
        assert!(status.contains("Download failed"), "{status}");
        assert!(status.contains("j/k"), "before the hints: {status}");
    }

    #[test]
    fn a_web_app_that_sent_its_message_isnt_kept_alive() {
        let mut app = test_app("web-app-sent");
        app.web_app = Some(5);
        let sent = |web_app_launch_id| {
            let sent = tdlib_rs::types::UpdateWebAppMessageSent { web_app_launch_id };
            TgEvent::Update(Box::new(Update::WebAppMessageSent(sent)))
        };
        app.on_tg(sent(4));
        assert_eq!(app.web_app, Some(5), "another one's");
        app.on_tg(sent(5));
        assert_eq!(app.web_app, None);
    }

    #[test]
    fn a_confirmation_over_only_the_messages_leaves_the_chat_lists_photos() {
        use ratatui_image::picker::ProtocolType;
        let mut app = test_app("confirm-photos");
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ProtocolType::Sixel);
        app.images = Images::new(picker, unbounded_channel().0);
        let photo = |id: &i64| app.chats.get(*id)?.photo.as_ref().map(|p| p.file_id);
        let file_id = app.chats.ids().iter().find_map(photo).unwrap();
        let key = images::Key {
            file_id,
            cols: 4,
            rows: 2,
            thumbnail: false,
            avatar: true,
            round: false,
        };
        let red = image::RgbaImage::from_pixel(40, 40, image::Rgba([255, 0, 0, 255]));
        app.images.insert_ready(key, red.into());
        let drawn = |app: &mut App| screen(app).iter().any(|row| row.contains('\x1b'));
        assert!(drawn(&mut app));

        app.confirm = Some(Confirm::new("Log out?", Vec::new(), Confirmed::Logout));
        assert!(drawn(&mut app), "it isn't over them");
        let lines = vec!["It ends the session.".into(); 30];
        app.confirm = Some(Confirm::new("Log out?", lines, Confirmed::Logout));
        assert!(!drawn(&mut app), "the pane is too small, so it may be");
    }

    #[test]
    fn esc_or_another_web_app_stops_one_still_opening() {
        let mut app = test_app("web-app-esc");
        open_with_bot(&mut app, 7_700_007, "Shop Bot");
        let url = "https://shop.example/app";
        let agree = |app: &mut App| {
            press_a_button(app, Press::WebApp(url.into()));
            app.confirm.as_mut().unwrap().shown = Instant::now() - CONFIRM_GRACE;
            press(app, KeyCode::Char('y'), KeyModifiers::NONE);
            app.opening_web_app.expect("on its way")
        };
        let opens = |app: &mut App, since| {
            let place = app.open.as_ref().unwrap().place();
            app.web_app_to_open(place, url, since, 5, url).is_some()
        };

        let first = agree(&mut app);
        let second = agree(&mut app);
        assert!(!opens(&mut app, first), "only the last one agreed to");
        press(&mut app, KeyCode::Char('j'), KeyModifiers::NONE);
        let says_so = |app: &mut App| {
            let rows = screen_of(app, 80);
            rows.last()
                .unwrap()
                .contains("Opening the web app… (Esc stops)")
        };
        assert!(says_so(&mut app), "still, after another key");
        assert!(opens(&mut app, second));
        assert!(!opens(&mut app, second), "once");
        assert!(!says_so(&mut app));

        let since = agree(&mut app);
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(!says_so(&mut app));
        assert!(!opens(&mut app, since), "changed your mind");

        let failed = |since| TgEvent::WebAppFailed {
            since,
            why: "BOT_INVALID".into(),
        };
        app.on_tg(failed(since));
        assert_eq!(app.status, None, "nor does it say why it failed");
        let since = agree(&mut app);
        app.on_tg(failed(since));
        assert_eq!(app.status.as_deref(), Some("BOT_INVALID"));

        // Esc did only that: not what it does otherwise, here leave the pane.
        agree(&mut app);
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(app.opening_web_app, None);
        assert_eq!(app.focus, Focus::Messages);
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(app.focus, Focus::Chats, "nothing left to stop");
        agree(&mut app);
        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(app.opening_web_app, None, "out of Insert mode too");
        assert_eq!(app.focus, Focus::Messages);

        // Past its time it won't open: nothing says it will, and Esc does
        // what it always does.
        let since = agree(&mut app);
        assert!(says_so(&mut app));
        app.opening_web_app = Some(since - WEB_APP_PATIENCE);
        assert!(!says_so(&mut app));
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(app.focus, Focus::Chats);
        assert_eq!(app.opening_web_app, None);
    }

    #[test]
    fn leaving_a_chat_stops_its_web_app_still_opening() {
        let mut app = test_app("web-app-left");
        let (here, other) = two_chats(&app);
        app.open_chat(here);
        app.opening_web_app = Some(SystemTime::now());
        app.open_chat(here);
        assert!(app.opening_web_app.is_some(), "the chat it's for");
        app.open_chat(other);
        assert_eq!(app.opening_web_app, None);
    }

    #[test]
    fn a_web_app_goes_only_to_the_site_of_its_button() {
        let asked = "https://shop.example/app";
        let given = "https://shop.example/app?x=1#tgWebAppData=user%3D1";
        assert_eq!(web_app_url(asked, given).as_deref(), Some(given));
        assert_eq!(
            web_app_url(asked, "https://SHOP.example:8443/app").as_deref(),
            Some("https://SHOP.example:8443/app"),
            "the same site, however written"
        );
        for elsewhere in [
            "http://shop.example/app",
            "https://evil.example/app",
            "https://shop.example@evil.example/app",
            "https://shop.example.evil.example/",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "",
        ] {
            assert_eq!(web_app_url(asked, elsewhere), None, "{elsewhere}");
        }
    }

    #[test]
    fn a_games_play_button_asks_the_bot_for_it_by_name() {
        let mut app = test_app("game");
        let id = press_a_button(&mut app, Press::Game);
        assert_eq!(
            app.status.as_deref(),
            Some("That message isn't loaded any more"),
            "a Play button with no game has nothing to ask for"
        );

        app.open.as_mut().unwrap().set_content(id, &game());
        app.status = None;
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        app.button_menu.as_mut().unwrap().shown = Instant::now() - CONFIRM_GRACE;
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(app.status, None);
        assert!(app.button_menu.is_none());
        assert_eq!(app.toast.as_ref().unwrap().title, "Pressed");
    }

    #[test]
    fn logout_asks_first_now_that_tab_can_put_it_in() {
        let mut app = test_app("logout");
        let none = KeyModifiers::NONE;
        press(&mut app, KeyCode::Char(':'), none);
        press(&mut app, KeyCode::Char('l'), none);
        press(&mut app, KeyCode::Char('o'), none);
        press(&mut app, KeyCode::Tab, none);
        assert_eq!(app.prompt.as_ref().unwrap().query(), "logout");
        press(&mut app, KeyCode::Enter, none);
        let confirm = app.confirm.as_ref().expect("asks");
        assert!(matches!(confirm.action, Confirmed::Logout));
        assert!(matches!(app.screen, Screen::Main), "still logged in");
        press(&mut app, KeyCode::Char('n'), none);
        assert!(app.confirm.is_none() && matches!(app.screen, Screen::Main));
    }

    #[test]
    fn nothing_is_marked_read_while_a_jump_to_an_older_message_loads() {
        let mut app = test_app("jump-read");
        app.focus = Focus::Messages;
        let chat = app.open.as_ref().unwrap().chat_id;
        assert!(app.watching(chat));
        // What arrives meanwhile would be inserted at the bottom, unseen.
        app.open.as_mut().unwrap().loading = Some(Page::Around(3));
        assert!(!app.watching(chat));
    }

    #[test]
    fn what_was_asked_in_the_comments_acts_only_on_them_once_they_close() {
        let mut app = test_app("comments-confirm-closes");
        let ids: Vec<i64> = app
            .open
            .as_ref()
            .unwrap()
            .messages
            .keys()
            .copied()
            .collect();
        let post = ids[ids.len() - 1];
        let (channel, _) = open_comments_of(&mut app, post, vec![tdlib_text(-500, 1, "a comment")]);
        let edit = Confirmed::Edit {
            chat_id: -500,
            id: 1,
            text: "underlined".into(),
        };
        let mut confirm = Confirm::new("Edit and lose some formatting?", Vec::new(), edit);
        confirm.shown = Instant::now().checked_sub(CONFIRM_GRACE).unwrap();
        app.confirm = Some(confirm);
        app.on_tg(deleted(channel, vec![post]));
        assert!(app.comments.is_none());
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        let open = app.open.as_ref().unwrap();
        assert!(open.editing.is_none(), "not the chat's message 1");
        // The files of an `a` would go into the chat: it goes.
        let post = ids[ids.len() - 2];
        open_comments_of(&mut app, post, vec![tdlib_text(-500, 1, "a comment")]);
        press(&mut app, KeyCode::Char('a'), KeyModifiers::NONE);
        assert!(app.prompt.is_some());
        app.on_tg(deleted(channel, vec![post]));
        assert!(app.prompt.is_none());
        // A command is the app's: it stays.
        let post = ids[ids.len() - 3];
        open_comments_of(&mut app, post, vec![tdlib_text(-500, 1, "a comment")]);
        press(&mut app, KeyCode::Char(':'), KeyModifiers::NONE);
        app.on_tg(deleted(channel, vec![post]));
        assert!(app.comments.is_none());
        assert!(
            app.prompt
                .as_ref()
                .is_some_and(|p| p.kind == PromptKind::Command)
        );
    }

    #[test]
    fn y_on_a_comment_that_cant_be_copied_says_y_copies_its_link() {
        let mut app = test_app("comments-no-copy");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "a comment")]);
        app.chats.add_local(-500, "Discussion", None).peer = Some(Peer::Supergroup(5));
        let msg = app
            .comments
            .as_mut()
            .unwrap()
            .open
            .messages
            .get_mut(&1)
            .unwrap();
        msg.saveable = false;
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        let said = app.status.take().unwrap_or_default();
        assert!(said.contains("Y copies a link to it"), "{said}");
    }

    #[test]
    fn the_comments_popup_hints_enter_on_a_comment_that_wasnt_sent() {
        let mut app = test_app("comments-popup-retry");
        app.settings.comments_in_popup = true;
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "a comment")]);
        let msg = app
            .comments
            .as_mut()
            .unwrap()
            .open
            .messages
            .get_mut(&1)
            .unwrap();
        msg.state = SendState::Failed { can_retry: true };
        let status = |app: &mut App| screen_rows(app, 100).pop().unwrap();
        let first = status(&mut app);
        assert!(app.comments_popup());
        assert!(status(&mut app).contains("Enter send again"), "{first}");
    }

    #[test]
    fn a_comments_voice_message_stops_as_they_close_and_the_chats_plays_on() {
        let mut app = test_app("comments-voice");
        let (channel, _) = open_comments_of_first(&mut app, Vec::new());
        app.player.play(channel, 1, 30, false);
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.comments.is_none());
        assert!(app.player.is_on(channel, 1), "the chat's");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "a comment")]);
        app.player.play(-500, 1, 30, false);
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.comments.is_none());
        assert!(
            !app.player.is_on(-500, 1),
            "theirs, with no bubble left to pause it"
        );
    }

    #[test]
    fn ctrl_o_and_ctrl_i_jump_from_the_chat_not_from_its_comments() {
        let mut app = test_app("comments-jumps");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "a comment")]);
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let other = *app.chats.ids().iter().find(|&&id| id != chat_id).unwrap();
        let elsewhere = Jump {
            chat_id: other,
            topic: None,
            message_id: None,
        };
        app.jumps.leave(elsewhere);
        for key in ['o', 'i'] {
            press(&mut app, KeyCode::Char(key), KeyModifiers::CONTROL);
            assert_eq!(app.focus, Focus::Comments, "Ctrl-{key}");
            assert_eq!(app.open.as_ref().unwrap().chat_id, chat_id);
        }
        press(&mut app, KeyCode::Char('h'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('o'), KeyModifiers::CONTROL);
        assert_eq!(app.open.as_ref().unwrap().chat_id, other, "from the chat");
    }

    #[test]
    fn no_sticker_goes_out_from_the_comments_box_once_their_post_went() {
        let mut app = test_app("comments-gone-sticker");
        let (channel, post) =
            open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "a comment")]);
        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
        let panel = || {
            let mut panel = StickerPanel::new(-500);
            let cat = stickers::Sticker {
                file_id: 1,
                width: 512,
                height: 512,
                emoji: "🐱".into(),
                preview: None,
            };
            panel.set_stickers(Source::Recent, vec![cat]);
            Some(panel)
        };
        app.stickers = panel();
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.stickers.is_none(), "sent");
        app.on_tg(deleted(channel, vec![post]));
        assert!(app.comments.as_ref().is_some_and(|c| c.gone));
        app.stickers = panel();
        app.status = None;
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.stickers.is_some(), "not sent");
        assert_eq!(
            app.status.as_deref(),
            Some("Its post was deleted: Esc closes the comments")
        );
    }

    #[test]
    fn gd_on_a_comment_that_only_answers_their_post_says_so() {
        let mut app = test_app("comments-gd");
        let comments = vec![
            comment_to(1, 9, "on the post"),
            comment_to(2, 1, "on the first"),
        ];
        open_comments_of_first(&mut app, comments);
        let gd = |app: &mut App| {
            app.status = None;
            press(app, KeyCode::Char('g'), KeyModifiers::NONE);
            press(app, KeyCode::Char('d'), KeyModifiers::NONE);
        };
        gd(&mut app);
        assert_eq!(
            app.comments.as_ref().unwrap().open.selected,
            Some(1),
            "{:?}",
            app.status
        );
        gd(&mut app);
        assert_eq!(app.status.as_deref(), Some("Not a reply"));
        assert_eq!(app.comments.as_ref().unwrap().open.selected, Some(1));
    }

    #[test]
    fn a_file_sent_in_the_comments_says_how_far_its_upload_is() {
        use tdlib_rs::types;
        let mut app = test_app("comments-upload");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "a comment")]);
        app.on_update(Update::File(types::UpdateFile {
            file: types::File {
                id: 77,
                size: 100,
                remote: types::RemoteFile {
                    is_uploading_active: true,
                    uploaded_size: 45,
                    ..Default::default()
                },
                ..Default::default()
            },
        }));
        let comments = &app.comments.as_ref().unwrap().open;
        assert_eq!(comments.uploads.get(&77), Some(&45));
    }

    #[test]
    fn a_comments_popups_follow_it_not_the_channels_message_of_its_id() {
        use crate::buttons::Keyboard;
        use tdlib_rs::types;
        let mut app = test_app("comments-popups-follow");
        let ids: Vec<i64> = app
            .open
            .as_ref()
            .unwrap()
            .messages
            .keys()
            .copied()
            .collect();
        let post = ids[ids.len() - 1];
        let (channel, _) = open_comments_of(&mut app, post, vec![tdlib_text(-500, 1, "a comment")]);
        let keyboard = Keyboard {
            rows: Vec::new(),
            reply: false,
        };
        app.button_menu = Some(ButtonMenu::new(
            -500,
            1,
            "a comment".into(),
            &keyboard,
            None,
            &[],
        ));
        let edited = |chat_id| {
            Update::MessageEdited(types::UpdateMessageEdited {
                chat_id,
                message_id: 1,
                edit_date: 1,
                reply_markup: None,
            })
        };
        app.on_update(edited(channel));
        assert!(app.button_menu.is_some(), "the channel's message 1");
        app.on_update(edited(-500));
        assert!(app.button_menu.is_none(), "its buttons may be others now");
        press(&mut app, KeyCode::Char('d'), KeyModifiers::NONE);
        let about = |app: &App| app.delete_menu.as_ref().map(|m| (m.chat_id, m.message_id));
        assert_eq!(about(&app), Some((-500, 1)));
        app.on_tg(deleted(channel, vec![1]));
        assert_eq!(about(&app), Some((-500, 1)), "the channel's message 1");
        app.on_tg(deleted(-500, vec![1]));
        assert_eq!(about(&app), None, "the comment");
    }

    #[test]
    fn a_bots_answer_to_a_button_in_the_comments_alerts_in_them() {
        let mut app = test_app("comments-bot-answer");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "a bot's comment")]);
        let answer = |thread| TgEvent::BotAnswer {
            chat_id: -500,
            topic: Some(Topic::Thread(thread)),
            label: "Buy".into(),
            text: "Sold out".into(),
            alert: true,
            url: String::new(),
        };
        app.on_tg(answer(8));
        assert!(app.notice.is_none(), "another post's comments");
        assert!(app.toast.is_some(), "said all the same");
        app.on_tg(answer(9));
        assert!(app.notice.is_some(), "theirs");
    }

    #[test]
    fn a_bots_answer_is_a_note_or_an_alert_and_its_link_asks_first() {
        let mut app = test_app("bot-answer");
        app.focus = Focus::Messages;
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let answer = |text: &str, alert, url: &str| TgEvent::BotAnswer {
            chat_id,
            topic: None,
            label: "Buy".into(),
            text: text.into(),
            alert,
            url: url.into(),
        };

        app.on_tg(answer("Added\nto cart", false, ""));
        let toast = app.toast.as_ref().expect("a note in the corner");
        assert_eq!(
            (toast.title.as_str(), toast.detail.as_str()),
            ("Buy", "Added to cart")
        );

        app.on_tg(answer("Sold \u{202e}out", true, ""));
        assert_eq!(app.notice.as_ref().unwrap().text, "Sold out");
        assert!(screen(&mut app).join("\n").contains("Sold out"));
        press(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
        assert!(app.notice.is_some(), "only Enter or Esc closes it");
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.notice.is_none() && app.confirm.is_none());

        // An alert and a link: the link asks once the alert is read.
        app.on_tg(answer("You won", true, "https://prize.example/"));
        assert!(app.notice.is_some() && app.confirm.is_none());
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.notice.is_none());
        let confirm = app.confirm.take().expect("asks about the alert's link");
        assert!(matches!(confirm.action, Confirmed::OpenLink(u) if u == "https://prize.example/"));

        app.on_tg(answer("", false, "https://game.example/play"));
        let confirm = app.confirm.take().expect("asks before opening");
        assert!(
            matches!(confirm.action, Confirmed::OpenLink(u) if u == "https://game.example/play")
        );

        // Writing: nothing pops up over it.
        app.focus = Focus::Input;
        app.on_tg(answer("Sold out", true, "https://game.example/play"));
        assert!(app.notice.is_none() && app.confirm.is_none());
        assert_eq!(app.toast.as_ref().unwrap().detail, "Sold out");
        assert_eq!(
            app.status.as_deref(),
            Some("The bot sent a link: press its button again to open it")
        );
        app.on_tg(answer("", false, "file:///etc/passwd"));
        assert_eq!(
            app.status.as_deref(),
            Some("The bot's link isn't a web address"),
            "pressing it again wouldn't open it"
        );
    }

    #[test]
    fn f_opens_a_list_of_your_chats_to_forward_to_saved_messages_first() {
        let mut app = test_app("forward");
        app.focus = Focus::Messages;
        let none = KeyModifiers::NONE;
        press(&mut app, KeyCode::Char('f'), none);
        let picker = app.picker.as_ref().expect("the picker is open");
        let Purpose::Forward {
            from, message_ids, ..
        } = &picker.purpose
        else {
            panic!("forwarding");
        };
        let open = app.open.as_ref().unwrap();
        assert_eq!(*from, open.chat_id);
        assert_eq!(message_ids, &[open.cursor_id().unwrap()]);
        assert!(
            matches!(picker.choices(&app.chats)[0], Choice::Chat(id) if app.chats.is_saved(id)),
            "Saved Messages first"
        );
        let rows = screen(&mut app);
        assert!(rows.iter().any(|r| r.contains("Forward to")), "{rows:#?}");
        assert!(rows.iter().any(|r| r.contains("Saved Messages")));

        // Letters type the search, even j and k.
        for c in "tokyo".chars() {
            press(&mut app, KeyCode::Char(c), none);
        }
        let picker = app.picker.as_ref().unwrap();
        assert_eq!(picker.query, "tokyo");
        let titles: Vec<&str> = picker
            .choices(&app.chats)
            .iter()
            .map(|c| match c {
                Choice::Chat(id) => app.chats.title(*id).unwrap(),
                _ => "",
            })
            .collect();
        assert_eq!(titles, ["Tokyo Trip"]);
        press(&mut app, KeyCode::Esc, none);
        assert!(app.picker.is_none());
    }

    #[test]
    fn s_finds_a_chat_by_username_or_link_and_pastes_go_into_its_search() {
        let mut app = test_app("find");
        let none = KeyModifiers::NONE;
        press(&mut app, KeyCode::Char('s'), none);
        assert!(app.picker.as_ref().is_some_and(|p| !p.forwarding()));
        for c in "@durov".chars() {
            press(&mut app, KeyCode::Char(c), none);
        }
        let rows = screen(&mut app);
        assert!(rows.iter().any(|r| r.contains("Open @durov")), "{rows:#?}");

        press(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        app.on_terminal_event(Event::Paste("t.me/+AbCdEf\n".into()));
        let picker = app.picker.as_ref().unwrap();
        assert_eq!(picker.query, "t.me/+AbCdEf", "not attached as a file");
        assert_eq!(
            picker.choices(&app.chats)[0],
            Choice::Link("https://t.me/+AbCdEf".into())
        );
        assert!(picker.search_at().is_none(), "links aren't searched for");
        press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(app.picker.is_none(), "Ctrl-c closes it");
        assert!(app.quit_deadline.is_none(), "without quitting");
    }

    #[test]
    fn ctrl_u_deletes_back_to_the_start_of_the_line_and_then_the_line_break() {
        let mut app = test_app("ctrl-u");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        app.focus = Focus::Input;
        // Typing was already told, so this test sends nothing to TDLib.
        app.typing = Some(((chat_id, None), Instant::now()));
        app.open.as_mut().unwrap().composer.insert_str("first line");
        app.open.as_mut().unwrap().composer.insert_newline();
        app.open
            .as_mut()
            .unwrap()
            .composer
            .insert_str("second line");
        app.open
            .as_mut()
            .unwrap()
            .composer
            .move_cursor(ratatui_textarea::CursorMove::WordBack);
        press(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(
            app.open.as_mut().unwrap().composer.lines(),
            ["first line", "line"]
        );

        press(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(
            app.open.as_mut().unwrap().composer.lines(),
            ["first lineline"]
        );
        assert!(app.focus == Focus::Input);
    }

    #[test]
    fn long_lines_in_the_composer_wrap_and_it_grows_with_them_unless_turned_off() {
        let mut app = test_app("wrap");
        app.focus = Focus::Input;
        app.open
            .as_mut()
            .unwrap()
            .composer
            .insert_str("zebra crossing ".repeat(12).trim_end());
        let count = |screen: &[String]| -> usize {
            screen.iter().map(|r| r.matches("zebra").count()).sum()
        };
        let rows = |screen: &[String]| screen.iter().filter(|r| r.contains("zebra")).count();

        assert!(app.settings.wrap_composer, "on unless turned off");
        let wrapped = screen(&mut app);
        assert_eq!(count(&wrapped), 12, "all of it shows: {wrapped:#?}");
        assert!(rows(&wrapped) >= 3, "{wrapped:#?}");
        let last = wrapped.iter().rposition(|r| r.contains("zebra")).unwrap();
        assert!(
            wrapped[last + 1].contains(['╰', '└']),
            "no blank row under the text: {wrapped:#?}"
        );

        // Turned off, the line keeps to one row, scrolled to the cursor.
        app.focus = Focus::Messages;
        press(&mut app, KeyCode::Char('?'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        app.settings_menu.as_mut().unwrap().selected = SettingsMenu::WRAP_COMPOSER;
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(!app.settings.wrap_composer);
        assert!(
            !Settings::load(&app.settings_path).unwrap().wrap_composer,
            "saved"
        );
        app.settings_menu = None;
        app.focus = Focus::Input;
        let one_row = screen(&mut app);
        assert_eq!(rows(&one_row), 1, "{one_row:#?}");
        assert!(count(&one_row) < 12, "{one_row:#?}");
    }

    #[test]
    fn a_chat_found_while_you_write_does_not_open_over_what_you_type() {
        let mut app = test_app("late-find");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        app.focus = Focus::Input;
        app.open
            .as_mut()
            .unwrap()
            .composer
            .insert_str("see you at 5");
        app.finding = Some(Finding::new("@bob"));
        app.on_tg(TgEvent::ChatFound {
            request: "@bob".into(),
            found: Ok(Spot::chat(999)),
        });
        assert_eq!(app.open.as_ref().unwrap().chat_id, chat_id);
        assert!(app.focus == Focus::Input);
        assert_eq!(
            app.open.as_mut().unwrap().composer.lines(),
            ["see you at 5"]
        );
        assert!(app.finding.is_none());
        assert_eq!(
            app.status.as_deref(),
            Some("Found @bob: press s to open it")
        );

        // Nor does an invite ask to join over the composer.
        app.finding = Some(Finding::new("https://t.me/+x"));
        let invite = Invite {
            title: "Group".into(),
            members: 3,
            channel: false,
            badge: None,
            by_request: false,
        };
        app.on_tg(TgEvent::Invite {
            request: "https://t.me/+x".into(),
            link: "https://t.me/+x".into(),
            invite,
        });
        assert!(app.confirm.is_none());
    }

    #[test]
    fn writing_a_popup_or_esc_stops_a_lookup() {
        let mut app = test_app("stop-find");
        app.focus = Focus::Messages;
        app.finding = Some(Finding::new("@bob"));
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.finding.is_none());
        assert!(app.focus == Focus::Messages, "only the lookup stopped");

        // A `g` before it is nothing, as any key it doesn't go with, but
        // Esc still stops what's on its way.
        app.finding = Some(Finding::new("@bob"));
        press(&mut app, KeyCode::Char('g'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.finding.is_none(), "g then Esc");
        assert!(app.focus == Focus::Messages);

        app.finding = Some(Finding::new("@bob"));
        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
        assert!(app.finding.is_none(), "writing in this chat instead");
    }

    #[test]
    fn e_edits_your_message_as_markdown_and_an_untouched_edit_sends_nothing() {
        let mut app = test_app("edit-markdown");
        app.focus = Focus::Messages;
        let open = app.open.as_ref().unwrap();
        let (chat_id, id) = (open.chat_id, open.edit_target().unwrap());
        let text = EditText {
            markdown: "On my **way**!".into(),
            loses: false,
        };
        app.on_editable(chat_id, id, Some(true), Some(text));
        assert!(app.focus == Focus::Input);
        assert_eq!(
            app.open.as_mut().unwrap().composer.lines(),
            ["On my **way**!"]
        );
        // Unchanged, so Enter only ends the edit: no request.
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.open.as_ref().unwrap().editing.is_none());

        // Formatting Markdown can't write asks first.
        app.focus = Focus::Messages;
        let text = EditText {
            markdown: "On my way!".into(),
            loses: true,
        };
        app.on_editable(chat_id, id, Some(true), Some(text));
        let confirm = app.confirm.as_ref().expect("asks");
        assert!(matches!(&confirm.action, Confirmed::Edit { text, .. } if text == "On my way!"));
    }

    #[test]
    fn at_and_colon_suggest_people_and_emoji_and_tab_puts_one_in() {
        let mut app = test_app("complete");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        app.focus = Focus::Input;
        // Typing was already told, so this test sends nothing to TDLib.
        app.typing = Some(((chat_id, None), Instant::now()));

        app.open.as_mut().unwrap().composer.insert_str("hi @ma");
        app.update_completion();
        let completion = app.completion.as_ref().expect("suggestions");
        let labels: Vec<&str> = completion.items.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["Maya Chen"], "senders of the loaded messages");
        assert!(
            completion.search_at().is_some(),
            "members are searched once typing pauses"
        );
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(
            app.open.as_mut().unwrap().composer.lines(),
            ["hi [Maya Chen](tg://user?id=2) "]
        );
        assert!(
            app.stickers.is_none(),
            "Tab took the suggestion, not the stickers"
        );

        app.open.as_mut().unwrap().composer.insert_str(":tada");
        app.update_completion();
        assert_eq!(app.completion.as_ref().unwrap().items[0].label, "🎉");
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(
            app.open.as_mut().unwrap().composer.lines(),
            ["hi [Maya Chen](tg://user?id=2) 🎉"]
        );
        assert!(app.completion.is_none());

        app.open.as_mut().unwrap().composer.insert_str(" @sam");
        app.update_completion();
        assert!(
            app.completion.as_ref().is_none_or(|c| c.items.is_empty()),
            "not yourself"
        );
    }

    #[test]
    fn slash_starting_a_message_suggests_the_bots_commands() {
        let mut app = test_app("commands");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        app.focus = Focus::Input;
        app.typing = Some(((chat_id, None), Instant::now()));
        let command = |name: &str| complete::Command {
            bot: 9,
            name: name.into(),
            description: format!("{name} the bot"),
        };
        app.open.as_mut().unwrap().commands =
            Commands::Known(vec![command("start"), command("help")]);

        app.open.as_mut().unwrap().composer.insert_str("/he");
        app.update_completion();
        let completion = app.completion.as_ref().expect("suggestions");
        assert_eq!(completion.items[0].label, "/help");
        assert_eq!(completion.items[0].detail, "help the bot");
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(app.open.as_mut().unwrap().composer.lines(), ["/help "]);

        app.open.as_mut().unwrap().composer.insert_str("see /st");
        app.update_completion();
        assert!(app.completion.is_none(), "only at the start of a message");
    }

    #[test]
    fn proxy_asks_then_sets_the_proxy_now_and_for_next_time_and_says_what_is_wrong() {
        let dir = std::env::temp_dir().join(format!("tuigram-proxy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let images = Images::new(Picker::halfblocks(), unbounded_channel().0);
        let tg = Tg::detached(unbounded_channel().0);
        let mut app = crate::demo::demo_app(tg, images, &dir, false);
        let none = KeyModifiers::NONE;
        let saved = || Settings::load(&settings::path(&dir)).unwrap().proxy;
        let type_in = |app: &mut App, text: &str| {
            app.prompt.as_mut().unwrap().input = prompt_input("");
            for c in text.chars() {
                press(app, KeyCode::Char(c), none);
            }
            press(app, KeyCode::Enter, none);
        };
        // `y` right away does nothing; `y` once it has been up a moment says yes.
        let answer = |app: &mut App| {
            press(app, KeyCode::Char('y'), none);
            let confirm = app.confirm.as_mut().expect("still asking");
            confirm.shown = Instant::now().checked_sub(CONFIRM_GRACE).unwrap();
            press(app, KeyCode::Char('y'), none);
            assert!(app.confirm.is_none());
        };
        // TDLib answers the last change asked.
        let answers = |app: &mut App, result: Result<(), String>| {
            let number = *app.proxy_changes.keys().next_back().expect("one asked");
            app.on_tg(TgEvent::ProxyApplied { number, result });
        };

        command(&mut app, "proxy");
        assert!(
            app.prompt
                .as_ref()
                .is_some_and(|p| p.kind == PromptKind::Proxy)
        );
        type_in(&mut app, "socks5://10.0.0.1:1080");
        let confirm = app.confirm.as_ref().expect("asks first");
        assert_eq!(confirm.lines[0], "Proxy:         SOCKS5");
        assert_eq!(confirm.site.as_ref().unwrap().host, "10.0.0.1:1080");
        assert!(!confirm.lines.iter().any(|l| l.contains("proxy sponsor")));
        assert_eq!(saved(), None, "not before `y`");
        answer(&mut app);
        assert_eq!(saved(), None, "not before TDLib takes it");
        assert!(app.toast.is_none());
        let status = app.status.as_deref().unwrap();
        assert_eq!(status, "Switching to SOCKS5 proxy 10.0.0.1:1080…");
        answers(&mut app, Ok(()));
        assert_eq!(saved().as_deref(), Some("socks5://10.0.0.1:1080"));
        assert!(app.status.is_none());
        let toast = app.toast.as_ref().unwrap();
        assert_eq!(
            (toast.title.as_str(), toast.detail.as_str()),
            ("Connecting through", "SOCKS5 proxy 10.0.0.1:1080")
        );

        // It's there to change, and a link that can't be used changes nothing.
        command(&mut app, "proxy");
        let prompt = app.prompt.as_ref().unwrap();
        assert_eq!(prompt.query(), "socks5://10.0.0.1:1080");
        type_in(&mut app, "socks5://10.0.0.1");
        assert!(app.confirm.is_none());
        assert!(app.status.as_deref().unwrap().contains("no port"));
        assert_eq!(saved().as_deref(), Some("socks5://10.0.0.1:1080"));

        // Empty: asks, naming the proxy it stops using, then directly.
        command(&mut app, "proxy");
        type_in(&mut app, "");
        let confirm = app.confirm.as_ref().expect("asks first");
        assert_eq!(confirm.title, "Connect directly?");
        assert!(confirm.lines[0].contains("SOCKS5 proxy 10.0.0.1:1080"));
        assert_eq!(saved().as_deref(), Some("socks5://10.0.0.1:1080"));
        answer(&mut app);
        answers(&mut app, Ok(()));
        assert_eq!(saved(), None);
        assert_eq!(app.toast.as_ref().unwrap().title, "No proxy");

        // Empty again: there's nothing to stop using.
        command(&mut app, "proxy");
        type_in(&mut app, "");
        assert!(app.confirm.is_none());
        assert!(app.status.as_deref().unwrap().contains("directly"));
    }

    #[test]
    fn a_proxy_is_saved_only_once_tdlib_takes_it_and_one_it_refuses_changes_nothing() {
        let mut app = test_app("proxy-answers");
        app.settings.proxy = None;
        let link = |port| format!("socks5://10.0.0.1:{port}");
        let answer = |app: &mut App, number, result| {
            app.on_tg(TgEvent::ProxyApplied { number, result });
        };

        // Refused: nothing is saved, and it says why.
        app.set_proxy(&link(1080));
        let refused = *app.proxy_changes.keys().next_back().unwrap();
        answer(&mut app, refused, Err("Wrong port".into()));
        assert_eq!(app.settings.proxy, None);
        assert!(app.toast.is_none());
        let status = app.status.clone().unwrap();
        assert_eq!(status, "The proxy wasn't changed: Wrong port");

        // Two quick changes: TDLib may take the first before the second, and
        // what it took is saved meanwhile.
        app.set_proxy(&link(1081));
        let first = *app.proxy_changes.keys().next_back().unwrap();
        app.set_proxy(&link(1082));
        let second = *app.proxy_changes.keys().next_back().unwrap();
        answer(&mut app, first, Ok(()));
        assert_eq!(app.settings.proxy, Some(link(1081)));
        answer(&mut app, second, Err("refused".into()));
        assert_eq!(app.settings.proxy, Some(link(1081)), "what TDLib uses");
        // Or skip the first for the second, which then answers alone.
        app.set_proxy(&link(1083));
        app.set_proxy(&link(1084));
        let last = *app.proxy_changes.keys().next_back().unwrap();
        answer(&mut app, last, Ok(()));
        assert_eq!(app.settings.proxy, Some(link(1084)));
        assert!(
            app.proxy_changes.is_empty(),
            "the skipped one isn't waited for"
        );

        // Refused at startup, on the login screen: nobody logs in without it.
        app.settings.proxy = Some(link(1084));
        let keys = ApiKeys {
            id: 1,
            hash: "0123456789abcdef0123456789abcdef".into(),
        };
        app.screen = login_screen(LoginStep::Connecting);
        app.start_tdlib(keys.clone());
        let start = *app.proxy_changes.keys().next_back().unwrap();
        answer(&mut app, start, Err("Unsupported proxy secret".into()));
        let Screen::Login(login) = &app.screen else {
            panic!("still logging in");
        };
        assert!(
            matches!(&login.step, LoginStep::BadProxy { why, .. } if why == "Unsupported proxy secret")
        );
        assert_eq!(
            app.settings.proxy,
            Some(link(1084)),
            "startup saves nothing"
        );

        // Logged in already: the main screen goes too, as TDLib's network
        // stays off.
        app.screen = Screen::Main;
        app.start_tdlib(keys);
        let start = *app.proxy_changes.keys().next_back().unwrap();
        answer(&mut app, start, Err("Unsupported proxy secret".into()));
        app.on_auth_state(AuthorizationState::Ready);
        let Screen::Login(login) = &app.screen else {
            panic!("the main screen is gone");
        };
        assert!(matches!(login.step, LoginStep::BadProxy { .. }));
        let rows = screen(&mut app).concat();
        assert!(
            rows.contains("Can't use the proxy in settings.toml"),
            "{rows}"
        );
    }

    #[test]
    fn proxy_hides_the_saved_password_and_keeps_it_only_for_the_same_server() {
        let mut app = test_app("proxy-masked");
        let saved = "socks5://me:hunter2@10.0.0.1:1080";
        app.settings.proxy = Some(saved.into());
        let type_in = |app: &mut App, text: &str| {
            app.prompt.as_mut().unwrap().input = prompt_input(text);
            press(app, KeyCode::Enter, KeyModifiers::NONE);
        };

        command(&mut app, "proxy");
        let shown = app.prompt.as_ref().unwrap().query();
        assert_eq!(shown, "socks5://me:•••@10.0.0.1:1080");
        assert!(!screen(&mut app).concat().contains("hunter2"));
        // Unchanged, it's the saved one.
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let confirm = app.confirm.take().expect("asks first");
        assert!(matches!(&confirm.action, Confirmed::UseProxy(link) if link == saved));

        // Another server with the hidden password: refused.
        command(&mut app, "proxy");
        type_in(&mut app, "socks5://me:•••@203.0.113.9:1080");
        assert!(app.confirm.is_none());
        assert!(app.status.as_deref().unwrap().contains("write it out"));
    }

    #[test]
    fn a_proxy_set_that_cant_be_used_keeps_tdlib_from_starting_and_says_why() {
        let bad_proxy = |app: &App| match &app.screen {
            Screen::Login(login) => match &login.step {
                LoginStep::BadProxy { from, why } => Some((*from, why.clone())),
                _ => None,
            },
            Screen::Main => None,
        };
        let keys = ApiKeys {
            id: 1,
            hash: "0123456789abcdef0123456789abcdef".into(),
        };

        // Started with a saved key.
        let mut app = test_app("proxy-unusable");
        app.settings.api_keys = Some(keys.clone());
        app.settings.proxy = Some("socks5://10.0.0.1".into());
        app.screen = login_screen(LoginStep::Connecting);
        app.on_auth_state(AuthorizationState::WaitTdlibParameters);
        let (from, why) = bad_proxy(&app).expect("TDLib isn't started");
        assert_eq!(from, "the proxy in settings.toml");
        assert!(why.contains("no port"), "{why}");
        let said = |app: &mut App| {
            let rows = screen(app);
            let words: Vec<&str> = rows
                .iter()
                .flat_map(|r| r.split_whitespace())
                .filter(|w| w != &"│")
                .collect();
            words.join(" ")
        };
        let rows = said(&mut app);
        assert!(
            rows.contains("Can't use the proxy in settings.toml"),
            "{rows}"
        );
        assert!(rows.contains("The link has no port"), "{rows}");
        assert!(rows.contains("start tuigram again"), "{rows}");
        // Nothing takes the screen from it, and Ctrl-c still quits.
        app.on_auth_state(AuthorizationState::WaitPhoneNumber);
        assert!(bad_proxy(&app).is_some());
        assert!(said(&mut app).contains("The link has no port"));
        press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(app.quit_deadline.is_some());

        // Started with a key typed in.
        let mut app = test_app("proxy-unusable-typed-key");
        app.settings.api_keys = None;
        app.settings.proxy = Some("ftp://10.0.0.1:21".into());
        app.screen = login_screen(LoginStep::ApiHash { id: 1 });
        for c in keys.hash.chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
        }
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let (_, why) = bad_proxy(&app).expect("TDLib isn't started");
        assert!(why.starts_with("Not a proxy link"), "{why}");

        // One that can be used starts it.
        let mut app = test_app("proxy-usable");
        app.settings.api_keys = Some(keys);
        app.settings.proxy = Some("socks5://10.0.0.1:1080".into());
        app.screen = login_screen(LoginStep::Connecting);
        app.on_auth_state(AuthorizationState::WaitTdlibParameters);
        assert!(bad_proxy(&app).is_none());
    }

    #[test]
    fn a_paste_arriving_as_keys_cannot_set_a_proxy_without_a_y() {
        let mut app = test_app("paste-proxy");
        app.focus = Focus::Messages;
        assert!(app.settings.proxy.is_none());
        let key = |app: &mut App, code: KeyCode| {
            let modifiers = match code {
                KeyCode::Char(c) if !c.is_alphanumeric() => KeyModifiers::SHIFT,
                _ => KeyModifiers::NONE,
            };
            app.on_terminal_event(Event::Key(KeyEvent::new(code, modifiers)));
        };
        // What Windows hands over for a paste of ":proxy⏎socks5://…⏎y".
        let pasted = ":proxy\nsocks5://192.0.2.1:1080\ny";
        for c in pasted.chars() {
            key(
                &mut app,
                if c == '\n' {
                    KeyCode::Enter
                } else {
                    KeyCode::Char(c)
                },
            );
        }
        let confirm = app.confirm.as_ref().expect("asks first");
        assert_eq!(confirm.site.as_ref().unwrap().host, "192.0.2.1:1080");
        assert!(app.settings.proxy.is_none(), "the pasted `y` came too soon");
        assert!(app.toast.is_none());

        // A real paste never gets that far.
        let mut app = test_app("paste-proxy-bracketed");
        app.focus = Focus::Messages;
        app.on_terminal_event(Event::Paste(":proxy\r\nsocks5://192.0.2.1:1080\r\n".into()));
        assert!(app.settings.proxy.is_none());
        assert!(app.prompt.is_none() && app.confirm.is_none());
    }

    #[test]
    fn a_proxy_link_names_the_end_of_a_long_server_and_says_what_it_sees() {
        let mut app = test_app("proxy-long-host");
        let server = "proxy.my-vpn-provider.com.cdn-relay-node-77.attacker.example";
        let url = format!(
            "https://t.me/proxy?server={server}&port=443&secret=ee0123456789abcdef0123456789abcdef6578616d706c652e636f6d"
        );
        app.open_target(Target::Link(Link {
            url,
            disguise: Some("MyVPN proxy".into()),
        }));
        assert!(app.confirm.is_some(), "asks first");
        let rows = screen_of(&mut app, 80);
        let server = rows.iter().find(|r| r.contains("Server:")).unwrap();
        assert!(server.contains("attacker.example:443"), "{rows:#?}");
        // The warning wraps rather than being cut.
        let top = rows
            .iter()
            .position(|r| r.contains("Use this proxy?"))
            .unwrap();
        let bottom = rows.iter().position(|r| r.contains("y use it ·")).unwrap();
        let said = rows[top + 1..bottom]
            .iter()
            .filter_map(|r| r.split_once("││"))
            .flat_map(|(_, inside)| inside.trim_end_matches('│').split_whitespace())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            said.contains("It sees your IP address and when you use Telegram, not your messages."),
            "{rows:#?}"
        );
        assert!(said.contains("MTProto"), "{rows:#?}");
    }

    #[test]
    fn a_chat_an_mtproto_proxy_sponsors_is_marked_in_the_list() {
        let mut app = test_app("proxy-sponsor");
        app.focus = Focus::Chats;
        let (_, chat_id) = two_chats(&app);
        let title = app.chats.title(chat_id).unwrap().to_string();
        let position = tdlib_rs::types::ChatPosition {
            list: tdlib_rs::enums::ChatList::Main,
            order: 9_000_000,
            is_pinned: false,
            source: Some(tdlib_rs::enums::ChatSource::MtprotoProxy),
        };
        app.on_update(Update::ChatPosition(tdlib_rs::types::UpdateChatPosition {
            chat_id,
            position,
        }));
        let rows = screen(&mut app);
        let marked: Vec<&String> = rows
            .iter()
            .filter(|r| r.contains("proxy sponsor"))
            .collect();
        assert_eq!(marked.len(), 1, "{rows:#?}");
        // The name is cut to leave room for it.
        let first_word = title.split(' ').next().unwrap();
        assert!(marked[0].contains(first_word), "{rows:#?}");
    }

    #[test]
    fn a_proxy_link_in_a_message_asks_first_naming_the_proxy() {
        let mut app = test_app("proxy-link");
        let url = "https://t.me/proxy?server=1.2.3.4&port=443&secret=ee0123456789abcdef0123456789abcdef6578616d706c652e636f6d";
        app.open_target(Target::Link(Link {
            url: url.into(),
            disguise: Some("free fast proxy".into()),
        }));
        assert!(app.finding.is_none(), "not looked up as a chat");
        let confirm = app.confirm.as_ref().expect("asks first");
        assert_eq!(confirm.lines[0], "Proxy:         MTProto");
        assert_eq!(confirm.site.as_ref().unwrap().host, "1.2.3.4:443");
        assert!(
            confirm
                .lines
                .iter()
                .any(|l| l.contains("\"proxy sponsor\"")),
            "it can put a channel in the list"
        );
        assert!(matches!(&confirm.action, Confirmed::UseProxy(u) if u == url));
        let rows = screen(&mut app);
        assert!(rows[19].contains("y use it"), "{:?}", rows[19]);

        // One that can't be used says why.
        app.confirm = None;
        app.open_target(Target::Link(Link {
            url: "https://t.me/proxy?server=1.2.3.4&port=443".into(),
            disguise: None,
        }));
        assert!(app.confirm.is_none());
        assert_eq!(app.status.as_deref(), Some("The link has no secret"));
    }

    #[test]
    fn a_telegram_link_tuigram_cant_open_goes_to_the_browser_with_its_warning() {
        let mut app = test_app("link-elsewhere");
        let url = "https://t.me/addstickers/cats";
        app.finding = Some(Finding {
            request: url.into(),
            link: Some(Link {
                url: url.into(),
                disguise: Some("cute cats".into()),
            }),
        });
        app.on_tg(TgEvent::ChatFound {
            request: url.into(),
            found: Err(Missed::Elsewhere),
        });
        let confirm = app.confirm.as_ref().expect("the disguised link asks first");
        assert!(matches!(&confirm.action, Confirmed::OpenLink(u) if u == url));

        // From `s`, there's no browser to fall back on.
        app.confirm = None;
        app.finding = Some(Finding::new(url));
        app.on_tg(TgEvent::ChatFound {
            request: url.into(),
            found: Err(Missed::Elsewhere),
        });
        assert!(app.confirm.is_none());
        assert_eq!(
            app.status.as_deref(),
            Some("tuigram can't open this kind of link")
        );
    }

    #[test]
    fn enter_on_a_poll_opens_its_answers_unless_it_is_closed() {
        let mut app = test_app("poll");
        app.focus = Focus::Messages;
        let open = app.open.as_mut().unwrap();
        let id = open.cursor_id().unwrap();
        let mut poll = crate::poll::Poll {
            question: "Lunch?".into(),
            answers: vec![crate::poll::Answer {
                text: "Pizza".into(),
                voters: 0,
                percent: 0,
                chosen: false,
            }],
            voters: 0,
            several: false,
            quiz: false,
            correct: None,
            anonymous: true,
            closed: false,
        };
        open.messages.get_mut(&id).unwrap().poll = Some(poll.clone());
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let menu = app.vote_menu.as_ref().expect("the vote popup");
        assert_eq!(menu.answers, ["Pizza"]);
        let rows = screen(&mut app);
        assert!(rows.iter().any(|r| r.contains("Vote")), "{rows:#?}");
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.vote_menu.is_none());

        poll.closed = true;
        let open = app.open.as_mut().unwrap();
        open.messages.get_mut(&id).unwrap().poll = Some(poll);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.vote_menu.is_none());
        assert_eq!(app.status.as_deref(), Some("This poll is closed"));
    }

    #[test]
    fn suggestions_in_the_comments_box_beside_the_chat_cover_only_the_comments() {
        let mut app = test_app("comments-suggest");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        screen_rows(&mut app, 160);
        assert!(!app.comments_popup());
        let none = KeyModifiers::NONE;
        let suggest = |app: &mut App| {
            press(app, KeyCode::Char('i'), none);
            for c in ":smi".chars() {
                press(app, KeyCode::Char(c), none);
            }
            assert!(app.completion.as_ref().is_some_and(|c| !c.items.is_empty()));
        };
        suggest(&mut app);
        let covers = ui::covers(&app);
        assert!(covers.comments);
        assert!(!covers.chat, "the chat's pictures beside them stay");
        // In the chat's composer, the other way round.
        press(&mut app, KeyCode::Esc, none);
        press(&mut app, KeyCode::Char('h'), none);
        assert_eq!(app.focus, Focus::Messages);
        suggest(&mut app);
        let covers = ui::covers(&app);
        assert!(covers.chat);
        assert!(!covers.comments);
    }

    #[test]
    fn what_was_left_written_in_the_comments_waits_for_c_on_their_post() {
        let mut app = test_app("comments-left-written");
        let ids: Vec<i64> = app
            .open
            .as_ref()
            .unwrap()
            .messages
            .keys()
            .copied()
            .collect();
        let none = KeyModifiers::NONE;
        let in_box = |app: &App| {
            let comments = app.comments.as_ref().unwrap();
            comments.open.composer.lines().join("\n")
        };
        open_comments_of(&mut app, ids[0], vec![tdlib_text(-500, 1, "hi")]);
        press(&mut app, KeyCode::Char('i'), none);
        for c in "half".chars() {
            press(&mut app, KeyCode::Char(c), none);
        }
        press(&mut app, KeyCode::Esc, none);
        press(&mut app, KeyCode::Esc, none);
        assert!(app.comments.is_none());
        assert_eq!(
            app.status.as_deref(),
            Some("What you wrote in the comments waits for c on their post")
        );
        // Another post's are empty, and `c` on another post keeps theirs too.
        open_comments_of(&mut app, ids[1], vec![tdlib_text(-500, 1, "hi")]);
        assert_eq!(in_box(&app), "");
        press(&mut app, KeyCode::Char('i'), none);
        press(&mut app, KeyCode::Char('x'), none);
        open_comments_of(&mut app, ids[0], vec![tdlib_text(-500, 1, "hi")]);
        assert_eq!(in_box(&app), "half");
        open_comments_of(&mut app, ids[1], vec![tdlib_text(-500, 1, "hi")]);
        assert_eq!(in_box(&app), "x");
        // Nor of a post that was deleted, which can't take them again.
        let channel = app.open.as_ref().unwrap().chat_id;
        app.focus = Focus::Comments;
        app.status = None;
        app.on_tg(deleted(channel, vec![ids[1]]));
        assert!(app.comments.is_none());
        assert_eq!(app.status, None);
        assert!(!app.comment_drafts.contains_key(&(channel, ids[1])));
        // Nothing of another account's.
        app.forget_session();
        assert!(app.comment_drafts.is_empty());
    }

    #[test]
    fn leave_in_the_comments_is_about_their_group_not_the_chat_beside_them() {
        let mut app = test_app("comments-leave");
        let (channel, _) = open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        let none = KeyModifiers::NONE;
        press(&mut app, KeyCode::Char(':'), none);
        for c in "leave".chars() {
            press(&mut app, KeyCode::Char(c), none);
        }
        press(&mut app, KeyCode::Enter, none);
        let leaving = app.confirm.as_ref().map(|c| match c.action {
            Confirmed::Leave(id) => id,
            _ => 0,
        });
        assert_ne!(leaving, Some(channel));
        assert_eq!(leaving, Some(-500), "their group");
    }

    #[test]
    fn a_link_y_asked_for_in_the_comments_is_dropped_as_they_close() {
        let mut app = test_app("comments-link");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "hi")]);
        let none = KeyModifiers::NONE;
        let answer = || TgEvent::MessageLink {
            chat_id: -500,
            message_id: 1,
            link: Ok("https://t.me/c/500/1".into()),
        };
        let copied = |app: &App| app.toast.as_ref().map(|t| t.detail.clone());
        app.toast = None;
        press(&mut app, KeyCode::Char('Y'), none);
        app.on_tg(answer());
        assert_eq!(copied(&app).as_deref(), Some("https://t.me/c/500/1"));

        app.toast = None;
        press(&mut app, KeyCode::Char('Y'), none);
        press(&mut app, KeyCode::Esc, none);
        assert!(app.comments.is_none());
        app.on_tg(answer());
        assert_eq!(copied(&app), None, "they closed");
    }

    #[test]
    fn leave_asks_first_and_only_for_groups_and_channels() {
        let mut app = test_app("leave");
        let none = KeyModifiers::NONE;
        let leave = |app: &mut App| {
            press(app, KeyCode::Char(':'), none);
            for c in "leave".chars() {
                press(app, KeyCode::Char(c), none);
            }
            press(app, KeyCode::Enter, none);
        };
        app.focus = Focus::Messages;
        leave(&mut app);
        let confirm = app.confirm.as_ref().expect("asks");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        assert!(matches!(confirm.action, Confirmed::Leave(id) if id == chat_id));
        assert_eq!(confirm.title, "Leave this group?");
        press(&mut app, KeyCode::Esc, none);

        // A chat with one person, selected in the list.
        app.focus = Focus::Chats;
        let mom = app
            .chats
            .ids()
            .iter()
            .copied()
            .find(|&id| app.chats.title(id) == Some("Mom"))
            .unwrap();
        app.selected = Some(mom);
        leave(&mut app);
        assert!(app.confirm.is_none());
        assert_eq!(
            app.status.as_deref(),
            Some("A chat with one person can't be left")
        );
    }

    #[test]
    fn r_asks_first_and_y_reads_the_chat_up_to_its_newest_message() {
        let mut app = test_app("mark-read");
        let none = KeyModifiers::NONE;
        let chat_id = 7131;
        let chat = app.chats.add_local(chat_id, "Catch up", None);
        chat.unread = 5;
        chat.last_message = 42;
        app.open_chat(chat_id);
        app.focus = Focus::Chats;
        app.selected = Some(chat_id);

        press(&mut app, KeyCode::Char('R'), none);
        let confirm = app.confirm.as_ref().expect("asks first");
        assert_eq!(confirm.title, "Mark all messages as read?");
        assert!(matches!(
            confirm.action,
            Confirmed::ReadChat {
                chat_id: id,
                topic: None
            } if id == chat_id
        ));
        assert!(confirm.lines.iter().any(|l| l == "Catch up"));

        // A `y` typed for what was on screen before doesn't count.
        press(&mut app, KeyCode::Char('y'), none);
        assert!(app.confirm.is_some(), "still up, it just came");
        app.confirm.as_mut().unwrap().shown = Instant::now().checked_sub(CONFIRM_GRACE).unwrap();
        press(&mut app, KeyCode::Char('y'), none);
        assert!(app.confirm.is_none(), "read");
        // The open chat's view follows it: its timers went on time.
        assert_eq!(app.open.as_ref().unwrap().seen, 42);
    }

    /// An app with these chats last in its list, by id and unread count,
    /// the cursor on `selected`.
    fn app_with_chats(tag: &str, chats: &[(i64, i32)], selected: i64) -> App {
        let mut app = test_app(tag);
        for &(id, unread) in chats {
            let chat = app.chats.add_local(id, "Catch up", None);
            chat.unread = unread;
            chat.last_message = 42;
        }
        app.focus = Focus::Chats;
        app.selected = Some(selected);
        app.chats.refresh();
        app
    }

    #[test]
    fn unread_chats_go_first_only_once_the_setting_says_so() {
        let (read, unread) = (9101, 9102);
        let mut app = app_with_chats("unread-first", &[(read, 0), (unread, 3)], read);
        let row = |app: &App, chat| app.chats.ids().iter().position(|&id| id == chat);
        assert!(!app.settings.unread_first, "Telegram's order unless asked");
        assert!(row(&app, read) < row(&app, unread), "newer first");

        press(&mut app, KeyCode::Char('?'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        app.settings_menu.as_mut().unwrap().selected = SettingsMenu::UNREAD_FIRST;
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(
            Settings::load(&app.settings_path).unwrap().unread_first,
            "saved"
        );
        app.chats.refresh();
        assert!(
            row(&app, unread) < row(&app, read),
            "the unread one moves up"
        );
    }

    /// `R`, and `y` once it counts.
    fn read_with_r(app: &mut App) {
        press(app, KeyCode::Char('R'), KeyModifiers::NONE);
        agree(app);
    }

    /// `y` to what's asked, once it counts.
    fn agree(app: &mut App) {
        app.confirm.as_mut().expect("asks first").shown =
            Instant::now().checked_sub(CONFIRM_GRACE).unwrap();
        press(app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert!(app.confirm.is_none(), "read");
    }

    /// TDLib's update once a chat's read lands.
    fn read_lands(app: &mut App, chat_id: i64) {
        app.on_update(Update::ChatReadInbox(
            tdlib_rs::types::UpdateChatReadInbox {
                chat_id,
                last_read_inbox_message_id: 42,
                unread_count: 0,
            },
        ));
        app.chats.refresh();
        assert!(!app.chats.get(chat_id).unwrap().is_unread());
    }

    #[test]
    fn r_takes_the_cursor_on_to_the_next_unread_chat() {
        let (quiet, above, read, next) = (7134, 7135, 7136, 7137);
        let chats = [(quiet, 0), (above, 2), (read, 2), (next, 2)];
        let mut app = app_with_chats("mark-read-next", &chats, read);
        read_with_r(&mut app);
        assert_eq!(app.selected, Some(next));

        // A message elsewhere moves every row down before the read lands.
        app.chats.set_unread(quiet, 1);
        app.chats.refresh();
        read_lands(&mut app, read);
        assert_eq!(app.selected, Some(next), "still that chat");
    }

    #[test]
    fn a_read_landing_late_leaves_the_cursor_where_it_was_moved() {
        let (quiet, above, read, next) = (7134, 7135, 7136, 7137);
        let chats = [(quiet, 0), (above, 2), (read, 2), (next, 2)];
        let mut app = app_with_chats("mark-read-late", &chats, read);
        read_with_r(&mut app);
        press(&mut app, KeyCode::Char('k'), KeyModifiers::NONE);
        assert_eq!(app.selected, Some(read), "back on it");

        app.chats.set_unread(quiet, 1);
        app.chats.refresh();
        read_lands(&mut app, read);
        assert_eq!(app.selected, Some(read));
    }

    #[test]
    fn r_skips_read_chats_pinned_above_the_unread_ones() {
        let (first, second, unread) = (7134, 7135, 7136);
        let mut app = app_with_chats("mark-read-pinned", &[(unread, 2)], unread);
        for (id, unread) in [(first, 2), (second, 0)] {
            let chat = app.chats.add_local(id, "Pinned", None);
            chat.unread = unread;
            chat.last_message = 42;
            chat.set_pinned(List::Main, true);
            // `R` takes a forum whose count says nothing is unread, too.
            chat.peer = (id == second).then_some(Peer::Supergroup(id));
        }
        app.chats.set_forum(second, true);
        app.selected = Some(first);
        app.chats.refresh();
        read_with_r(&mut app);
        let selected = app.chats.get(app.selected.unwrap()).unwrap();
        assert!(selected.is_unread() && !selected.pinned(List::Main));
    }

    #[test]
    fn r_on_the_last_unread_chat_leaves_the_cursor_on_its_row() {
        let (above, last) = (7134, 7135);
        let mut app = app_with_chats("mark-read-last", &[(above, 2), (last, 2)], last);
        app.chats.set_unread_first(true);
        app.chats.refresh();
        let row = |app: &App, chat| app.chats.ids().iter().position(|&id| Some(id) == chat);
        let before = row(&app, Some(last));
        read_with_r(&mut app);
        read_lands(&mut app, last);
        assert!(row(&app, Some(last)) > before, "older, it drops");
        assert_eq!(row(&app, app.selected), before);
    }

    #[test]
    fn r_on_a_chat_that_keeps_its_place_leaves_the_cursor_on_it() {
        let (pinned, below) = (7134, 7135);
        let mut app = app_with_chats("mark-read-stays", &[(below, 0)], below);
        for id in app.chats.ids().to_vec() {
            app.chats.set_unread(id, 0);
            app.chats.set_marked_unread(id, false);
        }
        let chat = app.chats.add_local(pinned, "Pinned", None);
        chat.unread = 2;
        chat.last_message = 42;
        chat.set_pinned(List::Main, true);
        app.selected = Some(pinned);
        app.chats.refresh();
        let before = app.chats.ids().to_vec();
        read_with_r(&mut app);
        read_lands(&mut app, pinned);
        assert_eq!(app.chats.ids(), before, "it keeps its place");
        assert_eq!(app.selected, Some(pinned));
    }

    #[test]
    fn r_leaves_a_cursor_that_is_on_another_chat_by_then() {
        let (elsewhere, read, next) = (7134, 7135, 7136);
        let chats = [(elsewhere, 2), (read, 2), (next, 2)];
        let mut app = app_with_chats("mark-read-elsewhere", &chats, read);
        press(&mut app, KeyCode::Char('R'), KeyModifiers::NONE);
        app.selected = Some(elsewhere);
        agree(&mut app);
        assert_eq!(app.selected, Some(elsewhere));
    }

    #[test]
    fn r_stays_on_a_chat_it_can_no_longer_read_at_the_y() {
        let (read, next) = (7134, 7135);
        let mut app = app_with_chats("mark-read-gone", &[(read, 2), (next, 2)], read);
        press(&mut app, KeyCode::Char('R'), KeyModifiers::NONE);
        // Its last message is deleted while it asks.
        app.chats.set_last_message(read, None, &[]);
        agree(&mut app);
        assert_eq!(app.selected, Some(read));
        assert_eq!(
            app.status.as_deref(),
            Some("Its messages aren't loaded yet")
        );
    }

    #[test]
    fn r_skips_the_forum_being_read_but_stops_on_another() {
        let (above, forum, other, plain) = (7134, 7135, 7136, 7137);
        let mut app = app_with_chats("mark-read-forum-next", &[(above, 2)], above);
        for id in [forum, other, plain] {
            let chat = app.chats.add_local(id, "Catch up", None);
            chat.unread = 2;
            chat.last_message = 42;
            chat.peer = (id != plain).then_some(Peer::Supergroup(id));
        }
        app.chats.set_forum(forum, true);
        app.chats.set_forum(other, true);
        app.chats.refresh();

        read_with_r(&mut app);
        assert_eq!(app.selected, Some(forum), "none is being read yet");
        read_with_r(&mut app);
        assert!(app.read_forum.is_some(), "not answered yet");
        assert_eq!(app.selected, Some(other), "not left behind unread");
        app.selected = Some(above);
        read_with_r(&mut app);
        assert_eq!(app.selected, Some(other), "past the one being read");
    }

    #[test]
    fn r_on_a_topic_leaves_the_chat_list_cursor_on_its_forum() {
        let mut app = app_with_chats("mark-read-topic-cursor", &[(7134, 2)], 7134);
        crate::demo::show_forum(&mut app);
        let forum = app.forum.as_mut().unwrap();
        let chat_id = forum.chat_id;
        let mut topic = crate::topics::Topic::local(77, "Fresh", 0, 3, "unread things");
        topic.newest = 100;
        forum.add_local(topic);
        forum.selected = Some(77);
        app.selected = Some(chat_id);
        app.chats.refresh();
        read_with_r(&mut app);
        assert_eq!(app.selected, Some(chat_id));
    }

    #[test]
    fn r_skips_secret_chats_and_ones_whose_messages_are_not_loaded() {
        let (read, secret, unloaded, next) = (7134, 7135, 7136, 7137);
        let mut app = app_with_chats("mark-read-refused", &[(read, 2)], read);
        for id in [secret, unloaded, next] {
            let chat = app.chats.add_local(id, "Catch up", None);
            chat.unread = 2;
            chat.last_message = if id == unloaded { 0 } else { 42 };
            chat.secret_id = (id == secret).then_some(9);
        }
        app.chats.refresh();
        read_with_r(&mut app);
        assert_eq!(app.selected, Some(next));
    }

    #[test]
    fn r_when_there_is_nothing_to_read_says_so_without_asking() {
        let mut app = test_app("mark-read-nothing");
        let none = KeyModifiers::NONE;
        let chat_id = 7132;
        let chat = app.chats.add_local(chat_id, "Done", None);
        chat.last_message = 9;
        app.focus = Focus::Chats;
        app.selected = Some(chat_id);
        press(&mut app, KeyCode::Char('R'), none);
        assert!(app.confirm.is_none());
        assert_eq!(app.status.as_deref(), Some("Nothing unread in it"));

        // Unread, but no message id to view: asking would mark nothing.
        app.chats.add_local(chat_id, "Done", None).unread = 3;
        press(&mut app, KeyCode::Char('R'), none);
        assert!(app.confirm.is_none());
        assert_eq!(
            app.status.as_deref(),
            Some("Its messages aren't loaded yet")
        );

        // A forum is read topic by topic: it asks first, like a chat, then
        // waits for TDLib to name them.
        let forum_id = app
            .chats
            .ids()
            .iter()
            .copied()
            .find(|&id| app.chats.is_forum(id))
            .unwrap();
        app.selected = Some(forum_id);
        press(&mut app, KeyCode::Char('R'), none);
        let confirm = app.confirm.as_ref().expect("a forum asks too");
        assert!(matches!(
            confirm.action,
            Confirmed::ReadForum { chat_id } if chat_id == forum_id
        ));
        app.confirm.as_mut().unwrap().shown = Instant::now().checked_sub(CONFIRM_GRACE).unwrap();
        press(&mut app, KeyCode::Char('y'), none);
        assert!(app.confirm.is_none(), "the ask is spent");
        assert_eq!(
            app.read_forum
                .as_ref()
                .map(|r| (r.chat_id, r.page.is_some())),
            Some((forum_id, true)),
            "its topics are asked for"
        );

        // A second read would drop the first's answers, leaving it partly
        // read: one at a time.
        let second = 7133;
        app.chats.add_local(second, "Other forum", None).peer = Some(Peer::Supergroup(33));
        app.chats.set_forum(33, true);
        app.selected = Some(second);
        press(&mut app, KeyCode::Char('R'), none);
        assert!(app.confirm.is_none());
        let status = app.status.as_deref().unwrap_or_default();
        assert!(
            status.starts_with("Still reading the topics of "),
            "{status}"
        );
        assert_eq!(app.read_forum.as_ref().map(|r| r.chat_id), Some(forum_id));
    }

    /// `GetForumTopics` says "last message in the topic; may be null if
    /// unknown", and for a forum nobody opened it usually is. A page of
    /// such topics read nothing at all before: the read was over the moment
    /// the page arrived. Now every topic the page left blank is asked for
    /// itself, and the read waits for those answers.
    #[test]
    fn a_forum_read_asks_for_the_topics_a_page_left_blank() {
        let mut app = test_app("mark-read");
        let none = KeyModifiers::NONE;
        let forum_id = app
            .chats
            .ids()
            .iter()
            .copied()
            .find(|&id| app.chats.is_forum(id))
            .unwrap();
        app.selected = Some(forum_id);
        press(&mut app, KeyCode::Char('R'), none);
        app.confirm.as_mut().unwrap().shown = Instant::now().checked_sub(CONFIRM_GRACE).unwrap();
        press(&mut app, KeyCode::Char('y'), none);
        let asked = app.read_forum.as_ref().unwrap().page.unwrap().0;

        // A forum never opened has no newest message and zero counts, which
        // say nothing: none of the three may be skipped.
        let topics = vec![
            topic(11, "First", 3, 2),
            topic(12, "Second", 2, 1),
            topic(13, "Quiet", 1, 0),
        ];
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: asked,
            page: Some(topics_page(topics, 3)),
        });
        assert!(app.read_forum.is_some(), "the page said nothing");
        assert_eq!(
            app.read_forum.as_ref().unwrap().topics.len(),
            3,
            "each topic is asked for"
        );

        // Half way: one answer in, the read still waits for the others.
        app.on_tg(TgEvent::Topic {
            chat_id: forum_id,
            topic_id: 11,
            topic: Some(Box::new(topic(11, "First", 3, 2))),
        });
        assert!(
            app.read_forum.as_ref().is_some_and(|r| r.topics.len() == 2),
            "two owed yet"
        );
        app.on_tg(TgEvent::Topic {
            chat_id: forum_id,
            topic_id: 12,
            topic: Some(Box::new(topic(12, "Second", 2, 1))),
        });
        app.on_tg(TgEvent::Topic {
            chat_id: forum_id,
            topic_id: 13,
            topic: Some(Box::new(topic(13, "Quiet", 1, 0))),
        });
        assert!(app.read_forum.is_none(), "nothing owed");
        let forum = app.chats.title(forum_id).unwrap();
        let said = format!("Marked the topics of {forum} as read");
        assert_eq!(app.status, Some(said), "named: the cursor has moved on");
    }

    #[test]
    fn a_forum_read_leaves_the_open_topics_pane_its_own_answers() {
        let mut app = test_app("mark-read-pane");
        let none = KeyModifiers::NONE;
        let forum_id = app
            .chats
            .ids()
            .iter()
            .copied()
            .find(|&id| app.chats.is_forum(id))
            .unwrap();
        app.enter_forum(forum_id);
        let pane_asked = app.topics_asked;
        app.focus = Focus::Chats;
        app.selected = Some(forum_id);
        press(&mut app, KeyCode::Char('R'), none);
        app.confirm.as_mut().unwrap().shown = Instant::now().checked_sub(CONFIRM_GRACE).unwrap();
        press(&mut app, KeyCode::Char('y'), none);
        let read_asked = app.read_forum.as_ref().unwrap().page.unwrap().0;

        // The pane's page comes during the read: the pane shows it.
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: pane_asked,
            page: Some(topics_page(vec![topic(21, "Shown", 2, 0)], 1)),
        });
        let name = |app: &App, id| app.forum.as_ref().unwrap().get(id).map(|t| t.name.clone());
        assert_eq!(name(&app, 21).as_deref(), Some("Shown"), "the pane's page");
        assert!(
            app.read_forum.as_ref().unwrap().page.is_some(),
            "the read's waits"
        );

        // The read's own page, and its answers: the pane takes the one
        // about a topic it shows, not one its own pages haven't brought.
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: read_asked,
            page: Some(topics_page(
                vec![topic(21, "Shown", 2, 0), topic(22, "Unseen", 1, 0)],
                2,
            )),
        });
        for (id, title) in [(21, "Renamed"), (22, "Unseen")] {
            app.on_tg(TgEvent::Topic {
                chat_id: forum_id,
                topic_id: id,
                topic: Some(Box::new(topic(id, title, 1, 0))),
            });
        }
        assert_eq!(name(&app, 21).as_deref(), Some("Renamed"));
        assert_eq!(name(&app, 22), None, "left for the pane's pages");
        assert!(app.read_forum.is_none(), "the read is over");
    }

    #[test]
    fn a_forum_no_longer_counts_unread_once_its_last_unread_topic_is_read() {
        let mut app = test_app("forum-recount");
        let forum_id = app
            .chats
            .ids()
            .iter()
            .copied()
            .find(|&id| app.chats.is_forum(id))
            .unwrap();
        app.chats.set_unread(forum_id, 3);
        app.chats.set_mentions(forum_id, 0);
        app.enter_forum(forum_id);
        let asked = app.topics_asked;
        // An open forum's pages name each topic's newest message.
        let read_to = |id, name, unread, up_to, newest| ForumTopic {
            last_message: Some(tdlib_text(forum_id, newest, "hi")),
            last_read_inbox_message_id: up_to,
            ..topic(id, name, 1, unread)
        };

        // One topic is still unread: the row keeps counting.
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: asked,
            page: Some(topics_page(
                vec![
                    read_to(31, "Read", 0, 40, 40),
                    read_to(32, "Unread", 3, 20, 45),
                ],
                2,
            )),
        });
        let recounted = |app: &App| app.forum.as_ref().unwrap().recounted;
        assert_eq!(recounted(&app), 0, "the row keeps counting");

        // Read in its topic, which is all TDLib says it was.
        app.on_update(Update::ForumTopic(tdlib_rs::types::UpdateForumTopic {
            chat_id: forum_id,
            forum_topic_id: 32,
            is_pinned: false,
            last_read_inbox_message_id: 45,
            last_read_outbox_message_id: 0,
            unread_mention_count: 0,
            unread_reaction_count: 0,
            notification_settings: tdlib_rs::types::ChatNotificationSettings::default(),
            draft_message: None,
        }));
        assert_eq!(recounted(&app), 45, "the chat is read up to its topics");
    }

    #[test]
    fn a_forum_opened_with_every_topic_read_stops_counting_unread() {
        let mut app = test_app("forum-recount-open");
        let forum_id = app
            .chats
            .ids()
            .iter()
            .copied()
            .find(|&id| app.chats.is_forum(id))
            .unwrap();
        app.chats.set_unread(forum_id, 2);
        app.chats.set_mentions(forum_id, 0);
        app.enter_forum(forum_id);
        // A page that doesn't name its newest message says nothing by its
        // zero unread: a forum never opened comes like that.
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: app.topics_asked,
            page: Some(topics_page(
                vec![ForumTopic {
                    last_read_inbox_message_id: 60,
                    ..topic(41, "Read", 1, 0)
                }],
                1,
            )),
        });
        assert_eq!(app.forum.as_ref().unwrap().recounted, 0);

        // TDLib's answer about the topic itself does.
        app.on_tg(TgEvent::Topic {
            chat_id: forum_id,
            topic_id: 41,
            topic: Some(Box::new(ForumTopic {
                last_message: Some(tdlib_text(forum_id, 60, "hi")),
                last_read_inbox_message_id: 60,
                ..topic(41, "Read", 1, 0)
            })),
        });
        assert_eq!(app.forum.as_ref().unwrap().recounted, 60);
    }

    /// A forum open in `app`, its row counting nothing unread yet, and a
    /// topic as an open forum's pages and answers bring it: read up to
    /// `up_to`, its newest message `newest`.
    fn open_forum(app: &mut App) -> (i64, impl Fn(i32, i64, i64) -> ForumTopic + use<>) {
        let forum_id = app
            .chats
            .ids()
            .iter()
            .copied()
            .find(|&id| app.chats.is_forum(id))
            .unwrap();
        app.chats.set_unread(forum_id, 0);
        app.chats.set_mentions(forum_id, 0);
        app.enter_forum(forum_id);
        let topic_read_to = move |id, up_to, newest| ForumTopic {
            last_message: Some(tdlib_text(forum_id, newest, "hi")),
            last_read_inbox_message_id: up_to,
            ..topic(id, "t", 1, 0)
        };
        (forum_id, topic_read_to)
    }

    fn arrive_in_topic(app: &mut App, chat_id: i64, id: i64, topic: i32) {
        let mut message = tdlib_text(chat_id, id, "unseen");
        message.topic_id = Some(tdlib_rs::enums::MessageTopic::Forum(
            tdlib_rs::types::MessageTopicForum {
                forum_topic_id: topic,
            },
        ));
        app.on_update(Update::NewMessage(tdlib_rs::types::UpdateNewMessage {
            message,
        }));
    }

    #[test]
    fn a_topic_answer_from_before_a_new_message_doesnt_read_it() {
        let mut app = test_app("forum-recount-stale-answer");
        let (forum_id, read_to) = open_forum(&mut app);
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: app.topics_asked,
            page: Some(topics_page(
                vec![read_to(31, 40, 40), read_to(32, 120, 120)],
                2,
            )),
        });
        arrive_in_topic(&mut app, forum_id, 100, 31);
        app.chats.set_unread(forum_id, 1);
        // TDLib said this of topic 31 before message 100 came, but its
        // answer reaches tuigram after the update.
        app.on_tg(TgEvent::Topic {
            chat_id: forum_id,
            topic_id: 31,
            topic: Some(Box::new(read_to(31, 40, 40))),
        });
        let recounted = |app: &App| app.forum.as_ref().unwrap().recounted;
        assert_eq!(recounted(&app), 0, "message 100 is still unread");
        assert_eq!(app.forum.as_ref().unwrap().get(31).unwrap().unread, 1);
    }

    #[test]
    fn a_page_from_before_a_new_message_in_a_topic_not_loaded_doesnt_read_it() {
        let mut app = test_app("forum-recount-stale-page");
        let (forum_id, read_to) = open_forum(&mut app);
        let asked = app.topics_asked;
        // A topic the page on its way will bring, asked about for itself.
        arrive_in_topic(&mut app, forum_id, 100, 31);
        app.chats.set_unread(forum_id, 1);
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: asked,
            page: Some(topics_page(
                vec![read_to(31, 40, 40), read_to(32, 120, 120)],
                2,
            )),
        });
        let recounted = |app: &App| app.forum.as_ref().unwrap().recounted;
        assert_eq!(recounted(&app), 0, "message 100 is still unread");

        // TDLib's answer about it, then reading it.
        app.on_tg(TgEvent::Topic {
            chat_id: forum_id,
            topic_id: 31,
            topic: Some(Box::new(ForumTopic {
                unread_count: 1,
                ..read_to(31, 40, 100)
            })),
        });
        assert_eq!(recounted(&app), 0);
        app.on_update(Update::ForumTopic(tdlib_rs::types::UpdateForumTopic {
            chat_id: forum_id,
            forum_topic_id: 31,
            is_pinned: false,
            last_read_inbox_message_id: 100,
            last_read_outbox_message_id: 0,
            unread_mention_count: 0,
            unread_reaction_count: 0,
            notification_settings: tdlib_rs::types::ChatNotificationSettings::default(),
            draft_message: None,
        }));
        assert_eq!(recounted(&app), 120);
    }

    #[test]
    fn a_topic_whose_newest_message_is_deleted_takes_the_one_before_from_tdlib() {
        let mut app = test_app("forum-topic-deleted-newest");
        let (forum_id, read_to) = open_forum(&mut app);
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: app.topics_asked,
            page: Some(topics_page(vec![read_to(31, 100, 100)], 1)),
        });
        app.on_update(Update::DeleteMessages(
            tdlib_rs::types::UpdateDeleteMessages {
                chat_id: forum_id,
                message_ids: vec![100],
                is_permanent: true,
                from_cache: false,
            },
        ));
        app.on_tg(TgEvent::Topic {
            chat_id: forum_id,
            topic_id: 31,
            topic: Some(Box::new(read_to(31, 100, 90))),
        });
        assert_eq!(app.forum.as_ref().unwrap().get(31).unwrap().newest(), 90);
    }

    #[test]
    fn a_page_from_before_a_message_was_deleted_doesnt_bring_it_back() {
        let mut app = test_app("forum-topic-deleted-stale-page");
        let (forum_id, read_to) = open_forum(&mut app);
        let first = app.topics_asked;
        let more = |topics| ForumTopics {
            next_offset_date: 5,
            next_offset_message_id: 6,
            next_offset_forum_topic_id: 31,
            ..topics_page(topics, 40)
        };
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: app.topics_asked,
            page: Some(more(vec![read_to(31, 100, 100)])),
        });
        let second = app.topics_asked;
        assert_ne!(second, first, "the next page is on its way");
        app.on_update(Update::DeleteMessages(
            tdlib_rs::types::UpdateDeleteMessages {
                chat_id: forum_id,
                message_ids: vec![100],
                is_permanent: true,
                from_cache: false,
            },
        ));
        // The next page, which TDLib made before message 100 went.
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: second,
            page: Some(topics_page(vec![read_to(31, 100, 100)], 40)),
        });
        app.on_tg(TgEvent::Topic {
            chat_id: forum_id,
            topic_id: 31,
            topic: Some(Box::new(read_to(31, 100, 90))),
        });
        assert_eq!(app.forum.as_ref().unwrap().get(31).unwrap().newest(), 90);
    }

    #[test]
    fn the_chat_isnt_read_for_its_row_while_it_has_an_unread_mention() {
        let mut app = test_app("forum-recount-mention");
        let (forum_id, read_to) = open_forum(&mut app);
        app.chats.set_unread(forum_id, 1);
        app.chats.set_mentions(forum_id, 1);
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: app.topics_asked,
            page: Some(topics_page(vec![read_to(31, 120, 120)], 1)),
        });
        let recounted = |app: &App| app.forum.as_ref().unwrap().recounted;
        assert_eq!(recounted(&app), 0, "viewing it could read the mention");
        app.on_update(Update::ChatUnreadMentionCount(
            tdlib_rs::types::UpdateChatUnreadMentionCount {
                chat_id: forum_id,
                unread_mention_count: 0,
            },
        ));
        assert_eq!(recounted(&app), 120);
    }

    #[test]
    fn the_chat_isnt_read_for_its_row_up_to_a_message_with_unread_reactions() {
        let mut app = test_app("forum-recount-reactions");
        let (forum_id, read_to) = open_forum(&mut app);
        app.chats.set_unread(forum_id, 1);
        app.chats.set_reactions(forum_id, 1);
        let mut reacted = ForumTopic {
            unread_reaction_count: 1,
            ..read_to(31, 120, 120)
        };
        reacted.last_message.as_mut().unwrap().is_outgoing = true;
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: app.topics_asked,
            page: Some(topics_page(vec![reacted], 1)),
        });
        let recounted = |app: &App| app.forum.as_ref().unwrap().recounted;
        assert_eq!(recounted(&app), 0, "viewing it could read them");
        app.on_update(Update::ChatUnreadReactionCount(
            tdlib_rs::types::UpdateChatUnreadReactionCount {
                chat_id: forum_id,
                unread_reaction_count: 0,
            },
        ));
        assert_eq!(recounted(&app), 120);
    }

    #[test]
    fn unread_reactions_in_another_topic_dont_keep_the_forums_row_counting() {
        let mut app = test_app("forum-recount-other-reactions");
        let (forum_id, read_to) = open_forum(&mut app);
        app.chats.set_unread(forum_id, 1);
        app.chats.set_reactions(forum_id, 1);
        let reacted = ForumTopic {
            unread_reaction_count: 1,
            ..read_to(32, 90, 90)
        };
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: app.topics_asked,
            page: Some(topics_page(vec![read_to(31, 120, 120), reacted], 2)),
        });
        assert_eq!(app.forum.as_ref().unwrap().recounted, 120);
    }

    #[test]
    fn ge_counts_the_reactions_of_the_topic_open_not_the_whole_forum() {
        let mut app = test_app("reactions-topic");
        let (forum_id, read_to) = open_forum(&mut app);
        app.chats.set_reactions(forum_id, 1);
        let reacted = ForumTopic {
            unread_reaction_count: 1,
            ..read_to(32, 120, 120)
        };
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: app.topics_asked,
            page: Some(topics_page(vec![read_to(31, 120, 120), reacted], 2)),
        });
        let mut open = OpenChat::new(forum_id);
        open.topic = Some(31);
        app.open = Some(open);
        assert_eq!(app.unread_reactions(), 0, "they're in another topic");
        app.open.as_mut().unwrap().topic = Some(32);
        assert_eq!(app.unread_reactions(), 1);
    }

    #[test]
    fn a_forum_tdlib_says_little_of_stops_counting_once_whats_after_the_chats_read_is_read() {
        let mut app = test_app("forum-recount-little-said");
        let (forum_id, read_to) = open_forum(&mut app);
        // As a real forum came after a restart: the chat read up to 48 and two
        // messages after it, every count zero, most topics' read point 0, and
        // a page counting fewer topics than it brings and naming a next one.
        app.chats.set_unread(forum_id, 2);
        app.chats.set_read_inbox(forum_id, 48);
        let first = app.topics_asked;
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: first,
            page: Some(ForumTopics {
                next_offset_date: 5,
                next_offset_message_id: 20,
                next_offset_forum_topic_id: 7,
                ..topics_page(
                    vec![
                        read_to(1, 23, 23),
                        read_to(5, 0, 49),
                        read_to(16, 0, 51),
                        read_to(7, 0, 20),
                    ],
                    3,
                )
            }),
        });
        let second = app.topics_asked;
        assert_ne!(second, first, "whether it's the end is asked at once");
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: second,
            page: Some(topics_page(Vec::new(), 3)),
        });
        let read = |app: &mut App, id, up_to| {
            app.on_update(Update::ForumTopic(tdlib_rs::types::UpdateForumTopic {
                chat_id: forum_id,
                forum_topic_id: id,
                is_pinned: false,
                last_read_inbox_message_id: up_to,
                last_read_outbox_message_id: 0,
                unread_mention_count: 0,
                unread_reaction_count: 0,
                notification_settings: tdlib_rs::types::ChatNotificationSettings::default(),
                draft_message: None,
            }));
        };
        let recounted = |app: &App| app.forum.as_ref().unwrap().recounted;
        read(&mut app, 16, 51);
        assert_eq!(recounted(&app), 0, "message 49 is still unread");
        read(&mut app, 5, 49);
        assert_eq!(recounted(&app), 51);
    }

    #[test]
    fn a_forum_read_on_another_device_clears_the_counts_of_the_topics_it_covers() {
        let mut app = test_app("forum-read-elsewhere");
        let (forum_id, read_to) = open_forum(&mut app);
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: app.topics_asked,
            page: Some(topics_page(
                vec![read_to(5, 40, 40), read_to(16, 40, 40)],
                2,
            )),
        });
        arrive_in_topic(&mut app, forum_id, 50, 5);
        arrive_in_topic(&mut app, forum_id, 60, 16);
        let unread = |app: &App, id| app.forum.as_ref().unwrap().get(id).unwrap().unread;
        assert_eq!((unread(&app, 5), unread(&app, 16)), (1, 1));
        // Marked as read on the phone up to 50: TDLib says so of the chat
        // only, not of its topics.
        app.on_update(Update::ChatReadInbox(
            tdlib_rs::types::UpdateChatReadInbox {
                chat_id: forum_id,
                last_read_inbox_message_id: 50,
                unread_count: 1,
            },
        ));
        assert_eq!(unread(&app, 5), 0);
        assert_eq!(unread(&app, 16), 1, "message 60 is after it");
    }

    #[test]
    fn a_forum_is_recounted_once_a_read_of_the_chat_leaves_only_read_topics() {
        let mut app = test_app("forum-recount-chat-read");
        let (forum_id, read_to) = open_forum(&mut app);
        app.chats.set_unread(forum_id, 2);
        app.chats.set_read_inbox(forum_id, 48);
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: app.topics_asked,
            page: Some(topics_page(vec![read_to(5, 0, 49), read_to(16, 51, 51)], 2)),
        });
        let recounted = |app: &App| app.forum.as_ref().unwrap().recounted;
        assert_eq!(recounted(&app), 0, "message 49 may be unread");
        // Read on the phone up to 50, past message 49.
        app.on_update(Update::ChatReadInbox(
            tdlib_rs::types::UpdateChatReadInbox {
                chat_id: forum_id,
                last_read_inbox_message_id: 50,
                unread_count: 1,
            },
        ));
        assert_eq!(recounted(&app), 51);
    }

    #[test]
    fn a_topic_whose_newest_message_a_page_names_was_deleted_is_asked_about() {
        let mut app = test_app("forum-topic-deleted-before-its-page");
        let (forum_id, read_to) = open_forum(&mut app);
        // Deleted while the first page, which names it, was on its way.
        app.on_update(Update::DeleteMessages(
            tdlib_rs::types::UpdateDeleteMessages {
                chat_id: forum_id,
                message_ids: vec![100],
                is_permanent: true,
                from_cache: false,
            },
        ));
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: app.topics_asked,
            page: Some(topics_page(vec![read_to(31, 100, 100)], 1)),
        });
        let forum = app.forum.as_mut().unwrap();
        assert_eq!(forum.get(31).unwrap().newest(), 0);
        assert!(!forum.ask(31), "TDLib is asked how it is now");
    }

    #[test]
    fn a_topic_answer_from_before_a_new_message_is_asked_for_again() {
        let mut app = test_app("forum-topic-asked-again");
        let (forum_id, read_to) = open_forum(&mut app);
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: app.topics_asked,
            page: Some(topics_page(vec![read_to(31, 40, 50)], 1)),
        });
        // Read partway, so TDLib is asked how many are left.
        app.on_update(Update::ForumTopic(tdlib_rs::types::UpdateForumTopic {
            chat_id: forum_id,
            forum_topic_id: 31,
            is_pinned: false,
            last_read_inbox_message_id: 45,
            last_read_outbox_message_id: 0,
            unread_mention_count: 0,
            unread_reaction_count: 0,
            notification_settings: tdlib_rs::types::ChatNotificationSettings::default(),
            draft_message: None,
        }));
        arrive_in_topic(&mut app, forum_id, 60, 31);
        // Made before message 60, the answer can't say how many are unread.
        app.on_tg(TgEvent::Topic {
            chat_id: forum_id,
            topic_id: 31,
            topic: Some(Box::new(read_to(31, 45, 50))),
        });
        let asking = |app: &App| app.forum.as_ref().unwrap().asking(31);
        assert!(asking(&app), "asked again");
        arrive_in_topic(&mut app, forum_id, 70, 31);
        app.on_tg(TgEvent::Topic {
            chat_id: forum_id,
            topic_id: 31,
            topic: Some(Box::new(read_to(31, 45, 60))),
        });
        assert!(!asking(&app), "more messages don't ask a third time");
    }

    #[test]
    fn a_forum_read_asks_about_a_few_topics_at_a_time() {
        let mut app = test_app("mark-read-many");
        let none = KeyModifiers::NONE;
        let forum_id = app
            .chats
            .ids()
            .iter()
            .copied()
            .find(|&id| app.chats.is_forum(id))
            .unwrap();
        app.selected = Some(forum_id);
        press(&mut app, KeyCode::Char('R'), none);
        app.confirm.as_mut().unwrap().shown = Instant::now().checked_sub(CONFIRM_GRACE).unwrap();
        press(&mut app, KeyCode::Char('y'), none);
        let asked = app.read_forum.as_ref().unwrap().page.unwrap().0;

        let many: Vec<_> = (0..20).map(|id| topic(id, "Blank", 2, 0)).collect();
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: asked,
            page: Some(topics_page(many, 20)),
        });
        let owed = |app: &App| {
            let read = app.read_forum.as_ref().unwrap();
            (read.topics.len(), read.waiting.len())
        };
        assert_eq!(owed(&app), (FORUM_READ_ASKS, 20 - FORUM_READ_ASKS));
        let first = app
            .read_forum
            .as_ref()
            .unwrap()
            .topics
            .iter()
            .next()
            .unwrap()
            .1;
        app.on_tg(TgEvent::Topic {
            chat_id: forum_id,
            topic_id: first,
            topic: None,
        });
        assert_eq!(
            owed(&app),
            (FORUM_READ_ASKS, 20 - FORUM_READ_ASKS - 1),
            "an answer lets the next one be asked"
        );
    }

    #[test]
    fn a_forum_read_whose_topics_dont_come_says_so_and_reads_no_more() {
        let mut app = test_app("mark-read-failed");
        let forum_id = app
            .chats
            .ids()
            .iter()
            .copied()
            .find(|&id| app.chats.is_forum(id))
            .unwrap();
        app.selected = Some(forum_id);
        press(&mut app, KeyCode::Char('R'), KeyModifiers::NONE);
        app.confirm.as_mut().unwrap().shown = Instant::now().checked_sub(CONFIRM_GRACE).unwrap();
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        let asked = app.read_forum.as_ref().unwrap().page.unwrap().0;
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: asked,
            page: None,
        });
        assert!(app.read_forum.is_none());
        let forum = app.chats.title(forum_id).unwrap();
        let said = format!("Couldn't read the topics of {forum}");
        assert_eq!(app.status, Some(said));
    }

    #[test]
    fn a_forum_read_ends_with_the_account_that_agreed_to_it() {
        let mut app = test_app("mark-read-logout");
        let none = KeyModifiers::NONE;
        let forum_id = app
            .chats
            .ids()
            .iter()
            .copied()
            .find(|&id| app.chats.is_forum(id))
            .unwrap();
        app.selected = Some(forum_id);
        press(&mut app, KeyCode::Char('R'), none);
        app.confirm.as_mut().unwrap().shown = Instant::now().checked_sub(CONFIRM_GRACE).unwrap();
        press(&mut app, KeyCode::Char('y'), none);
        assert!(app.read_forum.is_some());
        app.forget_session();
        assert!(app.read_forum.is_none());
    }

    #[test]
    fn a_forum_read_asks_only_about_topics_its_page_cant_tell() {
        assert_eq!(topic_read(3, Some(40), 30), TopicRead::Now(40));
        assert_eq!(topic_read(0, Some(40), 40), TopicRead::Done);
        assert_eq!(
            topic_read(0, Some(40), 0),
            TopicRead::Ask,
            "a forum never opened says zero unread"
        );
        assert_eq!(topic_read(2, None, 0), TopicRead::Ask, "no newest named");
    }

    /// A topic as `GetForumTopics` sends it: unread, but without its last
    /// message, which only `getForumTopic` brings.
    fn topic(id: i32, name: &str, order: i64, unread: i32) -> ForumTopic {
        ForumTopic {
            info: tdlib_rs::types::ForumTopicInfo {
                chat_id: 0,
                forum_topic_id: id,
                name: name.into(),
                icon: tdlib_rs::types::ForumTopicIcon {
                    color: 0,
                    custom_emoji_id: 0,
                },
                creation_date: 0,
                creator_id: tdlib_rs::enums::MessageSender::User(
                    tdlib_rs::types::MessageSenderUser { user_id: 2 },
                ),
                is_general: false,
                is_outgoing: false,
                is_closed: false,
                is_hidden: false,
                is_name_implicit: false,
            },
            last_message: None,
            order,
            is_pinned: false,
            unread_count: unread,
            last_read_inbox_message_id: 0,
            last_read_outbox_message_id: 0,
            unread_mention_count: 0,
            unread_reaction_count: 0,
            notification_settings: tdlib_rs::types::ChatNotificationSettings::default(),
            draft_message: None,
        }
    }

    fn topics_page(topics: Vec<ForumTopic>, total: i32) -> ForumTopics {
        ForumTopics {
            total_count: total,
            topics,
            next_offset_date: 0,
            next_offset_message_id: 0,
            next_offset_forum_topic_id: 0,
        }
    }

    #[test]
    fn r_on_a_chat_marked_unread_asks_to_take_its_marker_too() {
        let mut app = test_app("mark-read-marker");
        let none = KeyModifiers::NONE;
        let chat_id = 7133;
        let chat = app.chats.add_local(chat_id, "Reminder", None);
        chat.marked_unread = true;
        chat.last_message = 11;
        app.focus = Focus::Chats;
        app.selected = Some(chat_id);

        press(&mut app, KeyCode::Char('R'), none);
        let confirm = app.confirm.as_ref().expect("the marker asks too");
        assert!(
            confirm
                .lines
                .iter()
                .any(|l| l == "Its unread marker goes too."),
            "{:?}",
            confirm.lines
        );
        press(&mut app, KeyCode::Char('n'), none);
        assert!(app.confirm.is_none());
        assert!(app.chats.get(chat_id).unwrap().marked_unread, "kept");

        // Agreed to: its ● goes at once, not when Telegram says so.
        press(&mut app, KeyCode::Char('R'), none);
        app.confirm.as_mut().unwrap().shown = Instant::now().checked_sub(CONFIRM_GRACE).unwrap();
        press(&mut app, KeyCode::Char('y'), none);
        assert!(!app.chats.get(chat_id).unwrap().marked_unread);
    }

    #[test]
    fn r_on_a_topic_reads_that_topic() {
        let mut app = test_app("mark-read-topic");
        let none = KeyModifiers::NONE;
        crate::demo::show_forum(&mut app);
        assert_eq!(app.focus, Focus::Topics);
        let chat_id = app.forum.as_ref().unwrap().chat_id;
        let mut topic = crate::topics::Topic::local(77, "Fresh", 0, 3, "unread things");
        topic.newest = 100;
        let forum = app.forum.as_mut().unwrap();
        forum.add_local(topic);
        forum.selected = Some(77);

        press(&mut app, KeyCode::Char('R'), none);
        let confirm = app.confirm.as_ref().expect("asks first");
        assert!(matches!(
            confirm.action,
            Confirmed::ReadChat {
                chat_id: id,
                topic: Some(77)
            } if id == chat_id
        ));
        assert!(confirm.lines.iter().any(|l| l == "Fresh"));
        press(&mut app, KeyCode::Esc, none);

        // Nothing unread says so, as for a chat.
        let read = app
            .forum
            .as_ref()
            .unwrap()
            .topics()
            .iter()
            .find(|t| t.unread == 0)
            .unwrap()
            .id;
        app.forum.as_mut().unwrap().selected = Some(read);
        press(&mut app, KeyCode::Char('R'), none);
        assert!(app.confirm.is_none());
        assert_eq!(app.status.as_deref(), Some("Nothing unread in it"));
    }

    #[test]
    fn i_in_a_public_group_you_are_not_in_asks_to_join_first() {
        let mut app = test_app("join");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        app.chats.add_local(chat_id, "Weekend Hike", None).peer = Some(Peer::Supergroup(77));
        app.chats.set_member(77, false);
        app.focus = Focus::Messages;
        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
        assert!(app.focus == Focus::Messages, "not writing yet");
        let confirm = app.confirm.as_ref().expect("asks");
        assert!(matches!(confirm.action, Confirmed::Join { chat_id: id, .. } if id == chat_id));
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);

        app.chats.set_member(77, true);
        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
        assert!(app.focus == Focus::Input, "once you're in");
    }

    #[test]
    fn j_joins_the_public_chat_you_are_viewing() {
        let mut app = test_app("jjoin");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        app.chats.add_local(chat_id, "Weekend Hike", None).peer = Some(Peer::Supergroup(77));
        app.chats.set_member(77, false);
        app.focus = Focus::Messages;
        press(&mut app, KeyCode::Char('J'), KeyModifiers::NONE);
        let confirm = app.confirm.as_ref().expect("asks");
        assert!(matches!(confirm.action, Confirmed::Join { chat_id: id, .. } if id == chat_id));
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);

        app.chats.set_member(77, true);
        press(&mut app, KeyCode::Char('J'), KeyModifiers::NONE);
        assert!(app.confirm.is_none(), "already in");
    }

    #[test]
    fn q_closes_the_chat_leaving_the_list() {
        let mut app = test_app("qclose");
        assert!(app.open.is_some());
        app.focus = Focus::Messages;
        press(&mut app, KeyCode::Char('Q'), KeyModifiers::NONE);
        assert!(app.open.is_none(), "nothing open on the right");
        assert!(app.focus == Focus::Chats);
        press(&mut app, KeyCode::Char('Q'), KeyModifiers::NONE);
    }

    #[test]
    fn a_shifted_letter_reported_as_shift_and_the_small_one_is_the_capital() {
        // Some terminals report Shift-q as `q` with a Shift modifier: the
        // capital it types is meant.
        let mut app = test_app("shiftletter");
        app.focus = Focus::Messages;
        press(&mut app, KeyCode::Char('q'), KeyModifiers::SHIFT);
        assert!(app.open.is_none(), "closed as Q closes");
        assert!(app.quit_deadline.is_none(), "not quit as q quits");

        // `й` sits on `q`: Shift-й is Q too, whichever layout is on.
        let mut app = test_app("shiftcyr");
        app.focus = Focus::Messages;
        press(&mut app, KeyCode::Char('й'), KeyModifiers::SHIFT);
        assert!(app.open.is_none(), "closed as Q closes");
        assert!(app.quit_deadline.is_none());
    }

    #[test]
    fn o_in_the_media_browser_shows_the_file_in_its_manager() {
        let mut app = test_app("mediao");
        let mut menu = crate::search::MediaMenu::new(
            "has:file".into(),
            crate::search::parse("has:file").unwrap(),
        );
        menu.rows = vec![crate::search::MediaRow {
            id: 1,
            label: "file".into(),
            sender: crate::messages::Sender::User(1),
            outgoing: false,
            date: 0,
            file_id: Some(42),
            downloaded: true,
            preview: None,
            round: false,
        }];
        app.media_menu = Some(menu);
        app.focus = Focus::Messages;
        press(&mut app, KeyCode::Char('O'), KeyModifiers::NONE);
        assert!(app.media_menu.is_some(), "the list stays");
        assert!(app.revealing.contains(&42), "downloading to show");
        assert_eq!(
            app.status.as_deref(),
            Some("Downloading to show in the file manager…")
        );
        let text = screen(&mut app).join("\n");
        assert!(text.contains("✓ file"), "on disk is marked: {text}");
    }

    #[test]
    fn a_y_typed_just_before_a_warning_came_up_does_not_answer_it() {
        let mut app = test_app("grace");
        let edit = Confirmed::Edit {
            chat_id: 0,
            id: -1,
            text: String::new(),
        };
        app.confirm = Some(Confirm::new("Edit?", vec![], edit));
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert!(app.confirm.is_some(), "too soon to count");
        let confirm = app.confirm.as_mut().unwrap();
        confirm.shown = Instant::now().checked_sub(CONFIRM_GRACE).unwrap();
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert!(
            app.confirm.is_none(),
            "answered once it has been up a moment"
        );
    }

    #[test]
    fn a_download_finishing_while_you_type_waits_for_enter_instead_of_asking() {
        let mut app = test_app("busy");
        let dir = std::env::temp_dir().join("tuigram-no-such-folder");
        let downloaded = |app: &mut App, name: &str| {
            app.opening.insert(77);
            let path = dir.join(name).to_string_lossy().into_owned();
            app.on_tg(TgEvent::Downloaded {
                file_id: 77,
                path: Some(path),
            });
        };
        app.focus = Focus::Input;
        downloaded(&mut app, "run me.sh");
        assert!(app.confirm.is_none(), "no popup over the composer");
        let status = app.status.clone().unwrap_or_default();
        assert!(status.contains("run me.sh downloaded"), "{status}");

        app.focus = Focus::Messages;
        // Not a safe type, so nothing is opened.
        downloaded(&mut app, "evil\u{202e}txt.sh");
        let title = &app
            .confirm
            .as_ref()
            .expect("asks when nothing else is up")
            .title;
        assert!(
            !title.contains('\u{202e}'),
            "the sender's name is cleaned: {title:?}"
        );
    }

    /// Types a `:` command and runs it.
    fn command(app: &mut App, name: &str) {
        press(app, KeyCode::Char(':'), KeyModifiers::NONE);
        for c in name.chars() {
            press(app, KeyCode::Char(c), KeyModifiers::NONE);
        }
        press(app, KeyCode::Enter, KeyModifiers::NONE);
    }

    #[test]
    fn poll_asks_for_its_question_answers_and_flags_and_sends_it() {
        crate::tg::quiet();
        let mut app = test_app("poll");
        let none = KeyModifiers::NONE;
        let at = |app: &App, step| {
            app.prompt
                .as_ref()
                .is_some_and(|p| p.kind == PromptKind::Poll(step))
        };
        let type_in = |app: &mut App, text: &str| {
            for c in text.chars() {
                press(app, KeyCode::Char(c), none);
            }
            press(app, KeyCode::Enter, none);
        };

        // Tab completes the command's name.
        press(&mut app, KeyCode::Char(':'), none);
        for c in "po".chars() {
            press(&mut app, KeyCode::Char(c), none);
        }
        press(&mut app, KeyCode::Tab, none);
        assert_eq!(app.prompt.as_ref().unwrap().query(), "poll");
        press(&mut app, KeyCode::Enter, none);
        assert!(at(&app, PollStep::Question));

        // An empty question stays, saying why.
        press(&mut app, KeyCode::Enter, none);
        assert_eq!(app.status.as_deref(), Some("A poll needs a question"));
        assert!(at(&app, PollStep::Question));

        type_in(&mut app, "Lunch?");
        assert!(at(&app, PollStep::Answer));

        // One answer isn't enough for the empty line that ends them.
        type_in(&mut app, "Pizza");
        press(&mut app, KeyCode::Enter, none);
        assert_eq!(
            app.status.as_deref(),
            Some("A poll takes at least 2 answers")
        );
        assert!(at(&app, PollStep::Answer));

        type_in(&mut app, "Sushi");
        press(&mut app, KeyCode::Enter, none);
        let Some(prompt) = app.prompt.as_ref() else {
            panic!("asking for the flags")
        };
        assert!(prompt.kind == PromptKind::Poll(PollStep::Flags));
        assert_eq!(prompt.query(), "a", "anonymous to start with");

        // A letter that isn't a flag stays, saying which are.
        press(&mut app, KeyCode::Char('x'), none);
        press(&mut app, KeyCode::Enter, none);
        assert_eq!(
            app.status.as_deref(),
            Some("Poll flags are only a (anonymous) and m (several answers)")
        );
        assert!(at(&app, PollStep::Flags));

        // Fixed, the flags as prefilled send it: anonymous, one answer.
        app.open.as_mut().unwrap().selected = Some(1);
        press(&mut app, KeyCode::Backspace, none);
        press(&mut app, KeyCode::Enter, none);
        assert!(app.prompt.is_none(), "sent: the wizard is done");
        assert!(app.status.is_none());
        assert_eq!(
            app.open.as_ref().unwrap().selected,
            None,
            "down to watch it arrive"
        );
    }

    #[test]
    fn poll_needs_a_chat_that_takes_polls() {
        let mut app = test_app("poll-secret");
        app.open = None;
        command(&mut app, "poll");
        assert_eq!(app.status.as_deref(), Some("Open a chat to make a poll in"));
        assert!(app.prompt.is_none());

        open_chardy(&mut app, Some(crate::secret::SecretState::Ready));
        command(&mut app, "poll");
        assert_eq!(
            app.status.as_deref(),
            Some("Polls can't be sent in secret chats")
        );
        assert!(app.prompt.is_none());

        // Telegram takes polls in a chat with one person only from a bot.
        open_chardy(&mut app, None);
        command(&mut app, "poll");
        assert_eq!(
            app.status.as_deref(),
            Some("Polls go to groups, channels, bots and Saved Messages")
        );
        assert!(app.prompt.is_none());
        app.chats.set_bot(2, true);
        command(&mut app, "poll");
        assert!(app.prompt.is_some(), "a bot takes one");

        // A channel you only read.
        app.prompt = None;
        let channel = app.chats.add_local(-10044, "News", None);
        channel.is_channel = true;
        channel.peer = Some(Peer::Supergroup(44));
        app.chats.set_read_only(44, true);
        app.open = Some(OpenChat::new(-10044));
        command(&mut app, "poll");
        assert_eq!(
            app.status.as_deref(),
            Some("Only the channel's admins post in it")
        );
        assert!(app.prompt.is_none());
        app.chats.set_read_only(44, false);
        command(&mut app, "poll");
        assert!(app.prompt.is_some(), "an admin's");
    }

    #[test]
    fn a_channel_is_posted_in_by_its_owner_and_admins_who_may() {
        use tdlib_rs::types::{ChatMemberStatusCreator, ChatMemberStatusMember};
        let owner = ChatMemberStatus::Creator(ChatMemberStatusCreator {
            custom_title: String::new(),
            is_anonymous: false,
            is_member: true,
        });
        assert!(posts_in_channel(&owner));
        let reader = ChatMemberStatus::Member(ChatMemberStatusMember {
            member_until_date: 0,
        });
        assert!(!posts_in_channel(&reader));
        assert!(!posts_in_channel(&ChatMemberStatus::Left));
    }

    #[test]
    fn a_scheduled_message_leaves_the_view_where_it_was() {
        crate::tg::quiet();
        let mut app = test_app("schedule-stay");
        let id = plain_message(&mut app);
        app.open.as_mut().unwrap().selected = Some(id);
        app.open.as_mut().unwrap().composer.insert_str("later");
        app.send(Some(i32::MAX));
        assert!(
            app.open.as_mut().unwrap().composer.is_empty(),
            "sent, to go out later"
        );
        assert_eq!(
            app.open.as_ref().unwrap().selected,
            Some(id),
            "nothing arrives to watch"
        );
        // Nothing on screen shows it, so the status bar says when.
        let status = app.status.as_deref().unwrap_or_default();
        assert!(
            status.starts_with("Scheduled for ") && status.contains("2038"),
            "{status}"
        );
    }

    #[test]
    fn schedule_needs_a_chat_that_isnt_secret() {
        let mut app = test_app("schedule-secret");
        open_chardy(&mut app, Some(crate::secret::SecretState::Ready));
        app.open.as_mut().unwrap().composer.insert_str("later");
        command(&mut app, "schedule");
        assert_eq!(
            app.status.as_deref(),
            Some("Messages can't be scheduled in secret chats")
        );
        assert!(app.prompt.is_none());
        assert_eq!(
            app.open.as_mut().unwrap().composer.lines(),
            ["later"],
            "kept"
        );
    }

    /// Message `id` of chat `chat_id`, yours, scheduled for `at`, or for
    /// when the person comes online with `None`.
    fn scheduled_message(chat_id: i64, id: i64, text: &str, at: Option<i32>) -> Message {
        use tdlib_rs::{enums, types};
        let mut message = tdlib_text(chat_id, id, text);
        message.is_outgoing = true;
        message.scheduling_state = Some(match at {
            Some(send_date) => {
                enums::MessageSchedulingState::SendAtDate(types::MessageSchedulingStateSendAtDate {
                    send_date,
                    repeat_period: 0,
                })
            }
            None => enums::MessageSchedulingState::SendWhenOnline,
        });
        message
    }

    /// TDLib answering the latest question of the `:scheduled` popup up
    /// with `messages` (id, text, when) of its chat.
    fn answer_scheduled(app: &mut App, messages: &[(i64, &str, Option<i32>)]) {
        let menu = app.scheduled_menu.as_ref().expect("the popup");
        let (chat_id, request) = (menu.chat_id, menu.request);
        let messages = (messages.iter())
            .map(|&(id, text, at)| scheduled_message(chat_id, id, text, at))
            .collect();
        app.on_tg(TgEvent::Scheduled {
            chat_id,
            request,
            messages: Ok(messages),
        });
    }

    /// An hour from now and three days from now, in unix time.
    fn soon_and_later() -> (i32, i32) {
        let now = chrono::Local::now().timestamp() as i32;
        (now + 3600, now + 3 * 86_400)
    }

    #[test]
    fn scheduled_lists_the_messages_waiting_soonest_first_with_when_each_goes() {
        let mut app = test_app("scheduled-list");
        let (soon, later) = soon_and_later();
        command(&mut app, "scheduled");
        assert!(
            screen(&mut app).iter().any(|r| r.contains("Loading…")),
            "until TDLib answers"
        );
        // The status bar hints only keys that do something now.
        let hints = |app: &mut App| screen_of(app, 160).last().unwrap().clone();
        assert!(hints(&mut app).contains("Esc close"));
        assert!(!hints(&mut app).contains("send it now"), "nothing to send");
        answer_scheduled(
            &mut app,
            &[
                (30, "in three days", Some(later)),
                (10, "once they're on", None),
                (20, "in an hour", Some(soon)),
            ],
        );
        let rows = screen(&mut app);
        let row = |text: &str| {
            (rows.iter().position(|r| r.contains(text)))
                .unwrap_or_else(|| panic!("{text} in {rows:#?}"))
        };
        assert!(rows.iter().any(|r| r.contains("Scheduled messages (3)")));
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let title = format!("{} · Scheduled", app.chats.title(chat_id).unwrap());
        assert!(
            rows.iter().any(|r| r.contains(&title)),
            "{title}: {rows:#?}"
        );
        assert!(row("in an hour") < row("in three days"));
        assert!(
            row("in three days") < row("once they're on"),
            "as Telegram lists them"
        );
        let at = |t| schedule::describe(t, &chrono::Local::now());
        assert!(rows[row("in an hour")].contains(&at(soon)));
        assert!(rows[row("in three days")].contains(&at(later)));
        assert!(rows[row("once they're on")].contains("when online"));
        assert!(rows[row("in an hour")].contains('▌'), "the cursor's first");
        assert!(hints(&mut app).contains("d cancel it"));

        // Every one went out.
        app.on_update(Update::NewMessage(tdlib_rs::types::UpdateNewMessage {
            message: scheduled_message(app.open.as_ref().unwrap().chat_id, 40, "new", None),
        }));
        answer_scheduled(&mut app, &[]);
        let rows = screen(&mut app);
        assert!(
            (rows.iter()).any(|r| r.contains("No messages are waiting to be sent here")),
            "{rows:#?}"
        );
        assert!(!rows.iter().any(|r| r.contains("in an hour")));
        assert!(!hints(&mut app).contains("d cancel it"));
    }

    #[test]
    fn a_scheduled_list_answering_another_question_is_dropped() {
        let mut app = test_app("scheduled-stale");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        command(&mut app, "scheduled");
        let first = app.scheduled_menu.as_ref().unwrap().request;
        // A message is scheduled elsewhere meanwhile: asked again.
        app.on_update(Update::NewMessage(tdlib_rs::types::UpdateNewMessage {
            message: scheduled_message(chat_id, 40, "new", None),
        }));
        let second = app.scheduled_menu.as_ref().unwrap().request;
        assert_ne!(first, second);
        let answer = |app: &mut App, chat_id: i64, request: u32| {
            let message = scheduled_message(chat_id, 40, "new", None);
            app.on_tg(TgEvent::Scheduled {
                chat_id,
                request,
                messages: Ok(vec![message]),
            });
            (app.scheduled_menu.as_ref()).is_some_and(|m| m.rows.is_some())
        };
        assert!(!answer(&mut app, chat_id, first), "an older question's");
        assert!(!answer(&mut app, chat_id + 1, second), "another chat's");
        assert!(answer(&mut app, chat_id, second));

        // Closed and opened again: the first popup's answer is stale.
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.scheduled_menu.is_none());
        command(&mut app, "scheduled");
        assert!(!answer(&mut app, chat_id, second));

        // A refusal says why only while it's awaited.
        let refuse = |app: &mut App, request: u32| {
            app.status = None;
            app.on_tg(TgEvent::Scheduled {
                chat_id,
                request,
                messages: Err("FLOOD_WAIT_3".into()),
            });
        };
        refuse(&mut app, second);
        assert_eq!(app.status, None, "an older question's");
        assert!(app.scheduled_menu.is_some());
        let latest = app.scheduled_menu.as_ref().unwrap().request;
        refuse(&mut app, latest);
        assert_eq!(
            app.status.as_deref(),
            Some("Couldn't list the scheduled messages: FLOOD_WAIT_3")
        );
        assert!(app.scheduled_menu.is_none());

        // With a list up, that stays, and its rows wait for a newer one.
        command(&mut app, "scheduled");
        answer_scheduled(&mut app, &[(10, "first", Some(soon_and_later().0))]);
        press(&mut app, KeyCode::Char('d'), KeyModifiers::NONE);
        assert!(app.confirm.is_some());
        app.ask_scheduled();
        let latest = app.scheduled_menu.as_ref().unwrap().request;
        refuse(&mut app, latest);
        assert!(app.status.as_deref().unwrap().ends_with("FLOOD_WAIT_3"));
        assert!(app.confirm.is_none(), "it may not hold any more");
        assert!(screen(&mut app).iter().any(|r| r.contains("first")));
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.confirm.is_none());
        let menu = app.scheduled_menu.as_ref().unwrap();
        assert!(menu.waiting && menu.request > latest, "asked for again");
        let loading = Some("The list is loading again: try in a moment");
        assert_eq!(app.status.as_deref(), loading);
        answer_scheduled(&mut app, &[(10, "first", Some(soon_and_later().0))]);
        assert_eq!(app.status, None, "it's in");
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.confirm.is_some());

        // Leaving the chat closes it.
        app.confirm = None;
        app.scheduled_menu = None;
        command(&mut app, "scheduled");
        app.close_message_popups();
        assert!(app.scheduled_menu.is_none());
    }

    #[test]
    fn d_asks_before_cancelling_the_scheduled_message_under_the_cursor() {
        let mut app = test_app("scheduled-cancel");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let (soon, later) = soon_and_later();
        command(&mut app, "scheduled");
        answer_scheduled(
            &mut app,
            &[(10, "first", Some(soon)), (20, "second", Some(later))],
        );
        press(&mut app, KeyCode::Char('j'), KeyModifiers::NONE);
        // One scheduled sooner comes in above it: the cursor stays on it.
        app.on_update(Update::NewMessage(tdlib_rs::types::UpdateNewMessage {
            message: scheduled_message(chat_id, 5, "sooner", Some(soon - 60)),
        }));
        answer_scheduled(
            &mut app,
            &[
                (5, "sooner", Some(soon - 60)),
                (10, "first", Some(soon)),
                (20, "second", Some(later)),
            ],
        );
        press(&mut app, KeyCode::Char('d'), KeyModifiers::NONE);
        let confirm = app.confirm.as_mut().expect("asks first");
        assert!(matches!(
            confirm.action,
            Confirmed::CancelScheduled { chat_id: c, ref row } if (c, row.id) == (chat_id, 20)
        ));
        assert_eq!(confirm.lines[0], "second", "names it");
        confirm.shown = Instant::now() - CONFIRM_GRACE;
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert!(app.confirm.is_none());
        assert_eq!(app.status, None, "still waiting, so not refused");
        assert!(app.scheduled_menu.is_some(), "the list stays up");

        // Sent before `y`: there's nothing left to cancel, or to ask about.
        press(&mut app, KeyCode::Char('d'), KeyModifiers::NONE);
        app.on_update(Update::DeleteMessages(
            tdlib_rs::types::UpdateDeleteMessages {
                chat_id,
                message_ids: vec![20],
                is_permanent: true,
                from_cache: false,
            },
        ));
        answer_scheduled(
            &mut app,
            &[(5, "sooner", Some(soon - 60)), (10, "first", Some(soon))],
        );
        assert!(app.confirm.is_none());
        assert_eq!(
            app.status.as_deref(),
            Some("That scheduled message was sent, cancelled or changed meanwhile")
        );
    }

    #[test]
    fn enter_asks_before_sending_the_scheduled_message_under_the_cursor_now() {
        let mut app = test_app("scheduled-send");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let (soon, later) = soon_and_later();
        command(&mut app, "scheduled");
        answer_scheduled(
            &mut app,
            &[(10, "first", Some(soon)), (20, "second", Some(later))],
        );
        press(&mut app, KeyCode::Char('G'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let confirm = app.confirm.as_mut().expect("asks first");
        assert!(matches!(
            confirm.action,
            Confirmed::SendScheduled { chat_id: c, ref row, .. } if (c, row.id) == (chat_id, 20)
        ));
        assert_eq!(confirm.lines[0], "second");
        confirm.shown = Instant::now() - CONFIRM_GRACE;
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert!(app.confirm.is_none());
        assert_eq!(
            app.status.as_deref(),
            Some("Sending…"),
            "still waiting, so sent"
        );
        // `n` sends nothing.
        press(&mut app, KeyCode::Char('g'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(matches!(
            app.confirm.as_ref().unwrap().action,
            Confirmed::SendScheduled { ref row, .. } if row.id == 10
        ));
        // Past its grace, or `y` would do nothing here either.
        app.confirm.as_mut().unwrap().shown = Instant::now() - CONFIRM_GRACE;
        press(&mut app, KeyCode::Char('n'), KeyModifiers::NONE);
        assert!(app.confirm.is_none());
        assert!(app.scheduled_menu.is_some());
        let sending: Vec<i64> = app.sending_scheduled.iter().map(|(_, s)| s.id).collect();
        assert_eq!(sending, [20], "only the one `y` answered");
    }

    #[test]
    fn the_scheduled_list_is_asked_again_when_telegram_changes_one_of_its_messages() {
        use tdlib_rs::types;
        let mut app = test_app("scheduled-updates");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let (soon, later) = soon_and_later();
        command(&mut app, "scheduled");
        answer_scheduled(
            &mut app,
            &[(10, "first", Some(soon)), (20, "second", Some(later))],
        );
        let asked = |app: &mut App, update: Update| {
            let before = app.scheduled_menu.as_ref().unwrap().request;
            app.on_update(update);
            app.scheduled_menu.as_ref().unwrap().request != before
        };
        let deleted = |chat_id, id| {
            Update::DeleteMessages(types::UpdateDeleteMessages {
                chat_id,
                message_ids: vec![id],
                is_permanent: true,
                from_cache: false,
            })
        };
        let edited = |id| {
            Update::MessageContent(types::UpdateMessageContent {
                chat_id,
                message_id: id,
                new_content: tdlib_text(chat_id, id, "edited").content,
            })
        };
        let new = |chat_id| {
            Update::NewMessage(types::UpdateNewMessage {
                message: scheduled_message(chat_id, 30, "new", Some(later)),
            })
        };
        assert!(!asked(&mut app, deleted(chat_id, 99)), "not one of them");
        assert!(!asked(&mut app, deleted(chat_id + 1, 10)), "another chat's");
        assert!(!asked(&mut app, new(chat_id + 1)));
        assert!(!asked(&mut app, edited(99)));
        assert!(asked(&mut app, edited(10)));
        assert!(asked(&mut app, new(chat_id)));
        // Sent: it's no longer listed, and the cursor is on the next one.
        assert!(asked(&mut app, deleted(chat_id, 10)));
        answer_scheduled(&mut app, &[(20, "second", Some(later))]);
        let menu = app.scheduled_menu.as_ref().unwrap();
        assert_eq!(menu.current().map(|s| s.id), Some(20));
        assert_eq!(menu.rows.as_ref().unwrap().len(), 1);
    }

    /// `:scheduled` up with "first" (10) and "second" (20), asked with
    /// `key` about the first, its `y` counting already.
    fn asked_about_the_first(tag: &str, key: KeyCode) -> (App, i64, i32) {
        let mut app = test_app(tag);
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let (soon, later) = soon_and_later();
        command(&mut app, "scheduled");
        answer_scheduled(
            &mut app,
            &[(10, "first", Some(soon)), (20, "second", Some(later))],
        );
        press(&mut app, key, KeyModifiers::NONE);
        app.confirm.as_mut().expect("asks first").shown = Instant::now() - CONFIRM_GRACE;
        (app, chat_id, soon)
    }

    #[test]
    fn a_confirm_about_a_scheduled_message_closes_once_that_message_changes() {
        use tdlib_rs::types;
        let deleted = |chat_id, is_permanent| {
            Update::DeleteMessages(types::UpdateDeleteMessages {
                chat_id,
                message_ids: vec![10],
                is_permanent,
                from_cache: false,
            })
        };
        for key in [KeyCode::Enter, KeyCode::Char('d')] {
            // Edited on the phone: `y` would send words never shown here.
            let (mut app, chat_id, _) = asked_about_the_first("scheduled-edited", key);
            app.on_update(Update::MessageContent(types::UpdateMessageContent {
                chat_id,
                message_id: 10,
                new_content: tdlib_text(chat_id, 10, "edited").content,
            }));
            assert!(app.confirm.is_none(), "before TDLib lists them again");
            assert!(app.status.as_deref().unwrap().contains("changed meanwhile"));
            assert!(app.scheduled_menu.is_some());

            // Sent, or moved to another time, which gives it another id.
            for is_permanent in [true, false] {
                let (mut app, chat_id, _) = asked_about_the_first("scheduled-gone", key);
                app.on_update(deleted(chat_id, is_permanent));
                assert!(app.confirm.is_none(), "permanent: {is_permanent}");
            }

            // The list says so first.
            let (mut app, _, soon) = asked_about_the_first("scheduled-listed", key);
            answer_scheduled(&mut app, &[(10, "other words", Some(soon))]);
            assert!(app.confirm.is_none());

            // Another message's news, or the same list again, leaves it up.
            let (mut app, chat_id, soon) = asked_about_the_first("scheduled-same", key);
            app.on_update(Update::MessageContent(types::UpdateMessageContent {
                chat_id,
                message_id: 20,
                new_content: tdlib_text(chat_id, 20, "edited").content,
            }));
            answer_scheduled(&mut app, &[(10, "first", Some(soon))]);
            assert!(app.confirm.is_some());

            // A list that can't be had closes it, saying only why.
            let request = app.scheduled_menu.as_ref().unwrap().request;
            app.on_tg(TgEvent::Scheduled {
                chat_id,
                request,
                messages: Err("FLOOD_WAIT_3".into()),
            });
            assert!(app.confirm.is_none());
            assert!(app.status.as_deref().unwrap().contains("FLOOD_WAIT_3"));
        }
    }

    #[test]
    fn a_confirm_about_a_scheduled_message_does_nothing_once_its_chat_is_left() {
        for key in [KeyCode::Enter, KeyCode::Char('d')] {
            let (mut app, ..) = asked_about_the_first("scheduled-left", key);
            app.close_message_popups();
            press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
            assert!(app.status.as_deref().unwrap().contains("changed meanwhile"));

            // Logging out takes it along.
            let (mut app, ..) = asked_about_the_first("scheduled-logout", key);
            app.forget_session();
            assert!(app.confirm.is_none() && app.scheduled_menu.is_none());
        }
    }

    #[test]
    fn a_scheduled_message_delivered_at_once_cant_be_cancelled_from_the_list() {
        // Its time had come by the time it reached Telegram.
        let delivered = |chat_id| {
            Update::MessageSendSucceeded(tdlib_rs::types::UpdateMessageSendSucceeded {
                message: tdlib_text(chat_id, 11, "first"),
                old_message_id: 10,
            })
        };
        let (mut app, chat_id, _) =
            asked_about_the_first("scheduled-delivered", KeyCode::Char('d'));
        app.on_update(delivered(chat_id));
        assert!(app.confirm.is_none(), "`y` would delete it for everyone");
        press(&mut app, KeyCode::Char('d'), KeyModifiers::NONE);
        assert!(app.confirm.is_none(), "nor asked about before the new list");

        // The same with a list from before, still naming its old id.
        let mut app = test_app("scheduled-delivered-early");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let (soon, _) = soon_and_later();
        command(&mut app, "scheduled");
        app.on_update(delivered(chat_id));
        answer_scheduled(&mut app, &[(10, "first", Some(soon))]);
        press(&mut app, KeyCode::Char('d'), KeyModifiers::NONE);
        assert!(app.confirm.is_none());
        answer_scheduled(&mut app, &[]);
        assert!(app.scheduled_menu.as_ref().unwrap().current().is_none());
    }

    #[test]
    fn a_scheduled_message_keeps_its_words_in_a_narrow_window() {
        let mut app = test_app("scheduled-narrow");
        let (_, later) = soon_and_later();
        command(&mut app, "scheduled");
        answer_scheduled(&mut app, &[(10, "remember the milk", Some(later))]);
        let when = schedule::describe(later, &chrono::Local::now());
        let find = |rows: &[String], text: &str| {
            (rows.iter().position(|r| r.contains(text)))
                .unwrap_or_else(|| panic!("{text} in {rows:#?}"))
        };
        let wide = screen_of(&mut app, 120);
        assert_eq!(find(&wide, &when), find(&wide, "remember the milk"));
        // Narrow enough for the shortest date, as "4 Jan 19:00".
        let narrow = screen_of(&mut app, 46);
        assert_eq!(find(&narrow, &when) + 1, find(&narrow, "remember the milk"));

        // A long name is cut, not what the popup is.
        let chat_id = app.open.as_ref().unwrap().chat_id;
        app.chats.add_local(chat_id, &"Long name ".repeat(12), None);
        find(&screen_of(&mut app, 120), "… · Scheduled messages (1)");
        find(&screen_of(&mut app, 50), "Long name Long … · ");
    }

    #[test]
    fn a_scheduled_message_being_sent_now_takes_no_keys_until_tdlib_answers() {
        let (mut app, chat_id, soon) = asked_about_the_first("scheduled-going", KeyCode::Enter);
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert_eq!(app.status.as_deref(), Some("Sending…"));
        // Even in a list asked for since, or with the popup opened again.
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        command(&mut app, "scheduled");
        answer_scheduled(&mut app, &[(10, "first", Some(soon))]);
        for key in [KeyCode::Char('d'), KeyCode::Enter] {
            press(&mut app, key, KeyModifiers::NONE);
            assert!(app.confirm.is_none(), "it's going out already");
            assert_eq!(app.status.as_deref(), Some("Sending…"));
        }
        // It couldn't go: once the list is in again, it can be tried again.
        app.on_tg(TgEvent::Error("no".into()));
        app.on_tg(TgEvent::ScheduledSent {
            chat_id,
            message_id: 10,
        });
        assert_eq!(app.status.as_deref(), Some("no"), "says why");
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.confirm.is_none(), "the list may be from before");
        assert_eq!(
            app.status.as_deref(),
            Some("The list is loading again: try in a moment"),
            "not that it went"
        );
        answer_scheduled(&mut app, &[(10, "first", Some(soon))]);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.confirm.is_some());
    }

    #[test]
    fn the_rest_of_a_scheduled_album_being_sent_now_takes_no_keys_either() {
        let mut app = test_app("scheduled-album-going");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let (soon, _) = soon_and_later();
        let photo = |id| {
            let mut message = scheduled_message(chat_id, id, "album", Some(soon));
            message.media_album_id = 7;
            message
        };
        command(&mut app, "scheduled");
        let other = scheduled_message(chat_id, 12, "other", Some(soon));
        answer_scheduled_with(&mut app, vec![photo(10), photo(11), other]);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        app.confirm.as_mut().unwrap().shown = Instant::now() - CONFIRM_GRACE;
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        // One more photo of it came since.
        app.ask_scheduled();
        let other = scheduled_message(chat_id, 13, "other", Some(soon));
        let album = vec![photo(10), photo(11), photo(12), other];
        answer_scheduled_with(&mut app, album);
        for _ in 0..2 {
            press(&mut app, KeyCode::Char('j'), KeyModifiers::NONE);
            press(&mut app, KeyCode::Char('d'), KeyModifiers::NONE);
            assert!(app.confirm.is_none(), "it goes with the first");
        }
        press(&mut app, KeyCode::Char('j'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('d'), KeyModifiers::NONE);
        assert!(app.confirm.is_some(), "the other one stays");

        // TDLib answered, but the list doesn't say yet what's left.
        app.confirm = None;
        app.on_tg(TgEvent::ScheduledSent {
            chat_id,
            message_id: 10,
        });
        press(&mut app, KeyCode::Char('k'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('d'), KeyModifiers::NONE);
        assert!(app.confirm.is_none());
        answer_scheduled_with(&mut app, vec![photo(11), photo(12)]);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        app.confirm.as_mut().expect("asks").shown = Instant::now() - CONFIRM_GRACE;
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);

        // With the popup opened again meanwhile, a list from before is dropped.
        app.scheduled_menu = None;
        command(&mut app, "scheduled");
        let before = app.scheduled_menu.as_ref().unwrap().request;
        let message_id = app.sending_scheduled[0].1.id;
        app.on_tg(TgEvent::ScheduledSent {
            chat_id,
            message_id,
        });
        assert_ne!(app.scheduled_menu.as_ref().unwrap().request, before);
    }

    #[test]
    fn sending_is_said_until_the_last_scheduled_message_went_and_forgotten_on_logout() {
        let (mut app, chat_id, _) = asked_about_the_first("scheduled-both-go", KeyCode::Enter);
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('j'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        app.confirm.as_mut().unwrap().shown = Instant::now() - CONFIRM_GRACE;
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        let sent = |message_id| TgEvent::ScheduledSent {
            chat_id,
            message_id,
        };
        app.on_tg(sent(10));
        assert_eq!(app.status.as_deref(), Some("Sending…"), "the second");
        app.on_tg(sent(20));
        assert_eq!(app.status, None);

        // Its answer would never come to the next account.
        let (mut app, ..) = asked_about_the_first("scheduled-all-went", KeyCode::Enter);
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert!(!app.sending_scheduled.is_empty());
        app.forget_session();
        assert!(app.sending_scheduled.is_empty());
    }

    #[test]
    fn y_waits_for_the_scheduled_list_only_to_send() {
        let (mut app, ..) = asked_about_the_first("scheduled-cancel-now", KeyCode::Char('d'));
        app.ask_scheduled();
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert!(app.confirm.is_none(), "cancelling deletes only the one");
        assert_eq!(app.status, None);

        let (mut app, _, soon) = asked_about_the_first("scheduled-send-wait", KeyCode::Enter);
        app.ask_scheduled();
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert!(app.confirm.is_some());
        answer_scheduled(&mut app, &[(10, "first", Some(soon))]);
        assert_eq!(app.status, None, "nothing to wait for now");
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert!(app.confirm.is_none(), "the list is in, and the same");
        assert_eq!(app.status.as_deref(), Some("Sending…"));
    }

    #[test]
    fn a_scheduled_message_getting_its_real_id_stays_the_one_asked_about() {
        let (mut app, chat_id, soon) =
            asked_about_the_first("scheduled-renumbered", KeyCode::Char('d'));
        app.on_update(Update::MessageSendSucceeded(
            tdlib_rs::types::UpdateMessageSendSucceeded {
                message: scheduled_message(chat_id, 11, "first", Some(soon)),
                old_message_id: 10,
            },
        ));
        let row = app.scheduled_menu.as_ref().unwrap().current().unwrap();
        assert_eq!(row.id, 11, "before TDLib lists them again");
        answer_scheduled(&mut app, &[(11, "first", Some(soon))]);
        assert!(app.confirm.is_some(), "the same message");
        app.status = None;
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert_eq!(app.status, None, "still waiting, so not refused");
    }

    /// The state of a message Telegram refused.
    fn refused_state() -> tdlib_rs::enums::MessageSendingState {
        use tdlib_rs::types;
        tdlib_rs::enums::MessageSendingState::Failed(types::MessageSendingStateFailed {
            error: types::Error {
                code: 400,
                message: "no".into(),
            },
            can_retry: false,
            need_another_sender: false,
            need_another_reply_quote: false,
            need_drop_reply: false,
            required_paid_message_star_count: 0,
            retry_after: 0.0,
        })
    }

    #[test]
    fn a_scheduled_message_telegram_refused_or_hasnt_yet_cant_be_sent_now() {
        use tdlib_rs::{enums::MessageSendingState, types};
        let mut app = test_app("scheduled-unsent");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let (soon, later) = soon_and_later();
        command(&mut app, "scheduled");
        let mut refused = scheduled_message(chat_id, 10, "refused", Some(soon));
        refused.sending_state = Some(refused_state());
        let mut on_its_way = scheduled_message(chat_id, 20, "on its way", Some(later));
        on_its_way.sending_state = Some(MessageSendingState::Pending(
            types::MessageSendingStatePending { sending_id: 0 },
        ));
        let request = app.scheduled_menu.as_ref().unwrap().request;
        app.on_tg(TgEvent::Scheduled {
            chat_id,
            request,
            messages: Ok(vec![refused, on_its_way]),
        });
        let rows = screen(&mut app);
        let row = rows.iter().find(|r| r.contains("refused")).unwrap();
        assert!(row.contains("not sent"), "it goes at no time: {row}");
        let row = rows.iter().find(|r| r.contains("on its way")).unwrap();
        assert!(!row.contains("not sent"), "{row}");
        for _ in 0..2 {
            app.status = None;
            press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            assert!(app.confirm.is_none(), "TDLib would refuse it");
            assert!(app.status.is_some(), "says why");
            // Either can still be taken off the list.
            press(&mut app, KeyCode::Char('d'), KeyModifiers::NONE);
            assert!(app.confirm.take().is_some());
            press(&mut app, KeyCode::Char('j'), KeyModifiers::NONE);
        }
    }

    /// The `:scheduled` popup up answered with `messages`, as TDLib does.
    fn answer_scheduled_with(app: &mut App, messages: Vec<Message>) {
        let menu = app.scheduled_menu.as_ref().expect("the popup");
        let (chat_id, request) = (menu.chat_id, menu.request);
        app.on_tg(TgEvent::Scheduled {
            chat_id,
            request,
            messages: Ok(messages),
        });
    }

    /// What `key` on the message under the cursor asks, in one line.
    fn scheduled_asks(app: &mut App, key: KeyCode) -> String {
        press(app, key, KeyModifiers::NONE);
        app.confirm.take().expect("asks").lines.join(" ")
    }

    #[test]
    fn sending_a_scheduled_message_now_says_what_else_goes_out_with_it() {
        use tdlib_rs::{enums::MessageOrigin, types};
        let mut app = test_app("scheduled-together");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let (soon, later) = soon_and_later();
        let in_album = |id| {
            let mut message = scheduled_message(chat_id, id, "album", Some(soon));
            message.media_album_id = 7;
            message
        };
        let forwarded = |id, at| {
            let mut message = scheduled_message(chat_id, id, "forwarded", Some(at));
            message.forward_info = Some(types::MessageForwardInfo {
                origin: MessageOrigin::HiddenUser(types::MessageOriginHiddenUser {
                    sender_name: "Bob".into(),
                }),
                date: 0,
                source: None,
                public_service_announcement_type: String::new(),
            });
            message
        };
        command(&mut app, "scheduled");
        let both = vec![in_album(10), in_album(11)];
        answer_scheduled_with(&mut app, both);
        assert!(scheduled_asks(&mut app, KeyCode::Enter).contains("of its album"));
        let mut refused = in_album(11);
        refused.sending_state = Some(refused_state());
        app.ask_scheduled();
        answer_scheduled_with(&mut app, vec![in_album(10), refused]);
        assert!(
            !scheduled_asks(&mut app, KeyCode::Enter).contains("of its album"),
            "one Telegram refused goes nowhere"
        );
        app.ask_scheduled();
        answer_scheduled_with(&mut app, vec![in_album(10), in_album(11)]);
        assert!(
            !scheduled_asks(&mut app, KeyCode::Char('d')).contains("of its album"),
            "only the one is deleted"
        );

        // One list, then Enter on its first message.
        let mut asks = |messages| {
            app.scheduled_menu = None;
            command(&mut app, "scheduled");
            answer_scheduled_with(&mut app, messages);
            let asks = scheduled_asks(&mut app, KeyCode::Enter);
            (
                asks.contains("of its album"),
                asks.contains("forwarded with it"),
            )
        };
        let plain = |id, at| scheduled_message(chat_id, id, "plain", Some(at));
        assert_eq!(asks(vec![in_album(10)]), (false, false), "the last left");
        let alone = vec![plain(10, soon), plain(11, soon)];
        assert_eq!(asks(alone), (false, false));

        // Telegram sends what was forwarded together, too.
        let together = vec![forwarded(10, soon), forwarded(11, soon)];
        assert_eq!(asks(together), (false, true));
        let apart = vec![forwarded(10, soon), forwarded(11, later)];
        assert_eq!(asks(apart), (false, false));
        let forwarded_album = |id| {
            let mut message = forwarded(id, soon);
            message.media_album_id = 7;
            message
        };
        let album = vec![forwarded_album(10), forwarded_album(11)];
        assert_eq!(asks(album), (true, false), "nothing but the album");
        let mixed = vec![
            forwarded_album(10),
            forwarded_album(11),
            forwarded(12, soon),
        ];
        assert_eq!(asks(mixed), (true, true));
    }

    #[test]
    fn a_confirm_closes_once_more_would_go_out_than_it_said() {
        let mut app = test_app("scheduled-more");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let (soon, _) = soon_and_later();
        let photo = |id| {
            let mut message = scheduled_message(chat_id, id, "album", Some(soon));
            message.media_album_id = 7;
            message
        };
        // An album scheduled on the phone comes a photo at a time.
        let lists_both_after = |app: &mut App, key| {
            app.scheduled_menu = None;
            command(app, "scheduled");
            answer_scheduled_with(app, vec![photo(10)]);
            press(app, key, KeyModifiers::NONE);
            assert!(app.confirm.is_some());
            app.on_update(Update::NewMessage(tdlib_rs::types::UpdateNewMessage {
                message: photo(11),
            }));
            if key == KeyCode::Enter {
                // Its photos may be more than the list has yet.
                app.confirm.as_mut().unwrap().shown = Instant::now() - CONFIRM_GRACE;
                app.status = None;
                press(app, KeyCode::Char('y'), KeyModifiers::NONE);
                assert!(app.confirm.is_some(), "not sent before the list is in");
                assert!(app.status.is_some(), "says why");
            }
            answer_scheduled_with(app, vec![photo(10), photo(11)]);
            app.confirm.take().is_some()
        };
        assert!(
            !lists_both_after(&mut app, KeyCode::Enter),
            "both would go out"
        );
        assert_eq!(
            app.status.as_deref(),
            Some("More would go out with it now: press Enter again")
        );
        assert!(
            lists_both_after(&mut app, KeyCode::Char('d')),
            "only one is deleted"
        );

        // Fewer than it said is no surprise.
        app.scheduled_menu = None;
        command(&mut app, "scheduled");
        answer_scheduled_with(&mut app, vec![photo(10), photo(11)]);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        app.ask_scheduled();
        answer_scheduled_with(&mut app, vec![photo(10)]);
        assert!(app.confirm.is_some());
    }

    #[test]
    fn a_scheduled_message_that_repeats_says_so_in_the_list_and_when_asked_about() {
        use tdlib_rs::{enums::MessageSchedulingState, types};
        let mut app = test_app("scheduled-repeats");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let (soon, later) = soon_and_later();
        let mut daily = scheduled_message(chat_id, 10, "daily", Some(soon));
        daily.scheduling_state = Some(MessageSchedulingState::SendAtDate(
            types::MessageSchedulingStateSendAtDate {
                send_date: soon,
                repeat_period: 86_400,
            },
        ));
        command(&mut app, "scheduled");
        let once = scheduled_message(chat_id, 20, "once", Some(later));
        answer_scheduled_with(&mut app, vec![daily, once]);
        let rows = screen(&mut app);
        let row = |text: &str| rows.iter().find(|r| r.contains(text)).unwrap();
        assert!(row("daily").contains("repeating"));
        assert!(!row("once").contains("repeating"));
        let asks = scheduled_asks(&mut app, KeyCode::Enter);
        assert!(asks.contains("repeating") && asks.contains("schedules the next one"));
        assert!(scheduled_asks(&mut app, KeyCode::Char('d')).contains("every later one"));
        press(&mut app, KeyCode::Char('j'), KeyModifiers::NONE);
        assert!(!scheduled_asks(&mut app, KeyCode::Char('d')).contains("every later one"));
        assert!(!scheduled_asks(&mut app, KeyCode::Enter).contains("schedules the next one"));
    }

    #[test]
    fn a_scheduled_message_that_changed_cant_be_acted_on_until_its_listed_again() {
        use tdlib_rs::types;
        let edited = |chat_id| {
            Update::MessageContent(types::UpdateMessageContent {
                chat_id,
                message_id: 10,
                new_content: tdlib_text(chat_id, 10, "edited").content,
            })
        };
        let request = |app: &App| app.scheduled_menu.as_ref().unwrap().request;
        let mut app = test_app("scheduled-old-rows");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let (soon, later) = soon_and_later();
        command(&mut app, "scheduled");
        // The edit overtakes an answer from before it.
        let first = request(&app);
        app.on_update(edited(chat_id));
        assert_eq!(request(&app), first, "it may not be a scheduled one");
        let rows = [(10, "old words", Some(soon)), (20, "other", Some(later))];
        answer_scheduled(&mut app, &rows);
        assert_ne!(request(&app), first, "asked again");
        for key in [KeyCode::Enter, KeyCode::Char('d')] {
            app.status = None;
            press(&mut app, key, KeyModifiers::NONE);
            assert!(app.confirm.is_none(), "its words are the old ones");
            assert!(app.status.is_some(), "says why");
        }
        // The rest of the list is as it was.
        press(&mut app, KeyCode::Char('j'), KeyModifiers::NONE);
        assert!(scheduled_asks(&mut app, KeyCode::Enter).contains("other"));
        press(&mut app, KeyCode::Char('k'), KeyModifiers::NONE);

        let rows = [(10, "edited", Some(soon)), (20, "other", Some(later))];
        let second = request(&app);
        answer_scheduled(&mut app, &rows);
        assert_eq!(request(&app), second, "nothing more to ask");
        assert!(scheduled_asks(&mut app, KeyCode::Enter).contains("edited"));

        // Edited again with the list up.
        app.on_update(edited(chat_id));
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.confirm.is_none());
        answer_scheduled(&mut app, &rows);
        assert!(scheduled_asks(&mut app, KeyCode::Enter).contains("edited"));
    }

    #[test]
    fn the_keys_of_a_cancel_confirm_dont_both_say_cancel() {
        for language in [lang::Lang::En, lang::Lang::Ru, lang::Lang::Vi] {
            let (app, ..) = asked_about_the_first("scheduled-verb", KeyCode::Char('d'));
            lang::set(language);
            let yes = app.confirm.as_ref().unwrap().action.verb();
            let no = lang::t("cancel");
            assert!(!yes.starts_with(no), "`y` {yes} · `Esc` {no}");
        }
        lang::set(lang::Lang::En);
    }

    #[test]
    fn ctrl_d_moves_down_the_scheduled_list_and_cancels_nothing() {
        let mut app = test_app("scheduled-half-page");
        let (soon, later) = soon_and_later();
        command(&mut app, "scheduled");
        answer_scheduled(
            &mut app,
            &[(10, "first", Some(soon)), (20, "second", Some(later))],
        );
        press(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL);
        assert!(app.confirm.is_none());
        let at = |app: &App| app.scheduled_menu.as_ref().unwrap().current().unwrap().id;
        assert_eq!(at(&app), 20);
        press(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(at(&app), 10);
    }

    #[test]
    fn scheduled_in_a_forum_topic_lists_the_whole_forums() {
        use tdlib_rs::{enums, types};
        let mut app = test_app("scheduled-topic");
        app.open.as_mut().unwrap().topic = Some(5);
        let chat_id = app.open.as_ref().unwrap().chat_id;
        app.forum = Some(Forum::new(chat_id));
        app.chats.add_local(chat_id, "Rustaceans", None).peer = Some(Peer::Supergroup(5));
        app.chats.set_forum(5, true);
        command(&mut app, "scheduled");
        // TDLib says General for every one Telegram has, whatever its topic,
        // and the topic only of one still on its way.
        let in_topic = |id, forum_topic_id| {
            let mut message = scheduled_message(chat_id, id, "hi", None);
            let topic = types::MessageTopicForum { forum_topic_id };
            message.topic_id = Some(enums::MessageTopic::Forum(topic));
            message
        };
        let listed = |app: &App| -> Vec<i64> {
            let rows = app.scheduled_menu.as_ref().unwrap().rows.as_ref().unwrap();
            rows.iter().map(|s| s.id).collect()
        };
        let all = || vec![in_topic(1, 1), in_topic(2, 5), in_topic(3, 6)];
        answer_scheduled_with(&mut app, all());
        assert_eq!(listed(&app), [1, 2, 3]);
        let title = format!("{} · Scheduled", app.chats.title(chat_id).unwrap());
        assert!(screen(&mut app).iter().any(|r| r.contains(&title)));
        for key in [KeyCode::Enter, KeyCode::Char('d')] {
            assert!(scheduled_asks(&mut app, key).contains("any topic"));
        }

        // The same from its topics, with none open.
        app.scheduled_menu = None;
        let open = app.open.take();
        app.focus = Focus::Topics;
        command(&mut app, "scheduled");
        answer_scheduled_with(&mut app, all());
        assert_eq!(listed(&app), [1, 2, 3]);
        assert!(screen(&mut app).iter().any(|r| r.contains(&title)));
        assert!(scheduled_asks(&mut app, KeyCode::Enter).contains("any topic"));

        // So does a group given topics while it's open, one without doesn't.
        (app.open, app.forum) = (open, None);
        assert!(scheduled_asks(&mut app, KeyCode::Enter).contains("any topic"));
        app.chats.set_forum(5, false);
        assert!(!scheduled_asks(&mut app, KeyCode::Enter).contains("any topic"));
    }

    #[test]
    fn the_scheduled_popup_names_its_keys_and_says_its_empty_in_a_narrow_window() {
        let mut app = test_app("scheduled-narrow-keys");
        let (soon, _) = soon_and_later();
        command(&mut app, "scheduled");
        answer_scheduled(&mut app, &[(10, "first", Some(soon))]);
        let has = |app: &mut App, width, text: &str| {
            let rows = screen_of(app, width);
            // Not the status bar, which has hints of its own.
            rows[..rows.len() - 1].iter().any(|r| r.contains(text))
        };
        assert!(has(&mut app, 120, "Enter send now · d cancel · Esc close"));
        assert!(has(&mut app, 50, "Enter · d · Esc"));
        app.ask_scheduled();
        answer_scheduled(&mut app, &[]);
        assert!(has(
            &mut app,
            120,
            "No messages are waiting to be sent here"
        ));
        assert!(has(&mut app, 50, "sent here"), "wrapped, not cut");
    }

    #[test]
    fn scheduled_is_refused_in_a_secret_chat_and_in_comments() {
        let mut app = test_app("scheduled-secret");
        open_chardy(&mut app, Some(crate::secret::SecretState::Ready));
        command(&mut app, "scheduled");
        assert_eq!(
            app.status.as_deref(),
            Some("Messages can't be scheduled in secret chats")
        );
        assert!(app.scheduled_menu.is_none());

        let mut app = test_app("scheduled-comments");
        app.focus = Focus::Comments;
        app.comments = Some(crate::comments::Comments::new((-100, 7), true));
        command(&mut app, "scheduled");
        assert_eq!(
            app.status.as_deref(),
            Some(":scheduled is for the chat, not its comments")
        );
        assert!(app.scheduled_menu.is_none());
    }

    #[test]
    fn scheduled_is_refused_in_a_channel_you_only_read() {
        let mut app = test_app("scheduled-channel");
        app.chats.add_local(-10044, "News", None).peer = Some(Peer::Supergroup(44));
        app.chats.set_read_only(44, true);
        app.open = Some(OpenChat::new(-10044));
        command(&mut app, "scheduled");
        assert_eq!(
            app.status.as_deref(),
            Some("Only the channel's admins post in it")
        );
        assert!(app.scheduled_menu.is_none());

        // An admin's is listed.
        app.chats.set_read_only(44, false);
        command(&mut app, "scheduled");
        assert!(app.scheduled_menu.is_some());
    }

    /// Adds a chat with Chardy, user 2: a plain one with id 500, or with
    /// id 600 a secret one in `state`, and selects it in the list.
    fn chat_with_chardy(app: &mut App, secret: Option<crate::secret::SecretState>) -> i64 {
        let chat_id = if secret.is_some() { 600 } else { 500 };
        let chat = app.chats.add_local(chat_id, "Chardy", None);
        (chat.is_private, chat.peer) = (true, Some(Peer::User(2)));
        if let Some(state) = secret {
            chat.secret_id = Some(9);
            let secret = Secret {
                user_id: 2,
                state,
                outbound: true,
                key_hash: Vec::new(),
            };
            app.chats.set_secret(9, secret);
        }
        app.users.insert(2, "Chardy".into());
        app.chats.refresh();
        app.focus = Focus::Chats;
        app.selected = Some(chat_id);
        chat_id
    }

    #[test]
    fn a_lone_die_rolls_where_telegram_takes_one_and_goes_as_text_elsewhere() {
        use crate::secret::SecretState;
        use tdlib_rs::types;
        let mut app = test_app("dice-send");
        let chardy = chat_with_chardy(&mut app, None);
        for (written, rolls) in [
            ("🎲", true),
            ("🎲\u{fe0f}", true),
            ("🎲🎲", false),
            ("🎲 ok", false),
            ("**🎲**", false),
            ("🎯", false),
            ("hi", false),
        ] {
            assert_eq!(app.rolls_die(chardy, written), rolls, "{written:?}");
        }
        let secret = chat_with_chardy(&mut app, Some(SecretState::Ready));
        assert!(!app.rolls_die(secret, "🎲"), "a secret chat's stays text");

        // A group can keep stickers, GIFs and dice from its members.
        let group = 700;
        app.chats.add_local(group, "Hiking", None).peer = Some(Peer::Supergroup(9));
        assert!(app.rolls_die(group, "🎲"));
        let permissions = |extras| {
            Update::ChatPermissions(types::UpdateChatPermissions {
                chat_id: group,
                permissions: types::ChatPermissions {
                    can_send_basic_messages: true,
                    can_send_other_messages: extras,
                    ..Default::default()
                },
            })
        };
        app.on_update(permissions(false));
        assert!(!app.rolls_die(group, "🎲"));
        let status = |status| {
            Update::Supergroup(types::UpdateSupergroup {
                supergroup: types::Supergroup {
                    id: 9,
                    usernames: None,
                    date: 0,
                    status,
                    member_count: 3,
                    boost_level: 0,
                    has_automatic_translation: false,
                    has_linked_chat: false,
                    has_location: false,
                    sign_messages: false,
                    show_message_sender: false,
                    join_to_send_messages: false,
                    join_by_request: false,
                    is_slow_mode_enabled: false,
                    is_channel: false,
                    is_broadcast_group: false,
                    is_forum: false,
                    is_direct_messages_group: false,
                    is_administered_direct_messages_group: false,
                    verification_status: None,
                    has_direct_messages_group: false,
                    has_forum_tabs: false,
                    restriction_info: None,
                    paid_message_star_count: 0,
                    active_story_state: None,
                },
            })
        };
        let admin = ChatMemberStatus::Administrator(Default::default());
        app.on_update(status(admin));
        assert!(app.rolls_die(group, "🎲"), "not from its admins");
        app.on_update(status(ChatMemberStatus::Member(Default::default())));
        assert!(!app.rolls_die(group, "🎲"));
        // Or from you alone.
        app.on_update(permissions(true));
        assert!(app.rolls_die(group, "🎲"));
        let restricted = ChatMemberStatus::Restricted(types::ChatMemberStatusRestricted {
            is_member: true,
            permissions: types::ChatPermissions {
                can_send_basic_messages: true,
                ..Default::default()
            },
            ..Default::default()
        });
        app.on_update(status(restricted));
        assert!(!app.rolls_die(group, "🎲"));

        // A basic group's owner sends them whatever members may.
        let basic = 701;
        app.chats.add_local(basic, "Family", None).peer = Some(Peer::BasicGroup(5));
        app.chats
            .set_permissions(basic, &types::ChatPermissions::default());
        assert!(!app.rolls_die(basic, "🎲"));
        app.on_update(Update::BasicGroup(types::UpdateBasicGroup {
            basic_group: types::BasicGroup {
                id: 5,
                member_count: 3,
                status: ChatMemberStatus::Creator(Default::default()),
                is_active: true,
                upgraded_to_supergroup_id: 0,
            },
        }));
        assert!(app.rolls_die(basic, "🎲"));
    }

    #[test]
    fn r_wont_read_a_secret_chat_from_the_list() {
        let mut app = test_app("mark-read-secret");
        let chat_id = 600;
        let chat = app.chats.add_local(chat_id, "Chardy", None);
        (chat.unread, chat.last_message, chat.secret_id) = (10, 42, Some(9));
        let secret = Secret {
            user_id: 2,
            state: crate::secret::SecretState::Ready,
            outbound: true,
            key_hash: Vec::new(),
        };
        app.chats.set_secret(9, secret);
        app.chats.refresh();
        app.focus = Focus::Chats;
        app.selected = Some(chat_id);
        press(&mut app, KeyCode::Char('R'), KeyModifiers::NONE);
        assert!(app.confirm.is_none(), "its timers would start unseen");
        assert_eq!(app.status.as_deref(), Some("Open a secret chat to read it"));
    }

    /// [`chat_with_chardy`], open: `:key` and `:timer` are about the open
    /// chat, whatever the list's cursor is on.
    fn open_chardy(app: &mut App, secret: Option<crate::secret::SecretState>) -> i64 {
        let chat_id = chat_with_chardy(app, secret);
        app.open = Some(OpenChat::new(chat_id));
        app.selected = None;
        chat_id
    }

    #[test]
    fn secret_asks_before_starting_a_secret_chat_with_a_person_only() {
        let mut app = test_app("secret-start");
        chat_with_chardy(&mut app, None);
        command(&mut app, "secret");
        let confirm = app.confirm.take().expect("asks");
        assert!(matches!(
            &confirm.action,
            Confirmed::StartSecret { user_id: 2, with } if with == "Chardy"
        ));

        app.chats.set_bot(2, true);
        command(&mut app, "secret");
        assert!(app.confirm.is_none());
        assert_eq!(app.status.as_deref(), Some("Bots can't be in secret chats"));

        // The open chat is a group.
        app.focus = Focus::Messages;
        command(&mut app, "secret");
        assert!(app.confirm.is_none());
        let status = app.status.clone().unwrap_or_default();
        assert!(status.starts_with("Open a chat with someone"), "{status}");
    }

    #[test]
    fn leave_in_a_secret_chat_asks_to_end_it() {
        let mut app = test_app("secret-leave");
        let chat_id = chat_with_chardy(&mut app, Some(crate::secret::SecretState::Ready));
        command(&mut app, "leave");
        let confirm = app.confirm.as_ref().expect("asks");
        assert_eq!(confirm.title, "End this secret chat?");
        assert!(matches!(
            confirm.action,
            Confirmed::EndSecret { chat_id: id, secret_id: 9 } if id == chat_id
        ));
    }

    #[test]
    fn ending_a_secret_chat_forgets_its_draft() {
        crate::tg::quiet();
        let mut app = test_app("secret-end-draft");
        let chat_id = open_chardy(&mut app, Some(crate::secret::SecretState::Ready));
        app.chats
            .keep_draft(chat_id, Draft::new("meet at noon", None));
        app.open
            .as_mut()
            .unwrap()
            .composer
            .insert_str("meet at noon");
        app.open.as_mut().unwrap().draft = ("meet at noon".into(), None);
        app.focus = Focus::Messages;
        command(&mut app, "leave");
        let confirm = app.confirm.as_mut().expect("asks");
        confirm.shown = Instant::now().checked_sub(CONFIRM_GRACE).unwrap();
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert!(app.confirm.is_none());
        assert!(app.chats.draft(chat_id).is_none());
        assert_eq!(app.open.as_mut().unwrap().composer.lines(), [""]);
        assert!(app.draft_to_keep().is_none(), "leaving keeps nothing");
    }

    #[test]
    fn timer_lists_the_timers_with_the_cursor_on_the_chats_own() {
        use crate::secret::SecretState;
        let mut app = test_app("secret-timer");
        let chat_id = open_chardy(&mut app, Some(SecretState::Pending));
        command(&mut app, "timer");
        assert!(app.timer_menu.is_none(), "not until they accept it");
        assert_eq!(
            app.status.as_deref(),
            Some("Waiting for Chardy to come online")
        );

        open_chardy(&mut app, Some(SecretState::Ready));
        app.chats.set_auto_delete(chat_id, 30);
        command(&mut app, "timer");
        let at_30 = crate::secret::TIMERS.iter().position(|&t| t == 30).unwrap();
        assert_eq!(app.timer_menu.as_ref().map(|m| m.selected), Some(at_30));
        let rows = screen(&mut app).join("\n");
        assert!(rows.contains("Self-destruct timer · Chardy"), "{rows}");
        assert!(rows.contains("● 30 seconds"), "{rows}");
        press(&mut app, KeyCode::Char('j'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('k'), KeyModifiers::NONE);
        // The timer it has already: nothing to send.
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.timer_menu.is_none());

        // Not in a chat that isn't secret, even with the list's cursor on
        // a secret one.
        open_chardy(&mut app, None);
        app.focus = Focus::Chats;
        app.selected = Some(chat_id);
        command(&mut app, "timer");
        assert!(app.timer_menu.is_none());
    }

    #[test]
    fn key_shows_the_secret_chats_key_once_there_is_one() {
        use crate::secret::SecretState;
        let mut app = test_app("secret-key");
        open_chardy(&mut app, Some(SecretState::Pending));
        command(&mut app, "key");
        assert!(app.key_view.is_none());
        assert_eq!(
            app.status.as_deref(),
            Some("The key is made once Chardy accepts the secret chat")
        );

        let key = Secret {
            user_id: 2,
            state: SecretState::Ready,
            outbound: true,
            key_hash: (0..36).collect(),
        };
        app.chats.set_secret(9, key);
        command(&mut app, "key");
        assert!(app.key_view.is_some());
        let rows = screen(&mut app).join("\n");
        assert!(rows.contains("Encryption key · Chardy"), "{rows}");
        assert!(rows.contains("00 01 02 03  04 05 06 07"), "{rows}");
        assert!(rows.contains("If Chardy sees the same picture"), "{rows}");
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.key_view.is_none());
    }

    #[test]
    fn a_secret_chat_takes_no_message_until_accepted_and_none_forwarded_from_it() {
        use crate::secret::SecretState;
        let mut app = test_app("secret-write");
        let chat_id = chat_with_chardy(&mut app, Some(SecretState::Pending));
        let mut open = OpenChat::new(chat_id);
        let id = app
            .open
            .as_ref()
            .unwrap()
            .messages
            .keys()
            .copied()
            .next()
            .unwrap();
        let msg = app.open.as_mut().unwrap().messages.remove(&id).unwrap();
        open.messages.insert(id, msg);
        app.open = Some(open);
        app.focus = Focus::Messages;
        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
        assert!(app.focus == Focus::Messages, "stays in Normal mode");
        assert_eq!(
            app.status.as_deref(),
            Some("Waiting for Chardy to come online")
        );

        chat_with_chardy(&mut app, Some(SecretState::Closed));
        app.focus = Focus::Messages;
        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
        assert_eq!(app.status.as_deref(), Some("This secret chat has ended"));

        press(&mut app, KeyCode::Char('f'), KeyModifiers::NONE);
        assert!(app.picker.is_none());
        assert_eq!(
            app.status.as_deref(),
            Some("Messages in secret chats can't be forwarded")
        );
    }

    /// Makes the cursor's message someone else's video message, file 50, in
    /// a terminal speaking kitty's protocol, where they play.
    fn video_message(app: &mut App) -> (i64, i64) {
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ratatui_image::picker::ProtocolType::Kitty);
        app.images = Images::new(picker, unbounded_channel().0);
        app.set_over_ssh(false);
        let id = plain_message(app);
        let open = app.open.as_mut().unwrap();
        let msg = open.messages.get_mut(&id).unwrap();
        msg.outgoing = false;
        msg.links.clear();
        msg.unplayed = true;
        msg.preview = Some(crate::messages::Preview {
            file_id: 51,
            width: 240,
            height: 240,
            thumbnail: None,
            look: crate::messages::Look::Photo,
        });
        msg.file = Some(MediaFile {
            id: 50,
            label: "Video message".into(),
            photo: false,
            downloaded: false,
        });
        msg.video = Some(crate::video::Note {
            file_id: 50,
            size: 1000,
            duration: 5,
            length: 240,
        });
        (open.chat_id, id)
    }

    /// A WebM video sticker on the message under the cursor.
    fn video_sticker_message(app: &mut App) -> (i64, i64) {
        let (chat_id, id) = video_message(app);
        let msg = app.open.as_mut().unwrap().messages.get_mut(&id).unwrap();
        msg.video = None;
        msg.preview.as_mut().unwrap().look = crate::messages::Look::Sticker;
        msg.video_sticker = Some(50);
        (chat_id, id)
    }

    #[test]
    fn space_and_z_leave_a_video_sticker_to_the_cursor() {
        let mut app = test_app("sticker-keys");
        app.focus = Focus::Messages;
        let (chat_id, id) = video_sticker_message(&mut app);
        app.update_sticker_focus();
        let sticker = app.inline_video.as_ref().unwrap();
        assert!(sticker.is_on(chat_id, id) && !sticker.plays_note(chat_id, id));
        press(&mut app, KeyCode::Char('z'), KeyModifiers::NONE);
        assert!(!app.inline_video.as_ref().unwrap().medium(), "not zoomed");
        press(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        assert!(app.inline_video.as_ref().unwrap().is_sticker(), "still it");
    }

    #[test]
    fn a_video_message_played_out_gives_way_to_a_sticker_under_the_cursor() {
        let mut app = test_app("sticker-after-note");
        app.focus = Focus::Messages;
        let (chat_id, id) = video_message(&mut app);
        let note = |app: &App| {
            let msg = &app.open.as_ref().unwrap().messages[&id];
            let tx = app.video_tx.clone();
            Inline::of(chat_id, id + 100, msg, tx, false, None, &app.colors).unwrap()
        };
        let (downloading, mut played) = (note(&app), note(&app));
        video_sticker_message(&mut app);

        // Space was pressed on it: its download is under way.
        app.inline_video = Some(downloading);
        app.update_sticker_focus();
        assert!(
            !app.inline_video.as_ref().unwrap().is_sticker(),
            "untouched"
        );

        played.play_out_for_test();
        app.inline_video = Some(played);
        app.update_sticker_focus();
        assert!(
            app.inline_video.as_ref().unwrap().is_sticker(),
            "the cursor's sticker plays"
        );
    }

    #[test]
    fn a_video_sticker_plays_while_the_cursor_is_on_it() {
        let mut app = test_app("sticker-focus");
        app.focus = Focus::Messages;
        let (_, id) = video_sticker_message(&mut app);
        app.update_sticker_focus();
        assert!(app.inline_video.is_some(), "downloading to play");
        assert!(app.inline_video.as_ref().unwrap().is_sticker());

        // The same message keeps the same player.
        app.update_sticker_focus();
        assert!(app.inline_video.is_some(), "not restarted");

        // The cursor moving on stops it.
        app.open
            .as_mut()
            .unwrap()
            .messages
            .get_mut(&id)
            .unwrap()
            .video_sticker = None;
        app.update_sticker_focus();
        assert!(app.inline_video.is_none(), "left behind");
    }

    #[test]
    fn tmux_is_asked_for_its_client_once_a_burst_of_resizes_settles() {
        let mut app = test_app("tmux-settle");
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ratatui_image::picker::ProtocolType::Kitty);
        app.images = Images::new(picker, unbounded_channel().0);
        app.in_tmux = false;
        app.on_terminal_event(Event::Resize(100, 40));
        assert!(app.tmux_check_at.is_none(), "not in tmux");

        app.in_tmux = true;
        app.on_terminal_event(Event::Resize(100, 40));
        let first = app.tmux_check_at.unwrap();
        assert!(first > Instant::now(), "not on the resize itself");
        std::thread::sleep(Duration::from_millis(2));
        app.on_terminal_event(Event::Resize(101, 40));
        assert!(app.tmux_check_at.unwrap() > first, "put off by the next");

        // A terminal of the pane's size attaching resizes nothing, but its
        // window says it has focus.
        app.tmux_check_at = None;
        app.on_terminal_event(Event::FocusGained);
        assert!(app.tmux_check_at.is_some(), "asked on focus too");

        // Its window maybe hidden: who still shows it is noted at once, as
        // what's sent meanwhile reaches only them.
        app.on_terminal_event(Event::FocusLost);
        assert!(app.tmux_check_at.is_some_and(|at| at <= Instant::now()));
    }

    #[test]
    fn a_video_sticker_out_of_sight_for_a_while_plays_again_once_back() {
        let mut app = test_app("sticker-back");
        app.focus = Focus::Messages;
        video_sticker_message(&mut app);
        app.update_sticker_focus();
        let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
        terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
        assert!(
            !app.inline_video.as_ref().unwrap().seen,
            "still downloading: nothing to play yet"
        );

        // Its bubble went a frame unseen, under the photo viewer, say.
        assert!(app.inline_video.as_mut().unwrap().stop_unseen(), "kept");
        terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
        let inline = app.inline_video.as_mut().unwrap();
        assert!(inline.seen, "its still is in sight again");
        inline.resume();
        assert!(!inline.resumes(), "started over, once");
    }

    #[test]
    fn a_video_sticker_plays_only_while_someone_is_there() {
        let mut app = test_app("sticker-away");
        app.focus = Focus::Messages;
        video_sticker_message(&mut app);
        app.update_sticker_focus();
        // Its download ends after the window lost focus: it isn't started.
        app.terminal_focused = false;
        app.on_tg(TgEvent::Downloaded {
            file_id: 50,
            path: Some("/nowhere/sticker.webm".into()),
        });
        assert!(app.inline_video.is_none(), "nobody to play to");

        // Back, with the cursor still on it, it's made again.
        app.terminal_focused = true;
        app.update_sticker_focus();
        assert!(app.inline_video.is_some(), "the cursor's still on it");

        // One on its way or playing when the window loses focus stops too.
        app.terminal_focused = false;
        app.update_sticker_focus();
        assert!(app.inline_video.is_none(), "nobody to play to any more");
    }

    #[test]
    fn a_video_sticker_that_cant_be_had_isnt_asked_for_again() {
        let mut app = test_app("sticker-failed");
        app.focus = Focus::Messages;
        video_sticker_message(&mut app);
        app.update_sticker_focus();
        app.on_tg(TgEvent::Downloaded {
            file_id: 50,
            path: None,
        });
        let inline = app.inline_video.as_ref();
        assert!(
            inline.is_some_and(|i| i.is_sticker() && !i.started()),
            "kept, showing its still, so it isn't made and downloaded again"
        );
    }

    #[test]
    fn a_video_sticker_needs_a_terminal_that_shows_it() {
        let mut app = test_app("sticker-nokitty");
        app.focus = Focus::Messages;
        let id = plain_message(&mut app);
        let msg = app.open.as_mut().unwrap().messages.get_mut(&id).unwrap();
        msg.preview = Some(crate::messages::Preview {
            file_id: 51,
            width: 512,
            height: 512,
            thumbnail: None,
            look: crate::messages::Look::Sticker,
        });
        msg.video_sticker = Some(50);
        app.update_sticker_focus();
        assert!(app.inline_video.is_none(), "no kitty frames here");
    }

    #[test]
    fn a_playing_video_message_isnt_stopped_for_a_sticker_under_the_cursor() {
        let mut app = test_app("sticker-vs-space");
        app.focus = Focus::Messages;
        let (_, id) = video_message(&mut app);
        press(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        assert!(app.inline_video.is_some(), "Space started it");
        app.open
            .as_mut()
            .unwrap()
            .messages
            .get_mut(&id)
            .unwrap()
            .video_sticker = Some(50);
        app.update_sticker_focus();
        let inline = app.inline_video.as_ref().unwrap();
        assert!(!inline.is_sticker(), "Space's player is left alone");
    }

    #[test]
    fn space_plays_a_video_message_but_not_one_seen_only_while_open() {
        let mut app = test_app("video-once");
        app.focus = Focus::Messages;
        let (_, id) = video_message(&mut app);
        press(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        assert!(app.inline_video.is_some(), "downloading to play");
        app.inline_video = None;

        // Its timer starts once it's opened: ffmpeg and mpv don't get it.
        let open = app.open.as_mut().unwrap();
        open.messages.get_mut(&id).unwrap().destruct = Some(crate::secret::Destruct {
            after: 10,
            on_open: true,
            ends: None,
        });
        press(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        assert!(app.inline_video.is_none());
        assert!(app.video_view.is_none());
    }

    #[test]
    fn a_video_message_downloaded_while_nobody_is_there_waits_and_tells_nobody() {
        let mut app = test_app("video-away");
        app.focus = Focus::Messages;
        let (_, id) = video_message(&mut app);
        press(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        assert!(
            app.inline_video.as_ref().unwrap().tell,
            "someone else's, unplayed"
        );
        app.terminal_focused = false;
        app.on_tg(TgEvent::Downloaded {
            file_id: 50,
            path: Some("/nowhere/file_50.mp4".into()),
        });
        assert!(app.inline_video.is_none(), "not played to an empty room");
        assert_eq!(
            app.status.as_deref(),
            Some("Video message downloaded: Space plays it")
        );
        assert!(
            app.open.as_ref().unwrap().messages[&id].unplayed,
            "nobody told"
        );

        // Your own tells nobody however it plays.
        app.terminal_focused = true;
        let open = app.open.as_mut().unwrap();
        open.messages.get_mut(&id).unwrap().outgoing = true;
        press(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        assert!(!app.inline_video.as_ref().unwrap().tell);
    }

    #[test]
    fn what_telegram_says_cant_be_saved_isnt_handed_on_from_a_video_message() {
        let mut app = test_app("video-save");
        app.focus = Focus::Messages;
        let (chat_id, id) = video_message(&mut app);
        let open = app.open.as_mut().unwrap();
        let msg = open.messages.get_mut(&id).unwrap();
        msg.saveable = false;
        app.video_view = VideoView::of(
            chat_id,
            id,
            msg,
            app.video_tx.clone(),
            false,
            None,
            &app.colors,
        );
        press(&mut app, KeyCode::Char('o'), KeyModifiers::NONE);
        assert!(app.video_view.is_some(), "it stays");
        assert_eq!(
            app.status.as_deref(),
            Some("This video message can't be saved, so it plays only here")
        );
        assert!(app.opening.is_empty());

        // Nor does O show it in the file manager.
        app.video_view = None;
        press(&mut app, KeyCode::Char('O'), KeyModifiers::NONE);
        assert!(app.revealing.is_empty());
        assert_eq!(
            app.status.as_deref(),
            Some("This chat doesn't allow copying its messages")
        );
    }

    #[test]
    fn a_video_message_stops_on_leaving_its_chat_or_logging_out() {
        let mut app = test_app("video-leave");
        app.focus = Focus::Messages;
        let (chat_id, id) = video_message(&mut app);
        press(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        assert!(app.inline_video.is_some());
        let msg = &app.open.as_ref().unwrap().messages[&id];
        app.video_view = VideoView::of(
            chat_id,
            id,
            msg,
            app.video_tx.clone(),
            false,
            None,
            &app.colors,
        );
        let (_, other) = two_chats(&app);
        app.open_chat(other);
        assert!(app.inline_video.is_none(), "its chat was left");
        assert!(app.video_view.is_none());

        let mut app = test_app("video-logout");
        let (chat_id, id) = video_message(&mut app);
        let msg = &app.open.as_ref().unwrap().messages[&id];
        app.video_view = VideoView::of(
            chat_id,
            id,
            msg,
            app.video_tx.clone(),
            false,
            None,
            &app.colors,
        );
        app.forget_session();
        assert!(app.video_view.is_none(), "the session ended");
    }

    #[test]
    fn the_media_browser_holds_back_read_receipts_and_pastes_as_popups_do() {
        let mut app = test_app("media-popup");
        app.focus = Focus::Messages;
        press(&mut app, KeyCode::Char('/'), KeyModifiers::NONE);
        for c in "has:file".chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
        }
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.media_menu.is_some());
        assert!(app.popup_open());
        app.on_terminal_event(Event::Paste("hello".into()));
        assert!(app.focus != Focus::Input, "no Insert mode under it");
    }

    #[test]
    fn mouse_motion_is_nobody_doing_anything() {
        let mouse = |kind| {
            Ok(Event::Mouse(MouseEvent {
                kind,
                column: 3,
                row: 4,
                modifiers: KeyModifiers::NONE,
            }))
        };
        assert!(mouse_moved(&mouse(MouseEventKind::Moved)));
        assert!(mouse_moved(&mouse(MouseEventKind::Drag(MouseButton::Left))));
        assert!(!mouse_moved(&mouse(MouseEventKind::Down(
            MouseButton::Left
        ))));
        assert!(!mouse_moved(&mouse(MouseEventKind::ScrollUp)));
        assert!(!mouse_moved(&Ok(Event::FocusGained)));
    }

    #[test]
    fn commands_work_in_the_cyrillic_layout_too() {
        assert_eq!(qwerty('н'), 'y');
        assert_eq!(qwerty('Н'), 'Y');
        assert_eq!(qwerty('р'), 'h');
        assert_eq!(qwerty('ю'), '.');
        assert_eq!(qwerty('a'), 'a');
        assert_eq!(qwerty('/'), '/');
        // The signs Shift gives on a QWERTY keyboard.
        assert_eq!(
            "ХЪЖЭБЮЁ".chars().map(qwerty).collect::<String>(),
            "{}:\"<>~"
        );
        // Ukrainian's own letters.
        assert_eq!("іїєІЇЄ".chars().map(qwerty).collect::<String>(), "s]'S}\"");

        // Shift-ж is `:`, whichever way the terminal tells it.
        for (c, shift) in [('Ж', KeyModifiers::NONE), ('ж', KeyModifiers::SHIFT)] {
            let mut app = test_app("layout-colon");
            app.focus = Focus::Messages;
            press(&mut app, KeyCode::Char(c), shift);
            let prompt = app.prompt.expect("the command prompt");
            assert!(prompt.kind == PromptKind::Command);
        }

        // `н` sits on `y`: it copies as y does, no layout switch needed.
        let mut app = test_app("layout");
        app.focus = Focus::Messages;
        plain_message(&mut app);
        press(&mut app, KeyCode::Char('н'), KeyModifiers::NONE);
        assert!(app.toast.is_some(), "copied as y copies");

        // Typing is untouched: Insert mode takes the letters as they are.
        app.focus = Focus::Input;
        press(&mut app, KeyCode::Char('ы'), KeyModifiers::NONE);
        assert_eq!(app.open.as_mut().unwrap().composer.lines().join("\n"), "ы");
    }

    #[test]
    fn a_file_downloaded_to_show_waits_while_the_keys_are_in_use() {
        let mut app = test_app("reveal-busy");
        app.focus = Focus::Messages;
        let (_, id) = video_message(&mut app);
        let downloading = "Downloading to show in the file manager…";
        let waits = "route.mp4 downloaded: press O on it again to show it";
        let says = |app: &mut App| {
            app.on_tg(TgEvent::Downloaded {
                file_id: 50,
                path: Some("/nonexistent/route.mp4".into()),
            });
            assert!(app.revealing.is_empty());
            app.status.take()
        };
        let press_o = |app: &mut App| press(app, KeyCode::Char('O'), KeyModifiers::NONE);
        press_o(&mut app);
        assert_eq!(says(&mut app).as_deref(), Some(downloading), "shown");

        // While you write, and under a popup.
        press_o(&mut app);
        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
        assert_eq!(says(&mut app).as_deref(), Some(waits));
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        press_o(&mut app);
        app.delete_menu = Some(DeleteMenu {
            chat_id: 1,
            message_id: id,
            snippet: "hi".into(),
            choices: Vec::new(),
            selected: 0,
        });
        assert_eq!(says(&mut app).as_deref(), Some(waits));
        app.delete_menu = None;

        // The media browser is where O was pressed, unless something is
        // over it.
        app.media_menu = Some(crate::search::MediaMenu::new(
            "has:video".into(),
            crate::search::parse("has:video").unwrap(),
        ));
        app.revealing.insert(50);
        app.status = Some(downloading.into());
        assert_eq!(says(&mut app).as_deref(), Some(downloading), "shown");
        assert!(app.media_menu.is_some(), "it stays");
        app.revealing.insert(50);
        app.confirm = Some(Confirm::new("?", Vec::new(), Confirmed::Logout));
        assert_eq!(says(&mut app).as_deref(), Some(waits));
        assert!(app.media_menu.is_some());
    }

    #[test]
    fn what_became_of_showing_a_file_is_said_once_its_known() {
        let mut app = test_app("reveal-said");
        app.on_revealed(Ok(()));
        assert_eq!(app.status.as_deref(), Some("Shown in the file manager"));
        app.on_revealed(Err(std::io::ErrorKind::NotFound.into()));
        assert_eq!(
            app.status.as_deref(),
            Some("Couldn't show it in the file manager: entity not found")
        );
    }

    #[test]
    fn a_file_uri_encodes_what_breaks_one() {
        assert_eq!(
            percent_encode("/tmp/a b/файл.pdf"),
            "/tmp/a%20b/%D1%84%D0%B0%D0%B9%D0%BB.pdf"
        );
    }

    #[test]
    fn y_copies_nothing_telegram_says_cant_be_saved() {
        let mut app = test_app("secret-copy");
        app.focus = Focus::Messages;
        let id = plain_message(&mut app);
        let open = app.open.as_mut().unwrap();
        let msg = open.messages.get_mut(&id).unwrap();
        msg.saveable = false;
        msg.destruct = Some(crate::secret::Destruct {
            after: 10,
            on_open: true,
            ends: None,
        });
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert!(app.menu.is_none() && app.toast.is_none());
        assert_eq!(
            app.status.as_deref(),
            Some("Self-destructing media can't be copied")
        );
    }

    #[test]
    fn y_e_and_v_take_a_lone_emoji_or_a_die_as_its_emoji_though_drawn_as_a_picture() {
        use tdlib_rs::{enums::MessageContent as C, types};
        let font = crate::big_emoji::tests::with_font();
        let none = KeyModifiers::NONE;
        let heart = crate::messages::tests::text_message("🫀", Vec::new());
        // Copied as Telegram copies it: the emoji, which sent rolls again.
        let die = C::MessageDice(types::MessageDice {
            emoji: "🎲".into(),
            value: 4,
            ..Default::default()
        });
        for (content, emoji, edits) in [(heart, "🫀", true), (die, "🎲", false)] {
            let mut app = test_app("emoji-keys");
            app.focus = Focus::Messages;
            let id = plain_message(&mut app);
            let open = app.open.as_mut().unwrap();
            open.set_content(id, &content);
            let chat_id = open.chat_id;
            let drawn = open.messages[&id].preview.is_some();
            assert!(drawn || (!font && edits), "{emoji} drawn as a picture");

            press(&mut app, KeyCode::Char('y'), none);
            assert_eq!(app.status, None, "{emoji}");
            assert_eq!(app.toast.as_ref().expect("copied").detail, emoji);

            press(&mut app, KeyCode::Char('v'), none);
            let select = app.text_select.as_ref().expect("v opens");
            assert_eq!(select.source, emoji);
            press(&mut app, KeyCode::Esc, none);
            assert!(app.text_select.is_none());

            press(&mut app, KeyCode::Char('e'), none);
            if edits {
                assert_eq!(app.status, None, "asks TDLib");
                app.on_editable(chat_id, id, Some(true), None);
                assert_eq!(app.open.as_mut().unwrap().composer.lines(), [emoji]);
            } else {
                // Telegram can't edit a die.
                let status = app.status.as_deref();
                assert_eq!(status, Some("This message has no text to edit"));
            }
        }
    }

    #[test]
    fn v_shows_the_text_to_pick_out_part_of_it_with_vim_motions() {
        let mut app = test_app("select");
        app.focus = Focus::Messages;
        let id = plain_message(&mut app);
        let open = app.open.as_mut().unwrap();
        open.messages.get_mut(&id).unwrap().source_text = "meet at the old station".into();
        let none = KeyModifiers::NONE;
        press(&mut app, KeyCode::Char('v'), none);
        let rows = screen(&mut app);
        assert!(rows.iter().any(|r| r.contains("Select text")), "{rows:#?}");
        assert!(rows.iter().any(|r| r.contains("meet at the old station")));
        assert!(rows[19].contains("v start selecting"), "{:?}", rows[19]);

        for c in "wwwve".chars() {
            press(&mut app, KeyCode::Char(c), none);
        }
        let selected = |app: &App| app.text_select.as_ref().unwrap().selected();
        assert_eq!(selected(&app).as_deref(), Some("old"));
        press(&mut app, KeyCode::Char('w'), none);
        press(&mut app, KeyCode::Char('e'), none);
        assert_eq!(selected(&app).as_deref(), Some("old station"));
        let rows = screen(&mut app);
        assert!(rows[19].contains("VISUAL"), "{:?}", rows[19]);

        // Esc drops the selection first, then closes.
        press(&mut app, KeyCode::Esc, none);
        assert_eq!(selected(&app), None);
        press(&mut app, KeyCode::Char('y'), none);
        assert_eq!(
            app.status.as_deref(),
            Some("Nothing selected: v starts a selection")
        );
        assert!(app.toast.is_none(), "nothing copied");
        press(&mut app, KeyCode::Esc, none);
        assert!(app.text_select.is_none());
        assert!(app.focus == Focus::Messages, "back where it was");
    }

    #[test]
    fn a_picture_a_popup_covers_the_left_of_still_says_which_part_shows() {
        use crate::images::{Key, PLACEHOLDER};

        let mut app = test_app("covered-picture");
        app.focus = Focus::Messages;
        let (_, id) = video_message(&mut app);
        let msg = app.open.as_mut().unwrap().messages.get_mut(&id).unwrap();
        (msg.outgoing, msg.video) = (true, None);
        // Short, for a popup narrow enough to leave its right uncovered.
        msg.text = "look at this".into();
        msg.styles.clear();
        screen_of(&mut app, 140);
        let (cols, rows) = app.images.wanted_sizes()[0];
        let key = Key {
            file_id: 51,
            cols,
            rows,
            thumbnail: false,
            avatar: false,
            round: false,
        };
        app.images
            .insert_ready(key, image::DynamicImage::new_rgb8(240, 240));
        // Where a row of the picture starts, and the mark for which of its
        // columns that is.
        let starts = |app: &mut App| -> Vec<(u16, Option<char>)> {
            let mut terminal = Terminal::new(TestBackend::new(140, 20)).unwrap();
            terminal.draw(|f| ui::draw(f, app)).unwrap();
            let buf = terminal.backend().buffer();
            let picture = |x: u16, y: u16| buf[(x, y)].symbol().starts_with(PLACEHOLDER);
            (0..20)
                .flat_map(|y| (1..140).map(move |x| (x, y)))
                .filter(|&(x, y)| picture(x, y) && !picture(x - 1, y))
                .map(|(x, y)| (x, buf[(x, y)].symbol().chars().nth(2)))
                .collect()
        };
        let whole = starts(&mut app);
        let (left, first) = whole[0];
        assert!(whole.iter().all(|&start| start == (left, first)));
        press(&mut app, KeyCode::Char('d'), KeyModifiers::NONE);
        assert!(app.delete_menu.is_some());
        let cut = starts(&mut app);
        assert!(cut.iter().any(|&(x, _)| x > left), "the popup's over it");
        for (x, mark) in cut {
            let column = usize::from(x - left);
            assert_eq!(mark, Some(crate::video::DIACRITICS[column]), "{column}");
        }
    }

    #[test]
    fn v_takes_nothing_telegram_says_cant_be_saved_nor_a_message_without_text() {
        let mut app = test_app("select-none");
        app.focus = Focus::Messages;
        let id = plain_message(&mut app);
        let msg = app.open.as_mut().unwrap().messages.get_mut(&id).unwrap();
        msg.saveable = false;
        press(&mut app, KeyCode::Char('v'), KeyModifiers::NONE);
        assert!(app.text_select.is_none());
        assert_eq!(
            app.status.as_deref(),
            Some("This chat doesn't allow copying its messages")
        );
        let msg = app.open.as_mut().unwrap().messages.get_mut(&id).unwrap();
        msg.saveable = true;
        msg.source_text.clear();
        press(&mut app, KeyCode::Char('v'), KeyModifiers::NONE);
        assert!(app.text_select.is_none());
        assert_eq!(
            app.status.as_deref(),
            Some("No text to select in this message")
        );
    }

    #[test]
    fn nothing_is_read_under_the_text_popup_and_it_closes_once_the_text_changes_or_goes() {
        let mut app = test_app("select-gone");
        app.focus = Focus::Messages;
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let id = plain_message(&mut app);
        let open = app.open.as_mut().unwrap();
        open.messages.get_mut(&id).unwrap().source_text = "hello".into();
        assert!(app.looking_at(chat_id));
        press(&mut app, KeyCode::Char('v'), KeyModifiers::NONE);
        assert!(app.text_select.is_some());
        assert!(!app.looking_at(chat_id), "it's over the messages");

        let edited = |text: &str| {
            Update::MessageContent(tdlib_rs::types::UpdateMessageContent {
                chat_id,
                message_id: id,
                new_content: tdlib_rs::enums::MessageContent::MessageText(
                    tdlib_rs::types::MessageText {
                        text: tdlib_rs::types::FormattedText {
                            text: text.into(),
                            ..Default::default()
                        },
                        link_preview: None,
                        link_preview_options: None,
                    },
                ),
            })
        };
        app.on_tg(TgEvent::Update(Box::new(edited("hello"))));
        assert!(app.text_select.is_some(), "the text didn't change");
        app.on_tg(TgEvent::Update(Box::new(edited("goodbye"))));
        assert!(app.text_select.is_none());
        assert_eq!(
            app.status.as_deref(),
            Some("The message was edited: v selects again")
        );

        // One that gets its real id meanwhile, once it's sent, is the same.
        let sent = id + 512;
        press(&mut app, KeyCode::Char('v'), KeyModifiers::NONE);
        app.renumber(chat_id + 1, id, sent);
        assert_eq!(app.text_select.as_ref().unwrap().message_id, id);
        app.renumber(chat_id, id, sent);
        let mut delete = |id| {
            let deleted = tdlib_rs::types::UpdateDeleteMessages {
                chat_id,
                message_ids: vec![id],
                is_permanent: true,
                from_cache: false,
            };
            let update = Update::DeleteMessages(deleted);
            app.on_tg(TgEvent::Update(Box::new(update)));
            app.text_select.is_none()
        };
        assert!(!delete(id + 1));
        assert!(delete(sent));
    }
    /// Adds a photo shown only while open, lasting 10 seconds once opened,
    /// as the newest message of the open chat, under the cursor.
    fn secret_photo(app: &mut App) -> i64 {
        let open = app.open.as_mut().unwrap();
        let id = open.newest_id().unwrap() + 1;
        let mut photo = crate::messages::test_secret_photo(10);
        photo.outgoing = false;
        open.messages.insert(id, photo);
        open.selected = None;
        app.focus = Focus::Messages;
        id
    }

    #[test]
    fn a_photo_shown_only_while_open_stays_covered_in_the_comments() {
        let mut app = test_app("secret-comments");
        open_comments_of_first(&mut app, vec![tdlib_text(-500, 1, "a comment")]);
        let mut photo = crate::messages::test_secret_photo(10);
        photo.outgoing = false;
        let comments = &mut app.comments.as_mut().unwrap().open;
        comments.messages.insert(2, photo);
        comments.selected = Some(2);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let comments = &app.comments.as_ref().unwrap().open;
        assert_eq!((comments.viewing, comments.opening), (None, None));
        assert!(comments.messages[&2].preview.is_none(), "covered");
    }

    #[test]
    fn a_photo_shown_only_while_open_is_covered_once_nobody_is_there() {
        let mut app = test_app("secret-away");
        let id = secret_photo(&mut app);
        assert!(app.open.as_mut().unwrap().uncover(id));
        app.cover_unseen();
        assert_eq!(app.open.as_ref().unwrap().viewing, Some(id), "looked at");

        // tmux without focus-events: a minute without a key is away.
        app.last_input_wall = SystemTime::now() - (IDLE_AFTER + Duration::from_secs(1));
        app.cover_unseen();
        let open = app.open.as_ref().unwrap();
        assert_eq!(open.viewing, None);
        assert!(open.messages[&id].preview.is_none(), "covered");
    }

    #[test]
    fn the_sender_hears_a_photo_was_opened_only_if_it_was_seen() {
        let mut app = test_app("secret-opened");
        let id = secret_photo(&mut app);
        let open = app.open.as_mut().unwrap();
        open.uncover(id);
        open.opening = Some((id, 20));
        // The download failed: nothing was seen.
        app.on_tg(TgEvent::Downloaded {
            file_id: 20,
            path: None,
        });
        assert_eq!(app.open.as_ref().unwrap().opening, None);

        // The cursor left it before it came: covered, and nothing is told.
        let open = app.open.as_mut().unwrap();
        open.opening = Some((id, 20));
        open.selected = Some(id - 1);
        app.cover_unseen();
        assert_eq!(app.open.as_ref().unwrap().opening, None);
        app.on_tg(TgEvent::Downloaded {
            file_id: 20,
            path: Some("/nowhere/photo.jpg".into()),
        });
        let photo = &app.open.as_ref().unwrap().messages[&id];
        assert!(
            photo.destruct.is_some_and(|d| d.ends.is_none()),
            "its timer didn't start"
        );
    }

    #[test]
    fn media_seen_only_while_open_is_never_handed_to_another_app() {
        let mut app = test_app("secret-voice");
        app.focus = Focus::Messages;
        let id = plain_message(&mut app);
        let msg = app.open.as_mut().unwrap().messages.get_mut(&id).unwrap();
        msg.file = Some(MediaFile {
            id: 30,
            label: "Voice message".into(),
            photo: false,
            downloaded: false,
        });
        msg.links.clear();
        msg.source_text.clear();
        msg.destruct = Some(crate::secret::Destruct {
            after: 30,
            on_open: true,
            ends: None,
        });
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.opening.is_empty(), "not downloaded to open");
        let status = app.status.clone().unwrap_or_default();
        assert!(status.ends_with(crate::messages::ON_PHONE), "{status}");
        // Even where Telegram would let it be saved.
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert!(app.copying.is_empty());
        assert_eq!(
            app.status.as_deref(),
            Some("Nothing to copy in this message")
        );
    }

    /// The message under the cursor, made someone else's voice message, not
    /// played yet, whose file is 30.
    fn voice_message(app: &mut App) -> (i64, i64) {
        let id = plain_message(app);
        let open = app.open.as_mut().unwrap();
        let msg = open.messages.get_mut(&id).unwrap();
        msg.outgoing = false;
        msg.links.clear();
        msg.file = Some(MediaFile {
            id: 30,
            label: "Voice message".into(),
            photo: false,
            downloaded: false,
        });
        msg.voice = Some(crate::voice::Voice {
            file_id: 30,
            size: 0,
            duration: 1,
            levels: Vec::new(),
            ogg: true,
            listened: false,
        });
        (open.chat_id, id)
    }

    /// Makes the cursor's message a photo: file 40 in its bubble, 41 at its
    /// largest.
    fn photo_message(app: &mut App) -> (i64, i64) {
        let id = plain_message(app);
        make_photo(app, id, 40);
        (app.open.as_ref().unwrap().chat_id, id)
    }

    /// Makes message `id` a photo: file `file_id` in its bubble, the next
    /// one at its largest.
    fn make_photo(app: &mut App, id: i64, file_id: i32) {
        let open = app.open.as_mut().unwrap();
        let msg = open.messages.get_mut(&id).unwrap();
        msg.links.clear();
        let preview = |file_id, width, height| crate::messages::Preview {
            file_id,
            width,
            height,
            thumbnail: None,
            look: crate::messages::Look::Photo,
        };
        msg.preview = Some(preview(file_id, 800, 600));
        msg.photo = Some(preview(file_id + 1, 2560, 1920));
        msg.file = Some(MediaFile {
            id: file_id + 1,
            label: "Photo".into(),
            photo: true,
            downloaded: false,
        });
    }

    #[test]
    fn h_and_l_in_the_viewer_go_to_the_photo_before_and_after_it() {
        let mut app = test_app("viewer-next");
        let none = KeyModifiers::NONE;
        let open = app.open.as_mut().unwrap();
        // Everything is loaded: nothing is asked of TDLib.
        open.all_loaded = true;
        open.at_newest = true;
        let (chat_id, ids) = (
            open.chat_id,
            open.messages.keys().copied().collect::<Vec<_>>(),
        );
        // Not next to each other, and the newer one the newest.
        let (older, newer) = (ids[1], ids[ids.len() - 1]);
        assert!(ids.len() > 3);
        make_photo(&mut app, older, 50);
        make_photo(&mut app, newer, 60);
        let open = app.open.as_ref().unwrap();
        app.photo_view = PhotoView::of(chat_id, newer, &open.messages[&newer]);
        let shown = |app: &App| app.photo_view.as_ref().map(|v| v.message_id);

        press(&mut app, KeyCode::Char('k'), none);
        press(&mut app, KeyCode::Char('h'), none);
        assert_eq!(
            shown(&app),
            Some(older),
            "past the messages that aren't photos"
        );
        assert_eq!(app.photo_view.as_ref().unwrap().zoom, None, "unzoomed");
        press(&mut app, KeyCode::Char('h'), none);
        assert_eq!(shown(&app), Some(older));
        assert_eq!(app.status.as_deref(), Some("No older photos in this chat"));
        press(&mut app, KeyCode::Right, none);
        assert_eq!(shown(&app), Some(newer));
        press(&mut app, KeyCode::Char('l'), none);
        assert_eq!(shown(&app), Some(newer));
        assert_eq!(app.status.as_deref(), Some("No newer photos in this chat"));
    }

    #[test]
    fn over_ssh_the_viewer_opens_at_half_the_window_and_j_still_fills_it() {
        let mut app = test_app("viewer-ssh");
        let none = KeyModifiers::NONE;
        let open = app.open.as_mut().unwrap();
        open.all_loaded = true;
        open.at_newest = true;
        let chat_id = open.chat_id;
        let ids = open.messages.keys().copied().collect::<Vec<_>>();
        let (older, newer) = (ids[1], ids[ids.len() - 1]);
        make_photo(&mut app, older, 50);
        make_photo(&mut app, newer, 60);
        let file = |app: &App, id| {
            app.open.as_ref().unwrap().messages[&id]
                .file
                .clone()
                .unwrap()
        };
        let share = |app: &App| app.photo_view.as_ref().map(PhotoView::share);

        // Here, it fills the window as before.
        app.view_photo(chat_id, newer, file(&app, newer));
        assert_eq!(share(&app), Some(1.0));
        app.photo_view = None;

        // Over SSH, every pixel crosses the connection: a quarter of them.
        app.set_over_ssh(true);
        app.view_photo(chat_id, newer, file(&app, newer));
        assert_eq!(share(&app), Some(0.5));
        press(&mut app, KeyCode::Char('h'), none);
        assert_eq!(app.photo_view.as_ref().map(|v| v.message_id), Some(older));
        assert_eq!(share(&app), Some(0.5), "the next photo too");
        press(&mut app, KeyCode::Char('j'), none);
        press(&mut app, KeyCode::Char('j'), none);
        assert_eq!(share(&app), Some(1.0), "j still fills the window");
    }

    #[test]
    fn j_and_k_in_the_viewer_zoom_out_and_back_in_never_past_filling_the_window() {
        let mut app = test_app("viewer-zoom");
        app.focus = Focus::Messages;
        let none = KeyModifiers::NONE;
        photo_message(&mut app);
        press(&mut app, KeyCode::Enter, none);
        let zoom = |app: &App| app.photo_view.as_ref().unwrap().zoom;
        // A big photo opens filling the window: there's no more to zoom in.
        screen(&mut app);
        press(&mut app, KeyCode::Char('j'), none);
        assert_eq!(zoom(&app), None);
        press(&mut app, KeyCode::Char('k'), none);
        assert_eq!(zoom(&app), Some(viewer::SIZES.len() - 2));
        for _ in 0..10 {
            press(&mut app, KeyCode::Char('-'), none);
        }
        assert_eq!(zoom(&app), Some(0));
        let rows = screen(&mut app);
        assert!(rows[0].contains("Photo · 25% · loading…"), "{rows:#?}");
        for _ in 0..10 {
            press(&mut app, KeyCode::Char('j'), none);
        }
        assert_eq!(zoom(&app), Some(viewer::SIZES.len() - 1));
        assert!(screen(&mut app)[0].contains("Photo · 100%"));
    }

    #[test]
    fn enter_on_a_photo_shows_it_in_the_viewer_not_in_another_app() {
        let mut app = test_app("viewer-enter");
        app.focus = Focus::Messages;
        let none = KeyModifiers::NONE;
        let (chat_id, id) = photo_message(&mut app);
        press(&mut app, KeyCode::Enter, none);
        let view = app.photo_view.as_ref().expect("the viewer is up");
        assert_eq!((view.chat_id, view.message_id), (chat_id, id));
        assert_eq!(view.photo.file_id, 41, "at its largest");
        assert_eq!(view.stand_in.as_ref().map(|p| p.file_id), Some(40));
        assert!(app.opening.is_empty(), "nothing waits for another app");
        assert!(app.busy(), "a download finishing won't pop up over it");

        // It takes the keys.
        press(&mut app, KeyCode::Char('k'), none);
        assert_eq!(app.open.as_ref().unwrap().selected, Some(id));
        press(&mut app, KeyCode::Char('o'), KeyModifiers::CONTROL);
        assert!(app.photo_view.is_some(), "Ctrl-o isn't o");
        assert!(app.opening.is_empty());
        for close in [KeyCode::Esc, KeyCode::Char('q'), KeyCode::Enter] {
            assert!(app.photo_view.is_some());
            press(&mut app, close, none);
            assert!(app.photo_view.is_none(), "{close:?} closes it");
            press(&mut app, KeyCode::Enter, none);
        }
    }

    #[test]
    fn what_arrives_while_a_photo_is_open_is_neither_marked_read_nor_kept_quiet() {
        let mut app = test_app("viewer-unseen");
        app.focus = Focus::Messages;
        let open = app.open.as_mut().unwrap();
        let (chat_id, newest) = (open.chat_id, open.newest_id().unwrap());
        make_photo(&mut app, newest, 40);
        // Following new messages, as when a photo just came in.
        let open = app.open.as_mut().unwrap();
        open.selected = None;
        open.at_newest = true;
        assert!(app.watching(chat_id));

        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.photo_view.is_some());
        assert_eq!(
            app.open.as_ref().unwrap().selected,
            Some(newest),
            "the cursor stays on the photo"
        );
        assert!(!app.watching(chat_id));
        app.open.as_mut().unwrap().selected = None;
        assert!(!app.watching(chat_id), "the photo hides the chat");
        assert!(!app.sees(chat_id, None), "so it's notified");
        app.focus_reported = true;
        assert!(!app.sees(chat_id, None), "even in a focused window");
    }

    #[test]
    fn pastes_and_late_edits_wait_until_the_photo_is_closed() {
        let mut app = test_app("viewer-paste");
        app.focus = Focus::Messages;
        let (chat_id, id) = photo_message(&mut app);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let file = std::env::temp_dir().join("tuigram-test-viewer-paste.txt");
        std::fs::write(&file, b"notes").unwrap();
        app.on_terminal_event(Event::Paste(file.to_string_lossy().into_owned()));
        assert_eq!(
            app.status.take().as_deref(),
            Some("Close what's open to paste")
        );
        let place = app.open.as_ref().unwrap().destination();
        app.on_pasted(Pasted {
            place,
            content: Ok(Paste::Text("the screenshot".into())),
        });
        assert!(app.status.take().is_some());
        app.on_editable(chat_id, id, Some(true), None);
        assert!(app.status.take().is_some());
        assert!(app.focus == Focus::Messages, "not Insert mode under it");
        assert!(app.open.as_mut().unwrap().composer.is_empty());
        assert!(app.open.as_ref().unwrap().attachments.is_empty());
        assert!(app.open.as_ref().unwrap().editing.is_none());
    }

    #[test]
    fn pastes_and_late_edits_wait_until_any_popup_is_closed() {
        let mut app = test_app("popup-paste");
        app.focus = Focus::Messages;
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let id = plain_message(&mut app);
        let file = std::env::temp_dir().join("tuigram-test-popup-paste.txt");
        std::fs::write(&file, b"notes").unwrap();
        for popup in 0..3 {
            match popup {
                0 => {
                    app.confirm = Some(Confirm::new(
                        "Open this link?",
                        vec!["https://example.com".into()],
                        Confirmed::OpenLink("https://example.com".into()),
                    ))
                }
                1 => {
                    app.delete_menu = Some(DeleteMenu {
                        chat_id: 1,
                        message_id: id,
                        snippet: "hi".into(),
                        choices: Vec::new(),
                        selected: 0,
                    })
                }
                _ => app.react_menu = Some(ReactMenu::new(1, id, "hi".into())),
            }
            app.on_terminal_event(Event::Paste(file.to_string_lossy().into_owned()));
            assert_eq!(
                app.status.take().as_deref(),
                Some("Close what's open to paste")
            );
            let place = app.open.as_ref().unwrap().destination();
            app.on_pasted(Pasted {
                place,
                content: Ok(Paste::Text("the screenshot".into())),
            });
            let status = app.status.take().unwrap_or_default();
            assert!(status.starts_with("The paste came while"), "{status}");
            app.on_editable(chat_id, id, Some(true), None);
            let status = app.status.take().unwrap_or_default();
            assert!(status.starts_with("The edit came while"), "{status}");
            assert!(app.focus == Focus::Messages, "not Insert mode under it");
            assert!(app.open.as_mut().unwrap().composer.is_empty());
            let open = app.open.as_ref().unwrap();
            assert!(open.attachments.is_empty() && open.editing.is_none());
            if popup == 0 {
                assert_eq!(app.confirm.as_ref().unwrap().title, "Open this link?");
            }
            app.close_popups();
        }
    }

    #[test]
    fn nothing_is_read_while_any_popup_is_over_the_messages() {
        let mut app = test_app("popup-unseen");
        app.focus = Focus::Messages;
        let open = app.open.as_mut().unwrap();
        open.selected = None;
        open.at_newest = true;
        let (chat_id, newest) = (open.chat_id, open.newest_id().unwrap());
        assert!(app.watching(chat_id));
        // `gp`'s list can be as tall as the pane, over the newest messages.
        let pinned = Pinned::new(newest, &app.open.as_ref().unwrap().messages[&newest]);
        app.pinned_menu = PinnedMenu::new(&[pinned]);
        assert!(app.pinned_menu.is_some());
        assert!(!app.watching(chat_id));
        assert!(!app.sees(chat_id, None), "so it's notified");
        app.pinned_menu = None;
        app.picker = Some(ChatPicker::new(Purpose::Open));
        assert!(!app.watching(chat_id));
        app.picker = None;
        assert!(app.watching(chat_id));
    }

    #[test]
    fn popups_about_a_message_close_once_it_is_deleted() {
        let mut app = test_app("popup-deleted");
        app.focus = Focus::Messages;
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let deleted = |ids: Vec<i64>| {
            TgEvent::Update(Box::new(Update::DeleteMessages(
                tdlib_rs::types::UpdateDeleteMessages {
                    chat_id,
                    message_ids: ids,
                    is_permanent: true,
                    from_cache: false,
                },
            )))
        };
        let id = plain_message(&mut app);
        app.react_menu = Some(ReactMenu::new(chat_id, id, "hi".into()));
        app.on_tg(deleted(vec![id + 1000]));
        assert!(app.react_menu.is_some(), "another message went");
        app.on_tg(deleted(vec![id]));
        assert!(app.react_menu.is_none());
        let id = plain_message(&mut app);
        app.pin_menu = Some(PinMenu::new(id, "hi".into(), Place::Group, String::new()));
        app.on_tg(deleted(vec![id]));
        assert!(app.pin_menu.is_none());
        let id = plain_message(&mut app);
        app.delete_menu = Some(DeleteMenu {
            chat_id,
            message_id: id,
            snippet: "hi".into(),
            choices: Vec::new(),
            selected: 0,
        });
        app.on_tg(deleted(vec![id]));
        assert!(app.delete_menu.is_none());
    }

    #[test]
    fn logging_out_leaves_no_popup_or_resize_mode_behind() {
        let mut app = test_app("forget-popups");
        app.resizing = Some(Resizing::List);
        app.confirm = Some(Confirm::new("Log out?", Vec::new(), Confirmed::Logout));
        app.react_menu = Some(ReactMenu::new(1, 1, "hi".into()));
        app.forget_session();
        assert!(app.resizing.is_none());
        assert!(!app.popup_open());
    }

    #[test]
    fn only_telegram_refusing_the_key_forgets_it() {
        let mut app = test_app("api-id-error");
        app.settings.api_keys = Some(ApiKeys {
            id: 1234567,
            hash: "0123456789abcdef0123456789abcdef".into(),
        });
        app.keys_source = Some(KeySource::Saved);
        // tuigram's own words, quoting a name that was typed.
        app.on_tg(TgEvent::Error(
            "Nobody on Telegram is called @API_ID_bot".into(),
        ));
        assert!(app.settings.api_keys.is_some());
        app.on_tg(TgEvent::Error("API_ID_INVALID".into()));
        assert!(app.settings.api_keys.is_none());
    }

    #[test]
    fn over_ssh_files_and_photos_arent_copied_to_the_other_computer() {
        let mut app = test_app("ssh-copy");
        app.clipboard.remote = true;
        app.copy_target(Target::File(MediaFile {
            id: 7,
            label: "notes.pdf".into(),
            photo: false,
            downloaded: false,
        }));
        assert_eq!(
            app.status.as_deref(),
            Some("Over SSH, only text reaches your computer's clipboard")
        );
        assert!(app.copying.is_empty(), "nothing downloaded for it");
    }

    #[test]
    fn over_ssh_links_are_copied_and_files_said_to_be_on_the_server() {
        let mut app = test_app("ssh-open");
        app.set_over_ssh(true);
        app.clipboard.remote = true;
        app.toast = None;
        let url = "https://example.com/page";
        app.open_link_outside(Link {
            url: url.into(),
            disguise: None,
        });
        let toast = app.toast.take().expect("copied rather than opened");
        assert_eq!(toast.detail, url);
        assert!(
            toast.title.contains("open it on your computer"),
            "{}",
            toast.title
        );
        // So is one only Telegram's apps open, which a bot's button can give.
        let telegram = "tg://resolve?domain=somebot&start=go";
        app.open_link_outside(Link {
            url: telegram.into(),
            disguise: None,
        });
        let toast = app.toast.take();
        assert_eq!(
            toast.map(|t| t.detail).as_deref(),
            Some(telegram),
            "{:?}",
            app.status
        );

        // A file stays on the server: where it is is said, nothing is run.
        let dir = std::env::temp_dir().join("tuigram-ssh-open");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notes.txt");
        std::fs::write(&path, "hi").unwrap();
        let path = path.to_string_lossy().to_string();
        app.open_downloaded(path.clone());
        let status = app.status.take().unwrap_or_default();
        assert!(status.contains(&path), "{status}");
        assert!(app.confirm.is_none());
        app.reveal_downloaded(&path);
        let status = app.status.take().unwrap_or_default();
        assert!(status.contains(&path), "O too: {status}");

        // Sound would play, and the microphone listen, on the server.
        let open = app.open.as_ref().unwrap();
        let (chat_id, id) = (open.chat_id, *open.messages.keys().next().unwrap());
        app.play_voice(chat_id, id, 1);
        assert!(!app.player.is_on(app.open.as_ref().unwrap().chat_id, id));
        assert!(app.status.take().is_some_and(|s| s.contains("server")));
        app.toggle_recording();
        assert!(app.recording.is_none());
        assert!(app.status.take().is_some_and(|s| s.contains("server")));
    }

    #[test]
    fn over_ssh_p_doesnt_paste_the_other_computers_clipboard() {
        let mut app = test_app("ssh-paste");
        app.clipboard.remote = true;
        app.focus = Focus::Messages;
        press(&mut app, KeyCode::Char('p'), KeyModifiers::NONE);
        assert!(!app.pasting, "nothing read");
        let status = app.status.take().unwrap_or_default();
        assert!(
            status.starts_with("Over SSH, paste with your terminal's"),
            "{status}"
        );
        // The terminal's own paste still comes in, in Insert mode.
        app.focus = Focus::Input;
        app.on_terminal_event(Event::Paste("see you at 5".into()));
        assert_eq!(
            app.open.as_mut().unwrap().composer.lines().join("\n"),
            "see you at 5"
        );
    }

    #[test]
    fn the_viewer_never_takes_a_photo_shown_only_while_open() {
        let mut app = test_app("viewer-once");
        app.focus = Focus::Messages;
        let (chat_id, id) = photo_message(&mut app);
        let open = app.open.as_mut().unwrap();
        open.messages.get_mut(&id).unwrap().destruct = Some(crate::secret::Destruct {
            after: 10,
            on_open: true,
            ends: None,
        });
        let file = open.messages[&id].file.clone().unwrap();
        app.view_photo(chat_id, id, file);
        assert!(app.photo_view.is_none());
        assert!(app.opening.is_empty(), "nor hands it to another app");
        assert_eq!(
            app.status.as_deref(),
            Some("This photo can't be shown here")
        );
    }

    #[test]
    fn o_in_the_viewer_closes_it_and_opens_the_photo_in_its_app_as_enter_did() {
        let mut app = test_app("viewer-o");
        app.focus = Focus::Messages;
        photo_message(&mut app);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        // As if TDLib was asked for it already: a detached client can't be.
        app.opening.insert(41);
        press(&mut app, KeyCode::Char('o'), KeyModifiers::NONE);
        assert!(app.photo_view.is_none());
        assert!(app.opening.contains(&41), "opens once downloaded");
        // A file that could run code still asks first.
        app.on_tg(TgEvent::Downloaded {
            file_id: 41,
            path: Some("/nonexistent/photo.exe".into()),
        });
        assert!(matches!(
            app.confirm.as_ref().map(|c| &c.action),
            Some(Confirmed::OpenFile(_))
        ));
    }

    #[test]
    fn y_and_o_in_the_viewer_hand_on_nothing_telegram_says_cant_be_saved() {
        let mut app = test_app("viewer-y");
        app.focus = Focus::Messages;
        let (_, id) = photo_message(&mut app);
        let open = app.open.as_mut().unwrap();
        open.messages.get_mut(&id).unwrap().saveable = false;
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert_eq!(
            app.status.as_deref(),
            Some("This chat doesn't allow copying its messages")
        );
        assert!(app.copying.is_empty());
        assert!(app.photo_view.is_some(), "still up");
        press(&mut app, KeyCode::Char('o'), KeyModifiers::NONE);
        assert_eq!(
            app.status.as_deref(),
            Some("This photo can't be saved, so it opens only here")
        );
        assert!(app.opening.is_empty(), "not handed to an app that saves it");
        assert!(app.photo_view.is_some());
    }

    #[test]
    fn the_viewer_closes_once_its_message_is_deleted_or_edited_to_another_photo() {
        let mut app = test_app("viewer-gone");
        app.focus = Focus::Messages;
        let (chat_id, id) = photo_message(&mut app);
        let deleted = |message_ids| {
            Update::DeleteMessages(tdlib_rs::types::UpdateDeleteMessages {
                chat_id,
                message_ids,
                is_permanent: true,
                from_cache: false,
            })
        };
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        app.on_tg(TgEvent::Update(Box::new(deleted(vec![id + 1000]))));
        assert!(app.photo_view.is_some(), "another message went");
        app.on_tg(TgEvent::Update(Box::new(deleted(vec![id]))));
        assert!(app.photo_view.is_none());

        let (_, id) = photo_message(&mut app);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let edited = tdlib_rs::types::UpdateMessageContent {
            chat_id,
            message_id: id,
            new_content: tdlib_rs::enums::MessageContent::MessageText(
                tdlib_rs::types::MessageText {
                    text: tdlib_rs::types::FormattedText {
                        text: "no photo now".into(),
                        ..Default::default()
                    },
                    link_preview: None,
                    link_preview_options: None,
                },
            ),
        };
        app.on_tg(TgEvent::Update(Box::new(Update::MessageContent(edited))));
        assert!(app.photo_view.is_none());
    }

    #[test]
    fn the_viewer_covers_the_chats_and_messages_and_says_its_keys() {
        let mut app = test_app("viewer-draw");
        app.focus = Focus::Messages;
        photo_message(&mut app);
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let title = app.chats.title(chat_id).unwrap().to_string();
        assert!(screen(&mut app).iter().any(|r| r.contains(&title)));
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let rows = screen(&mut app);
        assert!(rows[0].contains("Photo · loading…"), "{rows:#?}");
        assert!(!rows.iter().any(|r| r.contains(&title)), "{rows:#?}");
        assert!(rows.iter().any(|r| r.contains("Loading…")), "{rows:#?}");
        assert!(
            rows[rows.len() - 1].contains("o open in its app · y copy"),
            "{rows:#?}"
        );
    }

    #[test]
    fn enter_pauses_the_voice_message_playing_and_plays_it_on() {
        let mut app = test_app("voice-pause");
        app.focus = Focus::Messages;
        let (chat_id, id) = voice_message(&mut app);
        // As Enter starts it, without asking TDLib for the file.
        app.player.play(chat_id, id, 30, true);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.player.playback(chat_id).unwrap().paused);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(!app.player.playback(chat_id).unwrap().paused);
    }

    #[test]
    fn a_voice_message_plays_once_downloaded_says_why_it_cant_and_stops_if_deleted() {
        let mut app = test_app("voice-download");
        let (tx, mut rx) = unbounded_channel();
        app.player = Player::new(tx, crate::voice::Output::Nowhere);
        let (chat_id, id) = voice_message(&mut app);

        app.player.play(chat_id, id, 30, true);
        app.on_tg(TgEvent::Downloaded {
            file_id: 30,
            path: None,
        });
        assert_eq!(app.status.take().as_deref(), Some("Download failed"));
        assert!(!app.player.is_on(chat_id, id));

        // Downloaded once nobody is there: it waits for Enter, unplayed and
        // unannounced.
        app.player.play(chat_id, id, 30, true);
        app.terminal_focused = false;
        app.on_tg(TgEvent::Downloaded {
            file_id: 30,
            path: Some("/nonexistent/voice.ogg".into()),
        });
        assert!(!app.player.is_on(chat_id, id));
        assert_eq!(
            app.status.take().as_deref(),
            Some("Voice message downloaded: Enter plays it")
        );
        app.terminal_focused = true;

        app.player.play(chat_id, id, 30, true);
        let path = std::env::temp_dir().join("tuigram-test-voice-download.ogg");
        std::fs::write(&path, b"<html>").unwrap();
        app.on_tg(TgEvent::Downloaded {
            file_id: 30,
            path: Some(path.to_string_lossy().into_owned()),
        });
        app.on_voice(rx.blocking_recv().unwrap());
        assert_eq!(
            app.status.take().as_deref(),
            Some("Can't play this voice message: it isn't an Ogg file")
        );
        assert!(!app.player.is_on(chat_id, id));

        app.player.play(chat_id, id, 30, true);
        let deleted = tdlib_rs::types::UpdateDeleteMessages {
            chat_id,
            message_ids: vec![id],
            is_permanent: true,
            from_cache: false,
        };
        app.on_tg(TgEvent::Update(Box::new(Update::DeleteMessages(deleted))));
        assert!(!app.player.is_on(chat_id, id), "stopped");
    }

    #[test]
    fn playing_your_own_voice_message_tells_nobody() {
        let mut app = test_app("voice-own");
        let (chat_id, id) = voice_message(&mut app);
        let open = app.open.as_mut().unwrap();
        open.messages.get_mut(&id).unwrap().outgoing = true;
        let tell = open.tells(id);
        assert!(!tell);
        app.player.play(chat_id, id, 30, tell);
        // No request is made: a detached client would fail the test.
        app.on_voice(app.player.event(Happened::Started));
        assert!(app.player.is_on(chat_id, id), "still playing");
    }

    #[test]
    fn a_voice_message_picked_from_a_menu_is_the_one_enter_was_on() {
        let mut app = test_app("voice-menu");
        app.focus = Focus::Messages;
        let (_, id) = voice_message(&mut app);
        let msg = app.open.as_mut().unwrap().messages.get_mut(&id).unwrap();
        msg.links = vec![Link {
            url: "https://x.dev".into(),
            disguise: None,
        }];
        // Seen only while open, as a view-once voice message is.
        msg.destruct = Some(crate::secret::Destruct {
            after: 0,
            on_open: true,
            ends: None,
        });
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let menu = app.menu.as_ref().expect("the voice message and its link");
        // Played from the menu as that message, wherever the cursor has gone
        // meanwhile; never opened as a file in another app.
        assert!(
            matches!(&menu.targets[0], Target::Voice { message_id, file, .. } if *message_id == id && file.id == 30),
            "names its message"
        );
        assert!(app.opening.is_empty());
    }

    #[test]
    fn enter_and_y_on_any_photo_of_an_album_offer_the_links_of_its_caption() {
        let mut app = test_app("album-links");
        app.focus = Focus::Messages;
        let first = plain_message(&mut app);
        let second = {
            let open = app.open.as_ref().unwrap();
            let next = open.messages.range(first + 1..).next();
            *next.unwrap().0
        };
        make_photo(&mut app, first, 50);
        make_photo(&mut app, second, 60);
        let open = app.open.as_mut().unwrap();
        for id in [first, second] {
            let msg = open.messages.get_mut(&id).unwrap();
            msg.album = 7;
            msg.state = SendState::Sent;
            msg.source_text.clear();
            msg.poll = None;
            msg.keyboard = None;
            msg.styles.clear();
        }
        // The caption, and its links, are on the photo sent with it.
        let captioned = open.messages.get_mut(&first).unwrap();
        captioned.source_text = "see https://x.dev".into();
        captioned.links = vec![Link {
            url: "https://x.dev".into(),
            disguise: None,
        }];
        open.selected = Some(second);

        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let menu = app.menu.take().expect("the photo and the caption's link");
        assert!(
            matches!(&menu.targets[..], [Target::Photo { message_id, .. }, Target::Link(l)]
                if *message_id == second && l.url == "https://x.dev"),
            "the photo under the cursor, and the link"
        );
        assert!(app.photo_view.is_none(), "nothing opens instead");

        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        let menu = app
            .menu
            .take()
            .expect("the caption, its link and the photo");
        assert!(
            matches!(&menu.targets[..], [Target::Text(t), Target::Link(_), Target::File(f)]
                if t == "see https://x.dev" && f.id == 61),
            "the caption's text and link, then the photo under the cursor (61), not the captioned one (51)"
        );

        // A bot's buttons on the photo list the caption's link after them.
        let open = app.open.as_mut().unwrap();
        open.messages.get_mut(&second).unwrap().keyboard = Some(crate::buttons::Keyboard {
            rows: vec![vec![crate::buttons::Button {
                label: "Like".into(),
                press: crate::buttons::Press::Callback(String::new()),
            }]],
            reply: false,
        });
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let menu = app.button_menu.as_ref().expect("the bot's buttons");
        assert!(
            menu.rows.iter().flatten().any(
                |b| matches!(&b.press, crate::buttons::Press::Open(l) if l.url == "https://x.dev")
            ),
            "the caption's link is among them"
        );
    }

    #[test]
    fn notifications_show_only_what_the_setting_lets_out() {
        use crate::settings::NotificationText;
        let mut app = test_app("notify-text");
        let note = |app: &App| app.note(1, 7, "Alice".into(), "see you at 5".into(), false);
        let shown = |app: &App| {
            let n = note(app);
            (n.chat, n.text)
        };
        assert_eq!(
            shown(&app),
            ("Alice".into(), "see you at 5".into()),
            "all of it at first"
        );

        app.focus = Focus::Messages;
        press(&mut app, KeyCode::Char('?'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        app.settings_menu.as_mut().unwrap().selected = SettingsMenu::NOTIFY_TEXT;
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(app.settings.notification_text, NotificationText::Chat);
        assert_eq!(shown(&app), ("Alice".into(), "New message".into()));
        assert_eq!(
            Settings::load(&app.settings_path)
                .unwrap()
                .notification_text,
            NotificationText::Chat,
            "saved"
        );

        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(shown(&app), ("Telegram".into(), "New message".into()));
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            app.settings.notification_text,
            NotificationText::All,
            "round again"
        );
    }

    #[test]
    fn a_secret_chat_taken_although_the_setting_says_not_is_told() {
        use tdlib_rs::enums::NotificationGroupType;
        use tdlib_rs::types::Notification;
        let mut app = test_app("secret-taken");
        let chat_id = chat_with_chardy(&mut app, Some(crate::secret::SecretState::Ready));
        let update = |app: &mut App| {
            app.on_notifications(UpdateNotificationGroup {
                notification_group_id: 1,
                r#type: NotificationGroupType::SecretChat,
                chat_id,
                notification_settings_chat_id: chat_id,
                notification_sound_id: 0,
                total_count: 1,
                added_notifications: vec![Notification {
                    id: 1,
                    date: unix_now(),
                    is_silent: false,
                    r#type: NotificationType::NewSecretChat,
                }],
                removed_notification_ids: Vec::new(),
            });
        };
        update(&mut app);
        let status = app.status.take().unwrap_or_default();
        assert!(status.contains("Chardy started a secret chat"), "{status}");
        assert!(status.contains(":leave ends it"), "{status}");

        app.settings.accept_secret_chats = true;
        update(&mut app);
        assert_eq!(app.status, None, "taken as asked");
    }

    #[test]
    fn logging_out_says_secret_chats_go_too() {
        let mut app = test_app("secret-logout");
        // The demo's chats have one with Alex.
        command(&mut app, "logout");
        let lines = app.confirm.take().expect("asks").lines.join(" ");
        assert!(lines.contains("Your secret chats go too"), "{lines}");
        app.chats = Chats::default();
        command(&mut app, "logout");
        let lines = app.confirm.take().expect("asks").lines.join(" ");
        assert!(!lines.contains("secret chats"), "{lines}");
    }

    /// The open chat's message ids, oldest first.
    fn message_ids(app: &App) -> Vec<i64> {
        app.open
            .as_ref()
            .unwrap()
            .messages
            .keys()
            .copied()
            .collect()
    }

    #[test]
    fn gu_goes_to_the_first_unread_message_and_ctrl_o_comes_back() {
        let mut app = test_app("unread");
        app.focus = Focus::Messages;
        let (none, ctrl) = (KeyModifiers::NONE, KeyModifiers::CONTROL);
        let cursor = |app: &App| app.open.as_ref().unwrap().selected;

        press(&mut app, KeyCode::Char('g'), none);
        press(&mut app, KeyCode::Char('u'), none);
        assert_eq!(app.status.as_deref(), Some("No unread messages"));

        // Opened with the second message the last one read.
        let ids = message_ids(&app);
        let read = ids[1];
        let open = app.open.as_mut().unwrap();
        open.unread_line = Some(read);
        let first = open.first_unread(read).unwrap();
        press(&mut app, KeyCode::Char('g'), none);
        press(&mut app, KeyCode::Char('u'), none);
        assert_eq!(cursor(&app), Some(first));
        press(&mut app, KeyCode::Char('o'), ctrl);
        assert_eq!(cursor(&app), None, "back on the newest");
    }

    #[test]
    fn gm_goes_to_the_oldest_unread_mention_which_seeing_reads() {
        let mut app = test_app("mentions");
        app.focus = Focus::Messages;
        let none = KeyModifiers::NONE;
        let chat = app.open.as_ref().unwrap().chat_id;
        let ids = message_ids(&app);
        let (older, newer) = (ids[1], ids[3]);
        let cursor = |app: &App| app.open.as_ref().unwrap().selected;

        // On the newest, following new ones, nothing is newer.
        press(&mut app, KeyCode::Char('g'), none);
        press(&mut app, KeyCode::Char('M'), none);
        assert_eq!(app.status.as_deref(), Some("No newer mentions"));

        // `gm` asks TDLib, which tests can't: what it asked is set here.
        app.chats.set_mentions(chat, 2);
        for id in [older, newer] {
            let open = app.open.as_mut().unwrap();
            open.messages.get_mut(&id).unwrap().mention = true;
        }
        app.open.as_mut().unwrap().mentions_asked = Some(Mentions::Unread);
        // An answer for another chat, or to another question, moves nothing.
        app.on_mentions((chat + 1, None), Mentions::Unread, Some(vec![newer]));
        app.on_mentions((chat, None), Mentions::Before(0), Some(vec![newer]));
        assert_eq!(cursor(&app), None);
        app.on_mentions((chat, None), Mentions::Unread, Some(vec![newer, older]));
        assert_eq!(cursor(&app), Some(older));
        assert!(app.jumps.can_go_back(), "Ctrl-o comes back");
        // Once more, nobody asked.
        app.on_mentions((chat, None), Mentions::Unread, Some(vec![newer]));
        assert_eq!(cursor(&app), Some(older));

        // On screen, with nothing over it, it's read.
        assert_eq!(app.seen_unread(), [older]);
        assert!(app.open.as_ref().unwrap().messages[&newer].mention);

        // Seen ones, from the cursor back, or on.
        app.open.as_mut().unwrap().mentions_asked = Some(Mentions::Before(older));
        app.on_mentions((chat, None), Mentions::Before(older), Some(vec![]));
        assert_eq!(app.status.as_deref(), Some("No older mentions"));
        app.open.as_mut().unwrap().mentions_asked = Some(Mentions::After(older));
        app.on_mentions(
            (chat, None),
            Mentions::After(older),
            Some(vec![newer, older]),
        );
        assert_eq!(cursor(&app), Some(newer));
    }

    #[test]
    fn gm_picks_the_oldest_unseen_mention_or_the_nearest_one_before_or_after() {
        // Newest first, as TDLib finds them; a page from a message has it too.
        let found = [90, 70, 50, 30];
        assert_eq!(Mentions::Unread.pick(&found), Some(30));
        assert_eq!(Mentions::Before(0).pick(&found), Some(90), "the newest");
        assert_eq!(Mentions::Before(70).pick(&found), Some(50));
        assert_eq!(Mentions::After(70).pick(&found), Some(90));
        assert_eq!(Mentions::After(90).pick(&found), None);
        assert_eq!(Mentions::Before(30).pick(&found), None);
    }

    #[test]
    fn g_e_shifted_looks_on_from_the_newest_of_a_page_until_nothing_is_newer() {
        let (back, on) = (Mentions::ReactedBefore(50), Mentions::ReactedAfter(50));
        assert_eq!(back.next_page(50, &[40, 30], 30), 30, "TDLib's next one");
        assert_eq!(on.next_page(50, &[90, 70, 50], 50), 90);
        // The end of the chat: only what it started from, and older ones.
        assert_eq!(on.next_page(90, &[90, 70, 50], 50), 0);
        assert_eq!(on.next_page(90, &[], 0), 0);
    }

    #[test]
    fn a_mention_is_not_read_under_a_popup_while_away_or_in_a_secret_chat() {
        let mut app = test_app("mentions-unseen");
        app.focus = Focus::Messages;
        let id = message_ids(&app)[2];
        let open = app.open.as_mut().unwrap();
        open.selected = Some(id);
        open.messages.get_mut(&id).unwrap().mention = true;
        assert_eq!(app.seen_unread(), [id]);

        app.chat_info = Some(ChatInfo::new(1));
        assert!(app.seen_unread().is_empty(), "a popup is over it");
        app.chat_info = None;
        app.terminal_focused = false;
        assert!(app.seen_unread().is_empty(), "nobody is there");
        app.terminal_focused = true;
        app.focus = Focus::Input;
        assert!(app.seen_unread().is_empty(), "writing");
        app.focus = Focus::Messages;
        app.open.as_mut().unwrap().loading = Some(Page::Around(id));
        assert!(app.seen_unread().is_empty(), "on its way elsewhere");
        app.open.as_mut().unwrap().loading = None;
        // Seeing a voice message isn't playing it.
        app.open
            .as_mut()
            .unwrap()
            .messages
            .get_mut(&id)
            .unwrap()
            .unplayed = true;
        assert!(app.seen_unread().is_empty(), "not played");

        // Read all at once on another device.
        let chat = app.open.as_ref().unwrap().chat_id;
        app.on_update(Update::ChatUnreadMentionCount(
            tdlib_rs::types::UpdateChatUnreadMentionCount {
                chat_id: chat,
                unread_mention_count: 0,
            },
        ));
        assert!(!app.open.as_ref().unwrap().messages[&id].mention);

        // In a secret chat it would start the timers of what's before it.
        let mut app = test_app("mentions-secret");
        open_chardy(&mut app, Some(SecretState::Ready));
        app.focus = Focus::Messages;
        let open = app.open.as_mut().unwrap();
        open.add_page(Page::Latest, crate::messages::tests::page([1, 2, 3]));
        open.messages.get_mut(&2).unwrap().mention = true;
        open.selected = Some(2);
        assert!(app.seen_unread().is_empty());
    }

    /// Message `id` of the open chat, yours, with reactions you haven't seen.
    fn reacted_to(app: &mut App, id: i64) {
        let msg = app.open.as_mut().unwrap().messages.get_mut(&id).unwrap();
        (msg.outgoing, msg.unread_reactions) = (true, true);
    }

    fn reactions_unread(app: &App, id: i64) -> bool {
        app.open.as_ref().unwrap().messages[&id].unread_reactions
    }

    #[test]
    fn reactions_to_yours_are_read_once_the_cursor_is_on_them_in_front_of_you() {
        let mut app = test_app("reactions-read");
        app.focus = Focus::Messages;
        let id = message_ids(&app)[2];
        reacted_to(&mut app, id);
        app.open.as_mut().unwrap().selected = Some(id);

        app.chat_info = Some(ChatInfo::new(1));
        app.mark_seen();
        assert!(reactions_unread(&app, id), "a popup is over it");
        app.chat_info = None;
        app.terminal_focused = false;
        app.mark_seen();
        assert!(reactions_unread(&app, id), "nobody is there");
        app.terminal_focused = true;
        app.focus = Focus::Input;
        app.mark_seen();
        assert!(reactions_unread(&app, id), "writing");
        app.focus = Focus::Messages;
        app.open.as_mut().unwrap().selected = Some(message_ids(&app)[1]);
        app.mark_seen();
        assert!(reactions_unread(&app, id), "the cursor is elsewhere");

        app.open.as_mut().unwrap().selected = Some(id);
        assert_eq!(app.seen_unread(), [id]);
        app.mark_seen();
        assert!(!reactions_unread(&app, id), "viewed");
        assert!(app.seen_unread().is_empty(), "once");

        // Following the newest, the cursor is on it.
        let newest = *message_ids(&app).last().unwrap();
        reacted_to(&mut app, newest);
        app.open.as_mut().unwrap().selected = None;
        app.mark_seen();
        assert!(!reactions_unread(&app, newest));

        // In a secret chat it would start the timers of what's before it.
        let mut app = test_app("reactions-secret");
        open_chardy(&mut app, Some(SecretState::Ready));
        app.focus = Focus::Messages;
        let open = app.open.as_mut().unwrap();
        open.add_page(Page::Latest, crate::messages::tests::page([1, 2, 3]));
        open.selected = Some(2);
        reacted_to(&mut app, 2);
        app.mark_seen();
        assert!(reactions_unread(&app, 2));
    }

    #[test]
    fn a_reminder_in_saved_messages_is_read_though_everything_there_is_yours() {
        let mut app = test_app("reminder-read");
        app.focus = Focus::Messages;
        let chat_id = app.open.as_ref().unwrap().chat_id;
        for msg in app.open.as_mut().unwrap().messages.values_mut() {
            (msg.outgoing, msg.state) = (true, SendState::Sent);
        }
        let ids = message_ids(&app);
        let [.., sent, newest] = ids[..] else {
            panic!("{ids:?}")
        };
        let seen = |app: &App| app.open.as_ref().unwrap().seen;
        app.mark_seen();
        assert_eq!(seen(&app), 0, "yours count as read in any other chat");

        app.chats.set_my_id(chat_id);
        app.terminal_focused = false;
        app.mark_seen();
        assert_eq!(seen(&app), 0, "nobody is there");
        app.terminal_focused = true;
        // One on its way has no id of Telegram's to read up to.
        let open = app.open.as_mut().unwrap();
        open.messages.get_mut(&newest).unwrap().state = SendState::Pending;
        app.mark_seen();
        assert_eq!(seen(&app), sent);
        let open = app.open.as_mut().unwrap();
        open.messages.get_mut(&newest).unwrap().state = SendState::Sent;
        app.mark_seen();
        assert_eq!(seen(&app), newest);
    }

    #[test]
    fn the_cursor_on_an_album_reads_the_reactions_on_every_photo_of_it() {
        let mut app = test_app("reactions-album");
        app.focus = Focus::Messages;
        let ids = message_ids(&app);
        let (first, second) = (ids[1], ids[2]);
        make_photo(&mut app, first, 50);
        make_photo(&mut app, second, 60);
        for id in [first, second] {
            let msg = app.open.as_mut().unwrap().messages.get_mut(&id).unwrap();
            (msg.album, msg.state) = (7, SendState::Sent);
        }
        reacted_to(&mut app, second);
        app.open.as_mut().unwrap().selected = Some(first);
        assert_eq!(app.seen_unread(), [second]);
        app.mark_seen();
        assert!(!reactions_unread(&app, second), "one bubble, seen whole");
    }

    #[test]
    fn unread_reactions_follow_tdlib() {
        use tdlib_rs::enums::{MessageSender, ReactionType};
        use tdlib_rs::types::{
            MessageSenderUser, ReactionTypeEmoji, UnreadReaction, UpdateChatUnreadReactionCount,
            UpdateMessageUnreadReactions,
        };
        let mut app = test_app("reactions-updates");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        let ids = message_ids(&app);
        let heart = UnreadReaction {
            r#type: ReactionType::Emoji(ReactionTypeEmoji {
                emoji: "❤".into()
            }),
            sender_id: MessageSender::User(MessageSenderUser { user_id: 2 }),
            is_big: false,
        };
        let update = |id, reactions: Vec<UnreadReaction>, count| {
            Update::MessageUnreadReactions(UpdateMessageUnreadReactions {
                chat_id,
                message_id: id,
                unread_reactions: reactions,
                unread_reaction_count: count,
            })
        };
        app.on_update(update(ids[1], vec![heart.clone()], 1));
        app.on_update(update(ids[2], vec![heart], 2));
        assert!(reactions_unread(&app, ids[1]) && reactions_unread(&app, ids[2]));
        assert_eq!(app.chats.get(chat_id).unwrap().reactions, 2);
        assert_eq!(app.unread_reactions(), 2);
        app.focus = Focus::Messages;
        assert!(screen(&mut app)[19].contains("ge reaction"), "hinted");

        app.on_update(update(ids[1], Vec::new(), 1));
        assert!(!reactions_unread(&app, ids[1]));
        assert_eq!(app.chats.get(chat_id).unwrap().reactions, 1);

        // Read all at once, elsewhere: TDLib may not say so of each.
        app.on_update(Update::ChatUnreadReactionCount(
            UpdateChatUnreadReactionCount {
                chat_id,
                unread_reaction_count: 0,
            },
        ));
        assert!(!reactions_unread(&app, ids[2]));
        assert_eq!(app.unread_reactions(), 0);
        assert!(!screen(&mut app)[19].contains("ge reaction"));
    }

    #[test]
    fn ge_goes_to_the_oldest_unread_reaction_and_drops_stale_answers() {
        let mut app = test_app("reactions-ge");
        app.focus = Focus::Messages;
        let none = KeyModifiers::NONE;
        let chat = app.open.as_ref().unwrap().chat_id;
        let ids = message_ids(&app);
        let (older, newer) = (ids[1], ids[3]);
        let cursor = |app: &App| app.open.as_ref().unwrap().selected;
        for id in [older, newer] {
            let open = app.open.as_mut().unwrap();
            open.set_unread_reactions(id, true);
        }
        app.chats.set_reactions(chat, 2);

        press(&mut app, KeyCode::Char('g'), none);
        press(&mut app, KeyCode::Char('e'), none);
        assert_eq!(
            app.open.as_ref().unwrap().mentions_asked,
            Some(Mentions::Reactions),
            "asks TDLib"
        );
        // An answer for another chat, or to another question, moves nothing.
        app.on_mentions((chat + 1, None), Mentions::Reactions, Some(vec![newer]));
        app.on_mentions((chat, None), Mentions::Unread, Some(vec![newer]));
        assert_eq!(cursor(&app), None);
        // Nor one that comes while a popup holds the keys.
        app.chat_info = Some(ChatInfo::new(chat));
        app.on_mentions((chat, None), Mentions::Reactions, Some(vec![newer]));
        assert_eq!(cursor(&app), None);
        app.chat_info = None;
        app.open.as_mut().unwrap().mentions_asked = Some(Mentions::Reactions);
        app.on_mentions((chat, None), Mentions::Reactions, Some(vec![newer, older]));
        assert_eq!(cursor(&app), Some(older), "the oldest");
        assert!(app.jumps.can_go_back(), "Ctrl-o comes back");
        // Once more, nobody asked.
        app.on_mentions((chat, None), Mentions::Reactions, Some(vec![newer]));
        assert_eq!(cursor(&app), Some(older));

        app.open.as_mut().unwrap().mentions_asked = Some(Mentions::Reactions);
        app.on_mentions((chat, None), Mentions::Reactions, Some(vec![]));
        assert_eq!(
            app.open.as_ref().unwrap().mentions_asked,
            Some(Mentions::ReactedBefore(older)),
            "none unseen after all: on to the seen ones"
        );

        // From the chat list, the chat under the cursor opens first.
        app.focus = Focus::Chats;
        app.open = None;
        press(&mut app, KeyCode::Char('g'), none);
        press(&mut app, KeyCode::Char('e'), none);
        assert_eq!(app.focus, Focus::Messages);
        let open = app.open.as_ref().expect("opened");
        assert_eq!(open.mentions_asked, Some(Mentions::Reactions));
    }

    #[test]
    fn an_answer_from_before_a_message_was_seen_doesnt_go_back_to_it() {
        let mut app = test_app("reactions-seen-meanwhile");
        app.focus = Focus::Messages;
        let chat = app.open.as_ref().unwrap().chat_id;
        let ids = message_ids(&app);
        let (seen, unseen) = (ids[1], ids[3]);
        for ask in [Mentions::Reactions, Mentions::Unread] {
            let open = app.open.as_mut().unwrap();
            open.selected = Some(seen);
            let msg = open.messages.get_mut(&unseen).unwrap();
            (msg.unread_reactions, msg.mention) = (true, true);
            open.mentions_asked = Some(ask);
            app.on_mentions((chat, None), ask, Some(vec![unseen, seen]));
            assert_eq!(app.open.as_ref().unwrap().selected, Some(unseen), "{ask:?}");
        }
    }

    #[test]
    fn ge_and_gm_on_a_forum_say_its_topics_have_them() {
        let mut app = test_app("reactions-forum-list");
        let (forum_id, _) = open_forum(&mut app);
        app.selected = Some(forum_id);
        let mut said = |key, reactions| {
            app.chats.set_reactions(forum_id, reactions);
            app.focus = Focus::Chats;
            app.status = None;
            press(&mut app, KeyCode::Char('g'), KeyModifiers::NONE);
            press(&mut app, KeyCode::Char(key), KeyModifiers::NONE);
            assert_eq!(app.focus, Focus::Topics);
            app.status.clone().unwrap_or_default()
        };
        assert!(said('e', 1).contains("ge on a topic"));
        assert!(said('e', 0).contains("ge on a topic"), "seen ones, too");
        assert!(said('m', 0).contains("gm on a topic"));
    }

    #[test]
    fn once_all_reactions_are_seen_ge_goes_back_through_them_and_g_e_shifted_on() {
        let mut app = test_app("reactions-seen-ones");
        app.focus = Focus::Messages;
        let place = app.open.as_ref().unwrap().place();
        let ids = message_ids(&app);
        let asked = |app: &mut App, key| {
            app.open.as_mut().unwrap().mentions_asked = None;
            app.status = None;
            press(app, KeyCode::Char('g'), KeyModifiers::NONE);
            press(app, KeyCode::Char(key), KeyModifiers::NONE);
            app.open.as_ref().unwrap().mentions_asked
        };
        let newest = app.open.as_ref().unwrap().cursor_id().unwrap();
        // On the newest, following new ones, nothing is newer.
        assert_eq!(asked(&mut app, 'E'), None);
        assert_eq!(app.status.as_deref(), Some("No newer reactions"));

        // Unseen ones first, then those before the cursor.
        app.chats.set_reactions(place.0, 1);
        assert_eq!(asked(&mut app, 'e'), Some(Mentions::Reactions));
        app.chats.set_reactions(place.0, 0);
        let before = Mentions::ReactedBefore(newest);
        assert_eq!(asked(&mut app, 'e'), Some(before));
        app.on_mentions(place, before, Some(vec![ids[1], ids[0]]));
        assert_eq!(app.open.as_ref().unwrap().selected, Some(ids[1]));
        assert!(app.jumps.can_go_back(), "Ctrl-o comes back");
        assert_eq!(app.seen_unread(), [] as [i64; 0], "seen already");

        let after = Mentions::ReactedAfter(ids[1]);
        assert_eq!(asked(&mut app, 'E'), Some(after));
        app.on_mentions(place, after, Some(vec![ids[3], ids[2], ids[0]]));
        assert_eq!(app.open.as_ref().unwrap().selected, Some(ids[2]), "nearest");

        for (ask, said) in [
            (Mentions::ReactedBefore(0), "Nobody reacted to you here"),
            (Mentions::ReactedBefore(ids[2]), "No older reactions"),
            (Mentions::ReactedAfter(ids[2]), "No newer reactions"),
        ] {
            app.open.as_mut().unwrap().mentions_asked = Some(ask);
            app.on_mentions(place, ask, Some(vec![]));
            assert_eq!(app.status.as_deref(), Some(said));
        }
    }

    #[test]
    fn ge_says_how_far_it_looked_when_it_gave_up_unless_nobody_waits_for_it() {
        let mut app = test_app("reactions-cut");
        app.focus = Focus::Messages;
        let (chat_id, topic) = app.open.as_ref().unwrap().place();
        let ask = Mentions::ReactedBefore(9);
        let mut said = |asked| {
            app.status = None;
            app.open.as_mut().unwrap().mentions_asked = asked;
            app.on_tg(TgEvent::Mentions {
                chat_id,
                topic,
                ask,
                ids: Some(vec![]),
                cut: true,
            });
            app.status.clone()
        };
        let far = said(Some(ask)).unwrap();
        assert!(far.contains("1000"), "{far}");
        assert_eq!(said(Some(Mentions::Unread)), None);
    }

    #[test]
    fn moving_while_ge_or_gm_is_on_its_way_drops_its_answer() {
        let mut app = test_app("reactions-moved");
        app.focus = Focus::Messages;
        let place = app.open.as_ref().unwrap().place();
        let ids = message_ids(&app);
        let key = |c| Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        for ask in [Mentions::ReactedBefore(ids[4]), Mentions::Unread] {
            for (pressed, gone) in [('k', true), ('g', false)] {
                let open = app.open.as_mut().unwrap();
                (open.selected, open.mentions_asked) = (Some(ids[4]), Some(ask));
                app.pending_g = false;
                app.on_terminal_event(key(pressed));
                app.on_mentions(place, ask, Some(vec![ids[0]]));
                let to = if gone { ids[3] } else { ids[0] };
                assert_eq!(app.open.as_ref().unwrap().selected, Some(to), "{ask:?}");
            }
        }
    }

    #[test]
    fn ge_on_a_second_chat_waits_for_its_answer_though_the_first_never_came() {
        let mut app = test_app("reactions-two-chats");
        let chats: Vec<i64> = app.chats.ids()[..2].to_vec();
        for chat in chats {
            app.chats.set_reactions(chat, 1);
            app.focus = Focus::Chats;
            app.selected = Some(chat);
            for c in ['g', 'e'] {
                let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
                app.on_terminal_event(Event::Key(key));
            }
            let open = app.open.as_ref().unwrap();
            assert_eq!(open.chat_id, chat);
            assert_eq!(open.mentions_asked, Some(Mentions::Reactions));
        }
    }

    #[test]
    fn a_search_that_moved_the_cursor_keeps_it_from_a_late_ge() {
        let mut app = test_app("reactions-late-search");
        app.focus = Focus::Messages;
        let place = app.open.as_ref().unwrap().place();
        let ids = message_ids(&app);
        let ask = Mentions::ReactedBefore(ids[4]);
        app.open.as_mut().unwrap().mentions_asked = Some(ask);
        // As a found match does, once TDLib says where it is.
        app.jump_to_message(Pane::Chat, ids[2]);
        app.on_mentions(place, ask, Some(vec![ids[0]]));
        assert_eq!(app.open.as_ref().unwrap().selected, Some(ids[2]));
    }

    #[test]
    fn while_a_chat_is_still_opening_ge_leaves_no_way_back_to_its_unseen_newest() {
        let mut app = test_app("reactions-opening");
        app.focus = Focus::Messages;
        let ids = message_ids(&app);
        let open = app.open.as_mut().unwrap();
        let place = open.place();
        let loaded = std::mem::take(&mut open.messages);
        open.open_at_unread(ids[1]);
        // Newer than nothing: there's no cursor to go on from.
        for key in ['E', 'M'] {
            app.go_to_mention(key, false);
            assert_eq!(app.open.as_ref().unwrap().mentions_asked, None);
        }
        for loaded in [BTreeMap::new(), loaded] {
            let ask = Mentions::ReactedBefore(0);
            let open = app.open.as_mut().unwrap();
            open.messages = loaded;
            (open.selected, open.mentions_asked) = (None, Some(ask));
            open.unread_after = Some(ids[1]);
            app.on_mentions(place, ask, Some(vec![ids[0]]));
            assert!(!app.jumps.can_go_back(), "Ctrl-o would read them all");
        }

        // Nor once `j`, with nothing loaded to move to, gave up on the first.
        let open = app.open.as_mut().unwrap();
        open.messages.clear();
        open.selected = None;
        open.open_at_unread(ids[1]);
        app.move_message_cursor(Pane::Chat, 1);
        let ask = Mentions::ReactedBefore(0);
        app.open.as_mut().unwrap().mentions_asked = Some(ask);
        app.on_mentions(place, ask, Some(vec![ids[0]]));
        assert!(!app.jumps.can_go_back());
    }

    #[test]
    fn in_a_topic_not_described_yet_ge_and_gm_ask_for_the_unseen_ones() {
        let mut app = test_app("reactions-topic-unknown");
        let _ = open_forum(&mut app);
        app.enter_topic(987);
        app.focus = Focus::Messages;
        assert!(app.forum.as_ref().unwrap().get(987).is_none());
        let place = app.open.as_ref().unwrap().place();
        let seen = [Mentions::ReactedBefore(0), Mentions::Before(0)];
        for (key, ask, then) in [
            ('e', Mentions::Reactions, seen[0]),
            ('m', Mentions::Unread, seen[1]),
        ] {
            app.go_to_mention(key, false);
            assert_eq!(app.open.as_ref().unwrap().mentions_asked, Some(ask));
            // With none unseen, it goes on to the seen ones, as elsewhere.
            app.on_mentions(place, ask, Some(vec![]));
            assert_eq!(app.open.as_ref().unwrap().mentions_asked, Some(then));
            assert_eq!(app.status, None);
        }
        // It may have unread messages, which Ctrl-o would read at its newest.
        app.jumps = Jumps::default();
        app.on_mentions(place, seen[1], Some(vec![5]));
        assert!(!app.jumps.can_go_back());
    }

    #[test]
    fn ge_and_gm_from_the_list_stay_on_the_cursors_message_and_go_up_only_from_it() {
        let mut app = test_app("reactions-from-list");
        let place = app.open.as_ref().unwrap().place();
        let ids = message_ids(&app);
        let (older, newest) = (ids[1], *ids.last().unwrap());
        app.selected = Some(place.0);
        let g = |app: &mut App, key, focus| {
            app.focus = focus;
            press(app, KeyCode::Char('g'), KeyModifiers::NONE);
            press(app, KeyCode::Char(key), KeyModifiers::NONE);
            app.open.as_ref().unwrap().mentions_asked.unwrap()
        };
        let found = Some(vec![newest, older]);
        for (key, unseen) in [('e', Mentions::Reactions), ('m', Mentions::Unread)] {
            // On the newest, as the chat opens, then on it once it's selected.
            for selected in [None, Some(newest)] {
                app.open.as_mut().unwrap().selected = selected;
                let ask = g(&mut app, key, Focus::Chats);
                app.on_mentions(place, ask, found.clone());
                let open = app.open.as_ref().unwrap();
                assert_eq!(open.cursor_id(), Some(newest), "{key}");
            }
            // An unseen one that opening the chat has read by the answer.
            app.chats.set_reactions(place.0, 1);
            app.chats.set_mentions(place.0, 1);
            assert_eq!(g(&mut app, key, Focus::Chats), unseen);
            app.on_mentions(place, unseen, Some(vec![]));
            let then = app.open.as_ref().unwrap().mentions_asked.unwrap();
            app.on_mentions(place, then, found.clone());
            assert_eq!(app.open.as_ref().unwrap().selected, Some(newest), "{key}");
            app.chats.set_reactions(place.0, 0);
            app.chats.set_mentions(place.0, 0);

            // From the message itself, up.
            let ask = g(&mut app, key, Focus::Messages);
            app.on_mentions(place, ask, found.clone());
            assert_eq!(app.open.as_ref().unwrap().selected, Some(older), "{key}");
        }
    }

    #[test]
    fn ge_that_stays_on_the_newest_goes_on_following_new_messages() {
        let mut app = test_app("reactions-follow");
        app.focus = Focus::Messages;
        let place = app.open.as_ref().unwrap().place();
        let newest = *message_ids(&app).last().unwrap();
        for ask in [Mentions::ReactedBefore(0), Mentions::Reactions] {
            app.open.as_mut().unwrap().mentions_asked = Some(ask);
            app.on_mentions(place, ask, Some(vec![newest]));
            let open = app.open.as_ref().unwrap();
            assert_eq!((open.selected, open.cursor_id()), (None, Some(newest)));
        }
        assert_eq!(app.seen_unread(), [newest], "still read there");
        assert!(!app.jumps.can_go_back(), "it went nowhere");
    }

    #[test]
    fn ge_that_stays_isnt_moved_by_the_search_for_the_first_unread() {
        let mut app = test_app("reactions-stay-unread");
        app.focus = Focus::Messages;
        let place = app.open.as_ref().unwrap().place();
        let oldest = message_ids(&app)[0];
        let ask = Mentions::ReactedBefore(0);
        let open = app.open.as_mut().unwrap();
        // Nothing read yet: on the oldest loaded while older ones load.
        (open.selected, open.unread_after) = (Some(oldest), Some(0));
        open.mentions_asked = Some(ask);
        app.on_mentions(place, ask, Some(vec![oldest]));
        let open = app.open.as_ref().unwrap();
        assert_eq!((open.selected, open.unread_after), (Some(oldest), None));
    }

    #[test]
    fn ge_takes_an_album_as_one_message() {
        let mut app = test_app("reactions-album-ge");
        let ids = message_ids(&app);
        let (first, last) = (ids[1], ids[3]);
        for &id in &ids[1..=3] {
            make_photo(&mut app, id, 50);
            let msg = app.open.as_mut().unwrap().messages.get_mut(&id).unwrap();
            (msg.album, msg.state) = (7, SendState::Sent);
            msg.outgoing = true;
        }
        app.focus = Focus::Messages;
        let place = app.open.as_ref().unwrap().place();
        let found = Some(vec![last, first, ids[0]]);
        for on in [first, last] {
            // From the list it stays, whichever photo was reacted to.
            app.open.as_mut().unwrap().selected = Some(on);
            app.go_to_mention('e', true);
            let ask = app.open.as_ref().unwrap().mentions_asked.unwrap();
            app.on_mentions(place, ask, found.clone());
            assert_eq!(app.open.as_ref().unwrap().selected, Some(on));
            // From the album, up past all of it.
            app.go_to_mention('e', false);
            let ask = app.open.as_ref().unwrap().mentions_asked.unwrap();
            app.on_mentions(place, ask, found.clone());
            assert_eq!(app.open.as_ref().unwrap().selected, Some(ids[0]));
            app.open.as_mut().unwrap().selected = Some(on);
            app.go_to_mention('E', false);
            let ask = app.open.as_ref().unwrap().mentions_asked;
            assert_eq!(ask, Some(Mentions::ReactedAfter(last)));
        }
    }

    #[test]
    fn ge_again_goes_on_from_the_message_its_still_loading() {
        let mut app = test_app("reactions-again");
        app.focus = Focus::Messages;
        let place = app.open.as_ref().unwrap().place();
        let newest = *message_ids(&app).last().unwrap();
        let asked = |app: &App| app.open.as_ref().unwrap().mentions_asked;
        app.go_to_mention('e', false);
        assert_eq!(asked(&app), Some(Mentions::ReactedBefore(newest)));
        // The last key counts: with nothing newer, `ge` isn't awaited either.
        app.go_to_mention('E', false);
        assert_eq!(asked(&app), None);
        app.go_to_mention('e', false);
        // One that isn't loaded.
        app.on_mentions(place, Mentions::ReactedBefore(newest), Some(vec![-7]));
        let loading = app.open.as_ref().unwrap().loading;
        assert_eq!(loading, Some(Page::Around(-7)));
        app.go_to_mention('e', false);
        assert_eq!(asked(&app), Some(Mentions::ReactedBefore(-7)));
        app.go_to_mention('E', false);
        assert_eq!(asked(&app), Some(Mentions::ReactedAfter(-7)));
    }

    #[test]
    fn a_secret_chat_has_no_reactions_to_ask_for() {
        let mut app = test_app("reactions-none-secret");
        open_chardy(&mut app, Some(SecretState::Ready));
        app.focus = Focus::Messages;
        press(&mut app, KeyCode::Char('g'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('e'), KeyModifiers::NONE);
        assert_eq!(app.open.as_ref().unwrap().mentions_asked, None);
        assert_eq!(app.status.as_deref(), Some("Nobody reacted to you here"));
    }

    #[test]
    fn a_forum_whose_mentions_and_reactions_were_all_seen_elsewhere_marks_no_topic() {
        use tdlib_rs::types::{UpdateChatUnreadMentionCount, UpdateChatUnreadReactionCount};
        let mut app = test_app("reactions-forum-all-read");
        let (forum_id, read_to) = open_forum(&mut app);
        let marked = ForumTopic {
            unread_reaction_count: 1,
            unread_mention_count: 1,
            ..read_to(32, 120, 120)
        };
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: app.topics_asked,
            page: Some(topics_page(vec![marked], 1)),
        });
        let counts = |app: &App| {
            let topic = app.forum.as_ref().unwrap().get(32).unwrap();
            (topic.reactions, topic.mentions)
        };
        let reactions = |count| {
            Update::ChatUnreadReactionCount(UpdateChatUnreadReactionCount {
                chat_id: forum_id,
                unread_reaction_count: count,
            })
        };
        app.on_update(reactions(1));
        assert_eq!(counts(&app), (1, 1), "some are left");
        app.on_update(reactions(0));
        assert_eq!(counts(&app), (0, 1));
        app.on_update(Update::ChatUnreadMentionCount(
            UpdateChatUnreadMentionCount {
                chat_id: forum_id,
                unread_mention_count: 0,
            },
        ));
        assert_eq!(counts(&app), (0, 0));

        // TDLib leaves its own count of the topic as it was, and sends it
        // with whatever changes in the topic next.
        app.on_update(Update::ForumTopic(tdlib_rs::types::UpdateForumTopic {
            chat_id: forum_id,
            forum_topic_id: 32,
            is_pinned: true,
            last_read_inbox_message_id: 120,
            last_read_outbox_message_id: 0,
            unread_mention_count: 1,
            unread_reaction_count: 1,
            notification_settings: Default::default(),
            draft_message: None,
        }));
        let mut open = OpenChat::new(forum_id);
        open.topic = Some(32);
        app.open = Some(open);
        assert_eq!((app.unread_reactions(), app.unread_mentions()), (0, 0));
        app.chats.set_reactions(forum_id, 1);
        assert_eq!(app.unread_reactions(), 1, "the forum has one");
    }

    #[test]
    fn a_topic_ge_finds_nothing_in_is_asked_about_again_but_not_after_an_error() {
        let mut app = test_app("reactions-topic-none");
        let (forum_id, read_to) = open_forum(&mut app);
        app.chats.set_reactions(forum_id, 1);
        let stale = ForumTopic {
            unread_reaction_count: 1,
            ..read_to(32, 120, 120)
        };
        app.on_tg(TgEvent::Topics {
            chat_id: forum_id,
            request: app.topics_asked,
            page: Some(topics_page(vec![stale], 1)),
        });
        let mut open = OpenChat::new(forum_id);
        open.topic = Some(32);
        app.open = Some(open);
        app.focus = Focus::Messages;
        let place = (forum_id, Some(32));
        let answer = |app: &mut App, ids| {
            app.open.as_mut().unwrap().mentions_asked = Some(Mentions::Reactions);
            app.on_mentions(place, Mentions::Reactions, ids);
            app.forum.as_ref().unwrap().asking(32)
        };
        assert!(!answer(&mut app, None), "TDLib couldn't say");
        assert!(answer(&mut app, Some(vec![])));
        let asked = app.open.as_ref().unwrap().mentions_asked;
        assert_eq!(asked, Some(Mentions::ReactedBefore(0)), "the seen ones");
        // Someone may have reacted meanwhile: TDLib says, not this.
        assert_eq!(app.unread_reactions(), 1);
        app.on_tg(TgEvent::Topic {
            chat_id: forum_id,
            topic_id: 32,
            topic: Some(Box::new(read_to(32, 120, 120))),
        });
        assert_eq!(app.unread_reactions(), 0);
    }

    #[test]
    fn ge_goes_to_what_tdlib_lists_though_it_looks_seen_and_reads_it() {
        let mut app = test_app("reactions-seen-asking");
        app.focus = Focus::Messages;
        let place = app.open.as_ref().unwrap().place();
        let ids = message_ids(&app);
        let mut ask = |ask, ids| {
            app.status = None;
            app.open.as_mut().unwrap().mentions_asked = Some(ask);
            app.on_mentions(place, ask, Some(ids));
            app.mark_seen();
            let open = app.open.as_ref().unwrap();
            let back = app.jumps.can_go_back();
            (open.cursor_id(), open.selected, app.status.clone(), back)
        };
        // Opened from the list, the chat shows its newest, which reads it.
        let newest = *ids.last().unwrap();
        let on_it = (Some(newest), None, None, false);
        assert_eq!(ask(Mentions::Reactions, vec![newest]), on_it);
        // Loaded before someone reacted to it, it says nothing of that.
        let there = (Some(ids[1]), Some(ids[1]), None, true);
        assert_eq!(ask(Mentions::Reactions, vec![ids[1]]), there);
        assert_eq!(ask(Mentions::Unread, vec![ids[1]]), there);
        assert!(!reactions_unread(&app, ids[1]), "seen, so read");

        // Not yet in front of anyone, it's still to be read.
        app.focus = Focus::Messages;
        app.open.as_mut().unwrap().mentions_asked = Some(Mentions::Reactions);
        app.on_mentions(place, Mentions::Reactions, Some(vec![ids[1]]));
        assert_eq!(app.seen_unread(), [ids[1]]);
    }

    #[test]
    fn a_voice_message_that_answers_you_stays_unread_for_gm_until_its_played() {
        let mut app = test_app("mentions-voice");
        app.focus = Focus::Messages;
        let open = app.open.as_mut().unwrap();
        let newest = open.messages.iter().rev().find(|(_, m)| !m.outgoing);
        let id = *newest.unwrap().0;
        for unplayed in [true, false] {
            let open = app.open.as_mut().unwrap();
            open.seen = 0;
            let msg = open.messages.get_mut(&id).unwrap();
            (msg.mention, msg.unplayed) = (true, unplayed);
            app.mark_seen();
            let open = app.open.as_ref().unwrap();
            assert_eq!(open.seen, id, "viewed");
            assert_eq!(open.messages[&id].mention, unplayed);
        }
    }

    #[test]
    fn nothing_is_read_under_the_info_popup_or_in_a_topic_not_known_yet() {
        let mut app = test_app("info-read");
        app.focus = Focus::Messages;
        let chat = app.open.as_ref().unwrap().chat_id;
        assert!(app.watching(chat));
        // It's as tall as the pane, over the newest messages.
        app.chat_info = Some(ChatInfo::new(chat));
        assert!(!app.watching(chat));
        app.chat_info = None;

        // A topic opened from a link opens at its first unread message once
        // TDLib says where that is; nothing is read before.
        crate::demo::show_forum(&mut app);
        app.focus = Focus::Messages;
        let (forum, topic) = app.open.as_ref().unwrap().place();
        assert!(app.watching(forum), "a topic that's loaded");
        app.open.as_mut().unwrap().topic = topic.map(|t| t + 100);
        assert!(!app.watching(forum));
    }

    #[test]
    fn i_is_about_the_chat_under_the_cursor_or_the_one_open_and_goes_down_its_members() {
        let mut app = test_app("info");
        let none = KeyModifiers::NONE;
        app.focus = Focus::Chats;
        let listed = app.selected.unwrap();
        assert_eq!(app.info_chat(), Some(listed));
        app.focus = Focus::Messages;
        let open = app.open.as_ref().map(|o| o.chat_id);
        assert_eq!(app.info_chat(), open);

        // TDLib's answer; a basic group's members come with it.
        app.chat_info = Some(ChatInfo::new(listed));
        assert!(app.busy(), "it takes the keys");
        let member = |id| crate::info::Member {
            who: Sender::User(id),
            role: crate::info::Role::Member,
            title: String::new(),
        };
        let about = crate::info::About {
            roster: crate::info::Roster::All((1..=3).map(member).collect()),
            ..Default::default()
        };
        app.on_tg(TgEvent::ChatInfo {
            chat_id: listed + 1,
            about: None,
        });
        assert!(!app.chat_info.as_ref().unwrap().failed, "another chat's");
        app.on_tg(TgEvent::ChatInfo {
            chat_id: listed,
            about: Some(Box::new(about)),
        });
        let current = |app: &App| app.chat_info.as_ref().unwrap().current().map(|m| m.who);
        press(&mut app, KeyCode::Char('j'), none);
        assert_eq!(current(&app), Some(Sender::User(2)));
        press(&mut app, KeyCode::Char('G'), none);
        assert_eq!(current(&app), Some(Sender::User(3)));
        press(&mut app, KeyCode::Char('g'), none);
        assert_eq!(current(&app), Some(Sender::User(1)));
        let rows = screen(&mut app);
        assert!(rows.iter().any(|r| r.contains("Members (3)")), "{rows:#?}");
        // Files dropped on it would leave Insert mode under it.
        let file = std::env::temp_dir().join("tuigram-test-info-drop.txt");
        std::fs::write(&file, "notes").unwrap();
        app.on_terminal_event(Event::Paste(file.display().to_string()));
        assert!(app.focus == Focus::Messages, "not Insert mode");
        assert!(app.open.as_ref().unwrap().attachments.is_empty());
        press(&mut app, KeyCode::Esc, none);
        assert!(app.chat_info.is_none());
        assert!(app.focus == Focus::Messages);

        crate::demo::show_forum(&mut app);
        app.focus = Focus::Topics;
        assert_eq!(app.info_chat(), app.forum.as_ref().map(|f| f.chat_id));
    }

    /// The demo app, speaking Russian: `App::new` speaks the settings'
    /// language, the demo's English.
    fn russian_app(tag: &str) -> App {
        let mut app = test_app(tag);
        app.settings.language = "ru".into();
        crate::lang::set(crate::lang::Lang::Ru);
        app
    }

    #[test]
    fn in_russian_the_status_bar_says_what_went_wrong_in_russian() {
        crate::lang::set(crate::lang::Lang::Ru);
        let mut app = russian_app("ru-status");
        command(&mut app, "nope");
        assert_eq!(app.status.as_deref(), Some("Нет такой команды: nope"));
        // After the key hints, which are long.
        let rows = screen_of(&mut app, 600);
        assert!(
            rows[19].contains("Нет такой команды: nope"),
            "{:?}",
            rows[19]
        );

        app.on_update(Update::ConnectionState(
            tdlib_rs::types::UpdateConnectionState {
                state: ConnectionState::WaitingForNetwork,
            },
        ));
        let rows = screen(&mut app);
        assert!(
            rows[19].starts_with(" ОБЫЧНЫЙ   Ожидание сети…"),
            "{:?}",
            rows[19]
        );
        crate::lang::set(crate::lang::Lang::En);
    }

    #[test]
    fn in_russian_a_toast_says_what_was_done() {
        crate::lang::set(crate::lang::Lang::Ru);
        let mut app = russian_app("ru-toast");
        app.focus = Focus::Chats;
        app.chats.refresh();
        app.selected = app.chats.ids().first().copied();
        press(&mut app, KeyCode::Char('a'), KeyModifiers::NONE);
        assert_eq!(
            app.toast.as_ref().map(|t| t.title.as_str()),
            Some("Перенесено в архив")
        );
        crate::lang::set(crate::lang::Lang::En);
    }

    #[test]
    fn in_russian_a_disguised_link_asks_with_the_site_on_its_own_line_and_lined_up() {
        crate::lang::set(crate::lang::Lang::Ru);
        let mut app = russian_app("ru-link");
        app.open_link_outside(Link {
            url: "https://shop.example/pay".into(),
            disguise: Some("Мой банк".into()),
        });
        let confirm = app.confirm.as_ref().expect("asks first");
        assert_eq!(confirm.title, "Открыть ссылку?");
        assert_eq!(confirm.action.verb(), "открыть");
        let rows = screen(&mut app);
        // The column what follows `label` starts in.
        let at = |label: &str| {
            let row = rows.iter().find(|r| r.contains(label)).expect(label);
            let (before, after) = row.split_once(label).unwrap();
            let gap = after.chars().take_while(|&c| c == ' ').count();
            before.chars().count() + label.chars().count() + gap
        };
        // The text, the site and the address start in one column, in the
        // order the English has them.
        let column = at("В тексте:");
        assert_eq!(at("Ведёт на:"), column);
        assert_eq!(at("Полный адрес:"), column);
        let text = rows.iter().position(|r| r.contains("Мой банк")).unwrap();
        assert!(rows[text + 1].contains("shop.example"), "{rows:#?}");
        assert!(
            rows[text + 2].contains("https://shop.example/pay"),
            "{rows:#?}"
        );
        crate::lang::set(crate::lang::Lang::En);
    }

    #[test]
    fn in_russian_logging_out_asks_in_russian_line_by_line() {
        crate::lang::set(crate::lang::Lang::Ru);
        let mut app = russian_app("ru-logout");
        command(&mut app, "logout");
        let confirm = app.confirm.as_ref().expect("asks");
        assert_eq!(confirm.title, "Выйти из аккаунта?");
        // Three lines as in English, and the demo's secret chats a fourth.
        assert_eq!(confirm.lines.len(), 4);
        let rows = screen(&mut app).join("\n");
        assert!(rows.contains(" Выйти из аккаунта? "), "{rows}");
        assert!(rows.contains("Сеанс в Telegram завершится"), "{rows}");
        assert!(rows.contains("понадобятся код и пароль"), "{rows}");
        assert!(rows.contains("Секретные чаты тоже пропадут"), "{rows}");
        crate::lang::set(crate::lang::Lang::En);
    }

    #[test]
    fn in_russian_an_invite_counts_its_members_as_russian_does() {
        crate::lang::set(crate::lang::Lang::Ru);
        let mut app = russian_app("ru-invite");
        let invite = |members, channel, by_request| Invite {
            title: "Hikers".into(),
            members,
            channel,
            badge: None,
            by_request,
        };
        app.confirm_invite(
            "https://t.me/+x".into(),
            "x".into(),
            invite(21, true, false),
        );
        let confirm = app.confirm.take().unwrap();
        assert_eq!(confirm.title, "Подписаться на канал?");
        assert_eq!(confirm.lines, ["Hikers", "Канал, 21 подписчик."]);
        assert_eq!(confirm.action.verb(), "подписаться", "as the title asks");

        app.confirm_invite("https://t.me/+x".into(), "x".into(), invite(3, false, true));
        let confirm = app.confirm.take().unwrap();
        assert_eq!(confirm.title, "Подать заявку на вступление в группу?");
        assert_eq!(confirm.action.verb(), "вступить");
        assert_eq!(
            confirm.lines,
            [
                "Hikers",
                "Группа, 3 участника.",
                "Заявку должен одобрить администратор."
            ]
        );

        // English is as it was.
        crate::lang::set(crate::lang::Lang::En);
        app.confirm_invite("https://t.me/+x".into(), "x".into(), invite(3, false, true));
        let confirm = app.confirm.take().unwrap();
        assert_eq!(confirm.title, "Ask to join this group?");
        assert_eq!(
            confirm.lines,
            [
                "Hikers",
                "A group with 3 members.",
                "An admin has to let you in."
            ]
        );
    }

    #[test]
    fn joining_says_you_are_not_in_the_chat_as_each_language_does() {
        let mut app = test_app("join-words");
        let chat_id = app.open.as_ref().unwrap().chat_id;
        app.chats.add_local(chat_id, "Hikers", None);
        let not_in = |app: &mut App, chat_id| {
            app.confirm_join(chat_id);
            app.confirm.take().unwrap().lines[0].clone()
        };
        assert_eq!(not_in(&mut app, chat_id), "You're not in Hikers.");
        crate::lang::set(crate::lang::Lang::Ru);
        assert_eq!(not_in(&mut app, chat_id), "Вы не участник: Hikers.");
        // A chat not known has no title.
        assert_eq!(not_in(&mut app, 424242), "Вы не участник: эта группа.");
        crate::lang::set(crate::lang::Lang::Vi);
        assert_eq!(not_in(&mut app, chat_id), "Bạn chưa tham gia Hikers.");
        assert_eq!(not_in(&mut app, 424242), "Bạn chưa tham gia nhóm này.");

        app.chats.add_local(chat_id, "Hikers", None).is_channel = true;
        crate::lang::set(crate::lang::Lang::Ru);
        assert_eq!(not_in(&mut app, chat_id), "Вы не подписчик: Hikers.");
        crate::lang::set(crate::lang::Lang::En);
        assert_eq!(not_in(&mut app, chat_id), "You're not in Hikers.");
        assert_eq!(not_in(&mut app, 424242), "You're not in this chat.");
    }

    #[test]
    fn starting_a_secret_chat_asks_with_the_name_on_a_line_of_its_own_in_each_language() {
        let mut app = test_app("secret-start-words");
        let lines = |app: &mut App| {
            chat_with_chardy(app, None);
            command(app, "secret");
            app.confirm.take().expect("asks").lines
        };
        assert_eq!(
            lines(&mut app),
            [
                "With Chardy.",
                "It's end-to-end encrypted, and kept only",
                "on this computer and on the device of theirs that",
                "accepts it: your other devices won't have it.",
            ]
        );
        crate::lang::set(crate::lang::Lang::Ru);
        assert_eq!(
            lines(&mut app),
            [
                "Собеседник: Chardy.",
                "Чат защищён сквозным шифрованием и хранится",
                "только на этом компьютере и на том устройстве собеседника,",
                "которое его примет: на других ваших устройствах его не будет.",
            ]
        );
        crate::lang::set(crate::lang::Lang::Vi);
        assert_eq!(
            lines(&mut app),
            [
                "Với Chardy.",
                "Được mã hóa đầu cuối và chỉ được lưu",
                "trên máy tính này và trên thiết bị mà người kia",
                "dùng để chấp nhận: các thiết bị khác của bạn sẽ không có.",
            ]
        );
        crate::lang::set(crate::lang::Lang::En);
    }

    /// The demo app, speaking Vietnamese.
    fn vietnamese_app(tag: &str) -> App {
        let mut app = test_app(tag);
        app.settings.language = "vi".into();
        crate::lang::set(crate::lang::Lang::Vi);
        app
    }

    /// The column what follows `label` starts in, on the first row with it.
    fn column_after(rows: &[String], label: &str) -> usize {
        let row = rows.iter().find(|r| r.contains(label)).expect(label);
        let (before, after) = row.split_once(label).unwrap();
        let gap = after.chars().take_while(|&c| c == ' ').count();
        before.chars().count() + label.chars().count() + gap
    }

    #[test]
    fn in_vietnamese_the_status_bar_says_what_went_wrong_in_vietnamese() {
        let mut app = vietnamese_app("vi-status");
        command(&mut app, "nope");
        assert_eq!(app.status.as_deref(), Some("Không có lệnh: nope"));

        app.on_update(Update::ConnectionState(
            tdlib_rs::types::UpdateConnectionState {
                state: ConnectionState::WaitingForNetwork,
            },
        ));
        let rows = screen(&mut app);
        assert!(rows[19].contains("Đang chờ mạng…"), "{:?}", rows[19]);
        crate::lang::set(crate::lang::Lang::En);
    }

    #[test]
    fn in_vietnamese_a_disguised_link_and_a_proxy_ask_with_their_labels_lined_up() {
        let mut app = vietnamese_app("vi-link");
        app.open_link_outside(Link {
            url: "https://shop.example/pay".into(),
            disguise: Some("Ngân hàng của tôi".into()),
        });
        let confirm = app.confirm.as_ref().expect("asks first");
        assert_eq!(confirm.title, "Mở liên kết này?");
        assert_eq!(confirm.action.verb(), "mở");
        let rows = screen(&mut app);
        // The text, the site and the address start in one column, in the
        // order the English has them.
        let column = column_after(&rows, "Văn bản ghi:");
        assert_eq!(column_after(&rows, "Dẫn đến:"), column);
        assert_eq!(column_after(&rows, "Địa chỉ thật:"), column);
        let text = rows
            .iter()
            .position(|r| r.contains("Ngân hàng của tôi"))
            .unwrap();
        assert!(rows[text + 1].contains("shop.example"), "{rows:#?}");
        assert!(
            rows[text + 2].contains("https://shop.example/pay"),
            "{rows:#?}"
        );
        app.confirm = None;

        app.ask_to_use_proxy("socks5://10.0.0.1:1080");
        let confirm = app.confirm.as_ref().expect("asks first");
        assert_eq!(confirm.title, "Dùng proxy này?");
        let rows = screen(&mut app);
        assert_eq!(
            column_after(&rows, "Proxy:"),
            column_after(&rows, "Máy chủ:")
        );
        crate::lang::set(crate::lang::Lang::En);
    }

    #[test]
    fn in_vietnamese_logging_out_asks_line_by_line() {
        let mut app = vietnamese_app("vi-logout");
        command(&mut app, "logout");
        let confirm = app.confirm.as_ref().expect("asks");
        assert_eq!(confirm.title, "Đăng xuất?");
        // Three lines as in English, and the demo's secret chats a fourth.
        assert_eq!(confirm.lines.len(), 4);
        let rows = screen(&mut app).join("\n");
        assert!(rows.contains(" Đăng xuất? "), "{rows}");
        assert!(rows.contains("Phiên trên Telegram sẽ kết thúc"), "{rows}");
        assert!(rows.contains("cần mã, và mật khẩu"), "{rows}");
        assert!(
            rows.contains("Các cuộc trò chuyện bí mật cũng mất"),
            "{rows}"
        );
        crate::lang::set(crate::lang::Lang::En);
    }

    #[test]
    fn in_vietnamese_an_invite_says_what_it_is_whatever_the_count() {
        let mut app = vietnamese_app("vi-invite");
        let invite = |members, channel, by_request| Invite {
            title: "Hikers".into(),
            members,
            channel,
            badge: None,
            by_request,
        };
        app.confirm_invite(
            "https://t.me/+x".into(),
            "x".into(),
            invite(21, true, false),
        );
        let confirm = app.confirm.take().unwrap();
        assert_eq!(confirm.title, "Tham gia kênh này?");
        assert_eq!(confirm.lines, ["Hikers", "Kênh có 21 người đăng ký."]);

        app.confirm_invite("https://t.me/+x".into(), "x".into(), invite(1, false, true));
        let confirm = app.confirm.take().unwrap();
        assert_eq!(confirm.title, "Gửi yêu cầu tham gia nhóm này?");
        assert_eq!(
            confirm.lines,
            [
                "Hikers",
                "Nhóm có 1 thành viên.",
                "Quản trị viên phải duyệt cho bạn vào."
            ]
        );
        crate::lang::set(crate::lang::Lang::En);
    }
}

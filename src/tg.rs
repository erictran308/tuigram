//! Thin wrapper around one TDLib client.
//!
//! A background thread pulls everything out of TDLib: updates are forwarded to
//! the app as [`TgEvent`]s, and responses complete the pending request futures.
//! Each request runs as its own tokio task so the UI never waits on the network.

use std::ffi::{CStr, CString, c_char};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use anyhow::{Result, anyhow, bail};
use serde_json::json;
use tdlib_rs::{enums, functions, types};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::mpsc::error::SendError;

use crate::chats::{Badge, List, Peer};
use crate::config::{ApiKeys, Config};
use crate::draft;
use crate::info::{self, About, Member};
use crate::lang;
use crate::messages::Sender;
use crate::reactions::{self, Available, ReactionKind};
use crate::search::{Has, Query, Who};
use crate::seen::Seen;
use crate::stickers::{Source, Sticker};
use crate::topics::{self, Offset};

pub enum TgEvent {
    Update(Box<enums::Update>),
    /// A request failed. The text is TDLib's, e.g. `PHONE_CODE_INVALID`.
    Error(String),
    /// TDLib took the proxy change numbered `number` (from
    /// [`Tg::use_proxy`]), or refused it with this reason, keeping the
    /// proxies it had. A change asked for later may have taken its place.
    ProxyApplied {
        number: u64,
        result: Result<(), String>,
    },
    /// A `loadChats` call for a list finished; `all` is true once every
    /// chat in it is loaded. `failed` if TDLib answered with an error (sent
    /// before as `Error`).
    ChatsLoaded {
        list: List,
        all: bool,
        failed: bool,
    },
    /// A page of history, newest first. `None` if the request failed.
    History {
        chat_id: i64,
        topic: Option<Topic>,
        page: Page,
        /// The number the request was made with.
        asked: u32,
        messages: Option<Vec<types::Message>>,
    },
    /// Where a channel post's comments are: the discussion group's chat and
    /// the thread's id there, or why Telegram has none.
    CommentThread {
        chat_id: i64,
        message_id: i64,
        thread: Result<(i64, i64), String>,
    },
    /// A message Telegram wouldn't take, with what it answered: you can't
    /// write in that group, say.
    Refused {
        chat_id: i64,
        topic: Option<Topic>,
        /// Boxed, as every event is as big as the biggest.
        unsent: Box<Unsent>,
        why: String,
    },
    /// A page of message search results. `Err` is why the request failed.
    Found {
        chat_id: i64,
        topic: Option<i32>,
        query: String,
        /// Boxed: a page is big, and every event is as big as the biggest.
        found: Result<Box<Found>, String>,
    },
    /// A page of messages found in every chat for the `S` search numbered
    /// `request`, of `query` as typed, newest first, and where the next
    /// starts, empty once there's none; else why TDLib couldn't search.
    FoundEverywhere {
        request: u32,
        query: String,
        page: Result<(Vec<types::Message>, String), String>,
    },
    /// The message that `message_id` replies to; `None` if TDLib couldn't find it.
    Replied {
        chat_id: i64,
        message_id: i64,
        replied: Option<Box<types::Message>>,
    },
    /// The message a draft answers; `None` if it's gone.
    DraftReply {
        chat_id: i64,
        topic: Option<i32>,
        message_id: i64,
        message: Option<Box<types::Message>>,
    },
    /// A chat's pinned messages, newest first, for request number
    /// `request`; `None` if TDLib couldn't send them.
    Pinned {
        chat_id: i64,
        topic: Option<i32>,
        request: u32,
        messages: Option<Vec<types::Message>>,
    },
    /// A chat's messages waiting to be sent, for request number `request`,
    /// or why TDLib couldn't send them, said only if it's still awaited.
    Scheduled {
        chat_id: i64,
        request: u32,
        messages: Result<Vec<types::Message>, String>,
    },
    /// TDLib is done with sending this scheduled message now, sent or not;
    /// why not comes before it, as [`TgEvent::Error`].
    ScheduledSent {
        chat_id: i64,
        message_id: i64,
    },
    /// A page of a forum's topics, for request number `request`; `None`
    /// if TDLib couldn't send it.
    Topics {
        chat_id: i64,
        request: u32,
        page: Option<types::ForumTopics>,
    },
    /// One of a forum's topics, as it is now; `None` if TDLib couldn't say.
    Topic {
        chat_id: i64,
        topic_id: i32,
        topic: Option<Box<types::ForumTopic>>,
    },
    /// Whether a message can be pinned; `None` if TDLib couldn't say.
    Pinnable {
        chat_id: i64,
        message_id: i64,
        pinnable: Option<bool>,
    },
    /// Who a message can be deleted for; `None` if TDLib couldn't say.
    Deletable {
        chat_id: i64,
        message_id: i64,
        deletable: Option<Deletable>,
    },
    /// Whether a message can be edited; `None` if TDLib couldn't say. If it
    /// can, its words as Markdown, unless they couldn't be had.
    Editable {
        chat_id: i64,
        message_id: i64,
        editable: Option<bool>,
        text: Option<EditText>,
    },
    /// A page of who reacted to a message of chat `chat_id`, for request
    /// `request`, and where the next starts; else why TDLib couldn't give
    /// it, said only if it's still awaited.
    AddedReactions {
        chat_id: i64,
        request: u32,
        page: Result<(Vec<crate::who_reacted::Added>, String), String>,
    },
    /// A link to a message, or why Telegram has none for it.
    MessageLink {
        chat_id: i64,
        message_id: i64,
        link: Result<String, String>,
    },
    /// Who has seen a message of yours; else why TDLib couldn't say.
    /// `request` is the `gs` it answers.
    Seen {
        request: u32,
        seen: Result<Seen, String>,
    },
    /// What reactions a message can get; `None` if TDLib couldn't say.
    Reactions {
        chat_id: i64,
        message_id: i64,
        available: Option<Available>,
    },
    /// Stickers for a tab of the sticker panel; `None` if TDLib couldn't
    /// send them.
    Stickers {
        source: Source,
        stickers: Option<Vec<types::Sticker>>,
    },
    /// Your sticker sets, by id and title; `None` if TDLib couldn't say.
    StickerSets(Option<Vec<(i64, String)>>),
    /// Stickers found for a search in the sticker panel.
    StickersFound {
        query: String,
        stickers: Option<Vec<types::Sticker>>,
    },
    /// A download finished; `path` is `None` if it failed.
    Downloaded {
        file_id: i32,
        path: Option<String>,
    },
    /// Whom Telegram found for a search in the `s` picker: contacts by
    /// user id, and public chats. Failures find nothing.
    ChatsFound {
        query: String,
        chat_ids: Vec<i64>,
        user_ids: Vec<i64>,
    },
    /// A chat looked up to open, by what was looked up (a username, a link
    /// or a contact's name): the chat, and the message a link pointed at.
    /// Or what to say if it can't be opened.
    ChatFound {
        request: String,
        found: Result<Spot, Missed>,
    },
    /// Members of a group whose name has `query` in it, for `@` completion.
    /// Failures find nobody.
    Members {
        chat_id: i64,
        query: String,
        user_ids: Vec<i64>,
    },
    /// Your boosts of a supergroup, and how many lift its members' limits.
    Boosts {
        supergroup_id: i64,
        mine: i32,
        needed: i32,
    },
    /// The commands of a chat's bots, for `/` completion. Failures find
    /// none.
    Commands {
        chat_id: i64,
        commands: Vec<crate::complete::Command>,
    },
    /// Telegram took messages to forward to this chat.
    Forwarded {
        chat_id: i64,
    },
    /// You joined this public group or channel.
    Joined {
        chat_id: i64,
    },
    /// You left this group or channel.
    Left {
        chat_id: i64,
    },
    /// A bot's answer to a button pressed on its message: a note, or an
    /// alert to show until a key is pressed, and maybe a link to open.
    /// Empty when it only changed its message.
    BotAnswer {
        chat_id: i64,
        /// The forum's topic, or the comments' thread, it was pressed in.
        topic: Option<Topic>,
        /// The button's words.
        label: String,
        text: String,
        alert: bool,
        url: String,
    },
    /// A bot's web app, opened from a button pressed in this chat, is ready
    /// at `url`: the button's address (`asked`) with who you are added.
    WebApp {
        chat_id: i64,
        topic: Option<i32>,
        asked: String,
        /// When you agreed to open it.
        since: SystemTime,
        launch_id: i64,
        url: String,
    },
    /// Telegram wouldn't open the web app agreed to at `since`.
    WebAppFailed {
        since: SystemTime,
        why: String,
    },
    /// An invite link to a chat you're not in, to ask before joining.
    Invite {
        request: String,
        link: String,
        invite: Invite,
    },
    /// Messages in a chat, or a forum's topic, that mention you or answer
    /// yours, or yours with unseen reactions, as `ask` asked for them, for
    /// `gm`, `gM` and `ge`; `None` if TDLib couldn't say.
    Mentions {
        chat_id: i64,
        topic: Option<i32>,
        ask: Mentions,
        ids: Option<Vec<i64>>,
        /// None was found within [`REACTED_WITHIN`], and there's more.
        cut: bool,
    },
    /// What a chat is, for the `I` popup; `None` if TDLib couldn't say.
    ChatInfo {
        chat_id: i64,
        about: Option<Box<About>>,
    },
    /// A page of a supergroup's or channel's members from `offset` on, for
    /// the `I` popup; `None` if TDLib couldn't send it.
    ChatMembers {
        chat_id: i64,
        offset: i32,
        members: Option<Vec<Member>>,
    },
}

/// Where a chat looked up to open leads: the chat, and in a forum maybe a
/// topic, and maybe a message a link pointed at.
#[derive(Debug, PartialEq, Eq)]
pub struct Spot {
    pub chat_id: i64,
    pub topic: Option<i32>,
    pub message_id: Option<i64>,
}

impl Spot {
    pub fn chat(chat_id: i64) -> Self {
        Self {
            chat_id,
            topic: None,
            message_id: None,
        }
    }
}

/// Why a chat looked up to open wasn't opened.
#[derive(Debug, PartialEq, Eq)]
pub enum Missed {
    /// What to tell the user.
    Said(String),
    /// Nothing more to say: an invite asks to join instead.
    Quiet,
    /// A link tuigram doesn't open itself (a sticker set, a bot's start
    /// link…), which a browser can.
    Elsewhere,
}

impl From<String> for Missed {
    fn from(why: String) -> Self {
        Missed::Said(why)
    }
}

/// A chat an invite link leads to, as the link describes it.
pub struct Invite {
    pub title: String,
    pub members: i32,
    pub channel: bool,
    pub badge: Option<Badge>,
    /// You'd ask to join, and an admin lets you in.
    pub by_request: bool,
}

/// Which part of a chat's history to fetch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    /// The newest messages.
    Latest,
    /// Messages older than this one.
    Older(i64),
    /// This message and newer ones.
    Newer(i64),
    /// This message and the ones on both sides of it.
    Around(i64),
}

/// Where in a chat a message goes: a forum's topic, or a channel post's
/// comments, a thread in its discussion group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Topic {
    Forum(i32),
    Thread(i64),
}

/// Which messages that mention you, or answer yours, `gm` and `gM` ask
/// for, or which of yours with reactions `ge` and `gE` do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mentions {
    /// The ones you haven't seen.
    Unread,
    /// Seen or not, older than this message; 0 for the newest of all.
    Before(i64),
    /// Seen or not, newer than this message.
    After(i64),
    /// Yours with reactions you haven't seen.
    Reactions,
    /// Yours others reacted to, seen or not, older than this message; 0 for
    /// the newest of all.
    ReactedBefore(i64),
    /// Yours others reacted to, seen or not, newer than this message.
    ReactedAfter(i64),
}

impl Mentions {
    /// Where the answer goes, of the messages TDLib found: the oldest
    /// unseen one, or the nearest one before or after.
    pub fn pick(self, ids: &[i64]) -> Option<i64> {
        let ids = ids.iter().copied();
        match self {
            Mentions::Unread | Mentions::Reactions => ids.min(),
            Mentions::Before(from) | Mentions::ReactedBefore(from) => {
                ids.filter(|&id| from == 0 || id < from).max()
            }
            Mentions::After(from) | Mentions::ReactedAfter(from) => {
                ids.filter(|&id| id > from).min()
            }
        }
    }
}

impl Mentions {
    /// Where to ask for the next page from, after one from `from` with
    /// `ids`; 0 when there's none. TDLib names only the next `older` one.
    pub fn next_page(self, from: i64, ids: &[i64], older: i64) -> i64 {
        match self {
            Mentions::After(_) | Mentions::ReactedAfter(_) => {
                let newest = ids.iter().copied().max();
                newest.filter(|&id| id > from).unwrap_or(0)
            }
            _ => older,
        }
    }
}

/// Messages matching a search, newest first.
pub struct Found {
    pub ids: Vec<i64>,
    /// The messages themselves, for the media browser's rows; only those
    /// whose ids are in `ids`.
    pub messages: Vec<types::Message>,
    /// TDLib's estimate of how many match in all; -1 if unknown.
    pub total: i32,
    /// Pass as `from` to get the next page; 0 when there are no more.
    pub next_from: i64,
    /// Or this, as `offset`, for a page of words found in a secret chat;
    /// empty when there are no more.
    pub next_offset: String,
}

/// Who a message can be deleted for. Depends on the chat type, your rights
/// in it, and Telegram's time limits, so TDLib works it out.
#[derive(Clone, Copy)]
pub struct Deletable {
    pub for_everyone: bool,
    pub for_me: bool,
}

/// TDLib download priority, 1 (lowest) to 32. Photos on screen matter.
const DOWNLOAD_PRIORITY: i32 = 16;
/// Chat photos in the list come after photos in messages.
const QUIET_DOWNLOAD_PRIORITY: i32 = 8;
/// Chats with notifications at once. Only new ones are announced, so a few
/// is plenty; TDLib allows up to 25.
const NOTIFICATION_GROUPS: i64 = 5;

/// Pinned messages asked for at once, TDLib's most.
const PINNED_PAGE: i32 = 100;
/// Pages of pinned messages asked for at most.
const PINNED_PAGES: usize = 5;

/// Pages of a search scanned at most while matching the sender here,
/// which Telegram's server won't do together with a media filter.
const LOCAL_SENDER_PAGES: usize = 10;

/// Stickers a search in the sticker panel asks for.
const STICKER_SEARCH_LIMIT: i32 = 100;
/// Mentions `gm` and `gM` ask for at once, TDLib's most: `gm` goes to
/// the oldest unseen one, as `ge` to the oldest unseen reactions.
const MENTIONS_PAGE: i32 = 100;
/// Pages of unseen ones asked for at most, to reach the oldest, or of your
/// messages, to reach one with reactions.
const MENTIONS_PAGES: usize = 10;
/// How many of your messages `ge` and `gE` look through at most.
pub const REACTED_WITHIN: usize = MENTIONS_PAGES * MENTIONS_PAGE as usize;
/// Members an `@` completion asks for.
const MEMBER_SEARCH_LIMIT: i32 = 20;
/// Contacts a search in the `s` picker asks for.
const CONTACT_SEARCH_LIMIT: i32 = 20;

/// Where in the data folder TDLib keeps its database, and the files it
/// downloads.
const DATABASE_DIR: &str = "db";
const FILES_DIR: &str = "files";

/// The folders TDLib keeps its database and downloads in, under `data_dir`.
pub fn tdlib_dirs(data_dir: &std::path::Path) -> [std::path::PathBuf; 2] {
    [data_dir.join(DATABASE_DIR), data_dir.join(FILES_DIR)]
}

/// How long [`offline_now`] gives TDLib to send it before the process ends.
const OFFLINE_GRACE: Duration = Duration::from_millis(300);

/// The client in use, for [`offline_now`]: 0 until there is one, and in
/// `--demo`.
static CLIENT: AtomicI32 = AtomicI32::new(0);

unsafe extern "C" {
    /// TDLib's synchronous entry point, for the few requests that need no
    /// client. It's linked in with tdlib-rs, which doesn't wrap it.
    fn td_execute(request: *const c_char) -> *const c_char;
    /// Sends a request without waiting for the answer. tdlib-rs wraps it in
    /// async functions, which [`offline_now`] can't count on.
    fn td_send(client_id: i32, request: *const c_char);
    /// OpenSSL's setup, from the libcrypto linked in with TDLib.
    fn OPENSSL_init_crypto(opts: u64, settings: *const std::ffi::c_void) -> std::ffi::c_int;
}

/// `OPENSSL_INIT_NO_LOAD_CONFIG`, the same in OpenSSL 1.1 and 3.
const OPENSSL_INIT_NO_LOAD_CONFIG: u64 = 0x80;

/// Keeps the OpenSSL inside TDLib from reading a configuration file. By
/// default it reads `openssl.cnf` from a folder fixed when TDLib was built,
/// which on some systems another account can create, and that file can load
/// code into tuigram, next to your session. OpenSSL sets itself up once, so
/// this must come before TDLib uses it.
fn no_openssl_config() -> Result<()> {
    // SAFETY: a plain call into the linked libcrypto with no settings; it
    // only records what to skip when OpenSSL sets itself up.
    let done = unsafe { OPENSSL_init_crypto(OPENSSL_INIT_NO_LOAD_CONFIG, std::ptr::null()) };
    anyhow::ensure!(done == 1, "OpenSSL couldn't be set up");
    Ok(())
}

/// Tells Telegram the user is offline, for the panic hook: without it,
/// others would see them online for minutes after a crash. It goes without
/// the async runtime, which may be what panicked, and waits a moment for
/// TDLib's own threads to send it. Best effort.
pub fn offline_now() {
    let client_id = CLIENT.load(Ordering::Relaxed);
    if client_id == 0 {
        return;
    }
    let request = json!({
        "@type": "setOption",
        "name": "online",
        "value": { "@type": "optionValueBoolean", "value": false },
    });
    let Ok(request) = CString::new(request.to_string()) else {
        return;
    };
    // SAFETY: `request` is a NUL-terminated string that outlives the call,
    // and TDLib takes requests from any thread.
    unsafe { td_send(client_id, request.as_ptr()) };
    std::thread::sleep(OFFLINE_GRACE);
}

/// Sends TDLib's logs (warnings and worse) to `path`. Must run before the
/// first client is created: TDLib logs to stderr until told otherwise, which
/// would print in the terminal around the TUI.
fn log_to_file(path: &Path) -> Result<()> {
    let requests = [
        json!({
            "@type": "setLogStream",
            "log_stream": {
                "@type": "logStreamFile",
                "path": path.to_string_lossy(),
                "max_file_size": 10 * 1024 * 1024,
                "redirect_stderr": false,
            },
        }),
        json!({ "@type": "setLogVerbosityLevel", "new_verbosity_level": 2 }),
    ];
    for request in requests {
        let response = execute(&request)?;
        if !response.contains(r#""@type":"ok""#) {
            bail!("TDLib log setup failed: {response}");
        }
    }
    Ok(())
}

/// Runs one of the TDLib requests that need no client, and returns its JSON
/// answer.
fn execute(request: &serde_json::Value) -> Result<String> {
    let request = CString::new(request.to_string())?;
    // SAFETY: `request` is a NUL-terminated string that outlives the call.
    // TDLib returns a NUL-terminated answer (or null) that stays valid until
    // the next `td_execute` call on this thread, and it's copied out before
    // then.
    let response = unsafe {
        let response = td_execute(request.as_ptr());
        if response.is_null() {
            String::new()
        } else {
            CStr::from_ptr(response).to_string_lossy().into_owned()
        }
    };
    Ok(response)
}

/// A formatted text from a TDLib request that needs no client, or `None` if
/// it failed.
fn execute_text(request: &serde_json::Value) -> Option<types::FormattedText> {
    let response = execute(request).ok()?;
    match serde_json::from_str(&response) {
        Ok(enums::FormattedText::FormattedText(text)) => Some(text),
        Err(_) => None,
    }
}

/// What's written in the composer, with Telegram's Markdown turned into
/// formatting, as Telegram Desktop does: `**bold**`, `__italic__`,
/// `~~strikethrough~~`, `||spoiler||`, `` `code` ``, ` ```code block``` `
/// and `[text](https://…)`. Markup that isn't closed stays as typed, so a
/// lone `*` or `_` is just a character. It runs at once rather than as a
/// request, so messages still go out in the order they were sent.
pub fn markdown(text: String) -> types::FormattedText {
    let request = json!({
        "@type": "parseMarkdown",
        "text": { "@type": "formattedText", "text": text, "entities": [] },
    });
    let mut parsed = execute_text(&request).unwrap_or_else(|| plain(text));
    // `[Bob](tg://user?id=123)`, which `@` completion writes for someone
    // without a username, mentions them, as in the Bot API's Markdown.
    for entity in &mut parsed.entities {
        if let enums::TextEntityType::TextUrl(link) = &entity.r#type
            && let Some(user_id) = link
                .url
                .strip_prefix("tg://user?id=")
                .and_then(|id| id.parse().ok())
        {
            entity.r#type =
                enums::TextEntityType::MentionName(types::TextEntityTypeMentionName { user_id });
        }
    }
    parsed
}

/// What `e` puts in the composer: your message as Markdown, so saving it
/// keeps its formatting.
pub struct EditText {
    pub markdown: String,
    /// Some formatting has no Markdown (underline, custom emoji, a mention
    /// of someone without a username…), so an edit would lose it.
    pub loses: bool,
}

/// A message's text or caption as Markdown, for editing it.
pub fn to_markdown(text: &types::FormattedText) -> Option<EditText> {
    let request = json!({ "@type": "getMarkdownText", "text": text });
    let written = execute_text(&request)?;
    // What Markdown couldn't write is left as entities. A mention of
    // someone without a username is written as the link `markdown` makes a
    // mention of again: from the end, so the offsets before stay right.
    let mut markdown = written.text.clone();
    let mut loses = false;
    let mut left = written.entities.clone();
    left.sort_by_key(|e| std::cmp::Reverse(e.offset));
    for entity in left {
        match &entity.r#type {
            enums::TextEntityType::MentionName(mention) => {
                let start = crate::messages::byte_offset(&written.text, entity.offset);
                let end = crate::messages::byte_offset(
                    &written.text,
                    entity.offset.saturating_add(entity.length),
                );
                if start < end {
                    markdown.insert_str(end, &format!("](tg://user?id={})", mention.user_id));
                    markdown.insert(start, '[');
                }
            }
            kind if !crate::messages::found_by_telegram(kind) => loses = true,
            _ => {}
        }
    }
    Some(EditText {
        markdown: crate::text::clean(&markdown),
        loses,
    })
}

/// Events go to the app tagged with the client they came from, so it can
/// drop late ones from a client it replaced after logging out.
pub type Tagged = (i32, TgEvent);

/// Sends events from one client's requests, tagged with its id.
#[derive(Clone)]
struct Events {
    client_id: i32,
    tx: UnboundedSender<Tagged>,
}

impl Events {
    fn send(&self, event: TgEvent) -> Result<(), SendError<Tagged>> {
        self.tx.send((self.client_id, event))
    }
}

#[derive(Clone)]
pub struct Tg {
    client_id: i32,
    tx: Events,
    config: Arc<Config>,
    /// Whether this session should take the secret chats others start, the
    /// last thing asked, applied one request at a time.
    accept: Arc<AcceptSecretChats>,
    /// The proxy to connect through, the last one asked, applied one
    /// request at a time.
    proxy: Arc<ProxyWishes>,
}

#[derive(Default)]
struct AcceptSecretChats {
    wanted: AtomicBool,
    applying: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct ProxyWishes {
    /// How many changes were asked for, and the last one: a proxy, or
    /// none to connect directly.
    wanted: Mutex<(u64, Option<types::Proxy>)>,
    /// The number of the last change applied, held while one is.
    applying: tokio::sync::Mutex<u64>,
}

impl ProxyWishes {
    /// Asks for `proxy`, or none; the change's number.
    fn ask(&self, proxy: Option<types::Proxy>) -> u64 {
        let mut wanted = self.wanted.lock().unwrap_or_else(PoisonError::into_inner);
        wanted.0 += 1;
        wanted.1 = proxy;
        wanted.0
    }

    /// The change to apply after the one numbered `applied`: the latest,
    /// unless that's it. Changes asked for meanwhile are skipped.
    fn next(&self, applied: u64) -> Option<(u64, Option<types::Proxy>)> {
        let wanted = self.wanted.lock().unwrap_or_else(PoisonError::into_inner);
        (wanted.0 != applied).then(|| wanted.clone())
    }
}

impl Tg {
    pub async fn start(config: Config, tx: UnboundedSender<Tagged>) -> Result<Self> {
        no_openssl_config()?;
        log_to_file(&config.data_dir.join("tdlib.log"))?;
        let client_id = tdlib_rs::create_client();
        CLIENT.store(client_id, Ordering::Relaxed);

        // `receive` blocks for up to 2s at a time, so it gets a plain thread.
        // It stops once the app drops its end of the channel.
        std::thread::spawn({
            let tx = tx.clone();
            move || {
                loop {
                    if let Some((update, client_id)) = tdlib_rs::receive()
                        && tx
                            .send((client_id, TgEvent::Update(Box::new(update))))
                            .is_err()
                    {
                        break;
                    }
                }
            }
        });

        // A new client sends no updates until it gets its first request.
        functions::get_option("version".into(), client_id)
            .await
            .map_err(|e| anyhow!("TDLib didn't start: {}", e.message))?;

        Ok(Self {
            client_id,
            tx: Events { client_id, tx },
            config: Arc::new(config),
            accept: Arc::default(),
            proxy: Arc::default(),
        })
    }

    /// A client that was never started, for `--demo`, which must make no
    /// requests: TDLib isn't set up, so one would start it with its logs on
    /// the terminal.
    pub fn detached(tx: UnboundedSender<Tagged>) -> Self {
        let client_id = 0;
        Self {
            client_id,
            tx: Events { client_id, tx },
            config: Arc::new(Config {
                api_keys: None,
                data_dir: std::env::temp_dir(),
                proxy: None,
            }),
            accept: Arc::default(),
            proxy: Arc::default(),
        }
    }

    /// The proxy link `TG_PROXY` gives, which wins over the saved one.
    pub fn env_proxy(&self) -> Option<&str> {
        self.config.proxy.as_deref()
    }

    /// The client events must come from to count; see [`Tagged`].
    pub fn client_id(&self) -> i32 {
        self.client_id
    }

    /// Starts TDLib with its parameters and the proxy: `proxy` is the one
    /// to use, or `None` to connect directly, numbered as by
    /// [`Tg::use_proxy`]. TDLib holds requests about proxies and the
    /// network until it has its parameters, then runs them before anything
    /// can connect (`Td::init_options_and_network`), so they go first: the
    /// network off, then the proxy. The network comes back on only once
    /// the proxy is in place, so nothing connects without it, even if
    /// TDLib refuses it.
    pub fn set_tdlib_parameters(&self, keys: ApiKeys, proxy: Option<types::Proxy>) -> u64 {
        let number = self.proxy.ask(proxy.clone());
        let wishes = Arc::clone(&self.proxy);
        let config = Arc::clone(&self.config);
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            // Changes asked for meanwhile wait for this one.
            let mut applied = wishes.applying.lock().await;
            let none = Some(enums::NetworkType::None);
            let mut offline = pin!(functions::set_network_type(none, client_id));
            let mut chosen = pin!(choose_proxy(proxy.clone(), client_id));
            // A request goes out when it's first polled: these go now, in
            // this order, and are answered once TDLib has started.
            let _ = futures::poll!(offline.as_mut());
            let _ = futures::poll!(chosen.as_mut());
            let [db, files] =
                tdlib_dirs(&config.data_dir).map(|dir| dir.to_string_lossy().into_owned());
            let started = functions::set_tdlib_parameters(
                false,
                db,
                files,
                String::new(), // database_encryption_key
                true,          // use_file_database
                true,          // use_chat_info_database
                true,          // use_message_database: keeps history cached locally
                true,          // use_secret_chats
                keys.id,
                keys.hash,
                "en".into(),
                "Terminal".into(), // device_model: what Settings → Devices shows
                std::env::consts::OS.into(),
                env!("CARGO_PKG_VERSION").into(),
                client_id,
            )
            .await;
            if let Err(e) = started {
                let _ = tx.send(TgEvent::Error(e.message));
                return;
            }
            let result = async {
                offline.await?;
                chosen.await?;
                // Only the proxy chosen is kept (`proxy_steps`).
                use_proxy(proxy, client_id).await?;
                // What TDLib takes when it's told nothing.
                let other = Some(enums::NetworkType::Other);
                functions::set_network_type(other, client_id).await
            };
            let result = result.await.map_err(|e| e.message);
            *applied = number;
            let _ = tx.send(TgEvent::ProxyApplied { number, result });
        });
        number
    }

    /// Connects to Telegram through this proxy from now on, or directly.
    /// Returns the change's number, which [`TgEvent::ProxyApplied`] brings
    /// back once TDLib answers.
    pub fn use_proxy(&self, proxy: Option<types::Proxy>) -> u64 {
        let number = self.proxy.ask(proxy);
        let wishes = Arc::clone(&self.proxy);
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move { apply_proxy(&wishes, &tx, client_id).await });
        number
    }

    pub fn send_phone_number(&self, phone: String) {
        self.spawn(functions::set_authentication_phone_number(
            phone,
            None,
            self.client_id,
        ));
    }

    pub fn send_code(&self, code: String) {
        self.spawn(functions::check_authentication_code(code, self.client_id));
    }

    pub fn send_password(&self, password: String) {
        self.spawn(functions::check_authentication_password(
            password,
            self.client_id,
        ));
    }

    pub fn send_email(&self, email: String) {
        self.spawn(functions::set_authentication_email_address(
            email,
            self.client_id,
        ));
    }

    /// Asks for a link to show as a QR code. TDLib answers with
    /// `authorizationStateWaitOtherDeviceConfirmation`, and again with a new
    /// link whenever the old one expires.
    pub fn request_qr_code(&self) {
        self.spawn(functions::request_qr_code_authentication(
            Vec::new(),
            self.client_id,
        ));
    }

    pub fn send_email_code(&self, code: String) {
        self.spawn(functions::check_authentication_email_code(
            enums::EmailAddressAuthentication::Code(types::EmailAddressAuthenticationCode { code }),
            self.client_id,
        ));
    }

    /// Asks TDLib for the next `limit` chats of a list. They arrive as
    /// `updateNewChat`/`updateChatPosition` updates, not in the response.
    pub fn load_chats(&self, list: List, limit: i32) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let (all, failed) =
                match functions::load_chats(Some(list.tdlib()), limit, client_id).await {
                    Ok(()) => (false, false),
                    // 404 is TDLib's way of saying there are no more chats.
                    Err(e) if e.code == 404 => (true, false),
                    Err(e) => {
                        let _ = tx.send(TgEvent::Error(e.message));
                        (false, true)
                    }
                };
            let _ = tx.send(TgEvent::ChatsLoaded { list, all, failed });
        });
    }

    pub fn open_chat(&self, chat_id: i64) {
        self.spawn(functions::open_chat(chat_id, self.client_id));
    }

    pub fn close_chat(&self, chat_id: i64) {
        self.spawn(functions::close_chat(chat_id, self.client_id));
    }

    /// Fetches a page of history, up to `limit` (at most 100) messages:
    /// of the whole chat, one of a forum's topics, or a post's comments.
    /// TDLib may return fewer.
    pub fn load_history(
        &self,
        (chat_id, topic): (i64, Option<Topic>),
        page: Page,
        asked: u32,
        limit: i32,
    ) {
        let (from, offset) = from_and_offset(page, limit);
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let result = match topic {
                Some(Topic::Forum(topic)) => {
                    functions::get_forum_topic_history(
                        chat_id, topic, from, offset, limit, client_id,
                    )
                    .await
                }
                Some(Topic::Thread(thread)) => {
                    functions::get_message_thread_history(
                        chat_id, thread, from, offset, limit, client_id,
                    )
                    .await
                }
                None => {
                    functions::get_chat_history(chat_id, from, offset, limit, false, client_id)
                        .await
                }
            };
            let messages = match result {
                Ok(enums::Messages::Messages(page)) => {
                    Some(page.messages.into_iter().flatten().collect())
                }
                Err(e) => {
                    let _ = tx.send(TgEvent::Error(e.message));
                    None
                }
            };
            let _ = tx.send(TgEvent::History {
                chat_id,
                topic,
                page,
                asked,
                messages,
            });
        });
    }

    /// Searches a chat's whole history, or a forum topic's, for `ask`: its
    /// words, from whom, with what in it, and between which days. Results come newest first,
    /// a page of up to `limit` from where the last page left off (`from`,
    /// or in a `secret` chat maybe `offset`; nothing for the newest);
    /// `query` is the search as typed, to match the answer. TDLib looks up
    /// a username tuigram doesn't know, and the first page of a `before:`
    /// search starts at that day.
    #[allow(clippy::too_many_arguments)]
    pub fn search_messages(
        &self,
        chat_id: i64,
        topic: Option<i32>,
        secret: bool,
        query: String,
        ask: Query,
        from: i64,
        offset: String,
        limit: i32,
    ) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let found = match secret && !ask.words.is_empty() {
                true => secret_search_page(chat_id, &ask, offset, limit, client_id).await,
                false => search_page(chat_id, topic, &ask, from, limit, client_id).await,
            };
            let _ = tx.send(TgEvent::Found {
                chat_id,
                topic,
                query,
                found: found.map(Box::new),
            });
        });
    }

    /// Searches every chat of the main list but secret ones for `ask` (its
    /// words, what's in the messages and between which days), a page from
    /// `offset` on, as [`TgEvent::FoundEverywhere`].
    pub fn search_everywhere(&self, asked: crate::global_search::Ask) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let crate::global_search::Ask {
                request,
                query,
                ask,
                offset,
            } = asked;
            let page = functions::search_messages(
                Some(enums::ChatList::Main),
                ask.words.clone(),
                offset,
                crate::global_search::PAGE,
                ask.has.map(Has::tdlib),
                None,
                // A second more on each side: Telegram may leave out the
                // limits themselves, and what's too much is dropped below.
                ask.after.map_or(0, |after| after - 1),
                ask.before.unwrap_or(0),
                client_id,
            )
            .await
            .map(|enums::FoundMessages::FoundMessages(mut found)| {
                found.messages.retain(|m| ask.takes_date(m.date));
                (found.messages, found.next_offset)
            })
            .map_err(|e| e.message);
            let _ = tx.send(TgEvent::FoundEverywhere {
                request,
                query,
                page,
            });
        });
    }

    /// Fetches a chat's pinned messages, or a forum topic's, newest first,
    /// as [`TgEvent::Pinned`] numbered `request`.
    pub fn pinned_messages(&self, chat_id: i64, topic: Option<i32>, request: u32) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let mut messages = Vec::new();
            let mut from = 0;
            for _ in 0..PINNED_PAGES {
                let result = functions::search_chat_messages(
                    chat_id,
                    forum_topic(topic),
                    String::new(),
                    None,
                    from,
                    0,
                    PINNED_PAGE,
                    Some(enums::SearchMessagesFilter::Pinned),
                    client_id,
                )
                .await;
                match result {
                    Ok(enums::FoundChatMessages::FoundChatMessages(found)) => {
                        messages.extend(found.messages);
                        from = found.next_from_message_id;
                        if from == 0 {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(TgEvent::Error(e.message));
                        let _ = tx.send(TgEvent::Pinned {
                            chat_id,
                            topic,
                            request,
                            messages: None,
                        });
                        return;
                    }
                }
            }
            let _ = tx.send(TgEvent::Pinned {
                chat_id,
                topic,
                request,
                messages: Some(messages),
            });
        });
    }

    /// Fetches a chat's scheduled messages, as [`TgEvent::Scheduled`]
    /// numbered `request`.
    pub fn scheduled_messages(&self, chat_id: i64, request: u32) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let messages = functions::get_chat_scheduled_messages(chat_id, client_id)
                .await
                .map(|enums::Messages::Messages(found)| {
                    found.messages.into_iter().flatten().collect()
                })
                .map_err(|e| e.message);
            let _ = tx.send(TgEvent::Scheduled {
                chat_id,
                request,
                messages,
            });
        });
    }

    /// Sends a scheduled message now. TDLib deletes the scheduled one
    /// (`updateDeleteMessages`) and the chat gets it as a new message.
    pub fn send_scheduled_now(&self, chat_id: i64, message_id: i64) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let sent =
                functions::edit_message_scheduling_state(chat_id, message_id, None, client_id);
            if let Err(e) = sent.await {
                let _ = tx.send(TgEvent::Error(e.message));
            }
            let _ = tx.send(TgEvent::ScheduledSent {
                chat_id,
                message_id,
            });
        });
    }

    /// Asks for messages that mention you, or answer yours, in a chat or
    /// one of a forum's topics: those you haven't seen, or a page of all of
    /// them from a message on, older or newer; or the same of yours with
    /// reactions. The answer is [`TgEvent::Mentions`]. `general` is the
    /// forum's General topic, where messages TDLib names no topic for are,
    /// and `me` your user id.
    pub fn mentions(&self, chat_id: i64, topic: Option<i32>, general: i32, me: i64, ask: Mentions) {
        use enums::SearchMessagesFilter as Filter;
        let tx = self.tx.clone();
        let client_id = self.client_id;
        // A negative offset adds that many messages newer than `from`.
        let newer = 1 - MENTIONS_PAGE;
        let (filter, mut from, offset) = match ask {
            Mentions::Unread => (Some(Filter::UnreadMention), 0, 0),
            Mentions::Before(id) => (Some(Filter::Mention), id, 0),
            Mentions::After(id) => (Some(Filter::Mention), id, newer),
            Mentions::Reactions => (Some(Filter::UnreadReaction), 0, 0),
            Mentions::ReactedBefore(id) => (None, id, 0),
            Mentions::ReactedAfter(id) => (None, id, newer),
        };
        // TDLib can't search for reactions seen: your messages are asked
        // for, and those with some kept, up to the page with the nearest.
        let mine = filter.is_none().then(|| user_sender(me));
        // TDLib finds the newest first, and the oldest unseen one is wanted.
        let pages = match ask {
            Mentions::Before(_) | Mentions::After(_) => 1,
            _ => MENTIONS_PAGES,
        };
        self.task(async move {
            let search = |topic, from| {
                functions::search_chat_messages(
                    chat_id,
                    forum_topic(topic),
                    String::new(),
                    mine.clone(),
                    from,
                    offset,
                    MENTIONS_PAGE,
                    filter.clone(),
                    client_id,
                )
            };
            // TDLib may not narrow these filters to a topic: then the
            // forum's are asked for, and the topic's kept.
            let mut narrowed = topic;
            let mut ids = Vec::new();
            let (mut failed, mut more) = (false, true);
            for page in 0..pages {
                let mut result = search(narrowed, from).await;
                if page == 0 && result.is_err() && topic.is_some() {
                    narrowed = None;
                    result = search(None, from).await;
                }
                match result {
                    Ok(enums::FoundChatMessages::FoundChatMessages(found)) => {
                        let here = found
                            .messages
                            .iter()
                            .filter(|m| topic.is_none_or(|t| topic_of(m, general) == t))
                            .filter(|m| {
                                mine.as_ref().is_none_or(|me| {
                                    let info = m.interaction_info.as_ref();
                                    sender_matches(&m.sender_id, me)
                                        && reactions::from_others(&reactions::from_info(info))
                                })
                            });
                        ids.extend(here.map(|m| m.id));
                        let page: Vec<i64> = found.messages.iter().map(|m| m.id).collect();
                        from = ask.next_page(from, &page, found.next_from_message_id);
                        more = from != 0;
                        if !more || (mine.is_some() && ask.pick(&ids).is_some()) {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(TgEvent::Error(e.message));
                        failed = true;
                        break;
                    }
                }
            }
            // Those found before a page failed are still somewhere to go.
            let found = ask.pick(&ids).is_some();
            let _ = tx.send(TgEvent::Mentions {
                chat_id,
                topic,
                ask,
                ids: (!failed || found).then_some(ids),
                cut: mine.is_some() && more && !failed && !found,
            });
        });
    }

    /// Asks what a chat is, as [`TgEvent::ChatInfo`]: a person's profile, or
    /// a group's or channel's description, with a basic group's members.
    pub fn chat_info(&self, chat_id: i64, peer: Peer) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let about = match peer {
                Peer::User(id) => match functions::get_user(id, client_id).await {
                    Ok(enums::User::User(user)) => {
                        let full = functions::get_user_full_info(id, client_id).await;
                        let full = full.ok().map(|enums::UserFullInfo::UserFullInfo(f)| f);
                        Ok(About::of_user(&user, full.as_ref()))
                    }
                    Err(e) => Err(e),
                },
                Peer::BasicGroup(id) => match functions::get_basic_group(id, client_id).await {
                    Ok(enums::BasicGroup::BasicGroup(group)) => {
                        let full = functions::get_basic_group_full_info(id, client_id).await;
                        let full = full
                            .ok()
                            .map(|enums::BasicGroupFullInfo::BasicGroupFullInfo(f)| f);
                        Ok(About::of_basic_group(&group, full.as_ref()))
                    }
                    Err(e) => Err(e),
                },
                Peer::Supergroup(id) => match functions::get_supergroup(id, client_id).await {
                    Ok(enums::Supergroup::Supergroup(group)) => {
                        let full = functions::get_supergroup_full_info(id, client_id).await;
                        let full = full
                            .ok()
                            .map(|enums::SupergroupFullInfo::SupergroupFullInfo(f)| f);
                        Ok(About::of_supergroup(&group, full.as_ref()))
                    }
                    Err(e) => Err(e),
                },
            };
            let about = match about {
                Ok(about) => Some(Box::new(about)),
                Err(e) => {
                    let _ = tx.send(TgEvent::Error(e.message));
                    None
                }
            };
            let _ = tx.send(TgEvent::ChatInfo { chat_id, about });
        });
    }

    /// Fetches a page of a supergroup's or channel's members, the most
    /// recently active first, as [`TgEvent::ChatMembers`]. TDLib sends the
    /// users first.
    pub fn chat_members(&self, chat_id: i64, supergroup_id: i64, offset: i32) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let result = functions::get_supergroup_members(
                supergroup_id,
                None,
                offset,
                info::MEMBERS_PAGE,
                client_id,
            )
            .await;
            let members = match result {
                Ok(enums::ChatMembers::ChatMembers(page)) => {
                    Some(page.members.iter().filter_map(Member::of).collect())
                }
                Err(e) => {
                    let _ = tx.send(TgEvent::Error(e.message));
                    None
                }
            };
            let _ = tx.send(TgEvent::ChatMembers {
                chat_id,
                offset,
                members,
            });
        });
    }

    /// Asks whether a message can be pinned, which depends on the chat and
    /// your rights in it.
    pub fn check_pinnable(&self, chat_id: i64, message_id: i64) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let result = functions::get_message_properties(chat_id, message_id, client_id).await;
            let pinnable = match result {
                Ok(enums::MessageProperties::MessageProperties(p)) => Some(p.can_be_pinned),
                Err(e) => {
                    let _ = tx.send(TgEvent::Error(e.message));
                    None
                }
            };
            let _ = tx.send(TgEvent::Pinnable {
                chat_id,
                message_id,
                pinnable,
            });
        });
    }

    /// Pins a message: `quietly` without a notification, `only_for_self`
    /// in a chat with one person. TDLib then sends `updateMessageIsPinned`.
    pub fn pin_message(&self, chat_id: i64, message_id: i64, quietly: bool, only_for_self: bool) {
        self.spawn(functions::pin_chat_message(
            chat_id,
            message_id,
            quietly,
            only_for_self,
            self.client_id,
        ));
    }

    /// Unpins a message. TDLib then sends `updateMessageIsPinned`.
    pub fn unpin_message(&self, chat_id: i64, message_id: i64) {
        self.spawn(functions::unpin_chat_message(
            chat_id,
            message_id,
            self.client_id,
        ));
    }

    /// Fetches the message that message `message_id` replies to, even from
    /// another chat. Failures aren't errors to show: the message was usually
    /// just deleted.
    pub fn get_replied_message(&self, chat_id: i64, message_id: i64) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let replied = functions::get_replied_message(chat_id, message_id, client_id)
                .await
                .ok()
                .map(|enums::Message::Message(m)| Box::new(m));
            let _ = tx.send(TgEvent::Replied {
                chat_id,
                message_id,
                replied,
            });
        });
    }

    /// Asks TDLib who a message can be deleted for. Answers from local data.
    pub fn check_deletable(&self, chat_id: i64, message_id: i64) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let result = functions::get_message_properties(chat_id, message_id, client_id).await;
            let deletable = match result {
                Ok(enums::MessageProperties::MessageProperties(p)) => Some(Deletable {
                    for_everyone: p.can_be_deleted_for_all_users,
                    for_me: p.can_be_deleted_only_for_self,
                }),
                Err(e) => {
                    let _ = tx.send(TgEvent::Error(e.message));
                    None
                }
            };
            let _ = tx.send(TgEvent::Deletable {
                chat_id,
                message_id,
                deletable,
            });
        });
    }

    /// Asks what reactions a message can get: the chat decides which, and
    /// some can't be added without Telegram Premium.
    pub fn available_reactions(&self, chat_id: i64, message_id: i64) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let row = reactions::COLUMNS as i32;
            let result =
                functions::get_message_available_reactions(chat_id, message_id, row, client_id)
                    .await;
            let available = match result {
                Ok(enums::AvailableReactions::AvailableReactions(r)) => Some(Available::from(r)),
                Err(e) => {
                    let _ = tx.send(TgEvent::Error(e.message));
                    None
                }
            };
            let _ = tx.send(TgEvent::Reactions {
                chat_id,
                message_id,
                available,
            });
        });
    }

    /// Adds your reaction to a message, or takes it back. TDLib shows the
    /// change at once with `updateMessageInteractionInfo`.
    pub fn react(&self, chat_id: i64, message_id: i64, kind: &ReactionKind, add: bool) {
        let Some(reaction) = kind.to_tdlib() else {
            return;
        };
        if add {
            self.spawn(functions::add_message_reaction(
                chat_id,
                message_id,
                reaction,
                false,
                true,
                self.client_id,
            ));
        } else {
            self.spawn(functions::remove_message_reaction(
                chat_id,
                message_id,
                reaction,
                self.client_id,
            ));
        }
    }

    /// Asks whether a message can be edited (TDLib knows whose it is, and
    /// how long the chat allows edits for), and for its words as Markdown.
    pub fn check_editable(&self, chat_id: i64, message_id: i64) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let result = functions::get_message_properties(chat_id, message_id, client_id).await;
            let editable = match result {
                Ok(enums::MessageProperties::MessageProperties(p)) => Some(p.can_be_edited),
                Err(e) => {
                    let _ = tx.send(TgEvent::Error(e.message));
                    None
                }
            };
            let mut text = None;
            if editable == Some(true)
                && let Ok(enums::Message::Message(message)) =
                    functions::get_message(chat_id, message_id, client_id).await
            {
                text = crate::chats::caption(&message.content).and_then(to_markdown);
            }
            let _ = tx.send(TgEvent::Editable {
                chat_id,
                message_id,
                editable,
                text,
            });
        });
    }

    /// A link to a message: `t.me/<username>/<id>` in a public chat, which
    /// opens in a browser, else one that opens in Telegram's apps.
    pub fn message_link(&self, chat_id: i64, message_id: i64) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let link = functions::get_message_link(chat_id, message_id, 0, false, false, client_id)
                .await
                .map(|enums::MessageLink::MessageLink(l)| l.link)
                .map_err(|e| e.message);
            let _ = tx.send(TgEvent::MessageLink {
                chat_id,
                message_id,
                link,
            });
        });
    }

    /// Who has seen your message `message_id`, in a group, or when the other
    /// person read it, in a chat with one. TDLib is asked first whether
    /// Telegram says, so its refusals can be put in tuigram's words.
    pub fn seen(&self, chat_id: i64, message_id: i64, request: u32) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let asked = async {
                let enums::MessageProperties::MessageProperties(can) =
                    functions::get_message_properties(chat_id, message_id, client_id).await?;
                if can.can_get_viewers {
                    let enums::MessageViewers::MessageViewers(seen) =
                        functions::get_message_viewers(chat_id, message_id, client_id).await?;
                    return Ok(Seen::by(&seen.viewers));
                }
                if can.can_get_read_date {
                    let date =
                        functions::get_message_read_date(chat_id, message_id, client_id).await?;
                    return Ok(Seen::read(&date));
                }
                Ok(Seen::Untold)
            };
            let seen: Result<Seen, types::Error> = asked.await;
            let seen = seen.map_err(|e| e.message);
            let _ = tx.send(TgEvent::Seen { request, seen });
        });
    }

    /// Replaces a text message's text, with its Markdown made formatting.
    /// TDLib then sends `updateMessageContent` and `updateMessageEdited`.
    pub fn edit_text(&self, chat_id: i64, message_id: i64, text: String) {
        let content = enums::InputMessageContent::InputMessageText(types::InputMessageText {
            text: markdown(text),
            link_preview_options: None,
            clear_draft: false,
        });
        self.spawn(functions::edit_message_text(
            chat_id,
            message_id,
            content,
            self.client_id,
        ));
    }

    /// Replaces the caption of a photo, video or file; empty removes it.
    /// `above` keeps it over the media.
    pub fn edit_caption(&self, chat_id: i64, message_id: i64, text: String, above: bool) {
        self.spawn(functions::edit_message_caption(
            chat_id,
            message_id,
            Some(markdown(text)),
            above,
            self.client_id,
        ));
    }

    /// Deletes a message for everyone in the chat (`revoke`), or only for
    /// you. TDLib confirms with `updateDeleteMessages`.
    pub fn delete_message(&self, chat_id: i64, message_id: i64, revoke: bool) {
        self.spawn(functions::delete_messages(
            chat_id,
            vec![message_id],
            revoke,
            self.client_id,
        ));
    }

    /// Sends a message, its Markdown made formatting (see [`markdown`]), as
    /// a reply to `reply_to` if given, with its quote. TDLib first reports it with a
    /// temporary id (`updateNewMessage`), then `updateMessageSendSucceeded`
    /// or `…Failed`; one it refuses outright comes back as
    /// [`TgEvent::Refused`]. In a `secret` chat, links go without a preview
    /// (see [`text_content`]). Given `schedule_at` (a unix time), it's a
    /// scheduled message instead, sent by Telegram when that time comes.
    pub fn send_text(
        &self,
        chat_id: i64,
        topic: Option<Topic>,
        text: String,
        reply_to: Option<Reply>,
        secret: bool,
        schedule_at: Option<i32>,
    ) {
        let content = text_content(markdown(text.clone()), secret);
        let send = self.send_message(chat_id, topic, content, reply_to.clone(), schedule_at);
        let tx = self.tx.clone();
        self.task(async move {
            if let Err(e) = send.await {
                let unsent = Box::new(Unsent {
                    text,
                    reply_to,
                    ..Unsent::default()
                });
                let why = e.message;
                let _ = tx.send(TgEvent::Refused {
                    chat_id,
                    topic,
                    unsent,
                    why,
                });
            }
        });
    }

    /// Rolls a die: Telegram picks the value, which TDLib brings once it
    /// lands (`updateMessageContent`). Otherwise as [`Self::send_text`].
    pub fn send_dice(
        &self,
        chat_id: i64,
        topic: Option<Topic>,
        reply_to: Option<Reply>,
        schedule_at: Option<i32>,
    ) {
        let content = enums::InputMessageContent::InputMessageDice(types::InputMessageDice {
            emoji: crate::dice::EMOJI.into(),
            clear_draft: true,
        });
        let send = self.send_message(chat_id, topic, content, reply_to.clone(), schedule_at);
        let tx = self.tx.clone();
        self.task(async move {
            if let Err(e) = send.await {
                let unsent = Box::new(Unsent {
                    text: crate::dice::EMOJI.into(),
                    reply_to,
                    ..Unsent::default()
                });
                let why = e.message;
                let _ = tx.send(TgEvent::Refused {
                    chat_id,
                    topic,
                    unsent,
                    why,
                });
            }
        });
    }

    /// Sends text as it is, without making its Markdown formatting: a
    /// bot's reply button sends its words exactly.
    pub fn send_plain(
        &self,
        chat_id: i64,
        topic: Option<Topic>,
        text: String,
        reply_to: Option<Reply>,
    ) {
        let content = text_content(plain(text), false);
        self.send_content(chat_id, topic, content, reply_to, None);
    }

    fn send_content(
        &self,
        chat_id: i64,
        topic: Option<Topic>,
        content: enums::InputMessageContent,
        reply_to: Option<Reply>,
        schedule_at: Option<i32>,
    ) {
        self.spawn(self.send_message(chat_id, topic, content, reply_to, schedule_at));
    }

    fn send_message(
        &self,
        chat_id: i64,
        topic: Option<Topic>,
        content: enums::InputMessageContent,
        reply_to: Option<Reply>,
        schedule_at: Option<i32>,
    ) -> impl Future<Output = Result<enums::Message, types::Error>> + Send + 'static {
        let options = schedule_at.map(|send_date| types::MessageSendOptions {
            scheduling_state: Some(enums::MessageSchedulingState::SendAtDate(
                types::MessageSchedulingStateSendAtDate {
                    send_date,
                    repeat_period: 0,
                },
            )),
            ..Default::default()
        });
        let reply_to = reply_to.as_ref().map(reply_to_message);
        functions::send_message(
            chat_id,
            message_topic(topic),
            reply_to,
            options,
            content,
            self.client_id,
        )
    }

    /// A page of who added reaction `kind` to a message, or any reaction,
    /// from `offset` (empty for the first). The next offset is empty once
    /// TDLib sends nobody, though not when none it sent can be named.
    pub fn added_reactions(
        &self,
        chat_id: i64,
        message_id: i64,
        kind: Option<ReactionKind>,
        offset: String,
        request: u32,
    ) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        let reaction = kind.as_ref().and_then(ReactionKind::to_tdlib);
        self.task(async move {
            let result = functions::get_message_added_reactions(
                chat_id,
                message_id,
                reaction,
                offset,
                crate::who_reacted::PAGE,
                client_id,
            )
            .await;
            let page = match result {
                Ok(enums::AddedReactions::AddedReactions(page)) => {
                    let added = page
                        .reactions
                        .iter()
                        .filter_map(|r| {
                            Some(crate::who_reacted::Added {
                                who: Sender::from(&r.sender_id),
                                kind: crate::reactions::kind_of(&r.r#type)?,
                                date: r.date,
                            })
                        })
                        .collect();
                    let next = match page.reactions.is_empty() {
                        true => String::new(),
                        false => page.next_offset,
                    };
                    Ok((added, next))
                }
                Err(e) => Err(e.message),
            };
            let _ = tx.send(TgEvent::AddedReactions {
                chat_id,
                request,
                page,
            });
        });
    }

    /// Asks where channel post `message_id`'s comments are: they're a
    /// thread in the channel's discussion group.
    pub fn comment_thread(&self, chat_id: i64, message_id: i64) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let thread = functions::get_message_thread(chat_id, message_id, client_id)
                .await
                .map(|enums::MessageThreadInfo::MessageThreadInfo(t)| {
                    (t.chat_id, t.message_thread_id)
                })
                .map_err(|e| e.message);
            let _ = tx.send(TgEvent::CommentThread {
                chat_id,
                message_id,
                thread,
            });
        });
    }

    /// Sends a sticker, as a reply to message `reply_to` if given.
    pub fn send_sticker(
        &self,
        chat_id: i64,
        topic: Option<Topic>,
        sticker: &Sticker,
        reply_to: Option<Reply>,
    ) {
        let content = enums::InputMessageContent::InputMessageSticker(types::InputMessageSticker {
            sticker: enums::InputFile::Id(types::InputFileId {
                id: sticker.file_id,
            }),
            thumbnail: None,
            width: sticker.width,
            height: sticker.height,
            emoji: sticker.emoji.clone(),
        });
        self.send_content(chat_id, topic, content, reply_to, None);
    }

    /// Sends a recorded voice message: Opus in an Ogg file at `temp`, with
    /// its length and the waveform the bubble will draw. The file is
    /// deleted once Telegram has the message (the app's
    /// `updateMessageSendSucceeded` handling sees to it), or at once if the
    /// message is refused.
    pub fn send_voice(
        &self,
        chat_id: i64,
        topic: Option<Topic>,
        temp: PathBuf,
        duration: i32,
        waveform: String,
    ) {
        let local = enums::InputFile::Local(types::InputFileLocal {
            path: temp.to_string_lossy().into_owned(),
        });
        let content =
            enums::InputMessageContent::InputMessageVoiceNote(types::InputMessageVoiceNote {
                voice_note: local,
                duration,
                waveform,
                caption: None,
                self_destruct_type: None,
            });
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let result = functions::send_message(
                chat_id,
                message_topic(topic),
                None,
                None,
                content,
                client_id,
            )
            .await;
            if let Err(e) = result {
                let _ = std::fs::remove_file(&temp);
                let _ = tx.send(TgEvent::Error(e.message));
            }
        });
    }

    /// Asks for the stickers of a tab of the sticker panel.
    pub fn stickers(&self, source: Source) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let result = match source {
                Source::Recent => functions::get_recent_stickers(false, client_id)
                    .await
                    .map(|enums::Stickers::Stickers(s)| s.stickers),
                Source::Favorites => functions::get_favorite_stickers(client_id)
                    .await
                    .map(|enums::Stickers::Stickers(s)| s.stickers),
                Source::Set(id) => functions::get_sticker_set(id, client_id)
                    .await
                    .map(|enums::StickerSet::StickerSet(s)| s.stickers),
            };
            let stickers = match result {
                Ok(stickers) => Some(stickers),
                Err(e) => {
                    let _ = tx.send(TgEvent::Error(e.message));
                    None
                }
            };
            let _ = tx.send(TgEvent::Stickers { source, stickers });
        });
    }

    /// Asks for the sticker sets you added, for the sticker panel's tabs.
    pub fn sticker_sets(&self) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let result =
                functions::get_installed_sticker_sets(enums::StickerType::Regular, client_id).await;
            let sets = match result {
                Ok(enums::StickerSets::StickerSets(s)) => {
                    Some(s.sets.into_iter().map(|set| (set.id, set.title)).collect())
                }
                Err(e) => {
                    let _ = tx.send(TgEvent::Error(e.message));
                    None
                }
            };
            let _ = tx.send(TgEvent::StickerSets(sets));
        });
    }

    /// Finds stickers by emoji, or by a word their emoji or set are known
    /// by: your own first, then others Telegram suggests.
    pub fn find_stickers(&self, chat_id: i64, query: String) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let result = functions::get_stickers(
                enums::StickerType::Regular,
                query.clone(),
                STICKER_SEARCH_LIMIT,
                chat_id,
                client_id,
            )
            .await;
            let stickers = match result {
                Ok(enums::Stickers::Stickers(s)) => Some(s.stickers),
                Err(e) => {
                    let _ = tx.send(TgEvent::Error(e.message));
                    None
                }
            };
            let _ = tx.send(TgEvent::StickersFound { query, stickers });
        });
    }

    /// Sends files in order, one album per group (a group of one is a plain
    /// message), each request waiting for the one before so they arrive in
    /// that order. The caption goes under the first file, and the first
    /// group answers message `reply_to` if given. Uploads continue after
    /// TDLib reports the messages, like a text message's sending. A group
    /// Telegram refuses outright comes back, with the files after it, and
    /// the caption and the reply if they didn't go, as [`TgEvent::Refused`];
    /// `as_files` is Ctrl-t's, for that.
    pub fn send_files(
        &self,
        chat_id: i64,
        topic: Option<Topic>,
        groups: Vec<Vec<Upload>>,
        caption: String,
        reply_to: Option<Reply>,
        as_files: bool,
    ) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        let text = caption.clone();
        let mut caption = (!caption.is_empty()).then(|| markdown(caption));
        self.task(async move {
            let mut reply_id = reply_to;
            let mut groups = groups.into_iter();
            while let Some(group) = groups.next() {
                let files: Vec<String> = group.iter().map(|u| u.path().to_string()).collect();
                let text = if caption.is_some() {
                    text.clone()
                } else {
                    String::new()
                };
                let mut contents: Vec<_> = group
                    .into_iter()
                    .map(|upload| upload.content(caption.take()))
                    .collect();
                let answers = reply_id.take();
                let reply_to = answers.as_ref().map(reply_to_message);
                let result = if contents.len() == 1 {
                    let content = contents.remove(0);
                    let topic = message_topic(topic);
                    functions::send_message(chat_id, topic, reply_to, None, content, client_id)
                        .await
                        .map(drop)
                } else {
                    functions::send_message_album(
                        chat_id,
                        message_topic(topic),
                        reply_to,
                        None,
                        contents,
                        client_id,
                    )
                    .await
                    .map(drop)
                };
                // What failed once (no right to send media, say) fails again.
                if let Err(e) = result {
                    let rest = groups.flatten().map(|u| u.path().to_string());
                    let files = files.into_iter().chain(rest).collect();
                    let unsent = Box::new(Unsent {
                        text,
                        files,
                        as_files,
                        reply_to: answers,
                    });
                    let why = e.message;
                    let _ = tx.send(TgEvent::Refused {
                        chat_id,
                        topic,
                        unsent,
                        why,
                    });
                    break;
                }
            }
        });
    }

    /// Forwards messages of chat `from_chat_id`, in order, to chat
    /// `chat_id`. They arrive there as new messages.
    pub fn forward(&self, chat_id: i64, from_chat_id: i64, message_ids: Vec<i64>) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let result = functions::forward_messages(
                chat_id,
                None,
                from_chat_id,
                message_ids,
                None,
                false, // send_copy: keep "Forwarded from"
                false, // remove_caption
                client_id,
            )
            .await;
            let _ = match result {
                Ok(_) => tx.send(TgEvent::Forwarded { chat_id }),
                Err(e) => tx.send(TgEvent::Error(e.message)),
            };
        });
    }

    /// Searches your contacts, your chats on Telegram's servers, and
    /// Telegram's public chats, for the `s` picker. TDLib sends the users
    /// and chats it finds as updates first.
    pub fn find_chats(&self, query: String) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let user_ids =
                match functions::search_contacts(query.clone(), CONTACT_SEARCH_LIMIT, client_id)
                    .await
                {
                    Ok(enums::Users::Users(u)) => u.user_ids,
                    Err(_) => Vec::new(),
                };
            // Chats of yours the local cache doesn't know yet: people you
            // wrote to before, groups you're in.
            let mut chat_ids = match functions::search_chats_on_server(
                query.clone(),
                CONTACT_SEARCH_LIMIT,
                client_id,
            )
            .await
            {
                Ok(enums::Chats::Chats(c)) => c.chat_ids,
                Err(_) => Vec::new(),
            };
            // Too short a query, or one searched too often, is an error;
            // either way nothing was found.
            let public = match functions::search_public_chats(query.clone(), client_id).await {
                Ok(enums::Chats::Chats(c)) => c.chat_ids,
                Err(_) => Vec::new(),
            };
            for id in public {
                if !chat_ids.contains(&id) {
                    chat_ids.push(id);
                }
            }
            let _ = tx.send(TgEvent::ChatsFound {
                query,
                chat_ids,
                user_ids,
            });
        });
    }

    /// Opens a chat with one of your contacts, creating it if there's none.
    pub fn find_private_chat(&self, user_id: i64, request: String) {
        let client_id = self.client_id;
        self.find(request, async move {
            let enums::Chat::Chat(chat) = functions::create_private_chat(user_id, false, client_id)
                .await
                .map_err(|e| Missed::Said(e.message))?;
            Ok(Spot::chat(chat.id))
        });
    }

    /// Finds the chat with a username: a person, bot, group or channel.
    pub fn find_username(&self, username: String, request: String) {
        let client_id = self.client_id;
        self.find(request, async move {
            let id = public_chat(&username, client_id).await?;
            Ok(Spot::chat(id))
        });
    }

    /// Follows a t.me link: to a chat, to a message in one, or an invite.
    /// An invite to a chat you're not in comes back as [`TgEvent::Invite`],
    /// to ask first.
    pub fn find_link(&self, link: String, request: String) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.find(request.clone(), async move {
            let kind = functions::get_internal_link_type(link.clone(), client_id)
                .await
                .map_err(|_| Missed::Elsewhere)?;
            match kind {
                enums::InternalLinkType::PublicChat(p) => {
                    Ok(Spot::chat(public_chat(&p.chat_username, client_id).await?))
                }
                enums::InternalLinkType::Message(m) => {
                    let enums::MessageLinkInfo::MessageLinkInfo(info) =
                        functions::get_message_link_info(m.url, client_id)
                            .await
                            .map_err(|e| Missed::Said(e.message))?;
                    if info.chat_id == 0 {
                        return Err(Missed::Said(lang::t("That message can't be found").into()));
                    }
                    // In a forum, a link can lead to a topic, or a message
                    // in one.
                    let topic = match info.topic_id {
                        Some(enums::MessageTopic::Forum(t)) => Some(t.forum_topic_id),
                        _ => None,
                    };
                    Ok(Spot {
                        chat_id: info.chat_id,
                        topic,
                        message_id: info.message.map(|m| m.id),
                    })
                }
                enums::InternalLinkType::ChatInvite(i) => {
                    let enums::ChatInviteLinkInfo::ChatInviteLinkInfo(info) =
                        functions::check_chat_invite_link(i.invite_link.clone(), client_id)
                            .await
                            .map_err(|e| Missed::Said(e.message))?;
                    // A chat you're in has an id and no time limit on reading it.
                    if info.chat_id != 0 && info.accessible_for == 0 {
                        return Ok(Spot::chat(info.chat_id));
                    }
                    let invite = Invite {
                        title: crate::text::clean(&info.title),
                        members: info.member_count,
                        channel: matches!(info.r#type, enums::InviteLinkChatType::Channel),
                        badge: Badge::of(info.verification_status.as_ref(), false),
                        by_request: info.creates_join_request,
                    };
                    let _ = tx.send(TgEvent::Invite {
                        request,
                        link: i.invite_link,
                        invite,
                    });
                    Err(Missed::Quiet)
                }
                _ => Err(Missed::Elsewhere),
            }
        });
    }

    /// Joins a chat with an invite link, then opens it.
    pub fn join_by_link(&self, link: String, request: String) {
        let client_id = self.client_id;
        self.find(request, async move {
            let enums::Chat::Chat(chat) = functions::join_chat_by_invite_link(link, client_id)
                .await
                .map_err(|e| Missed::Said(e.message))?;
            Ok(Spot::chat(chat.id))
        });
    }

    /// Joins a public group or channel. TDLib then sends `updateSupergroup`.
    pub fn join_chat(&self, chat_id: i64) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let _ = match functions::join_chat(chat_id, client_id).await {
                Ok(()) => tx.send(TgEvent::Joined { chat_id }),
                Err(e) => tx.send(TgEvent::Error(e.message)),
            };
        });
    }

    /// Searches a group's members by name, for `@` completion. TDLib sends
    /// the users first.
    pub fn find_members(&self, chat_id: i64, query: String) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let result = functions::search_chat_members(
                chat_id,
                query.clone(),
                MEMBER_SEARCH_LIMIT,
                None,
                client_id,
            )
            .await;
            let user_ids = match result {
                Ok(enums::ChatMembers::ChatMembers(m)) => m
                    .members
                    .into_iter()
                    .filter_map(|m| match m.member_id {
                        enums::MessageSender::User(u) => Some(u.user_id),
                        enums::MessageSender::Chat(_) => None,
                    })
                    .collect(),
                Err(_) => Vec::new(),
            };
            let _ = tx.send(TgEvent::Members {
                chat_id,
                query,
                user_ids,
            });
        });
    }

    /// Asks how much you boosted a supergroup, as [`TgEvent::Boosts`]. A
    /// failure says nothing: Telegram then decides what you may send.
    pub fn boosts(&self, supergroup_id: i64) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            if let Ok(enums::SupergroupFullInfo::SupergroupFullInfo(info)) =
                functions::get_supergroup_full_info(supergroup_id, client_id).await
            {
                let _ = tx.send(TgEvent::Boosts {
                    supergroup_id,
                    mine: info.my_boost_count,
                    needed: info.unrestrict_boost_count,
                });
            }
        });
    }

    /// Asks what commands the bots of a chat take: the bot a private chat is
    /// with, or the bots in a group.
    pub fn bot_commands(&self, chat_id: i64, peer: Peer) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let by_bot: Vec<(i64, Vec<types::BotCommand>)> = match peer {
                Peer::User(id) => match functions::get_user_full_info(id, client_id).await {
                    Ok(enums::UserFullInfo::UserFullInfo(info)) => info
                        .bot_info
                        .map(|b| vec![(id, b.commands)])
                        .unwrap_or_default(),
                    Err(_) => Vec::new(),
                },
                Peer::BasicGroup(id) => {
                    match functions::get_basic_group_full_info(id, client_id).await {
                        Ok(enums::BasicGroupFullInfo::BasicGroupFullInfo(info)) => info
                            .bot_commands
                            .into_iter()
                            .map(|b| (b.bot_user_id, b.commands))
                            .collect(),
                        Err(_) => Vec::new(),
                    }
                }
                Peer::Supergroup(id) => {
                    match functions::get_supergroup_full_info(id, client_id).await {
                        Ok(enums::SupergroupFullInfo::SupergroupFullInfo(info)) => info
                            .bot_commands
                            .into_iter()
                            .map(|b| (b.bot_user_id, b.commands))
                            .collect(),
                        Err(_) => Vec::new(),
                    }
                }
            };
            // A bot writes these, so they're cleaned like any message.
            let commands = by_bot
                .into_iter()
                .flat_map(|(bot, commands)| {
                    commands.into_iter().map(move |c| crate::complete::Command {
                        bot,
                        name: crate::text::flat(&c.command),
                        description: crate::text::flat(&c.description),
                    })
                })
                .collect();
            let _ = tx.send(TgEvent::Commands { chat_id, commands });
        });
    }

    /// Pins a chat to the top of a list, or unpins it. TDLib then sends
    /// `updateChatPosition`; past Telegram's limit it's an error.
    pub fn pin_chat(&self, list: List, chat_id: i64, pinned: bool) {
        self.spawn(functions::toggle_chat_is_pinned(
            list.tdlib(),
            chat_id,
            pinned,
            self.client_id,
        ));
    }

    /// Changes how a chat notifies (`m` mutes it). TDLib then sends
    /// `updateChatNotificationSettings`.
    pub fn set_notifications(&self, chat_id: i64, settings: types::ChatNotificationSettings) {
        self.spawn(functions::set_chat_notification_settings(
            chat_id,
            settings,
            self.client_id,
        ));
    }

    /// Sends a poll: its question and answers plain, `anonymous` or with
    /// the voters shown, taking one answer or, with `several`, more.
    /// TDLib first reports it with a temporary id (`updateNewMessage`),
    /// then `updateMessageSendSucceeded` or `…Failed`.
    pub fn send_poll(
        &self,
        chat_id: i64,
        topic: Option<Topic>,
        question: String,
        answers: Vec<String>,
        anonymous: bool,
        several: bool,
    ) {
        let content = enums::InputMessageContent::InputMessagePoll(types::InputMessagePoll {
            question: plain(question),
            options: answers.into_iter().map(plain).collect(),
            is_anonymous: anonymous,
            r#type: enums::PollType::Regular(types::PollTypeRegular {
                allow_multiple_answers: several,
            }),
        });
        self.spawn(functions::send_message(
            chat_id,
            message_topic(topic),
            None,
            None,
            content,
            self.client_id,
        ));
    }

    /// Votes in a poll for these answers, by index; none takes your vote
    /// back. TDLib then sends the poll's new counts.
    pub fn vote(&self, chat_id: i64, message_id: i64, answers: Vec<i32>) {
        self.spawn(functions::set_poll_answer(
            chat_id,
            message_id,
            answers,
            self.client_id,
        ));
    }

    /// Presses a bot's button on its message, sending the bot the button's
    /// data. Its answer comes back as [`TgEvent::BotAnswer`]; one that
    /// doesn't come in time is an error.
    pub fn press_button(
        &self,
        chat_id: i64,
        topic: Option<Topic>,
        message_id: i64,
        data: String,
        label: String,
    ) {
        let payload = enums::CallbackQueryPayload::Data(types::CallbackQueryPayloadData { data });
        self.ask_bot(chat_id, topic, message_id, payload, label);
    }

    /// Presses a game's Play button: the bot answers with the game's page,
    /// as [`TgEvent::BotAnswer`]'s link.
    pub fn play_game(
        &self,
        chat_id: i64,
        topic: Option<Topic>,
        message_id: i64,
        game_short_name: String,
        label: String,
    ) {
        let payload =
            enums::CallbackQueryPayload::Game(types::CallbackQueryPayloadGame { game_short_name });
        self.ask_bot(chat_id, topic, message_id, payload, label);
    }

    fn ask_bot(
        &self,
        chat_id: i64,
        topic: Option<Topic>,
        message_id: i64,
        payload: enums::CallbackQueryPayload,
        label: String,
    ) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let answer =
                functions::get_callback_query_answer(chat_id, message_id, payload, client_id).await;
            let _ = match answer {
                Ok(enums::CallbackQueryAnswer::CallbackQueryAnswer(a)) => {
                    tx.send(TgEvent::BotAnswer {
                        chat_id,
                        topic,
                        label,
                        text: a.text,
                        alert: a.show_alert,
                        url: a.url,
                    })
                }
                Err(e) => tx.send(TgEvent::Error(e.message)),
            };
        });
    }

    /// Asks Telegram for the bot's web app at `url`, signed in as you, for
    /// [`TgEvent::WebApp`], as agreed at `since`. TDLib keeps the launch
    /// alive until it's closed.
    pub fn open_web_app(
        &self,
        chat_id: i64,
        topic: Option<i32>,
        bot_user_id: i64,
        url: String,
        since: SystemTime,
    ) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let parameters = types::WebAppOpenParameters {
                theme: None,
                application_name: "tuigram".into(),
                mode: None,
            };
            let topic_id = forum_topic(topic);
            let info = functions::open_web_app(
                chat_id,
                bot_user_id,
                url.clone(),
                topic_id,
                None,
                parameters,
                client_id,
            )
            .await;
            let _ = match info {
                Ok(enums::WebAppInfo::WebAppInfo(info)) => tx.send(TgEvent::WebApp {
                    chat_id,
                    topic,
                    asked: url,
                    since,
                    launch_id: info.launch_id,
                    url: info.url,
                }),
                Err(e) => tx.send(TgEvent::WebAppFailed {
                    since,
                    why: e.message,
                }),
            };
        });
    }

    /// Tells TDLib a web app launch is over, so it stops keeping it alive.
    pub fn close_web_app(&self, launch_id: i64) {
        self.spawn(functions::close_web_app(launch_id, self.client_id));
    }

    /// Starts a secret chat with someone, then opens it. It waits for their
    /// app to come online and accept it before anything can be sent.
    pub fn start_secret_chat(&self, user_id: i64, request: String) {
        let client_id = self.client_id;
        self.find(request, async move {
            let enums::Chat::Chat(chat) = functions::create_new_secret_chat(user_id, client_id)
                .await
                .map_err(|e| Missed::Said(e.message))?;
            Ok(Spot::chat(chat.id))
        });
    }

    /// Ends a secret chat for both sides, unless it's no longer `open`, and
    /// deletes its messages from this computer. TDLib then sends
    /// `updateSecretChat` and takes it out of the list.
    pub fn end_secret_chat(&self, chat_id: i64, secret_id: i32, open: bool) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let ended = async {
                // Deleting the history leaves the draft in TDLib's database,
                // and a closed chat may take none, so it goes first. It's
                // no reason not to end the chat.
                let none = draft::Keep {
                    chat_id,
                    topic: None,
                    draft: None,
                };
                let _ = set_draft(none, client_id).await;
                if open {
                    functions::close_secret_chat(secret_id, client_id).await?;
                }
                functions::delete_chat_history(chat_id, true, false, client_id).await
            };
            let _ = match ended.await {
                Ok(()) => tx.send(TgEvent::Left { chat_id }),
                Err(e) => tx.send(TgEvent::Error(e.message)),
            };
        });
    }

    /// Sets how long new messages last: in a secret chat, once they're seen.
    /// TDLib then sends `updateChatMessageAutoDeleteTime`, and a message
    /// saying so.
    pub fn set_timer(&self, chat_id: i64, seconds: i32) {
        self.spawn(functions::set_chat_message_auto_delete_time(
            chat_id,
            seconds,
            self.client_id,
        ));
    }

    /// Tells TDLib a message's photo, video or voice message was opened:
    /// its self-destruct timer starts, and the sender sees it was opened.
    pub fn open_content(&self, chat_id: i64, message_id: i64) {
        self.spawn(functions::open_message_content(
            chat_id,
            message_id,
            self.client_id,
        ));
    }

    /// Whether Telegram offers this session the secret chats others start.
    /// One goes to whichever of your devices accepts it first, so a session
    /// that takes them can keep them from your phone.
    pub fn accept_secret_chats(&self, accept: bool) {
        self.accept.wanted.store(accept, Ordering::Relaxed);
        let state = Arc::clone(&self.accept);
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            // One at a time, each applying the latest wish, so a quick tick
            // and untick can't end with an older one applied last.
            let _applying = state.applying.lock().await;
            let accept = state.wanted.load(Ordering::Relaxed);
            let set = async {
                let enums::Sessions::Sessions(sessions) =
                    functions::get_active_sessions(client_id).await?;
                match sessions.sessions.into_iter().find(|s| s.is_current) {
                    Some(this) if this.can_accept_secret_chats != accept => {
                        functions::toggle_session_can_accept_secret_chats(
                            this.id, accept, client_id,
                        )
                        .await
                    }
                    _ => Ok(()),
                }
            };
            if let Err(e) = set.await {
                let why = if accept {
                    lang::t("Couldn't take the secret chats others start")
                } else {
                    lang::t("Couldn't leave to your phone the secret chats others start")
                };
                let why = format!("{why}: {}", e.message);
                let _ = tx.send(TgEvent::Error(why));
            }
        });
    }

    /// Leaves a group or channel. TDLib then takes it out of the list.
    pub fn leave_chat(&self, chat_id: i64) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let _ = match functions::leave_chat(chat_id, client_id).await {
                Ok(()) => tx.send(TgEvent::Left { chat_id }),
                Err(e) => tx.send(TgEvent::Error(e.message)),
            };
        });
    }

    /// Runs a lookup of a chat to open, and reports it as
    /// [`TgEvent::ChatFound`].
    fn find(
        &self,
        request: String,
        lookup: impl Future<Output = Result<Spot, Missed>> + Send + 'static,
    ) {
        let tx = self.tx.clone();
        self.task(async move {
            let found = lookup.await;
            let _ = tx.send(TgEvent::ChatFound { request, found });
        });
    }

    /// Tells the chat you're typing, or that you stopped. Others see it for
    /// about 5 seconds unless it's sent again. Failing is harmless (TDLib
    /// already skips chats you can't write in), so errors aren't shown.
    pub fn send_typing(&self, chat_id: i64, topic: Option<Topic>, typing: bool) {
        let action = typing.then_some(enums::ChatAction::Typing);
        let client_id = self.client_id;
        self.task(async move {
            let topic = message_topic(topic);
            let _ = functions::send_chat_action(chat_id, topic, action, client_id).await;
        });
    }

    /// Downloads a file into TDLib's files directory, or returns at once if it's
    /// already there.
    pub fn download(&self, file_id: i32) {
        self.fetch_file(file_id, DOWNLOAD_PRIORITY, true);
    }

    /// Like [`download`](Self::download), for files nobody asked for (chat
    /// photos): they wait behind other downloads, and a failure isn't reported.
    pub fn download_quiet(&self, file_id: i32) {
        self.fetch_file(file_id, QUIET_DOWNLOAD_PRIORITY, false);
    }

    fn fetch_file(&self, file_id: i32, priority: i32, report_errors: bool) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            // synchronous = true: answer only once the whole file is on disk.
            let result = functions::download_file(file_id, priority, 0, 0, true, client_id).await;
            let path = match result {
                Ok(enums::File::File(f)) if f.local.is_downloading_completed => Some(f.local.path),
                Ok(_) => None,
                Err(e) => {
                    if report_errors {
                        let _ = tx.send(TgEvent::Error(e.message));
                    }
                    None
                }
            };
            let _ = tx.send(TgEvent::Downloaded { file_id, path });
        });
    }

    /// Shows the user as online to others, or not. While online, TDLib also
    /// sends notifications without waiting to see if the phone reads the
    /// message first.
    pub fn set_online(&self, online: bool) {
        let value = enums::OptionValue::Boolean(types::OptionValueBoolean { value: online });
        self.set_option("online", value);
    }

    /// Turns on TDLib's notifications (`updateNotificationGroup`), which are
    /// off until a client says how many chats it shows at once.
    pub fn enable_notifications(&self) {
        let value = enums::OptionValue::Integer(types::OptionValueInteger {
            value: NOTIFICATION_GROUPS,
        });
        self.set_option("notification_group_count_max", value);
    }

    fn set_option(&self, name: &str, value: enums::OptionValue) {
        self.spawn(functions::set_option(
            name.into(),
            Some(value),
            self.client_id,
        ));
    }

    /// Marks messages as read, which also sends read receipts. In a forum,
    /// the messages are a topic's, read there.
    pub fn view_messages(&self, chat_id: i64, topic: Option<i32>, message_ids: Vec<i64>) {
        let source = topic.map(|_| enums::MessageSource::ForumTopicHistory);
        self.spawn(functions::view_messages(
            chat_id,
            message_ids,
            source,
            true,
            self.client_id,
        ));
    }

    /// Marks a chat as unread, or not, though nothing in it may be: a
    /// reminder only you see, which Telegram's apps set. TDLib then sends
    /// `updateChatIsMarkedAsUnread`.
    pub fn mark_unread(&self, chat_id: i64, marked: bool) {
        self.spawn(functions::toggle_chat_is_marked_as_unread(
            chat_id,
            marked,
            self.client_id,
        ));
    }

    /// Moves a chat to the archive, or out of it to the main list. TDLib
    /// then sends `updateChatPosition` for both.
    pub fn archive(&self, chat_id: i64, archive: bool) {
        let list = if archive { List::Archive } else { List::Main };
        self.spawn(functions::add_chat_to_list(
            chat_id,
            list.tdlib(),
            self.client_id,
        ));
    }

    /// Fetches a page of a forum's topics, from where the last one ended,
    /// as [`TgEvent::Topics`] numbered `request`.
    pub fn forum_topics(&self, chat_id: i64, request: u32, from: Offset) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let result = functions::get_forum_topics(
                chat_id,
                String::new(),
                from.date,
                from.message_id,
                from.topic_id,
                topics::PAGE,
                client_id,
            )
            .await;
            let page = match result {
                Ok(enums::ForumTopics::ForumTopics(page)) => Some(page),
                Err(e) => {
                    let _ = tx.send(TgEvent::Error(e.message));
                    None
                }
            };
            let _ = tx.send(TgEvent::Topics {
                chat_id,
                request,
                page,
            });
        });
    }

    /// Fetches one of a forum's topics as it is now, as [`TgEvent::Topic`].
    /// Failing says nothing: the topic was deleted, or the forum left.
    pub fn forum_topic(&self, chat_id: i64, topic_id: i32) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let result = functions::get_forum_topic(chat_id, topic_id, client_id).await;
            let topic = result
                .ok()
                .map(|enums::ForumTopic::ForumTopic(t)| Box::new(t));
            let _ = tx.send(TgEvent::Topic {
                chat_id,
                topic_id,
                topic,
            });
        });
    }

    /// Sends messages Telegram didn't take again. TDLib deletes the ones
    /// that failed and sends new ones (`updateNewMessage`).
    pub fn resend(&self, chat_id: i64, message_ids: Vec<i64>) {
        // An empty quote drops one Telegram refused; none at all keeps it.
        // TDLib reads it only then, and only for a single message.
        let no_quote = types::InputTextQuote::default();
        self.spawn(functions::resend_messages(
            chat_id,
            message_ids,
            Some(no_quote),
            0,
            self.client_id,
        ));
    }

    /// Keeps what's left written in a chat as its draft, or clears it.
    /// TDLib then sends `updateChatDraftMessage`, or `updateForumTopic`.
    pub fn set_draft(&self, keep: draft::Keep) {
        self.spawn(set_draft(keep, self.client_id));
    }

    /// The message a chat's draft answers, to show over the composer.
    pub fn draft_reply(&self, chat_id: i64, topic: Option<i32>, message_id: i64) {
        let tx = self.tx.clone();
        let client_id = self.client_id;
        self.task(async move {
            let message = match functions::get_message(chat_id, message_id, client_id).await {
                Ok(enums::Message::Message(m)) => Some(Box::new(m)),
                Err(_) => None,
            };
            let _ = tx.send(TgEvent::DraftReply {
                chat_id,
                topic,
                message_id,
                message,
            });
        });
    }

    /// Flushes TDLib's database and ends with `authorizationStateClosed`,
    /// going offline first, then keeping the open chat's draft.
    pub fn close(&self, draft: Option<draft::Keep>) {
        let client_id = self.client_id;
        let wishes = Arc::clone(&self.proxy);
        self.spawn(async move {
            // Others see you go offline now, not minutes later, and before
            // anything else that could keep the close waiting. Before login
            // this fails, which is fine.
            let offline = enums::OptionValue::Boolean(types::OptionValueBoolean { value: false });
            let _ = functions::set_option("online".into(), Some(offline), client_id).await;
            // A proxy change on its way is finished first, so the proxy
            // TDLib keeps for next time is the one it said it took.
            let _applying = wishes.applying.lock().await;
            if let Some(keep) = draft {
                let _ = set_draft(keep, client_id).await;
            }
            functions::close(client_id).await
        });
    }

    /// Ends the session and deletes TDLib's database, ending with
    /// `authorizationStateClosed`. Before login finishes, it's the only way out
    /// of a QR login: TDLib takes no phone number in that state, and keeps the
    /// state across restarts.
    pub fn log_out(&self) {
        self.spawn(functions::log_out(self.client_id));
    }

    /// Replaces a closed client with a new one, which starts over at
    /// `authorizationStateWaitTdlibParameters`.
    pub fn reopen(&mut self) {
        self.client_id = tdlib_rs::create_client();
        CLIENT.store(self.client_id, Ordering::Relaxed);
        self.tx.client_id = self.client_id;
        // A new client sends no updates until it gets its first request.
        self.spawn(functions::get_option("version".into(), self.client_id));
    }

    fn spawn<T: Send + 'static>(
        &self,
        request: impl Future<Output = Result<T, types::Error>> + Send + 'static,
    ) {
        let tx = self.tx.clone();
        self.task(async move {
            if let Err(e) = request.await {
                let _ = tx.send(TgEvent::Error(e.message));
            }
        });
    }

    /// Runs a request on its own task. A client that was never started
    /// (`detached`, for the demo and tests) takes none.
    fn task(&self, task: impl Future<Output = ()> + Send + 'static) {
        if self.client_id != 0 {
            tokio::spawn(task);
        }
    }
}

/// What a message Telegram refused held, to give back where it was written.
#[derive(Default)]
pub struct Unsent {
    pub text: String,
    /// The files' paths, in order.
    pub files: Vec<String>,
    /// Their photos were to go as files (Ctrl-t).
    pub as_files: bool,
    /// The message it answered, and what it quoted.
    pub reply_to: Option<Reply>,
}

/// A file to send, and how Telegram shows it.
pub enum Upload {
    /// Compressed and shown in the chat. The size is the image's, for TDLib
    /// to lay it out before the upload is done.
    Photo {
        path: String,
        width: i32,
        height: i32,
    },
    /// As it is, with its name.
    File { path: String },
}

impl Upload {
    fn path(&self) -> &str {
        match self {
            Upload::Photo { path, .. } | Upload::File { path } => path,
        }
    }

    fn content(self, caption: Option<types::FormattedText>) -> enums::InputMessageContent {
        let local = |path| enums::InputFile::Local(types::InputFileLocal { path });
        match self {
            Upload::Photo {
                path,
                width,
                height,
            } => enums::InputMessageContent::InputMessagePhoto(types::InputMessagePhoto {
                photo: local(path),
                thumbnail: None,
                added_sticker_file_ids: Vec::new(),
                width,
                height,
                caption,
                show_caption_above_media: false,
                self_destruct_type: None,
                has_spoiler: false,
            }),
            Upload::File { path } => {
                enums::InputMessageContent::InputMessageDocument(types::InputMessageDocument {
                    document: local(path),
                    thumbnail: None,
                    // Telegram may then show a song or video as one.
                    disable_content_type_detection: false,
                    caption,
                })
            }
        }
    }
}

/// A page of a message search; see [`Tg::search_messages`].
async fn search_page(
    chat_id: i64,
    topic: Option<i32>,
    ask: &Query,
    mut from: i64,
    limit: i32,
    client_id: i32,
) -> Result<Found, String> {
    let mut sender = match &ask.from {
        Some(Who::Sender(Sender::User(user_id))) => Some(user_sender(*user_id)),
        Some(Who::Sender(Sender::Chat(chat_id))) => Some(chat_sender(*chat_id)),
        // A private chat's id is the person's; groups and channels have
        // negative ones, and post as themselves.
        Some(Who::Username(name)) => match public_chat(name, client_id).await? {
            id if id > 0 => Some(user_sender(id)),
            id => Some(chat_sender(id)),
        },
        // The app makes these a sender first.
        Some(Who::Me | Who::Name(_)) | None => None,
    };
    // Telegram's server won't search by a sender and what's in the
    // messages at once ("INPUT_FILTER_INVALID"), so with both the sender
    // is matched here, after a search by the filter alone.
    let local_sender = match ask.has.is_some() {
        true => sender.take(),
        false => None,
    };
    let mut offset = 0;
    if from == 0
        && let Some(before) = ask.before
    {
        // The last message before the day, and one newer match than it in
        // case TDLib leaves it out: anything too new is dropped below.
        match functions::get_chat_message_by_date(chat_id, before, client_id).await {
            Ok(enums::Message::Message(m)) => (from, offset) = (m.id, -1),
            Err(e) if e.code == 404 => {
                return Ok(Found {
                    ids: Vec::new(),
                    messages: Vec::new(),
                    total: 0,
                    next_from: 0,
                    next_offset: String::new(),
                });
            }
            Err(e) => return Err(e.message),
        }
    }
    let mut page = Found {
        ids: Vec::new(),
        messages: Vec::new(),
        total: -1,
        next_from: 0,
        next_offset: String::new(),
    };
    // Pages of the unfiltered search until enough of them survive the
    // sender matched here; without one, the single page the caller wants.
    for _ in 0..LOCAL_SENDER_PAGES {
        let enums::FoundChatMessages::FoundChatMessages(found) = functions::search_chat_messages(
            chat_id,
            forum_topic(topic),
            ask.words.clone(),
            sender.clone(),
            from,
            offset,
            limit,
            ask.has.map(Has::tdlib),
            client_id,
        )
        .await
        .map_err(|e| e.message)?;
        page.total = found.total_count;
        page.next_from = found.next_from_message_id;
        from = found.next_from_message_id;
        offset = 0;
        let messages: Vec<types::Message> = match &local_sender {
            Some(want) => found
                .messages
                .into_iter()
                .filter(|m| sender_matches(&m.sender_id, want))
                .collect(),
            None => found.messages,
        };
        page.keep_dates(ask, messages);
        if local_sender.is_none() || page.messages.len() >= limit as usize || page.next_from == 0 {
            break;
        }
    }
    if local_sender.is_some() {
        // TDLib's count is every sender's.
        page.total = -1;
    }
    Ok(page)
}

/// True when `got` is `want`: the local half of a search by a sender and
/// what's in the messages, which Telegram's server won't do.
fn sender_matches(got: &enums::MessageSender, want: &enums::MessageSender) -> bool {
    match (got, want) {
        (enums::MessageSender::User(got), enums::MessageSender::User(want)) => {
            got.user_id == want.user_id
        }
        (enums::MessageSender::Chat(got), enums::MessageSender::Chat(want)) => {
            got.chat_id == want.chat_id
        }
        _ => false,
    }
}

/// A page of words found in a secret chat, which TDLib searches its own
/// way, from `offset` on (empty for the newest). It can't tell who sent
/// them, nor start at a day.
async fn secret_search_page(
    chat_id: i64,
    ask: &Query,
    offset: String,
    limit: i32,
    client_id: i32,
) -> Result<Found, String> {
    let enums::FoundMessages::FoundMessages(found) = functions::search_secret_messages(
        chat_id,
        ask.words.clone(),
        offset,
        limit,
        ask.has.map(Has::tdlib),
        client_id,
    )
    .await
    .map_err(|e| e.message)?;
    let mut page = Found {
        ids: Vec::new(),
        messages: Vec::new(),
        total: found.total_count,
        next_from: 0,
        next_offset: found.next_offset,
    };
    page.keep_dates(ask, found.messages);
    Ok(page)
}

impl Found {
    /// Keeps the messages of a page, newest first, sent between the days
    /// `ask` gives; one from before `after:` ends the search.
    fn keep_dates(&mut self, ask: &Query, messages: Vec<types::Message>) {
        for m in messages {
            if ask.after.is_some_and(|after| m.date < after) {
                self.next_from = 0;
                self.next_offset.clear();
                break;
            }
            if ask.takes_date(m.date) {
                self.ids.push(m.id);
                self.messages.push(m);
            }
        }
        // TDLib counts every date.
        if ask.before.is_some() || ask.after.is_some() {
            self.total = -1;
        }
    }
}

/// The forum topic a message is in: `general` for one TDLib gives none.
fn topic_of(message: &types::Message, general: i32) -> i32 {
    match &message.topic_id {
        Some(enums::MessageTopic::Forum(t)) => t.forum_topic_id,
        _ => general,
    }
}

/// Where messages go or come from, as TDLib takes it.
fn message_topic(topic: Option<Topic>) -> Option<enums::MessageTopic> {
    topic.map(|topic| match topic {
        Topic::Forum(forum_topic_id) => {
            enums::MessageTopic::Forum(types::MessageTopicForum { forum_topic_id })
        }
        Topic::Thread(message_thread_id) => {
            enums::MessageTopic::Thread(types::MessageTopicThread { message_thread_id })
        }
    })
}

/// A forum's topic, as TDLib takes it where messages come from.
fn forum_topic(topic: Option<i32>) -> Option<enums::MessageTopic> {
    message_topic(topic.map(Topic::Forum))
}

fn user_sender(user_id: i64) -> enums::MessageSender {
    enums::MessageSender::User(types::MessageSenderUser { user_id })
}

fn chat_sender(chat_id: i64) -> enums::MessageSender {
    enums::MessageSender::Chat(types::MessageSenderChat { chat_id })
}

/// The chat with a username, or why there's none.
async fn public_chat(username: &str, client_id: i32) -> Result<i64, String> {
    match functions::search_public_chat(username.to_string(), client_id).await {
        Ok(enums::Chat::Chat(chat)) => Ok(chat.id),
        Err(e) if e.code == 400 => Err(format!(
            "{} @{}",
            lang::t("Nobody on Telegram is called"),
            crate::text::clean(username)
        )),
        Err(e) => Err(e.message),
    }
}

/// Enables the proxy among TDLib's, adding it if it's new, or disables
/// the one enabled.
/// Applies the latest proxy change, if it isn't yet, and says how it went.
/// One at a time, so two quick changes can't end with the older applied
/// last.
async fn apply_proxy(wishes: &ProxyWishes, tx: &Events, client_id: i32) {
    let mut applied = wishes.applying.lock().await;
    let Some((number, proxy)) = wishes.next(*applied) else {
        return;
    };
    let result = use_proxy(proxy, client_id).await.map_err(|e| e.message);
    *applied = number;
    let _ = tx.send(TgEvent::ProxyApplied { number, result });
}

/// Makes `proxy` the one TDLib connects through, or none. TDLib reuses
/// one it has already (`ConnectionCreator::add_proxy`), so this needn't ask
/// which it has first, which it couldn't answer before it has started.
async fn choose_proxy(proxy: Option<types::Proxy>, client_id: i32) -> Result<(), types::Error> {
    match proxy {
        Some(proxy) => functions::add_proxy(proxy, true, client_id).await.map(drop),
        None => functions::disable_proxy(client_id).await,
    }
}

/// What [`use_proxy`] does first.
#[derive(Debug, PartialEq)]
enum ProxyStep {
    /// The proxy is in use already, or there's none to stop using.
    Nothing,
    Enable(i32),
    Add(types::Proxy),
    Disable,
}

/// The step to connect through `wanted`, or directly, given TDLib's
/// proxies, and the proxies to remove after it. The database is tuigram's
/// own, so tuigram added them all, and one that isn't used only keeps an
/// old password there. They go after the step, never before: removing the
/// one in use would connect directly until the new one is on.
fn proxy_steps(
    added: &[types::AddedProxy],
    wanted: Option<&types::Proxy>,
) -> (ProxyStep, Vec<i32>) {
    let current = wanted.and_then(|w| added.iter().find(|a| &a.proxy == w));
    let step = match (wanted, current) {
        (Some(_), Some(a)) if a.is_enabled => ProxyStep::Nothing,
        (Some(_), Some(a)) => ProxyStep::Enable(a.id),
        (Some(w), None) => ProxyStep::Add(w.clone()),
        (None, _) if added.iter().any(|a| a.is_enabled) => ProxyStep::Disable,
        (None, _) => ProxyStep::Nothing,
    };
    let unused = added
        .iter()
        .filter(|a| current.is_none_or(|c| c.id != a.id))
        .map(|a| a.id)
        .collect();
    (step, unused)
}

async fn use_proxy(proxy: Option<types::Proxy>, client_id: i32) -> Result<(), types::Error> {
    let enums::AddedProxies::AddedProxies(added) = functions::get_proxies(client_id).await?;
    let (step, unused) = proxy_steps(&added.proxies, proxy.as_ref());
    match step {
        ProxyStep::Nothing => {}
        ProxyStep::Enable(id) => functions::enable_proxy(id, client_id).await?,
        ProxyStep::Add(proxy) => drop(functions::add_proxy(proxy, true, client_id).await?),
        ProxyStep::Disable => functions::disable_proxy(client_id).await?,
    }
    for id in unused {
        let _ = functions::remove_proxy(id, client_id).await;
    }
    Ok(())
}

fn set_draft(keep: draft::Keep, client_id: i32) -> impl Future<Output = Result<(), types::Error>> {
    functions::set_chat_draft_message(
        keep.chat_id,
        forum_topic(keep.topic),
        keep.draft.map(|d| d.message()),
        client_id,
    )
}

/// The message a new one answers, and the part of its text it quotes.
#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    pub id: i64,
    pub quote: Option<Quote>,
}

/// Part of a message's text a reply quotes: its words exactly as Telegram
/// has them, with the formatting a quote keeps, and where they start in
/// that text, in UTF-16 code units.
#[derive(Clone, Debug, PartialEq)]
pub struct Quote {
    pub text: types::FormattedText,
    pub position: i32,
}

/// The longest quote Telegram takes, in UTF-16 units: TDLib's
/// `message_reply_quote_length_max`, which it doesn't check itself.
pub const MAX_QUOTE: usize = 1024;

impl Quote {
    /// `words` as a quote of `text`, with the formatting a quote keeps, if
    /// `text` has them at `position`.
    pub fn of(text: &types::FormattedText, words: &str, position: i32) -> Option<Self> {
        let start = usize::try_from(position).ok()?;
        let units = words.encode_utf16();
        let length = units.clone().count();
        if !(text.text.encode_utf16().skip(start).take(length)).eq(units) {
            return None;
        }
        let end = position.checked_add(i32::try_from(length).ok()?)?;
        let entities = text.entities.iter().filter_map(|e| {
            use enums::TextEntityType as T;
            let e_end = e.offset.saturating_add(e.length);
            let (from, to) = (e.offset.max(position), e_end.min(end));
            let kept = match e.r#type {
                T::Bold | T::Italic | T::Underline | T::Strikethrough | T::Spoiler => true,
                // Half an emoji is no emoji.
                T::CustomEmoji(_) => (from, to) == (e.offset, e_end),
                _ => false,
            };
            (kept && from < to).then(|| types::TextEntity {
                offset: from - position,
                length: to - from,
                r#type: e.r#type.clone(),
            })
        });
        Some(Self {
            text: types::FormattedText {
                text: words.to_string(),
                entities: entities.collect(),
            },
            position,
        })
    }

    /// This quote as the message's `text` has it now, formatted as it is
    /// there; None once its words moved or are gone.
    pub fn now(&self, text: Option<&types::FormattedText>) -> Option<Self> {
        let (text, words) = (text?, &self.text.text);
        Self::of(text, words, self.position).or_else(|| {
            // TDLib trims the spaces a quote from another device starts
            // with, but gives the position they were at.
            let start = usize::try_from(self.position).ok()?;
            let space = |&unit: &u16| char::from_u32(unit.into()).is_some_and(char::is_whitespace);
            let spaces = text.text.encode_utf16().skip(start).take_while(space);
            let words_at = start.checked_add(spaces.count())?;
            Self::of(text, words, i32::try_from(words_at).ok()?)
        })
    }
}

impl Reply {
    /// Message `id`, quoting nothing.
    pub fn to(id: i64) -> Self {
        Self { id, quote: None }
    }

    /// Both answer the same message and quote the same words of it. TDLib
    /// adds the links and mentions it finds to a quote's formatting.
    pub fn same(&self, other: &Self) -> bool {
        let words = |r: &Self| {
            let quote = r.quote.as_ref();
            quote.map(|q| (q.text.text.clone(), q.position))
        };
        self.id == other.id && words(self) == words(other)
    }

    /// What a draft from TDLib answers, if a message of its own chat.
    pub fn of(reply_to: &enums::InputMessageReplyTo) -> Option<Self> {
        let enums::InputMessageReplyTo::Message(r) = reply_to else {
            return None;
        };
        Some(Self {
            id: r.message_id,
            quote: r.quote.as_ref().map(|q| Quote {
                text: q.text.clone(),
                position: q.position,
            }),
        })
    }
}

pub fn reply_to_message(reply: &Reply) -> enums::InputMessageReplyTo {
    enums::InputMessageReplyTo::Message(types::InputMessageReplyToMessage {
        message_id: reply.id,
        quote: reply.quote.as_ref().map(|q| types::InputTextQuote {
            text: q.text.clone(),
            position: q.position,
        }),
        checklist_task_id: 0,
    })
}

/// Where a page of `limit` messages of history starts, and its offset from
/// there: a negative one adds that many messages newer than it.
fn from_and_offset(page: Page, limit: i32) -> (i64, i32) {
    match page {
        Page::Latest => (0, 0),
        Page::Older(id) => (id, 0),
        Page::Newer(id) => (id, 1 - limit),
        Page::Around(id) => (id, -limit / 2),
    }
}

/// A text message. With `no_preview`, as in a secret chat, links go without
/// a preview: it would be made on Telegram's servers, which would see the link.
fn text_content(text: types::FormattedText, no_preview: bool) -> enums::InputMessageContent {
    let link_preview_options = no_preview.then(|| types::LinkPreviewOptions {
        is_disabled: true,
        ..Default::default()
    });
    enums::InputMessageContent::InputMessageText(types::InputMessageText {
        text,
        link_preview_options,
        clear_draft: true,
    })
}

/// Text without formatting. Telegram still finds links, mentions and the
/// like in it by itself.
pub fn plain(text: String) -> types::FormattedText {
    types::FormattedText {
        text,
        entities: Vec::new(),
    }
}

/// Without `log_to_file`, TDLib prints every request it runs (`markdown`
/// and the like) in a test's output.
#[cfg(test)]
pub fn quiet() {
    let request = json!({ "@type": "setLogVerbosityLevel", "new_verbosity_level": 1 });
    execute(&request).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_tells_telegram_the_part_it_quotes() {
        let quote = Quote {
            text: plain("ga cũ".into()),
            position: 20,
        };
        let quoting = Reply {
            id: 5,
            quote: Some(quote),
        };
        let enums::InputMessageReplyTo::Message(sent) = reply_to_message(&quoting) else {
            panic!("a message of this chat");
        };
        assert_eq!(sent.message_id, 5);
        let sent = sent.quote.expect("quoted");
        assert_eq!((sent.text.text.as_str(), sent.position), ("ga cũ", 20));

        let enums::InputMessageReplyTo::Message(sent) = reply_to_message(&Reply::to(5)) else {
            panic!("a message of this chat");
        };
        assert!(sent.quote.is_none());
    }

    #[test]
    fn a_quote_is_found_past_the_spaces_tdlib_trimmed_but_no_further() {
        let text = plain("meet at the \n old station, old friend".into());
        let quote = |position| Quote {
            text: plain("old".into()),
            position,
        };
        let now = |position| quote(position).now(Some(&text)).map(|q| q.position);
        assert_eq!(now(14), Some(14));
        assert_eq!(now(11), Some(14), "where its spaces started");
        assert_eq!(now(8), None, "words in between: it moved");
        assert_eq!(now(15), None, "nor to the next one like it");
        assert_eq!((now(-1), now(900)), (None, None));
    }

    fn socks(port: i32) -> types::Proxy {
        types::Proxy {
            server: "10.0.0.1".into(),
            port,
            r#type: enums::ProxyType::Socks5(types::ProxyTypeSocks5 {
                username: "me".into(),
                password: "old password".into(),
            }),
        }
    }

    fn added(id: i32, port: i32, is_enabled: bool) -> types::AddedProxy {
        types::AddedProxy {
            id,
            last_used_date: 0,
            is_enabled,
            proxy: socks(port),
        }
    }

    #[test]
    fn a_new_proxy_goes_on_before_the_old_ones_are_removed() {
        let tdlib = [added(1, 1080, true), added(2, 1081, false)];
        let (step, unused) = proxy_steps(&tdlib, Some(&socks(1082)));
        assert_eq!(step, ProxyStep::Add(socks(1082)));
        assert_eq!(unused, [1, 2]);

        let (step, unused) = proxy_steps(&tdlib, Some(&socks(1081)));
        assert_eq!(step, ProxyStep::Enable(2));
        assert_eq!(unused, [1]);

        let (step, unused) = proxy_steps(&tdlib, Some(&socks(1080)));
        assert_eq!(step, ProxyStep::Nothing);
        assert_eq!(unused, [2]);

        let (step, unused) = proxy_steps(&tdlib, None);
        assert_eq!(step, ProxyStep::Disable);
        assert_eq!(unused, [1, 2]);
        assert_eq!(proxy_steps(&[], None), (ProxyStep::Nothing, vec![]));
    }

    #[test]
    fn quick_proxy_changes_apply_only_the_last() {
        let wishes = ProxyWishes::default();
        let first = wishes.ask(Some(socks(1080)));
        let second = wishes.ask(None);
        assert!(second > first);
        // The first task to run applies the latest; the next has nothing to do.
        assert_eq!(wishes.next(0), Some((second, None)));
        assert_eq!(wishes.next(second), None);
        let third = wishes.ask(Some(socks(1081)));
        assert_eq!(wishes.next(second), Some((third, Some(socks(1081)))));
    }

    #[test]
    fn a_sender_is_matched_by_kind_and_id() {
        let user = user_sender(42);
        assert!(sender_matches(&user_sender(42), &user));
        assert!(!sender_matches(&user_sender(43), &user));
        assert!(!sender_matches(&chat_sender(-100), &user));
        assert!(sender_matches(&chat_sender(-100), &chat_sender(-100)));
        assert!(!sender_matches(&chat_sender(-101), &chat_sender(-100)));
        assert!(!sender_matches(&user, &chat_sender(-100)));
    }

    fn entities(text: &types::FormattedText) -> Vec<(i32, i32, String)> {
        text.entities
            .iter()
            .map(|e| {
                let kind = format!("{:?}", e.r#type);
                (e.offset, e.length, kind)
            })
            .collect()
    }

    #[test]
    fn markdown_in_the_composer_is_sent_as_formatting() {
        quiet();
        let sent =
            markdown("**bold** __it__ ~~gone~~ ||secret|| `code` [site](https://x.dev)".into());
        assert_eq!(sent.text, "bold it gone secret code site");
        assert_eq!(
            entities(&sent),
            [
                (0, 4, "Bold".into()),
                (5, 2, "Italic".into()),
                (8, 4, "Strikethrough".into()),
                (13, 6, "Spoiler".into()),
                (20, 4, "Code".into()),
                (
                    25,
                    4,
                    "TextUrl(TextEntityTypeTextUrl { url: \"https://x.dev/\" })".into()
                ),
            ]
        );
    }

    #[test]
    fn a_markdown_link_to_a_user_mentions_them() {
        quiet();
        let sent = markdown("hi [Bob Smith](tg://user?id=123)".into());
        assert_eq!(sent.text, "hi Bob Smith");
        assert_eq!(
            entities(&sent),
            [(
                3,
                9,
                "MentionName(TextEntityTypeMentionName { user_id: 123 })".into()
            )]
        );
    }

    #[test]
    fn single_stars_and_underscores_stay_as_typed() {
        quiet();
        let sent = markdown("2*3*4 = 24, snake_case_name, a ** b".into());
        assert_eq!(sent.text, "2*3*4 = 24, snake_case_name, a ** b");
        assert!(sent.entities.is_empty(), "{:?}", sent.entities);
    }

    #[test]
    fn edits_start_from_the_message_as_markdown() {
        quiet();
        let entity = |offset, length, r#type| types::TextEntity {
            offset,
            length,
            r#type,
        };
        let bold = types::FormattedText {
            text: "bold and plain".into(),
            entities: vec![entity(0, 4, enums::TextEntityType::Bold)],
        };
        let edit = to_markdown(&bold).unwrap();
        assert_eq!(edit.markdown, "**bold** and plain");
        assert!(!edit.loses);
        // Saving it gives the same message back.
        assert_eq!(markdown(edit.markdown), bold);

        let underlined = types::FormattedText {
            text: "under".into(),
            entities: vec![entity(0, 5, enums::TextEntityType::Underline)],
        };
        assert!(
            to_markdown(&underlined).unwrap().loses,
            "Markdown has no underline"
        );

        let mention = types::FormattedText {
            text: "hi Bob".into(),
            entities: vec![entity(
                3,
                3,
                enums::TextEntityType::MentionName(types::TextEntityTypeMentionName {
                    user_id: 123,
                }),
            )],
        };
        let edit = to_markdown(&mention).unwrap();
        assert_eq!(edit.markdown, "hi [Bob](tg://user?id=123)");
        assert!(!edit.loses);
        assert_eq!(markdown(edit.markdown), mention);
    }

    #[test]
    fn openssl_is_told_not_to_read_a_config_file() {
        super::no_openssl_config().unwrap();
        // Again, as after a logout's new client: still fine.
        super::no_openssl_config().unwrap();
    }
}

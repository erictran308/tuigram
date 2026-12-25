//! History of the open chat, sorted by message id (which is chronological).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::time::{Duration, SystemTime};

use base64::Engine;
use tdlib_rs::enums::{
    LinkPreviewType, MessageContent, MessageOrigin, MessageReplyTo, MessageSender,
    MessageSendingState, ReplyMarkup, StickerFormat, StickerFullType, TextEntityType,
    ThumbnailFormat,
};
use tdlib_rs::types::{self, Message};
use unicode_width::UnicodeWidthStr;

use crate::attach::{Attachment, Dropped};
use crate::buttons::Keyboard;
use crate::chats::content_text_as_sent;
use crate::complete::Commands;
use crate::images::Thumbnail;
use crate::lang;
use crate::pins::Pinned;
use crate::poll::Poll;
use crate::reactions::{self, Reaction, ReactionKind};
use crate::search::MessageSearch;
use crate::secret::Destruct;
use crate::service::Service;
use crate::text;
use crate::tg::{self, Mentions, Page, Topic};
use crate::theme::Colors;
use crate::voice::Voice;

/// Download the smallest size at least this big (TDLib's "x", ~800px), sharp
/// enough for a bubble on a high-DPI screen without fetching the original.
const PHOTO_MIN_SIDE: i32 = 640;
/// A link preview's thumbnail is a few cells: TDLib's "m" (320 px) does.
const THUMBNAIL_MIN_SIDE: i32 = 200;
/// Images sent as files that show their picture in the bubble: named as an
/// image, with a thumbnail. Name and type are the sender's to pick, so a
/// file named otherwise stays a file, whatever its thumbnail shows.
const PICTURE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "bmp", "heic", "heif", "avif", "tif", "tiff",
];
/// Of those, the ones the viewer shows; the rest open in their app.
const VIEWED_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "gif", "webp", "bmp"];

/// Messages kept loaded while following new ones; see [`OpenChat::add_new`].
const MAX_FOLLOWED: usize = 1000;
/// While reading older messages, new ones are taken until this many are
/// loaded; after that they load again on moving down to them.
const MAX_LOADED: usize = 2 * MAX_FOLLOWED;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sender {
    User(i64),
    /// Channel posts and anonymous group admins are sent "as" a chat.
    Chat(i64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendState {
    Sent,
    /// Still on its way to the server, under a temporary id.
    Pending,
    /// Telegram didn't take it; Enter sends it again if it can.
    Failed {
        can_retry: bool,
    },
}

/// An image shown inline: a photo, or a video's thumbnail.
#[derive(Clone)]
pub struct Preview {
    /// TDLib file id of the image we download.
    pub file_id: i32,
    /// Size of what it depicts, for the aspect ratio.
    pub width: u32,
    pub height: u32,
    /// Tiny blurred JPEG sent inside the message, shown until the download finishes.
    pub thumbnail: Option<Thumbnail>,
    pub look: Look,
}

/// How an inline image is drawn, as in Telegram.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Look {
    Photo,
    /// Smaller, without a bubble.
    Sticker,
    /// An emoji sent on its own: its sticker, smaller still.
    Emoji,
}

impl Preview {
    /// Drawn without a bubble, and decoded as a sticker.
    pub fn is_sticker(&self) -> bool {
        self.look != Look::Photo
    }
}

/// There's an ffmpeg to take a video sticker's frame with. A message
/// converted before the startup probe answers shows the emoji instead.
fn ffmpeg_takes_frames() -> bool {
    crate::video::ffmpeg_if_known().is_some()
}

/// A video sticker whose own file is fetched without anyone asking, for
/// its still or to play: Telegram takes them up to 256 KB. One whose size
/// TDLib doesn't know isn't.
fn small_webm(sticker: &types::Sticker) -> bool {
    let size = sticker.sticker.size.max(sticker.sticker.expected_size);
    matches!(sticker.format, StickerFormat::Webm) && (1..=MAX_VIDEO_STICKER).contains(&size)
}

/// The biggest video sticker fetched: Telegram's own is 256 KB, and
/// one sent outside a set may not be held to it.
const MAX_VIDEO_STICKER: i64 = 1 << 20;

/// How far apart TDLib numbers messages Telegram has: one's id and this is
/// the next's, so what's before that takes in the one itself.
const SERVER_ID_STEP: i64 = 1 << 20;

impl Preview {
    fn from_photo(photo: &types::Photo) -> Option<Self> {
        Self::sized(photo, PHOTO_MIN_SIDE)
    }

    /// A photo's smallest size at least `min_side` pixels on its long side,
    /// else its largest.
    fn sized(photo: &types::Photo, min_side: i32) -> Option<Self> {
        let size = photo
            .sizes
            .iter()
            .filter(|s| s.width.max(s.height) >= min_side)
            .min_by_key(|s| s.width)
            .or_else(|| largest(photo))?;
        Some(Self {
            file_id: size.photo.id,
            width: size.width.max(1) as u32,
            height: size.height.max(1) as u32,
            thumbnail: decode_minithumbnail(photo.minithumbnail.as_ref()),
            look: Look::Photo,
        })
    }

    /// A photo's largest size, for the viewer. Without the blurry
    /// thumbnail: the bubble's photo stands in until it's ready.
    fn largest(photo: &types::Photo) -> Option<Self> {
        let size = largest(photo)?;
        Some(Self {
            file_id: size.photo.id,
            width: size.width.max(1) as u32,
            height: size.height.max(1) as u32,
            thumbnail: None,
            look: Look::Photo,
        })
    }

    /// Static stickers are WebP images themselves. Animated ones (TGS, WebM)
    /// show their still thumbnail; a video sticker without a decodable one
    /// shows a frame ffmpeg takes from the video ([`crate::images`]), where
    /// `frames` says there's an ffmpeg to: else its emoji.
    fn from_sticker(sticker: &types::Sticker, frames: impl FnOnce() -> bool) -> Option<Self> {
        let thumbnail = sticker.thumbnail.as_ref().filter(|t| decodable(&t.format));
        let file_id = match (&sticker.format, thumbnail) {
            (StickerFormat::Webp, _) => sticker.sticker.id,
            (_, Some(thumbnail)) => thumbnail.file.id,
            (StickerFormat::Webm, None) if small_webm(sticker) && frames() => sticker.sticker.id,
            _ => return None,
        };
        Some(Self {
            file_id,
            width: sticker.width.max(1) as u32,
            height: sticker.height.max(1) as u32,
            thumbnail: None,
            look: Look::Sticker,
        })
    }

    /// A sticker small, as the sticker panel shows it: its thumbnail, a
    /// fraction of the download, else the sticker itself if it's a still
    /// image or a video ffmpeg can take a frame of.
    pub fn sticker_thumbnail(sticker: &types::Sticker) -> Option<Self> {
        Self::small_sticker(sticker, ffmpeg_takes_frames)
    }

    fn small_sticker(sticker: &types::Sticker, frames: impl FnOnce() -> bool) -> Option<Self> {
        let thumbnail = sticker.thumbnail.as_ref().filter(|t| decodable(&t.format));
        let file_id = match (thumbnail, &sticker.format) {
            (Some(thumbnail), _) => thumbnail.file.id,
            (None, StickerFormat::Webp) => sticker.sticker.id,
            (None, StickerFormat::Webm) if small_webm(sticker) && frames() => sticker.sticker.id,
            (None, _) => return None,
        };
        Some(Self {
            file_id,
            width: sticker.width.max(1) as u32,
            height: sticker.height.max(1) as u32,
            thumbnail: None,
            look: Look::Sticker,
        })
    }
    /// A video's still thumbnail, if it's in a format we can decode
    /// (some are tiny MPEG-4 clips).
    fn from_video(video: &types::Video) -> Option<Self> {
        let thumbnail = video.thumbnail.as_ref().filter(|t| decodable(&t.format))?;
        let (width, height) = if video.width > 0 && video.height > 0 {
            (video.width, video.height)
        } else {
            (thumbnail.width, thumbnail.height)
        };
        Some(Self {
            file_id: thumbnail.file.id,
            width: width.max(1) as u32,
            height: height.max(1) as u32,
            thumbnail: decode_minithumbnail(video.minithumbnail.as_ref()),
            look: Look::Photo,
        })
    }

    /// A video note's still thumbnail: the note is square, `length` pixels
    /// across, and so is its preview.
    fn from_video_note(note: &types::VideoNote) -> Option<Self> {
        let thumbnail = note.thumbnail.as_ref().filter(|t| decodable(&t.format))?;
        let side = note.length.max(1) as u32;
        Some(Self {
            file_id: thumbnail.file.id,
            width: side,
            height: side,
            thumbnail: decode_minithumbnail(note.minithumbnail.as_ref()),
            look: Look::Photo,
        })
    }

    /// An image sent as a file, small: the thumbnail its sender's app made
    /// (up to 320 px), not the file, which can be tens of MB.
    fn from_document(document: &types::Document) -> Option<Self> {
        let thumbnail = document
            .thumbnail
            .as_ref()
            .filter(|t| decodable(&t.format))?;
        Some(Self {
            file_id: thumbnail.file.id,
            width: thumbnail.width.max(1) as u32,
            height: thumbnail.height.max(1) as u32,
            thumbnail: decode_minithumbnail(document.minithumbnail.as_ref()),
            look: Look::Photo,
        })
    }

    /// An image sent as a file, for the viewer: the file itself, in the
    /// shape of `small`, its thumbnail, until the viewer has decoded it,
    /// since Telegram doesn't say how big it is.
    fn of_file(document: &types::Document, small: &Preview) -> Self {
        Self {
            file_id: document.document.id,
            thumbnail: None,
            ..small.clone()
        }
    }
}

/// Still-image formats the `image` crate decodes (not MPEG-4, TGS or WebM clips).
fn decodable(format: &ThumbnailFormat) -> bool {
    matches!(
        format,
        ThumbnailFormat::Jpeg | ThumbnailFormat::Png | ThumbnailFormat::Webp | ThumbnailFormat::Gif
    )
}

/// A file its sender's app says is an image, named as one: its bubble shows
/// its picture (see [`PICTURE_EXTENSIONS`]).
fn is_picture(document: &types::Document) -> bool {
    let mime = document.mime_type.to_ascii_lowercase();
    mime.starts_with("image/") && has_extension(&document.file_name, PICTURE_EXTENSIONS)
}

fn has_extension(name: &str, extensions: &[&str]) -> bool {
    std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| extensions.contains(&e.to_ascii_lowercase().as_str()))
}

fn largest(photo: &types::Photo) -> Option<&types::PhotoSize> {
    photo.sizes.iter().max_by_key(|s| s.width)
}

/// TDLib's JSON sends bytes as base64.
pub fn decode_minithumbnail(mini: Option<&types::Minithumbnail>) -> Option<Thumbnail> {
    let data = &mini?.data;
    base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()
        .map(Thumbnail::from)
}

#[derive(Clone)]
pub struct Msg {
    pub sender: Sender,
    pub outgoing: bool,
    /// Unix timestamp.
    pub date: i32,
    /// Message text; with a preview, just the caption (plus a video's length).
    pub text: String,
    /// How much of `text` is tuigram's own words before the sender's:
    /// `[GIF] `, `▶ 0:12`, or `[File: ` before a name.
    pub label: usize,
    /// The text or caption as sent, without labels like "[File]". What `y` copies.
    pub source_text: String,
    /// That text or caption as Telegram has it, before [`text::clean`]: what
    /// a reply's quote is part of. None for a poll, a die or a checklist, whose
    /// title isn't the message's own text.
    pub quotable: Option<types::FormattedText>,
    pub preview: Option<Preview>,
    /// The file Enter opens: the full photo, the video, the document…
    pub file: Option<MediaFile>,
    /// A photo at its largest, the same file as `file`: Enter shows it in
    /// the viewer.
    pub photo: Option<Preview>,
    /// An image sent as a file: its picture shows like a photo's, named.
    pub image_file: Option<ImageFile>,
    /// Web links in the text or caption, in order, without duplicates.
    pub links: Vec<Link>,
    /// Byte ranges of `text` that are links, to underline.
    pub link_ranges: Vec<Range<usize>>,
    /// Formatting the sender picked (bold, code, spoilers…), by byte range
    /// of `text`, in order and not overlapping.
    pub styles: Vec<Styled>,
    /// Enter showed its spoilers.
    pub revealed: bool,
    /// Who it was forwarded from, if it was.
    pub forwarded: Option<Origin>,
    /// A poll, which Enter votes in.
    pub poll: Option<Poll>,
    /// Telegram's preview of a link in the text.
    pub card: Option<Card>,
    pub state: SendState,
    /// Set when this message is a reply.
    pub reply_to: Option<ReplyTo>,
    /// What `e` can change.
    pub editable: Editable,
    /// The text has formatting (bold, links behind words…) that an edit,
    /// which sends plain text, would lose.
    pub formatted: bool,
    /// Changed after it was sent.
    pub edited: bool,
    /// Messages sent together as an album share this id; 0 for the rest.
    pub album: i64,
    /// Reactions people added, most added first.
    pub reactions: Vec<Reaction>,
    /// Telegram shows who added them (`gr`).
    pub can_list_reactions: bool,
    /// How many comments a channel post has, `c` lists them; `None` where
    /// it takes none.
    pub comments: Option<i32>,
    /// It's a channel's post, which takes comments once its channel has a
    /// discussion group, whether or not TDLib said so with it.
    pub channel_post: bool,
    /// A bot's buttons, which Enter lists to press.
    pub keyboard: Option<Keyboard>,
    /// The bot whose inline results it was sent through, else 0: the buttons
    /// are that bot's.
    pub via_bot: i64,
    /// A game's short name, which its Play button asks the bot for.
    pub game: Option<String>,
    /// Pinned in the chat.
    pub pinned: bool,
    /// Its self-destruct timer, in a secret chat with one or a view-once
    /// photo.
    pub destruct: Option<Destruct>,
    /// A photo or video shown only while it's open, until Enter opens it.
    pub hidden: Option<Hidden>,
    /// Telegram lets it be saved: not in a chat that protects its content,
    /// nor media with a self-destruct timer. `y` copies only what can be.
    pub saveable: bool,
    /// A voice message, which Enter plays.
    pub voice: Option<Voice>,
    /// A video message the terminal plays itself; see [`crate::video`].
    pub video: Option<crate::video::Note>,
    /// A video (WebM) sticker's own file: it plays on loop while the
    /// cursor is on the message.
    pub video_sticker: Option<i32>,
    /// What happened in the chat, when it's a service message: drawn in the
    /// middle, like a date, not in a bubble.
    pub service: Option<Service>,
    /// It mentions you, or answers one of yours, and you haven't seen it:
    /// `gm` goes to it, and seeing it reads it.
    pub mention: bool,
    /// Yours, with reactions you haven't seen: `ge` goes to it, and seeing
    /// it reads them.
    pub unread_reactions: bool,
    /// A voice or video message nobody has played here: seeing it isn't
    /// playing it, so its mention isn't read until it's played.
    pub unplayed: bool,
    /// A voice or video message, whatever its format: those who've seen it
    /// are those who played it.
    pub voice_or_video_note: bool,
}

/// A photo or video its sender wants seen only while it's open (view once,
/// or a short self-destruct timer), which Telegram blurs until it's tapped:
/// the bubble names it until Enter opens it, and it's covered again once
/// the cursor leaves it.
#[derive(Clone)]
pub struct Hidden {
    /// The message as it shows the other way: open while it's covered, and
    /// covered while it's open.
    other: Box<Body>,
    /// Enter opened it.
    pub open: bool,
    /// It expired while open: covering it shows that it's gone.
    gone: bool,
}

/// What `e` can change in a message, which decides how TDLib is asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Editable {
    /// No words to edit: a sticker, a video message, a poll…
    No,
    /// A text message.
    Text,
    /// The caption of a photo, video or file, which may be left empty.
    /// `above` keeps it over the media, where the sender put it.
    Caption { above: bool },
}

/// A message being edited in the composer, set with `e`.
pub struct Editing {
    pub id: i64,
    /// What it said, for the bar over the composer.
    pub snippet: String,
    /// What the composer started with: the message as Markdown. Enter
    /// sends nothing if it's still that.
    pub original: String,
    pub editable: Editable,
    /// What the composer held before, put back once the edit is saved or
    /// cancelled.
    pub draft: String,
    pub reply: Option<Replied>,
    /// Files waiting to be sent, put back too: an edit can't add any.
    pub attachments: Vec<Attachment>,
}

impl Msg {
    /// The message on one line: its text, or else what it holds ("Photo").
    /// Spoilers stay hidden.
    pub fn snippet(&self) -> String {
        let text = one_line(&hide_spoilers(&self.text, &self.styles));
        match &self.file {
            _ if !text.is_empty() => text,
            Some(file) => file.label.clone(),
            None => lang::t("Message").into(),
        }
    }

    /// Something on it is unread that Telegram reads once it's seen: it
    /// mentions you or answers yours (a voice or video message only once
    /// played), or it's yours with reactions you haven't seen.
    pub fn read_by_seeing(&self) -> bool {
        self.state == SendState::Sent
            && ((self.mention && !self.unplayed && !self.outgoing) || self.unread_reactions)
    }

    /// Part `range` (in bytes) of the text `v` shows, `source_text`, as a
    /// reply's quote of the text Telegram has, without the spaces at its
    /// ends: none for spaces alone. Or why it can't be quoted: Telegram's
    /// text there isn't what's shown, as [`text::clean`] took characters out
    /// of it, or it's too long, or there's no such text.
    pub fn quote(&self, range: Range<usize>) -> Result<Option<tg::Quote>, String> {
        let shown = self.source_text.get(range.clone()).unwrap_or_default();
        let words = shown.trim();
        if words.is_empty() {
            return Ok(None);
        }
        let Some(quotable) = &self.quotable else {
            return Err(
                lang::t("Telegram takes no quotes of that: replying without a quote").into(),
            );
        };
        if words.encode_utf16().count() > tg::MAX_QUOTE {
            return Err(lang::f(
                "A quote takes at most {max} characters: replying without a quote",
                &[("max", &tg::MAX_QUOTE)],
            ));
        }
        let from = range.start + shown.len() - shown.trim_start().len();
        let mut shown_at = 0;
        let mut start = None;
        for (at, c) in quotable.text.char_indices() {
            if text::is_hidden(c) {
                continue;
            }
            if shown_at == from {
                start = Some(at);
                break;
            }
            shown_at += c.len_utf8();
        }
        // Hidden characters inside it aren't in `words`, so it isn't found.
        let quote = start.and_then(|start| {
            let position = quotable.text[..start].encode_utf16().count();
            tg::Quote::of(quotable, words, i32::try_from(position).ok()?)
        });
        quote.map(Some).ok_or_else(|| {
            lang::t("Telegram has that part otherwise than shown: replying without a quote").into()
        })
    }

    /// It's drawn in an album's one bubble: a photo or video. Images sent
    /// as files are drawn one by one, each named, like other files.
    pub fn joins_album(&self) -> bool {
        self.image_file.is_none() && self.preview.as_ref().is_some_and(|p| !p.is_sticker())
    }

    /// The picture it's drawn with. A lone emoji's sticker takes the place
    /// of its text unless the terminal only draws half blocks, too coarse
    /// for a few cells ([`crate::images::Images::draws_photos`]).
    pub fn shown_preview(&self, draws_photos: bool) -> Option<&Preview> {
        (self.preview.as_ref()).filter(|p| p.look != Look::Emoji || draws_photos)
    }

    /// Its bubble can glow. Service messages and stickers have none, and one
    /// that is the background can't: nothing should wake the run loop then.
    pub fn glows(&self, colors: &Colors, draws_photos: bool) -> bool {
        let sticker = (self.shown_preview(draws_photos)).is_some_and(Preview::is_sticker);
        let bubble = match self.outgoing {
            true => colors.own_bubble,
            false => colors.other_bubble,
        };
        self.service.is_none() && !sticker && bubble != colors.bg
    }

    /// It has spoilers that Enter hasn't shown yet.
    pub fn hides_spoilers(&self) -> bool {
        !self.revealed && self.styles.iter().any(|s| s.format.spoiler)
    }

    /// Shows a photo or video that's shown only while open. Returns whether
    /// there was one, covered.
    pub fn uncover(&mut self) -> bool {
        let Some(mut hidden) = self.hidden.take() else {
            return false;
        };
        let covered = !hidden.open;
        if covered {
            self.swap_body(&mut hidden.other);
            hidden.open = true;
        }
        self.hidden = Some(hidden);
        covered
    }

    /// Covers what [`Msg::uncover`] showed; once it expired, for good.
    pub fn cover(&mut self) {
        let Some(mut hidden) = self.hidden.take() else {
            return;
        };
        if hidden.open {
            self.swap_body(&mut hidden.other);
            hidden.open = false;
        }
        if !hidden.gone {
            self.hidden = Some(hidden);
        }
    }

    /// Takes what a new body shows, keeping whatever else is known.
    fn set_body(&mut self, mut body: Body) {
        self.hidden = body.hidden.take();
        self.swap_body(&mut body);
    }

    fn swap_body(&mut self, body: &mut Body) {
        std::mem::swap(&mut self.text, &mut body.text);
        std::mem::swap(&mut self.label, &mut body.label);
        std::mem::swap(&mut self.source_text, &mut body.source_text);
        std::mem::swap(&mut self.preview, &mut body.preview);
        std::mem::swap(&mut self.file, &mut body.file);
        std::mem::swap(&mut self.photo, &mut body.photo);
        std::mem::swap(&mut self.image_file, &mut body.image_file);
        std::mem::swap(&mut self.links, &mut body.links);
        std::mem::swap(&mut self.link_ranges, &mut body.link_ranges);
        std::mem::swap(&mut self.styles, &mut body.styles);
        std::mem::swap(&mut self.poll, &mut body.poll);
        std::mem::swap(&mut self.game, &mut body.game);
        std::mem::swap(&mut self.card, &mut body.card);
        std::mem::swap(&mut self.editable, &mut body.editable);
        std::mem::swap(&mut self.formatted, &mut body.formatted);
        std::mem::swap(&mut self.voice, &mut body.voice);
        std::mem::swap(&mut self.quotable, &mut body.quotable);
    }
}

/// How part of a message's text looks, from the formatting its sender
/// picked, and the people it mentions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Format {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    /// Inline code or a code block.
    pub code: bool,
    /// Hidden until Enter shows it.
    pub spoiler: bool,
    /// A block quote.
    pub quote: bool,
    /// A mention Telegram made of it: an @username, or a name that leads to
    /// the person, so it isn't taken for words that only look like one.
    pub mention: bool,
}

/// A stretch of text with one [`Format`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Styled {
    pub range: Range<usize>,
    pub format: Format,
}

/// The kinds of formatting a [`Format`] has, for counting how many entities
/// of each cover a spot.
#[derive(Clone, Copy)]
enum Mark {
    Bold,
    Italic,
    Underline,
    Strike,
    Code,
    Spoiler,
    Quote,
    Mention,
}

const MARKS: usize = 8;

impl Mark {
    fn of(kind: &TextEntityType) -> Option<Self> {
        use TextEntityType as T;
        Some(match kind {
            T::Bold => Mark::Bold,
            T::Italic => Mark::Italic,
            T::Underline => Mark::Underline,
            T::Strikethrough => Mark::Strike,
            T::Code | T::Pre | T::PreCode(_) => Mark::Code,
            T::Spoiler => Mark::Spoiler,
            T::BlockQuote | T::ExpandableBlockQuote => Mark::Quote,
            T::Mention | T::MentionName(_) => Mark::Mention,
            _ => return None,
        })
    }
}

impl Format {
    /// The formatting where `open[mark]` entities of each kind are open.
    fn of(open: &[u32; MARKS]) -> Self {
        let on = |mark: Mark| open[mark as usize] > 0;
        Format {
            bold: on(Mark::Bold),
            italic: on(Mark::Italic),
            underline: on(Mark::Underline),
            strike: on(Mark::Strike),
            code: on(Mark::Code),
            spoiler: on(Mark::Spoiler),
            quote: on(Mark::Quote),
            mention: on(Mark::Mention),
        }
    }
}

/// The formatting in a text, as byte ranges. Entities can nest (bold inside
/// italic) and overlap, so they're cut into stretches that each look one way.
fn styles(text: &types::FormattedText) -> Vec<Styled> {
    // Where each entity starts (+1) and ends (-1).
    let mut edges = Vec::new();
    for entity in &text.entities {
        let Some(mark) = Mark::of(&entity.r#type) else {
            continue;
        };
        // Entity offsets count UTF-16 code units, not bytes or chars.
        let start = byte_offset(&text.text, entity.offset);
        let end = byte_offset(&text.text, entity.offset.saturating_add(entity.length));
        if start < end {
            edges.push((start, true, mark));
            edges.push((end, false, mark));
        }
    }
    edges.sort_by_key(|&(at, _, _)| at);
    let mut open = [0u32; MARKS];
    let mut out: Vec<Styled> = Vec::new();
    let mut from = 0;
    for (at, starts, mark) in edges {
        if at > from {
            let format = Format::of(&open);
            if format != Format::default() {
                match out.last_mut() {
                    Some(last) if last.range.end == from && last.format == format => {
                        last.range.end = at;
                    }
                    _ => out.push(Styled {
                        range: from..at,
                        format,
                    }),
                }
            }
            from = at;
        }
        let count = &mut open[mark as usize];
        *count = if starts {
            count.saturating_add(1)
        } else {
            count.saturating_sub(1)
        };
    }
    out
}

/// What a spoiler shows until it's revealed: one of these per column, so the
/// text keeps its width.
pub const SPOILER: &str = "⠿";

/// `text` with its spoilers blotted out, for places that never reveal them:
/// snippets, chat previews, notifications.
fn hide_spoilers(text: &str, styles: &[Styled]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for styled in styles.iter().filter(|s| s.format.spoiler) {
        let Some(hidden) = text.get(styled.range.clone()) else {
            continue;
        };
        out.push_str(&text[done..styled.range.start]);
        out.push_str(&SPOILER.repeat(hidden.width()));
        done = styled.range.end;
    }
    out.push_str(&text[done..]);
    out
}

/// A text or caption as plain text, spoilers blotted out.
pub fn without_spoilers(text: &types::FormattedText) -> String {
    hide_spoilers(&text.text, &styles(text))
}

/// What a link in a message leads to, as Telegram previews it under the
/// text: the page's title and the start of its description, beside a small
/// picture if it has one.
#[derive(Clone)]
pub struct Card {
    /// Where the link really goes, read from its address: the name a page
    /// gives itself could be anyone's. Always the host of one of the
    /// message's own links, which Enter opens.
    pub host: String,
    pub title: String,
    pub description: String,
    /// The page's picture, a video's cover, or the photo linked to.
    pub image: Option<Preview>,
}

impl Card {
    fn new(preview: &types::LinkPreview) -> Option<Self> {
        let host = link_host(&preview.url)?;
        let title = match one_line(&preview.title) {
            title if title.is_empty() => one_line(&preview.site_name),
            title => title,
        };
        let description = one_line(&without_spoilers(&preview.description));
        if title.is_empty() && description.is_empty() {
            return None;
        }
        let small = |photo: &types::Photo| Preview::sized(photo, THUMBNAIL_MIN_SIDE);
        let image = match &preview.r#type {
            LinkPreviewType::Article(a) => a.photo.as_ref().and_then(small),
            LinkPreviewType::Photo(p) => small(&p.photo),
            LinkPreviewType::Video(v) => v
                .cover
                .as_ref()
                .and_then(small)
                .or_else(|| Preview::from_video(&v.video)),
            _ => None,
        };
        Some(Card {
            host: text::clean(&host),
            title,
            description,
            image,
        })
    }
}

/// Who a forwarded message first came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    User(i64),
    /// Someone whose privacy settings hide their account: only the name.
    Hidden(String),
    /// A channel, or a group's anonymous admin, with the author's name if
    /// the post was signed.
    Chat {
        chat_id: i64,
        signature: String,
    },
}

impl From<&MessageOrigin> for Origin {
    fn from(origin: &MessageOrigin) -> Self {
        match origin {
            MessageOrigin::User(o) => Origin::User(o.sender_user_id),
            MessageOrigin::HiddenUser(o) => Origin::Hidden(text::clean(&o.sender_name)),
            MessageOrigin::Chat(o) => Origin::Chat {
                chat_id: o.sender_chat_id,
                signature: text::clean(&o.author_signature),
            },
            MessageOrigin::Channel(o) => Origin::Chat {
                chat_id: o.chat_id,
                signature: text::clean(&o.author_signature),
            },
        }
    }
}

/// The text on one line, at most [`SNIPPET_CHARS`] long: a quote or a popup
/// shows only its start, and a sender's 4096 characters would be measured
/// again on every frame.
pub fn one_line(text: &str) -> String {
    text::first_chars(&text::flat(text), SNIPPET_CHARS).to_string()
}

/// How much of a message a one-line snippet keeps.
const SNIPPET_CHARS: usize = 300;

/// A web link in a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub url: String,
    /// The words the link hides behind, when they aren't the URL itself.
    /// Opening it outside tuigram asks first and shows where it really goes,
    /// since `https://bank.com` can lead anywhere.
    pub disguise: Option<String>,
}

impl From<&str> for Link {
    fn from(url: &str) -> Self {
        Link {
            url: url.into(),
            disguise: None,
        }
    }
}

/// What a reply answers.
#[derive(Clone)]
pub struct ReplyTo {
    /// The answered message, if it's in this chat. Replies to another chat's
    /// messages only get them from TDLib, since ids are per chat.
    pub message_id: Option<i64>,
    /// The part of the answered message the reply quotes, on one line, if
    /// the sender picked one.
    pub quote: Option<String>,
}

/// A message being replied to: who sent it and a line of what it said. For
/// the composer, it's copied when `r` is pressed, so the reply bar still
/// shows it after another part of the history loads.
#[derive(Clone)]
pub struct Replied {
    pub id: i64,
    pub sender: Sender,
    pub outgoing: bool,
    pub snippet: String,
    /// The part of it a reply quotes, picked with `v`.
    pub quote: Option<tg::Quote>,
    /// It quoted a part that was dropped, which the bar over the composer
    /// says until it's sent, cancelled or picked again, or the chat left.
    pub unquoted: bool,
}

impl Replied {
    pub fn new(id: i64, msg: &Msg) -> Self {
        Self {
            id,
            sender: msg.sender,
            outgoing: msg.outgoing,
            snippet: msg.snippet(),
            quote: None,
            unquoted: false,
        }
    }

    /// Message `id`, `msg`, answered quoting `quote`, if its text still has
    /// that.
    pub fn quoting(id: i64, msg: &Msg, quote: Option<tg::Quote>) -> Self {
        let mut reply = Self {
            quote,
            ..Self::new(id, msg)
        };
        reply.requote(msg.quotable.as_ref());
        reply
    }

    /// The message's text is now `text`: the quote is as it has it, or
    /// dropped. Returns whether it was dropped.
    fn requote(&mut self, text: Option<&types::FormattedText>) -> bool {
        let Some(was) = self.quote.take() else {
            return false;
        };
        self.quote = was.now(text);
        self.unquoted = self.quote.is_none();
        self.unquoted
    }

    /// What TDLib is told a message answers.
    pub fn reply(&self) -> tg::Reply {
        tg::Reply {
            id: self.id,
            quote: self.quote.clone(),
        }
    }

    /// A line of what's answered, for the bar over the composer: the part
    /// quoted, as a reply's bubble shows it, else the message.
    pub fn line(&self) -> String {
        match &self.quote {
            Some(quote) => one_line(&without_spoilers(&quote.text)),
            None => self.snippet.clone(),
        }
    }
}

/// A message's downloadable file, with what to call it in the open menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaFile {
    pub id: i32,
    pub label: String,
    /// A photo: copied as an image, not as a file.
    pub photo: bool,
    /// It's on this computer already, so it opens and shows at once.
    pub downloaded: bool,
}

/// An image sent as a file, uncompressed. Its bubble shows its picture like
/// a photo's, with the file's name and size under it, so it isn't taken
/// for a photo and its name, the sender's to pick, is always in sight.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageFile {
    /// Cleaned.
    pub name: String,
    /// In bytes; 0 if Telegram doesn't say.
    pub size: u64,
}

#[derive(Clone)]
struct Body {
    text: String,
    label: usize,
    source_text: String,
    quotable: Option<types::FormattedText>,
    preview: Option<Preview>,
    file: Option<MediaFile>,
    photo: Option<Preview>,
    image_file: Option<ImageFile>,
    links: Vec<Link>,
    link_ranges: Vec<Range<usize>>,
    styles: Vec<Styled>,
    poll: Option<Poll>,
    game: Option<String>,
    card: Option<Card>,
    editable: Editable,
    formatted: bool,
    /// The media shown only while it's open, when it's that.
    hidden: Option<Hidden>,
    voice: Option<Voice>,
    /// A video message the terminal plays itself; see [`crate::video`].
    video: Option<crate::video::Note>,
    /// A video (WebM) sticker's own file: see [`Msg::video_sticker`].
    video_sticker: Option<i32>,
    voice_or_video_note: bool,
}

/// The message as the bubble shows it, `outgoing` if you sent it. A photo or
/// video shown only while open is covered, with how it shows when open kept
/// aside.
fn body(content: &MessageContent, outgoing: bool) -> Body {
    let mut body = body_as(content, outgoing, true);
    if shown_while_open(content) {
        body.hidden = Some(Hidden {
            other: Box::new(body_as(content, outgoing, false)),
            open: false,
            gone: false,
        });
    }
    body
}

/// A photo its sender wants seen only while it's open, which tuigram can
/// show that way: in the bubble. Videos would need another app, which
/// keeps them.
fn shown_while_open(content: &MessageContent) -> bool {
    matches!(content, MessageContent::MessagePhoto(m) if m.is_secret)
}

/// Where media seen only while open, which tuigram can't show that way,
/// can be.
pub const ON_PHONE: &str = lang::key("watch it in Telegram on your phone");

/// [`ON_PHONE`] in the language set.
pub fn on_phone() -> &'static str {
    lang::t(ON_PHONE)
}

/// Media that expired: a view-once photo once it was opened.
fn expired(content: &MessageContent) -> bool {
    use MessageContent as C;
    matches!(
        content,
        C::MessageExpiredPhoto
            | C::MessageExpiredVideo
            | C::MessageExpiredVideoNote
            | C::MessageExpiredVoiceNote
    )
}

/// The text a reply can quote part of: a message's text or caption, but not
/// a checklist's title, which isn't the message's own text.
fn quotable(content: &MessageContent) -> Option<types::FormattedText> {
    match content {
        MessageContent::MessageChecklist(_) => None,
        // To Telegram a text like any other: one emoji, maybe a custom one,
        // which its sticker says once that's loaded.
        MessageContent::MessageAnimatedEmoji(m) => {
            let custom = match &m.animated_emoji.sticker.as_ref()?.full_type {
                StickerFullType::CustomEmoji(c) => Some(types::TextEntity {
                    offset: 0,
                    length: i32::try_from(m.emoji.encode_utf16().count()).ok()?,
                    r#type: TextEntityType::CustomEmoji(types::TextEntityTypeCustomEmoji {
                        custom_emoji_id: c.custom_emoji_id,
                    }),
                }),
                _ => None,
            };
            Some(types::FormattedText {
                text: m.emoji.clone(),
                entities: custom.into_iter().collect(),
            })
        }
        _ => crate::chats::caption(content).cloned(),
    }
}

/// The message as the bubble shows it; media shown only while it's open is
/// named instead, if `cover`.
fn body_as(content: &MessageContent, outgoing: bool, cover: bool) -> Body {
    use MessageContent as C;
    let mut body = Body {
        text: content_text_as_sent(content, outgoing),
        label: 0,
        source_text: String::new(),
        quotable: quotable(content),
        preview: None,
        file: None,
        photo: None,
        links: Vec::new(),
        link_ranges: Vec::new(),
        styles: Vec::new(),
        poll: None,
        game: None,
        card: None,
        editable: Editable::No,
        formatted: false,
        hidden: None,
        voice: None,
        video: None,
        video_sticker: None,
        image_file: None,
        voice_or_video_note: matches!(content, C::MessageVoiceNote(_) | C::MessageVideoNote(_)),
    };
    let file = |id: i32, label: String, downloaded: bool| {
        Some(MediaFile {
            id,
            label,
            photo: false,
            downloaded,
        })
    };
    // The text or caption whose links count, which ends the text shown.
    let source = crate::chats::caption(content);
    // What it is and what to do; the caption, if any, under it.
    let labeled = |label: String, caption: &types::FormattedText| {
        if caption.text.is_empty() {
            label
        } else {
            format!("{label}\n{}", caption.text)
        }
    };
    match content {
        C::MessagePhoto(m) if cover && m.is_secret => {
            let label = lang::t("[Photo · Enter to view]");
            body.text = labeled(label.into(), &m.caption);
        }
        // Only another app could play these, and it would keep them.
        C::MessageVideo(m) if m.is_secret => {
            let video = lang::t("Video");
            body.text = labeled(format!("[{video} · {}]", on_phone()), &m.caption);
        }
        C::MessageAnimation(m) if m.is_secret => {
            body.text = labeled(format!("[GIF · {}]", on_phone()), &m.caption);
        }
        C::MessageVideoNote(m) if m.is_secret => {
            let note = lang::t("Video message");
            body.text = format!("[{note} · {}]", on_phone());
        }
        C::MessageGame(m) => body.game = Some(m.game.short_name.clone()),
        C::MessageText(m) => {
            body.editable = Editable::Text;
            body.card = m.link_preview.as_ref().and_then(Card::new);
            // An emoji Telegram has no animation of comes as text: its apps
            // draw it big all the same. Not one with formatting or a preview.
            if m.text.entities.is_empty() && m.link_preview.is_none() {
                body.preview = crate::big_emoji::preview(&m.text.text);
            }
        }
        C::MessagePhoto(m) => {
            body.editable = Editable::Caption {
                above: m.show_caption_above_media,
            };
            body.preview = Preview::from_photo(&m.photo);
            if body.preview.is_some() {
                body.text = m.caption.text.clone();
            }
            // One shown only while open is shown in its bubble, not in the
            // viewer, nor handed to another app that keeps it.
            body.photo = Preview::largest(&m.photo).filter(|_| !m.is_secret);
            body.file = body.photo.as_ref().map(|p| MediaFile {
                id: p.file_id,
                label: lang::t("Photo").into(),
                photo: true,
                downloaded: largest(&m.photo)
                    .is_some_and(|s| s.photo.local.is_downloading_completed),
            });
        }
        C::MessageVideo(m) => {
            body.editable = Editable::Caption {
                above: m.show_caption_above_media,
            };
            body.preview = Preview::from_video(&m.video);
            if body.preview.is_some() {
                body.text = format!("▶ {}", duration(m.video.duration));
                if !m.caption.text.is_empty() {
                    body.text = format!("{}\n{}", body.text, m.caption.text);
                }
            }
            let video = lang::t("Video");
            let label = format!("{video} {}", duration(m.video.duration));
            body.file = file(
                m.video.video.id,
                label,
                m.video.video.local.is_downloading_completed,
            );
        }
        C::MessageAnimation(m) => {
            body.editable = Editable::Caption {
                above: m.show_caption_above_media,
            };
            body.file = file(
                m.animation.animation.id,
                "GIF".into(),
                m.animation.animation.local.is_downloading_completed,
            );
        }
        C::MessageDocument(m) => {
            body.editable = Editable::Caption { above: false };
            let d = &m.document;
            let name = text::clean(&d.file_name);
            body.file = file(
                d.document.id,
                format!("{}: {name}", lang::t("File")),
                d.document.local.is_downloading_completed,
            );
            if let Some(preview) = Preview::from_document(d).filter(|_| is_picture(d)) {
                body.text = m.caption.text.clone();
                body.photo = has_extension(&d.file_name, VIEWED_EXTENSIONS)
                    .then(|| Preview::of_file(d, &preview));
                body.preview = Some(preview);
                let size = match d.document.size {
                    0 => d.document.expected_size,
                    size => size,
                };
                body.image_file = Some(ImageFile {
                    name,
                    size: size.max(0) as u64,
                });
            }
        }
        C::MessageAudio(m) => {
            let a = &m.audio;
            let label = match crate::chats::song_name(a) {
                name if name.is_empty() => lang::t("Audio").into(),
                name => format!("{}: {}", lang::t("Audio"), text::clean(&name)),
            };
            body.file = file(a.audio.id, label, a.audio.local.is_downloading_completed);
            body.editable = Editable::Caption { above: false };
        }
        C::MessageVoiceNote(m) => {
            body.file = file(
                m.voice_note.voice.id,
                lang::t("Voice message").into(),
                m.voice_note.voice.local.is_downloading_completed,
            );
            body.editable = Editable::Caption { above: false };
            let voice = Voice::new(&m.voice_note, m.is_listened);
            // One tuigram plays shows its waveform, with the caption under it.
            if voice.ogg {
                body.text = m.caption.text.clone();
                body.voice = Some(voice);
            }
        }
        C::MessageVideoNote(m) => {
            body.file = file(
                m.video_note.video.id,
                lang::t("Video message").into(),
                m.video_note.video.local.is_downloading_completed,
            );
            body.preview = Preview::from_video_note(&m.video_note);
            body.video = Some(crate::video::Note::new(&m.video_note));
            // Its length before the label, as a video's bubble has it.
            body.text = format!("▶ {} {}", duration(m.video_note.duration), body.text);
        }
        C::MessagePoll(m) => {
            let poll = Poll::new(&m.poll);
            body.text = poll.text();
            body.source_text = body.text.clone();
            body.poll = Some(poll);
        }
        C::MessageSticker(m) => {
            body.preview = Preview::from_sticker(&m.sticker, ffmpeg_takes_frames);
            if body.preview.is_some() {
                body.text = String::new();
            }
            // A video sticker's own file plays while the cursor is on it.
            body.video_sticker = small_webm(&m.sticker).then_some(m.sticker.sticker.id);
            body.file = file(
                m.sticker.sticker.id,
                lang::t("Sticker").into(),
                m.sticker.sticker.local.is_downloading_completed,
            );
        }
        // Underneath it's a text message, copied and edited as one. Telegram's
        // apps draw it as its sticker, recolored for a skin tone or tinted
        // to the text, which a still can't be.
        C::MessageAnimatedEmoji(m) => {
            let sticker = m.animated_emoji.sticker.as_ref();
            // Its sticker is unknown only for a custom emoji not loaded yet.
            let custom =
                sticker.is_none_or(|s| matches!(s.full_type, StickerFullType::CustomEmoji(_)));
            let tinted = sticker.is_some_and(
                |s| matches!(&s.full_type, StickerFullType::CustomEmoji(c) if c.needs_repainting),
            );
            body.source_text = text::clean(&m.emoji);
            body.editable = Editable::Text;
            // An edit writes it as plain text, without the custom emoji.
            body.formatted = custom;
            body.preview = sticker
                .filter(|_| m.animated_emoji.fitzpatrick_type == 0 && !tinted)
                .and_then(|sticker| Preview::from_sticker(sticker, ffmpeg_takes_frames))
                .map(|preview| Preview {
                    look: Look::Emoji,
                    ..preview
                })
                // Else the font's, in its skin tone; never for a custom emoji,
                // whose picture is its own.
                .or_else(|| crate::big_emoji::preview(&m.emoji).filter(|_| !custom));
        }
        // Its stickers are animations of the throw, whose stills show it in
        // the air: a die that landed shows its face. Its text stays.
        C::MessageDice(m) => {
            body.preview = crate::chats::rolled(&m.emoji, m.value)
                .and_then(crate::big_emoji::face)
                .or_else(|| crate::big_emoji::preview(&m.emoji));
            body.source_text = text::clean(&m.emoji);
        }
        _ => {}
    }
    if let Some(source) = source {
        body.source_text = text::clean(&source.text);
        body.formatted = source
            .entities
            .iter()
            .any(|e| !found_by_telegram(&e.r#type));
        let found = links(source);
        // The caption ends the shown text (after e.g. "[File] " or a video's
        // length), so its ranges shift by whatever comes before it.
        if body.text.ends_with(&source.text) {
            let shift = body.text.len() - source.text.len();
            body.link_ranges = found
                .iter()
                .map(|(_, r)| r.start + shift..r.end + shift)
                .collect();
            // Drawing looks ranges up by position.
            body.link_ranges.sort_by_key(|r| r.start);
            body.styles = styles(source);
            for styled in &mut body.styles {
                styled.range = styled.range.start + shift..styled.range.end + shift;
            }
        }
        for (link, _) in found {
            match body.links.iter_mut().find(|l| l.url == link.url) {
                // The same URL also behind other words keeps its warning,
                // whichever came first.
                Some(seen) => {
                    if seen.disguise.is_none() {
                        seen.disguise = link.disguise;
                    }
                }
                None => body.links.push(link),
            }
        }
    }
    // Enter opens the text's links, not the preview's, so a preview of
    // another page would vouch for a look-alike.
    if let C::MessageText(m) = content
        && let Some(preview) = &m.link_preview
        && !body.links.iter().any(|l| same_page(&l.url, &preview.url))
    {
        body.card = None;
    }
    let mut label = 0..own_words(content, &body.text);
    let ranges = body
        .link_ranges
        .iter_mut()
        .chain(body.styles.iter_mut().map(|s| &mut s.range))
        .chain([&mut label]);
    body.text = normalize(&body.text, ranges);
    body.label = label.end;
    // Formatting on nothing but hidden characters is gone with them.
    body.styles.retain(|s| !s.range.is_empty());
    body
}

/// How much of `text`, which a bubble shows `content` as, is tuigram's own
/// words before the sender's: [`Msg::label`].
fn own_words(content: &MessageContent, text: &str) -> usize {
    use MessageContent as C;
    let labeled = crate::chats::label_len(content, text);
    let source = crate::chats::caption(content).filter(|s| text.ends_with(&s.text));
    match (content, source) {
        // The question comes first.
        (C::MessagePoll(_), _) => 0,
        // The file's or the song's name is the sender's.
        (C::MessageDocument(_) | C::MessageAudio(_), Some(source)) => {
            labeled.min(text.len() - source.text.len())
        }
        (_, Some(source)) => text.len() - source.text.len(),
        (_, None) => labeled,
    }
}

/// Entities Telegram finds in plain text by itself, so an edit sent as
/// plain text gets them back. Any other kind is formatting the sender chose.
pub fn found_by_telegram(kind: &TextEntityType) -> bool {
    use TextEntityType as T;
    matches!(
        kind,
        T::Mention
            | T::Hashtag
            | T::Cashtag
            | T::BotCommand
            | T::Url
            | T::EmailAddress
            | T::PhoneNumber
            | T::BankCardNumber
            | T::MediaTimestamp(_)
    )
}

/// Tabs become spaces and hidden characters ([`text::is_hidden`], `\r`
/// among them) go, so terminal widths add up. Link and formatting ranges
/// move along with the text.
fn normalize<'a>(text: &str, ranges: impl IntoIterator<Item = &'a mut Range<usize>>) -> String {
    if !text.contains(|c| c == '\t' || text::is_hidden(c)) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    // Old byte offset -> new byte offset.
    let mut map = vec![0; text.len() + 1];
    for (i, c) in text.char_indices() {
        map[i..i + c.len_utf8()].fill(out.len());
        match c {
            '\t' => out.push_str("    "),
            c if text::is_hidden(c) => {}
            c => out.push(c),
        }
    }
    map[text.len()] = out.len();
    for range in ranges {
        *range = map[range.start]..map[range.end];
    }
    out
}

/// Web links Telegram marked in a text, with the byte range they cover:
/// plain URLs, and links hidden behind words. Only http(s), so a crafted link
/// can't get the OS to open a local file or app.
fn links(text: &types::FormattedText) -> Vec<(Link, Range<usize>)> {
    let mut out = Vec::new();
    for entity in &text.entities {
        // Entity offsets count UTF-16 code units, not bytes or chars.
        let start = byte_offset(&text.text, entity.offset);
        let end = byte_offset(&text.text, entity.offset.saturating_add(entity.length));
        // TDLib checks entities, but a bad one mustn't crash the app.
        let Some(shown) = text.text.get(start..end).filter(|s| !s.is_empty()) else {
            continue;
        };
        let (url, hidden) = match &entity.r#type {
            TextEntityType::Url => (shown, false),
            TextEntityType::TextUrl(t) => (t.url.as_str(), true),
            _ => continue,
        };
        if let Some(url) = web_url(url) {
            let disguise = (hidden && !same_place(shown, &url)).then(|| one_line(shown));
            out.push((Link { url, disguise }, start..end));
        }
    }
    out
}

/// Whether link text spells out the URL it leads to, give or take the
/// scheme, `www.`, a trailing slash and case.
pub fn same_place(shown: &str, url: &str) -> bool {
    let bare = |s: &str| {
        let s = s.trim().to_lowercase();
        let s = s
            .strip_prefix("https://")
            .or(s.strip_prefix("http://"))
            .unwrap_or(&s);
        let s = s.strip_prefix("www.").unwrap_or(s);
        s.trim_end_matches('/').to_string()
    };
    bare(shown) == bare(url)
}

/// Byte offset of a UTF-16 offset, clamped to the text.
pub fn byte_offset(text: &str, utf16: i32) -> usize {
    let mut units = 0;
    for (i, c) in text.char_indices() {
        if units >= utf16.max(0) as usize {
            return i;
        }
        units += c.len_utf16();
    }
    text.len()
}

/// A web address nobody on the way can read or change.
pub fn https_url(url: &str) -> Option<String> {
    web_url(url).filter(|url| url.to_ascii_lowercase().starts_with("https:"))
}

/// `example.com/x` becomes `https://example.com/x`; other schemes are dropped.
pub fn web_url(url: &str) -> Option<String> {
    let url = text::clean(url);
    let url = url.trim();
    // A link with a line break in it would be copied as several lines, and
    // no web address has spaces.
    if url.contains(char::is_whitespace) {
        return None;
    }
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        Some(url.to_string())
    } else if !url.is_empty() && !url.contains("://") && !url.contains(':') {
        Some(format!("https://{url}"))
    } else {
        None
    }
}

/// The host a web link really goes to, read the way browsers do: past the
/// scheme and any slashes, up to the first `/`, `\\`, `?` or `#`, after the
/// last `@` and without the port. Lowercased.
pub fn link_host(url: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https:")
        .or_else(|| lower.strip_prefix("http:"))?;
    let rest = rest.trim_start_matches(['/', '\\']);
    let authority = &rest[..rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len())];
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = match host.find(']') {
        Some(end) if host.starts_with('[') => &host[..=end],
        _ => host.rsplit_once(':').map_or(host, |(host, _)| host),
    };
    (!host.is_empty()).then(|| host.to_string())
}

/// Whether two web links open the same page, however each is written: `http`
/// or `https`, with or without `www.`, a last `/`, a `#part` or `%` escapes.
fn same_page(a: &str, b: &str) -> bool {
    let page = |url: &str| {
        let url = text::clean(url);
        let host = link_host(&url)?;
        let (_, rest) = url.split_once(':')?;
        let rest = rest.trim_start_matches(['/', '\\']);
        let path = &rest[rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len())..];
        let path = path.split('#').next().unwrap_or_default();
        let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
        Some((host, unescaped(path.trim_end_matches('/'))))
    };
    page(a).is_some_and(|a| Some(a) == page(b))
}

/// A link's path with its `%` escapes read, as bytes: they can spell anything.
fn unescaped(path: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(path.len());
    let mut rest = path.as_bytes();
    while let [first, after @ ..] = rest {
        let escape = (*first == b'%')
            .then(|| std::str::from_utf8(after.get(..2)?).ok())
            .flatten()
            .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        out.push(escape.unwrap_or(*first));
        rest = if escape.is_some() { &after[2..] } else { after };
    }
    out
}

/// `1:05`, or `1:02:05` past an hour.
pub fn duration(seconds: i32) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

impl From<&MessageSender> for Sender {
    fn from(sender: &MessageSender) -> Self {
        match sender {
            MessageSender::User(u) => Sender::User(u.user_id),
            MessageSender::Chat(c) => Sender::Chat(c.chat_id),
        }
    }
}

/// How many comments a channel post has, if its channel takes them: it has
/// a discussion group, which TDLib says by giving the post `reply_info`.
fn comments(channel_post: bool, info: Option<&types::MessageInteractionInfo>) -> Option<i32> {
    let replies = info?.reply_info.as_ref()?;
    channel_post.then_some(replies.reply_count)
}

/// Which of a bubble's messages counts its comments, and how many. In an
/// album, the photo with the most: one TDLib left behind may say 0.
pub fn commented(bubble: &[(i64, &Msg)]) -> Option<(i64, i32)> {
    let counted = bubble.iter().filter_map(|&(id, m)| Some((id, m.comments?)));
    counted.rev().max_by_key(|&(_, n)| n)
}

impl From<Message> for Msg {
    fn from(message: Message) -> Self {
        let destruct = Destruct::of(&message, SystemTime::now());
        let sender = Sender::from(&message.sender_id);
        let state = match message.sending_state {
            None => SendState::Sent,
            Some(MessageSendingState::Pending(_)) => SendState::Pending,
            Some(MessageSendingState::Failed(f)) => SendState::Failed {
                can_retry: f.can_retry,
            },
        };
        // Replies to stories aren't shown.
        let reply_to = match message.reply_to {
            Some(MessageReplyTo::Message(r)) => Some(ReplyTo {
                message_id: (r.chat_id == message.chat_id).then_some(r.message_id),
                quote: r.quote.map(|q| one_line(&without_spoilers(&q.text))),
            }),
            _ => None,
        };
        let body = body(&message.content, message.is_outgoing);
        let service = Service::of(&message.content);
        // tuigram's own words, all of a service message.
        let said = service.as_ref().map(|s| s.label(sender));
        Self {
            sender,
            outgoing: message.is_outgoing,
            date: message.date,
            label: said.as_ref().map_or(body.label, |s| s.len()),
            text: said.unwrap_or(body.text),
            source_text: body.source_text,
            quotable: body.quotable,
            preview: body.preview,
            file: body.file,
            photo: body.photo,
            links: body.links,
            link_ranges: body.link_ranges,
            styles: body.styles,
            revealed: false,
            forwarded: message.forward_info.map(|f| Origin::from(&f.origin)),
            poll: body.poll,
            card: body.card,
            state,
            reply_to,
            editable: body.editable,
            formatted: body.formatted,
            edited: message.edit_date != 0,
            album: message.media_album_id,
            reactions: reactions::from_info(message.interaction_info.as_ref()),
            can_list_reactions: reactions::listed(message.interaction_info.as_ref()),
            comments: comments(message.is_channel_post, message.interaction_info.as_ref()),
            channel_post: message.is_channel_post,
            keyboard: Keyboard::of(message.reply_markup.as_ref()),
            via_bot: message.via_bot_user_id,
            game: body.game,
            pinned: message.is_pinned,
            destruct,
            hidden: body.hidden,
            saveable: message.can_be_saved,
            voice: body.voice,
            video: body.video,
            video_sticker: body.video_sticker,
            voice_or_video_note: body.voice_or_video_note,
            image_file: body.image_file,
            service,
            mention: message.contains_unread_mention,
            unread_reactions: !message.unread_reactions.is_empty(),
            unplayed: match &message.content {
                MessageContent::MessageVoiceNote(m) => !m.is_listened,
                MessageContent::MessageVideoNote(m) => !m.is_viewed,
                _ => false,
            },
        }
    }
}

/// A replied message that isn't loaded, asked of TDLib.
#[derive(Clone)]
pub enum Fetched {
    Loading,
    Found(Replied),
    /// TDLib couldn't find it: it was deleted, or is in a chat we can't see.
    Missing,
}

/// The top of the message view: `offset` lines into the block of `msg_id`.
/// Stored by message rather than line so it survives older messages loading above.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollAnchor {
    pub msg_id: i64,
    pub offset: usize,
}

/// Every message's lines as the last frame laid them out, and how many
/// lines the pane holds. Written by the ui each frame; a wheel turn turns
/// it into a new scroll position ([`OpenChat::scroll_lines`]).
pub struct LineLayout {
    /// (message id, first line, past the last), oldest to newest.
    pub spans: Vec<(i64, usize, usize)>,
    /// Lines the pane holds.
    pub height: usize,
}

impl LineLayout {
    /// The furthest down the view's top goes: the last line at the bottom.
    pub fn max_top(&self) -> usize {
        let total = self.spans.last().map_or(0, |(_, _, end)| *end);
        total.saturating_sub(self.height)
    }
}

/// The message a pinned one, a reply, a match of `/` or Enter in `S` went
/// to. It sits in the middle of the pane until the cursor or the wheel moves
/// the view.
pub struct Landed {
    pub id: i64,
    pub light: Light,
    /// It has been on screen, so it doesn't light up again.
    pub shown: bool,
    /// Where in its text the main word in plain sight was when it came on
    /// screen, if any was: a spoiler shown later doesn't move the view to
    /// its own. `None` until looked for, and once it's edited.
    pub at: Option<Option<usize>>,
    /// How lit the words of [`Light::Words`] are, from 1 down to 0; the UI
    /// sets it each frame.
    pub lit: f32,
}

/// What lights up for a moment in the message gone to.
pub enum Light {
    /// Its bubble: a pinned message, one replied to, or one found with
    /// nothing lit in it. With what was searched for in it, if anything.
    Bubble(String),
    /// Nothing: these words, which `/` found, stay lit anyway.
    Match(String),
    /// The words `S` searched for, without the filters.
    Words(String),
}

impl Landed {
    pub fn new(id: i64, light: Light) -> Self {
        Self {
            id,
            light,
            shown: false,
            at: None,
            lit: 0.0,
        }
    }
}

/// The loaded messages are one unbroken stretch of the history. It usually
/// runs up to the newest message, but jumping to an old search match starts a
/// new stretch around it, and scrolling down then loads the newer ones.
pub struct OpenChat {
    pub chat_id: i64,
    /// In a forum, the topic open: only its messages are loaded, and what's
    /// sent goes there.
    pub topic: Option<i32>,
    /// A post's comments: the root of their thread in the discussion group,
    /// the post's copy there. Every comment is drawn on the left, and a
    /// reply to the root (the post the comments are about) quotes nothing.
    pub thread: Option<i64>,
    /// The newest message from someone else viewed ([`OpenChat::viewed`]).
    pub seen: i64,
    /// The newest viewed of yours, or that wasn't loaded. Apart from `seen`:
    /// one of theirs from before it may not have been, or may still come.
    pub seen_yours: i64,
    pub messages: BTreeMap<i64, Msg>,
    /// Message under the cursor. `None` means "the newest one, and follow new arrivals".
    pub selected: Option<i64>,
    /// Scroll position from the last frame; the UI keeps it up to date.
    pub scroll: Option<ScrollAnchor>,
    /// The last frame's layout of the history: where each message's lines
    /// are, for the wheel to scroll by ([`OpenChat::scroll_lines`]).
    pub layout: Option<LineLayout>,
    /// The bubble taller than the pane the wheel left the view part way down,
    /// with the cursor on it: the frame keeps the view there, where a key's
    /// move onto it shows it from its top. Cleared once the cursor moves.
    pub wheeled: Option<i64>,
    /// Where a jump that centers went, until the view moves on.
    pub landed: Option<Landed>,
    /// The `getChatHistory` request in flight. Pages for any other request are
    /// stale and get dropped.
    pub loading: Option<Page>,
    /// The number of the last request, which its answer comes back with.
    pub asked: u32,
    /// There's nothing older than the oldest loaded message.
    pub all_loaded: bool,
    /// The loaded messages reach the newest one, so new arrivals join them.
    pub at_newest: bool,
    /// The newest message known that wasn't taken, as they didn't reach the
    /// newest, or was dropped again; 0 for none. They don't reach the newest
    /// until it's loaded too.
    pub missed: i64,
    /// How far the loaded messages went when it was last looked for.
    missed_past: Option<i64>,
    /// Those from someone else that came since TDLib last counted the
    /// chat's unread messages, but for any deleted: with the chat open, it
    /// counts them only a moment later.
    pub came: BTreeSet<i64>,
    /// The page on its way was asked for as one on the other side of the
    /// loaded messages was refused: refused too, neither is asked for again.
    pub other_side: bool,
    /// You asked for the newest (`G`, sending), and its page is still to
    /// come: it's followed, whatever came unseen before it.
    pub to_newest: bool,
    /// Messages of yours still sending, or that failed, that don't join up
    /// with the loaded ones yet: TDLib's pages of a forum's General topic
    /// leave them out, so they're kept to be added once they do.
    unsent: BTreeMap<i64, Msg>,
    pub search: Option<MessageSearch>,
    /// Set with `r`; the next message sent answers this one.
    pub reply: Option<Replied>,
    /// Set with `e`; Enter saves the composer's text into this message.
    pub editing: Option<Editing>,
    /// Files the next message sends, with the composer's text as caption.
    pub attachments: Vec<Attachment>,
    /// The paste that added the last attachments, while Ctrl-z can turn
    /// them back into text.
    pub dropped: Option<Dropped>,
    /// Ctrl-t: the attached photos go as files, uncompressed. Ends with the
    /// message it was for.
    pub as_files: bool,
    /// How far files on their way to Telegram are, in percent, by TDLib
    /// file id.
    pub uploads: HashMap<i32, u8>,
    /// What replies answer when it isn't among the loaded messages, by the
    /// id of the reply.
    pub replied: HashMap<i64, Fetched>,
    /// The commands of the chat's bots, for `/` completion.
    pub commands: Commands,
    /// The chat's pinned messages, newest first, for the bar over it and
    /// `gp`.
    pub pinned: Vec<Pinned>,
    /// The last time the pinned messages were asked for, counted, so an
    /// older answer can't replace a newer one.
    pub pinned_asked: u32,
    /// The message whose photo, shown only while open, Enter opened. It's
    /// covered again once the cursor leaves it.
    pub viewing: Option<i64>,
    /// That message, and its photo's file, until the photo is downloaded:
    /// only then is the sender told it was opened, and its timer started.
    pub opening: Option<(i64, i32)>,
    /// The last message read before the first unread one the cursor is
    /// on its way to, once it's loaded: in a chat opened with unread
    /// messages, which opens there as in Telegram (in a secret chat, reading
    /// them all at once would also start their self-destruct timers), and
    /// after `gu`. Nothing is read until the cursor gets to the newest.
    pub unread_after: Option<i64>,
    /// The last message read when the chat or topic was opened with unread
    /// messages: "Unread messages" shows over the first after it, and `gu`
    /// goes there, until it's left, or opens anew at what came unseen since.
    pub unread_line: Option<i64>,
    /// What `gm`, `gM`, `ge` or `gE` asked TDLib for, while the answer is on
    /// its way and the cursor hasn't been moved since.
    pub mentions_asked: Option<Mentions>,
    /// It was pressed in the chat list or the topics: the message the cursor
    /// is on as the chat comes up counts, rather than only those before it.
    pub mentions_entering: bool,
    /// What the composer started with, the chat's draft, and the message it
    /// answers, or what was last kept as the draft since. Leaving keeps
    /// what's written only if it's something else, so a draft written on
    /// another device meanwhile isn't replaced by one nobody touched here.
    pub draft: (String, Option<tg::Reply>),
    /// The message the draft answers, and its quote, while it's fetched to
    /// show over the composer.
    pub draft_reply: Option<tg::Reply>,
    /// What's being written under the messages, to send there.
    pub composer: ratatui_textarea::TextArea<'static>,
}

impl OpenChat {
    pub fn new(chat_id: i64) -> Self {
        Self {
            chat_id,
            topic: None,
            thread: None,
            seen: 0,
            seen_yours: 0,
            messages: BTreeMap::new(),
            selected: None,
            scroll: None,
            wheeled: None,
            landed: None,
            layout: None,
            loading: None,
            asked: 0,
            to_newest: false,
            all_loaded: false,
            at_newest: true,
            missed: 0,
            missed_past: None,
            came: BTreeSet::new(),
            other_side: false,
            unsent: BTreeMap::new(),
            search: None,
            reply: None,
            editing: None,
            attachments: Vec::new(),
            dropped: None,
            as_files: false,
            uploads: HashMap::new(),
            replied: HashMap::new(),
            commands: Commands::NotAsked,
            pinned: Vec::new(),
            pinned_asked: 0,
            viewing: None,
            opening: None,
            unread_after: None,
            unread_line: None,
            mentions_asked: None,
            mentions_entering: false,
            draft: (String::new(), None),
            draft_reply: None,
            composer: crate::app::new_composer(),
        }
    }

    /// The chat, and in a forum the topic: what TDLib's answers are for.
    pub fn place(&self) -> (i64, Option<i32>) {
        (self.chat_id, self.topic)
    }

    /// Where what's written here goes: the chat, and the forum topic or
    /// the comments' thread in it.
    pub fn destination(&self) -> (i64, Option<Topic>) {
        let topic = self.thread.map(Topic::Thread);
        (self.chat_id, topic.or(self.topic.map(Topic::Forum)))
    }

    /// What's written here: the composer's text, or during an edit what it
    /// held before, and the message it answers. Only spaces is nothing.
    pub fn written(&self) -> (String, Option<tg::Reply>) {
        let (text, reply) = match &self.editing {
            Some(editing) => (
                editing.draft.clone(),
                editing.reply.as_ref().map(Replied::reply),
            ),
            None => (
                self.composer.lines().join("\n"),
                (self.reply.as_ref().map(Replied::reply)).or(self.draft_reply.clone()),
            ),
        };
        let text = if text.trim().is_empty() {
            String::new()
        } else {
            text
        };
        (text, reply)
    }

    /// What the message being sent answers: only the reply shown over the
    /// composer. One the draft had, whose message is still being fetched,
    /// isn't shown, and won't come over the next message either.
    pub fn take_reply(&mut self) -> Option<tg::Reply> {
        self.draft_reply = None;
        self.reply.take().map(|r| r.reply())
    }

    /// Ctrl-z after a paste of file paths: takes back the files it
    /// attached, and gives the text that was pasted.
    pub fn undo_drop(&mut self) -> Option<String> {
        let dropped = self.dropped.take()?;
        let kept = self.attachments.len().saturating_sub(dropped.count);
        self.attachments.truncate(kept);
        Some(dropped.text)
    }

    /// Keeps up with an upload from TDLib's `updateFile`, which also comes
    /// for downloads and everything else about files.
    pub fn set_upload(&mut self, file: &types::File) {
        let total = if file.size > 0 {
            file.size
        } else {
            file.expected_size
        };
        if file.remote.is_uploading_active && total > 0 {
            // 100% only once the message is sent.
            let done = file.remote.uploaded_size.clamp(0, total) * 100 / total;
            self.uploads.insert(file.id, done.min(99) as u8);
        } else {
            self.uploads.remove(&file.id);
        }
    }

    /// The page with the message [`Self::landed`] goes to is on its way.
    fn landing(&self) -> bool {
        (self.landed.as_ref()).is_some_and(|l| self.loading == Some(Page::Around(l.id)))
    }

    /// Whether the cursor is on the message landed on, now loaded. One the
    /// cursor left, or that couldn't be loaded, is forgotten.
    pub fn has_landed(&mut self) -> bool {
        let Some(id) = self.landed.as_ref().map(|l| l.id) else {
            return false;
        };
        if self.landing() {
            return false;
        }
        let landed = self.selected == Some(id) && self.messages.contains_key(&id);
        if !landed {
            self.landed = None;
        }
        landed
    }

    /// How far the upload of a message's file is, while it's on its way.
    pub fn upload_progress(&self, msg: &Msg) -> Option<u8> {
        let photo = msg.preview.as_ref().map(|p| p.file_id);
        [msg.file.as_ref().map(|f| f.id), photo]
            .into_iter()
            .flatten()
            .find_map(|id| self.uploads.get(&id).copied())
    }

    /// What `e` edits: the message under the cursor, or in an album of
    /// photos, the one photo sent with the caption, since the caption shows
    /// under the last photo wherever the cursor is. Files and music in an
    /// album are drawn one by one, each with its own caption.
    pub fn edit_target(&self) -> Option<i64> {
        let id = self.cursor_id()?;
        let mut captioned = self
            .bubble(id)
            .into_iter()
            .filter(|(_, m)| !m.source_text.is_empty())
            .map(|(id, _)| id);
        match (captioned.next(), captioned.next()) {
            (Some(holder), None) => Some(holder),
            _ => Some(id),
        }
    }

    /// The message whose caption the bubble under the cursor shows, and so
    /// whose text and links count for it: [`Self::edit_target`]'s.
    pub fn caption_holder(&self) -> Option<(i64, &Msg)> {
        let id = self.edit_target()?;
        self.messages.get(&id).map(|msg| (id, msg))
    }

    /// The post in the bubble under the cursor that takes comments: in an
    /// album, whichever photo Telegram counts them on.
    pub fn commented(&self) -> Option<i64> {
        let id = self.cursor_id()?;
        commented(&self.bubble(id)).map(|(id, _)| id)
    }

    /// Post `id`'s bubble on its own, with what it answers for its quote:
    /// what its comments show over them, drawn as it is in the chat.
    pub fn excerpt(&self, id: i64) -> Option<OpenChat> {
        let bubble = self.bubble(id);
        let mut excerpt = OpenChat::new(self.chat_id);
        for (id, msg) in bubble {
            let answered = self.quoted(msg).and_then(|r| r.message_id);
            let loaded = answered.and_then(|a| Some(Replied::new(a, self.messages.get(&a)?)));
            let replied = loaded
                .map(Fetched::Found)
                .or(self.replied.get(&id).cloned());
            if let Some(replied) = replied {
                excerpt.replied.insert(id, replied);
            }
            excerpt.messages.insert(id, msg.clone());
        }
        // Shown from its top, should it be taller than its box.
        excerpt.selected = Some(excerpt.oldest_id()?);
        excerpt.all_loaded = true;
        Some(excerpt)
    }

    /// The message under the cursor: the selected one, else the newest.
    pub fn cursor_id(&self) -> Option<i64> {
        self.selected.or_else(|| self.newest_id())
    }

    /// The message a jump still loading takes the cursor to, else the one
    /// it's on. A chat opening at its first unread message has none yet.
    pub fn cursor_bound_for(&self) -> Option<i64> {
        match self.loading {
            Some(Page::Around(id)) if self.unread_after.is_none() => Some(id),
            _ => self.cursor_id(),
        }
    }

    /// Where `gm` and `ge` look back from, for those before it; 0 for the
    /// newest of all.
    pub fn mentions_before(&self) -> i64 {
        match self.cursor_bubble() {
            Some((_, newest)) if self.mentions_entering => newest + SERVER_ID_STEP,
            Some((oldest, _)) => oldest,
            None => 0,
        }
    }

    /// Where `gM` and `gE` look on from, for those after it.
    pub fn mentions_after(&self) -> Option<i64> {
        self.cursor_bubble().map(|(_, newest)| newest)
    }

    /// The oldest and newest message of the bubble the cursor is on, or on
    /// its way to: a mention or reaction can sit on any photo of an album.
    fn cursor_bubble(&self) -> Option<(i64, i64)> {
        let id = self.cursor_bound_for()?;
        let bubble = self.bubble(id);
        let edge = |photo: Option<&(i64, &Msg)>| photo.map_or(id, |(id, _)| *id);
        Some((edge(bubble.first()), edge(bubble.last())))
    }

    /// The cursor is on the bubble message `id` is in, with no jump to
    /// another on its way.
    pub fn cursor_is_at(&self, id: i64) -> bool {
        let jumping = matches!(self.loading, Some(Page::Around(_)));
        !jumping
            && self
                .cursor_id()
                .is_some_and(|c| c == id || self.bubble(c).iter().any(|(photo, _)| *photo == id))
    }

    /// Why message `id` can't be edited, as far as can be told without
    /// asking TDLib, which also knows whose it is and Telegram's time limits.
    pub fn cant_edit(&self, id: i64) -> Option<&'static str> {
        let msg = self.messages.get(&id)?;
        match msg.state {
            SendState::Pending => Some(lang::t("Wait until it's sent")),
            SendState::Failed { .. } => Some(lang::t("This message wasn't sent")),
            SendState::Sent if msg.editable == Editable::No => {
                Some(lang::t("This message has no text to edit"))
            }
            SendState::Sent => None,
        }
    }

    /// The messages drawn as one bubble with message `id`: its album of
    /// photos or videos, or just itself. Albums of files show each file as
    /// its own message.
    pub fn bubble(&self, id: i64) -> Vec<(i64, &Msg)> {
        let Some(msg) = self.messages.get(&id) else {
            return Vec::new();
        };
        if msg.album != 0 {
            let photos: Vec<(i64, &Msg)> = self
                .messages
                .iter()
                .filter(|(_, m)| m.album == msg.album)
                .map(|(&id, m)| (id, m))
                .collect();
            if photos.iter().all(|(_, m)| m.joins_album()) {
                return photos;
            }
        }
        vec![(id, msg)]
    }

    /// The messages of the cursor's bubble that seeing reads
    /// ([`Msg::read_by_seeing`]): reactions and a caption's mention sit on
    /// whichever photo of an album they're on.
    pub fn read_by_seeing(&self) -> Vec<i64> {
        let Some(id) = self.cursor_id() else {
            return Vec::new();
        };
        self.bubble(id)
            .into_iter()
            .filter(|(_, m)| m.read_by_seeing())
            .map(|(id, _)| id)
            .collect()
    }

    /// What `f` forwards: message `id`, or its whole album, as far as it
    /// was sent.
    pub fn forward_ids(&self, id: i64) -> Vec<i64> {
        self.bubble(id)
            .into_iter()
            .filter(|(_, m)| m.state == SendState::Sent)
            .map(|(id, _)| id)
            .collect()
    }

    /// What Enter sends again in the bubble with message `id`: those of its
    /// messages that weren't sent and Telegram can take again.
    pub fn retry_ids(&self, id: i64) -> Vec<i64> {
        self.bubble(id)
            .into_iter()
            .filter(|(_, m)| m.state == SendState::Failed { can_retry: true })
            .map(|(id, _)| id)
            .collect()
    }

    /// The bubble with message `id` has spoilers Enter hasn't shown.
    pub fn hides_spoilers(&self, id: i64) -> bool {
        self.bubble(id).iter().any(|(_, m)| m.hides_spoilers())
    }

    /// Shows the spoilers in the bubble with message `id`: an album's
    /// caption can be on another of its photos. Returns whether it had any.
    pub fn reveal_spoilers(&mut self, id: i64) -> bool {
        let hiding: Vec<i64> = self
            .bubble(id)
            .into_iter()
            .filter(|(_, m)| m.hides_spoilers())
            .map(|(id, _)| id)
            .collect();
        for id in &hiding {
            if let Some(msg) = self.messages.get_mut(id) {
                msg.revealed = true;
            }
        }
        !hiding.is_empty()
    }

    /// What `R` reacts to: the message under the cursor. An album of photos
    /// or videos is drawn as one bubble, so its reactions go where it
    /// already has some, else on its first photo, as in Telegram's apps.
    pub fn react_target(&self) -> Option<i64> {
        let bubble = self.bubble(self.cursor_id()?);
        bubble
            .iter()
            .find(|(_, m)| !m.reactions.is_empty())
            .or(bubble.first())
            .map(|&(id, _)| id)
    }

    /// What `gr` lists for the bubble with message `id`: the reactions on
    /// each of its messages that has some TDLib lists, oldest first, or why
    /// there's nothing to list.
    pub fn reactions_to_list(&self, id: i64) -> Result<Vec<(i64, Vec<Reaction>)>, &'static str> {
        let reacted: Vec<(i64, &Msg)> = self
            .bubble(id)
            .into_iter()
            .filter(|(_, m)| !m.reactions.is_empty())
            .collect();
        if reacted.is_empty() {
            return Err(lang::t("No reactions on this message"));
        }
        // Paid ones are the stars someone sent, which TDLib doesn't list.
        let listed: Vec<(i64, &Msg)> = reacted
            .into_iter()
            .filter(|(_, m)| m.reactions.iter().any(|r| r.kind != ReactionKind::Paid))
            .collect();
        if listed.is_empty() {
            return Err(lang::t("Telegram doesn't list who sent stars"));
        }
        if !listed.iter().all(|(_, m)| m.can_list_reactions) {
            return Err(lang::t("Telegram doesn't show who reacted here"));
        }
        Ok(listed
            .into_iter()
            .map(|(id, m)| (id, m.reactions.clone()))
            .collect())
    }

    /// What `X` takes back: your reactions on the message under the cursor,
    /// or on any photo of its album.
    pub fn your_reactions(&self) -> Vec<(i64, ReactionKind)> {
        self.cursor_id()
            .map_or_else(Vec::new, |id| self.your_reactions_on(id))
    }

    /// Your emoji reactions on message `id`, or on any photo of its album,
    /// as its bubble shows them, with the message each is on: what the `R`
    /// popup marks as yours, and Enter there takes back.
    pub fn your_emoji(&self, id: i64) -> Vec<(i64, String)> {
        self.your_reactions_on(id)
            .into_iter()
            .filter_map(|(id, kind)| match kind {
                ReactionKind::Emoji(emoji) => Some((id, emoji)),
                _ => None,
            })
            .collect()
    }

    /// Your reactions on message `id`, or on any photo of its album, with
    /// the message each is on. Not the paid one, which can't be taken back.
    fn your_reactions_on(&self, id: i64) -> Vec<(i64, ReactionKind)> {
        self.bubble(id)
            .into_iter()
            .flat_map(|(id, m)| {
                m.reactions
                    .iter()
                    .filter(|r| r.chosen && r.kind != ReactionKind::Paid)
                    .map(move |r| (id, r.kind.clone()))
            })
            .collect()
    }

    /// TDLib's `updateMessageInteractionInfo`: someone reacted, or took a
    /// reaction back.
    pub fn set_reactions(&mut self, message_id: i64, info: Option<&types::MessageInteractionInfo>) {
        if let Some(msg) = self.messages.get_mut(&message_id) {
            msg.reactions = reactions::from_info(info);
            msg.can_list_reactions = reactions::listed(info);
            msg.comments = comments(msg.channel_post, info);
        }
    }

    /// TDLib says message `message_id` was changed.
    pub fn set_edited(&mut self, message_id: i64) {
        if let Some(msg) = self.messages.get_mut(&message_id) {
            msg.edited = true;
        }
    }

    /// A message was pinned or unpinned, by you or anyone. The list follows
    /// at once where it can; asking TDLib again brings it up to date.
    pub fn set_pinned(&mut self, message_id: i64, pinned: bool) {
        self.pinned.retain(|p| p.id != message_id);
        if let Some(msg) = self.messages.get_mut(&message_id) {
            msg.pinned = pinned;
            if pinned {
                let at = self.pinned.partition_point(|p| p.id > message_id);
                self.pinned.insert(at, Pinned::new(message_id, msg));
            }
        }
    }

    /// A bot changed a message's buttons, or took them away.
    pub fn set_keyboard(&mut self, message_id: i64, markup: Option<&ReplyMarkup>) {
        if let Some(msg) = self.messages.get_mut(&message_id) {
            msg.keyboard = Keyboard::of(markup);
        }
    }

    /// Where `gd` goes from the message under the cursor: (the reply, the
    /// message it answers), or why it can't go anywhere.
    pub fn replied_jump(&self) -> Result<(i64, i64), &'static str> {
        let from = self.cursor_id().ok_or(lang::t("No message selected"))?;
        let reply = self
            .messages
            .get(&from)
            .and_then(|m| self.quoted(m))
            .ok_or(lang::t("Not a reply"))?;
        let to = reply
            .message_id
            .ok_or(lang::t("It answers a message in another chat"))?;
        if !self.messages.contains_key(&to)
            && matches!(self.replied.get(&from), Some(Fetched::Missing))
        {
            return Err(lang::t("The message it answers was deleted"));
        }
        Ok((from, to))
    }

    /// What `msg` is shown answering, if anything: not the root of a
    /// comment thread, which every comment answers.
    pub fn quoted<'a>(&self, msg: &'a Msg) -> Option<&'a ReplyTo> {
        let reply = msg.reply_to.as_ref()?;
        (self.thread.is_none() || reply.message_id != self.thread).then_some(reply)
    }

    /// Loaded replies whose answered message isn't loaded and hasn't been
    /// asked for yet. They're marked as loading; the caller asks TDLib.
    pub fn missing_replied(&mut self) -> Vec<i64> {
        let missing: Vec<i64> = self
            .messages
            .iter()
            .filter(|(id, msg)| {
                // A message still sending has a temporary id TDLib can't look up.
                msg.state == SendState::Sent
                    && !self.replied.contains_key(id)
                    && self.quoted(msg).is_some_and(|r| {
                        r.message_id
                            .is_none_or(|answered| !self.messages.contains_key(&answered))
                    })
            })
            .map(|(&id, _)| id)
            .collect();
        for &id in &missing {
            self.replied.insert(id, Fetched::Loading);
        }
        missing
    }

    /// TDLib's answer for what reply `reply_id` answers.
    pub fn set_replied(&mut self, reply_id: i64, replied: Option<Message>) {
        let fetched = match replied {
            Some(message) => Fetched::Found(Replied::new(message.id, &message.into())),
            None => Fetched::Missing,
        };
        self.replied.insert(reply_id, fetched);
    }

    pub fn insert(&mut self, message: Message) {
        self.add_new(message.id, message.into());
    }

    /// Adds a message that just arrived. While following new messages,
    /// only the newest [`MAX_FOLLOWED`] stay loaded (older ones load again on
    /// scrolling up), so a busy or spammed group can't grow memory and the
    /// layout done every frame without end.
    fn add_new(&mut self, id: i64, msg: Msg) {
        self.messages.insert(id, msg);
        // Not mid-request: a page must still join up.
        if self.loading.is_some() {
            return;
        }
        let loaded = self.messages.len();
        if self.selected.is_none() {
            while self.messages.len() > MAX_FOLLOWED
                && let Some((id, msg)) = self.messages.pop_first()
            {
                self.set_aside(id, msg);
                self.all_loaded = false;
            }
        } else if self.messages.len() > MAX_LOADED {
            // Reading older messages while new ones pour in: stop taking
            // them, as after a jump into the past. They load again on the way
            // down.
            while self.messages.len() > MAX_LOADED
                && self.messages.last_key_value().map(|(&id, _)| id) != self.selected
                && let Some((id, msg)) = self.messages.pop_last()
            {
                self.set_aside(id, msg);
            }
            self.at_newest = false;
        }
        if self.messages.len() < loaded {
            self.prune_replied();
        }
    }

    /// Forgets what unloaded replies answer.
    fn prune_replied(&mut self) {
        let messages = &self.messages;
        self.replied.retain(|id, _| messages.contains_key(id));
    }

    /// Adds a page of history, as (message id, message) pairs. A `Latest` or
    /// `Around` page replaces what was loaded, since it may not join up with it.
    pub fn add_page(&mut self, page: Page, messages: Vec<(i64, Msg)>) {
        let (oldest, newest) = (self.oldest_id(), self.newest_id());
        match page {
            Page::Latest => {
                // Keep anything that arrived after TDLib put the page together.
                let after = messages.iter().map(|(id, _)| *id + 1).max();
                let newer = self.messages.split_off(&after.unwrap_or(0));
                for (id, msg) in std::mem::replace(&mut self.messages, newer) {
                    self.set_aside(id, msg);
                }
                self.at_newest = true;
                self.all_loaded = messages.is_empty();
            }
            Page::Around(target) => {
                if messages.is_empty() {
                    return;
                }
                self.unload();
                self.messages.extend(messages);
                // The target, or the closest message if it's gone.
                self.selected = self
                    .messages
                    .range(..=target)
                    .next_back()
                    .or_else(|| self.messages.first_key_value())
                    .map(|(&id, _)| id);
                self.prune_replied();
                self.forget_replaced_view();
                return;
            }
            Page::Older(_) => {
                self.all_loaded = !messages
                    .iter()
                    .any(|(id, _)| oldest.is_none_or(|o| *id < o));
            }
            Page::Newer(_) => {
                self.at_newest = !messages
                    .iter()
                    .any(|(id, _)| newest.is_none_or(|n| *id > n));
            }
        }
        self.messages.extend(messages);
        self.prune_replied();
        self.forget_replaced_view();
    }

    /// Swaps a message sent under a temporary id for the server's version.
    /// Returns false, changing nothing shown, if it isn't known here.
    pub fn replace(&mut self, old_id: i64, message: &Message) -> bool {
        // A reply to a message that was still sending goes to its real id,
        // one put away while you edit too.
        let stashed = self.editing.as_mut().and_then(|e| e.reply.as_mut());
        for reply in self.reply.iter_mut().chain(stashed) {
            if reply.id == old_id {
                reply.id = message.id;
            }
        }
        let aside = self.unsent.remove(&old_id).is_some();
        let loaded = self.messages.remove(&old_id).is_some();
        if !loaded && !aside {
            return false;
        }
        // One sent goes to the end. One that failed keeps its place, unless
        // the id right after its own is taken: then it goes to the end too.
        let failed = message.sending_state.is_some();
        let beside = message.id == old_id + 1;
        // On screen already, one that failed stays though nothing else is.
        let fits = match loaded {
            true => failed && beside || self.joins(message.id),
            false => self.takes(message),
        };
        if fits {
            // First, as what's trimmed around the cursor goes by it.
            if self.selected == Some(old_id) {
                self.selected = Some(message.id);
            }
            self.insert(message.clone());
        } else {
            self.miss(message.clone());
        }
        self.keep_cursor_loaded();
        self.forget_replaced_view();
        true
    }

    /// Adds a message of yours that was sent, or failed, where it goes: with
    /// the loaded ones only if it joins up with them. Past their end, those
    /// between would never load, and be read unseen.
    pub fn put(&mut self, message: Message) {
        match self.takes(&message) {
            true => self.insert(message),
            false => self.miss(message),
        }
    }

    /// Whether `message` of yours, sent or failed, goes with the loaded
    /// ones. One that failed may be old, so with none loaded yet it waits
    /// for a page.
    fn takes(&self, message: &Message) -> bool {
        let failed = message.sending_state.is_some();
        let not_yet = self.messages.is_empty() && !self.all_loaded;
        self.joins(message.id) && !(failed && not_yet)
    }

    /// Whether message `id` would leave no gap among the loaded ones.
    fn joins(&self, id: i64) -> bool {
        match (self.oldest_id(), self.newest_id()) {
            (Some(oldest), Some(newest)) => {
                (id >= oldest || self.all_loaded) && (id <= newest || self.at_newest)
            }
            _ => self.at_newest,
        }
    }

    /// Message `message_id` now holds `content`, loaded or not: quotes of it
    /// are as its text has them now. Returns whether a reply lost its quote.
    fn requote(&mut self, message_id: i64, content: &MessageContent) -> bool {
        let text = quotable(content);
        let text = text.as_ref();
        let untouched = self.written().1 == self.draft.1;
        let stashed = self.editing.as_mut().and_then(|e| e.reply.as_mut());
        let mut unquoted = false;
        for reply in self.reply.iter_mut().chain(stashed) {
            if reply.id == message_id {
                unquoted |= reply.requote(text);
            }
        }
        if let Some(reply) = self.draft_reply.as_mut().filter(|r| r.id == message_id)
            && let Some(was) = reply.quote.take()
        {
            reply.quote = was.now(text);
            unquoted |= reply.quote.is_none();
        }
        // An edit by its sender doesn't make the reply one to save on leaving.
        if untouched {
            self.draft.1 = self.written().1;
        }
        unquoted
    }

    /// Message `message_id` now holds `content`. Returns whether a reply to
    /// it lost its quote, which Telegram's text no longer has there.
    pub fn set_content(&mut self, message_id: i64, content: &MessageContent) -> bool {
        let unquoted = self.requote(message_id, content);
        let loaded = self.messages.get_mut(&message_id);
        let Some(msg) = loaded.or_else(|| self.unsent.get_mut(&message_id)) else {
            return unquoted;
        };
        let body = body(content, msg.outgoing);
        let once = msg.destruct.is_some_and(|d| d.after == 0);
        // A view-once photo expires as soon as it's opened: it stays on
        // screen until the cursor leaves it, as Telegram shows it until it's
        // let go of.
        if once
            && expired(content)
            && let Some(hidden) = msg.hidden.as_mut().filter(|h| h.open)
        {
            *hidden.other = body;
            hidden.gone = true;
            return unquoted;
        }
        msg.set_body(body);
        msg.service = Service::of(content);
        if let Some(service) = &msg.service {
            msg.text = service.label(msg.sender);
            msg.label = msg.text.len();
        }
        // New spoilers stay hidden until asked for again.
        msg.revealed = false;
        if let Some(landed) = self.landed.as_mut().filter(|l| l.id == message_id) {
            landed.at = None;
        }
        if self.viewing == Some(message_id) {
            self.viewing = None;
            self.opening = None;
        }
        let stashed = self.editing.as_mut().and_then(|e| e.reply.as_mut());
        for reply in self.reply.iter_mut().chain(stashed) {
            if reply.id == message_id {
                reply.snippet = msg.snippet();
            }
        }
        unquoted
    }

    /// Enter on a photo shown only while open: opens it until the cursor
    /// leaves it. Returns whether there was one, covered.
    pub fn uncover(&mut self, id: i64) -> bool {
        if self.viewing == Some(id) && self.is_open(id) {
            return false;
        }
        self.cover_viewed();
        let opened = self.messages.get_mut(&id).is_some_and(Msg::uncover);
        if opened {
            self.viewing = Some(id);
        }
        opened
    }

    /// Message `id` shows a photo that's shown only while open.
    fn is_open(&self, id: i64) -> bool {
        self.messages
            .get(&id)
            .and_then(|m| m.hidden.as_ref())
            .is_some_and(|h| h.open)
    }

    /// Covers what Enter opened once the cursor isn't on it any more, or
    /// nobody is `looking` at the chat.
    pub fn cover_unless_viewed(&mut self, looking: bool) {
        if self.viewing.is_some() && (!looking || self.viewing != self.cursor_id()) {
            self.cover_viewed();
        }
    }

    fn cover_viewed(&mut self) {
        self.opening = None;
        if let Some(msg) = self
            .viewing
            .take()
            .and_then(|id| self.messages.get_mut(&id))
        {
            msg.cover();
        }
    }

    /// Forgets what's viewed once its message was replaced by a new copy,
    /// which comes covered.
    fn forget_replaced_view(&mut self) {
        if let Some(id) = self.viewing
            && !self.is_open(id)
        {
            self.viewing = None;
            self.opening = None;
        }
    }

    /// A key or the wheel moved in the messages: no page loading later takes
    /// the cursor away. With none loaded, or older ones on their way to the
    /// first unread message, the chat still opens there, though: the newest,
    /// reached before that, would be read with all those not shown yet.
    pub fn moved_by_hand(&mut self) {
        if !self.messages.is_empty() && !self.finding_unread() {
            self.unread_after = None;
        }
    }

    /// Older pages are on their way to the first unread message.
    pub fn finding_unread(&self) -> bool {
        self.loading.is_some() && self.unread_is_older()
    }

    /// Opens at the first message after `read`, the last one read: nothing
    /// counts as followed, so nothing is read, until a page reaches the
    /// newest message and the cursor gets there.
    pub fn open_at_unread(&mut self, read: i64) {
        self.unread_line = Some(read);
        self.unread_after = Some(read);
        self.at_newest = false;
    }

    /// The first page of history to load: around where you read to, for a
    /// chat that opens at its first unread message, else the newest. With
    /// nothing read yet, around the lowest id, for its first messages.
    pub fn first_page(&self) -> Page {
        match self.unread_after {
            Some(read) => Page::Around(read.max(1)),
            None => Page::Latest,
        }
    }

    /// On the way to the first unread message, with none or only your own
    /// loaded after where you read to: it's in a newer page.
    pub fn unread_is_newer(&self) -> bool {
        self.unread_after.is_some_and(|read| {
            !self.at_newest && self.reaches(read) && self.first_unread(read).is_none()
        })
    }

    /// The chat's newest message is `newest` (0 if it isn't known): once
    /// the loaded messages reach it, new ones join them. A page around an
    /// older message, or of newer ones, may well get there.
    pub fn reached(&mut self, newest: i64) {
        if newest > 0 && self.newest_id().is_some_and(|n| n >= newest) {
            self.at_newest = true;
        }
    }

    /// Drops what's loaded for a page that's to replace it. Until one
    /// reaches the newest message, what arrives isn't taken: with no page
    /// to join up with, it would be left alone here, and read as if the
    /// ones before it had been seen.
    pub fn unload(&mut self) {
        for (id, msg) in std::mem::take(&mut self.messages) {
            self.set_aside(id, msg);
        }
        self.selected = None;
        self.scroll = None;
        self.layout = None;
        self.at_newest = false;
        self.all_loaded = false;
    }

    /// `message` came while the loaded ones don't reach the newest.
    pub fn miss(&mut self, message: Message) {
        self.set_aside(message.id, message.into());
    }

    /// Message `id` from someone else just came. Only the last few are kept
    /// where TDLib never counts them, as in a group you only look at.
    pub fn uncounted(&mut self, id: i64) {
        self.came.insert(id);
        if self.came.len() > MAX_LOADED {
            self.came.pop_first();
        }
    }

    fn set_aside(&mut self, id: i64, msg: Msg) {
        match msg.state {
            SendState::Sent if id > self.missed => {
                (self.missed, self.missed_past) = (id, None);
            }
            SendState::Sent => {}
            SendState::Pending | SendState::Failed { .. } => {
                self.unsent.insert(id, msg);
            }
        }
    }

    /// Whether a page that seemed to reach the newest message was put
    /// together before one that came meanwhile: newer ones are to be loaded
    /// first, or that one would be read unseen. Not again once `page` was
    /// asked for those and brought none: it was deleted since. With none,
    /// yours still sending or failed join the loaded ones, but for any from
    /// before the oldest of those.
    pub fn missed_some(&mut self, page: Page) -> bool {
        if !self.at_newest {
            return false;
        }
        let newest = self.newest_id().unwrap_or(0);
        let looked = page == Page::Latest || page == Page::Newer(newest);
        let deleted = looked && self.missed_past == Some(newest);
        let missed = self.missed > newest && !deleted;
        self.missed_past = missed.then_some(newest);
        self.at_newest = !missed;
        if !missed {
            self.missed = 0;
            // One from before the oldest loaded would leave a gap after it.
            let oldest = self.oldest_id().filter(|_| !self.all_loaded);
            for (id, msg) in self.unsent.split_off(&oldest.unwrap_or(0)) {
                self.messages.entry(id).or_insert(msg);
            }
        }
        missed
    }

    /// The loaded messages reach back to message `read`, or to the first
    /// message of the chat.
    fn reaches(&self, read: i64) -> bool {
        self.all_loaded || self.oldest_id().is_some_and(|o| o <= read)
    }

    /// On the way to the first unread message, with only messages from
    /// after where you read to loaded: it may be in an older page.
    pub fn unread_is_older(&self) -> bool {
        self.unread_after.is_some_and(|read| !self.reaches(read))
    }

    /// The loaded messages are where the first unread one after message
    /// `read` is: they reach back to it, and on past it, or to the newest.
    pub fn unread_loaded(&self, read: i64) -> bool {
        self.reaches(read) && (self.at_newest || self.messages.range(read + 1..).next().is_some())
    }

    /// The first message someone else sent after message `read`, once the
    /// loaded messages are known to reach back to it: the first unread one.
    pub fn first_unread(&self, read: i64) -> Option<i64> {
        if !self.reaches(read) {
            return None;
        }
        self.messages
            .range(read + 1..)
            .find(|(_, m)| !m.outgoing)
            .map(|(&id, _)| id)
    }

    /// On the way to the first unread message (a secret chat opened with
    /// unread ones, or `gu`): the cursor goes there once it's loaded. Not
    /// when that's the newest, which is on screen anyway, following new
    /// ones.
    pub fn go_to_unread(&mut self) {
        let Some(read) = self.unread_after else {
            return;
        };
        if self.messages.range(read + 1..).next().is_none() {
            // Deleted since: the newest is followed, as with none unread.
            if self.at_newest {
                (self.selected, self.unread_after) = (None, None);
            }
            return;
        }
        if !self.reaches(read) {
            // Maybe older still: as far as is loaded, for now.
            self.selected = self.oldest_id();
            return;
        }
        if self.unread_is_newer() {
            self.selected = self.newest_id();
            return;
        }
        // Only your own after it: the newest, then.
        let first = self.first_unread(read).or(self.newest_id());
        self.selected = first.filter(|&id| !(self.at_newest && Some(id) == self.newest_id()));
        self.unread_after = None;
    }

    /// TDLib's `updateMessageMentionRead`: message `id` no longer mentions
    /// you unseen.
    pub fn set_mention_read(&mut self, id: i64) {
        if let Some(msg) = self.messages.get_mut(&id) {
            msg.mention = false;
        }
    }

    /// TDLib's `updateMessageUnreadReactions`: whether message `id` has
    /// reactions you haven't seen.
    pub fn set_unread_reactions(&mut self, id: i64, unread: bool) {
        if let Some(msg) = self.messages.get_mut(&id) {
            msg.unread_reactions = unread;
        }
    }

    /// Message `id` was viewed, which reads its mention and its reactions,
    /// before TDLib says so. The mention of a voice or video message is
    /// read only by playing it.
    pub fn viewed(&mut self, id: i64) {
        let mut seen = &mut self.seen_yours;
        if let Some(msg) = self.messages.get_mut(&id) {
            msg.mention &= msg.unplayed;
            msg.unread_reactions = false;
            if !msg.outgoing {
                seen = &mut self.seen;
            }
        }
        *seen = id.max(*seen);
    }

    /// Starts the self-destruct timers TDLib starts when messages are read:
    /// of yours up to `up_to` once the other person read them (`outgoing`),
    /// or of theirs once you did. Media shown only while open starts its own
    /// when it's opened.
    pub fn start_timers(&mut self, outgoing: bool, up_to: i64, now: SystemTime) {
        for msg in self.messages.range_mut(..=up_to).map(|(_, m)| m) {
            if msg.outgoing == outgoing
                && msg.state == SendState::Sent
                && let Some(destruct) = msg.destruct.as_mut().filter(|d| !d.on_open)
            {
                destruct.start(now);
            }
        }
    }

    /// Playing voice or video message `id` is to tell its sender: it's
    /// someone else's, sent, and not played before.
    pub fn tells(&self, id: i64) -> bool {
        self.messages.get(&id).is_some_and(|msg| {
            !msg.outgoing
                && msg.state == SendState::Sent
                && (msg.voice.as_ref().is_some_and(|v| !v.listened)
                    || (msg.video.is_some() && msg.unplayed))
        })
    }

    /// Message `id` was opened, here or elsewhere: a voice message counts
    /// as played.
    pub fn set_opened(&mut self, id: i64) {
        let Some(msg) = self.messages.get_mut(&id) else {
            return;
        };
        msg.unplayed = false;
        if let Some(voice) = msg.voice.as_mut() {
            voice.listened = true;
        }
    }

    /// A message was opened, by you or the other person: its timer starts.
    pub fn start_timer(&mut self, id: i64, now: SystemTime) {
        if let Some(destruct) = self.messages.get_mut(&id).and_then(|m| m.destruct.as_mut()) {
            destruct.start(now);
        }
    }

    /// When the first countdown on a loaded message changes, for the screen
    /// to follow it.
    pub fn next_tick(&self, now: SystemTime) -> Option<Duration> {
        self.messages
            .values()
            .filter_map(|m| m.destruct?.changes_in(now))
            .min()
    }

    pub fn remove(&mut self, message_ids: &[i64]) {
        for id in message_ids {
            self.came.remove(id);
            if self.viewing == Some(*id) {
                self.viewing = None;
                self.opening = None;
            }
            self.pinned.retain(|p| p.id != *id);
            self.messages.remove(id);
            self.unsent.remove(id);
            let stashed = self.editing.as_mut().map(|e| &mut e.reply);
            for reply in std::iter::once(&mut self.reply).chain(stashed) {
                reply.take_if(|r| r.id == *id);
            }
        }
        self.keep_cursor_loaded();
    }

    /// The cursor goes to the message after one no longer loaded, else the
    /// one before, not back to following the newest: that would read
    /// what's between, unseen, and start its timers in a secret chat.
    fn keep_cursor_loaded(&mut self) {
        if let Some(gone) = self.selected.filter(|id| !self.messages.contains_key(id)) {
            let next = self.messages.range(gone..).next();
            let near = next.or_else(|| self.messages.range(..gone).next_back());
            self.selected = near.map(|(&id, _)| id);
        }
    }

    pub fn oldest_id(&self) -> Option<i64> {
        self.messages.keys().next().copied()
    }

    pub fn newest_id(&self) -> Option<i64> {
        self.messages.keys().next_back().copied()
    }

    /// Moves the cursor `delta` messages (negative = older), clamped to what's
    /// loaded. Returns the new position counted from the oldest message.
    pub fn move_cursor(&mut self, delta: isize) -> Option<usize> {
        let ids: Vec<i64> = self.messages.keys().copied().collect();
        let last = ids.len().checked_sub(1)?;
        let current = self
            .selected
            .and_then(|id| ids.binary_search(&id).ok())
            .unwrap_or(last);
        let index = current.saturating_add_signed(delta).min(last);
        // Landing on the newest message switches back to following.
        self.selected = (index != last || !self.at_newest).then(|| ids[index]);
        self.wheeled = None;
        Some(index)
    }

    /// A wheel turn scrolls the view `delta` lines (negative = up, toward
    /// older), the cursor moving only as much as it has to to stay on
    /// screen, as `move_cursor` keeps it in view for the keys. Back at the
    /// bottom with the newest loaded, the view follows new messages again.
    /// Where it can't scroll further that way, or the whole history fits,
    /// the cursor moves a message instead.
    /// Returns the positions from the oldest message of the ones at the
    /// top and at the bottom of the view, so more history loads ahead of
    /// either.
    pub fn scroll_lines(&mut self, delta: isize) -> Option<(usize, usize)> {
        let layout = self
            .layout
            .as_ref()
            .filter(|l| l.height > 0 && !l.spans.is_empty())?;
        let (spans, height, max_top) = (&layout.spans, layout.height, layout.max_top());
        // The top the last frame showed: the anchor it wrote. Without it,
        // or with its message gone, the view is at the bottom.
        let before = self
            .scroll
            .and_then(|anchor| {
                spans
                    .iter()
                    .find(|(id, _, _)| *id == anchor.msg_id)
                    .map(|(_, start, _)| start + anchor.offset)
            })
            .unwrap_or(max_top)
            .min(max_top);
        let top = before.saturating_add_signed(delta).min(max_top);
        // Else the next frame puts the message landed on back in the
        // middle. One still loading takes the view when it comes.
        if !self.landing() {
            self.landed = None;
        }
        // The anchor keeps the view there while older messages load above.
        let anchor_at = spans.iter().rposition(|(_, start, _)| *start <= top)?;
        let (anchor_id, anchor_start, _) = spans[anchor_at];
        self.scroll = Some(ScrollAnchor {
            msg_id: anchor_id,
            offset: top - anchor_start,
        });
        let bottom_at = spans
            .iter()
            .rposition(|(_, start, _)| *start < top + height)
            .unwrap_or(anchor_at);
        if top == before {
            // No further to scroll that way (or it all fits): the cursor
            // goes a message that way, as `j` and `k` move it.
            self.move_cursor(delta.signum());
        } else if top == max_top && self.at_newest {
            // Landing at the bottom follows new messages again, as landing
            // on the newest message does.
            self.selected = None;
            self.wheeled = None;
        } else {
            // The cursor stays while whole on screen or inside a bubble taller
            // than the pane, else goes to the nearest whole one scrolled toward.
            let whole =
                |(_, start, end): &(i64, usize, usize)| *start >= top && *end <= top + height;
            let through = |(_, start, end): &(i64, usize, usize)| {
                end - start > height && *start < top && top + height <= *end
            };
            let span = (self.selected).and_then(|id| spans.iter().find(|(m, _, _)| *m == id));
            let keeps = span.is_some_and(|span| whole(span) || through(span));
            self.wheeled = span.filter(|span| through(span)).map(|(id, _, _)| *id);
            if !keeps {
                let mut whole = spans.iter().filter(|s| whole(s));
                self.selected = if delta > 0 {
                    whole.next()
                } else {
                    whole.next_back()
                }
                .map(|(id, _, _)| *id)
                .or_else(|| {
                    // Nothing whole on screen: take the message at the edge
                    // the scroll moves toward.
                    let edge = if delta > 0 { top + height - 1 } else { top };
                    spans
                        .iter()
                        .rposition(|(_, start, _)| *start <= edge)
                        .map(|at| spans[at].0)
                });
            }
        }
        Some((anchor_at, bottom_at))
    }
}

/// A photo shown only while open, as TDLib sends one, for tests.
#[cfg(test)]
fn secret_photo(caption: &str) -> MessageContent {
    MessageContent::MessagePhoto(types::MessagePhoto {
        photo: types::Photo {
            sizes: vec![types::PhotoSize {
                r#type: "x".into(),
                photo: types::File {
                    id: 20,
                    ..Default::default()
                },
                width: 800,
                height: 600,
                progressive_sizes: Vec::new(),
            }],
            ..Default::default()
        },
        caption: types::FormattedText {
            text: caption.into(),
            ..Default::default()
        },
        is_secret: true,
        ..Default::default()
    })
}

/// A message that's a photo shown only while open, lasting `after`
/// seconds once opened (0 for view once), for tests.
#[cfg(test)]
pub fn test_secret_photo(after: i32) -> Msg {
    let mut msg = tests::page([1]).remove(0).1;
    msg.set_body(body(&secret_photo("for you"), false));
    msg.saveable = false;
    msg.destruct = Some(Destruct {
        after,
        on_open: true,
        ends: None,
    });
    msg
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A received message's bubble.
    fn body(content: &MessageContent) -> Body {
        super::body(content, false)
    }

    fn video(format: ThumbnailFormat, caption: &str) -> MessageContent {
        MessageContent::MessageVideo(types::MessageVideo {
            video: types::Video {
                duration: 65,
                width: 1920,
                height: 1080,
                file_name: "clip.mp4".into(),
                mime_type: "video/mp4".into(),
                has_stickers: false,
                supports_streaming: true,
                minithumbnail: None,
                thumbnail: Some(types::Thumbnail {
                    format,
                    width: 320,
                    height: 180,
                    file: types::File {
                        id: 9,
                        ..Default::default()
                    },
                }),
                video: types::File {
                    id: 10,
                    ..Default::default()
                },
            },
            alternative_videos: Vec::new(),
            storyboards: Vec::new(),
            cover: None,
            start_timestamp: 0,
            caption: types::FormattedText {
                text: caption.into(),
                ..Default::default()
            },
            show_caption_above_media: false,
            has_spoiler: false,
            is_secret: false,
        })
    }

    #[test]
    fn videos_preview_their_thumbnail_and_open_the_video() {
        let body = body(&video(ThumbnailFormat::Jpeg, "our trip"));
        let preview = body.preview.expect("jpeg thumbnails are shown");
        assert_eq!(preview.file_id, 9, "downloads the thumbnail");
        assert_eq!((preview.width, preview.height), (1920, 1080));
        assert_eq!(body.text, "▶ 1:05\nour trip");
        let file = body.file.unwrap();
        assert_eq!(
            (file.id, file.label.as_str()),
            (10, "Video 1:05"),
            "Enter opens the video itself"
        );
    }

    #[test]
    fn a_video_message_says_how_long_it_is_before_its_label() {
        let note = |is_secret| {
            MessageContent::MessageVideoNote(types::MessageVideoNote {
                video_note: types::VideoNote {
                    duration: 28,
                    waveform: String::new(),
                    length: 400,
                    minithumbnail: None,
                    thumbnail: None,
                    speech_recognition_result: None,
                    video: types::File {
                        id: 11,
                        ..Default::default()
                    },
                },
                is_viewed: false,
                is_secret,
            })
        };
        assert_eq!(body(&note(false)).text, "▶ 0:28 [Video message]");
        // One seen only while open isn't played here.
        assert!(!body(&note(true)).text.contains('▶'));
        let both = [false, true].map(|secret| body(&note(secret)).voice_or_video_note);
        assert_eq!(both, [true, true]);
    }

    #[test]
    fn in_russian_media_are_named_in_russian() {
        crate::lang::set(crate::lang::Lang::Ru);
        let file = body(&video(ThumbnailFormat::Jpeg, "")).file.unwrap();
        assert_eq!(file.label, "Видео 1:05");
        assert_eq!(body(&video(ThumbnailFormat::Mpeg4, "")).text, "[Видео]");
        let covered = body(&secret_photo("тебе"));
        assert_eq!(covered.text, "[Фото · Enter — открыть]\nтебе");
        let mut secret_video = video(ThumbnailFormat::Jpeg, "");
        if let MessageContent::MessageVideo(v) = &mut secret_video {
            v.is_secret = true;
        }
        assert_eq!(
            body(&secret_video).text,
            "[Видео · смотрите в Telegram на телефоне]"
        );
        crate::lang::set(crate::lang::Lang::En);
    }

    #[test]
    fn in_vietnamese_media_are_named_in_vietnamese() {
        crate::lang::set(crate::lang::Lang::Vi);
        let file = body(&video(ThumbnailFormat::Jpeg, "")).file.unwrap();
        assert_eq!(file.label, "Video 1:05");
        let covered = body(&secret_photo("gửi bạn"));
        assert_eq!(covered.text, "[Ảnh · Enter để xem]\ngửi bạn");
        let mut secret_video = video(ThumbnailFormat::Jpeg, "");
        if let MessageContent::MessageVideo(v) = &mut secret_video {
            v.is_secret = true;
        }
        assert_eq!(
            body(&secret_video).text,
            "[Video · xem trong Telegram trên điện thoại]"
        );
        crate::lang::set(crate::lang::Lang::En);
    }

    #[test]
    fn photos_show_a_smaller_size_in_the_bubble_and_the_largest_in_the_viewer() {
        let size = |id, width, height| types::PhotoSize {
            r#type: "x".into(),
            photo: types::File {
                id,
                ..Default::default()
            },
            width,
            height,
            progressive_sizes: Vec::new(),
        };
        let content = MessageContent::MessagePhoto(types::MessagePhoto {
            photo: types::Photo {
                sizes: vec![size(1, 320, 240), size(2, 800, 600), size(3, 2560, 1920)],
                ..Default::default()
            },
            ..Default::default()
        });
        let body = body(&content);
        assert_eq!(body.preview.map(|p| p.file_id), Some(2));
        let photo = body.photo.expect("the viewer has a photo to show");
        assert_eq!((photo.file_id, photo.width, photo.height), (3, 2560, 1920));
        assert!(photo.thumbnail.is_none(), "the bubble's photo stands in");
        assert_eq!(
            body.file.map(|f| (f.id, f.photo)),
            Some((3, true)),
            "o opens the same file"
        );
    }

    #[test]
    fn videos_with_clip_thumbnails_fall_back_to_a_label() {
        let body = body(&video(ThumbnailFormat::Mpeg4, ""));
        assert!(body.preview.is_none());
        assert_eq!(body.text, "[Video]");
        assert_eq!(body.file.map(|f| f.id), Some(10));
    }

    #[test]
    fn what_tdlib_never_counts_does_not_pile_up() {
        let mut open = OpenChat::new(1);
        let last = MAX_LOADED as i64 + 1;
        (1..=last).for_each(|id| open.uncounted(id));
        assert_eq!(open.came.len(), MAX_LOADED);
        assert!(open.came.contains(&last) && !open.came.contains(&1));
    }

    #[test]
    fn a_label_ends_where_the_senders_words_start() {
        let after = |content: &MessageContent| {
            let msg = msg_of(content);
            msg.text[msg.label..].to_string()
        };
        let captioned = |caption: &str| {
            let mut content = document("a.pdf", "application/pdf", None);
            if let MessageContent::MessageDocument(m) = &mut content {
                m.caption.text = caption.into();
            }
            content
        };
        assert_eq!(after(&captioned("a [b] c")), "a.pdf] a [b] c");
        assert_eq!(after(&captioned("")), "a.pdf]");
        // Typed, it's no label; tabs and hidden characters count for nothing.
        for typed in ["[GIF] a", "car\tkeys\there", "car\u{200e} keys\r"] {
            let content = text_message(typed, Vec::new());
            assert_eq!(after(&content), msg_of(&content).text);
        }

        assert_eq!(after(&MessageContent::MessageExpiredPhoto), "");
        assert_eq!(after(&voice_note("audio/ogg", "car\tkeys")), "car    keys");
        // A picture sent as a file shows as one, with its caption alone.
        let mut picture = document("a.png", "image/png", Some(ThumbnailFormat::Jpeg));
        if let MessageContent::MessageDocument(m) = &mut picture {
            m.caption.text = "[File: b] c".into();
        }
        assert_eq!(after(&picture), "[File: b] c");
        // What tuigram says of an event is all its own.
        let mut open = OpenChat::new(1);
        open.add_page(Page::Latest, page([1]));
        let title = MessageContent::MessageChatChangeTitle(types::MessageChatChangeTitle {
            title: "Rust news".into(),
        });
        open.set_content(1, &title);
        let msg = &open.messages[&1];
        assert!(msg.text.contains("Rust news"));
        assert_eq!(msg.label, msg.text.len());
    }

    /// A file named `name` of type `mime`, 3.2 MB, with a 320 × 240
    /// thumbnail in `format` if any.
    fn document(name: &str, mime: &str, format: Option<ThumbnailFormat>) -> MessageContent {
        MessageContent::MessageDocument(types::MessageDocument {
            document: types::Document {
                file_name: name.into(),
                mime_type: mime.into(),
                minithumbnail: None,
                thumbnail: format.map(|format| types::Thumbnail {
                    format,
                    width: 320,
                    height: 240,
                    file: types::File {
                        id: 5,
                        ..Default::default()
                    },
                }),
                document: types::File {
                    id: 9,
                    size: 3_355_443,
                    ..Default::default()
                },
            },
            caption: types::FormattedText {
                text: "the original".into(),
                ..Default::default()
            },
        })
    }

    #[test]
    fn an_image_sent_as_a_file_shows_its_thumbnail_named_and_opens_in_the_viewer() {
        let body = body(&document(
            "IMG_2041.PNG",
            "image/png",
            Some(ThumbnailFormat::Jpeg),
        ));
        let preview = body.preview.expect("its picture shows");
        assert_eq!(
            (preview.file_id, preview.width, preview.height),
            (5, 320, 240),
            "the thumbnail, not the whole file"
        );
        assert_eq!(body.text, "the original", "the caption, without [File: …]");
        assert_eq!(
            body.image_file,
            Some(ImageFile {
                name: "IMG_2041.PNG".into(),
                size: 3_355_443,
            })
        );
        let photo = body.photo.expect("the viewer shows the file");
        assert_eq!(
            (photo.file_id, photo.width, photo.height),
            (9, 320, 240),
            "in its thumbnail's shape until decoded"
        );
        assert_eq!(
            body.file.map(|f| (f.id, f.label, f.photo)),
            Some((9, "File: IMG_2041.PNG".into(), false)),
            "y copies the file itself, not a recompressed picture"
        );
    }

    #[test]
    fn a_file_only_named_or_only_typed_as_an_image_stays_a_file() {
        let jpeg = || Some(ThumbnailFormat::Jpeg);
        for content in [
            document("cat.png.exe", "image/png", jpeg()),
            document("cat.png", "application/octet-stream", jpeg()),
            document("cat.png", "image/png", None),
            document("cat.png", "image/png", Some(ThumbnailFormat::Mpeg4)),
        ] {
            let body = body(&content);
            assert!(body.preview.is_none() && body.photo.is_none());
            assert!(body.image_file.is_none());
            assert!(body.text.starts_with("[File: cat.png"), "{}", body.text);
        }
    }

    #[test]
    fn an_image_file_the_viewer_cant_decode_shows_but_opens_in_its_app() {
        let body = body(&document(
            "IMG_1.HEIC",
            "image/heic",
            Some(ThumbnailFormat::Jpeg),
        ));
        assert!(body.preview.is_some() && body.image_file.is_some());
        assert!(body.photo.is_none(), "Enter opens it in its app");
        assert_eq!(body.file.map(|f| f.id), Some(9));
    }

    #[test]
    fn images_sent_as_files_are_not_drawn_as_one_album() {
        let mut open = OpenChat::new(1);
        let mut msgs = page([1, 2]);
        for (_, msg) in &mut msgs {
            msg.album = 7;
            msg.preview = Some(Preview {
                file_id: 1,
                width: 320,
                height: 240,
                thumbnail: None,
                look: Look::Photo,
            });
        }
        open.messages.extend(msgs);
        assert_eq!(open.forward_ids(1), [1, 2], "photos go together");
        for msg in open.messages.values_mut() {
            msg.image_file = Some(ImageFile {
                name: "a.png".into(),
                size: 1,
            });
        }
        assert_eq!(
            open.forward_ids(1),
            [1],
            "each file is its own, as other files"
        );
    }

    fn entity(offset: i32, length: i32, kind: TextEntityType) -> types::TextEntity {
        types::TextEntity {
            offset,
            length,
            r#type: kind,
        }
    }

    #[test]
    fn links_come_from_telegram_entities() {
        // "🎉" is 2 UTF-16 units, so the URL starts at offset 9, not 8.
        let text = "🎉 see: example.com/a and docs, then https://x.dev twice: https://x.dev";
        let at = |needle: &str| {
            let byte = text.find(needle).unwrap();
            text[..byte].encode_utf16().count() as i32
        };
        let text = types::FormattedText {
            text: text.into(),
            entities: vec![
                entity(at("example.com"), 13, TextEntityType::Url),
                entity(
                    at("docs"),
                    4,
                    TextEntityType::TextUrl(types::TextEntityTypeTextUrl {
                        url: "https://docs.rs".into(),
                    }),
                ),
                entity(at("https://x.dev"), 13, TextEntityType::Url),
                entity(
                    text.rfind("https")
                        .map(|b| text[..b].encode_utf16().count())
                        .unwrap() as i32,
                    13,
                    TextEntityType::Url,
                ),
                entity(
                    0,
                    2,
                    TextEntityType::TextUrl(types::TextEntityTypeTextUrl {
                        url: "file:///etc/passwd".into(),
                    }),
                ),
            ],
        };
        let found = links(&text);
        let urls: Vec<&str> = found.iter().map(|(l, _)| l.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://example.com/a",
                "https://docs.rs",
                "https://x.dev",
                "https://x.dev"
            ],
            "scheme added, hidden link kept, file:// dropped"
        );
        let shown: Vec<&str> = found.iter().map(|(_, r)| &text.text[r.clone()]).collect();
        assert_eq!(
            shown,
            ["example.com/a", "docs", "https://x.dev", "https://x.dev"]
        );
    }

    #[test]
    fn links_hidden_behind_other_words_are_marked_and_bad_entities_skipped() {
        let text_url = |offset, length, url: &str| types::TextEntity {
            offset,
            length,
            r#type: TextEntityType::TextUrl(types::TextEntityTypeTextUrl { url: url.into() }),
        };
        let text = types::FormattedText {
            text: "bank.com Example.com/ here".into(),
            entities: vec![
                text_url(0, 8, "https://evil.example"),
                text_url(9, 12, "https://www.example.com"),
                text_url(22, 4, "https://elsewhere.dev"),
                // Broken: negative or past-the-end lengths.
                text_url(5, -3, "https://a.b"),
                text_url(30, 4, "https://c.d"),
            ],
        };
        let found: Vec<Link> = links(&text).into_iter().map(|(l, _)| l).collect();
        assert_eq!(
            found,
            [
                Link {
                    url: "https://evil.example".into(),
                    disguise: Some("bank.com".into()),
                },
                Link::from("https://www.example.com"),
                Link {
                    url: "https://elsewhere.dev".into(),
                    disguise: Some("here".into()),
                },
            ]
        );
    }

    #[test]
    fn a_hidden_link_keeps_its_warning_when_its_url_is_also_shown_plainly() {
        let text = |entities| {
            body(&MessageContent::MessageText(types::MessageText {
                text: types::FormattedText {
                    text: "evil.example then bank.com".into(),
                    entities,
                },
                link_preview: None,
                link_preview_options: None,
            }))
        };
        let hidden = TextEntityType::TextUrl(types::TextEntityTypeTextUrl {
            url: "https://evil.example".into(),
        });
        let both = text(vec![
            entity(0, 12, TextEntityType::Url),
            entity(18, 8, hidden),
        ]);
        assert_eq!(
            both.links,
            [Link {
                url: "https://evil.example".into(),
                disguise: Some("bank.com".into()),
            }]
        );
    }

    #[test]
    fn a_links_host_is_read_the_way_browsers_read_it() {
        let host = |url| link_host(url);
        assert_eq!(
            host("https://bank.com.secure-login.evil.example/x").as_deref(),
            Some("bank.com.secure-login.evil.example")
        );
        assert_eq!(
            host("https://bank.com@evil.example/").as_deref(),
            Some("evil.example")
        );
        assert_eq!(
            host("https://evil.example\\@bank.com/").as_deref(),
            Some("evil.example")
        );
        assert_eq!(
            host("HTTPS:///Evil.Example:8443?x").as_deref(),
            Some("evil.example")
        );
        assert_eq!(host("http://[::1]:80/").as_deref(), Some("[::1]"));
        assert_eq!(host("https:///"), None);
        assert_eq!(host("ftp://a.example"), None);
    }

    #[test]
    fn urls_with_spaces_or_line_breaks_are_not_links() {
        assert_eq!(web_url("https://a.example/x y"), None);
        assert_eq!(web_url("a.example/\nx"), None);
        assert_eq!(
            web_url("a.example/x").as_deref(),
            Some("https://a.example/x")
        );
    }

    pub(crate) fn sticker(
        format: StickerFormat,
        thumbnail: Option<ThumbnailFormat>,
    ) -> MessageContent {
        MessageContent::MessageSticker(types::MessageSticker {
            sticker: types::Sticker {
                id: 1,
                set_id: 2,
                width: 512,
                height: 512,
                emoji: "😀".into(),
                format,
                full_type: tdlib_rs::enums::StickerFullType::Regular(
                    types::StickerFullTypeRegular {
                        premium_animation: None,
                    },
                ),
                thumbnail: thumbnail.map(|format| types::Thumbnail {
                    format,
                    width: 128,
                    height: 128,
                    file: types::File {
                        id: 7,
                        ..Default::default()
                    },
                }),
                sticker: types::File {
                    id: 8,
                    size: 100 << 10,
                    ..Default::default()
                },
            },
            is_premium: false,
        })
    }

    #[test]
    fn stickers_show_the_image_or_a_still_thumbnail() {
        let still = body(&sticker(StickerFormat::Webp, None));
        let preview = still.preview.expect("WebP stickers are images");
        assert_eq!((preview.file_id, preview.look), (8, Look::Sticker));
        assert_eq!(still.text, "", "no caption under a sticker");

        let animated = body(&sticker(StickerFormat::Tgs, Some(ThumbnailFormat::Webp)));
        assert_eq!(animated.preview.map(|p| p.file_id), Some(7), "thumbnail");

        let unknown = body(&sticker(StickerFormat::Tgs, Some(ThumbnailFormat::Tgs)));
        assert!(unknown.preview.is_none());
        assert_eq!(unknown.text, "[Sticker 😀]");

        // A video sticker without a decodable thumbnail shows a frame of
        // the video itself, where ffmpeg can take it; else its emoji.
        let MessageContent::MessageSticker(video) =
            sticker(StickerFormat::Webm, Some(ThumbnailFormat::Mpeg4))
        else {
            unreachable!();
        };
        let preview = Preview::from_sticker(&video.sticker, || true).expect("a frame");
        assert_eq!(preview.file_id, 8, "the sticker's video file");
        assert!(preview.is_sticker());
        assert!(Preview::from_sticker(&video.sticker, || false).is_none());
    }

    #[test]
    fn a_lone_emoji_shows_its_sticker_unless_a_still_would_lose_its_color() {
        let MessageContent::MessageSticker(thumbs_up) =
            sticker(StickerFormat::Tgs, Some(ThumbnailFormat::Webp))
        else {
            unreachable!();
        };
        let emoji = |fitzpatrick_type, sticker| {
            body(&MessageContent::MessageAnimatedEmoji(
                types::MessageAnimatedEmoji {
                    animated_emoji: types::AnimatedEmoji {
                        sticker,
                        sticker_width: 512,
                        sticker_height: 512,
                        fitzpatrick_type,
                        sound: None,
                    },
                    emoji: "👍".into(),
                },
            ))
        };
        let shown = emoji(0, Some(thumbs_up.sticker.clone()));
        let preview = shown.preview.expect("its sticker");
        assert_eq!((preview.file_id, preview.look), (7, Look::Emoji));
        assert_eq!(shown.text, "👍", "what quotes and searches see");
        assert!(shown.file.is_none(), "nothing for Enter to open");
        // Underneath it's a text message, copied and edited as one.
        assert_eq!(shown.source_text, "👍");
        assert!(shown.editable == Editable::Text && !shown.formatted);

        // Telegram's apps recolor the sticker for the tone; a still can't be.
        let toned = emoji(2, Some(thumbs_up.sticker.clone()));
        assert!(toned.preview.is_none());
        assert_eq!(toned.text, "👍");
        let unknown = emoji(0, None);
        assert!(unknown.preview.is_none(), "no sticker known yet");
        assert!(unknown.formatted, "only a custom emoji's can be unknown");

        // Nor tinted to the text's color, as a custom emoji may need to be.
        let custom = |needs_repainting| {
            let full_type = StickerFullType::CustomEmoji(types::StickerFullTypeCustomEmoji {
                custom_emoji_id: 9,
                needs_repainting,
            });
            emoji(
                0,
                Some(types::Sticker {
                    full_type,
                    ..thumbs_up.sticker.clone()
                }),
            )
        };
        assert!(custom(true).preview.is_none());
        let drawn = custom(false);
        assert!(drawn.preview.is_some());
        assert!(drawn.formatted, "an edit would lose its picture");
    }

    #[test]
    fn a_lone_emoji_without_a_sticker_to_draw_is_drawn_from_the_font() {
        if !crate::big_emoji::tests::with_font() {
            return;
        }
        let font = |emoji: &str| crate::big_emoji::preview(emoji).map(|p| p.file_id);
        let picture = |body: &Body| body.preview.as_ref().map(|p| (p.file_id, p.look));
        // Telegram has no animation of it, so it comes as text.
        let heart = body(&text_message("🫀", Vec::new()));
        assert_eq!(picture(&heart), Some((font("🫀").unwrap(), Look::Emoji)));
        assert_eq!(heart.text, "🫀", "where pictures aren't drawn");
        assert_eq!(heart.editable, Editable::Text);
        // Words or formatting keep it text.
        assert!(body(&text_message("🫀 ok", Vec::new())).preview.is_none());
        let bold = types::TextEntity {
            offset: 0,
            length: 2,
            r#type: TextEntityType::Bold,
        };
        assert!(body(&text_message("🫀", vec![bold])).preview.is_none());

        let animated = |emoji: &str, sticker| {
            body(&MessageContent::MessageAnimatedEmoji(
                types::MessageAnimatedEmoji {
                    animated_emoji: types::AnimatedEmoji {
                        sticker,
                        sticker_width: 512,
                        sticker_height: 512,
                        fitzpatrick_type: 4,
                        sound: None,
                    },
                    emoji: emoji.into(),
                },
            ))
        };
        let MessageContent::MessageSticker(thumbs_up) =
            sticker(StickerFormat::Tgs, Some(ThumbnailFormat::Webp))
        else {
            unreachable!();
        };
        // Its sticker would need recoloring; the font has the tone.
        let toned = animated("👍🏽", Some(thumbs_up.sticker.clone()));
        assert_eq!(picture(&toned), Some((font("👍🏽").unwrap(), Look::Emoji)));
        assert_ne!(font("👍🏽"), font("👍"));
        // A custom emoji's picture is its own, whatever emoji it stands for.
        let full_type = StickerFullType::CustomEmoji(types::StickerFullTypeCustomEmoji {
            custom_emoji_id: 9,
            needs_repainting: true,
        });
        let custom = types::Sticker {
            full_type,
            ..thumbs_up.sticker.clone()
        };
        assert!(animated("👍", Some(custom)).preview.is_none());
        assert!(animated("👍", None).preview.is_none(), "not loaded yet");

        // Still rolling, a die is the font's; and other games' values are
        // codes for how they landed, not faces.
        for (emoji, value) in [("🎲", 0), ("🎯", 3)] {
            let game = body(&dice(emoji, value));
            assert_eq!(picture(&game), Some((font(emoji).unwrap(), Look::Emoji)));
        }
    }

    fn dice(emoji: &str, value: i32) -> MessageContent {
        MessageContent::MessageDice(types::MessageDice {
            emoji: emoji.into(),
            value,
            ..Default::default()
        })
    }

    #[test]
    fn a_die_that_landed_shows_the_face_it_rolled() {
        let face = |value| crate::big_emoji::face(value).map(|p| (p.file_id, p.look));
        let picture = |body: &Body| body.preview.as_ref().map(|p| (p.file_id, p.look));
        let die = body(&dice("🎲", 4));
        assert_eq!(picture(&die), face(4), "with no font needed");
        assert_ne!(face(4), face(5), "a face each");
        assert_eq!(die.text, "🎲 4", "where pictures aren't drawn");

        // It lands after it's sent.
        let mut open = OpenChat::new(1);
        open.add_page(Page::Latest, page(1..2));
        open.set_content(1, &dice("🎲", 0));
        assert!(
            open.messages[&1].preview.is_none(),
            "rolling, and no font here"
        );
        open.set_content(1, &dice("🎲", 6));
        let landed = open.messages[&1].preview.as_ref();
        assert_eq!(landed.map(|p| (p.file_id, p.look)), face(6));
    }

    #[test]
    fn a_video_sticker_says_it_can_play() {
        let plays = |format| body(&sticker(format, None)).video_sticker;
        assert_eq!(plays(StickerFormat::Webm), Some(8), "its own file");
        assert_eq!(plays(StickerFormat::Webp), None, "already an image");
        assert_eq!(plays(StickerFormat::Tgs), None, "not playable here");
    }

    #[test]
    fn a_video_sticker_too_big_for_one_is_neither_played_nor_fetched_for_a_still() {
        let webm = |size| {
            let MessageContent::MessageSticker(mut m) = sticker(StickerFormat::Webm, None) else {
                unreachable!();
            };
            m.sticker.sticker.size = size;
            m
        };
        let fits = webm(1 << 20);
        assert_eq!(
            body(&MessageContent::MessageSticker(fits.clone())).video_sticker,
            Some(8)
        );
        assert!(Preview::from_sticker(&fits.sticker, || true).is_some());
        assert!(Preview::small_sticker(&fits.sticker, || true).is_some());

        let unknown = webm(0);
        assert_eq!(
            body(&MessageContent::MessageSticker(unknown)).video_sticker,
            None,
            "a size it doesn't say is no size within the cap"
        );

        let big = webm((1 << 20) + 1);
        assert_eq!(
            body(&MessageContent::MessageSticker(big.clone())).video_sticker,
            None
        );
        assert!(Preview::from_sticker(&big.sticker, || true).is_none());
        assert!(Preview::small_sticker(&big.sticker, || true).is_none());
    }

    #[test]
    fn the_sticker_panel_shows_a_thumbnail_or_the_still_sticker_itself() {
        let shown = |format, thumbnail| {
            let MessageContent::MessageSticker(m) = sticker(format, thumbnail) else {
                unreachable!();
            };
            Preview::small_sticker(&m.sticker, || false).map(|p| p.file_id)
        };
        let webp = Some(ThumbnailFormat::Webp);
        assert_eq!(
            shown(StickerFormat::Webp, webp),
            Some(7),
            "the smaller file"
        );
        assert_eq!(shown(StickerFormat::Webp, None), Some(8));
        assert_eq!(shown(StickerFormat::Tgs, Some(ThumbnailFormat::Tgs)), None);
        let MessageContent::MessageSticker(video) = sticker(StickerFormat::Webm, None) else {
            unreachable!();
        };
        let frame = |ffmpeg: bool| Preview::small_sticker(&video.sticker, || ffmpeg);
        assert_eq!(frame(true).map(|p| p.file_id), Some(8), "a frame of it");
        assert!(frame(false).is_none(), "nothing to take a frame with");
    }

    #[test]
    fn messages_know_what_an_edit_can_change() {
        let text = |entities| {
            body(&MessageContent::MessageText(types::MessageText {
                text: types::FormattedText {
                    text: "see x.dev now".into(),
                    entities,
                },
                link_preview: None,
                link_preview_options: None,
            }))
        };
        let plain = text(vec![entity(4, 5, TextEntityType::Url)]);
        assert_eq!(plain.editable, Editable::Text);
        assert!(!plain.formatted, "Telegram finds the link again by itself");
        assert!(text(vec![entity(0, 3, TextEntityType::Bold)]).formatted);

        let video = body(&video(ThumbnailFormat::Jpeg, "our trip"));
        assert_eq!(video.editable, Editable::Caption { above: false });
        let sticker = body(&sticker(StickerFormat::Tgs, Some(ThumbnailFormat::Tgs)));
        assert_eq!(sticker.editable, Editable::No);
    }

    #[test]
    fn only_sent_messages_with_words_can_be_edited() {
        let mut open = OpenChat::new(1);
        let mut msgs = page([1, 2, 3, 4]);
        msgs[1].1.state = SendState::Pending;
        msgs[2].1.state = SendState::Failed { can_retry: true };
        msgs[3].1.editable = Editable::No;
        open.messages.extend(msgs);
        assert_eq!(open.cant_edit(1), None, "TDLib decides the rest");
        assert_eq!(open.cant_edit(2), Some("Wait until it's sent"));
        assert_eq!(open.cant_edit(3), Some("This message wasn't sent"));
        assert_eq!(open.cant_edit(4), Some("This message has no text to edit"));

        open.set_edited(1);
        assert!(open.messages[&1].edited);
    }

    /// A message whose content is `content`, as it arrives.
    fn msg_of(content: &MessageContent) -> Msg {
        let (_, mut msg) = page([1]).remove(0);
        msg.set_body(body(content));
        msg
    }

    /// The quote of `part` of the text `v` shows of `msg`.
    fn quote_of(msg: &Msg, part: &str) -> Option<tg::Quote> {
        let start = msg.source_text.find(part).expect("shown");
        msg.quote(start..start + part.len()).unwrap_or_default()
    }

    /// Why `msg`'s whole text can't be quoted.
    fn unquotable(msg: &Msg) -> String {
        msg.quote(0..msg.source_text.len()).expect_err("refused")
    }

    #[test]
    fn a_part_too_long_for_a_quote_or_no_text_of_telegrams_says_so() {
        let long = msg_of(&text_message(&"é".repeat(1025), Vec::new()));
        assert!(unquotable(&long).contains("1024"), "{}", unquotable(&long));
        assert!(long.quote(0.."é".len() * 1024).unwrap().is_some());
        let title = tg::plain("Trip packing".into());
        let checklist = MessageContent::MessageChecklist(types::MessageChecklist {
            list: types::Checklist {
                title: title.clone(),
                ..Default::default()
            },
        });
        // The question comes first, with no label before it.
        let poll = MessageContent::MessagePoll(types::MessagePoll {
            poll: types::Poll {
                id: 1,
                question: title,
                options: Vec::new(),
                total_voter_count: 0,
                recent_voter_ids: Vec::new(),
                is_anonymous: true,
                r#type: tdlib_rs::enums::PollType::Regular(types::PollTypeRegular::default()),
                open_period: 0,
                close_date: 0,
                is_closed: false,
            },
        });
        assert_eq!(msg_of(&poll).label, 0);
        for content in [checklist, poll] {
            let msg = msg_of(&content);
            assert!(msg.source_text.contains("Trip packing"), "v shows it");
            assert!(unquotable(&msg).contains("no quotes of that"));
        }
    }

    #[test]
    fn a_lone_emoji_is_quoted_with_the_custom_emoji_it_is() {
        let MessageContent::MessageSticker(m) =
            sticker(StickerFormat::Tgs, Some(ThumbnailFormat::Webp))
        else {
            unreachable!();
        };
        let mut custom = m.sticker.clone();
        custom.full_type = StickerFullType::CustomEmoji(types::StickerFullTypeCustomEmoji {
            custom_emoji_id: 42,
            needs_repainting: false,
        });
        let quoted = |sticker| {
            let msg = msg_of(&MessageContent::MessageAnimatedEmoji(
                types::MessageAnimatedEmoji {
                    animated_emoji: types::AnimatedEmoji {
                        sticker: Some(sticker),
                        sticker_width: 512,
                        sticker_height: 512,
                        fitzpatrick_type: 0,
                        sound: None,
                    },
                    emoji: "👍".into(),
                },
            ));
            let quote = quote_of(&msg, "👍").expect("quoted");
            assert_eq!((quote.text.text.as_str(), quote.position), ("👍", 0));
            quote.text.entities
        };
        assert_eq!(quoted(m.sticker), []);
        let emoji = TextEntityType::CustomEmoji(types::TextEntityTypeCustomEmoji {
            custom_emoji_id: 42,
        });
        assert_eq!(quoted(custom), [entity(0, 2, emoji)]);
    }

    #[test]
    fn a_reply_changed_here_is_still_to_save_after_its_message_is_edited() {
        let mut open = OpenChat::new(1);
        let was = msg_of(&text_message("meet at the old station", Vec::new()));
        open.reply = Some(Replied::quoting(9, &was, quote_of(&was, "old")));
        open.draft = open.written();
        // `r` on the same message, to answer it whole.
        open.reply = Some(Replied::new(9, &was));
        open.set_content(9, &text_message("meet there", Vec::new()));
        assert_ne!(open.written(), open.draft, "saved on leaving");
    }

    #[test]
    fn an_edit_reaches_the_quote_of_a_message_no_longer_loaded() {
        use TextEntityType as T;
        let mut open = OpenChat::new(1);
        let quoting = |open: &mut OpenChat| {
            let was = msg_of(&text_message("meet at the old station", Vec::new()));
            let quote = quote_of(&was, "old");
            assert!(quote.is_some());
            open.reply = Some(Replied::quoting(9, &was, quote));
            // As it was when the chat opened, and the composer not touched.
            open.draft = open.written();
        };
        quoting(&mut open);
        assert!(!open.messages.contains_key(&9));
        // Only its formatting changed: quoted as it is now, which Telegram asks.
        let bold = text_message("meet at the old station", vec![entity(12, 3, T::Bold)]);
        assert!(!open.set_content(9, &bold));
        let quote = open.reply.as_ref().unwrap().quote.as_ref().expect("kept");
        assert_eq!(quote.text.entities, [entity(0, 3, T::Bold)]);
        assert_eq!(open.written(), open.draft, "nothing to save");
        // Another message's edit is no matter.
        assert!(!open.set_content(8, &text_message("gone", Vec::new())));
        assert!(open.reply.as_ref().unwrap().quote.is_some());

        assert!(open.set_content(9, &text_message("meet there", Vec::new())));
        assert_eq!(open.reply.as_ref().unwrap().quote, None);
        assert_eq!(open.written(), open.draft, "nothing to save");
    }

    #[test]
    fn a_quote_is_the_text_telegram_has_at_its_utf16_position() {
        use TextEntityType as T;
        // A zero-width space the popup doesn't show, then letters of
        // several bytes and an emoji of two UTF-16 units before the quote.
        let text = "Chào\u{200B} bạn 👋, gặp ở ga cũ nhé";
        let entities = vec![
            entity(18, 4, T::Bold),
            entity(20, 5, T::Url),
            entity(26, 3, T::Italic),
        ];
        let msg = msg_of(&text_message(text, entities));
        assert_eq!(msg.source_text, "Chào bạn 👋, gặp ở ga cũ nhé");

        let quote = quote_of(&msg, " ga cũ ").expect("quoted");
        assert_eq!(quote.text.text, "ga cũ", "without the spaces at its ends");
        // C h à o ZWSP space b ạ n space 👋(2) , space g ặ p space ở space
        assert_eq!(quote.position, 20);
        let kept: Vec<_> = (quote.text.entities.iter())
            .map(|e| (e.offset, e.length, e.r#type.clone()))
            .collect();
        assert_eq!(kept, [(0, 2, T::Bold)], "only formatting a quote keeps");
    }

    #[test]
    fn a_captions_quote_counts_from_the_caption_not_its_label() {
        let content = MessageContent::MessageDocument(types::MessageDocument {
            document: types::Document {
                file_name: "a.pdf".into(),
                mime_type: "application/pdf".into(),
                minithumbnail: None,
                thumbnail: None,
                document: types::File::default(),
            },
            caption: tg::plain("bản đồ ga cũ".into()),
        });
        let msg = msg_of(&content);
        assert_eq!(msg.text, "[File: a.pdf] bản đồ ga cũ");
        let quote = quote_of(&msg, "ga cũ").expect("quoted");
        assert_eq!((quote.text.text.as_str(), quote.position), ("ga cũ", 7));
    }

    #[test]
    fn a_part_shown_otherwise_than_telegram_has_it_is_no_quote() {
        // The popup shows "gacũ"; Telegram's text has a character between.
        let msg = msg_of(&text_message("ga\u{2060}cũ nhé", Vec::new()));
        assert_eq!(quote_of(&msg, "gacũ"), None);
        assert!(quote_of(&msg, "cũ").is_some(), "after it is fine");
        assert_eq!(quote_of(&msg, " "), None, "nothing but spaces");
    }

    #[test]
    fn caption_links_line_up_after_a_label() {
        let caption = types::FormattedText {
            text: "see x.dev".into(),
            entities: vec![entity(4, 5, TextEntityType::Url)],
        };
        let content = MessageContent::MessageDocument(types::MessageDocument {
            document: types::Document {
                file_name: "a.pdf".into(),
                mime_type: "application/pdf".into(),
                minithumbnail: None,
                thumbnail: None,
                document: types::File::default(),
            },
            caption,
        });
        let body = body(&content);
        assert_eq!(body.text, "[File: a.pdf] see x.dev");
        assert_eq!(body.source_text, "see x.dev", "copies only the caption");
        let range = body.link_ranges[0].clone();
        assert_eq!(&body.text[range], "x.dev");
    }

    #[test]
    fn a_song_is_named_as_telegrams_apps_name_it() {
        let song = |performer: &str, title: &str, file_name: &str, caption: &str| {
            MessageContent::MessageAudio(types::MessageAudio {
                audio: types::Audio {
                    duration: 200,
                    title: title.into(),
                    performer: performer.into(),
                    file_name: file_name.into(),
                    mime_type: "audio/mpeg".into(),
                    album_cover_minithumbnail: None,
                    album_cover_thumbnail: None,
                    external_album_covers: Vec::new(),
                    audio: types::File::default(),
                },
                caption: types::FormattedText {
                    text: caption.into(),
                    entities: Vec::new(),
                },
            })
        };
        for (content, text) in [
            (
                song("Nina", "Feeling [Live] Good", "a.mp3", ""),
                "Nina – Feeling [Live] Good",
            ),
            (song("", "Feeling Good", "a.mp3", ""), "Feeling Good"),
            (song("Nina", "", "a.mp3", ""), "Nina"),
            (song("", "", "a.mp3", ""), "a.mp3"),
        ] {
            let body = body(&content);
            assert_eq!(body.text, format!("[Audio: {text}]"));
            assert_eq!(body.label, "[Audio: ".len(), "the name is the sender's");
            assert_eq!(body.file.unwrap().label, format!("Audio: {text}"));
        }
        assert_eq!(body(&song("", "", "", "hi")).text, "[Audio] hi");
        assert_eq!(
            body(&song("Nina", "Sun", "", "hi")).text,
            "[Audio: Nina – Sun] hi"
        );
    }

    pub fn text_message(text: &str, entities: Vec<types::TextEntity>) -> MessageContent {
        MessageContent::MessageText(types::MessageText {
            text: types::FormattedText {
                text: text.into(),
                entities,
            },
            link_preview: None,
            link_preview_options: None,
        })
    }

    /// The formatted parts of a body's text, with what each looks like.
    fn styled(body: &Body) -> Vec<(&str, Format)> {
        body.styles
            .iter()
            .map(|s| (&body.text[s.range.clone()], s.format))
            .collect()
    }

    #[test]
    fn nested_and_overlapping_formatting_is_cut_into_stretches() {
        use TextEntityType as T;
        // "🎉" is 2 UTF-16 units: "bold" starts at offset 3.
        let content = text_message(
            "🎉 bold both italic code",
            vec![
                entity(3, 9, T::Bold),
                entity(8, 11, T::Italic),
                entity(20, 4, T::Code),
                entity(0, 0, T::Strikethrough),
                entity(50, 4, T::Underline),
            ],
        );
        let body = body(&content);
        let bold = Format {
            bold: true,
            ..Format::default()
        };
        let italic = Format {
            italic: true,
            ..Format::default()
        };
        let code = Format {
            code: true,
            ..Format::default()
        };
        let both = Format {
            bold: true,
            italic: true,
            ..Format::default()
        };
        assert_eq!(
            styled(&body),
            [
                ("bold ", bold),
                ("both", both),
                (" italic", italic),
                ("code", code),
            ],
            "empty and out-of-range entities are skipped"
        );
        assert!(body.formatted);
    }

    #[test]
    fn caption_formatting_lines_up_after_a_label_and_expanded_tabs() {
        let caption = types::FormattedText {
            text: "a\tb bold".into(),
            entities: vec![entity(4, 4, TextEntityType::Bold)],
        };
        let content = MessageContent::MessageDocument(types::MessageDocument {
            document: types::Document {
                file_name: "a.pdf".into(),
                mime_type: "application/pdf".into(),
                minithumbnail: None,
                thumbnail: None,
                document: types::File::default(),
            },
            caption,
        });
        let body = body(&content);
        assert_eq!(body.text, "[File: a.pdf] a    b bold");
        assert_eq!(styled(&body)[0].0, "bold");
    }

    #[test]
    fn mentions_telegram_made_are_marked_and_lookalikes_are_not() {
        use TextEntityType as T;
        let to_bob = T::MentionName(types::TextEntityTypeMentionName { user_id: 5 });
        let content = text_message(
            "hi @alice, Bob and @ nobody",
            vec![entity(3, 6, T::Mention), entity(11, 3, to_bob)],
        );
        let mention = Format {
            mention: true,
            ..Format::default()
        };
        assert_eq!(
            styled(&body(&content)),
            [("@alice", mention), ("Bob", mention)]
        );
    }

    #[test]
    fn spoilers_stay_hidden_everywhere_but_the_bubble() {
        let content = text_message(
            "the butler did it",
            vec![entity(4, 6, TextEntityType::Spoiler)],
        );
        assert_eq!(
            crate::chats::content_text(&content, false),
            "the ⠿⠿⠿⠿⠿⠿ did it"
        );
        let body = body(&content);
        assert_eq!(
            body.text, "the butler did it",
            "the bubble blots it out itself"
        );

        let mut msg = page([1]).remove(0).1;
        (msg.text, msg.styles) = (body.text, body.styles);
        assert_eq!(msg.snippet(), "the ⠿⠿⠿⠿⠿⠿ did it");
        assert!(msg.hides_spoilers());
        msg.revealed = true;
        assert!(!msg.hides_spoilers());
        assert_eq!(msg.snippet(), "the ⠿⠿⠿⠿⠿⠿ did it", "snippets never reveal");

        // As wide as what it hides.
        let wide = text_message("答えは東京", vec![entity(3, 2, TextEntityType::Spoiler)]);
        assert_eq!(crate::chats::content_text(&wide, false), "答えは⠿⠿⠿⠿");
    }

    #[test]
    fn a_caption_or_title_shown_after_its_label_keeps_its_spoilers_and_links() {
        let words = types::FormattedText {
            text: "the butler did it at x.dev".into(),
            entities: vec![
                entity(4, 6, TextEntityType::Spoiler),
                entity(21, 5, TextEntityType::Url),
            ],
        };
        let contents = [
            MessageContent::MessagePaidMedia(types::MessagePaidMedia {
                caption: words.clone(),
                ..Default::default()
            }),
            MessageContent::MessageChecklist(types::MessageChecklist {
                list: types::Checklist {
                    title: words.clone(),
                    ..Default::default()
                },
            }),
        ];
        for content in contents {
            let body = body(&content);
            let mut msg = page([1]).remove(0).1;
            (msg.text, msg.styles) = (body.text, body.styles);
            assert!(
                msg.snippet().ends_with("the ⠿⠿⠿⠿⠿⠿ did it at x.dev"),
                "{}",
                msg.snippet()
            );
            assert!(msg.hides_spoilers());
            assert_eq!(body.links.len(), 1, "{content:?}");
        }
    }

    #[test]
    fn enter_shows_the_spoilers_of_the_whole_album() {
        let mut open = OpenChat::new(1);
        let mut msgs = page([1, 2, 3]);
        for (_, msg) in &mut msgs[..2] {
            msg.album = 7;
            msg.preview = Some(Preview {
                file_id: 1,
                width: 10,
                height: 10,
                thumbnail: None,
                look: Look::Photo,
            });
        }
        // The caption, with its spoiler, is on the first photo.
        msgs[0].1.styles = vec![Styled {
            range: 0..7,
            format: Format {
                spoiler: true,
                ..Format::default()
            },
        }];
        open.messages.extend(msgs);
        assert!(open.hides_spoilers(2));
        assert!(!open.hides_spoilers(3));
        assert!(open.reveal_spoilers(2), "from the other photo");
        assert!(open.messages[&1].revealed);
        assert!(!open.reveal_spoilers(2), "nothing left to show");
    }

    #[test]
    fn a_link_preview_shows_only_for_a_link_in_the_message() {
        let with_preview = |text: &str, preview_url: &str| {
            let start = text.find("https://").unwrap_or(0);
            let entities = if text.contains("https://") {
                let length = (text.len() - start) as i32;
                vec![entity(start as i32, length, TextEntityType::Url)]
            } else {
                Vec::new()
            };
            body(&MessageContent::MessageText(types::MessageText {
                text: types::FormattedText {
                    text: text.into(),
                    entities,
                },
                link_preview: Some(types::LinkPreview {
                    url: preview_url.into(),
                    display_url: preview_url.into(),
                    site_name: "Site".into(),
                    title: "Log in".into(),
                    description: types::FormattedText::default(),
                    author: String::new(),
                    r#type: LinkPreviewType::Unsupported,
                    has_large_media: false,
                    show_large_media: false,
                    show_media_above_description: false,
                    skip_confirmation: false,
                    show_above_text: false,
                    instant_view_version: 0,
                }),
                link_preview_options: None,
            }))
        };
        let shown = with_preview("see https://www.example.com/a", "https://example.com/a");
        assert_eq!(shown.card.map(|c| c.host).as_deref(), Some("example.com"));
        let elsewhere = with_preview(
            "sign in: https://paypa1-login.example/x",
            "https://www.paypal.com/signin",
        );
        assert!(
            elsewhere.card.is_none(),
            "it would vouch for the other link"
        );
        assert!(
            with_preview("no link here", "https://example.com")
                .card
                .is_none()
        );
        for (link, preview) in [
            (
                "https://github.com/evil/tool",
                "https://github.com/microsoft/vscode",
            ),
            (
                "https://video.example/watch?v=1",
                "https://video.example/watch?v=2",
            ),
            ("https://github.com/evil/tool", "https://github.com/"),
        ] {
            assert!(
                with_preview(link, preview).card.is_none(),
                "{preview} would vouch for {link}"
            );
        }
        for (link, preview) in [
            ("https://example.com", "http://www.example.com/"),
            ("https://example.com/a/#part", "https://example.com/a"),
            ("https://example.com/caf%c3%a9", "https://example.com/café"),
            ("https://EXAMPLE.com/A?b=1", "https://example.com/A?b=1"),
        ] {
            assert!(
                with_preview(link, preview).card.is_some(),
                "{preview} is {link}'s own page"
            );
        }
    }

    /// A page of plain messages with these ids.
    pub(crate) fn page(ids: impl IntoIterator<Item = i64>) -> Vec<(i64, Msg)> {
        ids.into_iter()
            .map(|id| {
                let msg = Msg {
                    sender: Sender::User(1),
                    outgoing: false,
                    date: 0,
                    text: format!("message {id}"),
                    label: 0,
                    source_text: format!("message {id}"),
                    quotable: Some(tg::plain(format!("message {id}"))),
                    preview: None,
                    file: None,
                    photo: None,
                    links: Vec::new(),
                    link_ranges: Vec::new(),
                    styles: Vec::new(),
                    revealed: false,
                    forwarded: None,
                    poll: None,
                    card: None,
                    state: SendState::Sent,
                    reply_to: None,
                    editable: Editable::Text,
                    formatted: false,
                    edited: false,
                    album: 0,
                    reactions: Vec::new(),
                    can_list_reactions: false,
                    comments: None,
                    channel_post: false,
                    keyboard: None,
                    via_bot: 0,
                    game: None,
                    pinned: false,
                    destruct: None,
                    hidden: None,
                    saveable: true,
                    voice: None,
                    video: None,
                    video_sticker: None,
                    service: None,
                    mention: false,
                    unread_reactions: false,
                    unplayed: false,
                    voice_or_video_note: false,
                    image_file: None,
                };
                (id, msg)
            })
            .collect()
    }

    fn ids(open: &OpenChat) -> Vec<i64> {
        open.messages.keys().copied().collect()
    }

    #[test]
    fn a_busy_chat_keeps_only_the_newest_messages_while_following_them() {
        let mut open = OpenChat::new(1);
        open.add_page(Page::Latest, page(0..10));
        for (id, msg) in page(10..MAX_FOLLOWED as i64 + 50) {
            open.add_new(id, msg);
        }
        assert_eq!(open.messages.len(), MAX_FOLLOWED);
        assert_eq!(open.newest_id(), Some(MAX_FOLLOWED as i64 + 49));
        assert!(
            !open.all_loaded,
            "the dropped ones load again on scrolling up"
        );

        // Reading further up, nothing goes, up to a point.
        open.selected = open.oldest_id();
        for (id, msg) in page(5000..5010) {
            open.add_new(id, msg);
        }
        assert_eq!(open.messages.len(), MAX_FOLLOWED + 10);
        for (id, msg) in page(6000..6000 + MAX_LOADED as i64) {
            open.add_new(id, msg);
        }
        assert_eq!(open.messages.len(), MAX_LOADED, "then new ones wait");
        assert!(!open.at_newest, "and load again on the way down");
        assert_eq!(open.selected, open.oldest_id(), "the cursor stays put");
    }

    #[test]
    fn what_replies_answer_is_forgotten_with_the_replies() {
        let mut open = OpenChat::new(1);
        open.add_page(Page::Latest, page(0..10));
        open.set_replied(3, None);
        open.set_replied(4, None);
        for (id, msg) in page(10..MAX_FOLLOWED as i64 + 50) {
            open.add_new(id, msg);
        }
        assert!(open.replied.is_empty(), "replies 3 and 4 were unloaded");
    }

    #[test]
    fn jumping_to_an_old_message_loads_around_it() {
        let mut open = OpenChat::new(1);
        open.add_page(Page::Latest, page(90..100));
        assert!(open.at_newest);

        open.add_page(Page::Around(20), page(15..26));
        assert_eq!(
            ids(&open),
            (15..26).collect::<Vec<_>>(),
            "replaces the rest"
        );
        assert_eq!(open.selected, Some(20));
        assert!(!open.at_newest);

        // At the end of what's loaded, the cursor stays put instead of following.
        open.move_cursor(isize::MAX);
        assert_eq!(open.selected, Some(25));

        open.add_page(Page::Newer(25), page(25..40));
        assert!(!open.at_newest, "more came, there may be more still");
        open.add_page(Page::Newer(39), page(39..40));
        assert!(open.at_newest, "nothing newer: caught up");
        open.move_cursor(isize::MAX);
        assert_eq!(open.selected, None, "follows new messages again");
    }

    #[test]
    fn a_jump_to_a_deleted_message_lands_next_to_it() {
        let mut open = OpenChat::new(1);
        open.add_page(Page::Around(20), page([17, 18, 22, 23]));
        assert_eq!(open.selected, Some(18));
        open.add_page(Page::Around(5), page([8, 9]));
        assert_eq!(open.selected, Some(8));
    }

    #[test]
    fn older_pages_tell_when_the_start_is_reached() {
        let mut open = OpenChat::new(1);
        open.add_page(Page::Latest, page(50..60));
        open.add_page(Page::Older(50), page(40..50));
        assert!(!open.all_loaded);
        // TDLib may repeat the message it started from.
        open.add_page(Page::Older(40), page([40]));
        assert!(open.all_loaded);
    }

    #[test]
    fn the_latest_page_keeps_messages_that_arrived_meanwhile() {
        let mut open = OpenChat::new(1);
        // Stale messages from an old stretch, plus one that just arrived.
        open.messages.extend(page([3, 4, 101]));
        open.add_page(Page::Latest, page(90..100));
        assert_eq!(ids(&open), (90..100).chain([101]).collect::<Vec<_>>());
    }

    #[test]
    fn snippets_put_a_message_on_one_line_or_name_what_it_holds() {
        let mut msgs = page([1]);
        let msg = &mut msgs[0].1;
        msg.text = "first line\n\nsecond\tline ".into();
        assert_eq!(msg.snippet(), "first line second line");

        msg.text = String::new();
        msg.file = Some(MediaFile {
            id: 3,
            label: "Photo".into(),
            photo: true,
            downloaded: false,
        });
        assert_eq!(msg.snippet(), "Photo", "a photo without a caption");
    }

    #[test]
    fn uploads_count_up_to_99_percent_until_the_message_is_sent() {
        let mut open = OpenChat::new(1);
        let mut msg = page([1]).remove(0).1;
        msg.file = Some(MediaFile {
            id: 5,
            label: "File: map.pdf".into(),
            photo: false,
            downloaded: false,
        });
        let mut file = types::File {
            id: 5,
            size: 2000,
            ..Default::default()
        };
        file.remote.is_uploading_active = true;
        file.remote.uploaded_size = 500;
        open.set_upload(&file);
        assert_eq!(open.upload_progress(&msg), Some(25));
        file.remote.uploaded_size = 2000;
        open.set_upload(&file);
        assert_eq!(open.upload_progress(&msg), Some(99));
        file.remote.is_uploading_active = false;
        file.remote.is_uploading_completed = true;
        open.set_upload(&file);
        assert_eq!(open.upload_progress(&msg), None);
    }

    #[test]
    fn e_in_an_album_edits_the_photo_with_the_caption() {
        let mut open = OpenChat::new(1);
        open.messages = page([1, 2, 3, 4]).into_iter().collect();
        for (id, caption) in [(1, "the view"), (2, ""), (3, "")] {
            let msg = open.messages.get_mut(&id).unwrap();
            msg.album = 9;
            msg.source_text = caption.into();
            msg.preview = Some(Preview {
                file_id: id as i32,
                width: 10,
                height: 10,
                thumbnail: None,
                look: Look::Photo,
            });
        }
        open.messages.get_mut(&4).unwrap().source_text = "after".into();
        open.selected = Some(3);
        assert_eq!(open.edit_target(), Some(1));
        open.selected = Some(4);
        assert_eq!(open.edit_target(), Some(4), "not in the album");
        open.messages.get_mut(&2).unwrap().source_text = "second caption".into();
        open.selected = Some(3);
        assert_eq!(open.edit_target(), Some(3), "with two captions, its own");

        // Files in an album are each their own bubble, with their own caption.
        open.messages.get_mut(&2).unwrap().source_text = String::new();
        for id in [1, 2, 3] {
            open.messages.get_mut(&id).unwrap().preview = None;
        }
        open.selected = Some(2);
        assert_eq!(open.edit_target(), Some(2), "not file 1's caption");
    }

    #[test]
    fn r_in_an_album_reacts_where_it_already_has_reactions_else_on_its_first_photo() {
        let mut open = OpenChat::new(1);
        open.messages = page([1, 2, 3, 4]).into_iter().collect();
        for id in [1, 2, 3] {
            let msg = open.messages.get_mut(&id).unwrap();
            msg.album = 9;
            msg.preview = Some(Preview {
                file_id: id as i32,
                width: 10,
                height: 10,
                thumbnail: None,
                look: Look::Photo,
            });
        }
        open.selected = Some(3);
        assert_eq!(open.react_target(), Some(1));
        let heart = Reaction {
            kind: ReactionKind::Emoji("❤".into()),
            count: 1,
            chosen: false,
        };
        open.messages.get_mut(&2).unwrap().reactions = vec![heart];
        assert_eq!(open.react_target(), Some(2));
        open.selected = Some(4);
        assert_eq!(open.react_target(), Some(4), "not in the album");

        // X takes back yours from any photo of the album, not others'.
        let mine = |emoji: &str| Reaction {
            kind: ReactionKind::Emoji(emoji.into()),
            count: 2,
            chosen: true,
        };
        open.messages.get_mut(&1).unwrap().reactions = vec![mine("👍")];
        open.messages.get_mut(&3).unwrap().reactions = vec![
            mine("🔥"),
            Reaction {
                kind: ReactionKind::Paid,
                count: 1,
                chosen: true,
            },
        ];
        assert!(open.your_reactions().is_empty(), "nothing of yours on 4");
        open.selected = Some(2);
        assert_eq!(
            open.your_reactions(),
            [
                (1, ReactionKind::Emoji("👍".into())),
                (3, ReactionKind::Emoji("🔥".into())),
            ]
        );
        // The R popup sees them too, wherever it reacts: picking 🔥 on photo 2
        // takes it back from photo 3 rather than adding a second one.
        assert_eq!(
            open.your_emoji(2),
            [(1, "👍".to_string()), (3, "🔥".to_string())]
        );

        let info = types::MessageInteractionInfo {
            view_count: 0,
            forward_count: 0,
            reply_info: None,
            reactions: None,
        };
        open.set_reactions(2, Some(&info));
        assert!(open.messages[&2].reactions.is_empty());
    }

    #[test]
    fn a_channel_post_that_came_without_its_comment_count_takes_a_later_one() {
        let mut open = OpenChat::new(-100);
        open.messages = page([1, 2]).into_iter().collect();
        open.messages.get_mut(&1).unwrap().channel_post = true;
        let info = types::MessageInteractionInfo {
            view_count: 0,
            forward_count: 0,
            reply_info: Some(types::MessageReplyInfo {
                reply_count: 4,
                ..Default::default()
            }),
            reactions: None,
        };
        open.set_reactions(1, Some(&info));
        open.set_reactions(2, Some(&info));
        assert_eq!(open.messages[&1].comments, Some(4));
        assert_eq!(open.messages[&2].comments, None, "not a channel's post");
        // Its channel unlinked the group: it takes none any more.
        let info = types::MessageInteractionInfo {
            reply_info: None,
            ..info
        };
        open.set_reactions(1, Some(&info));
        assert_eq!(open.messages[&1].comments, None);
    }

    #[test]
    fn g_r_in_an_album_lists_every_photo_with_reactions() {
        let mut open = OpenChat::new(1);
        open.messages = page([1, 2, 3, 4]).into_iter().collect();
        for id in [1, 2, 3] {
            let msg = open.messages.get_mut(&id).unwrap();
            msg.album = 9;
            msg.preview = Some(Preview {
                file_id: id as i32,
                width: 10,
                height: 10,
                thumbnail: None,
                look: Look::Photo,
            });
        }
        let none = Err("No reactions on this message");
        assert_eq!(open.reactions_to_list(2), none);
        let heart = Reaction {
            kind: ReactionKind::Emoji("❤".into()),
            count: 1,
            chosen: false,
        };
        for id in [1, 3] {
            let msg = open.messages.get_mut(&id).unwrap();
            (msg.reactions, msg.can_list_reactions) = (vec![heart.clone()], true);
        }
        assert_eq!(
            open.reactions_to_list(2),
            Ok(vec![(1, vec![heart.clone()]), (3, vec![heart])]),
            "from a photo that has none, as the bubble adds them all up"
        );
        assert_eq!(open.reactions_to_list(4), none, "not in the album");
        open.messages.get_mut(&3).unwrap().can_list_reactions = false;
        assert_eq!(
            open.reactions_to_list(2),
            Err("Telegram doesn't show who reacted here")
        );
        // Paid ones are the stars someone sent, which TDLib doesn't list.
        let msg = open.messages.get_mut(&3).unwrap();
        msg.reactions = vec![Reaction {
            kind: ReactionKind::Paid,
            count: 5,
            chosen: false,
        }];
        msg.can_list_reactions = true;
        assert_eq!(
            open.reactions_to_list(2).map(|parts| parts.len()),
            Ok(1),
            "photo 1's"
        );
        open.messages.get_mut(&1).unwrap().reactions.clear();
        assert_eq!(
            open.reactions_to_list(2),
            Err("Telegram doesn't list who sent stars"),
            "only stars are left"
        );
    }

    /// A chat whose newest message, 3, is a photo shown only while open,
    /// lasting `after` seconds once opened (0 for view once).
    fn voice_note(mime: &str, caption: &str) -> MessageContent {
        MessageContent::MessageVoiceNote(types::MessageVoiceNote {
            voice_note: types::VoiceNote {
                duration: 7,
                mime_type: mime.into(),
                ..Default::default()
            },
            caption: types::FormattedText {
                text: caption.into(),
                entities: Vec::new(),
            },
            is_listened: false,
        })
    }

    #[test]
    fn a_voice_message_tuigram_plays_has_a_waveform_and_others_open_elsewhere() {
        let ogg = body(&voice_note("audio/ogg", "hey"));
        assert_eq!(ogg.text, "hey", "the waveform says what it is");
        let voice = ogg.voice.expect("played here");
        assert_eq!((voice.duration, voice.listened), (7, false));
        assert!(ogg.file.is_some(), "y still copies it");

        let mp3 = body(&voice_note("audio/mpeg", "hey"));
        assert!(mp3.voice.is_none());
        assert_eq!(mp3.text, "[Voice message] hey");
        assert!(mp3.file.is_some(), "opened in another app");
    }

    #[test]
    fn who_saw_a_voice_message_is_who_played_it_whatever_its_format() {
        assert!(body(&voice_note("audio/ogg", "")).voice_or_video_note);
        assert!(
            body(&voice_note("audio/mpeg", "")).voice_or_video_note,
            "one another app plays"
        );
        assert!(
            !body(&video(ThumbnailFormat::Jpeg, "")).voice_or_video_note,
            "a video is seen"
        );
    }

    #[test]
    fn only_someone_elses_voice_message_played_for_the_first_time_tells_them() {
        let mut open = OpenChat::new(1);
        open.add_page(Page::Latest, page([1, 2, 3, 4]));
        for (id, msg) in &mut open.messages {
            let mut voice = body(&voice_note("audio/ogg", "")).voice.unwrap();
            voice.listened = *id == 4;
            msg.voice = Some(voice);
        }
        open.messages.get_mut(&2).unwrap().outgoing = true;
        open.messages.get_mut(&3).unwrap().state = SendState::Pending;
        assert!(open.tells(1), "theirs, sent, not played");
        assert!(!open.tells(2), "yours");
        assert!(!open.tells(3), "not sent yet");
        assert!(!open.tells(4), "played before");
        assert!(!open.tells(9), "not loaded");
        // Played, here or on your phone: once is enough.
        open.set_opened(1);
        assert!(!open.tells(1));
    }

    fn chat_with_secret_photo(after: i32) -> OpenChat {
        let mut open = OpenChat::new(1);
        open.add_page(Page::Latest, page([1, 2]));
        open.messages.insert(3, test_secret_photo(after));
        open
    }

    #[test]
    fn a_photo_shown_only_while_open_is_covered_until_enter_and_once_the_cursor_leaves() {
        let mut open = chat_with_secret_photo(10);
        let photo = &open.messages[&3];
        assert_eq!(photo.text, "[Photo · Enter to view]\nfor you");
        assert!(photo.preview.is_none() && photo.file.is_none());
        assert_eq!(photo.snippet(), "[Photo · Enter to view] for you");

        assert!(open.uncover(3), "Enter on the newest message");
        let photo = &open.messages[&3];
        assert_eq!(photo.text, "for you");
        assert_eq!(photo.preview.as_ref().map(|p| p.file_id), Some(20));
        assert!(photo.file.is_none(), "not handed to an app that keeps it");
        assert!(photo.photo.is_none(), "nor to the viewer");
        assert!(!open.uncover(3), "already open");

        open.cover_unless_viewed(true);
        assert!(open.messages[&3].preview.is_some(), "still on it");
        open.selected = Some(2);
        open.cover_unless_viewed(true);
        assert!(open.messages[&3].preview.is_none(), "covered again");
        assert_eq!(open.viewing, None);
        assert!(open.uncover(3), "Enter opens it again while it lasts");
        open.cover_unless_viewed(false);
        assert!(
            open.messages[&3].preview.is_none(),
            "looking away covers it"
        );
    }

    #[test]
    fn a_view_once_photo_stays_on_screen_after_it_expires_until_the_cursor_leaves() {
        let mut open = chat_with_secret_photo(0);
        open.uncover(3);
        // TDLib expires it as soon as it's opened.
        open.set_content(3, &MessageContent::MessageExpiredPhoto);
        assert!(open.messages[&3].preview.is_some(), "still on screen");
        open.cover_unless_viewed(false);
        let photo = &open.messages[&3];
        assert_eq!(photo.text, "[Photo expired]");
        assert!(photo.preview.is_none() && photo.hidden.is_none());
        assert!(!open.uncover(3), "gone for good");

        // One with a timer goes when it runs out, open or not.
        let mut open = chat_with_secret_photo(10);
        open.uncover(3);
        open.set_content(3, &MessageContent::MessageExpiredPhoto);
        assert_eq!(open.messages[&3].text, "[Photo expired]");
        assert_eq!(open.viewing, None);
    }

    #[test]
    fn a_new_copy_of_an_open_photo_comes_covered_and_enter_opens_it_again() {
        let mut open = chat_with_secret_photo(10);
        open.uncover(3);
        open.add_page(Page::Newer(2), vec![(3, test_secret_photo(10))]);
        assert_eq!(open.viewing, None, "the copy is covered");
        assert!(open.uncover(3));
        assert!(open.messages[&3].preview.is_some(), "and stays open");
        assert_eq!(open.viewing, Some(3));
    }

    #[test]
    fn videos_shown_only_while_open_are_left_to_the_phone() {
        let mut content = video(ThumbnailFormat::Jpeg, "watch");
        if let MessageContent::MessageVideo(video) = &mut content {
            video.is_secret = true;
        }
        let body = body(&content);
        assert_eq!(body.text, format!("[Video · {ON_PHONE}]\nwatch"));
        assert!(body.preview.is_none() && body.file.is_none() && body.hidden.is_none());
    }

    #[test]
    fn a_secret_chat_opens_at_its_first_unread_message() {
        let mut open = OpenChat::new(1);
        open.unread_after = Some(5);
        open.add_page(Page::Latest, page(4..=9));
        open.go_to_unread();
        assert_eq!(open.selected, Some(6));
        assert_eq!(open.unread_after, None);

        // Only the newest is unread: it's on screen, following new ones.
        let mut open = OpenChat::new(1);
        open.unread_after = Some(8);
        open.add_page(Page::Latest, page(4..=9));
        open.go_to_unread();
        assert_eq!(open.selected, None);

        // Not loaded back that far yet: the oldest loaded, until it is.
        let mut open = OpenChat::new(1);
        open.unread_after = Some(2);
        open.add_page(Page::Latest, page(6..=9));
        open.go_to_unread();
        assert_eq!(open.selected, Some(6));
        assert_eq!(open.unread_after, Some(2));
        open.add_page(Page::Older(6), page(1..=5));
        open.go_to_unread();
        assert_eq!(open.selected, Some(3));
        assert_eq!(open.unread_after, None);
    }

    #[test]
    fn the_first_unread_message_is_the_first_from_someone_else_once_loaded_back_to_it() {
        let mut open = OpenChat::new(1);
        open.add_page(Page::Latest, page(6..=9));
        open.messages.get_mut(&7).unwrap().outgoing = true;
        assert_eq!(open.first_unread(6), Some(8), "not your own");
        assert_eq!(open.first_unread(3), None, "maybe older still");
        assert!(!open.unread_loaded(3));
        assert!(open.unread_loaded(6));

        // `gu` loads the messages around it, and goes to it once they're in.
        open.unread_after = Some(3);
        open.add_page(Page::Around(3), page(1..=5));
        open.go_to_unread();
        assert_eq!(open.selected, Some(4));
        assert_eq!(open.unread_after, None);
        assert!(!open.at_newest);
    }

    #[test]
    fn a_chat_with_unread_messages_opens_at_the_first_and_knows_when_it_reaches_the_newest() {
        let mut open = OpenChat::new(1);
        assert_eq!(open.first_page(), Page::Latest);
        open.unread_after = Some(0);
        assert_eq!(open.first_page(), Page::Around(1), "nothing read yet");
        open.unread_after = Some(5);
        assert_eq!(open.first_page(), Page::Around(5));

        // The page around it reaches the newest message: new ones join it,
        // and the cursor waits on the first unread one.
        open.add_page(Page::Around(5), page(1..=9));
        assert!(!open.at_newest);
        open.reached(12);
        assert!(!open.at_newest, "not that far");
        open.reached(0);
        assert!(!open.at_newest, "nor when the newest isn't known");
        open.reached(9);
        assert!(open.at_newest);
        open.go_to_unread();
        assert_eq!(open.selected, Some(6));

        // Only the newest unread: it's on screen, followed, read at once.
        let mut open = OpenChat::new(1);
        open.unread_after = Some(8);
        open.add_page(Page::Around(8), page(1..=9));
        open.reached(9);
        open.go_to_unread();
        assert_eq!(open.selected, None);
    }

    #[test]
    fn deleting_the_message_under_the_cursor_moves_it_to_the_next_not_the_newest() {
        let mut open = OpenChat::new(1);
        open.add_page(Page::Latest, page(1..=5));
        open.selected = Some(3);
        open.remove(&[3, 4]);
        assert_eq!(
            open.selected,
            Some(5),
            "following the newest would read them"
        );
        open.remove(&[5]);
        assert_eq!(open.selected, Some(2), "else the one before");
        open.selected = None;
        open.remove(&[2]);
        assert_eq!(open.selected, None, "following stays following");
    }

    #[test]
    fn a_chat_opened_at_unread_follows_nothing_until_a_page_reaches_the_newest() {
        let mut open = OpenChat::new(1);
        open.open_at_unread(5);
        assert!(!open.at_newest, "what arrives meanwhile isn't taken");
        assert_eq!((open.unread_line, open.unread_after), (Some(5), Some(5)));
        assert_eq!(open.first_page(), Page::Around(5));
    }

    #[test]
    fn self_destruct_timers_start_once_read_and_short_ones_on_media_once_opened() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let mut open = OpenChat::new(1);
        open.add_page(Page::Latest, page([1, 2, 3, 4]));
        for (id, outgoing, on_open) in [
            (1, false, false),
            (2, true, false),
            (3, false, true),
            (4, false, false),
        ] {
            let msg = open.messages.get_mut(&id).unwrap();
            msg.outgoing = outgoing;
            msg.destruct = Some(Destruct {
                after: 30,
                on_open,
                ends: None,
            });
        }
        let started = |open: &OpenChat| -> Vec<i64> {
            open.messages
                .iter()
                .filter(|(_, m)| m.destruct.is_some_and(|d| d.ends.is_some()))
                .map(|(&id, _)| id)
                .collect()
        };
        assert_eq!(open.next_tick(now), None, "nothing counts down yet");
        // You read up to 3.
        open.start_timers(false, 3, now);
        assert_eq!(
            started(&open),
            [1],
            "not yours, nor a voice message not played"
        );
        // They read yours.
        open.start_timers(true, 4, now);
        assert_eq!(started(&open), [1, 2]);
        // It was played.
        open.start_timer(3, now);
        assert_eq!(started(&open), [1, 2, 3]);
        assert_eq!(open.next_tick(now), Some(Duration::from_secs(1)));
    }

    #[test]
    fn ctrl_z_takes_back_only_the_files_the_paste_attached() {
        let file = |name: &str| Attachment {
            path: name.into(),
            name: name.into(),
            size: 1,
            kind: crate::attach::Kind::File,
            identity: Default::default(),
            image_id: 0,
        };
        let mut open = OpenChat::new(1);
        open.attachments = vec![file("chosen.pdf"), file("a.txt"), file("b.txt")];
        open.dropped = Some(Dropped {
            text: "/tmp/a.txt /tmp/b.txt".into(),
            count: 2,
        });
        assert_eq!(open.undo_drop().as_deref(), Some("/tmp/a.txt /tmp/b.txt"));
        let names: Vec<&str> = open.attachments.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["chosen.pdf"], "the file attached before stays");
        assert_eq!(open.undo_drop(), None, "only once");
    }

    #[test]
    fn deleting_the_message_being_replied_to_ends_the_reply() {
        let mut open = OpenChat::new(1);
        open.add_page(Page::Latest, page(1..5));
        open.reply = Some(Replied::new(3, &open.messages[&3]));
        assert_eq!(open.reply.as_ref().unwrap().snippet, "message 3");

        open.remove(&[2]);
        assert!(open.reply.is_some(), "another message went");
        open.remove(&[3]);
        assert!(open.reply.is_none());
    }

    #[test]
    fn replied_messages_that_arent_loaded_are_asked_for_once() {
        let mut open = OpenChat::new(1);
        let mut messages = page(10..15);
        let mut reply = |at: usize, message_id| {
            messages[at].1.reply_to = Some(ReplyTo {
                message_id,
                quote: None,
            })
        };
        reply(1, Some(10)); // 11 answers 10, which is loaded
        reply(2, Some(3)); // 12 answers an older message
        reply(3, None); // 13 answers a message in another chat
        open.add_page(Page::Latest, messages);

        assert_eq!(open.missing_replied(), [12, 13]);
        assert!(open.missing_replied().is_empty(), "already asked");

        open.set_replied(12, None);
        assert!(matches!(open.replied[&12], Fetched::Missing));

        // Once it's gone from the loaded messages, it has to be asked for.
        open.remove(&[10]);
        assert_eq!(open.missing_replied(), [11]);
    }

    #[test]
    fn gd_goes_from_a_reply_to_the_message_it_answers() {
        let mut open = OpenChat::new(1);
        let mut messages = page(10..15);
        let mut reply = |at: usize, message_id| {
            messages[at].1.reply_to = Some(ReplyTo {
                message_id,
                quote: None,
            })
        };
        reply(1, Some(10));
        reply(2, Some(3)); // not loaded
        reply(3, None); // in another chat
        reply(4, Some(4)); // the newest, answering a deleted message
        open.add_page(Page::Latest, messages);
        open.replied.insert(14, Fetched::Missing);

        let from = |open: &mut OpenChat, id| {
            open.selected = Some(id);
            open.replied_jump()
        };
        assert_eq!(from(&mut open, 11), Ok((11, 10)));
        assert_eq!(from(&mut open, 12), Ok((12, 3)), "loads around it");
        assert_eq!(
            from(&mut open, 13),
            Err("It answers a message in another chat")
        );
        assert_eq!(from(&mut open, 10), Err("Not a reply"));
        open.selected = None;
        assert_eq!(
            open.replied_jump(),
            Err("The message it answers was deleted"),
            "no selection means the newest"
        );
    }

    #[test]
    fn pinning_keeps_the_list_newest_first_and_marks_the_message() {
        let mut open = OpenChat::new(1);
        open.add_page(Page::Latest, page(1..=6));
        let ids = |open: &OpenChat| open.pinned.iter().map(|p| p.id).collect::<Vec<_>>();
        for id in [2, 5, 3] {
            open.set_pinned(id, true);
        }
        assert_eq!(ids(&open), [5, 3, 2]);
        assert!(open.messages[&3].pinned);
        assert_eq!(open.pinned[1].snippet, "message 3");

        open.set_pinned(3, false);
        assert_eq!(ids(&open), [5, 2]);
        assert!(!open.messages[&3].pinned);
        open.remove(&[5]);
        assert_eq!(ids(&open), [2], "deleted, so no longer pinned");
        // Not loaded: asking TDLib again brings it.
        open.set_pinned(99, true);
        assert_eq!(ids(&open), [2]);
    }

    #[test]
    fn durations_read_like_a_clock() {
        assert_eq!(duration(5), "0:05");
        assert_eq!(duration(65), "1:05");
        assert_eq!(duration(3725), "1:02:05");
    }

    /// A layout where every loaded message is `lines` lines tall, in a
    /// pane `height` lines high.
    fn layout(open: &mut OpenChat, lines: usize, height: usize) {
        let mut spans = Vec::new();
        let mut start = 0;
        for &id in open.messages.keys() {
            spans.push((id, start, start + lines));
            start += lines;
        }
        open.layout = Some(LineLayout { spans, height });
    }

    #[test]
    fn the_wheel_scrolls_lines_with_the_cursor_staying_on_screen() {
        let mut open = OpenChat::new(1);
        open.add_page(Page::Latest, page(0..20));
        // 20 messages of 3 lines each in a pane 10 lines high.
        layout(&mut open, 3, 10);
        // Following at the bottom: a turn up leaves following, and the
        // cursor goes to the newest message still whole on screen.
        assert!(open.selected.is_none());
        assert_eq!(open.scroll_lines(-3), Some((15, 18)));
        // 47 = 50 (the bottom) - 3: two lines into message 15 (45..48).
        assert_eq!(open.scroll.map(|a| (a.msg_id, a.offset)), Some((15, 2)));
        // The window holds 47..57: messages 16, 17 and 18 whole; scrolling
        // up, the cursor is on the lowest of them.
        assert_eq!(open.selected, Some(18));

        // Another turn: the cursor moves up only as much as it has to.
        assert_eq!(open.scroll_lines(-3), Some((14, 17)));
        assert_eq!(open.scroll.map(|a| (a.msg_id, a.offset)), Some((14, 2)));
        assert_eq!(open.selected, Some(17));

        // Back down: the cursor stays while it's whole on screen, and at
        // the bottom the view follows new messages again.
        assert_eq!(open.scroll_lines(3), Some((15, 18)));
        assert_eq!(open.selected, Some(17));
        assert_eq!(open.scroll_lines(3), Some((16, 19)));
        assert_eq!(open.selected, None, "follows new messages again");
    }

    #[test]
    fn the_wheel_stops_at_the_top_and_the_bottom() {
        let mut open = OpenChat::new(1);
        open.add_page(Page::Latest, page(0..20));
        layout(&mut open, 3, 10);
        // Up to the oldest message, then no further.
        while open.scroll_lines(-3).map(|(top, _)| top) != Some(0) {}
        assert_eq!(open.scroll_lines(-3), Some((0, 3)));
        assert_eq!(open.scroll.map(|a| (a.msg_id, a.offset)), Some((0, 0)));
        assert_eq!(open.scroll_lines(-3), Some((0, 3)), "clamped at the top");
        assert_eq!(open.scroll.map(|a| (a.msg_id, a.offset)), Some((0, 0)));

        // Back at the bottom it follows again, and goes no further.
        while open.selected.is_some() {
            open.scroll_lines(3);
        }
        let bottom = open.scroll.map(|a| (a.msg_id, a.offset));
        open.scroll_lines(3);
        assert_eq!(
            open.scroll.map(|a| (a.msg_id, a.offset)),
            bottom,
            "clamped at the bottom"
        );
        assert!(open.selected.is_none());
    }

    #[test]
    fn where_the_view_cant_scroll_the_wheel_moves_the_cursor_a_message() {
        let mut open = OpenChat::new(1);
        open.add_page(Page::Latest, page(0..5));
        // All five fit.
        layout(&mut open, 3, 20);
        open.selected = Some(2);
        open.scroll_lines(-3);
        assert_eq!(open.selected, Some(1), "up, not to the newest");
        open.scroll_lines(-3);
        open.scroll_lines(-3);
        assert_eq!(open.selected, Some(0), "no further than the oldest");
        for _ in 0..3 {
            open.scroll_lines(3);
        }
        assert_eq!(open.selected, Some(3));
        open.scroll_lines(3);
        assert_eq!(open.selected, None, "on the newest, following");

        // At the top of a longer history, the same.
        let mut open = OpenChat::new(1);
        open.add_page(Page::Latest, page(0..20));
        layout(&mut open, 3, 10);
        while open.scroll_lines(-3).map(|(top, _)| top) != Some(0) {}
        let cursor = open.selected.unwrap();
        open.scroll_lines(-3);
        assert_eq!(open.selected, Some(cursor - 1));
    }

    #[test]
    fn the_wheel_scrolls_part_way_through_a_message_taller_than_the_pane() {
        let mut open = OpenChat::new(1);
        open.add_page(Page::Latest, page(0..2));
        // A message taller than the pane, and one after it.
        open.layout = Some(LineLayout {
            spans: vec![(0, 0, 30), (1, 30, 33)],
            height: 10,
        });
        // The bottom, 23, is part way down the tall message: a turn up
        // scrolls out of following, into it.
        assert_eq!(open.scroll_lines(-3), Some((0, 0)));
        assert_eq!(open.scroll.map(|a| (a.msg_id, a.offset)), Some((0, 20)));
        assert_eq!(open.selected, Some(0));
        // Up through it to its top.
        assert_eq!(open.scroll_lines(-20), Some((0, 0)));
        assert_eq!(open.scroll.map(|a| (a.msg_id, a.offset)), Some((0, 0)));
        assert_eq!(open.selected, Some(0), "nothing older to move to");
        // Back down through it…
        assert_eq!(open.scroll_lines(20), Some((0, 0)));
        assert_eq!(open.scroll.map(|a| (a.msg_id, a.offset)), Some((0, 20)));
        assert_eq!(open.selected, Some(0), "still inside it");
        // …to following at the bottom.
        assert_eq!(open.scroll_lines(3), Some((0, 1)));
        assert_eq!(open.selected, None, "follows new messages again");
    }
}

//! A lone emoji drawn big where Telegram's sticker for it can't be drawn:
//! an emoji it has no animation of (🫀), which its apps draw big from the
//! emoji pictures they ship, one in a skin tone, whose sticker they recolor,
//! and a die, whose stickers are animations of the throw. A die that landed
//! shows the face it rolled ([`crate::dice`]); the others come from the
//! computer's own color emoji font.
//!
//! The font is Apple Color Emoji on macOS, else the color font fontconfig
//! gives for `emoji` (Noto Color Emoji), drawn from the PNG it keeps of each
//! emoji (its `sbix` or `CBDT` table). A font that draws emoji as shapes, as
//! Windows' does, isn't used, and there they stay text.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use rustybuzz::ttf_parser::{GlyphId, RasterGlyphImage, RasterImageFormat};

use crate::messages::{Look, Preview};

/// Pictures made here, not downloaded, are numbered from here up: the
/// font's glyphs, a glyph each, then a die's six faces. Below TDLib's file
/// ids, which are above 0, and attachments', which count down from -1.
const GLYPHS: i32 = i32::MIN;
const FACES: i32 = GLYPHS + 65_536;

/// The side a picture says it has: as big as Telegram's animated emoji, so
/// it takes as many cells as theirs. The font's are smaller, scaled up.
pub const SIDE: u32 = 512;

pub struct Font {
    face: rustybuzz::Face<'static>,
}

static FONT: OnceLock<Option<Font>> = OnceLock::new();

/// The emoji font, looked for once, the first time: [`crate::app::App::run`]
/// asks on a thread of its own as it starts, since on Linux fontconfig is
/// asked. Waits for that answer, so the UI thread takes [`font_if_known`].
pub fn font() -> Option<&'static Font> {
    FONT.get_or_init(|| {
        let (path, index) = font_path()?;
        Font::open(&path, index)
    })
    .as_ref()
}

/// [`font`] without waiting for it: `None` until it's found. In tests, only
/// on a thread that asked for it ([`tests::with_font`]), so the others draw
/// lone emoji as text whatever fonts the computer has.
pub fn font_if_known() -> Option<&'static Font> {
    #[cfg(test)]
    if !tests::WANTED.with(std::cell::Cell::get) {
        return None;
    }
    FONT.get().and_then(Option::as_ref)
}

#[cfg(target_os = "macos")]
fn font_path() -> Option<(PathBuf, u32)> {
    Some(("/System/Library/Fonts/Apple Color Emoji.ttc".into(), 0))
}

/// The color font fontconfig picks for emoji, and its index in its file.
#[cfg(all(unix, not(target_os = "macos")))]
fn font_path() -> Option<(PathBuf, u32)> {
    use std::os::unix::ffi::OsStrExt;
    use std::process::{Command, Stdio};
    let out = Command::new("fc-match")
        .args(["--format=%{index}:%{file}", "emoji:color=true"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    // The index first: a path may have a colon in it.
    let colon = out.stdout.iter().position(|&b| b == b':')?;
    let (index, file) = (&out.stdout[..colon], &out.stdout[colon + 1..]);
    let index = std::str::from_utf8(index).ok()?.parse().ok()?;
    Some((std::ffi::OsStr::from_bytes(file).into(), index))
}

#[cfg(not(unix))]
fn font_path() -> Option<(PathBuf, u32)> {
    None
}

/// The most of a font read whole: Noto Color Emoji is 11 MB.
#[cfg(not(target_os = "macos"))]
const MAX_FONT: u64 = 32 << 20;

/// The font file's bytes, kept until tuigram quits. Apple's is mapped, not
/// read: it's 192 MB, and on macOS's signed system volume, mounted
/// read-only, so nothing can change it under the mapping.
#[cfg(target_os = "macos")]
fn font_bytes(path: &Path) -> Option<&'static [u8]> {
    let file = std::fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    // SAFETY: only read, and the file is on a read-only volume.
    let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    Some(Box::leak(Box::new(map)))
}

/// Read whole, not mapped: fontconfig's pick may be the user's own file,
/// which a `cp` over it rewrites in place, and a mapped file cut short
/// under the mapping crashes the program (SIGBUS).
#[cfg(not(target_os = "macos"))]
fn font_bytes(path: &Path) -> Option<&'static [u8]> {
    let bytes = crate::config::read_small(path, MAX_FONT).ok()?;
    Some(Box::leak(bytes.into_boxed_slice()))
}

impl Font {
    /// The font in the file at `path`, numbered `index` in a collection, if
    /// it keeps its emoji as pictures.
    fn open(path: &Path, index: u32) -> Option<Self> {
        let face = rustybuzz::Face::from_slice(font_bytes(path)?, index)?;
        let tables = face.tables();
        (tables.sbix.is_some() || tables.cbdt.is_some()).then_some(Self { face })
    }

    /// The one glyph the font draws `emoji` with, if it's a whole emoji as
    /// the `emojis` crate knows them: not a digit or a letter, which the
    /// font has glyphs for too, nor a sequence it draws as several.
    fn glyph(&self, emoji: &str) -> Option<GlyphId> {
        emojis::get(emoji)?;
        let mut buffer = rustybuzz::UnicodeBuffer::new();
        buffer.push_str(emoji);
        match rustybuzz::shape(&self.face, &[], buffer).glyph_infos() {
            [one] if one.glyph_id != 0 => u16::try_from(one.glyph_id).ok().map(GlyphId),
            _ => None,
        }
    }

    /// The PNG the font keeps of `glyph`, at its biggest.
    fn png(&'static self, glyph: GlyphId) -> Option<RasterGlyphImage<'static>> {
        (self.face.glyph_raster_image(glyph, u16::MAX))
            .filter(|i| i.format == RasterImageFormat::PNG)
    }
}

/// The font's picture of `emoji`, a lone emoji it draws as one, shaped as
/// the font's is and as big as a sticker. It's drawn in the emoji's place,
/// which shows until it's made.
pub fn preview(emoji: &str) -> Option<Preview> {
    let font = font_if_known()?;
    let glyph = font.glyph(emoji)?;
    let png = font.png(glyph)?;
    let (width, height) = (u32::from(png.width.max(1)), u32::from(png.height.max(1)));
    let long = width.max(height);
    Some(Preview {
        file_id: GLYPHS + i32::from(glyph.0),
        width: (width * SIDE / long).max(1),
        height: (height * SIDE / long).max(1),
        thumbnail: None,
        look: Look::Emoji,
    })
}

/// The face of a die that rolled `value`, 1 to 6, as big as a sticker.
pub fn face(value: i32) -> Option<Preview> {
    (1..=6).contains(&value).then(|| Preview {
        file_id: FACES + value,
        width: SIDE,
        height: SIDE,
        thumbnail: None,
        look: Look::Emoji,
    })
}

/// A picture made here rather than downloaded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Made {
    /// The emoji font's glyph.
    Glyph(u16),
    /// A die's face, by the value it shows.
    Face(u8),
}

impl Made {
    /// The picture numbered `file_id`, if it's one made here.
    pub fn of(file_id: i32) -> Option<Self> {
        let n = i64::from(file_id) - i64::from(GLYPHS);
        let face = n - i64::from(FACES - GLYPHS);
        match u16::try_from(n) {
            Ok(glyph) => Some(Self::Glyph(glyph)),
            Err(_) => (1..=6).contains(&face).then_some(Self::Face(face as u8)),
        }
    }
}

/// The PNG the font keeps of `glyph`.
pub fn png(glyph: u16) -> Option<&'static [u8]> {
    font()?.png(GlyphId(glyph)).map(|i| i.data)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        pub static WANTED: Cell<bool> = const { Cell::new(false) };
    }

    /// Lets this thread's conversions draw lone emoji from the font. False,
    /// and a word on stderr, where the computer has none.
    pub fn with_font() -> bool {
        WANTED.with(|w| w.set(true));
        let found = font().is_some();
        if !found {
            eprintln!("no color emoji font here: skipped");
        }
        found
    }

    #[test]
    fn a_lone_emoji_is_drawn_from_the_font_as_big_as_a_sticker() {
        if !with_font() {
            return;
        }
        let heart = preview("🫀").expect("an emoji Telegram has no animation of");
        assert_eq!(heart.look, Look::Emoji);
        assert_eq!(heart.width.max(heart.height), SIDE);
        let Some(Made::Glyph(glyph)) = Made::of(heart.file_id) else {
            panic!("numbered as the font's");
        };
        let png = png(glyph).expect("its picture");
        let image = image::load_from_memory(png).expect("a PNG");
        assert!(image.width() >= 100, "the font's biggest");

        let toned = preview("👍🏽").expect("in a skin tone");
        let plain = preview("👍").expect("without one");
        assert_ne!(toned.file_id, plain.file_id, "its own picture");
        for sequence in ["👨‍💻", "🇻🇳", "❤️"] {
            assert!(preview(sequence).is_some(), "{sequence} is one picture");
        }
    }

    #[test]
    fn only_a_whole_emoji_is_drawn() {
        if !with_font() {
            return;
        }
        for text in ["a", "1", "", " ", "🫀🫀", "🫀 ok", " 🫀", "ok"] {
            assert!(preview(text).is_none(), "{text:?} stays text");
        }
        assert!(preview("🫀").is_some(), "{:?}", "🫀");
    }

    #[test]
    fn without_the_font_a_lone_emoji_stays_text() {
        // Another test may have found the font: this thread didn't ask.
        assert!(preview("🫀").is_none());
    }

    #[test]
    fn pictures_drawn_here_are_numbered_apart_from_tdlib_files_and_attachments() {
        assert_eq!(Made::of(GLYPHS + 7), Some(Made::Glyph(7)));
        assert_eq!(Made::of(GLYPHS + 65_535), Some(Made::Glyph(65_535)));
        for value in 1..=6 {
            let id = face(value).expect("a face").file_id;
            assert_eq!(Made::of(id), Some(Made::Face(value as u8)));
        }
        for other in [1, i32::MAX, 0, -1, FACES, FACES + 7] {
            assert_eq!(Made::of(other), None, "{other} isn't drawn here");
        }
        for rolled in [0, 7, -1] {
            assert!(face(rolled).is_none(), "{rolled} isn't a face");
        }
    }
}

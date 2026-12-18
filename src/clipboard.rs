//! The system clipboard: copying text, files, and photos as images, and
//! pasting photos and files to send.

use std::borrow::Cow;
use std::io::{Write, stdout};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::attach::Attachment;
use crate::lang;
use crate::tg::Topic;
use base64::Engine;
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageFormat, RgbaImage};
use tokio::sync::mpsc::UnboundedSender;

/// Telegram takes photos up to 10 MB. A pasted image saved bigger than this
/// as PNG is saved as a JPEG instead.
const PNG_MAX_BYTES: u64 = 10 * 1024 * 1024;
/// Pasted images are kept this long: TDLib uploads from the file, and
/// carries on with an upload after a restart.
const OUTBOX_KEEP: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// How long a paste may take. Under Wayland the program that copied hands
/// over what it copied itself, and one that hangs never does.
const PASTE_TIMEOUT: Duration = Duration::from_secs(10);
/// How many pastes may be waiting for their program at once: one given up
/// on goes on waiting.
const MAX_PASTES: usize = 3;

/// How text got to the clipboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Copied {
    /// Straight into the system clipboard.
    System,
    /// Handed to the terminal, which puts it in the clipboard if it supports
    /// that (most modern ones do). There's no way to tell if it did.
    Terminal,
}

/// Work done off the UI thread, back for the app.
pub enum ClipboardEvent {
    Decoded(Decoded),
    Pasted(Pasted),
}

/// A photo decoded off the UI thread, back to be put on the clipboard.
pub struct Decoded {
    /// The copy it's for, as the app counts them.
    pub copy: u64,
    /// What the toast calls it.
    pub label: String,
    pub image: Result<RgbaImage, String>,
}

/// What the clipboard held when `p` asked, for where it was asked: a chat,
/// and its forum topic or comments thread ([`crate::messages::OpenChat::destination`]).
pub struct Pasted {
    pub place: (i64, Option<Topic>),
    pub content: Result<Paste, String>,
}

pub enum Paste {
    /// Files copied in a file manager.
    Files(Vec<PathBuf>),
    /// An image (a screenshot, one copied from a browser…), saved to a file.
    Image(PathBuf),
    Text(String),
}

pub struct Clipboard {
    /// Kept for the whole run: on Linux, what was copied stays on the
    /// clipboard only while the program that copied it holds on to it.
    system: Option<arboard::Clipboard>,
    /// tuigram runs on another computer, reached over SSH: the system
    /// clipboard there isn't the user's.
    pub remote: bool,
    tx: UnboundedSender<ClipboardEvent>,
    /// Where pasted images are saved for TDLib to upload.
    outbox: PathBuf,
    /// Where TDLib keeps its database and downloads: a photo from anywhere
    /// else is from this computer (see `images::open_photo`).
    tdlib_dirs: Arc<[PathBuf]>,
    /// Each paste still reading the clipboard holds one, to count them.
    pastes: Arc<()>,
}

impl Clipboard {
    pub fn new(
        tx: UnboundedSender<ClipboardEvent>,
        outbox: PathBuf,
        tdlib_dirs: Arc<[PathBuf]>,
    ) -> Self {
        Self {
            system: None,
            remote: crate::chime::over_ssh(|name| std::env::var(name).ok()),
            tx,
            outbox,
            tdlib_dirs,
            pastes: Arc::new(()),
        }
    }

    /// A file to send, as the composer lists it: an image pasted here by
    /// what it is, not by the made-up name it was saved under.
    pub fn attachment(&self, path: &Path) -> Result<Attachment, String> {
        let mut attachment = Attachment::new(path)?;
        let pasted = path.parent() == Some(self.outbox.as_path())
            && path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(is_pasted);
        if pasted {
            attachment.name = lang::t("Pasted image").into();
        }
        Ok(attachment)
    }

    #[cfg(test)]
    pub fn outbox(&self) -> &Path {
        &self.outbox
    }

    fn system(&mut self) -> Result<&mut arboard::Clipboard, arboard::Error> {
        // It would overwrite what the person running the tests had copied.
        if cfg!(test) {
            return Err(arboard::Error::ClipboardNotSupported);
        }
        if self.system.is_none() {
            self.system = Some(arboard::Clipboard::new()?);
        }
        Ok(self.system.as_mut().expect("just set"))
    }

    /// Copies `text`. Where there's no system clipboard to reach (a Linux
    /// box without a display), or the one there is another computer's
    /// (over SSH), asks the terminal instead, which puts it in the clipboard
    /// of the computer the user is at.
    pub fn copy_text(&mut self, text: &str) -> std::io::Result<Copied> {
        if !self.remote
            && let Ok(system) = self.system()
            && system.set_text(text).is_ok()
        {
            return Ok(Copied::System);
        }
        if cfg!(test) {
            return Ok(Copied::Terminal);
        }
        let mut out = stdout();
        out.write_all(osc52(text).as_bytes())?;
        out.flush()?;
        Ok(Copied::Terminal)
    }

    /// Copies a file the way a file manager does, so pasting attaches it.
    pub fn copy_file(&mut self, path: &Path) -> Result<(), arboard::Error> {
        self.system()?.set().file_list(&[path])
    }

    /// Decodes a downloaded photo on a blocking thread; it comes back as a
    /// [`Decoded`] for [`Self::copy_image`]. One from this computer, such as
    /// a photo you sent, may be as big as Telegram takes a photo (see
    /// `images::open_photo`).
    pub fn decode_image(&self, path: String, label: String, copy: u64) {
        let tx = self.tx.clone();
        let tdlib_dirs = Arc::clone(&self.tdlib_dirs);
        tokio::task::spawn_blocking(move || {
            // The photo may be another user's, so a decoder panic is caught
            // here as it is for the chat's own copy.
            let open = || Ok(crate::images::open_photo(&path, &tdlib_dirs)?);
            let image = crate::images::contained(open)
                .map(|i| i.to_rgba8())
                .map_err(|e| e.to_string());
            let _ = tx.send(ClipboardEvent::Decoded(Decoded { copy, label, image }));
        });
    }

    /// Reads the clipboard on a thread, since an image takes a moment to
    /// convert and save. It comes back as a [`Pasted`] for `place`: files
    /// first, as a file manager copies an icon image along with them, then
    /// an image, then text.
    pub fn paste(&self, place: (i64, Option<Topic>)) {
        let outbox = self.outbox.clone();
        self.paste_from(place, PASTE_TIMEOUT, move || read(&outbox));
    }

    /// [`paste`](Self::paste), of what `read` gives within `timeout`.
    fn paste_from(
        &self,
        place: (i64, Option<Topic>),
        timeout: Duration,
        read: impl FnOnce() -> Result<Paste, String> + Send + 'static,
    ) {
        let tx = self.tx.clone();
        let pasted = move |content| {
            let _ = tx.send(ClipboardEvent::Pasted(Pasted { place, content }));
        };
        if Arc::strong_count(&self.pastes) > MAX_PASTES {
            return pasted(Err(lang::t("The clipboard doesn't answer").into()));
        }
        let counted = self.pastes.clone();
        let (done, read_it) = tokio::sync::oneshot::channel();
        // Not one of tokio's threads, which quitting waits for.
        let started = std::thread::Builder::new()
            .name("clipboard".into())
            .spawn(move || {
                // Given up on meanwhile, so nobody sends it.
                if let Err(Ok(Paste::Image(path))) = done.send(read()) {
                    let _ = std::fs::remove_file(path);
                }
                drop(counted);
            });
        if let Err(e) = started {
            let cant = lang::t("Can't reach the clipboard");
            return pasted(Err(format!("{cant}: {e}")));
        }
        tokio::spawn(async move {
            pasted(match tokio::time::timeout(timeout, read_it).await {
                Ok(Ok(content)) => content,
                _ => Err(lang::t("Reading the clipboard took too long").into()),
            });
        });
    }

    pub fn copy_image(&mut self, image: RgbaImage) -> Result<(), arboard::Error> {
        let (width, height) = image.dimensions();
        self.system()?.set_image(arboard::ImageData {
            width: width as usize,
            height: height as usize,
            bytes: Cow::Owned(image.into_raw()),
        })
    }
}

fn read(outbox: &Path) -> Result<Paste, String> {
    // A clipboard of its own, as this runs on another thread.
    let mut clipboard = arboard::Clipboard::new().map_err(|e| {
        let cant = lang::t("Can't reach the clipboard");
        format!("{cant}: {e}")
    })?;
    if let Ok(files) = clipboard.get().file_list()
        && !files.is_empty()
    {
        return Ok(Paste::Files(files));
    }
    if let Ok(image) = clipboard.get_image() {
        let image = RgbaImage::from_raw(
            image.width as u32,
            image.height as u32,
            image.bytes.into_owned(),
        )
        .ok_or(lang::t("The image on the clipboard is broken"))?;
        return save_image(image, outbox).map(Paste::Image).map_err(|e| {
            let cant = lang::t("Can't save the image");
            format!("{cant}: {e}")
        });
    }
    match clipboard.get_text() {
        Ok(text) if !text.is_empty() => Ok(Paste::Text(text)),
        _ => Err(lang::t("Nothing to paste: the clipboard is empty").into()),
    }
}

/// Saves a pasted image in `outbox` as PNG, or as JPEG when the PNG would
/// be too big for Telegram to take as a photo.
fn save_image(image: RgbaImage, outbox: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    private_folder(outbox)?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let png = outbox.join(format!("pasted-{stamp}.png"));
    image.write_to(
        &mut std::io::BufWriter::new(new_file(&png)?),
        ImageFormat::Png,
    )?;
    if std::fs::metadata(&png)?.len() <= PNG_MAX_BYTES {
        return Ok(png);
    }
    std::fs::remove_file(&png)?;
    let jpeg = outbox.join(format!("pasted-{stamp}.jpg"));
    let file = std::io::BufWriter::new(new_file(&jpeg)?);
    // JPEG has no transparency.
    DynamicImage::ImageRgba8(image)
        .to_rgb8()
        .write_with_encoder(JpegEncoder::new_with_quality(file, 90))?;
    Ok(jpeg)
}

/// The outbox, readable only by you, like the data folder it's in, so what
/// you pasted stays yours even if that folder's own protection fails.
pub(crate) fn private_folder(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

/// A new file only you can read. Never one that's there already, or a link.
pub(crate) fn new_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Whether a file in the outbox is named as [`save_image`] names them.
fn is_pasted(name: &str) -> bool {
    name.strip_prefix("pasted-")
        .and_then(|n| n.strip_suffix(".png").or_else(|| n.strip_suffix(".jpg")))
        .is_some_and(|stamp| !stamp.is_empty() && stamp.bytes().all(|b| b.is_ascii_digit()))
}

/// Removes pasted images older than [`OUTBOX_KEEP`]. Errors don't matter:
/// it's tried again on the next start. Only files named as tuigram names
/// them go: the data folder can be set from a `.env` file, so this folder
/// might not be tuigram's own.
pub fn clean_outbox(outbox: &Path) {
    let Ok(entries) = std::fs::read_dir(outbox) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let ours = name.to_str().is_some_and(is_pasted);
        // The entry itself, not what a link points to.
        let old = entry
            .metadata()
            .ok()
            .filter(std::fs::Metadata::is_file)
            .and_then(|m| m.modified().ok())
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > OUTBOX_KEEP);
        if ours && old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The escape sequence asking a terminal to put `text` on the clipboard.
fn osc52(text: &str) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(text);
    format!("\x1b]52;c;{encoded}\x07")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Only the escape sequence is tested: a test that copied for real would
    // overwrite whatever the person running the tests had copied.
    #[test]
    fn the_terminal_gets_the_text_in_base64() {
        assert_eq!(osc52("hi ✓"), "\x1b]52;c;aGkg4pyT\x07");
    }

    #[test]
    fn a_program_that_never_hands_over_what_it_copied_holds_up_neither_pasting_nor_quitting() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let clipboard = Clipboard::new(tx, PathBuf::new(), Arc::new([]));
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut paste = |timeout, read: fn() -> Result<Paste, String>| {
            let pasted = runtime.block_on(async {
                clipboard.paste_from((7, None), timeout, read);
                tokio::time::timeout(Duration::from_secs(5), rx.recv()).await
            });
            let Ok(Some(ClipboardEvent::Pasted(pasted))) = pasted else {
                panic!("no word of the paste");
            };
            assert_eq!(pasted.place, (7, None));
            pasted.content
        };
        let answers = paste(PASTE_TIMEOUT, || Ok(Paste::Text("hi".into())));
        assert!(matches!(answers, Ok(Paste::Text(text)) if text == "hi"));
        for i in 0..MAX_PASTES + 2 {
            let said = paste(Duration::from_millis(20), || {
                loop {
                    std::thread::park();
                }
            });
            // However often it's tried, only so many threads wait.
            assert_eq!(
                said.err().as_deref(),
                Some(match i < MAX_PASTES {
                    true => "Reading the clipboard took too long",
                    false => "The clipboard doesn't answer",
                })
            );
        }
        // As at the end of `main`, which waits for tokio's own threads.
        drop(runtime);
    }

    #[test]
    fn an_image_pasted_too_late_isnt_left_in_the_outbox() {
        let path = std::env::temp_dir().join(format!("tuigram-late-{}.png", std::process::id()));
        std::fs::write(&path, b"image").unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let clipboard = Clipboard::new(tx, PathBuf::new(), Arc::new([]));
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let image = path.clone();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            clipboard.paste_from((7, None), Duration::from_millis(1), move || {
                let _ = wait.recv();
                Ok(Paste::Image(image))
            });
            let _ = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;
        });
        assert!(path.exists());
        go.send(()).unwrap();
        let gone = (0..300).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            !path.exists()
        });
        assert!(gone);
    }

    #[test]
    fn pasted_images_are_saved_as_png() {
        let outbox =
            std::env::temp_dir().join(format!("tuigram-test-outbox-{}", std::process::id()));
        let path = save_image(RgbaImage::new(30, 20), &outbox).unwrap();
        assert_eq!(path.extension().unwrap(), "png");
        assert_eq!(image::image_dimensions(&path).unwrap(), (30, 20));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600, "only you can read what you pasted");
            assert_eq!(mode(&outbox), 0o700);
        }
        clean_outbox(&outbox);
        assert!(path.exists(), "new ones are kept");
        let _ = std::fs::remove_dir_all(&outbox);
    }

    #[test]
    fn only_old_pasted_images_are_cleaned_out() {
        let outbox =
            std::env::temp_dir().join(format!("tuigram-test-clean-{}", std::process::id()));
        std::fs::create_dir_all(&outbox).unwrap();
        let old = SystemTime::now() - OUTBOX_KEEP - Duration::from_secs(60);
        let file = |name: &str| {
            let path = outbox.join(name);
            std::fs::write(&path, b"x").unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(old).unwrap();
            path
        };
        let png = file("pasted-1790000000000.png");
        let jpeg = file("pasted-1790000000001.jpg");
        let other = file("report.pdf");
        let lookalike = file("pasted-notes.png");
        clean_outbox(&outbox);
        assert!(!png.exists() && !jpeg.exists());
        assert!(other.exists() && lookalike.exists(), "not tuigram's");
        std::fs::remove_dir_all(&outbox).unwrap();
    }
}

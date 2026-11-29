//! Voice messages recorded in tuigram: what the microphone hears becomes
//! Opus in an Ogg file, which Telegram takes as a voice note. Recording
//! runs on a thread of its own, into a temporary file that is deleted once
//! the message it was sent as is uploaded, or at once if it never is.

use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

use crate::lang;

/// Samples a second: the rate Opus encodes at, which voice.rs plays at.
pub const RATE: u32 = crate::voice::RATE;

/// Samples an Opus frame holds: 20 ms, as Telegram's own voice notes.
const FRAME: usize = RATE as usize / 50;

/// A peak per window of this many samples (10 ms) is kept for the
/// waveform: a hundred buckets a second, little to keep.
const WINDOW: usize = RATE as usize / 100;

/// The levels of the waveform sent; Telegram's own come as 63, a hundred
/// fit the field.
const LEVELS: usize = 100;

/// The loudest level: five bits.
const LOUDEST: u32 = 31;

/// The bitrate asked for: what Telegram's apps send a voice note at.
const BITRATE: i32 = 32_000;

/// How long a leftover recording is kept by [`clean_stale`]: any newer one
/// may be a live tuigram's.
const KEEP: Duration = Duration::from_secs(3600);

/// A voice message being recorded, to send to the chat it was started in.
pub struct Recorder {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<Result<Take>>>,
    /// The temporary file being written; [`Recorder::stop`] hands it to
    /// the [`Take`], and dropping before that deletes it.
    path: PathBuf,
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    /// Samples written to the file so far, for the length on screen.
    captured: AtomicU64,
    /// Why the thread ended early, if it did: a device gone, say.
    failed: Mutex<Option<String>>,
}

/// A finished recording, to send: its file (deleted on drop unless taken
/// with [`Take::into_path`]), its length and its waveform.
#[derive(Debug)]
pub struct Take {
    path: PathBuf,
    /// Seconds, as Telegram shows them.
    pub duration: i32,
    /// Base64 of 5-bit levels packed lowest bits first, as TDLib takes it.
    pub waveform: String,
}

impl Take {
    /// The file, to keep: the [`Take`] then leaves it alone. The caller
    /// deletes it once the message it was sent as is uploaded.
    pub fn into_path(mut self) -> PathBuf {
        std::mem::take(&mut self.path)
    }
}

impl Drop for Take {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Recorder {
    /// Starts recording to a temporary file. Fails, without recording, if
    /// there's no microphone to use.
    pub fn start() -> Result<Recorder> {
        let path = temp_path();
        let file = File::create(&path).context(lang::t("the file can't be made"))?;
        let shared = Arc::new(Shared::default());
        let (ours, theirs) = (Arc::clone(&shared), Arc::clone(&shared));
        let temp = path.clone();
        let spawned = std::thread::Builder::new()
            .name("record".into())
            .spawn(move || {
                let result = record(&ours, file, temp);
                if let Err(e) = &result {
                    *lock(&theirs.failed) = Some(format!("{e:#}"));
                }
                result
            });
        match spawned.context(lang::t("there's no thread to record on")) {
            Ok(thread) => Ok(Recorder {
                shared,
                thread: Some(thread),
                path,
            }),
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                Err(e)
            }
        }
    }

    /// How much has been recorded, for the length on screen.
    pub fn duration(&self) -> Duration {
        Duration::from_secs_f64(self.shared.captured.load(Relaxed) as f64 / f64::from(RATE))
    }

    /// Why the recording ended early, if it did.
    pub fn failed(&self) -> Option<String> {
        lock(&self.shared.failed).clone()
    }

    /// Ends the recording; its file, length and waveform. Too short to
    /// hear counts as nothing, and the file is deleted.
    pub fn stop(mut self) -> Result<Take> {
        self.shared.stop.store(true, Relaxed);
        let thread = self.thread.take().expect("a recorder stops once");
        let result = thread
            .join()
            .map_err(|_| anyhow::anyhow!(lang::t("the recording couldn't be made")))?;
        let take = result?;
        if take.duration == 0 {
            bail!(lang::t("nothing was recorded"));
        }
        // The Take owns the file now.
        self.path = PathBuf::new();
        Ok(take)
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.shared.stop.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        if !self.path.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Records until `shared` says stop, writing `file`, and sums the take up.
fn record(shared: &Shared, file: File, path: PathBuf) -> Result<Take> {
    let mut source = source::open()?;
    let mut encoder = ::opus::Encoder::new(RATE, ::opus::Channels::Mono, ::opus::Application::Voip)
        .context(lang::t("the microphone can't be used"))?;
    let _ = encoder.set_bitrate(::opus::Bitrate::Bits(BITRATE));
    let preskip = encoder.get_lookahead().unwrap_or(0).max(0) as u64;
    let mut ogg = Ogg::new(file);
    ogg.head(preskip as u16)?;
    let mut pcm = vec![0i16; FRAME];
    let mut peaks: Vec<u16> = Vec::new();
    let mut peak = 0u16;
    let mut window = 0usize;
    let mut samples = 0u64;
    // The last packet waits, so the page that closes the stream can say so.
    let mut pending: Option<(Vec<u8>, u64)> = None;
    while !shared.stop.load(Relaxed) {
        source.read(&mut pcm)?;
        for &s in &pcm {
            peak = peak.max(s.unsigned_abs());
            window += 1;
            if window == WINDOW {
                peaks.push(peak);
                peak = 0;
                window = 0;
            }
        }
        let packet = encoder.encode_vec(&pcm, 4000)?;
        samples += pcm.len() as u64;
        shared.captured.store(samples, Relaxed);
        if let Some((last, end)) = pending.replace((packet, samples)) {
            ogg.packet(&last, granule(end, preskip), false)?;
        }
    }
    if let Some((last, end)) = pending.take() {
        ogg.packet(&last, granule(end, preskip), true)?;
    }
    let seconds = (samples - preskip.min(samples)) / u64::from(RATE);
    Ok(Take {
        path,
        duration: i32::try_from(seconds).unwrap_or(i32::MAX),
        waveform: waveform(&peaks),
    })
}

/// A page's granule position: samples up to the page's last packet,
/// without the encoder's warm-up (RFC 7845).
fn granule(samples: u64, preskip: u64) -> u64 {
    samples.saturating_sub(preskip)
}

/// The peaks as Telegram's waveform field: 100 levels of 5 bits, packed
/// lowest bits first, base64.
fn waveform(peaks: &[u16]) -> String {
    if peaks.is_empty() {
        return String::new();
    }
    let loud = u32::from(peaks.iter().copied().max().unwrap_or(0).max(1));
    let n = peaks.len();
    let levels: Vec<u8> = (0..LEVELS)
        .map(|c| {
            let from = c * n / LEVELS;
            let to = ((c + 1) * n / LEVELS).clamp(from + 1, n);
            let peak = u32::from(peaks[from..to].iter().copied().max().unwrap_or(0));
            ((peak * LOUDEST + loud / 2) / loud) as u8
        })
        .collect();
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(pack(&levels))
}

/// The levels packed as Telegram's apps pack them: 5 bits each, lowest
/// bits of the first byte first. The inverse of voice.rs's `unpack`.
fn pack(levels: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0; (levels.len() * 5).div_ceil(8)];
    for (i, &level) in levels.iter().enumerate() {
        let (byte, shift) = (i * 5 / 8, i * 5 % 8);
        let bits = u16::from(level.min(31)) << shift;
        bytes[byte] |= bits as u8;
        if let Some(next) = bytes.get_mut(byte + 1) {
            *next |= (bits >> 8) as u8;
        }
    }
    bytes
}

/// Where a recording goes: the system's temporary directory.
fn temp_path() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!("tuigram-voice-{}-{nanos}.ogg", std::process::id()))
}

/// Deletes recordings a killed tuigram left in `dir`: sent ones go once
/// their upload ends, and a `Take` dropped unsent deletes its own, so
/// only a crash leaves any. Fresh ones are kept: they may be a live
/// tuigram's, still recording.
pub fn clean_stale(dir: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("tuigram-voice-") {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age > KEEP));
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// An Ogg stream (RFC 3533) written page by page: Opus in Ogg, as a
/// Telegram voice note.
struct Ogg {
    out: File,
    serial: u32,
    seq: u32,
}

impl Ogg {
    fn new(out: File) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        Self {
            out,
            serial: nanos as u32,
            seq: 0,
        }
    }

    /// The OpusHead and OpusTags packets, each on a page of its own, as
    /// RFC 7845 asks. `preskip` is the encoder's warm-up, in samples.
    fn head(&mut self, preskip: u16) -> Result<()> {
        let mut head = Vec::with_capacity(19);
        head.extend_from_slice(b"OpusHead");
        head.push(1); // version
        head.push(1); // one channel
        head.extend_from_slice(&preskip.to_le_bytes());
        head.extend_from_slice(&RATE.to_le_bytes());
        head.extend_from_slice(&0i16.to_le_bytes()); // no gain change
        head.push(0); // channel mapping family 0: mono
        self.page(2, 0, &[&head])?; // 2: the stream's first page
        let vendor = b"tuigram";
        let mut tags = Vec::with_capacity(16 + vendor.len());
        tags.extend_from_slice(b"OpusTags");
        tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        tags.extend_from_slice(vendor);
        tags.extend_from_slice(&0u32.to_le_bytes()); // no comments
        self.page(0, 0, &[&tags])?;
        Ok(())
    }

    /// A sound packet on a page of its own; `granule` is samples up to it,
    /// and `last` closes the stream.
    fn packet(&mut self, packet: &[u8], granule: u64, last: bool) -> Result<()> {
        self.page(u8::from(last) << 2, granule, &[packet])
    }

    /// One page: its packets' lacing values (a 255 means the packet goes
    /// on), then the header and data with the checksum filled in.
    fn page(&mut self, flags: u8, granule: u64, packets: &[&[u8]]) -> Result<()> {
        let mut lacing = Vec::new();
        for packet in packets {
            let mut left = packet.len();
            loop {
                let part = left.min(255);
                lacing.push(part as u8);
                left -= part;
                // A whole number of 255s still ends with a 0.
                if part < 255 {
                    break;
                }
            }
        }
        let mut page = Vec::with_capacity(27 + lacing.len() + 4000);
        page.extend_from_slice(b"OggS");
        page.push(0); // stream structure version
        page.push(flags);
        page.extend_from_slice(&granule.to_le_bytes());
        page.extend_from_slice(&self.serial.to_le_bytes());
        page.extend_from_slice(&self.seq.to_le_bytes());
        self.seq += 1;
        page.extend_from_slice(&0u32.to_le_bytes()); // the checksum, below
        page.push(lacing.len() as u8);
        page.extend_from_slice(&lacing);
        for packet in packets {
            page.extend_from_slice(packet);
        }
        let sum = crc(&page);
        page[22..26].copy_from_slice(&sum.to_le_bytes());
        self.out
            .write_all(&page)
            .context(lang::t("the file can't be written"))
    }
}

/// Ogg's CRC-32: no reflection, no final xor, the MPEG polynomial without
/// its preset.
fn crc(bytes: &[u8]) -> u32 {
    const fn table() -> [u32; 256] {
        let mut table = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut r = (i as u32) << 24;
            let mut b = 0;
            while b < 8 {
                r = if r & 0x8000_0000 != 0 {
                    (r << 1) ^ 0x04c1_1db7
                } else {
                    r << 1
                };
                b += 1;
            }
            table[i] = r;
            i += 1;
        }
        table
    }
    const TABLE: [u32; 256] = table();
    let mut sum = 0u32;
    for &byte in bytes {
        sum = (sum << 8) ^ TABLE[((sum >> 24) as u8 ^ byte) as usize];
    }
    sum
}

/// Where the samples come from.
trait Source {
    /// Blocks until `buf` is full. Err: the device failed or went away.
    fn read(&mut self, buf: &mut [i16]) -> Result<()>;
}

#[cfg(target_os = "linux")]
mod source {
    use std::ffi::{CStr, c_char, c_int, c_long, c_uint, c_ulong, c_void};
    use std::ptr::null_mut;
    use std::sync::OnceLock;

    use anyhow::{Result, bail};

    use super::{RATE, Source};
    use crate::lang;

    /// ALSA's `snd_pcm_t`, only ever behind a pointer.
    type Pcm = c_void;

    /// Capture, where playback (sound.rs) is 0.
    const CAPTURE: c_int = 1;
    #[cfg(target_endian = "little")]
    const S16: c_int = 2;
    #[cfg(target_endian = "big")]
    const S16: c_int = 3;
    const RW_INTERLEAVED: c_int = 3;
    /// How much ALSA buffers, in microseconds.
    const LATENCY: c_uint = 100_000;

    /// ALSA calls this with its errors, which it would otherwise print over
    /// the screen. It's declared variadic in C; on the platforms here a
    /// function ignoring the extra arguments takes such a call fine.
    type ErrorHandler =
        unsafe extern "C" fn(*const c_char, c_int, *const c_char, c_int, *const c_char);

    unsafe extern "C" fn quiet(
        _: *const c_char,
        _: c_int,
        _: *const c_char,
        _: c_int,
        _: *const c_char,
    ) {
    }

    // Their C signatures, from alsa/pcm.h and alsa/error.h.
    type SetHandler = unsafe extern "C" fn(Option<ErrorHandler>) -> c_int;
    type Open = unsafe extern "C" fn(*mut *mut Pcm, *const c_char, c_int, c_int) -> c_int;
    type SetParams =
        unsafe extern "C" fn(*mut Pcm, c_int, c_int, c_uint, c_uint, c_int, c_uint) -> c_int;
    type Read = unsafe extern "C" fn(*mut Pcm, *mut c_void, c_ulong) -> c_long;
    type Recover = unsafe extern "C" fn(*mut Pcm, c_int, c_int) -> c_int;
    type Close = unsafe extern "C" fn(*mut Pcm) -> c_int;
    type StrError = unsafe extern "C" fn(c_int) -> *const c_char;

    /// The few functions of libasound recording uses. As for playing, the
    /// library is loaded when something first records, not linked: a
    /// headless server must still start tuigram.
    struct Alsa {
        open: Open,
        set_params: SetParams,
        readi: Read,
        recover: Recover,
        close: Close,
        strerror: StrError,
    }

    fn alsa() -> Result<&'static Alsa> {
        static ALSA: OnceLock<Option<Alsa>> = OnceLock::new();
        match ALSA.get_or_init(load) {
            Some(alsa) => Ok(alsa),
            None => bail!(lang::t(
                "there's no sound here (ALSA's libasound.so.2 isn't installed)"
            )),
        }
    }

    fn load() -> Option<Alsa> {
        // SAFETY: the names are NUL-terminated and each symbol is given its
        // C signature. The library is never closed, so the functions stay
        // loaded.
        unsafe {
            let lib = libc::dlopen(
                c"libasound.so.2".as_ptr(),
                libc::RTLD_NOW | libc::RTLD_LOCAL,
            );
            if lib.is_null() {
                return None;
            }
            macro_rules! function {
                ($name:literal as $signature:ty) => {{
                    let f = libc::dlsym(lib, $name.as_ptr());
                    if f.is_null() {
                        return None;
                    }
                    std::mem::transmute::<*mut c_void, $signature>(f)
                }};
            }
            let set_handler = function!(c"snd_lib_error_set_handler" as SetHandler);
            set_handler(Some(quiet));
            Some(Alsa {
                open: function!(c"snd_pcm_open" as Open),
                set_params: function!(c"snd_pcm_set_params" as SetParams),
                readi: function!(c"snd_pcm_readi" as Read),
                recover: function!(c"snd_pcm_recover" as Recover),
                close: function!(c"snd_pcm_close" as Close),
                strerror: function!(c"snd_strerror" as StrError),
            })
        }
    }

    pub struct Mic {
        alsa: &'static Alsa,
        pcm: *mut Pcm,
    }

    pub fn open() -> Result<Box<dyn Source>> {
        let alsa = alsa()?;
        let mut pcm = null_mut();
        // SAFETY: `pcm` is written by ALSA; "default" is NUL-terminated.
        let e = unsafe { (alsa.open)(&mut pcm, c"default".as_ptr(), CAPTURE, 0) };
        if e < 0 {
            bail!(
                "{}: {}",
                lang::t("the microphone can't be opened"),
                message(alsa, e)
            );
        }
        // ALSA converts to what recording takes: mono at 48 kHz.
        // SAFETY: `pcm` is open.
        let e = unsafe { (alsa.set_params)(pcm, S16, RW_INTERLEAVED, 1, RATE, 1, LATENCY) };
        if e < 0 {
            // SAFETY: `pcm` is open, and not used after this.
            unsafe { (alsa.close)(pcm) };
            bail!(
                "{}: {}",
                lang::t("the microphone can't be used"),
                message(alsa, e)
            );
        }
        Ok(Box::new(Mic { alsa, pcm }))
    }

    fn message(alsa: &Alsa, e: c_int) -> String {
        // SAFETY: snd_strerror returns a static string for any code.
        let text = unsafe { (alsa.strerror)(e) };
        if text.is_null() {
            return format!("{} {e}", lang::t("error"));
        }
        // SAFETY: not null, and NUL-terminated.
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned()
    }

    impl Source for Mic {
        fn read(&mut self, buf: &mut [i16]) -> Result<()> {
            let mut filled = 0;
            while filled < buf.len() {
                // SAFETY: `pcm` is open and `buf`'s tail is written: one
                // 16-bit sample per frame.
                let n = unsafe {
                    (self.alsa.readi)(
                        self.pcm,
                        buf[filled..].as_mut_ptr().cast(),
                        (buf.len() - filled) as c_ulong,
                    )
                };
                if n < 0 {
                    // Most often an overrun: what's heard in the meantime
                    // is lost, and reading goes on.
                    // SAFETY: `pcm` is open.
                    let e = unsafe { (self.alsa.recover)(self.pcm, n as c_int, 1) };
                    if e < 0 {
                        bail!(
                            "{}: {}",
                            lang::t("the microphone stopped"),
                            message(self.alsa, e)
                        );
                    }
                    continue;
                }
                if n == 0 {
                    // Not expected of a blocking read, but no busy loop.
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    continue;
                }
                filled += n as usize;
            }
            Ok(())
        }
    }

    impl Drop for Mic {
        fn drop(&mut self) {
            // SAFETY: `pcm` is open, and not used after this.
            unsafe { (self.alsa.close)(self.pcm) };
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod source {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    use anyhow::{Context, Result, anyhow, bail};
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{FromSample, Sample, SampleFormat, SizedSample, StreamConfig};

    use super::{RATE, Resampler, Source};
    use crate::lang;

    /// How long a read waits for the device before giving up on it.
    const STALLED: Duration = Duration::from_secs(3);

    /// What the device hears, shared with its callback: mono samples at
    /// its own rate, and why it failed if it did.
    #[derive(Default)]
    struct Heard {
        samples: VecDeque<f32>,
        failed: Option<String>,
    }

    pub struct Mic {
        /// Captures while it's kept.
        _stream: cpal::Stream,
        heard: Arc<Mutex<Heard>>,
        /// The device's rate, resampled from.
        rate: u32,
        resampler: Resampler,
        scratch: Vec<i16>,
    }

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn open() -> Result<Box<dyn Source>> {
        let device = cpal::default_host()
            .default_input_device()
            .context(lang::t("no microphone found"))?;
        let supported = device
            .default_input_config()
            .map_err(|e| anyhow!("{}: {e}", lang::t("the microphone can't be used")))?;
        let format = supported.sample_format();
        let config: StreamConfig = supported.into();
        let heard = Arc::new(Mutex::new(Heard::default()));
        let stream = match format {
            SampleFormat::F32 => stream::<f32>(&device, &config, &heard)?,
            SampleFormat::I16 => stream::<i16>(&device, &config, &heard)?,
            SampleFormat::U16 => stream::<u16>(&device, &config, &heard)?,
            SampleFormat::I32 => stream::<i32>(&device, &config, &heard)?,
            other => bail!(lang::f(
                "the microphone gives {format} samples, which tuigram can't take",
                &[("format", &other)],
            )),
        };
        stream
            .play()
            .map_err(|e| anyhow!("{}: {e}", lang::t("the microphone didn't start")))?;
        Ok(Box::new(Mic {
            _stream: stream,
            heard,
            rate: config.sample_rate,
            resampler: Resampler::new(config.sample_rate, RATE),
            scratch: Vec::new(),
        }))
    }

    fn stream<T: SizedSample + FromSample<f32>>(
        device: &cpal::Device,
        config: &StreamConfig,
        heard: &Arc<Mutex<Heard>>,
    ) -> Result<cpal::Stream> {
        let channels = usize::from(config.channels).max(1);
        let fill = Arc::clone(heard);
        let failed = Arc::clone(heard);
        device
            .build_input_stream(
                config,
                move |data: &[T], _: &cpal::InputCallbackInfo| {
                    let mut heard = lock(&fill);
                    for frame in data.chunks(channels) {
                        // The channels averaged, as one.
                        let sum: f32 = frame.iter().map(|s| s.to_sample::<f32>()).sum();
                        heard.samples.push_back(sum / channels as f32);
                    }
                },
                // Not printed: the screen is tuigram's.
                move |e| lock(&failed).failed = Some(e.to_string()),
                None,
            )
            .map_err(|e| anyhow!("{}: {e}", lang::t("the microphone can't be used")))
    }

    impl Source for Mic {
        fn read(&mut self, buf: &mut [i16]) -> Result<()> {
            let mut filled = 0;
            let began = Instant::now();
            while filled < buf.len() {
                {
                    let mut heard = lock(&self.heard);
                    if let Some(e) = &heard.failed {
                        bail!("{}: {e}", lang::t("the microphone stopped"));
                    }
                    let mut input = Vec::new();
                    while let Some(s) = heard.samples.pop_front() {
                        input.push(s);
                    }
                    drop(heard);
                    self.resampler.run(&input, &mut self.scratch);
                }
                let take = self.scratch.len().min(buf.len() - filled);
                buf[filled..filled + take].copy_from_slice(&self.scratch[..take]);
                self.scratch.drain(..take);
                filled += take;
                if filled < buf.len() {
                    if began.elapsed() > STALLED {
                        bail!(lang::t("the microphone stopped"));
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            Ok(())
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod source {
    use anyhow::{Result, bail};

    use super::Source;

    pub fn open() -> Result<Box<dyn Source>> {
        bail!(crate::lang::t("tuigram can't record on this system yet"))
    }
}

/// Changes the sample rate, drawing a straight line between samples:
/// plenty for a voice, as sound.rs does for playing. Used by the cpal
/// source; ALSA converts itself.
#[cfg(any(test, any(target_os = "macos", target_os = "windows")))]
pub struct Resampler {
    /// Input samples per output sample.
    step: f64,
    /// Where the next output sample falls, in input samples from the start
    /// of the next input; -1 is `last`.
    at: f64,
    /// The previous input's last sample.
    last: f32,
}

#[cfg(any(test, any(target_os = "macos", target_os = "windows")))]
impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        Self {
            step: f64::from(from) / f64::from(to.max(1)),
            at: 0.0,
            last: 0.0,
        }
    }

    pub fn run(&mut self, input: &[f32], out: &mut Vec<i16>) {
        let Some(&end) = input.last() else {
            return;
        };
        let sample = |i: isize| match i {
            -1 => self.last,
            i => input[i as usize],
        };
        let len = input.len() as f64;
        while self.at < len - 1.0 {
            let i = self.at.floor();
            let (a, b) = (sample(i as isize), sample(i as isize + 1));
            let s = a + (b - a) * (self.at - i) as f32;
            out.push((s * 32768.0).clamp(-32768.0, 32767.0) as i16);
            self.at += self.step;
        }
        self.at -= len;
        self.last = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ogg_crc_matches_the_known_value() {
        // The CRC catalogue's value for Ogg's parameters ("123456789").
        assert_eq!(crc(b"123456789"), 0x89a1_897f);
    }

    #[test]
    fn a_written_page_carries_its_checksum() {
        let path = std::env::temp_dir().join(format!(
            "tuigram-record-test-{}-page.ogg",
            std::process::id()
        ));
        let file = File::create(&path).unwrap();
        let mut ogg = Ogg::new(file);
        ogg.packet(b"a packet", 960, true).unwrap();
        drop(ogg);
        let page = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(page.starts_with(b"OggS\0\x04"), "the last page says so");
        let stored = u32::from_le_bytes(page[22..26].try_into().unwrap());
        let mut zeroed = page.clone();
        zeroed[22..26].fill(0);
        assert_eq!(crc(&zeroed), stored, "the page's checksum is its own");
        // Its granule and lacing.
        assert_eq!(
            u64::from_le_bytes(page[6..14].try_into().unwrap()),
            960
        );
        assert_eq!(page[26], 1, "one packet");
        assert_eq!(page[27], 8, "of 8 bytes");
    }

    #[test]
    fn waveform_levels_pack_as_voice_rs_reads_them() {
        let levels: Vec<u8> = (0..100usize).map(|i| ((i * 7) % 32) as u8).collect();
        let packed = pack(&levels);
        // Voice.rs's unpacking, written out here to test against.
        let unpacked: Vec<u8> = (0..packed.len() * 8 / 5)
            .map(|i| {
                let (byte, shift) = (i * 5 / 8, i * 5 % 8);
                let next = packed.get(byte + 1).copied().unwrap_or(0);
                let pair = u16::from(packed[byte]) | u16::from(next) << 8;
                (pair >> shift & 0x1f) as u8
            })
            .collect();
        assert_eq!(unpacked[..100], levels[..]);
    }

    #[test]
    fn a_waveform_scales_to_the_loudest_peak() {
        let mut peaks = vec![0u16; 100];
        peaks[50] = 1000;
        let levels_b64 = waveform(&peaks);
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&levels_b64)
            .unwrap();
        assert_eq!(bytes.len(), 63, "100 levels of 5 bits");
        // The bucket with the peak is loudest.
        let loud = (0..bytes.len() * 8 / 5)
            .map(|i| {
                let (byte, shift) = (i * 5 / 8, i * 5 % 8);
                let next = bytes.get(byte + 1).copied().unwrap_or(0);
                ((u16::from(bytes[byte]) | u16::from(next) << 8) >> shift & 0x1f) as u8
            })
            .max()
            .unwrap();
        assert_eq!(loud, 31);
        assert!(waveform(&[]).is_empty(), "nothing heard, no waveform");
    }

    #[test]
    fn a_recording_written_is_one_voice_rs_reads() {
        // A recording of a sine, made without a microphone: the Ogg writer
        // and the Opus encoding as record() does them, read back by the
        // player.
        let mut encoder =
            ::opus::Encoder::new(RATE, ::opus::Channels::Mono, ::opus::Application::Voip).unwrap();
        let preskip = encoder.get_lookahead().unwrap_or(0).max(0) as u64;
        let path =
            std::env::temp_dir().join(format!("tuigram-record-test-{}.ogg", std::process::id()));
        let file = File::create(&path).unwrap();
        let mut ogg = Ogg::new(file);
        ogg.head(preskip as u16).unwrap();
        let mut samples = 0u64;
        let mut pending: Option<(Vec<u8>, u64)> = None;
        for frame in 0..50 {
            let pcm: Vec<i16> = (0..FRAME)
                .map(|i| {
                    let t = (frame * FRAME + i) as f64 / f64::from(RATE);
                    (f64::sin(t * 440.0 * std::f64::consts::TAU) * 8000.0) as i16
                })
                .collect();
            let packet = encoder.encode_vec(&pcm, 4000).unwrap();
            samples += FRAME as u64;
            if let Some((last, end)) = pending.replace((packet, samples)) {
                ogg.packet(&last, granule(end, preskip), false).unwrap();
            }
        }
        let (last, end) = pending.take().unwrap();
        ogg.packet(&last, granule(end, preskip), true).unwrap();
        drop(ogg);

        let file = File::open(&path).unwrap();
        let mut sound = crate::voice::OggOpus::new(std::io::BufReader::new(file)).unwrap();
        let mut heard = Vec::new();
        let mut out = Vec::new();
        while sound.next(&mut out).unwrap() {
            heard.extend_from_slice(&out);
        }
        std::fs::remove_file(&path).unwrap();
        // The second of sound, give or take the warm-up.
        let expect = 50 * FRAME - preskip as usize;
        assert!(
            heard.len().abs_diff(expect) <= FRAME,
            "{} vs {expect}",
            heard.len()
        );
        // And it is the sine, not silence.
        assert!(heard.iter().any(|&s| s.unsigned_abs() > 4000));
    }

    #[test]
    fn resampling_keeps_the_length_in_time() {
        let mut resampler = Resampler::new(44_100, 48_000);
        let mut out = Vec::new();
        let second: Vec<f32> = (0..44_100)
            .map(|i| f32::sin(i as f32 / 44_100.0 * 440.0 * std::f32::consts::TAU))
            .collect();
        for chunk in second.chunks(441) {
            resampler.run(chunk, &mut out);
        }
        assert!(
            (47_990..=48_000).contains(&out.len()),
            "a second stays a second: {}",
            out.len()
        );
    }

    #[test]
    fn stale_recordings_are_removed_but_fresh_ones_kept() {
        let dir =
            std::env::temp_dir().join(format!("tuigram-record-test-{}-stale", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("tuigram-voice-1-2.ogg");
        let other = dir.join("other.ogg");
        std::fs::write(&old, b"x").unwrap();
        std::fs::write(&other, b"x").unwrap();
        let now = SystemTime::now();
        // An hour ago is stale.
        File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(now - KEEP - Duration::from_secs(60))
            .unwrap();
        clean_stale(&dir, now);
        assert!(!old.exists(), "an hour-old recording is removed");
        assert!(other.exists(), "other files are left alone");
        let fresh = dir.join("tuigram-voice-3-4.ogg");
        std::fs::write(&fresh, b"x").unwrap();
        clean_stale(&dir, now);
        assert!(fresh.exists(), "a fresh one may be a live tuigram's");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_take_deletes_its_file_unless_taken() {
        let path = temp_path();
        std::fs::write(&path, b"x").unwrap();
        {
            let take = Take {
                path: path.clone(),
                duration: 1,
                waveform: String::new(),
            };
            assert_eq!(take.path, path);
        }
        assert!(!path.exists(), "dropped, the file is gone");
        std::fs::write(&path, b"x").unwrap();
        let take = Take {
            path: path.clone(),
            duration: 1,
            waveform: String::new(),
        };
        let kept = take.into_path();
        assert!(kept.exists(), "taken, the file stays");
        std::fs::remove_file(&kept).unwrap();
    }
}

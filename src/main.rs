mod app;
mod attach;
mod big_emoji;
mod buttons;
mod chats;
mod chime;
mod clipboard;
mod comments;
mod complete;
mod config;
mod demo;
mod dice;
mod draft;
mod global_search;
mod images;
mod info;
mod lang;
mod messages;
mod motion;
mod mouse;
mod notify;
mod opus;
mod pepper;
mod picker;
mod pins;
mod poll;
mod proxy;
mod reactions;
mod record;
mod rights;
mod schedule;
mod search;
mod secret;
mod seen;
mod select;
mod service;
mod settings;
mod sound;
mod stickers;
mod term;
mod text;
mod tg;
mod theme;
mod tmux;
mod topics;
mod ui;
mod video;
mod viewer;
mod voice;
mod who_reacted;

use std::io::{Write, stdout};

use anyhow::Result;
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use ratatui_image::picker::Picker;
use ratatui_image::picker::cap_parser::QueryStdioOptions;

#[tokio::main]
async fn main() -> Result<()> {
    // A missing .env is fine: the variables can also come from the shell.
    config::load_dotenv();
    match std::env::args().nth(1).as_deref() {
        None => {}
        Some("-h" | "--help") => return print(&help()?),
        Some("-V" | "--version") => {
            return print(&format!("tuigram {}\n", env!("CARGO_PKG_VERSION")));
        }
        Some("--demo") => return demo::run().await,
        Some(other) => anyhow::bail!("unknown argument {other:?}; see tuigram --help"),
    }

    // Load config and start TDLib before taking over the terminal, so setup
    // errors print as normal text.
    let config = config::Config::load()?;
    let data_dir = config.data_dir.clone();
    let settings_path = settings::path(&config.data_dir);
    let settings = settings::Settings::load(&settings_path)?;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let env_keys = config.api_keys.clone();
    let outbox = config.data_dir.join("outbox");
    let tdlib_dirs: std::sync::Arc<[std::path::PathBuf]> = tg::tdlib_dirs(&config.data_dir).into();
    clipboard::clean_outbox(&outbox);
    let tg = tg::Tg::start(config, tx).await?;

    let mut terminal = term::init();
    // The title shows unread chats while tuigram runs, then goes back.
    notify::send(notify::SAVE_TITLE);
    notify::send(&notify::title(0));
    // A panic, on any thread but an image decoder's or the voice player's
    // (caught there), ends the app: the terminal is put back, then
    // the message is printed without control characters, since it can quote
    // text from a message. Carrying on after a background thread died would
    // leave the screen restored under a running app. Everything here may
    // fail with the terminal already gone: it's ignored, a panic inside the
    // hook would abort (ratatui's `restore()` prints on failure, and that
    // print panics on a closed stderr).
    std::panic::set_hook(Box::new(|info| {
        if images::panic_is_contained() {
            return;
        }
        let _ = execute!(
            stdout(),
            PopKeyboardEnhancementFlags,
            DisableBracketedPaste,
            DisableFocusChange,
            DisableMouseCapture
        );
        notify::send(notify::RESTORE_TITLE);
        term::restore();
        tmux::restore();
        let _ = writeln!(
            std::io::stderr(),
            "tuigram crashed: {}",
            text::clean(&info.to_string())
        );
        tg::offline_now();
        std::process::exit(101);
    }));
    // Ask the terminal which image protocol it speaks (Kitty on Ghostty) and its
    // cell size in pixels. Must happen before key reading starts.
    tmux::save();
    let over_ssh = chime::over_ssh(|name| std::env::var(name).ok());
    let (picker, tmux_asked) = ask_terminal(over_ssh);
    // The protocol found, for the tmux client-attached hook that re-runs
    // tuigram when it started detached and no terminal answered the query.
    let _ = config::write_whole(
        &data_dir.join("terminal-protocol"),
        format!("{:?}", picker.protocol_type()).as_bytes(),
    );
    // Until `put_back`, an error printed goes nowhere (`term::init`).
    let enhanced = match take_input() {
        Ok(enhanced) => enhanced,
        Err(e) => {
            put_back(false);
            return Err(e.into());
        }
    };

    let (image_tx, image_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut images = images::Images::new(picker, image_tx);
    images.tdlib_keeps_files_in(std::sync::Arc::clone(&tdlib_dirs));
    // Measured against the answer, to tell later when cells change size.
    images.measured(images::measure_cells());
    let (clipboard_tx, clipboard_rx) = tokio::sync::mpsc::unbounded_channel();
    let clipboard = clipboard::Clipboard::new(clipboard_tx, outbox, tdlib_dirs);
    let (voice_tx, voice_rx) = tokio::sync::mpsc::unbounded_channel();
    let player = voice::Player::new(voice_tx, voice::Output::Speakers);
    let (video_tx, video_rx) = tokio::sync::mpsc::unbounded_channel();
    let app = app::App::new(
        tg,
        images,
        player,
        clipboard,
        settings,
        settings_path,
        env_keys,
        video_tx,
        over_ssh,
    );
    let result = app
        .run(
            &mut terminal,
            tmux_asked,
            rx,
            image_rx,
            clipboard_rx,
            voice_rx,
            video_rx,
        )
        .await;

    put_back(enhanced);
    result
}

/// How long the startup query waits for the terminal over SSH, in ms, where
/// its answer takes the link's round trip. ratatui-image waits 2 s in all.
const QUERY_OVER_SSH: i32 = 6_000;

/// Asks the terminal which image protocol it speaks and its cells' size in
/// pixels, as [`query_options`] says, and inside tmux the one kind of
/// terminal the query reached (`tmux::asked`), from the clients showing the
/// pane just before and after it.
fn ask_terminal(over_ssh: bool) -> (Picker, Option<String>) {
    let showing = tmux::clients();
    let shown = showing.as_ref().is_none_or(|clients| !clients.is_empty());
    let picker = Picker::from_query_stdio_with_options(query_options(over_ssh, shown))
        .unwrap_or_else(|_| Picker::halfblocks());
    (picker, tmux::asked(showing, tmux::clients()))
}

/// What the startup query asks the terminal: over SSH, also whether kitty
/// images can go compressed, since deflating costs less than the link,
/// which carries every photo's pixels. It waits longer there, if a terminal
/// is `shown` the pane: an answer that comes after it gave up would be read
/// as keys. A detached tmux pane's query reaches none.
fn query_options(over_ssh: bool, shown: bool) -> QueryStdioOptions {
    let usual = QueryStdioOptions::default();
    QueryStdioOptions {
        kitty_compression: over_ssh,
        timeout_ms: match over_ssh && shown {
            true => QUERY_OVER_SSH,
            false => usual.timeout_ms,
        },
        ..usual
    }
}

/// Asks the terminal for what tuigram reads, and says whether it reports
/// Shift-Enter apart from Enter.
fn take_input() -> std::io::Result<bool> {
    // Pasted text arrives as one event instead of keystrokes, so a pasted line
    // break can't send a half-written message.
    execute!(stdout(), EnableBracketedPaste)?;
    // Read receipts wait while the terminal window is in the background, on
    // terminals that report focus changes.
    execute!(stdout(), EnableFocusChange)?;
    // Clicks and the wheel work the panes; selecting text with the mouse
    // still works, over Shift, as in every terminal app that reads the mouse.
    execute!(stdout(), EnableMouseCapture)?;
    // Terminals with the kitty keyboard protocol (kitty, Ghostty, WezTerm…)
    // can then report Shift-Enter separately from Enter.
    let enhanced = crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false);
    if enhanced {
        execute!(
            stdout(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
    }
    Ok(enhanced)
}

/// Gives the terminal back as tuigram found it, `enhanced` with the keyboard
/// flags [`take_input`] pushed, so what's printed next shows.
fn put_back(enhanced: bool) {
    if enhanced {
        let _ = execute!(stdout(), PopKeyboardEnhancementFlags);
    }
    let _ = execute!(
        stdout(),
        DisableBracketedPaste,
        DisableFocusChange,
        DisableMouseCapture
    );
    notify::send(notify::RESTORE_TITLE);
    term::restore();
    tmux::restore();
}

/// Writes to stdout. A reader that stops early (`tuigram --help | head -1`,
/// `grep -q`) is fine, where `println!` would panic on the closed pipe.
fn print(text: &str) -> Result<()> {
    match stdout().lock().write_all(text.as_bytes()) {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        result => Ok(result?),
    }
}

fn help() -> Result<String> {
    // CI checks for this wording to make sure release binaries have the key.
    let keys = if config::built_in_keys().is_some() {
        "This build comes with tuigram's own API key, so you only need to log in.
To use your own key instead, set TG_API_ID and TG_API_HASH."
    } else {
        "This build has no API key: on first run, tuigram asks for your Telegram
API ID and hash, which you get once at https://my.telegram.org (API
development tools). Or install the ready-made app, which has one:
  cargo binstall tuigram-cli"
    };
    Ok(format!(
        "tuigram {version}
Telegram in your terminal, with vim-style keys.

Usage: tuigram [-h | --help] [-V | --version] [--demo]

Inside the app, the status bar lists the keys for wherever you are;
press ? for settings and q to quit.

--demo shows made-up chats without logging in or touching your session:
1-9 and 0 switch scenes, Tab or h/l go through them all (the forum too),
t changes the theme, q quits.

{keys}

Your login session, API credentials, downloaded files and settings are
kept in this folder, and your own color themes in its themes folder:
  {data}

Environment:
  TG_DATA_DIR    keep them somewhere else
  TG_API_ID      your own API key, used before saved or built-in ones
  TG_API_HASH
  TG_PROXY       connect through a proxy where Telegram is blocked:
                 socks5://[user:password@]host:port, http://host:port
                 or a t.me/proxy link (inside the app: :proxy)
",
        version = env!("CARGO_PKG_VERSION"),
        data = config::shown(&config::data_dir()?),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn over_ssh_the_startup_query_waits_longer_for_its_answer() {
        let usual = QueryStdioOptions::default().timeout_ms;
        assert!(query_options(true, true).timeout_ms > usual);
        assert_eq!(query_options(false, true).timeout_ms, usual, "locally");
        assert_eq!(query_options(true, false).timeout_ms, usual, "detached");
    }
}

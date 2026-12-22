# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

tuigram: a Telegram *user* client (not a bot) for the terminal, built on TDLib (`tdlib-rs`) and ratatui, with vim-style modes. Published on crates.io as `tuigram-cli` (the name `tuigram` was taken); the binary is `tuigram`.

## Never run the app against the real session

The data directory holds the user's logged-in Telegram session: the platform app-data dir (`tuigram --help` prints it), or `TG_DATA_DIR` if set (e.g. `./.tdlib`). Running the binary reads their chats and sends read receipts (`view_messages`) to real people. Do not `cargo run` to check a change; verify with tests that render into ratatui's `TestBackend` (see existing tests in `src/ui/`). Ask the user to run the app when a change needs to be seen live, or `cargo run -- --demo`, which never starts TDLib.

## Commands

```sh
cargo build                      # the first one downloads a prebuilt TDLib
cargo test                       # all tests
cargo test search_matches        # tests whose name contains the string
cargo clippy --all-targets       # keep it warning-free
cargo fmt
cargo install --path .           # puts `tuigram` on PATH (~/.cargo/bin)
```

## Read the area's notes before changing it

This file holds what applies everywhere. How each area works, and the exact rules its code keeps, are in `docs/dev/`. **Before changing code in an area, read its notes in full**; most of what's there is a gotcha or an invariant the code alone doesn't show.

| Area | Code (`src/`) | Notes (`docs/dev/`) |
|---|---|---|
| Event loop, drawing to the terminal, TDLib wrapper, login, modes and keys, panics, mouse | `app.rs`, `main.rs`, `term.rs`, `tg.rs`, `mouse.rs`, `ui/qr.rs` | `app.md` |
| Build, API keys, `TG_*` settings, data folder, files tuigram writes or deletes | `../build.rs`, `config.rs`, `settings.rs` | `config.md` |
| Chat list, folders, mutes, verdicts, chat info | `chats.rs`, `info.rs`, `ui/chat_list.rs`, `ui/info.rs` | `chats.md` |
| Messages: history, replies, edits, albums, formatting, service messages, pins, polls, `gs`, `v` | `messages.rs`, `text.rs`, `service.rs`, `pins.rs`, `poll.rs`, `seen.rs`, `select.rs`, `ui/seen.rs`, `ui/select.rs` | `messages.md` |
| Read receipts, online, typing, unread messages, `gu` / `gm` / `ge` | `app.rs`, `messages.rs`, `topics.rs` | `presence.md` |
| Composer: drafts, completion, stickers, emoji, dice, files, clipboard, scheduling | `draft.rs`, `complete.rs`, `stickers.rs`, `big_emoji.rs`, `dice.rs`, `attach.rs`, `clipboard.rs`, `schedule.rs`, `ui/stickers.rs`, `ui/scheduled.rs` | `sending.md` |
| Opening links and files, `s` / `f` picker, joining, forwarding | `picker.rs` | `links.md` |
| Comments under channel posts | `comments.rs` | `comments.md` |
| Forum topics | `topics.rs`, `ui/topics.rs` | `topics.md` |
| Reactions and who reacted | `reactions.rs`, `who_reacted.rs`, `ui/who_reacted.rs` | `reactions.md` |
| Bot buttons, web apps, games | `buttons.rs` | `bots.md` |
| Secret chats, view-once media, self-destruct timers | `secret.rs` | `secret.md` |
| Search in a chat, media browser | `search.rs` | `search.md` |
| Images, kitty / sixel, tmux passthrough, photo viewer | `images.rs`, `tmux.rs`, `viewer.rs`, `ui/viewer.rs` | `images.md` |
| Voice messages, recording, video messages, video stickers | `voice.rs`, `sound.rs`, `record.rs`, `opus/`, `video.rs`, `pepper.rs` | `voice-video.md` |
| Notifications and their sound | `notify.rs`, `chime.rs` | `notifications.md` |
| Proxy and connection state | `proxy.rs` | `proxy.md` |
| Layout, animations, themes, translations, `?` popup, demo | `ui/mod.rs`, `ui/messages.rs`, `ui/motion.rs`, `ui/help.rs`, `motion.rs`, `theme.rs`, `lang.rs`, `lang/`, `demo.rs` | `rendering.md` |
| Making a release, updating `tdlib-rs` | `../.github/workflows/release.yml` | `releasing.md` |

`app.rs` has code for every area, and areas share functions: `rg -n 'name_of_the_function' docs/dev` finds every rule about one before you change it.

## Architecture in short

- All state lives in `App`; its loop (`App::run`) takes one event, changes the state and redraws. Nothing else mutates it.
- TDLib requests are spawned, never awaited by the UI. Results come back as `TgEvent`s carrying what was asked, so stale ones are dropped.
- TDLib `Message`s become `Msg`s once, on arrival. A chat's loaded messages (`OpenChat.messages`) are always one unbroken stretch of history.
- Selections are kept by id (chat, topic, message), never by row, since rows move as updates arrive.
- Keys go to the first modal layer open (`App::layer`). A new popup goes in `App::layer`, `App::popup_open` and `App::close_popups`.
- A key added or changed is updated in the status bar's hints, `SHORTCUTS` (`ui/help.rs`) and the README.
- Every word tuigram shows goes through `lang::t` / `f` / `n` / `tc`, with an entry in both `lang/ru.rs` and `lang/vi.rs`.
- Drawing uses `Colors` roles, never palette names.

## Security

Everything another Telegram user sends is untrusted: text, names, chat titles, file names, links, files, images. These hold everywhere; the area's notes have the details and the reasons.

- **Text** from others goes through `text::clean` before it's shown or copied, and must never pass for tuigram's own words, a link's host, a date, an event, Telegram's verdict or "you".
- **Links and files** open only through `open_externally`, never a shell. Only `SAFE_TO_OPEN` types and undisguised links open without a `Confirm`. Over SSH nothing opens on the server.
- **Senders' bytes** (images, audio, video) are decoded within the size limits and inside `images::contained`; ffmpeg and mpv get them only with the strict options in `video.rs`.
- **Read receipts** go out only from `App::mark_seen`, never while nobody is there or something covers the chat, and from `App::read_up_to` (`R`, after its `Confirm`). Don't call `view_messages` anywhere else.
- **Online status** goes out only from `App::update_online` (and offline from `Tg::close` and the panic hook), **typing** only from `App::set_typing`.
- **`openMessageContent`** tells the sender their media was opened and starts its timer: only once it's really shown or heard, with someone there.
- **Files** go out only from `OpenChat.attachments`, on Enter; a voice recording only after its `Confirm`.
- **Joining, leaving, web apps, `R` on a whole chat, a proxy from a link or `:proxy`** always ask first. A `Confirm` names what it's about where a long or spoofed name can't hide it, with Telegram's verdict.
- **Secret chats**: no link previews (Telegram's servers would see the link), nothing of what's said in a notification, no forwarding out, and no timer started unseen. Media shown only while open is never handed to another app or copied.
- **A proxy** that's set but can't be used keeps TDLib from connecting at all; it never falls back to a direct connection.
- **API credentials** may never be committed or end up in the published crate.
- **Its own files**: `settings.toml` can hold API keys, so it's written 0600 through a rename (`config::write_whole`). tuigram deletes only files whose names it made up itself.

## How to work

Most bugs a review finds break a rule this file or `docs/dev/` already states, so more rule text isn't the cure. These are the steps that stop one while the code is being written.

1. **Fix the class, not the case.** Reproduce the bug, then ask why until the answer is a wrong decision in the code. `rg` every other place that makes the same decision and fix them in the one function they share. A guard, default, clamp, `unwrap_or` or `let _ =` added where the symptom showed is a fix only when the state it handles is allowed to exist; otherwise find what produced that state. Never widen an existing check (`SAFE_TO_OPEN`, `App::busy`, a size limit) to make new code fit.
2. **Every answer may come late, twice, or after its context is gone.** TDLib answers, image encodes, downloads, pastes and timers arrive after the user may have moved on. Before handling one, ask what it does if it comes twice, after the chat or topic changed, after a logout, or while a popup holds the keys, and act on the state as it is now, never on what the request meant to do. That's why answers carry what was asked (`Page`, `generation`, `App.finding`) and anything that takes the keys checks `App::busy`.
3. **A table before another branch.** When a change adds one more arm to an `if` chain, a second flag that must agree with the first, or the same check in a second file, put the fact in one list or table and read it from there (`SAFE_TO_OPEN`, `PICTURE_EXTENSIONS`, `SHORTCUTS`, `App::popup_open`). Leave code alone that's local, clear and not growing.
4. **One checked step at a time.** A fix starts with the test that fails without it: watch it fail, then fix. Longer work is cut into steps that each end in a check you ran (`cargo test <name>`, `cargo clippy --all-targets`), green before the next begins. A fix made after a review is a step like any other: that's where the next review's bugs come from.
5. **Prove it as far as you can.** The real session is off-limits, so done means exercised as far as that allows: the screen rendered into a `TestBackend` and asserted on cells, the event fed to an `App` with a `detached` client, a `--demo` scene for the user to look at. A clean build and green tests aren't that on their own. Read a check's output whole (piping `cargo test` through `rg` can hide a red test), and when a check surprises you, doubt how you looked before you doubt the code. Say what you couldn't run, and ask the user to try what only the live app shows.
6. **A test must be able to fail.** Break the behavior a new test guards, watch it go red, restore. The expected value comes from the requirement, never from the code under test or from data the test built itself, and a "never happens" assertion is paired with the case where it does.

## KISS, DRY and comments

The house style is the plainest idiom that works: no premature abstraction, no speculative settings or flags, no error handling for cases that can't happen. Simplifying without changing behavior is welcome.

Reach for the one home a job already has before writing another:
- Text from another user, shown or copied: `text::clean` (`one_line` for a single row); in a notification, `notify::escape`.
- A link or file leaving tuigram: `open_externally`, never a shell; a downloaded file: `mark_downloaded`; a link's host: `link_host`.
- Boxes: `ui::bordered`; labels on a background: `ui::pill`; a popup starts with `ui::Cover` and goes in both `App::popup_open` and `App::close_popups`.
- A TDLib request: `Tg::spawn` or `Tg::task`, never awaited by the UI; decoding a sender's bytes: `images::contained`; reading a file the user names: `config::read_small`.
- What goes out to other people (read receipts, online status, typing, files) goes out from the one place Security names. A second caller is a bug even when it works.

Comments say why, never what: the code names itself. A new or changed `//` comment is at most 2 lines and doesn't restate identifiers or the task at hand; longer rationale goes in the area's notes in `docs/dev/`, this file only if it holds everywhere. Keep the rationale that's real: gotchas, invariants, why TDLib is asked in this order. Doc comments (`///`) describe behavior as the user sees it, at any length. Comments already in the tree stay as they are until their code changes. When behavior changes, `rg` its identifiers and its old wording across comments, this file, `docs/dev/`, the README, the status bar hints and `SHORTCUTS` in the same commit, and a comment saying something is guaranteed names what guarantees it.

## Conventions

- Rust 2024 edition; `let` chains are used freely.
- Test names are sentences (`own_messages_sit_on_the_right_and_others_on_the_left`). UI tests render into a `TestBackend` buffer and assert on rows/cells.
- tdlib-rs `Message` has no `Default`, so logic that takes messages is written to accept already-converted `Msg`s where it needs testing (see `OpenChat::add_page`).

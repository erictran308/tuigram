# AGENTS.md

Guidance for coding agents working in this repository. Details live in `docs/internals/`, one file per part of tuigram, so a session loads only what its task needs.

tuigram: a Telegram *user* client (not a bot) for the terminal, built on TDLib (`tdlib-rs`) and ratatui, with vim-style modes. Published on crates.io as `tuigram-cli` (the name `tuigram` was taken); the binary is `tuigram`.

## Never run the app against the real session

The data directory holds the user's logged-in Telegram session: the platform app-data dir (`tuigram --help` prints it), or `TG_DATA_DIR` if set (e.g. `./.tdlib`). Running the binary reads their chats and sends read receipts (`view_messages`) to real people. Do not `cargo run` to check a change; verify with tests that render into ratatui's `TestBackend` (see existing tests in `src/ui/`). Ask the user to run the app when a change needs to be seen live, or `cargo run -- --demo`, which never starts TDLib.

## Commands

```sh
cargo build
cargo test                       # all tests
cargo test search_matches        # tests whose name contains the string
cargo clippy --all-targets       # keep it warning-free
cargo fmt
cargo install --path .           # puts `tuigram` on PATH (~/.cargo/bin)
cargo package --list             # check what would be published
```

## Before you change a part, read its doc

Read the docs whose rows cover the behavior you're changing, not the others. Go by "Read it for" first: `app.rs`, `tg.rs` and `ui/mod.rs` hold code for every part. A doc's rules bind as much as the ones here. When behavior changes, update its doc in the same commit.

| Doc | Read it for | Source |
|---|---|---|
| [docs/internals/security.md](docs/internals/security.md) | untrusted text, slicing it, scam / verified badges, confirmation popups (`Confirm`), opening links and files, files tuigram writes, panics | `text.rs`, `term.rs`, `config.rs`, anything showing or opening what others sent |
| [docs/internals/config.md](docs/internals/config.md) | building, TDLib linking, API keys, `TG_*`, the data folder, the login's API key steps | `config.rs`, `settings.rs`, `build.rs`, `Cargo.toml`, `.github/workflows/release.yml` |
| [docs/internals/app.md](docs/internals/app.md) | event loop, drawing graphemes, TDLib requests, modes, keys, popups, mouse, login and logout, `--demo` | `app.rs`, `main.rs`, `term.rs`, `tg.rs`, `mouse.rs`, `demo.rs`, `ui/help.rs`, `ui/qr.rs` |
| [docs/internals/read-receipts.md](docs/internals/read-receipts.md) | what is marked read and when, online and typing status, going offline on every way out (quit, signals, panics), `gu` / `gm` / `ge`, `R` in the chat list, reading a forum's topics | `app.rs`, `messages.rs`, `topics.rs` |
| [docs/internals/proxy.md](docs/internals/proxy.md) | connection state, proxies, what to check again when TDLib changes | `proxy.rs` |
| [docs/internals/chat-list.md](docs/internals/chat-list.md) | chat list, folders, picker, forwarding, t.me links, joining, chat info | `chats.rs`, `picker.rs`, `info.rs`, `ui/chat_list.rs`, `ui/info.rs` |
| [docs/internals/messages.md](docs/internals/messages.md) | history, replies, drafts, edits, albums, formatting, service messages, selection, pins, polls, link previews, last seen, failed messages | `messages.rs`, `draft.rs`, `service.rs`, `select.rs`, `ui/select.rs`, `pins.rs`, `poll.rs` |
| [docs/internals/comments.md](docs/internals/comments.md) | a channel post's comments, `Pane` | `comments.rs` |
| [docs/internals/topics.md](docs/internals/topics.md) | forums | `topics.rs`, `ui/topics.rs` |
| [docs/internals/bots.md](docs/internals/bots.md) | bot buttons, web apps, games | `buttons.rs` |
| [docs/internals/secret-chats.md](docs/internals/secret-chats.md) | secret chats, view-once media, self-destruct timers, what can't be copied | `secret.rs` |
| [docs/internals/reactions.md](docs/internals/reactions.md) | reactions, `gr`, `gs` | `reactions.rs`, `who_reacted.rs`, `ui/who_reacted.rs`, `seen.rs`, `ui/seen.rs` |
| [docs/internals/stickers.md](docs/internals/stickers.md) | stickers, lone emoji, dice | `stickers.rs`, `ui/stickers.rs`, `big_emoji.rs`, `dice.rs` |
| [docs/internals/composer.md](docs/internals/composer.md) | completion, attaching files, sending, refused messages, what you may send where, clipboard | `complete.rs`, `attach.rs`, `clipboard.rs`, `rights.rs` |
| [docs/internals/scheduled.md](docs/internals/scheduled.md) | `:schedule`, `:scheduled` | `schedule.rs`, `ui/scheduled.rs` |
| [docs/internals/search.md](docs/internals/search.md) | search, `S` (every chat), `has:` media browser | `search.rs`, `global_search.rs`, `ui/global_search.rs` |
| [docs/internals/rendering.md](docs/internals/rendering.md) | layout, bubbles, boxes, pills, animations | `ui/mod.rs`, `ui/messages.rs`, `motion.rs`, `ui/motion.rs` |
| [docs/internals/images.md](docs/internals/images.md) | decoding, images sent as files, kitty / sixel, tmux, SSH, photo viewer | `images.rs`, `tmux.rs`, `viewer.rs`, `ui/viewer.rs` |
| [docs/internals/voice.md](docs/internals/voice.md) | playing and recording voice messages, sound output | `voice.rs`, `sound.rs`, `record.rs`, `opus/` |
| [docs/internals/video.md](docs/internals/video.md) | video messages, video stickers, Pepper, `O` (show in the file manager) | `video.rs`, `pepper.rs` |
| [docs/internals/notifications.md](docs/internals/notifications.md) | notifications, their sound, the window title | `notify.rs`, `chime.rs` |
| [docs/internals/themes.md](docs/internals/themes.md) | themes, color roles, the `?` popup's settings and search | `theme.rs`, `themes/`, `ui/help.rs` |
| [docs/internals/languages.md](docs/internals/languages.md) | every word tuigram shows, translations | `lang.rs`, `lang/` |
| [docs/internals/memory.md](docs/internals/memory.md) | memory measurements | |

## Rules that hold everywhere

- Everything another Telegram user sends is untrusted: text, names, chat titles, file names, links, files, images.
- API credentials may never be committed or end up in the published crate (both are public).
- `view_messages`, `send_chat_action`, the `online` option and `openMessageContent` (`Tg::open_content`: media was opened, which starts self-destruct timers) tell other people something. Each is called only from the places its doc names; don't add another. The first three are in [docs/internals/read-receipts.md](docs/internals/read-receipts.md), the last in [docs/internals/voice.md](docs/internals/voice.md), [docs/internals/video.md](docs/internals/video.md) and [docs/internals/secret-chats.md](docs/internals/secret-chats.md).
- What can send to a secret chat checks `App::cant_send` first: one that's pending or closed takes nothing. Nothing is forwarded out of any secret chat, which is a check of its own on the chat it comes from (`Chats::is_secret`). See [docs/internals/secret-chats.md](docs/internals/secret-chats.md).
- What acts on a message may be acting on a comment, so it doesn't go by `App.open` alone: [docs/internals/comments.md](docs/internals/comments.md) says how a key, a popup and an answer each find their pane, and what stays the chat's. An answer about a place (a page, a bot's answer, a paste) also checks the topic or thread it was asked for (`OpenChat::destination`).
- Anything sent goes where it was written (`OpenChat::destination` of that pane: a chat, a forum topic, [docs/internals/topics.md](docs/internals/topics.md), or a comments thread, [docs/internals/comments.md](docs/internals/comments.md)) or recorded (the chat or forum topic its `Recording` keeps), not what's open once a `Confirm` is answered. A forward goes to the chat picked.
- What TDLib later says of a message (sent, edited, reacted to, deleted) goes to every place showing its chat, through `App::shown_of`, never to `App.open` alone. A new message goes only to the pane whose topic or thread it's in ([docs/internals/comments.md](docs/internals/comments.md)).
- Any word tuigram shows goes through `lang::t` and its siblings, with an entry in every table ([docs/internals/languages.md](docs/internals/languages.md)).

## How to work

Most bugs a review finds break a rule these files already state, so more rule text isn't the cure. These are the steps that stop one while the code is being written.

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
- What goes out to other people (read receipts, online status, typing, files, media opened) goes out only from the places its doc names (read-receipts, composer, voice, video, secret-chats). A caller its doc doesn't name is a bug even when it works.

Comments say why, never what: the code names itself. A new or changed `//` comment is at most 2 lines and doesn't restate identifiers or the task at hand; longer rationale goes in the part's `docs/internals/` file. Keep the rationale that's real: gotchas, invariants, why TDLib is asked in this order. Doc comments (`///`) describe behavior as the user sees it, at any length. Comments already in the tree stay as they are until their code changes. When behavior changes, `rg` its identifiers and its old wording across comments, this file, `docs/internals/`, `THREAT-MODEL.md`, the README, the status bar hints and `SHORTCUTS` in the same commit, and a comment saying something is guaranteed names what guarantees it.

## Conventions

- Rust 2024 edition; `let` chains are used freely.
- Test names are sentences (`own_messages_sit_on_the_right_and_others_on_the_left`). UI tests render into a `TestBackend` buffer and assert on rows/cells.
- tdlib-rs `Message` has no `Default`, so logic that takes messages is written to accept already-converted `Msg`s where it needs testing (see `OpenChat::add_page`).

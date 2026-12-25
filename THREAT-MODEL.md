# Threat model: tuigram
<!-- threat-model-format: 1 -->

## System
tuigram is a Telegram *user* client (not a bot) for the terminal: one Rust binary on TDLib (linked statically) and ratatui, for macOS, Linux and Windows.
One person runs it in their own terminal, often inside tmux and sometimes over SSH. It holds that person's logged-in Telegram session in a data folder on their computer.
It talks only to Telegram, through TDLib, or through a proxy the user sets. It has no server, accounts or telemetry of its own.
Release binaries are built only by `.github/workflows/release.yml` and carry tuigram's API key, masked at build time (`build.rs`). Builds from source (`cargo install`) have no key.
Code that doesn't ship: tests (`#[cfg(test)]`). `src/demo.rs` (`--demo`) ships, but it never starts TDLib.

## Principals
- P1 Another Telegram user, or a group's or channel's admins and members. Controls: everything they send or set: message text and its entities, names, usernames, chat titles, bios, admin titles, files with their names, types and bytes, photos, thumbnails, stickers, voice and video messages, links, link previews, polls, dice, service messages, invite links, proxy links, pinned messages, group permissions, and when they send any of it. Trusted for: nothing.
- P2 A bot, in its own chat or through inline results in other chats. Controls: what P1 controls, plus its buttons (callback, URL, web app, game, reply buttons), its answers to button presses (toasts, alerts, links) and web app launch addresses. Trusted for: nothing beyond its own chat. A web app opened from its button is signed in as the user.
- P3 The operator of an MTProto proxy in use. Controls: the transport between TDLib and Telegram, and one sponsored chat in the list. Trusted for: carrying TDLib's already-encrypted connection.
- P4 Another account on the same computer. Controls: shared temporary folders (`/tmp`, `/dev/shm`), folders they can create before tuigram does, process command lines they can read, and on Windows a `\\server\share` path's server. Trusted for: nothing.
- P5 The folder tuigram is started in, such as a cloned repository, and any file or folder the user points it at (an attach path, a theme or sound file, a file manager's drop, a paste). Controls: a `.env` in that folder (read by development builds only), and the contents of those files. Trusted for: nothing, unless the user picked that file.
- P6 The user at the keyboard, their `settings.toml` and their `TG_*` environment variables. Trusted for: everything. A paste may arrive as keystrokes (always on Windows, where there's no bracketed paste), so pasted text is P5, not P6.
- P7 TDLib and Telegram's servers. Trusted for: authentication, transport and the meaning of TDLib's answers. Their bugs belong upstream (N1). An answer may still arrive late, twice, or after its context is gone (G1).

## Assets
- A1 The Telegram session (TDLib's database in the data folder) and the API key in `settings.toml`: whoever has them can act as the user.
- A2 The user's computer: code running, a file opened without asking, the terminal controlled by escape sequences.
- A3 The user's presence: read receipts, online status, typing, and "opened" or "listened" reports for media, none of which may go out while the user isn't there.
- A4 What the screen says: untrusted text must not pass for tuigram's own words, warnings, verdicts or marks.
- A5 What goes out under the user's name: messages, files, voice recordings, forwards, joins, button presses, web app sign-ins (name, username, photo, language).
- A6 Secret chats: content and keys stay on this device, and self-destruct timers don't start unseen.
- A7 The route to Telegram: where a proxy is set, nothing connects without it.
- A8 The user's clipboard and the files tuigram writes or deletes.

## Wanted
- W1 Something another user sends runs code, opens something without asking, or garbles the terminal. Where: S1, S2, S3. Why: SECURITY.md, "What counts".
- W2 Messages marked read, the user shown online or typing, or media reported opened while the user is away or hasn't seen it. Where: S4. Why: SECURITY.md, "What counts".
- W3 The session or API key read, replaced or left where another account can reach it. Where: S7, S8. Why: SECURITY.md, "What counts".
- W4 Files, messages, voice recordings or joins sent that the user didn't pick, or sent to another chat or topic than the one they meant. Where: S2, S5. Why: SECURITY.md, "What counts"; AGENTS.md, Rules that hold everywhere, and the doc its table names for each part that sends, docs/internals/composer.md first.
- W5 Untrusted text that passes for tuigram's own words, a link's real host, a Telegram verdict, a date, an event or "you". Where: S1, S2, S6. Why: docs/internals/security.md, and the doc AGENTS.md's table names for each part that shows the text.
- W6 Secret chat content that reaches Telegram's servers or another app (link previews, copies, files opened elsewhere), or a timer started unseen. Where: S1, S2, S3, S4, S5. Why: docs/internals/secret-chats.md, and the doc AGENTS.md's table names for each part it reaches (notifications, images, voice, video, read receipts).
- W7 A connection to Telegram without the configured proxy, or a proxy taken from a message without a `Confirm`. Where: S6. Why: docs/internals/proxy.md, Rules.
- W8 A TDLib answer, download, decode or paste that acts on a chat, topic, popup or session it no longer belongs to. Where: S1-S7. Why: AGENTS.md, How to work, step 2.

## Not wanted
- N1 Defects in TDLib itself. Reason: handled upstream. Source: SECURITY.md ("Bugs in TDLib itself belong at https://github.com/tdlib/td").
- N2 A web app's launch address being readable on the browser's command line by other accounts while that program runs. Reason: accepted risk; every link reaches the browser through `open_externally`. Source: docs/internals/bots.md ("a known limit").
- N3 A file swapped on disk after Enter sends it. Reason: accepted risk; TDLib opens the file later, so only a swap between listing and Enter is caught (`Attachment::swapped`). Source: docs/internals/composer.md, Rules.
- N4 The folders above the data folder. Reason: they're the user's to pick; only the data folder itself is made 0700 (`config::prepare`), as in Telegram Desktop. Source: docs/internals/config.md.
- N5 Advisories against `zip` 8.x. Reason: it's reached only through tdlib-rs's `download-tdlib` build step, which release binaries don't use (`local-tdlib`). Source: `cargo tree --no-default-features --features local-tdlib -i zip` (finds none), `.github/workflows/release.yml`.

## Validation
- V1 A finding names what another user (P1-P5) sends or does, the TDLib update or answer it arrives as, and the path to the effect with `file:line`. Source: SECURITY.md ("Say what someone has to send or do, what happens").
- V2 A presence finding (W2) names the request that goes out (`viewMessages`, `openMessageContent`, the `online` option, `sendChatAction`), its caller, and the state it goes out in: focus, idle time, popup, page loading. (assumed)
- V3 A spoofing finding (W5) shows the cells: what the untrusted text draws, and which of tuigram's own words or marks it passes for. (assumed)
- V4 Check with `cargo test <name>`, using tests that render into ratatui's `TestBackend` or feed events to an `App` with a `Tg::detached` client. Never run the app against a real session: it sends read receipts to real people. `cargo run -- --demo` never starts TDLib. Source: AGENTS.md.
- V5 A claim about how TDLib behaves cites its source for the version tdlib-rs 1.4.0 ships (1.8.61). Without that citation, confidence is at most `medium`. (assumed)

## Surfaces
### S1 Untrusted content on the screen and in notifications
- paths: `src/messages.rs`, `src/text.rs`, `src/service.rs`, `src/poll.rs`, `src/reactions.rs`, `src/chats.rs`, `src/info.rs`, `src/topics.rs`, `src/pins.rs`, `src/search.rs`, `src/global_search.rs`, `src/select.rs`, `src/stickers.rs`, `src/complete.rs`, `src/notify.rs`, `src/term.rs`, `src/ui/**`, `src/big_emoji.rs`, `src/dice.rs`, `src/main.rs`, `src/buttons.rs`, `src/app.rs`, `src/lang.rs`, `src/lang/**`, `src/who_reacted.rs`, `src/seen.rs`, `src/motion.rs`
- reached by: P1, P2, P3
- input: message text and entities, names, titles, bios, admin titles, file names, link previews, poll answers, reactions, service messages, notification text.
- invariants:
  - I1 Text from another user that is shown or copied goes through `text::clean`, and single rows through `one_line`. Enforced: `src/text.rs` `clean`, `src/messages.rs` `one_line`, `normalize`.
  - I2 Notification text can't end its escape code early or style a desktop popup. Enforced: `src/notify.rs` `escape`, `markup_as_text`, `desktop_title`.
  - I3 Names and titles in service messages are parts of their own, never read as a template. Enforced: `src/service.rs` `fill`, `src/ui/messages.rs` `service_lines`.
  - I4 Telegram's verdict (scam, fake, verified) is never cut to make room for a title. One exception: `m`'s popup, in a window too short for all of it, cuts the verdict before the chat's name and the choice under the cursor, since a mute gives nothing away and can be undone. Enforced: `src/ui/messages.rs` `draw`, `src/ui/topics.rs` `draw`, `src/ui/mod.rs` `draw_mute`.
  - I5 Text entity offsets (UTF-16) become byte ranges on char boundaries, and message text is sliced only with `.get()` or known boundaries. Enforced: `src/messages.rs` `styles`, `normalize`.
  - I36 While tuigram draws, nothing a library prints reaches the screen, whatever script a message is in: stderr goes to /dev/null until the terminal is given back (not on Windows), on every way out, so an error or a crash still prints. Enforced: `src/term.rs` `init`, `restore`, `quietly`; `src/main.rs` `put_back`.
  - I37 A message's text lands only in the columns ratatui laid it out in, and leaves nothing behind once it's gone, whatever script it's in and however the terminal lays out its graphemes: one that may be laid out otherwise is sent at its own column, the columns ratatui reserved for it blanked first, and it's drawn only over blanks after it in its own style, else cut to what every terminal draws in its columns, and what it was drawn over, or what an emoji drawn a character at a time spilled over, is sent again after it, with line wrap off, so it can't push text over a name or a verdict beside it or onto another row, or be erased by what comes after it. Enforced: `src/term.rs` `init`, `placed`, `Plan::row`, `Plan::place`, `fitted`, `uncertain`.
- sinks: the terminal (escape sequences), OSC notifications, freedesktop markup.

### S2 Links, files and buttons that open something
- paths: `src/app.rs`, `src/buttons.rs`, `src/picker.rs`, `src/viewer.rs`, `src/messages.rs`, `src/tg.rs`
- reached by: P1, P2
- input: URLs and their link text, file names and types, t.me and `tg:` links, invite links, bot buttons and answers, web app launch addresses.
- invariants:
  - I6 Links and files open through `open_externally` (the `open` crate, ShellExecute on Windows), never a shell. Enforced: `src/app.rs` `open_externally`.
  - I7 A downloaded file gets the OS "from the internet" mark, and only `SAFE_TO_OPEN` types open without a `Confirm`. Enforced: `src/app.rs` `mark_downloaded`, `SAFE_TO_OPEN`.
  - I8 A link leaving tuigram whose text differs from its URL asks first, naming its real host, cut from the left (a t.me link that opens inside goes by its real address); a `Confirm` ignores `y` for `CONFIRM_GRACE`. Enforced: `src/messages.rs` `link_host`, `Link.disguise`, `src/app.rs` `CONFIRM_GRACE`.
  - I9 A t.me link opens in tuigram only if its real host is Telegram's, and nothing it leads to happens without a key; joining always asks. Enforced: `src/picker.rs` `telegram_link`, `src/app.rs` `Confirmed::Join`, `Confirmed::JoinLink`.
  - I10 A web app opens only after a `Confirm`, only over https, only to the host confirmed, only from the bot whose chat it is. Enforced: `src/app.rs` `web_app_url`, `web_app_bot`, `src/messages.rs` `https_url`.
- sinks: the browser, the OS file opener, the file manager (`reveal_in_file_manager`).

### S3 Decoding a sender's bytes
- paths: `src/images.rs`, `src/voice.rs`, `src/opus/**`, `src/video.rs`, `src/pepper.rs`, `src/sound.rs`, `src/chime.rs`, `src/big_emoji.rs`, `src/dice.rs`, `src/config.rs`
- reached by: P1, P2
- input: photos, stickers, thumbnails, images sent as files, voice messages (Ogg Opus), video messages and WebM stickers, die values, lone emoji.
- invariants:
  - I11 Images decode within `images::limits`, unless the file is from this computer, and inside `contained`, with at most `MAX_BUILDING` at once. Enforced: `src/images.rs` `limits`, `from_this_computer`, `contained`, `MAX_BUILDING`.
  - I12 Voice messages are read packet by packet, within `MAX_FILE` and `MAX_PACKET`, by a decoder with no `unsafe`, files or printing. Enforced: `src/voice.rs` `OggPackets`, `src/opus/mod.rs` `#![forbid(unsafe_code)]`.
  - I13 ffmpeg, mpv and pepper-play read a sender's file only as a local MP4, or for a video sticker a local WebM, never a playlist or URL, with the side capped: a video message's by `MAX_SIDE`, a sticker's by `sticker_side`, its still's by `STILL_SIDE`. Enforced: `src/video.rs` `ffmpeg_args`, `ffmpeg_loop_args`, `ffmpeg_still_args`, `mpv_args`, `pepper_args`, `STRICT`, `MAX_SIDE`, `sticker_side`, `STILL_SIDE`.
  - I14 Each video run writes frames to a new 0700 folder of its own. Enforced: `src/config.rs` `new_private_dir`.
  - I15 Pictures made locally (font glyphs, die faces) are numbered below TDLib's and attachments' ids, and never downloaded or read as a path. Only a whole known emoji reaches the shaper. Enforced: `src/big_emoji.rs` `Made`, `preview`, `src/images.rs` `fetch`.
- sinks: decoders, ffmpeg, mpv, pepper-play, the kitty protocol (frame file paths).

### S4 Presence, read receipts and opened media
- paths: `src/app.rs`, `src/messages.rs`, `src/topics.rs`, `src/secret.rs`, `src/viewer.rs`, `src/voice.rs`, `src/video.rs`, `src/mouse.rs`, `src/tg.rs`, `src/main.rs`
- reached by: P1 (by sending messages and media), P6
- input: new messages, mentions, view-once media, self-destruct timers, focus and key events.
- invariants:
  - I16 `viewMessages` goes only from `App::mark_seen` and `App::read_up_to`, and only while someone is there and looking. Enforced: `src/app.rs` `mark_seen`, `read_up_to`, `watching`, `looking_at`, `IDLE_AFTER`, `AWAY_AFTER`.
  - I17 The `online` option is set only from `App::update_online`. SIGHUP, SIGTERM, a dead terminal and a panic all send offline. Enforced: `src/app.rs` `update_online`, `hang_up`, `src/tg.rs` `set_online`, `offline_now`.
  - I18 Typing goes only from `App::set_typing`. Enforced: `src/app.rs` `set_typing`.
  - I19 `openMessageContent` goes only once the content is shown or heard while someone is there, never for your own message. Enforced: `src/messages.rs` `tells`, `uncover`, `src/app.rs` `on_voice`, `on_video`, `present`, `cover_unseen`.
  - I20 Mouse motion never counts as someone being there. Enforced: `src/app.rs` `mouse_moved`.
- sinks: `Tg::view_messages`, `Tg::open_content`, `Tg::set_online`, `sendChatAction`.

### S5 What goes out under the user's name
- paths: `src/app.rs`, `src/tg.rs`, `src/attach.rs`, `src/clipboard.rs`, `src/record.rs`, `src/messages.rs`, `src/comments.rs`, `src/topics.rs`, `src/draft.rs`, `src/schedule.rs`, `src/picker.rs`, `src/secret.rs`, `src/buttons.rs`, `src/poll.rs`, `src/reactions.rs`, `src/stickers.rs`, `src/chats.rs`, `src/dice.rs`, `src/pins.rs`, `src/complete.rs`, `src/rights.rs`
- reached by: P5 (pastes, drops, the clipboard), P1 (by racing the user's Enter), P2 (its buttons), P6
- input: the composer, pastes, dropped paths, the clipboard, the microphone, a bot's buttons, the chat or topic open at Enter.
- invariants:
  - I21 Files the user attaches go out only from `OpenChat.attachments`, listed by name and size, only on Enter, and not if one was swapped. Besides a recording (I23), the only other way one from this computer goes out is Enter on a message Telegram didn't take, or a click that opens it as Enter would, which sends it again without asking. Enforced: `src/attach.rs` `swapped`, `src/tg.rs` `send_files`, `src/app.rs` `resend_selected`, `click_message`.
  - I22 A paste attaches only absolute paths of existing files, and `\\server\share` paths are never looked at. Enforced: `src/attach.rs` `pasted_paths`, `on_another_machine`.
  - I23 A voice recording goes only to the chat or topic it was recorded in, after a `Confirm`; one Telegram didn't take is sent again there without asking (I21). Enforced: `src/app.rs` `stop_recording`, `on_confirm_key`, `send_voice`, `cant_send`.
  - I24 Nothing is sent in a pending or closed secret chat, and nothing is forwarded out of any secret chat. Secret chat text has link previews off. Enforced: `src/app.rs` `cant_send`, `forward_selected`, `src/secret.rs` `cant_send`, `src/chats.rs` `is_secret`, `src/tg.rs` `send_text`.
  - I25 A bot's reply button sends its words as plain text. A lone 🎲 is sent as a die (`inputMessageDice`) only where dice may be sent, never in a secret chat. Enforced: `src/tg.rs` `send_plain`, `send_dice`, `src/app.rs` `rolls_die`, `src/chats.rs` `takes_extras`.
  - I38 What's written goes to the chat, forum topic or comments thread it was written in, and a recording to its chat or forum topic (I23), not what's open when a `Confirm` is answered; a message sent again goes where it was. Enforced: `src/messages.rs` `OpenChat::destination`, `src/app.rs` `toggle_recording`, `Confirmed::Voice`, `send_voice`, `src/tg.rs` `resend`.
- sinks: every request in `src/tg.rs` that others see or that changes something of the user's, such as `sendMessage`, `sendMessageAlbum`, `resendMessages`, `forwardMessages`, the `editMessage…` ones (`editMessageSchedulingState` sends a scheduled message now), `addMessageReaction`, `setPollAnswer`, `getCallbackQueryAnswer`, `openWebApp`, `joinChat`, `joinChatByInviteLink`, `deleteMessages`, `setChatDraftMessage`, the system clipboard, OSC 52.

### S6 Proxy and connection
- paths: `src/proxy.rs`, `src/tg.rs`, `src/app.rs`, `src/config.rs`, `src/settings.rs`
- reached by: P1 (proxy links in messages), P3, P6
- input: proxy links, `:proxy`, `settings.toml`, `TG_PROXY`.
- invariants:
  - I26 A proxy from a message or `:proxy` is used only after a `Confirm` naming its server on a line of its own. Enforced: `src/app.rs` `ask_to_use_proxy`, `Confirmed::UseProxy`, `Confirmed::NoProxy`.
  - I27 `proxy::parse` takes only host-name characters, a valid port, credentials without control characters, and MTProto secrets as TDLib reads them. The password and secret are never shown. Enforced: `src/proxy.rs` `parse`, `mtproto_secret`, `describe`, `masked`.
  - I28 The network stays off until the proxy is in place. A configured proxy that can't be used keeps TDLib from connecting. Enforced: `src/tg.rs` `choose_proxy`, `apply_proxy`, `src/app.rs` `start_tdlib`, `LoginStep::BadProxy`.
- sinks: TDLib's `addProxy`, `disableProxy`, `setNetworkType`.

### S7 Local files, settings and the environment
- paths: `src/config.rs`, `src/settings.rs`, `src/theme.rs`, `src/chime.rs`, `src/clipboard.rs`, `src/record.rs`, `src/tmux.rs`, `src/main.rs`, `src/demo.rs`, `src/tg.rs`, `src/big_emoji.rs`, `src/app.rs`
- reached by: P4, P5
- input: `.env` in the working folder, theme and sound files, `fc-match`'s answer, tmux's answers, shared temporary folders.
- invariants:
  - I29 `.env` is read only in development builds, only from the working folder, only `TG_*` keys, and never into the process environment. Enforced: `src/config.rs` `load_dotenv`, `var`.
  - I30 The data folder is made 0700 on every start. `settings.toml` and `terminal-protocol` are written 0600 through a rename. Enforced: `src/config.rs` `prepare`, `write_whole`.
  - I31 Files the user names (themes, sounds, fonts other than Apple's) are read only if they're plain files within a size limit. Enforced: `src/config.rs` `read_small`, `src/big_emoji.rs` `font_bytes`.
  - I32 Deletion touches only tuigram's own file names in `outbox/`. Enforced: `src/clipboard.rs` `clean_outbox`, `src/record.rs` `clean_stale`, `is_recording`.
  - I33 TDLib's OpenSSL reads no configuration file. tmux's `allow-passthrough` is restored on exit. Enforced: `src/tg.rs` `no_openssl_config`, `src/tmux.rs` `save`, `restore`.
- sinks: the file system, `fc-match`, `tmux`, `xattr`, `dbus-send`, `explorer`.

### S8 Build, release and the API key
- paths: `build.rs`, `.github/workflows/**`, `Cargo.toml`, `Cargo.lock`, `src/config.rs`
- reached by: P5 (a pull request), P6
- input: the `TUIGRAM_API_ID` and `TUIGRAM_API_HASH` repository secrets, the TDLib zips the workflow downloads, crate versions.
- invariants:
  - I34 The API key is never committed or packaged. Release builds get it XORed with a per-build random mask, and it is unmasked only at run time. Enforced: `build.rs`, `src/config.rs` `built_in_keys`.
  - I35 Release builds link a TDLib zip checked against its pinned `tdlib_sha256`, with `local-tdlib`, so nothing is downloaded unchecked. Enforced: `.github/workflows/release.yml`.
- sinks: release archives, crates.io, the attestation.

## Global invariants
- G1 Every TDLib answer carries what was asked (client id, `Page`, query, generation, `App.finding`), and one that went stale is dropped. Enforced: `src/tg.rs` `Tagged`, `src/app.rs` `on_tagged`.
- G2 Nothing that takes the keys pops up while the user is busy, and every popup counts as one for receipts. Enforced: `src/app.rs` `busy`, `popup_open`, `close_popups`.
- G3 No program is started through a shell. Each gets fixed arguments, and message data reaches its command line only as a file path, a link given to the opener, or capped sizes in a filter tuigram writes. Enforced: wherever a `Command` is built, for message data `src/app.rs` `open_externally`, `reveal_in_file_manager`, `show_in_explorer` (quotes the path itself), `show_over_dbus`, `mark_downloaded`, `src/video.rs` `ffmpeg_args`, `ffmpeg_loop_args`, `ffmpeg_still_args`, `mpv_args`, `pepper_args`.
- G4 A panic restores the terminal, sends offline, and prints its message through `text::clean`. Enforced: `src/main.rs` (panic hook), `src/tg.rs` `offline_now`.

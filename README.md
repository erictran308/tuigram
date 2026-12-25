<div align="center">

# tuigram

**Telegram at the speed of your keyboard.**

A terminal Telegram client (TUI) with vim keys, inline photos, reactions and search across your whole history.<br>
Written in Rust on [TDLib](https://github.com/tdlib/td), the library behind Telegram's own apps.

[![Release](https://img.shields.io/github/v/release/erictran308/tuigram)](https://github.com/erictran308/tuigram/releases/latest)
[![crates.io](https://img.shields.io/crates/v/tuigram-cli.svg)](https://crates.io/crates/tuigram-cli)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

**[Download for macOS, Linux or Windows](#get-started)** and log in. Nothing to set up.<br>
With Rust: `cargo binstall tuigram-cli` gets the same ready-made app.

<img src="docs/hero.png" alt="tuigram: the chat list with folder tabs, photos, unread counts and a secret chat, beside a group chat with a pinned message, a photo with reactions and a reply">

</div>

---

## Why tuigram

- **Your real account, not a bot.** Log in by scanning a QR code with Telegram on your phone, or with your phone number and the code Telegram sends, plus your two-step password if you have one, just like the official apps.
- **Vim all the way.** Normal mode to move around (`j`/`k`, `gg`/`G`, `Ctrl-d`/`Ctrl-u`), `i` to write, `Esc` to stop. Your hands never leave the keyboard.
- **Secret chats.** `:secret` starts an end-to-end encrypted chat with someone, kept only on this computer and their device. `:timer` makes messages self-destruct, with a 🔥 countdown beside them, and `:key` shows the key's picture to compare with theirs. [More below](#secret-chats).
- **Photos and stickers, inline.** Real images in kitty, Ghostty, WezTerm and iTerm2, and block-character previews in any other terminal, or one that doesn't answer when asked how big its cells are. Over SSH, kitty and Ghostty are sent them compressed, and on a HiDPI screen with half the pixels each way, which the terminal scales up: about a quarter of the bytes.
- **React with emoji.** `R` opens the emoji the chat allows, and `/` finds one by name (`heart`, `fire`, `+1`). `X` takes yours back.
- **Send stickers.** `Tab` while writing opens your recent and favorite stickers and the sets you added, and `/` finds more by emoji or word. A 🎲 sent on its own rolls a die, as in Telegram's apps, and shows the face it lands on.
- **Search everything.** `/` in the chat list filters chats as you type. `/` inside a chat searches its entire history, and `n`/`N` jump between matches, highlighted where they appear. Narrow it down with `from:@alice`, `has:photo`, `before:2025-10-01` and `after:`. `S` searches every chat's messages at once.
- **Find anyone.** `s` finds a chat by name, or anyone on Telegram by `@username` or `t.me` link: your contacts, public groups and channels, invite links (it asks before joining) and links to a message.
- **Forward.** `f` sends the selected message, or a whole album, to another chat, with "Forwarded from" as in Telegram.
- **Polls and link previews.** Polls show their answers, and how people voted once you have; `Enter` votes. Links show the page's title and a few lines of it, under the site they really go to, beside a small picture where the terminal shows images.
- **Write faster.** `@` and a few letters suggests people in the group, `:` and a few letters suggests emoji (`:tada` 🎉), and `/` starting a message lists the bots' commands; `Tab` puts one in.
- **Pin, mute, archive.** `p` pins a chat to the top, `m` mutes it, for an hour, 8 hours, 2 days or for good, and `a` archives it, on Telegram, so your other devices follow.
- **Drafts.** What you leave written in a chat stays there as its draft, on your phone too, and the chat list shows it in place of the last message. Come back and it's in the composer, reply and all.
- **Works where Telegram is blocked.** `:proxy` takes a SOCKS5, HTTP or MTProto proxy (a `t.me/proxy` link in a message asks to use it), and the status bar says while tuigram is offline or connecting. [More below](#proxy).
- **Send later.** `:schedule` sends what's written at a time you set, and `:scheduled` lists what's waiting to go, soonest first, to send one now (`Enter`) or cancel it (`d`).
- **Not sent? Send again.** A message that didn't go out says "not sent", and `Enter` sends it again.
- **Folders.** Your Telegram folders, and the archive, are tabs over the chat list, each with its unread chats; `Tab` and `Shift-Tab` go round them.
- **Forum topics.** A group split into topics shows them in a pane of their own beside the chat list, with their unread counts and newest message; `Enter` opens one, and what you write goes there.
- **Bot buttons.** A bot's buttons show under its message. `Enter` lists them to press: the bot answers, a link opens (asking first, unless it's a Telegram link that opens in tuigram), a reply button sends its words, and a game or a web app opens in your browser (asking first: a web app opens signed in as you, so the bot learns your name, username, photo and language, and parts of it that need Telegram's own apps, such as its main button, don't work).
- **Pinned messages.** `P` pins a message (for both of you or just you, with or without notifying a group) or unpins it. A bar over the chat shows the newest pinned message, and `gp` lists them all to jump to.
- **Jump back.** `Ctrl-o` goes back to the chat you were in before, as in vim, and `Ctrl-i` forward again.
- **Catch up.** Chats open at the first message you haven't read, under a line that says so, as in Telegram, and nothing is marked read until you get to the newest. `gu` jumps back to that line. Chats where someone mentioned you or answered you show an `@`, and `gm` goes to each of those messages in turn, then back through the ones you'd already seen (`gM` goes forward). Chats where someone reacted to your messages show a `❤`, and `ge` and `gE` go through those the same way.
- **Who's who.** `I` shows what a chat is: a person's username, phone and bio, or a group's description and its members, with when they were last seen and who the admins are. `Enter` on someone opens your chat with them.
- **Feels like Telegram.** Message bubbles with yours on the right, sender names in color, **bold**, *italic*, `code` and spoilers (hidden until `Enter`), reactions under them, ✓ / ✓✓ when yours are sent and read, date separators, "typing…" while someone writes to you, when they were last seen, and chats in Telegram's order, or unread ones on top with **Unread chats first** in `?`.
- **Open anything.** Press `Enter` on a photo to see it as big as the window allows, right in tuigram: `h` / `l` go through the chat's photos, `j` / `k` zoom in and out, and `o` opens it in your default app, or on a video, file or link to open it in your default app. Telegram links (`t.me/…`) open right in tuigram: the chat, the message, or an invite, which asks before joining.
- **Voice messages.** They show their waveform and length. `Enter` plays one right in tuigram and pauses it, and the sender sees you listened, as in Telegram. `V` records one from your microphone (`V` again stops, then `y` sends, `Esc` cancels), with its waveform and length.
- **Send photos and files.** Drop them on the window, paste a screenshot with `p`, or type a path with `a` (Tab completes it). Photos show in the composer before they go, what you write goes with them as the caption, and several photos go as one album.
- **Notifications.** New messages pop up as system notifications while you're in another window, and the window title counts your unread chats. Telegram's mute settings apply.
- **Make it yours.** Catppuccin, Tokyo Night, Dracula, Gruvbox, Nord and Rosé Pine themes or [your own](#themes), and highlights that make your important chats stand out.
- **Private by design.** tuigram talks only to Telegram. No telemetry, no accounts and no servers in between. Your session stays on your machine, and read receipts go out only for messages you've actually had in front of you.
- **Careful with what others send.** A file that could run a program, or a link whose text hides where it really goes, asks before opening. A Telegram link to a chat, message or invite opens right in tuigram, by its real address.

<table>
  <tr>
    <td><img src="docs/secret-chat.png" alt="A secret chat: a lock on green before its name, a 30-second self-destruct timer in its title, a countdown by each message's time, a photo covered until Enter, and 'secret chat' on the composer"></td>
    <td><img src="docs/encryption-key.png" alt="The :key popup: the secret chat's key as a picture of colored squares and as numbers, to compare with the other person's app"></td>
  </tr>
  <tr>
    <td align="center">Secret chats: messages count down 🔥 and disappear, photos stay covered until <code>Enter</code></td>
    <td align="center"><code>:key</code> shows the key Telegram's apps draw, to check nobody is in between</td>
  </tr>
  <tr>
    <td><img src="docs/rich-messages.png" alt="A trip chat: a link preview with the site, title, description and picture, a forwarded message, bold, code and a hidden spoiler, and a poll with its results"></td>
    <td><img src="docs/bot-buttons.png" alt="A bot's message with rows of buttons under it, and the popup Enter opens to press one, saying what it does"></td>
  </tr>
  <tr>
    <td align="center">Link previews, polls, formatting, spoilers and forwards</td>
    <td align="center">A bot's buttons, pressed from the keyboard</td>
  </tr>
  <tr>
    <td><img src="docs/reactions.png" alt="The R popup: a grid of emoji to react with, the one under the cursor named"></td>
    <td><img src="docs/search.png" alt="A search through a chat with a from: filter, its matches highlighted and counted in the title"></td>
  </tr>
  <tr>
    <td align="center">React with <code>R</code>, or find an emoji by name with <code>/</code></td>
    <td align="center">Search a chat's whole history, with <code>from:</code>, <code>has:</code> and dates</td>
  </tr>
  <tr>
    <td><img src="docs/replying.png" alt="Replying to a message in Insert mode: the reply bar over the composer, and the message being answered marked in the chat"></td>
    <td><img src="docs/shortcuts.png" alt="The ? popup listing every keyboard shortcut, grouped by where it works"></td>
  </tr>
  <tr>
    <td align="center">Reply with <code>r</code>, write in Insert mode, send with <code>Enter</code></td>
    <td align="center">Every shortcut is one <code>?</code> away</td>
  </tr>
</table>

## Get started

There are two ways to install tuigram:

- **Download it** (or `cargo binstall tuigram-cli`). Ready-made apps come with tuigram's own Telegram API key, so you just log in.
- **Build it from source** with `cargo install`. You bring your own API key, which takes two minutes on Telegram's site.

To look around first, `tuigram --demo` shows made-up chats without logging in: `1`–`9`, `0` and `Tab` switch scenes, `t` changes the theme, `q` quits.

### Download (recommended)

**1. Install.** If you have Rust and [cargo-binstall](https://github.com/cargo-bins/cargo-binstall), that's one command, on any system:

```sh
cargo binstall tuigram-cli
```

Otherwise, on macOS or Linux, paste this into a terminal. It puts `tuigram` in `~/.local/bin`:

```sh
mkdir -p ~/.local/bin
curl -fsSL https://github.com/erictran308/tuigram/releases/latest/download/tuigram-aarch64-apple-darwin.tar.gz | tar xz -C ~/.local/bin tuigram
```

Swap the file name for your computer's:

| Computer | File |
| --- | --- |
| Mac with Apple silicon (M1 or later) | [`tuigram-aarch64-apple-darwin.tar.gz`](https://github.com/erictran308/tuigram/releases/latest/download/tuigram-aarch64-apple-darwin.tar.gz) |
| Mac with Intel | [`tuigram-x86_64-apple-darwin.tar.gz`](https://github.com/erictran308/tuigram/releases/latest/download/tuigram-x86_64-apple-darwin.tar.gz) |
| Linux, x86_64 | [`tuigram-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/erictran308/tuigram/releases/latest/download/tuigram-x86_64-unknown-linux-gnu.tar.gz) |
| Linux, ARM64 | [`tuigram-aarch64-unknown-linux-gnu.tar.gz`](https://github.com/erictran308/tuigram/releases/latest/download/tuigram-aarch64-unknown-linux-gnu.tar.gz) |
| Windows, x86_64 | [`tuigram-x86_64-pc-windows-msvc.zip`](https://github.com/erictran308/tuigram/releases/latest/download/tuigram-x86_64-pc-windows-msvc.zip) |
| Windows, ARM64 | [`tuigram-aarch64-pc-windows-msvc.zip`](https://github.com/erictran308/tuigram/releases/latest/download/tuigram-aarch64-pc-windows-msvc.zip) |

- **Windows:** download the `.zip`, unzip it, and run `tuigram.exe` from Windows Terminal.
- **Linux:** needs Ubuntu 24.04, Debian 13, Fedora 40 or newer, plus libc++: `sudo apt install libc++1` (Fedora: `sudo dnf install libcxx`). Voice messages play through ALSA's libasound, which desktops have; without it, everything else still works.
- **macOS:** if you downloaded the file in a browser instead, macOS blocks the app. Run `xattr -d com.apple.quarantine tuigram` once to allow it.

If `tuigram` isn't found afterwards, add `~/.local/bin` to your `PATH`. Each file comes with a signed record of the commit it was built from; to check one, run `gh attestation verify <file> --repo erictran308/tuigram`.

**2. Run it.**

```sh
tuigram
```

**3. Log in.** Type your phone number, or press Tab and scan the QR code with Telegram on your phone. That's it: next time, `tuigram` takes you straight to your chats.

### Build from source

**1. Install.** You need [Rust](https://rustup.rs). `cargo install` always builds from source (unlike `cargo binstall` above). The first build downloads TDLib and takes a few minutes. On Linux, install libc++ first (`sudo apt install libc++-dev libc++abi-dev`).

```sh
cargo install tuigram-cli
```

Works on Linux, macOS and Windows, on x86_64 and ARM64.

**2. Get your API key (once).** Builds from source have no API key: their code is public, and a key published there would get blocked by Telegram for everyone. Sign in at [my.telegram.org](https://my.telegram.org), open **API development tools**, and create an app with any name.

**3. Run it.** Type `tuigram`, paste your `api_id` and `api_hash` when asked, then log in with your phone number or a QR code. tuigram saves the key, so you only do this once.

### Using your own API key

The downloaded app can use your own key too, so your access never depends on tuigram's. Set `TG_API_ID` and `TG_API_HASH` in your environment, or add the key to `settings.toml` in [your data folder](#your-data):

```toml
[api_keys]
id = 1234567
hash = "0123456789abcdef0123456789abcdef"
```

tuigram uses the first key it finds, in this order: the environment, `settings.toml`, then the built-in key. If Telegram ever stops accepting the built-in key, tuigram asks for your own instead.

## Keys

The status bar always shows the keys for where you are. The essentials:

| Key | Action |
| --- | --- |
| `j` / `k` | Move down / up |
| `gg` / `G` | Jump to top / bottom |
| `Ctrl-d` / `Ctrl-u` | Half a page down / up |
| `Enter` / `l` | Open a chat, at its first unread message if it has some, with what you left written there in the composer (a forum shows its topics: `Enter` opens one); show a photo as big as the window allows (over SSH at half that at first, since every pixel crosses the connection; `h` / `l` the one before / after it, `j` / `k` zoom in / out, up to filling the window, `o` opens it in your default app and `y` copies it, unless the chat doesn't allow saving, `Esc` closes it); or open the file or link in a message (files that could run code, and links that leave tuigram and hide their address, ask first: `y` opens). On a message that wasn't sent, `Enter` sends it again; on one with spoilers, it shows them first; on a voice message, it plays it in tuigram, and pauses it; on a poll, it votes; on a bot's message, it lists its buttons, then the message's file and links (`h/j/k/l` choose, `Enter` presses); a `t.me` link opens in tuigram |
| `Tab` / `Shift-Tab` | In the chat list: your next / previous folder, in Telegram's order, then the archive. With folders, they're tabs over the list, each with its count of unread chats |
| `h` / `Esc` | Back to the chat list, or from a topic to its forum's topics. To have the list on the right, tick **On the right side of the window** in `?` > **Settings**; `h` and `l` then swap, to follow the screen |
| `i` | Write a message: `Enter` sends, `Alt-Enter` or `Ctrl-j` starts a new line, `Esc` stops, leaving what you wrote as the chat's draft, on your other devices too. `@name` or `:emoji` shows suggestions, and so does `/` starting a message (the bots' commands); `Tab` puts one in. You stay in Insert mode to write the next one, unless you tick **Back to Normal mode after sending** in `?` > **Settings**. Long lines wrap onto the next row; untick **Wrap long lines onto the next row** there to keep each on one row, scrolled sideways |
| `Tab` | While writing: stickers. `h/j/k/l` pick one, `H` / `L` switch between Recent, Favorites and your sets, `/` finds stickers by emoji or word, `Enter` sends |
| `V` | Record a voice message: the status bar counts up while it records, `V` again stops, then `y` sends it (`n` or `Esc` drops it); `Esc` while recording cancels |
| `y` | Copy the selected message: its text, a link, or the photo or file. Not in a group that doesn't allow copying its messages, where `Y` still copies a link to it |
| `Y` | Copy a link to the selected message. In a public channel or group it opens in any browser; elsewhere in Telegram's apps, for people in the chat. Also the way to read a message tuigram shows as `[Unsupported message]`, and it works in groups that don't allow copying their messages. Secret chats have none |
| `c` | Show a channel post's comments in a pane beside the chat, on the side away from the chat list, every one on the left: a post that takes them shows 💬 and their count by its time, and `l` on it opens them too (`h` with the chat list on the right). The post stays marked in the chat while they're open. `h` / `l` go between the chat and them, and they're a chat of their own: `j` / `k` move, `i` writes a comment in their box under them (`Enter` sends it, `Esc` leaves it for later, and what's left there when they close comes back with `c` on the post until tuigram quits), and `r`, `R`, `X`, `e`, `d`, `f`, `v`, `y`, `Y`, `gr`, `gs`, `a`, `p` and `Enter` do what they do in a chat, to the comment under the cursor; `Esc` closes. Only the pane with the keys shows its box to write in. Searching, pinned messages, `gu` / `gm` / `ge`, recording, polls, `:schedule` and `:scheduled` stay the chat's. In a window too narrow for both, or with **A post's comments in a popup, not beside the chat** ticked in `?` > **Settings**, they come up in a popup over the chat instead, which keeps the keys until `Esc` closes it. The popup has the post over them, drawn as its bubble is in the chat, reply and all, under its channel's name and how many comments there are, in at most a quarter of the popup: `Tab` (or `Ctrl-k`) gives it the keys, and it grows to as much as three quarters for a long post, which `j` / `k`, `Ctrl-d` / `Ctrl-u` and `gg` / `G` then scroll; `Tab`, `Ctrl-j` or `Esc` go back to the comments, and `i` writes a comment from either. Where you're an anonymous admin of the discussion group, their box says your comments go out anonymously, as the group, and where you picked one of your channels to write as in another app, it names the channel. Reading them doesn't mark them as read |
| `v` | Copy part of the selected message's text, or reply quoting it: it shows in a popup, where `h/j/k/l`, `w/b/e`, `0/$` and `g/G` move as in vim, `v` starts selecting, `y` copies what's selected and `r` replies quoting it, as Telegram's apps do (the bar over the composer then shows the part quoted; with nothing selected, `r` answers the whole message). A part shown otherwise than Telegram has it (characters tuigram hides are inside it), one longer than the 1024 characters Telegram quotes, part of a poll or a checklist's title, and any part in a secret chat, which takes no quotes, is answered whole, and the status bar says so. Not in a chat that doesn't allow copying its messages, where `v` doesn't open. `Esc` stops selecting, then closes |
| `r` | Reply to the selected message (`Esc` twice cancels the reply). To quote part of it, select that with `v`, then `r` |
| `f` | Forward the selected message, or its whole album: type part of a chat's name, `Enter` sends it there |
| `e` | Edit your message, its formatting written as Markdown: `Enter` saves, `Esc` twice cancels |
| `R` | React to the selected message: pick an emoji, or type `/` and its name (`heart`, `+1`); `Enter` on one of yours takes it back |
| `X` | Take back all your reactions to the selected message, without the popup |
| `gd` | Go to the message a reply answers |
| `gs` | List who has seen your message in a group, the latest first (for a voice or video message, who played it): `Enter` opens your chat with the person under the cursor. In a chat with one person, it says when they read it. Telegram only tells for your own messages, in small groups and only for a while, and not where someone's privacy settings hide it. Nobody is told you looked |
| `gu` | Go back to the first unread message, under the "Unread messages" line (`Ctrl-o` comes back). Chats open there anyway |
| `gm` / `gM` | Go to the oldest message that mentions you or answers yours and that you haven't seen; seeing it reads it, so `gm` again goes to the next. Chats with some show `@` in the list. Once you've seen them all, `gm` goes back through the ones before the cursor, and `gM` on to the ones after it |
| `ge` / `gE` | Go to the oldest message of yours with reactions you haven't seen; seeing it reads them, in Telegram's apps too, so `ge` again goes to the next. Chats with some show `❤` in the list. Once you've seen them all, `ge` goes back through the ones before the cursor, and `gE` on to the ones after it, through up to 1,000 of your messages at a time. In the chat list, `ge` opens the chat first, as `gm` does, and stays on the message the cursor is on if that's one |
| `I` | What the chat is: a person's username, phone and bio, or a group's or channel's description and members (`j` / `k` go through them, `Enter` opens your chat with one). Also `:info` |
| `Ctrl-o` / `Ctrl-i` | Back to the chat you left, or the reply `gd` left, as in vim / forward again. Most terminals send `Ctrl-i` as `Tab`: in a chat, `Tab` goes forward too, and in the chat list it switches folders |
| `d` | Delete the selected message, for everyone or just you (asks first) |
| `P` | Pin the selected message: in a chat with one person, for both of you or just you; in a group or channel, with or without a notification. On a pinned message, unpins it. Pinned messages show 📌 by their time, and the newest is in a bar over the chat |
| `gp` | List the chat's pinned messages: `Enter` goes to one (`Ctrl-o` comes back), `P` unpins it |
| `gr` | List who reacted to the message, newest first (an album photo by photo): `Tab` / `Shift-Tab` go through all the reactions and each one, `Enter` opens your chat with the person under the cursor. Where Telegram doesn't show it (channels, very large groups), it says so, as Telegram's apps show only the counts there. Paid ⭐ reactions aren't listed |
| `/` | Search chat names, or messages in the open chat. In a chat, filters go with the words: `from:@alice` (or `from:me`, or part of a name), `has:photo` (also `video`, `media`, `file`, `link`, `voice`, `gif`, `audio`), `before:2025-10-01` and `after:2025-09-01` (that day counts), e.g. `/from:@alice has:photo trail`. `Tab` finishes a filter's name and what it takes. A `has:photo`, `has:video`, `has:media` or `has:note` search shows a grid of previews: `h`/`l` a cell, `j`/`k` a row, `Ctrl-d/u` a page, `-`/`=` change the columns (3 to 5) |
| `n` / `N` | Next older / newer match |
| `H` | Highlight a chat |
| `p` / `m` | Pin the selected chat to the top, or mute it (`m` asks for how long: an hour, 8 hours, 2 days or for good), on Telegram, so your phone shows the same; again to undo. Pinned chats show 📌, muted ones 🔕 and a grey unread count |
| `a` | Archive the selected chat, or in the archive, move it back to the main list |
| `R` | Mark every message in the selected chat as read, without opening it (asks first: `y` confirms): Telegram marks it read on all your devices, and a chat you marked as unread by hand loses its marker too. A forum is read topic by topic: `R` on a topic in its topics reads that one. A secret chat is read by opening it, so its self-destruct timers don't start unseen. The cursor goes on to the next unread chat below that `R` can read, so it goes down the list one chat after another, or else stays on its row (with **Unread chats first** on, the chat read drops below the unread ones) |
| `s` | Find a chat or person: type a name, an `@username` or a `t.me` link, then `Enter` opens it. In a public group or channel you're not in, `i` asks to join |
| `S` | Search the messages of all your chats at once, as Telegram's apps do: type words (with `has:photo` and the like, `before:` and `after:` if you want; `from:` only works in a chat's own `/` search), and the matches list newest first, each under its chat, with the words lit. `Enter` opens the chat with that message in the middle, in its topic in a forum, and the words found stay lit in it for a moment (`Ctrl-o` comes back). Telegram searches your main list, not the archive, and never secret chats, which aren't on its servers |
| `Ctrl-r` | Resize the panes: `h` / `l` move the line between them left / right, `=` puts it back as at first, `Enter` keeps it (also next time), `Esc` cancels. In a forum's topics, it resizes their pane |
| `:` | Run a command, typed in full (`Tab` completes the name, and goes on to the next one that fits): `:leave` leaves the group or channel, or ends a secret chat (asks first), `:logout` logs out of Telegram on this computer (asks first), `:info` shows what the chat is and who's in it, `:poll` makes a poll in a group, channel, bot's chat or Saved Messages (question, 2–10 answers, then `a` for anonymous and `m` for several answers), `:proxy` sets a [proxy](#proxy), `:schedule` sends what's written later, at a time you set (`18:30`, `2026-12-31 09:00` or `+45` minutes; not in secret chats), `:scheduled` lists the messages waiting to be sent in the chat open (in a forum, from its topics too, those of all of them, as TDLib doesn't say which topic each is for), soonest first, each with when it goes: `j` / `k`, `g` / `G` and `Ctrl-d` / `Ctrl-u` move, `Enter` sends the one under the cursor now (with the rest of its album, and anything forwarded together with it) and `d` cancels it (every later one too, if it repeats), each asking first, and `Esc` closes (one Telegram refused says "not sent", and `d` takes it off the list), and `:secret`, `:key` and `:timer` for [secret chats](#secret-chats) |
| `?` | Every shortcut, plus settings and themes. Press `/` there and type a word, like `reply` or `theme`, to find one (Vietnamese works with or without accents); `Tab` searches the other tab for the same word |
| `q` | Quit |

### Formatting

Write Markdown the way Telegram Desktop takes it, and the message goes out formatted:

| You write | It shows |
| --- | --- |
| `**bold**` | **bold** |
| `__italic__` | *italic* |
| `~~strikethrough~~` | ~~strikethrough~~ |
| `\|\|spoiler\|\|` | hidden until tapped (or `Enter` in tuigram) |
| `` `code` `` | `code` |
| ` ```code block``` ` | a block of code |
| `[words](https://example.com)` | a link behind the words |

Markup that isn't closed stays as you typed it, so `2*3*4` or `snake_case` are left alone. Captions work the same, and `e` puts a message back in Markdown to edit it.

## Over SSH

tuigram runs well on a server you reach over SSH, with what can't cross the connection handled for you:

- **Links** you open are copied to your own computer's clipboard (through the terminal, OSC 52) instead of opening a browser on the server: paste them into yours. Bots' web apps don't open, since their address signs you in: open those in Telegram's apps.
- **Files** stay on the server: opening one, or `O`, says where it is, to copy it with `scp`.
- **Copying** with `y` sends text to your computer's clipboard; files and photos can't go that way. Paste with your terminal's own paste key.
- **Sound** doesn't play there: no notification sound, voice messages say they'd play on the server, and `V` doesn't record from its microphone.
- **Images** are sent compressed to kitty and Ghostty, and **notifications** reach your terminal (see below).

## Notifications

While tuigram's window is in the background, new messages show as notifications from your terminal: messages that arrive together become one, and a busy chat stays quiet for half a minute after each. Chats you muted in Telegram stay silent.

They work in Ghostty, kitty, WezTerm, iTerm2, foot and Konsole. Over SSH, tuigram knows your terminal only from what SSH passes on, its `TERM` (Ghostty, kitty, foot) and `LC_TERMINAL` (iTerm2); for another, set `notifications` as below. In Windows Terminal, turn on `compatibility.allowOSC777` in its settings. Other terminals ring the bell instead. In tmux, add `set -g allow-passthrough on` and `set -g focus-events on` to `~/.tmux.conf`. Where the terminal can't say when you switch away (tmux without `focus-events`, GNU screen), tuigram counts you as away after a minute without a key press: new messages then notify, and aren't marked as read until you're back. Where it can, messages stop being marked as read after five minutes without a key press, in case the screen was left on. Time the computer spent asleep counts as time away.

To turn them off or on, press `?`, go to **Settings**, and press `Space` or `Enter` on **Notifications**; it's saved at once. To pick how they're sent, set `notifications` in `settings.toml` (in [your data folder](#your-data)) to `"bell"`, `"osc9"`, `"osc777"`, `"osc99"` or `"dbus"`; the default `"auto"` picks for your terminal. With `"dbus"` they go to the desktop over D-Bus instead of to the terminal. Either way, inside a tmux session with no client attached — nobody watching the window — new messages notify the desktop over D-Bus instead, unless tuigram runs over SSH, where that desktop would be another computer's.

Your system keeps notifications where anyone at the computer can read them. To show less, change **What they show** under Notifications in `?`: **all** (the chat and the message), **chat** (only which chat, with "New message"), or **none** (just "Telegram: New message"); it's `notification_text = "all"`, `"chat"` or `"nothing"` in `settings.toml`. Secret chats never show either.

### Notification sound

tuigram can also play a sound of its own for new messages. Press `?`, go to **Settings**, and pick one under **Sound for new messages**: Ding, Chime, Trill, Pop or Knock. It plays once so you can hear it, and it's saved at once; **None** turns it off again.

To use your own, put a WAV or Ogg Opus file in the `sounds` folder inside [your data folder](#your-data), press `?` and pick it in the same list. A file named like a built-in sound, such as `ding.wav`, replaces it. Only the first ten seconds play. On macOS, this turns one of the system's sounds into a file tuigram plays: `afconvert -f WAVE -d LEI16 /System/Library/Sounds/Glass.aiff Glass.wav`.

It plays as each new message comes, at most once a second, even in a chat that just had a notification and gets no other for half a minute. While tuigram's window is focused it's quiet, unless you tick **Also while tuigram's window is focused** above the sounds: then every message you'd be notified of rings, whether you're looking or not. Chats you muted in Telegram stay silent, as do chats whose sound you turned off and messages sent without sound; as in Telegram's apps, a mention of you or a reply to you in a muted group still rings. It doesn't play over a voice message that's playing.

The sound plays on the computer tuigram runs on, so over SSH there's none, and the terminal's own sound stays. While tuigram plays one, the terminal's notification makes no sound of its own, and with `notifications = "bell"` the bell isn't rung.

Like Telegram Desktop, tuigram shows you as online while its window is focused and you've pressed a key in the last minute, so notifications arrive right away instead of waiting to see if you read them on your phone.

## Secret chats

A secret chat is end-to-end encrypted: only you and the other person can read it, and it lives only on the two devices it was made on, not in Telegram's cloud. In a chat with someone, type `:secret` to start one with them. It shows in the list with a 🔒 on green (which a name can't fake), beside your usual chat with them, and you can write in it once their app comes online and accepts it; the box you write in says "secret chat". It opens where you stopped reading, since reading messages starts their timers.

- `:timer` sets how long new messages last once they've been seen, from a second to a week. Each message then shows a 🔥 and its countdown by its time, and disappears from both sides when it runs out.
- Photos with a short timer, and view-once photos in other chats, show as `[Photo · Enter to view]`. `Enter` shows it; once it's downloaded, its timer starts and the sender is told it was opened. It's covered again once you move off it, switch windows or stop pressing keys for a while. Voice messages like that play in tuigram itself, and their timer starts once they do. Videos and GIFs like that only play in another app, which would keep them, so they say to watch them in Telegram on your phone. `y` doesn't copy any of these.
- `:key` shows the picture both apps draw from the chat's encryption key, and the key in numbers. If the other person sees the same in their app, nobody is in between. In a window too small for all of it, it asks for a bigger one rather than show part.
- `:leave` ends the chat for both of you and deletes it from this computer (it asks first).
- Links you send go without a preview, which Telegram's servers would make, seeing the link. New messages' notifications say at most "Secret chat" and that there are new ones, or how many: never who wrote or what. Searching finds words and `has:`, but not `from:`, and only inside the chat: `S` searches Telegram's servers, which never see them. Messages can't be forwarded out.

When someone else starts a secret chat with you, it goes to whichever of your devices accepts it first. tuigram leaves those to your phone, unless you tick **Take the ones others start here, not on your phone** in `?` > **Settings**. Telegram hears about the setting once you're logged in, so one could still be taken in the moments before; the status bar then says so. Since they live only on this computer, logging out, or deleting [your data folder](#your-data), deletes them for good.

## Themes

Press `?`, go to **Settings**, and pick a theme at the bottom of the list: Catppuccin (Latte, Frappé, Macchiato, Mocha), Tokyo Night, Dracula, Gruvbox, Nord or Rosé Pine. It's saved at once.

To make your own, put a `.toml` file in the `themes` folder inside [your data folder](#your-data), then pick it in the same list. tuigram reads the folder again each time `?` opens, so you can edit a theme and see the change by pressing `?`. A theme can start from another one and change only a few colors:

```toml
# themes/my-mocha.toml
name = "My Mocha"    # what the list shows; the file name otherwise
inherits = "mocha"   # a built-in theme's file name, or one of yours

[palette]
blue = "#7aa2f7"     # your bubbles, unread counts and the rest follow

[colors]
bg = "reset"         # let the terminal's own background show through
search = "orange"
```

Sixteen `[palette]` colors make a whole theme: `bg`, `bg_alt`, `surface`, `overlay`, `comment`, `subtext`, `fg`, `red`, `orange`, `yellow`, `green`, `cyan`, `blue`, `purple`, `pink` and `accent`. To start one, copy a [built-in theme](themes/); [mocha.toml](themes/mocha.toml) says what each color paints. A file named like a built-in theme, such as `mocha.toml`, replaces it, and `inherits = "mocha"` in it then means the original.

`[colors]` sets single things, to a palette color, `"#rrggbb"`, or `"reset"` for the terminal's own color:

| Name | What it paints | Unless set |
| --- | --- | --- |
| `bg`, `fg` | Background and text | `bg`, `fg` |
| `subtle` | Chat previews, photo placeholders | `subtext` |
| `muted` | Key hints, dates, placeholders | `comment` |
| `border` | Borders of the pane not in use | `overlay` |
| `accent` | The pane in use, cursors, popups | `accent` |
| `light` | The lights round the pane in use when the window gets focus | `accent` mixed with white, or black on a light `bg` (`fg` if `accent` is `reset`) |
| `selection` | The selected row | `surface` |
| `popup_bg` | Popups | `bg_alt` |
| `primary` | Unread counts, the "Unread messages" line, NORMAL, Saved Messages | `blue` |
| `logo` | The logo in the chat list's border (the Nerd Font's Telegram icon with **Round pills**, else `➤`) | Telegram's blue, `#26a5e4` |
| `highlighted` | Chats you highlighted with `H` | `orange` |
| `insert`, `command`, `search` | INSERT, COMMAND and SEARCH; search matches | `green`, `purple`, `yellow` |
| `error` | Errors, messages that failed to send, deleting | `red` |
| `warning` | "Are you sure" popups, things still in progress | `yellow` |
| `success` | Notes that something worked | `green` |
| `reply`, `edit` | The bar over the composer, and the message it's about | `cyan`, `orange` |
| `activity` | "typing…" | `blue` |
| `secret` | Secret chats and their 🔒 | `green` |
| `attach` | Files waiting to be sent | `blue` |
| `code` | Code in messages | `green` |
| `mention` | Mentions in messages (`@username`, or a name that leads to the person) | `blue` |
| `own_bubble`, `other_bubble` | Your messages, and other people's | `bg` tinted `blue`, `surface` |
| `own_meta`, `other_meta` | The time and ✓ on them | `fg` mixed with `blue`, `subtext` |
| `own_reaction`, `other_reaction` | Reactions on them | A shade off the bubble |
| `your_reaction` | Reactions you added | `blue` |
| `names` | Seven colors for people's names in groups | `red`, `orange`, `purple`, `green`, `cyan`, `blue`, `pink` |
| `qr_dark`, `qr_light` | The QR code for logging in | Near black, near white |

If a theme can't be used, tuigram says why in the status bar and uses Catppuccin Mocha until the file is fixed.

Panes and popups have round corners. In terminals whose font can't draw them (the Linux console, the old Windows console), they're square instead. If they look broken in yours, press `?`, go to **Settings**, and turn off **Round corners**, or set `corners` in `settings.toml` to `"square"` (or `"rounded"`; the default `"auto"` picks for your terminal).

If your terminal uses a [Nerd Font](https://www.nerdfonts.com), turn on **Round pills** there too (`nerd_font = true`): unread counts, reactions, the tab you're on and the mode in the status bar get round ends. Other fonts show a box for them, so it's off at first.

A few short animations catch your eye: when you come back to tuigram's window, four lights draw the border of the pane your keys go to, each a quarter of it, until they meet (this needs a terminal that reports focus; in tmux, `set -g focus-events on`). Popups fade in, the toast slides in and out, and a message from someone else glows for a moment as it comes, as does the one `gd`, a pinned message, or a search in the chat that lights no word in it (a row of the media browser, `from:` alone) takes you to; what has no bubble, such as a sticker, doesn't. The words `S` found light up in the message it goes to and fade out. Turn them all off with **Animations** there (`animations = false`).

## Proxy

Where Telegram is blocked, tuigram can connect through a proxy. Type `:proxy` and give its link, then `Enter` and `y` to use it from then on; empty connects directly again. It's saved once tuigram has switched to it, and the saved one's password shows as `•••`:

- `socks5://host:1080`, with `socks5://user:password@host:1080` if it needs a login
- `http://host:3128`
- a Telegram proxy link: `https://t.me/proxy?server=…&port=…&secret=…`, or `t.me/socks?…`

`Enter` on a proxy link in a message asks to use it, naming the server. A proxy sees your IP address and when you use Telegram, but not your messages, which are encrypted to Telegram's servers. An MTProto proxy can also put a channel it promotes in your chat list, marked "proxy sponsor".

To log in through one, set it before starting tuigram: `TG_PROXY=socks5://host:1080 tuigram`, or `proxy = "socks5://host:1080"` in `settings.toml` (in [your data folder](#your-data)). `TG_PROXY` wins over the saved one. If the proxy set can't be used, tuigram says why and doesn't connect at all until it's fixed. The status bar says "Connecting…" or "Waiting for network…" while Telegram can't be reached.

## Your data

Everything lives in one folder on your machine (`tuigram --help` prints its path):

| OS | Location |
| --- | --- |
| macOS | `~/Library/Application Support/tuigram` |
| Linux | `~/.local/share/tuigram` |
| Windows | `%LOCALAPPDATA%\tuigram` |

It holds your login session, [secret chats](#secret-chats), API keys, downloaded files, settings, and [your own themes](#themes) and [sounds](#notification-sound). Deleting it removes your session from this computer, and your secret chats for good. To end the session completely, go to **Settings → Devices** in another Telegram app.

Environment variables:

| Variable | Use |
| --- | --- |
| `TG_DATA_DIR` | Keep the data folder somewhere else |
| `TG_API_ID`, `TG_API_HASH` | Use your own API key instead of the saved or built-in one |
| `TG_PROXY` | Connect through this [proxy](#proxy) instead of the saved one |

## Development

All of tuigram's code is written by [Claude](https://www.anthropic.com/claude), Anthropic's AI, through [Claude Code](https://claude.com/claude-code). [AGENTS.md](AGENTS.md) and [docs/internals/](docs/internals) hold the instructions it works from.

```sh
git clone https://github.com/erictran308/tuigram && cd tuigram
cargo run       # uses the same data folder as the installed app, or TG_DATA_DIR
cargo test
```

Copy `.env.example` to `.env` to keep a separate development session (for example `TG_DATA_DIR=./.tdlib`). Only development builds (`cargo run`) read `.env`: an installed tuigram ignores it, so a `.env` in a folder you cloned can't choose where your session is kept.

## Built with

- [TDLib](https://github.com/tdlib/td) through [tdlib-rs](https://github.com/FedericoBruzzone/tdlib-rs)
- [ratatui](https://ratatui.rs) and [ratatui-image](https://github.com/benjajaja/ratatui-image)
- Voice messages decoded with a trimmed copy of [opus-decoder](https://crates.io/crates/opus-decoder) (ported from [libopus](https://opus-codec.org)), played through [cpal](https://github.com/RustAudio/cpal) on macOS and Windows, ALSA on Linux, and recorded through the same devices, encoded with [libopus](https://opus-codec.org) via the [opus](https://crates.io/crates/opus) crate
- Colors from [Catppuccin](https://catppuccin.com), [Tokyo Night](https://github.com/folke/tokyonight.nvim), [Dracula](https://draculatheme.com), [Gruvbox](https://github.com/morhetz/gruvbox), [Nord](https://www.nordtheme.com) and [Rosé Pine](https://rosepinetheme.com)

## License

[MIT](LICENSE)

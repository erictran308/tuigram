//! The one tmux setting tuigram's image library changes, put back on the way
//! out. ratatui-image switches the pane's `allow-passthrough` on whenever it
//! runs inside tmux, so images can reach the outer terminal. Left on, it
//! would let anything printed in that pane later (a file shown with `cat`,
//! an SSH session) send escape codes past tmux too.

use std::collections::BTreeSet;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// The pane tuigram runs in, and the value it had of its own before (`None`:
/// it took the window's or the server's).
struct Saved {
    pane: String,
    value: Option<String>,
}

static SAVED: OnceLock<Saved> = OnceLock::new();

/// The pane whose setting ratatui-image is about to change: it does when
/// `TERM` or `TERM_PROGRAM` says tmux. Only a pane tmux names for us
/// (`TMUX` and `TMUX_PANE`) can be put back afterwards.
fn pane(env: impl Fn(&str) -> Option<String>) -> Option<String> {
    let set = |name: &str| env(name).filter(|v| !v.is_empty());
    let in_tmux = set("TERM").is_some_and(|t| t.starts_with("tmux"))
        || set("TERM_PROGRAM").is_some_and(|p| p == "tmux");
    let pane = set("TMUX_PANE")?;
    (in_tmux && set("TMUX").is_some()).then_some(pane)
}

/// Remembers the pane's own value. Call before the image picker is made.
pub fn save() {
    let Some(pane) = pane(|name| std::env::var(name).ok()) else {
        return;
    };
    let Ok(out) = Command::new("tmux")
        .args(["show-options", "-pqv", "-t", &pane, "allow-passthrough"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return;
    };
    if out.status.success() {
        let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let value = (!value.is_empty()).then_some(value);
        let _ = SAVED.set(Saved { pane, value });
    }
}

/// Puts the pane's value back. Harmless to call more than once.
pub fn restore() {
    if let Some(saved) = SAVED.get() {
        let _ = Command::new("tmux")
            .args(restore_args(&saved.pane, saved.value.as_deref()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn restore_args(pane: &str, value: Option<&str>) -> Vec<String> {
    let mut args = vec!["set-option".to_string(), "-p".into()];
    if value.is_none() {
        args.push("-u".into());
    }
    args.extend(["-t".into(), pane.into(), "allow-passthrough".into()]);
    args.extend(value.map(String::from));
    args
}

/// Whether the tmux session tuigram runs in has a client attached: with
/// none, no terminal window shows the session, so escape codes would reach
/// no one. Anything odd (tmux gone, the call failed, odd output) counts as
/// attached, and notifications keep going to the terminal as before.
pub fn any_client_attached() -> bool {
    let Ok(out) = Command::new("tmux")
        .args(["display-message", "-p", "#{session_attached}"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return true;
    };
    if !out.status.success() {
        return true;
    }
    attached(&out.stdout)
}

/// The tmux clients showing tuigram's pane's window, in any session (a
/// grouped one shares it). `None` when tmux can't say.
pub fn clients() -> Option<Clients> {
    let pane = std::env::var("TMUX_PANE").ok()?;
    let out = Command::new("tmux")
        .args(["display-message", "-p", "-t", &pane, "#{window_id}", ";"])
        .args([
            "list-clients",
            "-F",
            "#{client_pid} #{window_id} #{client_termtype}",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then(|| showing(&out.stdout)).flatten()
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Clients {
    /// By process: a terminal attaching again is a new one, though its tty
    /// is the same.
    pids: BTreeSet<String>,
    /// What terminals they are, by the name each told tmux
    /// (`client_termtype`, its version left out); `None` for one that
    /// told none, which may be anything.
    kinds: BTreeSet<Option<String>>,
}

impl Clients {
    /// None shows the pane, as in a detached session.
    pub fn is_empty(&self) -> bool {
        self.pids.is_empty()
    }

    /// The one kind of terminal they all are, if tmux knows it.
    pub fn kind(&self) -> Option<&str> {
        let mut kinds = self.kinds.iter();
        match (kinds.next(), kinds.next()) {
            (Some(Some(kind)), None) => Some(kind),
            _ => None,
        }
    }
}

/// The clients in `output` whose window is the pane's, on its first line.
fn showing(output: &[u8]) -> Option<Clients> {
    let output = String::from_utf8_lossy(output);
    let mut lines = output.lines();
    let window = lines.next().filter(|w| w.starts_with('@'))?;
    let mut clients = Clients::default();
    for line in lines {
        let mut fields = line.splitn(3, ' ');
        if let (Some(pid), Some(shown)) = (fields.next(), fields.next())
            && shown == window
        {
            clients.pids.insert(pid.to_string());
            let name = fields.next().unwrap_or_default().split([' ', '(']).next();
            clients
                .kinds
                .insert(name.filter(|n| !n.is_empty()).map(String::from));
        }
    }
    Some(clients)
}

/// A client among `now` that wasn't among those `before` is a terminal
/// that has none of the pictures sent: tmux's passthrough reaches only the
/// clients showing the pane, so one sent while none did reached nobody.
pub fn newcomer(before: Option<&Clients>, now: &Clients) -> bool {
    before.is_some_and(|before| !now.pids.is_subset(&before.pids))
}

/// Whether kitty images may go compressed to the terminals `now` showing
/// the pane: only if all are of the one kind `asked` at startup whether
/// they inflate them. `now` is `None` when tmux can't say who's there.
pub fn all_asked(asked: Option<&str>, now: Option<&Clients>) -> bool {
    asked.is_some() && now.is_some_and(|now| now.kinds.iter().all(|kind| kind.as_deref() == asked))
}

/// The one kind of terminal a terminal query reached: those showing the
/// pane `before` it, if no other came or went by `after` it, when tmux may
/// have learned more of what they are.
pub fn asked(before: Option<Clients>, after: Option<Clients>) -> Option<String> {
    let after = after.filter(|after| before.is_some_and(|before| before.pids == after.pids))?;
    after.kind().map(String::from)
}

/// `#{session_attached}` is tmux's count of clients on the session: the
/// session is watched when it's over zero. Output that doesn't parse
/// counts as watched.
fn attached(output: &[u8]) -> bool {
    match String::from_utf8_lossy(output).trim().parse::<u32>() {
        Ok(clients) => clients > 0,
        Err(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn pane_with(vars: &[(&str, &str)]) -> Option<String> {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        pane(|name| vars.get(name).cloned())
    }

    #[test]
    fn only_a_pane_tmux_names_is_put_back() {
        let tmux = ("TMUX", "/tmp/tmux-501/default,1,0");
        assert_eq!(
            pane_with(&[("TERM_PROGRAM", "tmux"), tmux, ("TMUX_PANE", "%3")]).as_deref(),
            Some("%3")
        );
        assert_eq!(
            pane_with(&[("TERM", "tmux-256color"), tmux, ("TMUX_PANE", "%3")]).as_deref(),
            Some("%3")
        );
        assert_eq!(pane_with(&[("TERM", "tmux-256color")]), None, "over SSH");
        assert_eq!(
            pane_with(&[("TERM", "xterm-256color"), tmux, ("TMUX_PANE", "%3")]),
            None,
            "the image library leaves this one alone"
        );
    }

    #[test]
    fn only_a_client_that_wasnt_showing_the_pane_lacks_its_pictures() {
        let set = |pids: &[&str]| Clients {
            pids: pids.iter().map(|n| n.to_string()).collect(),
            kinds: BTreeSet::new(),
        };
        // The pane's window, then each client's, in any session.
        assert_eq!(
            showing(b"@3\n4012 @3\n977 @5\n5120 @3\n").map(|c| c.pids),
            Some(set(&["4012", "5120"]).pids)
        );
        assert_eq!(showing(b"@3\n977 @5\n"), Some(set(&[])), "hidden from all");
        assert_eq!(showing(b"@3\n"), Some(set(&[])), "none attached");
        assert_eq!(showing(b""), None, "tmux said nothing");

        let both = set(&["4012", "977"]);
        // Two terminals on the pane: tmux's passthrough reached both.
        assert!(!newcomer(Some(&both), &both), "switching between them");
        assert!(!newcomer(Some(&both), &set(&["977"])), "one left");
        assert!(newcomer(Some(&set(&["977"])), &both), "one came");
        assert!(
            newcomer(Some(&set(&["977"])), &set(&["5120"])),
            "another, or the same tab again"
        );
        assert!(
            newcomer(Some(&set(&[])), &set(&["977"])),
            "its window shown again: what was sent meanwhile reached nobody"
        );
        assert!(!newcomer(None, &both), "nothing known before");
    }

    #[test]
    fn images_go_compressed_only_to_the_one_kind_of_terminal_asked() {
        let clients = |output: &str| showing(output.as_bytes()).unwrap();
        // Only those showing the pane were asked, at startup.
        let asked = clients("@3\n4012 @3 ghostty 1.2.0\n977 @5 kitty(0.39.1)\n");
        assert_eq!(asked.kind(), Some("ghostty"));
        let asked = asked.kind();

        let upgraded = clients("@3\n5120 @3 ghostty 1.3.0\n");
        assert!(
            all_asked(asked, Some(&upgraded)),
            "the same kind, attached again"
        );
        let kitty = clients("@3\n5120 @3 ghostty 1.2.0\n977 @3 kitty(0.39.1)\n");
        assert!(!all_asked(asked, Some(&kitty)), "another kind came");
        let untold = clients("@3\n5120 @3 \n");
        assert!(
            !all_asked(asked, Some(&untold)),
            "one that told tmux nothing"
        );
        assert!(
            !all_asked(None, Some(&upgraded)),
            "none known to have been asked"
        );
        let hidden = clients("@3\n977 @5 kitty(0.39.1)\n");
        assert!(all_asked(asked, Some(&hidden)), "nobody sees what's sent");
        assert!(!all_asked(asked, None), "tmux can't say who's there");

        let both = clients("@3\n4012 @3 ghostty 1.2.0\n977 @3 kitty(0.39.1)\n");
        assert_eq!(
            both.kind(),
            None,
            "asked together: either may have answered"
        );
        assert_eq!(clients("@3\n4012 @3 \n").kind(), None, "tmux doesn't know");
        assert_eq!(clients("@3\n4012 @3\n").kind(), None, "nor knows to ask");
        assert_eq!(clients("@3\n").kind(), None, "nobody asked");
    }

    #[test]
    fn the_query_reached_only_the_terminals_there_all_through_it() {
        let clients = |output: &str| showing(output.as_bytes());
        let ghostty = || clients("@3\n4012 @3 ghostty 1.2.0\n");
        assert_eq!(asked(ghostty(), ghostty()).as_deref(), Some("ghostty"));
        let other = clients("@3\n5120 @3 ghostty 1.2.0\n");
        assert_eq!(asked(ghostty(), other), None, "one left and another came");
        let more = clients("@3\n4012 @3 ghostty 1.2.0\n5120 @3 ghostty 1.2.0\n");
        assert_eq!(asked(ghostty(), more), None, "one came during it");
        assert_eq!(asked(None, ghostty()), None, "tmux said nothing before");
        assert_eq!(asked(ghostty(), None), None, "nor after");
        let unnamed = clients("@3\n4012 @3 \n");
        assert_eq!(
            asked(unnamed, ghostty()).as_deref(),
            Some("ghostty"),
            "tmux learned its name during the query"
        );
    }

    #[test]
    fn the_session_is_watched_when_tmux_counts_a_client() {
        assert!(attached(b"1\n"));
        assert!(attached(b"2\n"));
        assert!(!attached(b"0\n"));
        assert!(attached(b""), "tmux said nothing: assume someone watches");
        assert!(attached(b"junk"), "odd output: assume someone watches");
    }

    #[test]
    fn the_pane_gets_its_own_value_back_or_none() {
        assert_eq!(
            restore_args("%3", None),
            ["set-option", "-p", "-u", "-t", "%3", "allow-passthrough"]
        );
        assert_eq!(
            restore_args("%3", Some("off")),
            ["set-option", "-p", "-t", "%3", "allow-passthrough", "off"]
        );
    }
}

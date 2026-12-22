//! What Telegram lets you send in a group or channel, and the words that
//! say why not: its admins can keep any kind of message from all its
//! members or from you alone, for good or until a date.

use tdlib_rs::types::ChatPermissions;

use crate::{lang, schedule};

/// The kinds of message tuigram sends, as Telegram's permissions tell them
/// apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    Text,
    Photo,
    File,
    Voice,
    Poll,
    /// Stickers, GIFs and dice (TDLib's `can_send_other_messages`).
    Extra,
}

impl What {
    pub const ANY: &[What] = &[
        What::Text,
        What::Photo,
        What::File,
        What::Voice,
        What::Poll,
        What::Extra,
    ];

    fn allowed(self, by: &ChatPermissions) -> bool {
        match self {
            What::Text => by.can_send_basic_messages,
            What::Photo => by.can_send_photos,
            What::File => by.can_send_documents,
            What::Voice => by.can_send_voice_notes,
            What::Poll => by.can_send_polls,
            What::Extra => by.can_send_other_messages,
        }
    }

    fn words(self) -> &'static str {
        match self {
            What::Text => lang::t("text messages"),
            What::Photo => lang::t("photos"),
            What::File => lang::t("files"),
            What::Voice => lang::t("voice messages"),
            What::Poll => lang::t("polls"),
            What::Extra => lang::t("stickers"),
        }
    }
}

/// Your place in a group, where it changes what you may send there.
#[derive(Clone, Debug, PartialEq)]
pub enum Own {
    /// Its owner or an admin: whatever members may, you send anything.
    Anything,
    /// Its admins restricted you to these until `until` (Unix time; 0 for
    /// good), on top of what they keep from every member.
    Only {
        permissions: ChatPermissions,
        until: i32,
    },
}

/// Why none of `kinds` can be sent at `now` in a group whose members may
/// send `members`, or `None` if one can.
pub fn barred(
    members: &ChatPermissions,
    own: Option<&Own>,
    kinds: &[What],
    now: i64,
) -> Option<String> {
    let mine = match own {
        Some(Own::Anything) => return None,
        Some(Own::Only { permissions, until }) if *until == 0 || i64::from(*until) > now => {
            Some((permissions, *until))
        }
        _ => None,
    };
    let from_me = |kind: What| mine.is_some_and(|(by, _)| !kind.allowed(by));
    let can = |kind: &What| kind.allowed(members) && !from_me(*kind);
    if kinds.iter().any(can) {
        return None;
    }
    let what = match kinds {
        [kind, ..] if What::ANY.iter().any(can) => kind.words(),
        _ => lang::t("messages"),
    };
    let Some((_, until)) = mine.filter(|_| kinds.iter().any(|&kind| from_me(kind))) else {
        return Some(lang::f(
            "This group doesn't let its members send {what}",
            &[("what", &what)],
        ));
    };
    Some(if until == 0 {
        lang::f(
            "The admins of this group have restricted your ability to send {what}",
            &[("what", &what)],
        )
    } else {
        let date = schedule::describe(until, &chrono::Local::now());
        lang::f(
            "The admins of this group have restricted your ability to send {what} until {date}",
            &[("what", &what), ("date", &date)],
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> ChatPermissions {
        ChatPermissions {
            can_send_basic_messages: true,
            can_send_documents: true,
            can_send_photos: true,
            can_send_voice_notes: true,
            can_send_polls: true,
            can_send_other_messages: true,
            ..Default::default()
        }
    }

    fn muted(until: i32) -> Own {
        Own::Only {
            permissions: ChatPermissions::default(),
            until,
        }
    }

    #[test]
    fn a_mute_says_whose_doing_it_is_and_ends_at_its_date() {
        let why = |members: &ChatPermissions, own: Option<&Own>, now| {
            barred(members, own, What::ANY, now)
        };
        assert_eq!(why(&all(), None, 0), None);
        assert_eq!(
            why(&all(), Some(&muted(0)), 0).unwrap(),
            "The admins of this group have restricted your ability to send messages"
        );
        let until = why(&all(), Some(&muted(1_000)), 999).unwrap();
        assert!(until.contains("send messages until "), "{until}");
        assert_eq!(why(&all(), Some(&muted(1_000)), 1_000), None);
        let none = ChatPermissions::default();
        assert_eq!(
            why(&none, None, 0).unwrap(),
            "This group doesn't let its members send messages"
        );
        assert_eq!(why(&none, Some(&Own::Anything), 0), None, "its admins may");
    }

    #[test]
    fn a_kind_kept_back_alone_is_named_and_leaves_the_others() {
        let members = ChatPermissions {
            can_send_photos: false,
            ..all()
        };
        let why = |kinds: &[What]| barred(&members, None, kinds, 0);
        assert_eq!(why(What::ANY), None);
        assert_eq!(why(&[What::Text]), None);
        assert_eq!(why(&[What::File, What::Photo]), None, "a file still goes");
        assert_eq!(
            why(&[What::Photo]).unwrap(),
            "This group doesn't let its members send photos"
        );
    }
}

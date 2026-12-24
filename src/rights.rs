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
    /// Videos, video messages and music, which tuigram only passes on.
    Passed,
}

impl What {
    /// What tuigram writes, records or picks itself.
    pub const ANY: &[What] = &[
        What::Text,
        What::Photo,
        What::File,
        What::Voice,
        What::Poll,
        What::Extra,
    ];
    /// What can be attached.
    pub const ATTACHED: &[What] = &[What::File, What::Photo];
    /// What the composer can send, written or attached.
    pub const WRITTEN: &[What] = &[What::Text, What::Photo, What::File, What::Extra];
    /// What a message made elsewhere can be: one forwarded, and sent again
    /// if that failed, or scheduled in another app.
    pub const EVERY: &[What] = &[
        What::Text,
        What::Photo,
        What::File,
        What::Voice,
        What::Poll,
        What::Extra,
        What::Passed,
    ];

    fn allowed(self, by: &ChatPermissions) -> bool {
        match self {
            What::Text => by.can_send_basic_messages,
            What::Photo => by.can_send_photos,
            What::File => by.can_send_documents,
            What::Voice => by.can_send_voice_notes,
            What::Poll => by.can_send_polls,
            What::Extra => by.can_send_other_messages,
            What::Passed => by.can_send_videos || by.can_send_video_notes || by.can_send_audios,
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
            What::Passed => lang::t("messages"),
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
/// send `members`, or `None` if one can. `members` is `None` where that
/// doesn't hold you back: you boosted the group enough, or TDLib hasn't said
/// yet whether you did and Telegram is left to decide.
pub fn barred(
    members: Option<&ChatPermissions>,
    own: Option<&Own>,
    kinds: &[What],
    now: i64,
) -> Option<String> {
    let mine = match own {
        Some(Own::Anything) => return None,
        // TDLib's update may lift it first, by Telegram's clock, but none
        // comes if TDLib looked at it in the second before its own timer.
        Some(Own::Only { permissions, until }) if *until == 0 || i64::from(*until) > now => {
            Some((permissions, *until))
        }
        _ => None,
    };
    let members_can = |kind: &What| members.is_none_or(|by| kind.allowed(by));
    let can = |kind: &What| members_can(kind) && mine.is_none_or(|(by, _)| kind.allowed(by));
    if kinds.iter().any(can) {
        return None;
    }
    // Said of all messages, it's about all of them that it must be true.
    let all = !What::ANY.iter().any(can);
    let others = if all { What::ANY } else { &[] };
    // Your restriction's end changes nothing for a kind no member may send.
    let by_mine = kinds.iter().chain(others).find(|kind| members_can(kind));
    let what = match by_mine.or(kinds.first()) {
        Some(kind) if !all => kind.words(),
        _ => lang::t("messages"),
    };
    let Some((_, until)) = mine.filter(|_| by_mine.is_some()) else {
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
            barred(Some(members), own, What::ANY, now)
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
        // No date where the group's own rule outlasts it.
        assert_eq!(
            why(&none, Some(&muted(1_000)), 0).unwrap(),
            "This group doesn't let its members send messages"
        );
        // Muted where members may send photos: the mute is why there's no
        // message at all, whatever kind is asked about.
        let photos = ChatPermissions {
            can_send_photos: true,
            ..Default::default()
        };
        for kinds in [&[What::Text][..], What::ANY] {
            let why = barred(Some(&photos), Some(&muted(1_000)), kinds, 0).unwrap();
            assert!(why.contains("your ability to send messages until"), "{why}");
        }
        // Of two kinds, the one named is the one your restriction holds back.
        let no_files = ChatPermissions {
            can_send_documents: false,
            ..all()
        };
        let no_photos = Own::Only {
            permissions: ChatPermissions {
                can_send_photos: false,
                ..all()
            },
            until: 1_000,
        };
        let why = barred(Some(&no_files), Some(&no_photos), What::ATTACHED, 0).unwrap();
        assert!(why.contains("your ability to send photos until"), "{why}");
        // Boosting lifts the group's rule, not a restriction of your own.
        assert_eq!(barred(None, None, What::ANY, 0), None);
        assert!(barred(None, Some(&muted(0)), What::ANY, 0).is_some());
    }

    #[test]
    fn a_group_that_takes_only_videos_takes_one_forwarded() {
        let members = ChatPermissions {
            can_send_videos: true,
            ..Default::default()
        };
        assert_eq!(barred(Some(&members), None, What::EVERY, 0), None);
        assert_eq!(
            barred(Some(&members), None, What::ANY, 0).unwrap(),
            "This group doesn't let its members send messages",
            "tuigram makes none"
        );
    }

    #[test]
    fn a_kind_kept_back_alone_is_named_and_leaves_the_others() {
        let members = ChatPermissions {
            can_send_photos: false,
            ..all()
        };
        let why = |kinds: &[What]| barred(Some(&members), None, kinds, 0);
        assert_eq!(why(What::ANY), None);
        assert_eq!(why(&[What::Text]), None);
        assert_eq!(why(What::ATTACHED), None, "a file still goes");
        assert_eq!(
            why(&[What::Photo]).unwrap(),
            "This group doesn't let its members send photos"
        );
    }
}

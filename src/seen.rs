//! Who has seen a message of yours: `gs` lists them in a group, and says
//! when the other person read it in a chat with one. Telegram keeps this
//! for a short while, and only for small groups (`can_get_viewers`,
//! `can_get_read_date`). Asking tells nobody and reads nothing.

use chrono::{Local, TimeZone};
use tdlib_rs::enums::MessageReadDate;
use tdlib_rs::types;

use crate::lang;

/// Someone who has seen it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Viewer {
    pub user_id: i64,
    /// About when, as a unix time.
    pub date: i32,
}

/// What Telegram says of who has seen a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seen {
    /// In a group: who has, the latest first.
    By(Vec<Viewer>),
    /// In a chat with one person: when they read it.
    Read(i32),
    /// It can't or won't say, or they haven't read it: why, in English, to
    /// be put in the language set where it's said.
    No(&'static str),
    /// It tells neither who nor when for this message, which is said for the
    /// kind of chat it's in.
    Untold,
}

impl Seen {
    pub fn by(viewers: &[types::MessageViewer]) -> Self {
        let mut viewers: Vec<Viewer> = viewers
            .iter()
            .map(|v| Viewer {
                user_id: v.user_id,
                date: v.view_date,
            })
            .collect();
        viewers.sort_by_key(|v| std::cmp::Reverse(v.date));
        Self::By(viewers)
    }

    pub fn read(date: &MessageReadDate) -> Self {
        match date {
            MessageReadDate::Read(read) => Self::Read(read.read_date),
            MessageReadDate::Unread => Self::No(lang::key("Not read yet")),
            MessageReadDate::TooOld => Self::No(lang::key("Too old: Telegram forgot when")),
            MessageReadDate::UserPrivacyRestricted => {
                Self::No(lang::key("They don't share when they read messages"))
            }
            MessageReadDate::MyPrivacyRestricted => Self::No(lang::key(
                "You don't share when you read messages, so Telegram doesn't say when they do",
            )),
        }
    }
}

/// The popup over a group's messages.
pub struct SeenBy {
    pub chat_id: i64,
    pub message_id: i64,
    /// The `gs` it answers, so an answer to an earlier one is dropped.
    pub request: u32,
    /// It's a voice or video message, whose viewers are those who played it.
    pub played: bool,
    /// `None` until Telegram says.
    pub viewers: Option<Vec<Viewer>>,
    pub selected: usize,
}

impl SeenBy {
    pub fn new(chat_id: i64, message_id: i64, played: bool, request: u32) -> Self {
        Self {
            chat_id,
            message_id,
            request,
            played,
            viewers: None,
            selected: 0,
        }
    }

    /// Moves the cursor `delta` rows, stopping at either end.
    pub fn move_cursor(&mut self, delta: isize) {
        let last = self.viewers.as_ref().map_or(0, Vec::len).saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(delta).min(last);
    }

    pub fn current(&self) -> Option<&Viewer> {
        self.viewers.as_ref()?.get(self.selected)
    }
}

/// "14:32" today, "12 Dec 14:32" before.
pub fn when(date: i32) -> String {
    when_on(date, Local::now().date_naive())
}

/// [`when`], `today` being the day it is.
fn when_on(date: i32, today: chrono::NaiveDate) -> String {
    let Some(at) = Local.timestamp_opt(date.into(), 0).single() else {
        return String::new();
    };
    let time = at.format("%H:%M");
    match at.date_naive() == today {
        true => time.to_string(),
        false => format!("{} {time}", lang::day_month(&at)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewers_are_listed_the_latest_first() {
        let viewer = |user_id, view_date| types::MessageViewer { user_id, view_date };
        let Seen::By(viewers) = Seen::by(&[viewer(1, 100), viewer(2, 300), viewer(3, 200)]) else {
            panic!("a list");
        };
        let ids: Vec<i64> = viewers.iter().map(|v| v.user_id).collect();
        assert_eq!(ids, [2, 3, 1]);
    }

    #[test]
    fn the_day_is_said_unless_its_today() {
        let at = Local.with_ymd_and_hms(2026, 12, 14, 14, 32, 0).unwrap();
        let date = at.timestamp() as i32;
        assert_eq!(when_on(date, at.date_naive()), "14:32");
        let later = at.date_naive() + chrono::Duration::days(3);
        assert_eq!(when_on(date, later), "14 Dec 14:32");
    }
}

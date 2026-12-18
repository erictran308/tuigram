//! A channel post's comments, shown with `c` in a pane beside its messages.
//! They're a thread in the channel's discussion group, which TDLib names
//! once asked (`getMessageThread`), then gives a page at a time
//! (`getMessageThreadHistory`). Nothing in them is marked as read: read
//! receipts go out only from where they always have.

use tdlib_rs::enums::MessageTopic;
use tdlib_rs::types::Message;

use crate::messages::OpenChat;
use crate::tg::Page;

pub struct Comments {
    /// The post, by its channel and message id.
    pub post: (i64, i64),
    /// Where the comments are, once TDLib says: the discussion group's chat
    /// and the thread's id in it.
    pub thread: Option<(i64, i64)>,
    /// The comments, as a chat of their own, with their own composer: the
    /// keys do in them what they do in a chat ([`crate::app::Pane`]).
    pub open: OpenChat,
    /// Whether the frame has them beside the chat, where there's room and
    /// the settings don't want a popup ([`crate::ui::place_comments`]);
    /// else they're a popup while they have the keys, and out of sight
    /// otherwise.
    pub beside: bool,
    /// Their post was deleted while you wrote in their box: nothing more
    /// is sent, and they close as you leave it.
    pub gone: bool,
    /// Their post's bubble, as last drawn over them or marked in the chat,
    /// for when it's no longer loaded ([`OpenChat::excerpt`]).
    pub about: Option<OpenChat>,
    /// In their popup, the keys are on their post over them (Tab), whose
    /// rows they scroll, not on the comments ([`crate::app::App::reading_post`]).
    pub on_post: bool,
    /// Rows of their post scrolled past, in their popup.
    pub post_top: usize,
    /// The group the comments before left open in TDLib, until TDLib says
    /// where these are: a close and an open could reach it in either order.
    pub kept: Option<i64>,
    /// Their group was left to other comments, or the chat, to close.
    handed_over: bool,
}

impl Comments {
    pub fn new(post: (i64, i64), beside: bool) -> Self {
        let mut open = OpenChat::new(0);
        // Until TDLib says where they are, and then what they are.
        open.loading = Some(Page::Latest);
        Self {
            post,
            thread: None,
            open,
            beside,
            gone: false,
            about: None,
            on_post: false,
            post_top: 0,
            kept: None,
            handed_over: false,
        }
    }

    /// The group they keep open in TDLib, which TDLib sends new comments of
    /// only while it's open.
    pub fn group(&self) -> Option<i64> {
        let group = self.thread.map(|(group, _)| group).or(self.kept);
        group.filter(|_| !self.handed_over)
    }

    /// TDLib named the thread, in discussion group `chat_id`: the comments
    /// are its messages, whose first page is still to ask for.
    pub fn found(&mut self, chat_id: i64, thread_id: i64) {
        self.thread = Some((chat_id, thread_id));
        self.open = OpenChat::new(chat_id);
        self.open.thread = Some(thread_id);
    }

    /// Their messages, as a pane, once TDLib said where they are: before,
    /// `open` is no chat's, there only to say they're loading.
    pub fn pane(&self) -> Option<&OpenChat> {
        self.thread.map(|_| &self.open)
    }

    pub fn pane_mut(&mut self) -> Option<&mut OpenChat> {
        self.thread.is_some().then_some(&mut self.open)
    }

    /// Their group is someone else's to close in TDLib now.
    pub fn forget_group(&mut self) {
        self.handed_over = true;
    }

    /// Whether a new message is a comment of this thread.
    pub fn takes(&self, chat_id: i64, thread_id: Option<i64>) -> bool {
        self.thread
            .is_some_and(|(chat, thread)| chat == chat_id && Some(thread) == thread_id)
    }
}

/// The comment thread a message is in, if it's in one.
pub fn thread_of(message: &Message) -> Option<i64> {
    match &message.topic_id {
        Some(MessageTopic::Thread(t)) => Some(t.message_thread_id),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_are_the_messages_of_their_thread_once_telegram_names_it() {
        let mut comments = Comments::new((-100, 7), true);
        assert!(!comments.takes(-200, Some(55)), "nowhere yet");
        comments.found(-200, 55);
        assert_eq!(
            comments.open.destination(),
            (-200, Some(crate::tg::Topic::Thread(55)))
        );
        assert!(comments.takes(-200, Some(55)));
        assert!(!comments.takes(-200, None), "not in the thread");
        assert!(!comments.takes(-300, Some(55)));
    }
}

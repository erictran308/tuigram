//! A channel post's comments, shown over the messages with `c`. They're a
//! thread in the channel's discussion group, which TDLib names once asked
//! (`getMessageThread`), then gives a page at a time
//! (`getMessageThreadHistory`). Nothing in them is marked as read: read
//! receipts go out only from where they always have.

use tdlib_rs::enums::MessageTopic;
use tdlib_rs::types::Message;

use crate::messages::OpenChat;
use crate::tg::Page;

/// Comments loaded ahead of the cursor, as for a chat's history.
const LOAD_AHEAD: usize = 10;

pub struct Comments {
    /// The post, by its channel and message id.
    pub post: (i64, i64),
    /// Where the comments are, once TDLib says: the discussion group's chat
    /// and the thread's id in it.
    pub thread: Option<(i64, i64)>,
    /// The comments, as a chat of their own, for drawing and moving in.
    pub open: OpenChat,
}

impl Comments {
    pub fn new(post: (i64, i64)) -> Self {
        Self {
            post,
            thread: None,
            open: OpenChat::new(0),
        }
    }

    /// TDLib named the thread: its newest page is the first to ask for.
    pub fn found(&mut self, chat_id: i64, thread_id: i64) -> Page {
        self.thread = Some((chat_id, thread_id));
        self.open = OpenChat::new(chat_id);
        self.open.loading = Some(Page::Latest);
        Page::Latest
    }

    /// Whether a page answers what this asked for: its thread and its page.
    pub fn wants(&self, chat_id: i64, thread_id: i64, page: Page) -> bool {
        self.thread == Some((chat_id, thread_id)) && self.open.loading == Some(page)
    }

    /// Whether a new message is a comment of this thread.
    pub fn takes(&self, chat_id: i64, thread_id: Option<i64>) -> bool {
        self.thread
            .is_some_and(|(chat, thread)| chat == chat_id && Some(thread) == thread_id)
    }

    /// Moves the cursor `delta` comments; returns an older page to ask for
    /// when it nears the oldest loaded.
    pub fn move_cursor(&mut self, delta: isize) -> Option<Page> {
        let at = self.open.move_cursor(delta)?;
        if at >= LOAD_AHEAD || self.open.loading.is_some() || self.open.all_loaded {
            return None;
        }
        let page = Page::Older(self.open.oldest_id()?);
        self.open.loading = Some(page);
        Some(page)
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
    use crate::messages::tests::page;

    #[test]
    fn comments_load_from_their_thread_and_older_ones_as_the_cursor_climbs() {
        let mut comments = Comments::new((-100, 7));
        assert!(!comments.wants(-200, 55, Page::Latest), "nowhere yet");
        assert_eq!(comments.found(-200, 55), Page::Latest);
        assert!(comments.wants(-200, 55, Page::Latest));
        assert!(!comments.wants(-200, 56, Page::Latest), "another thread");

        comments.open.loading = None;
        comments.open.add_page(Page::Latest, page(31..=50));
        assert_eq!(comments.move_cursor(-5), None, "far from the oldest");
        assert_eq!(comments.move_cursor(-10), Some(Page::Older(31)));
        assert!(comments.wants(-200, 55, Page::Older(31)));
        assert_eq!(comments.move_cursor(-1), None, "one page at a time");

        assert!(comments.takes(-200, Some(55)));
        assert!(!comments.takes(-200, None), "not in the thread");
        assert!(!comments.takes(-300, Some(55)));
    }
}

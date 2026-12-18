//! Polls: drawn as text in their bubble, with how people voted once you
//! have (as in Telegram), and Enter to vote.

use tdlib_rs::enums::PollType;
use tdlib_rs::types;

use crate::lang;
use crate::messages::without_spoilers;
use crate::text;

/// Cells of the bar that shows an answer's share of the votes.
const BAR: usize = 10;

/// A poll, as its message shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Poll {
    pub question: String,
    pub answers: Vec<Answer>,
    pub voters: i32,
    /// Voters can pick more than one answer.
    pub several: bool,
    /// A quiz has one right answer.
    pub quiz: bool,
    /// The right answer of a quiz, once Telegram says: after you answered,
    /// or once it's closed.
    pub correct: Option<usize>,
    pub anonymous: bool,
    pub closed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub text: String,
    pub voters: i32,
    pub percent: i32,
    /// You picked it.
    pub chosen: bool,
}

impl Poll {
    pub fn new(poll: &types::Poll) -> Self {
        let line = |text: &types::FormattedText| text::flat(&without_spoilers(text));
        let (several, quiz, correct) = match &poll.r#type {
            PollType::Regular(r) => (r.allow_multiple_answers, false, None),
            PollType::Quiz(q) => (false, true, usize::try_from(q.correct_option_id).ok()),
        };
        Poll {
            question: line(&poll.question),
            answers: poll
                .options
                .iter()
                .map(|o| Answer {
                    text: line(&o.text),
                    voters: o.voter_count,
                    percent: o.vote_percentage.clamp(0, 100),
                    chosen: o.is_chosen,
                })
                .collect(),
            voters: poll.total_voter_count,
            several,
            quiz,
            correct,
            anonymous: poll.is_anonymous,
            closed: poll.is_closed,
        }
    }

    pub fn voted(&self) -> bool {
        self.answers.iter().any(|a| a.chosen)
    }

    /// Why Enter can't vote in it, if it can't.
    pub fn cant_vote(&self) -> Option<&'static str> {
        if self.closed && self.quiz {
            Some(lang::tc("quiz", "This poll is closed"))
        } else if self.closed {
            Some(lang::t("This poll is closed"))
        } else if self.quiz && self.voted() {
            Some(lang::t("You answered this quiz"))
        } else {
            None
        }
    }

    /// The poll as its bubble's text: the question, what kind of poll it
    /// is, then the answers, with how they're doing once you voted or it
    /// closed, as Telegram shows them.
    pub fn text(&self) -> String {
        let kind = match (self.anonymous, self.quiz) {
            (true, true) => lang::t("Anonymous quiz"),
            (true, false) => lang::t("Anonymous poll"),
            (false, true) => lang::t("Quiz"),
            (false, false) => lang::t("Poll"),
        };
        let votes = lang::n(self.voters.into(), "{n} vote", "{n} votes", &[]);
        let mut about = vec![kind.to_string()];
        if self.several {
            about.push(lang::t("pick several").into());
        }
        about.push(votes);
        if self.closed {
            let closed = match self.quiz {
                true => lang::tc("quiz", "closed"),
                false => lang::t("closed"),
            };
            about.push(closed.into());
        }
        let mut lines = vec![format!("📊 {}", self.question), about.join(" · ")];
        let results = self.voted() || self.closed;
        for (i, answer) in self.answers.iter().enumerate() {
            let mark = match () {
                _ if results && self.correct == Some(i) => "✓",
                _ if answer.chosen && self.quiz => "✗",
                _ if answer.chosen => "●",
                _ => "○",
            };
            lines.push(format!("{mark} {}", answer.text));
            if results {
                let filled = (answer.percent as usize * BAR + 50) / 100;
                let bar = format!("{}{}", "█".repeat(filled), "░".repeat(BAR - filled));
                lines.push(format!("  {bar} {}%", answer.percent));
            }
        }
        lines.join("\n")
    }
}

/// Enter on a poll: its answers to vote for. With several allowed, Space
/// ticks them and Enter sends the ticked ones.
pub struct VoteMenu {
    /// The chat the poll is in, and its message.
    pub chat_id: i64,
    pub message_id: i64,
    pub question: String,
    pub answers: Vec<String>,
    pub ticked: Vec<bool>,
    pub several: bool,
    /// You voted, so a last row takes it back.
    pub can_retract: bool,
    pub selected: usize,
}

/// What Enter in the vote popup does.
#[derive(Debug, PartialEq, Eq)]
pub enum Vote {
    /// Vote for these answers, by index.
    For(Vec<i32>),
    Retract,
}

impl VoteMenu {
    pub fn new(chat_id: i64, message_id: i64, poll: &Poll) -> Self {
        Self {
            chat_id,
            message_id,
            question: poll.question.clone(),
            answers: poll.answers.iter().map(|a| a.text.clone()).collect(),
            ticked: poll.answers.iter().map(|a| a.chosen).collect(),
            several: poll.several,
            can_retract: poll.voted(),
            // On your answer, so it's clear what you voted for.
            selected: poll.answers.iter().position(|a| a.chosen).unwrap_or(0),
        }
    }

    /// Rows: the answers, then "take back" if you voted.
    pub fn rows(&self) -> usize {
        self.answers.len() + usize::from(self.can_retract)
    }

    pub fn move_by(&mut self, delta: isize) {
        let last = self.rows().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(delta).min(last);
    }

    /// Space: ticks or unticks the answer under the cursor, in a poll that
    /// takes several.
    pub fn tick(&mut self) {
        if self.several
            && let Some(ticked) = self.ticked.get_mut(self.selected)
        {
            *ticked = !*ticked;
        }
    }

    /// Enter: the answer under the cursor, or the ticked ones in a poll
    /// that takes several (the one under the cursor if none are).
    pub fn vote(&self) -> Vote {
        if self.selected >= self.answers.len() {
            return Vote::Retract;
        }
        let ticked: Vec<i32> = (0..self.answers.len())
            .filter(|&i| self.ticked[i])
            .map(|i| i as i32)
            .collect();
        if self.several && !ticked.is_empty() {
            Vote::For(ticked)
        } else {
            Vote::For(vec![self.selected as i32])
        }
    }
}

/// The fewest answers a poll takes, as Telegram allows.
pub const MIN_ANSWERS: usize = 2;
/// The most answers a poll takes, as Telegram allows.
pub const MAX_ANSWERS: usize = 10;
/// The longest question Telegram takes, in characters.
pub const MAX_QUESTION: usize = 255;
/// The longest answer Telegram takes, in characters.
pub const MAX_ANSWER: usize = 100;

/// A text's length as Telegram counts it: in UTF-16 units, two for an emoji
/// past U+FFFF.
fn telegram_length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Which line of a poll the `:poll` prompts are asking for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PollStep {
    Question,
    /// One answer at a time; an empty line finishes them.
    Answer,
    Flags,
}

/// A poll being made through the `:poll` prompts: what's gathered so far.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PollDraft {
    pub question: String,
    pub answers: Vec<String>,
}

impl PollDraft {
    /// The question line: kept if it isn't empty or longer than Telegram
    /// takes, then answers are asked.
    pub fn set_question(&mut self, text: &str) -> Result<PollStep, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err(lang::t("A poll needs a question").into());
        }
        if telegram_length(text) > MAX_QUESTION {
            return Err(lang::f(
                "A poll's question takes at most {max} characters",
                &[("max", &MAX_QUESTION)],
            ));
        }
        self.question = text.into();
        Ok(PollStep::Answer)
    }

    /// An answer line, or an empty one to stop adding: with at least
    /// [`MIN_ANSWERS`] it's on to the flags; with fewer it says so and
    /// stays. The [`MAX_ANSWERS`]th answer goes to the flags by itself.
    /// One Telegram wouldn't take, too long or there already, stays to fix.
    pub fn add_answer(&mut self, text: &str) -> Result<PollStep, String> {
        let text = text.trim();
        if text.is_empty() {
            if self.answers.len() < MIN_ANSWERS {
                return Err(lang::f(
                    "A poll takes at least {min} answers",
                    &[("min", &MIN_ANSWERS)],
                ));
            }
            return Ok(PollStep::Flags);
        }
        if telegram_length(text) > MAX_ANSWER {
            return Err(lang::f(
                "An answer takes at most {max} characters",
                &[("max", &MAX_ANSWER)],
            ));
        }
        if self.answers.iter().any(|a| a == text) {
            return Err(lang::t("That answer is there already").into());
        }
        self.answers.push(text.into());
        Ok(match self.answers.len() {
            MAX_ANSWERS => PollStep::Flags,
            _ => PollStep::Answer,
        })
    }
}

/// The flags line of the `:poll` wizard: `a` for an anonymous poll (on to
/// start with), `m` to allow several answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PollFlags {
    pub anonymous: bool,
    pub several: bool,
}

impl PollFlags {
    /// The flags as typed, so `am` and `ma` are the same. Anything that
    /// isn't `a` or `m` is a typo, and is said; so is a public poll in a
    /// `channel`, which Telegram doesn't take.
    pub fn parse(text: &str, channel: bool) -> Result<Self, String> {
        let text = text.trim();
        if !text.chars().all(|c| matches!(c, 'a' | 'm')) {
            return Err(
                lang::t("Poll flags are only a (anonymous) and m (several answers)").into(),
            );
        }
        let anonymous = text.contains('a');
        if channel && !anonymous {
            return Err(lang::t("Polls in a channel are anonymous: keep the a").into());
        }
        Ok(Self {
            anonymous,
            several: text.contains('m'),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn poll(chosen: Option<usize>, closed: bool) -> Poll {
        let answer = |text: &str, voters, percent, i| Answer {
            text: text.into(),
            voters,
            percent,
            chosen: chosen == Some(i),
        };
        Poll {
            question: "Lunch?".into(),
            answers: vec![answer("Pizza", 5, 62, 0), answer("Sushi", 3, 38, 1)],
            voters: 8,
            several: false,
            quiz: false,
            correct: None,
            anonymous: true,
            closed,
        }
    }

    #[test]
    fn the_poll_wizard_gathers_a_question_then_two_to_ten_answers() {
        let mut draft = PollDraft::default();
        assert_eq!(
            draft.set_question("  "),
            Err("A poll needs a question".into())
        );
        assert_eq!(draft.set_question(" Lunch? "), Ok(PollStep::Answer));
        assert_eq!(draft.question, "Lunch?");

        // An empty line before two answers stays, saying why.
        assert_eq!(
            draft.add_answer(""),
            Err("A poll takes at least 2 answers".into())
        );
        assert_eq!(draft.add_answer("Pizza"), Ok(PollStep::Answer));
        assert_eq!(draft.add_answer(" Sushi "), Ok(PollStep::Answer));
        assert_eq!(draft.answers, ["Pizza", "Sushi"]);

        // With two, an empty line is on to the flags.
        assert_eq!(draft.add_answer(""), Ok(PollStep::Flags));

        // More answers, to the most: the tenth goes on by itself.
        let mut draft = PollDraft::default();
        for i in 1..MAX_ANSWERS {
            assert_eq!(draft.add_answer(&format!("{i}")), Ok(PollStep::Answer));
        }
        assert_eq!(draft.add_answer("10"), Ok(PollStep::Flags));
        assert_eq!(draft.answers.len(), MAX_ANSWERS);
    }

    #[test]
    fn the_poll_wizard_refuses_what_telegram_would_and_keeps_the_rest() {
        let mut draft = PollDraft::default();
        let long = "?".repeat(MAX_QUESTION + 1);
        assert!(draft.set_question(&long).is_err());
        assert!(draft.question.is_empty(), "not kept");
        let longest = "?".repeat(MAX_QUESTION);
        assert_eq!(draft.set_question(&longest), Ok(PollStep::Answer));

        assert!(draft.add_answer(&"!".repeat(MAX_ANSWER + 1)).is_err());
        // Telegram counts UTF-16 units, which an emoji past U+FFFF takes two of.
        let emoji = "🗳".repeat(MAX_ANSWER / 2 + 1);
        assert!(
            draft.add_answer(&emoji).is_err(),
            "{} units",
            MAX_ANSWER + 2
        );
        assert_eq!(
            draft.add_answer(&"!".repeat(MAX_ANSWER)),
            Ok(PollStep::Answer)
        );
        assert_eq!(draft.add_answer("Yes"), Ok(PollStep::Answer));
        assert_eq!(
            draft.add_answer(" Yes "),
            Err("That answer is there already".into())
        );
        assert_eq!(draft.answers.len(), 2, "the one refused isn't kept");

        // A channel's polls are anonymous.
        assert!(PollFlags::parse("m", true).is_err());
        assert!(PollFlags::parse("am", true).is_ok());
        assert!(PollFlags::parse("m", false).is_ok());
    }

    #[test]
    fn the_flags_line_toggles_anonymous_and_several_answers() {
        let flags = |text| PollFlags::parse(text, false);
        assert_eq!(
            flags("a"),
            Ok(PollFlags {
                anonymous: true,
                several: false
            })
        );
        assert_eq!(
            flags("m"),
            Ok(PollFlags {
                anonymous: false,
                several: true
            })
        );
        assert_eq!(flags("am"), flags("ma"), "the order doesn't matter");
        assert_eq!(
            flags(""),
            Ok(PollFlags::default()),
            "neither: public, one answer"
        );
        assert!(flags("am ").is_ok(), "spaces around are fine");
        assert!(flags("x").is_err());
        assert!(flags("a x").is_err());
    }

    #[test]
    fn results_show_once_you_voted_or_the_poll_closed() {
        assert_eq!(
            poll(None, false).text(),
            "📊 Lunch?\nAnonymous poll · 8 votes\n○ Pizza\n○ Sushi"
        );
        assert_eq!(
            poll(Some(1), false).text(),
            "📊 Lunch?\nAnonymous poll · 8 votes\n○ Pizza\n  ██████░░░░ 62%\n● Sushi\n  ████░░░░░░ 38%"
        );
        assert!(
            poll(None, true)
                .text()
                .contains("closed\n○ Pizza\n  ██████")
        );
    }

    #[test]
    fn a_quiz_marks_the_right_answer_and_yours_if_wrong() {
        let mut quiz = poll(Some(1), false);
        quiz.quiz = true;
        quiz.correct = Some(0);
        let text = quiz.text();
        assert!(
            text.contains("✓ Pizza") && text.contains("✗ Sushi"),
            "{text}"
        );
        assert_eq!(quiz.cant_vote(), Some("You answered this quiz"));
        assert_eq!(poll(None, true).cant_vote(), Some("This poll is closed"));
        assert_eq!(poll(Some(0), false).cant_vote(), None, "a vote can change");
    }

    #[test]
    fn in_russian_a_poll_counts_its_votes_in_russian() {
        crate::lang::set(crate::lang::Lang::Ru);
        assert_eq!(
            poll(None, false).text(),
            "📊 Lunch?\nАнонимный опрос · 8 голосов\n○ Pizza\n○ Sushi"
        );
        let mut one = poll(None, true);
        one.voters = 21;
        one.several = true;
        assert!(
            one.text()
                .contains("Анонимный опрос · несколько ответов · 21 голос · завершён"),
            "{}",
            one.text()
        );
        one.voters = 3;
        assert!(one.text().contains("3 голоса"));
        assert_eq!(one.cant_vote(), Some("Этот опрос завершён"));
    }

    #[test]
    fn in_vietnamese_a_count_of_votes_has_one_form() {
        crate::lang::set(crate::lang::Lang::Vi);
        let mut one = poll(None, true);
        one.voters = 21;
        one.several = true;
        assert!(
            one.text()
                .contains("Bình chọn ẩn danh · chọn nhiều · 21 phiếu · đã kết thúc"),
            "{}",
            one.text()
        );
        one.quiz = true;
        assert_eq!(one.cant_vote(), Some("Câu đố này đã kết thúc"));
    }

    #[test]
    fn the_vote_popup_picks_one_ticks_several_or_takes_yours_back() {
        let mut menu = VoteMenu::new(1, 1, &poll(None, false));
        assert_eq!(menu.rows(), 2);
        menu.move_by(1);
        assert_eq!(menu.vote(), Vote::For(vec![1]));
        menu.tick();
        assert_eq!(
            menu.vote(),
            Vote::For(vec![1]),
            "nothing to tick in a one-answer poll"
        );

        let mut several = poll(Some(0), false);
        several.several = true;
        let mut menu = VoteMenu::new(1, 1, &several);
        assert_eq!(menu.selected, 0, "on your answer");
        assert_eq!(menu.rows(), 3, "with take back");
        menu.move_by(1);
        menu.tick();
        assert_eq!(menu.vote(), Vote::For(vec![0, 1]));
        menu.move_by(5);
        assert_eq!(menu.vote(), Vote::Retract);
    }
}

//! Service messages: what Telegram says happened in a chat (someone joined,
//! was added or left, the group was renamed, a message pinned), drawn in
//! the middle of the chat like a date rather than in a bubble.

use chrono::NaiveDate;
use tdlib_rs::enums::{
    BotWriteAccessAllowReason, MessageContent, PassportElementType, SuggestedPostPrice,
    SuggestedPostRefundReason,
};

use crate::lang;
use crate::messages::{Sender, duration};
use crate::text;

/// What a service message says, with the people it names kept as ids, to
/// be named when it's drawn.
#[derive(Clone, Debug, PartialEq)]
pub enum Service {
    /// The sender did it; the words go after their name: "pinned a message".
    Did(Deed),
    /// The same, naming what someone called something: "created the topic",
    /// then the topic's name, in quotes.
    Quoting(Deed, String),
    /// The sender added these people. Themselves alone: they joined.
    Added(Vec<i64>),
    /// The sender removed this person. Themselves: they left.
    Removed(i64),
    /// Words of their own, after nobody's name.
    Note(String),
    /// Words with holes for the people and titles they name, "{from} made
    /// {user} the new main admin", `{from}` being the sender; `label` says
    /// it without names.
    Says {
        words: Deed,
        holes: Vec<(&'static str, Hole)>,
        label: String,
    },
    /// Someone came within a distance of someone else, said one way of two
    /// others, another when they came near you and another when you did,
    /// with holes for `{traveler}` and `{watcher}`.
    Near {
        traveler: Sender,
        watcher: Sender,
        theirs: String,
        to_you: String,
        yours: String,
        label: String,
    },
}

/// What fills a hole in the words of [`Service::Says`].
#[derive(Clone, Debug, PartialEq)]
pub enum Hole {
    /// Someone, or a chat, named when it's drawn.
    Person(Sender),
    /// People, listed as [`Service::Added`] lists them.
    People(Vec<i64>),
    /// A title someone picked, cleaned and in quotes.
    Quote(String),
}

/// What someone did, in the words that go after their name. Russian says
/// it one way after a name, «закрепил(а)», and another after «Вы»
/// (`lang::tc("you", …)`).
#[derive(Clone, Debug, PartialEq)]
pub struct Deed {
    them: String,
    you: String,
}

impl Deed {
    /// `them` after a name, `you` after "you".
    fn said(them: &str, you: &str) -> Self {
        Self {
            them: them.into(),
            you: you.into(),
        }
    }

    /// The same with `{hole}` filled in both by `value`, which isn't read
    /// for more, as `lang::f` fills it.
    fn filled(them: &str, you: &str, hole: &str, value: &str) -> Self {
        let fill = |text| lang::fill(text, &[(hole, &value)]);
        Self::said(&fill(them), &fill(you))
    }

    fn after(&self, you: bool) -> &str {
        if you { &self.you } else { &self.them }
    }
}

/// The same words after anyone's name.
impl From<&str> for Deed {
    fn from(words: &str) -> Self {
        Self {
            them: words.into(),
            you: words.into(),
        }
    }
}

/// Names a service message lists before saying how many more there are.
const MAX_NAMES: usize = 3;

/// A piece of a service message's sentence: tuigram's own words, or what
/// someone picked (their name, a title). They're drawn apart, so a name
/// like "Thu 8 Oct" or "Bob removed Alice." can't pass for tuigram's words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    Words(String),
    /// Someone's name.
    Name(String),
    /// You, who did it.
    You,
    /// A title someone picked, in quotes.
    Quote(String),
}

impl Part {
    pub fn text(&self) -> &str {
        match self {
            Part::Words(text) | Part::Name(text) | Part::Quote(text) => text,
            Part::You => lang::t("You"),
        }
    }
}

/// The sentence as one string, for a notification.
pub fn text(parts: &[Part]) -> String {
    parts.iter().map(Part::text).collect()
}

impl Service {
    /// The service message `content` is, if it's one tuigram knows.
    pub fn of(content: &MessageContent) -> Option<Self> {
        use MessageContent as C;
        let did = |them: &str, you: &str| Some(Service::Did(Deed::said(them, you)));
        let quoting = |deed: Deed, title: &str| Some(Service::Quoting(deed, quote(title)));
        let note = |words: &str| Some(Service::Note(words.into()));
        let says = |them: &str, you: &str, holes, label: &str| {
            Some(Service::Says {
                words: Deed::said(them, you),
                holes,
                label: label.into(),
            })
        };
        match content {
            C::MessageChatAddMembers(m) => Some(Service::Added(m.member_user_ids.clone())),
            C::MessageChatDeleteMember(m) => Some(Service::Removed(m.user_id)),
            C::MessageChatJoinByLink => did(
                lang::t("joined via an invite link"),
                lang::tc("you", "joined via an invite link"),
            ),
            C::MessageChatJoinByRequest => did(
                lang::t("joined, approved by an admin"),
                lang::tc("you", "joined, approved by an admin"),
            ),
            C::MessageBasicGroupChatCreate(m) => quoting(
                Deed::said(
                    lang::t("created the group"),
                    lang::tc("you", "created the group"),
                ),
                &m.title,
            ),
            C::MessageSupergroupChatCreate(m) => quoting(
                Deed::said(lang::t("created"), lang::tc("you", "created")),
                &m.title,
            ),
            C::MessageChatChangeTitle(m) => quoting(
                Deed::said(
                    lang::t("changed the name to"),
                    lang::tc("you", "changed the name to"),
                ),
                &m.title,
            ),
            C::MessageChatChangePhoto(_) => did(
                lang::t("changed the photo"),
                lang::tc("you", "changed the photo"),
            ),
            C::MessageChatDeletePhoto => did(
                lang::t("removed the photo"),
                lang::tc("you", "removed the photo"),
            ),
            C::MessageChatUpgradeTo(_) | C::MessageChatUpgradeFrom(_) => did(
                lang::t("upgraded the group to a supergroup"),
                lang::tc("you", "upgraded the group to a supergroup"),
            ),
            C::MessagePinMessage(_) => did(
                lang::t("pinned a message"),
                lang::tc("you", "pinned a message"),
            ),
            C::MessageScreenshotTaken => did(
                lang::t("took a screenshot"),
                lang::tc("you", "took a screenshot"),
            ),
            C::MessageChatSetMessageAutoDeleteTime(m) => match m.message_auto_delete_time {
                0 => did(
                    lang::t("turned the timer off"),
                    lang::tc("you", "turned the timer off"),
                ),
                secs => Some(Service::Did(Deed::filled(
                    lang::t("set messages to disappear after {time}"),
                    lang::tc("you", "set messages to disappear after {time}"),
                    "time",
                    &crate::secret::timer_words(secs),
                ))),
            },
            C::MessageVideoChatScheduled(_) => did(
                lang::t("scheduled a video chat"),
                lang::tc("you", "scheduled a video chat"),
            ),
            C::MessageVideoChatStarted(_) => did(
                lang::t("started a video chat"),
                lang::tc("you", "started a video chat"),
            ),
            C::MessageVideoChatEnded(m) => Some(Service::Did(Deed::filled(
                lang::t("ended the video chat ({length})"),
                lang::tc("you", "ended the video chat ({length})"),
                "length",
                &duration(m.duration),
            ))),
            C::MessageInviteVideoChatParticipants(_) => did(
                lang::t("invited people to the video chat"),
                lang::tc("you", "invited people to the video chat"),
            ),
            C::MessageChatSetTheme(_) => did(
                lang::t("changed the chat theme"),
                lang::tc("you", "changed the chat theme"),
            ),
            C::MessageChatSetBackground(_) => did(
                lang::t("changed the chat background"),
                lang::tc("you", "changed the chat background"),
            ),
            C::MessageChatBoost(m) if m.boost_count > 1 => {
                let times = lang::n(m.boost_count.into(), "{n} time", "{n} times", &[]);
                Some(Service::Did(Deed::filled(
                    lang::t("boosted the group {times}"),
                    lang::tc("you", "boosted the group {times}"),
                    "times",
                    &times,
                )))
            }
            C::MessageChatBoost(_) => did(
                lang::t("boosted the group"),
                lang::tc("you", "boosted the group"),
            ),
            C::MessageForumTopicCreated(m) => quoting(
                Deed::said(
                    lang::t("created the topic"),
                    lang::tc("you", "created the topic"),
                ),
                &m.name,
            ),
            C::MessageForumTopicEdited(_) => {
                did(lang::t("edited a topic"), lang::tc("you", "edited a topic"))
            }
            C::MessageForumTopicIsClosedToggled(m) if m.is_closed => {
                did(lang::t("closed a topic"), lang::tc("you", "closed a topic"))
            }
            C::MessageForumTopicIsClosedToggled(_) => did(
                lang::t("reopened a topic"),
                lang::tc("you", "reopened a topic"),
            ),
            C::MessageForumTopicIsHiddenToggled(m) if m.is_hidden => did(
                lang::t("hid the General topic"),
                lang::tc("you", "hid the General topic"),
            ),
            C::MessageForumTopicIsHiddenToggled(_) => did(
                lang::t("showed the General topic"),
                lang::tc("you", "showed the General topic"),
            ),
            C::MessageGameScore(m) => {
                // The count's words name what's counted where a language does.
                let points = lang::n(m.score.into(), "{n} in a game", "{n} in a game", &[]);
                Some(Service::Did(Deed::filled(
                    lang::t("scored {points}"),
                    lang::tc("you", "scored {points}"),
                    "points",
                    &points,
                )))
            }
            C::MessageContactRegistered => did(
                lang::t("joined Telegram"),
                lang::tc("you", "joined Telegram"),
            ),
            C::MessageCustomServiceAction(m) => {
                let words = text::clean(&m.text).replace(['\n', '\t'], " ");
                Some(Service::Note(text::first_chars(&words, 300).to_string()))
            }
            C::MessageChatOwnerChanged(m) => says(
                lang::t("{from} made {user} the new main admin"),
                lang::tc("you", "{from} made {user} the new main admin"),
                vec![("user", Hole::Person(Sender::User(m.new_owner_user_id)))],
                lang::t("changed the main admin"),
            ),
            C::MessageChatOwnerLeft(m) if m.new_owner_user_id != 0 => says(
                lang::t("{from} left, and {user} is next in line to be main admin"),
                lang::tc(
                    "you",
                    "{from} left, and {user} is next in line to be main admin",
                ),
                vec![("user", Hole::Person(Sender::User(m.new_owner_user_id)))],
                lang::t("the main admin left"),
            ),
            C::MessageChatOwnerLeft(_) => says(
                lang::t("{from}, the main admin, left"),
                lang::tc("you", "{from}, the main admin, left"),
                Vec::new(),
                lang::t("the main admin left"),
            ),
            C::MessageChatShared(m) => says(
                lang::t("{from} shared {chat} with the bot"),
                lang::tc("you", "{from} shared {chat} with the bot"),
                vec![("chat", Hole::Person(Sender::Chat(m.chat.chat_id)))],
                lang::t("shared a chat with the bot"),
            ),
            C::MessageUsersShared(m) => {
                let ids: Vec<i64> = m.users.iter().map(|user| user.user_id).collect();
                let label = lang::n(
                    ids.len() as i64,
                    "shared {n} user with the bot",
                    "shared {n} users with the bot",
                    &[],
                );
                says(
                    lang::t("{from} shared {users} with the bot"),
                    lang::tc("you", "{from} shared {users} with the bot"),
                    vec![("users", Hole::People(ids))],
                    &label,
                )
            }
            C::MessageProximityAlertTriggered(m) => {
                let distance = distance(m.distance);
                let fill = |words: &str| lang::fill(words, &[("distance", &distance)]);
                Some(Service::Near {
                    traveler: Sender::from(&m.traveler_id),
                    watcher: Sender::from(&m.watcher_id),
                    theirs: fill(lang::t("{traveler} is now within {distance} of {watcher}")),
                    to_you: fill(lang::t("{traveler} is now within {distance} of you")),
                    yours: fill(lang::t("You are now within {distance} of {watcher}")),
                    label: fill(lang::t("now within {distance}")),
                })
            }
            C::MessageBotWriteAccessAllowed(m) => match &m.reason {
                BotWriteAccessAllowReason::ConnectedWebsite(site) => quoted(
                    lang::t("You allowed this bot to message you when you logged in on {site}"),
                    "site",
                    &site.domain_name,
                ),
                BotWriteAccessAllowReason::LaunchedWebApp(app) => quoted(
                    lang::t("You allowed this bot to message you when you opened {app}"),
                    "app",
                    &app.web_app.title,
                ),
                BotWriteAccessAllowReason::AddedToAttachmentMenu => note(lang::t(
                    "You allowed this bot to message you when you added it to your attachment menu",
                )),
                BotWriteAccessAllowReason::AcceptedRequest => note(lang::t(
                    "You allowed this bot to message you in its web app",
                )),
            },
            C::MessageWebAppDataSent(m) => quoted(
                lang::t("Data from the {button} button was transferred to the bot"),
                "button",
                &m.button_text,
            ),
            C::MessagePassportDataSent(m) => {
                let mut kinds: Vec<&str> = Vec::new();
                for kind in m.types.iter().map(document) {
                    if !kinds.contains(&kind) {
                        kinds.push(kind);
                    }
                }
                let documents = kinds.join(", ");
                note(&lang::f(
                    "The bot received the following documents: {documents}",
                    &[("documents", &documents)],
                ))
            }
            C::MessagePaidMessagePriceChanged(m) => match m.paid_message_star_count {
                0 => note(lang::t("Messages are now free in this group")),
                count => note(&lang::f(
                    "Messages now cost {price} each in this group",
                    &[("price", &stars(count))],
                )),
            },
            C::MessageDirectMessagePriceChanged(m) => {
                match (m.is_enabled, m.paid_message_star_count) {
                    (false, _) => note(lang::t("The channel disabled direct messages")),
                    (true, 0) => note(lang::t("The channel enabled direct messages")),
                    (true, count) => note(&lang::f(
                        "The channel enabled direct messages for {price} each",
                        &[("price", &stars(count))],
                    )),
                }
            }
            C::MessageSuggestBirthdate(m) => {
                let b = &m.birthdate;
                let date = (u32::try_from(b.month).ok()).zip(u32::try_from(b.day).ok());
                // Without a year, any leap year holds every day there is.
                let date = date.and_then(|(month, day)| match b.year {
                    0 => NaiveDate::from_ymd_opt(2000, month, day).map(|d| lang::day_month(&d)),
                    year => {
                        NaiveDate::from_ymd_opt(year, month, day).map(|d| lang::day_month_year(&d))
                    }
                });
                match date {
                    Some(date) => Some(Service::Did(Deed::filled(
                        lang::t("suggested a date of birth: {date}"),
                        lang::tc("you", "suggested a date of birth: {date}"),
                        "date",
                        &date,
                    ))),
                    None => did(
                        lang::t("suggested a date of birth"),
                        lang::tc("you", "suggested a date of birth"),
                    ),
                }
            }
            C::MessageSuggestProfilePhoto(_) => did(
                lang::t("suggested a profile photo"),
                lang::tc("you", "suggested a profile photo"),
            ),
            C::MessageSuggestedPostApproved(m) => match &m.price {
                None => note(lang::t("The suggested post was approved")),
                Some(paid) => note(&lang::f(
                    "The suggested post was approved for {price}",
                    &[("price", &price(paid))],
                )),
            },
            C::MessageSuggestedPostApprovalFailed(_) => note(lang::t(
                "The suggested post was approved, but the payment failed",
            )),
            C::MessageSuggestedPostDeclined(m) if m.comment.trim().is_empty() => {
                note(lang::t("The suggested post was declined"))
            }
            C::MessageSuggestedPostDeclined(m) => quoted(
                lang::t("The suggested post was declined: {comment}"),
                "comment",
                &m.comment,
            ),
            C::MessageSuggestedPostPaid(m) => {
                let amount = match m.star_amount.star_count {
                    0 => ton(m.ton_amount, NANOTONS),
                    count => stars(count),
                };
                Some(Service::Did(Deed::filled(
                    lang::t("received {amount} for publishing the post"),
                    lang::tc("you", "received {amount} for publishing the post"),
                    "amount",
                    &amount,
                )))
            }
            C::MessageSuggestedPostRefunded(m) => note(match m.reason {
                SuggestedPostRefundReason::PostDeleted => {
                    lang::t("The post was deleted early, so the payment was refunded")
                }
                SuggestedPostRefundReason::PaymentRefunded => {
                    lang::t("The payment was refunded, so the post was deleted")
                }
            }),
            _ => None,
        }
    }

    /// What happened, without names, for the chat list: "Joined the group".
    pub fn label(&self, sender: Sender) -> String {
        let words = match self {
            Service::Added(ids) if is_only(ids, sender) => lang::t("joined the group").to_string(),
            Service::Added(ids) if ids.len() == 1 => lang::t("added a member").to_string(),
            Service::Added(ids) => lang::n(
                ids.len() as i64,
                "added {n} member",
                "added {n} members",
                &[],
            ),
            Service::Removed(id) if is_only(&[*id], sender) => {
                lang::t("left the group").to_string()
            }
            Service::Removed(_) => lang::t("removed a member").into(),
            Service::Did(deed) => deed.them.clone(),
            Service::Note(words) => words.clone(),
            Service::Quoting(deed, title) => format!("{} {title}", deed.them),
            Service::Says { label, .. } | Service::Near { label, .. } => label.clone(),
        };
        let mut chars = words.chars();
        chars.next().map_or(String::new(), |first| {
            first.to_uppercase().chain(chars).collect()
        })
    }

    /// What happened, as a sentence: "Alice added Bob and Carol". `actor`
    /// is the sender (a name, or you), `me` is your user id, and `name`
    /// names the people and chats it mentions.
    pub fn sentence(
        &self,
        sender: Sender,
        actor: Part,
        me: Option<i64>,
        name: impl Fn(Sender) -> String,
    ) -> Vec<Part> {
        let you = actor == Part::You;
        let words = |text: &str| Part::Words(text.into());
        // Russian's verb is another after «Вы» than after a name.
        let verb = |them: &str, yours: &str| words(if you { yours } else { them });
        match self {
            Service::Added(ids) if is_only(ids, sender) => vec![
                actor,
                verb(
                    lang::t(" joined the group"),
                    lang::tc("you", " joined the group"),
                ),
            ],
            Service::Added(ids) => {
                let mut parts = vec![actor, verb(lang::t(" added "), lang::tc("you", " added "))];
                parts.extend(names(ids, name));
                parts
            }
            Service::Removed(id) if is_only(&[*id], sender) => vec![
                actor,
                verb(
                    lang::t(" left the group"),
                    lang::tc("you", " left the group"),
                ),
            ],
            Service::Removed(id) => vec![
                actor,
                verb(lang::t(" removed "), lang::tc("you", " removed ")),
                Part::Name(name(Sender::User(*id))),
            ],
            Service::Did(did) => vec![actor, words(&format!(" {}", did.after(you)))],
            Service::Quoting(did, title) => vec![
                actor,
                words(&format!(" {} ", did.after(you))),
                Part::Quote(title.clone()),
            ],
            Service::Note(note) => vec![words(note)],
            Service::Says { words, holes, .. } => fill(words.after(you), &actor, holes, &name),
            Service::Near {
                traveler,
                watcher,
                theirs,
                to_you,
                yours,
                ..
            } => {
                let is_me = |who: &Sender| me.is_some_and(|id| *who == Sender::User(id));
                let words = match (is_me(traveler), is_me(watcher)) {
                    (true, _) => yours,
                    (false, true) => to_you,
                    (false, false) => theirs,
                };
                let holes = [
                    ("traveler", Hole::Person(*traveler)),
                    ("watcher", Hole::Person(*watcher)),
                ];
                fill(words, &actor, &holes, &name)
            }
        }
    }
}

/// `words` as parts: tuigram's own, with each `{hole}` they name made the
/// parts of what fills it, and `{from}` the actor. What fills a hole is
/// never read for holes, so a title can't name one.
fn fill(
    words: &str,
    actor: &Part,
    holes: &[(&str, Hole)],
    name: &impl Fn(Sender) -> String,
) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut said = String::new();
    let mut rest = words;
    while let Some(open) = rest.find('{') {
        said.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let filled = after.find('}').and_then(|close| {
            let filled = match &after[..close] {
                "from" => vec![actor.clone()],
                hole => holes.iter().find(|(h, _)| *h == hole)?.1.parts(name),
            };
            Some((filled, &after[close + 1..]))
        });
        match filled {
            Some((filled, after_hole)) => {
                if !said.is_empty() {
                    parts.push(Part::Words(std::mem::take(&mut said)));
                }
                parts.extend(filled);
                rest = after_hole;
            }
            None => {
                said.push('{');
                rest = after;
            }
        }
    }
    said.push_str(rest);
    if !said.is_empty() {
        parts.push(Part::Words(said));
    }
    parts
}

impl Hole {
    fn parts(&self, name: &impl Fn(Sender) -> String) -> Vec<Part> {
        match self {
            Hole::Person(who) => vec![Part::Name(name(*who))],
            Hole::People(ids) => names(ids, name),
            Hole::Quote(title) => vec![Part::Quote(title.clone())],
        }
    }
}

/// A title someone picked, on one line and in quotes: other people's words.
fn quote(title: &str) -> String {
    let title = text::clean(title).replace(['\n', '\t'], " ");
    let title = text::first_chars(&title, 128);
    lang::f("\"{title}\"", &[("title", &title)])
}

/// `words` of nobody's, with a title someone picked in its `{hole}`.
fn quoted(words: &str, hole: &'static str, title: &str) -> Option<Service> {
    let title = quote(title);
    Some(Service::Says {
        label: lang::fill(words, &[(hole, &title)]),
        words: Deed::from(words),
        holes: vec![(hole, Hole::Quote(title))],
    })
}

/// What Telegram Passport calls a kind of document, in a list of those sent.
fn document(kind: &PassportElementType) -> &'static str {
    use PassportElementType as P;
    match kind {
        P::PersonalDetails => lang::t("personal details"),
        P::Passport | P::DriverLicense | P::IdentityCard | P::InternalPassport => {
            lang::t("proof of identity")
        }
        P::Address => lang::t("address"),
        P::UtilityBill
        | P::BankStatement
        | P::RentalAgreement
        | P::PassportRegistration
        | P::TemporaryRegistration => lang::t("proof of address"),
        P::PhoneNumber => lang::t("phone number"),
        P::EmailAddress => lang::t("email address"),
    }
}

/// Smallest units of TON in one, as TDLib counts a payment.
const NANOTONS: i64 = 1_000_000_000;

/// "100 Stars".
fn stars(count: i64) -> String {
    lang::n(count, "{n} Star", "{n} Stars", &[])
}

/// "2.5 TON", from `amount` in `per_ton`ths of one.
fn ton(amount: i64, per_ton: i64) -> String {
    let amount = amount.max(0);
    let (whole, part) = (amount / per_ton, amount % per_ton);
    let digits = per_ton.ilog10() as usize;
    let number = match part {
        0 => whole.to_string(),
        part => {
            let part = format!("{part:0digits$}");
            format!("{whole}.{}", part.trim_end_matches('0'))
        }
    };
    lang::f("{amount} TON", &[("amount", &number)])
}

/// What a suggested post costs.
fn price(price: &SuggestedPostPrice) -> String {
    match price {
        SuggestedPostPrice::Star(p) => stars(p.star_count),
        SuggestedPostPrice::Ton(p) => ton(p.toncoin_cent_count, 100),
    }
}

/// "50 meters", or past a kilometer "1.5 km".
fn distance(meters: i32) -> String {
    let meters = i64::from(meters.max(0));
    if meters < 1000 {
        return lang::n(meters, "{n} meter", "{n} meters", &[]);
    }
    let tenths = (meters + 50) / 100;
    let km = match tenths % 10 {
        0 => (tenths / 10).to_string(),
        tenth => format!("{}.{tenth}", tenths / 10),
    };
    lang::f("{km} km", &[("km", &km)])
}

/// `ids` is just the sender.
fn is_only(ids: &[i64], sender: Sender) -> bool {
    matches!((ids, sender), ([id], Sender::User(user)) if *id == user)
}

/// "Bob", "Bob and Carol", "Bob, Carol, Dan and 2 others".
fn names(ids: &[i64], name: impl Fn(Sender) -> String) -> Vec<Part> {
    let shown: Vec<Part> = ids
        .iter()
        .take(MAX_NAMES)
        .map(|&id| Part::Name(name(Sender::User(id))))
        .collect();
    let more = ids.len().saturating_sub(MAX_NAMES);
    let others = (more > 0).then(|| lang::n(more as i64, "{n} other", "{n} others", &[]));
    let count = shown.len() + usize::from(others.is_some());
    if count == 0 {
        return vec![Part::Words(lang::t("nobody").into())];
    }
    let mut parts = Vec::new();
    let items = shown.into_iter().chain(others.map(Part::Words)).enumerate();
    for (i, item) in items {
        if i > 0 {
            let joint = if i + 1 == count {
                lang::t(" and ")
            } else {
                ", "
            };
            parts.push(Part::Words(joint.into()));
        }
        parts.push(item);
    }
    parts
}

#[cfg(test)]
mod tests {
    use tdlib_rs::enums::{
        BotWriteAccessAllowReason, MessageSender, PassportElementType, SuggestedPostPrice,
        SuggestedPostRefundReason,
    };
    use tdlib_rs::types;

    use super::*;

    fn name(who: Sender) -> String {
        match who {
            Sender::User(id) => ["", "Alice", "Bob", "Carol", "Dan", "Eve"][id as usize].into(),
            Sender::Chat(_) => "Hiking club".into(),
        }
    }

    fn sentence(content: MessageContent, sender: i64) -> String {
        let service = Service::of(&content).expect("a service message");
        let sender = Sender::User(sender);
        text(&service.sentence(sender, Part::Name(name(sender)), None, name))
    }

    fn added(ids: &[i64]) -> MessageContent {
        MessageContent::MessageChatAddMembers(types::MessageChatAddMembers {
            member_user_ids: ids.to_vec(),
        })
    }

    #[test]
    fn people_joining_being_added_and_leaving_read_as_sentences() {
        assert_eq!(sentence(added(&[1]), 1), "Alice joined the group");
        assert_eq!(sentence(added(&[2]), 1), "Alice added Bob");
        assert_eq!(sentence(added(&[2, 3]), 1), "Alice added Bob and Carol");
        assert_eq!(
            sentence(added(&[2, 3, 4, 5]), 1),
            "Alice added Bob, Carol, Dan and 1 other"
        );
        let removed = |user_id| {
            MessageContent::MessageChatDeleteMember(types::MessageChatDeleteMember { user_id })
        };
        assert_eq!(sentence(removed(1), 1), "Alice left the group");
        assert_eq!(sentence(removed(2), 1), "Alice removed Bob");
        assert_eq!(
            sentence(MessageContent::MessageChatJoinByLink, 1),
            "Alice joined via an invite link"
        );
    }

    #[test]
    fn the_chat_list_says_what_happened_without_names() {
        let label = |content, sender| Service::of(&content).unwrap().label(Sender::User(sender));
        assert_eq!(label(added(&[1]), 1), "Joined the group");
        assert_eq!(label(added(&[2, 3]), 1), "Added 2 members");
        assert_eq!(
            label(MessageContent::MessageScreenshotTaken, 1),
            "Took a screenshot"
        );
    }

    #[test]
    fn a_new_name_is_cleaned_and_kept_on_one_line() {
        let title = MessageContent::MessageChatChangeTitle(types::MessageChatChangeTitle {
            title: "Trip\u{202E}\nplans".into(),
        });
        assert_eq!(
            sentence(title, 1),
            "Alice changed the name to \"Trip plans\""
        );
    }

    #[test]
    fn names_and_titles_are_parts_of_their_own_apart_from_the_words() {
        let service = Service::of(&added(&[2, 3])).unwrap();
        let parts = service.sentence(Sender::User(1), Part::You, None, name);
        assert_eq!(
            parts,
            [
                Part::You,
                Part::Words(" added ".into()),
                Part::Name("Bob".into()),
                Part::Words(" and ".into()),
                Part::Name("Carol".into()),
            ]
        );
        let topic = MessageContent::MessageForumTopicCreated(types::MessageForumTopicCreated {
            name: "Thu 8 Oct".into(),
            ..Default::default()
        });
        let parts = Service::of(&topic).unwrap().sentence(
            Sender::User(2),
            Part::Name("Bob".into()),
            None,
            name,
        );
        assert_eq!(parts.last(), Some(&Part::Quote("\"Thu 8 Oct\"".into())));
        assert_eq!(text(&parts), "Bob created the topic \"Thu 8 Oct\"");
    }

    #[test]
    fn in_russian_the_verb_says_whether_you_did_it() {
        crate::lang::set(crate::lang::Lang::Ru);
        assert_eq!(sentence(added(&[2, 3]), 1), "Alice добавил(а) Bob и Carol");
        assert_eq!(
            sentence(added(&[2, 3, 4, 5]), 1),
            "Alice добавил(а) Bob, Carol, Dan и ещё 1"
        );
        let pinned = MessageContent::MessagePinMessage(types::MessagePinMessage { message_id: 1 });
        let service = Service::of(&pinned).unwrap();
        let parts = service.sentence(Sender::User(1), Part::You, None, name);
        assert_eq!(
            parts,
            [Part::You, Part::Words(" закрепили сообщение".into())]
        );
        assert_eq!(text(&parts), "Вы закрепили сообщение");
        assert_eq!(sentence(pinned, 1), "Alice закрепил(а) сообщение");
        assert_eq!(service.label(Sender::User(1)), "Закрепил(а) сообщение");
        let title = MessageContent::MessageChatChangeTitle(types::MessageChatChangeTitle {
            title: "Trip plans".into(),
        });
        let parts = Service::of(&title).unwrap().sentence(
            Sender::User(2),
            Part::Name("Bob".into()),
            None,
            name,
        );
        assert_eq!(parts.last(), Some(&Part::Quote("«Trip plans»".into())));
        assert_eq!(text(&parts), "Bob изменил(а) название на «Trip plans»");
        crate::lang::set(crate::lang::Lang::En);
    }

    #[test]
    fn in_russian_counts_keep_the_verb_for_who_did_it() {
        crate::lang::set(crate::lang::Lang::Ru);
        let boost =
            |boost_count| MessageContent::MessageChatBoost(types::MessageChatBoost { boost_count });
        assert_eq!(sentence(boost(2), 1), "Alice забустил(а) группу 2 раза");
        let you = |content| {
            let service = Service::of(&content).unwrap();
            text(&service.sentence(Sender::User(1), Part::You, None, name))
        };
        assert_eq!(you(boost(5)), "Вы забустили группу 5 раз");
        let score = MessageContent::MessageGameScore(types::MessageGameScore {
            score: 21,
            ..Default::default()
        });
        assert_eq!(sentence(score.clone(), 1), "Alice набрал(а) 21 очко в игре");
        assert_eq!(you(score), "Вы набрали 21 очко в игре");
        let label = Service::of(&added(&[2, 3])).unwrap().label(Sender::User(1));
        assert_eq!(label, "Добавил(а) участников: 2");
        crate::lang::set(crate::lang::Lang::En);
        assert_eq!(sentence(boost(2), 1), "Alice boosted the group 2 times");
    }

    #[test]
    fn in_vietnamese_the_verb_is_the_same_whoever_did_it() {
        crate::lang::set(crate::lang::Lang::Vi);
        assert_eq!(sentence(added(&[2, 3]), 1), "Alice đã thêm Bob và Carol");
        assert_eq!(
            sentence(added(&[2, 3, 4, 5, 1]), 1),
            "Alice đã thêm Bob, Carol, Dan và 2 người khác"
        );
        let pinned = MessageContent::MessagePinMessage(types::MessagePinMessage { message_id: 1 });
        let service = Service::of(&pinned).unwrap();
        let parts = service.sentence(Sender::User(1), Part::You, None, name);
        assert_eq!(text(&parts), "Bạn đã ghim một tin nhắn");
        assert_eq!(sentence(pinned, 1), "Alice đã ghim một tin nhắn");
        assert_eq!(service.label(Sender::User(1)), "Đã ghim một tin nhắn");
        let title = MessageContent::MessageChatChangeTitle(types::MessageChatChangeTitle {
            title: "Trip plans".into(),
        });
        let parts = Service::of(&title).unwrap().sentence(
            Sender::User(2),
            Part::Name("Bob".into()),
            None,
            name,
        );
        assert_eq!(parts.last(), Some(&Part::Quote("\"Trip plans\"".into())));
        assert_eq!(text(&parts), "Bob đã đổi tên thành \"Trip plans\"");
        crate::lang::set(crate::lang::Lang::En);
    }

    fn price(star_count: i64) -> Option<SuggestedPostPrice> {
        Some(SuggestedPostPrice::Star(types::SuggestedPostPriceStar {
            star_count,
        }))
    }

    fn user(user_id: i64) -> MessageSender {
        MessageSender::User(types::MessageSenderUser { user_id })
    }

    fn birthdate(day: i32, month: i32, year: i32) -> MessageContent {
        MessageContent::MessageSuggestBirthdate(types::MessageSuggestBirthdate {
            birthdate: types::Birthdate { day, month, year },
        })
    }

    fn near(traveler: i64, watcher: i64, distance: i32) -> MessageContent {
        MessageContent::MessageProximityAlertTriggered(types::MessageProximityAlertTriggered {
            traveler_id: user(traveler),
            watcher_id: user(watcher),
            distance,
        })
    }

    fn web_app_data(button_text: &str) -> MessageContent {
        MessageContent::MessageWebAppDataSent(types::MessageWebAppDataSent {
            button_text: button_text.into(),
        })
    }

    #[test]
    fn rarer_events_read_as_telegram_words_them() {
        use BotWriteAccessAllowReason as Reason;
        use C::*;
        use MessageContent as C;
        let allowed =
            |reason| MessageBotWriteAccessAllowed(types::MessageBotWriteAccessAllowed { reason });
        let web_app = types::WebApp {
            short_name: "shop".into(),
            title: "Shop".into(),
            description: String::new(),
            photo: Default::default(),
            animation: None,
        };
        let paid = |star_count, ton_amount| {
            MessageSuggestedPostPaid(types::MessageSuggestedPostPaid {
                suggested_post_message_id: 0,
                star_amount: types::StarAmount {
                    star_count,
                    nanostar_count: 0,
                },
                ton_amount,
            })
        };
        let approved = |price| {
            MessageSuggestedPostApproved(types::MessageSuggestedPostApproved {
                suggested_post_message_id: 0,
                price,
                send_date: 0,
            })
        };
        let declined = |comment: &str| {
            MessageSuggestedPostDeclined(types::MessageSuggestedPostDeclined {
                suggested_post_message_id: 0,
                comment: comment.into(),
            })
        };
        let refunded = |reason| {
            MessageSuggestedPostRefunded(types::MessageSuggestedPostRefunded {
                suggested_post_message_id: 0,
                reason,
            })
        };
        let dms = |is_enabled, paid_message_star_count| {
            MessageDirectMessagePriceChanged(types::MessageDirectMessagePriceChanged {
                is_enabled,
                paid_message_star_count,
            })
        };
        let price_set = |paid_message_star_count| {
            MessagePaidMessagePriceChanged(types::MessagePaidMessagePriceChanged {
                paid_message_star_count,
            })
        };
        let cases = [
            (
                allowed(Reason::ConnectedWebsite(
                    types::BotWriteAccessAllowReasonConnectedWebsite {
                        domain_name: "example.com".into(),
                    },
                )),
                "You allowed this bot to message you when you logged in on \"example.com\"",
            ),
            (
                allowed(Reason::LaunchedWebApp(
                    types::BotWriteAccessAllowReasonLaunchedWebApp { web_app },
                )),
                "You allowed this bot to message you when you opened \"Shop\"",
            ),
            (
                allowed(Reason::AddedToAttachmentMenu),
                "You allowed this bot to message you when you added it to your attachment menu",
            ),
            (
                allowed(Reason::AcceptedRequest),
                "You allowed this bot to message you in its web app",
            ),
            (
                web_app_data("Send"),
                "Data from the \"Send\" button was transferred to the bot",
            ),
            (
                MessagePassportDataSent(types::MessagePassportDataSent {
                    types: vec![
                        PassportElementType::PersonalDetails,
                        PassportElementType::Passport,
                        PassportElementType::DriverLicense,
                        PassportElementType::UtilityBill,
                        PassportElementType::EmailAddress,
                    ],
                }),
                "The bot received the following documents: personal details, \
                 proof of identity, proof of address, email address",
            ),
            (price_set(0), "Messages are now free in this group"),
            (price_set(1), "Messages now cost 1 Star each in this group"),
            (
                price_set(25),
                "Messages now cost 25 Stars each in this group",
            ),
            (dms(false, 0), "The channel disabled direct messages"),
            (dms(true, 0), "The channel enabled direct messages"),
            (
                dms(true, 10),
                "The channel enabled direct messages for 10 Stars each",
            ),
            (
                birthdate(15, 5, 0),
                "Alice suggested a date of birth: 15 May",
            ),
            (
                birthdate(15, 5, 1990),
                "Alice suggested a date of birth: 15 May 1990",
            ),
            // Not a date: the sender's client made it up.
            (birthdate(31, 2, 0), "Alice suggested a date of birth"),
            (
                MessageSuggestProfilePhoto(types::MessageSuggestProfilePhoto {
                    photo: types::ChatPhoto {
                        id: 1,
                        added_date: 0,
                        minithumbnail: None,
                        sizes: Vec::new(),
                        animation: None,
                        small_animation: None,
                        sticker: None,
                    },
                }),
                "Alice suggested a profile photo",
            ),
            (
                MessageChatOwnerChanged(types::MessageChatOwnerChanged {
                    new_owner_user_id: 2,
                }),
                "Alice made Bob the new main admin",
            ),
            (
                MessageChatOwnerLeft(types::MessageChatOwnerLeft {
                    new_owner_user_id: 2,
                }),
                "Alice left, and Bob is next in line to be main admin",
            ),
            (
                MessageChatOwnerLeft(types::MessageChatOwnerLeft {
                    new_owner_user_id: 0,
                }),
                "Alice, the main admin, left",
            ),
            (
                MessageChatShared(types::MessageChatShared {
                    chat: types::SharedChat { chat_id: -100 },
                    button_id: 1,
                }),
                "Alice shared Hiking club with the bot",
            ),
            (
                MessageUsersShared(types::MessageUsersShared {
                    users: vec![
                        types::SharedUser { user_id: 2 },
                        types::SharedUser { user_id: 3 },
                    ],
                    button_id: 1,
                }),
                "Alice shared Bob and Carol with the bot",
            ),
            (near(2, 3, 50), "Bob is now within 50 meters of Carol"),
            (near(2, 3, 1), "Bob is now within 1 meter of Carol"),
            (near(2, 3, 1500), "Bob is now within 1.5 km of Carol"),
            (near(2, 3, 2010), "Bob is now within 2 km of Carol"),
            (approved(None), "The suggested post was approved"),
            (
                approved(price(100)),
                "The suggested post was approved for 100 Stars",
            ),
            (
                approved(Some(SuggestedPostPrice::Ton(
                    types::SuggestedPostPriceTon {
                        toncoin_cent_count: 150,
                    },
                ))),
                "The suggested post was approved for 1.5 TON",
            ),
            (
                MessageSuggestedPostApprovalFailed(types::MessageSuggestedPostApprovalFailed {
                    suggested_post_message_id: 0,
                    price: SuggestedPostPrice::Star(types::SuggestedPostPriceStar {
                        star_count: 100,
                    }),
                }),
                "The suggested post was approved, but the payment failed",
            ),
            (declined(""), "The suggested post was declined"),
            (
                declined("Too long"),
                "The suggested post was declined: \"Too long\"",
            ),
            (
                paid(100, 0),
                "Alice received 100 Stars for publishing the post",
            ),
            (
                paid(0, 2_500_000_000),
                "Alice received 2.5 TON for publishing the post",
            ),
            (
                refunded(SuggestedPostRefundReason::PostDeleted),
                "The post was deleted early, so the payment was refunded",
            ),
            (
                refunded(SuggestedPostRefundReason::PaymentRefunded),
                "The payment was refunded, so the post was deleted",
            ),
        ];
        for (content, said) in cases {
            assert_eq!(sentence(content, 1), said);
        }
    }

    #[test]
    fn a_proximity_alert_says_you_for_whichever_of_the_two_is_you() {
        let said = |me| {
            let service = Service::of(&near(2, 3, 50)).unwrap();
            text(&service.sentence(Sender::User(4), Part::Name("Dan".into()), me, name))
        };
        assert_eq!(said(None), "Bob is now within 50 meters of Carol");
        assert_eq!(said(Some(3)), "Bob is now within 50 meters of you");
        assert_eq!(said(Some(2)), "You are now within 50 meters of Carol");
    }

    #[test]
    fn people_and_titles_inside_a_sentence_stay_parts_of_their_own() {
        let owner = MessageContent::MessageChatOwnerChanged(types::MessageChatOwnerChanged {
            new_owner_user_id: 2,
        });
        let service = Service::of(&owner).unwrap();
        assert_eq!(
            service.sentence(Sender::User(1), Part::You, None, name),
            [
                Part::You,
                Part::Words(" made ".into()),
                Part::Name("Bob".into()),
                Part::Words(" the new main admin".into()),
            ]
        );
        // A button's words are the bot's, even ones that look like a hole.
        let service = Service::of(&web_app_data("{from}\u{202E}\nnow")).unwrap();
        let parts = service.sentence(Sender::User(1), Part::You, None, name);
        assert_eq!(parts[1], Part::Quote("\"{from} now\"".into()));
        assert_eq!(
            text(&parts),
            "Data from the \"{from} now\" button was transferred to the bot"
        );
    }

    #[test]
    fn the_chat_list_says_what_rarer_events_did_without_names() {
        let label = |content| Service::of(&content).unwrap().label(Sender::User(1));
        let owner = MessageContent::MessageChatOwnerChanged(types::MessageChatOwnerChanged {
            new_owner_user_id: 2,
        });
        assert_eq!(label(owner), "Changed the main admin");
        let left = |new_owner_user_id| {
            MessageContent::MessageChatOwnerLeft(types::MessageChatOwnerLeft { new_owner_user_id })
        };
        assert_eq!(label(left(2)), "The main admin left");
        assert_eq!(label(left(0)), "The main admin left");
        let shared = MessageContent::MessageUsersShared(types::MessageUsersShared {
            users: vec![
                types::SharedUser { user_id: 2 },
                types::SharedUser { user_id: 3 },
            ],
            button_id: 1,
        });
        assert_eq!(label(shared), "Shared 2 users with the bot");
        assert_eq!(label(near(2, 3, 50)), "Now within 50 meters");
        assert_eq!(
            label(birthdate(15, 5, 0)),
            "Suggested a date of birth: 15 May"
        );
        assert_eq!(
            label(web_app_data("Send")),
            "Data from the \"Send\" button was transferred to the bot"
        );
    }

    #[test]
    fn in_russian_rarer_events_keep_their_cases_and_your_verb() {
        crate::lang::set(crate::lang::Lang::Ru);
        let owner = MessageContent::MessageChatOwnerChanged(types::MessageChatOwnerChanged {
            new_owner_user_id: 2,
        });
        assert_eq!(
            sentence(owner.clone(), 1),
            "Alice назначил(а) Bob новым главным администратором"
        );
        let service = Service::of(&owner).unwrap();
        let yours = service.sentence(Sender::User(1), Part::You, None, name);
        assert_eq!(
            text(&yours),
            "Вы назначили Bob новым главным администратором"
        );
        assert_eq!(
            sentence(near(2, 3, 50), 1),
            "Bob теперь в 50 метрах от Carol"
        );
        assert_eq!(
            sentence(near(2, 3, 21), 1),
            "Bob теперь в 21 метре от Carol"
        );
        let paid = |star_count| {
            MessageContent::MessageSuggestedPostPaid(types::MessageSuggestedPostPaid {
                suggested_post_message_id: 0,
                star_amount: types::StarAmount {
                    star_count,
                    nanostar_count: 0,
                },
                ton_amount: 0,
            })
        };
        assert_eq!(
            sentence(paid(1), 1),
            "Alice получил(а) 1 звезду за публикацию поста"
        );
        assert_eq!(
            sentence(paid(100), 1),
            "Alice получил(а) 100 звёзд за публикацию поста"
        );
        assert_eq!(
            sentence(web_app_data("Send"), 1),
            "Данные с кнопки «Send» переданы боту"
        );
        crate::lang::set(crate::lang::Lang::Vi);
        assert_eq!(
            sentence(owner, 1),
            "Alice đã chỉ định Bob làm quản trị viên chính mới"
        );
        assert_eq!(
            sentence(near(2, 3, 50), 1),
            "Bob đang ở cách Carol trong vòng 50 mét"
        );
        crate::lang::set(crate::lang::Lang::En);
    }

    #[test]
    fn messages_that_arent_about_the_chat_are_not_service_messages() {
        assert_eq!(
            Service::of(&MessageContent::MessageContact(Default::default())),
            None
        );
        assert_eq!(Service::of(&MessageContent::MessageExpiredPhoto), None);
    }
}

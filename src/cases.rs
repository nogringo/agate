use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;
use serde::Serialize;

use crate::lists::Lists;
use crate::store::scan;

/// The NIP-32 namespace of the opinions. `site/opinions.js` signs them.
pub const NAMESPACE: &str = "ovh.uid.agate.report";
/// Per report, the first ones: a key costs nothing, so a flood of opinions must not fill the
/// store. `site/app.js` says so once there are this many.
const OUTSIDERS_KEPT: usize = 100;
/// `site/app.js` does not let anyone write more.
const EXCERPT_CHARS: usize = 280;
/// The report types of NIP-56 are one word long.
const REASON_CHARS: usize = 32;

/// The reports of the people on the list about those that Agate knows, and what everyone
/// thinks of them. There is nothing to decide about the other keys.
#[derive(Default)]
pub struct Cases {
    /// The reports on each person, the oldest first.
    pub people: BTreeMap<PublicKey, Vec<Report>>,
    pub moderators: BTreeSet<PublicKey>,
}

/// What a key signed against another one for the same reason. Many apps sign two reports at
/// once, one on the note and one on its author, and that makes a single question.
pub struct Report {
    pub by: PublicKey,
    pub reason: Option<String>,
    /// The oldest first.
    pub events: Vec<Filed>,
    /// The last opinion of each key.
    pub opinions: BTreeMap<PublicKey, Opinion>,
}

pub struct Filed {
    pub id: EventId,
    pub text: String,
    /// The note it is about, when it is not about the person as a whole.
    pub note: Option<EventId>,
    pub at: Timestamp,
}

/// Whether a report is justified.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Stance {
    Justified,
    Unjustified,
    Unsure,
}

#[derive(Clone, Debug)]
pub struct Opinion {
    pub id: EventId,
    pub stance: Stance,
    pub text: String,
    pub at: Timestamp,
}

impl Opinion {
    /// Reads a label that says one thing only, and the reports that it is about.
    pub fn of(event: &Event) -> Option<(Self, Vec<EventId>)> {
        if event.kind != Kind::Label {
            return None;
        }
        let labels = event.tags.iter().filter_map(|tag| match tag.as_slice() {
            [name, label, namespace, ..] if name == "l" && namespace == NAMESPACE => Some(label),
            _ => None,
        });
        let labels: BTreeSet<&str> = labels.map(String::as_str).collect();
        let stance = match Vec::from_iter(labels).as_slice() {
            ["justified"] => Stance::Justified,
            ["unjustified"] => Stance::Unjustified,
            ["unsure"] => Stance::Unsure,
            _ => return None,
        };
        let opinion = Self {
            id: event.id,
            stance,
            text: excerpt(&event.content),
            at: event.created_at,
        };
        Some((opinion, named(event, "e", EventId::from_hex)))
    }
}

fn named<T, E>(event: &Event, name: &str, parse: fn(&str) -> Result<T, E>) -> Vec<T> {
    let tags = event.tags.iter().filter(|tag| tag.kind() == name);
    tags.filter_map(|tag| parse(tag.content()?).ok()).collect()
}

impl Cases {
    pub async fn new(db: &NostrLmdb, lists: &Lists<'_>) -> Result<Self> {
        type Reason = (PublicKey, Option<String>);
        let mut filed: BTreeMap<PublicKey, BTreeMap<Reason, Vec<Filed>>> = BTreeMap::new();
        let open = |event: Event| {
            if !lists.reports(&event.pubkey) {
                return;
            }
            let reported: BTreeSet<PublicKey> = named(&event, "p", PublicKey::from_hex)
                .into_iter()
                .filter(|key| *key != event.pubkey && lists.knows(key))
                .collect();
            for key in reported {
                let reason = (event.pubkey, reason(&event).map(str::to_lowercase));
                let reports = filed.entry(key).or_default();
                reports.entry(reason).or_default().push(Filed {
                    id: event.id,
                    text: excerpt(&event.content),
                    note: named(&event, "e", EventId::from_hex).first().copied(),
                    at: event.created_at,
                });
            }
        };
        scan(db, Filter::new().kind(Kind::Reporting), open).await?;

        let mut cases = Self {
            moderators: lists.rules.moderators.clone(),
            ..Self::default()
        };
        let mut places: HashMap<EventId, Vec<(PublicKey, usize)>> = HashMap::new();
        for (key, reports) in filed {
            let report = |((by, reason), mut events): (Reason, Vec<Filed>)| {
                events.sort_by_key(|event| (event.at, event.id));
                let opinions = BTreeMap::new();
                Report {
                    by,
                    reason,
                    events,
                    opinions,
                }
            };
            let mut reports: Vec<Report> = reports.into_iter().map(report).collect();
            reports.sort_by_key(|report| report.events.last().map(|last| last.at));
            for (i, report) in reports.iter().enumerate() {
                for event in &report.events {
                    places.entry(event.id).or_default().push((key, i));
                }
            }
            cases.people.insert(key, reports);
        }

        // The newest opinions come first.
        let hear = |event: Event| {
            let Some((opinion, reports)) = Opinion::of(&event) else {
                return;
            };
            for (reported, i) in reports.iter().filter_map(|id| places.get(id)).flatten() {
                let reports = cases.people.get_mut(reported);
                let report = &mut reports.expect("every place is that of a report")[*i];
                // No one judges a report that they signed, or that is about them.
                if ![report.by, *reported].contains(&event.pubkey) {
                    let opinions = &mut report.opinions;
                    opinions.entry(event.pubkey).or_insert(opinion.clone());
                }
            }
        };
        scan(db, Filter::new().kind(Kind::Label), hear).await?;

        for report in cases.people.values_mut().flatten() {
            let opinions = report.opinions.iter();
            let outside = opinions.filter(|(key, _)| !names(lists, key));
            let mut outside: Vec<_> = outside.map(|(key, o)| (o.at, *key)).collect();
            outside.sort_unstable();
            for (_, key) in outside.iter().skip(OUTSIDERS_KEPT) {
                report.opinions.remove(key);
            }
        }
        Ok(cases)
    }

    /// The events that an opinion can name.
    pub fn events(&self) -> BTreeSet<EventId> {
        let events = self.people.values().flatten().flat_map(|r| &r.events);
        events.map(|event| event.id).collect()
    }

    /// The opinions that the store keeps: those that no later one replaced.
    pub fn proofs(&self) -> HashSet<EventId> {
        let reports = self.people.values().flatten();
        let opinions = reports.flat_map(|report| report.opinions.values());
        opinions.map(|opinion| opinion.id).collect()
    }
}

/// Whether the opinions of `key` show with its name. The others are only counted.
pub fn names(lists: &Lists, key: &PublicKey) -> bool {
    lists.listed.keys.contains(key) || lists.rules.moderators.contains(key)
}

/// The report type, which NIP-56 puts third in the tag of what is reported.
fn reason(report: &Event) -> Option<&str> {
    let reason = report
        .tags
        .iter()
        .filter(|tag| ["p", "e", "x"].contains(&tag.kind()))
        .filter_map(|tag| tag.as_slice().get(2))
        .find(|reason| !reason.is_empty())?;
    let end = reason.char_indices().nth(REASON_CHARS);
    Some(&reason[..end.map_or(reason.len(), |(end, _)| end)])
}

/// The start of a text, on one line.
pub fn excerpt(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(EXCERPT_CHARS) {
        Some((end, _)) => format!("{}...", &line[..end]),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::follows::Followers;
    use crate::lists::tests::{following, listing, rules};
    use crate::sweep::sweep;

    fn report(by: &Keys, on: &Keys, why: &str) -> Result<Event> {
        let reported = Tag::parse(["p", &on.public_key().to_hex(), why])?;
        Ok(EventBuilder::new(Kind::Reporting, "")
            .tag(reported)
            .finalize(by)?)
    }

    fn opinion(by: &Keys, says: &str, report: &Event, at: u64) -> Result<Event> {
        let label = EventBuilder::new(Kind::Label, "Because")
            .tag(Tag::parse(["L", NAMESPACE])?)
            .tag(Tag::parse(["l", says, NAMESPACE])?)
            .tag(Tag::event(report.id));
        Ok(label
            .custom_created_at(Timestamp::from_secs(at))
            .finalize(by)?)
    }

    #[tokio::test]
    async fn hears_the_last_opinion_of_each_key_but_not_of_those_involved() -> Result<()> {
        let path =
            std::env::temp_dir().join(format!("agate-test-{}", Keys::generate().public_key()));
        let db = NostrLmdb::open(&path).await?;
        let [seed, creator, poster, stranger, unknown] = std::array::from_fn(|_| Keys::generate());
        let key = |keys: &Keys| keys.public_key();

        let on_member = report(&seed, &creator, "Spam")?;
        let on_neighbour = report(&creator, &poster, "")?;
        let note = EventId::from_byte_array([7; 32]);
        let on_neighbour_note = EventBuilder::new(Kind::Reporting, "")
            .tag(Tag::public_key(key(&poster)))
            .tag(Tag::event(note))
            .finalize(&creator)?;
        let on_unknown = report(&seed, &unknown, "spam")?;
        let from_outside = report(&stranger, &creator, "spam")?;
        let last = opinion(&stranger, "unjustified", &on_member, 20)?;
        let by_seed = opinion(&seed, "justified", &on_neighbour, 10)?;
        let kept = [&last, &by_seed];
        let dropped = [
            &opinion(&stranger, "justified", &on_member, 10)?,
            // The reporter, then the person reported.
            &opinion(&seed, "justified", &on_member, 10)?,
            &opinion(&creator, "unjustified", &on_member, 10)?,
            &opinion(&seed, "maybe", &on_neighbour, 30)?,
            &opinion(&seed, "justified", &on_unknown, 10)?,
            &opinion(&seed, "justified", &from_outside, 10)?,
        ];
        let reports = [
            &on_member,
            &on_neighbour,
            &on_neighbour_note,
            &on_unknown,
            &from_outside,
        ];
        for event in reports.into_iter().chain(kept).chain(dropped) {
            db.save_event(event).await?;
        }

        let moderator = Keys::generate();
        let mut rules = rules(1);
        rules.moderators.insert(key(&moderator));
        let listed = listing(&[&seed, &creator]);
        let followers = Followers::from_lists(&[following(&creator, &[&poster])?]);
        let lists = Lists::new(&listed, followers, &rules);
        let cases = Cases::new(&db, &lists).await?;

        let judged = [on_member.id, on_neighbour.id, on_neighbour_note.id];
        assert_eq!(cases.events(), judged.into());
        // What a key reported twice for the same reason is one report.
        assert!(cases.people.values().all(|reports| reports.len() == 1));
        let reason = |keys: &Keys| cases.people[&key(keys)][0].reason.as_deref();
        assert_eq!((reason(&creator), reason(&poster)), (Some("spam"), None));
        assert_eq!(cases.people[&key(&poster)][0].events.len(), 2);
        let on = |reported: &Keys| -> Vec<(PublicKey, Stance)> {
            let opinions = cases.people[&key(reported)][0].opinions.iter();
            opinions
                .map(|(key, opinion)| (*key, opinion.stance))
                .collect()
        };
        assert_eq!(on(&creator), [(key(&stranger), Stance::Unjustified)]);
        assert_eq!(on(&poster), [(key(&seed), Stance::Justified)]);

        sweep(&db, &lists, &cases).await?;
        let left = db.query(Filter::new().kind(Kind::Label)).await?;
        let left: BTreeSet<EventId> = left.iter().map(|event| event.id).collect();
        assert_eq!(left, kept.map(|event| event.id).into());

        // A flood from outside the list stays small, and hides no one who is on the list.
        let seed_again = opinion(&seed, "unsure", &on_neighbour, 5_000)?;
        db.save_event(&seed_again).await?;
        for at in 0..OUTSIDERS_KEPT as u64 + 20 {
            let puppet = opinion(&Keys::generate(), "justified", &on_neighbour, 100 + at)?;
            db.save_event(&puppet).await?;
        }
        db.save_event(&opinion(&moderator, "unjustified", &on_neighbour, 6_000)?)
            .await?;
        let cases = Cases::new(&db, &lists).await?;
        let opinions = &cases.people[&key(&poster)][0].opinions;
        assert_eq!(opinions.len(), OUTSIDERS_KEPT + 2);
        assert!(opinions.contains_key(&key(&moderator)));
        assert_eq!(opinions[&key(&seed)].stance, Stance::Unsure);

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }
}

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;

use crate::circles::Circles;
use crate::exclusions::Exclusions;
use crate::follows::Followers;
use crate::index::{ENGAGEMENT, signed};
use crate::journal::{DAY, Journal, MONTH, Step, WEEK};
use crate::list::List;
use crate::network::Network;
use crate::store;

/// Keys read together: a relay takes as long to answer about one key as about twenty.
const KEYS_AT_ONCE: usize = 20;
/// Most of the keys that the network follows published no work, so more of them fit.
const FOLLOWED_AT_ONCE: usize = 100;
/// A follow list weighs about 30 KB, and only these lists are asked for.
const ENGAGERS_AT_ONCE: usize = 100;
/// These come 200 per request, and the whole store is looked over after each batch.
const INTRODUCED_AT_ONCE: usize = 1_000;

/// The keys to read in one go, all for the same reason.
pub enum Batch {
    /// Keys of the network: what they did, who they follow, and who engaged with their works.
    Members(Vec<PublicKey>),
    /// Keys that the network engaged with or follows: only their works.
    Candidates(Vec<PublicKey>),
    /// Keys outside the network that engage with the works of a list: who they follow.
    Engagers(Vec<PublicKey>),
    /// Keys around a list: only their profile and their relays.
    Around(Vec<PublicKey>),
}

impl Batch {
    pub fn keys(&self) -> &[PublicKey] {
        match self {
            Self::Members(keys)
            | Self::Candidates(keys)
            | Self::Engagers(keys)
            | Self::Around(keys) => keys,
        }
    }

    /// The last step of the visit: without it, a key is still to be read.
    pub fn step(&self) -> Step {
        match self {
            Self::Members(_) => Step::Activity,
            Self::Candidates(_) => Step::Works,
            Self::Engagers(_) => Step::Follows,
            Self::Around(_) => Step::Introduction,
        }
    }
}

/// Who there is to read about. Anyone can publish a work, so every key here comes from what
/// a key of the network signed.
pub struct Queue {
    pub members: BTreeSet<PublicKey>,
    /// The authors that the network engaged with, not listed yet.
    pub engaged: BTreeSet<PublicKey>,
    /// The keys that the network follows, and how many of its keys follow each.
    pub followed: BTreeMap<PublicKey, usize>,
    /// The people who engage with the works of a list without being part of the network.
    pub engagers: BTreeSet<PublicKey>,
    /// The people who engage and those in a halo, part of the network or not.
    pub around: BTreeSet<PublicKey>,
}

impl Queue {
    pub async fn new(
        db: &NostrLmdb,
        followers: &Followers,
        network: &Network,
        circles: &Circles<'_>,
        exclusions: &Exclusions,
    ) -> Result<Self> {
        let outside = |key: &PublicKey| !network.contains(key) && !exclusions.keys.contains(key);

        let mut engaged = engaged(db, network).await?;
        engaged.retain(outside);

        let mut followed = followers.count(|by| network.hears(by), 1);
        followed.retain(|key, _| outside(key) && !engaged.contains(key));
        let mut engagers = circles.engagers();
        engagers.retain(outside);

        Ok(Self {
            members: network.keys().copied().collect(),
            engaged,
            followed,
            engagers,
            around: circles.people(),
        })
    }

    /// Whether the store keeps who `key` is and where to find it.
    pub fn keeps(&self, key: &PublicKey) -> bool {
        [&self.members, &self.engaged, &self.around]
            .iter()
            .any(|keys| keys.contains(key))
    }

    /// The keys to read next, without those in `skip`. The network comes first, then the
    /// keys closest to a list: those it engaged with, then those that most of it follows.
    /// Before these last ones come the people around the lists, who are fast to read.
    pub fn next(
        &self,
        journal: &Journal,
        skip: &HashSet<PublicKey>,
        now: Timestamp,
    ) -> Option<Batch> {
        let take = |keys: Vec<PublicKey>, most: usize, batch: fn(Vec<PublicKey>) -> Batch| {
            let keys = keys.into_iter().filter(|key| !skip.contains(key));
            let keys: Vec<PublicKey> = keys.take(most).collect();
            (!keys.is_empty()).then(|| batch(keys))
        };
        let oldest_first = |keys: &BTreeSet<PublicKey>, step, due: &dyn Fn(&PublicKey) -> bool| {
            let mut keys: Vec<PublicKey> = keys.iter().filter(|key| due(key)).copied().collect();
            keys.sort_by_key(|key| journal.last(key, step).map(|last| last.at));
            keys
        };

        // A candidate that just got in had its works read, and nothing else.
        let member = |key: &PublicKey| {
            journal.due(key, Step::Works, DAY, now) || journal.due(key, Step::Activity, DAY, now)
        };
        let engaged = |key: &PublicKey| journal.due(key, Step::Works, DAY, now);
        take(
            oldest_first(&self.members, Step::Activity, &member),
            KEYS_AT_ONCE,
            Batch::Members,
        )
        .or_else(|| {
            let due = oldest_first(&self.engaged, Step::Works, &engaged);
            take(due, KEYS_AT_ONCE, Batch::Candidates)
        })
        .or_else(|| {
            let unread = |key: &PublicKey| journal.due(key, Step::Follows, WEEK, now);
            let due = oldest_first(&self.engagers, Step::Follows, &unread);
            take(due, ENGAGERS_AT_ONCE, Batch::Engagers)
        })
        .or_else(|| {
            let unknown = |key: &PublicKey| journal.due(key, Step::Introduction, MONTH, now);
            let mut due = oldest_first(&self.around, Step::Introduction, &unknown);
            // The keys that were never read come first. The sort keeps the order of the others.
            due.sort_by_key(|key| match journal.last(key, Step::Introduction) {
                None => (false, Reverse(self.followed.get(key))),
                Some(_) => (true, Reverse(None)),
            });
            take(due, INTRODUCED_AT_ONCE, Batch::Around)
        })
        .or_else(|| {
            let mut due = self.followed_due(journal, now);
            due.sort_by_key(|key| Reverse(self.followed[key]));
            take(due, FOLLOWED_AT_ONCE, Batch::Candidates)
        })
    }

    /// The followed keys to read: those never read, and those whose last visit is old. Most
    /// people publish nothing that a list is about, so these wait longer.
    pub fn followed_due(&self, journal: &Journal, now: Timestamp) -> Vec<PublicKey> {
        let due = |key: &&PublicKey| {
            let published = journal.last(key, Step::Works).is_some_and(|l| l.found > 0);
            let every = if published { WEEK } else { MONTH };
            journal.due(key, Step::Works, every, now)
        };
        self.followed.keys().filter(due).copied().collect()
    }
}

/// The authors of the works that the network engaged with.
async fn engaged(db: &NostrLmdb, network: &Network) -> Result<BTreeSet<PublicKey>> {
    let kinds = List::ALL.map(List::kind);
    let mut engaged = BTreeSet::new();
    for (action, kind, [address, _]) in ENGAGEMENT {
        let (author, kind_of_work) = if address == "A" {
            ("P", "K")
        } else {
            ("p", "k")
        };
        let add = |event: Event| {
            let Some(signed) = signed(action, &event) else {
                return;
            };
            if !network.hears(&signed.pubkey) {
                return;
            }
            let tagged = |name: &'static str| {
                let tags = signed.tags.iter().filter(move |tag| tag.kind() == name);
                tags.filter_map(|tag| tag.content())
            };
            let works = tagged(address)
                .filter_map(|work| Coordinate::from_kpi_format(work).ok())
                .filter(|work| kinds.contains(&work.kind));
            let mut authors: Vec<PublicKey> = works.map(|work| work.public_key).collect();
            // An engagement that names a work by event id alone still names its author. Only
            // the kind tells such a work from a note: zaps and reactions mostly go to notes.
            let kind_named = tagged(kind_of_work).filter_map(|kind| kind.parse().ok());
            let on_a_work = kind_named
                .map(Kind::from_u16)
                .any(|kind| kinds.contains(&kind));
            if authors.is_empty() && on_a_work {
                authors.extend(tagged(author).filter_map(|key| PublicKey::from_hex(key).ok()));
            }
            engaged.extend(authors);
        };
        store::scan(db, Filter::new().kind(kind), add).await?;
    }
    Ok(engaged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cases::Cases;
    use crate::follows::Follows;
    use crate::index::{Index, Rules};
    use crate::journal::Entry;
    use crate::sweep::sweep;

    fn theme(creator: &Keys) -> Result<Event> {
        let theme = EventBuilder::new(List::Themes.kind(), "").tag(Tag::identifier("dusk"));
        Ok(theme.finalize(creator)?)
    }

    fn like(fan: &Keys, theme: &Event) -> Result<Event> {
        let address = Coordinate::new(theme.kind, theme.pubkey).identifier("dusk");
        let reaction = EventBuilder::new(Kind::Reaction, "+")
            .tag(Tag::event(theme.id))
            .tag(Tag::parse(["a", &address.to_string()])?);
        Ok(reaction.finalize(fan)?)
    }

    fn report(reporter: &Keys, reported: &Keys) -> Result<Event> {
        let reported = Tag::parse(["p", &reported.public_key().to_hex(), "spam"])?;
        Ok(EventBuilder::new(Kind::Reporting, "")
            .tag(reported)
            .finalize(reporter)?)
    }

    fn following(key: &Keys, followed: &[&Keys]) -> Result<Event> {
        let tags = followed.iter().map(|key| Tag::public_key(key.public_key()));
        let list = EventBuilder::new(Kind::ContactList, "").tags(tags);
        Ok(list.finalize(key)?)
    }

    #[tokio::test]
    async fn reads_and_keeps_only_what_the_network_points_at() -> Result<()> {
        let path =
            std::env::temp_dir().join(format!("agate-test-{}", Keys::generate().public_key()));
        let db = NostrLmdb::open(&path).await?;
        let [
            seed,
            other_seed,
            ann,
            bob,
            carl,
            dora,
            mallory,
            puppet,
            spammer,
            victim,
        ] = std::array::from_fn(|_| Keys::generate());
        let key = |keys: &Keys| keys.public_key();
        let [by_ann, by_bob, by_carl, by_dora, by_mallory] = [
            theme(&ann)?,
            theme(&bob)?,
            theme(&carl)?,
            theme(&dora)?,
            theme(&mallory)?,
        ];
        // The seed names Carl by the id of a theme that is yet to be found.
        let by_id = EventBuilder::new(Kind::Reaction, "+")
            .tag(Tag::event(by_carl.id))
            .tag(Tag::public_key(key(&carl)))
            .tag(Tag::parse(["k", "36767"])?)
            .finalize(&seed)?;
        // A reaction to a note names no author to read.
        let on_a_note = EventBuilder::new(Kind::Reaction, "+")
            .tag(Tag::event(EventId::from_byte_array([0; 32])))
            .tag(Tag::public_key(key(&victim)))
            .tag(Tag::parse(["k", "1"])?)
            .finalize(&seed)?;
        let profile = |of: &Keys| EventBuilder::new(Kind::Metadata, "{}").finalize(of);

        let useful = [
            like(&seed, &by_ann)?,
            like(&other_seed, &by_ann)?,
            // One key is not enough for Bob, who waits for a second one.
            like(&ann, &by_bob)?,
            by_id,
            on_a_note,
            report(&ann, &spammer)?,
            profile(&ann)?,
            profile(&bob)?,
            by_ann.clone(),
            by_bob.clone(),
        ];
        let useless = [
            like(&ann, &by_ann)?,
            // Dora is followed, and no one engaged with her theme so far.
            by_dora,
            by_mallory.clone(),
            like(&puppet, &by_ann)?,
            like(&puppet, &by_mallory)?,
            report(&puppet, &spammer)?,
            report(&puppet, &victim)?,
            profile(&puppet)?,
        ];
        for event in useful.iter().chain(&useless) {
            db.save_event(event).await?;
        }

        let follows = Follows::open(&path.join("follows"))?;
        follows.save(&following(&seed, &[&dora, &mallory, &ann, &bob])?)?;
        follows.save(&following(&ann, &[&dora])?)?;
        // Bob is not listed yet, so who he follows does not matter.
        follows.save(&following(&bob, &[&puppet])?)?;

        let mut rules = Rules {
            seeds: vec![key(&seed), key(&other_seed)],
            exclusions: Exclusions::default(),
            min_engagers: 2,
            moderators: BTreeSet::new(),
        };
        let (indexes, network) = Index::all(&db, &rules).await?;
        let followers = follows.followers();
        let circles = Circles::new(&db, &indexes, &network, &followers, &rules).await?;
        let queue = Queue::new(&db, &followers, &network, &circles, &rules.exclusions).await?;
        let members = BTreeSet::from([key(&seed), key(&other_seed), key(&ann)]);
        assert_eq!(queue.members, members);
        assert_eq!(queue.engaged, BTreeSet::from([key(&bob), key(&carl)]));
        let followed = BTreeMap::from([(key(&dora), 2), (key(&mallory), 1)]);
        assert_eq!(queue.followed, followed);

        let cases = Cases::new(&db, &network, &queue, &rules).await?;
        let deleted = sweep(&db, &indexes, &network, &circles, &queue, &cases).await?;
        assert_eq!(deleted, useless.len());
        let left = db.query(Filter::new()).await?;
        let left: BTreeSet<EventId> = left.iter().map(|event| event.id).collect();
        assert_eq!(left, useful.iter().map(|event| event.id).collect());

        // A key taken out by hand is not read, even when the network points at it.
        rules.exclusions.keys.extend([key(&bob), key(&dora)]);
        let (indexes, network) = Index::all(&db, &rules).await?;
        let followers = follows.followers();
        let circles = Circles::new(&db, &indexes, &network, &followers, &rules).await?;
        let queue = Queue::new(&db, &followers, &network, &circles, &rules.exclusions).await?;
        assert_eq!(queue.engaged, BTreeSet::from([key(&carl)]));
        assert_eq!(queue.followed, BTreeMap::from([(key(&mallory), 1)]));

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn takes_the_network_first_and_leaves_alone_who_was_read_recently() -> Result<()> {
        let [ann, bob, carl, dora] = std::array::from_fn(|_| Keys::generate().public_key());
        let queue = Queue {
            members: BTreeSet::from([ann]),
            engaged: BTreeSet::from([bob]),
            followed: BTreeMap::from([(carl, 1), (dora, 5)]),
            engagers: BTreeSet::from([dora]),
            around: BTreeSet::from([ann, dora]),
        };
        let path = std::env::temp_dir().join(format!("agate-test-{ann}.jsonl"));
        let mut journal = Journal::load(&path)?;
        let nobody = HashSet::new();
        let day = |days: u64| Timestamp::from_secs((100 + days) * DAY);
        let read = |key, step, found| Entry {
            at: day(0),
            key,
            step,
            found,
        };
        let next = |journal: &Journal, skip: &HashSet<PublicKey>, now| {
            let batch = queue.next(journal, skip, now);
            batch.map(|batch| (std::mem::discriminant(&batch), batch.keys().to_vec()))
        };
        let members = |keys| Some((std::mem::discriminant(&Batch::Members(vec![])), keys));
        let candidates = |keys| Some((std::mem::discriminant(&Batch::Candidates(vec![])), keys));

        // Ann was a candidate until now: what she did is still to be read.
        journal.write(vec![read(ann, Step::Works, 1)])?;
        assert_eq!(next(&journal, &nobody, day(0)), members(vec![ann]));
        // No relay answered about her: the others do not wait.
        assert_eq!(
            next(&journal, &HashSet::from([ann]), day(0)),
            candidates(vec![bob])
        );
        journal.write(vec![
            read(ann, Step::Activity, 0),
            read(bob, Step::Works, 1),
        ])?;
        let engagers = Some((std::mem::discriminant(&Batch::Engagers(vec![])), vec![dora]));
        assert_eq!(next(&journal, &nobody, day(0)), engagers);
        journal.write(vec![read(dora, Step::Follows, 0)])?;
        let around = Some((
            std::mem::discriminant(&Batch::Around(vec![])),
            vec![dora, ann],
        ));
        assert_eq!(next(&journal, &nobody, day(0)), around);
        journal.write(vec![
            read(ann, Step::Introduction, 0),
            read(dora, Step::Introduction, 0),
        ])?;
        // The one that most keys follow comes first.
        assert_eq!(
            next(&journal, &nobody, day(0)),
            candidates(vec![dora, carl])
        );
        journal.write(vec![read(carl, Step::Works, 0), read(dora, Step::Works, 3)])?;
        assert_eq!(next(&journal, &nobody, day(0)), None);

        assert_eq!(next(&journal, &nobody, day(1)), members(vec![ann]));
        // Dora published something, so she is read again before Carl.
        assert_eq!(queue.followed_due(&journal, day(7)), [dora]);
        assert_eq!(queue.followed_due(&journal, day(30)).len(), 2);

        std::fs::remove_file(path)?;
        Ok(())
    }
}

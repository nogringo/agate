use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;

use crate::follows::Followers;
use crate::index::{COMMENT, Engagement, Index, REACTION, REPLY, Rules, signed};
use crate::list::List;
use crate::network::Network;
use crate::store::scan;

/// What a key of the network signs to answer someone who engaged with a work.
const ANSWERS: [(usize, Kind); 3] = [
    (COMMENT, Kind::Comment),
    (REPLY, Kind::TextNote),
    (REACTION, Kind::Reaction),
];

/// The people around the lists. None of them joins the network for it: being worth hearing
/// from is one thing, and bringing others in is another.
pub struct Circles<'a> {
    /// One per list, in the order of `List::ALL`.
    pub lists: Vec<Circle<'a>>,
    /// The answers of the network to the keys outside it, by the key that got them.
    pub answers: HashMap<PublicKey, Vec<Answer>>,
}

pub struct Circle<'a> {
    pub list: List,
    /// Who engaged with the works of the people on the list, and how. They belong to the
    /// network, or enough independent keys of it follow them or answered them. No one
    /// engages with a report.
    pub engagers: BTreeMap<PublicKey, Vec<&'a Engagement>>,
    /// The halo of the people on the list.
    pub halo: Halo,
    /// The halo of those who engage with their works.
    pub engagers_halo: Option<Halo>,
}

/// The keys that enough of `people` follow, and how many do. A halo has none itself: a few
/// steps would take in all of Nostr.
pub struct Halo {
    /// Names it in file names and in JSON.
    pub id: String,
    /// Whose halo it is, without those whose follows were set aside by hand.
    pub people: BTreeSet<PublicKey>,
    pub keys: BTreeMap<PublicKey, usize>,
}

pub struct Answer {
    pub action: usize,
    pub by: PublicKey,
    /// The engagement that it answers.
    pub to: EventId,
    pub proof: EventId,
    pub text: String,
    pub created_at: Timestamp,
}

impl<'a> Circles<'a> {
    pub async fn new(
        db: &NostrLmdb,
        indexes: &'a [Index],
        network: &Network,
        followers: &Followers,
        rules: &Rules,
    ) -> Result<Self> {
        let candidates: Vec<_> = indexes.iter().map(|index| engagers(index, rules)).collect();
        let mut acts = HashMap::new();
        for (key, engagement) in candidates.iter().flatten() {
            if !network.contains(key) {
                acts.extend(engagement.iter().map(|act| (act.proof, *key)));
            }
        }
        let answers = answers(db, network, &acts).await?;

        let earned = |key: &PublicKey| {
            let answered = answers.get(key).into_iter().flatten();
            let vouching = answered.map(|answer| answer.by);
            let vouching = vouching.chain(followers.of(key).map(|by| by.key)).collect();
            let support = network.support(key, &vouching, rules.min_engagers);
            support.independent >= rules.min_engagers
        };
        let around = |(index, mut engagers): (&'a Index, BTreeMap<_, _>)| {
            engagers.retain(|key, _| network.contains(key) || earned(key));
            let id = index.list.id().to_owned();
            let members = index.members().into_iter().map(|(key, _)| *key);
            let engaging = (index.list != List::Reporters).then(|| engagers.keys().copied());
            Circle {
                list: index.list,
                engagers_halo: engaging
                    .map(|keys| Halo::new(format!("{id}-engagers"), keys, followers, rules)),
                halo: Halo::new(id, members, followers, rules),
                engagers,
            }
        };
        let lists = indexes.iter().zip(candidates).map(around).collect();
        Ok(Self { lists, answers })
    }

    pub fn of(&self, list: List) -> &Circle<'a> {
        let circle = self.lists.iter().find(|circle| circle.list == list);
        circle.expect("every list has a circle")
    }

    /// Everyone who engages with the works of a list.
    pub fn engagers(&self) -> BTreeSet<PublicKey> {
        let engagers = self.lists.iter().flat_map(|circle| circle.engagers.keys());
        engagers.copied().collect()
    }

    /// Everyone who engages, and everyone in a halo.
    pub fn people(&self) -> BTreeSet<PublicKey> {
        let halos = self.lists.iter().flat_map(Circle::halos);
        let mut people = self.engagers();
        people.extend(halos.flat_map(|halo| halo.keys.keys()));
        people
    }

    /// What the store keeps for these lists: the engagement of the people on them, any that
    /// the network answered, since a second answer may come, and the answers.
    pub fn proofs(&self) -> HashSet<EventId> {
        let engagers = self
            .lists
            .iter()
            .flat_map(|circle| circle.engagers.values());
        let acts = engagers.flatten().map(|act| act.proof);
        let answers = self.answers.values().flatten();
        acts.chain(answers.flat_map(|answer| [answer.to, answer.proof]))
            .collect()
    }
}

impl Circle<'_> {
    pub fn halos(&self) -> impl Iterator<Item = &Halo> {
        std::iter::once(&self.halo).chain(&self.engagers_halo)
    }
}

impl Halo {
    fn new(
        id: String,
        people: impl Iterator<Item = PublicKey>,
        followers: &Followers,
        rules: &Rules,
    ) -> Self {
        let exclusions = &rules.exclusions;
        let listed: BTreeSet<PublicKey> = people.collect();
        let mut people = listed.clone();
        people.retain(|key| !exclusions.engagement.contains(key));
        let mut keys = followers.count(|by| people.contains(by), rules.min_engagers);
        keys.retain(|key, _| !listed.contains(key) && !exclusions.keys.contains(key));
        Self { id, people, keys }
    }

    pub fn most_followed(&self) -> Vec<(&PublicKey, usize)> {
        let mut keys: Vec<_> = self.keys.iter().map(|(key, by)| (key, *by)).collect();
        keys.sort_by_key(|(_, by)| Reverse(*by));
        keys
    }
}

/// Everyone who engaged with the works of the people on a list, whether or not it counted.
fn engagers<'a>(index: &'a Index, rules: &Rules) -> BTreeMap<PublicKey, Vec<&'a Engagement>> {
    let exclusions = &rules.exclusions;
    let mut engagers: BTreeMap<PublicKey, Vec<&Engagement>> = BTreeMap::new();
    if index.list == List::Reporters {
        return engagers;
    }
    for (_, author) in index.members() {
        for act in author.engagement.iter().chain(&author.set_aside) {
            let key = act.engager;
            if !exclusions.keys.contains(&key) && !exclusions.engagement.contains(&key) {
                engagers.entry(key).or_default().push(act);
            }
        }
    }
    engagers
}

/// Finds what the network answered to `acts`, which come with the key that signed each.
async fn answers(
    db: &NostrLmdb,
    network: &Network,
    acts: &HashMap<EventId, PublicKey>,
) -> Result<HashMap<PublicKey, Vec<Answer>>> {
    let mut answers: HashMap<PublicKey, Vec<Answer>> = HashMap::new();
    for (action, kind) in ANSWERS {
        let credit = |event: Event| {
            if !network.hears(&event.pubkey) || signed(action, &event).is_none() {
                return;
            }
            let Some((to, key)) = answered(&event).and_then(|to| acts.get_key_value(&to)) else {
                return;
            };
            answers.entry(*key).or_default().push(Answer {
                action,
                by: event.pubkey,
                to: *to,
                proof: event.id,
                text: event.content,
                created_at: event.created_at,
            });
        };
        scan(db, Filter::new().kind(kind), credit).await?;
    }
    Ok(answers)
}

/// The event that `event` answers: the one marked as such (NIP-10), or else the last one
/// that it names.
fn answered(event: &Event) -> Option<EventId> {
    let mut named = event.tags.iter().filter(|tag| tag.kind() == "e");
    let marked = |tag: &&Tag| {
        tag.as_slice()
            .get(3)
            .is_some_and(|marker| marker == "reply")
    };
    let tag = named.clone().find(marked).or_else(|| named.next_back())?;
    EventId::from_hex(tag.content()?).ok()
}

/// Whether `event` speaks to someone outside the network, as an answer does.
pub fn may_answer(event: &Event, network: &Network) -> bool {
    let spoken_to = || event.tags.public_keys().any(|key| !network.contains(&key));
    ANSWERS.iter().any(|(_, kind)| *kind == event.kind) && spoken_to()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cases::Cases;
    use crate::exclusions::Exclusions;
    use crate::queue::Queue;
    use crate::sweep::sweep;

    fn theme(creator: &Keys) -> Result<Event> {
        let theme = EventBuilder::new(List::Themes.kind(), "").tag(Tag::identifier("dusk"));
        Ok(theme.finalize(creator)?)
    }

    fn comment(by: &Keys, theme: &Event, parent: &Event) -> Result<Event> {
        let address = Coordinate::new(theme.kind, theme.pubkey).identifier("dusk");
        let comment = EventBuilder::new(Kind::Comment, "Nice")
            .tag(Tag::parse(["A", &address.to_string()])?)
            .tag(Tag::parse(["K", "36767"])?)
            .tag(Tag::event(parent.id))
            .tag(Tag::public_key(parent.pubkey));
        Ok(comment.finalize(by)?)
    }

    fn react(by: &Keys, to: &Event, content: &str) -> Result<Event> {
        let reaction = EventBuilder::new(Kind::Reaction, content)
            .tag(Tag::event(to.id))
            .tag(Tag::public_key(to.pubkey));
        Ok(reaction.finalize(by)?)
    }

    fn following(key: &Keys, followed: &[&Keys]) -> Result<Event> {
        let tags = followed.iter().map(|key| Tag::public_key(key.public_key()));
        let list = EventBuilder::new(Kind::ContactList, "").tags(tags);
        Ok(list.finalize(key)?)
    }

    #[tokio::test]
    async fn lists_the_people_that_two_keys_of_the_network_follow_or_answered() -> Result<()> {
        let [
            seed,
            other_seed,
            ann,
            bob,
            carl,
            reader,
            newcomer,
            waiting,
            disliked,
            puppet,
            poster,
            listener,
        ] = std::array::from_fn(|_| Keys::generate());
        let key = |keys: &Keys| keys.public_key();
        let (by_ann, by_bob, by_carl) = (theme(&ann)?, theme(&bob)?, theme(&carl)?);

        let about = |key: &Keys, kind| EventBuilder::new(kind, "{}").finalize(key);
        let from = |by: &Keys| comment(by, &by_ann, &by_ann);
        let [by_reader, by_newcomer, by_waiting] =
            [from(&reader)?, from(&newcomer)?, from(&waiting)?];
        let (by_disliked, by_puppet) = (from(&disliked)?, from(&puppet)?);
        let useful = [
            react(&seed, &by_ann, "+")?,
            react(&other_seed, &by_ann, "+")?,
            react(&seed, &by_bob, "+")?,
            react(&other_seed, &by_bob, "+")?,
            by_reader.clone(),
            // Ann answers on her own theme.
            comment(&ann, &by_ann, &by_newcomer)?,
            react(&seed, &by_newcomer, "+")?,
            by_newcomer,
            // One answer is not enough, and a second one may come.
            comment(&ann, &by_ann, &by_waiting)?,
            by_waiting,
            by_ann.clone(),
            by_bob.clone(),
            // Who the people around the lists are, and where to find them.
            about(&newcomer, Kind::RelayList)?,
            about(&poster, Kind::Metadata)?,
            about(&listener, Kind::RelayList)?,
        ];
        let useless = [
            by_carl.clone(),
            // The people around a list bring no one in.
            react(&reader, &by_carl, "+")?,
            react(&newcomer, &by_carl, "+")?,
            by_puppet.clone(),
            react(&reader, &by_puppet, "+")?,
            react(&newcomer, &by_puppet, "+")?,
            by_disliked.clone(),
            about(&puppet, Kind::RelayList)?,
            about(&disliked, Kind::Metadata)?,
        ];
        let dislikes = [
            react(&ann, &by_disliked, "-")?,
            react(&bob, &by_disliked, "-")?,
        ];

        let path = std::env::temp_dir().join(format!("agate-test-{}", key(&puppet)));
        let db = NostrLmdb::open(&path).await?;
        for event in useful.iter().chain(&useless).chain(&dislikes) {
            db.save_event(event).await?;
        }
        let followers = Followers::from_lists(&[
            following(&seed, &[&reader, &ann, &poster])?,
            following(&ann, &[&reader, &ann, &bob, &poster])?,
            following(&bob, &[&poster])?,
            following(&reader, &[&listener, &bob, &waiting])?,
            following(&newcomer, &[&listener, &bob])?,
            // In a halo of those who engage, and a halo has none itself.
            following(&listener, &[&puppet])?,
            following(&poster, &[&puppet])?,
        ]);

        let mut rules = Rules {
            seeds: vec![key(&seed), key(&other_seed)],
            exclusions: Exclusions::default(),
            min_engagers: 2,
            moderators: BTreeSet::new(),
        };
        let (indexes, network) = Index::all(&db, &rules).await?;
        let circles = Circles::new(&db, &indexes, &network, &followers, &rules).await?;
        assert_eq!(network.keys().count(), 4);
        let themes = circles.of(List::Themes);
        let engagers: BTreeSet<PublicKey> = themes.engagers.keys().copied().collect();
        let expected = [&seed, &other_seed, &reader, &newcomer];
        assert_eq!(engagers, expected.map(key).into());
        // The seed follows the reader too, and is on no list: Ann is the only one who counts.
        assert_eq!(themes.halo.keys, BTreeMap::from([(key(&poster), 2)]));
        // Bob is on the list of creators, and only followed by those who engage with them.
        let halo = &themes.engagers_halo.as_ref().unwrap().keys;
        let expected = BTreeMap::from([(key(&listener), 2), (key(&bob), 2)]);
        assert_eq!(*halo, expected);
        let specs = circles.of(List::Specs);
        assert!(specs.engagers.is_empty() && specs.halo.keys.is_empty());

        let queue = Queue::new(&db, &followers, &network, &circles, &rules.exclusions).await?;
        assert_eq!(queue.engagers, [&reader, &newcomer].map(key).into());
        let around = [
            &seed,
            &other_seed,
            &reader,
            &newcomer,
            &poster,
            &listener,
            &bob,
        ];
        assert_eq!(queue.around, around.map(key).into());
        let cases = Cases::new(&db, &network, &queue, &rules).await?;
        sweep(&db, &indexes, &network, &circles, &queue, &cases).await?;
        let left = db.query(Filter::new()).await?;
        let left: BTreeSet<EventId> = left.iter().map(|event| event.id).collect();
        assert!(useful.iter().all(|event| left.contains(&event.id)));
        assert!(!useless.iter().any(|event| left.contains(&event.id)));

        // Keys taken out by hand, and one whose engagement is set aside.
        rules.exclusions.engagement.insert(key(&reader));
        rules.exclusions.keys.extend([key(&poster), key(&newcomer)]);
        let (indexes, network) = Index::all(&db, &rules).await?;
        let circles = Circles::new(&db, &indexes, &network, &followers, &rules).await?;
        let themes = circles.of(List::Themes);
        let engagers: BTreeSet<PublicKey> = themes.engagers.keys().copied().collect();
        assert_eq!(engagers, [&seed, &other_seed].map(key).into());
        assert!(themes.halos().all(|halo| halo.keys.is_empty()));

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn reads_the_marked_reply_before_the_last_event_named() -> Result<()> {
        let ids: [EventId; 3] = std::array::from_fn(|n| EventId::from_byte_array([n as u8; 32]));
        let [root, parent, other] = ids.map(|id| id.to_hex());
        let note = |tags: Vec<Vec<&str>>| -> Result<Event> {
            let tags = tags
                .into_iter()
                .map(Tag::parse)
                .collect::<Result<Vec<_>, _>>()?;
            let note = EventBuilder::new(Kind::TextNote, "").tags(tags);
            Ok(note.finalize(&Keys::generate())?)
        };
        let marked = note(vec![
            vec!["e", &root, "", "root"],
            vec!["e", &parent, "", "reply"],
            vec!["e", &other, "", "mention"],
        ])?;
        assert_eq!(answered(&marked), Some(ids[1]));
        let positional = note(vec![vec!["e", &root], vec!["e", &parent]])?;
        assert_eq!(answered(&positional), Some(ids[1]));
        assert_eq!(answered(&note(Vec::new())?), None);
        Ok(())
    }
}

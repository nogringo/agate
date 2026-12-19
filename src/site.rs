use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;
use serde::Serialize;

use crate::exclusions::Exclusions;
use crate::files;
use crate::follows::Follows;
use crate::index::{ACTIONS, Author, Index, Rules};
use crate::journal::{Entry, Journal, Step};
use crate::list::List;
use crate::queue::Queue;
use crate::review::excerpt;

const QUIET_WORKS_SHOWN: usize = 10;
const MAX_URL_CHARS: usize = 500;
const VISITS_SHOWN: usize = 100;

#[derive(Serialize)]
struct Data<'a> {
    list: &'static str,
    people: &'static str,
    generated_at: u64,
    /// The keys the network starts from.
    seeds: &'a [PublicKey],
    exclusions: &'a Exclusions,
    min_engagers: usize,
    works: usize,
    events: BTreeMap<&'static str, usize>,
    /// Members and engagers. The rest of the file names a key by its position here.
    keys: Vec<Person>,
    members: Vec<Member>,
    /// Authors that keys of the network engaged with, but too few independent ones.
    unlisted: Vec<Member>,
}

#[derive(Serialize)]
struct Person {
    pubkey: PublicKey,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    nip05: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    about: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    picture: Option<String>,
}

#[derive(Serialize)]
struct Member {
    key: usize,
    works: usize,
    /// Every work someone engaged with, then the most recent of the others.
    shown: Vec<Work>,
    engagement: Vec<Act>,
    /// How many of the keys that engaged are independent, up to what the list asks for.
    independent: usize,
    /// Keys that engaged without counting: not part of the network, or the member's own group.
    uncounted: usize,
    /// Confirmations by keys outside the network, one per report and key.
    #[serde(skip_serializing_if = "is_zero")]
    outside: usize,
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

#[derive(Serialize)]
struct Work {
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    url: String,
    at: u64,
}

#[derive(Serialize)]
struct Act {
    action: usize,
    by: usize,
    work: usize,
    proof: EventId,
    #[serde(skip_serializing_if = "String::is_empty")]
    text: String,
    at: u64,
}

/// What was read lately, and what waits. It names the keys of the network only: next to a
/// name, "read and not listed" would look like a verdict, and unknown is not a no.
#[derive(Serialize)]
struct Log {
    generated_at: u64,
    /// The keys of the network, seeds included.
    network: usize,
    /// The keys it engaged with or follows, and how many of them were never read.
    candidates: usize,
    unread: usize,
    keys: Vec<Person>,
    /// The latest first.
    visits: Vec<Visit>,
    /// When each key of the network was last read, by its position in `keys`.
    read: BTreeMap<usize, Read>,
}

#[derive(Serialize)]
struct Visit {
    at: u64,
    /// Keys of the network that were read, by position.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    members: Vec<usize>,
    /// Keys that joined the network.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    joined: Vec<usize>,
    #[serde(skip_serializing_if = "is_zero")]
    candidates: usize,
    /// How many of the candidates published a work.
    #[serde(skip_serializing_if = "is_zero")]
    published: usize,
    #[serde(skip_serializing_if = "is_zero")]
    reported: usize,
}

#[derive(Serialize)]
struct Read {
    activity: Option<Timestamp>,
    follows: Option<Timestamp>,
    relays: Option<Timestamp>,
}

pub async fn run(
    db: &NostrLmdb,
    follows: &Follows,
    rules: &Rules,
    journal: &Journal,
    out: &Path,
) -> Result<()> {
    let (indexes, network) = Index::all(db, rules).await?;
    let queue = Queue::new(db, follows, &indexes, &network, &rules.exclusions).await?;
    write(db, rules, &indexes, &queue, journal, out).await?;
    for index in &indexes {
        eprintln!(
            "{}: {} {}, {} more with too few independent keys",
            out.join(format!("{}.json", index.list.id())).display(),
            index.members().len(),
            index.list.people(),
            index.unlisted().len(),
        );
    }
    Ok(())
}

pub async fn write(
    db: &NostrLmdb,
    rules: &Rules,
    indexes: &[Index],
    queue: &Queue,
    journal: &Journal,
    out: &Path,
) -> Result<()> {
    std::fs::create_dir_all(out)?;
    let log = log(db, rules, queue, journal).await?;
    files::replace(&out.join("journal.json"), &serde_json::to_vec(&log)?)?;
    for index in indexes {
        let list = index.list;
        let members = index.members();
        let unlisted = index.unlisted();

        let people: BTreeSet<PublicKey> = members
            .iter()
            .chain(&unlisted)
            .flat_map(|(pubkey, author)| author.engagers().into_iter().chain([**pubkey]))
            .collect();
        let positions: HashMap<PublicKey, usize> = people
            .iter()
            .enumerate()
            .map(|(i, key)| (*key, i))
            .collect();
        let authors = |authors: &[(&PublicKey, &Author)]| {
            authors
                .iter()
                .map(|(pubkey, author)| member(list, positions[*pubkey], author, &positions))
                .collect::<Result<Vec<_>>>()
        };

        let data = Data {
            list: list.id(),
            people: list.people(),
            generated_at: Timestamp::now().as_secs(),
            seeds: &rules.seeds,
            exclusions: &rules.exclusions,
            min_engagers: rules.min_engagers,
            works: index.work_count(),
            events: list
                .actions()
                .iter()
                .map(|action| (ACTIONS[*action], index.events[*action]))
                .collect(),
            members: authors(&members)?,
            unlisted: authors(&unlisted)?,
            keys: profiles(db, people).await?,
        };

        let path = out.join(format!("{}.json", list.id()));
        files::replace(&path, &serde_json::to_vec(&data)?)?;
    }
    Ok(())
}

async fn log(db: &NostrLmdb, rules: &Rules, queue: &Queue, journal: &Journal) -> Result<Log> {
    let keys = profiles(db, queue.members.clone()).await?;
    let positions: HashMap<PublicKey, usize> = keys
        .iter()
        .enumerate()
        .map(|(i, p)| (p.pubkey, i))
        .collect();

    // Everything that one visit wrote down carries the time it started.
    let visits = journal.entries().chunk_by(|a, b| a.at == b.at).rev();
    let visits = visits.filter_map(|entries| {
        let done = |step| entries.iter().filter(move |entry| entry.step == step);
        let place = |entry: &Entry| positions.get(&entry.key).copied();
        let read: BTreeSet<PublicKey> = done(Step::Activity).map(|entry| entry.key).collect();
        // Only the works of a candidate are read, and it may have joined since.
        let candidates = done(Step::Works).filter(|entry| !read.contains(&entry.key));
        let visit = Visit {
            at: entries[0].at.as_secs(),
            members: done(Step::Activity).filter_map(place).collect(),
            joined: done(Step::Joined)
                .filter(|entry| !rules.seeds.contains(&entry.key))
                .filter_map(place)
                .collect(),
            candidates: candidates.clone().count(),
            published: candidates.filter(|entry| entry.found > 0).count(),
            reported: done(Step::Reports).count(),
        };
        let keys = visit.members.len() + visit.joined.len();
        (keys + visit.candidates + visit.reported > 0).then_some(visit)
    });

    let last = |key, step| journal.last(key, step).map(|entry| entry.at);
    let read = queue.members.iter().filter_map(|key| {
        let read = Read {
            activity: last(key, Step::Activity),
            follows: last(key, Step::Follows),
            relays: last(key, Step::Relays),
        };
        Some((*positions.get(key)?, read))
    });
    let candidates = queue.engaged.iter().chain(queue.followed.keys());
    Ok(Log {
        generated_at: Timestamp::now().as_secs(),
        network: queue.members.len(),
        candidates: queue.engaged.len() + queue.followed.len(),
        unread: candidates
            .filter(|key| journal.last(key, Step::Works).is_none())
            .count(),
        visits: visits.take(VISITS_SHOWN).collect(),
        read: read.collect(),
        keys,
    })
}

fn member(
    list: List,
    key: usize,
    author: &Author,
    positions: &HashMap<PublicKey, usize>,
) -> Result<Member> {
    let mut engaged: BTreeMap<&Coordinate, usize> = BTreeMap::new();
    for e in &author.engagement {
        *engaged.entry(&e.work).or_default() += 1;
    }
    let mut works: Vec<_> = author.works.iter().collect();
    works.sort_by_key(|(coordinate, work)| {
        std::cmp::Reverse((
            engaged.get(coordinate).copied().unwrap_or(0),
            work.created_at,
        ))
    });
    works.truncate(engaged.len() + QUIET_WORKS_SHOWN);

    let shown = works
        .iter()
        .map(|(coordinate, work)| {
            Ok(Work {
                title: work.title.as_deref().map(excerpt).filter(|t| !t.is_empty()),
                url: list.url(coordinate)?,
                at: work.created_at.as_secs(),
            })
        })
        .collect::<Result<_>>()?;
    let rows: HashMap<&Coordinate, usize> = works
        .iter()
        .enumerate()
        .map(|(row, (coordinate, _))| (*coordinate, row))
        .collect();

    let mut engagement: Vec<Act> = author
        .engagement
        .iter()
        .map(|e| Act {
            action: e.action,
            by: positions[&e.engager],
            work: rows[&e.work],
            proof: e.proof,
            text: excerpt(&e.text),
            at: e.created_at.as_secs(),
        })
        .collect();
    engagement.sort_by_key(|act| act.at);

    Ok(Member {
        key,
        works: author.works.len(),
        shown,
        engagement,
        independent: author.independent,
        uncounted: author.uncounted().len(),
        outside: author.outside,
    })
}

async fn profiles(db: &NostrLmdb, people: BTreeSet<PublicKey>) -> Result<Vec<Person>> {
    let stored = db
        .query(
            Filter::new()
                .kind(Kind::Metadata)
                .authors(people.iter().copied()),
        )
        .await?;
    let mut metadata: HashMap<PublicKey, Metadata> = stored
        .iter()
        .filter_map(|profile| Some((profile.pubkey, Metadata::from_json(&profile.content).ok()?)))
        .collect();

    Ok(people
        .into_iter()
        .map(|pubkey| {
            let profile = metadata.remove(&pubkey).unwrap_or_default();
            let line = |text: Option<String>| text.map(|t| excerpt(&t)).filter(|t| !t.is_empty());
            Person {
                pubkey,
                name: line(profile.display_name).or(line(profile.name)),
                nip05: line(profile.nip05),
                about: line(profile.about),
                // The page only loads pictures over https.
                picture: profile
                    .picture
                    .filter(|url| url.starts_with("https://") && url.len() <= MAX_URL_CHARS),
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn names_keys_by_position_and_drops_pictures_not_served_over_https() -> Result<()> {
        let path =
            std::env::temp_dir().join(format!("agate-test-{}", Keys::generate().public_key()));
        let db = NostrLmdb::open(&path).await?;
        let [creator, fan, puppet, spammer] = std::array::from_fn(|_| Keys::generate());

        let theme = EventBuilder::new(List::Themes.kind(), "")
            .tag(Tag::identifier("dusk"))
            .tag(Tag::parse(["title", "Dusk"])?)
            .finalize(&creator)?;
        let reaction = EventBuilder::new(Kind::Reaction, "+")
            .tag(Tag::event(theme.id))
            .finalize(&fan)?;
        let profile = r#"{"name":"Fan","picture":"http://plain.example/fan.png"}"#;
        let profile = EventBuilder::new(Kind::Metadata, profile).finalize(&fan)?;
        let from_outside_the_network = EventBuilder::new(Kind::Reaction, "+")
            .tag(Tag::event(theme.id))
            .finalize(&puppet)?;
        for event in [&theme, &reaction, &profile, &from_outside_the_network] {
            db.save_event(event).await?;
        }

        let out = path.join("site");
        let rules = Rules {
            seeds: vec![fan.public_key()],
            exclusions: Exclusions {
                keys: [spammer.public_key()].into(),
                ..Default::default()
            },
            min_engagers: 1,
        };
        let follows = Follows::open(&path.join("follows"))?;
        let journal = Journal::load(&path.join("journal.jsonl"))?;
        run(&db, &follows, &rules, &journal, &out).await?;
        let themes: serde_json::Value =
            serde_json::from_slice(&std::fs::read(out.join("themes.json"))?)?;
        let key =
            |position: &serde_json::Value| &themes["keys"][position.as_u64().unwrap() as usize];
        let member = &themes["members"][0];
        let act = &member["engagement"][0];

        assert_eq!(key(&member["key"])["pubkey"], creator.public_key().to_hex());
        assert_eq!(key(&act["by"])["name"], "Fan");
        assert!(key(&act["by"]).get("picture").is_none());
        assert_eq!(act["proof"], reaction.id.to_hex());
        assert_eq!(member["engagement"].as_array().unwrap().len(), 1);
        assert_eq!(member["uncounted"], 1);
        assert_eq!(themes["seeds"][0], fan.public_key().to_hex());
        assert_eq!(
            themes["exclusions"]["keys"][0],
            spammer.public_key().to_hex()
        );
        assert_eq!(
            member["shown"][act["work"].as_u64().unwrap() as usize]["title"],
            "Dusk"
        );

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[tokio::test]
    async fn shows_what_an_author_who_is_not_listed_lacks() -> Result<()> {
        let path =
            std::env::temp_dir().join(format!("agate-test-{}", Keys::generate().public_key()));
        let db = NostrLmdb::open(&path).await?;
        let [seed, other_seed, creator, puppet, stranger] =
            std::array::from_fn(|_| Keys::generate());

        let theme = |creator: &Keys| {
            EventBuilder::new(List::Themes.kind(), "")
                .tag(Tag::identifier("dusk"))
                .finalize(creator)
        };
        let like = |fan: &Keys, theme: &Event| {
            EventBuilder::new(Kind::Reaction, "+")
                .tag(Tag::event(theme.id))
                .finalize(fan)
        };
        let (by_creator, by_stranger) = (theme(&creator)?, theme(&stranger)?);
        let from_the_network = like(&seed, &by_creator)?;
        let events = [
            &by_creator,
            &by_stranger,
            &from_the_network,
            &like(&puppet, &by_creator)?,
            // No key of the network vouches for the stranger, and anyone can sign these.
            &like(&puppet, &by_stranger)?,
        ];
        for event in events {
            db.save_event(event).await?;
        }

        let out = path.join("site");
        let rules = Rules {
            seeds: vec![seed.public_key(), other_seed.public_key()],
            exclusions: Exclusions::default(),
            min_engagers: 2,
        };
        let follows = Follows::open(&path.join("follows"))?;
        let journal = Journal::load(&path.join("journal.jsonl"))?;
        run(&db, &follows, &rules, &journal, &out).await?;
        let themes: serde_json::Value =
            serde_json::from_slice(&std::fs::read(out.join("themes.json"))?)?;
        let key =
            |position: &serde_json::Value| &themes["keys"][position.as_u64().unwrap() as usize];
        let unlisted = themes["unlisted"].as_array().unwrap();

        assert!(themes["members"].as_array().unwrap().is_empty());
        assert_eq!(unlisted.len(), 1);
        assert_eq!(
            key(&unlisted[0]["key"])["pubkey"],
            creator.public_key().to_hex()
        );
        assert_eq!(unlisted[0]["independent"], 1);
        assert_eq!(unlisted[0]["uncounted"], 1);
        assert_eq!(
            unlisted[0]["engagement"][0]["proof"],
            from_the_network.id.to_hex()
        );

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }
}

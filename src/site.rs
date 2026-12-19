use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::ErrorKind;
use std::path::Path;

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;
use serde::Serialize;

use crate::cases::{Cases, Opinion, Report, Stance};
use crate::circles::{Answer, Circles, Halo};
use crate::exclusions::Exclusions;
use crate::files;
use crate::follows::{self, Followers, Follows};
use crate::index::{ACTIONS, Author, Engagement, Index, Rules};
use crate::journal::{Entry, Journal, Step};
use crate::list::List;
use crate::network::Network;
use crate::queue::Queue;
use crate::review::excerpt;
use crate::store;

/// The largest halos hold tens of thousands of keys, and few readers go past the first ones.
const HALO_PAGE: usize = 1_000;
const QUIET_WORKS_SHOWN: usize = 10;
const MAX_URL_CHARS: usize = 500;
const VISITS_SHOWN: usize = 100;
/// More than the chart has pixels to tell apart.
const GROWTH_POINTS: u64 = 1_000;
/// Enough of a key, in hex, to tell it from any other.
const KEY_START: usize = 16;
/// Per person and per list: some keys sent hundreds of patches.
const DEEDS_SHOWN: usize = 5;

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

#[derive(Clone, Serialize)]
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
    /// Keys that engaged without counting: not part of the network, the member's own group, or
    /// set aside by hand.
    uncounted: usize,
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

/// How many people are around each list. They come in many files, since all of them weigh
/// tens of megabytes, and the page reads each one when it needs it. A file never names
/// what is in another by its position: the reader may get one from before the last sync.
#[derive(Serialize)]
struct Around {
    generated_at: u64,
    halo_page: usize,
    lists: BTreeMap<&'static str, Sizes>,
}

#[derive(Serialize)]
struct Sizes {
    engagers: usize,
    halo: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    engagers_halo: Option<usize>,
}

/// Someone who engages with the works of a list.
#[derive(Serialize)]
struct Engager {
    #[serde(flatten)]
    person: Person,
    #[serde(flatten)]
    engaged: Engaged,
    /// The last time they did.
    at: Timestamp,
}

/// Someone in a halo.
#[derive(Serialize)]
struct Followed {
    #[serde(flatten)]
    person: Person,
    followers: usize,
    /// Whether they engage with the works of the list too.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    engages: bool,
}

/// A key that follows others, with the follow list that proves it.
#[derive(Serialize)]
struct Follower {
    #[serde(flatten)]
    person: Person,
    proof: EventId,
    at: Timestamp,
}

/// What the page of a key shows of the people around the lists whose keys start alike.
#[derive(Default, Serialize)]
struct Shard {
    works: Vec<AroundWork>,
    people: Vec<Neighbour>,
}

#[derive(Serialize)]
struct AroundWork {
    by: PublicKey,
    #[serde(flatten)]
    work: Work,
}

#[derive(Serialize)]
struct Neighbour {
    #[serde(flatten)]
    person: Person,
    /// What they did with the works of each list.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    engaged: BTreeMap<&'static str, Deeds>,
    /// The halos they are in, and how many people follow them there.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    halos: BTreeMap<String, usize>,
    /// The last answer of each key of the network that answered them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    answers: Vec<Reply>,
    /// The keys of the network that follow them, then the people who engage that do. These
    /// are the first characters of the keys: the whole ones would double the file.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    network: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    engagers: Vec<String>,
}

#[derive(Serialize)]
struct Reply {
    action: usize,
    by: PublicKey,
    /// What it answers.
    to: EventId,
    proof: EventId,
    #[serde(skip_serializing_if = "String::is_empty")]
    text: String,
    at: u64,
}

/// The reports that anyone can give an opinion on.
#[derive(Serialize)]
struct Moderation<'a> {
    /// Their opinions are with those of the network, wherever they stand.
    moderators: &'a BTreeSet<PublicKey>,
    /// The people reported, those who reported them and those who gave an opinion. The rest
    /// of the file names a key by its position here.
    keys: Vec<Person>,
    cases: Vec<Case<'a>>,
}

#[derive(Serialize)]
struct Case<'a> {
    key: usize,
    /// Whether the person reported is part of the network, or only around it.
    inside: bool,
    reports: Vec<Filed<'a>>,
}

#[derive(Serialize)]
struct Filed<'a> {
    by: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    events: Vec<Signed<'a>>,
    /// What the network and the moderators think of it, the oldest opinion first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    opinions: Vec<Voice<'a>>,
    /// How many of the other keys hold each opinion. What they wrote is left out:
    /// anyone could put any text on the website.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    outside: BTreeMap<Stance, usize>,
}

#[derive(Serialize)]
struct Signed<'a> {
    id: EventId,
    #[serde(skip_serializing_if = "str::is_empty")]
    text: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<EventId>,
    at: u64,
}

#[derive(Serialize)]
struct Voice<'a> {
    by: usize,
    stance: Stance,
    #[serde(skip_serializing_if = "str::is_empty")]
    text: &'a str,
    proof: EventId,
    at: u64,
}

/// How much someone engaged with the works of the people on a list.
#[derive(Serialize)]
struct Engaged {
    /// How many times, by action.
    counts: BTreeMap<usize, usize>,
    /// How many people they engaged with.
    people: usize,
}

#[derive(Serialize)]
struct Deeds {
    #[serde(flatten)]
    engaged: Engaged,
    /// The latest first.
    deeds: Vec<Deed>,
}

#[derive(Serialize)]
struct Deed {
    action: usize,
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
    /// The people who engage and those in a halo, each once, without the network.
    around: usize,
    /// When the network changed, and how many keys it held from then on.
    growth: Vec<(Timestamp, usize)>,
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
    let followers = follows.followers();
    let circles = Circles::new(db, &indexes, &network, &followers, rules).await?;
    let queue = Queue::new(db, &followers, &network, &circles, &rules.exclusions).await?;
    let cases = Cases::new(db, &network, &queue, rules).await?;
    let lists = Lists {
        indexes: &indexes,
        network: &network,
        circles: &circles,
        followers: &followers,
        queue: &queue,
        cases: &cases,
    };
    write(db, rules, &lists, journal, out).await?;
    write_around(db, &lists, out).await?;
    for index in &indexes {
        eprintln!(
            "{}: {} {}, {} more with too few independent keys",
            out.join(format!("{}.json", index.list.id())).display(),
            index.members().len(),
            index.list.people(),
            index.unlisted().len(),
        );
    }
    for circle in &circles.lists {
        let plural = circle.list.plural();
        eprintln!(
            "{} in the halo of the {}",
            circle.halo.keys.len(),
            circle.list.people()
        );
        if let Some(halo) = &circle.engagers_halo {
            eprintln!(
                "{} engage with {plural}, {} in their halo",
                circle.engagers.len(),
                halo.keys.len(),
            );
        }
    }
    eprintln!(
        "{} reports on {} people to give an opinion on",
        cases.events().len(),
        cases.people.len()
    );
    Ok(())
}

/// All that the website shows.
pub struct Lists<'a> {
    pub indexes: &'a [Index],
    pub network: &'a Network,
    pub circles: &'a Circles<'a>,
    pub followers: &'a Followers,
    pub queue: &'a Queue,
    pub cases: &'a Cases,
}

/// Writes the lists and the journal.
pub async fn write(
    db: &NostrLmdb,
    rules: &Rules,
    lists: &Lists<'_>,
    journal: &Journal,
    out: &Path,
) -> Result<()> {
    std::fs::create_dir_all(out)?;
    let log = log(db, rules, lists.queue, journal).await?;
    files::replace(&out.join("journal.json"), &serde_json::to_vec(&log)?)?;
    for index in lists.indexes {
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

/// Writes the people around the lists: who engages, and the halos. It takes seconds, so a
/// sync does it once.
pub async fn write_around(db: &NostrLmdb, lists: &Lists<'_>, out: &Path) -> Result<()> {
    let Lists {
        circles,
        followers,
        network,
        queue,
        ..
    } = lists;
    let counted: Vec<&follows::Follower> = followers
        .iter()
        .filter(|by| network.hears(&by.key) || queue.engagers.contains(&by.key))
        .collect();
    let mut people = circles.people();
    people.extend(counted.iter().map(|by| by.key));
    let people = profiles(db, people).await?;
    let people: BTreeMap<PublicKey, Person> = people.into_iter().map(|p| (p.pubkey, p)).collect();
    // Only the page of a key shows what they say about themselves.
    let short = |key: &PublicKey| Person {
        about: None,
        ..people[key].clone()
    };

    let keys = out.join("keys");
    std::fs::create_dir_all(&keys)?;
    let mut around = circles.people().into_iter().peekable();
    let mut names = Vec::new();
    for first in 0..=u8::MAX {
        let mut works = Works::default();
        let mut shard = Shard::default();
        while let Some(key) = around.next_if(|key| key.as_bytes()[0] == first) {
            let person = people[&key].clone();
            let neighbour = neighbour(lists, person, &mut works)?;
            names.push((
                key,
                neighbour.person.name.clone(),
                neighbour.person.nip05.clone(),
                neighbour.engaged.keys().copied().collect::<Vec<_>>(),
                neighbour.halos.keys().cloned().collect::<Vec<_>>(),
                neighbour.network.len() + neighbour.engagers.len(),
            ));
            shard.people.push(neighbour);
        }
        shard.works = works.list;
        put(&keys.join(format!("{first:02x}.json")), &shard)?;
    }
    put(&out.join("names.json"), &names)?;

    let follower = |by: &&follows::Follower| Follower {
        person: short(&by.key),
        proof: by.proof,
        at: by.created_at,
    };
    let counted: Vec<Follower> = counted.iter().map(follower).collect();
    put(&out.join("followers.json"), &counted)?;

    put(
        &out.join("moderation.json"),
        &moderation(db, network, lists.cases).await?,
    )?;

    std::fs::create_dir_all(out.join("engagers"))?;
    let mut sizes = BTreeMap::new();
    for circle in &circles.lists {
        let id = circle.list.id();
        let engagers = circle.engagers.iter().map(|(key, acts)| Engager {
            person: short(key),
            engaged: engaged(acts),
            at: acts
                .iter()
                .map(|act| act.created_at)
                .max()
                .unwrap_or_default(),
        });
        if circle.engagers_halo.is_some() {
            let engagers: Vec<Engager> = engagers.collect();
            put(&out.join(format!("engagers/{id}.json")), &engagers)?;
        }
        for halo in circle.halos() {
            let followed = halo.most_followed().into_iter().map(|(key, by)| Followed {
                person: short(key),
                followers: by,
                engages: circle.engagers.contains_key(key),
            });
            write_halo(&out.join("halo"), halo, &followed.collect::<Vec<_>>())?;
        }
        let size = Sizes {
            engagers: circle.engagers.len(),
            halo: circle.halo.keys.len(),
            engagers_halo: circle.engagers_halo.as_ref().map(|halo| halo.keys.len()),
        };
        sizes.insert(id, size);
    }
    let around = Around {
        generated_at: Timestamp::now().as_secs(),
        halo_page: HALO_PAGE,
        lists: sizes,
    };
    files::replace(&out.join("around.json"), &serde_json::to_vec(&around)?)
}

async fn moderation<'a>(
    db: &NostrLmdb,
    network: &Network,
    cases: &'a Cases,
) -> Result<Moderation<'a>> {
    let mut people: BTreeSet<PublicKey> = cases.people.keys().copied().collect();
    for report in cases.people.values().flatten() {
        people.insert(report.by);
        people.extend(
            report
                .opinions
                .keys()
                .filter(|key| cases.names(network, key)),
        );
    }
    let mut keys = profiles(db, people).await?;
    // Only a person reported has a page here, with what they say about themselves.
    for person in &mut keys {
        person
            .about
            .take_if(|_| !cases.people.contains_key(&person.pubkey));
    }
    let positions: HashMap<PublicKey, usize> = keys
        .iter()
        .enumerate()
        .map(|(i, person)| (person.pubkey, i))
        .collect();

    let filed = |report: &'a Report| {
        let opinions = report.opinions.iter();
        let (named, others): (Vec<_>, Vec<_>) =
            opinions.partition(|(key, _)| cases.names(network, key));
        let voice = |(key, opinion): (&PublicKey, &'a Opinion)| Voice {
            by: positions[key],
            stance: opinion.stance,
            text: &opinion.text,
            proof: opinion.id,
            at: opinion.at.as_secs(),
        };
        let mut opinions: Vec<Voice> = named.into_iter().map(voice).collect();
        opinions.sort_by_key(|voice| voice.at);
        let mut outside = BTreeMap::new();
        for (_, opinion) in others {
            *outside.entry(opinion.stance).or_default() += 1;
        }
        let events = report.events.iter().map(|event| Signed {
            id: event.id,
            text: &event.text,
            note: event.note,
            at: event.at.as_secs(),
        });
        Filed {
            by: positions[&report.by],
            reason: report.reason.as_deref(),
            events: events.collect(),
            opinions,
            outside,
        }
    };
    let moderators = &cases.moderators;
    let cases = cases.people.iter().map(|(key, reports)| Case {
        key: positions[key],
        inside: network.contains(key),
        reports: reports.iter().map(filed).collect(),
    });
    let cases = cases.collect();
    Ok(Moderation {
        moderators,
        keys,
        cases,
    })
}

/// Writes the keys of a halo in one file to download, and who they are in pages.
fn write_halo(folder: &Path, halo: &Halo, followed: &[Followed]) -> Result<()> {
    let pages = folder.join(&halo.id);
    std::fs::create_dir_all(&pages)?;
    put(&folder.join(format!("{}.json", halo.id)), &halo.keys)?;
    let count = followed.len().div_ceil(HALO_PAGE);
    for (page, followed) in followed.chunks(HALO_PAGE).enumerate() {
        put(&pages.join(format!("{page}.json")), &followed)?;
    }
    // A halo that shrank leaves pages behind.
    for page in count.. {
        match std::fs::remove_file(pages.join(format!("{page}.json"))) {
            Err(e) if e.kind() == ErrorKind::NotFound => break,
            removed => removed?,
        }
    }
    Ok(())
}

/// Writes a file unless it says the same already: browsers keep what did not change.
fn put(path: &Path, data: &impl Serialize) -> Result<()> {
    let data = serde_json::to_vec(data)?;
    if std::fs::read(path).is_ok_and(|known| known == data) {
        return Ok(());
    }
    files::replace(path, &data)
}

fn neighbour<'a>(lists: &Lists<'a>, person: Person, works: &mut Works<'a>) -> Result<Neighbour> {
    let key = &person.pubkey;
    let (mut engaged_with, mut halos) = (BTreeMap::new(), BTreeMap::new());
    for circle in &lists.circles.lists {
        if let Some(acts) = circle.engagers.get(key) {
            let deeds = Deeds {
                engaged: engaged(acts),
                deeds: works.deeds(circle.list, acts, lists.indexes)?,
            };
            engaged_with.insert(circle.list.id(), deeds);
        }
        for halo in circle.halos() {
            if let Some(by) = halo.keys.get(key) {
                halos.insert(halo.id.clone(), *by);
            }
        }
    }

    let mut last: BTreeMap<PublicKey, &Answer> = BTreeMap::new();
    for answer in lists.circles.answers.get(key).into_iter().flatten() {
        let known = last.entry(answer.by).or_insert(answer);
        if known.created_at < answer.created_at {
            *known = answer;
        }
    }
    let answers = last.into_values().map(|answer| Reply {
        action: answer.action,
        by: answer.by,
        to: answer.to,
        proof: answer.proof,
        text: excerpt(&answer.text),
        at: answer.created_at.as_secs(),
    });

    // A key of the network that engages needs no one to vouch for it.
    let shown = !halos.is_empty() || !lists.network.contains(key);
    let start = |by: &follows::Follower| by.key.to_hex()[..KEY_START].to_owned();
    let by = || lists.followers.of(key).filter(|_| shown);
    Ok(Neighbour {
        network: by()
            .filter(|by| lists.network.hears(&by.key))
            .map(start)
            .collect(),
        engagers: by()
            .filter(|by| lists.queue.engagers.contains(&by.key))
            .map(start)
            .collect(),
        answers: answers.collect(),
        engaged: engaged_with,
        halos,
        person,
    })
}

fn engaged(acts: &[&Engagement]) -> Engaged {
    let mut counts = BTreeMap::new();
    for act in acts {
        *counts.entry(act.action).or_default() += 1;
    }
    let people: BTreeSet<PublicKey> = acts.iter().map(|act| act.work.public_key).collect();
    Engaged {
        counts,
        people: people.len(),
    }
}

/// The works that the people around the lists engaged with, each written once per file.
#[derive(Default)]
struct Works<'a> {
    rows: HashMap<&'a Coordinate, usize>,
    list: Vec<AroundWork>,
}

impl<'a> Works<'a> {
    /// The latest things that someone did with the works of a list.
    fn deeds(
        &mut self,
        list: List,
        acts: &[&'a Engagement],
        indexes: &[Index],
    ) -> Result<Vec<Deed>> {
        let mut latest = acts.to_vec();
        latest.sort_by_key(|act| std::cmp::Reverse(act.created_at));
        latest.truncate(DEEDS_SHOWN);

        let index = indexes.iter().find(|index| index.list == list);
        let mut deeds = Vec::new();
        for act in latest {
            let row = match self.rows.get(&act.work) {
                Some(row) => *row,
                None => {
                    let by = act.work.public_key;
                    let author = index.and_then(|index| index.authors.get(&by));
                    let work = author.and_then(|author| author.works.get(&act.work));
                    let title = work.and_then(|work| work.title.as_deref()).map(excerpt);
                    self.list.push(AroundWork {
                        by,
                        work: Work {
                            title: title.filter(|title| !title.is_empty()),
                            url: list.url(&act.work)?,
                            at: work.map_or(0, |work| work.created_at.as_secs()),
                        },
                    });
                    self.rows.insert(&act.work, self.list.len() - 1);
                    self.list.len() - 1
                }
            };
            deeds.push(Deed {
                action: act.action,
                work: row,
                proof: act.proof,
                text: excerpt(&act.text),
                at: act.created_at.as_secs(),
            });
        }
        Ok(deeds)
    }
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
        };
        let keys = visit.members.len() + visit.joined.len();
        (keys + visit.candidates > 0).then_some(visit)
    });

    let last = |key, step| journal.last(key, step).map(|entry| entry.at);
    let read = queue.members.iter().filter_map(|key| {
        let read = Read {
            activity: last(key, Step::Activity),
            follows: last(key, Step::Follows),
            relays: last(key, Step::Introduction),
        };
        Some((*positions.get(key)?, read))
    });
    let candidates = queue.engaged.iter().chain(queue.followed.keys());
    Ok(Log {
        generated_at: Timestamp::now().as_secs(),
        network: queue.members.len(),
        around: queue.around.difference(&queue.members).count(),
        growth: journal.growth(GROWTH_POINTS),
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
    })
}

async fn profiles(db: &NostrLmdb, people: BTreeSet<PublicKey>) -> Result<Vec<Person>> {
    let line = |text: Option<String>| text.map(|t| excerpt(&t)).filter(|t| !t.is_empty());
    let people: Vec<PublicKey> = people.into_iter().collect();
    let mut persons = Vec::new();
    for keys in people.chunks(store::PROFILES_AT_ONCE) {
        let mut metadata = store::profiles(db, keys).await?;
        persons.extend(keys.iter().map(|pubkey| {
            let profile = metadata.remove(pubkey).unwrap_or_default();
            Person {
                pubkey: *pubkey,
                name: line(profile.display_name).or(line(profile.name)),
                nip05: line(profile.nip05),
                about: line(profile.about),
                // The page only loads pictures over https.
                picture: profile
                    .picture
                    .filter(|url| url.starts_with("https://") && url.len() <= MAX_URL_CHARS),
            }
        }));
    }
    Ok(persons)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::cases::NAMESPACE;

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
            moderators: BTreeSet::new(),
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
            moderators: BTreeSet::new(),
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

    #[tokio::test]
    async fn shows_who_follows_and_answered_the_people_around_a_list() -> Result<()> {
        let path =
            std::env::temp_dir().join(format!("agate-test-{}", Keys::generate().public_key()));
        let db = NostrLmdb::open(&path).await?;
        let [seed, creator, reader, poster, listener] = std::array::from_fn(|_| Keys::generate());
        let key = |keys: &Keys| keys.public_key().to_hex();

        let theme = EventBuilder::new(List::Themes.kind(), "")
            .tag(Tag::identifier("dusk"))
            .finalize(&creator)?;
        let on = |event: &Event, by: &Keys| {
            let reaction = EventBuilder::new(Kind::Reaction, "+").tag(Tag::event(event.id));
            reaction.finalize(by)
        };
        let by_reader = on(&theme, &reader)?;
        let answer = on(&by_reader, &creator)?;
        let reported = Tag::parse(["p", &key(&poster), "spam"])?;
        let report = EventBuilder::new(Kind::Reporting, "")
            .tag(reported)
            .finalize(&seed)?;
        let opinion = |by: &Keys, says: &str, text: &str| -> Result<Event> {
            let label = EventBuilder::new(Kind::Label, text)
                .tag(Tag::parse(["l", says, NAMESPACE])?)
                .tag(Tag::event(report.id));
            Ok(label.finalize(by)?)
        };
        let by_creator_too = opinion(&creator, "unjustified", "They only disagree")?;
        let by_reader_too = opinion(&reader, "justified", "Buy my coin")?;
        let moderator = Keys::generate();
        let by_moderator = opinion(&moderator, "unsure", "The note is gone")?;
        let events = [&theme, &on(&theme, &seed)?, &by_reader, &answer];
        let moderation = [&report, &by_creator_too, &by_reader_too, &by_moderator];
        for event in events.into_iter().chain(moderation) {
            db.save_event(event).await?;
        }
        let following = |by: &Keys, followed: &Keys| {
            let list = EventBuilder::new(Kind::ContactList, "");
            list.tag(Tag::public_key(followed.public_key()))
                .finalize(by)
        };
        let follows = Follows::open(&path.join("follows"))?;
        let by_creator = following(&creator, &poster)?;
        follows.save(&by_creator)?;
        follows.save(&following(&reader, &listener)?)?;
        // Nothing says that the listener is worth anything: who they follow is no proof.
        follows.save(&following(&listener, &poster)?)?;

        let out = path.join("site");
        let rules = Rules {
            seeds: vec![seed.public_key()],
            exclusions: Exclusions::default(),
            min_engagers: 1,
            moderators: [moderator.public_key()].into(),
        };
        let journal = Journal::load(&path.join("journal.jsonl"))?;
        // Left by a halo that was larger.
        let stale = out.join("halo/themes/1.json");
        std::fs::create_dir_all(stale.parent().unwrap())?;
        std::fs::write(&stale, "[]")?;
        run(&db, &follows, &rules, &journal, &out).await?;
        assert!(!stale.exists());

        let read = |name: &str| -> Result<serde_json::Value> {
            let file = std::fs::read(out.join(format!("{name}.json")))?;
            Ok(serde_json::from_slice(&file)?)
        };
        let shard = |keys: &Keys| read(&format!("keys/{}", &key(keys)[..2]));
        let person = |keys: &Keys| -> Result<serde_json::Value> {
            let shard = shard(keys)?;
            let mut people = shard["people"].as_array().unwrap().iter();
            let person = people.find(|person| person["pubkey"] == key(keys));
            Ok(person.unwrap().clone())
        };

        let of_reader = person(&reader)?;
        assert_eq!(of_reader["answers"][0]["by"], key(&creator));
        assert_eq!(of_reader["answers"][0]["proof"], answer.id.to_hex());
        let engaged = &of_reader["engaged"]["themes"];
        assert_eq!(engaged["people"], 1);
        assert_eq!(engaged["deeds"][0]["proof"], by_reader.id.to_hex());
        let work = engaged["deeds"][0]["work"].as_u64().unwrap() as usize;
        assert_eq!(shard(&reader)?["works"][work]["by"], key(&creator));

        // Each halo says whose it is.
        let of_poster = person(&poster)?;
        assert_eq!(of_poster["halos"], json!({ "themes": 1 }));
        assert_eq!(of_poster["network"], json!([key(&creator)[..KEY_START]]));
        assert!(of_poster.get("engagers").is_none());
        let of_listener = person(&listener)?;
        assert_eq!(of_listener["halos"], json!({ "themes-engagers": 1 }));
        assert_eq!(of_listener["engagers"], json!([key(&reader)[..KEY_START]]));

        let followers = read("followers")?;
        let mut followers = followers.as_array().unwrap().iter();
        let creators = followers.find(|by| by["pubkey"] == key(&creator)).unwrap();
        assert_eq!(creators["proof"], by_creator.id.to_hex());
        assert!(!followers.any(|by| by["pubkey"] == key(&listener)));

        // Someone outside the network is counted, and their text is not published.
        let moderation = read("moderation")?;
        let case = &moderation["cases"][0];
        let name = |position: &serde_json::Value| {
            &moderation["keys"][position.as_u64().unwrap() as usize]["pubkey"]
        };
        assert_eq!(*name(&case["key"]), key(&poster));
        assert_eq!(case["inside"], false);
        let filed = &case["reports"][0];
        assert_eq!(*name(&filed["by"]), key(&seed));
        assert_eq!(filed["outside"], json!({ "justified": 1 }));
        let opinions = filed["opinions"].as_array().unwrap().iter();
        let opinions: BTreeMap<&str, &str> = opinions
            .map(|opinion| {
                let by = name(&opinion["by"]).as_str().unwrap();
                (by, opinion["text"].as_str().unwrap())
            })
            .collect();
        assert_eq!(
            opinions,
            BTreeMap::from([
                (key(&creator).as_str(), "They only disagree"),
                (key(&moderator).as_str(), "The note is gone"),
            ])
        );
        assert_eq!(moderation["moderators"], json!([key(&moderator)]));
        assert!(!moderation.to_string().contains("Buy my coin"));

        // The seed engages too, but it is part of the network.
        let journal = read("journal")?;
        assert_eq!(
            (&journal["network"], &journal["around"]),
            (&json!(2), &json!(3))
        );
        let sizes = read("around")?["lists"]["themes"].clone();
        assert_eq!(
            sizes,
            json!({ "engagers": 2, "halo": 1, "engagers_halo": 1 })
        );
        assert_eq!(read("engagers/themes")?.as_array().unwrap().len(), 2);
        assert_eq!(read("halo/themes")?, json!({ key(&poster): 1 }));
        assert_eq!(read("halo/themes/0")?[0]["pubkey"], key(&poster));
        assert_eq!(read("halo/themes-engagers/0")?[0]["pubkey"], key(&listener));
        assert_eq!(read("names")?.as_array().unwrap().len(), 4);

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }
}

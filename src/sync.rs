use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Duration;

use anyhow::Result;
use futures_util::future::join_all;
use futures_util::stream::{self, StreamExt};
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;

use crate::index::{Index, zap_request};
use crate::list::List;
use crate::outbox::{Plan, RelayLists};

const PAGE_SIZE: usize = 500;
const PAGE_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const COORDINATES_PER_REQUEST: usize = 100;
/// Bytes. Primal and damus answer nothing to a filter that holds a longer tag value.
const TAG_VALUE_LIMIT: usize = 255;
const AUTHORS_PER_REQUEST: usize = 200;
const REQUESTS_PER_RELAY: usize = 8;
const RELAYS_AT_ONCE: usize = 16;
/// Each round follows what the one before found: new keys, then the works they point at.
const OUTBOX_ROUNDS: usize = 4;

fn engagement_filters() -> Vec<(&'static str, Filter)> {
    let kinds = List::ALL.map(List::kind);
    let k = kinds.map(|kind| kind.as_u16().to_string());
    vec![
        ("works", Filter::new().kinds(kinds)),
        (
            "comments",
            Filter::new()
                .kind(Kind::Comment)
                .custom_tags(SingleLetterTag::UPPERCASE_K, k.clone()),
        ),
        (
            "reactions",
            Filter::new()
                .kind(Kind::Reaction)
                .custom_tags(SingleLetterTag::LOWERCASE_K, k),
        ),
    ]
}

/// The works to name in each request. Those with an address too long for some relays
/// go together, so that they cannot void the request of the others.
fn batches<'a>(works: impl IntoIterator<Item = &'a Coordinate>) -> Vec<Vec<&'a Coordinate>> {
    let (long, short): (Vec<_>, Vec<_>) = works
        .into_iter()
        .partition(|work| work.to_string().len() > TAG_VALUE_LIMIT);
    [short, long]
        .iter()
        .flat_map(|works| works.chunks(COORDINATES_PER_REQUEST))
        .map(<[_]>::to_vec)
        .collect()
}

/// Zap receipts and kind:1 replies carry no `k` tag, so they are asked for by work.
fn untagged(works: &[&Coordinate]) -> Filter {
    Filter::new()
        .kinds([Kind::TextNote, Kind::ZapReceipt])
        .coordinates(works.iter().copied())
}

/// What the read relays of an author hold about its works. A comment names its root in `A`.
fn inbox_filters(works: &[&Coordinate]) -> [Filter; 2] {
    let addresses = works.iter().map(|work| work.to_string());
    [
        Filter::new()
            .kinds([Kind::TextNote, Kind::Reaction, Kind::ZapReceipt])
            .coordinates(works.iter().copied()),
        Filter::new()
            .kind(Kind::Comment)
            .custom_tags(SingleLetterTag::UPPERCASE_A, addresses),
    ]
}

pub async fn run(
    db: &NostrLmdb,
    relays: &[RelayUrl],
    outbox: bool,
    days: Option<u64>,
    profiles_only: bool,
) -> Result<()> {
    // The client keeps its default in-memory store: with LMDB plugged in it would
    // hide replaced events, and the pagination cursor needs to see every event.
    let client = &Client::default();
    for relay in relays {
        client.add_relay(relay).await?;
    }
    client.connect().and_wait(CONNECT_TIMEOUT).await;
    let visits = Visits {
        client,
        db,
        unreachable: RefCell::default(),
    };

    if !profiles_only {
        let since = days.map(|d| Timestamp::now() - Duration::from_secs(d * 86_400));
        let bounded = |filter: Filter| match since {
            Some(since) => filter.since(since),
            None => filter,
        };

        let mut tasks = Vec::new();
        for relay in relays {
            for (name, filter) in engagement_filters() {
                let filter = bounded(filter);
                tasks.push(async move {
                    let (count, _) = download(client, db, relay, name, filter, true).await;
                    eprintln!("{relay} {name}: done, {count} events");
                });
            }
        }
        join_all(tasks).await;

        let (mut followed, mut asked) = (BTreeSet::new(), BTreeSet::new());
        for _ in 0..if outbox { OUTBOX_ROUNDS } else { 1 } {
            let mut lists = RelayLists::default();
            let mut new_people = Vec::new();
            if outbox {
                new_people.extend(people(db).await?);
                new_people.retain(|key| followed.insert(*key));
                let filters = new_people
                    .chunks(AUTHORS_PER_REQUEST)
                    .map(|batch| {
                        Filter::new()
                            .kind(Kind::RelayList)
                            .authors(batch.iter().copied())
                    })
                    .collect();
                download_all(client, db, relays, "relay lists", filters).await;
                lists = RelayLists::load(db).await?;

                let plan = Plan::new(&lists.write, &new_people, relays);
                let filters = |keys: &[PublicKey]| {
                    keys.chunks(AUTHORS_PER_REQUEST)
                        .flat_map(|batch| {
                            let by_them = |(_, filter): (_, Filter)| {
                                bounded(filter.authors(batch.iter().copied()))
                            };
                            engagement_filters().into_iter().map(by_them)
                        })
                        .collect()
                };
                visits.spread("outbox", plan, filters).await;
            }

            let mut new_works: BTreeMap<PublicKey, Vec<Coordinate>> = BTreeMap::new();
            for work in works(db).await? {
                if asked.insert(work.clone()) {
                    new_works.entry(work.public_key).or_default().push(work);
                }
            }
            if new_people.is_empty() && new_works.is_empty() {
                break;
            }

            let filters = batches(new_works.values().flatten())
                .iter()
                .map(|batch| bounded(untagged(batch)))
                .collect();
            download_all(client, db, relays, "replies and zaps", filters).await;

            if outbox {
                let plan = Plan::new(&lists.read, new_works.keys(), relays);
                let filters = |authors: &[PublicKey]| {
                    batches(authors.iter().flat_map(|key| &new_works[key]))
                        .iter()
                        .flat_map(|batch| inbox_filters(batch))
                        .map(bounded)
                        .collect()
                };
                visits.spread("inbox", plan, filters).await;
            }
        }
    }

    let indexes = Index::all(db).await?;
    let people: Vec<PublicKey> = indexes
        .iter()
        .flat_map(|index| &index.authors)
        .flat_map(|(pubkey, author)| {
            let mut engagers = author.engagers();
            engagers.append(&mut author.own_group());
            let author = (!engagers.is_empty()).then_some(*pubkey);
            engagers.into_iter().chain(author)
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let filters = people
        .chunks(AUTHORS_PER_REQUEST)
        .map(|batch| {
            Filter::new()
                .kind(Kind::Metadata)
                .authors(batch.iter().copied())
        })
        .collect();
    download_all(client, db, relays, "profiles", filters).await;
    if outbox {
        let lists = RelayLists::load(db).await?;
        let plan = Plan::new(&lists.write, &people, relays);
        let filters = |keys: &[PublicKey]| {
            keys.chunks(AUTHORS_PER_REQUEST)
                .map(|batch| {
                    Filter::new()
                        .kind(Kind::Metadata)
                        .authors(batch.iter().copied())
                })
                .collect()
        };
        visits.spread("profiles", plan, filters).await;
    }

    client.shutdown().await;
    Ok(())
}

/// The keys to follow to their own relays: the authors of the stored works, whoever engaged
/// with one, and the authors that the engagement names while their work is yet to be found.
async fn people(db: &NostrLmdb) -> Result<BTreeSet<PublicKey>> {
    let kinds = List::ALL.map(List::kind);
    let works = db.query(Filter::new().kinds(kinds)).await?;
    let mut people: BTreeSet<PublicKey> = works.iter().map(|work| work.pubkey).collect();

    let engagement = [
        Kind::Comment,
        Kind::TextNote,
        Kind::Reaction,
        Kind::ZapReceipt,
    ];
    for event in db.query(Filter::new().kinds(engagement)).await? {
        if event.kind == Kind::ZapReceipt {
            people.extend(zap_request(&event).map(|request| request.pubkey));
        } else {
            people.insert(event.pubkey);
        }
        let named = event
            .tags
            .iter()
            .filter(|tag| ["a", "A"].contains(&tag.kind()))
            .filter_map(|tag| Coordinate::from_kpi_format(tag.content()?).ok())
            .filter(|work| kinds.contains(&work.kind));
        people.extend(named.map(|work| work.public_key));
    }
    Ok(people)
}

/// The stored works that others can engage with by address.
async fn works(db: &NostrLmdb) -> Result<Vec<Coordinate>> {
    let lists = List::ALL
        .into_iter()
        .filter(|list| *list != List::Reporters);
    let works = db.query(Filter::new().kinds(lists.map(List::kind))).await?;
    Ok(works
        .into_iter()
        .filter_map(|work| {
            let identifier = work.tags.identifier()?;
            Some(Coordinate::new(work.kind, work.pubkey).identifier(identifier))
        })
        .collect())
}

/// Short visits to the relays found in relay lists.
struct Visits<'a> {
    client: &'a Client,
    db: &'a NostrLmdb,
    /// Relays that did not answer: they are not tried again.
    unreachable: RefCell<HashSet<RelayUrl>>,
}

impl Visits<'_> {
    /// Asks each relay of the plan about the keys that still need an answer, a few relays at a time.
    async fn spread(
        &self,
        name: &str,
        mut plan: Plan,
        filters: impl Fn(&[PublicKey]) -> Vec<Filter>,
    ) {
        let relays = std::mem::take(&mut plan.relays);
        let (plan, filters) = (&RefCell::new(plan), &filters);
        let mut visits = stream::iter(&relays)
            .map(|(relay, keys)| async move {
                if self.unreachable.borrow().contains(relay) {
                    return None;
                }
                let pending = plan.borrow().pending(keys);
                if pending.is_empty() {
                    return None;
                }
                let count = self.visit(relay, name, filters(&pending)).await;
                match count {
                    Some(count) => {
                        plan.borrow_mut().answered(&pending);
                        if count > 0 {
                            eprintln!("{relay} {name}: done, {count} events");
                        }
                    }
                    None => {
                        self.unreachable.borrow_mut().insert(relay.clone());
                    }
                }
                Some(count.is_some())
            })
            .buffer_unordered(RELAYS_AT_ONCE);

        let (mut answered, mut silent) = (0, 0);
        while let Some(visit) = visits.next().await {
            match visit {
                Some(true) => answered += 1,
                Some(false) => silent += 1,
                None => {}
            }
        }
        eprintln!("{name}: {answered} relays answered, {silent} did not");
    }

    /// Stays connected for the time of these requests. `None` when the relay did not answer them all.
    async fn visit(&self, relay: &RelayUrl, name: &str, filters: Vec<Filter>) -> Option<usize> {
        // Anyone can put a relay in a list: it only gets to store what was asked for.
        let relay_added = self.client.add_relay(relay).reconnect(false);
        relay_added.verify_subscriptions(true).await.ok()?;
        let count = async {
            let connection = self.client.try_connect_relay(relay, CONNECT_TIMEOUT);
            connection.await.ok()?;

            let mut requests = stream::iter(filters)
                .map(|filter| download(self.client, self.db, relay, name, filter, false))
                .buffer_unordered(REQUESTS_PER_RELAY);
            let mut count = 0;
            while let Some((events, complete)) = requests.next().await {
                if !complete {
                    return None;
                }
                count += events;
            }
            Some(count)
        };
        let count = count.await;
        let _ = self.client.remove_relay(relay).force().await;
        count
    }
}

/// Runs every filter against every relay, a few requests at a time per relay.
async fn download_all(
    client: &Client,
    db: &NostrLmdb,
    relays: &[RelayUrl],
    name: &str,
    filters: Vec<Filter>,
) {
    let filters = &filters;
    join_all(relays.iter().map(|relay| async move {
        let mut requests = stream::iter(filters)
            .map(|filter| download(client, db, relay, name, filter.clone(), false))
            .buffer_unordered(REQUESTS_PER_RELAY);

        let (mut done, mut count) = (0, 0);
        while let Some((events, _)) = requests.next().await {
            done += 1;
            count += events;
            if done % 50 == 0 {
                let total = filters.len();
                eprintln!("{relay} {name}: {done}/{total} requests, {count} events");
            }
        }
        eprintln!("{relay} {name}: done, {count} events");
    }))
    .await;
}

/// Pages back through what a relay has for a filter. Returns how many events came, and
/// whether the relay answered every page.
async fn download(
    client: &Client,
    db: &NostrLmdb,
    relay: &RelayUrl,
    name: &str,
    filter: Filter,
    progress: bool,
) -> (usize, bool) {
    let mut until: Option<Timestamp> = None;
    let mut seen: HashSet<EventId> = HashSet::new();

    let complete = loop {
        let mut page = filter.clone().limit(PAGE_SIZE);
        if let Some(until) = until {
            page = page.until(until);
        }

        let events = match client
            .fetch_events(HashMap::from([(relay, page)]))
            .timeout(PAGE_TIMEOUT)
            .await
        {
            Ok(events) => events,
            Err(e) => {
                eprintln!("{relay} {name}: request failed: {e}");
                break false;
            }
        };

        let mut fresh = 0;
        for event in events {
            until = Some(until.map_or(event.created_at, |u| u.min(event.created_at)));
            if !seen.insert(event.id) {
                continue;
            }
            fresh += 1;
            if let Err(e) = db.save_event(&event).await {
                eprintln!("{relay} {name}: could not store {}: {e}", event.id);
            }
        }

        // `until` is inclusive, so the last page always repeats its oldest events.
        if fresh == 0 {
            break true;
        }
        if progress {
            eprintln!("{relay} {name}: {} events", seen.len());
        }
    };

    (seen.len(), complete)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_works_with_a_long_address_out_of_the_requests_of_the_others() {
        let author = Keys::generate().public_key();
        let work = |identifier: String| {
            Coordinate::new(Kind::LongFormTextNote, author).identifier(identifier)
        };
        // "30023:" and the key take 71 bytes of the address.
        let fits = work("x".repeat(TAG_VALUE_LIMIT - 71));
        let long = work("x".repeat(TAG_VALUE_LIMIT - 70));
        let mut works: Vec<Coordinate> = (0..COORDINATES_PER_REQUEST)
            .map(|n| work(n.to_string()))
            .collect();
        works.insert(3, long.clone());
        works.push(fits.clone());

        let batches = batches(&works);
        let sizes: Vec<usize> = batches.iter().map(Vec::len).collect();
        assert_eq!(sizes, [COORDINATES_PER_REQUEST, 1, 1]);
        assert_eq!(batches[1], [&fits]);
        assert_eq!(batches[2], [&long]);
    }
}

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::future::try_join_all;
use futures_util::stream::{self, StreamExt};
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;
use serde::{Deserialize, Serialize};

use crate::files;
use crate::index::{Index, zap_request};
use crate::list::List;
use crate::outbox::{Plan, RelayLists};
use crate::store::scan;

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
/// A relay of the command line that failed this many requests is left alone for the rest of the run.
const FAILURES_ALLOWED: usize = 3;
/// An event can reach a relay long after its `created_at`, so what the last sync covered
/// is asked again from this long before it.
const MARGIN: Duration = Duration::from_secs(86_400);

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
fn untagged(works: &[&Coordinate]) -> Vec<Filter> {
    let replies_and_zaps = Filter::new().kinds([Kind::TextNote, Kind::ZapReceipt]);
    vec![replies_and_zaps.coordinates(works.iter().copied())]
}

/// What the read relays of an author hold about its works. A comment names its root in `A`.
fn inbox_filters(works: &[&Coordinate]) -> Vec<Filter> {
    let addresses = works.iter().map(|work| work.to_string());
    vec![
        Filter::new()
            .kinds([Kind::TextNote, Kind::Reaction, Kind::ZapReceipt])
            .coordinates(works.iter().copied()),
        Filter::new()
            .kind(Kind::Comment)
            .custom_tags(SingleLetterTag::UPPERCASE_A, addresses),
    ]
}

/// Whether some relays refuse the filter outright, which says nothing of what they hold.
fn too_long_for_some(filter: &Filter) -> bool {
    let mut values = filter.generic_tags.values().flatten();
    values.any(|value| value.len() > TAG_VALUE_LIMIT)
}

fn bounded(filter: Filter, since: Option<Timestamp>) -> Filter {
    match since {
        Some(since) => filter.since(since),
        None => filter,
    }
}

/// What the syncs that finished covered, so that the next one only asks for what came since.
#[derive(Default, Serialize, Deserialize)]
struct State {
    /// How far back the last sync went for what it met for the first time. `None` is all of history.
    floor: Option<Timestamp>,
    /// Whether the last sync followed relay lists.
    outbox: bool,
    /// When the last sync started.
    synced_at: Option<Timestamp>,
    /// Per relay of the command line, when the last sync that it answered in full started.
    relays: BTreeMap<RelayUrl, Timestamp>,
    /// Keys that were followed to their own relays.
    followed: BTreeSet<PublicKey>,
    /// Keys whose works were asked about.
    authors: BTreeSet<PublicKey>,
}

impl State {
    fn load(path: &Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(json) => serde_json::from_slice(&json)
                .with_context(|| format!("{} is damaged: run with --full", path.display())),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Whether a sync that goes back to `history` can build on this one.
    fn covers(&self, history: Option<Timestamp>, outbox: bool) -> bool {
        let far_enough = match (self.floor, history) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(floor), Some(history)) => floor <= history,
        };
        self.synced_at.is_none() || far_enough && (self.outbox || !outbox)
    }
}

pub async fn run(
    db: &NostrLmdb,
    state: &Path,
    relays: &[RelayUrl],
    outbox: bool,
    days: Option<u64>,
    full: bool,
    profiles_only: bool,
) -> Result<()> {
    let started = Timestamp::now();
    let history = days.map(|d| started - Duration::from_secs(d * 86_400));
    let mut previous = match full {
        true => State::default(),
        false => State::load(state)?,
    };
    if !previous.covers(history, outbox) {
        eprintln!("this sync reaches further than the last one: everything is asked again");
        previous = State::default();
    }

    // The client keeps its default in-memory store: with LMDB plugged in it would
    // hide replaced events, and the pagination cursor needs to see every event.
    let client = &Client::default();
    for relay in relays {
        client.add_relay(relay).await?;
    }
    client.connect().and_wait(CONNECT_TIMEOUT).await;
    let run = &Run {
        client,
        db,
        relays,
        history,
        previous: &previous,
        failures: RefCell::default(),
        unreachable: RefCell::default(),
    };

    if !profiles_only {
        let everything = relays.iter().flat_map(|relay| {
            let since = run.since(relay, run.history, true);
            engagement_filters()
                .into_iter()
                .map(move |(name, filter)| async move {
                    let (count, complete) =
                        run.ask(relay, name, bounded(filter, since), true).await?;
                    if complete {
                        eprintln!("{relay} {name}: done, {count} events");
                    }
                    anyhow::Ok(())
                })
        });
        try_join_all(everything).await?;

        let (mut followed, mut asked) = (BTreeSet::new(), BTreeSet::new());
        let mut reached = previous.followed.clone();
        for _ in 0..if outbox { OUTBOX_ROUNDS } else { 1 } {
            let mut lists = RelayLists::default();
            let mut new_people = Vec::new();
            if outbox {
                new_people.extend(people(db).await?);
                new_people.retain(|key| followed.insert(*key));
                // A relay list is replaced, not added to: the one in use can be of any age.
                let relay_lists = || vec![Filter::new().kind(Kind::RelayList)];
                let filters =
                    |relay: &RelayUrl| run.by_authors(relay, &new_people, None, relay_lists);
                run.ask_all("relay lists", filters).await?;
                lists = RelayLists::load(db).await?;

                let plan = Plan::new(&lists.write, &new_people, relays);
                let theirs = || engagement_filters().into_iter().map(|(_, f)| f).collect();
                let filters = |relay: &RelayUrl, keys: &[PublicKey]| {
                    run.by_authors(relay, keys, run.history, theirs)
                };
                let plan = run.spread("outbox", plan, filters).await?;
                // A key whose relays all stayed silent gets its history asked for again.
                reached.extend(new_people.iter().filter(|key| plan.reached(key)));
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

            let filters = |relay: &RelayUrl| {
                run.by_works(relay, new_works.values().flatten().collect(), untagged)
            };
            run.ask_all("replies and zaps", filters).await?;

            if outbox {
                let plan = Plan::new(&lists.read, new_works.keys(), relays);
                let filters = |relay: &RelayUrl, authors: &[PublicKey]| {
                    let works = authors.iter().flat_map(|key| &new_works[key]).collect();
                    run.by_works(relay, works, inbox_filters)
                };
                run.spread("inbox", plan, filters).await?;
            }
        }

        let mut covered = State {
            floor: history,
            outbox,
            synced_at: Some(started),
            relays: previous.relays.clone(),
            followed: reached,
            authors: previous.authors.clone(),
        };
        covered
            .authors
            .extend(asked.iter().map(|work| work.public_key));
        let failures = run.failures.borrow();
        let answered = relays.iter().filter(|relay| !failures.contains_key(relay));
        covered
            .relays
            .extend(answered.map(|relay| (relay.clone(), started)));
        files::replace(state, &serde_json::to_vec(&covered)?)?;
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
    let profiles = |keys: &[PublicKey]| -> Vec<Filter> {
        keys.chunks(AUTHORS_PER_REQUEST)
            .map(|batch| {
                Filter::new()
                    .kind(Kind::Metadata)
                    .authors(batch.iter().copied())
            })
            .collect()
    };
    run.ask_all("profiles", |_| profiles(&people)).await?;
    if outbox {
        let lists = RelayLists::load(db).await?;
        let plan = Plan::new(&lists.write, &people, relays);
        run.spread("profiles", plan, |_, keys| profiles(keys))
            .await?;
    }

    client.shutdown().await;
    Ok(())
}

/// Deletes the works and the engagement older than `days`, which leaves the store as a first
/// `sync --days` would fill it.
pub async fn prune(db: &NostrLmdb, state: &Path, days: u64) -> Result<()> {
    let cutoff = Timestamp::now() - Duration::from_secs(days * 86_400);
    // Profiles and relay lists stay: the one in use can be of any age.
    let engagement = [
        Kind::Comment,
        Kind::TextNote,
        Kind::Reaction,
        Kind::ZapReceipt,
    ];
    let mut deleted = 0;
    for kind in List::ALL.map(List::kind).into_iter().chain(engagement) {
        let old = Filter::new().kind(kind).until(cutoff);
        deleted += db.count(old.clone()).await?;
        db.delete(old).await?;
    }

    // A later sync that reaches further back has to ask for all of it again.
    let mut covered = State::load(state)?;
    if covered.synced_at.is_some() && covered.floor.is_none_or(|floor| floor < cutoff) {
        covered.floor = Some(cutoff);
        files::replace(state, &serde_json::to_vec(&covered)?)?;
    }
    eprintln!("{deleted} events deleted");
    Ok(())
}

/// The keys to follow to their own relays: the authors of the stored works, whoever engaged
/// with one, and the authors that the engagement names while their work is yet to be found.
async fn people(db: &NostrLmdb) -> Result<BTreeSet<PublicKey>> {
    let kinds = List::ALL.map(List::kind);
    let mut people = BTreeSet::new();
    for kind in kinds {
        let author = |work: Event| {
            people.insert(work.pubkey);
        };
        scan(db, Filter::new().kind(kind), author).await?;
    }

    let engagement = [
        Kind::Comment,
        Kind::TextNote,
        Kind::Reaction,
        Kind::ZapReceipt,
    ];
    for kind in engagement {
        let engaged = |event: Event| {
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
        };
        scan(db, Filter::new().kind(kind), engaged).await?;
    }
    Ok(people)
}

/// The stored works that others can engage with by address.
async fn works(db: &NostrLmdb) -> Result<Vec<Coordinate>> {
    let lists = List::ALL
        .into_iter()
        .filter(|list| *list != List::Reporters);
    let mut works = Vec::new();
    for kind in lists.map(List::kind) {
        let address = |work: Event| {
            let identifier = work.tags.identifier();
            works.extend(identifier.map(|d| Coordinate::new(kind, work.pubkey).identifier(d)));
        };
        scan(db, Filter::new().kind(kind), address).await?;
    }
    Ok(works)
}

struct Run<'a> {
    client: &'a Client,
    db: &'a NostrLmdb,
    /// The relays of the command line, asked about everything.
    relays: &'a [RelayUrl],
    /// How far back to go for what is met for the first time. `None` is all of history.
    history: Option<Timestamp>,
    previous: &'a State,
    /// Failed requests per relay of the command line.
    failures: RefCell<HashMap<RelayUrl, usize>>,
    /// Relays found in relay lists that did not answer: they are not tried again.
    unreachable: RefCell<HashSet<RelayUrl>>,
}

impl Run<'_> {
    /// How far back to ask `relay`: to `history` for what is new, and to the last sync for
    /// what that sync `covered`.
    fn since(
        &self,
        relay: &RelayUrl,
        history: Option<Timestamp>,
        covered: bool,
    ) -> Option<Timestamp> {
        let last = match self.relays.contains(relay) {
            true => self.previous.relays.get(relay).copied(),
            false => self.previous.synced_at,
        };
        match last {
            Some(last) if covered => {
                let recent = last - MARGIN;
                Some(history.map_or(recent, |history| history.max(recent)))
            }
            _ => history,
        }
    }

    /// Splits `items` by how far back `relay` is asked about them.
    fn split<T>(
        &self,
        relay: &RelayUrl,
        items: Vec<T>,
        history: Option<Timestamp>,
        covered: impl Fn(&T) -> bool,
    ) -> [(Option<Timestamp>, Vec<T>); 2] {
        let recent = self.since(relay, history, true);
        if recent == history {
            return [(history, items), (history, Vec::new())];
        }
        let (old, new) = items.into_iter().partition(covered);
        [(recent, old), (history, new)]
    }

    /// `filters` for each batch of `keys`, back to `history`, or only to the last sync for
    /// the keys that it followed.
    fn by_authors(
        &self,
        relay: &RelayUrl,
        keys: &[PublicKey],
        history: Option<Timestamp>,
        filters: impl Fn() -> Vec<Filter>,
    ) -> Vec<Filter> {
        let followed = |key: &PublicKey| self.previous.followed.contains(key);
        let mut requests = Vec::new();
        for (since, keys) in self.split(relay, keys.to_vec(), history, followed) {
            for batch in keys.chunks(AUTHORS_PER_REQUEST) {
                let by_them =
                    |filter: Filter| bounded(filter.authors(batch.iter().copied()), since);
                requests.extend(filters().into_iter().map(by_them));
            }
        }
        requests
    }

    /// `filters` for each batch of `works`, asking only for what is new about the works of
    /// the authors that the last sync asked about.
    fn by_works(
        &self,
        relay: &RelayUrl,
        works: Vec<&Coordinate>,
        filters: impl Fn(&[&Coordinate]) -> Vec<Filter>,
    ) -> Vec<Filter> {
        let asked = |work: &&Coordinate| self.previous.authors.contains(&work.public_key);
        let mut requests = Vec::new();
        for (since, works) in self.split(relay, works, self.history, asked) {
            for batch in batches(works) {
                let about_them = filters(&batch).into_iter();
                requests.extend(about_them.map(|filter| bounded(filter, since)));
            }
        }
        requests
    }

    /// Asks a relay of the command line, unless it failed too often. Returns how many events
    /// came and whether it answered to the end, and fails once every relay failed too often.
    async fn ask(
        &self,
        relay: &RelayUrl,
        name: &str,
        filter: Filter,
        progress: bool,
    ) -> Result<(usize, bool)> {
        if self.left_alone(relay) {
            return Ok((0, false));
        }
        let expected = too_long_for_some(&filter);
        let (count, complete) = self.download(relay, name, filter, progress).await?;
        if !complete && !expected {
            let failed = {
                let mut failures = self.failures.borrow_mut();
                let failed = failures.entry(relay.clone()).or_default();
                *failed += 1;
                *failed
            };
            if failed == FAILURES_ALLOWED {
                eprintln!("{relay}: {failed} requests failed, left alone until the next sync");
            }
            if self.relays.iter().all(|relay| self.left_alone(relay)) {
                bail!("none of the relays answers");
            }
        }
        Ok((count, complete))
    }

    fn left_alone(&self, relay: &RelayUrl) -> bool {
        let failures = self.failures.borrow();
        failures.get(relay).is_some_and(|n| *n >= FAILURES_ALLOWED)
    }

    /// Runs the filters made for each relay of the command line, a few requests at a time per relay.
    async fn ask_all(&self, name: &str, filters: impl Fn(&RelayUrl) -> Vec<Filter>) -> Result<()> {
        let filters = &filters;
        let relays = self.relays.iter().filter(|relay| !self.left_alone(relay));
        let per_relay = relays.map(|relay| async move {
            let filters = filters(relay);
            let total = filters.len();
            let mut requests = stream::iter(filters)
                .map(|filter| self.ask(relay, name, filter, false))
                .buffer_unordered(REQUESTS_PER_RELAY);

            let (mut done, mut count) = (0, 0);
            while let Some(request) = requests.next().await {
                done += 1;
                count += request?.0;
                if done % 50 == 0 {
                    eprintln!("{relay} {name}: {done}/{total} requests, {count} events");
                }
            }
            if !self.left_alone(relay) {
                eprintln!("{relay} {name}: done, {count} events");
            }
            anyhow::Ok(())
        });
        try_join_all(per_relay).await?;
        Ok(())
    }

    /// Asks each relay of the plan about the keys that still need an answer, a few relays at a time.
    async fn spread(
        &self,
        name: &str,
        mut plan: Plan,
        filters: impl Fn(&RelayUrl, &[PublicKey]) -> Vec<Filter>,
    ) -> Result<Plan> {
        let relays = std::mem::take(&mut plan.relays);
        let shared = RefCell::new(plan);
        let (plan, filters) = (&shared, &filters);
        let mut visits = stream::iter(&relays)
            .map(|(relay, keys)| async move {
                if self.unreachable.borrow().contains(relay) {
                    return Ok(None);
                }
                let pending = plan.borrow().pending(keys);
                if pending.is_empty() {
                    return Ok(None);
                }
                let count = self.visit(relay, name, filters(relay, &pending)).await?;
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
                anyhow::Ok(Some(count.is_some()))
            })
            .buffer_unordered(RELAYS_AT_ONCE);

        let (mut answered, mut silent) = (0, 0);
        while let Some(visit) = visits.next().await {
            match visit? {
                Some(true) => answered += 1,
                Some(false) => silent += 1,
                None => {}
            }
        }
        eprintln!("{name}: {answered} relays answered, {silent} did not");
        drop(visits);
        Ok(shared.into_inner())
    }

    /// Stays connected for the time of these requests. `None` when the relay did not answer them all.
    async fn visit(
        &self,
        relay: &RelayUrl,
        name: &str,
        filters: Vec<Filter>,
    ) -> Result<Option<usize>> {
        // Anyone can put a relay in a list: it only gets to store what was asked for.
        let relay_added = self.client.add_relay(relay).reconnect(false);
        if relay_added.verify_subscriptions(true).await.is_err() {
            return Ok(None);
        }
        let count = async {
            let connection = self.client.try_connect_relay(relay, CONNECT_TIMEOUT);
            if connection.await.is_err() {
                return Ok(None);
            }

            let mut requests = stream::iter(filters)
                .map(|filter| async move {
                    let expected = too_long_for_some(&filter);
                    let (events, complete) = self.download(relay, name, filter, false).await?;
                    anyhow::Ok((events, complete || expected))
                })
                .buffer_unordered(REQUESTS_PER_RELAY);
            let mut count = 0;
            while let Some(request) = requests.next().await {
                let (events, complete) = request?;
                if !complete {
                    return Ok(None);
                }
                count += events;
            }
            anyhow::Ok(Some(count))
        };
        let count = count.await;
        let _ = self.client.remove_relay(relay).force().await;
        count
    }

    /// Pages back through what a relay has for a filter. Returns how many events came, and
    /// whether the relay answered every page. Fails when the store does.
    async fn download(
        &self,
        relay: &RelayUrl,
        name: &str,
        filter: Filter,
        progress: bool,
    ) -> Result<(usize, bool)> {
        let mut until: Option<Timestamp> = None;
        let mut seen: HashSet<EventId> = HashSet::new();

        let complete = loop {
            let mut page = filter.clone().limit(PAGE_SIZE);
            if let Some(until) = until {
                page = page.until(until);
            }

            let (events, answered) = self.page(relay, name, page).await;
            let mut fresh = 0;
            for event in events {
                until = Some(until.map_or(event.created_at, |u| u.min(event.created_at)));
                if !seen.insert(event.id) {
                    continue;
                }
                fresh += 1;
                let stored = self.db.save_event(&event).await;
                stored.with_context(|| format!("could not store {}", event.id))?;
            }

            // `until` is inclusive, so the last page always repeats its oldest events.
            if fresh == 0 {
                break answered;
            }
            if progress {
                eprintln!("{relay} {name}: {} events", seen.len());
            }
        };

        Ok((seen.len(), complete))
    }

    /// What came of one request, and whether the relay answered it to the end. `fetch_events`
    /// would hide a relay that refuses, goes silent or is not connected behind an empty answer.
    async fn page(&self, relay: &RelayUrl, name: &str, filter: Filter) -> (Vec<Event>, bool) {
        let mut events = Vec::new();
        let answer = async {
            let request = HashMap::from([(relay, filter)]);
            let mut stream = self.client.stream_events(request).await?;
            while let Some((_, event)) = stream.next().await {
                events.push(event?);
            }
            // A connection that drops ends the stream the way the end of the answer does.
            let connection = self.client.relay(relay).await?;
            if !connection.is_some_and(|relay| relay.status().is_connected()) {
                bail!("the connection was lost");
            }
            anyhow::Ok(())
        };
        let failure = match tokio::time::timeout(PAGE_TIMEOUT, answer).await {
            Ok(Ok(())) => return (events, true),
            Ok(Err(e)) => e.to_string(),
            Err(_) => "no answer in time".to_owned(),
        };
        eprintln!("{relay} {name}: request failed: {failure}");
        (events, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> Timestamp {
        Timestamp::from_secs(seconds)
    }

    async fn temporary_store() -> Result<(std::path::PathBuf, NostrLmdb)> {
        let path =
            std::env::temp_dir().join(format!("agate-test-{}", Keys::generate().public_key()));
        let db = NostrLmdb::open(&path).await?;
        Ok((path, db))
    }

    #[tokio::test]
    async fn asks_only_for_what_came_since_the_last_sync_about_the_keys_it_followed() -> Result<()>
    {
        let (path, db) = temporary_store().await?;
        let [ann, bob] = std::array::from_fn(|_| Keys::generate().public_key());
        let url = |relay: &str| RelayUrl::parse(relay).unwrap();
        let [answered, failed, listed] =
            ["answered", "failed", "listed"].map(|name| url(&format!("wss://{name}.example")));
        let day = MARGIN.as_secs();

        let previous = State {
            synced_at: Some(at(10 * day)),
            relays: BTreeMap::from([
                (answered.clone(), at(10 * day)),
                (failed.clone(), at(6 * day)),
            ]),
            followed: BTreeSet::from([ann]),
            ..State::default()
        };
        let run = Run {
            client: &Client::default(),
            db: &db,
            relays: &[answered.clone(), failed.clone(), url("wss://added.example")],
            history: Some(at(2 * day)),
            previous: &previous,
            failures: RefCell::default(),
            unreachable: RefCell::default(),
        };
        let asked = |relay: &RelayUrl, history| -> Vec<(Vec<PublicKey>, Option<Timestamp>)> {
            let notes = || vec![Filter::new().kind(Kind::TextNote)];
            let filters = run.by_authors(relay, &[ann, bob], history, notes);
            let authors = |filter: &Filter| filter.authors.clone().unwrap().into_iter().collect();
            filters.iter().map(|f| (authors(f), f.since)).collect()
        };
        let both = {
            let mut both = vec![ann, bob];
            both.sort();
            both
        };

        // A day before the last sync for ann, the whole history for bob, who is new.
        let split = |last| vec![(vec![ann], Some(at(last))), (vec![bob], Some(at(2 * day)))];
        assert_eq!(asked(&answered, run.history), split(9 * day));
        // A relay that failed is asked again from the last sync it answered.
        assert_eq!(asked(&failed, run.history), split(5 * day));
        // A relay found in a relay list goes by when the last sync started.
        assert_eq!(asked(&listed, run.history), split(9 * day));
        // A relay given for the first time is asked for everything.
        assert_eq!(
            asked(&run.relays[2], run.history),
            [(both, Some(at(2 * day)))]
        );
        // What has no age limit is still only asked once.
        assert_eq!(
            asked(&answered, None),
            [(vec![ann], Some(at(9 * day))), (vec![bob], None)]
        );

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn starts_over_when_asked_to_reach_further_than_the_last_sync() {
        let synced = |floor: Option<u64>, outbox| State {
            floor: floor.map(at),
            outbox,
            synced_at: Some(at(100)),
            ..State::default()
        };
        assert!(State::default().covers(None, true));
        assert!(synced(Some(50), true).covers(Some(at(60)), true));
        assert!(!synced(Some(50), true).covers(Some(at(40)), true));
        assert!(!synced(Some(50), true).covers(None, true));
        assert!(synced(None, true).covers(Some(at(40)), false));
        assert!(!synced(None, false).covers(None, true));
    }

    #[tokio::test]
    async fn prunes_old_works_and_engagement_but_no_profile() -> Result<()> {
        let (path, db) = temporary_store().await?;
        let keys = Keys::generate();
        let state = path.join("sync.json");
        let day = 86_400;
        let now = Timestamp::now().as_secs();
        let dated = |kind: Kind, content: &str, days_ago: u64| {
            EventBuilder::new(kind, content)
                .tag(Tag::identifier(content))
                .custom_created_at(at(now - days_ago * day))
                .finalize(&keys)
        };

        let old_profile = dated(Kind::Metadata, "{}", 900)?;
        let recent = dated(Kind::LongFormTextNote, "recent", 5)?;
        let events = [
            &old_profile,
            &recent,
            &dated(Kind::LongFormTextNote, "old", 40)?,
            &dated(Kind::TextNote, "old note", 40)?,
        ];
        for event in events {
            db.save_event(event).await?;
        }
        let synced = State {
            synced_at: Some(at(now)),
            ..State::default()
        };
        files::replace(&state, &serde_json::to_vec(&synced)?)?;

        prune(&db, &state, 30).await?;
        let mut left: Vec<EventId> = db
            .query(Filter::new())
            .await?
            .iter()
            .map(|e| e.id)
            .collect();
        left.sort();
        let mut kept = vec![old_profile.id, recent.id];
        kept.sort();
        assert_eq!(left, kept);
        // The whole history is no longer there: a sync that wants it starts over.
        let pruned = State::load(&state)?;
        assert!(!pruned.covers(None, false));
        assert!(pruned.covers(Some(at(now - 29 * day)), false));

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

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
        // Only the request for the long address may be refused without the relay being at fault.
        let refusable = |batch| inbox_filters(batch).iter().all(too_long_for_some);
        assert!(!untagged(&batches[1]).iter().any(too_long_for_some));
        assert!(!refusable(&batches[1]) && refusable(&batches[2]));
    }
}

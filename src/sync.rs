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

use crate::exclusions::Exclusions;
use crate::files;
use crate::frontier::Frontier;
use crate::index::{ENGAGEMENT, GIT, Index};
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
/// Each round goes one step further from the seeds: the authors that the keys of the round
/// before engaged with. The next sync takes over where this one stopped.
const ROUNDS: usize = 10;
/// How many events a key, a work or a reported key brings back per request. Past that the
/// request goes on without it, so a flood only costs the one that it is about.
const BUDGET: usize = 2_000;
/// A relay of the command line that failed this many requests is left alone for the rest of the run.
const FAILURES_ALLOWED: usize = 3;
/// An event can reach a relay long after its `created_at`, so what the last sync covered
/// is asked again from this long before it.
const MARGIN: Duration = Duration::from_secs(86_400);

/// What the lists read of what each of `keys` did. Each filter has its own budget, so that
/// the works of a key do not get lost behind its reports or its patches.
fn done_by(keys: &[PublicKey]) -> Vec<Filter> {
    let works = List::ALL
        .into_iter()
        .filter(|list| *list != List::Reporters);
    let kinds: Vec<Kind> = works.map(List::kind).collect();
    let k: Vec<String> = kinds.iter().map(|kind| kind.as_u16().to_string()).collect();
    let signed = [
        Filter::new().kinds(kinds),
        Filter::new().kind(Kind::Reporting),
        Filter::new().kinds(GIT),
        Filter::new()
            .kind(Kind::Comment)
            .custom_tags(SingleLetterTag::UPPERCASE_K, k.clone()),
        Filter::new()
            .kind(Kind::Reaction)
            .custom_tags(SingleLetterTag::LOWERCASE_K, k),
    ];
    let signed = signed.map(|filter| filter.authors(keys.iter().copied()));
    // A zap receipt is signed by the wallet service. It names the sender in `P`, when it
    // names it at all.
    let senders = keys.iter().map(PublicKey::to_hex);
    let zaps = Filter::new()
        .kind(Kind::ZapReceipt)
        .custom_tags(SingleLetterTag::UPPERCASE_P, senders);
    signed.into_iter().chain([zaps]).collect()
}

fn relay_lists(keys: &[PublicKey]) -> Vec<Filter> {
    vec![
        Filter::new()
            .kind(Kind::RelayList)
            .authors(keys.iter().copied()),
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

/// What cannot be asked of the key that engaged, and is asked for by work: a zap receipt is
/// signed by the wallet service, and nothing tells a kind:1 reply or a reaction without a
/// `k` tag from the rest of what a key wrote.
fn untagged(works: &[&Coordinate]) -> Filter {
    let kinds = [Kind::TextNote, Kind::Reaction, Kind::ZapReceipt];
    Filter::new()
        .kinds(kinds)
        .coordinates(works.iter().copied())
}

/// Whether the lists can read the event. Most zaps go to notes: such a receipt is not stored.
fn reads(event: &Event) -> bool {
    let kinds = List::ALL.map(List::kind);
    let works = event.tags.coordinates();
    event.kind != Kind::ZapReceipt || works.into_iter().any(|work| kinds.contains(&work.kind))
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

/// What each key, work or reported key that a request names brought back so far.
#[derive(Default)]
struct Spent(HashMap<String, usize>);

impl Spent {
    /// An event goes on the account of its author when the request names authors, and else
    /// of every work or key it names among those of the request.
    fn charge(&mut self, filter: &Filter, event: &Event) {
        if filter.authors.is_some() {
            *self.0.entry(event.pubkey.to_hex()).or_default() += 1;
            return;
        }
        let mut named = BTreeSet::new();
        for tag in event.tags.iter() {
            let asked = tag.single_letter_tag();
            let asked = asked.and_then(|name| filter.generic_tags.get(&name));
            let name = tag
                .content()
                .filter(|name| asked.is_some_and(|a| a.contains(*name)));
            named.extend(name);
        }
        for name in named {
            *self.0.entry(name.to_owned()).or_default() += 1;
        }
    }

    /// Takes out of `filter` what went over its budget. False when nothing is left to ask.
    fn trim(&self, filter: &mut Filter) -> bool {
        let within = |name: &str| self.0.get(name).is_none_or(|count| *count < BUDGET);
        if let Some(authors) = &mut filter.authors {
            authors.retain(|author| within(&author.to_hex()));
            return !authors.is_empty();
        }
        filter.generic_tags.values_mut().all(|values| {
            values.retain(|value| within(value));
            !values.is_empty()
        })
    }
}

/// Where the next page of an answer starts.
#[derive(Default)]
struct Cursor {
    until: Option<Timestamp>,
    largest_page: usize,
    stepped_over: bool,
}

impl Cursor {
    /// Moves past a page of `size` events, `fresh` of them new, the oldest from `oldest`.
    /// False at the end of the answer.
    fn advance(&mut self, size: usize, oldest: Option<Timestamp>, fresh: usize) -> bool {
        let Some(oldest) = oldest else {
            return false;
        };
        self.largest_page = self.largest_page.max(size);
        // `until` is inclusive, so the page after the last one only repeats its oldest
        // events. A full page of known events is a second that holds more than a page: the
        // rest of that second is given up, or it would hide all that is older.
        let stuck = fresh == 0 && size > 1 && size == self.largest_page;
        if fresh == 0 && (!stuck || self.stepped_over) {
            return false;
        }
        self.until = Some(if stuck {
            oldest - Duration::from_secs(1)
        } else {
            oldest
        });
        self.stepped_over = stuck;
        true
    }
}

/// What the syncs that finished covered, so that the next one only asks for what came since.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// How far back the last sync went for what it met for the first time. `None` is all of history.
    floor: Option<Timestamp>,
    /// Whether the last sync followed relay lists.
    outbox: bool,
    /// When the last sync started.
    synced_at: Option<Timestamp>,
    /// Per relay of the command line, when the last sync that it answered in full started.
    relays: BTreeMap<RelayUrl, Timestamp>,
    /// Keys that the relays of the command line were asked about.
    explored: BTreeSet<PublicKey>,
    /// Keys that were followed to their own relays.
    followed: BTreeSet<PublicKey>,
    /// Keys whose works were asked about.
    authors: BTreeSet<PublicKey>,
    /// Reported keys whose other reports were asked for.
    reported: BTreeSet<PublicKey>,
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

/// Where a sync starts from, and how far it goes.
pub struct Scope<'a> {
    /// The relays of the command line, asked about every key.
    pub relays: &'a [RelayUrl],
    pub seeds: &'a [PublicKey],
    pub exclusions: &'a Exclusions,
    /// Whether to follow the keys to their own relays (NIP-65).
    pub outbox: bool,
    pub days: Option<u64>,
    pub full: bool,
    pub profiles_only: bool,
}

pub async fn run(db: &NostrLmdb, state: &Path, scope: &Scope<'_>) -> Result<()> {
    let Scope { relays, outbox, .. } = *scope;
    let started = Timestamp::now();
    let history = scope
        .days
        .map(|d| started - Duration::from_secs(d * 86_400));
    let mut previous = match scope.full {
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

    if !scope.profiles_only {
        let (mut followed, mut asked, mut confirmed) =
            (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
        let mut reached = previous.followed.clone();
        for round in 1..=ROUNDS {
            let (indexes, network) = Index::load(db, scope.seeds, scope.exclusions).await?;
            let frontier = Frontier::new(db, &indexes, &network, scope.exclusions).await?;
            drop(indexes);
            let new_people: Vec<PublicKey> = frontier
                .keys
                .into_iter()
                .filter(|key| followed.insert(*key))
                .collect();
            let mut new_works: BTreeMap<PublicKey, Vec<Coordinate>> = BTreeMap::new();
            for work in frontier.works {
                if asked.insert(work.clone()) {
                    new_works.entry(work.public_key).or_default().push(work);
                }
            }
            let new_reported: Vec<PublicKey> = frontier
                .reported
                .into_iter()
                .filter(|key| confirmed.insert(*key))
                .collect();
            if new_people.is_empty() && new_works.is_empty() && new_reported.is_empty() {
                break;
            }
            eprintln!(
                "round {round}: {} keys, the works of {} authors and {} reported keys to ask about",
                new_people.len(),
                new_works.len(),
                new_reported.len()
            );

            let mut lists = RelayLists::default();
            if outbox {
                // A relay list is replaced, not added to: the one in use can be of any age.
                let filters = |relay: &RelayUrl| run.by_keys(relay, &new_people, None, relay_lists);
                run.ask_all("relay lists", filters).await?;
                lists = RelayLists::load(db).await?;
            }

            let filters = |relay: &RelayUrl| run.by_keys(relay, &new_people, history, done_by);
            run.ask_all("what they did", filters).await?;
            if outbox {
                let plan = Plan::new(&lists.write, &new_people, relays);
                let filters = |relay: &RelayUrl, keys: &[PublicKey]| {
                    run.by_keys(relay, keys, history, done_by)
                };
                let plan = run.spread("outbox", plan, filters).await?;
                // A key whose relays all stayed silent gets its history asked for again.
                reached.extend(new_people.iter().filter(|key| plan.reached(key)));
            }

            let filters = |relay: &RelayUrl| {
                let mut requests = run.by_works(relay, new_works.values().flatten().collect());
                requests.extend(run.by_reported(relay, &new_reported));
                requests
            };
            run.ask_all("replies, zaps and reports", filters).await?;
            if outbox {
                let plan = Plan::new(&lists.read, new_works.keys(), relays);
                let filters = |relay: &RelayUrl, authors: &[PublicKey]| {
                    let works = authors.iter().flat_map(|key| &new_works[key]).collect();
                    run.by_works(relay, works)
                };
                run.spread("inbox", plan, filters).await?;
            }
        }

        let mut covered = State {
            floor: history,
            outbox,
            synced_at: Some(started),
            relays: previous.relays.clone(),
            explored: previous.explored.clone(),
            followed: reached,
            authors: previous.authors.clone(),
            reported: previous.reported.clone(),
        };
        covered.explored.extend(followed);
        covered
            .authors
            .extend(asked.iter().map(|work| work.public_key));
        covered.reported.extend(confirmed);
        let failures = run.failures.borrow();
        let answered = relays.iter().filter(|relay| !failures.contains_key(relay));
        covered
            .relays
            .extend(answered.map(|relay| (relay.clone(), started)));
        files::replace(state, &serde_json::to_vec(&covered)?)?;
    }

    let (indexes, network) = Index::load(db, scope.seeds, scope.exclusions).await?;
    let frontier = Frontier::new(db, &indexes, &network, scope.exclusions).await?;
    let people: Vec<PublicKey> = indexes
        .iter()
        .flat_map(|index| &index.authors)
        .flat_map(|(pubkey, author)| {
            let engagers = author.engagers();
            let author = (!engagers.is_empty()).then_some(*pubkey);
            engagers.into_iter().chain(author)
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    drop(indexes);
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
        // Only the relay lists of the keys that the crawl follows say where to go.
        let lists = RelayLists::load(db).await?;
        let listed = people.iter().filter(|key| frontier.keys.contains(key));
        let plan = Plan::new(&lists.write, listed, relays);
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
    let engagement = ENGAGEMENT.map(|(_, kind, _)| kind);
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
    /// the keys that it asked this relay about already.
    fn by_keys(
        &self,
        relay: &RelayUrl,
        keys: &[PublicKey],
        history: Option<Timestamp>,
        filters: impl Fn(&[PublicKey]) -> Vec<Filter>,
    ) -> Vec<Filter> {
        let covered = match self.relays.contains(relay) {
            true => &self.previous.explored,
            false => &self.previous.followed,
        };
        let covered = |key: &PublicKey| covered.contains(key);
        let mut requests = Vec::new();
        for (since, keys) in self.split(relay, keys.to_vec(), history, covered) {
            for batch in keys.chunks(AUTHORS_PER_REQUEST) {
                let about_them = filters(batch).into_iter();
                requests.extend(about_them.map(|filter| bounded(filter, since)));
            }
        }
        requests
    }

    /// What others did with each batch of `works`, asking only for what is new about the
    /// works of the authors that the last sync asked about.
    fn by_works(&self, relay: &RelayUrl, works: Vec<&Coordinate>) -> Vec<Filter> {
        let asked = |work: &&Coordinate| self.previous.authors.contains(&work.public_key);
        let mut requests = Vec::new();
        for (since, works) in self.split(relay, works, self.history, asked) {
            let batches = batches(works).into_iter();
            requests.extend(batches.map(|batch| bounded(untagged(&batch), since)));
        }
        requests
    }

    /// The reports of anyone on each batch of `keys`: a reporter is rarely part of the
    /// network, so its reports cannot be asked of it.
    fn by_reported(&self, relay: &RelayUrl, keys: &[PublicKey]) -> Vec<Filter> {
        let asked = |key: &PublicKey| self.previous.reported.contains(key);
        let mut requests = Vec::new();
        for (since, keys) in self.split(relay, keys.to_vec(), self.history, asked) {
            let batches = keys.chunks(AUTHORS_PER_REQUEST);
            let reports = |batch: &[PublicKey]| {
                Filter::new()
                    .kind(Kind::Reporting)
                    .pubkeys(batch.iter().copied())
            };
            requests.extend(batches.map(|batch| bounded(reports(batch), since)));
        }
        requests
    }

    /// Asks a relay of the command line, unless it failed too often. Returns how many events
    /// came and whether it answered to the end, and fails once every relay failed too often.
    async fn ask(&self, relay: &RelayUrl, name: &str, filter: Filter) -> Result<(usize, bool)> {
        if self.left_alone(relay) {
            return Ok((0, false));
        }
        let expected = too_long_for_some(&filter);
        let (count, complete) = self.download(relay, name, filter).await?;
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
                .map(|filter| self.ask(relay, name, filter))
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
                    let (events, complete) = self.download(relay, name, filter).await?;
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

    /// Pages back through what a relay has for a filter, within the budget of each key or
    /// work that it names. Returns how many events came, and whether the relay answered
    /// every page. Fails when the store does.
    async fn download(
        &self,
        relay: &RelayUrl,
        name: &str,
        mut filter: Filter,
    ) -> Result<(usize, bool)> {
        let mut cursor = Cursor::default();
        let mut spent = Spent::default();
        let mut seen: HashSet<EventId> = HashSet::new();

        let complete = loop {
            let mut page = filter.clone().limit(PAGE_SIZE);
            if let Some(until) = cursor.until {
                page = page.until(until);
            }

            let (events, answered) = self.page(relay, name, page).await;
            let size = events.len();
            let oldest = events.iter().map(|event| event.created_at).min();
            let mut fresh = 0;
            for event in events {
                if !seen.insert(event.id) {
                    continue;
                }
                fresh += 1;
                spent.charge(&filter, &event);
                if reads(&event) {
                    let stored = self.db.save_event(&event).await;
                    stored.with_context(|| format!("could not store {}", event.id))?;
                }
            }

            if !cursor.advance(size, oldest, fresh) || !spent.trim(&mut filter) {
                break answered;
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
        let [ann, bob, carl] = std::array::from_fn(|_| Keys::generate().public_key());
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
            explored: BTreeSet::from([ann, carl]),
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
            let filters = run.by_keys(relay, &[ann, bob], history, relay_lists);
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

        // None of Carl's own relays answered the last sync: only they are asked for his history.
        let asked = |relay: &RelayUrl| -> Vec<Option<Timestamp>> {
            let filters = run.by_keys(relay, &[carl], run.history, relay_lists);
            filters.iter().map(|filter| filter.since).collect()
        };
        assert_eq!(asked(&answered), [Some(at(9 * day))]);
        assert_eq!(asked(&listed), [Some(at(2 * day))]);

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
        assert!(!too_long_for_some(&untagged(&batches[1])));
        assert!(too_long_for_some(&untagged(&batches[2])));
    }

    #[tokio::test]
    async fn names_keys_of_the_network_or_their_works_in_every_request() -> Result<()> {
        let (path, db) = temporary_store().await?;
        let [ann, spammer] = std::array::from_fn(|_| Keys::generate().public_key());
        let work = Coordinate::new(Kind::LongFormTextNote, ann).identifier("why");
        let relay = RelayUrl::parse("wss://relay.example")?;
        let previous = State::default();
        let run = Run {
            client: &Client::default(),
            db: &db,
            relays: std::slice::from_ref(&relay),
            history: None,
            previous: &previous,
            failures: RefCell::default(),
            unreachable: RefCell::default(),
        };

        let named = |filter: &Filter, tag| filter.generic_tags.get(&tag).cloned();
        let by_keys = run.by_keys(&relay, &[ann], None, done_by);
        let (zaps, signed) = by_keys.split_last().unwrap();
        let authors = Some(BTreeSet::from([ann]));
        assert!(signed.iter().all(|filter| filter.authors == authors));
        let sender = Some(BTreeSet::from([ann.to_hex()]));
        assert_eq!(named(zaps, SingleLetterTag::UPPERCASE_P), sender);
        assert_eq!(zaps.kinds, Some(BTreeSet::from([Kind::ZapReceipt])));

        let by_works = run.by_works(&relay, vec![&work]);
        let works = Some(BTreeSet::from([work.to_string()]));
        assert_eq!(by_works.len(), 1);
        assert_eq!(named(&by_works[0], SingleLetterTag::LOWERCASE_A), works);

        let by_reported = run.by_reported(&relay, &[spammer]);
        let reported = Some(BTreeSet::from([spammer.to_hex()]));
        assert_eq!(by_reported.len(), 1);
        assert_eq!(
            named(&by_reported[0], SingleLetterTag::LOWERCASE_P),
            reported
        );
        assert_eq!(
            by_reported[0].kinds,
            Some(BTreeSet::from([Kind::Reporting]))
        );

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn goes_on_without_the_key_or_the_work_that_went_over_its_budget() -> Result<()> {
        let (flooder, quiet) = (Keys::generate(), Keys::generate());
        let note = |keys: &Keys, tags: Vec<Tag>| {
            EventBuilder::new(Kind::TextNote, "")
                .tags(tags)
                .finalize(keys)
        };

        let mut filter = Filter::new().authors([flooder.public_key(), quiet.public_key()]);
        let mut spent = Spent::default();
        spent.charge(&filter, &note(&quiet, Vec::new())?);
        let flood = note(&flooder, Vec::new())?;
        for _ in 0..BUDGET - 1 {
            spent.charge(&filter, &flood);
        }
        assert!(spent.trim(&mut filter));
        assert_eq!(filter.authors.as_ref().map(BTreeSet::len), Some(2));
        spent.charge(&filter, &flood);
        assert!(spent.trim(&mut filter));
        assert_eq!(filter.authors, Some(BTreeSet::from([quiet.public_key()])));

        // A request by work charges the works, whoever signed what names them.
        let work = |identifier: &str| {
            Coordinate::new(Kind::LongFormTextNote, quiet.public_key()).identifier(identifier)
        };
        let (flooded, other) = (work("flooded"), work("other"));
        let mut filter = untagged(&[&flooded, &other]);
        let mut spent = Spent::default();
        let about = |work: &Coordinate| Tag::parse(["a", &work.to_string()]);
        // Naming a work twice in an event does not charge it twice.
        let flood = note(&flooder, vec![about(&flooded)?, about(&flooded)?])?;
        for _ in 0..BUDGET {
            assert!(spent.trim(&mut filter));
            spent.charge(&filter, &flood);
        }
        assert!(spent.trim(&mut filter));
        let left = filter.generic_tags[&SingleLetterTag::LOWERCASE_A].clone();
        assert_eq!(left, BTreeSet::from([other.to_string()]));

        // Once nothing is left to ask, the filter must not be sent: it would ask for everything.
        let mut filter = untagged(&[&flooded]);
        assert!(!spent.trim(&mut filter));

        // Most zaps go to notes: such a receipt counts against its sender without being stored.
        let zap = |tags: Vec<Tag>| {
            EventBuilder::new(Kind::ZapReceipt, "")
                .tags(tags)
                .finalize(&flooder)
        };
        assert!(reads(&zap(vec![about(&other)?])?));
        assert!(!reads(&zap(vec![Tag::event(EventId::from_byte_array(
            [0; 32]
        ))])?));
        assert!(reads(&note(&quiet, Vec::new())?));
        Ok(())
    }

    #[test]
    fn steps_over_a_second_that_holds_more_than_a_page() {
        let mut cursor = Cursor::default();
        assert!(cursor.advance(500, Some(at(90)), 500));
        assert_eq!(cursor.until, Some(at(90)));
        // The second 90 fills the page: 300 more of its events, then the same page again.
        assert!(cursor.advance(500, Some(at(90)), 300));
        assert!(cursor.advance(500, Some(at(90)), 0));
        assert_eq!(cursor.until, Some(at(89)));
        assert!(cursor.advance(120, Some(at(40)), 120));
        assert_eq!(cursor.until, Some(at(40)));
        // The page after the last one only repeats the oldest events.
        assert!(!cursor.advance(2, Some(at(40)), 0));

        // A relay that sends the same page whatever is asked does not hold the sync forever.
        let mut deaf = Cursor::default();
        assert!(deaf.advance(500, Some(at(90)), 500));
        assert!(deaf.advance(500, Some(at(90)), 0));
        assert!(!deaf.advance(500, Some(at(90)), 0));

        let mut empty = Cursor::default();
        assert!(!empty.advance(0, None, 0));
        let mut single = Cursor::default();
        assert!(single.advance(1, Some(at(90)), 1));
        assert!(!single.advance(1, Some(at(90)), 0));
    }
}

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use futures_util::future::try_join_all;
use futures_util::stream::{self, StreamExt};
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;

use crate::cases::{Cases, NAMESPACE, Opinion};
use crate::circles::Circles;
use crate::directory::Directory;
use crate::follows::Follows;
use crate::index::{GIT, Index, Rules, patch_subject};
use crate::journal::{DAY, Entry, Journal, MONTH, Step, WEEK};
use crate::list::List;
use crate::network::Network;
use crate::outbox::{Plan, RelayLists};
use crate::queue::{Batch, Queue};
use crate::site;
use crate::sweep::sweep;

const PAGE_SIZE: usize = 500;
const PAGE_TIMEOUT: Duration = Duration::from_secs(30);
/// For a relay found in a relay list: the whole batch waits for the slowest of them.
const LISTED_PAGE_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const COORDINATES_PER_REQUEST: usize = 100;
const REPORTS_PER_REQUEST: usize = 100;
/// Bytes. Primal and damus answer nothing to a filter that holds a longer tag value.
const TAG_VALUE_LIMIT: usize = 255;
const AUTHORS_PER_REQUEST: usize = 200;
const REQUESTS_PER_RELAY: usize = 8;
const RELAYS_AT_ONCE: usize = 48;
/// How many events a key or a work brings back per request. Past that the request goes on
/// without it, so a flood only costs the one that it is about.
const BUDGET: usize = 2_000;
/// A relay of the command line that failed this many requests is left alone for the rest of the run.
const FAILURES_ALLOWED: usize = 3;
/// An event can reach a relay long after its `created_at`, so what the last visit covered
/// is asked again from this long before it.
const MARGIN: Duration = Duration::from_secs(DAY);

fn kinds_of_works() -> Vec<Kind> {
    let works = List::ALL.into_iter().filter(|l| *l != List::Reporters);
    works.map(List::kind).collect()
}

fn works_of(keys: &[PublicKey]) -> Filter {
    Filter::new()
        .kinds(kinds_of_works())
        .authors(keys.iter().copied())
}

/// What the lists read of what each of `keys` did. Each filter has its own budget, so that
/// the works of a key do not get lost behind its reports or its patches.
fn done_by(keys: &[PublicKey]) -> Vec<Filter> {
    let named = |kinds: &[Kind]| -> Vec<String> {
        let kinds = kinds.iter().map(|kind| kind.as_u16().to_string());
        kinds.collect()
    };
    let k = named(&kinds_of_works());
    let engagement = [
        Filter::new().kind(Kind::Reporting),
        Filter::new().kinds(GIT),
        Filter::new()
            .kind(Kind::Comment)
            .custom_tags(SingleLetterTag::UPPERCASE_K, k.clone()),
        Filter::new()
            .kind(Kind::Reaction)
            .custom_tags(SingleLetterTag::LOWERCASE_K, k),
        // Answers to what others did with a work. A comment on a comment names the work
        // itself, so the first filter brings it.
        Filter::new()
            .kind(Kind::Comment)
            .custom_tags(SingleLetterTag::UPPERCASE_K, named(&GIT)),
        Filter::new().kind(Kind::Reaction).custom_tags(
            SingleLetterTag::LOWERCASE_K,
            named(&[&GIT[..], &[Kind::Comment]].concat()),
        ),
        // The reports and the opinions that their author took back (NIP-09). The store drops
        // them.
        Filter::new().kind(Kind::EventDeletion).custom_tags(
            SingleLetterTag::LOWERCASE_K,
            named(&[Kind::Reporting, Kind::Label]),
        ),
    ];
    let engagement = engagement.map(|filter| filter.authors(keys.iter().copied()));
    // A zap receipt is signed by the wallet service. It names the sender in `P`, when it
    // names it at all.
    let senders = keys.iter().map(PublicKey::to_hex);
    let zaps = Filter::new()
        .kind(Kind::ZapReceipt)
        .custom_tags(SingleLetterTag::UPPERCASE_P, senders);
    let signed = [works_of(keys)].into_iter().chain(engagement);
    signed.chain([zaps]).collect()
}

/// The last event of each of `kinds` that each of `keys` signed, whatever its age.
fn latest(kinds: impl IntoIterator<Item = Kind>, keys: &[PublicKey]) -> Vec<Filter> {
    let filter = Filter::new().kinds(kinds);
    keys.chunks(AUTHORS_PER_REQUEST)
        .map(|batch| filter.clone().authors(batch.iter().copied()))
        .collect()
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

fn about(works: &[&Coordinate]) -> Filter {
    Filter::new().coordinates(works.iter().copied())
}

/// What tells no one which work it is about unless the work is named: nothing sets a
/// kind:1 reply or a reaction without a `k` tag apart from the rest of what a key wrote.
/// A zap receipt is signed by the wallet service, and who sent it is only known once it is
/// read. The engagement of `network` is asked for on its own, so that no flood hides it.
/// That of everyone else is only of use for the works of the people listed.
fn engagement_with(works: &[&Coordinate], network: &[PublicKey], listed: bool) -> Vec<Filter> {
    let mut filters = Vec::new();
    for batch in batches(works.iter().copied()) {
        let notes = about(&batch).kinds([Kind::TextNote, Kind::Reaction]);
        let signers = network.chunks(AUTHORS_PER_REQUEST);
        filters.extend(signers.map(|keys| notes.clone().authors(keys.iter().copied())));
        filters.push(about(&batch).kind(Kind::ZapReceipt));
        if listed {
            let addresses = batch.iter().map(|work| work.to_string());
            let comments = Filter::new().kind(Kind::Comment);
            filters.push(comments.custom_tags(SingleLetterTag::UPPERCASE_A, addresses));
            filters.push(notes);
            filters.push(about(&batch).kinds(GIT));
        }
    }
    filters
}

/// What people think of `reports`. The opinions of `named`, the network and the moderators, are
/// asked for on their own, so that no flood hides them.
fn opinions_on(reports: &BTreeSet<EventId>, named: &[PublicKey]) -> Vec<Filter> {
    let labels = Filter::new().kind(Kind::Label);
    let ours = labels
        .clone()
        .custom_tag(SingleLetterTag::UPPERCASE_L, NAMESPACE);
    let of_named = named.chunks(AUTHORS_PER_REQUEST);
    let of_named = of_named.map(|keys| ours.clone().authors(keys.iter().copied()));
    // Each report has a budget. The namespace would have one too, for all of them together.
    let reports: Vec<EventId> = reports.iter().copied().collect();
    let of_everyone = reports.chunks(REPORTS_PER_REQUEST);
    let of_everyone = of_everyone.map(|ids| labels.clone().events(ids.iter().copied()));
    of_named.chain(of_everyone).collect()
}

/// Whether Agate can read the event. Most zaps go to notes and most labels are about
/// something else: these are not stored.
fn reads(event: &Event) -> bool {
    let kinds = List::ALL.map(List::kind);
    match event.kind {
        Kind::ZapReceipt => {
            let works = event.tags.coordinates();
            works.into_iter().any(|work| kinds.contains(&work.kind))
        }
        Kind::Label => Opinion::of(event).is_some(),
        _ => true,
    }
}

/// Leaves out the text that the lists do not read, which is most of what there is to store:
/// all of it for a work, and what follows the subject for a patch.
fn shorten(event: &mut Event) {
    if kinds_of_works().contains(&event.kind) {
        event.content.clear();
    } else if event.kind == Kind::GitPatch {
        let subject = patch_subject(&event.content).map(|subject| format!("Subject: {subject}"));
        event.content = subject.unwrap_or_default();
    }
}

/// Whether some relays refuse the filter outright, which says nothing of what they hold.
fn too_long_for_some(filter: &Filter) -> bool {
    let mut values = filter.generic_tags.values().flatten();
    values.any(|value| value.len() > TAG_VALUE_LIMIT)
}

/// What to ask about keys of the network: all that those of `history` ever did, what the
/// others did since their last visit, and who those of `follows` follow.
fn signed_by(
    keys: &[PublicKey],
    history: &[PublicKey],
    follows: &[PublicKey],
    journal: &Journal,
) -> Vec<Filter> {
    let (new, known): (Vec<PublicKey>, Vec<PublicKey>) =
        keys.iter().partition(|key| history.contains(key));
    let mut filters = Vec::new();
    if !new.is_empty() {
        filters.extend(done_by(&new));
    }
    let last = known
        .iter()
        .filter_map(|key| journal.last(key, Step::Activity));
    if let Some(oldest) = last.map(|entry| entry.at).min() {
        let recent = done_by(&known).into_iter();
        filters.extend(recent.map(|filter| filter.since(oldest - MARGIN)));
    }
    let follows: Vec<PublicKey> = keys
        .iter()
        .filter(|key| follows.contains(key))
        .copied()
        .collect();
    filters.extend(latest([Kind::ContactList], &follows));
    filters
}

fn entries(keys: &[PublicKey], step: Step, at: Timestamp) -> impl Iterator<Item = Entry> {
    keys.iter().map(move |key| Entry {
        at,
        key: *key,
        step,
        found: 0,
    })
}

/// What each key or work that a request names brought back so far.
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

/// Where a sync starts from, and how far it goes.
pub struct Scope<'a> {
    /// The folder of the event store.
    pub store: &'a Path,
    /// The relays of the command line, asked about every key.
    pub relays: &'a [RelayUrl],
    pub rules: &'a Rules,
    /// Whether to follow the keys to their own relays (NIP-65).
    pub outbox: bool,
    /// No batch starts after this long.
    pub time: Option<Duration>,
    /// Where the website reads its data, written again after each batch.
    pub site: Option<&'a Path>,
}

/// Reads about the keys whose turn it is, a few at a time, until no key is left or the time
/// is up. Each batch may change who is on the lists, so the next one is chosen after it.
pub async fn run(
    db: &NostrLmdb,
    follows: &Follows,
    journal: &mut Journal,
    scope: &Scope<'_>,
) -> Result<()> {
    let Scope { relays, rules, .. } = *scope;
    let started = Instant::now();
    journal.tidy(Timestamp::now())?;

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
        follows,
        relays,
        outbox: scope.outbox,
        failures: RefCell::default(),
        unreachable: RefCell::default(),
    };

    // Keys that no relay answered about: they wait for the next sync.
    let mut unanswered = HashSet::new();
    let mut heard_opinions = false;
    loop {
        let (indexes, network) = Index::all(db, rules).await?;
        let followers = follows.followers();
        let circles = Circles::new(db, &indexes, &network, &followers, rules).await?;
        let queue = Queue::new(db, &followers, &network, &circles, &rules.exclusions).await?;
        let mut cases = Cases::new(db, &network, &queue, rules).await?;
        if !heard_opinions {
            run.opinions(&cases, &network).await?;
            cases = Cases::new(db, &network, &queue, rules).await?;
            heard_opinions = true;
        }
        let lists = site::Lists {
            indexes: &indexes,
            network: &network,
            circles: &circles,
            followers: &followers,
            queue: &queue,
            cases: &cases,
        };
        sweep(db, &indexes, &network, &circles, &queue, &cases).await?;
        follows.sweep(&queue.members.union(&queue.engagers).copied().collect())?;
        journal.follow(&queue.members, Timestamp::now())?;
        if let Some(out) = scope.site {
            site::write(db, rules, &lists, journal, out).await?;
        }

        let now = Timestamp::now();
        let over = scope.time.is_some_and(|time| started.elapsed() >= time);
        let batch = match over {
            true => None,
            false => queue.next(journal, &unanswered, now),
        };
        let Some(batch) = batch else {
            eprintln!(
                "{}",
                match over {
                    true => "time is up, the next sync goes on from here",
                    false => "every key was read recently",
                }
            );
            Directory::new(db, &lists).await?.save(scope.store)?;
            if let Some(out) = scope.site {
                site::write_around(db, &lists, out).await?;
            }
            break;
        };
        drop((circles, followers));
        drop(indexes);
        let mut done = run.read(&batch, &network, journal, now).await?;
        let read = done.iter().filter(|entry| entry.step == batch.step());
        let read: HashSet<PublicKey> = read.map(|entry| entry.key).collect();
        unanswered.extend(batch.keys().iter().filter(|key| !read.contains(key)));
        // The sweep deletes the relays and the profile of the other keys. One that gets into a
        // halo later is read again.
        done.retain(|entry| entry.step != Step::Introduction || queue.keeps(&entry.key));
        report(&batch, &done, &queue, journal, now);
        journal.write(done)?;
    }
    client.shutdown().await;
    Ok(())
}

fn report(batch: &Batch, done: &[Entry], queue: &Queue, journal: &Journal, now: Timestamp) {
    let found = |step| done.iter().filter(move |e| e.step == step && e.found > 0);
    let what = match batch {
        Batch::Members(keys) => format!("{} keys of the network", keys.len()),
        Batch::Candidates(keys) => {
            let published = found(Step::Works).count();
            format!("{} candidates, {published} published a work", keys.len())
        }
        Batch::Engagers(keys) => format!("who {} people who engage follow", keys.len()),
        Batch::Around(keys) => format!("the relays and the profiles of {} people", keys.len()),
    };
    let seconds = Timestamp::now().as_secs().saturating_sub(now.as_secs());
    eprintln!(
        "read {what} in {seconds} s. The network has {} keys, {} followed keys wait",
        queue.members.len(),
        queue.followed_due(journal, now).len(),
    );
}

struct Run<'a> {
    client: &'a Client,
    db: &'a NostrLmdb,
    follows: &'a Follows,
    /// The relays of the command line, asked about everything.
    relays: &'a [RelayUrl],
    outbox: bool,
    /// Failed requests per relay of the command line.
    failures: RefCell<HashMap<RelayUrl, usize>>,
    /// Relays found in relay lists that did not answer: they are not tried again.
    unreachable: RefCell<HashSet<RelayUrl>>,
}

impl Run<'_> {
    /// Reads what there is to read about a batch. Returns what was done: a step that none of
    /// the relays of the command line answered is left out, and stays to be done.
    async fn read(
        &self,
        batch: &Batch,
        network: &Network,
        journal: &Journal,
        now: Timestamp,
    ) -> Result<Vec<Entry>> {
        match batch {
            Batch::Members(keys) => self.visit(keys, true, network, journal, now).await,
            Batch::Candidates(keys) => self.visit(keys, false, network, journal, now).await,
            Batch::Engagers(keys) => self.follow_lists(keys, journal, now).await,
            Batch::Around(keys) => self.introductions(keys, now).await,
        }
    }

    /// Reads what people think of the reports. An opinion may come at any time about a report
    /// of any age, so all of them are asked for again. A moderator can be outside the network,
    /// where nothing else reads their profile.
    async fn opinions(&self, cases: &Cases, network: &Network) -> Result<bool> {
        let heard = network.keys().filter(|key| network.hears(key));
        let named: BTreeSet<PublicKey> = heard.chain(&cases.moderators).copied().collect();
        let named: Vec<PublicKey> = named.into_iter().collect();
        let moderators: Vec<PublicKey> = cases.moderators.iter().copied().collect();
        let mut filters = opinions_on(&cases.events(), &named);
        filters.extend(latest([Kind::Metadata], &moderators));
        self.ask_all("opinions", filters).await
    }

    async fn relay_lists(&self, keys: &[PublicKey]) -> Result<RelayLists> {
        match self.outbox {
            true => RelayLists::load(self.db, keys).await,
            false => Ok(RelayLists::default()),
        }
    }

    /// Reads who `keys` are and who they follow.
    async fn follow_lists(
        &self,
        keys: &[PublicKey],
        journal: &Journal,
        now: Timestamp,
    ) -> Result<Vec<Entry>> {
        let unknown = keys.iter().copied();
        let unknown = unknown.filter(|key| journal.due(key, Step::Introduction, WEEK, now));
        let mut done = self
            .introductions(&unknown.collect::<Vec<_>>(), now)
            .await?;

        let filters = |keys: &[PublicKey]| latest([Kind::ContactList], keys);
        if self.ask_all("follow lists", filters(keys)).await? {
            let lists = self.relay_lists(keys).await?;
            let plan = Plan::new(&lists.write, keys, self.relays);
            self.spread("outbox", plan, filters).await?;
            done.extend(entries(keys, Step::Follows, now));
        }
        Ok(done)
    }

    async fn introductions(&self, keys: &[PublicKey], now: Timestamp) -> Result<Vec<Entry>> {
        let filters = latest([Kind::Metadata, Kind::RelayList], keys);
        Ok(match self.ask_all("relay lists", filters).await? {
            true => entries(keys, Step::Introduction, now).collect(),
            false => Vec::new(),
        })
    }

    /// Reads who `keys` are, what they signed, and what the network did with their works.
    /// Only the works of a candidate are of any use.
    async fn visit(
        &self,
        keys: &[PublicKey],
        members: bool,
        network: &Network,
        journal: &Journal,
        now: Timestamp,
    ) -> Result<Vec<Entry>> {
        let due = |step, every| -> Vec<PublicKey> {
            let due = keys.iter().filter(|key| journal.due(key, step, every, now));
            due.copied().collect()
        };
        let mut done = Vec::new();
        let unknown = due(Step::Introduction, WEEK);
        if !unknown.is_empty() {
            done = self.introductions(&unknown, now).await?;
        }
        let lists = self.relay_lists(keys).await?;

        let (history, follows) = match members {
            true => (due(Step::History, MONTH), due(Step::Follows, WEEK)),
            false => (Vec::new(), Vec::new()),
        };
        let signed = |keys: &[PublicKey]| -> Vec<Filter> {
            if !members {
                return vec![works_of(keys)];
            }
            signed_by(keys, &history, &follows, journal)
        };
        if !self.ask_all("what they signed", signed(keys)).await? {
            return Ok(done);
        }
        let plan = Plan::new(&lists.write, keys, self.relays);
        let plan = self.spread("outbox", plan, signed).await?;

        let mut works: BTreeMap<PublicKey, Vec<Coordinate>> = BTreeMap::new();
        for work in self.db.query(works_of(keys)).await? {
            let address = work.coordinate();
            works.entry(work.pubkey).or_default().extend(address);
        }
        let heard: Vec<PublicKey> = network
            .keys()
            .filter(|key| network.hears(key))
            .copied()
            .collect();
        let engagement = |authors: &[PublicKey]| {
            let works = authors.iter().filter_map(|key| works.get(key)).flatten();
            engagement_with(&works.collect::<Vec<_>>(), &heard, members)
        };
        if !self.ask_all("engagement", engagement(keys)).await? {
            return Ok(done);
        }
        let plan_of_works = Plan::new(&lists.read, works.keys(), self.relays);
        self.spread("inbox", plan_of_works, engagement).await?;

        done.extend(entries(keys, Step::Works, now).map(|entry| Entry {
            found: works.get(&entry.key).map_or(0, Vec::len),
            ..entry
        }));
        if members {
            done.extend(entries(keys, Step::Activity, now));
            done.extend(entries(&follows, Step::Follows, now));
            // A key whose relays all stayed silent gets its history asked for again.
            let whole = |key: &PublicKey| {
                let listed = lists
                    .write
                    .get(key)
                    .is_some_and(|relays| !relays.is_empty());
                !listed || plan.reached(key)
            };
            let whole: Vec<PublicKey> = history.into_iter().filter(whole).collect();
            done.extend(entries(&whole, Step::History, now));
        }
        Ok(done)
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

    /// Asks all the relays of the command line, a few requests at a time per relay. Returns
    /// whether one of them at least answered every request.
    async fn ask_all(&self, name: &str, filters: Vec<Filter>) -> Result<bool> {
        let filters = &filters;
        let relays = self.relays.iter().filter(|relay| !self.left_alone(relay));
        let per_relay = relays.map(|relay| async move {
            let mut requests = stream::iter(filters.clone())
                .map(|filter| async move {
                    let expected = too_long_for_some(&filter);
                    let (_, complete) = self.ask(relay, name, filter).await?;
                    anyhow::Ok(complete || expected)
                })
                .buffer_unordered(REQUESTS_PER_RELAY);
            let mut answered = true;
            while let Some(request) = requests.next().await {
                answered &= request?;
            }
            anyhow::Ok(answered)
        });
        let answered = try_join_all(per_relay).await?;
        Ok(answered.contains(&true))
    }

    /// Asks each relay of the plan about the keys that still need an answer, a few relays at a time.
    async fn spread(
        &self,
        name: &str,
        mut plan: Plan,
        filters: impl Fn(&[PublicKey]) -> Vec<Filter>,
    ) -> Result<Plan> {
        let relays = std::mem::take(&mut plan.relays);
        let shared = RefCell::new(plan);
        let (plan, filters) = (&shared, &filters);
        let mut visits = stream::iter(&relays)
            .map(|(relay, keys)| async move {
                if self.unreachable.borrow().contains(relay) {
                    return Ok(());
                }
                let pending = plan.borrow().pending(keys);
                if pending.is_empty() {
                    return Ok(());
                }
                if self.ask_listed(relay, name, filters(&pending)).await? {
                    plan.borrow_mut().answered(&pending);
                } else {
                    self.unreachable.borrow_mut().insert(relay.clone());
                }
                anyhow::Ok(())
            })
            .buffer_unordered(RELAYS_AT_ONCE);
        while let Some(visit) = visits.next().await {
            visit?;
        }
        drop(visits);
        Ok(shared.into_inner())
    }

    /// Asks a relay found in a relay list, and stays connected for the time of these requests.
    /// Returns whether it answered them all.
    async fn ask_listed(&self, relay: &RelayUrl, name: &str, filters: Vec<Filter>) -> Result<bool> {
        // Anyone can put a relay in a list: it only gets to store what was asked for.
        let relay_added = self.client.add_relay(relay).reconnect(false);
        if relay_added.verify_subscriptions(true).await.is_err() {
            return Ok(false);
        }
        let answered = async {
            let connection = self.client.try_connect_relay(relay, CONNECT_TIMEOUT);
            if connection.await.is_err() {
                return Ok(false);
            }

            let mut requests = stream::iter(filters)
                .map(|filter| async move {
                    let expected = too_long_for_some(&filter);
                    let (_, complete) = self.download(relay, name, filter).await?;
                    anyhow::Ok(complete || expected)
                })
                .buffer_unordered(REQUESTS_PER_RELAY);
            while let Some(request) = requests.next().await {
                if !request? {
                    return Ok(false);
                }
            }
            anyhow::Ok(true)
        };
        let answered = answered.await;
        let _ = self.client.remove_relay(relay).force().await;
        answered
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
            let mut kept = Vec::new();
            for mut event in events {
                if !seen.insert(event.id) {
                    continue;
                }
                fresh += 1;
                spent.charge(&filter, &event);
                if event.kind == Kind::ContactList {
                    self.follows.save(&event)?;
                } else if reads(&event) {
                    shorten(&mut event);
                    kept.push(event);
                }
            }
            // The store commits together what it gets together, and a commit is slow.
            let stored = kept.iter().map(|event| async move {
                let stored = self.db.save_event(event).await;
                stored.with_context(|| format!("could not store {}", event.id))
            });
            try_join_all(stored).await?;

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
        let patience = match self.relays.contains(relay) {
            true => PAGE_TIMEOUT,
            false => LISTED_PAGE_TIMEOUT,
        };
        let failure = match tokio::time::timeout(patience, answer).await {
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
    use crate::index::ENGAGEMENT;

    fn at(seconds: u64) -> Timestamp {
        Timestamp::from_secs(seconds)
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
        assert!(!too_long_for_some(&about(&batches[1])));
        assert!(too_long_for_some(&about(&batches[2])));
    }

    fn named(filter: &Filter, tag: SingleLetterTag) -> Option<BTreeSet<String>> {
        filter.generic_tags.get(&tag).cloned()
    }

    #[test]
    fn asks_for_the_engagement_of_everyone_with_the_works_of_the_people_listed_only() {
        let [ann, fan] = std::array::from_fn(|_| Keys::generate().public_key());
        let work = Coordinate::new(Kind::LongFormTextNote, ann).identifier("why");
        let works = Some(BTreeSet::from([work.to_string()]));

        let filters = engagement_with(&[&work], &[fan], false);
        let [notes, zaps] = filters.as_slice() else {
            panic!("{filters:?}");
        };
        assert_eq!(named(notes, SingleLetterTag::LOWERCASE_A), works);
        assert_eq!(notes.authors, Some(BTreeSet::from([fan])));
        // The wallet service signs the receipts, so nothing but the work can be named.
        assert_eq!(named(zaps, SingleLetterTag::LOWERCASE_A), works);
        assert_eq!(zaps.kinds, Some(BTreeSet::from([Kind::ZapReceipt])));

        let filters = engagement_with(&[&work], &[fan], true);
        let of_everyone: Vec<&Filter> = filters.iter().filter(|f| f.authors.is_none()).collect();
        let kinds: BTreeSet<Kind> = of_everyone
            .iter()
            .flat_map(|filter| filter.kinds.iter().flatten().copied())
            .collect();
        assert_eq!(kinds, ENGAGEMENT.map(|(_, kind, _)| kind).into());
        for filter in of_everyone {
            let tag = match filter.kinds == Some(BTreeSet::from([Kind::Comment])) {
                true => SingleLetterTag::UPPERCASE_A,
                false => SingleLetterTag::LOWERCASE_A,
            };
            assert_eq!(named(filter, tag), works);
        }
        // Without a work to name, a filter would ask for everything.
        assert!(engagement_with(&[], &[fan], true).is_empty());
    }

    #[test]
    fn asks_for_the_opinions_of_the_network_apart_from_those_of_everyone() {
        let ann = Keys::generate().public_key();
        let report = EventId::from_byte_array([7; 32]);
        let filters = opinions_on(&[report].into(), &[ann]);
        let [of_network, of_everyone] = filters.as_slice() else {
            panic!("{filters:?}");
        };
        assert_eq!(of_network.authors, Some([ann].into()));
        assert_eq!(
            named(of_network, SingleLetterTag::UPPERCASE_L),
            Some([NAMESPACE.to_owned()].into())
        );
        // A second tag would share one budget between all the reports.
        assert_eq!(of_everyone.generic_tags.len(), 1);
        assert_eq!(
            named(of_everyone, SingleLetterTag::LOWERCASE_E),
            Some([report.to_hex()].into())
        );
        assert!(opinions_on(&BTreeSet::new(), &[]).is_empty());
    }

    #[test]
    fn asks_a_key_for_its_whole_history_once_and_then_for_what_is_new() -> Result<()> {
        let [ann, bob] = std::array::from_fn(|_| Keys::generate().public_key());
        let path = std::env::temp_dir().join(format!("agate-test-{ann}.jsonl"));
        let mut journal = Journal::load(&path)?;
        journal.write(entries(&[ann], Step::Activity, at(10 * DAY)).collect())?;

        let filters = signed_by(&[ann, bob], &[bob], &[ann], &journal);
        let (follows, signed) = filters.split_last().unwrap();
        for (key, since) in [(ann, Some(at(9 * DAY))), (bob, None)] {
            let of_key = |filter: &&Filter| {
                filter.authors == Some(BTreeSet::from([key]))
                    || named(filter, SingleLetterTag::UPPERCASE_P)
                        == Some(BTreeSet::from([key.to_hex()]))
            };
            let of_key: Vec<&Filter> = signed.iter().filter(of_key).collect();
            assert_eq!(of_key.len(), done_by(&[key]).len());
            assert!(of_key.iter().all(|filter| filter.since == since));
        }
        // Who a key follows is asked for whatever its age.
        assert_eq!(follows.kinds, Some(BTreeSet::from([Kind::ContactList])));
        assert_eq!(follows.authors, Some(BTreeSet::from([ann])));
        assert_eq!(follows.since, None);

        std::fs::remove_file(path)?;
        Ok(())
    }

    #[test]
    fn stores_no_text_of_a_work_and_only_the_subject_of_a_patch() -> Result<()> {
        let stored = |kind, content| -> Result<(EventId, EventId, String)> {
            let event = EventBuilder::new(kind, content).finalize(&Keys::generate())?;
            let mut short = event.clone();
            shorten(&mut short);
            Ok((event.id, short.id, short.content))
        };
        let patch = "From 1f0c\nSubject: [PATCH] skip an empty store\n---\n src/store.rs | 2 +-";
        for (kind, content, left) in [
            (Kind::LongFormTextNote, "A long text", ""),
            (
                Kind::GitPatch,
                patch,
                "Subject: [PATCH] skip an empty store",
            ),
            (Kind::Comment, "Nice", "Nice"),
        ] {
            let (id, short_id, content) = stored(kind, content)?;
            assert_eq!(content, left);
            // The proof is the event that relays serve under this id.
            assert_eq!(id, short_id);
        }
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
        let mut filter = about(&[&flooded, &other]);
        let mut spent = Spent::default();
        let names = |work: &Coordinate| Tag::parse(["a", &work.to_string()]);
        // Naming a work twice in an event does not charge it twice.
        let flood = note(&flooder, vec![names(&flooded)?, names(&flooded)?])?;
        for _ in 0..BUDGET {
            assert!(spent.trim(&mut filter));
            spent.charge(&filter, &flood);
        }
        assert!(spent.trim(&mut filter));
        let left = filter.generic_tags[&SingleLetterTag::LOWERCASE_A].clone();
        assert_eq!(left, BTreeSet::from([other.to_string()]));

        // Once nothing is left to ask, the filter must not be sent: it would ask for everything.
        let mut filter = about(&[&flooded]);
        assert!(!spent.trim(&mut filter));

        // Most zaps go to notes: such a receipt counts against its sender without being stored.
        let zap = |tags: Vec<Tag>| {
            EventBuilder::new(Kind::ZapReceipt, "")
                .tags(tags)
                .finalize(&flooder)
        };
        assert!(reads(&zap(vec![names(&other)?])?));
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

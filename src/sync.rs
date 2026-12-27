use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use futures_util::future::try_join_all;
use futures_util::stream::{self, StreamExt};
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;

use crate::allowlist::Allowlist;
use crate::cases::{Cases, NAMESPACE, Opinion};
use crate::checks::Checks;
use crate::directory::Directory;
use crate::follows::Follows;
use crate::journal::{Journal, Step};
use crate::lists::{Lists, Rules};
use crate::outbox::{Plan, RelayLists};
use crate::queue::{self, Batch};
use crate::reporters::Reporters;
use crate::site;
use crate::stats::Stats;
use crate::sweep::sweep;
use crate::usage::{self, Usage};

const PAGE_SIZE: usize = 500;
const PAGE_TIMEOUT: Duration = Duration::from_secs(30);
/// For a relay found in a relay list: the whole batch waits for the slowest of them.
const LISTED_PAGE_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REPORTS_PER_REQUEST: usize = 100;
const AUTHORS_PER_REQUEST: usize = 200;
const REQUESTS_PER_RELAY: usize = 8;
const RELAYS_AT_ONCE: usize = 48;
/// How many events a key or a report brings back per request. Past that the request goes on
/// without it, so a flood only costs the one that it is about.
const BUDGET: usize = 2_000;
/// A relay of the command line that failed this many requests is left alone for the rest of the run.
const FAILURES_ALLOWED: usize = 3;

/// All that there is to read about keys on the list.
fn signed_by(keys: &[PublicKey]) -> Vec<Filter> {
    let mut filters = latest(&[vec![Kind::Metadata], usage::lists()].concat(), keys);
    filters.extend(latest(&[Kind::ContactList], keys));
    filters.extend(latest(&[Kind::Reporting], keys));
    // The reports and the opinions that their author took back (NIP-09). The store drops them.
    let taken_back = [Kind::Reporting, Kind::Label].map(|kind| kind.as_u16().to_string());
    let deletions = latest(&[Kind::EventDeletion], keys).into_iter();
    filters
        .extend(deletions.map(|f| f.custom_tags(SingleLetterTag::LOWERCASE_K, taken_back.clone())));
    filters
}

/// What `keys` signed of `kinds`, whatever its age.
fn latest(kinds: &[Kind], keys: &[PublicKey]) -> Vec<Filter> {
    let filter = Filter::new().kinds(kinds.iter().copied());
    keys.chunks(AUTHORS_PER_REQUEST)
        .map(|batch| filter.clone().authors(batch.iter().copied()))
        .collect()
}

/// What people think of `reports`. The opinions of `named`, the list and the moderators, are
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

/// Whether Agate can read the event: most labels are about something else.
fn reads(event: &Event) -> bool {
    event.kind != Kind::Label || Opinion::of(event).is_some()
}

/// What each key or report that a request names brought back so far.
#[derive(Default)]
struct Spent(HashMap<String, usize>);

impl Spent {
    /// An event goes on the account of its author when the request names authors, and else
    /// of every report it names among those of the request.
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
    /// Where the stats of each week are kept.
    pub history: &'a Path,
    pub listed: &'a Allowlist,
    pub rules: &'a Rules,
    /// The relays of the command line, asked about every key.
    pub relays: &'a [RelayUrl],
    /// Whether to follow the keys to their own relays (NIP-65).
    pub outbox: bool,
    /// No batch starts after this long.
    pub time: Option<Duration>,
    /// Where the website reads its data.
    pub site: Option<&'a Path>,
}

/// Reads about the keys whose turn it is, a few at a time, until no key is left or the time
/// is up. Each batch may change who is in the halo, so the next one is chosen after it.
pub async fn run(
    db: &NostrLmdb,
    follows: &Follows,
    journal: &mut Journal,
    scope: &Scope<'_>,
) -> Result<()> {
    let started = Instant::now();
    journal.tidy()?;
    follows.sweep(&scope.listed.keys)?;

    // The client keeps its default in-memory store: with LMDB plugged in it would
    // hide replaced events, and the pagination cursor needs to see every event.
    let client = &Client::default();
    for relay in scope.relays {
        client.add_relay(relay).await?;
    }
    client.connect().and_wait(CONNECT_TIMEOUT).await;
    let run = &Run {
        client,
        db,
        follows,
        relays: scope.relays,
        outbox: scope.outbox,
        failures: RefCell::default(),
        unreachable: RefCell::default(),
    };

    // Keys that no relay answered about: they wait for the next sync.
    let mut unanswered = HashSet::new();
    let mut heard_opinions = false;
    let complete = loop {
        // The reports change nothing about whom to read, so they are counted at the end.
        let (followers, reporters) = (follows.followers(), Reporters::default());
        let lists = Lists::new(scope.listed, followers, reporters, scope.rules);
        journal.keep(|key| lists.knows(key))?;

        let now = Timestamp::now();
        let over = scope.time.is_some_and(|time| started.elapsed() >= time);
        let batch = match over {
            true => None,
            false => queue::next(&lists, journal, &unanswered, now),
        };
        // The list is read by then, so its reports are known.
        let listed = batch
            .as_ref()
            .is_some_and(|batch| batch.step == Step::Visit);
        if !listed && !heard_opinions {
            run.opinions(&Cases::new(db, &lists).await?, &lists).await?;
            heard_opinions = true;
        }
        let Some(Batch { keys, step }) = batch else {
            let why = match over {
                true => "time is up, the next sync goes on from here",
                false => "every key was read recently",
            };
            eprintln!("{why}");
            break !over && unanswered.is_empty();
        };

        let answered = match step {
            Step::Visit => run.visit(&keys).await?,
            Step::Introduction => run.introductions(&keys).await?,
        };
        let what = match step {
            Step::Visit => "people on the list",
            Step::Introduction => "people in the halo",
        };
        if answered {
            let seconds = Timestamp::now().as_secs().saturating_sub(now.as_secs());
            eprintln!("read about {} {what} in {seconds} s", keys.len());
            journal.write(&keys, step, now)?;
        } else {
            eprintln!("no relay answered about {} {what}", keys.len());
            unanswered.extend(keys);
        }
    };
    client.shutdown().await;

    let (followers, reporters) = (follows.followers(), Reporters::load(db).await?);
    let lists = Lists::new(scope.listed, followers, reporters, scope.rules);
    let cases = Cases::new(db, &lists).await?;
    sweep(db, &lists, &cases).await?;
    // Without a last directory, or with one of an older version, every date starts again.
    let last = Directory::load(scope.store).unwrap_or_default();
    let directory = Directory::new(db, &lists, &last).await?;
    directory.save(scope.store)?;
    drop((last, directory));

    let usage = Usage::load(db, &scope.listed.keys).await?;
    let mut checks = Checks::load(scope.store)?;
    let end = scope.time.map(|time| started + time);
    let tested = checks.run(&usage, scope.store, end).await?;
    let stats = Stats::of(&usage, scope.listed.keys.len(), &checks);
    // Half a reading would pass for a week when people used less.
    if complete && tested && stats.record(scope.history)? {
        eprintln!("recorded the stats of the week");
    }
    if let Some(out) = scope.site {
        site::write(db, &lists, &cases, &stats, out).await?;
    }
    Ok(())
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
    /// Reads what people think of the reports. An opinion may come at any time about a report
    /// of any age, so all of them are asked for again. Nothing else reads the profile of a
    /// moderator.
    async fn opinions(&self, cases: &Cases, lists: &Lists<'_>) -> Result<bool> {
        let named: BTreeSet<PublicKey> = &lists.listed.keys | &cases.moderators;
        let named: Vec<PublicKey> = named.into_iter().collect();
        let moderators: Vec<PublicKey> = cases.moderators.iter().copied().collect();
        let mut filters = opinions_on(&cases.events(), &named);
        filters.extend(latest(&[Kind::Metadata], &moderators));
        self.ask_all("opinions", filters).await
    }

    /// Reads who `keys` are and where to find them. Returns whether a relay of the command
    /// line answered.
    async fn introductions(&self, keys: &[PublicKey]) -> Result<bool> {
        let filters = latest(&[Kind::Metadata, Kind::RelayList], keys);
        self.ask_all("profiles", filters).await
    }

    /// Reads all that there is to read about keys on the list, on their own relays too.
    async fn visit(&self, keys: &[PublicKey]) -> Result<bool> {
        if !self.ask_all("what they signed", signed_by(keys)).await? {
            return Ok(false);
        }
        if self.outbox {
            let lists = RelayLists::load(self.db, keys).await?;
            let plan = Plan::new(&lists, keys, self.relays);
            self.spread("outbox", plan, signed_by).await?;
        }
        Ok(true)
    }

    /// Asks a relay of the command line, unless it failed too often. Returns whether it
    /// answered to the end, and fails once every relay failed too often.
    async fn ask(&self, relay: &RelayUrl, name: &str, filter: Filter) -> Result<bool> {
        if self.left_alone(relay) {
            return Ok(false);
        }
        let complete = self.download(relay, name, filter).await?;
        if !complete {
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
        Ok(complete)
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
                .map(|filter| self.ask(relay, name, filter))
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
    ) -> Result<()> {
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
        Ok(())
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
                .map(|filter| self.download(relay, name, filter))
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
    /// report that it names. Returns whether the relay answered every page. Fails when the
    /// store does.
    async fn download(&self, relay: &RelayUrl, name: &str, mut filter: Filter) -> Result<bool> {
        let mut cursor = Cursor::default();
        let mut spent = Spent::default();
        let mut seen: HashSet<EventId> = HashSet::new();

        loop {
            let mut page = filter.clone().limit(PAGE_SIZE);
            if let Some(until) = cursor.until {
                page = page.until(until);
            }

            let (events, answered) = self.page(relay, name, page).await;
            let size = events.len();
            let oldest = events.iter().map(|event| event.created_at).min();
            let mut fresh = 0;
            let mut kept = Vec::new();
            for event in events {
                if !seen.insert(event.id) {
                    continue;
                }
                fresh += 1;
                spent.charge(&filter, &event);
                if event.kind == Kind::ContactList {
                    self.follows.save(&event)?;
                } else if reads(&event) {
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
                return Ok(answered);
            }
        }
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

    fn at(seconds: u64) -> Timestamp {
        Timestamp::from_secs(seconds)
    }

    fn named(filter: &Filter, tag: SingleLetterTag) -> Option<BTreeSet<String>> {
        filter.generic_tags.get(&tag).cloned()
    }

    #[test]
    fn asks_for_the_opinions_of_the_list_apart_from_those_of_everyone() {
        let ann = Keys::generate().public_key();
        let report = EventId::from_byte_array([7; 32]);
        let filters = opinions_on(&[report].into(), &[ann]);
        let [of_the_list, of_everyone] = filters.as_slice() else {
            panic!("{filters:?}");
        };
        assert_eq!(of_the_list.authors, Some([ann].into()));
        assert_eq!(
            named(of_the_list, SingleLetterTag::UPPERCASE_L),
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
    fn goes_on_without_the_key_or_the_report_that_went_over_its_budget() -> Result<()> {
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

        // A request by report charges the reports, whoever signed what names them.
        let [flooded, other] = [1, 2].map(|n| EventId::from_byte_array([n; 32]));
        let mut filter = Filter::new().kind(Kind::Label).events([flooded, other]);
        let mut spent = Spent::default();
        // Naming a report twice in an event does not charge it twice.
        let flood = note(&flooder, vec![Tag::event(flooded), Tag::event(flooded)])?;
        for _ in 0..BUDGET {
            assert!(spent.trim(&mut filter));
            spent.charge(&filter, &flood);
        }
        assert!(spent.trim(&mut filter));
        let left = filter.generic_tags[&SingleLetterTag::LOWERCASE_E].clone();
        assert_eq!(left, BTreeSet::from([other.to_hex()]));

        // Once nothing is left to ask, the filter must not be sent: it would ask for everything.
        let mut filter = Filter::new().kind(Kind::Label).event(flooded);
        assert!(!spent.trim(&mut filter));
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

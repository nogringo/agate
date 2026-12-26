use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use futures_util::stream::{self, StreamExt};
use nostr_sdk::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ureq::Agent;

use crate::files;
use crate::journal::DAY;
use crate::usage::{LightningAddress, Usage};

const FILE: &str = "checks.json";
const WEEK: u64 = 7 * DAY;
/// An outage often ends the same day.
const SILENCE: u64 = DAY / 4;
const PATIENCE: Duration = Duration::from_secs(10);
const TESTS_AT_ONCE: usize = 96;
/// Requests, one per domain except for the largest ones.
const LOOKUPS_AT_ONCE: usize = 64;
const LOOKUPS_PER_DOMAIN: usize = 4;
/// How many addresses of a domain are looked up one after the other before it gets a second
/// request at the same time.
const LARGE_DOMAIN: usize = 50;
/// Some domains answer with all the names they have.
const MAX_ANSWER: u64 = 2 * 1024 * 1024;
/// No file has this hash.
const NO_BLOB: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// Whether what people name still works, as last seen from here.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Checks {
    relays: BTreeMap<RelayUrl, Answer>,
    /// Blossom servers, by host.
    servers: BTreeMap<String, Answer>,
    nip05: Lookups,
    lightning: Lookups,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Answer {
    at: Timestamp,
    answers: bool,
}

type Lookups = BTreeMap<PublicKey, Lookup>;

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Lookup {
    at: Timestamp,
    address: String,
    verdict: Verdict,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    /// It works for the person who names it.
    Right,
    /// It answers, and does not work for them.
    Wrong,
    /// Nothing answers there.
    Gone,
    /// It refused to say.
    Unclear,
}

impl From<&Answer> for Verdict {
    fn from(last: &Answer) -> Self {
        match last.answers {
            true => Self::Right,
            false => Self::Gone,
        }
    }
}

/// An address that its domain can tell about.
trait Address: Clone + Display + Send + 'static {
    const REDIRECTS: u32;
    fn at(&self) -> &str;
    /// Where to look it up, until one of them is right.
    fn urls(&self) -> Vec<Url>;
    /// Whether the answer says that the address works for `key`.
    fn confirmed(&self, key: &PublicKey, answer: &Value) -> bool;
}

impl Address for Nip05Address {
    /// NIP-05 asks to ignore them.
    const REDIRECTS: u32 = 0;

    fn at(&self) -> &str {
        self.domain()
    }

    /// Some people write their name with capitals, and few domains know it so.
    fn urls(&self) -> Vec<Url> {
        let lowercase = Self::parse(&self.to_string().to_lowercase()).ok();
        let other = lowercase.filter(|other| other != self);
        let spellings = [Some(self.clone()), other].into_iter().flatten();
        spellings.map(|address| address.url().clone()).collect()
    }

    fn confirmed(&self, key: &PublicKey, answer: &Value) -> bool {
        let names = answer["names"].as_object();
        names.into_iter().flatten().any(|(name, given)| {
            name.eq_ignore_ascii_case(self.name()) && given.as_str() == Some(&key.to_hex())
        })
    }
}

impl Address for LightningAddress {
    /// Many people send their own domain to the one of their wallet.
    const REDIRECTS: u32 = 5;

    fn at(&self) -> &str {
        self.domain()
    }

    fn urls(&self) -> Vec<Url> {
        vec![self.url()]
    }

    /// Whether the domain takes payments for the name. That does not say whose name it is.
    fn confirmed(&self, _: &PublicKey, answer: &Value) -> bool {
        answer["tag"] == "payRequest" && answer["callback"].is_string()
    }
}

impl Checks {
    /// `store` is the folder of the event store.
    pub fn load(store: &Path) -> Result<Self> {
        let path = store.join(FILE);
        let Some(json) = files::read(&path)? else {
            return Ok(Self::default());
        };
        serde_json::from_str(&json).with_context(|| format!("{} is damaged", path.display()))
    }

    fn save(&self, store: &Path) -> Result<()> {
        files::replace(&store.join(FILE), &serde_json::to_vec(self)?)
    }

    pub fn relay(&self, relay: &RelayUrl) -> Option<Verdict> {
        self.relays.get(relay).map(Verdict::from)
    }

    pub fn server(&self, host: &String) -> Option<Verdict> {
        self.servers.get(host).map(Verdict::from)
    }

    /// Whether the domain gives the name to the key.
    pub fn nip05(&self, key: &PublicKey, address: &Nip05Address) -> Option<Verdict> {
        verdict(&self.nip05, key, address)
    }

    /// Whether the domain takes payments for the name.
    pub fn lightning(&self, key: &PublicKey, address: &LightningAddress) -> Option<Verdict> {
        verdict(&self.lightning, key, address)
    }

    /// Tests the relays and the servers that were not tested for a day, or for a few hours when
    /// they were silent, and the addresses that were not for a week, or for a day when their
    /// domain was gone. Nothing starts after
    /// `end`. Returns whether there was time for all of them.
    pub async fn run(&mut self, usage: &Usage, store: &Path, end: Option<Instant>) -> Result<bool> {
        test(
            "relays",
            &mut self.relays,
            usage.shared_relays(),
            end,
            connects,
        )
        .await;
        let servers = usage.shared_servers();
        test("servers", &mut self.servers, servers, end, serves_blobs).await;
        self.save(store)?;
        tokio::try_join!(
            look_up("NIP-05", &mut self.nip05, &usage.nip05, end),
            look_up("Lightning", &mut self.lightning, &usage.lightning, end),
        )?;
        self.save(store)?;
        Ok(!over(end))
    }
}

fn verdict(lookups: &Lookups, key: &PublicKey, address: &impl Display) -> Option<Verdict> {
    let last = lookups.get(key)?;
    (last.address == address.to_string()).then_some(last.verdict)
}

fn old(at: Timestamp, limit: u64, now: Timestamp) -> bool {
    now.as_secs().saturating_sub(at.as_secs()) >= limit
}

fn over(end: Option<Instant>) -> bool {
    end.is_some_and(|end| Instant::now() >= end)
}

fn tests_due<T: Clone + Ord>(
    known: &BTreeMap<T, Answer>,
    shared: &BTreeSet<&T>,
    now: Timestamp,
) -> Vec<T> {
    let due = |name: &&&T| {
        let last = known.get(**name);
        last.is_none_or(|last| {
            let limit = if last.answers { DAY } else { SILENCE };
            old(last.at, limit, now)
        })
    };
    shared
        .iter()
        .filter(due)
        .map(|name| (*name).clone())
        .collect()
}

/// Calls each name whose turn it is, and forgets those that are not in `shared` any more.
async fn test<T: Clone + Ord, F: Future<Output = bool>>(
    what: &str,
    known: &mut BTreeMap<T, Answer>,
    shared: BTreeSet<&T>,
    end: Option<Instant>,
    call: impl Fn(T) -> F,
) {
    known.retain(|name, _| shared.contains(name));
    let due = tests_due(known, &shared, Timestamp::now());
    if due.is_empty() {
        return;
    }
    let last = due.iter().filter_map(|name| known.get(name));
    let answered_before = last.into_iter().any(|last| last.answers);
    let first = call_each(due, end, &call).await;
    let (up, silent): (Vec<_>, Vec<_>) = first.into_iter().partition(|(_, answers)| *answers);
    // Anyone can miss a call: only two in a row make a silence.
    let silent = silent.into_iter().map(|(name, _)| name).collect();
    let second = call_each(silent, end, &call).await;
    if answered_before && up.is_empty() && second.iter().all(|(_, answers)| !answers) {
        eprintln!("none of the {what} answered, which says more about this machine");
        return;
    }

    let at = Timestamp::now();
    let tested = up.into_iter().chain(second);
    let tested: Vec<_> = tested
        .map(|(name, answers)| (name, Answer { at, answers }))
        .collect();
    let silent = tested.iter().filter(|(_, last)| !last.answers).count();
    eprintln!("tested {} {what}, {silent} are silent", tested.len());
    known.extend(tested);
}

/// Whether each name answers. Those whose turn did not come before `end` are left out.
async fn call_each<T: Clone, F: Future<Output = bool>>(
    names: Vec<T>,
    end: Option<Instant>,
    call: &impl Fn(T) -> F,
) -> Vec<(T, bool)> {
    let calls = names.into_iter().map(|name| async move {
        if over(end) {
            return None;
        }
        let answers = call(name.clone()).await;
        Some((name, answers))
    });
    let calls = stream::iter(calls).buffer_unordered(TESTS_AT_ONCE);
    calls.filter_map(|call| async { call }).collect().await
}

async fn connects(relay: RelayUrl) -> bool {
    // One client each: a relay that connects keeps the others of its client waiting.
    let client = Client::default();
    let added = client.add_relay(&relay).reconnect(false).await.is_ok();
    let answers = added && client.try_connect_relay(&relay, PATIENCE).await.is_ok();
    client.shutdown().await;
    answers
}

/// Asked for a file that no one has, a Blossom server says so, or asks who wants it. A website
/// that took its place shows a page.
async fn serves_blobs(host: String) -> bool {
    let ask = move || {
        let answer = agent(5).get(format!("https://{host}/{NO_BLOB}")).call();
        answer.is_ok_and(|answer| answer.status().is_client_error())
    };
    tokio::task::spawn_blocking(ask).await.unwrap_or(false)
}

fn agent(redirects: u32) -> Agent {
    let config = Agent::config_builder()
        .timeout_global(Some(PATIENCE))
        .https_only(true)
        .http_status_as_error(false)
        .max_redirects(redirects);
    config.build().into()
}

/// The addresses to look up, by domain.
fn lookups_due<A: Address>(
    known: &Lookups,
    addresses: &BTreeMap<PublicKey, A>,
    now: Timestamp,
) -> BTreeMap<String, Vec<(PublicKey, A)>> {
    let mut due: BTreeMap<String, Vec<_>> = BTreeMap::new();
    for (key, address) in addresses {
        let due_again = |last: &Lookup| {
            let limit = if last.verdict == Verdict::Gone {
                DAY
            } else {
                WEEK
            };
            old(last.at, limit, now)
        };
        if known.get(key).is_none_or(due_again) {
            let domain = address.at().to_owned();
            due.entry(domain).or_default().push((*key, address.clone()));
        }
    }
    due
}

/// Asks the domains about the addresses whose turn it is, and forgets the addresses that
/// their owner changed.
async fn look_up<A: Address>(
    what: &str,
    known: &mut Lookups,
    addresses: &BTreeMap<PublicKey, A>,
    end: Option<Instant>,
) -> Result<()> {
    known.retain(|key, last| {
        let address = addresses.get(key);
        address.is_some_and(|address| address.to_string() == last.address)
    });
    let due = lookups_due(known, addresses, Timestamp::now());
    if due.is_empty() {
        return Ok(());
    }
    let queues = due.values().flat_map(|people| {
        let size = people.len().div_ceil(LOOKUPS_PER_DOMAIN);
        people.chunks(size.max(LARGE_DOMAIN))
    });
    let queues = queues.map(|people| {
        let people = people.to_vec();
        let lookups = move || ask_domain(people, end, fetch);
        async { tokio::task::spawn_blocking(lookups).await }
    });
    let mut queues = stream::iter(queues).buffer_unordered(LOOKUPS_AT_ONCE);
    let mut looked_up = 0;
    while let Some(lookups) = queues.next().await {
        let lookups = lookups?;
        looked_up += lookups.len();
        known.extend(lookups);
    }
    eprintln!("looked up {looked_up} {what} addresses");
    Ok(())
}

/// What a domain answered about an address.
enum Reply {
    Said(u16, String),
    /// It answered, but not to the end, or far too much.
    Cut,
    Nothing,
}

/// Looks up addresses of one domain, one after the other.
fn ask_domain<A: Address>(
    people: Vec<(PublicKey, A)>,
    end: Option<Instant>,
    fetch: impl Fn(&Agent, &Url) -> Reply,
) -> Vec<(PublicKey, Lookup)> {
    const TOO_MANY_REQUESTS: u16 = 429;
    let agent = agent(A::REDIRECTS);
    let mut lookups: Vec<(PublicKey, Lookup)> = Vec::new();
    let mut gone = false;
    for (key, address) in people {
        if over(end) {
            break;
        }
        let mut verdict = if gone { Verdict::Gone } else { Verdict::Wrong };
        for url in address.urls() {
            if verdict != Verdict::Wrong {
                break;
            }
            let mut reply = fetch(&agent, &url);
            if matches!(reply, Reply::Nothing) {
                reply = fetch(&agent, &url);
            }
            match reply {
                Reply::Said(TOO_MANY_REQUESTS, _) => return lookups,
                Reply::Said(status, body) => verdict = judge(&key, &address, status, &body),
                Reply::Cut => verdict = Verdict::Unclear,
                // It answered before, so it may again: the others wait for the next sync.
                Reply::Nothing if !lookups.is_empty() => return lookups,
                Reply::Nothing => {
                    gone = true;
                    verdict = Verdict::Gone;
                }
            }
        }
        let lookup = Lookup {
            at: Timestamp::now(),
            address: address.to_string(),
            verdict,
        };
        lookups.push((key, lookup));
    }
    lookups
}

fn fetch(agent: &Agent, url: &Url) -> Reply {
    let Ok(mut answer) = agent.get(url.as_str()).call() else {
        return Reply::Nothing;
    };
    let status = answer.status().as_u16();
    let body = answer.body_mut().with_config().limit(MAX_ANSWER);
    match body.read_to_string() {
        Ok(body) => Reply::Said(status, body),
        Err(_) => Reply::Cut,
    }
}

fn judge(key: &PublicKey, address: &impl Address, status: u16, body: &str) -> Verdict {
    // Behind these, something stands between us and the domain. A plain 500 is how some of
    // them say that they do not know a name.
    if status == 403 || status > 501 {
        return Verdict::Unclear;
    }
    let answer = serde_json::from_str(body).unwrap_or_default();
    match status == 200 && address.confirmed(key, &answer) {
        true => Verdict::Right,
        false => Verdict::Wrong,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use serde_json::json;

    use super::*;

    fn address(text: &str) -> Nip05Address {
        Nip05Address::parse(text).unwrap()
    }

    #[test]
    fn a_nip05_address_is_right_when_its_domain_gives_the_name_to_the_key() {
        let [ann, bob] = std::array::from_fn(|_| Keys::generate().public_key());
        let judge = |name: &str, status, body: &str| {
            judge(&ann, &address(&format!("{name}@a.example")), status, body)
        };
        let names = json!({ "names": { "ann": ann.to_hex(), "bob": bob.to_hex() } }).to_string();
        assert_eq!(judge("ann", 200, &names), Verdict::Right);
        assert_eq!(judge("Ann", 200, &names), Verdict::Right);
        assert_eq!(judge("bob", 200, &names), Verdict::Wrong);
        assert_eq!(judge("carl", 200, &names), Verdict::Wrong);
        assert_eq!(judge("ann", 200, "<html>"), Verdict::Wrong);
        assert_eq!(judge("ann", 301, &names), Verdict::Wrong);
        assert_eq!(judge("ann", 404, ""), Verdict::Wrong);
        assert_eq!(judge("ann", 500, "no such name"), Verdict::Wrong);
        assert_eq!(judge("ann", 403, ""), Verdict::Unclear);
        assert_eq!(judge("ann", 502, ""), Verdict::Unclear);
    }

    #[test]
    fn a_lightning_address_is_right_when_its_domain_takes_payments_for_it() {
        let ann = Keys::generate().public_key();
        let address = LightningAddress::parse("ann@a.example").unwrap();
        let judge = |body: Value| judge(&ann, &address, 200, &body.to_string());
        let pay = json!({ "tag": "payRequest", "callback": "https://a.example/ann" });
        assert_eq!(judge(pay), Verdict::Right);
        let unknown = json!({ "status": "ERROR", "reason": "no such name" });
        assert_eq!(judge(unknown), Verdict::Wrong);
    }

    #[test]
    fn a_domain_that_is_gone_is_not_asked_about_everyone() {
        let people = || -> Vec<_> {
            let person = |name| (Keys::generate().public_key(), address(name));
            ["ann@a.example", "Bob@a.example", "carl@a.example"]
                .map(person)
                .into()
        };
        let asked = RefCell::new(Vec::new());
        let ask = |answers: &[u16]| {
            asked.take();
            let fetch = |_: &Agent, url: &Url| {
                asked.borrow_mut().push(url.query().unwrap().to_owned());
                match answers.get(asked.borrow().len() - 1) {
                    Some(status) => Reply::Said(*status, String::new()),
                    None => Reply::Nothing,
                }
            };
            let lookups = ask_domain(people(), None, fetch);
            lookups
                .into_iter()
                .map(|(_, l)| l.verdict)
                .collect::<Vec<_>>()
        };
        use Verdict::{Gone, Unclear, Wrong};

        assert_eq!(ask(&[]), [Gone; 3]);
        assert_eq!(asked.take(), ["name=ann"; 2]);
        // Bob is looked up in lowercase too.
        assert_eq!(ask(&[404, 404, 404, 503]), [Wrong, Wrong, Unclear]);
        assert_eq!(
            asked.take(),
            ["name=ann", "name=Bob", "name=bob", "name=carl"]
        );
        // A domain that answered and stops, or asks to slow down, is left for the next sync.
        assert_eq!(ask(&[404]), [Wrong]);
        assert_eq!(ask(&[404, 429]), [Wrong]);

        let late = Some(Instant::now());
        assert!(ask_domain(people(), late, |_, _| Reply::Nothing).is_empty());
    }

    #[test]
    fn tests_again_what_is_old_or_changed() -> Result<()> {
        let [ann, bob] = std::array::from_fn(|_| Keys::generate().public_key());
        let relay = RelayUrl::parse("wss://a.example")?;
        let at = |days: u64| Timestamp::from_secs((100 + days) * DAY);
        let lookup = |name, verdict| Lookup {
            at: at(0),
            address: address(name).to_string(),
            verdict,
        };
        let answer = Answer {
            at: at(0),
            answers: true,
        };
        let checks = Checks {
            relays: [(relay.clone(), answer)].into(),
            nip05: [
                (ann, lookup("ann@a.example", Verdict::Right)),
                (bob, lookup("bob@b.example", Verdict::Gone)),
            ]
            .into(),
            ..Checks::default()
        };
        assert_eq!(checks.relay(&relay), Some(Verdict::Right));
        let shared = [&relay].into();
        assert_eq!(tests_due(&checks.relays, &shared, at(0)), []);
        assert_eq!(tests_due(&checks.relays, &shared, at(1)).len(), 1);
        let silent = Answer {
            at: at(0),
            answers: false,
        };
        let silent = [(relay.clone(), silent)].into();
        let later = |hours: u64| Timestamp::from_secs(at(0).as_secs() + hours * 3_600);
        assert_eq!(tests_due(&silent, &shared, later(5)), []);
        assert_eq!(tests_due(&silent, &shared, later(6)).len(), 1);

        let right = checks.nip05(&ann, &address("ann@a.example"));
        assert_eq!(right, Some(Verdict::Right));
        assert_eq!(checks.nip05(&ann, &address("ann@b.example")), None);
        let due = |key, name, now| {
            let addresses = [(key, address(name))].into();
            lookups_due(&checks.nip05, &addresses, now).len()
        };
        assert_eq!(due(ann, "ann@a.example", at(6)), 0);
        assert_eq!(due(ann, "ann@a.example", at(7)), 1);
        assert_eq!(due(bob, "bob@b.example", at(1)), 1);

        let store = std::env::temp_dir().join(format!("agate-test-{ann}"));
        std::fs::create_dir_all(&store)?;
        assert_eq!(Checks::load(&store)?, Checks::default());
        checks.save(&store)?;
        assert_eq!(Checks::load(&store)?, checks);
        std::fs::remove_dir_all(store)?;
        Ok(())
    }

    #[tokio::test]
    async fn only_calls_again_who_missed_the_first_call() {
        let calls = RefCell::new(Vec::new());
        let names = ["up", "late", "down", "known"].map(str::to_owned);
        let at = Timestamp::now();
        let old = |name: &str, at| (name.to_owned(), Answer { at, answers: true });
        let mut known = [old("known", at), old("forgotten", at)].into();
        let call = |name: String| {
            let before = calls.borrow().iter().filter(|call| **call == name).count();
            let answers = name == "up" || name == "late" && before == 1;
            calls.borrow_mut().push(name);
            async move { answers }
        };
        test("names", &mut known, names.iter().collect(), None, call).await;
        let answers = known
            .iter()
            .map(|(name, last)| (name.as_str(), last.answers));
        let answers: Vec<_> = answers.collect();
        assert_eq!(
            answers,
            [
                ("down", false),
                ("known", true),
                ("late", true),
                ("up", true)
            ]
        );
        assert_eq!(calls.borrow().len(), 5);

        // When no one answers, the network of this machine is more likely to be down.
        for last in known.values_mut() {
            last.at = Timestamp::from_secs(0);
        }
        test(
            "names",
            &mut known,
            names.iter().collect(),
            None,
            async |_| false,
        )
        .await;
        assert!(known["up"].answers);
    }
}

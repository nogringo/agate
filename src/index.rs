use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;

use crate::exclusions::Exclusions;
use crate::list::List;
use crate::network::Network;
use crate::store::scan;

pub const ACTIONS: [&str; 8] = [
    "comments",
    "replies",
    "reactions",
    "zaps",
    "confirmations",
    "issues",
    "patches",
    "pull requests",
];
pub const ACTORS: [&str; 8] = [
    "commenters",
    "repliers",
    "reactors",
    "zappers",
    "confirmers",
    "issue openers",
    "patch senders",
    "pull requesters",
];
pub const COMMENT: usize = 0;
pub const REPLY: usize = 1;
pub const REACTION: usize = 2;
pub const ZAP: usize = 3;
pub const CONFIRMATION: usize = 4;
pub const ISSUE: usize = 5;
pub const PATCH: usize = 6;
pub const PULL_REQUEST: usize = 7;

/// NIP-34: what others send to a repository, which they name in an `a` tag.
pub const GIT: [Kind; 3] = [Kind::GitIssue, Kind::GitPatch, Kind::GitPullRequest];

/// Tag names that carry a work's address and its event id: NIP-22 roots, then direct references.
const ROOT: [&str; 2] = ["A", "E"];
const DIRECT: [&str; 2] = ["a", "e"];

/// Every way to engage with a work: the action, the kind that carries it, and the tags
/// that name the work.
pub const ENGAGEMENT: [(usize, Kind, [&str; 2]); 7] = [
    (COMMENT, Kind::Comment, ROOT),
    (REPLY, Kind::TextNote, DIRECT),
    (REACTION, Kind::Reaction, DIRECT),
    (ZAP, Kind::ZapReceipt, DIRECT),
    (ISSUE, GIT[0], DIRECT),
    (PATCH, GIT[1], DIRECT),
    (PULL_REQUEST, GIT[2], DIRECT),
];

pub struct Work {
    pub id: EventId,
    pub title: Option<String>,
    pub created_at: Timestamp,
}

pub struct Engagement {
    pub action: usize,
    pub engager: PublicKey,
    pub work: Coordinate,
    /// The event a relay serves as evidence. For a zap it is the receipt.
    pub proof: EventId,
    pub text: String,
    pub created_at: Timestamp,
}

#[derive(Default)]
pub struct Author {
    pub works: BTreeMap<Coordinate, Work>,
    /// Only what counts: engagement from keys of the network, outside the author's own group.
    pub engagement: Vec<Engagement>,
    /// Engagement from outside the network, or from the author's own group.
    pub set_aside: Vec<Engagement>,
    /// Confirmations by keys outside the network, one per report and key. Anyone can sign
    /// as many as they like, so they are counted and not kept.
    pub outside: usize,
    /// How many of the keys that count the seeds reach by chains that share no key, up to
    /// what the list asks for.
    pub independent: usize,
}

impl Author {
    pub fn engagers(&self) -> BTreeSet<PublicKey> {
        self.engagement.iter().map(|e| e.engager).collect()
    }

    /// The keys that engaged without counting, but for the ones behind `outside`.
    pub fn uncounted(&self) -> BTreeSet<PublicKey> {
        self.set_aside.iter().map(|e| e.engager).collect()
    }

    /// How much engagement does not count: keys, and confirmations from outside the network.
    pub fn not_counted(&self) -> usize {
        self.uncounted().len() + self.outside
    }

    pub fn engagers_by(&self, action: usize) -> BTreeSet<PublicKey> {
        self.of(action).map(|e| e.engager).collect()
    }

    pub fn of(&self, action: usize) -> impl Iterator<Item = &Engagement> {
        self.engagement.iter().filter(move |e| e.action == action)
    }
}

/// What decides who is on a list. All of it is published with the lists.
pub struct Rules {
    /// The keys the network starts from.
    pub seeds: Vec<PublicKey>,
    pub exclusions: Exclusions,
    /// How many independent keys must count for an author.
    pub min_engagers: usize,
}

pub struct Index {
    pub list: List,
    min_engagers: usize,
    /// Only the stored version of each work: a reference to an older version by id is lost.
    ids: HashMap<EventId, Coordinate>,
    pub authors: BTreeMap<PublicKey, Author>,
    /// Stored events per action that point at this kind of work, whether or not they ended up counting.
    pub events: [usize; ACTIONS.len()],
}

impl Index {
    /// One index per list, in the order of `List::ALL`. They are built together because
    /// the network that the seeds reach runs across every list.
    pub async fn all(db: &NostrLmdb, rules: &Rules) -> Result<(Vec<Self>, Network)> {
        let (mut indexes, network) = Self::load(db, rules).await?;
        for index in &mut indexes {
            let excluded = &rules.exclusions.keys;
            index.authors.retain(|pubkey, _| !excluded.contains(pubkey));
        }

        for index in &mut indexes {
            for (pubkey, author) in &mut index.authors {
                let support = network.support(pubkey, &author.engagers(), rules.min_engagers);
                (author.engagement, author.set_aside) = std::mem::take(&mut author.engagement)
                    .into_iter()
                    .partition(|e| support.counted.contains(&e.engager));
                author.independent = support.independent;
            }
        }
        Ok((indexes, network))
    }

    /// Who engaged with whose work, the engager first. A report costs nothing and anyone can
    /// repeat it, so reports bring no one into the network: the key that confirms one has
    /// to be part of it already.
    fn ties(indexes: &[Self]) -> impl Iterator<Item = [PublicKey; 2]> {
        let earned = indexes.iter().filter(|index| index.list != List::Reporters);
        earned.flat_map(|index| {
            index
                .authors
                .iter()
                .flat_map(|(pubkey, author)| author.engagement.iter().map(|e| [e.engager, *pubkey]))
        })
    }

    pub async fn build(db: &NostrLmdb, list: List, rules: &Rules) -> Result<Self> {
        let (indexes, _) = Self::all(db, rules).await?;
        Ok(indexes
            .into_iter()
            .find(|index| index.list == list)
            .expect("every list has an index"))
    }

    /// Every other key's engagement, before any of it is set aside, and the network it
    /// draws from the seeds. Each kind of event is read once for all the lists, and only
    /// what the lists show is kept. The reports come last: which ones are kept depends on
    /// the network, and they add nothing to it.
    async fn load(db: &NostrLmdb, rules: &Rules) -> Result<(Vec<Self>, Network)> {
        let mut indexes: Vec<Self> = List::ALL
            .into_iter()
            .map(|list| Self {
                list,
                min_engagers: rules.min_engagers,
                ids: HashMap::new(),
                authors: BTreeMap::new(),
                events: [0; ACTIONS.len()],
            })
            .collect();
        let reports = |index: &&mut Self| index.list == List::Reporters;
        for index in indexes.iter_mut().filter(|index| !reports(index)) {
            index.load_works(db).await?;
        }

        for (action, kind, tags) in ENGAGEMENT {
            let credit = |event: Event| {
                let signed = signed(action, &event);
                let open_to_it = indexes
                    .iter_mut()
                    .filter(|index| index.list.actions().contains(&action));
                for index in open_to_it {
                    if !index.targets(&event, tags).is_empty() {
                        index.events[action] += 1;
                    }
                    if let Some(signed) = &signed {
                        index.record(action, signed, tags, event.id);
                    }
                }
            };
            scan(db, Filter::new().kind(kind), credit).await?;
        }

        let ties = Self::ties(&indexes);
        let network = Network::new(&rules.seeds, ties, &rules.exclusions, rules.min_engagers);
        for index in indexes.iter_mut().filter(reports) {
            index.load_reports(db, &network).await?;
        }
        Ok((indexes, network))
    }

    async fn load_works(&mut self, db: &NostrLmdb) -> Result<()> {
        let kind = self.list.kind();
        let keep = |work: Event| {
            let Some(identifier) = work.tags.identifier() else {
                return;
            };
            let tag = |name: &str| work.tags.iter().find(|tag| tag.kind() == name);
            // Repositories and apps carry a `name` where the others carry a `title`.
            let title = tag("title")
                .or_else(|| tag("name"))
                .and_then(|tag| tag.content())
                .map(str::to_owned);
            let coordinate = Coordinate::new(kind, work.pubkey).identifier(identifier);
            self.ids.insert(work.id, coordinate.clone());
            self.authors.entry(work.pubkey).or_default().works.insert(
                coordinate,
                Work {
                    id: work.id,
                    title,
                    created_at: work.created_at,
                },
            );
        };
        scan(db, Filter::new().kind(kind), keep).await
    }

    /// NIP-56. A reporter's works are its reports, one per key it reported, and the
    /// engagement with a report is every other key's report on that same key. A key that
    /// the network does not hear confirms no one, and there can be any number of them, so
    /// each reporter only gets a count of those.
    async fn load_reports(&mut self, db: &NostrLmdb, network: &Network) -> Result<()> {
        let mut reported: BTreeMap<PublicKey, BTreeMap<PublicKey, Report>> = BTreeMap::new();
        let keep_first = |event: Event| {
            let report = Report::of(&event);
            for tag in event.tags.iter().filter(|tag| tag.kind() == "p") {
                let Some(key) = tag.content().and_then(|key| PublicKey::from_hex(key).ok()) else {
                    continue;
                };
                if key == event.pubkey {
                    continue;
                }
                let first = reported.entry(key).or_default().entry(event.pubkey);
                first
                    .and_modify(|first| {
                        if (report.created_at, report.id) < (first.created_at, first.id) {
                            *first = report.clone();
                        }
                    })
                    .or_insert_with(|| report.clone());
            }
        };
        scan(db, Filter::new().kind(Kind::Reporting), keep_first).await?;

        for (key, reports) in &reported {
            let npub = key.to_bech32()?;
            self.events[CONFIRMATION] += if reports.len() > 1 { reports.len() } else { 0 };
            let heard: Vec<(&PublicKey, &Report)> = reports
                .iter()
                .filter(|(reporter, _)| network.hears(reporter))
                .collect();
            for (reporter, report) in reports {
                // Reports have no address: this one only tells a reporter's works apart.
                let work = Coordinate::new(Kind::Reporting, *reporter).identifier(key.to_hex());
                let author = self.authors.entry(*reporter).or_default();
                author.works.insert(
                    work.clone(),
                    Work {
                        id: report.id,
                        title: Some(format!("{}: {}...", report.reason, &npub[..12])),
                        created_at: report.created_at,
                    },
                );
                let confirmations = heard.iter().filter(|(other, _)| *other != reporter);
                let before = author.engagement.len();
                author
                    .engagement
                    .extend(confirmations.map(|(other, confirmation)| Engagement {
                        action: CONFIRMATION,
                        engager: **other,
                        work: work.clone(),
                        proof: confirmation.id,
                        text: String::new(),
                        created_at: confirmation.created_at,
                    }));
                let kept = author.engagement.len() - before;
                author.outside += reports.len() - 1 - kept;
            }
        }
        Ok(())
    }

    pub fn work_count(&self) -> usize {
        self.authors.values().map(|author| author.works.len()).sum()
    }

    /// Authors that enough independent keys engaged with, most engaged first.
    pub fn members(&self) -> Vec<(&PublicKey, &Author)> {
        let mut members: Vec<_> = self
            .authors
            .iter()
            .filter(|(_, author)| author.independent >= self.min_engagers)
            .collect();
        members.sort_by_key(|(_, author)| std::cmp::Reverse(author.engagers().len()));
        members
    }

    /// Authors that enough keys engaged with, but too few that count, or that count on
    /// their own.
    pub fn left_out(&self) -> Vec<(&PublicKey, &Author)> {
        let mut left_out: Vec<_> = self
            .authors
            .iter()
            .filter(|(_, author)| {
                let engaged = author.engagers().len() + author.not_counted();
                author.independent < self.min_engagers && engaged >= self.min_engagers
            })
            .collect();
        left_out.sort_by_key(|(_, author)| std::cmp::Reverse(author.not_counted()));
        left_out
    }

    /// Authors that keys which count engaged with, but too few independent ones, the
    /// closest to the list first.
    pub fn unlisted(&self) -> Vec<(&PublicKey, &Author)> {
        let mut unlisted: Vec<_> = self
            .authors
            .iter()
            .filter(|(_, author)| {
                author.independent < self.min_engagers && !author.engagement.is_empty()
            })
            .collect();
        unlisted.sort_by_key(|(_, author)| {
            std::cmp::Reverse((author.independent, author.engagers().len()))
        });
        unlisted
    }

    /// Credits the signer of `signed` for every known work by someone else it points at.
    fn record(&mut self, action: usize, signed: &Event, tags: [&str; 2], proof: EventId) {
        let targets = self.targets(signed, tags);
        for work in targets {
            if work.public_key == signed.pubkey {
                continue;
            }
            let Some(author) = self.authors.get_mut(&work.public_key) else {
                continue;
            };
            if author.works.contains_key(&work) {
                author.engagement.push(Engagement {
                    action,
                    engager: signed.pubkey,
                    work,
                    proof,
                    text: said(action, signed),
                    created_at: signed.created_at,
                });
            }
        }
    }

    /// The works of this list's kind that `event` points at, by address or by event id.
    fn targets(&self, event: &Event, [address, id]: [&str; 2]) -> HashSet<Coordinate> {
        event
            .tags
            .iter()
            .filter_map(|tag| {
                let content = tag.content()?;
                if tag.kind() == address {
                    Coordinate::from_kpi_format(content).ok()
                } else if tag.kind() == id {
                    self.ids.get(&EventId::from_hex(content).ok()?).cloned()
                } else {
                    None
                }
            })
            .filter(|target| target.kind == self.list.kind())
            .collect()
    }
}

/// The words to show for an engagement. An issue or a pull request has a subject, and a
/// patch is a whole `git format-patch` mail, of which only the subject line reads well.
fn said(action: usize, signed: &Event) -> String {
    let subject = || {
        let tag = signed.tags.iter().find(|tag| tag.kind() == "subject");
        tag.and_then(|tag| tag.content()).map(str::to_owned)
    };
    match action {
        ISSUE | PULL_REQUEST => subject().unwrap_or_else(|| signed.content.clone()),
        PATCH => patch_subject(&signed.content)
            .unwrap_or_default()
            .to_owned(),
        _ => signed.content.clone(),
    }
}

pub fn patch_subject(patch: &str) -> Option<&str> {
    let mut lines = patch.lines();
    lines.find_map(|line| line.strip_prefix("Subject: "))
}

/// What is kept of a report, once for each key it reports.
#[derive(Clone)]
struct Report {
    id: EventId,
    created_at: Timestamp,
    reason: String,
}

impl Report {
    fn of(event: &Event) -> Self {
        Self {
            id: event.id,
            created_at: event.created_at,
            reason: reason(event).chars().take(REASON_CHARS).collect(),
        }
    }
}

/// The report types of NIP-56 are one word long.
const REASON_CHARS: usize = 32;

/// The report type, which NIP-56 puts third in the tag of what is reported.
fn reason(report: &Event) -> &str {
    report
        .tags
        .iter()
        .filter(|tag| ["p", "e", "x"].contains(&tag.kind()))
        .filter_map(|tag| tag.as_slice().get(2))
        .find(|reason| !reason.is_empty())
        .map_or("report", String::as_str)
}

/// What the key that engaged signed, when the engagement vouches for the work.
pub fn signed(action: usize, event: &Event) -> Option<Cow<'_, Event>> {
    match action {
        ZAP => zap_request(event).map(Cow::Owned),
        // NIP-25: "-" is a downvote, which does not vouch for the author.
        REACTION if event.content == "-" => None,
        _ => Some(Cow::Borrowed(event)),
    }
}

/// The zap request inside a receipt: the only part of a zap its sender signs.
fn zap_request(receipt: &Event) -> Option<Event> {
    let description = receipt
        .tags
        .iter()
        .find(|tag| tag.kind() == "description")?;
    let request = Event::from_json(description.content()?).ok()?;
    (request.kind == Kind::ZapRequest && request.verify().is_ok()).then_some(request)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme(creator: &Keys) -> Result<Event> {
        let theme = EventBuilder::new(List::Themes.kind(), "").tag(Tag::identifier("dusk"));
        Ok(theme.finalize(creator)?)
    }

    fn like(fan: &Keys, theme: &Event) -> Result<Event> {
        let reaction = EventBuilder::new(Kind::Reaction, "+").tag(Tag::event(theme.id));
        Ok(reaction.finalize(fan)?)
    }

    fn report(reporter: &Keys, reported: &Keys) -> Result<Event> {
        let reported = Tag::parse(["p", &reported.public_key().to_hex(), "spam"])?;
        Ok(EventBuilder::new(Kind::Reporting, "")
            .tag(reported)
            .finalize(reporter)?)
    }

    fn keys(entries: Vec<(&PublicKey, &Author)>) -> BTreeSet<PublicKey> {
        entries.into_iter().map(|(key, _)| *key).collect()
    }

    fn rules(seeds: &[&Keys], min_engagers: usize) -> Rules {
        Rules {
            seeds: seeds.iter().map(|seed| seed.public_key()).collect(),
            exclusions: Exclusions::default(),
            min_engagers,
        }
    }

    async fn store(events: &[&Event]) -> Result<(std::path::PathBuf, NostrLmdb)> {
        let path =
            std::env::temp_dir().join(format!("agate-test-{}", Keys::generate().public_key()));
        let db = NostrLmdb::open(&path).await?;
        for event in events {
            db.save_event(event).await?;
        }
        Ok((path, db))
    }

    #[tokio::test]
    async fn credits_a_reaction_that_names_the_work_by_event_id_only() -> Result<()> {
        let path =
            std::env::temp_dir().join(format!("agate-test-{}", Keys::generate().public_key()));
        let db = NostrLmdb::open(&path).await?;
        let (creator, fan) = (Keys::generate(), Keys::generate());

        let theme = EventBuilder::new(List::Themes.kind(), "")
            .tag(Tag::identifier("dusk"))
            .finalize(&creator)?;
        let by_fan = EventBuilder::new(Kind::Reaction, "+")
            .tag(Tag::event(theme.id))
            .finalize(&fan)?;
        let by_creator = EventBuilder::new(Kind::Reaction, "+")
            .tag(Tag::event(theme.id))
            .finalize(&creator)?;
        for event in [&theme, &by_fan, &by_creator] {
            db.save_event(event).await?;
        }

        let (lists, _) = Index::load(&db, &rules(&[], 1)).await?;
        let of = |list| lists.iter().find(|index| index.list == list).unwrap();
        let themes = of(List::Themes);
        assert_eq!(themes.authors.len(), 1);
        assert_eq!(
            themes.authors[&creator.public_key()].engagers(),
            BTreeSet::from([fan.public_key()])
        );
        assert_eq!(themes.events[REACTION], 2);
        assert!(of(List::Specs).authors.is_empty());

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[tokio::test]
    async fn credits_an_issue_and_a_patch_to_the_repository_they_name_only() -> Result<()> {
        let path =
            std::env::temp_dir().join(format!("agate-test-{}", Keys::generate().public_key()));
        let db = NostrLmdb::open(&path).await?;
        let (maintainer, user) = (Keys::generate(), Keys::generate());

        let work = |list: List, name: &str| {
            EventBuilder::new(list.kind(), "")
                .tag(Tag::identifier(name))
                .tag(Tag::parse(["name", name])?)
                .finalize(&maintainer)
        };
        let (repo, article) = (work(List::Repos, "agate")?, work(List::Articles, "why")?);
        let sent = |kind: Kind, to: &Event, content: &str| {
            let address =
                Coordinate::new(to.kind, to.pubkey).identifier(to.tags.identifier().unwrap());
            EventBuilder::new(kind, content)
                .tag(Tag::parse(["a", &address.to_string()])?)
                .tag(Tag::parse(["subject", "Panic on an empty store"])?)
                .finalize(&user)
        };
        let patch = "From 1f0c\nSubject: [PATCH] skip an empty store\n---\n src/store.rs | 2 +-";
        let events = [
            sent(Kind::GitIssue, &repo, "Steps to reproduce: run it.")?,
            sent(Kind::GitPatch, &repo, patch)?,
            sent(Kind::GitIssue, &article, "Not a repository.")?,
            repo,
            article,
        ];
        for event in &events {
            db.save_event(event).await?;
        }

        let (lists, _) = Index::load(&db, &rules(&[], 1)).await?;
        let of = |list| lists.iter().find(|index| index.list == list).unwrap();
        let repos = of(List::Repos);
        let developer = &repos.authors[&maintainer.public_key()];
        let said = |action| {
            developer
                .of(action)
                .map(|e| e.text.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(said(ISSUE), ["Panic on an empty store"]);
        assert_eq!(said(PATCH), ["[PATCH] skip an empty store"]);
        assert_eq!(
            developer.works.values().next().unwrap().title.as_deref(),
            Some("agate")
        );
        assert_eq!((repos.events[ISSUE], repos.events[PATCH]), (1, 1));
        let articles = &of(List::Articles).authors[&maintainer.public_key()];
        assert!(articles.engagement.is_empty());

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[tokio::test]
    async fn counts_only_the_keys_that_the_seeds_reach_without_the_author() -> Result<()> {
        let path =
            std::env::temp_dir().join(format!("agate-test-{}", Keys::generate().public_key()));
        let db = NostrLmdb::open(&path).await?;
        let [seed, ann, bob, fan, puppet, mallory, carl, dora] =
            std::array::from_fn(|_| Keys::generate());
        let [by_ann, by_bob, by_fan, by_mallory, by_carl, by_dora] = [
            theme(&ann)?,
            theme(&bob)?,
            theme(&fan)?,
            theme(&mallory)?,
            theme(&carl)?,
            theme(&dora)?,
        ];
        let likes = [
            like(&seed, &by_ann)?,
            like(&seed, &by_bob)?,
            like(&ann, &by_bob)?,
            // Only Ann engaged with the fan, so for her it is her own group.
            like(&ann, &by_fan)?,
            like(&fan, &by_ann)?,
            // Engaging with Ann costs the puppet nothing, and no one engaged with it.
            like(&puppet, &by_ann)?,
            like(&puppet, &by_mallory)?,
            like(&carl, &by_dora)?,
            like(&dora, &by_carl)?,
        ];
        for event in [&by_ann, &by_bob, &by_fan, &by_mallory, &by_carl, &by_dora]
            .into_iter()
            .chain(&likes)
        {
            db.save_event(event).await?;
        }

        let themes = Index::build(&db, List::Themes, &rules(&[&seed], 1)).await?;
        assert_eq!(
            keys(themes.members()),
            BTreeSet::from([ann.public_key(), bob.public_key(), fan.public_key()])
        );
        assert_eq!(
            themes.authors[&ann.public_key()].engagers(),
            BTreeSet::from([seed.public_key()])
        );
        assert_eq!(
            themes.authors[&ann.public_key()].uncounted(),
            BTreeSet::from([fan.public_key(), puppet.public_key()])
        );
        assert_eq!(
            themes.authors[&bob.public_key()].engagers(),
            BTreeSet::from([seed.public_key(), ann.public_key()])
        );
        assert_eq!(
            keys(themes.left_out()),
            BTreeSet::from([mallory.public_key(), carl.public_key(), dora.public_key()])
        );

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[tokio::test]
    async fn keeps_a_reporter_that_a_key_of_the_network_confirms() -> Result<()> {
        let path =
            std::env::temp_dir().join(format!("agate-test-{}", Keys::generate().public_key()));
        let db = NostrLmdb::open(&path).await?;

        let [seed, ann, newcomer, spammer, troll, puppet, victim] =
            std::array::from_fn(|_| Keys::generate());
        let by_ann = theme(&ann)?;
        let confirmation = report(&ann, &spammer)?;
        let events = [
            like(&seed, &by_ann)?,
            report(&newcomer, &spammer)?,
            report(&troll, &victim)?,
            report(&puppet, &victim)?,
            // Engaging with Ann does not make the puppet a key of the network.
            like(&puppet, &by_ann)?,
            confirmation.clone(),
            by_ann,
        ];
        for event in &events {
            db.save_event(event).await?;
        }

        let rules = rules(&[&seed], 1);
        let reporters = Index::build(&db, List::Reporters, &rules).await?;
        assert_eq!(
            keys(reporters.members()),
            BTreeSet::from([newcomer.public_key()])
        );
        let kept = &reporters.authors[&newcomer.public_key()];
        let proofs: Vec<EventId> = kept.of(CONFIRMATION).map(|e| e.proof).collect();
        assert_eq!(proofs, [confirmation.id]);
        let title = kept.works.values().next().unwrap().title.as_deref();
        assert!(title.unwrap().starts_with("spam: npub1"));
        // Ann is confirmed by a key that is not part of the network, like the other two.
        assert_eq!(
            keys(reporters.left_out()),
            BTreeSet::from([ann.public_key(), troll.public_key(), puppet.public_key()])
        );
        let themes = Index::build(&db, List::Themes, &rules).await?;
        assert_eq!(keys(themes.members()), BTreeSet::from([ann.public_key()]));

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[tokio::test]
    async fn counts_the_reports_from_outside_the_network_without_keeping_them() -> Result<()> {
        const FLOOD: usize = 300;
        let [seed, ann, victim, other_victim] = std::array::from_fn(|_| Keys::generate());
        let flood: Vec<Keys> = (0..FLOOD).map(|_| Keys::generate()).collect();
        let by_ann = theme(&ann)?;
        let confirmation = report(&ann, &victim)?;
        let mut events = vec![like(&seed, &by_ann)?, by_ann, confirmation.clone()];
        for puppet in &flood {
            events.push(report(puppet, &victim)?);
            events.push(report(puppet, &other_victim)?);
        }
        let (path, db) = store(&events.iter().collect::<Vec<_>>()).await?;

        let reporters = Index::build(&db, List::Reporters, &rules(&[&seed], 1)).await?;
        assert_eq!(reporters.authors.len(), FLOOD + 1);
        assert_eq!(reporters.events[CONFIRMATION], 2 * FLOOD + 1);
        // Each puppet keeps what Ann signed, and a count of what the others did.
        let kept = |author: &Author| author.engagement.len() + author.set_aside.len();
        assert_eq!(reporters.authors.values().map(kept).sum::<usize>(), FLOOD);
        for puppet in &flood {
            let puppet = &reporters.authors[&puppet.public_key()];
            let proofs: Vec<EventId> = puppet.engagement.iter().map(|e| e.proof).collect();
            assert_eq!(proofs, [confirmation.id]);
            assert_eq!(puppet.outside, 2 * (FLOOD - 1));
        }
        let left_out = &reporters.authors[&ann.public_key()];
        assert_eq!((kept(left_out), left_out.outside), (0, FLOOD));
        assert_eq!(
            keys(reporters.left_out()),
            BTreeSet::from([ann.public_key()])
        );
        assert_eq!(reporters.members().len(), FLOOD);

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn cuts_a_reason_that_every_reported_key_would_keep_a_copy_of() -> Result<()> {
        let reporter = Keys::generate();
        let reported = Keys::generate().public_key().to_hex();
        let long = EventBuilder::new(Kind::Reporting, "")
            .tag(Tag::parse(["p", &reported, &"spam".repeat(1_000)])?)
            .finalize(&reporter)?;
        assert_eq!(Report::of(&long).reason.len(), REASON_CHARS);
        Ok(())
    }

    #[tokio::test]
    async fn counts_only_the_seeds_and_the_keys_on_a_list() -> Result<()> {
        let [seed, other_seed, ann, bob, fan, carl, dora] =
            std::array::from_fn(|_| Keys::generate());
        let [by_ann, by_bob, by_fan, by_carl] =
            [theme(&ann)?, theme(&bob)?, theme(&fan)?, theme(&carl)?];
        let by_dora = EventBuilder::new(List::Articles.kind(), "")
            .tag(Tag::identifier("why"))
            .finalize(&dora)?;
        let likes = [
            like(&seed, &by_ann)?,
            like(&other_seed, &by_ann)?,
            like(&seed, &by_bob)?,
            like(&ann, &by_bob)?,
            // Ann alone engaged with the fan and Dora, which brings neither of them in.
            like(&ann, &by_fan)?,
            like(&ann, &by_dora)?,
            like(&ann, &by_carl)?,
            like(&fan, &by_carl)?,
            like(&dora, &by_carl)?,
        ];
        let works = [&by_ann, &by_bob, &by_fan, &by_carl, &by_dora];
        let events: Vec<&Event> = works.into_iter().chain(&likes).collect();
        let (path, db) = store(&events).await?;

        let themes = Index::build(&db, List::Themes, &rules(&[&seed, &other_seed], 2)).await?;
        assert_eq!(
            keys(themes.members()),
            BTreeSet::from([ann.public_key(), bob.public_key()])
        );
        // The fan and Dora are on no list themselves, so only Ann counts for Carl.
        let left_out = &themes.authors[&carl.public_key()];
        assert_eq!(left_out.engagers(), BTreeSet::from([ann.public_key()]));
        assert_eq!(left_out.independent, 1);
        assert_eq!(keys(themes.left_out()), BTreeSet::from([carl.public_key()]));
        // A single key that counts is not enough to be left out, and still falls short.
        assert_eq!(
            keys(themes.unlisted()),
            BTreeSet::from([carl.public_key(), fan.public_key()])
        );

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[tokio::test]
    async fn takes_a_key_out_or_only_stops_its_engagement_from_counting() -> Result<()> {
        let [seed, other_seed, ann, seller, bought] = std::array::from_fn(|_| Keys::generate());
        let [by_ann, by_seller, by_bought] = [theme(&ann)?, theme(&seller)?, theme(&bought)?];
        let likes = [
            like(&seed, &by_ann)?,
            like(&other_seed, &by_ann)?,
            like(&seed, &by_seller)?,
            like(&other_seed, &by_seller)?,
            like(&ann, &by_bought)?,
            like(&seller, &by_bought)?,
        ];
        let events: Vec<&Event> = [&by_ann, &by_seller, &by_bought]
            .into_iter()
            .chain(&likes)
            .collect();
        let (path, db) = store(&events).await?;
        let mut rules = rules(&[&seed, &other_seed], 2);
        let everyone = BTreeSet::from([ann.public_key(), seller.public_key(), bought.public_key()]);
        let kept = BTreeSet::from([ann.public_key(), seller.public_key()]);

        let themes = Index::build(&db, List::Themes, &rules).await?;
        assert_eq!(keys(themes.members()), everyone);

        // The seller stays on the list for its own theme, and no longer brings anyone in.
        rules.exclusions.engagement.insert(seller.public_key());
        let themes = Index::build(&db, List::Themes, &rules).await?;
        assert_eq!(keys(themes.members()), kept);
        assert_eq!(
            themes.authors[&bought.public_key()].uncounted(),
            BTreeSet::from([seller.public_key()])
        );

        rules.exclusions = Exclusions::default();
        rules.exclusions.keys.insert(seller.public_key());
        let themes = Index::build(&db, List::Themes, &rules).await?;
        assert_eq!(keys(themes.members()), BTreeSet::from([ann.public_key()]));
        assert!(!themes.authors.contains_key(&seller.public_key()));

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }
}

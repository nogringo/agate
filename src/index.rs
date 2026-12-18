use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;

use crate::list::List;

pub const ACTIONS: [&str; 4] = ["comments", "replies", "reactions", "zaps"];
pub const COMMENT: usize = 0;
pub const REPLY: usize = 1;
pub const REACTION: usize = 2;
pub const ZAP: usize = 3;

/// Tag names that carry a work's address and its event id: NIP-22 roots, then direct references.
const ROOT: [&str; 2] = ["A", "E"];
const DIRECT: [&str; 2] = ["a", "e"];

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
    pub engagement: Vec<Engagement>,
}

impl Author {
    pub fn engagers(&self) -> BTreeSet<PublicKey> {
        self.engagement.iter().map(|e| e.engager).collect()
    }

    pub fn engagers_by(&self, action: usize) -> BTreeSet<PublicKey> {
        self.of(action).map(|e| e.engager).collect()
    }

    pub fn of(&self, action: usize) -> impl Iterator<Item = &Engagement> {
        self.engagement.iter().filter(move |e| e.action == action)
    }
}

pub struct Index {
    kind: Kind,
    /// Only the stored version of each work: a reference to an older version by id is lost.
    ids: HashMap<EventId, Coordinate>,
    pub authors: BTreeMap<PublicKey, Author>,
    /// Stored events per action that point at this kind of work, whether or not they ended up counting.
    pub events: [usize; ACTIONS.len()],
}

impl Index {
    pub async fn build(db: &NostrLmdb, list: List) -> Result<Self> {
        let kind = list.kind();
        let mut index = Self {
            kind,
            ids: HashMap::new(),
            authors: BTreeMap::new(),
            events: [0; ACTIONS.len()],
        };

        for work in db.query(Filter::new().kind(kind)).await? {
            let Some(identifier) = work.tags.identifier() else {
                continue;
            };
            let title = work
                .tags
                .iter()
                .find(|tag| tag.kind() == "title")
                .and_then(|tag| tag.content())
                .map(str::to_owned);
            let coordinate = Coordinate::new(kind, work.pubkey).identifier(identifier);
            index.ids.insert(work.id, coordinate.clone());
            index.authors.entry(work.pubkey).or_default().works.insert(
                coordinate,
                Work {
                    id: work.id,
                    title,
                    created_at: work.created_at,
                },
            );
        }

        let comments = db.query(Filter::new().kind(Kind::Comment)).await?;
        let replies = db.query(Filter::new().kind(Kind::TextNote)).await?;
        let reactions = db.query(Filter::new().kind(Kind::Reaction)).await?;
        let zaps = db.query(Filter::new().kind(Kind::ZapReceipt)).await?;
        index.events = [
            (&comments, ROOT),
            (&replies, DIRECT),
            (&reactions, DIRECT),
            (&zaps, DIRECT),
        ]
        .map(|(events, tags)| {
            events
                .iter()
                .filter(|event| !index.targets(event, tags).is_empty())
                .count()
        });

        for comment in &comments {
            index.record(COMMENT, comment, ROOT, comment.id);
        }
        for reply in &replies {
            index.record(REPLY, reply, DIRECT, reply.id);
        }
        for reaction in &reactions {
            // NIP-25: "-" is a downvote, which does not vouch for the author.
            if reaction.content != "-" {
                index.record(REACTION, reaction, DIRECT, reaction.id);
            }
        }
        for receipt in &zaps {
            if let Some(request) = zap_request(receipt) {
                index.record(ZAP, &request, DIRECT, receipt.id);
            }
        }

        Ok(index)
    }

    pub fn work_count(&self) -> usize {
        self.authors.values().map(|author| author.works.len()).sum()
    }

    /// Authors that at least `min_engagers` other keys engaged with, most engaged first.
    pub fn members(&self, min_engagers: usize) -> Vec<(&PublicKey, &Author)> {
        let mut members: Vec<_> = self
            .authors
            .iter()
            .filter(|(_, author)| author.engagers().len() >= min_engagers)
            .collect();
        members.sort_by_key(|(_, author)| std::cmp::Reverse(author.engagers().len()));
        members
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
                    text: signed.content.clone(),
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
            .filter(|target| target.kind == self.kind)
            .collect()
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

        let themes = Index::build(&db, List::Themes).await?;
        let members = themes.members(1);
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].1.engagers(), BTreeSet::from([fan.public_key()]));
        assert_eq!(themes.events[REACTION], 2);
        assert!(Index::build(&db, List::Specs).await?.authors.is_empty());

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }
}

use std::collections::{BTreeMap, BTreeSet, HashSet};

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;

pub const ACTIONS: [&str; 4] = ["comments", "replies", "reactions", "zaps"];
pub const COMMENT: usize = 0;
pub const REPLY: usize = 1;
pub const REACTION: usize = 2;
pub const ZAP: usize = 3;

pub struct Article {
    pub id: EventId,
    pub title: Option<String>,
    pub created_at: Timestamp,
}

pub struct Engagement {
    pub action: usize,
    pub engager: PublicKey,
    pub article: Coordinate,
    /// The event a relay serves as evidence. For a zap it is the receipt.
    pub proof: EventId,
    pub text: String,
    pub created_at: Timestamp,
}

#[derive(Default)]
pub struct Author {
    pub articles: BTreeMap<Coordinate, Article>,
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

#[derive(Default)]
pub struct Index {
    pub authors: BTreeMap<PublicKey, Author>,
    /// Stored events per action, whether or not they ended up counting.
    pub events: [usize; ACTIONS.len()],
}

impl Index {
    pub async fn build(db: &NostrLmdb) -> Result<Self> {
        let mut index = Self::default();

        for article in db.query(Filter::new().kind(Kind::LongFormTextNote)).await? {
            let Some(identifier) = article.tags.identifier() else {
                continue;
            };
            let title = article
                .tags
                .iter()
                .find(|tag| tag.kind() == "title")
                .and_then(|tag| tag.content())
                .map(str::to_owned);
            index
                .authors
                .entry(article.pubkey)
                .or_default()
                .articles
                .insert(
                    Coordinate::new(Kind::LongFormTextNote, article.pubkey).identifier(identifier),
                    Article {
                        id: article.id,
                        title,
                        created_at: article.created_at,
                    },
                );
        }

        let comments = db.query(Filter::new().kind(Kind::Comment)).await?;
        let replies = db.query(Filter::new().kind(Kind::TextNote)).await?;
        let reactions = db.query(Filter::new().kind(Kind::Reaction)).await?;
        let zaps = db.query(Filter::new().kind(Kind::ZapReceipt)).await?;
        index.events = [comments.len(), replies.len(), reactions.len(), zaps.len()];

        for comment in &comments {
            index.record(COMMENT, comment, "A", comment.id);
        }
        for reply in &replies {
            index.record(REPLY, reply, "a", reply.id);
        }
        for reaction in &reactions {
            // NIP-25: "-" is a downvote, which does not vouch for the author.
            if reaction.content != "-" {
                index.record(REACTION, reaction, "a", reaction.id);
            }
        }
        for receipt in &zaps {
            if let Some(request) = zap_request(receipt) {
                index.record(ZAP, &request, "a", receipt.id);
            }
        }

        Ok(index)
    }

    pub fn article_count(&self) -> usize {
        self.authors
            .values()
            .map(|author| author.articles.len())
            .sum()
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

    /// Credits the signer of `signed` for every known article by someone else it points at.
    fn record(&mut self, action: usize, signed: &Event, tag_name: &str, proof: EventId) {
        let targets: HashSet<Coordinate> = signed
            .tags
            .iter()
            .filter(|tag| tag.kind() == tag_name)
            .filter_map(|tag| Coordinate::from_kpi_format(tag.content()?).ok())
            .filter(|target| target.public_key != signed.pubkey)
            .collect();
        for article in targets {
            let Some(author) = self.authors.get_mut(&article.public_key) else {
                continue;
            };
            if author.articles.contains_key(&article) {
                author.engagement.push(Engagement {
                    action,
                    engager: signed.pubkey,
                    article,
                    proof,
                    text: signed.content.clone(),
                    created_at: signed.created_at,
                });
            }
        }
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

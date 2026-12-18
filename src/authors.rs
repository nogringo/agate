use std::collections::{BTreeMap, BTreeSet, HashSet};

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;
use serde::Serialize;

const ACTIONS: [&str; 4] = ["comments", "replies", "reactions", "zaps"];
const COMMENT: usize = 0;
const REPLY: usize = 1;
const REACTION: usize = 2;
const ZAP: usize = 3;

#[derive(Default)]
struct Author {
    articles: BTreeSet<EventId>,
    /// Per action, the events of each other key that engaged.
    engagement: [BTreeMap<PublicKey, BTreeSet<EventId>>; ACTIONS.len()],
}

impl Author {
    fn engagers(&self) -> BTreeSet<PublicKey> {
        self.engagement
            .iter()
            .flat_map(|by_key| by_key.keys())
            .copied()
            .collect()
    }
}

#[derive(Serialize)]
struct Member {
    npub: String,
    pubkey: PublicKey,
    engagers: usize,
    articles: Vec<EventId>,
    proofs: BTreeMap<&'static str, Vec<EventId>>,
}

struct Index {
    known: HashSet<Coordinate>,
    authors: BTreeMap<PublicKey, Author>,
}

impl Index {
    /// Credits the signer of `signed` for every known article by someone else that `signed` points at.
    fn record(&mut self, action: usize, signed: &Event, tag_name: &str, proof: EventId) {
        let targets: HashSet<Coordinate> = signed
            .tags
            .iter()
            .filter(|tag| tag.kind() == tag_name)
            .filter_map(|tag| Coordinate::from_kpi_format(tag.content()?).ok())
            .filter(|target| target.public_key != signed.pubkey && self.known.contains(target))
            .collect();
        for target in targets {
            let author = self.authors.entry(target.public_key).or_default();
            author.engagement[action]
                .entry(signed.pubkey)
                .or_default()
                .insert(proof);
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

pub async fn run(db: &NostrLmdb, min_engagers: usize, json: bool) -> Result<()> {
    let articles = db.query(Filter::new().kind(Kind::LongFormTextNote)).await?;
    let comments = db.query(Filter::new().kind(Kind::Comment)).await?;
    let replies = db.query(Filter::new().kind(Kind::TextNote)).await?;
    let reactions = db.query(Filter::new().kind(Kind::Reaction)).await?;
    let zaps = db.query(Filter::new().kind(Kind::ZapReceipt)).await?;

    let mut index = Index {
        known: HashSet::new(),
        authors: BTreeMap::new(),
    };
    for article in &articles {
        if let Some(identifier) = article.tags.identifier() {
            index.known.insert(
                Coordinate::new(Kind::LongFormTextNote, article.pubkey).identifier(identifier),
            );
            index
                .authors
                .entry(article.pubkey)
                .or_default()
                .articles
                .insert(article.id);
        }
    }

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

    let writers = index.authors.len();
    let mut members: Vec<(PublicKey, Author)> = index
        .authors
        .into_iter()
        .filter(|(_, author)| author.engagers().len() >= min_engagers)
        .collect();
    members.sort_by_key(|(_, author)| std::cmp::Reverse(author.engagers().len()));

    if json {
        let members = members
            .into_iter()
            .map(|(pubkey, author)| {
                Ok(Member {
                    npub: pubkey.to_bech32()?,
                    pubkey,
                    engagers: author.engagers().len(),
                    articles: author.articles.into_iter().collect(),
                    proofs: ACTIONS
                        .into_iter()
                        .zip(author.engagement)
                        .map(|(action, by_key)| (action, by_key.into_values().flatten().collect()))
                        .collect(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        println!("{}", serde_json::to_string_pretty(&members)?);
        return Ok(());
    }

    println!("npub\tarticles\tengagers\tcommenters\trepliers\treactors\tzappers");
    for (pubkey, author) in &members {
        let [commenters, repliers, reactors, zappers] =
            author.engagement.each_ref().map(BTreeMap::len);
        println!(
            "{}\t{}\t{}\t{commenters}\t{repliers}\t{reactors}\t{zappers}",
            pubkey.to_bech32()?,
            author.articles.len(),
            author.engagers().len(),
        );
    }
    eprintln!(
        "{} of {writers} article authors kept ({} articles, {} comments, {} replies, {} reactions, {} zap receipts)",
        members.len(),
        articles.len(),
        comments.len(),
        replies.len(),
        reactions.len(),
        zaps.len(),
    );
    Ok(())
}

use std::collections::BTreeMap;

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;
use serde::Serialize;

use crate::index::{ACTIONS, Index};

#[derive(Serialize)]
struct Member {
    npub: String,
    pubkey: PublicKey,
    engagers: usize,
    articles: Vec<EventId>,
    proofs: BTreeMap<&'static str, Vec<EventId>>,
}

pub async fn run(db: &NostrLmdb, min_engagers: usize, json: bool) -> Result<()> {
    let index = Index::build(db).await?;
    let members = index.members(min_engagers);

    if json {
        let members = members
            .into_iter()
            .map(|(pubkey, author)| {
                Ok(Member {
                    npub: pubkey.to_bech32()?,
                    pubkey: *pubkey,
                    engagers: author.engagers().len(),
                    articles: author.articles.values().map(|article| article.id).collect(),
                    proofs: ACTIONS
                        .iter()
                        .enumerate()
                        .map(|(action, name)| (*name, author.of(action).map(|e| e.proof).collect()))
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
            std::array::from_fn(|action| author.engagers_by(action).len());
        println!(
            "{}\t{}\t{}\t{commenters}\t{repliers}\t{reactors}\t{zappers}",
            pubkey.to_bech32()?,
            author.articles.len(),
            author.engagers().len(),
        );
    }
    let [comments, replies, reactions, zaps] = index.events;
    eprintln!(
        "{} of {} article authors kept ({} articles, {comments} comments, {replies} replies, {reactions} reactions, {zaps} zap receipts)",
        members.len(),
        index.authors.len(),
        index.article_count(),
    );
    Ok(())
}

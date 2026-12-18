use std::collections::BTreeMap;

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;
use serde::Serialize;

use crate::index::{ACTIONS, Index};
use crate::list::List;

#[derive(Serialize)]
struct Member {
    npub: String,
    pubkey: PublicKey,
    engagers: usize,
    #[serde(flatten)]
    works: BTreeMap<&'static str, Vec<EventId>>,
    proofs: BTreeMap<&'static str, Vec<EventId>>,
}

pub async fn run(db: &NostrLmdb, list: List, min_engagers: usize, json: bool) -> Result<()> {
    let index = Index::build(db, list).await?;
    let members = index.members(min_engagers);

    if json {
        let members = members
            .into_iter()
            .map(|(pubkey, author)| {
                Ok(Member {
                    npub: pubkey.to_bech32()?,
                    pubkey: *pubkey,
                    engagers: author.engagers().len(),
                    works: BTreeMap::from([(
                        list.plural(),
                        author.works.values().map(|work| work.id).collect(),
                    )]),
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

    println!(
        "npub\t{}\tengagers\tcommenters\trepliers\treactors\tzappers",
        list.plural()
    );
    for (pubkey, author) in &members {
        let [commenters, repliers, reactors, zappers] =
            std::array::from_fn(|action| author.engagers_by(action).len());
        println!(
            "{}\t{}\t{}\t{commenters}\t{repliers}\t{reactors}\t{zappers}",
            pubkey.to_bech32()?,
            author.works.len(),
            author.engagers().len(),
        );
    }
    let [comments, replies, reactions, zaps] = index.events;
    eprintln!(
        "{} of {} {} kept, {} left out for lack of engagement from outside their own group ({} {}, {comments} comments, {replies} replies, {reactions} reactions, {zaps} zap receipts)",
        members.len(),
        index.authors.len(),
        list.people(),
        index.left_out(min_engagers).len(),
        index.work_count(),
        list.plural(),
    );
    Ok(())
}

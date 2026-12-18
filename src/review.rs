use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;

use crate::index::{Author, COMMENT, Engagement, Index, REACTION, REPLY, ZAP};

const VIEWER: &str = "https://njump.me";
const EXCERPT_CHARS: usize = 280;
const ARTICLES_SHOWN: usize = 10;

pub async fn run(db: &NostrLmdb, min_engagers: usize, limit: Option<usize>) -> Result<()> {
    let index = Index::build(db).await?;
    let mut members = index.members(min_engagers);
    let kept = members.len();
    members.truncate(limit.unwrap_or(usize::MAX));

    let people: BTreeSet<PublicKey> = members
        .iter()
        .flat_map(|(pubkey, author)| author.engagers().into_iter().chain([**pubkey]))
        .collect();
    let names = Names::load(db, people).await?;

    println!("# Article authors\n");
    println!(
        "{kept} of {} article authors have at least {min_engagers} other key engaging with their articles. Showing {}.",
        index.authors.len(),
        members.len(),
    );
    if names.known.is_empty() {
        println!("\nNo profile is stored yet: run `agate sync` to see names.");
    }

    for (rank, (pubkey, author)) in members.iter().enumerate() {
        println!("\n## {}. {}\n", rank + 1, names.link(pubkey)?);
        let [commenters, repliers, reactors, zappers] =
            std::array::from_fn(|action| author.engagers_by(action).len());
        println!(
            "{} articles. {} engagers: {commenters} commenters, {repliers} repliers, {reactors} reactors, {zappers} zappers.",
            author.articles.len(),
            author.engagers().len(),
        );
        articles(author)?;
        engagement(author, &names)?;
    }
    Ok(())
}

fn articles(author: &Author) -> Result<()> {
    let mut engaged: BTreeMap<&Coordinate, usize> = BTreeMap::new();
    for e in &author.engagement {
        *engaged.entry(&e.article).or_default() += 1;
    }
    let mut articles: Vec<_> = author.articles.iter().collect();
    articles.sort_by_key(|(coordinate, article)| {
        std::cmp::Reverse((
            engaged.get(coordinate).copied().unwrap_or(0),
            article.created_at,
        ))
    });

    println!("\n### Articles\n");
    for (coordinate, article) in articles.iter().take(ARTICLES_SHOWN) {
        let title = article
            .title
            .as_deref()
            .map(excerpt)
            .filter(|t| !t.is_empty());
        println!(
            "- [{}]({VIEWER}/{}), {} engagements",
            title.unwrap_or_else(|| "(untitled)".to_owned()),
            Nip19Coordinate::new((*coordinate).clone(), []).to_bech32()?,
            engaged.get(coordinate).copied().unwrap_or(0),
        );
    }
    if articles.len() > ARTICLES_SHOWN {
        println!("- and {} more", articles.len() - ARTICLES_SHOWN);
    }
    Ok(())
}

fn engagement(author: &Author, names: &Names) -> Result<()> {
    println!("\n### Engagement\n");
    for (action, verb) in [(COMMENT, "commented"), (REPLY, "replied")] {
        let mut events: Vec<&Engagement> = author.of(action).collect();
        events.sort_by_key(|e| e.created_at);
        events.dedup_by_key(|e| e.proof);
        for e in events {
            println!("- {} {verb}: {}", names.link(&e.engager)?, excerpt(&e.text));
        }
    }

    let mut reactions: BTreeMap<PublicKey, BTreeSet<String>> = BTreeMap::new();
    for e in author.of(REACTION) {
        reactions
            .entry(e.engager)
            .or_default()
            .insert(excerpt(&e.text));
    }
    if !reactions.is_empty() {
        let reactors = reactions
            .iter()
            .map(|(pubkey, contents)| {
                let contents: Vec<&str> = contents.iter().map(String::as_str).collect();
                Ok(format!("{} ({})", names.link(pubkey)?, contents.join(" ")))
            })
            .collect::<Result<Vec<_>>>()?;
        println!("- Reactions: {}", reactors.join(", "));
    }

    let zappers = author
        .engagers_by(ZAP)
        .iter()
        .map(|pubkey| names.link(pubkey))
        .collect::<Result<Vec<_>>>()?;
    if !zappers.is_empty() {
        println!("- Zaps: {}", zappers.join(", "));
    }
    Ok(())
}

struct Names {
    known: HashMap<PublicKey, String>,
}

impl Names {
    async fn load(db: &NostrLmdb, people: BTreeSet<PublicKey>) -> Result<Self> {
        let profiles = db
            .query(Filter::new().kind(Kind::Metadata).authors(people))
            .await?;
        let known = profiles
            .iter()
            .filter_map(|profile| {
                let metadata = Metadata::from_json(&profile.content).ok()?;
                let name = [metadata.display_name, metadata.name]
                    .into_iter()
                    .flatten()
                    .map(|name| excerpt(&name))
                    .find(|name| !name.is_empty())?;
                Some((profile.pubkey, name))
            })
            .collect();
        Ok(Self { known })
    }

    fn link(&self, pubkey: &PublicKey) -> Result<String> {
        let npub = pubkey.to_bech32()?;
        let name = match self.known.get(pubkey) {
            Some(name) => name.replace(['[', ']'], ""),
            None => format!("{}...", &npub[..12]),
        };
        Ok(format!("[{name}]({VIEWER}/{npub})"))
    }
}

/// One line of text, short enough to scan.
fn excerpt(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(EXCERPT_CHARS) {
        Some((end, _)) => format!("{}...", &line[..end]),
        None => line,
    }
}

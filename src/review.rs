use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;

use crate::index::{
    ACTORS, Author, COMMENT, CONFIRMATION, Engagement, ISSUE, Index, PATCH, PULL_REQUEST, REACTION,
    REPLY, Rules, ZAP,
};
use crate::list::List;

const VIEWER: &str = "https://njump.me";
const EXCERPT_CHARS: usize = 280;
const WORKS_SHOWN: usize = 10;

pub async fn run(db: &NostrLmdb, list: List, rules: &Rules, limit: Option<usize>) -> Result<()> {
    let index = Index::build(db, list, rules).await?;
    let (title, plural) = (list.people(), list.plural());
    let mut members = index.members();
    let kept = members.len();
    members.truncate(limit.unwrap_or(usize::MAX));
    let mut left_out = index.left_out();
    let set_aside = left_out.len();
    left_out.truncate(limit.unwrap_or(usize::MAX));

    let people: BTreeSet<PublicKey> = members
        .iter()
        .chain(&left_out)
        .flat_map(|(pubkey, author)| {
            let engagers = author.engagers().into_iter().chain(author.uncounted());
            engagers.chain([**pubkey])
        })
        .collect();
    let names = Names::load(db, people).await?;

    println!("# {}\n", capitalized(title));
    println!(
        "{kept} of {} {title} have at least {}. Showing {}.",
        index.authors.len(),
        list.counted(rules.min_engagers),
        members.len(),
    );
    if names.known.is_empty() {
        println!("\nNo profile is stored yet: run `agate sync` to see names.");
    }

    for (rank, (pubkey, author)) in members.iter().enumerate() {
        println!("\n## {}. {}\n", rank + 1, names.link(pubkey)?);
        let by_action = list
            .actions()
            .iter()
            .map(|action| format!("{} {}", author.engagers_by(*action).len(), ACTORS[*action]));
        println!(
            "{} {plural}. {} engagers: {}.",
            author.works.len(),
            author.engagers().len(),
            by_action.collect::<Vec<_>>().join(", "),
        );
        works(author, list)?;
        engagement(author, list, &names)?;
    }

    if !left_out.is_empty() {
        println!("\n## Left out\n");
        println!(
            "{set_aside} {title} would be kept if every key counted, each on its own. Showing {}.\n",
            left_out.len(),
        );
        for (pubkey, author) in &left_out {
            let uncounted: Vec<String> = not_counted(author, list, &names)?
                .iter()
                .map(|(label, who)| format!(" {label}: {who}."))
                .collect();
            println!(
                "- {}, {} counted, {} independent.{}",
                names.link(pubkey)?,
                author.engagers().len(),
                author.independent,
                uncounted.concat(),
            );
        }
    }
    Ok(())
}

fn works(author: &Author, list: List) -> Result<()> {
    let mut engaged: BTreeMap<&Coordinate, usize> = BTreeMap::new();
    for e in &author.engagement {
        *engaged.entry(&e.work).or_default() += 1;
    }
    let mut works: Vec<_> = author.works.iter().collect();
    works.sort_by_key(|(coordinate, work)| {
        std::cmp::Reverse((
            engaged.get(coordinate).copied().unwrap_or(0),
            work.created_at,
        ))
    });

    println!("\n### {}\n", capitalized(list.plural()));
    for (coordinate, work) in works.iter().take(WORKS_SHOWN) {
        let title = work.title.as_deref().map(excerpt).filter(|t| !t.is_empty());
        println!(
            "- [{}]({}), {} engagements",
            title.unwrap_or_else(|| "(untitled)".to_owned()),
            list.url(coordinate)?,
            engaged.get(coordinate).copied().unwrap_or(0),
        );
    }
    if works.len() > WORKS_SHOWN {
        println!("- and {} more", works.len() - WORKS_SHOWN);
    }
    Ok(())
}

fn engagement(author: &Author, list: List, names: &Names) -> Result<()> {
    println!("\n### Engagement\n");
    let written = [
        (ISSUE, "opened an issue"),
        (PATCH, "sent a patch"),
        (PULL_REQUEST, "opened a pull request"),
        (COMMENT, "commented"),
        (REPLY, "replied"),
    ];
    for (action, verb) in written {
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

    let zappers = author.engagers_by(ZAP);
    if !zappers.is_empty() {
        println!("- Zaps: {}", names.links(&zappers)?);
    }
    let confirmers = author.engagers_by(CONFIRMATION);
    if !confirmers.is_empty() {
        println!("- Confirmed by: {}", names.links(&confirmers)?);
    }
    for (label, who) in not_counted(author, list, names)? {
        println!("- {label}, not counted: {who}");
    }
    Ok(())
}

/// What engaged with `author` without counting: the keys, then the confirmations that
/// are only counted.
fn not_counted(author: &Author, list: List, names: &Names) -> Result<Vec<(&'static str, String)>> {
    let mut not_counted = Vec::new();
    let uncounted = author.uncounted();
    if !uncounted.is_empty() {
        not_counted.push((list.set_aside(), names.links(&uncounted)?));
    }
    if author.outside > 0 {
        let confirmations = format!("{} confirmations", author.outside);
        not_counted.push(("Outside the network", confirmations));
    }
    Ok(not_counted)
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

    fn links(&self, pubkeys: &BTreeSet<PublicKey>) -> Result<String> {
        let links = pubkeys
            .iter()
            .map(|pubkey| self.link(pubkey))
            .collect::<Result<Vec<_>>>()?;
        Ok(links.join(", "))
    }
}

fn capitalized(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// One line of text, short enough to scan.
pub fn excerpt(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(EXCERPT_CHARS) {
        Some((end, _)) => format!("{}...", &line[..end]),
        None => line,
    }
}

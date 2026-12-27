mod allowlist;
mod cases;
mod checks;
mod directory;
mod exclusions;
mod files;
mod follows;
mod journal;
mod keys;
mod lists;
mod outbox;
mod provider;
mod queue;
mod relay;
mod reporters;
mod site;
mod stats;
mod store;
mod sweep;
mod sync;
mod usage;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::{Parser, Subcommand};
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::{EventId, PublicKey, RelayUrl, Url};

use crate::allowlist::Allowlist;
use crate::cases::Cases;
use crate::checks::Checks;
use crate::exclusions::Exclusions;
use crate::follows::Follows;
use crate::journal::Journal;
use crate::lists::{Lists, Rules};
use crate::provider::Provider;
use crate::reporters::Reporters;
use crate::stats::Stats;

const DEFAULT_RELAYS: [&str; 2] = ["wss://relay.primal.net", "wss://relay.ditto.pub"];

#[derive(Parser)]
#[command(about = "People who take part in Nostr in good faith, and the people they follow")]
struct Cli {
    /// Local event store
    #[arg(long, global = true, default_value = "data/events")]
    db: PathBuf,

    /// Keys kept out of the halo, one per line. After a key on the list, `follows` stops its
    /// follows from counting and `reports` ignores its reports. After any other key, `keep`
    /// stops the reports from taking it out of the halo
    #[arg(long, global = true, default_value = "exclusions.txt")]
    exclusions: PathBuf,

    /// Keys whose opinions on the reports show with their name on the website, one per line
    #[arg(long, global = true, default_value = "moderators.txt")]
    moderators: PathBuf,

    /// How many people on the list must follow a key to put it in the halo
    #[arg(long, global = true, default_value_t = 2, value_parser = clap::value_parser!(u16).range(1..))]
    min_followers: u16,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Download the list, then read about the keys whose turn it is: the people on the list
    /// every day, those in the halo every month
    Sync {
        /// Where the list is, an address or a folder that holds `pubkeys.txt`, `reviews.txt`
        /// and `removed.txt`
        #[arg(long, default_value = allowlist::SOURCE)]
        allowlist: String,

        /// Relay to ask about every key (repeatable)
        #[arg(long = "relay", default_values = DEFAULT_RELAYS)]
        relays: Vec<RelayUrl>,

        /// Only read from the `--relay` relays, without following NIP-65 relay lists
        #[arg(long)]
        no_outbox: bool,

        /// Stop after about this many minutes, and leave the rest to the next sync
        #[arg(long)]
        minutes: Option<u64>,

        /// Write the data of the website there at the end
        #[arg(long)]
        site: Option<PathBuf>,
    },
    /// Print the halo as JSON: each key with the number of people on the list who follow it
    Halo {
        /// Print who follows each key instead, with the id of the follow list that proves it
        #[arg(long)]
        proofs: bool,
    },
    /// Write the lists and the reports as JSON for the website in `site/`
    Site {
        /// Where the website reads its data
        #[arg(long, default_value = "site/data")]
        out: PathBuf,
    },
    /// Serve the profiles, the relay lists and the reports as a read-only Nostr relay, with
    /// search, and sign trusted assertions (NIP-85) about the keys that a client names
    Relay {
        /// Where to listen. A web server in front of it takes care of TLS
        #[arg(long, default_value = "127.0.0.1:7777")]
        listen: SocketAddr,

        /// File that holds the secret key, nsec or hex, that signs the assertions. Without it,
        /// the relay signs none
        #[arg(long, default_value = "provider.key")]
        key: PathBuf,

        /// Address of the website, for the profile of that key
        #[arg(long)]
        website: Option<Url>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    std::fs::create_dir_all(&cli.db)?;
    let db = NostrLmdb::open(&cli.db).await?;
    let rules = &Rules {
        exclusions: Exclusions::load(&cli.exclusions)?,
        min_followers: cli.min_followers.into(),
        moderators: keys::load(&cli.moderators)?,
    };
    let copy = cli.db.join("allowlist");
    let follows = || Follows::open(&cli.db.join("follows"));
    // Next to the store, since deleting it is how to read everything again.
    let history = cli.db.with_file_name("stats.jsonl");

    match cli.command {
        Command::Sync {
            allowlist,
            relays,
            no_outbox,
            minutes,
            site,
        } => {
            let _lock = files::lock(&cli.db.join("sync.lock"))?;
            let scope = sync::Scope {
                store: &cli.db,
                history: &history,
                listed: &Allowlist::update(&allowlist, &copy)?,
                rules,
                relays: &relays,
                outbox: !no_outbox,
                time: minutes.map(|minutes| Duration::from_secs(minutes * 60)),
                site: site.as_deref(),
            };
            let mut journal = Journal::load(&cli.db.join("journal.jsonl"))?;
            sync::run(&db, &follows()?, &mut journal, &scope).await
        }
        Command::Halo { proofs } => {
            let listed = Allowlist::load(&copy)?;
            let reporters = Reporters::load(&db).await?;
            let lists = Lists::new(&listed, follows()?.followers(), reporters, rules);
            let halo = match proofs {
                true => serde_json::to_string(&proven(&lists))?,
                false => serde_json::to_string(&lists.halo)?,
            };
            println!("{halo}");
            Ok(())
        }
        Command::Site { out } => {
            let listed = Allowlist::load(&copy)?;
            let reporters = Reporters::load(&db).await?;
            let lists = Lists::new(&listed, follows()?.followers(), reporters, rules);
            let cases = Cases::new(&db, &lists).await?;
            let stats = Stats::new(&db, &listed.keys, &Checks::load(&cli.db)?).await?;
            site::write(&db, &lists, &cases, &stats, &out).await
        }
        Command::Relay {
            listen,
            key,
            website,
        } => {
            let provider = Provider::load(&key, website)?;
            relay::run(db, &cli.db, listen, provider).await
        }
    }
}

/// The follow list of each person on the list who follows a key, for each key of the halo.
fn proven<'a>(lists: &'a Lists) -> BTreeMap<&'a PublicKey, BTreeMap<PublicKey, EventId>> {
    let followers = |key| lists.followers(key).map(|by| (by.key, by.proof)).collect();
    lists.halo.keys().map(|key| (key, followers(key))).collect()
}

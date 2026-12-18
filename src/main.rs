mod authors;
mod exclusions;
mod files;
mod frontier;
mod index;
mod list;
mod network;
mod outbox;
mod review;
mod seeds;
mod site;
mod store;
mod sync;

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Result, anyhow};
use clap::{Parser, Subcommand};
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::RelayUrl;

use crate::exclusions::Exclusions;
use crate::index::Rules;
use crate::list::List;

const DEFAULT_RELAYS: [&str; 2] = ["wss://relay.primal.net", "wss://relay.ditto.pub"];

#[derive(Parser)]
#[command(about = "Lists of Nostr public keys you can trust")]
struct Cli {
    /// Local event store
    #[arg(long, global = true, default_value = "data/events")]
    db: PathBuf,

    /// Keys the network starts from, one npub per line
    #[arg(long, global = true, default_value = "seeds.txt")]
    seeds: PathBuf,

    /// Keys taken out by hand, one per line, or with `engagement` after the key to only
    /// stop its engagement from counting
    #[arg(long, global = true, default_value = "exclusions.txt")]
    exclusions: PathBuf,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Crawl from the seeds: download what the keys they reach signed, and what others
    /// did with their works
    Sync {
        /// Relay to ask about every key that the seeds reach (repeatable)
        #[arg(long = "relay", default_values = DEFAULT_RELAYS)]
        relays: Vec<RelayUrl>,

        /// Only read from the `--relay` relays, without following NIP-65 relay lists
        #[arg(long)]
        no_outbox: bool,

        /// Only go back this many days for what is met for the first time
        #[arg(long)]
        days: Option<u64>,

        /// Ask for everything again, not only for what came since the last sync
        #[arg(long)]
        full: bool,

        /// Give up after this many minutes
        #[arg(long)]
        timeout: Option<u64>,

        /// Skip the download of works and engagement, only refresh the profiles the review shows
        #[arg(long)]
        profiles_only: bool,
    },
    /// Delete the works and the engagement older than a number of days
    Prune {
        /// How many days to keep
        #[arg(long)]
        days: u64,
    },
    /// Build a list from the local store
    Authors {
        /// Which list to build
        #[arg(long, value_enum, default_value_t = List::Articles)]
        list: List,

        /// Keys of the network that must count, from outside the author's own group and
        /// reached from the seeds by chains of engagement that share no key
        #[arg(long, default_value_t = 2)]
        min_engagers: usize,

        /// Print the list as JSON, with the ids of the events that prove each membership
        #[arg(long)]
        json: bool,
    },
    /// Print a list as Markdown, with names, works and who engaged, to read by hand
    Review {
        /// Which list to print
        #[arg(long, value_enum, default_value_t = List::Articles)]
        list: List,

        /// Keys of the network that must count, from outside the author's own group and
        /// reached from the seeds by chains of engagement that share no key
        #[arg(long, default_value_t = 2)]
        min_engagers: usize,

        /// Only show this many authors
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Write the lists as JSON for the website in `site/`
    Site {
        /// Where the website reads its data
        #[arg(long, default_value = "site/data")]
        out: PathBuf,

        /// Keys of the network that must count, from outside the author's own group and
        /// reached from the seeds by chains of engagement that share no key
        #[arg(long, default_value_t = 2)]
        min_engagers: usize,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    std::fs::create_dir_all(&cli.db)?;
    let db = NostrLmdb::open(&cli.db).await?;
    let rules = |min_engagers| {
        anyhow::Ok(Rules {
            seeds: seeds::load(&cli.seeds)?,
            exclusions: Exclusions::load(&cli.exclusions)?,
            min_engagers,
        })
    };

    match cli.command {
        Command::Sync {
            relays,
            no_outbox,
            days,
            full,
            timeout,
            profiles_only,
        } => {
            let _lock = files::lock(&cli.db.join("sync.lock"))?;
            let state = cli.db.join("sync.json");
            let scope = sync::Scope {
                relays: &relays,
                seeds: &seeds::load(&cli.seeds)?,
                exclusions: &Exclusions::load(&cli.exclusions)?,
                outbox: !no_outbox,
                days,
                full,
                profiles_only,
            };
            let sync = sync::run(&db, &state, &scope);
            match timeout {
                Some(minutes) => tokio::time::timeout(Duration::from_secs(minutes * 60), sync)
                    .await
                    .map_err(|_| anyhow!("the sync did not finish in {minutes} minutes"))?,
                None => sync.await,
            }
        }
        Command::Prune { days } => {
            let _lock = files::lock(&cli.db.join("sync.lock"))?;
            sync::prune(&db, &cli.db.join("sync.json"), days).await
        }
        Command::Review {
            list,
            min_engagers,
            limit,
        } => review::run(&db, list, &rules(min_engagers)?, limit).await,
        Command::Authors {
            list,
            min_engagers,
            json,
        } => authors::run(&db, list, &rules(min_engagers)?, json).await,
        Command::Site { out, min_engagers } => site::run(&db, &rules(min_engagers)?, &out).await,
    }
}

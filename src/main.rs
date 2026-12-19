mod authors;
mod cases;
mod circles;
mod directory;
mod exclusions;
mod files;
mod follows;
mod index;
mod journal;
mod list;
mod network;
mod outbox;
mod people;
mod queue;
mod relay;
mod review;
mod seeds;
mod site;
mod store;
mod sweep;
mod sync;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::{Parser, Subcommand};
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::RelayUrl;

use crate::exclusions::Exclusions;
use crate::follows::Follows;
use crate::index::Rules;
use crate::journal::Journal;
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
    /// stop its engagement from counting, or `reports` to only take it off the reporters
    #[arg(long, global = true, default_value = "exclusions.txt")]
    exclusions: PathBuf,

    /// Keys whose opinions on the reports show with their name on the website, one per line
    #[arg(long, global = true, default_value = "moderators.txt")]
    moderators: PathBuf,

    /// How many independent keys must engage with the work of an author: seeds and listed
    /// keys, from outside the author's own group. Also how many must follow or answer the
    /// people around the lists
    #[arg(long, global = true, default_value_t = 2, value_parser = clap::value_parser!(u8).range(1..))]
    min_engagers: u8,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Read about the keys whose turn it is: the network every day, then the keys it
    /// engaged with or follows
    Sync {
        /// Relay to ask about every key (repeatable)
        #[arg(long = "relay", default_values = DEFAULT_RELAYS)]
        relays: Vec<RelayUrl>,

        /// Only read from the `--relay` relays, without following NIP-65 relay lists
        #[arg(long)]
        no_outbox: bool,

        /// Stop after about this many minutes, and leave the rest to the next sync
        #[arg(long)]
        minutes: Option<u64>,

        /// Write the data of the website there after each batch of keys
        #[arg(long)]
        site: Option<PathBuf>,
    },
    /// Build a list from the local store
    Authors {
        /// Which list to build
        #[arg(long, value_enum, default_value_t = List::Articles)]
        list: List,

        /// Print the list as JSON, with the ids of the events that prove each membership
        #[arg(long)]
        json: bool,
    },
    /// Print a list as Markdown, with names, works and who engaged, to read by hand
    Review {
        /// Which list to print
        #[arg(long, value_enum, default_value_t = List::Articles)]
        list: List,

        /// Only show this many authors
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Print the people who engage with the works of a list, and that keys of the network
    /// follow or answered
    Engagers {
        /// Which works they engage with
        #[arg(long, value_enum, default_value_t = List::Articles)]
        list: List,

        /// Print them as JSON, with the ids of the events that prove it
        #[arg(long)]
        json: bool,
    },
    /// Print the halo of a list: the keys that several people on it follow
    Halo {
        /// Which list
        #[arg(long, value_enum, default_value_t = List::Articles)]
        list: List,

        /// The halo of the people who engage with the works of the list, instead of the halo
        /// of the list itself
        #[arg(long)]
        engagers: bool,

        /// Print it as JSON, with the ids of the follow lists that prove it
        #[arg(long)]
        json: bool,
    },
    /// Write the lists as JSON for the website in `site/`
    Site {
        /// Where the website reads its data
        #[arg(long, default_value = "site/data")]
        out: PathBuf,
    },
    /// Serve the profiles, the relay lists and the reports of the people around the lists as
    /// a read-only Nostr relay, with search
    Relay {
        /// Where to listen. A web server in front of it takes care of TLS
        #[arg(long, default_value = "127.0.0.1:7777")]
        listen: SocketAddr,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    std::fs::create_dir_all(&cli.db)?;
    let db = NostrLmdb::open(&cli.db).await?;
    let rules = &Rules {
        seeds: seeds::load(&cli.seeds)?,
        exclusions: Exclusions::load(&cli.exclusions)?,
        min_engagers: cli.min_engagers.into(),
        moderators: seeds::moderators(&cli.moderators)?,
    };
    let journal = cli.db.join("journal.jsonl");
    // Reading all of them takes seconds, and the lists of works do not need them.
    let follows = || Follows::open(&cli.db.join("follows"));

    match cli.command {
        Command::Sync {
            relays,
            no_outbox,
            minutes,
            site,
        } => {
            let _lock = files::lock(&cli.db.join("sync.lock"))?;
            let scope = sync::Scope {
                store: &cli.db,
                relays: &relays,
                rules,
                outbox: !no_outbox,
                time: minutes.map(|minutes| Duration::from_secs(minutes * 60)),
                site: site.as_deref(),
            };
            sync::run(&db, &follows()?, &mut Journal::load(&journal)?, &scope).await
        }
        Command::Review { list, limit } => review::run(&db, list, rules, limit).await,
        Command::Authors { list, json } => authors::run(&db, list, rules, json).await,
        Command::Engagers { list, json } => {
            people::engagers(&db, &follows()?, rules, list, json).await
        }
        Command::Halo {
            list,
            engagers,
            json,
        } => people::halo(&db, &follows()?, rules, list, engagers, json).await,
        Command::Site { out } => {
            site::run(&db, &follows()?, rules, &Journal::load(&journal)?, &out).await
        }
        Command::Relay { listen } => relay::run(db, &cli.db, listen).await,
    }
}

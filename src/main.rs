mod authors;
mod index;
mod list;
mod network;
mod outbox;
mod review;
mod site;
mod sync;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::RelayUrl;

use crate::list::List;

const DEFAULT_RELAYS: [&str; 3] = [
    "wss://relay.primal.net",
    "wss://relay.damus.io",
    "wss://relay.ditto.pub",
];

#[derive(Parser)]
#[command(about = "Lists of Nostr public keys you can trust")]
struct Cli {
    /// Local event store
    #[arg(long, global = true, default_value = "data/events")]
    db: PathBuf,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Download articles, specs, themes, the engagement around them, and reports
    Sync {
        /// Relay to read everything from (repeatable)
        #[arg(long = "relay", default_values = DEFAULT_RELAYS)]
        relays: Vec<RelayUrl>,

        /// Only read from the `--relay` relays, without following NIP-65 relay lists
        #[arg(long)]
        no_outbox: bool,

        /// Only go back this many days
        #[arg(long)]
        days: Option<u64>,

        /// Skip the download of works and engagement, only refresh the profiles the review shows
        #[arg(long)]
        profiles_only: bool,
    },
    /// Build a list from the local store
    Authors {
        /// Which list to build
        #[arg(long, value_enum, default_value_t = List::Articles)]
        list: List,

        /// Distinct keys that must count: from outside the author's own group, or for a reporter of the network
        #[arg(long, default_value_t = 1)]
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

        /// Distinct keys that must count: from outside the author's own group, or for a reporter of the network
        #[arg(long, default_value_t = 1)]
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

        /// Distinct keys that must count: from outside the author's own group, or for a reporter of the network
        #[arg(long, default_value_t = 1)]
        min_engagers: usize,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    std::fs::create_dir_all(&cli.db)?;
    let db = NostrLmdb::open(&cli.db).await?;

    match cli.command {
        Command::Sync {
            relays,
            no_outbox,
            days,
            profiles_only,
        } => sync::run(&db, &relays, !no_outbox, days, profiles_only).await,
        Command::Review {
            list,
            min_engagers,
            limit,
        } => review::run(&db, list, min_engagers, limit).await,
        Command::Authors {
            list,
            min_engagers,
            json,
        } => authors::run(&db, list, min_engagers, json).await,
        Command::Site { out, min_engagers } => site::run(&db, min_engagers, &out).await,
    }
}

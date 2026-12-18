mod authors;
mod sync;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use nostr_lmdb::NostrLmdb;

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
    /// Download articles and the engagement around them
    Sync {
        /// Relay to read from (repeatable)
        #[arg(long = "relay", default_values = DEFAULT_RELAYS)]
        relays: Vec<String>,

        /// Only go back this many days
        #[arg(long)]
        days: Option<u64>,
    },
    /// Build the article authors list from the local store
    Authors {
        /// Distinct other keys that must have engaged with the author's articles
        #[arg(long, default_value_t = 1)]
        min_engagers: usize,

        /// Print the list as JSON, with the ids of the events that prove each membership
        #[arg(long)]
        json: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    std::fs::create_dir_all(&cli.db)?;
    let db = NostrLmdb::open(&cli.db).await?;

    match cli.command {
        Command::Sync { relays, days } => sync::run(&db, &relays, days).await,
        Command::Authors { min_engagers, json } => authors::run(&db, min_engagers, json).await,
    }
}

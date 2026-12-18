use anyhow::Result;
use clap::ValueEnum;
use nostr_sdk::prelude::*;

const ARTICLE_VIEWER: &str = "https://njump.me";
const SPEC_VIEWER: &str = "https://openspecs.uid.ovh/spec";

/// A list of authors, named after the kind of work that earns a place on it.
#[derive(Clone, Copy, ValueEnum)]
pub enum List {
    Articles,
    Specs,
}

impl List {
    pub const ALL: [List; 2] = [List::Articles, List::Specs];

    pub fn kind(self) -> Kind {
        match self {
            List::Articles => Kind::LongFormTextNote,
            List::Specs => Kind::from_u16(30817),
        }
    }

    pub fn noun(self) -> &'static str {
        match self {
            List::Articles => "article",
            List::Specs => "spec",
        }
    }

    pub fn plural(self) -> &'static str {
        match self {
            List::Articles => "articles",
            List::Specs => "specs",
        }
    }

    /// Where a human can read the work.
    pub fn url(self, work: &Coordinate) -> Result<String> {
        let slug = |c: char| c.is_ascii_alphanumeric() || "-._~".contains(c);
        if matches!(self, List::Specs) && work.identifier.chars().all(slug) {
            let npub = work.public_key.to_bech32()?;
            return Ok(format!("{SPEC_VIEWER}/{npub}/{}", work.identifier));
        }
        let naddr = Nip19Coordinate::new(work.clone(), []).to_bech32()?;
        Ok(format!("{ARTICLE_VIEWER}/{naddr}"))
    }
}

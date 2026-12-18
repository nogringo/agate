use anyhow::Result;
use clap::ValueEnum;
use nostr_sdk::prelude::*;

const VIEWER: &str = "https://njump.me";
const SPEC_VIEWER: &str = "https://openspecs.uid.ovh/spec";

/// A list of authors, named after the kind of work that earns a place on it.
#[derive(Clone, Copy, ValueEnum)]
pub enum List {
    Articles,
    Specs,
    Themes,
}

impl List {
    pub const ALL: [List; 3] = [List::Articles, List::Specs, List::Themes];

    pub fn kind(self) -> Kind {
        match self {
            List::Articles => Kind::LongFormTextNote,
            List::Specs => Kind::from_u16(30817),
            List::Themes => Kind::from_u16(36767),
        }
    }

    pub fn plural(self) -> &'static str {
        match self {
            List::Articles => "articles",
            List::Specs => "specs",
            List::Themes => "themes",
        }
    }

    pub fn people(self) -> &'static str {
        match self {
            List::Articles => "article authors",
            List::Specs => "spec authors",
            List::Themes => "theme creators",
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
        Ok(format!("{VIEWER}/{naddr}"))
    }
}

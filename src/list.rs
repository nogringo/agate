use anyhow::Result;
use clap::ValueEnum;
use nostr_sdk::prelude::*;

use crate::index::{COMMENT, CONFIRMATION, REACTION, REPLY, ZAP};

const VIEWER: &str = "https://njump.me";
const SPEC_VIEWER: &str = "https://openspecs.uid.ovh/spec";

/// A list of keys, named after the kind of work that earns a place on it.
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum List {
    Articles,
    Specs,
    Themes,
    Reporters,
}

impl List {
    pub const ALL: [List; 4] = [List::Articles, List::Specs, List::Themes, List::Reporters];

    pub fn kind(self) -> Kind {
        match self {
            List::Articles => Kind::LongFormTextNote,
            List::Specs => Kind::from_u16(30817),
            List::Themes => Kind::from_u16(36767),
            List::Reporters => Kind::Reporting,
        }
    }

    pub fn plural(self) -> &'static str {
        match self {
            List::Articles => "articles",
            List::Specs => "specs",
            List::Themes => "themes",
            List::Reporters => "reports",
        }
    }

    pub fn people(self) -> &'static str {
        match self {
            List::Articles => "article authors",
            List::Specs => "spec authors",
            List::Themes => "theme creators",
            List::Reporters => "reporters",
        }
    }

    /// What other keys do that earns a place on the list.
    pub fn actions(self) -> &'static [usize] {
        match self {
            List::Reporters => &[CONFIRMATION],
            _ => &[COMMENT, REPLY, REACTION, ZAP],
        }
    }

    /// The keys that count, as in "at least 1 key of the network confirming their reports".
    pub fn counted(self) -> String {
        match self {
            List::Reporters => "of the network confirming their reports".to_owned(),
            _ => format!(
                "from outside their own group engaging with their {}",
                self.plural()
            ),
        }
    }

    /// The keys that do not count.
    pub fn set_aside(self) -> &'static str {
        match self {
            List::Reporters => "Not in the network",
            _ => "Own group",
        }
    }

    /// Where a human can read the work. For a report it is the profile of the key reported.
    pub fn url(self, work: &Coordinate) -> Result<String> {
        if self == List::Reporters {
            let reported = PublicKey::from_hex(&work.identifier)?;
            return Ok(format!("{VIEWER}/{}", reported.to_bech32()?));
        }
        let slug = |c: char| c.is_ascii_alphanumeric() || "-._~".contains(c);
        if self == List::Specs && work.identifier.chars().all(slug) {
            let npub = work.public_key.to_bech32()?;
            return Ok(format!("{SPEC_VIEWER}/{npub}/{}", work.identifier));
        }
        let naddr = Nip19Coordinate::new(work.clone(), []).to_bech32()?;
        Ok(format!("{VIEWER}/{naddr}"))
    }
}

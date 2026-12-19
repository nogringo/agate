use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use nostr_sdk::prelude::*;

use crate::files;

/// The follow list (`kind:3`) of each key of the network, one file per key. The event store
/// indexes every key that an event names, which made these lists half of its size.
pub struct Follows {
    folder: PathBuf,
}

impl Follows {
    pub fn open(folder: &Path) -> Result<Self> {
        std::fs::create_dir_all(folder)?;
        Ok(Self {
            folder: folder.to_owned(),
        })
    }

    fn path(&self, key: &PublicKey) -> PathBuf {
        self.folder.join(format!("{key}.json"))
    }

    /// Keeps the list unless a newer one of the same key is there.
    pub fn save(&self, list: &Event) -> Result<()> {
        let path = self.path(&list.pubkey);
        let known = read(&path)?;
        if known.is_none_or(|known| known.created_at < list.created_at) {
            files::replace(&path, list.as_json().as_bytes())?;
        }
        Ok(())
    }

    /// The keys that `key` follows.
    pub fn of(&self, key: &PublicKey) -> Result<BTreeSet<PublicKey>> {
        let list = read(&self.path(key))?;
        Ok(list
            .map(|list| list.tags.public_keys().collect())
            .unwrap_or_default())
    }

    /// Deletes the lists of the keys that are not in `network`.
    pub fn sweep(&self, network: &BTreeSet<PublicKey>) -> Result<()> {
        for file in std::fs::read_dir(&self.folder)? {
            let path = file?.path();
            let name = path.file_stem().and_then(|name| name.to_str());
            let key = name.and_then(|name| PublicKey::from_hex(name).ok());
            if key.is_none_or(|key| !network.contains(&key)) {
                std::fs::remove_file(path)?;
            }
        }
        Ok(())
    }
}

fn read(path: &Path) -> Result<Option<Event>> {
    match std::fs::read(path) {
        Ok(json) => {
            let list = Event::from_json(json);
            list.map(Some)
                .with_context(|| format!("{} is damaged: delete it", path.display()))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_newest_list_of_each_key_of_the_network() -> Result<()> {
        let (ann, bob) = (Keys::generate(), Keys::generate());
        let [old, new] = std::array::from_fn(|_| Keys::generate().public_key());
        let folder = std::env::temp_dir().join(format!("agate-test-{}", ann.public_key()));
        let follows = Follows::open(&folder)?;
        let list = |of: &Keys, followed, at| {
            EventBuilder::new(Kind::ContactList, "")
                .tag(Tag::public_key(followed))
                .custom_created_at(Timestamp::from_secs(at))
                .finalize(of)
        };
        follows.save(&list(&ann, new, 20)?)?;
        follows.save(&list(&ann, old, 10)?)?;
        follows.save(&list(&bob, old, 10)?)?;
        assert_eq!(follows.of(&ann.public_key())?, BTreeSet::from([new]));

        follows.sweep(&BTreeSet::from([ann.public_key()]))?;
        assert_eq!(follows.of(&ann.public_key())?, BTreeSet::from([new]));
        assert!(follows.of(&bob.public_key())?.is_empty());

        std::fs::remove_dir_all(folder)?;
        Ok(())
    }
}

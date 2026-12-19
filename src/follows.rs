use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use nostr_sdk::prelude::*;

use crate::files;

/// The follow list (`kind:3`) of each key of the network and of each key that engages, one
/// file per key. The event store indexes every key that an event names, which made these
/// lists half of its size.
pub struct Follows {
    folder: PathBuf,
    /// What the files hold. They are read once: going through them all takes seconds.
    lists: RefCell<BTreeMap<PublicKey, FollowList>>,
}

struct FollowList {
    id: EventId,
    created_at: Timestamp,
    followed: Vec<PublicKey>,
}

impl FollowList {
    fn of(list: &Event) -> Self {
        let followed: BTreeSet<PublicKey> = list.tags.public_keys().collect();
        let others = followed.into_iter().filter(|key| *key != list.pubkey);
        Self {
            id: list.id,
            created_at: list.created_at,
            followed: others.collect(),
        }
    }
}

impl Follows {
    pub fn open(folder: &Path) -> Result<Self> {
        std::fs::create_dir_all(folder)?;
        let mut lists = BTreeMap::new();
        for file in std::fs::read_dir(folder)? {
            let path = file?.path();
            // A file that a crash cut short keeps the name it was written under.
            if path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                let list = Event::from_json(std::fs::read(&path)?)
                    .with_context(|| format!("{} is damaged: delete it", path.display()))?;
                lists.insert(list.pubkey, FollowList::of(&list));
            }
        }
        Ok(Self {
            folder: folder.to_owned(),
            lists: RefCell::new(lists),
        })
    }

    fn path(&self, key: &PublicKey) -> PathBuf {
        self.folder.join(format!("{key}.json"))
    }

    /// Keeps the list unless a newer one of the same key is there.
    pub fn save(&self, list: &Event) -> Result<()> {
        let mut lists = self.lists.borrow_mut();
        let known = lists.get(&list.pubkey);
        if known.is_none_or(|known| known.created_at < list.created_at) {
            files::replace(&self.path(&list.pubkey), list.as_json().as_bytes())?;
            lists.insert(list.pubkey, FollowList::of(list));
        }
        Ok(())
    }

    /// Who follows whom, the other way around.
    pub fn followers(&self) -> Followers {
        let mut followers = Followers::default();
        for (key, list) in self.lists.borrow().iter() {
            followers.add(*key, list);
        }
        followers
    }

    /// Deletes the lists of the keys that are not in `kept`.
    pub fn sweep(&self, kept: &BTreeSet<PublicKey>) -> Result<()> {
        let mut lists = self.lists.borrow_mut();
        let dropped = lists.keys().filter(|key| !kept.contains(key));
        let dropped: Vec<PublicKey> = dropped.copied().collect();
        for key in dropped {
            std::fs::remove_file(self.path(&key))?;
            lists.remove(&key);
        }
        Ok(())
    }
}

/// Who follows each key, among the keys whose follow list is known. These belong to the
/// network or only engage with it, so each use says who counts.
#[derive(Default)]
pub struct Followers {
    lists: Vec<Follower>,
    /// The followers of each key, by position in `lists`: there are millions of them.
    of: HashMap<PublicKey, Vec<u32>>,
}

/// A key that follows others, with the follow list that proves it.
pub struct Follower {
    pub key: PublicKey,
    pub proof: EventId,
    pub created_at: Timestamp,
}

impl Followers {
    fn add(&mut self, key: PublicKey, list: &FollowList) {
        let position = self.lists.len() as u32;
        self.lists.push(Follower {
            key,
            proof: list.id,
            created_at: list.created_at,
        });
        for followed in &list.followed {
            self.of.entry(*followed).or_default().push(position);
        }
    }

    #[cfg(test)]
    pub fn from_lists(lists: &[Event]) -> Self {
        let mut followers = Self::default();
        for list in lists {
            followers.add(list.pubkey, &FollowList::of(list));
        }
        followers
    }

    /// The keys that follow others.
    pub fn iter(&self) -> impl Iterator<Item = &Follower> {
        self.lists.iter()
    }

    pub fn of(&self, key: &PublicKey) -> impl Iterator<Item = &Follower> {
        let positions = self.of.get(key).into_iter().flatten();
        positions.map(|position| &self.lists[*position as usize])
    }

    /// How many of those that `counts` picks follow each key, without the keys that fewer
    /// than `least` of them follow.
    pub fn count(
        &self,
        counts: impl Fn(&PublicKey) -> bool,
        least: usize,
    ) -> BTreeMap<PublicKey, usize> {
        let counted: Vec<bool> = self.lists.iter().map(|by| counts(&by.key)).collect();
        let count = |by: &Vec<u32>| by.iter().filter(|at| counted[**at as usize]).count();
        let followed = self.of.iter().map(|(key, by)| (*key, count(by)));
        followed.filter(|(_, count)| *count >= least).collect()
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
        let who_follows = |follows: &Follows, key| -> Vec<PublicKey> {
            let followers = follows.followers();
            followers.of(key).map(|by| by.key).collect()
        };
        assert_eq!(who_follows(&follows, &new), [ann.public_key()]);
        assert_eq!(who_follows(&follows, &old), [bob.public_key()]);
        let of_ann = |key: &PublicKey| *key == ann.public_key();
        let counted = follows.followers().count(of_ann, 1);
        assert_eq!(counted, BTreeMap::from([(new, 1)]));

        follows.sweep(&BTreeSet::from([ann.public_key()]))?;
        // The files say the same as what is kept in memory.
        for follows in [follows, Follows::open(&folder)?] {
            assert_eq!(who_follows(&follows, &new), [ann.public_key()]);
            assert!(who_follows(&follows, &old).is_empty());
        }

        std::fs::remove_dir_all(folder)?;
        Ok(())
    }
}

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use nostr_sdk::prelude::*;

use crate::files;

/// The follow list (`kind:3`) of each key on the list, one file per key. The event store
/// indexes every key that an event names, which made these lists half of its size.
pub struct Follows {
    folder: PathBuf,
    /// What the files hold. They are read once: going through them all takes seconds.
    lists: RefCell<BTreeMap<PublicKey, FollowList>>,
}

#[derive(Clone)]
struct FollowList {
    by: Follower,
    followed: Vec<PublicKey>,
}

/// A key that follows others, with the follow list that proves it.
#[derive(Clone, Copy)]
pub struct Follower {
    pub key: PublicKey,
    pub proof: EventId,
    pub created_at: Timestamp,
}

/// Whether each key can exist. The check is slow, and many lists name the same keys.
#[derive(Default)]
struct Checked(HashMap<PublicKey, bool>);

impl Checked {
    fn exists(&mut self, key: &PublicKey) -> bool {
        let check = || key.xonly().is_ok();
        *self.0.entry(*key).or_insert_with(check)
    }
}

impl FollowList {
    fn of(list: &Event, checked: &mut Checked) -> Self {
        let followed: BTreeSet<PublicKey> = list.tags.public_keys().collect();
        // `public_keys` lets through any 32 bytes, mistyped keys included.
        let others = followed
            .into_iter()
            .filter(|key| *key != list.pubkey && checked.exists(key));
        Self {
            by: Follower {
                key: list.pubkey,
                proof: list.id,
                created_at: list.created_at,
            },
            followed: others.collect(),
        }
    }
}

impl Follows {
    pub fn open(folder: &Path) -> Result<Self> {
        std::fs::create_dir_all(folder)?;
        let mut lists = BTreeMap::new();
        let mut checked = Checked::default();
        for file in std::fs::read_dir(folder)? {
            let path = file?.path();
            // A file that a crash cut short keeps the name it was written under.
            if path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                let list = Event::from_json(std::fs::read(&path)?)
                    .with_context(|| format!("{} is damaged: delete it", path.display()))?;
                lists.insert(list.pubkey, FollowList::of(&list, &mut checked));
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
        if known.is_none_or(|known| known.by.created_at < list.created_at) {
            files::replace(&self.path(&list.pubkey), list.as_json().as_bytes())?;
            lists.insert(list.pubkey, FollowList::of(list, &mut Checked::default()));
        }
        Ok(())
    }

    /// Who follows whom, the other way around.
    pub fn followers(&self) -> Followers {
        Followers::of_lists(self.lists.borrow().values())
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

/// Who follows each key, among the keys whose follow list is known.
#[derive(Default)]
pub struct Followers(BTreeMap<PublicKey, Vec<Follower>>);

impl Followers {
    fn of_lists<'a>(lists: impl Iterator<Item = &'a FollowList>) -> Self {
        let mut followers = Self::default();
        for list in lists {
            for followed in &list.followed {
                followers.0.entry(*followed).or_default().push(list.by);
            }
        }
        followers
    }

    #[cfg(test)]
    pub fn from_lists(lists: &[Event]) -> Self {
        let mut checked = Checked::default();
        let lists = lists.iter().map(|list| FollowList::of(list, &mut checked));
        Self::of_lists(Vec::from_iter(lists).iter())
    }

    /// Only counts the followers that `counts` picks, and forgets the keys left without any.
    pub fn retain(&mut self, counts: impl Fn(&PublicKey) -> bool) {
        self.0.retain(|_, by| {
            by.retain(|by| counts(&by.key));
            !by.is_empty()
        });
    }

    pub fn of(&self, key: &PublicKey) -> impl ExactSizeIterator<Item = &Follower> {
        self.0
            .get(key)
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&PublicKey, &[Follower])> {
        self.0.iter().map(|(key, by)| (key, by.as_slice()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_out_the_keys_that_cannot_exist() -> Result<()> {
        let real = Keys::generate().public_key();
        let mistyped = "f776bcc12271be79fc71b655f3cbfeb3a8a169f33ee1335fcc0c22829901da0a";
        let mistyped = PublicKey::from_hex(mistyped)?;
        let list = || {
            EventBuilder::new(Kind::ContactList, "")
                .tags([real, mistyped].map(Tag::public_key))
                .finalize(&Keys::generate())
        };
        let followers = Followers::from_lists(&[list()?, list()?]);
        assert_eq!(followers.of(&real).len(), 2);
        assert_eq!(followers.of(&mistyped).len(), 0);
        Ok(())
    }

    #[test]
    fn keeps_the_newest_list_of_each_key() -> Result<()> {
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
            follows.followers().of(key).map(|by| by.key).collect()
        };
        assert_eq!(who_follows(&follows, &new), [ann.public_key()]);
        assert_eq!(who_follows(&follows, &old), [bob.public_key()]);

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

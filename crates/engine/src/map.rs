use alloc::{
    collections::{BTreeMap, btree_map},
    sync::Arc,
    vec::Vec,
};
use core::{
    borrow::Borrow,
    cmp::Ordering,
    fmt::{self, Debug, Formatter},
    iter::Peekable,
};

/// Like a [`BTreeMap`], but a clone shares everything with the original, except for what changes later.
/// So a copy of a large map costs nothing, nor does finding out how the two differ.
#[derive(Clone)]
pub struct Map<K, V> {
    base: Arc<BTreeMap<K, V>>,
    /// What is different in this one. `None` if it is not in here.
    changes: BTreeMap<K, Option<V>>,
}

impl<K, V> Default for Map<K, V> {
    fn default() -> Self {
        Self {
            base: Arc::default(),
            changes: BTreeMap::new(),
        }
    }
}

impl<K: Ord + Clone, V: Clone> Map<K, V> {
    pub fn get<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        match self.changes.get(key) {
            Some(value) => value.as_ref(),
            None => self.base.get(key),
        }
    }

    pub fn contains_key(&self, key: &K) -> bool {
        self.get(key).is_some()
    }

    pub fn insert(&mut self, key: K, value: V) {
        match self.own() {
            Some(base) => _ = base.insert(key, value),
            None => _ = self.changes.insert(key, Some(value)),
        }
    }

    pub fn remove(&mut self, key: &K) -> Option<V> {
        if let Some(base) = self.own() {
            return base.remove(key);
        }
        if !self.base.contains_key(key) {
            return self.changes.remove(key).flatten();
        }
        let changed = self.changes.insert(key.clone(), None);
        changed.unwrap_or_else(|| self.base.get(key).cloned())
    }

    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        if self.own().is_none() && !self.changes.contains_key(key) {
            let value = self.base.get(key)?.clone();
            self.changes.insert(key.clone(), Some(value));
        }
        match self.changes.is_empty() {
            true => Arc::get_mut(&mut self.base)?.get_mut(key),
            false => self.changes.get_mut(key)?.as_mut(),
        }
    }

    /// The base with all changes in it, if no other map needs it as it is. Before there are so many
    /// changes that they are in the way, this one gets a base of its own.
    fn own(&mut self) -> Option<&mut BTreeMap<K, V>> {
        if self.changes.len() > self.base.len() / 4 && Arc::get_mut(&mut self.base).is_none() {
            let all = self.iter().map(|(key, value)| (key.clone(), value.clone()));
            self.base = Arc::new(all.collect());
            self.changes.clear();
        }
        let base = Arc::get_mut(&mut self.base)?;
        while let Some((key, value)) = self.changes.pop_first() {
            match value {
                Some(value) => base.insert(key, value),
                None => base.remove(&key),
            };
        }
        Some(base)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        Iter {
            base: self.base.range(..).peekable(),
            changes: self.changes.range(..).peekable(),
        }
    }

    /// Everything from `first` on.
    pub fn iter_from<'a>(
        &'a self,
        first: &K,
    ) -> impl Iterator<Item = (&'a K, &'a V)> + use<'a, K, V> {
        Iter {
            base: self.base.range(first..).peekable(),
            changes: self.changes.range(first..).peekable(),
        }
    }

    /// The keys of everything that is not the same in both maps, in order. Only takes long if neither
    /// is a clone of the other.
    pub fn differences(&self, other: &Self) -> Vec<K>
    where
        V: PartialEq,
    {
        if Arc::ptr_eq(&self.base, &other.base) {
            let mut keys: Vec<_> = self.changes.keys().chain(other.changes.keys()).collect();
            keys.sort_unstable();
            keys.dedup();
            let different = keys.into_iter().filter(|key| {
                let [ours, others] = [self, other].map(|map| map.get::<K>(key));
                ours != others
            });
            return different.cloned().collect();
        }
        let mut keys = Vec::new();
        let (mut ours, mut others) = (self.iter().peekable(), other.iter().peekable());
        loop {
            let order = match (ours.peek(), others.peek()) {
                (Some((our, _)), Some((other, _))) => our.cmp(other),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => return keys,
            };
            let our = ours.next_if(|_| order.is_le());
            let other = others.next_if(|_| order.is_ge());
            if our != other {
                keys.extend(our.or(other).map(|(key, _)| key.clone()));
            }
        }
    }
}

impl<K: Ord + Clone, V: Clone + PartialEq> PartialEq for Map<K, V> {
    fn eq(&self, other: &Self) -> bool {
        self.differences(other).is_empty()
    }
}

impl<K: Ord + Clone, V: Clone + Eq> Eq for Map<K, V> {}

impl<K: Ord + Clone + Debug, V: Clone + Debug> Debug for Map<K, V> {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

struct Iter<'a, K, V> {
    base: Peekable<btree_map::Range<'a, K, V>>,
    changes: Peekable<btree_map::Range<'a, K, Option<V>>>,
}

impl<'a, K: Ord, V> Iterator for Iter<'a, K, V> {
    type Item = (&'a K, &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let Some((changed, _)) = self.changes.peek() else {
                return self.base.next();
            };
            if let Some(unchanged) = self.base.next_if(|(key, _)| key < changed) {
                return Some(unchanged);
            }
            self.base.next_if(|(key, _)| key == changed);
            if let Some((key, Some(value))) = self.changes.next() {
                return Some((key, value));
            }
        }
    }
}

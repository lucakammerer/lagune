use alloc::{sync::Arc, vec, vec::Vec};
use core::{
    cmp::Ordering,
    fmt::{self, Debug, Formatter},
    hash::{Hash, Hasher},
};

/// How many entries a [`Part`] has on average.
const PART: u64 = 64;

/// How many more entries a [`Part`] that is full gets space for.
const SPARE: usize = 4;

/// A sorted map that shares what it has in common with its clones, see also [`Map::share`]. So a copy of
/// a large map costs almost nothing, nor does finding out how the two differ.
#[derive(Clone)]
pub struct Map<K, V> {
    /// The keys say where a part begins, see [`begins_part`], so two maps with the same entries have the
    /// same parts.
    parts: Arc<Vec<Part<K, V>>>,
}

/// Its first key and all entries. The first part has no such key, because it has whatever comes before
/// the second one, if anything.
type Part<K, V> = (Option<K>, Arc<Vec<(K, V)>>);

impl<K, V> Default for Map<K, V> {
    fn default() -> Self {
        let parts = Arc::new(vec![Part::default()]);
        Self { parts }
    }
}

impl<K: Ord + Clone + Hash, V: Clone> Map<K, V> {
    /// The part in which `key` is or would be, and where in it.
    fn find(&self, key: &K) -> (usize, Result<usize, usize>) {
        let after = |(first, _): &Part<K, V>| first.as_ref().is_none_or(|first| first <= key);
        let part = self.parts.partition_point(after) - 1;
        let entries = &self.parts[part].1;
        (part, entries.binary_search_by(|(other, _)| other.cmp(key)))
    }

    /// For a change of this map only.
    fn part_mut(&mut self, part: usize) -> &mut Vec<(K, V)> {
        Arc::make_mut(&mut Arc::make_mut(&mut self.parts)[part].1)
    }

    pub fn get(&self, key: &K) -> Option<&V> {
        let (part, position) = self.find(key);
        Some(&self.parts[part].1[position.ok()?].1)
    }

    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        let (part, position) = self.find(key);
        let position = position.ok()?;
        Some(&mut self.part_mut(part)[position].1)
    }

    pub fn contains_key(&self, key: &K) -> bool {
        self.find(key).1.is_ok()
    }

    pub fn insert(&mut self, key: K, value: V) {
        let (part, position) = self.find(&key);
        let entries = self.part_mut(part);
        let position = match position {
            Ok(position) => {
                entries[position].1 = value;
                return;
            }
            Err(position) => position,
        };
        if begins_part(&key) {
            let mut new = Vec::with_capacity(entries.len() - position + 1);
            new.push((key.clone(), value));
            new.extend(entries.drain(position..));
            entries.shrink_to_fit();
            Arc::make_mut(&mut self.parts).insert(part + 1, (Some(key), Arc::new(new)));
            return;
        }
        if entries.len() == entries.capacity() {
            // Twice as much as now would be a waste of memory.
            entries.reserve_exact(SPARE);
        }
        entries.insert(position, (key, value));
    }

    pub fn remove(&mut self, key: &K) -> Option<V> {
        let (part, position) = self.find(key);
        let position = position.ok()?;
        let (_, value) = self.part_mut(part).remove(position);
        if begins_part(key) {
            let (_, mut rest) = Arc::make_mut(&mut self.parts).remove(part);
            self.part_mut(part - 1).append(Arc::make_mut(&mut rest));
        }
        Some(value)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        let entries = self.parts.iter().flat_map(|(_, part)| part.iter());
        entries.map(|(key, value)| (key, value))
    }

    /// Everything from `first` on.
    pub fn iter_from<'a>(
        &'a self,
        first: &K,
    ) -> impl Iterator<Item = (&'a K, &'a V)> + use<'a, K, V> {
        let (part, position) = self.find(first);
        let position = position.unwrap_or_else(|position| position);
        let rest = self.parts[part + 1..].iter();
        let entries = self.parts[part].1[position..].iter();
        let entries = entries.chain(rest.flat_map(|(_, part)| part.iter()));
        entries.map(|(key, value)| (key, value))
    }

    /// Everything in the parts that `other` does not share.
    fn unshared<'a>(&'a self, other: &'a Self) -> impl Iterator<Item = &'a (K, V)> {
        let mut others = other.parts.iter().peekable();
        let parts = self.parts.iter().filter(move |(first, part)| {
            while others.next_if(|(other, _)| other < first).is_some() {}
            let is_same = |(_, other): &&Part<K, V>| Arc::ptr_eq(part, other);
            !others.peek().is_some_and(is_same)
        });
        parts.flat_map(|(_, part)| part.iter())
    }

    /// The keys of everything that is not the same in both maps, in order. Only takes long if they share
    /// little.
    pub fn differences(&self, other: &Self) -> Vec<K>
    where
        V: PartialEq,
    {
        let mut keys = Vec::new();
        let mut ours = self.unshared(other).peekable();
        let mut others = other.unshared(self).peekable();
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

    /// Shares with `other` whatever is the same in both, also if neither is a clone of the other. So they
    /// do not need twice the memory.
    pub fn share(&mut self, other: &Self)
    where
        V: PartialEq,
    {
        let mut others = other.parts.iter().peekable();
        for index in 0..self.parts.len() {
            let (first, part) = &self.parts[index];
            while others.next_if(|(other, _)| other < first).is_some() {}
            // This also compares the first keys.
            if let Some((_, other)) = others.peek()
                && !Arc::ptr_eq(part, other)
                && part == other
            {
                Arc::make_mut(&mut self.parts)[index].1 = other.clone();
            }
        }
    }
}

/// Whether `key` is the first one of a part, wherever it is. This says nothing about the key itself, but
/// is the same for every map.
fn begins_part(key: &impl Hash) -> bool {
    hash(key).is_multiple_of(PART)
}

/// The same for equal values, but others can have it too.
pub(crate) fn hash(value: &(impl Hash + ?Sized)) -> u64 {
    let mut hasher = Fnv(0xcbf2_9ce4_8422_2325);
    value.hash(&mut hasher);
    hasher.finish()
}

/// FNV-1a, because `core` has no hasher.
struct Fnv(u64);

impl Hasher for Fnv {
    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = (self.0 ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }

    /// The lower bits alone would depend on too little.
    fn finish(&self) -> u64 {
        self.0 ^ self.0 >> 32
    }
}

impl<K: Ord + Clone + Hash, V: Clone + PartialEq> PartialEq for Map<K, V> {
    fn eq(&self, other: &Self) -> bool {
        self.differences(other).is_empty()
    }
}

impl<K: Ord + Clone + Hash, V: Clone + Eq> Eq for Map<K, V> {}

impl<K: Ord + Clone + Hash + Debug, V: Clone + Debug> Debug for Map<K, V> {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;

/// Bounded O(log N) LRU cache backed by `HashMap` + monotonic tick `BTreeMap`.
#[derive(Debug, Clone)]
pub struct LruCache<K, V> {
    capacity: usize,
    tick: u64,
    map: HashMap<K, (V, u64)>,
    order: BTreeMap<u64, K>,
}

impl<K: Eq + Hash + Clone, V> LruCache<K, V> {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            tick: 0,
            map: HashMap::new(),
            order: BTreeMap::new(),
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn contains_key(&self, key: &K) -> bool {
        self.map.contains_key(key)
    }

    pub fn insert(&mut self, key: K, value: V) {
        let t = self.next_tick();
        if let Some((_, old_t)) = self.map.insert(key.clone(), (value, t)) {
            self.order.remove(&old_t);
        }
        self.order.insert(t, key);
        while self.map.len() > self.capacity {
            if let Some((_, oldest)) = self.order.pop_first() {
                self.map.remove(&oldest);
            } else {
                break;
            }
        }
    }

    pub fn get(&mut self, key: &K) -> Option<&V> {
        let old_t = self.map.get(key)?.1;
        let t = self.next_tick();
        if let Some(owned_k) = self.order.remove(&old_t) {
            self.order.insert(t, owned_k);
        }
        if let Some((val, entry_t)) = self.map.get_mut(key) {
            *entry_t = t;
            Some(val)
        } else {
            None
        }
    }

    pub fn retain(&mut self, mut f: impl FnMut(&K, &mut V) -> bool) {
        let mut removed_ticks = Vec::new();
        self.map.retain(|k, (v, t)| {
            if f(k, v) {
                true
            } else {
                removed_ticks.push(*t);
                false
            }
        });
        for t in removed_ticks {
            self.order.remove(&t);
        }
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.map.iter().map(|(k, (v, _))| (k, v))
    }
}

/// Bounded LRU set so transient thumbnail failures can eventually retry instead of sticking forever.
#[derive(Debug, Clone)]
pub struct LruSet<K> {
    inner: LruCache<K, ()>,
}

impl<K: Eq + Hash + Clone> LruSet<K> {
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: LruCache::new(capacity),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    pub fn insert(&mut self, key: K) {
        self.inner.insert(key, ());
    }

    pub fn contains(&self, key: &K) -> bool {
        self.inner.contains_key(key)
    }

    pub fn retain(&mut self, mut f: impl FnMut(&K) -> bool) {
        self.inner.retain(|k, _| f(k));
    }

    pub fn clear(&mut self) {
        self.inner.clear();
    }
}

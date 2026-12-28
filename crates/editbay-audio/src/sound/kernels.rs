use super::Point;
use serde::Serialize;

const EMPTY_SLOT: u16 = u16::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    fraction: u64,
    cutoff: u64,
    first: i64,
    end: i64,
}

impl Key {
    #[inline]
    fn hash(self) -> usize {
        let mut h = self.fraction ^ self.cutoff.rotate_left(31);
        h ^= (self.first as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        h ^= (self.end as u64).rotate_left(17);
        h ^= h >> 30;
        h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h ^= h >> 27;
        h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
        (h ^ (h >> 31)) as usize
    }
}

pub(super) struct Kernel {
    pub first_relative: i64,
    pub weights: Vec<f64>,
    pub normalization: f64,
}

struct Entry {
    key: Key,
    used: u64,
    kernel: Kernel,
}

/// Actual retained coefficient storage and reuse, excluding allocator overhead.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct KernelStats {
    pub entries: usize,
    pub metadata_bytes: usize,
    pub coefficient_bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub coefficients: u64,
}

pub(super) struct Kernels {
    entries: Vec<Entry>,
    slots: Vec<u16>,
    byte_limit: usize,
    entry_limit: usize,
    serial: u64,
    stats: KernelStats,
}

impl Kernels {
    pub fn new(byte_limit: usize, entry_limit: usize) -> Self {
        Self {
            entries: Vec::new(),
            slots: Vec::new(),
            byte_limit,
            entry_limit,
            serial: 0,
            stats: KernelStats::default(),
        }
    }

    fn slot_count(entry_limit: usize) -> Option<usize> {
        if entry_limit == 0 || entry_limit > usize::from(EMPTY_SLOT) {
            None
        } else {
            entry_limit.checked_mul(2)?.checked_next_power_of_two()
        }
    }

    #[inline]
    fn lookup(&self, key: Key) -> Option<usize> {
        if self.slots.is_empty() {
            return None;
        }
        let mask = self.slots.len() - 1;
        let mut slot = key.hash() & mask;
        loop {
            let index = self.slots[slot];
            if index == EMPTY_SLOT {
                return None;
            }
            let idx = usize::from(index);
            if self.entries[idx].key == key {
                return Some(idx);
            }
            slot = (slot + 1) & mask;
        }
    }

    fn insert_slot(&mut self, key: Key, entry_index: usize) {
        let slot_val = u16::try_from(entry_index).expect("kernel entry index exceeds u16");
        debug_assert_ne!(slot_val, EMPTY_SLOT);
        let mask = self.slots.len() - 1;
        let mut slot = key.hash() & mask;
        while self.slots[slot] != EMPTY_SLOT {
            slot = (slot + 1) & mask;
        }
        self.slots[slot] = slot_val;
    }

    fn update_slot(&mut self, key: Key, old_index: usize, new_index: usize) {
        let slot_val = u16::try_from(new_index).expect("kernel entry index exceeds u16");
        debug_assert_ne!(slot_val, EMPTY_SLOT);
        let mask = self.slots.len() - 1;
        let mut slot = key.hash() & mask;
        loop {
            debug_assert_ne!(self.slots[slot], EMPTY_SLOT);
            if usize::from(self.slots[slot]) == old_index {
                self.slots[slot] = slot_val;
                return;
            }
            slot = (slot + 1) & mask;
        }
    }

    fn remove_slot(&mut self, key: Key, entry_index: usize) {
        let mask = self.slots.len() - 1;
        let mut slot = key.hash() & mask;
        while usize::from(self.slots[slot]) != entry_index {
            debug_assert_ne!(self.slots[slot], EMPTY_SLOT);
            slot = (slot + 1) & mask;
        }
        // Backward-shift deletion avoids tombstones in linear probing.
        let mut hole = slot;
        let mut next = (hole + 1) & mask;
        while self.slots[next] != EMPTY_SLOT {
            let idx = usize::from(self.slots[next]);
            let home = self.entries[idx].key.hash() & mask;
            let dist_next = next.wrapping_sub(home) & mask;
            let dist_hole = hole.wrapping_sub(home) & mask;
            if dist_hole < dist_next {
                self.slots[hole] = self.slots[next];
                hole = next;
            }
            next = (next + 1) & mask;
        }
        self.slots[hole] = EMPTY_SLOT;
    }

    pub fn get(&mut self, point: &Point) -> Option<&Kernel> {
        if !point.fraction.is_finite() || !point.cutoff.is_finite() || point.cutoff <= 0.0 {
            return None;
        }
        let first = point.start.checked_sub(point.origin)?;
        let end = point.end.checked_sub(point.origin)?;
        let taps = end
            .checked_sub(first)
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n > 0)?;
        let key = Key {
            fraction: point.fraction.to_bits(),
            cutoff: point.cutoff.to_bits(),
            first,
            end,
        };
        self.serial = self.serial.saturating_add(1);
        if let Some(index) = self.lookup(key) {
            self.stats.hits = self.stats.hits.saturating_add(1);
            self.entries[index].used = self.serial;
            return Some(&self.entries[index].kernel);
        }
        self.stats.misses = self.stats.misses.saturating_add(1);
        let slot_count = Self::slot_count(self.entry_limit)?;
        let metadata = self
            .entry_limit
            .checked_mul(size_of::<Entry>())?
            .checked_add(slot_count.checked_mul(size_of::<u16>())?)?;
        let required = taps.checked_mul(size_of::<f64>())?;
        if metadata.checked_add(required)? > self.byte_limit {
            return None;
        }
        if self.entries.capacity() == 0 {
            self.entries = Vec::with_capacity(self.entry_limit);
            self.slots = vec![EMPTY_SLOT; slot_count];
        }
        while self.entries.len() == self.entry_limit
            || self
                .stats
                .coefficient_bytes
                .checked_add(metadata)
                .and_then(|b| b.checked_add(required))
                .is_none_or(|total| total > self.byte_limit)
        {
            let index = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(index, entry)| (entry.used, *index))
                .map(|(index, _)| index)?;
            let removed_key = self.entries[index].key;
            self.remove_slot(removed_key, index);
            let last_index = self.entries.len() - 1;
            let removed = self.entries.swap_remove(index);
            if index != last_index {
                let moved_key = self.entries[index].key;
                self.update_slot(moved_key, last_index, index);
            }
            self.stats.coefficient_bytes -= removed.kernel.weights.capacity() * size_of::<f64>();
            self.stats.evictions = self.stats.evictions.saturating_add(1);
        }
        let mut normalization = 0.;
        let mut weights = Vec::with_capacity(taps);
        let mut first_relative = key.first;
        for relative in key.first..key.end {
            if let Some(weight) = point.weight(relative) {
                if weights.is_empty() {
                    first_relative = relative;
                } else {
                    debug_assert_eq!(relative, first_relative + weights.len() as i64);
                }
                normalization += weight;
                weights.push(weight);
            }
        }
        self.stats.coefficients = self.stats.coefficients.saturating_add(weights.len() as u64);
        self.stats.coefficient_bytes += weights.capacity() * size_of::<f64>();
        let entry_index = self.entries.len();
        self.entries.push(Entry {
            key,
            used: self.serial,
            kernel: Kernel {
                first_relative,
                weights,
                normalization,
            },
        });
        self.insert_slot(key, entry_index);
        Some(&self.entries[entry_index].kernel)
    }

    pub fn stats(&self) -> KernelStats {
        KernelStats {
            entries: self.entries.len(),
            metadata_bytes: self.entries.capacity() * size_of::<Entry>()
                + self.slots.capacity() * size_of::<u16>(),
            ..self.stats
        }
    }

    pub fn clear(&mut self) {
        self.entries = Vec::new();
        self.slots = Vec::new();
        self.stats.coefficient_bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(origin: i64, fraction: f64, cutoff: f64) -> Point {
        let radius = (48. / cutoff).ceil() as i64;
        Point {
            origin,
            fraction,
            cutoff,
            start: origin - radius,
            end: origin + radius + 1,
            exact: false,
        }
    }

    #[test]
    fn exact_phase_keys_ignore_absolute_origin_but_preserve_cutoff_and_phase() {
        let mut cache = Kernels::new(512 * 1024, 2);
        let first = cache.get(&sample(0, 0.25, 0.95)).unwrap() as *const Kernel;
        for origin in [-(1i64 << 54), 1i64 << 54] {
            assert_eq!(
                first,
                cache.get(&sample(origin, 0.25, 0.95)).unwrap() as *const Kernel
            );
        }
        assert_eq!(cache.stats().hits, 2);
        let a = cache
            .get(&sample(0, 0.5, 0.95))
            .unwrap()
            .normalization
            .to_bits();
        let b = cache
            .get(&sample(0, 0.5, 0.475))
            .unwrap()
            .normalization
            .to_bits();
        assert_ne!(a, b);
        assert_eq!(cache.stats().entries, 2);
        assert_eq!(cache.stats().evictions, 1);
        cache.get(&sample(0, 0.25, 0.95)).unwrap();
        assert_eq!(cache.stats().misses, 4);
        assert_eq!(cache.stats().evictions, 2);
    }

    #[test]
    fn small_budgets_fall_back_without_retaining_any_storage() {
        for (bytes, entries) in [(0, 256), (512 * 1024, 0), (64, 1), (128, 256)] {
            let mut cache = Kernels::new(bytes, entries);
            assert!(cache.get(&sample(0, 0.5, 0.05)).is_none());
            assert_eq!(cache.stats().metadata_bytes, 0);
            assert_eq!(cache.stats().coefficient_bytes, 0);
        }
    }

    #[test]
    fn hash_index_survives_repeated_lru_evictions_and_reinsertions() {
        let mut cache = Kernels::new(512 * 1024, 8);
        for round in 0..4 {
            for phase in 0..32 {
                let frac = (phase as f64 + 0.5) / 32.0;
                let p = sample(round * 100 + phase, frac, 0.95);
                let norm = cache.get(&p).unwrap().normalization.to_bits();
                let hit_norm = cache.get(&p).unwrap().normalization.to_bits();
                assert_eq!(norm, hit_norm);
                assert!(cache.stats().entries <= 8);
            }
        }
        assert!(cache.stats().evictions >= 32 * 4 - 8);
        assert!(cache.stats().hits >= 32 * 4);
        cache.clear();
        assert_eq!(cache.stats().entries, 0);
        assert_eq!(cache.stats().metadata_bytes, 0);
        assert_eq!(cache.stats().coefficient_bytes, 0);
    }

    #[test]
    fn oversized_entry_limits_and_degenerate_points_fail_closed_without_allocation() {
        assert_eq!(Kernels::slot_count(0), None);
        assert_eq!(Kernels::slot_count(usize::from(EMPTY_SLOT)), Some(131_072));
        assert_eq!(Kernels::slot_count(usize::from(EMPTY_SLOT) + 1), None);
        assert_eq!(Kernels::slot_count(usize::MAX), None);

        let valid = sample(0, 0.25, 0.95);
        for entry_limit in [usize::from(EMPTY_SLOT) + 1, usize::MAX] {
            let mut cache = Kernels::new(usize::MAX, entry_limit);
            assert!(cache.get(&valid).is_none());
            assert_eq!(cache.stats().entries, 0);
            assert_eq!(cache.stats().metadata_bytes, 0);
            assert_eq!(cache.stats().coefficient_bytes, 0);
        }

        let degenerate = [
            Point {
                fraction: f64::NAN,
                ..valid
            },
            Point {
                fraction: f64::INFINITY,
                ..valid
            },
            Point {
                cutoff: f64::NAN,
                ..valid
            },
            Point {
                cutoff: 0.0,
                ..valid
            },
            Point {
                cutoff: -0.5,
                ..valid
            },
            Point {
                cutoff: f64::INFINITY,
                ..valid
            },
            Point {
                start: 10,
                end: 10,
                ..valid
            },
            Point {
                start: 11,
                end: 10,
                ..valid
            },
            Point {
                origin: i64::MAX,
                start: -2,
                end: 1,
                ..valid
            },
            Point {
                origin: i64::MIN,
                start: -1,
                end: 1,
                ..valid
            },
            Point {
                origin: 0,
                start: i64::MIN,
                end: i64::MAX,
                ..valid
            },
        ];
        let mut cache = Kernels::new(512 * 1024, 8);
        for bad in degenerate {
            assert!(cache.get(&bad).is_none());
            assert_eq!(cache.stats().hits, 0);
            assert_eq!(cache.stats().misses, 0);
            assert_eq!(cache.stats().entries, 0);
            assert_eq!(cache.stats().metadata_bytes, 0);
        }
    }

    #[test]
    fn byte_limit_boundary_and_usize_max_budget_evict_cleanly() {
        let p1 = sample(0, 0.25, 0.95);
        let p2 = sample(0, 0.5, 0.95);
        let slot_count = Kernels::slot_count(4).unwrap();
        let metadata = 4 * size_of::<Entry>() + slot_count * size_of::<u16>();
        let single_coeff = p1.taps() * size_of::<f64>();
        let exact_one_entry_limit = metadata + single_coeff;

        let mut bounded = Kernels::new(exact_one_entry_limit, 4);
        assert!(bounded.get(&p1).is_some());
        assert_eq!(bounded.stats().entries, 1);
        assert!(bounded.get(&p2).is_some());
        assert_eq!(bounded.stats().entries, 1);
        assert_eq!(bounded.stats().evictions, 1);
        assert!(
            bounded.stats().metadata_bytes + bounded.stats().coefficient_bytes
                <= exact_one_entry_limit
        );

        let mut max_budget = Kernels::new(usize::MAX, 2);
        for phase in 0..8 {
            let p = sample(phase, (phase as f64 + 0.25) / 8.0, 0.95);
            let norm = max_budget.get(&p).unwrap().normalization.to_bits();
            assert_eq!(norm, max_budget.get(&p).unwrap().normalization.to_bits());
            assert!(max_budget.stats().entries <= 2);
        }
        assert_eq!(max_budget.stats().evictions, 6);
    }
}

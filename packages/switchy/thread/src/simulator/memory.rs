//! Weak memory: which store an atomic load may return.
//!
//! With [`super::Config::weak_memory`], every atomic location keeps a short history of its
//! stores and every simulated thread a vector clock. A load may return any store that the Rust
//! (C++20) memory model allows: not older than what the thread already saw of the location
//! (coherence), and not older than the latest store that happens before it. The scheduler's
//! seeded generator picks among those, so weak behaviour replays like everything else.
//!
//! The model is conservative, so it never invents behaviour real hardware could not produce:
//! `SeqCst` accesses and fences, and every non-atomic synchronization (locks, channels, spawn,
//! join, and any other switch point), act as full fences.
//!
//! What it keeps is bounded by what is alive, not by how long the run is. A clock has a slot
//! per thread that still matters: a finished thread's slot goes to a new thread as soon as no
//! remembered store needs it, and an atomic's history goes with the atomic. Neither changes
//! what any load may return.

use std::{collections::BTreeMap, sync::atomic::Ordering};

use super::ThreadIndex;

/// The most stores remembered per location; older ones can no longer be read.
const HISTORY: usize = 32;

/// How many threads a location may have seen before finished ones are looked for.
const SEEN: usize = 64;

/// Every thread's stores a thread knows of, by slot: how many of the slot's stores.
type Clock = Vec<u64>;

fn join(into: &mut Clock, from: &[u64]) {
    if into.len() < from.len() {
        into.resize(from.len(), 0);
    }
    for (a, b) in into.iter_mut().zip(from) {
        *a = (*a).max(*b);
    }
}

#[derive(Debug, Clone)]
struct Store {
    bits: u64,
    /// The storing thread's slot. `None` for the oldest store remembered: that everyone may
    /// read it does not depend on who stored it.
    by: Option<usize>,
    /// The storing thread's own clock component after the store.
    stamp: u64,
    /// What a load acquiring this store synchronizes with (release stores and the release
    /// sequences continued by read-modify-writes).
    release: Option<Clock>,
}

#[derive(Debug, Default)]
struct Location {
    stores: Vec<Store>,
    /// Per thread, the earliest store it may still read (coherence).
    seen: BTreeMap<ThreadIndex, usize>,
    /// How many threads `seen` may hold before the finished ones among them go.
    seen_limit: usize,
}

/// A thread that has not finished.
#[derive(Debug)]
struct Thread {
    slot: usize,
    clock: Clock,
}

/// A place in every clock.
#[derive(Debug, Default)]
struct Slot {
    /// Where the counter of the last thread that had it ended; the next goes on from there, so
    /// no clock that knew the one's stores seems to know the other's.
    stamp: u64,
    /// The stores that name it.
    stores: usize,
    finished: bool,
}

/// The memory model's state for one run.
#[derive(Debug, Default)]
pub struct Memory {
    threads: BTreeMap<ThreadIndex, Thread>,
    slots: Vec<Slot>,
    /// Slots nothing needs any more.
    free: Vec<usize>,
    fence: Clock,
    locations: BTreeMap<u64, Location>,
}

const fn acquires(order: Ordering) -> bool {
    matches!(
        order,
        Ordering::Acquire | Ordering::AcqRel | Ordering::SeqCst
    )
}

const fn releases(order: Ordering) -> bool {
    matches!(
        order,
        Ordering::Release | Ordering::AcqRel | Ordering::SeqCst
    )
}

impl Memory {
    fn thread(&mut self, thread: ThreadIndex) -> &mut Thread {
        let Self {
            threads,
            slots,
            free,
            ..
        } = self;
        threads.entry(thread).or_insert_with(|| {
            let slot = free.pop().unwrap_or_else(|| {
                slots.push(Slot::default());
                slots.len() - 1
            });
            slots[slot].finished = false;
            let mut clock = vec![0; slot + 1];
            clock[slot] = slots[slot].stamp;
            Thread { slot, clock }
        })
    }

    fn clock(&mut self, thread: ThreadIndex) -> &mut Clock {
        &mut self.thread(thread).clock
    }

    /// A store of `thread`: its slot and the store's stamp.
    fn stamp(&mut self, thread: ThreadIndex) -> (usize, u64) {
        let Thread { slot, clock } = self.thread(thread);
        clock[*slot] += 1;
        (*slot, clock[*slot])
    }

    /// Count one store less that names `slot`, and free it if nothing needs it any more.
    fn unname(slots: &mut [Slot], free: &mut Vec<usize>, slot: usize) {
        slots[slot].stores -= 1;
        if slots[slot].finished && slots[slot].stores == 0 {
            free.push(slot);
        }
    }

    /// `thread` runs none of its code again.
    pub fn finished(&mut self, thread: ThreadIndex) {
        let Some(Thread { slot, clock }) = self.threads.remove(&thread) else {
            return;
        };
        self.slots[slot].stamp = clock[slot];
        self.slots[slot].finished = true;
        if self.slots[slot].stores == 0 {
            self.free.push(slot);
        }
    }

    /// The atomic of location `id` is gone.
    pub fn forget(&mut self, id: u64) {
        if let Some(location) = self.locations.remove(&id) {
            for slot in location.stores.iter().filter_map(|store| store.by) {
                Self::unname(&mut self.slots, &mut self.free, slot);
            }
        }
    }

    /// A new thread starts with everything its parent has seen.
    pub fn spawned(&mut self, parent: ThreadIndex, child: ThreadIndex) {
        let inherited = self.clock(parent).clone();
        let clock = self.clock(child);
        join(clock, &inherited);
    }

    /// A full fence: the thread sees everything fenced before, and publishes what it saw.
    pub fn fence(&mut self, thread: ThreadIndex) {
        let fence = self.fence.clone();
        let clock = self.clock(thread);
        join(clock, &fence);
        let clock = clock.clone();
        join(&mut self.fence, &clock);
    }

    /// The location at `id`, first seen holding `current`.
    fn location(&mut self, id: u64, current: u64) -> &mut Location {
        self.locations.entry(id).or_insert_with(|| Location {
            stores: vec![Store {
                bits: current,
                by: None,
                stamp: 0,
                release: None,
            }],
            seen: BTreeMap::new(),
            seen_limit: SEEN,
        })
    }

    /// What `thread` reads from the atomic at `id` (now holding `current`, its latest
    /// value) with `order`, choosing among allowed stores with `choose(count)`.
    pub fn load(
        &mut self,
        thread: ThreadIndex,
        id: u64,
        current: u64,
        order: Ordering,
        choose: impl FnOnce(usize) -> usize,
    ) -> u64 {
        if order == Ordering::SeqCst {
            self.fence(thread);
        }
        // (Lent, not copied: it goes back below.)
        let lent = self.thread(thread);
        let (slot, clock) = (lent.slot, std::mem::take(&mut lent.clock));
        let location = self.location(id, current);
        let last = location.stores.len() - 1;
        let happened = location
            .stores
            .iter()
            .rposition(|s| {
                s.by.is_none_or(|by| by == slot || clock.get(by).copied().unwrap_or(0) >= s.stamp)
            })
            .unwrap_or(0);
        let floor = happened.max(location.seen.get(&thread).copied().unwrap_or(0));
        let index = if order == Ordering::SeqCst {
            last
        } else {
            floor + choose(last - floor + 1)
        };
        location.seen.insert(thread, index);
        let store = &location.stores[index];
        let bits = store.bits;
        let mut clock = clock;
        if acquires(order)
            && let Some(release) = &store.release
        {
            join(&mut clock, release);
        }
        *self.clock(thread) = clock;
        self.forget_finished_readers(id);
        bits
    }

    /// Drop what finished threads saw of location `id`, once it is much.
    fn forget_finished_readers(&mut self, id: u64) {
        if let Some(location) = self.locations.get_mut(&id)
            && location.seen.len() > location.seen_limit
        {
            let threads = &self.threads;
            location
                .seen
                .retain(|thread, _| threads.contains_key(thread));
            location.seen_limit = SEEN.max(2 * location.seen.len());
        }
    }

    fn push(&mut self, thread: ThreadIndex, id: u64, store: Store) {
        let location = self.locations.get_mut(&id).expect("location exists");
        if let Some(slot) = store.by {
            self.slots[slot].stores += 1;
        }
        location.stores.push(store);
        if location.stores.len() > HISTORY {
            location.stores.remove(0);
            for seen in location.seen.values_mut() {
                *seen = seen.saturating_sub(1);
            }
            if let Some(slot) = location.stores[0].by.take() {
                Self::unname(&mut self.slots, &mut self.free, slot);
            }
        }
        let last = location.stores.len() - 1;
        location.seen.insert(thread, last);
        self.forget_finished_readers(id);
    }

    /// `thread` stores `bits` to the atomic at `id` (holding `current` before) with `order`.
    pub fn store(
        &mut self,
        thread: ThreadIndex,
        id: u64,
        current: u64,
        bits: u64,
        order: Ordering,
    ) {
        let _ = self.location(id, current);
        let (slot, stamp) = self.stamp(thread);
        let release = releases(order).then(|| self.clock(thread).clone());
        self.push(
            thread,
            id,
            Store {
                bits,
                by: Some(slot),
                stamp,
                release,
            },
        );
        if order == Ordering::SeqCst {
            self.fence(thread);
        }
    }

    /// A read-modify-write by `thread`: it reads the latest store (atomicity), and `update` gives
    /// the value to store, if any. Returns the value read.
    pub fn update(
        &mut self,
        thread: ThreadIndex,
        id: u64,
        current: u64,
        order: Ordering,
        update: impl FnOnce(u64) -> Option<u64>,
    ) -> u64 {
        if order == Ordering::SeqCst {
            self.fence(thread);
        }
        let latest = self
            .location(id, current)
            .stores
            .last()
            .cloned()
            .expect("a location has a store");
        if acquires(order)
            && let Some(release) = &latest.release
        {
            join(self.clock(thread), release);
        }
        if let Some(bits) = update(latest.bits) {
            let (slot, stamp) = self.stamp(thread);
            // A read-modify-write continues the release sequence it read from.
            let mut release = latest.release;
            if releases(order) {
                join(release.get_or_insert_with(Clock::new), self.clock(thread));
            }
            self.push(
                thread,
                id,
                Store {
                    bits,
                    by: Some(slot),
                    stamp,
                    release,
                },
            );
        } else {
            let last = self.locations[&id].stores.len() - 1;
            if let Some(location) = self.locations.get_mut(&id) {
                location.seen.insert(thread, last);
            }
        }
        latest.bits
    }
}

#[cfg(test)]
mod tests;

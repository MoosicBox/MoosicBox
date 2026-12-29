//! The model against [`reference`], which forgets nothing.

use std::{collections::BTreeSet, sync::atomic::Ordering};

use super::{HISTORY, Memory, SEEN};
use switchy_simulation::Rng;

mod reference;

const ORDERS: [Ordering; 5] = [
    Ordering::Relaxed,
    Ordering::Acquire,
    Ordering::Release,
    Ordering::AcqRel,
    Ordering::SeqCst,
];

/// A program of `steps` random steps by threads that start and finish, on atomics that come and
/// go; what each load was offered and returned must be the same in both models. Returns the
/// model as it is at the end, and how many threads live then.
fn compare(seed: u64, steps: usize) -> (Memory, usize) {
    let mut rng = Rng::new(seed);
    let (mut memory, mut reference) = (Memory::default(), reference::Memory::default());
    let mut live = vec![0];
    let mut threads = 1;
    // Each atomic's id and latest value.
    let mut atomics: Vec<(u64, u64)> = Vec::new();
    let mut ids = 0;
    for step in 0..steps {
        let at = rng.index(live.len());
        let thread = live[at];
        if atomics.is_empty() || (atomics.len() < 6 && rng.chance(0.05)) {
            ids += 1;
            atomics.push((ids, step as u64));
        }
        let chosen = rng.index(atomics.len());
        let (id, latest) = atomics[chosen];
        let address = usize::try_from(id).unwrap();
        // The orders each kind of access takes.
        let any = ORDERS[rng.index(5)];
        let load = [Ordering::Relaxed, Ordering::Acquire, Ordering::SeqCst][rng.index(3)];
        let store = [Ordering::Relaxed, Ordering::Release, Ordering::SeqCst][rng.index(3)];
        match rng.index(20) {
            0 => {
                memory.fence(thread);
                reference.fence(thread);
            }
            1 if live.len() < 8 => {
                memory.fence(thread);
                reference.fence(thread);
                memory.spawned(thread, threads);
                reference.spawned(thread, threads);
                live.push(threads);
                threads += 1;
            }
            2 if at != 0 => {
                memory.fence(thread);
                reference.fence(thread);
                memory.finished(thread);
                live.remove(at);
            }
            3 if rng.chance(0.3) => {
                memory.forget(id);
                atomics.remove(chosen);
            }
            4..=11 => {
                let pick = rng.next_u64();
                let choose = |offered: &mut usize, count: usize| {
                    *offered = count;
                    usize::try_from(pick % count as u64).unwrap()
                };
                let (mut here, mut there) = (0, 0);
                let read = memory.load(thread, id, latest, load, |n| choose(&mut here, n));
                let expected =
                    reference.load(thread, address, latest, load, |n| choose(&mut there, n));
                assert_eq!((here, read), (there, expected), "seed {seed}, step {step}");
            }
            12..=15 => {
                let bits = step as u64;
                memory.store(thread, id, latest, bits, store);
                reference.store(thread, address, latest, bits, store);
                atomics[chosen].1 = bits;
            }
            _ => {
                let update = |old: u64| (!old.is_multiple_of(3)).then_some(step as u64);
                let read = memory.update(thread, id, latest, any, update);
                let expected = reference.update(thread, address, latest, any, update);
                assert_eq!(read, expected, "seed {seed}, step {step}");
                atomics[chosen].1 = update(latest).unwrap_or(latest);
            }
        }
    }
    (memory, live.len())
}

#[test]
fn forgetting_changes_no_load() {
    for seed in 0..300 {
        compare(seed, 2_000);
    }
}

#[test]
fn what_is_kept_does_not_grow_with_the_run() {
    let (memory, live) = compare(7, 200_000);
    assert_eq!(memory.threads.len(), live);
    assert!(memory.locations.len() <= 6);
    // A slot per living thread and at most one per store that names its thread.
    let named: BTreeSet<_> = (memory.locations.values())
        .flat_map(|location| location.stores.iter().filter_map(|store| store.by))
        .collect();
    assert!(
        memory.slots.len() <= 8 + 6 * HISTORY,
        "{}",
        memory.slots.len()
    );
    assert_eq!(
        memory.slots.iter().filter(|slot| slot.stores > 0).count(),
        named.len()
    );
    for location in memory.locations.values() {
        assert!(location.seen.len() <= location.seen_limit && location.seen_limit <= 4 * SEEN);
    }
}

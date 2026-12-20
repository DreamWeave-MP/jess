use std::cell::Cell;
use std::time::{Duration, Instant};

use jess::host::collector::{Collection, Collector, DEFAULT_BUDGET, Heap, MAX_BUDGET};

/// A heap whose collector finishes a cycle on its `finish_after`th step, and whose every step
/// takes until the clock has moved, so a budget of a nanosecond is spent by one step on any
/// machine.
struct Fake {
    kilobytes: Cell<u64>,
    paused: Cell<bool>,
    steps: Cell<u32>,
    finish_after: u32,
}

impl Fake {
    fn new(kilobytes: u64, finish_after: u32) -> Fake {
        Fake {
            kilobytes: Cell::new(kilobytes),
            paused: Cell::new(true),
            steps: Cell::new(0),
            finish_after,
        }
    }
}

impl Heap for Fake {
    fn kilobytes(&self) -> u64 {
        self.kilobytes.get()
    }

    fn paused(&self) -> bool {
        self.paused.get()
    }

    fn step(&self, _: i32) -> bool {
        let started = Instant::now();
        while Instant::now() == started {
            std::hint::spin_loop();
        }
        self.steps.set(self.steps.get() + 1);
        self.paused.set(false);
        if self.steps.get().is_multiple_of(self.finish_after) {
            self.paused.set(true);
            return true;
        }
        false
    }
}

const PLENTY: Duration = Duration::from_secs(60);

/// Before it has seen a cycle end, a collector leaves starting one to Luau; mid-cycle, it
/// steps until the cycle ends; then it starts the next only once the heap has grown by half.
#[test]
fn a_collector_starts_a_cycle_only_for_growth() {
    let collector = Collector::default();
    let heap = Fake::new(1000, 4);
    assert_eq!(collector.collect(&heap, PLENTY).steps, 0, "Luau starts the first cycle");

    heap.paused.set(false);
    let first = collector.collect(&heap, PLENTY);
    assert!(first.finished);
    assert_eq!(first.steps, 4, "it stepped until the cycle ended, not until the budget did");

    heap.kilobytes.set(1499);
    assert_eq!(
        collector.collect(&heap, PLENTY).steps,
        0,
        "a third more is not yet half again"
    );
    heap.kilobytes.set(1500);
    let second = collector.collect(&heap, PLENTY);
    assert!(second.finished && second.steps == 4, "half again starts one: {second:?}");
}

/// The budget bounds the work: a nanosecond of it is one step, and the cycle is carried on
/// from where it was the next time; a budget of nothing does nothing at all.
#[test]
fn the_budget_bounds_the_work_and_the_cycle_carries_on() {
    let collector = Collector::default();
    let heap = Fake::new(1000, 3);
    heap.paused.set(false);
    for step in 1..=2 {
        let collection = collector.collect(&heap, Duration::from_nanos(1));
        assert_eq!((collection.steps, collection.finished), (1, false), "step {step}");
    }
    let last = collector.collect(&heap, Duration::from_nanos(1));
    assert!(last.finished && last.steps == 1);
    heap.paused.set(false);
    assert_eq!(collector.collect(&heap, Duration::ZERO).steps, 0);
}

/// A cycle Luau's own steps finished between two collections still counts: the heap it left
/// is the one the next cycle waits to grow from.
#[test]
fn a_cycle_luau_finished_is_where_growth_counts_from() {
    let collector = Collector::default();
    let heap = Fake::new(1000, 100);
    heap.paused.set(false);
    assert!(!collector.collect(&heap, Duration::from_nanos(1)).finished);
    // Luau finishes it, leaving 2000 KB.
    heap.paused.set(true);
    heap.kilobytes.set(2000);
    assert_eq!(collector.collect(&heap, PLENTY).steps, 0);
    heap.kilobytes.set(2999);
    assert_eq!(collector.collect(&heap, PLENTY).steps, 0, "growth counts from 2000 KB");
    heap.kilobytes.set(3000);
    assert!(collector.collect(&heap, PLENTY).steps > 0);
}

#[test]
fn a_budget_is_capped_and_a_reset_forgets_it() {
    let collector = Collector::default();
    assert_eq!(collector.budget(), DEFAULT_BUDGET);
    collector.set_budget(Duration::from_secs(5));
    assert_eq!(collector.budget(), MAX_BUDGET);
    collector.reset();
    assert_eq!(collector.budget(), DEFAULT_BUDGET);
    // And the heap it knew: a new runtime's first cycle is Luau's to start again.
    let heap = Fake::new(1000, 2);
    heap.paused.set(false);
    assert!(collector.collect(&heap, PLENTY).finished);
    heap.kilobytes.set(5000);
    assert!(collector.collect(&heap, PLENTY).steps > 0, "grown fivefold, it starts one");
    collector.reset();
    heap.paused.set(true);
    assert_eq!(collector.collect(&heap, PLENTY).steps, 0, "after a reset it waits for Luau");
}

/// A soft budget: a collection that ran past it says so, and one that ran past twice it says
/// that too.
#[test]
fn a_collection_past_its_budget_overran() {
    let collector = Collector::default();
    let heap = Fake::new(1000, 1000);
    heap.paused.set(false);
    let collection = collector.collect(&heap, Duration::from_nanos(1));
    assert_eq!(collection.budget, Duration::from_nanos(1));
    assert!(collection.spent > collection.budget, "the step that ran it out finished");
    let ms = Duration::from_millis(1);
    let past = |spent| {
        let collection = Collection {
            steps: 1,
            finished: false,
            spent,
            budget: ms,
        };
        (collection.overran(), collection.overran_twice())
    };
    assert_eq!(past(ms), (false, false), "its budget exactly");
    assert_eq!(past(ms * 3 / 2), (true, false), "a step past it: the soft budget at work");
    assert_eq!(past(ms * 3), (true, true), "three times it");
    assert!(!collector.collect(&heap, Duration::ZERO).overran());
}

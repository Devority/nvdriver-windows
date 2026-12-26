use super::*;
use std::collections::BTreeMap;
use std::vec::Vec;

/// The tree and the engine's words. `stuck` models a route register that
/// ignores writes.
#[derive(Default)]
struct Card {
    words: BTreeMap<u32, u32>,
    writes: Vec<(u32, u32)>,
    stuck: bool,
}

const LEAF6: u32 = LEAF + 24;
const EN6: u32 = LEAF_EN_SET + 24;
const CLR6: u32 = LEAF_EN_CLEAR + 24;

impl Card {
    fn nvdriver() -> Self {
        let mut c = Self::default();
        c.words.insert(gr::ROUTE, 0x4000_00c0);
        c
    }

    fn word(&self, offset: u32) -> u32 {
        self.words.get(&offset).copied().unwrap_or(0)
    }

    /// The fault of the trace: the engine raises its vector.
    fn fault(&mut self) {
        self.words.insert(gr::INTR, 0x0020_0000);
        self.words.insert(gr::EXCEPTION, 0x0100_0000);
        self.words.insert(gr::GPC_PENDING, 0x7ff);
        self.words.insert(gr::CURRENT, 0x807e_fbad);
        self.words.insert(LEAF6, 1);
        self.words.insert(TOP, 1 << 3);
    }

    fn written(&self, offset: u32) -> Vec<u32> {
        self.writes
            .iter()
            .filter(|w| w.0 == offset)
            .map(|w| w.1)
            .collect()
    }
}

impl MmioAccess for Card {
    fn read32(&self, offset: u32) -> u32 {
        self.word(offset)
    }

    fn write32(&mut self, offset: u32, value: u32) {
        self.writes.push((offset, value));
        match offset {
            gr::ROUTE => {
                if !self.stuck {
                    self.words.insert(offset, value);
                }
            }
            TOP_EN_SET => *self.words.entry(TOP_EN_SET).or_default() |= value,
            TOP_EN_CLEAR => *self.words.entry(TOP_EN_SET).or_default() &= !value,
            EN6 => *self.words.entry(EN6).or_default() |= value,
            CLR6 => *self.words.entry(EN6).or_default() &= !value,
            LEAF6 => {
                // Write 1 to clear; the engine raises it again while its
                // exception stands.
                let raised = u32::from(self.word(gr::INTR) & gr::INTR_EXCEPTION != 0);
                self.words
                    .insert(LEAF6, (self.word(LEAF6) & !value) | raised);
            }
            o => panic!("write to {o:#x}"),
        }
    }
}

#[test]
fn start_moves_the_route_and_enables_one_vector() {
    let mut card = Card::nvdriver();
    let state = State::new();
    assert_eq!(
        state.enable(&mut card),
        Start::Routed {
            before: 0x4000_00c0,
            after: 0x8000_00c0
        }
    );
    assert!(state.live());
    assert_eq!(card.word(gr::ROUTE), 0x8000_00c0);
    assert_eq!(card.word(EN6), 1);
    assert_eq!(card.word(TOP_EN_SET), 1 << 3);
    // The route first, the top enable last.
    assert_eq!(card.writes.first(), Some(&(gr::ROUTE, 0x8000_00c0)));
    assert_eq!(card.writes.last(), Some(&(TOP_EN_SET, 1 << 3)));
}

#[test]
fn a_route_that_is_already_stocks_is_not_written() {
    let mut card = Card::default();
    card.words.insert(gr::ROUTE, 0x8000_00c0);
    let state = State::new();
    assert!(matches!(state.enable(&mut card), Start::Routed { .. }));
    assert!(card.written(gr::ROUTE).is_empty());
    state.mask(&mut card);
    assert_eq!(card.word(gr::ROUTE), 0x8000_00c0);
}

#[test]
fn no_route_and_a_refused_write_enable_nothing() {
    for word in [u32::MAX, 0xbadf_5040, 0, 0x4000_0005] {
        let mut card = Card::default();
        card.words.insert(gr::ROUTE, word);
        let state = State::new();
        assert_eq!(state.enable(&mut card), Start::NoRoute(word));
        assert!(card.writes.is_empty());
        assert!(!state.live());
    }
    let mut card = Card::nvdriver();
    card.stuck = true;
    let state = State::new();
    assert_eq!(
        state.enable(&mut card),
        Start::Refused {
            before: 0x4000_00c0,
            after: 0x4000_00c0
        }
    );
    assert!(!state.live());
    assert_eq!(card.written(gr::ROUTE), [0x8000_00c0, 0x4000_00c0]);
    assert_eq!(card.word(EN6), 0);
    assert!(!state.service(&mut card));
}

#[test]
fn the_fault_is_acknowledged_reported_once_and_held_off() {
    let mut card = Card::nvdriver();
    let state = State::new();
    state.enable(&mut card);
    card.writes.clear();
    card.fault();
    assert!(state.service(&mut card));
    // Mask, stock's acknowledge, then the top re-arm as the last writes.
    assert_eq!(
        card.writes,
        [
            (CLR6, 1),
            (LEAF6, 1),
            (TOP_EN_CLEAR, 1 << 3),
            (TOP_EN_SET, 1 << 3)
        ]
    );
    assert!(state.held());
    assert_eq!(card.word(EN6), 0);
    // The engine still raises the vector: no second interrupt is taken.
    assert_eq!(card.word(LEAF6), 1);
    assert!(!state.service(&mut card));
    assert!(state.deferred());
    assert!(!state.deferred());
    let (n, status) = state.take().expect("one exception");
    assert_eq!(n, 1);
    assert_eq!(
        status,
        Status {
            intr: 0x0020_0000,
            exception: 0x0100_0000,
            gpc_pending: 0x7ff,
            current: 0x807e_fbad
        }
    );
    assert_eq!(status.instance(), Some(0x7_efba_d000));
    assert_eq!(state.take(), None);
}

#[test]
fn the_vector_comes_back_only_after_the_engine_is_clear() {
    let mut card = Card::nvdriver();
    let state = State::new();
    state.enable(&mut card);
    card.fault();
    state.service(&mut card);
    // Taken by the interrupt routine: not reported a second time.
    assert_eq!(state.rearm(&mut card), Rearm::Held(0x0020_0000));
    assert_eq!(card.word(EN6), 0);
    // A device that is gone, or a register that cannot be read: stay held.
    for word in [u32::MAX, 0xbadf_1100] {
        card.words.insert(gr::INTR, word);
        assert_eq!(state.rearm(&mut card), Rearm::Held(word));
    }
    // The reset cleared the engine.
    card.words.insert(gr::INTR, 0);
    assert_eq!(state.rearm(&mut card), Rearm::Enabled);
    assert!(!state.held());
    assert_eq!(card.word(EN6), 1);
    assert_eq!(card.word(LEAF6), 0);
    assert_eq!(state.rearm(&mut card), Rearm::Idle);
    // The next fault is taken again.
    card.fault();
    assert!(state.service(&mut card));
    assert_eq!(state.take().map(|t| t.0), Some(2));
}

#[test]
fn another_subtree_or_another_leaf_bit_is_not_ours() {
    let mut card = Card::nvdriver();
    let state = State::new();
    state.enable(&mut card);
    card.writes.clear();
    card.words.insert(TOP, 1);
    assert!(!state.service(&mut card));
    assert!(card.writes.is_empty());
    card.words.insert(TOP, 1 << 3);
    card.words.insert(LEAF6, 2);
    assert!(!state.service(&mut card));
    assert_eq!(card.writes, [(TOP_EN_CLEAR, 1 << 3), (TOP_EN_SET, 1 << 3)]);
    card.words.insert(TOP, u32::MAX);
    assert!(!state.service(&mut card));
}

#[test]
fn stop_puts_the_route_back_and_refuses_a_later_start() {
    let mut card = Card::nvdriver();
    let state = State::new();
    state.arm();
    state.enable(&mut card);
    card.fault();
    state.service(&mut card);
    assert!(state.close());
    state.mask(&mut card);
    assert_eq!(card.word(gr::ROUTE), 0x4000_00c0);
    assert_eq!(card.word(EN6), 0);
    assert_eq!(card.word(TOP_EN_SET), 0);
    assert!(!state.live());
    assert!(!state.held());
    assert_eq!(state.enable(&mut card), Start::Closed);
    assert!(!state.service(&mut card));
    assert_eq!(state.rearm(&mut card), Rearm::Idle);
    // The next device start opens it again.
    state.open();
    assert!(matches!(state.enable(&mut card), Start::Routed { .. }));
}

#[test]
fn the_enables_are_applied_again_after_the_completion_start_cleared_them() {
    let mut card = Card::nvdriver();
    let state = State::new();
    state.enable(&mut card);
    // `intr::State::enable` writes every leaf's enable clear.
    card.write32(CLR6, u32::MAX);
    assert_eq!(card.word(EN6), 0);
    card.writes.clear();
    assert!(matches!(state.enable(&mut card), Start::Routed { .. }));
    assert_eq!(card.word(EN6), 1);
    assert!(card.written(gr::ROUTE).is_empty());
    // Held off: the leaf enable stays clear.
    card.fault();
    state.service(&mut card);
    state.enable(&mut card);
    assert_eq!(card.word(EN6), 0);
}

#[test]
fn off_by_default() {
    assert!(!on());
    let mut card = Card::nvdriver();
    let state = State::new();
    assert!(!state.service(&mut card));
    state.mask(&mut card);
    assert_eq!(state.rearm(&mut card), Rearm::Idle);
    assert!(card.writes.is_empty());
}

/// The vector also carries interrupts that are no exception (`10h` in
/// the trace). This driver does not clear them: the vector stays held
/// off, is not taken again every 100 ms, and an exception that appears
/// meanwhile is reported once by the thread's look.
#[test]
fn another_interrupt_holds_the_vector_and_a_later_exception_is_still_reported() {
    let mut card = Card::nvdriver();
    let state = State::new();
    state.enable(&mut card);
    card.words.insert(gr::INTR, 0x10);
    card.words.insert(LEAF6, 1);
    card.words.insert(TOP, 1 << 3);
    assert!(state.service(&mut card));
    let (_, status) = state.take().expect("taken");
    assert!(!status.exception_pending());
    for _ in 0..3 {
        assert_eq!(state.rearm(&mut card), Rearm::Held(0x10));
        assert!(!state.service(&mut card));
    }
    assert_eq!(card.word(EN6), 0);
    // The fault arrives while the vector is held off.
    card.fault();
    card.words.insert(gr::INTR, 0x0020_0010);
    let Rearm::Exception(status) = state.rearm(&mut card) else {
        panic!("the exception is reported");
    };
    assert_eq!(status.instance(), Some(0x7_efba_d000));
    assert_eq!(state.rearm(&mut card), Rearm::Held(0x0020_0010));
    assert_eq!(state.take(), None);
    // Cleared by the reset: enabled, and the next exception is taken by
    // the interrupt routine again.
    card.words.insert(gr::INTR, 0);
    assert_eq!(state.rearm(&mut card), Rearm::Enabled);
    card.fault();
    assert!(state.service(&mut card));
    assert_eq!(state.rearm(&mut card), Rearm::Held(0x0020_0000));
}

/// A thread that passed the stop's check and enables afterwards: the stop
/// sees it armed and masks; an enable that comes after the mask is refused.
#[test]
fn a_stop_masks_for_a_thread_that_armed_but_had_not_enabled_yet() {
    let mut card = Card::nvdriver();
    let state = State::new();
    assert!(!state.close());
    state.open();
    state.arm();
    // The stop runs before the thread's enable.
    assert!(state.close());
    state.mask(&mut card);
    assert_eq!(state.enable(&mut card), Start::Closed);
    assert!(card.writes.is_empty());
    // The other order: enabled, then the stop.
    state.open();
    state.arm();
    assert!(matches!(state.enable(&mut card), Start::Routed { .. }));
    assert!(state.close());
    state.mask(&mut card);
    assert_eq!(card.word(gr::ROUTE), 0x4000_00c0);
    assert_eq!(card.word(EN6), 0);
}

/// The record limit is per adapter, per kind and per device start.
#[test]
fn the_record_limit_is_per_adapter_kind_and_start() {
    let (a, b) = (State::new(), State::new());
    for _ in 0..LOG_LIMIT {
        assert!(a.may_log(true));
    }
    assert!(!a.may_log(true));
    // Another kind, and another adapter, have their own.
    assert!(a.may_log(false));
    assert!(b.may_log(true));
    a.open();
    assert!(a.may_log(true));
}

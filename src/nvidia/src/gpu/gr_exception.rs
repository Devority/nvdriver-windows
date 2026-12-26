//! The graphics engine's stall interrupt on the host (issue #277).
//!
//! Measured on one RTX 5090 (GB202), stock 621.47 against this driver, with
//! the same D3D12 test (`ctxorder.py nowait`: a device is released while
//! compute work that uses a released buffer is pending). Host-side BAR0
//! trace and register dumps of 2026-12-26; the extract is in
//! `perf/traces/2026-12-26-stock-nowait-gr-exception/`.
//!
//! * `ROUTE` (`400154h`): stock `800000C0h`, this driver `400000C0h`. The
//!   low bits are a vector of the CPU interrupt tree (`C0h` = leaf 6 bit 0).
//!   Inferred from the two values and from what follows: bit 31 delivers the
//!   vector to the host's tree, bit 30 does not.
//! * On stock the fault raises leaf 6 bit 0 (`B81018h` = 1). The host writes
//!   the bit back, clears `ACCESS` (`400500h` = 0) and reads, in this
//!   order: `INTR` `400100h` (`00200000h`), `400704h`, `400714h`, `400208h`,
//!   `404200h`, `400708h`, `40070Ch`, `400110h`, `CURRENT` `409B00h`
//!   (`807EFBADh`), `409B78h`, `409B5Ch`, `EXCEPTION` `400108h`
//!   (`01000000h`), `GPC_PENDING` `400118h` (`000007FFh`: eleven units).
//! * What stock does next is long: 96,982 accesses in 1.2 s in the routine
//!   that follows this acknowledge (3,274 writes), and the engine's
//!   registers are already being worked on for 1.5 s before it. It writes
//!   `INTR` with `00200000h` 0.6 s after the acknowledge, later `FFFFFFFFh`,
//!   then `ACCESS` = `00010001h` and `400158h` = 1, 1.27 s after the
//!   acknowledge. That sequence is not reproduced here: one trace shows one
//!   path through it.
//! * On this driver the route was never moved, no host interrupt appears
//!   during the fault, and the compute channel stops at its faulting list.
//!
//! What this module holds is the part that can be stated from the
//! measurement: the route, where its vector sits in the tree, and the
//! status words of the routine's first reads.

/// The graphics engine's stall interrupt route.
pub const ROUTE: u32 = 0x0040_0154;
/// Measured on stock: the vector is delivered to the host.
pub const ROUTE_HOST: u32 = 0x8000_0000;
/// Measured on this driver: set where stock has `ROUTE_HOST`.
pub const ROUTE_OTHER: u32 = 0x4000_0000;
/// The vector field. Its width is inferred: the tree has 16 leaves of 32.
pub const ROUTE_VECTOR: u32 = 0x0000_01ff;

/// The engine's pending interrupts; write 1 to clear (stock writes
/// `00200000h` during its service).
pub const INTR: u32 = 0x0040_0100;
/// `INTR` bit 21: an exception is pending.
pub const INTR_EXCEPTION: u32 = 0x0020_0000;
/// Which unit raised the exception (`01000000h` in the measured fault).
pub const EXCEPTION: u32 = 0x0040_0108;
/// One bit per GPC with an exception pending (`000007FFh` measured).
pub const GPC_PENDING: u32 = 0x0040_0118;
/// The context the engine holds: bit 31 valid, the rest its instance block
/// address in 4 KiB units (inferred from the value's form, `807EFBADh`).
pub const CURRENT: u32 = 0x0040_9b00;
/// Stock clears it at the start of its service and writes `00010001h` at
/// the end. Not written by this driver.
pub const ACCESS: u32 = 0x0040_0500;

/// The first reads of stock's routine after `INTR`, in its order.
pub const PROLOGUE: [u32; 12] = [
    0x0040_0704,
    0x0040_0714,
    0x0040_0208,
    0x0040_4200,
    0x0040_0708,
    0x0040_070c,
    0x0040_0110,
    CURRENT,
    0x0040_9b78,
    0x0040_9b5c,
    EXCEPTION,
    GPC_PENDING,
];

/// Where a route's vector sits in the CPU interrupt tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Vector {
    /// Leaf index, 0..16.
    pub leaf: u32,
    /// Bit within the leaf.
    pub bit: u32,
}

impl Vector {
    /// The leaf's mask for this vector.
    #[must_use]
    pub const fn mask(self) -> u32 {
        1 << self.bit
    }

    /// The top-level bit of the leaf's subtree: two leaves per subtree
    /// (measured: leaves 0 and 1 under top bit 0).
    #[must_use]
    pub const fn subtree(self) -> u32 {
        1 << (self.leaf / 2)
    }
}

/// The vector a route word names. `None` for a word that cannot be a route:
/// all ones (the device is gone), an error pattern `BADFxxxxh` (the register
/// is not readable), neither target bit set, or a vector of the non-stall
/// leaves 0 and 1, which belong to the completion interrupt.
#[must_use]
pub const fn vector(route: u32) -> Option<Vector> {
    if route == u32::MAX || route >> 16 == 0xbadf {
        return None;
    }
    if route & (ROUTE_HOST | ROUTE_OTHER) == 0 {
        return None;
    }
    let v = route & ROUTE_VECTOR;
    if v < 64 {
        return None;
    }
    Some(Vector {
        leaf: v / 32,
        bit: v % 32,
    })
}

/// The route word that delivers the same vector to the host, every other
/// bit kept.
#[must_use]
pub const fn to_host(route: u32) -> u32 {
    (route & !ROUTE_OTHER) | ROUTE_HOST
}

/// Whether a route word already delivers to the host.
#[must_use]
pub const fn is_host(route: u32) -> bool {
    route & ROUTE_HOST != 0 && route & ROUTE_OTHER == 0
}

/// The status words of one exception, as the interrupt routine reads them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub intr: u32,
    pub exception: u32,
    pub gpc_pending: u32,
    pub current: u32,
}

impl Status {
    /// An exception is pending in the engine.
    #[must_use]
    pub const fn exception_pending(self) -> bool {
        self.intr != u32::MAX && self.intr >> 16 != 0xbadf && self.intr & INTR_EXCEPTION != 0
    }

    /// The instance block address of the context the engine holds, when it
    /// holds one.
    #[must_use]
    pub const fn instance(self) -> Option<u64> {
        if self.current == u32::MAX || self.current & 0x8000_0000 == 0 {
            return None;
        }
        Some(((self.current & 0x7fff_ffff) as u64) << 12)
    }

    /// The number of GPCs that report an exception.
    #[must_use]
    pub const fn gpcs(self) -> u32 {
        if self.gpc_pending == u32::MAX {
            0
        } else {
            self.gpc_pending.count_ones()
        }
    }
}

/// `400100h` bit 4: the engine stopped at a method it does not execute
/// itself and waits for the driver (three times in the traced round, each
/// with `400704h` = `10B0h` and `400708h` = 1).
pub const INTR_METHOD: u32 = 0x0000_0010;
/// The stopped method's address word and its data.
pub const METHOD_ADDR: u32 = 0x0040_0704;
pub const METHOD_DATA: u32 = 0x0040_0708;
/// The one method the trace shows stock handling, and its data.
pub const METHOD_TRACED: u32 = 0x10b0;
pub const METHOD_TRACED_DATA: u32 = 1;
/// Written with `METHOD_EFFECT_VALUE` in that handling; reads 0 before each
/// of the three writes.
pub const METHOD_EFFECT: u32 = 0x0042_3d0c;
pub const METHOD_EFFECT_VALUE: u32 = 0x0004_0000;
/// Written with 1 as the last write of both services.
pub const RETRIGGER: u32 = 0x0040_0158;
/// GPCs stock reads `5x2638h` of in the traced round (GB202: 12 in the
/// litter, one floorswept).
pub const GPCS_TRACED: u32 = 11;

/// One method service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Method {
    /// `400704h` and `400708h` as read.
    pub addr: u32,
    pub data: u32,
    /// The method and data of the trace: the traced effect was written.
    /// Otherwise the method was acknowledged without an effect.
    pub traced: bool,
    /// `400100h` after the service.
    pub after: u32,
}

/// What `service_method` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Serviced {
    Method(Method),
    /// `400100h` no longer read `10h` alone (the word): only stock's first
    /// two accesses of `400500h` were made, which its exception service
    /// makes too.
    Not(u32),
}

/// Stock's service of `400100h` = `10h`, every access of the traced one in
/// its order with its values (MEASURED, three identical instances of 36
/// accesses after the leaf acknowledge, 2026-12-26):
///
/// 1. read `400500h` (0), `400500h` <- 0
/// 2. read `400100h` (`10h`)
/// 3. read `400704h` (`10B0h`), `400714h`, `400208h`, `404200h`, `400708h`
///    (1), `40070Ch`, `400110h`, `409B00h`, `409B78h`, `409B5Ch`
/// 4. read `400500h` (0), `400500h` <- `00010000h`
/// 5. read `400700h`, `409638h`, `5x2638h` of each GPC (all 5), `423D0Ch` (0)
/// 6. `423D0Ch` <- `00040000h`
/// 7. `400100h` <- `10h`, read `400100h` (0)
/// 8. read `400500h` (`00010000h`), `400500h` <- `00010001h`
/// 9. `400158h` <- 1, read `400100h` (0)
///
/// Every read is kept, also those whose value is not used here: which of
/// them stock's decisions depend on is not known, none is known to be
/// free of effect, and they cost microseconds three times a round. The
/// values written are the trace's, not derived from the reads (the reads
/// of `400500h` were 0, 0 and `00010000h` each time, so the trace does
/// not tell a literal from a modified read).
///
/// INFERRED, not in the trace: for another method or other data, step 6
/// is left out and the rest is done, so the engine goes on without the
/// method's effect instead of standing still; the caller counts and
/// reports those.
pub fn service_method(bar: &mut impl super::MmioAccess, gpcs: u32) -> Serviced {
    let _ = bar.read32(ACCESS);
    bar.write32(ACCESS, 0);
    let intr = bar.read32(INTR);
    if intr != INTR_METHOD {
        return Serviced::Not(intr);
    }
    let addr = bar.read32(METHOD_ADDR);
    let _ = bar.read32(0x0040_0714);
    let _ = bar.read32(0x0040_0208);
    let _ = bar.read32(0x0040_4200);
    let data = bar.read32(METHOD_DATA);
    let _ = bar.read32(0x0040_070c);
    let _ = bar.read32(0x0040_0110);
    let _ = bar.read32(CURRENT);
    let _ = bar.read32(0x0040_9b78);
    let _ = bar.read32(0x0040_9b5c);
    let _ = bar.read32(ACCESS);
    bar.write32(ACCESS, 0x0001_0000);
    let _ = bar.read32(0x0040_0700);
    let _ = bar.read32(0x0040_9638);
    let mut gpc = 0;
    while gpc < gpcs {
        let _ = bar.read32(0x0050_2638 + gpc * 0x1_0000);
        gpc += 1;
    }
    let _ = bar.read32(METHOD_EFFECT);
    let traced = addr & 0x3ffc == METHOD_TRACED && data == METHOD_TRACED_DATA;
    if traced {
        bar.write32(METHOD_EFFECT, METHOD_EFFECT_VALUE);
    }
    bar.write32(INTR, INTR_METHOD);
    let _ = bar.read32(INTR);
    let _ = bar.read32(ACCESS);
    bar.write32(ACCESS, 0x0001_0001);
    bar.write32(RETRIGGER, 1);
    let after = bar.read32(INTR);
    Serviced::Method(Method {
        addr,
        data,
        traced,
        after,
    })
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    #[test]
    fn the_measured_routes_name_leaf_6_bit_0() {
        for route in [0x8000_00c0, 0x4000_00c0] {
            let v = vector(route).expect("a route");
            assert_eq!((v.leaf, v.bit), (6, 0));
            assert_eq!(v.mask(), 1);
            assert_eq!(v.subtree(), 1 << 3);
        }
    }

    #[test]
    fn this_drivers_route_becomes_stocks() {
        assert_eq!(to_host(0x4000_00c0), 0x8000_00c0);
        assert_eq!(to_host(0x8000_00c0), 0x8000_00c0);
        assert!(is_host(0x8000_00c0));
        assert!(!is_host(0x4000_00c0));
        assert!(!is_host(0xc000_00c0));
    }

    #[test]
    fn words_that_are_no_route_are_refused() {
        assert_eq!(vector(u32::MAX), None);
        assert_eq!(vector(0xbadf_5040), None);
        assert_eq!(vector(0x0000_00c0), None);
        // The non-stall leaves are the completion interrupt's.
        assert_eq!(vector(0x8000_0000), None);
        assert_eq!(vector(0x8000_003f), None);
        assert_eq!(vector(0x8000_0040), Some(Vector { leaf: 2, bit: 0 }));
    }

    #[test]
    fn the_measured_fault_decodes() {
        let s = Status {
            intr: 0x0020_0000,
            exception: 0x0100_0000,
            gpc_pending: 0x0000_07ff,
            current: 0x807e_fbad,
        };
        assert!(s.exception_pending());
        assert_eq!(s.instance(), Some(0x7_efba_d000));
        assert_eq!(s.gpcs(), 11);
    }

    #[test]
    fn other_interrupts_and_unreadable_words_are_no_exception() {
        // The three other services of the trace read `INTR` as 10h.
        let mut s = Status {
            intr: 0x10,
            ..Status::default()
        };
        assert!(!s.exception_pending());
        assert_eq!(s.instance(), None);
        s.intr = u32::MAX;
        s.gpc_pending = u32::MAX;
        s.current = u32::MAX;
        assert!(!s.exception_pending());
        assert_eq!(s.instance(), None);
        assert_eq!(s.gpcs(), 0);
        s.intr = 0xbadf_1100;
        assert!(!s.exception_pending());
    }

    #[test]
    fn the_prologue_is_stocks_order() {
        assert_eq!(PROLOGUE.len(), 12);
        assert_eq!(PROLOGUE[7], CURRENT);
        assert_eq!(PROLOGUE[10], EXCEPTION);
        assert_eq!(PROLOGUE[11], GPC_PENDING);
    }

    /// Records every access; `400100h` clears by the write of its bit and
    /// `400500h` holds what is written.
    #[derive(Default)]
    struct Engine {
        words: std::collections::BTreeMap<u32, u32>,
        log: core::cell::RefCell<std::vec::Vec<(char, u32, u32)>>,
    }

    impl crate::gpu::MmioAccess for Engine {
        fn read32(&self, offset: u32) -> u32 {
            let v = self.words.get(&offset).copied().unwrap_or(0);
            self.log.borrow_mut().push(('R', offset, v));
            v
        }

        fn write32(&mut self, offset: u32, value: u32) {
            self.log.borrow_mut().push(('W', offset, value));
            match offset {
                INTR => *self.words.entry(INTR).or_default() &= !value,
                ACCESS => {
                    self.words.insert(ACCESS, value);
                }
                _ => {}
            }
        }
    }

    fn stopped(addr: u32, data: u32) -> Engine {
        let mut e = Engine::default();
        e.words.insert(INTR, INTR_METHOD);
        e.words.insert(METHOD_ADDR, addr);
        e.words.insert(METHOD_DATA, data);
        e.words.insert(0x0040_0208, 0x40);
        e.words.insert(0x0040_4200, 0xce97);
        e.words.insert(CURRENT, 0x807e_fbb1);
        e.words.insert(0x0040_9638, 5);
        for gpc in 0..GPCS_TRACED {
            e.words.insert(0x0050_2638 + gpc * 0x1_0000, 5);
        }
        e
    }

    /// The 36 accesses of the trace after `B81018h` <- 1 (16:34:55.017354
    /// to .017855), in order, with their values.
    #[test]
    fn the_method_service_is_the_traced_sequence() {
        let mut e = stopped(0x10b0, 1);
        let done = service_method(&mut e, GPCS_TRACED);
        assert_eq!(
            done,
            Serviced::Method(Method {
                addr: 0x10b0,
                data: 1,
                traced: true,
                after: 0
            })
        );
        let mut want = std::vec![
            ('R', 0x40_0500, 0),
            ('W', 0x40_0500, 0),
            ('R', 0x40_0100, 0x10),
            ('R', 0x40_0704, 0x10b0),
            ('R', 0x40_0714, 0),
            ('R', 0x40_0208, 0x40),
            ('R', 0x40_4200, 0xce97),
            ('R', 0x40_0708, 1),
            ('R', 0x40_070c, 0),
            ('R', 0x40_0110, 0),
            ('R', 0x40_9b00, 0x807e_fbb1),
            ('R', 0x40_9b78, 0),
            ('R', 0x40_9b5c, 0),
            ('R', 0x40_0500, 0),
            ('W', 0x40_0500, 0x1_0000),
            ('R', 0x40_0700, 0),
            ('R', 0x40_9638, 5),
        ];
        for gpc in 0..11 {
            want.push(('R', 0x50_2638 + gpc * 0x1_0000, 5));
        }
        want.extend([
            ('R', 0x42_3d0c, 0),
            ('W', 0x42_3d0c, 0x4_0000),
            ('W', 0x40_0100, 0x10),
            ('R', 0x40_0100, 0),
            ('R', 0x40_0500, 0x1_0000),
            ('W', 0x40_0500, 0x1_0001),
            ('W', 0x40_0158, 1),
            ('R', 0x40_0100, 0),
        ]);
        assert_eq!(want.len(), 36);
        assert_eq!(*e.log.borrow(), want);
    }

    /// Another method, or other data: acknowledged, the engine's access
    /// opened again, and the traced effect not written.
    #[test]
    fn another_method_is_acknowledged_without_the_traced_effect() {
        for (addr, data) in [(0x10b4, 1), (0x10b0, 0), (0x0001_10b0, 2)] {
            let mut e = stopped(addr, data);
            let Serviced::Method(m) = service_method(&mut e, GPCS_TRACED) else {
                panic!("serviced");
            };
            assert_eq!((m.addr, m.data, m.traced, m.after), (addr, data, false, 0));
            let log = e.log.borrow();
            assert!(!log.iter().any(|a| a.0 == 'W' && a.1 == METHOD_EFFECT));
            assert_eq!(log.len(), 35);
            assert_eq!(log[log.len() - 3], ('W', ACCESS, 0x1_0001));
        }
        // The subchannel bits above the method do not change which it is.
        let mut e = stopped(0x0003_10b0, 1);
        assert!(matches!(
            service_method(&mut e, GPCS_TRACED),
            Serviced::Method(Method { traced: true, .. })
        ));
    }

    /// An exception beside the method, or nothing: only the two accesses
    /// of `400500h` that stock's exception service makes as well.
    #[test]
    fn anything_but_the_method_alone_is_left_to_the_caller() {
        for word in [0x0020_0010, 0x0020_0000, 0, 0x100, u32::MAX, 0xbadf_1200] {
            let mut e = stopped(0x10b0, 1);
            e.words.insert(INTR, word);
            assert_eq!(service_method(&mut e, GPCS_TRACED), Serviced::Not(word));
            assert_eq!(
                *e.log.borrow(),
                [('R', ACCESS, 0), ('W', ACCESS, 0), ('R', INTR, word)]
            );
        }
    }

    /// The GPC reads follow the count given: 25 accesses with none.
    #[test]
    fn the_gpc_reads_follow_the_count() {
        let mut e = stopped(0x10b0, 1);
        let _ = service_method(&mut e, 0);
        assert_eq!(e.log.borrow().len(), 25);
    }
}

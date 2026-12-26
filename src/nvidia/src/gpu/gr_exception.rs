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

#[cfg(test)]
mod tests {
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
}

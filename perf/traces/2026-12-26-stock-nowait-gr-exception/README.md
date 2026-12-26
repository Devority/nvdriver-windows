# Stock 621.47 during `ctxorder.py nowait`: the graphics exception is handled in the host (2026-12-26, issue #277)

Method (Linux host, KVM/VFIO guest, one RTX 5090 / GB202): `tools/host/bar0trap on` and `tools/host/vmtrace on FILE`
around ONE round of the test on stock (a D3D12 device is released while compute work that uses a released buffer is
pending). The round under the trap: 12,471 ms, 18 of 24 lists pending at release, 102 driver event-13 records, no
event 4101, test passes. The trace holds register offsets and values only. Raw log: 360,302 accesses in 64 s (32 MB,
not in the repository). `stock_nowait.window.txt` is the 6,000 accesses that start 400 accesses before the first
read of `400100h` = `00200000h`, without the firmware message-queue registers (`110000h..112000h`); format
`time r|w offset value`. Everything below is MEASURED unless marked INFERRED.

Register dumps taken the same day through the VM monitor, same compute load on both drivers (19,392 words each):

| Register | stock | nvdriver 20.0.16.2632 |
|---|---|---|
| `400154h` | `800000C0h` | `400000C0h` |
| `400138h`, `40013Ch` (exception and interrupt enables) | `010003FFh`, `007901D3h` | the same |
| `B81200h..B81228h` (CPU tree leaf enables) | `0000FFFFh`, `00000101h` (leaf 2), `CFF8A1FBh` (leaf 4), `00F20008h`, `0001FFFFh` (leaf 6), `0000FFFFh`, `0000FFFFh` | all 0 |
| `B81000h`, `B81010h` (leaves 0 and 4, pending) | 0 | `00000C01h`, `08408000h`, from boot on, unchanged by a fault |
| `B83008h` / `B8300Ch` (fault buffer GET / PUT) after one fault | 1 / 1 | 1 / 1 |

INFERRED from the two `400154h` values and the trace: the low bits are a CPU-tree vector (`C0h` = leaf 6 bit 0),
bit 31 delivers it to the host, bit 30 does not. Where stock writes the route is not in either trace: both start
after the driver has started.

## Timeline of the round (seconds within 16:34)

| Time | What |
|---|---|
| 54.700 | first register write of the episode (`88A3B8h`); from here to 56.27 stock writes 4,882 registers outside the interrupt tree: `88Axxxh` 1,268, `D42xxxh` 1,015, `8F7xxxh` 734, `409xxxh` 528, per-TPC blocks `5xxxxxh` 510 |
| 55.017 | leaf 6 bit 0 pending with `400100h` = `00000010h`: a short service (37 accesses), not the exception |
| 55.666 | first read of `400100h` = `00200000h` (exception pending), `400108h` = `01000000h`, `400118h` = `000007FFh`; 48 such reads in second 55, 39 in second 56 |
| 56.2718 | leaf 6 bit 0 acknowledged (`B81018h` <- 1): the exception service. 96,982 accesses until the next leaf scan, 3,274 of them writes |
| 56.893 | `400100h` <- `00200000h` |
| 57.497 to 57.546 | 2,302 writes: `420xxxh` 232, `405xxxh` 231, `423xxxh` 205, `424xxxh` 110, `17Exxxh` 67 and others; in it `400138h` <- 0 then `FFFFFFFFh`, `40013Ch` <- `FFFFFFFFh` then `007901D3h`, `400100h` <- `FFFFFFFFh` (57.527) |
| 57.545 | `400500h` <- `00010001h` (twice), `400158h` <- 1: end, 1.273 s after the acknowledge |

So the exception interrupt is taken ONCE in the round; the 87 reads of `400100h` = `00200000h` are reads inside one
long episode, not 87 services.

## The start of the exception service (identical for the three `00000010h` services up to the read of `400100h`)

`B81018h` <- 1; read `400500h` (0); `400500h` <- 0; read `400100h` (`00200000h`), `400704h` (`80000000h`),
`400714h` (0), `400208h` (`40h`), `404200h` (`CE97h`), `400708h` (0), `40070Ch` (0), `400110h` (0), `409B00h`
(`807EFBADh`), `409B78h` (0), `409B5Ch` (0), `400108h` (`01000000h`), `400118h` (`7FFh`), `502C90h`
(`007F0000h`), then per unit `5x5508h` (2) and `5x5730h`.

The `00000010h` services end after 37 accesses: per-GPC reads of `5x2638h` (5), `423D0Ch` <- `00040000h`,
`400100h` <- `10h`, `400500h` <- `00010000h` then `00010001h`, `400158h` <- 1.

## What the exception service writes (3,274 writes)

- 85 blocks of `1000h` in 22 GPC ranges of `8000h` from `500000h` (block index 5..12 within a range). Each block:
  `+2C4h` <- 1, 2, 0 five times and 0 twice more; `+50Ch` <- `11h` twice; `+704h` <- `80001C01h`; `+784h` <-
  `80001C01h`; `+398h` <- `072D0F00h`, `0C8F3030h`, 0. In 17 blocks `+704h` and in 17 others `+784h` is also
  written with `00001C01h`: 34 in all, the number of faulting units the driver's event texts name.
- 170 times: `409804h` <- 0; `8F7560h` <- 0, `8F7564h` <- 3; `8F7560h` <- 4, `8F7564h` <- 3; `409500h` <-
  `FFFFFFFFh`; `409504h` <- `38h` (85 times) or `39h` (85 times).
- Once each: `400500h` <- 0, `400100h` <- `00200000h`; at the end `D42AC0h` <- `010003D0h`, five writes of
  `D42AC4h`, `D42C00h` <- `010003E4h`.

Not identified here: what the blocks at `88Axxxh`, `8F7xxxh`, `D4xxxxh` are, and which of the values depend on the
fault. One round shows one path through the routine.

## The fault vector in every interrupt cycle

Each of the 1,868 interrupt cycles of the trace (`B81600h` read) acknowledges leaf 4 bit 4 (`B81010h` <- `10h`) and
writes the fault buffer's GET pointer `B83008h` (2 before the fault, 714 times; 3 after it, 1,154 times): stock
writes GET itself, whether or not a fault is queued. Not visible in a BAR0 trace: any RM control or firmware
message, and what the host tells Dxgkrnl.

## The method service (`400100h` = `00000010h`), complete

Three instances in the trace (16:34:55.017, 16:35:32.100, 16:35:32.138), identical in every access and value
except `409B00h` (`807EFBB1h`, `807EFBDAh`, `807EFBB4h`). 36 accesses after `B81018h` <- 1, 0.5 ms:

| # | access | value |
|---|---|---|
| 1 | read `400500h` | 0 |
| 2 | `400500h` <- | 0 |
| 3 | read `400100h` | `10h` |
| 4..13 | read `400704h`, `400714h`, `400208h`, `404200h`, `400708h`, `40070Ch`, `400110h`, `409B00h`, `409B78h`, `409B5Ch` | `10B0h`, 0, `40h`, `CE97h`, 1, 0, 0, (context), 0, 0 |
| 14 | read `400500h` | 0 |
| 15 | `400500h` <- | `00010000h` |
| 16, 17 | read `400700h`, `409638h` | 0, 5 |
| 18..28 | read `502638h`, `512638h` ... `5A2638h` (11 GPCs) | 5 each |
| 29 | read `423D0Ch` | 0 |
| 30 | `423D0Ch` <- | `00040000h` |
| 31 | `400100h` <- | `10h` |
| 32 | read `400100h` | 0 |
| 33 | read `400500h` | `00010000h` |
| 34 | `400500h` <- | `00010001h` |
| 35 | `400158h` <- | 1 |
| 36 | read `400100h` | 0 |

INFERRED from the words: bit 4 of `400100h` is the engine stopped at a method it leaves to the driver;
`400704h` = `10B0h` is that method and `400708h` = 1 its data; `423D0Ch` <- `00040000h` is what stock does for
it. Only this method and this data occur in the trace.

MEASURED on this driver, 2026-12-26 (build 20.0.16.2635, `Trial\GrException` = 1, vector routed to the host
and masked after the first of these): within about 3 minutes of desktop use GSP-RM stopped answering, the
session went fatal and every new context failed; without the value, same build, no failure. The driver
therefore gives these stock's service (`nv_win_core::gpu::gr_exception::service_method`).

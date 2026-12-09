Terminal crash record
=====================

**Z-LOG-1.** The terminal owner writes 256 bytes at offset ``0x1400`` in
its prefixed lowcore. Integers are big-endian. The disabled-wait PSW
address is ``0xAE0000`` for a saved crash or ``0xAF0000 + 2 * cpu_address``
if peer stop failed. Inspect the record after observing one of these PSWs.
The terminal CPU publishes the magic after writing the rest of the record.
If terminal handling faults after publication, the nested handler can
enter the crash wait using the saved record.

.. list-table:: Version 1 layout
   :header-rows: 1

   * - Offset and size in bytes
     - Field
   * - 0, 8
     - ASCII ``AFNCRASH``
   * - 8, 2 and 10, 2
     - Version (1) and record size (256)
   * - 12, 1
     - Cause (0 kernel fatal, 1 program interruption, 2 machine check)
   * - 13, 1
     - Validity flags, described below
   * - 14, 1 and 15, 1
     - Return-address count (0 through 8) and reserved zero byte
   * - 16, 8 and 24, 8
     - Old PSW mask and saved instruction address
   * - 32, 8 and 48, 8
     - Interrupted R15 and R14
   * - 40, 8
     - Program interruption ID (including ILC) or MCIC
   * - 56, 8
     - Starting stack pointer of the trace, or zero
   * - 64, 64
     - Up to eight kernel return addresses, youngest first
   * - 128, 128
     - Printable ASCII terminal diagnostic, zero-padded when space permits

Flags ``0x01``, ``0x02`` and ``0x04`` mark the old PSW mask, instruction
address and general registers as valid, respectively. ``0x08`` identifies
a trace of the interrupted supervisor context. Other traces start in the
terminal handler. ``0x10`` marks a walk that stopped at the frame limit or
on an invalid link. ``0x20`` marks a truncated text field. Unused fields
and addresses are zero. A program old
PSW contains the architecture's saved address, which can follow the
instruction that raised the interruption.

**Z-LOG-2.** For a stack trace the nucleus follows the s390x stack
backchain and reads each caller's saved R14 at offset 112. Links must be
aligned, increasing and entirely within one known CPU stack. Return
addresses must lie within the linked kernel text. An assembly entry frame
can end the chain. Inlined and tail-called functions may be absent.
Machine-check capture obeys the MCIC validity bits for the old PSW and
GPRs and skips stack walking. For system damage the record retains the
raw MCIC and marks saved context unavailable. Release ELFs retain source
line tables.
With the matching nucleus ELF, pass the saved PSW address or adjusted
return addresses to ``llvm-symbolizer --obj=affine``. Subtract one from
each return address to resolve the preceding call instruction.

**Z-LOG-3.** Hyperion's ``OSTAILOR AFFINE`` profile decodes this record
after a top-level z/Architecture CPU loads a crash disabled-wait PSW.
It uses the CPU's prefix to locate the record in guest absolute storage
and checks bounds, magic, version and field sizes before printing it.
``OSTAILOR +AFFINE`` and ``OSTAILOR -AFFINE`` change crash decoding while
preserving the current program-interruption trace mask.

Machine-check disposition
-------------------------

The BSP enables channel-report-pending interruptions at scheduler waits
and at a supervisor checkpoint before CSS services completions or accepts a
request. Only a channel-report MCIC with valid PSW, GPR, control register,
access register, logical storage and timer state can resume from one of
these known PSWs. The floating-point control register must also be valid.
The machine-check entry uses the emergency stack and records that reports
are pending. It restores the saved registers and timers and returns with
machine checks masked. All other delivered machine checks
enter the terminal path with the original MCIC.

The BSP drains up to 16 words per scheduler pass using STCRW until
condition code 1. An unfinished chain persists across passes. While reports
remain pending, the CSS engine defers completion and fencing work and
returns ``busy`` to new device requests. Runnable Threads can still execute.
A subchannel report identifies a route by its subchannel set and number.
Loss of reports, malformed chains and reports without a qualified
subchannel scope force reconciliation of all open CSS routes.

An affected active request enters quarantine and completes to its owner
with ``unknown_outcome``. The route retains the channel program and active
DMA pins across late status until an authorized reset verifies the fence.
An affected idle listener is stopped through the existing route teardown.
The device service chooses whether to reset and rebind. Newly attached
devices and replacement subchannel identities still require discovery and
grant reconciliation.

Hercules machine-check diagnostics
----------------------------------

At the Hercules panel, enable the injector with ``cmdlvl +debug``.
``mckinject crw <word> [word ...]`` queues hexadecimal channel-report words
as one batch. The guest receives the architectural notification at the
scheduler wait or checkpoint, and ``STCRW`` retrieves the words in order.

``mckinject raw <cpu> <mcic> [xdmg] [fsta]`` delivers synthetic evidence
through the machine-check vector on the specified running z/Architecture
CPU. All operands are hexadecimal. This mode overrides the interruption
masks so a test can exercise Affine's terminal handling in other contexts.
It models interruption delivery and the saved evidence. With
``OSTAILOR AFFINE``, inspect the crash at the resulting disabled wait.

The CSS stress suite exercises channel-report recovery with active I/O.
It also boots separate guests for terminal cases involving incomplete
saved state, a channel report outside the allowed checkpoints, and
system damage on a secondary CPU. It checks the CPU address, MCIC,
saved-context flags and crash wait in the Hyperion decode.

Hardware debugging
------------------

PER feeds the program-interruption path and uses its own event code and
address. Machine checks use their dedicated entry, stack and MCIC. CPU-MF
is a separate hardware interface. For future Budget accounting, discover
facility 67, query authorization with QCTRI, set counter controls with
LCCTL and measure deltas on the Budget's bound CPU with ECCTR. Facility 68
sampling has separate controls and requires sample buffers and
measurement-alert handling. Hyperion should advertise each facility only
after its guest-visible behavior is implemented. Use emulated measurements
for functional verification and hardware measurements for performance claims.

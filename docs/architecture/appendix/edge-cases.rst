Edge cases
==========

Each case names the rule it exercises and the behavior to specify and test.

.. list-table::
   :header-rows: 1
   :widths: 5 40 55

   * - #
     - Case
     - Required behavior
   * - 1
     - Pool exhausted during ``thread_kill`` finalization.
     - Cannot happen. The teardown record is reserved at creation (THR-3,
       POOL-3). Creation fails with ``out_of_pool_reserve`` instead.
   * - 2
     - Revoke caller dies midway.
     - Barrier stays. Any ``REVOKE`` holder re-invokes and resumes from the
       cursor (REV-5).
   * - 3
     - Lineage root deleted while a revoke cursor is unfinished.
     - Deletion completes the revocation first (REV-6). No hand-off path.
   * - 4
     - Handle slot generation exhausted.
     - The slot is retired and never reused (OBJ-3).
   * - 5
     - A capability queued in a Port is revoked.
     - Receive returns ``cap_revoked``. Nothing is delivered (IPC-6).
   * - 6
     - Lend revoked (caller timeout) while the receiver runs on another CPU.
     - The unbind sends a purge IPI to that CPU and waits (Z-WIN step 3).
       Receiver's next access faults as ``WINDOW`` (WIN-8).
   * - 7
     - Accessor racing ``window_unbind`` on another CPU.
     - Either the access completes before unbind returns, or it faults.
       No access completes after unbind returns (WIN-6).
   * - 8
     - Speculative ALB fill during unbind.
     - Prevented by invalidating the ALE before the epoch and purge
       (Z-WIN unbind step 1).
   * - 9
     - Thread destroyed, its DUCT storage reused immediately.
     - ``alb_dirty`` set on all CPUs in the history mask first (Z-WIN-5).
   * - 10
     - Receiver has fewer free lend slots than ``LEND`` capabilities.
     - Sender gets ``no_window_slot``. Nothing is delivered (WIN-15).
   * - 11
     - Sub-granule data in a lent granule.
     - The receiver can reach it (WIN-3). Clients must copy instead.
   * - 12
     - IPTE-range crosses a page-table boundary.
     - Specification exception. The kernel splits ranges at 1 MiB
       (Z-INV-3).
   * - 13
     - LC invalidation used while the Space has run on two CPUs.
     - Forbidden. LC only if the history mask is a subset of the local CPU
       (Z-INV-2).
   * - 14
     - ``Signal`` raised repeatedly before the receiver runs.
     - Coalesces. No ``queue_full`` (SIG-1).
   * - 15
     - A Port's busy interrupt source starves IPC.
     - Fair alternation between Signals and messages (SIG-3).
   * - 16
     - Transfer cannot prove the device stopped.
     - ``quarantined``. Pins are never released (XFR-3).
   * - 17
     - Fault handler dies while a thread is faulted.
     - Thread stays stopped with ``handler_unavailable`` (FLT-5).
   * - 18
     - Handle table full during ``cap_move``.
     - ``limit_exceeded``. The source handle remains live. The caller can
       grow the destination explicitly under OBJ-5 and retry.
   * - 19
     - CPU timer stopped by I/O interference.
     - The thread is charged less than wall time (Z-TIME-4). Reported in
       ``machine_info``.
   * - 20
     - Transaction in kernel code aborted by a remote IPTE.
     - Abort code 255 is expected. The fallback path runs.
   * - 21
     - CSpace grows after an index was retired.
     - All old indices and generations keep their state. Retired slots
       stay retired. Failed growth publishes no slots (OBJ-3, OBJ-5).
   * - 22
     - Child Pool merge races charging or last-handle cleanup.
     - A charge that wins prevents merge. A successful merge closes the
       child and returns its quota exactly once (POOL-5, POOL-6).
   * - 23
     - Last handle to a backing Region closes while two Spaces map it.
     - The backing remains owned. Both mappings and every pin must
       release their references before reuse (MEM-9, INV-4).
   * - 24
     - Receive copy faults after writing part of a transfer record.
     - Neither grants nor the reply continuation become live. The partial
       output is invalid. Any exposed provisional handle generation is
       consumed before reuse (IPC-5).
   * - 25
     - A middle call in a donated chain times out while a leaf runs.
     - The kernel stops the loan at the leaf and unwinds the affected hops.
       The surviving borrower receives the same Budget and its outstanding
       debt. The orphaned reply cannot run or return it again (IPC-14, BUD-6).
   * - 26
     - A client copies or mints a session capability with a different badge.
     - Copy preserves the issued badge. Mint fails with ``missing_right``
       unless the source has both ``DUP`` and ``SET_BADGE`` (OBJ-10, IPC-4).
   * - 27
     - Gate revocation races a new entry or a preempted activation.
     - Revocation blocks fresh entry and drains admitted activations before
       gate state can be reused (GATE-4). An aborted activation returns
       ``cap_revoked`` through its caller's context.
   * - 28
     - A producer enqueues as a consumer arms its Signal wait.
     - Publication is visible after acquire and the arm-and-recheck
       sequence prevents stranded work (IPC-15).
   * - 29
     - A Pool threshold is attached while quota is already low.
     - The recipient can observe the initial notification. Repeated
       crossings may coalesce and a snapshot returns the current quota
       (SIG-6, POOL-6).
   * - 30
     - A channel report names an active DMA transfer.
     - Resume from a validated checkpoint and drain the reports. Return
       ``unknown_outcome`` and keep the transfer's pins through late status
       until the scoped fence succeeds (FLT-7, XFR-3).
   * - 31
     - Channel-report MCIC lacks required validity or a restart PSW.
     - Save the machine-check crash record and enter terminal wait (FLT-7).

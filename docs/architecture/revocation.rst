Revocation and long operations
==============================

Derivation
----------

**REV-1.** Every capability belongs to a lineage rooted at the first capability
created for an object. Its lineage record remains live while descendants,
queued transfers or bindings refer to it. Moving or deleting a handle
preserves those references across slot reuse. Lineage storage is charged to
the Pool that reserved it and the charge stays until the record is released.

The nucleus materializes the root record on first derivation. Each
derived capability retains its own record and pins its immediate parent
record. ``cap_dup`` and ``cap_mint`` fund new records from the Pool backing
the receiving CSpace. A move carries the existing record and charge.
A Pool recovers a page when its last record on that page is released.
The final close of a chain retires up to 16 records. The scheduler
reclaims further records in batches between dispatches. Their Pool
charges remain until the scheduler returns their backing pages.

Region mappings, fault bindings, Signal bindings, Signal timers and Pool
threshold sources retain the lineage of the capabilities that authorized them.
A CSS transfer retains its Device authority until completion, cancellation,
or quarantine. A revoker requests cancellation through the IPL scheduler and
waits for the transfer to leave the hardware path or retain its staging in
quarantine. The DMA binding also registers its Device and Region lineages.
Revoking either unbinds the Region after the accepted transfer reaches a
terminal state, with its Region pin retained on quarantine.
Destroying the CSpace also retires its CSS bindings and requests. An idle
DMA binding releases its pin during teardown. An accepted request keeps
its command storage and DMA pin until completion, cancellation, or
quarantine. The kernel discards the departing CSpace's uncollected results.
Parked Port, Signal and futex operations retain it through completion
or cancellation. A received or detached reply retains the receive
authority through reply or abandonment.

Revoke
------

**REV-2.** ``cap_revoke(h)`` first raises a *lineage barrier*. From that
moment, any new derivation, binding or operation through a descendant fails
with ``cap_revoked``. Authorization and publication of a new use MUST be
ordered against the barrier. A use that commits first belongs to the set
the revoker must drain. A use that loses the race leaves no published
binding, handle or queued transfer.

**REV-3.** Revoke then removes descendants in bounded batches. For each
descendant it runs the type-specific unbind: unmap, window unbind, DMA fence,
signal detach and so on. Each unbind completes by the same rules as its own
operation (for example WIN-6, INV-2).

**REV-4.** A *cursor* stored on the lineage root records progress. When the
syscall's work budget is spent, the kernel yields and **restarts the syscall
transparently**. The caller sees one call.

**REV-5.** If the caller dies midway, the barrier continues to deny new uses
through the affected descendants. The scheduler takes over the cursor when
the caller dies or stops. A holder with ``REVOKE`` authority for the lineage
can also call ``cap_revoke`` to resume that cursor. The scheduler can retain a
queued entry after another caller finishes its epoch. If a later epoch
needs the same queue entry, the entry carries the later epoch and retains
its original record reference.
A suspended syscall saves the branch incarnation and epoch. It pins its
record only during a step, so an ancestor's sweep can finish while the
descendant's caller is still waiting for CPU time.

**REV-6.** ``cap_drop`` or ``obj_close`` on a root with an unfinished cursor
completes the revocation first. No other path decides that case.

**REV-7.** ``cap_revoke`` requires ``REVOKE`` on the invoking capability.
The lineage record reserves cursor storage and revocation can complete
without spare Pool quota.
Publishing the odd epoch under the allocator and live-use index locks
commits the barrier. The syscall or scheduler advances the cursor until
descendant slots and retained uses have drained.

For a single-page Region mapping, the z/Architecture implementation may
publish a successor translation root while a peer still has the old ASCE
attached. It copies and charges the changed table path to the Space's Pool,
then makes the successor current after all table reservations succeed.
Unchanged subtrees remain shared. The old path and revoked Region reference
stay charged and pinned until the old root's hardware attachments have
returned and all cached translations have been purged. New attachments
use the successor during that interval. If the Pool cannot fund the copied
path or saved PC-ss linkage pins the ASCE, revocation closes admission and
waits for purge before removing the leaf in place.

Selector ``0x07`` takes a handle with ``REVOKE`` in R2 and zero in R3 through
R6. The epoch barrier invalidates a subtree while preserving its siblings
and the invoking capability. The frame allocator serializes the epoch
change with allocation of child records.
A per-allocator intrusive tree indexes records by lineage root and record
incarnation. The cursor saves the last inspected record and the highest
incarnation present when the barrier rose. It walks at most 16 parent edges
per step and keeps its current target until the installed handle and any
retained uses are gone. A child count prevents completion while descendants
remain. Installed handles carry a CSpace incarnation and a generation-checked
handle. Each CSpace has a stable descriptor and its own gate. The revoker
tries the gate under the allocator lock and revalidates both fields before
removal. It releases that lock before type-specific retirement or retry.

A Region mapping, Signal Port binding, timer, Pool threshold, Thread fault
Port, parked wait or outstanding reply embeds a registration for the
derived authority that enabled it. The index pins the owner long enough to
acquire an owning reference. Owners remove entries before final destruction.
The revoker releases the index lock before acquiring the owner's lock and
revalidates the exact lineage record before detaching it. The cursor can
retry when the allocator, use index, CSpace gate or Space edit lock is held.
The Space keeps the purge cursor for either DAT revocation path, and the
revocation worker can continue after the invoking Thread stops or exits.
The revoked leaf's translation and Region pin are retained on the old
path until the purge completes. If the revoker drops the last Space
reference, the allocator queues the Space for retirement.
The Space's Pool funds slabs for derived mapping registrations. Each slab
is returned when its last registration is removed. Private leaf tables
use two frames and root-authorized mappings require no registration.
Parked operations return ``cap_revoked``. The caller's parked Port record
retains the reply authority after receipt, including when the receiver
moves a detached reply into a different CSpace.

Other long operations
---------------------

**REV-8.** ``thread_kill``, ``space_unmap`` of large ranges and ``region``
teardown use the same cursor pattern. No operation takes a companion
object or a ``(request, port)`` argument pair for completion. A caller that
wants to know when work finished waits on a Signal bound to the Port it
already uses, or simply returns from the restartable syscall.

**REV-9.** Preemption points: a restartable operation MUST check for pending
interrupts and higher-priority work at least once per batch, and the batch
size has a documented upper bound in ``machine_info``.

The restart limits query of ``machine_info`` uses R3 equal to 1 and R2 and
R4 through R6 zero. It returns 16 range-unmap steps in R3, 16 revocation
steps in R4 and zero in R5.
Range unmap counts each removed leaf, skipped DAT entry, or deferred table
check against the step limit. A configuration-wide leaf or branch edit
ends the batch. If leaf removal empties a page table, reclamation gets
its own dispatch. The scheduler charges the batch's CPU time to the
caller's Budget and admits pending external interruptions and
higher-priority work between batches.

Thread retirement uses storage reserved at Thread creation. The scheduler
detaches the execution context and releases the Thread's resources in
batches. A closing Task uses the same retirement steps for its shared CSpace
and Space reference. A last Space reference keeps its backing pinned while
the scheduler requests and waits for a TLB purge on each recorded CPU.
Later steps reclaim the tables and mappings. Other steps process one
capability slot, tracked Device, waiting Port sender, or DAT cursor advance.
A DAT cursor advance can scan up to 32 entries and processes at most one
live entry. The scheduler checks pending interrupts and runnable work
between batches. Retirement is scheduler overhead.

Scheduled ``obj_close`` and ``cap_drop`` first complete any active revocation
on the handle. Removing its slot commits the close and advances the slot
generation. The calling Thread owns the remaining retirement cursor in its
reserved control page and releases the CSpace gate between batches. Each
batch is charged to the caller's Budget. A suspended caller retains its
cursor. If the caller dies, the scheduler completes its committed close
before publishing the Thread's exit. The syscall returns after its own
retirement work completes. Independently retained references and device
quarantine keep their ordinary lifetimes.

The ``machine_info`` retirement limits query uses R3 equal to 3 and R2 and
R4 through R6 zero. R3 returns the step limit per batch, currently 16.
R4 and R5 return zero. Steps bound the amount of cursor work. Synchronous
invalidation and lock acquisition still contribute to elapsed time.

Termination
-----------

**REV-10.** ``thread_kill`` marks the Thread ``closing``, cancels its waits,
unbinds its windows (WIN-14), detaches its reply records (``server_gone`` to
waiting callers), and then finalizes. The thread's slot table and teardown
record are already reserved. The scheduler publishes the exit outcome after
resource cleanup, then sends the waiting kill replies in batches. A pending
outbound control request can retain the Thread's control page until its
reply arrives.

**REV-11.** A revoked capability queued in a Port is rejected on receive
(IPC-6). A revoked ``LEND`` capability unbinds its window (WIN-14).

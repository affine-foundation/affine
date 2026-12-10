Verification log
================

The PoP survey records checks against the z17 Principles of Operation text
supplied with the project. The text is OCR output and can contain transcription
errors, especially in facility and control-register bit numbers. Runtime
results identify the target and workload exercised.

Checked, consistent with the documentation
------------------------------------------

.. list-table::
   :header-rows: 1
   :widths: 60 40

   * - Claim
     - PoP area read
   * - IPTE is not complete until other CPUs finish accesses through the
       cleared entries.
     - INVALIDATE PAGE TABLE ENTRY
   * - IPTE-range (up to 256 entries) and its page-table boundary rule.
     - INVALIDATE PAGE TABLE ENTRY
   * - The LC bit clears only the local CPU's TLB (facility 51).
     - INVALIDATE PAGE TABLE ENTRY, INVALIDATE DAT TABLE ENTRY
   * - IDTE clearing-by-ASCE.
     - INVALIDATE DAT TABLE ENTRY
   * - CSP and CSPG purge every entry in the selected buffers on all CPUs
       and abort transactions elsewhere. The address operand chooses
       ALB, TLB or both.
     - COMPARE AND SWAP AND PURGE
   * - Only attached, valid DAT entries populate the TLB. Changes to valid
       entries that CPUs can use require an architected invalidation or
       replacement instruction, with the exceptions listed in note 5.
     - Translation-Lookaside Buffer, pp. 3-68–3-70
   * - Base-page leaves yield real addresses and apply prefixing.
       Enhanced-DAT segment and region leaves yield absolute addresses.
     - DAT process, pp. 3-62–3-63
   * - PALB purges the local ALB only.
     - PURGE ALB
   * - ALB can be cleared by PALB, CSP/CSPG, SET PREFIX and CPU reset only.
     - ART-lookaside buffer rules
   * - Invalid-to-valid ALE takes effect by the end of the instruction. Changing
       a valid entry before purging is unpredictable. ALB may form entries
       speculatively for attached, valid entries.
     - ART-lookaside buffer rules
   * - ALE fetch-only bit.
     - Access-list-entry format
   * - ALE-sequence and ASTE-sequence exceptions exist.
     - Interruptions (program exceptions)
   * - MVCOS: per-operand space and key, 4096-byte limit, CC 3, special
       operation rules.
     - MOVE WITH OPTIONAL SPECIFICATIONS
   * - CPU timer behavior, interrupt code 1005 hex, CR0 bit 53, possible stop
       under I/O interference.
     - CPU timer
   * - Format-1 CCW 31-bit data address; format-2 IDAW and MIDAW 64-bit.
     - Channel program formats
   * - KDSA function codes include ECDSA P-256/384/521 and EdDSA Ed25519/Ed448.
     - COMPUTE DIGITAL SIGNATURE AUTHENTICATION
   * - Ed25519 verification uses function 32 and passes the complete message
       with a big-endian signature and public key in its parameter block.
     - KDSA-EdDSA-Verify, Figure 26-14
   * - MSA extension 5 introduces PRNO. Extension 7 adds true random
       generation, including the conditioned-output operand.
     - MSA extensions 5 and 7, PERFORM RANDOM NUMBER OPERATION
   * - Native KMAC HMAC and protected HMAC key functions are in MSA
       extension 11. KMA AES-GCM is in extension 8.
     - Message-Security-Assist Extensions 8 and 11
   * - IEP is facility 130 and enabled in CR0 bit 43. AFP-register control is
       CR0 bit 45.
     - Facility list, control registers
   * - Facility bit assignments 8, 13, 27, 51, 73, 78, 129, 130, 155, 170, 196,
       197.
     - Assigned facility bits
   * - A vector-enablement control exists.
     - Index and vector chapters
   * - Stacking PROGRAM CALL has controls for secondary-space selection
       and EAX. The linkage stack has architected register extraction.
     - Program-call chapters

Checked, and different from an earlier statement
------------------------------------------------

* PALB is local to the CPU. An earlier draft assumed one local purge suffices
  for any unbind. It does not. The epoch protocol in :doc:`../binding/z-windows`
  replaces that assumption.
* The CPU timer is not exact. It may stop under I/O interference.
* zPCI is not in the PoP.
* SIE is not in the PoP.

Scope of the PoP survey
-----------------------

The original survey used the PoP text alone. The following entries record
subsequent Hercules runs.

Software root verifier on Hercules
----------------------------------

A four-CPU IPL of the release nucleus verified a signed root image
and ran it to exit status zero. A one-byte ELF mutation under the original
signature and a noncanonical signature scalar both produced
``AFNSYEX022E``. An unsigned image produced ``AFNSYEX024E`` and a weak
configured trust key produced ``AFNSYEX026E``. These rejection cases
failed before the nucleus parsed the ELF. Hercules reported facility 155
disabled. The KDSA parity tests and the IBM Z measurements specified in
:doc:`../binding/z-crypto` remain open.

The normal ``cargo xtask test`` root workload and ``cargo xtask demo --test``
now sign their exact ELF, build a nucleus with the matching test public key,
and omit ``afn.sys.execution.development``. Both require the root-signature
verification diagnostic before accepting workload completion. System
Hercules passed these signed workloads at 4 CPUs and at 256 CPUs with CSS
stress. The package command rejects an unsigned root unless the caller
explicitly selects ``--development``. Its ``--root-key`` path was also
checked for an exact-ELF signature and matching embedded trust key.

CSS and the 3270 service on Hercules
------------------------------------

``cargo xtask test --css-stress`` passed on 4 and 256 CPUs. In each
run a delayed DMA read completed after the driver's 600 ms Port wait expired.
A transfer configured for 250 ms entered quarantine at 250 ms in the fixture.
Driver termination and capability revocation left the DMA Region pinned
through late completion. Reset released it and a new driver completed a read.
The legacy submit selector uses a 500 ms default. ``device_submit_timed`` takes
the driver's relative transfer timeout. See :doc:`../binding/z-io`.

``cargo xtask demo --test --cpus 256`` passed input, reconnect, driver restart
both while idle and with I/O outstanding, and clean exit over TN3270.

Application fault recovery on Hercules
--------------------------------------

``cargo xtask demo --test`` passed on 4 and 256 CPUs with an additional
TN3270 operation-exception case. The supervisor reads the pending fault and
the stopped Thread's saved registers, consumes the fault reply, retires the
Thread, and fences the device. It checks that the Pool has returned to its
pre-service charge before starting the replacement. Generation 4 displays
operation exception ``0001``, the faulting instruction address, the saved
PSW instruction address two bytes later, and the saved stack pointer. The
replacement serves the same terminal, reads a record through the existing
DASD service and exits cleanly. The DASD service generation and read count
verify that the supervisor preserved the peer service and its state.

Budget overshoot samples on Hercules
------------------------------------

The scheduler IPL suite compares the CPU timer charge for each dispatch
against the quota remaining before that dispatch. The fixture samples 16
Budget exhaustions each from a problem-state spin loop and a userspace loop
issuing successful ``obj_info`` calls. Both use a 500 microsecond quota, with
20 ms and 37 ms periods respectively. Record ``AFNSYTS012I`` reports the
largest overshoot per workload in CPU timer ticks.

.. list-table::
   :header-rows: 1

   * - Online CPUs
     - Spin loop maximum
     - ``obj_info`` loop maximum
   * - 4
     - 105 µs
     - 5.5 µs
   * - 256
     - 533.5 µs
     - 11.5 µs

``AFNSYTS013I`` reports the largest observed charge for a range-unmap
continuation and a capability revocation continuation. The range-unmap test
removes 18 mapped pages across multiple dispatches with a 100 microsecond
quota and a 1 ms period. The revocation measurement uses the existing Port
revocation cases driven by ``cap_drop`` and ``obj_close``.

.. list-table::
   :header-rows: 1

   * - Online CPUs
     - Range-unmap charge
     - Range-unmap overshoot
     - Revocation charge
   * - 4
     - 141 µs
     - 125 µs
     - 47.5 µs
   * - 256
     - 288.5 µs
     - 195.5 µs
     - 30.5 µs

Each row is one IPL, with all measured Threads on the boot CPU. The
continuation charge includes the steps completed during a single dispatch.
The overshoot uses the quota left at dispatch, which can be smaller than
the configured quota. BUD-2 qualification requires a worst-case analysis of
the kernel paths and timing guarantees of the platform being qualified.

Continuation phase samples on Hercules
--------------------------------------

``AFNSYTS014I`` records the count, total and maximum CPU timer ticks of
each phase during a measured continuation. The range-unmap runs below each
removed 18 base pages from a Space with a retained reference, which takes
the configuration-wide invalidation path. The measured Thread ran on the
boot CPU with a 100 microsecond quota per 1 ms window.

.. list-table:: Largest phase samples in microseconds
   :header-rows: 1

   * - Online CPUs
     - Leaf IPTE
     - Mapping release
     - Empty-table check
     - Table reclamation
     - Contended Space lock
     - Port revocation step
   * - 4
     - 6.5
     - 8.5
     - 38
     - 7
     - 2
     - 15.5
   * - 256
     - 891
     - 63.5
     - 39
     - 48
     - 2
     - 16

The lock column comes from a separate run of the same unmap workload with a
peer holding the Space lock until the measured CPU queues for it. The peer
releases the lock as soon as it observes a waiter. The sample therefore
describes one forced handoff. Table reclamation includes parent-entry
invalidation and backing release. Lock wait can also appear inside another
phase's sample. CPU timer reads add measurement overhead.

At 256 CPUs, the uncontended case recorded 6,453.5 microseconds total for
18 leaf invalidations and 140.5 microseconds for 21 empty-table checks.
Its largest quota overshoot was 931 microseconds. The variation between
emulator runs and the synchronous invalidation cost leave the IBM Z
overshoot bound open.

The 4- and 256-CPU CSS stress runs also removed a range larger than one
unmap batch while the delayed 3390 DMA read remained active. The workload
checked that the mapping was gone and the Device still reported busy after
unmap, then collected the read result and exercised timeout recovery.

Budget replenishment on Hercules
--------------------------------

``AFNSYTS016I`` confirms the scheduler checked at least 16 resumes per
workload following timer-charged exhaustion in the spin and ``obj_info``
loops. The test also seeds both Budgets with enough debt to consume a full
subsequent window. It checks the first dispatch and every observed resume
after exhaustion against the recorded window and carried debt. The same
assertions apply after exhaustion during both range-unmap cases, including
the case with a second CPU holding the Space lock. The IPL and CSS stress
suites passed at 4 and 256 online CPUs.

Thread retirement on Hercules
-----------------------------

``AFNSYTS017I`` records the Thread retirement test. A Thread exits with a
128-slot CSpace and 80 Region mappings. A higher-priority peer dispatches
while the exiting Thread is closing and its exit outcome is still pending.
The fixture checks the final outcome, returns the scratch Region and checks
that the Pool charge returns to its initial value. The IPL and Rust root
workloads pass on 4 and 256 online CPUs. The 256-CPU CSS stress workload
also checks driver termination and restart with a DMA transfer outstanding.

Task close with pending faults on Hercules
------------------------------------------

The nucleus IPL suite closes a Task between fault inspection and mapping
publication while the wait remains linked. The ordinary reply and the
mapping commit both return ``fault_closed``. The mapping attempt returns
its reserved DAT tables to the Pool.

The Rust root workload runs both close/reply orderings against a faulting
Thread on a second CPU and checks mapping visibility and Pool charges.
The CSS stress workload closes one Task with a detached IPC reply, a
delayed DASD read, and a remote member waiting for the pager. The pager's
reply returns ``fault_closed``, the client receives ``server_gone``, and
the DMA Region remains pinned until reset. A replacement driver then
completes a read.

Channel-report recovery on Hercules
-----------------------------------

``cargo xtask test --css-stress --cpus 4`` and the 256-CPU run queue 18
channel-report words while a 3390 read is outstanding. The reports name
the same subchannel number in a different set. The nucleus drains 16
and then 2 words, and the original read completes.

A second, delayed read receives a report for its own subchannel. The
client observes ``unknown_outcome``, and a console write completes before
the read's late ending interruption. The test checks that the Region
cannot split both before and after late status. Reset matches clear
completion, releases the pin, and a fresh binding can read again.

On both CPU counts, separate IPLs inject a channel report with invalid saved
state, a report with valid saved state outside a restart checkpoint, and
system damage on a secondary CPU. Each enters disabled wait. Hyperion
reports the interrupted CPU, raw MCIC and saved-context flags. The system
damage case includes validity bits in the injected MCIC and advertises no
saved context.

FICON CTC on Hercules
---------------------

The 4-CPU root workload and 256-CPU CSS stress workload connect two local
CTCE FICON endpoints. Userspace enables listening and selects extended mode
on both peers. The workload leaves a CTC read outstanding while the 3270
listener and 3390 DMA checks complete. It exchanges records in both
directions, including a write started before the peer sees attention and
submits its read. It also checks write snapshots, retryable input collection
and rejection of consumed tickets.

An unmatched read returns ``unknown_outcome``. Fence and reset stay
``not_quiescent`` until the peer supplies late ending status. A subsequent
reset and rebind permit a 3,072-byte transfer and restore the original Pool
charge after teardown. The nucleus IPL suite also checks that quarantined
results preserve CSpace ownership.

Scoped range invalidation on Hercules
-------------------------------------

The range-unmap continuation now chooses its scope under the same lock
that records first attachment of the Space on each CPU. The uncontended
18-page workload still retains an extra Space reference but uses local
IPTE where facility 51 is enabled. The contended workload now also reads
the first mapped page on the second CPU before acquiring the edit lock.
After removal it verifies that the second CPU can no longer read that page.

With local range IPTE, the 4- and 256-CPU runs each issued five leaf
invalidations. The corresponding total CPU timer charges were 25.5 and
394 microseconds. The cross-CPU workload issued 18 single-page broadcasts,
with totals of 157.5 and 5,649 microseconds respectively. The 256-CPU
maximum single leaf operation was 250 microseconds for the local workload
and 353.5 microseconds for the cross-CPU workload. Range broadcasts were
also evaluated, but had a larger observed maximum indivisible cost and
are excluded from this continuation. These are individual emulator samples.
The cross-CPU synchronization cost still needs a BUD-2 bound.

Bounded live-DAT purge polling
------------------------------

The live-DAT purge continuation now handles one recorded CPU per scheduler
poll. A local entry performs one local purge and returns. A remote entry
queues or polls one ``TlbPurge`` acknowledgement and returns. This prevents
the continuation from scanning the complete Space history mask in one
dispatch. The release IPL and root suites passed on 4 and 256 system
Hercules CPUs after this change. The 256-CPU CSS-stress run also passed its
machine-check terminal cases. Remote acknowledgement latency and the final
BUD-2 platform bound remain open.

The IPL mapping test exercises a range crossing a page-table boundary
and verifies that an adjacent mapping outside the requested range remains
accessible. Separate four-CPU IPLs with facility 13 and facility 51
disabled each passed with 18 single-page invalidations. The 256-CPU CSS
stress workload also passed, including range unmap during delayed DMA.

Cross-CPU branch reclamation on Hercules
----------------------------------------

The contended 18-page workload now primes the first and last translations
on the peer CPU and keeps a mapping in a separate branch. After unmap the
peer faults on both removed pages and can still read the retained mapping.
The suite then checks that cleanup restores the original Pool usage.

On 256 CPUs the workload issued ten single-page IPTE broadcasts and one
branch invalidation. ``AFNSYTS014I`` records leaf invalidation in phase
``0200`` and branch invalidation in phase ``0206``. The two phases totalled
3,122 microseconds, compared with 5,430.5 microseconds for the 18 single-page
IPTE broadcasts alone in the preceding run. The largest single IPTE took
348.5 microseconds. ``AFNSYTS015I`` recorded a maximum Budget overshoot of
375.5 microseconds against a configured quota of 100 microseconds. These
are emulator observations. One synchronous broadcast can still consume
more than the configured quota.

The IPL and root workloads passed on four and 256 CPUs, including the
256-CPU CSS stress run. Separate four-CPU IPLs with facility 13 and facility
51 disabled also passed.

Temporary kernel copies and invalidation scope
----------------------------------------------

The scheduler IPL suite now runs the same 18-page contended range unmap
after either registering the peer through the dispatch attachment path
or performing temporary peer MVCOS copies.
Both cases check that the peer can read the first and last pages before
unmap, faults on both afterward, and can still read a separate mapping.
The temporary-copy case also checks that success and fault clear the peer's
history bit when local clearing is available. The persistent attachment
keeps its bit across copies.

In one 256-CPU run, leaf and branch invalidation totalled about 3,770
microseconds with a persistent peer attachment and 222.5 microseconds after
temporary copies. These totals measure the unmap, excluding the peer's
copies and local purges. The 4-CPU facility-51-disabled run exercised the
broadcast fallback.

Unmap and reclamation dispatches
--------------------------------

The scheduler IPL suite makes the last leaf of the contended range
executable so the page-by-page path reaches an empty table. A retained
executable alias keeps the direct map sealed during the measurement.
The test observes 18 leaf invalidations and one subtree invalidation.
Each dispatch records at most one of those operations. The peer checks
translation failure for the removed mappings and continued access to
the retained alias.

The DAT IPL suite also checks that an interrupted unmap leaves the
empty table charged, a new range unmap can reclaim that charge, and
reclamation preserves a mapping installed in the interim. A single
configuration-wide IPTE can still exceed the 100 microsecond quota.

TLB purge after peer dispatch
-----------------------------

The scheduler IPL suite prepares the Space on the boot CPU and warms
translations on a peer using the production dispatch attachment path.
The peer's CPU-history bit clears on return when facility 51 is enabled.
The boot CPU can then use local IPTE during unmap. The peer faults on the
first and last removed mappings and can still read the retained mapping.

In the 256-CPU CSS stress IPL, leaf and branch invalidations took 363.5
microseconds following peer return, compared with 6,416 microseconds in
the case that kept the peer's history bit. Both workloads used the same
18-page layout. The samples time unmap invalidation only. The local PTLB
on the peer is charged to the dispatch that used the Space. A separate
IPL with facility 51 disabled verified the configuration-wide fallback.

Dispatch accounting and Space retirement
----------------------------------------

The ART IPL fixture gives the window probe a one-tick dispatch slice. The
slice expires during setup. The probe then runs with a normal slice and
checks the original Region contents before its write. The DAT fixture
checks that admitting the last Space reference to retirement preserves its
Pool charge. The ASCE invalidation step also preserves the charge and keeps
the direct alias of the executable page sealed. Reclamation releases the
backing and restores the initial Pool usage.

The nucleus IPL and Rust root tests passed on 4 and 256 Hercules CPUs. The
256-CPU CSS stress run passed delayed DMA completion, Task close and
recovery. The TN3270 demo also passed at 256 CPUs. ``AFNSYTS015I``
recorded a 452 microsecond Budget overshoot in the 100 microsecond
contended unmap workload in that run.

Capability close and active-peer invalidation
---------------------------------------------

The scheduler restart suite invokes ``obj_close`` and ``cap_drop`` on a
128-slot CSpace containing Ports. The handle is removed on admission and
the Pool charge is still held. A higher-priority member of the same Task
runs between batches and gets ``invalid_handle``. The ``obj_close`` case
checks that the charge has returned when the syscall returns. The
``cap_drop`` case kills the caller after the first batch and verifies
that Thread retirement drains the committed close and returns the charge.

The active-peer unmap case keeps the Space installed in CR1 on the peer
while it reads through MVCOS. The boot CPU removes 18 pages and reclaims
their page table. The peer verifies translation exceptions for the first
and last removed pages and can still read the retained mapping before it
leaves the Space. Each measured dispatch performs at most one leaf or
branch invalidation. The largest observed single leaf invalidation was
12 microseconds on 4 CPUs and 599.5 microseconds on 256 CPUs in the
standard IPL runs. ``AFNSYTS018I`` recorded overshoots of 138.5 and
652 microseconds respectively against a configured 100 microsecond Budget.
Repeating the IPL for the 256-CPU CSS stress suite gave a maximum single
leaf invalidation of 643 microseconds and an overshoot of 627.5
microseconds. The 256-CPU CSS stress and TN3270 demo workloads passed.
These samples describe emulator runs. BUD-2 remains open across
synchronous cross-CPU invalidation and other indivisible kernel work.

Space edit contention and global IPTE ranges
--------------------------------------------

The 18-page active-peer fixture now uses a distinct physical page for each
leaf. The peer reads every page before unmap and checks every removed
translation while the same ASCE remains attached. The retained mapping
stays readable. In the lock contention fixture, the editing peer holds
the lock until the measured continuation yields. The fixture checks that
no leaf or branch invalidation occurred on that dispatch, then releases
the lock and checks that the original cursor completes the removal.

A 256-CPU Hercules comparison tried configuration-wide IPTE in runs of up
to four adjacent leaves, with the final executable leaf handled separately.
Six leaf instructions took 4,602.5 microseconds in total. With facility
13 disabled the same fixture issued 18 single-page IPTEs totalling
5,506.5 microseconds. The largest observed Budget overshoot was 1,016
microseconds with the range path and 396.5 microseconds with single-page
IPTE. The binding uses range IPTE for local clearing and single-page IPTE
for configuration-wide leaf edits. These emulator observations leave
the BUD-2 bound open.

The final IPL and root-task suites passed on 4 and 256 CPUs. Separate
4-CPU IPLs with facility 13 or facility 51 disabled also passed, along
with the 256-CPU CSS stress and TN3270 demo. The final 256-CPU active-peer
fixture observed Budget overshoots of 346.5 microseconds in the standard
IPL and 423.5 microseconds in the IPL preceding CSS stress.

Scheduler contention and retired Space acknowledgement
------------------------------------------------------

An IPL test holds the Space edit lock on a peer CPU. First attachment of a
higher-priority Thread defers, and a lower-priority Thread runs while the
lock is held. After release, the original Thread enters problem state. The
revocation restart test holds the same lock during an attempt to detach a
revoked mapping. The continuation leaves the mappings in place during
contention. After release, the test kills the revoker following a partial
batch and verifies that the orphaned epoch drains and the old authority
remains invalid.

A retired Space test leaves a translation cached on a remote CPU and masks
external interrupts there. Retirement waits across multiple passes, with
its tables and mappings still charged to the Pool. After the CPU handles
the external call and acknowledges PTLB, retirement drains the tables and
restores the original Pool charge. These cases passed on 4 and 256 Hercules
CPUs, alongside the Rust root workload and 256-CPU CSS stress suite.

The frame allocator check occupies a 65-page aligned run, allocates a
single page below it using a real-address ceiling, then verifies reuse of
that page after return. The original test also checks exact Pool accounting
and contiguous allocation. The new single-page path uses the bitmap summary
to skip full words. During verification, a larger IPL stack frame exposed
an overlap between the root scheduler's storage and the IPL test stack.
Root scheduler construction now starts after the IPL suites have returned.

The active-peer unmap workload still pays for synchronous invalidation of
live DAT entries. On one final run, its maximum observed overshoot was
154.5 microseconds on 4 CPUs and 1,043.5 microseconds on 256. These samples
are per-dispatch CPU-timer observations. BUD-2 remains open. Hyperion's
configuration-wide invalidation waits for active host CPU threads to reach
their synchronization points and supplies no maximum wait time.

Mapping, reply, and CSpace contention
-------------------------------------

The pager fixture holds the Space edit lock on a peer while a fault reply
is pending. The map attempt defers without consuming the reply or changing
Pool usage. The fixture then closes the Task before retry, verifies
``FAULT_CLOSED`` and an absent leaf, and checks that the failed commit
returns the reserved tables. The CSpace fixture holds a destination gate
while move and grow contend. It checks that the source handle remains valid,
the destination remains empty, and Pool usage stays constant. After release,
growth and move succeed, the old handle is stale, and teardown returns the
original Pool charge. The pager fixture also runs Port receive with an
expired dispatch timer, then receives the original fault with a fresh slice.

The nucleus and root conformance workloads passed on 4 and 256 system
Hercules CPUs. The 4-CPU IPL also passed with local TLB clearing disabled.
The 256-CPU run included CSS stress, machine-check termination, and the
existing 3270 regression. In these standard IPL runs the active-peer unmap
overshoot peaked at 131 microseconds on 4 CPUs and 393.5 microseconds on 256.

External root image
-------------------

The normal release packager staged a separately assembled s390x ELF at
entry address ``0x12340000``. The program read the version and grant count
from the bootstrap manifest, used ``OBJ_INFO`` on its Pool, checked
``MACHINE_INFO``, and called ``THREAD_EXIT`` with ``0x600D``.
On four Hercules CPUs the release nucleus authenticated the root ELF and
logged the status from its root Thread. The nucleus was built without
the IPL test feature. This exercises the packaging, root entry and ABI
with an image built outside the source tree.

Pool retirement and pager Space identity
----------------------------------------

IPL exercises retirement of a 34-level Pool ancestry and a closing Pool
with 17 threshold sources. Beyond the first 16 steps, the remaining work
keeps its charges and resumes through the allocator retirement queue.
The tests observe quota retained between batches, rebinding of a Signal
once its threshold source is detached, and exact return of the charges.

The pager reply now identifies the faulting Space by incarnation. The
root conformance workload checks rejection of another Space's authority
before retrying with the correct Space. The IPL suite also checks that
Task close rejects an outstanding reply and leaves the mapping absent.
IPL and root conformance passed on 4 and 256 Hercules CPUs. The 256-CPU CSS
stress, machine-check checks and 3270 regression also passed.

Restartable CSpace allocation and device acquisition
----------------------------------------------------

The IPL scheduler suite checks that a peer cannot use a staged high CSpace
slot before publication. It interleaves growth with a second growth and
with a move of the management handle. It also checks out-of-Pool rollback
and caller death. A radix directory boundary test checks success with
exactly enough quota and rollback with one page less. Root conformance
creates a 4,096-slot CSpace through SVC and checks quota return after
failed creation and after close.

In the restart suite, the BSP closes a Space through ``OBJ_CLOSE`` while
an AP masks external interruptions after using that Space. The closer
reaches the retirement wait, a lower-priority Thread runs, and the
frames remain charged. The close and frame return complete after the AP
services the purge. This verifies retirement of the last Space reference.
Live shared mappings still have configuration-wide invalidation paths.

The 256-CPU CSS stress profile adds 256 printer endpoints to the existing
IPL, console, terminal, DASD and CTC devices. The root workload verifies
that enumeration exceeds the old 254-grant limit. It checks duplicate
and mismatched acquisition, stale handles, fencing, reacquisition and
Pool return. Both the four-CPU and 256-CPU IPL and root suites passed
using system Hercules. The 256-CPU machine-check and 3270 regressions
passed with the same local SDK and loader configuration.

Delayed mapping revocation and successor roots
----------------------------------------------

The IPL restart suite drives ``CAP_REVOKE`` against a Region with an
executable mapping. It delays a peer with a cached translation and a
peer with the Space still installed in CR1. In both cases an unrelated
Thread is dispatched into the successor while the peer retains the old
ASCE. The tests check that the revoked mapping is absent, an adjacent
mapping still works, a writable alias remains rejected, and both old and
new table paths remain charged while acknowledgment is pending. In the
active-peer case the suite kills the revoker before releasing the peer.
The orphan worker completes withdrawal and releases the old path after
the peer returns. The writable alias then succeeds and Pool usage returns
to baseline after teardown. A fully charged Space Pool exercises the
admission-closure fallback when it cannot fund a copied path.

The scheduled PC-ss fixture faults on an unmapped page in the callee
using primary translation and ALET 1 secondary translation. Both faults
report the callee's Space incarnation. The Rust root pager workload
also receives an ALET 1 page fault, rejects a mapping reply for the wrong
Space, then maps the missing page in the faulting Space and observes the
child exit after the retried load.

The release nucleus built successfully. The IPL and Rust root workloads
passed on 4 and 256 system Hercules CPUs. The 256-CPU run included CSS
stress and passed all three machine-check terminal cases. Other shared-Space
edits, direct-map permission changes, and the BUD-2 execution-time bound
remain open.

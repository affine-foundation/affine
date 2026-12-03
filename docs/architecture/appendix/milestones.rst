Milestones
==========

Each milestone ends with tests that cite rule identifiers.

1. **Entry.** ZXFL hands off to the Rust entry. STFLE check runs. The
   emergency console works under Hercules and QEMU.
2. **Objects.** Pool, Region, Space, CSpace, handles, ``obj_create`` and the
   generic capability operations. ``OBJ-*`` and ``POOL-*`` tests pass against
   the model and the target. Exercise shared backing, rights attenuation,
   stale handles, atomic quota return and frame reuse after references drain.
3. **Execution.** Stage a static s390x ELF through ZXFL. Define the
   handoff for its entry, loadable segments and permissions. The nucleus owns
   the final backing, initializes the stack and dispatches the Thread on the
   boot CPU through the production entry and return path. Switch between two
   address spaces under the CPU timer. Verify register isolation, Budget
   exhaustion and that a bad user instruction stops its Thread. Exercise
   ``THR-*`` and ``BUD-*`` on the model and target. Build the root
   capability manifest and have the packaged root task start a second
   task through capability-checked operations (BOOT-3, BOOT-6, BOOT-7).
4. **Run two isolated services.** Implement Port call and reply through the
   ordinary scheduler, then Signals and fault Ports. Exercise cancellation,
   timeout, stale replies, revocation and failed delivery. Run ``IPC-*``,
   ``SIG-*``, ``FLT-*``, ``REV-*`` and ``FUT-*`` on the model and target.
   Exercise bounded Budget donation against the reference scheduler before
   enabling donated call chains.
5. **Benchmark bulk data paths.** Compare reusable mappings, mapped lend and
   ART lend. Test ALE publication, unbind and DUCT reuse on multiple CPUs.
   Measure setup, throughput and tail latency for revocation and invalidation.
   Run ``WIN-*`` and ``INV-*`` on the model and target.
   Use the results to settle the window ABI and its hardware-profile checks.
6. **Drive I/O from userspace.** Deliver discovered Device capabilities as
   each hardware binding comes up. Exercise completion and fencing with
   mediated CSS console and DASD. Qualify one zPCI function by testing DMA
   confinement, interrupt routing, and driver restart with outstanding I/O.
   For QDIO, establish queue and buffer ownership and verify both survive
   driver exit until the adapter is fenced. Expose native queues only on
   profiles with proven confinement and teardown.
7. **Evaluate native extensions.** Test and benchmark the PC-ss gate
   binding against Port rendezvous. Exercise ``GATE-*`` on the model and
   target before advertising it. Evaluate a Guest (SIE) context once
   memory and device delegation can support a guest. Measure per-Budget
   counters independently of either feature. Compare strict software
   Ed25519 verification with KDSA and qualify PRNO entropy delivery
   against :doc:`../binding/z-crypto`.
8. **Harden the runtime.** Stress invalidation and object teardown on SMP,
   exercise the machine-check path, and run fault injection across the
   kernel and I/O boundaries.

Current qualification priorities
--------------------------------

The Hercules baseline runs the IPL suite and an isolated Rust root workload
on 4 and 256 CPUs. The exercised paths include object ownership, Budget
exhaustion and replenishment, Port IPC and fault delivery, ART windows,
and mediated CSS. The 3270 demo has passed reconnect and driver restart with
I/O outstanding on 256 CPUs. See :doc:`verification-log` for run details.

1. Qualify BUD-2 before enabling Budget donation. On Hercules, the IPL tests
   check replenishment after timer-charged dispatches and measure leaf
   invalidation, empty-table checks and reclamation, contended acquisition
   and revocation steps. The CSS stress workload checks range unmap with a
   DMA read outstanding. BUD-2 still requires a bound for indivisible kernel
   work before publishing one through ``machine_info``.
2. Extend the Hercules conformance runs to exercise SMP invalidation,
   capability revocation and object teardown together. Complete the host
   reference model required by :doc:`../construction`. Use these cases for
   storage-protection, interruption and CSS fencing qualification when an
   IBM Z target is available.
3. Complete the verified boot chain and machine-check qualification. ZXFL
   must authenticate the nucleus. Channel-report recovery resumes only
   validated scheduler checkpoints. Other delivered machine checks retain
   the terminal path. Physical device replacement still requires discovery
   and grant reconciliation.

Native zPCI and QDIO require target-specific DMA and teardown qualification.
User-registered PC-ss gates require the authority and lifecycle checks below.

Boot and memory ownership
-------------------------

Implement Region ownership before sharing physical backing across Spaces
(MEM-9). Use 4 KiB leaves to exercise the ownership, invalidation and
permission paths before promoting larger mappings. Use boot construction
of the first context to exercise the same mapping and dispatch path
(BOOT-7). That execution check can run during the Objects milestone.

IPC and service resources
-------------------------

Use independently budgeted services and ordinary Port dispatch as the
reference for donation and direct handoff (IPC-11, IPC-12, IPC-14, BUD-6).
Exercise chunked CSpace growth and quota return under concurrent allocation
before integrating a userspace quota broker (OBJ-5, POOL-5, POOL-6).
Use existing mapped Regions and Signals for streaming (IPC-15).

Service replacement uses a versioned state handoff, draining or fencing
and a defined cutover for name lookup. Retry after ambiguous completion
requires an idempotent operation or deduplication that survives the cutover.

Program Call with space switching
---------------------------------

The scheduler can install one stacking entry on a kernel-created Thread.
The caller and callee use distinct Spaces with one shared CSpace and
Budget. The IPL suite exercises a syscall that copies from callee memory,
Signal wait and wake, PROGRAM RETURN, timer preemption, retirement,
and rejected linkage indices. The echo benchmark measures dispatch with
the same linkage code.

User registration requires the authority checks and lifecycle in GATE-1
to GATE-4. Qualify bounded nesting, caller register and window exposure,
stale entry rejection, fault unwind and in-flight revocation before
advertising a gate convention. Port IPC continues to provide independently
scheduled servers and capability transfer.

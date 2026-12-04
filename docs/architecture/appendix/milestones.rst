Milestones
==========

The numbered milestones define the delivery scope. The migration sequence
below orders the remaining work against the current implementation. Each
milestone ends with tests that cite rule identifiers.

1. **Entry.** ZXFL hands off to the Rust entry. STFLE check runs. The
   emergency console works under Hercules. Record other target profiles
   separately as they are exercised.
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

Migration baseline
------------------

Hercules is the primary development and acceptance target. The IPL and
isolated Rust root workloads have exercised Pool, Region, Space and CSpace
ownership, Budget exhaustion and replenishment, Port IPC and fault delivery,
ART windows and mediated CSS on 4 and 256 CPUs. The 256-CPU runs also cover
3270 reconnect and driver restart, channel-report recovery and DMA
quarantine. These runs establish a behavioral baseline for migration.
The host reference model, a qualified Budget overrun bound and loader
authentication of the nucleus remain open. See :doc:`verification-log`.

Migrate through the existing IPL, syscall and scheduler entry points.
Keep the current public ABI usable during the internal ownership change.
For each stage, add focused checks for the ownership or failure behavior
it changes and rerun the corresponding baseline workloads. Keep the
standard and binding synchronized when a change becomes observable.

Kernel and userspace responsibilities
--------------------------------------

The nucleus enforces authority, isolation, lifetimes, CPU-time bounds and
hardware fencing. Userspace chooses the grouping and placement of services,
their memory and paging policy, naming, driver protocols, restart order
and retry policy. The kernel prepares and dispatches the first task from
the validated boot envelope (BOOT-6, BOOT-7). Loading and supervising later
services use the ordinary capability interfaces.

Borrow the distinction between an execution context and its resource
lifetime from Mach tasks and NT processes. Borrow workload accounting and
supervised recovery from z/OS and IBM i. Pools and Budgets already carry
resource limits. Compose them in userspace with Ports and Signals for
resource groups, supervision and waiting. Add kernel-visible grouping or
wait operations only where existing mechanisms cannot provide the
required atomicity or isolation.

Migration sequence for the kernel core
--------------------------------------

1. **Task lifetime.** First make Task an internal owner of one Space, one
   CSpace and a set of Threads. Threads retain their registers, waits,
   windows and Budget attachments. A Task holds references and retains
   charges through the existing Pool model. Start with the current
   one-Thread construction and use it for both root launch and normal
   Thread configuration. Preserve the authority and teardown behavior of
   existing handles. Then exercise multiple members and define the
   smallest public Task interface that can admit members and close the
   group atomically. Membership grants no Space, CSpace or Thread rights.

   A member exit retires that Thread. The shared CSpace stays live while
   other members run. Task close stops new admissions and starts.
   The owning schedulers retire all admitted members, including blocked
   Threads and remote starts that won the race, before releasing Task
   resources. Reuse Thread retirement and CSpace teardown. Space lifetime
   follows its references. If a device cannot be fenced, quarantine owns
   and accounts for its retained resources. Task exit can publish once
   retirement and that handoff are complete. Race a remote start with
   Task close while a peer owns a reply and a device transfer is
   outstanding. Check that other services run, stale member starts and
   replies fail, and the Pool returns precisely the releasable charge
   (OBJ-8, POOL-3, REV-10, XFR-3).

2. **Restartable operations and authority.** Use the existing typed
   cursors for revocation, mapping removal and retirement. For each
   operation, record the authority check, reservation, publication point,
   and who completes admitted work after caller death. Test failures
   before publication and cancellation or revocation after it. Check
   handle generations and attenuation across IPC, and exercise W^X across
   CPU aliases, ART windows and device-write pins. Keep hardware completion
   and quarantined resources under their existing owners. Introduce shared
   code where state and guarantees coincide. External effects can remain
   ambiguous, as represented by ``unknown_outcome``
   (OBJ-2, OBJ-7, MEM-7, REV-2 through REV-10, XFR-2).

3. **Faults and paging.** Extend the fault Port with a generation-checked
   reply that can install an authorized Region mapping and resume the
   stopped Thread. Define the commit point for the mapping and retry.
   A rejected or stale reply publishes no mapping. Exercise demand
   paging with a userspace pager, then two faults on one page, pager
   death, Task close racing a reply and denied write or execute access.
   Keep page selection, copy-on-write policy and eviction in the pager
   (FLT-1 through FLT-5, MEM-7, MEM-9).

4. **Scheduler, IPC and accounting.** Retain CPU-local scheduling and
   independently budgeted Port servers as the reference. Audit the
   maximum indivisible work, including remote controls, lock waits,
   synchronous invalidation and cleanup, before publishing a BUD-2 bound
   for an identified profile. Treat measured maxima as observations.
   Exercise exhaustion, debt repayment and concurrent teardown with
   higher-priority peers. Qualify donation against the reference scheduler
   with nested calls, timeouts and revocation before enabling it.
   Test CSpace growth and quota return under concurrent allocation
   (OBJ-5, POOL-5, POOL-6, BUD-2, BUD-6, IPC-14).

5. **Boot integrity and failure containment.** Complete loader
   authentication of the nucleus to join the existing root-image checks.
   Exercise a fully authenticated IPL and reject tampering at both
   stages. Verify that unsigned images require the explicit development
   profile. Qualify trusted entropy before admitting dependent consumers
   (BOOT-4, BOOT-8). Keep channel-report recovery within validated
   checkpoints. For another machine-check class, define the state that
   can safely resume and exercise the terminal path when that state is
   absent. A service supervisor owns replacement and replay policy.
   Demonstrate versioned state handoff and a defined name cutover in
   userspace. Retry after ambiguous completion requires idempotence or
   deduplication across the cutover (FLT-6, FLT-7).

Build the host model alongside this sequence, starting with Task admission
and close, capability publication and retirement. Feed the same operation
sequences to the model and the Hercules suites. Extend it to IPC,
scheduling and devices as the contracts are qualified (CON-1 through
CON-4). The first integration slice is the internal Task conversion and
its root and ordinary Thread creation regressions.

Device profiles and hardware acceleration
------------------------------------------

Keep Device authority, interrupt delivery, Region pinning and proven
fencing common. CSS command mode retains its existing ABI and tests as
the first backend. Move CSS descriptors and routing behind that backend
and add tests for admission, cancellation, revocation, driver death and
late completion at the common boundary. Use those tests with a model
backend before adding another hardware profile. Physical hot-plug still
needs discovery and grant reconciliation. Native queues must define how
queue storage and data buffers remain pinned and confined until fencing
is proven. Finalize any public Queue ABI when a concrete QDIO or zPCI
binding can demonstrate those semantics (DEV-1 through DEV-5, XFR-1
through XFR-6). Native profile work follows core migration.

Profile the existing storage and dispatch paths before adding new ones.
Measure MVCOS copies across Spaces and DAT invalidation on local and
cross-CPU mappings. Exercise invalidation before Region reuse and
compare interrupt-to-runnable latency under the same scheduler load.
Evaluate hardware acceleration against equivalent work. Record the
authority checks, bytes moved, scheduling and completion path, setup
cost, throughput and tail latency. Include revocation or fence cost where
the operation retains authority. Compare reusable DAT mappings, mapped
lends and ART using the same Region workload. For CPACF, query individual
functions and compare acceptance with the strict software verifier before
selecting KDSA in production. Keep CPU-MF counters optional for Budget
accounting. Hercules provides functional evidence and emulator timings.
Claims about IBM Z performance or hardware fault behavior require evidence
from the corresponding profile.

Program Call with space switching
---------------------------------

The scheduler can install one stacking entry on a kernel-created Thread.
The caller and callee use distinct Spaces with one shared CSpace and
Budget. The IPL suite exercises a syscall that copies from callee memory,
Signal wait and wake, PROGRAM RETURN, timer preemption, retirement,
and rejected linkage indices. The echo benchmark measures dispatch with
the same linkage code.

Compare scheduled PC-ss and Port RPC where they provide equivalent authority,
work and completion. Report any difference in scheduling or isolation
alongside the result. A raw instruction pair measures linkage cost.
User registration requires the authority checks and lifecycle in GATE-1
to GATE-4. Qualify bounded nesting, caller register and window exposure,
stale entry rejection, fault unwind and in-flight revocation before
advertising a gate convention. Port IPC provides independently scheduled
servers and capability transfer. Use mapped Regions and Signals for bulk
streaming (IPC-15).

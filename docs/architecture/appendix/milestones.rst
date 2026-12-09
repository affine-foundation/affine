Milestones
==========

Affine is the kernel for operating systems that implement its root entry and
syscall ABI. The normal release package has booted a separately built signed
s390x root ELF. System Hercules is the primary acceptance target. Current
IPL and userspace runs exercise objects, scheduling, IPC, fault delivery,
ART and mediated CSS on 4 and 256 CPUs. Each implemented contract needs
evidence through its production entry point. See :doc:`verification-log`.

Implementation order
--------------------

1. **Bound scheduler work and complete BUD-2.** Measure and bound the work
   performed between scheduling points. Pool retirement now batches the
   release of ancestry and detachment of closing Pool threshold sources.
   Scheduled CSpace creation and growth allocate in batches and publish
   once. Existing slots remain usable between growth batches, and caller
   death transfers rollback to Thread retirement. Include each batch's
   allocator locking and final publication in the bound
   (OBJ-5, POOL-3, POOL-5, POOL-6).

   Sweep every dispatch and its return to the scheduler for other work that
   can grow with input length or peer delay. Include Pool ancestor walks and
   threshold notifications, Port and Signal queues, futex wakeups, remote
   Thread control, locks, interrupts, and retirement. Record the maximum
   indivisible work and its owner at each site. Where work must wait for a
   peer, retain enough state to park the caller and resume it. Account for
   deferred work that can delay another Thread's dispatch. Use seL4 MCS's
   work-unit checks as a reference for placing preemption points. Affine
   uses fixed periodic Budgets and carries overshoot debt.

   Live shared DAT and writable direct-map aliases are the two architectural
   dependencies. Single-page mapping revocation now publishes a successor
   root with private tables for the changed path and preserves the live
   entries in the old root. New attachments use the successor while an
   existing attachment may finish on the old root. Once a CPU restores its
   supervisor translation state, it purges locally and acknowledges. Old
   tables and the revoked backing remain owned through the last
   acknowledgement. If a Space Pool cannot fund the copied path, revocation
   closes admission and completes the purge before editing the live root.
   PC-ss linkage pins force that same in-place path while literal ASCEs are
   saved in linkage storage. Continue the publication protocol through
   unmap, protect, replace and fault replies. Qualify CR1, CR7, kernel
   copies, ART and active program-call linkage, plus writable direct-map
   aliases. Preserve the table-origin rules for TLB reuse when extending
   subtree sharing. Order concurrent edits and revocation against
   publication (MEM-7, MEM-9, INV-1 through INV-7, REV-2).

   For address or permission changes that would expose incompatible aliases,
   first withdraw the old access and complete invalidation before exposing
   the new access. Separate the kernel's permanent writable mappings of
   metadata from writable access to user backing. Evaluate CPU-local
   temporary views for image loading and page initialization so a user
   execute grant need not change the shared home map on its dispatch path.
   Audit physical aliases and their lifetimes before enabling that path.

   Close this milestone when a delayed peer can hold back unmap or
   revocation completion while the issuing CPU runs an eligible unrelated
   Thread, and the last acknowledgement permits frame reuse. The test must
   also cover writable-to-executable and executable-to-writable transitions
   with active peers. Then derive a bound for the remaining indivisible
   operations, account for the profile's timer behavior, and report the
   supported bound through ``machine_info``. Hercules measurements validate
   the path and may falsify a proposed bound. The current synchronous
   Hyperion broadcast waits for host CPU threads without a time bound
   (BUD-2, BUD-3, :doc:`../binding/z-time-copy`).

   The live-edit poll limit in ``machine_info`` query 4 counts incomplete
   polls while the edit holds admission closed. The BUD-2 guarantee
   requires a separate execution-time bound. Committed mapping revocation
   and Space retirement retain their backing for the full acknowledgement
   interval.

2. **Close the object, memory, and Port lifetimes.** Keep Pool, Region, Space,
   CSpace, capability generations and rights as release requirements.
   Keep Task as the authority for member admission and group close.
   It gives the kernel a point to order new admission and publication of
   fault replies against teardown of the shared Space and CSpace. Ordinary
   Thread control and Data Access Translation still operate on their own
   objects. Test the boot Pool, object creation, rights attenuation, affected
   descendants, stale generations and exact reuse accounting in the model
   and on Hercules (``OBJ-*``, ``POOL-*``, ``REV-*``).

   For each operation, specify the reservation, authority recheck,
   publication point, and owner of cleanup. Reuse the existing cursors,
   retirement queues and revocation records where they already provide
   those guarantees. Check that a remote start racing group close has a
   single outcome, that abandoned replies and revoked transfers close
   exactly once, and that remaining users keep running while a closing
   task awaits DMA fencing. Cover faults on the same page, stale pager
   replies, denied permissions and pager death. The pager selects pages,
   copy-on-write and eviction policy (FLT-1 through FLT-5, FLT-8, ``IPC-*``,
   ``SIG-*``, ``FUT-*``, ``WIN-*``, XFR-3). Keep independently budgeted Port servers as
   the reference. Implement optional donation against the reply lifecycle
   after the core timing work, with a single return of the Budget and debt
   on reply, cancellation, timeout or death (BUD-6, IPC-12, IPC-14).

3. **Qualify device reassignment.** Root now receives DeviceInventory and
   chooses which endpoint capabilities to acquire. The 3270, console, CTC
   and DASD workloads use it. Test hot removal and replacement during
   discovery, acquisition, and quarantine. Verify fencing before reuse
   if a replacement arrives at an ID with a live claim (BOOT-3, DEV-2).

   Use the existing mediated CSS interface for the base release. Userspace
   chooses the request, device protocol and recovery policy. The kernel
   builds the executable channel program in private storage using addresses
   derived from authorized DMA bindings. It enforces device-specific
   restrictions when they are part of the capability, including delegated
   ECKD track ranges. Any future programmable submission interface needs a
   separate design and evidence that it confines every reachable command.
   Evaluate its trusted code and cost against the mediated path
   (DEV-3 through DEV-5, XFR-1 through XFR-6).

   Keep Device authority and transfer lifetime common across backends.
   Introduce zHPF, QDIO and zPCI with hardware-specific admission rules.
   A native queue interface belongs to the backend that can confine DMA and
   prove its own reset scope. Use the same lifetime checks for command or
   queue storage, timeout, late completion, driver death and quarantine.

4. **Finish the external root and recovery contracts.** The loader verifies
   the nucleus before transfer of control. The nucleus verifies the root
   image and enforces its load layout and mapping permissions. Verify
   rejection of tampering at both stages and boot an external root through
   the ordinary packaged build. Report execution-protection and verified
   boot evidence in the ABI (BOOT-4, BOOT-6 through BOOT-8, MEM-7).
   Specify where the trusted boot profile selects the root module and
   initial Budget. Keep the current priority and quota as documented boot
   defaults until the handoff carries validated settings. Userspace sets the
   subsequent CPU placement and Budget policy through the ordinary ABI.

   Keep the emergency console and crash record usable by a failed kernel.
   Normal diagnostic presentation belongs with userspace or host tooling.
   Retain machine-check recovery inside checkpoints whose continuation
   state can be validated. For each new recoverable class, identify what
   state can be trusted and how to fence the affected resources. Keep
   user-fault inspection tied to a generation and explicit authority.
   Tests exercise service death and recovery. Operating-system service
   policy belongs to the root that uses these mechanisms (FLT-1 through
   FLT-8, XFR-3).

5. **Qualify optional hardware paths against the base.** Use mapped Regions,
   independently budgeted Port IPC and Signals as the reference for data and
   control. Compare ART with DAT mappings using the same Region, bytes,
   authority checks, and revocation cost. PC-ss remains an optional
   synchronous call convention under GATE-1 through GATE-4. The kernel
   fixture exercises linkage and dispatch. A userspace ABI requires
   verified authority on reentry, explicit register and window exposure,
   bounded nesting, fault unwind and revocation of live calls. Compare the
   same request and completion work with Port RPC, including blocking
   behavior. Measure CPU-MF counters separately from scheduling and use
   CPACF functions only after querying individual availability and comparing
   their semantics with the reference. Qualify PER, MONITOR CALL and SIE
   independently of the base release.

Source comparisons
------------------

* **seL4 MCS, local revision c98d70a.** ``src/model/preemption.c`` uses
  bounded work counters, checks interrupts and the scheduling context, and
  allows long operations to restart. ``src/object/cnode.c`` invokes
  preemption during revocation. ``src/object/reply.c`` ties donation to reply
  state. ``src/kernel/boot.c`` publishes initial authority through BootInfo
  and untyped capabilities. Use those boundaries as comparisons with
  Affine's restartable syscalls, reply ownership and bootstrap, while
  evaluating each against the z/Architecture binding.
* **XNU, local revision ac9718f.** ``osfmk/kern/task.c`` and
  ``osfmk/kern/exception.c`` separate process resources, thread state and
  exception delivery through a retained Port reference. Affine uses an
  explicit Task close transition and a generation-checked fault reply.
  ``osfmk/x86_64/pmap.c`` batches TLB work, sends IPIs and waits for
  acknowledgements with timeout handling. Its failure policy and x86
  ordering rules do not supply a BUD-2 bound or a z/Architecture protocol.
  ``iokit/Kernel/IOUserServer.cpp`` gives userspace drivers a lifecycle
  tied to an owning task. Affine needs ownership and fencing without an
  in-kernel driver matching and service registry.
* **Linux s390, local revision d14d00a5fea1.**
  ``arch/s390/mm/pgtable.c`` defers invalidation under specific attachment
  conditions and falls back to global invalidation for active shared
  mappings. ``drivers/s390/cio/vfio_ccw_cp.c`` copies and translates
  channel programs before real execution. That is a reference for the CCW
  boundary. Affine's delegated Device rights supply the admission policy.
* **Managarm, local revision 29125be.**
  ``drivers/block/nvme/src/main.cpp`` discovers matching devices via a
  userspace bus service. Affine root can implement its own policy over
  hardware identity and endpoint capabilities.

ABI
===

The register-level ABI is defined by the binding (:doc:`binding/z-entry-boot`).
The Standard defines everything that does not depend on registers.

Conventions
-----------

**ABI-1.** Every syscall takes a selector, usually a handle, and a few scalar
arguments. It returns a status and up to three values.

**ABI-2.** Large arguments go through a record copied into the kernel with a
fault-safe copy. A fault in that copy returns ``fault``.

**ABI-3.** Every ABI structure has a compile-time asserted size and offsets in
the ``affine-uf`` crate. The kernel and SDK builds for a release select the
same tagged revision.

**ABI-4.** Handles are ``u64`` (OBJ-1). Time is ``u64`` nanoseconds (TIME-1).
Rights are ``u32`` (OBJ-6).

**ABI-5.** ``machine_info`` reports the interface version and negotiable
feature limits. Published selectors retain their meanings. A new
incompatible layout requires a new record version or selector.
Reserved input fields must be zero for their version.

Status codes
------------

Categories are ``success=0``, ``argument=1``, ``authority=2``, ``memory=3``,
``scheduling=4``, ``ipc=5``, ``fault=6``, ``device=7``, ``time=8``,
``cancellation=9``, ``hardware=10`` and ``kernel=11``. The code determines the
meaning. The category only groups codes.

Codes are carried over from the previous kernel where the meaning survives.
Renamed and added codes are marked.

.. list-table::
   :header-rows: 1
   :widths: 8 24 68

   * - Code
     - Name
     - Meaning
   * - 0
     - ``ok``
     - Requested operation completed.
   * - 1
     - ``invalid_argument``
     - Shape, flags, alignment or scalar invalid.
   * - 2
     - ``invalid_handle``
     - Invalid index or generation.
   * - 3
     - ``wrong_type``
     - Target type does not support the operation.
   * - 4
     - ``missing_right``
     - Required right absent.
   * - 5
     - ``out_of_pool``
     - Renamed from ``out_of_memory``. The charged Pool lacks quota.
   * - 6
     - ``out_of_frames``
     - Renamed from ``out_of_untyped``. The Region lacks a suitable free range.
   * - 7
     - ``address_conflict``
     - Target range occupied.
   * - 8
     - ``invalid_address``
     - Noncanonical address, range or overflow, including a window offset
       outside its view.
   * - 9
     - ``would_block``
     - Nonblocking operation cannot proceed.
   * - 10
     - ``timed_out``
     - Delivery or wait deadline expired.
   * - 11
     - ``cancelled``
     - Wait detached or work cancelled before execution.
   * - 12
     - ``peer_closed``
     - Communication object closed.
   * - 13
     - ``server_gone``
     - Reply holder terminated or abandoned the call.
   * - 14
     - ``queue_full``
     - Capacity unavailable before acceptance.
   * - 15
     - ``fault``
     - Ordinary syscall user-copy storage inaccessible.
   * - 16
     - ``device_error``
     - Retained terminal device error.
   * - 17
     - ``unknown_outcome``
     - External side effects need reconciliation.
   * - 18
     - ``not_quiescent``
     - Fencing retains resources.
   * - 19
     - ``unsupported``
     - Operation, facility or device form unsupported.
   * - 20
     - ``busy``
     - Object occupied, attached or armed.
   * - 21
     - ``reply_timeout``
     - Delivered call's reply deadline expired.
   * - 22
     - ``call_cancelled``
     - Call continuation detached.
   * - 23
     - ``reply_closed``
     - Call generation no longer has a continuation.
   * - 24
     - ``fault_closed``
     - Fault generation no longer resumable.
   * - 25
     - ``cap_revoked``
     - Required lineage being or already revoked.
   * - 26
     - ``rearmed``
     - Timer arm generation replaced.
   * - 27
     - ``value_changed``
     - Futex word differs from expected.
   * - 28
     - ``aborted``
     - Accepted work stopped with a proven memory-safe fence.
   * - 29
     - ``handler_unavailable``
     - Fault binding cannot deliver.
   * - 30
     - ``buffer_too_small``
     - Output or message capacity too small.
   * - 31
     - ``limit_exceeded``
     - Structural limit reached.
   * - 32
     - ``internal_failure``
     - Protected operation could not safely finish.
   * - 33
     - ``no_window_slot``
     - New. The slot is occupied, or the receiver has too few free lend slots
       (WIN-1, WIN-15).
   * - 34
     - ``out_of_pool_reserve``
     - New. A reserved terminal-path record could not be created at object
       creation (POOL-3).

``aborted`` never claims that earlier external effects were rolled back.

Selectors
---------

The selector numbering is by group. A group has 64 numbers. This table
lists the selectors exposed by the nucleus.

.. list-table::
   :header-rows: 1
   :widths: 14 20 66

   * - Range
     - Group
     - Selectors
   * - 0x00--0x3F
     - Generic
     - ``obj_create``, ``obj_info``, ``obj_close``, ``cap_dup``, ``cap_mint``,
       ``cap_move``, ``cap_drop``, ``cap_revoke``, ``cspace_grow``
   * - 0x40--0x7F
     - Pool, Region
     - ``pool_split``, ``pool_merge``, ``region_split``, ``region_zero``,
       ``pool_usage``, ``region_info``, ``region_load``, ``region_merge``
   * - 0x80--0xBF
     - Space, Window
     - ``space_map``, ``space_unmap``, ``space_protect``, ``space_query``, ``space_replace``,
       ``window_bind``, ``window_unbind``, ``window_info``
   * - 0xC0--0xFF
     - Thread, Budget
     - ``thread_config``, ``thread_start``, ``thread_stop``,
       ``thread_resume``, ``thread_kill``, ``thread_regs``,
       ``thread_set_fault``, ``thread_fault_status``,
       ``thread_set_priority``, ``thread_cancel_wait``, ``thread_yield``,
       ``thread_exit``, ``budget_config``, ``thread_wait_info``, ``thread_exit_info``
   * - 0x100--0x13F
     - Port
     - ``port_send``, ``port_recv``, ``port_call``, ``port_reply``,
       ``fault_info``, ``fault_reply``, ``fault_map_retry``, ``port_call_info``, ``reply_detach``,
       ``reply_send``, ``port_reply_recv``, ``port_call_record``, ``port_recv_record``
   * - 0x140--0x17F
     - Signal, Futex
     - ``signal_raise``, ``signal_wait``, ``signal_clear``, ``signal_bind``,
       ``signal_arm``, ``signal_source``, ``futex_wait``, ``futex_wake``
   * - 0x180--0x1BF
     - Device, DeviceInventory
     - ``device_query``, ``device_css_info``, ``device_bind``, ``device_map_dma``, ``device_submit``,
       ``transfer_query``, ``transfer_cancel``, ``device_fence``,
       ``device_unmap_dma``, ``device_reset``, ``device_derive_extent``,
       ``device_listen``, ``device_events``, ``device_submit_timed``,
       ``device_css_scan``, ``device_css_acquire``
   * - 0x1C0--0x1FF
     - Machine
     - ``machine_info``, ``time_now``, ``cpu_summary``, ``cpu_topology``

``machine_info`` uses selector ``0x1C0``. It takes no handle or arguments and
returns the interface version in R3, execution flags in R4 and the base
page size in bytes in R5. Execution flag bit 0 permits development
execution, bit 1 records validation of the staged root ELF layout, bit 2
records initialization of its backing, and bit 3 indicates availability of
instruction-execution protection for user mappings. Bit 4 records successful
Ed25519 verification of the staged root ELF by the nucleus.

With R3 equal to 1 and R2 and R4 through R6 zero, ``machine_info``
returns the batch limits for range unmap and capability revocation
in R3 and R4. R5 returns zero.

With R3 equal to 2 and R2 and R4 through R6 zero, ``machine_info``
returns the number of per-Thread ART window slots in R3. R4 and R5 return zero.

With R3 equal to 3 and R2 and R4 through R6 zero, ``machine_info``
returns the maximum steps per object retirement batch in R3, including
batches run for ``obj_close``, ``cap_drop`` and Thread or Task teardown.
R4 and R5 return zero.

With R3 equal to 4 and R2 and R4 through R6 zero, ``machine_info``
returns the limit on incomplete DAT purge polls in one uninterrupted
Space edit attempt in R3. R4 and R5 return zero. Reaching the limit returns
``unsupported`` before the pending edit publishes. Committed revocations
and closing Spaces retain their resources and resume on later scheduler
passes until the purge completes.

``time_now`` uses selector ``0x1C2``. It takes no handle or arguments and
returns monotonic nanoseconds in R3 on success.
If the platform cannot supply the monotonic clock, it returns ``unsupported``.
The SVC dispatcher sets R3 through R5 to zero on error.

Task membership
---------------

``task_create`` (0xD0) takes a funding Pool in R2, a Space in R3, a CSpace
in R4, a destination slot in R5, and Task rights in R6. The Pool, Space and
CSpace require ``MANAGE``. A successful call returns the Task handle in R3,
retains a reference to the Space and consumes the CSpace handle. On failure
both source handles and the destination slot are preserved. Task handles
have object type 10 and accept subsets of ``MANAGE`` and ``QUERY``.
The single administration handle can be moved with ``cap_move``.

``thread_config_task`` (0xD1) takes the Thread in R2, the Task in R3, the
Budget in R4, the initial register record pointer in R5, and zero in R6.
The same register format and address checks as ``thread_config`` apply.
All three handles require ``MANAGE`` and stay live on success. Success admits
the configured Thread to the Task, including before ``thread_start``. Each
member uses the Task's Space and CSpace and has its own saved registers,
stack, Budget and ART windows. A member can be killed or exit independently.
The Task holds its shared resources between member exits and new admissions.

``task_close`` (0xD2) takes the Task with ``MANAGE`` in R2 and zeros in R3
through R6. It returns when the Task enters closing and can be called again.
The closing transition excludes subsequent admissions and starts with
``peer_closed``. A remote start admitted before that transition belongs to
the scheduler and must be retired by it. Task close also retires configured
unstarted and blocked members. Dropping the administration handle initiates
the same close and advances the handle generation.

``task_info`` (0xD3) takes the Task with ``QUERY`` in R2 and zeros in R3
through R6. R3 reports open (0), closing (1) or closed (2), R4 counts
admitted members whose retirement is incomplete, and R5 is zero. Closed
means member retirement and CSpace teardown are complete and hardware
resources that still require fencing have been handed off. Space references
held elsewhere, live Thread capabilities and quarantined transfers retain
their own charges.

Thread configuration
--------------------

``thread_config`` uses selector ``0xC0``. R2 names the Thread, R3 the
Space, R4 the private CSpace to transfer, R5 the Budget and R6 a
pointer to the initial register record. Each handle requires ``MANAGE``.
The record is nine big-endian 64-bit words in this order: version,
entry, stack pointer, configuration, and initial values for R2 through R6.
Version 1 encodes priority in the configuration word and reserves the
remaining bits. Version 2 encodes priority in the low eight bits and the
lend-slot bitmap in bits 8 through 15, counted from the least significant
bit. Bits 16 through 63 are zero. Bitmap bit zero selects slot zero.
Version 1 requests no lend slots.
A nonzero stack pointer must be eight-byte aligned and leave the 160-byte
register save area in a writable, non-executable page. Zero selects
a stackless entry. The entry must be aligned to a halfword in executable
storage. A successful configuration consumes the CSpace handle, retains a
Space reference and attaches the Budget. Failed configuration preserves
the handles. The attached Budget determines the Thread's logical CPU.

``thread_start`` uses selector ``0xC1``. R2 names a configured Thread
with ``MANAGE``. All other arguments are zero. The nucleus queues the
Thread after unwinding the start syscall and can schedule it before the
caller resumes. A Thread can be started once. When the Budget names
another online CPU, start transfers the Thread to that CPU's scheduler
and requests an external call. A failed request leaves the Thread configured.

``thread_stop`` (0xC2), ``thread_resume`` (0xC3) and ``thread_kill``
(0xC4) take a Thread handle with ``MANAGE`` in R2 and zeros in R3
through R6. Stop suspends a ready or Budget-deferred Thread and is
idempotent for a stopped Thread. Resume admits a stopped Thread back to
the run queues with the same Budget debt. Kill retires an unstarted,
stopped, runnable or faulted Thread, keeping its identity until the last
capability is closed. ``thread_exit_info`` can query its terminal outcome.
The target's scheduler performs the operation. The calling Thread can
wait for the result while its scheduler dispatches other Threads.
Killing a Thread waits for its retirement before completing the syscall.
If the Thread has an outgoing lend, retirement waits for the receiver's CPU
to invalidate the lent windows before publishing exit.
A stop or resume of a caller waiting for control changes whether
it can run after the reply. Killing a caller retires its Thread and any
private execution domain. An already queued request can still complete, with its reserved control
storage reclaimed when the reply returns.

``thread_regs`` (0xC5) requires ``QUERY`` and zero arguments. It returns
the Thread state, saved PSW instruction address and saved R15. State
codes are 0 (unconfigured), 1 (configured), 2 (runnable), 3 (waiting for
Budget replenishment), 4 (stopped), 5 (faulted), 6 (waiting for Thread
control), 7 (waiting for a Port request or reply), 8 (waiting for a futex)
and 9 (closing). A Thread stays closing while the scheduler retires its
execution resources. After retirement the call returns ``peer_closed``. A remote query
returns the latest published state and saved registers from the target CPU.
A running Thread's snapshot describes its last saved continuation.

``thread_exit_info`` (0xCF) takes a Thread with ``QUERY`` in R2 and zero in
R3 through R6. It returns ``would_block`` until the Thread is retired. R3 then reports 0 for exit, 1 for kill or 2 for termination by a
fault reply. R4 contains the full exit value for exit and zero otherwise.
R5 returns zero. The outcome can be read repeatedly while the Thread
capability remains live. An outstanding remote request can retain its
reserved control page until its reply arrives.

``thread_set_priority`` (0xC8) requires ``MANAGE``. R3 is the new
priority, and R4 through R6 are zero. Raising priority above the attached
Budget ceiling returns ``missing_right``. A runnable target joins the
tail of its new priority FIFO. A waiting target retains its eligibility
deadline.


Port operations
---------------

``obj_create`` accepts object type 7 with capacity 0 through 64 in R6.
Capacity zero uses rendezvous for one-way sends. A positive capacity
allows that many one-way messages to be queued. The supported rights are
``READ``, ``WRITE``, ``QUERY``, ``DUP``, ``SET_BADGE`` and ``REVOKE``.
``cap_dup`` (0x03) takes the source Port in R2, the target
slot in R3 and the attenuated rights in R4. R5 and R6 are zero. The source
requires ``DUP`` and all requested rights. The installed handle returns
in R3 and can be moved into another CSpace. A Port issuer with
``DUP`` and ``SET_BADGE`` can use ``cap_mint`` (0x04) with the same
destination and rights fields, a badge in R5, and zero in R6.
``cap_dup`` and ``cap_move`` preserve the badge.

``port_call_info`` (0x106) takes a regular reply token in R2 and zeros in
R3 through R6. It returns the invoking capability's badge in R3 while the
call is live. It leaves the token available for the eventual reply.

``reply_detach`` (0x107) moves a live regular reply token from R2 into the
vacant CSpace slot in R3. R4 through R6 are zero. The returned Reply handle
can be moved with ``cap_move``. ``reply_send`` (0x108) takes that handle
in R2, three reply words and zero in R6. Success and ``call_cancelled``
consume the handle. Closing a Reply abandons its call.

``port_reply_recv`` (0x109) takes a regular reply token in R2, reply words
in R3 through R5, and a READ capability for the same Port in R6. It commits
the reply and selects or queues the next receive under the Port lock. The
receive has no deadline and returns the same register results as
``port_recv``. A bad receive capability leaves the reply available.

``port_send`` (0x100) takes a Port with ``WRITE`` in R2, two message words
in R3 and R4, zero in R5, and the rendezvous deadline in R6. A buffered
send returns when admitted and reports ``queue_full`` if the buffer is full.

``port_call`` (0x102) takes a Port with ``WRITE`` in R2, three request
words in R3 through R5 and the deadline in R6. It blocks until the reply
or failure and returns the three reply words in R3 through R5 on success.
``port_recv`` (0x101) takes a Port with ``READ`` in R2, zeros in R3 through
R5, and the deadline in R6. For a call, it returns the three request words
in R3 through R5 and the reply token in R6. For a one-way message, R3 and
R4 contain the message words, R5 contains the invoking badge, and R6 contains
the ``PORT_MESSAGE`` marker. The marker grants no reply authority.
A Signal returns ``SIGNAL_LABEL`` (``u64::MAX``) in R3, the binding badge
in R4, the delivered bits in R5, and zero in R6. The zero token distinguishes
a Signal from a call whose first payload word equals ``SIGNAL_LABEL``.
Fault delivery uses its own token and register layout in :doc:`faults-boot`.

``fault_map_retry`` (selector ``0x10c``) takes the current fault reply token
in R2, the faulting Space with ``MANAGE`` in R3, an initialized Region in R4,
the page-aligned byte offset within the Region in R5, and the requested
mapping rights in R6. The Region capability must have every requested right.
If the faulting Thread's shared Task has begun closing, the reply returns
``fault_closed``.
The mapping address comes from the fault record. Success returns zero in
R3–R6 and consumes the token. ``address_conflict`` means the address now has a
mapping. The handler may inspect that mapping and use ordinary
``fault_reply(retry)`` if it satisfies the fault.
A second receive with an outstanding reply token returns ``busy``.

``port_reply`` (0x103) takes the token in R2, three reply words in R3
through R5 and zero in R6. A successful reply consumes the token. An
unrecognized or consumed token returns ``reply_closed``. A token for a
caller that was killed returns ``call_cancelled``. A replier that exits
or is killed after delivery completes the caller with ``server_gone``.

A finite deadline is absolute monotonic nanoseconds, rounded up to a TOD
tick. Zero and ``u64::MAX`` mean infinite in the register ABI. The same
deadline covers delivery and reply. A delivery or receive that expires
returns ``timed_out``. A delivered call that expires returns
``reply_timeout``. A reply to an expired or cancelled call returns
``call_cancelled`` and consumes the reply token.

``thread_wait_info`` (0xCD) requires ``QUERY`` on the Thread and takes
zeros in R3 through R6. It returns the last published active Port wait
generation in R3, or zero when the Thread is live without a Port wait.
``thread_cancel_wait`` (0xC9) requires ``MANAGE`` on the Thread and the
nonzero generation in R3. R4 through R6 are zero. Cancellation that wins
the race returns ``cancelled`` to the waiter, including after delivery.
A stale or already completed generation returns ``not_quiescent`` to the
supervisor. A stopped waiter retains its stopped state after completion.

Register messages carry payload words without a label or capability transfers.
For labeled calls and capability transfers, ``port_call_record`` (0x10A) and
``port_recv_record`` (0x10B) use the layout and delivery rules in :doc:`ipc`.
Budget donation remains open.


Signals
-------

``obj_create`` accepts object type 8 with zero in R6. Supported rights
are ``READ``, ``MANAGE``, ``WRITE``, ``QUERY``, ``DUP`` and ``REVOKE``.
``cap_dup`` supports Signals under the same rights attenuation rules as Ports.

``signal_bind`` (0x143) takes a Signal with ``MANAGE`` in R2, a Port with
``READ`` in R3 and a badge in R4. R5 and R6 are zero. The binding
retains the Port and publishes any previously accumulated bits. A second
bind returns ``busy``. Closing the last Signal handle detaches a pending
entry and releases the retained Port.

``signal_raise`` (0x140) requires ``WRITE`` and ORs the word in R3 into
the pending word. A zero word has no effect. ``signal_clear`` (0x142)
also requires ``WRITE``. It clears the bits named by the mask in R3 and
returns the bits actually cleared in R3. Both selectors require zeros in
R4 through R6. An unbound Signal retains its pending word. Delivery consumes
the complete pending word. A raise to a bound Signal can complete a parked
``port_recv`` directly. When both a Signal and a call are queued, the Port
alternates between the two classes, with FIFO ordering within each class.


``signal_arm`` (0x144) requires ``MANAGE`` on a bound Signal in R2.
R3 contains an absolute monotonic deadline in nanoseconds and R4 through
R6 are zero. Zero or an elapsed deadline publishes immediately.
``u64::MAX`` disarms. A successful rearm replaces the previous deadline
while leaving any already published bits available for receive or clear.
Expiration ORs ``SIGNAL_TIMER_BIT`` (1) into the pending word. The binding
CPU owns the timer across calls from other CPUs. Final close disarms
the timer and detaches the pending word.

Budget configuration
--------------------

``budget_config`` uses selector ``0xCC``. R2 is the Budget handle with
``MANAGE``, R3 is the online logical CPU, R4 is the quota in
nanoseconds, R5 is the period in nanoseconds and R6 is the ceiling from
0 to 255. A valid configuration is installed once. A configured Budget
returns ``busy`` on a second configuration attempt. This preserves quota
debt when a Budget changes Threads.

Object and Pool calls
---------------------

R2 carries the handle in the calling domain's CSpace. Registers R3 through
R6 that are unused by a call in this table must be zero.

.. list-table::
   :header-rows: 1
   :widths: 10 20 42 28

   * - Selector
     - Call
     - Inputs
     - Success values
   * - 0x00
     - ``obj_create``
     - R2 funding Pool, R3 object type, R4 destination slot index,
       R5 rights, R6 type parameters
     - R3 object handle
   * - 0x01
     - ``obj_info``
     - R2 handle
     - R3 type, R4 rights, R5 incarnation
   * - 0x02
     - ``obj_close``
     - R2 handle
     - None
   * - 0x05
     - ``cap_move``
     - R2 source capability, R3 source CSpace, R4 destination CSpace,
       R5 destination slot index
     - R3 installed handle
   * - 0x06
     - ``cap_drop``
     - R2 handle
     - None
   * - 0x08
     - ``cspace_grow``
     - R2 CSpace, R3 new slot count
     - None
   * - 0x40
     - ``pool_split``
     - R2 parent Pool, R3 quota in bytes, R4 destination slot index,
       R5 child rights
     - R3 child handle
   * - 0x41
     - ``pool_merge``
     - R2 parent Pool, R3 child Pool
     - None
   * - 0x45
     - ``pool_usage``
     - R2 Pool
     - R3 total, R4 charged, R5 delegated bytes
   * - 0x46
     - ``region_info``
     - R2 Region with ``QUERY``
     - R3 byte length, R4 mapping granule in bytes, R5 zero
   * - 0x47
     - ``region_load``
     - R2 Region with ``WRITE``, R3 source virtual address, R4 byte length
     - None
   * - 0x48
     - ``region_merge``
     - R2 lower Region, R3 adjacent upper Region. Both with ``MANAGE``
       and identical rights.
     - None

``region_merge`` requires exclusive, unmapped Regions. Its success preserves
the lower handle, advances the generation of the upper slot, and returns
the upper descriptor charge. The result is initialized if both extents
were initialized. A failed merge preserves both handles and extents.

``region_load`` copies 1 through 4096 bytes from the calling Space into an
exclusive, unmapped base-page Region and zeroes the rest. It publishes
initialization after the entire source has been read. A fault leaves the
previous contents and initialization state intact. A mapped or shared
Region returns ``busy``.

``pool_split`` requires ``MANAGE``. The valid child rights are ``MANAGE``
and ``QUERY``, individually or together, and must be present on the parent
handle to be granted. An empty rights set is valid. The destination slot
is in the calling CSpace. An occupied slot returns ``busy`` and an invalid
or retired slot returns ``invalid_handle``. A failed split preserves the
destination generation and the parent's accounting.

``pool_usage`` requires ``QUERY`` and returns all three counters from one
accounting snapshot. A handle to a merged Pool returns ``peer_closed`` for
Pool operations and can be dropped. Closing or dropping consumes the
handle and advances its slot generation.

Object type values include Pool (1), Region (2), Space (3), CSpace (4),
Thread (5), and Budget (6).
``obj_create`` requires ``MANAGE`` on the funding Pool. The Space form
requires R6 to be zero and creates an empty address space. The CSpace
form takes the initial slot count in the low 32 bits of R6 and the
maximum in the high 32 bits. The Budget form takes zero in R6 and creates
an unconfigured Budget. The Thread form takes zero in R6 and reserves the
Thread's descriptor and scheduler storage. These forms accept subsets of ``MANAGE`` and
``QUERY``. Pool objects are created with ``pool_split``.
Instances allocated during the same boot have distinct incarnations.
Failed creation can leave gaps in the incarnation sequence.

``obj_info`` requires ``QUERY``. It returns the common metadata, while
``pool_usage`` returns the Pool-specific accounting. ``cspace_grow`` requires
``MANAGE`` on the target CSpace. It uses the Pool selected at creation
and follows OBJ-5.

Each nonzero CSpace operand to ``cap_move`` is a handle in the active
CSpace and requires ``MANAGE``. Zero selects the active CSpace. The source
capability's rights and object identity move with it. A rejected move
preserves both slot generations. Attempting to move the handle naming a
destination CSpace into that CSpace returns ``invalid_argument``.

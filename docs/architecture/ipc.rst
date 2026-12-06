IPC and events
==============

Port
----

One queue object. Capacity 0 is rendezvous. Capacity N buffers up to N
messages.

Selectors: ``port_send``, ``port_recv``, ``port_call``, ``port_reply``,
``port_call_info``, ``port_reply_recv``, ``reply_detach``, ``reply_send``,
``port_call_record``, ``port_recv_record``. Fault reply operations are
specified in :doc:`faults-boot`.

The register ``port_send`` form takes two message words in R3 and R4, zero
in R5, and a rendezvous deadline in R6. A sender with WRITE either
rendezvouses with a waiting receiver or queues at capacity zero. When
capacity is nonzero, the sender returns once the Port admits the message
and receives ``queue_full`` if the queue has reached capacity. The Port
orders calls and one-way messages by submission. A receive of a one-way
message returns its words in R3 and R4, the invoking capability's badge in
R5, and the ``PORT_MESSAGE`` marker in R6. The marker grants no reply
authority. Port creation accepts a capacity of 0 through 64 in R6.

Message block
-------------

**IPC-1.** A message header is 32 bytes: ``u64 label; u32 word_count;
u32 transfer_count; u64 badge; u64 reserved``. It is followed by
``u64 words[word_count]`` and 32-byte capability transfers. All integer
fields and words use big-endian byte order. The input badge and reserved
field are zero. The kernel replaces the badge on receive.

**IPC-2.** A message carries up to 64 words and four transfers. The binding
MAY use registers for up to three words in a message with zero transfers.
Both forms have the same delivery and authorization semantics.

**IPC-3.** A transfer occupies 32 bytes. It contains a ``u64 handle`` at
offset 0, ``u32 rights`` at 8, ``u32 mode`` at 12, ``u64 region_offset``
at 16, and ``u64 region_length`` at 24. Integer fields use big-endian order.
On send, the handle names the source. On receive, it holds either the new
COPY handle or the LEND descriptor. The LEND descriptor contains the lend
slot in the low 32 bits and the ALET in the high 32 bits.

``COPY = 0`` derives a capability into a CSpace slot and preserves the
source handle. It requires ``DUP`` and zero Region fields. The sending
CSpace funds the transfer's lineage record when the call is submitted.
The queued transfer retains the derived authority even if userspace closes
or reuses the source slot. Delivery assigns that record to the receiver's
slot. ``LEND = 1``
requires a call, a nonempty granule-aligned range within the source Region,
and ``READ | WINDOW`` with optional ``WRITE``. The source must hold all
requested rights. LEND derives its own lineage when submitted and gives the
receiver a window for the duration of the call. Both modes preserve or narrow
rights. Unknown modes and invalid mode-specific fields return
``invalid_argument``.

**IPC-4.** The input ``badge`` is zero. The kernel stamps the badge of the
invoked capability on delivery. IPC preserves transferred badges.
``cap_mint`` changes a Port badge only under OBJ-10.

**IPC-5.** The kernel snapshots the send record before validating it. It
reserves destination slots, checks receive capacity and orders publication
against revocation (REV-2). It commits the grants and reply continuation
only after successful output copies. With the destination CSpace and Port
held, it checks all transfer and receive lineages under the live-use index
lock, publishes the reply registration and installs the reserved COPY slots.
Failure rolls back the reservations. Output buffer contents are valid
only on success. If a provisional CSpace handle can have reached user
storage, its generation is consumed before the slot can be reused. Lend
slots remain inaccessible until commit. A short receive buffer returns
``buffer_too_small``, and a failed copy returns ``fault``. A sender still
waiting for delivery receives the same error. A buffered send may already
have returned success when its message was admitted to the queue.

The record selectors use the register syscall convention. ``port_call_record``
takes the Port in R2, the send-record address in R3, its exact length in R4,
the absolute monotonic reply deadline in R5, and zero in R6. The call returns
only after reply or failure. ``port_recv_record`` takes the Port in R2, the
output-record address and capacity in R3 and R4, an optional pointer to four
big-endian ``u32`` destination CSpace indices in R5, and the receive deadline
in R6. R5 can be zero for a receive which accepts only LEND. A successful receive
returns a nonzero reply token in R6 and stamps the invoked Port badge into the
record header. The indices correspond to transfer positions. LEND uses the
lowest available configured lend slots and ignores its CSpace indices.
The kernel ignores indices beyond ``transfer_count``.

**IPC-6.** A message containing a capability that has been revoked while queued
is rejected on receive with ``cap_revoked``. No partial delivery occurs.
Revoking a source capability also cancels a caller whose transfer remains
queued on a rendezvous Port. Revocation drains the pending transfer reference
without waiting for a future receiver.

Reply
-----

**IPC-7.** Each Thread has one embedded reply record. ``port_call`` places the
caller's continuation in the receiver's reply record, tagged with the call's
*generation*. ``port_reply`` consumes it.

**IPC-8.** ``reply_detach`` moves the reply record into a handle, so a worker
pool can reply later and from a different thread. A detached reply is
exclusive and single-use.

**IPC-9.** A reply whose generation does not match returns ``reply_closed``.
A call cancelled by the caller returns ``call_cancelled`` to the replier. A
call whose reply deadline expired returns ``reply_timeout`` to the caller.
If the replier dies, the caller gets ``server_gone``. When the last Port
capability with READ closes, undelivered calls complete with ``peer_closed``
and new calls fail with the same status. A delivered call retains its Reply.

**IPC-10.** A fault is a call. The faulting thread calls its fault Port. The
reply resumes it (see :doc:`faults-boot`).

Direct handoff
--------------

**IPC-11.** When a caller invokes a Port and a receiver is already waiting, the
kernel MAY switch directly to the receiver. The switch MUST match the
ordinary scheduler's decision for priority, CPU affinity and the
receiver's effective Budget at delivery.

Budget donation
---------------

**IPC-12.** A receiver with a bound Budget uses it. A passive receiver may
borrow the caller's Budget when both sides permit donation and the receiver
is eligible on the Budget's CPU. The kernel returns ``would_block`` before
delivery when a passive receiver cannot accept the Budget.
``machine_info`` reports the maximum active donation depth per Budget.
Zero disables donation. A call that would exceed the bound returns
``limit_exceeded`` before delivery.
Every donated hop belongs to a live reply continuation. Permission comes
from the call and the receiver's wait parameters. A Thread with an active
loan cannot change the Budget binding for that loan. A donation chain MUST
contain distinct Threads. A call that would repeat a Thread in the chain
returns ``would_block`` without changing the chain.

**IPC-14.** A successful reply returns the Budget to the waiting caller.
Cancellation, timeout or receiver death ends the affected loan and its
downstream loans. The kernel quiesces the current borrower before returning
the Budget, removes inherited priority and unwinds the affected
continuations from the innermost hop. It returns the Budget to the nearest
surviving borrower or its owner. The terminal reason applies to the
initiating hop. Downstream continuations cancelled by the unwind are
observably cancelled under IPC-9. Detaching a reply with a live loan
returns ``busy``.

Lend
----

**IPC-13.** A call may carry ``LEND`` capabilities. The semantics are WIN-13 to
WIN-16. The kernel binds the lent window before the receiver runs and unbinds
it when the call ends for any reason. A caller's reply, cancellation, timeout or
revocation result becomes runnable after the receiver's CPU has invalidated
the windows and acknowledged cleanup. Killing the caller waits for the same
acknowledgment before the caller's exit becomes visible. ``reply_detach`` returns ``busy``
while a reply owns a live lend.

Call gates
----------

**GATE-1.** ``machine_info`` reports the supported call gate conventions
and maximum nesting. A grant authorizes a specified caller Space and
CSpace to invoke one registered executable entry in a callee Space on the
caller's Thread and Budget. Registration requires ``MANAGE`` on the callee
Space and CSpace. Installing a grant requires ``MANAGE`` on the caller
Space and CSpace, plus the registrant's authorization. The grant binds
the entry and effective authority to a generation. Calls are synchronous
and use scalar arguments and explicitly granted Region views. Port IPC
provides queueing, capability transfer and independent server execution.

**GATE-2.** Entry, return and kernel reentry MUST preserve the grant's
authority boundary. The binding validates the active grant instance,
including its generation, before allowing any syscall or fault handling
under its callee authority. Grants into a common Space may carry different
authority. Any access to caller memory, saved registers or views is within
the exposure declared by the grant's calling convention. Gate creation
returns ``unsupported`` when the binding cannot distinguish the caller's
grant or enforce its calling convention.

**GATE-3.** Gate state is bounded and reserved before the caller runs.
On exhaustion, entry fails with ``limit_exceeded`` before the callee runs.
Preemption leaves the activation, Budget and register state intact.
Ordinary return restores the caller's authority and delivers the declared
result. On a callee fault the kernel unwinds to the caller with ``fault``.
Termination of the caller discards its gate activations and releases
their references before finalization.

**GATE-4.** Revoking a grant first prevents new entries. Successful
revocation requires every CPU that could accept the old grant to observe
that change and every active invocation to return or unwind. An invocation
aborted by revocation returns ``cap_revoked`` to its caller. The callee
may already have produced side effects. The binding retains gate state
until both conditions hold and accounts for gate revocation under the
cursor rules in REV-3 and REV-9.

Signal
------

A Signal is a 64-bit coalescing word. Sources are software raise, timer
deadline, hardware interrupt, device completion, thread-wait cancellation
and Pool thresholds.

**SIG-1.** ``signal_bind(port, badge)`` reserves one slot in the Port's queue.
Because the slot is reserved, a Signal never fails with ``queue_full``. Repeated
raises while the Signal is pending coalesce into the same word.

**SIG-2.** A service blocks in one place for IPC, timers, interrupts and
device completion: ``port_recv`` returns either a message or a Signal
delivery, distinguished by the label.

**SIG-3.** Delivery alternates fairly between pending Signals and queued
messages, so a high-rate interrupt cannot starve IPC and vice versa.

**SIG-4.** There is no Cancellation object. ``thread_cancel_wait(thread,
wait_generation)`` cancels a specific blocked wait. A holder that needs fan-out
loops over its own waiters.

**SIG-5.** A timer is a Signal with a deadline: ``signal_arm(deadline)``.
Deadlines are ``u64`` nanoseconds since the monotonic boot epoch and round
outward. Zero is already expired. ``u64::MAX`` is infinite. A re-arm
returns ``rearmed`` to a stale waiter.

**SIG-6.** ``signal_source`` can attach a Pool threshold to a Signal with a
reserved binding. Attachment requires ``MANAGE`` on the Signal and
``QUERY`` on the Pool. It raises the Signal when the Pool's uncommitted
quota crosses from above the configured byte threshold to at or below it.
Attachment samples the current quota and raises the Signal if it is
already at or below the threshold. Further crossings coalesce under SIG-1.
Pool closure or revocation of the configuring authority detaches the
source before the accounting record is freed. The recipient reads the
current accounting snapshot with ``pool_usage``.

The current nucleus delivers software raises and timer expirations through
register ``port_recv``. Each Signal reserves one intrusive entry at creation.
Binding retains the Port. The creating CPU owns the timer. A single
Port lock orders raise, clear, delivery and detach. The CPU scheduler uses
the earliest Signal timer alongside Budget and Port wait deadlines.
``signal_wait`` (0x141) takes an unbound Signal with READ in R2 and a
monotonic receive deadline in R3. R4 through R6 are zero. It consumes the
pending word or waits until the next raise. Rearming wakes direct waiters
from the preceding arm with ``rearmed``. Binding rejects active direct
waiters and timers with ``busy`` and transfers any pending bits to the Port.
``signal_source`` (0x145) installs one Pool source on a bound Signal. R2
names the Signal, R3 names the Pool, and R4 sets the threshold in bytes.
R5 and R6 are zero. Zero in R3 and R4 detaches the source. A second
attachment returns ``busy`` until the existing source is detached. Detach
preserves bits already pending on the Port. Pool merge, Pool closure and
revocation of the configuring capability detach Pool sources.

Shared queues
-------------

**IPC-15.** A shared queue uses a mapped Region and may use a Signal as a
doorbell. The producer publishes an entry with release ordering before
raising the doorbell. The consumer acquires publication before reading
the entry and releases it before the producer reuses the storage. A full
queue applies backpressure. The consumer drains the queue and rechecks it
when arming a wait because doorbells may coalesce. Device submission
validates each accepted descriptor on a kernel snapshot (XFR-5).

Futex
-----

**FUT-1.** ``futex_wait(region, off, expected)`` returns ``value_changed`` if
the word differs from ``expected``. ``futex_wake(region, off, n)`` wakes up to
``n`` waiters. The key is the Region page incarnation plus the offset, so a
recycled page never wakes an old waiter.


The ABI uses naturally aligned big-endian 64-bit words. Waiting requires a
Region grant with READ and waking requires WRITE. A producer publishes the new
word with release ordering before waking. A returning waiter checks the word
with acquire ordering and repeats the wait if needed. The kernel retains the
Region while the Thread is parked. Each wake removes at most 64 waiters for
that word in enqueue order and returns the number removed.

Register round-trip benchmark
-----------------------------

Run the Port and PC-ss workloads under Hercules.

.. code-block:: sh

   cargo xtask test --cpus 4 --ipc-benchmark

The Port and PC-ss echo paths validate a three-register reply, warm up with
32 round trips, and measure nine batches of 128 round trips with STCK. The
report gives the median and maximum batch mean in nanoseconds per round trip.

The Rust root ELF measures Port IPC through ordinary system calls, Thread
switches and Budget enforcement. It measures both separate reply and receive
and the fused reply-receive operation on the IPL CPU, then repeats the fused
test with the server scheduled on a different CPU. It also samples
``machine_info``, which returns directly from SVC, and ``thread_yield``,
which redispatches the caller through the scheduler.

The PC-ss fixture measures stacking PC with PR and basic PC with PTI
between two problem-state address spaces with external and I/O interrupts
masked. It repeats the stacking test on a Thread dispatched by the
ordinary scheduler with interrupts enabled and its Budget enforced. Each
callee returns immediately. Table setup is outside the timed interval in
all three runs. Gate grant and revocation costs require separate tests.
Use IBM Z timings for a hardware performance decision.

The same root ELF compares warm 1024-byte reads from an ART Window and
a primary mapping of the same Region. It reads the primary mapping with
Rust's slice copy and with MVCOS so the report includes MVCOS with both
addressing modes. All copies use the same destination and validate the
bytes. Mapping, bind, unbind and invalidation are outside the timed batches.
Those operations and cross-CPU revocation need their own measurements.

Scheduling and time
===================

Time
----

**TIME-1.** Time is ``u64`` nanoseconds since the monotonic boot epoch.
Deadlines round outward (a deadline is never earlier than requested).
``u64::MAX`` means infinite.

**TIME-2.** ``time_now`` returns the monotonic time. Resolution and any
uncertainty are reported by ``machine_info``.

Threads
-------

A Thread has registers, a fault record, one embedded reply record and a
window slot table, all charged to its Pool. Its Space contains its user stack.

**THR-1.** Priority is 0 to 255 on the Thread, bounded by its Budget's
ceiling. The kernel scheduling policy is strict priority with round-robin
inside a level. This is the only scheduling policy in the kernel.

**THR-2.** ``thread_stop`` and ``thread_resume`` are the only suspension
operations. There is no separate ``suspend``.

**THR-3.** ``thread_kill`` and ``thread_exit`` run a finalization path that
MUST NOT allocate. The teardown record is reserved at Thread creation
(POOL-3).

**THR-4.** Each Thread has a *history mask* of CPUs it has run on (INV-6).

CPUs
----

**SMP-1.** The kernel numbers the CPUs it admits with dense logical indices
``0..n``, assigned once at boot. CPU sets (Budget CPU sets, history masks) use
these indices. The boot CPU's index is found by matching its CPU address in the
loader's CPU map. It is not assumed to be index 0 or the first map entry.

**SMP-2.** A CPU is *stopped*, *starting* or *online*. Only an online CPU
appears in any CPU set, runs threads, or receives remote work. A CPU becomes
online only after its local initialization has completed. Placement policy
(which Budgets name which CPUs) belongs to the root task. The kernel does not
migrate threads between CPUs or balance load.

**SMP-3.** One CPU may cause activity on another for exactly these reasons:

* *Invalidation.* The protocol of INV-1 to INV-7 and window unbind (WIN-12).
* *Reschedule.* An operation changes eligibility or priority on another CPU
  and the scheduling decision must change there. This includes wakeup,
  withdrawal of a donated Budget and stopping a revoked gate activation.
* *Terminal failure.* The kernel-failure path (FLT-6) stops every other CPU,
  so no CPU continues on state the failure may have corrupted.
* *Start.* Bringing a stopped CPU online at boot.

**SMP-4.** Remote work is coalesced. Requests to the same CPU that arrive
before it handles the first one are delivered together, and the receiver
completes all pending kinds in one entry. A request is never lost because a
notification was already pending.

Budget
------

A Budget is ``(cpu, Q, P)`` with ``0 < Q <= P``: at most ``Q`` nanoseconds of
CPU time in each fixed periodic window of length ``P``. At most one thread
runs on a Budget at a time. A Budget caps execution. A minimum service
guarantee also requires admission analysis for that CPU and its
higher-priority work.

**BUD-1.** A Budget's mint ceilings narrow CPU set, maximum priority, maximum
budget and minimum period. A minted Budget cannot exceed its parent.

**BUD-2.** The kernel enforces ``Q`` with a bounded overshoot. The overshoot is
debited from the next window and from later windows if debt remains.
``machine_info`` reports the bound.

**BUD-3.** A thread with an exhausted Budget is deferred until a window
starts with quota available after subtracting the carried debt.

**BUD-4.** A thread with no Budget runs only in the kernel-defined idle
class. No thread can run unbudgeted at normal priority.

**BUD-5.** Optional accounting counters per Budget (for example instruction
or cycle counts) are enabled per Budget, because reading them at a switch has
a cost. Absence of the counters is valid and reported by ``machine_info``.

**BUD-6.** While a Thread runs on a donated Budget, its effective priority
is the greater of its configured priority and the caller's effective
priority, limited by the Budget ceiling and the receiver's configured
donation ceiling. Donation uses the Budget's CPU and preserves the
remaining time, replenishment boundary and overshoot debt.

Current implementation
----------------------

Each scheduler owns its CPU's runnable queues. An intrusive FIFO per priority
provides round-robin ordering and a four-word bitmap locates the highest
runnable priority. Pool-funded Thread records retain a Space reference and
own their CSpace, saved registers and fault record. Each running Thread
holds the sole attachment to a Pool-funded Budget and returns its accounting
state when it exits. The last Space
reference releases its tables after invalidation. SVC uses the CPU's IRQ
stack and returns to the dispatcher before a Thread switch. Program entry
uses the CPU's emergency stack unless already on a kernel entry stack.

Dispatch caps the CPU timer at the remaining quota, the remaining 2 ms
turn, the end of the current Budget window and the next scheduler
deadline. Idle waits and running slices use the same deadlines for Budget
replenishment, Port waits, Signal timers and device timeouts. The scheduler
charges the difference between the programmed timer and the timer observed
on return, including dispatch overhead and SVC work. A long SVC can defer
preemption until its return. Excess consumption reduces later windows. An
exhausted Thread is held in an intrusive red-black tree keyed by its next
eligible time.
Insertion and removal take logarithmic time and use a link embedded in the
Thread. An idle CPU waits on a relative timer and checks the monotonic clock
on delivery. After making due Threads runnable, the scheduler refreshes its
time sample before setting another slice. First attachment of a Space,
unmap, capability teardown, and admission of Port, futex, Thread control,
Device and object calls can defer when a required gate is held. Live Space
edits, nested CSpace access, and Port reply operations also defer at their
contended gates. A deferred reply retains its authority and rechecks it on
retry. The scheduler puts the attempt back in the deadline tree for the 1 ms
polling interval and charges the time already spent to the Budget. The
Thread becomes eligible when both its retry delay and its Budget allow it.
Register Port operations check the dispatch timer between removals of
expired waiters. If the slice ends first, the scheduler resumes the
operation under the next available slice. A deferred reply-and-receive
keeps the reply until it can commit both operations under the Port lock.
Cross-CPU DAT purges advance through scheduler continuations. One
uninterrupted Space edit attempt can poll until the limit reported by
``machine_info`` query 4. Committed revocation and Space retirement
retain their backing through any wait for acknowledgement.
Retirement of a closing CSpace stops
the current batch when it cannot acquire the descriptor gate and retains
ownership of the descriptor. A continuation whose slice has expired yields
before starting work.

Starting, resuming or reprioritizing another Thread leaves the caller's
remaining turn available. The highest
eligible priority still determines who runs next.

An unhandled program interruption stops only the owning Thread and
retains its interruption code and saved PSW address. User ``thread_yield``
and ``thread_exit`` are wired through SVC. Userspace can create and configure
Thread and Budget objects, then start, stop, resume, inspect, reprioritize,
and terminate Threads across CPUs. The configured Space is pinned against
mapping edits while a Thread retains a reference. Its private CSpace is
transferred at configuration. A remote start queues the Thread on the
Budget's CPU using a per-CPU inbox. The receiver processes each pending
inbox list in bounded batches and accepts starts before processing controls
from the same snapshot. A SIGP external call wakes an idle CPU
or returns execution to its scheduler from problem state. The inbox lock
serializes transfer and coalesces notifications while the inbox is nonempty.
The receiver checks for new work with external interrupts masked before
loading its wait PSW. For a remote control operation the target CPU edits
its own queues and sends the result to the caller's scheduler. The caller's
reserved control page supplies the request storage. Its scheduler retains
the suspended continuation and Budget debt. The idle timer also checks for
replies while a request is outstanding so failed SIGP delivery cannot lose
a published reply. The caller's Budget covers request submission. The
target CPU services the request as scheduler overhead. A Thread blocked
on a register Port retains its Budget and its wait record in the control
page. Port delivery queues a wake on the owning CPU. That scheduler
restores the syscall result and admits the Thread at its ordinary
priority and Budget eligibility. The CPU-local deadline tree bounds the
idle timer and user slices. Matching, reply and cancellation also check the
deadline with the Port locked. An expiration racing a completion consumes
the same wait record exactly once. A Thread with a bound fault Port parks
while its handler decides whether to resume it, leave it stopped, or
terminate it under :doc:`faults-boot`. Budget donation and a qualified
Budget overshoot bound remain open. Live configuration-wide invalidation
still synchronizes CPUs inside an instruction. Shared locks and synchronous
work within syscalls, including CSpace growth and direct-map changes,
still contribute to the maximum indivisible work. See
:doc:`appendix/verification-log` for Hercules measurements and contention cases.

Selectors
---------

``thread_config``, ``thread_start``, ``thread_stop``, ``thread_resume``,
``thread_kill``, ``thread_regs``, ``thread_set_fault``,
``thread_set_priority``, ``thread_cancel_wait``, ``thread_yield``,
``thread_exit``, ``budget_config``, ``thread_wait_info``,
``thread_fault_status``, ``thread_exit_info``.

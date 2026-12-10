Faults, machine checks and boot
===============================

Faults
------

**FLT-1.** A user fault freezes the thread in a preallocated fault record and
the kernel calls the thread's fault Port (IPC-10). The fault words contain the
class, access and address-validity flags, thread diagnostic incarnation,
fault generation, instruction address, fault address and a bounded
syndrome.

**FLT-2.** Fault classes: ``PAGE`` (translation or protection), ``WINDOW``
(WIN-8), ``ARITH``, ``INSTR`` and ``HARDWARE``.

**FLT-3.** The receiver's Reply is armed with the fault generation and the
fault binding's rights ceiling. Fault delivery does not manufacture a general
Thread or Space capability.

**FLT-4.** Reply actions: ``retry``, ``resume_with_edits``, ``leave_stopped``
and ``terminate``. Context edits use a versioned frame with a permitted edit
mask. Privileged fields are rejected. A stale generation returns
``fault_closed``. Publishing a shared Task's closing state closes its
members' pending fault replies. The kernel orders that transition against
reply acceptance and page publication. If close wins, a reply returns
``fault_closed`` even before the owning scheduler removes the parked wait.

**FLT-5.** If the handler is dead or none is bound, the thread stays stopped
with ``handler_unavailable``. No fault kills a Space implicitly.

**FLT-8.** A pager chooses which faults to service, which initialized Region
page backs each mapping, and the mapping permissions. With a live reply
authorized for ``retry``, ``fault_map_retry`` installs one missing page and
resumes the faulting instruction. The kernel checks the Space and Region
capabilities, the fault's address and translation context, and the usual
mapping restrictions. A reported store requires a writable mapping.

On z/Architecture this operation serves retryable primary and secondary
translation faults in a managed user Space, including ART operands using
the special ALETs zero and one. The program-interruption handler resolves
the fault's ASCE against the current dispatch binding and records the
Space incarnation. The reply binds to that incarnation through the
lifetime of the fault. Protection faults and faults in a Window's separate
translation context use the ordinary fault reply path. The kernel checks
the pending fault and all three authorities again
at publication, publishes the leaf before waking the Thread, and releases any reserved resources if it
rejects the request. A rejected request leaves mappings and Pool charges
unchanged. If another fault has already populated the page, the operation
returns ``address_conflict`` and preserves the pending reply. The pager can
inspect the resulting mapping and decide whether to retry. Replacement and
copy-on-write remain explicit pager operations.

Application recovery records
----------------------------

An application supervisor can assemble a diagnostic record from the fault
Port message and ``fault_info``. The message identifies the Thread and fault
generation. The detail call supplies the instruction, fault page and syndrome.
The supervisor must honor the validity flags before using those fields.
It can keep its own copy after the reply is consumed and add application
information such as the image version, current request and last committed
checkpoint. A supervisor with the Thread's ``QUERY`` authority can also read
the saved instruction address and stack pointer with ``thread_regs``.

A richer snapshot of user registers should be evaluated on the same fault
reply path. It needs an explicit inspection grant and a generation check at
capture, so the snapshot belongs to the interrupted Thread and the same
fault. The application runtime owns symbolization, any stack inspection
through authorized user memory, and decisions about resuming an operation
or restarting the service.

Kernel failure and machine checks
---------------------------------

**FLT-6.** Errors in a user request return a status. Corruption of a
protection invariant uses the terminal kernel-failure path. It never returns an
error and continues.

**FLT-7.** Machine-check handling uses private storage and an emergency stack,
resumes only states proven safe, and otherwise enters the terminal failure
path. Nothing in that path allocates or takes an ordinary lock (POOL-3).

Boot
----

**BOOT-1.** The loader loads the kernel and hands over a versioned boot
envelope in the format specified by the machine binding. The kernel validates
it before use.

**BOOT-2.** The envelope carries the memory map, the kernel image extent, the
initial root-task image, the boot Pool reserve size, and an optional signature
block.

**BOOT-3.** The kernel builds root Regions, the boot Pool, and the root CSpace,
and starts the root task with a bootstrap manifest of capabilities. It
includes one DeviceInventory capability. Root enumerates endpoints and
acquires individual Device capabilities using its own Pool and slots.
If the loader supplies a usable CSS IPL identity, the manifest records
the device used for IPL so the root task can acquire it explicitly.
A non-CSS loader supplies a zero IPL subchannel ID.

**BOOT-4.** Signature verification checks the kernel and the root-task image
against a trusted key. An unverified image runs only in an explicit
development mode, and the kernel reports which checks ran through
``machine_info``.

**BOOT-5.** Names, pager, allocator and filesystem are root-task conventions.
The kernel starts none of them.

**BOOT-6.** A root image description names the entry and each loadable
segment's virtual range, initialized bytes and permissions. The nucleus
checks that the staging storage is reserved, the entry lies within
initialized executable bytes, and the segment ranges are representable and
disjoint at page granularity. It zeroes any uninitialized segment bytes and
enforces MEM-7 and MEM-9 before publishing the first user context.

**BOOT-7.** The root task starts through the ordinary Thread dispatch path.
Boot constructs its initial Thread, Space, CSpace and Budget using the
same ownership and scheduling rules as runtime creation. An execution
test can construct fixtures through these internal operations before the
public object syscalls are wired. Passing that test does not complete the
Objects or root-task authority milestones.

**BOOT-8.** Initialize random-dependent protections and generate secret
keys only after obtaining entropy from a source trusted by the boot
profile. The clock and other public machine state supply no secret
entropy.

The IPL and discovery details of z/Architecture are in
:doc:`binding/z-entry-boot`.

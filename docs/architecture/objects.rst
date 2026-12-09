Object model
============

The kernel exposes eleven object and transfer types.

.. list-table::
   :header-rows: 1
   :widths: 14 22 64

   * - Type
     - Replaces
     - Purpose
   * - Pool
     - Untyped and layout machinery
     - A quota on kernel bookkeeping bytes. Pure accounting. It never makes a
       reclaim decision.
   * - Region
     - Frame, Memory view, DMA memory
     - A rights-carrying list of physical pages.
   * - Space
     - Address space, Translation table
     - A translation root plus its mapping tree. Tables are charged to the
       Space's Pool. Userspace never sees a table level.
   * - CSpace
     - CNode tree
     - A flat handle table.
   * - Task
     - Execution domain
     - Owns a CSpace and a Space reference for an admitted set of Threads.
       The administration handle controls admission and group close.
   * - Thread
     - Thread
     - Registers, fault record, one embedded reply record, a window slot table.
       All charged to a Pool. The user stack is mapped in the Thread’s Space.
   * - Budget
     - Scheduling context and control
     - CPU, budget, period, and ceilings on mint.
   * - Port
     - Endpoint, Channel, Completion port
     - One queue. Capacity 0 is rendezvous. Capacity N is buffered.
   * - Signal
     - Notification, Timer, Interrupt, Cancellation
     - A coalescing event word that binds to a Port.
   * - Device
     - Device, DMA grant
     - A discovered hardware resource with interrupt and DMA bindings.
   * - Transfer
     - Request
     - Device I/O only. Retains pins until the hardware is proven stopped.

``Guest`` is reserved as a Thread context kind and is not specified in
version 1.

Handles
-------

**OBJ-1.** A handle is a ``u64``: ``generation:32 | index:32``.

**OBJ-2.** A slot's generation increments on every delete and every move-out.
A handle whose generation does not equal its slot's generation fails with
``invalid_handle``.

**OBJ-3.** A slot whose generation would wrap is retired. It is never reused.
(A 32-bit generation makes this a rare event, and retirement makes ABA
impossible rather than unlikely.)

**OBJ-4.** A handle is a stable identity. Reading it, copying it as an integer
and comparing it never invalidates it. Only delete, move-out and revocation do.

**OBJ-5.** CSpace creation sets an initial slot count and a maximum slot
count. ``cspace_grow(cspace, new_slot_count)`` requires ``MANAGE`` on the
CSpace and charges its Pool. It appends empty slots. Existing indices,
generations and retired slots retain their state. A count below the current
count is ``invalid_argument``, the current count is an idempotent success,
and a count above the maximum is ``limit_exceeded``. If the Pool cannot fund
growth, the kernel returns ``out_of_pool`` and publishes no new slots.
Scheduled growth prepares the new subtrees in batches. The reservation
charges their final pages to the CSpace Pool. Publication checks the
authority and base slot count again, then installs the suffix and updates
the count under the CSpace gate. Scheduled creation fills a private
CSpace in batches and rechecks the funding handle and destination at
publication. Reservations in progress compete for available Pool capacity.
A failed or cancelled allocation releases its pages in batches.

Rights
------

**OBJ-6.** Rights are one ``u32`` bitset. Bits 0 to 6 have the same meaning on
every type:

.. list-table::
   :header-rows: 1
   :widths: 10 15 75

   * - Bit
     - Name
     - Meaning
   * - 0
     - ``READ``
     - Observe contents or state.
   * - 1
     - ``WRITE``
     - Modify contents.
   * - 2
     - ``EXEC``
     - Execute (Region and mapping only).
   * - 3
     - ``DUP``
     - May be duplicated or minted from.
   * - 4
     - ``REVOKE``
     - May revoke descendants.
   * - 5
     - ``MANAGE``
     - Type-specific lifecycle control. Never an implicit superset.
   * - 6
     - ``QUERY``
     - Read static metadata.

Bits 8 to 31 are defined per type in that type's chapter. There is no generic
``bind`` bit. Each binding operation names the rights it needs.

**OBJ-7.** Rights only narrow. ``cap_mint`` and ``cap_dup`` may remove rights
and never add them.

**OBJ-10.** On a Port capability, bit 8 is ``SET_BADGE``. Changing a badge
requires both ``DUP`` and ``SET_BADGE``. An issuer can mint a session
capability with its chosen badge and remove ``SET_BADGE`` from the result.
``cap_dup`` and IPC preserve the source badge. A badge identifies a grant
within the receiving service's trust in its issuer. It conveys no kernel
rights beyond those in the invoked capability.

Lifecycle
---------

**OBJ-8.** Objects pass through ``live``, ``closing``, ``dead``, ``freed``.
An object is freed only after every handle, operation reference, pin and
cross-CPU reference has drained.

**OBJ-9.** ``dead`` is observable. Operations on a dead object fail with
``peer_closed`` or ``invalid_handle``, as each operation specifies.

Task ownership
--------------

Members use the capabilities already in the Task's CSpace. The Task handle
and membership confer no authority to edit its Space or control another
Thread. A member exit retires that Thread and leaves the Task's resources
available. Closing a Task stops admissions and starts, then the
owning schedulers drain the admitted members and the kernel retires the
CSpace. The Space is reclaimed when its final reference releases. Device
quarantine retains any hardware-visible resources that still need fencing.

Pool
----

**POOL-1.** A Pool has a byte quota. ``obj_create`` charges the new object's
bookkeeping size to the Pool named by the caller. Failure is
``out_of_pool`` at syscall time.

**POOL-2.** The root Pool quota is bounded by the boot reserve. Each Pool's
committed charges plus quotas delegated to its direct children MUST fit
within its own quota. ``pool_split`` delegates from the parent's uncommitted
quota. The kernel enforces the limit when allocating or delegating quota,
including concurrent requests.

**POOL-3.** A Pool failure MUST NOT occur in interrupt or machine-check
context. Any storage those contexts need is reserved when the owning object is
created.

**POOL-4.** A Pool is accounting only. It MUST NOT trigger reclaim or
eviction. Policy about what to free belongs to the holder of the Pool.
``cap_dup`` retains the same accounting record and narrows the rights.
A holder can delegate ``QUERY`` to a monitor independently of ``MANAGE``.
All live Pool handles keep the account open, including query-only handles.

**POOL-5.** ``pool_merge(parent, child)`` requires ``MANAGE`` on both Pools
and a direct parent-child relationship. The kernel returns
``invalid_argument`` for any other relationship. The child must have zero
outstanding charges and no live or closing children. A child with live
charges, pending teardown or delegated quota returns ``busy``. Successful
merge closes the child, makes its handles unusable and returns its quota to
the parent in the same operation. A racing charge or child split either
commits before the merge check or fails on the closed Pool.

**POOL-6.** A child retains its parent accounting reference until its quota
has been returned. Last-handle teardown returns the same quota after all
charges and descendants drain. Merge and teardown share the single transfer
of quota, so a retry or racing close cannot return it twice. ``pool_usage`` on
a Pool with ``QUERY`` reports its total, charged and delegated bytes from a
consistent snapshot.

After the last handle closes, the nucleus detaches threshold sources and
returns unreachable Pool descriptors in batches of up to 16 steps. One
step detaches one source or returns one descriptor and its quota. The
scheduler continues a longer chain between dispatches. A pending
descriptor retains its charge and pins its parent until that step finishes.

Generic operations
------------------

.. list-table::
   :header-rows: 1
   :widths: 25 75

   * - Selector
     - Behavior
   * - ``obj_create(pool, type, params)``
     - Create an object and return a handle. Charges the Pool.
   * - ``obj_info``
     - Return type, rights, incarnation and type-specific info.
   * - ``obj_close``
     - Drop the handle and begin ``closing`` if it was the last.
   * - ``cap_dup``, ``cap_mint``
     - Derive a handle with equal or fewer rights. Port badge changes follow
       OBJ-10.
   * - ``cap_move``
     - Move a handle between CSpaces. The source generation advances in
       the same operation that installs the destination. If destination
       reservation fails, the source handle and its generation remain valid.
   * - ``cap_drop``
     - Delete a handle.
   * - ``cap_revoke``
     - Revoke all descendants (:doc:`revocation`).

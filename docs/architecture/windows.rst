Windows
=======

A **window** lets one thread read and write part of a Region in place. It
involves no mapping into the thread's address space and no copy of the data
through the kernel. Windows are the way a service reaches a client's buffer.

This chapter is the Standard. :doc:`binding/z-windows` is the z/Architecture
realization.

Definitions
-----------

*Slot*
   One of ``max_windows`` per-thread positions that can hold a window.
   ``max_windows`` is reported by ``machine_info``. A supported window
   binding provides at least 8 slots. Zero means window operations and
   ``LEND`` are unavailable and return ``unsupported``.

*View*
   The page-granular sub-range of a Region, with rights, that a slot exposes.

*Accessor*
   A routine in the user library (``affine-uf``) that performs one bounded access
   through a slot. Accessors are the only supported way to use a window.

Requirements
------------

**WIN-1. Binding.** ``window_bind(slot, region, off, len, rights)`` makes the
view ``[off, off+len)`` of ``region`` accessible to the calling thread through
``slot``. ``off`` and ``len`` MUST be multiples of the Region granule.
Otherwise the call fails with ``invalid_argument``.

**WIN-2. Rights.** The requested rights MUST be a subset of the Region
capability's rights and MUST include the Region ``WINDOW`` right (type bit 8).
``EXEC`` MUST NOT be requested. ``WRITE`` requires the Region ``WRITE`` right.

**WIN-3. Page granularity.** Windows expose whole granules. A holder can reach
every byte of every granule in its view. Therefore a client MUST NOT lend or
bind a granule that contains data it does not intend to expose. Sub-granule
sharing uses a copy.

**WIN-4. Accessors are bounded.** An accessor takes a byte offset and length
relative to the view and MUST fail with ``invalid_address`` if the range leaves
the view. Byte-exact bounds are enforced by ``affine-uf``, not by the kernel
(see WIN-3).

**WIN-5. No pointers.** The kernel and ``affine-uf`` MUST NOT hand out a pointer that
can be dereferenced with ordinary loads and stores to window contents.
Accessors are copy-shaped: ``read``, ``write``, ``compare``, ``zero`` and
``copy`` between two windows or between a window and ordinary memory.

**WIN-6. Unbind.** ``window_unbind(slot)`` removes the view. When the call
returns, no CPU can complete an access through that slot.

**WIN-7. Bind visibility.** After ``window_bind`` returns, accesses through the
slot see the view. A binding never needs to wait for other CPUs.

**WIN-8. Faulting access.** An access through an unbound slot, an unbound view
or a view without the needed right raises a ``window_fault`` (class
``WINDOW``) on the accessing thread. The fault is delivered as a call to the
thread's fault Port (:doc:`faults-boot`). The fault record carries the slot
number, the fault kind and the offset.

**WIN-9. Lifetime.** A window holds a reference on its Region. A Region
cannot be freed, split or have its pages reassigned while any window refers to
it. ``cap_revoke`` on a Region capability unbinds every window created from
that lineage as part of the revocation (:doc:`revocation`).

**WIN-10. Memory ordering.** Accessor stores to a window are observable by
other threads accessing the same pages (through mappings or windows) with the
same ordering as ordinary stores to those pages.

**WIN-11. Slots are per thread.** A slot belongs to one thread. A window MUST
NOT be usable by any other thread, including another thread of the same Space.

**WIN-12. Cost model.** ``window_bind`` SHOULD complete without cross-CPU
communication. ``window_unbind`` SHOULD cause cross-CPU communication only for
CPUs that currently run the thread. Other CPUs may be informed lazily provided
WIN-6 holds.

Operations
----------

.. list-table::
   :header-rows: 1
   :widths: 28 72

   * - Selector
     - Behavior
   * - ``window_bind``
     - As WIN-1 to WIN-3. Returns ``no_window_slot`` if the slot is occupied.
   * - ``window_unbind``
     - As WIN-6. Idempotent on an empty slot (returns ``ok``).
   * - ``window_info``
     - Return the Region incarnation, offset and length. On z/Architecture,
       setting R3 to 1 returns the ALET, length and access rights in R3
       through R5. The ``affine-uf`` lend accessor validates its descriptor against
       this query before issuing hardware window accesses.

Accessor library
----------------

``affine-uf`` exports, for each slot, a handle type that owns the slot and unbinds on
drop. The accessors are:

.. code-block:: rust

   impl Window {
       pub fn read(&self, off: u64, dst: &mut [u8]) -> Result<(), WindowError>;
       pub fn write(&self, off: u64, src: &[u8]) -> Result<(), WindowError>;
       pub fn compare(&self, off: u64, other: &[u8]) -> Result<Ordering, WindowError>;
       pub fn zero(&self, off: u64, len: u64) -> Result<(), WindowError>;
       pub fn copy_to(&self, off: u64, dst: &Window, dst_off: u64, len: u64)
           -> Result<(), WindowError>;
   }

``WindowError`` is ``OutOfRange`` (WIN-4), ``Fault(WindowFault)`` (WIN-8) or
``Unbound``.

Lend
----

A call can lend Regions to the receiver for the duration of that call
(:doc:`ipc`). Lend is built from windows:

**WIN-13.** A ``LEND`` capability delivered with a call is bound by the kernel
into a free *lend slot* of the receiving thread before the receiver runs. The
message tells the receiver the slot number and the length.

**WIN-14.** The kernel unbinds a lent window on reply, on call cancel, on
reply timeout, on receiver death, and on revocation of the lent capability.
When unbind completes, WIN-6 holds for that slot.

**WIN-15.** A thread declares its lend slots with ``thread_config``. A call
that would deliver more ``LEND`` capabilities than the receiver has free lend
slots fails to the *sender* with ``no_window_slot``, and nothing is delivered
(no partial delivery).
On z/Architecture the version 2 register record declares those slots by
bitmap. Reserved slots cannot be bound or unbound by ordinary window calls.
The ``machine_info`` query with R3 equal to 2 returns the number of slots
in R3, or zero when ART windows are unavailable.

**WIN-16.** A receiver that needs access after the reply asks the client for a
normal capability and uses ``window_bind`` or ``space_map``.

Conformance
-----------

A binding passes the Standard when all ``WIN-*`` and ``INV-*`` tests pass
against it. The software reference model (:doc:`construction`) implements the
Standard with a plain copy and passes the same tests; it defines what
"correct" means. Tests that need a real CPU pipeline (for example, an access
racing an unbind on another CPU) run on the binding only.

What the Standard allows
------------------------

The Standard does not say how a window is implemented. A binding MAY use any
mechanism that satisfies WIN-1 to WIN-16. The z/Architecture binding uses the
hardware's access-register translation. Its choices are in
:doc:`binding/z-windows`.

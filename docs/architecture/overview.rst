Overview
========

Identity
--------

Affine is a capability microkernel for z/Architecture. Its core
responsibilities are:

* protection and capability rights,
* object lifetime and revocation,
* threads and CPU budgets,
* memory translation and cross-domain memory access,
* IPC, interrupt delivery and timers,
* safe device operations.

The root task and its services implement naming, filesystem semantics,
paging decisions, and allocation policy for the Regions and Pools they
receive. The nucleus validates and maps the initial root ELF and publishes
its initial capabilities. It implements priority scheduling and Budget
enforcement. Userspace assigns priorities, Budgets, and CPU placement
within its capability limits.

The current mediated CSS binding builds channel programs in the nucleus.
Its trusted code includes class-specific command formats, operation
allowlists, and delegated ECKD extent checks. Userspace chooses drivers
and implements higher-level device protocols. This binding leaves
device-specific code in the nucleus alongside interrupt routing, DMA
confinement, and fencing. See :doc:`binding/z-io` and :doc:`devices`.

The central idea
----------------

A **Region** (a rights-carrying list of physical pages) is the only data
object. Everything else is a way of using it.

.. list-table::
   :header-rows: 1
   :widths: 30 70

   * - Use
     - Mechanism
   * - Mapped into an address space
     - ``space_map`` (:doc:`memory`)
   * - Viewed by one thread without mapping
     - ``window_bind`` (:doc:`windows`)
   * - Lent for the duration of one call
     - ``LEND`` capability in a message (:doc:`ipc`)
   * - Read or written by a device
     - ``device_map_dma`` (:doc:`devices`)

Shared memory, IPC bulk data and DMA grants therefore use one object and one
rights model.

How this documentation is organized
-----------------------------------

The **Standard** (parts 1 and 2) defines behavior that a test can observe.
The **Binding** (part 3) defines how z/Architecture provides that behavior.

Two rules keep the parts honest:

1. The Standard never names an instruction, control register, table format or
   facility bit.
2. A binding never adds observable behavior. It may only choose a mechanism
   and a cost.

This is a documentation discipline, not a portability layer. The kernel is
z/Architecture only. The split exists so that each guarantee can be tested
against a software model (:doc:`construction`) and so that a change of
mechanism never silently changes meaning.

Normative language
------------------

The words MUST, MUST NOT, SHOULD and MAY are used as in RFC 2119. Rules in the
Standard carry identifiers of the form ``AREA-n``. A rule that is not
identified is explanatory.

Source tags
-----------

Every claim in the binding carries one of these tags. A claim without a tag is
an error in the documentation.

.. list-table::
   :header-rows: 1
   :widths: 18 82

   * - Tag
     - Meaning
   * - ``[PoP]``
     - Stated in the IBM Principles of Operation. The PoP is the only source of
       truth for architecture.
   * - ``[Linux]``
     - Established by the Linux implementation. Used only where the PoP is
       silent (for example zPCI).
   * - ``[Hercules]``, ``[QEMU]``
     - Established by an emulator source tree. Never used as the authority for
       architecture.
   * - ``[Design]``
     - A design decision of this kernel, not a fact about hardware.
   * - ``[Unverified]``
     - Believed true, not yet checked against a source. Listed in
       :doc:`appendix/open-questions`.

:doc:`appendix/verification-log` records which claims have been checked and
against which PoP edition.

Principles
----------

1. **One mechanism per job.** Two objects that differ only in queue depth are
   one object.
2. **The kernel owns its own bookkeeping.** Pool-charged slabs hold it.
   The root task controls the distribution of its memory grants and
   defines the operating system built on top of the kernel.
3. **Long operations are restartable.** They use a cursor, not a companion
   object.
4. **A fast path changes cost, never meaning.** Every hardware fast path has a
   software reference model, and the test suite compares them.
5. **Assembly owns the hardware boundary.** Rust sits above narrow, typed
   hardware wrappers, one per instruction or small instruction group.
6. **Facilities are detected, never assumed.** Above the z14 floor, a missing
   facility selects a documented fallback, disables an optional feature, or
   refuses to boot the tier that needs it.
7. **Hard-IRQ and machine-check paths never allocate and never take ordinary
   locks.** Storage they need is reserved at object creation.

Scope and non-goals
-------------------

In scope for version 1: the ten object types of :doc:`objects`, windows, mapped
memory, IPC, signals, budgets, revocation, CSS I/O, and a documented zPCI
profile. Call gates are an optional IPC mechanism with their own contract
in :doc:`ipc`.

The version 1 hardware binding targets z/Architecture. Formal verification
is outside this version's scope. A ``Guest`` Thread context (SIE) is reserved
for a later profile with its own memory, CPU and device delegation rules.

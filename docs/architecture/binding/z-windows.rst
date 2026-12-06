Windows: access-register translation
====================================

Realizes ``WIN-1`` to ``WIN-16`` and the lend rules of :doc:`../ipc`.

The Standard (:doc:`../windows`) says what a window guarantees. This section
says how z/Architecture provides it. Nothing here adds behavior the Standard
does not require.

Mechanism in one paragraph
--------------------------

A thread in access-register mode names an address space through an *access
register* (AR) holding an *access-list-entry token* (ALET). Hardware translates
the ALET through an *access list* to an *address-space-second-table entry*
(ASTE), takes that ASTE's translation root, and translates the operand address
in that space. No mapping is created in the thread's own address space and no
data is copied. The kernel owns the access list. A window is one valid entry
in it.

What the PoP establishes
------------------------

.. list-table::
   :header-rows: 1
   :widths: 70 30

   * - Fact
     - Source
   * - Access-register mode is selected by the address-space control in the PSW.
       The semiprivileged SET ADDRESS SPACE CONTROL instruction changes it.
     - ``[PoP]``
   * - An ALET of 0 designates the primary space and 1 the secondary space.
       Other ALETs go through an access list. The ALET's primary-list bit
       selects the list: the dispatchable-unit access list (DU-AL, reached
       through the DUCT origin in CR2) or the primary-space list (through the
       primary ASTE, CR5).
     - ``[PoP]``
   * - An access-list entry (ALE) has a *fetch-only* bit. Stores through a
       fetch-only entry are rejected.
     - ``[PoP]``
   * - ALE-sequence and ASTE-sequence exceptions exist: an ALET whose sequence
       number does not match its ALE (or the ALE's does not match the ASTE) is
       rejected.
     - ``[PoP]``
   * - ALB entries are qualified by the DUCT origin. An entry formed under one
       DUCT is not usable under another.
     - ``[PoP]``
   * - An attached, invalid ALE that is made valid takes effect no later than
       the end of the current instruction. An attached, valid entry that is
       changed before the ALB is cleared gives unpredictable results.
     - ``[PoP]``
   * - ALB entries may be formed speculatively for attached, valid entries.
     - ``[PoP]``
   * - PALB purges only the executing CPU's ALB. Other ways to clear the ALB
       are CSP or CSPG with the ALB bit (all CPUs, whole ALB and TLB), SET
       PREFIX, and CPU reset. There is no selective ALB invalidate.
     - ``[PoP]``
   * - MVCOS lets each operand name its own address-space control and key. The
       address-space control uses the PSW's encoding, so an operand can be
       addressed in access-register mode.
     - ``[PoP]``

Objects
-------

**Z-WIN-1.** *DUCT and access list.* Each Thread has one DUCT and one
dispatchable-unit access list (DU-AL), allocated from the Thread's Pool at
creation. The DU-AL has 1,024 ALEs, the architectural maximum, because its
length is encoded in 128-byte units. ALEs 0–2 remain invalid and entries from
3 onward are assigned to at most ``max_windows`` simultaneously bound
windows. No DUCT is shared between threads. (This satisfies WIN-11: a window
is usable only by the thread whose list holds it.) ``[PoP]`` and ``[Design]``

An ALE index may be reused only with a new ALESN. Affine retains a generation
counter for each ALE, advances it after invalidation and ALB purge, and retires
the ALE after all 256 sequence values have been used. This prevents an old
ALET held by userspace from becoming valid again during the Thread's lifetime.
The finite sequence space bounds each Thread to 256 allocations per ALE.
``[Design]``

**Z-WIN-2.** *View space.* A view is exposed as an ASTE whose translation root
maps exactly the view's granules. The kernel builds view spaces from the
Space tables of the Pool and caches one per ``(region, off, len)``. Read-only
windows use the ALE fetch-only bit and share the same view space as
read-write windows. ``[Design]``

**Z-WIN-3.** A view space contains only the granules of its view, so an
accessor cannot reach beyond them (WIN-3). Byte-exact bounds remain an
accessor duty (WIN-4).

**Z-WIN-4.** An ALE points directly at the ASTE by real address. The kernel
does not enter view-space ASTEs into the system ASN second table.
``[Unverified]`` (OQ-5): confirm in the access-register-translation chapter
that an ALE's ASTE origin need not be reachable by an ASN, because that
decides whether a system-wide ASN limit applies.

Binding sequence (WIN-1, WIN-7)
-------------------------------

1. Validate arguments and rights (WIN-1, WIN-2).
2. Look up or build the view space (Z-WIN-2). Take a reference on it and on
   the Region (WIN-9).
3. Fill the ALE (ASTE origin, fetch-only per rights, sequence numbers) with the
   entry invalid, then store the valid bit last.

Making an invalid entry valid needs no purge on any CPU (``[PoP]``, table
above), so the bind never communicates with another CPU (WIN-12).

Unbind sequence (WIN-6, WIN-12)
-------------------------------

The sequence is ordered. Reordering it breaks WIN-6 because of speculative ALB
fills.

1. **Invalidate the entry.** Store the ALE with the valid bit clear.
   Serialize. From this point no CPU can form a new ALB entry for it
   (``[PoP]``: speculation applies to attached *valid* entries).
2. **Advance the thread epoch.** Increment ``thread.alb_epoch``.
3. **Purge.** For every CPU ``c`` in the thread's history mask (THR-4):

   * if ``c`` is the executing CPU: execute PALB;
   * if ``c`` is currently running the thread: send a purge order by IPI and
     wait for acknowledgement (the target executes PALB);
   * otherwise: set ``c.alb_dirty``. The CPU executes PALB before it next
     dispatches *any* thread that owns an access list. No stale entry can be
     used earlier, because entries are qualified by DUCT origin and the only
     DUCT that matches is this thread's, which is not running there.

4. **Complete.** When the running CPUs have acknowledged, ``window_unbind``
   returns. WIN-6 holds.
5. **Drop references.** Release the view-space and Region references. A view
   space with no references is freed only after an IDTE with clearing-by-ASCE
   covering the CPU set (:doc:`z-translation`) has returned.

**Z-WIN-5.** *DUCT reuse.* When a Thread is destroyed, the kernel marks
``alb_dirty`` on every CPU in its history mask before the DUCT or access-list
storage is reused. Otherwise a stale ALB entry could match the DUCT origin of
the next thread allocated at the same address. ``[Design]``, justified by the
DUCT-origin qualification in ``[PoP]``.

**Z-WIN-6.** The dirty-flag purge costs one PALB on a CPU that did not need
it, at worst. The cost is bounded by the number of CPUs in the mask.

Lend on z/Architecture
----------------------

Lend (WIN-13 to WIN-15) uses the ordinary bind and unbind sequences:

* The kernel binds the lent window into a free lend slot of the receiving
  thread before it resumes the receiver (bind needs no other CPU).
* On a normal reply, the kernel is running on the replier's CPU. The replier is
  not running anywhere else, so unbind step 3 reduces to a local PALB plus
  dirty flags for the other CPUs in its history mask.
* On caller timeout, cancel or revocation while the replier runs on another CPU,
  step 3 sends the IPI. This is the slow, rare path and is acceptable because
  it is bounded by the number of running CPUs.

Accessor routines
-----------------

The accessors (``read``, ``write``, ``compare``, ``zero``, ``copy_to``) are
assembly routines in ``affine-uf``. They run in problem state. Each one:

1. switches the PSW address-space control to access-register mode with
   SET ADDRESS SPACE CONTROL, or uses MVCOS operand controls that name
   access-register mode per operand (``[PoP]``);
2. loads the slot's ALET into its access register (the ALET value for a slot is
   a ``[Design]`` constant derived from the slot number and sequence number
   that the kernel publishes through ``window_info``);
3. performs the move, in chunks. MVCOS moves at most 4096 bytes per execution
   and sets condition code 3 when more remains (``[PoP]``);
4. restores the previous address-space control.

A window fault surfaces as an ALE-sequence, ASTE-sequence, ALEN or
translation exception, which the kernel maps to ``window_fault`` with the slot
number from the faulting access register (WIN-8).

Authorization and problem-state use
-----------------------------------

The following must be established from the PoP before this section is
normative. They are listed because they determine whether the design works
at all:

* which control-register bits must be set for problem-state code to execute
  SET ADDRESS SPACE CONTROL and load access registers (OQ-6);
* how ALE and ASTE authorization is configured so that every legitimate
  access is authorized and no extended-authority exception occurs (OQ-7);
* the maximum access-list length and how many access registers are usable as
  window slots, which fixes ``max_windows`` (OQ-8).

Costs
-----

* Bind: one ALE store sequence. No cross-CPU traffic.
* Access: one hardware ART lookup per access-register load, and per ALB miss a
  walk of the access list, ASTE and the view space's tables. The lookup happens
  once per instruction, not per byte of a long move.
* Unbind: one PALB locally, plus dirty flags. Remote IPIs only for CPUs that
  run the thread.
* Memory: per view space, one ASTE plus its translation tables, charged to a
  Pool. A view space is cached and reused.

All of these are expectations from the architecture description, not
measurements (``[Unverified]``). Milestone 5 includes a benchmark
(:doc:`../appendix/milestones`).

Test notes
----------

* Run the conformance suite for ``WIN-*`` against ``hw-model`` and this
  binding.
* Add binding-only tests: unbind racing an accessor on another CPU; DUCT reuse
  after thread destruction (Z-WIN-5); speculative ALB fill around step 1;
  lend revoked while the receiver is mid-copy.
* Confirm that the emulators used as test targets implement the ALB and ART
  checks the tests depend on. For ``[QEMU]`` and ``[Hercules]`` read their
  access-register translation code before trusting a pass (OQ-3).

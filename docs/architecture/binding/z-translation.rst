Translation and invalidation
============================

Realizes ``MEM-5`` to ``MEM-8`` and ``INV-1`` to ``INV-7``.

Instruments
-----------

.. list-table::
   :header-rows: 1
   :widths: 22 48 30

   * - Instruction
     - Effect
     - Source
   * - IPTE
     - Sets the page-invalid bit of a page-table entry and clears matching TLB
       entries. With facility 13 and a nonzero ``R3``, covers 1 to 256 entries.
       With facility 51 and the LC bit, clears only the executing CPU.
     - ``[PoP]``
   * - IDTE
     - Invalidates a region-table or segment-table entry (or a range), and
       clears TLB entries. With the clearing-by-ASCE option it invalidates
       nothing in storage and clears all TLB entries of that ASCE.
     - ``[PoP]``
   * - CSPG
     - Compare-and-swap with a configuration-wide purge of all entries in
       the selected buffers. The address operand selects ALB with bit 62
       and TLB with bit 63. Aborts transactions on other CPUs.
     - ``[PoP]``
   * - PTLB, PALB
     - Purge the executing CPU's TLB or ALB only. Not signalled to other CPUs.
     - ``[PoP]``

Completion (INV-2)
------------------

**Z-INV-1.** IPTE, IDTE and CSPG are not complete on the executing CPU until
every other CPU in the set has completed any storage access that used the
cleared TLB entries. ``[PoP]`` (IPTE and CSP). Therefore, when one of these
instructions returns, INV-2 holds for the CPUs it signalled. The kernel needs
no completion token.

**Z-INV-2.** ``IPTE`` with the LC bit set clears only the local CPU. The
kernel MUST use LC only if the Space's history mask is a subset of the local
CPU (INV-6). The PoP says the TLBs in other CPUs "may not be affected".

Scoping (INV-5, INV-6)
----------------------

.. list-table::
   :header-rows: 1
   :widths: 32 68

   * - History mask
     - Instruction
   * - Only the local CPU
     - IPTE or IDTE with LC set. No cross-CPU traffic.
   * - More than one CPU
     - IPTE or IDTE without LC (hardware broadcast). Still no kernel IPI.
   * - Whole Space torn down
     - IDTE with clearing-by-ASCE (LC if the mask allows).
   * - Live entry replacement
     - Use CSPG with the TLB bit for direct-map edits and as a fallback
       where selective invalidation is unavailable. Reserve these edits
       for operations that can afford a configuration-wide TLB purge.

The kernel's own IPIs are needed only for the window protocol
(:doc:`z-windows`), not for page-table invalidation.

For capability-managed Spaces, the first CPU attachment records its history
bit under the Space edit lock before installing the root. Subsequent
attachments on the same CPU already have a recorded history bit. Unmap
and mapping revocation choose their invalidation scope under that lock.
Holding an additional Space reference alone does not require a broadcast.

A kernel copy on a CPU with no recorded attachment marks that CPU before
loading CR1. With local clearing available, it restores CR1 and purges the
executing CPU's TLB with PTLB before removing the mark, including when the
copy faults. The mark remains if that CPU already had a recorded attachment.

The first dispatch CPU keeps cached translations for the Space across
dispatches. A dispatch on another CPU records its attachment before entering
userspace and purges that CPU's TLB after restoring the supervisor registers.
The purge covers both the primary and any PC-ss callee Space before either
temporary mark is removed. This limits broadcasts caused by idle peers and
preserves reuse of translations on the first CPU. A live edit still covers
CPUs with an active dispatch or copy. With facility 51 disabled, edits
use the configuration-wide path and dispatches keep their history.

Ranges
------

**Z-INV-3.** A range of pages is invalidated with IPTE-range. The range MUST
NOT cross a page table: the page index plus the additional-entry count must not
exceed 255, otherwise a specification exception is recognized (``[PoP]``).
The kernel splits ranges at 1 MiB boundaries. The instruction is
interruptible and updates ``R2`` and ``R3`` so that re-execution resumes
(``[PoP]``). The kernel simply re-executes it.

Range unmap groups up to four adjacent Region mappings in a single page
table when facilities 13 and 51 permit local range invalidation and the
dispatch slice has time left. A configuration-wide edit can detach a page
table in one instruction when every live entry belongs to the range and
there are at most eight non-executable Region mappings to release. Other
configuration-wide leaf edits use single-page IPTE. Each step completes
invalidation before releasing backing, then checks the dispatch timer.
Range unmap stops the batch after a configuration-wide edit. An unmap
continuation that finds the Space edit lock held yields before editing
the table or changing its cursor. Once it acquires the lock, hardware
invalidation still completes synchronously. If removing
leaves empties a page table, the single-mapping and range syscall paths
revisit its address on a later dispatch. They recheck the current table
under the Space edit lock before detaching it. A whole-branch removal
already covers its descendant translations in one instruction.

Empty-table reclamation detaches the highest parent entry whose subtree
can be discarded. IDTE invalidates that entry and drains all descendant
translations before any table is released. Facilities 4 and 5 affect
selectivity. Facility 3 supplies the instruction. Region-first detachment
uses CSPG because Hyperion 4.9 decodes a different region-first index mask
from the PoP. That fallback purges the configuration even for a Space used
on one CPU.

Invalid to valid (INV-3)
------------------------

**Z-INV-4.** Publish an invalid entry with one aligned store and the
required serialization once the old translations have been drained.
A valid entry that is attached to a CPU and may be used for translation
requires an architected invalidation or replacement instruction before
its address or protection fields change. See z17 PoP, pp. 3-68–3-70.

Granules (MEM-2)
----------------

* 4 KiB: page table entry.
* 1 MiB: segment-table entry with the format-control bit (enhanced-DAT 1,
  facility 8). ``[PoP]``
* 2 GiB: region-third-table entry with its format-control bit (enhanced-DAT 2,
  facility 78). ``[PoP]``

Base-page leaves produce real addresses and apply prefixing. The 1 MiB and
2 GiB formats produce absolute addresses. The loader uses base-page leaves for
the segment containing the real address zero so a lowcore reference reaches
the executing CPU's prefix.

Reuse (INV-4)
-------------

**Z-INV-5.** A frame is returned to its owner only after the IPTE, IDTE or
CSPG that covered it has returned (Z-INV-1) and, if windows reference it,
after the window protocol for the thread set has completed (:doc:`z-windows`).

Execute protection (MEM-7)
--------------------------

**Z-INV-6.** The instruction-execution-protection facility (130) is enabled in
CR0 bit 43 (``[PoP]``). With it, W^X is enforced by never creating a
mapping that is writable and executable and by never adding ``EXEC`` to a
physical page that has a writable mapping, window or device binding.

Hazards the kernel must respect
-------------------------------

* ``[PoP]`` IPTE and CSP abort transactional execution on other CPUs (abort
  code 255). Kernel code using TBEGIN must expect aborts caused by remote
  invalidation.
* ``[PoP]`` The CPU may use a TLB entry in ways the programmer cannot predict
  between invalidation instructions on models that clear more or fewer entries
  than the minimum. The kernel MUST NOT depend on any property obtained by
  less-selective clearing on a particular model.
* ``[PoP]`` If a page-table entry once held a different page-frame real
  address, copies of entries with the previous value may remain in a TLB
  unless the entry was invalidated while the page table was attached. The
  kernel MUST invalidate before changing the frame address.

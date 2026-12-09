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
     - Scheduler retirement uses acknowledged local PTLB on each CPU in
       the mask once the last Space reference is gone. Synchronous destruction
       uses IDTE with clearing-by-ASCE (LC if the mask allows).
   * - Scheduled unmap, protection, replacement, and in-place revocation
     - Close dispatch admission and wait for acknowledged local PTLB before
       editing user tables. Direct-map permission changes still use CSPG
       with the TLB bit.
   * - Mapping revocation with a successor root
     - Publish a private root and copied path for the changed leaf. Existing
       attachments finish on the old root. Reclaim the old path after the
       old root's recorded CPUs complete their local purges.

Scheduler retirement can run other Threads while a CPU has yet to acknowledge
PTLB. The retired Space retains its tables and mapping pins through the last
acknowledgement. This uses the same external-call interrupt as the separate
window purge protocol (:doc:`z-windows`).

For capability-managed Spaces, the first CPU attachment records its history
bit under the Space edit lock before installing the root. Subsequent
attachments to that root on the same CPU already have a recorded history bit.
Successor publication under the same lock admits new attachments to the new
root. The old path keeps distinct table origins at each changed level. A TLB
entry for the changed leaf matches the old page-table origin, while entries
for unchanged subtrees remain valid for either root (PoP, pp. 3-66–3-68).
Mapping edits wait until the old root is retired so shared subtrees and their
backing stay live. Holding an additional Space reference alone does not
require a broadcast.

Dispatch snapshots the attached user ASCEs before installing CR1.
SVC resolves the effective Space using CR1 and that dispatch snapshot.
The program-interruption handler associates a page translation fault with
the attached Space using CR1 or CR7, as indicated by the translation
exception and access registers. It records the Space incarnation before
the dispatch restores the control registers. CR13 designates the home
Space and its tables have their own invalidation path.

A kernel copy on a CPU with no recorded attachment marks that CPU before
loading CR1. The copy reuses the attachment's ASCE for every chunk. With
local clearing available, it restores CR1 and purges the
executing CPU's TLB with PTLB before removing the mark, including when the
copy faults. The mark remains if that CPU already had a recorded attachment.

The first dispatch CPU keeps cached translations for the Space across
dispatches. A dispatch on another CPU records its attachment before entering
userspace and purges that CPU's TLB after restoring the supervisor registers.
The purge covers both the primary and any PC-ss callee Space before either
temporary mark is removed. This limits broadcasts caused by idle peers and
preserves reuse of translations on the first CPU. A live edit still covers
CPUs with an active dispatch or copy. With facility 51 disabled,
dispatches keep their history and synchronous edits use configuration-wide
invalidation.

Ranges
------

**Z-INV-3.** A range of pages is invalidated with IPTE-range. The range MUST
NOT cross a page table: the page index plus the additional-entry count must not
exceed 255, otherwise a specification exception is recognized (``[PoP]``).
The kernel splits ranges at 1 MiB boundaries. The instruction is
interruptible and updates ``R2`` and ``R3`` so that re-execution resumes
(``[PoP]``). The kernel simply re-executes it.

Scheduled range unmap groups up to four adjacent Region mappings once
the recorded CPUs have purged. Each group releases its backing and
checks the dispatch timer. A contended continuation yields before
changing the table or cursor. If a batch empties a page table, a later
dispatch rechecks the table under the edit lock before detaching it.

Empty-table reclamation detaches the highest parent entry whose subtree
can be discarded. Synchronous reclamation uses IDTE to invalidate that
entry and drain its descendant translations. Facilities 4 and 5 affect
selectivity. Facility 3 supplies the instruction. Synchronous region-first
detachment uses CSPG because Hyperion 4.9 decodes a different region-first
index mask from the PoP.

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

**Z-INV-5.** A frame is returned to its owner after the invalidation covering
it completes. Synchronous edits wait for IPTE, IDTE or CSPG (Z-INV-1).
Scheduled edits and retirement wait for acknowledgement from every
CPU that might cache the Space. When windows reference the frame,
the window protocol for the thread set must also complete (:doc:`z-windows`).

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

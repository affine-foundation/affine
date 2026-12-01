Open questions
==============

Each question names what decides it and which text depends on it.

.. list-table::
   :header-rows: 1
   :widths: 8 50 42

   * - ID
     - Question
     - Decided by
   * - OQ-1
     - Does z14 provide every required facility of Z-PROF-1?
     - Diff the facility tables of the z13 and z15 PoP editions.
   * - OQ-2
     - Is there an ART facility bit? (None was found by keyword search.)
     - Read the whole assigned-facility table.
   * - OQ-3
     - Do the Hercules and QEMU trees implement the ALB, ALE and ASTE checks that
       the window tests depend on?
     - Read ``~/workspace/hyperion`` (``dat.c``) and
       ``~/workspace/qemu/target/s390x`` access-register translation code.
   * - OQ-4
     - Resolved. Only attached, valid entries populate the TLB. Copies
       already present can survive invalidation in storage until cleared.
     - z17 PoP, pp. 3-68–3-70 (Z-INV-4).
   * - OQ-5
     - Must a view-space ASTE be reachable through the ASN second table?
       (Z-WIN-4.)
     - PoP access-register-translation chapter.
   * - OQ-6
     - Which controls let problem-state code use SET ADDRESS SPACE CONTROL
       and load access registers?
     - PoP, SAC and control register 0.
   * - OQ-7
     - How to configure ALE and ASTE authorization so every legitimate window
       access is authorized?
     - PoP, ART authorization rules.
   * - OQ-8
     - Maximum access-list length, and how many access registers can serve as
       window slots (``max_windows``).
     - PoP, access lists and ART.
   * - OQ-9
     - What cross-CPU resolution and uncertainty can the IPL-epoch PTFF QPT
       clock report on each supported IBM Z profile?
     - PoP, PTFF and TOD clock chapters. Measure on the target.
   * - OQ-10
     - Bit number of the vector-enablement control in CR0.
     - PoP, vector chapter.
   * - OQ-11
     - Facility bit and semantics for memory-mapped PCI access.
     - Linux ``arch/s390/pci`` and QEMU.
   * - OQ-12
     - SCLP and STSI details for the boot envelope.
     - PoP, SCLP, STSI. Linux ``arch/s390/boot``.
   * - OQ-13
     - Re-check every facility bit and control-register bit number against the
       PDF, because the supplied text is OCR output.
     - Manual comparison with the PDF.
   * - OQ-14
     - Does mapped lend perform well enough that ART windows are unnecessary?
     - Milestone 5 benchmark.
   * - OQ-15
     - Console binding: which environment must the emergency console work in
       first? LPAR (SCLP), z/VM guest (DIAG 8), or both. Decides the first
       console implementation.
     - Decided by the project owner.

Hardware profile
================

Floor
-----

**Z-PROF-1.** The floor is z14. The kernel reads the facility list with STORE
FACILITY LIST EXTENDED at boot (``[PoP]``: STFLE stores up to 16,384 facility
indications at a program-specified location). If a required facility is
absent, the kernel prints a console message naming it and halts. It does not
run in a reduced mode.

Which facilities a given machine generation provides is not defined by the
z17 PoP. The table below states which facilities the kernel *requires*. Whether
z14 provides all of them is ``[Unverified]`` and is to be checked by comparing
the facility tables of the z13 and z15 PoP editions (OQ-1).

Required facilities
-------------------

.. list-table::
   :header-rows: 1
   :widths: 8 40 20 32

   * - Bit
     - Facility
     - Source
     - Used for
   * - 3
     - DAT-enhancement 1 (includes IDTE and CSPG)
     - ``[PoP]``
     - Table-entry and whole-space invalidation (:doc:`z-translation`).
   * - 8
     - Enhanced-DAT 1
     - ``[PoP]``
     - 1 MiB granules.
   * - 13
     - IPTE-range
     - ``[PoP]``
     - Up to 256 pages per IPTE.
   * - 27
     - Move-with-optional-specifications (MVCOS)
     - ``[PoP]``
     - Kernel user-memory copy (:doc:`z-time-copy`).
   * - 51
     - Local-TLB-clearing
     - ``[PoP]``
     - Local-only invalidation of single-CPU spaces.
   * - 78
     - Enhanced-DAT 2
     - ``[PoP]``
     - 2 GiB granules.
   * - 129
     - Vector facility for z/Architecture
     - ``[PoP]``
     - User vector state.
   * - 130
     - Instruction-execution-protection
     - ``[PoP]``
     - Enforces W^X. Enabled by CR0 bit 43.

Optional facilities
-------------------

.. list-table::
   :header-rows: 1
   :widths: 8 40 20 32

   * - Bit
     - Facility
     - Source
     - Effect when present
   * - 57
     - Message-security-assist extension 5 (PRNO)
     - ``[PoP]``
     - PRNO instruction availability. Query the extension 7 TRNG function
       before using it as an entropy source (:doc:`z-crypto`).
   * - 73
     - Transactional execution
     - ``[PoP]``
     - May be used for lock-free structures. MUST have a non-transactional
       fallback (see below).
   * - 155
     - Message-security-assist extension 9 (KDSA)
     - ``[PoP]``
     - Ed25519 verification when the KDSA function query confirms support
       and the verifier meets :doc:`z-crypto`.
   * - 196, 197
     - Processor-activity-instrumentation (and extension 1)
     - ``[PoP]``
     - Optional per-Budget counters (BUD-5).

Transactional execution is optional for a second reason. ``[PoP]`` facility
170 (*ineffective-nonconstrained-transaction*) states that on machines that
have it, nonconstrained transactions are made ineffective. A kernel that
relied on TBEGIN could silently lose its fast path. Code using it MUST test
the result and take the fallback.

Facilities that are not detected
--------------------------------

**Access-register translation has no facility bit.** The assigned-facility
table in the z17 PoP was searched and no ART bit was found. (The search was by
keyword over the table text, so this is stated as "not found", not as
proven absent; OQ-2.) ART is described in the base architecture
(``[PoP]``: sixteen access registers and the access-register mode are part of
the base storage and control chapters).

The kernel qualifies the window binding with a **functional self-test**
before advertising it. The release nucleus runs this test during IPL and
publishes ``ART_VERIFIED`` only after problem-state access, write protection,
stale-token rejection and teardown have completed successfully.

**Z-PROF-2.** Before publishing ART window support, the kernel binds a scratch
Region into a test thread through the window mechanism of :doc:`z-windows`,
writes a pattern through an access-register instruction, reads it back through
a primary-space mapping and through the window, checks fetch-only protection,
unbinds, and verifies that a stale token faults as ``WINDOW``.
The kernel reports zero window slots when the feature is disabled or the test
fails. A profile that requires windows fails boot with a console diagnostic
if the test fails.

This tests the machine the kernel actually runs on, including emulators
(``[Hercules]`` and ``[QEMU]`` coverage of ART is to be confirmed from their
source trees, OQ-3).

Optional call gates
-------------------

**Z-GATE-1.** Stacking PROGRAM CALL with space switching and PROGRAM RETURN
are the candidate binding for GATE-1 to GATE-4. A stacking entry places the
new primary ASN and ASCE in the CPU. The entry's S bit selects the new primary
space as the secondary space. E can replace EAX. The linkage stack lives
in the home space. ``[PoP]`` (z17 pp. 5-73 to 5-78).

**Z-GATE-2.** Use S set and validate the key, key mask and EAX for each grant.
The dispatchable-unit access list needs its own authorization rule.
Changing EAX does not deny a public ALE. EXTRACT STACKED REGISTERS can
read saved GPR and AR values even when direct loads from the linkage stack
are prohibited. ``[PoP]`` (z17 pp. 5-64, 5-77 and 10-26).
The initial gate calling convention requires a callee trusted with that
register state and with any caller views left accessible. Report support
for a stronger isolation profile only after testing the authorization and
register exposure of that profile. ``[Design]``

**Z-GATE-3.** Dispatch preserves the linkage stack and association between
hardware entry identity and the active grant across preemption. The
binding must demonstrate entry invalidation, stale entry rejection and
unwind on another CPU before advertising the feature. ``[Design]``

Unused facilities
-----------------

The subspace-group facility is outside the version 1 profile.
Secure execution (facility 161) and the ultravisor-call facility (158) are
not used in version 1.

Not in the PoP
--------------

Interpretive execution (SIE) is **not described in the PoP** (the z17 text has
no description of START INTERPRETIVE EXECUTION). zPCI instructions are not in
the PoP either (:doc:`z-io`). Where the kernel uses either, the authority is
Linux and QEMU, and the section says so.

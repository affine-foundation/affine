Verification log
================

The PoP survey records checks against the z17 Principles of Operation text
supplied with the project. The text is OCR output and can contain transcription
errors, especially in facility and control-register bit numbers. Runtime
results identify the target and workload exercised.

Checked, consistent with the documentation
------------------------------------------

.. list-table::
   :header-rows: 1
   :widths: 60 40

   * - Claim
     - PoP area read
   * - IPTE is not complete until other CPUs finish accesses through the
       cleared entries.
     - INVALIDATE PAGE TABLE ENTRY
   * - IPTE-range (up to 256 entries) and its page-table boundary rule.
     - INVALIDATE PAGE TABLE ENTRY
   * - The LC bit clears only the local CPU's TLB (facility 51).
     - INVALIDATE PAGE TABLE ENTRY, INVALIDATE DAT TABLE ENTRY
   * - IDTE clearing-by-ASCE.
     - INVALIDATE DAT TABLE ENTRY
   * - CSP and CSPG purge every entry in the selected buffers on all CPUs
       and abort transactions elsewhere. The address operand chooses
       ALB, TLB or both.
     - COMPARE AND SWAP AND PURGE
   * - Only attached, valid DAT entries populate the TLB. Changes to valid
       entries that CPUs can use require an architected invalidation or
       replacement instruction, with the exceptions listed in note 5.
     - Translation-Lookaside Buffer, pp. 3-68–3-70
   * - Base-page leaves yield real addresses and apply prefixing.
       Enhanced-DAT segment and region leaves yield absolute addresses.
     - DAT process, pp. 3-62–3-63
   * - PALB purges the local ALB only.
     - PURGE ALB
   * - ALB can be cleared by PALB, CSP/CSPG, SET PREFIX and CPU reset only.
     - ART-lookaside buffer rules
   * - Invalid-to-valid ALE takes effect by the end of the instruction. Changing
       a valid entry before purging is unpredictable. ALB may form entries
       speculatively for attached, valid entries.
     - ART-lookaside buffer rules
   * - ALE fetch-only bit.
     - Access-list-entry format
   * - ALE-sequence and ASTE-sequence exceptions exist.
     - Interruptions (program exceptions)
   * - MVCOS: per-operand space and key, 4096-byte limit, CC 3, special
       operation rules.
     - MOVE WITH OPTIONAL SPECIFICATIONS
   * - CPU timer behavior, interrupt code 1005 hex, CR0 bit 53, possible stop
       under I/O interference.
     - CPU timer
   * - Format-1 CCW 31-bit data address; format-2 IDAW and MIDAW 64-bit.
     - Channel program formats
   * - KDSA function codes include ECDSA P-256/384/521 and EdDSA Ed25519/Ed448.
     - COMPUTE DIGITAL SIGNATURE AUTHENTICATION
   * - Ed25519 verification uses function 32 and passes the complete message
       with a big-endian signature and public key in its parameter block.
     - KDSA-EdDSA-Verify, Figure 26-14
   * - MSA extension 5 introduces PRNO. Extension 7 adds true random
       generation, including the conditioned-output operand.
     - MSA extensions 5 and 7, PERFORM RANDOM NUMBER OPERATION
   * - Native KMAC HMAC and protected HMAC key functions are in MSA
       extension 11. KMA AES-GCM is in extension 8.
     - Message-Security-Assist Extensions 8 and 11
   * - IEP is facility 130 and enabled in CR0 bit 43. AFP-register control is
       CR0 bit 45.
     - Facility list, control registers
   * - Facility bit assignments 8, 13, 27, 51, 73, 78, 129, 130, 155, 170, 196,
       197.
     - Assigned facility bits
   * - A vector-enablement control exists.
     - Index and vector chapters
   * - Stacking PROGRAM CALL has controls for secondary-space selection
       and EAX. The linkage stack has architected register extraction.
     - Program-call chapters

Checked, and different from an earlier statement
------------------------------------------------

* PALB is local to the CPU. An earlier draft assumed one local purge suffices
  for any unbind. It does not. The epoch protocol in :doc:`../binding/z-windows`
  replaces that assumption.
* The CPU timer is not exact. It may stop under I/O interference.
* zPCI is not in the PoP.
* SIE is not in the PoP.

Scope of the PoP survey
-----------------------

The original survey used the PoP text alone. The following entries record
subsequent Hercules runs.

Software root verifier on Hercules
----------------------------------

A four-CPU IPL of the release nucleus verified a signed root image
and ran it to exit status zero. A one-byte ELF mutation under the original
signature and a noncanonical signature scalar both produced
``AFNSYEX022E``. An unsigned image produced ``AFNSYEX024E`` and a weak
configured trust key produced ``AFNSYEX026E``. These rejection cases
failed before the nucleus parsed the ELF. Hercules reported facility 155
disabled. The KDSA parity tests and the IBM Z measurements specified in
:doc:`../binding/z-crypto` remain open.

CSS and the 3270 service on Hercules
------------------------------------

``cargo xtask test --css-stress`` passed on 4 and 256 CPUs. In each
run a delayed DMA read completed after the driver's 600 ms Port wait expired.
A transfer configured for 250 ms entered quarantine at 250 ms in the fixture.
Driver termination and capability revocation left the DMA Region pinned
through late completion. Reset released it and a new driver completed a read.
The legacy submit selector uses a 500 ms default. ``device_submit_timed`` takes
the driver's relative transfer timeout. See :doc:`../binding/z-io`.

``cargo xtask demo --test --cpus 256`` passed input, reconnect, driver restart
both while idle and with I/O outstanding, and clean exit over TN3270.

Budget overshoot samples on Hercules
------------------------------------

The scheduler IPL suite compares the CPU timer charge for each dispatch
against the quota remaining before that dispatch. The fixture samples 16
Budget exhaustions each from a problem-state spin loop and a userspace loop
issuing successful ``obj_info`` calls. Both use a 500 microsecond quota, with
20 ms and 37 ms periods respectively. Record ``AFNSYTS012I`` reports the
largest overshoot per workload in CPU timer ticks.

.. list-table::
   :header-rows: 1

   * - Online CPUs
     - Spin loop maximum
     - ``obj_info`` loop maximum
   * - 4
     - 105 µs
     - 5.5 µs
   * - 256
     - 533.5 µs
     - 11.5 µs

``AFNSYTS013I`` reports the largest observed charge for a range-unmap
continuation and a capability revocation continuation. The range-unmap test
removes 18 mapped pages across multiple dispatches with a 100 microsecond
quota and a 1 ms period. The revocation measurement uses the existing Port
revocation cases driven by ``cap_drop`` and ``obj_close``.

.. list-table::
   :header-rows: 1

   * - Online CPUs
     - Range-unmap charge
     - Range-unmap overshoot
     - Revocation charge
   * - 4
     - 141 µs
     - 125 µs
     - 47.5 µs
   * - 256
     - 288.5 µs
     - 195.5 µs
     - 30.5 µs

Each row is one IPL, with all measured Threads on the boot CPU. The
continuation charge includes the steps completed during a single dispatch.
The overshoot uses the quota left at dispatch, which can be smaller than
the configured quota. BUD-2 qualification still requires worst-case
analysis of kernel paths and measurements on IBM Z.

Continuation phase samples on Hercules
--------------------------------------

``AFNSYTS014I`` records the count, total and maximum CPU timer ticks of
each phase during a measured continuation. The range-unmap runs below each
removed 18 base pages from a Space with a retained reference, which takes
the configuration-wide invalidation path. The measured Thread ran on the
boot CPU with a 100 microsecond quota per 1 ms window.

.. list-table:: Largest phase samples in microseconds
   :header-rows: 1

   * - Online CPUs
     - Leaf IPTE
     - Mapping release
     - Empty-table check
     - Table reclamation
     - Contended Space lock
     - Port revocation step
   * - 4
     - 6.5
     - 8.5
     - 38
     - 7
     - 2
     - 15.5
   * - 256
     - 891
     - 63.5
     - 39
     - 48
     - 2
     - 16

The lock column comes from a separate run of the same unmap workload with a
peer holding the Space lock until the measured CPU queues for it. The peer
releases the lock as soon as it observes a waiter. The sample therefore
describes one forced handoff. Table reclamation includes parent-entry
invalidation and backing release. Lock wait can also appear inside another
phase's sample. CPU timer reads add measurement overhead.

At 256 CPUs, the uncontended case recorded 6,453.5 microseconds total for
18 leaf invalidations and 140.5 microseconds for 21 empty-table checks.
Its largest quota overshoot was 931 microseconds. The variation between
emulator runs and the synchronous invalidation cost leave the IBM Z
overshoot bound open.

The 4- and 256-CPU CSS stress runs also removed a range larger than one
unmap batch while the delayed 3390 DMA read remained active. The workload
checked that the mapping was gone and the Device still reported busy after
unmap, then collected the read result and exercised timeout recovery.

Budget replenishment on Hercules
--------------------------------

``AFNSYTS016I`` confirms the scheduler checked at least 16 resumes per
workload following timer-charged exhaustion in the spin and ``obj_info``
loops. The test also seeds both Budgets with enough debt to consume a full
subsequent window. It checks the first dispatch and every observed resume
after exhaustion against the recorded window and carried debt. The same
assertions apply after exhaustion during both range-unmap cases, including
the case with a second CPU holding the Space lock. The IPL and CSS stress
suites passed at 4 and 256 online CPUs.

Thread retirement on Hercules
-----------------------------

``AFNSYTS017I`` records the Thread retirement test. A Thread exits with a
128-slot CSpace and 80 Region mappings. A higher-priority peer dispatches
while the exiting Thread is closing and its exit outcome is still pending.
The fixture checks the final outcome, returns the scratch Region and checks
that the Pool charge returns to its initial value. The IPL and Rust root
workloads pass on 4 and 256 online CPUs. The 256-CPU CSS stress workload
also checks driver termination and restart with a DMA transfer outstanding.

Channel-report recovery on Hercules
-----------------------------------

``cargo xtask test --css-stress --cpus 4`` and the 256-CPU run queue 18
channel-report words while a 3390 read is outstanding. The reports name
the same subchannel number in a different set. The nucleus drains 16
and then 2 words, and the original read completes.

A second, delayed read receives a report for its own subchannel. The
client observes ``unknown_outcome``, and a console write completes before
the read's late ending interruption. The test checks that the Region
cannot split both before and after late status. Reset matches clear
completion, releases the pin, and a fresh binding can read again.

Verification log
================

This log records what was checked against the z17 Principles of Operation
text supplied with the project. The text is OCR output and can contain
transcription errors, so numerals (facility bit numbers, control-register bit
numbers) are a risk. Sections below say what was read, not what was assumed.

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

Open checks from the PoP survey
-------------------------------

* Linux, QEMU, Hercules, s390-tools, and the old ZXFoundation tree were not read.
* No hardware model or emulator was run.
* All performance statements.

Software root verifier on Hercules
----------------------------------

A four-CPU IPL of the release nucleus verified a signed ``ZXF.INIT``
and ran it to exit status zero. A one-byte ELF mutation under the original
signature and a noncanonical signature scalar both produced
``AFNSYEX022E``. An unsigned image produced ``AFNSYEX024E`` and a weak
configured trust key produced ``AFNSYEX026E``. These rejection cases
failed before the nucleus parsed the ELF. Hercules reported facility 155
disabled. The KDSA parity tests and the IBM Z measurements specified in
:doc:`../binding/z-crypto` remain open.

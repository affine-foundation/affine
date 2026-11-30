z/Architecture binding
======================

This part says how the kernel realizes the Standard on z/Architecture. It is
the only part that names instructions, control registers, facility bits and
table formats.

How to read a binding section
-----------------------------

Each section lists the Standard rules it realizes, the mechanism, the cost,
and the source of every claim (see the tags in :doc:`../overview`). A binding
section never states a rule the Standard does not already imply. If a section
needs a new observable guarantee, the Standard changes first.

Sections
--------

* :doc:`z-profile` -- hardware floor, facility bits, tiers.
* :doc:`z-translation` -- how invalidation (``INV-*``) is done.
* :doc:`z-windows` -- how windows (``WIN-*``) are done, using access-register
  translation.
* :doc:`z-time-copy` -- CPU timer budgets, user-memory copies, vector state.
* :doc:`z-io` -- guest-visible I/O interfaces and the mediated CSS ABI.
* :doc:`z-entry-boot` -- the syscall register ABI, kernel modes, IPL.
* :doc:`z-sclp` -- SCLP firmware commands, SCCBs, service signals and line mode.
* :doc:`z-crypto` -- CPACF discovery, verification, entropy and service cryptography.
* :doc:`z-diagnostics` -- terminal crash records and emulator decoding.

PoP edition
-----------

Claims tagged ``[PoP]`` were checked against the IBM z17 Principles of
Operation text supplied with this project. Which claim was checked, and where,
is in :doc:`../appendix/verification-log`.

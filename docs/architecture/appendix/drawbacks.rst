Drawbacks
=========

These are costs of the design as written, listed so that none is discovered
late.

Kernel heap
-----------

* The kernel allocates its own bookkeeping from Pools. This gives up the claim
  that the kernel has no heap, and with it the easiest route to formal
  verification. The design assumes verification is not a goal.
* A new class of resource-attribution bugs exists: an object charged to the
  wrong Pool.
* Pool quota is policy-adjacent. POOL-4 keeps it as accounting only, and that
  rule needs discipline.

Windows (access-register translation)
-------------------------------------

* There is no pointer to window data. All access goes through accessors,
  which are assembly. A library author cannot use ordinary slices.
* Granule exposure (WIN-3): a window cannot expose less than a granule.
* A view space costs an ASTE and translation tables per distinct view. Many
  distinct views mean many tables.
* Unbind is more complex than a TLB-only design: epoch, dirty flags, IPIs for
  running CPUs, DUCT reuse rules. The ALB cannot be invalidated selectively.
* Performance is an expectation, not a measurement. If mapped access turns out
  to be fast enough, ART is complexity without payoff. Milestone 5
  measures this.
* The window slot count is limited by the hardware access registers.
* The design depends on authorization and problem-state controls that are not
  yet checked (OQ-6, OQ-7, OQ-8).

z/Architecture only
-------------------

* No second port will expose leaks in the Standard/Binding split. The
  host-side model (CON-2, CON-3) is the only check.
* The Standard may drift into assuming z behavior. The model is the guard.
* ART and the other hardware features are z-specific, so skills and tools do
  not carry over to other architectures.
* "z-only" still means several hardware generations. The floor is z14, and
  every facility above it is feature-detected.

Features deliberately absent
----------------------------

* No formal verification target.
* Flat CSpace: hierarchical delegation of the older radix tree is gone.
  Namespaces become a userspace convention.

Optional execution paths
------------------------

* Budget donation adds reply-chain state, priority inheritance and
  cancellation work. Independently budgeted services work with depth zero.
* Call gates add linkage state, authority checks and cross-CPU revocation
  work. The first binding profile requires trust in the callee's handling
  of the caller's register state.

Testing
-------

* Every hardware path has a model path. Double the test surface.
* Emulator coverage of ART and the ALB varies. A passing test on an emulator
  is not evidence about real hardware.
* The zPCI profile cannot be derived from the PoP. It depends on Linux and
  QEMU behavior, which can change.

Other
-----

* Rust reduces some bug classes and not the ones that dominate a kernel's
  object graph (CON-6). The documentation does not describe the kernel as
  memory safe.
* OCR of the PoP can contain errors. Facility bit numbers need a second look
  against the PDF (OQ-13).

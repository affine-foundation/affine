Affine Kernel Architecture
==========================

Version 2.0 (draft). Rust, z/Architecture only, floor z14.

Project-authored text and illustrations are licensed under
`Creative Commons Attribution 4.0 International <https://creativecommons.org/licenses/by/4.0/>`_
unless stated otherwise. Attribute the Affine project and indicate any
changes. Code examples use Apache 2.0 and third-party material retains
its own terms.

This documentation has two parts that are kept strictly separate.

**The Standard** (parts 1 and 2) says what is observable and testable.
It never names an instruction, a control register or a table format.
Every rule has an identifier (``WIN-3``, ``INV-1``) that a conformance
test cites.

**The z/Architecture Binding** (part 3) says how this kernel realizes
the Standard on z/Architecture. It names instructions and facility bits and
tags each claim with its source. A binding may use any mechanism that
satisfies the Standard. It may not add observable behavior.

.. toctree::
   :maxdepth: 2
   :caption: Part 1: Foundations

   overview
   objects
   memory

.. toctree::
   :maxdepth: 2
   :caption: Part 2: Mechanisms

   windows
   ipc
   scheduling
   revocation
   devices
   faults-boot
   abi
   logging
   construction

.. toctree::
   :maxdepth: 2
   :caption: Part 3: z/Architecture binding

   binding/index
   binding/z-profile
   binding/z-translation
   binding/z-windows
   binding/z-time-copy
   binding/z-io
   binding/z-entry-boot
   binding/z-sclp
   binding/z-crypto
   binding/z-diagnostics

.. toctree::
   :maxdepth: 1
   :caption: Appendices

   appendix/edge-cases
   appendix/drawbacks
   appendix/milestones
   appendix/verification-log
   appendix/open-questions

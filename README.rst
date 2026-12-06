.. |project| replace:: Affine

====
|project|
====

Affine (formerly `ZXFoundation <https://github.com/assembler-0/ZXFoundation>`_) is a z/Architecture microkernel written in Rust.

Build overview
==============

Affine is split into three build layers.

``affine-uf`` provides the shared kernel ABI and native userspace interface.
``affine-ipl`` provides the Rust IPL stages, the loader-to-nucleus handoff, ELF
validation, and IPL card generation. Affine provides the nucleus, root task,
services, test workloads, and Hercules test orchestration.

The normal kernel build does not require Hercules, ``dasdload``, CMake, an
s390x C cross compiler, ``affine-tools``, or an installed ``affine-ipl``
executable. The tagged ``affine-ipl`` host library is fetched by Cargo.

Requirements
------------

The repository selects nightly Rust and ``rust-src`` through
``rust-toolchain.toml``. Install Rust with ``rustup`` before building.

Hercules and its DASD utilities are required for IPL tests, disk-image
generation, and the TN3270 demonstration. They are not required for a
kernel-only build.

Build from a clean checkout
---------------------------

Run the following commands from the repository root.

.. code-block:: sh

   cargo xtask build --only nucleus --release

This builds the kernel ELF at the release target selected by the nucleus
crate. To build the kernel and both Rust IPL stages, run

.. code-block:: sh

   cargo xtask build --release

The IPL artifacts are written to ``xtask/.cache/ipl/``.

Hercules test image
-------------------

The package command is a test-media operation. It builds the release nucleus
and IPL stages, writes the Hercules configuration, and creates
``xtask/.cache/dist/sysres.cckd`` with the installed DASD utility.

.. code-block:: sh

   cargo xtask package --release
   cargo xtask run

To package a root-task image explicitly, pass its static s390x ELF with
``--root-image``. A signed root image also accepts ``--root-signature``.

IPL and userspace tests
-----------------------

The IPL test command builds a dedicated nucleus test image, creates disposable
Hercules media, and checks the kernel and root-task paths.

.. code-block:: sh

   cargo xtask test --cpus 4
   cargo xtask test --cpus 256 --css-stress
   cargo xtask test --cpus 4 --root-authentication

The TN3270 workload uses the same disposable-media path.

.. code-block:: sh

   cargo xtask demo --test --cpus 4

The host conformance model runs independently of Hercules.

.. code-block:: sh

   cargo test --manifest-path tests/conformance/Cargo.toml

Generated files
---------------

``xtask/.cache/ipl/`` contains the Stage 1 card deck, the flat Stage 2 image,
and their symbol-bearing ELF files. ``xtask/.cache/dist/sysres.cckd`` is the
Hercules test volume. ``xtask/.cache/ipl-tests/`` contains per-test media and
logs. These files are disposable and are not part of the kernel source.

Tool configuration
------------------

``cargo xtask bootstrap --non-interactive`` records detected Hercules, DASD,
and documentation tool paths in ``xtask/.cache/config.toml``. This command is
optional when the tools are already on ``PATH``. A custom configuration file
can be selected with ``AFFINE_TOOL_CONFIG``.

See the `contribution guide <CONTRIBUTING.md>`_ and the
`security policy <SECURITY.md>`_ for GitHub workflow and reporting instructions.

Licensing
=========

Code and code examples use the `Apache License 2.0 <LICENSE>`_.
Project-authored prose and illustrations under ``docs/`` use
`Creative Commons Attribution 4.0 International <docs/LICENSE>`_
unless a separate notice specifies other terms. Credit the Affine project
and indicate any changes when reusing the documentation. Third-party
material retains its own terms.

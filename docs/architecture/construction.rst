Construction
============

Workspace
---------

.. code-block:: text

   affine-ipl/
     guest/              Rust IPL stages and linker scripts
     src/                IPL handoff and loader image formats
     xtask/              build and inspect IPL media
   affine-uf/
     src/                shared interface types and native userspace operations
   affine/
     nucleus/            kernel binary (no_std, no_main)
       src/sys/          objects, capabilities, scheduling, IPC and device mediation
       src/mm/           memory ownership, allocation and mappings
       src/hal/zarch/    z/Architecture entry, interrupts and instruction wrappers
       tests/ipl/        privileged tests run by the separate IPL test image
       messages/         nucleus diagnostic catalog and generator
     user/init/          Rust root task and service programs
     user/demo/          TN3270 demonstration workload
     tests/              shared conformance model and benchmark inputs
     xtask/              cargo xtask commands
     docs/architecture/  this documentation

The SDK lives in the separate affine-uf repository. Kernel, host tooling
and userspace manifests select the same tagged Git release. The shared
interface types compile on host and guest targets. Native applications
enable the ``userspace`` feature for s390x syscall invocation and window
access. Each consuming project selects its own target. The nucleus catalog
crate maps shared validation errors to diagnostics.

The nucleus imports the IPL handoff from the tagged ``affine-ipl`` crate.
The host stage builder from that repository builds the stage pair. Affine's
test xtask assembles the disposable Hercules CKD volume from those stages, the
nucleus, and modules. Affine owns its Hercules profile and constructs any
signed root envelope. Guest linking uses Rust's bundled assembler and linker.

For local SDK or IPL development, place the three checkouts side by side
and add a ``.cargo/config.toml`` in their common parent directory::

   [patch."https://github.com/affine-foundation/affine-uf"]
   affine-uf = { path = "affine-uf" }

   [patch."https://github.com/affine-foundation/affine-ipl"]
   affine-ipl = { path = "affine-ipl" }

Cargo applies the overrides to the nucleus, userspace, xtask and the Rust IPL
stages built by xtask. Cargo records local resolution in the lockfiles during
those builds. Release lockfiles use the published Git sources.

The nucleus and native userspace target is ``s390x-unknown-none-softfloat``.
Kernel code never touches floating-point or vector registers.

Build and IPL
-------------

Run these commands from an Affine checkout with Hercules and its DASD
utilities on PATH.

.. code-block:: sh

   cargo xtask build --release
   cargo xtask package --release
   cargo xtask run

Affine fetches the tagged ``affine-ipl`` host library through Cargo. It builds
the Rust stages into ``xtask/.cache/ipl/`` and prepares
``xtask/.cache/dist/sysres.cckd`` with the installed Hercules DASD utility.
No ``affine-ipl`` executable, CMake checkout, or ``affine-tools`` directory is
required. ``cargo xtask build --only nucleus`` builds the kernel ELF by itself.
``cargo xtask test --cpus 4`` checks the IPL path and boots a separate image
with the Rust root workload.

Reference model design
----------------------

The rules below specify the intended portable core and reference hardware
model. The Task model is the first host-side conformance slice. Its
publication and close sequences also run against the nucleus through the
userspace regression image. The tree above is the current implementation
layout.

Run the host model with
``cargo test --manifest-path tests/conformance/Cargo.toml``. Run the
corresponding target regressions with ``cargo xtask test --cpus 4`` and
``cargo xtask test --cpus 256``. The host model explores the ordering of
remote start notification, Task close and retirement. CSS stress
independently exercises Task close with outstanding DMA.

**CON-1.** ``core`` contains objects, capabilities, revocation, Port, Signal,
scheduling decisions and invalidation *bookkeeping*. It does not contain
inline assembly and it does not depend on ``hw``. It depends on a small set of
traits (``Cpu``, ``Invalidate``, ``WindowHw``, ``Timer``).

**CON-2.** ``hw`` implements those traits with real instructions. A second
implementation, ``hw-model``, implements the same traits in plain Rust. The
model is the executable meaning of the Standard.

**CON-3.** ``core`` compiles and runs its full test suite on the development
host with ``hw-model``. The same tests run on target, in a kernel test image,
against ``hw``. A difference between the two results is a bug in one of them.

**CON-4.** The ``hw-model`` implementations are test code. They are not a
portability layer, and the kernel never ships with one.

Rules for unsafe code
---------------------

**CON-5.** Document the invariant each ``unsafe`` block relies on and where
it is established.

**CON-6.** Objects live in slabs, charged to a Pool. Intrusive lists use
``Pin``. Reference counts are a custom ``ObjRef<T>`` that is aware of the
lifecycle in OBJ-8. ``Arc`` is not used for kernel objects.

**CON-7.** Locks are typed with a rank. A guard saves and restores interrupt
state on every path, including error paths. Acquiring a lock of lower or equal
rank than one held does not compile.

**CON-8.** Context awareness is part of the type system. Code that may run in
interrupt or machine-check context takes an ``IrqContext`` token and cannot call
anything that allocates or takes an ordinary lock.

What Rust does and does not buy
-------------------------------

Rust gives:

* ranked lock guards in the type system,
* rights as typed parameters,
* compile-time ABI layout assertions,
* typed hardware-register encode and decode,
* exhaustive matching on ``Status``.

Rust does not make the object graph safe. Intrusive queues, embedded wait
records and reference counts in retyped memory need ``unsafe`` behind narrow
interfaces. This documentation never describes the kernel as "memory safe".

Assembly
--------

Assembly owns the hardware boundary: kernel entry and exit, context switch,
machine-check entry, and the window accessors. Declare the entry points at
the Rust hardware boundary and document their register contracts.

Keep instruction selectors, operand in/out constraints, implicit register
effects, and condition-code extraction at the instruction boundary.
Give callers named operations for function-specific operand contracts.
Share the instruction implementation across operand forms when the
instruction and recovery agree. Derive assembly offsets into Rust types
with ``offset_of!`` and sizes with ``size_of``.

An instruction that expects program-interruption recovery registers the
saved PSW address, accepted interruption code, and resume address.
The shared fixup lookup matches the address and code in supervisor state.
Keep the interrupted registers and PSW on the active stack before calling
Rust so a nested program interruption can return to the outer frame.

Test strategy
-------------

1. Standard tests run against the model and against ``hw``. This includes
   ``OBJ-*``, ``POOL-*``, ``MEM-*``, ``THR-*``, ``BUD-*``, ``WIN-*``,
   ``INV-*``, ``IPC-*``, ``SIG-*``, ``REV-*`` and the optional features
   each implementation advertises.
2. Binding tests run only on ``hw``: for example, an accessor racing an
   unbind on another CPU, and stress runs of invalidation under load.
3. A facility matrix lists which test targets (Hercules configuration, QEMU,
   real hardware) provide which facility. A tier that no available target can
   boot is marked *untested* in the release notes.

Construction
============

Workspace
---------

.. code-block:: text

   affine/
     nucleus/            kernel binary (no_std, no_main)
       src/sys/          objects, capabilities, scheduling, IPC and device mediation
       src/mm/           memory ownership, allocation and mappings
       src/hal/zarch/    z/Architecture entry, interrupts and instruction wrappers
       tests/ipl/        privileged tests run by the separate IPL test image
     abi/                ABI types, compile-time layout assertions
     deps/affine-tools/  checkout containing the ZXFL loader
     user/libzx/         user library: handles, accessors, message helpers
     user/init/          Rust root task and service programs
     user/demo/          TN3270 demonstration workload
     xtask/              cargo xtask commands
     docs/architecture/  this documentation

Target is ``s390x-unknown-none-softfloat``. Kernel code never touches
floating-point or vector registers.

Reference model design
----------------------

The rules below specify the intended portable core and reference hardware
model. That host-testable split and conformance suite remain open. The tree
above is the current implementation layout.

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

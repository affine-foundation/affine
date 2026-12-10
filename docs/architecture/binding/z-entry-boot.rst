Entry, modes and boot
=====================

Realizes :doc:`../abi` and ``BOOT-*``.

Modes
-----

**Z-ENT-1.** The kernel runs with DAT on in home-space mode. User code runs in
primary-space mode and enters the kernel with SVC. Home space holds the
kernel and has no user mapping, which is why user memory is reached with MVCOS
(:doc:`z-time-copy`). ``[Design]``

**Z-ENT-2.** Each CPU has a prefix area (lowcore) at its own prefix. Interrupt
old and new PSWs, machine-check save areas and emergency stacks live there.
The prefix is set with SET PREFIX, which also clears the CPU's ALB and
TLB. ``[PoP]``

**Z-SMP-1.** Remote work (SMP-3, SMP-4) uses SIGNAL PROCESSOR *external call*,
which raises external interruption code 1202 (hex) on the target. A CPU can
hold only one external-call condition pending, and SIGP reports
*external call pending* when one already is (``[PoP]``, SIGNAL PROCESSOR
orders and status bits). The sender therefore sets the request kind in the
target's per-CPU pending word with an interlocked update *before* issuing
SIGP. It treats *external call pending* as success, because the pending
interruption will observe the new bit. The receiver clears the word with an
interlocked exchange and handles every kind it returned. ``[Design]``

**Z-SMP-2.** The terminal-failure path stops other CPUs with SIGP *stop*. It
does not wait for an interruption to be taken, because the failure may have
occurred with external interruptions disabled. ``[Design]``

**Z-SMP-3.** A CPU is started with SIGP *set prefix* to its own zeroed,
initialized prefix area, then *restart*, whose new PSW enters the AP entry
path with DAT off. The CPU becomes online (SMP-2) only from that path, after it
has loaded its control registers and bound its per-CPU record. ``[Design]``

**Z-ENT-3.** Interrupt, SVC and machine-check new PSWs are 128-bit PSWs.
Format and fields come from the PoP chapter on the PSW and interruptions.

**Z-ENT-4.** A switch to a different Thread installs its primary, secondary
and access-list designations before it returns to problem state. Each
CPU provides an entry stack for SVC and ordinary interrupts and an
emergency stack for program and terminal entry. A syscall unwinds to the
dispatch loop before a Thread switch. The dispatch path preserves user
state per Z-VEC-1 to Z-VEC-3.

The dispatch path installs the effective CSpace with the primary Space
before returning to problem state. SVC resolves R2 in that CSpace.
Scoped IPL dispatch borrows the pair until control returns and clears
the CSpace binding before restoring CR1. A scheduler must hold owned
references to the pair across dispatch and suspension. Thread-local
authority alone is insufficient when entering a different execution
domain with PC space switching.

Syscall register ABI
--------------------

.. list-table::
   :header-rows: 1
   :widths: 14 86

   * - Register
     - Use
   * - R1
     - Selector (input).
   * - R2
     - Handle (input). Status (output).
   * - R3 to R6
     - Arguments (input). For inline sends, R3 is the label and R4 to R6
       hold up to three words (IPC-2).
   * - R3 to R5
     - Values (output).
   * - R7 to R15
     - Preserved.

``[Design]``. The kernel entry is SVC 0 for every selector, which keeps one
SVC old-PSW path. Large records are passed by address in a register and copied
with MVCOS (ABI-2).

**Z-ENT-5.** Copied IPC headers, words and transfer records use big-endian
fields and the sizes in IPC-1 and IPC-3. Copied records accommodate
messages with capabilities, receive descriptors and other forms that
require more than the inline register arguments. ``[Design]``

Boot and loader
---------------

**Z-BOOT-1.** IPL starts the Rust Affine IPL stages. Stage 1 loads Stage 2
from the CKD volume. Stage 2 loads the kernel image, builds the boot envelope
(BOOT-1) and passes control with the memory map, the kernel
extent and the discovered I/O. The implemented v4 envelope is the big-endian
fixed-layout structure in ``affine_ipl::protocol``. Its module entries
describe staged byte ranges. The root ELF header and program headers describe
the entry point and loadable segments within the staged image. The IPL record format
and IPL PSW are defined by ``[PoP]`` and ``[Linux]`` (``s390-tools``).

Stage 2 discovers available storage before loading the nucleus. It validates
all page-rounded destination ranges and probes each destination page for
writability before zeroing or copying any load segment.

**Z-BOOT-6.** Stage 2 stages the static, big-endian s390x ELF root image from the
``ZXF.INIT`` dataset listed in the IPL parmfile's ``sysmodule=`` option.
The nucleus selects that module by exact name regardless of its position in
the v4 module table. The module record carries the exact byte length. HAL
passes the validated protocol and IPL memory ledger to ``sys::execution::start``.
That entry validates the ELF and copies its initialized bytes into a reserved
Region, with the remaining bytes zeroed. A loadable segment's initialized size
cannot exceed its memory size. Every file range must lie inside the staged
image. ``AFNSYEX006I`` records layout acceptance and ``AFNSYEX007I`` records
backing initialization. Root task startup maps the load pages with
their final permissions and gives the first Thread a 64 KiB RW stack with
an unmapped guard page. The BSP dispatches the Thread through the ordinary
CPU-local scheduler.

The initial Affine root entry receives the Pool handle in R2, the number
of free Region grants in R3, the IPL CPU's logical index in R4, the root
Space handle in R5, the manifest address in R6, and the aligned initial
stack pointer in R15.
Region grants occupy CSpace indices 1 through R3 at generation 1.
The Space handle authorizes the root task to manage and query its mappings.

The BOOT-3 manifest occupies a read-only, non-executable base page. Its
32-byte header contains the version (1), IPL CPU index and grant count
as big-endian 64-bit words, followed by the first vacant CSpace index
and the number of consecutive vacant slots as big-endian 32-bit words.
Each 16-byte grant contains the object type and installed handle as
big-endian 64-bit words. Version 1 publishes Pool, Region, Space, and
DeviceInventory grants. That page holds at most 254 grants across all
object types. The bootstrap includes one DeviceInventory regardless of
the number of CSS subchannels. The manifest describes the initial CSpace
and does not track later mutations.

The root image is supplied at packaging time with
``cargo xtask package --release --root-image ELF``. It implements the
Affine entry and syscall ABI. The current binding accepts big-endian
s390x ELF64 executables of type ``ET_EXEC`` with static load segments.
The root loader rejects interpreter, dynamic, and TLS program headers.
See the boot signature rules below for packaging an authenticated root.
The ``user/init`` workload is one root image and configures its own child
images through the syscall ABI. ``cargo xtask test`` also runs the nucleus
tests in their own IPL.

**Z-BOOT-2.** Stage 2 discovers storage through SCLP, with DIAG 260 and TPROT
fallbacks. It discovers CPUs with SIGP and obtains topology from STSI.
The nucleus validates the resulting boot envelope. Details are OQ-12.

**Z-BOOT-3.** The kernel checks its required facilities with STFLE
(:doc:`z-profile`) before starting the root task. The IPL test image
exercises the ART window binding under Z-PROF-2.

Boot signature
--------------

**Z-BOOT-4.** The loader is responsible for verifying the nucleus before transfer
of control in a verified boot chain (BOOT-4). The nucleus verifies the
Ed25519 signature of the root image over the exact ELF bytes before parsing or
mapping the image. The nucleus selects its verifier under Z-CRYPTO-2
(:doc:`z-crypto`).

**Z-BOOT-5.** Unverified boot requires an explicit development configuration.
``machine_info`` reports whether development execution is permitted and
records the checks that ran (BOOT-4). A verified profile requires a trusted key.

The nucleus supports authentication of the root image using a dedicated
Ed25519 public key. For package creation, pass a private PEM key with
``cargo xtask package --release --root-image ELF --root-key PRIVATE_KEY``.
The command signs the exact static s390x ELF and builds the nucleus with the
matching public key. To supply a precomputed 64-byte signature instead, set
``AFFINE_ROOT_PUBLIC_KEY`` to the path of its matching raw 32-byte public key
and pass ``--root-signature SIG``. The staged dataset starts with the eight
bytes ``AFNROOT1`` and the 64-byte signature, followed by the ELF. Stage 2
stages the dataset as an opaque module.

The current nucleus uses its freestanding software verifier. A build with
a public key rejects an unsigned staged image and rejects the development
IPL option. The built-in root-task and 3270 Hercules workloads use a
test-generated key and require the signature-verification diagnostic before
accepting a successful run. The package command requires a root key or
signature for normal root-image packaging. Unsigned development packaging
requires the explicit ``--development`` option. A verified image and a
development image use the same mapping rules.
Instruction-execution protection is applied when available and
reported independently of image verification in ``machine_info``.
Authentication of the nucleus by the loader and KDSA acceleration remain open
parts of BOOT-4.

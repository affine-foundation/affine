SCLP service interface
======================

Affine uses SCLP as a firmware transport for platform information and
control-program messages. The implementation is in
hal/zarch/cpu/sclp.rs.

The raw boundary is SERVC (opcode B220). It accepts a command word in R1 and
a real, doubleword-aligned SCCB address in R2. The SCCB is restricted below
2 GiB by the architecture and by Hercules. The wrapper validates that
address before issuing the instruction and serializes the one kernel-owned
transaction.

The driver exposes typed command words for READ SCP INFO, READ EVENT DATA,
WRITE EVENT DATA and WRITE EVENT MASK, plus raw_call for commands that do not
yet have a typed decoder. The SCCB header, response class, event masks and
message control data stay in the caller's page, so firmware-specific payloads
remain inspectable and extensible.

Initialization reads the SCP information block and installs the operator
command and message event masks. Hercules line mode is selected when the
returned masks advertise operator-command receive and message send support.
Line-mode records use the SCLP message event format with EBCDIC text.

SCLP service signals use external interruption code 0x2401 and CR0's
service-signal subclass mask. The external dispatcher completes the
serialized request without taking an ordinary lock or allocating. A request
that cannot be completed falls back to the DIAG 8 emergency console.

The SCLP path is initialized after secondary CPUs are online, because the
service-signal interruption must have a live external-interruption path.
QEMU VT220 event buffers and asynchronous event consumers remain separate
bindings. They use the same raw SCCB interface and do not change the line-mode
console contract.

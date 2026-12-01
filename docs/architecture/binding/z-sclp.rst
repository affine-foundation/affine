SCLP service interface
======================

ZXFL uses READ SCP INFO for boot storage discovery and hands the result to
the nucleus. If firmware rejects the query, ZXFL tries DIAG 260, then TPROT.
The nucleus uses its own SCLP transport for firmware commands and line-mode
logging.

The DASD IPL image places the initial PSW at zero and the ZXFL00 text at
``0x2000``, above the prefix area. ZXFL00 installs its interruption PSWs
and negotiates line output before the first loader record. ZXFL01 runs at
``0x20000`` and initializes its own SCCB and console state. Both stages
can wait for a service signal before DAT is enabled. DIAG 8 is a fallback
on hosts that provide it.

SERVC (opcode B220) takes a command word in its first register operand and
the real SCCB address in its second. The nucleus serializes requests in one
permanent, page-aligned SCCB below 2 GiB. ``raw_call`` takes the command
word and a caller buffer up to one page. It copies back the firmware data and
returns the full 16-bit SCCB response word. Transport failures use a separate
error result.

The BSP handles SCLP service signals through external interruption code
``0x2401`` and the CR0 service-signal subclass mask. For asynchronous
requests the handler matches the returned SCCB address. Raw calls wait with
interrupts enabled and use the local CPU timer to bound retries and
completion waits. A timed-out asynchronous request retains the SCCB until
its matching completion arrives. Any other storage referenced by the
command also needs to outlive firmware access.

The nucleus negotiates line output with WRITE EVENT MASK once the BSP
context and external dispatcher are ready, before bringing secondary CPUs
online. It requests message and priority-message output with an eight-byte
mask and tries the four-byte form if firmware rejects the length. It sends
EBCDIC records with WRITE EVENT DATA. Logging attempts one submission and
uses DIAG 8 if the transport is busy, unavailable, or immediately rejects
the record. Terminal logging saves the crash record before attempting
console output. The configured console requests output events only.

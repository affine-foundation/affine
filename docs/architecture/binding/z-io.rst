z/Architecture I/O
==================

Realizes :doc:`../devices`.

Guest-visible interfaces
------------------------

A PCIe I/O drawer can carry adapters that the machine presents through the
channel subsystem (CSS) as well as native PCIe functions. For example, an
IBM z17 Network Express port can expose an OSH channel path for EQDIO
alongside a native PCIe function. The guest-visible interface determines
how Affine discovers the endpoint, confines DMA, routes interrupts, and
establishes quiescence.

* **CSS subchannels.** Native FICON supports CCW command mode and zHPF
  transport mode. OSA-Express and HiperSockets use QDIO for their queued
  data paths. FCP channels also use QDIO queues, carrying FCP requests
  for SCSI devices. Network Express adds the OSH channel type for EQDIO.
* **zPCI functions.** Native PCIe functions use a separate programming
  interface with function handles and DMA translation. See
  `zPCI profile`_.
* **Other machine interfaces.** Synchronous zHyperLink I/O bypasses CSS
  and operates alongside FICON. Coupling links for Parallel Sysplex and
  internal shared memory for SMC-D have their own interfaces.

Affine discovers I/O subchannels at IPL and implements mediated
command-mode I/O for line consoles, 3270 display terminals, read-only
3390 and FICON channel-to-channel (FCTC) endpoints. Transport mode,
queued I/O, zPCI, and the other machine interfaces listed above have no
runtime backend in this tree. The *IBM Z Connectivity Handbook*
(SG24-5444-24, chapters 1–5 and 7–9) describes how the platform presents
these interfaces. The z/Architecture Principles of Operation describes
the architectural channel instructions and their operands.

Mediated command-mode CSS
-------------------------

**Z-IO-1.** The kernel starts a command-mode program with START
SUBCHANNEL and an operation request block (ORB). The kernel translates
the logical descriptor (XFR-5) into a channel command word (CCW) chain
in private storage. ``[Design]``

**Z-IO-2.** Format-1 CCWs carry a 31-bit data address. ``[PoP]`` Above 2 GiB the
kernel uses indirect data addressing. The format-2 IDAW holds a 64-bit
address, selected by an ORB control, and the modified IDAW (MIDAW) is also
64-bit. ``[PoP]`` The kernel builds the address lists from the authorized
DMA binding. The current backend emits format-2 IDAWs.

**Z-IO-3.** *Naming caution.* The "PCI" flag in a CCW is the
program-controlled-interruption flag. It has nothing to do with the PCI bus.
``[PoP]``

**Z-IO-4.** If a mediated command requires TIC (transfer in channel),
the kernel constructs the branch and controls its target. The current
3390 read uses DEFINE EXTENT and LOCATE RECORD. ``[Design]``

**Z-IO-5.** With storage keys installed, the ORB key matches kernel
staging and the DMA pages granted to CSS. The kernel restores data-page
keys after unbinding and retains them during quarantine. Storage keys
are defense in depth. The CCW counts and IDAW lists enforce each transfer
range. ``[Design]``

Logical descriptor
------------------

A possible descriptor format for additional mediated commands has a
common header (``class``, ``op``, ``flags``, ``count``) and a class-specific
body. The currently supported ABI is specified below.

.. code-block:: rust

   #[repr(C)]
   pub struct IoDescriptor {
       pub class: u16,          // Console, Dasd, Tape, Generic, ...
       pub op: u16,             // class-defined operation
       pub flags: u32,          // validated per class
       pub count: u32,          // number of segments
       pub extent_index: u32,   // device-class extent
       pub offset: u64,         // device-relative position
       pub segments: [DmaSegment; N],  // bounded by the DMA binding
   }

Each supported command defines its descriptor and the kernel program
it produces.

Command-mode CSS ABI
--------------------

The IPL manifest supplies one DeviceInventory with QUERY and MANAGE.
Each ``device_css_scan`` call examines up to 64 subchannel IDs, starting
at the inclusive cursor ``set << 16 | subchannel``. QUERY suffices.
With a device present, R3 contains its ID, R4 contains the device number
with bit 16 set counting from the least significant bit, and R5 contains
the path masks used by ``device_css_info``. Continue from the returned ID
plus one. If the batch contains no device, R3 and R4 are zero and R5
contains the next cursor. Three zeroes mark the end. Enumeration samples
the current configuration and can observe changes between calls.

The bootstrap manifest can carry the CSS IPL endpoint in its optional
record. The nucleus resolves the loader's subchannel ID with STORE
SUBCHANNEL and retires the idle IPL route before publishing it. Root can
pass the recorded ID and device number directly to ``device_css_acquire``.
The loader-reported device type is informational. Use SENSE ID before
submitting device-specific commands.

``device_css_acquire`` requires MANAGE on DeviceInventory. R3 names a Pool
with MANAGE, R4 a vacant slot, R5 the requested CSS ID, and R6 the expected
device number. The kernel rechecks the ID and device number with STORE
SUBCHANNEL. A mismatch returns ``value_changed``. An existing claim
returns ``busy``. On success R3 returns a Device handle. The Device owns
the claim through final reference release, including any listeners,
in-flight transfers, or quarantine. A driver can fence the endpoint and
close its grants to allow reacquisition after these references drain.

Command-mode CSS accepts requests from the IPL CPU. One request per Device
may be in flight or awaiting result
collection. The kernel stages the channel program in a private frame
below 2 GiB. Console, terminal and FCTC payloads use the staging frame.
3390 reads use format-2 IDAWs to reach the DMA binding.

The command-mode backend owns subchannel routing, the completion and
DMA bindings, and quarantined transfers. Its command validator identifies
supported devices, checks any ECKD extent grant, and resolves DMA offsets
against the bound Region. Device capability storage and revocation use the
same object and lineage rules as other kernel capabilities.

R2 names a Device capability in the calls below. Zero all unused arguments.

.. list-table::
   :header-rows: 1
   :widths: 15 21 64

   * - Selector
     - Device right
     - Arguments and successful return values
   * - ``0x180`` device_css_info
     - QUERY
     - R3 returns the set in bits 16–17 and the subchannel number in bits
       0–15. R4 returns the device number. R5 returns the installed, available,
       and operational path masks in bits 16–23, 8–15, and 0–7 respectively.
       These values are captured at discovery.
   * - ``0x181`` device_bind
     - MANAGE
     - R3 names a Port with READ and R4 supplies the badge. There is one
       completion binding per Device.
   * - ``0x182`` device_submit
     - WRITE
     - R3 supplies the logical operation. R4 and R5 supply its optional
       buffer and byte count. R6 is zero. This selector uses the original
       500 ms timeout. Returns a request ticket in R3.
   * - ``0x183`` transfer_query
     - READ
     - R3 supplies the ticket. Returns ``would_block`` while the request is
       active, or consumes the result. For 3270 and FCTC input, R4 and R5
       give the destination in the caller's Space and its capacity. A short
       destination or a copy fault leaves the result available for retry.
   * - ``0x184`` transfer_cancel
     - WRITE
     - R3 supplies the ticket. A request may complete while cancellation
       is in progress. The terminal result identifies the outcome.
   * - ``0x185`` device_fence
     - MANAGE
     - Requests cancellation if a transfer is active and returns
       ``not_quiescent`` until quiescence is proven. Success releases the
       Port and DMA bindings and discards any unclaimed result.
   * - ``0x186`` device_map_dma
     - MANAGE
     - R3 names an initialized Region with WRITE. R4 and R5 give its
       byte offset and length (1–65,535). R6 is direction 1
       (device writes). R3 returns a binding token scoped to the caller's
       CSpace. Descriptors express destination addresses as offsets from
       the start of the binding. One binding per Device is supported.
   * - ``0x187`` device_unmap_dma
     - MANAGE
     - R3 supplies the binding token. Returns ``busy`` while a request
       uses it. Once quiescent, unmapping invalidates the token and releases
       the Region pin.
   * - ``0x188`` device_reset
     - MANAGE
     - R3–R6 are zero. Returns ``busy`` while a request is active. An
       unquarantined Device is unchanged. Returns ``not_quiescent`` while
       recovery is unconfirmed. Success on a quarantined transfer releases
       its command storage and DMA pin, detaches its bindings, and discards
       any uncollected result.
   * - ``0x189`` device_derive_extent
     - DUP
     - R3 is a vacant slot in the current CSpace, R4 the rights for the
       new Device capability, R5 the first linear track, and R6 the
       number of tracks. Success returns the new handle in R3.
       The child inherits the parent's revocation lineage. A scoped
       parent can only derive an extent it contains.
   * - ``0x18A`` device_listen
     - MANAGE
     - Enables unsolicited status delivery for a supported 3270 or FCTC
       Device already identified by SENSE ID. Requires a whole-device capability
       and a Port binding owned by the caller's CSpace.
   * - ``0x18B`` device_events
     - READ
     - Returns and clears the coalesced unsolicited unit status in R3.
       Requires the listener's CSpace. Zero means no status was recorded.
   * - ``0x18C`` device_submit_timed
     - WRITE
     - R3 through R5 have the same meaning as in ``device_submit``. R6
       supplies a nonzero relative transfer timeout in nanoseconds. The
       kernel rejects a duration or resulting deadline outside the monotonic
       clock's range. Returns a request ticket in R3.

A completion sends a Signal with the binding's badge and bit 0 set. The
ticket returned by submit identifies the result even if the Port binding
has since been revoked.

A 3270 or FCTC listener keeps its subchannel route enabled while idle.
Unsolicited unit status sets bit 1 on the bound Signal independently of completion.
Request tickets remain distinct while the interruption parameter stays
constant. Revoking the binding or listen authority schedules route
retirement. When the last receive capability closes, the next service
pass or bind attempt retires the idle listener. Fencing disables the
listener and discards uncollected data.

Cancellation normally uses CANCEL SUBCHANNEL for a queued start. A running
operation drains to ending status. A staged 3270 Read Modified also drains
after cancellation because Hyperion can hold the device lock needed by
CANCEL SUBCHANNEL while it waits for the terminal. The driver's Port wait
has its own deadline. An expired Port wait leaves the ticket and transfer
active. If the submitted transfer timeout expires without ending status
or confirmed cancellation, the kernel reports unknown outcome and quarantines
the staging frame and any DMA Region pin. This also covers Hyperion
configurations that can publish a clear response while a device worker
still owns the request. Late ending status is accepted only for the original
subchannel and interruption parameter. It permits an explicit reset to issue
CLEAR SUBCHANNEL. The kernel waits for the matching clear result and
verifies disablement before releasing resources. The driver must bind a
Port again and obtain a fresh DMA token before submitting another read.
If ending status never arrives, the quarantine retains its resources.
A configuration-only quarantine can be reset once the kernel verifies
that the original subchannel is idle and disabled.

Revoking authority for a transfer or its DMA binding requests cancellation.
The kernel allows at most 500 ms for it to drain and honors an earlier
transfer deadline. If ending status or confirmed cancellation is still
pending, revocation can complete once the kernel moves the transfer and
its pin into quarantine.
Existing CPU mappings may be invalidated independently. A device-write pin
excludes executable mappings of its entire Region and blocks Region
split and merge. An idle, detached Region can be mapped executable again.

Logical operation 1, SENSE ID, takes no buffer. Its result gives the number
of bytes transferred in R3 and the first 16 bytes of the response in R4–R5,
packed in big-endian order and padded with zeros. Operation 2 writes one
EBCDIC console record of 1–256 bytes with automatic carriage return. R4
names the source in the caller's Space and R5 gives its length. A
successful SENSE ID must identify a supported 1052 or 3215 console before
this operation is admitted. The result gives the byte count in R3.

Logical operation 5 submits a 3270 Erase/Write. R4 names a 1–3,072 byte
buffer and R5 gives its length. The buffer starts with the Write Control
Character. The channel command supplies the erase/write opcode.
Operation 6 submits Read Modified with R4 zero and R5 set to a maximum
count within the same range. The kernel stages input in a private frame
and copies the completed bytes during ``transfer_query``. Both operations
require an active listener owned by the caller's CSpace and return the
transferred byte count in R3.

Logical operations 7, 8 and 9 require a successful SENSE ID identifying
control unit ``3088``, model ``1E``, device type ``0000``, and an active
listener installed with ``device_listen``. The caller's CSpace must own
the completion binding. The submitting CSpace owns the ticket through
result collection, including after quarantine. The driver uses
``device_events`` to read peer attention and can retry submission on
``busy`` because no transfer was accepted.

* Operation 7 submits one Read with R4 zero and a channel count of
  1–3,072 bytes in R5. Collect the staged bytes with ``transfer_query``.
  R3 returns the transferred count. A record sent by the peer can exceed
  the channel count and be truncated at that count. The peers must agree
  on the maximum record size. A short collection buffer is retryable.
* Operation 8 submits one Write, taking the source in R4 and a length of
  1–3,072 bytes in R5. The kernel snapshots the source before starting the
  channel command. R3 returns the transferred count.
* Operation 9 selects extended mode with R4 and R5 zero. Userspace
  coordinates mode selection and peer readiness. This control command
  has no payload. On success, R3 contains the channel-reported count and
  R4 and R5 are zero.

FCTC uses the ordinary transfer timeout, quarantine and scoped reset.
After reset, the driver binds a new completion Port, identifies the
endpoint again and re-enables listening. Peer selection, record framing
and retry policy belong to userspace.

Logical operation 3 reads the data field of one 3390 ECKD record into a
DMA binding. Operation 10 reads the key followed immediately by the data.
For both operations R4 points to a 24-byte big-endian descriptor and R5
equals 24. A successful SENSE ID must identify a supported 3390 control-unit
and device pair before either operation is admitted.

.. list-table::
   :header-rows: 1

   * - Byte offset
     - Field
   * - 0
     - 64-bit binding token
   * - 8
     - 64-bit byte offset from the start of the binding
   * - 16
     - 16-bit conventional cylinder (0–32767)
   * - 18
     - 8-bit head (0–14)
   * - 19
     - 8-bit record (1–255)
   * - 20
     - 16-bit byte count (1–65,535)
   * - 22
     - 16 reserved zero bits

Acquisition grants whole-device authority. A derived ECKD
extent counts conventional tracks from zero as ``cylinder * 15 + head``.
Its length must be positive and its exclusive end may be at most 491,520.
The range attaches to the capability and survives ordinary copy and move.
On a scoped capability the kernel allows SENSE ID and ECKD reads within
the extent. Scope violations return ``missing_right`` before a channel
program starts. A scoped capability manages only its own CSpace's
bindings and requests. Device reset requires a whole-device capability.

The nucleus validates the destination against the binding, then builds
DEFINE EXTENT for the requested track with writes inhibited, LOCATE
RECORD, and either READ DATA or READ KEY AND DATA. The single-record
count is a buffer capacity. On success R3 is the number of bytes
transferred and R4–R5 are zero. A short record returns its actual byte
count. If the record exceeds the capacity, the transfer returns the
prefix that fits, with R3 equal to the capacity. For operation 10 the
count includes both fields. The caller supplies the key length when
interpreting the bytes.

Operation 3 returns zero at CKD EOF only when ending status contains
channel end, device end and unit exception, the command address is
immediately after the READ DATA CCW, the full count remains and there
is no channel status or deferred condition. Other abnormal status,
including unit check, returns a device error.

Operation 4 uses the same descriptor with byte 22 holding a count from
1 through 16. Byte 23 remains zero. The read starts at the supplied
record and covers consecutive equal-sized records on that one track.
The final record number must fit in eight bits. The total byte count
must fit in the DMA binding and be at most 65,535 bytes. The kernel
builds one counted LOCATE RECORD and one chained READ DATA CCW per
record, each with its own format-2 IDAW list. Success for operation 4
requires normal ending status, the address after the final CCW, and zero
residual. A failed chain may leave a partial result in the buffer.

The userspace service owns volume policy, layout, and retries. MIDAWs
and transport mode are future work.

Read-only DASD service
----------------------

The root task launches the ``affine-dasd`` ELF in its own Space and CSpace
and assigns it a Budget on the IPL CPU. Its startup registers R2–R6 name
the request Port (READ), the completion Port (READ), the 3390 Device
(READ, WRITE, MANAGE), the initialized DMA Region (WRITE), and the
buffer length. The driver's CSpace reserves slot 4 for the detached
reply while it waits for I/O. The client receives only a send capability
for the request Port and a read-only mapping of the buffer. The supervisor
retains authority to revoke the driver's grants and recover the subchannel.

The userspace protocol in ``affine_uf::dasd`` uses a register Port call.
The request words are operation 1, the packed cylinder/head/record
address, and the byte count. The reply carries the status code, the
transferred byte count on success, and a reserved zero word. Each
session has one client. The next read can overwrite the buffer. The
service waits for CSS completion before replying to a successful read.
Operation 2 requests a multi-record read and packs the record count
into bits 16–23 of the count word, numbered from the least significant
bit. Bits 24–63 are reserved zero.

CSS verification
----------------

``cargo xtask test --css-stress`` runs the Rust driver workload against
a read-only 3390 fixture. It compares direct DMA into the final buffer
with DMA into a scratch buffer followed by a guest CPU copy. Both paths
read the same cached 4 KiB record and use the same completion mechanism.
The reported latency is the median of nine batch means per path. The
timing includes submit, completion and result collection. The reported
rate is serialized record throughput on Hercules.
The chained comparison uses the same two cached 4 KiB records and DMA
addresses for both paths. It measures an 8 KiB pair as two independent
submissions with two completions or one chain with one completion.

The workload first verifies that a delayed DMA read can complete after
the driver's Port wait expires. A second delayed read uses a shorter
transfer timeout and enters quarantine.
It checks the terminal result, retained Pool charge, executable mapping
exclusion and Region ownership at timeout. It repeats the Region
checks after the matching late interrupt and verifies that CSS
sent a single terminal notification. It then resets the Device, checks that
the command charge and DMA pin were released and the old token was invalidated,
and binds again to complete a new DMA read.

The isolated service workload reads the fixture's volume label and a
two-record chain through a Port from a separate client Space and
CSpace. The driver holds a capability for track zero. The workload
checks that duplicate grants preserve the limit, larger extents are
rejected, foreign bindings stay intact, and out-of-extent and
end-of-track reads fail. The CSS stress workload also verifies a
two-record DMA write starting one byte into a Region, with guard bytes
on both sides of the transfer. With ``--css-stress``,
the supervisor kills a replacement driver during a delayed read and
revokes its Device grant while the DMA buffer is still pinned.
The client receives ``server_gone``. Destruction of the driver's CSpace
retires the binding, and the DMA pin survives the matching late interrupt.
The test then resets the Device, starts a fresh driver, and checks that
its client can read again. The normal workload kills an idle driver and
checks that CSpace teardown releases its pin. Both workloads check that
their Pool charges are returned.

zPCI profile
------------

**This profile is outside the PoP.** The z17 PoP text contains no PCI
instruction descriptions. Its authority is Linux (``arch/s390/pci``) and QEMU
(``hw/s390x``), and it is optional. ``[Linux]``

**Z-PCI-1.** PCI functions are discovered by the platform and each becomes a
Device. Function handles, enable and disable, and adapter interrupt
registration use the interfaces Linux uses. ``[Linux]``

**Z-PCI-2.** Per-function DMA address translation is managed with RPCIT and a
kernel-owned translation table. A DMA binding fills table entries for exactly
the Region view (DEV-3) and refreshes translations before returning. Device
access outside the binding therefore faults at the device. ``[Linux]``,
``[Unverified]`` in detail.

**Z-PCI-3.** BAR access uses memory-mapped I/O if the platform provides it
and otherwise kernel-mediated load and store instructions. The facility bit
that signals the first case is not in the PoP list (the PoP marks bits
69 and 153 as IBM-internal) and is OQ-11.

**Z-PCI-4.** zPCI is a profile, not a tier boundary: a machine without it
boots with CSS only.

I/O: channel subsystem and zPCI
===============================

Realizes :doc:`../devices`.

Channel subsystem (CSS)
-----------------------

**Z-IO-1.** The kernel starts I/O with START SUBCHANNEL and an operation
request block (ORB). The channel program is built by the kernel from a logical
descriptor (XFR-5) in kernel memory. Userspace never supplies a channel
command word (CCW) chain. ``[Design]``

**Z-IO-2.** Format-1 CCWs carry a 31-bit data address. ``[PoP]`` Above 2 GiB the
kernel uses indirect data addressing. The format-2 IDAW holds a 64-bit
address, selected by an ORB control, and the modified IDAW (MIDAW) is also
64-bit. ``[PoP]`` The kernel builds the IDAW lists itself, so the previous
design's ban on indirect addressing in the *descriptor schema* costs nothing and
protects nothing. It is dropped. Userspace still cannot supply CCWs or
IDAWs.

**Z-IO-3.** *Naming caution.* The "PCI" flag in a CCW is the
program-controlled-interruption flag. It has nothing to do with the PCI bus.
``[PoP]``

**Z-IO-4.** The kernel emits TIC (transfer in channel) itself where a class
needs it. Search loops used by direct-access devices need it. Class
descriptors (below) express them logically. ``[Design]``

**Z-IO-5.** The ORB key separates descriptor staging from user frames.
It is defense in depth. Storage keys do not separate user frames from each
other. ``[Design]``

Logical descriptor
------------------

A descriptor has a common header (``class``, ``op``, ``flags``, ``count``) and
a class-specific body:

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

Device classes define their own bodies and the kernel program shape that each
produces. The ``Dasd`` class is specified first because its search loops
(SEARCH ID, TIC) decide whether the device works at all. That class
specification is a separate chapter (milestone 6).

Command-mode console ABI
------------------------

The IPL manifest supplies Device capabilities for the I/O subchannels
discovered by STORE SUBCHANNEL. The command-mode console path currently
accepts requests from the IPL CPU. One request per Device may be in flight
or awaiting result collection. The kernel stages the command and its data
in a private frame below 2 GiB and uses a dedicated ORB storage key where
storage keys are installed.

R2 names a Device capability in all calls. Zero all unused arguments.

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
       buffer and byte count. Returns a request ticket in R3.
   * - ``0x183`` transfer_query
     - READ
     - R3 supplies the ticket. Returns ``would_block`` while the request is
       active, or consumes the terminal result. The operation defines the
       successful result words.
   * - ``0x184`` transfer_cancel
     - WRITE
     - R3 supplies the ticket. A request may complete while cancellation
       is in progress. The terminal result identifies the outcome.
   * - ``0x185`` device_fence
     - MANAGE
     - Requests cancellation if a transfer is active and returns
       ``not_quiescent`` until quiescence is proven. Success releases the
       Port binding and discards any unclaimed result.

A completion sends a Signal with the binding's badge and bit 0 set. The
ticket returned by submit identifies the result even if the Port binding
has since been revoked.

Logical operation 1, SENSE ID, takes no buffer. Its result gives the number
of bytes transferred in R3 and the first 16 bytes of the response in R4–R5,
packed in big-endian order and padded with zeros. Operation 2 writes one
EBCDIC console record of 1–256 bytes with automatic carriage return. R4
names the source in the caller's Space and R5 gives its length. A
successful SENSE ID must identify a supported 1052 or 3215 console before
this operation is admitted. The result gives the byte count in R3.

The console path uses a CPU copy into kernel-owned staging. Region DMA
bindings, general CCW chains, MIDAWs, and transport-mode operations are
future parts of the CSS implementation.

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

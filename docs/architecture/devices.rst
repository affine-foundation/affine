Devices
=======

The kernel owns device authority, interrupt routing, and DMA lifetime.
Each hardware binding defines its submission interface and how it
confines device access to authorized memory. In mediated command-mode CSS
the kernel builds the channel program from a logical descriptor. A profile
with hardware-enforced DMA translation can give a userspace driver access
to native queues once the kernel can also revoke access and fence the device.

Binding
-------

``device_query`` (selector ``0x18D``) takes a Device with ``QUERY`` in R2
and zeros in R3 through R6. It returns the guest-visible interface in R3,
a bitmap of submission modes in R4 and zero in R5. Interface 1 is CSS.
Bit 0 advertises the mediated CSS command path. Individual commands still
depend on the device class. The query describes the API the nucleus
offers for that endpoint. Binding-specific queries report hardware
identity and path information.

**DEV-1.** ``device_bind(device, port, badge)`` attaches the device's
interrupts and completions as Signals on a Port (SIG-1). A device has at most
one binding per Port.

**DEV-2.** The root task receives DeviceInventory at IPL. It enumerates
guest-visible endpoints, funds the Device capabilities it acquires, and
decides which driver receives each capability. Acquired endpoints have
one owner in the kernel, with claims retained through I/O fencing.

Select the backend from the endpoint named by the Device capability.
CSS subchannels can run storage and tape, channel-to-channel networking,
queued adapters and console devices at the same time. Native PCI
functions and coupling links can have their own control paths. Each
binding defines its endpoint identity, interrupt routes and fence scope.
When multiple endpoints share a physical adapter or control unit, an
operation with a wider reset scope must account for every affected
endpoint before recovery can release their pins.

DMA
---

**DEV-3.** ``device_map_dma(device, region, off, len, dir)`` returns a
device-visible address and a binding. It is always bounded by the Region view.
A device that cannot be bounded (it can address memory outside the binding) is
rejected for untrusted drivers and ``unsupported`` is returned.

For mediated CSS, a device-visible address is a binding token and a
byte offset. The nucleus resolves it into channel addresses when it
builds the program. A zPCI binding can instead return an address in a
per-function DMA address space.

**DEV-4.** A DMA binding pins its pages. Pinning follows INV-4 for CPU-side
changes and the Transfer rules below for device-side changes.

**DEV-5.** W^X (MEM-7) applies to device-write bindings: a page with a
device-write binding cannot also be executable.

Admit the Device and Region authorities as one operation before exposing
a DMA binding. Transfer admission checks both the submitter's authority
and the DMA binding's authorities at the same revocation barrier.
Accepted work retains its pin through completion or quarantine.

Transfers
---------

For mediated I/O, ``device_submit(device, descriptor)`` copies and
validates a *logical* descriptor, creates a Transfer that retains its DMA
pins, and completes through the bound Port. For native queues, the
hardware binding must keep the backing pinned for the entire interval
in which the adapter can access it.

**XFR-1.** States: ``accepted``, ``running``, then one of the terminal states.
Failure goes through ``fencing`` and may end in ``quarantined``.

**XFR-2.** Terminal results: ``ok``, ``device_error``, ``cancelled``,
``aborted``, ``unknown_outcome``. ``aborted`` means accepted work stopped with
a proven memory-safe fence. It never claims that earlier external effects were
rolled back.

**XFR-3.** A ``quarantined`` Transfer holds its pins until device recovery
verifies quiescence or the machine restarts. The hardware binding defines
which status permits recovery and how the reset is scoped.

**XFR-4.** ``transfer_cancel`` requests cancellation and returns immediately.
The terminal result arrives on the Port.

**XFR-5.** The logical descriptor is validated on a kernel snapshot. Later
changes to the user's copy do not affect an accepted Transfer.

**XFR-6.** ``device_fence`` makes a device quiescent: after it returns ``ok``
no device access to any bound page is possible. If the hardware cannot prove
this, the result is ``not_quiescent`` and the pins stay.

Device classes
--------------

Each class has its own logical descriptor schema, defined in the binding
because the shapes come from hardware. The Standard defines only the common
rules above.

Console
-------

The emergency console is kernel-owned, bounded and polled. Normal consoles are
userspace services.

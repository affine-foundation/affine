Devices
=======

The kernel exposes safe device operations. It builds all hardware command
programs itself. Userspace never submits a raw hardware program.

Binding
-------

**DEV-1.** ``device_bind(device, port, badge)`` attaches the device's
interrupts and completions as Signals on a Port (SIG-1). A device has at most
one binding per Port.

**DEV-2.** A Device capability discovered at boot or hot-plug is delivered to
the root task. Which driver gets it is a root-task decision.

DMA
---

**DEV-3.** ``device_map_dma(device, region, off, len, dir)`` returns a
device-visible address and a binding. It is always bounded by the Region view.
A device that cannot be bounded (it can address memory outside the binding) is
rejected for untrusted drivers and ``unsupported`` is returned.

**DEV-4.** A DMA binding pins its pages. Pinning follows INV-4 for CPU-side
changes and the Transfer rules below for device-side changes.

**DEV-5.** W^X (MEM-7) applies to device-write bindings: a page with a
device-write binding cannot also be executable.

Transfers
---------

``device_submit(device, descriptor)`` copies and validates a *logical*
descriptor, creates a Transfer that pins the pages, and completes through the
bound Port.

**XFR-1.** States: ``accepted``, ``running``, then one of the terminal states.
Failure goes through ``fencing`` and may end in ``quarantined``.

**XFR-2.** Terminal results: ``ok``, ``device_error``, ``cancelled``,
``aborted``, ``unknown_outcome``. ``aborted`` means accepted work stopped with
a proven memory-safe fence. It never claims that earlier external effects were
rolled back.

**XFR-3.** A ``quarantined`` Transfer never releases its pins. The memory is
held until the device is reset or the machine restarts.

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

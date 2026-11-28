Time, budgets, copies and vector state
======================================

CPU timer and budgets
---------------------

Realizes ``TIME-1``, ``BUD-1`` to ``BUD-5``.

**Z-TIME-1.** The CPU timer is a per-CPU decrementing counter. It decrements
only while the CPU is operating, and it raises an external interrupt with
code 1005 (hex) when it goes negative, if the CPU-timer subclass mask in
CR0 bit 53 and the PSW external mask allow it. ``[PoP]``

**Z-TIME-2.** At dispatch the kernel sets the CPU timer to the smaller of the
thread's remaining Budget and the scheduling quantum. At the next kernel
entry it stores the timer and computes consumed time as the difference.
``[Design]``

**Z-TIME-3.** Budget exhaustion is delivered by the CPU-timer interrupt. The
overshoot is bounded by interrupt latency, which ``machine_info`` reports
(BUD-2). The overshoot is debited from the next window.

**Z-TIME-4.** ``[PoP]`` states that the CPU timer may stop under extreme I/O
interference on some models. The effect is that a thread is charged *less* than
the wall time it used. The kernel therefore calls this a CPU-time budget, not
an exact one, and ``machine_info`` reports whether the model documents the
stop condition.

**Z-TIME-5.** The monotonic clock (TIME-1) is derived from the TOD clock. How
steering and clock-synchronization adjustments are handled is OQ-9.

User-memory copies
------------------

**Z-COPY-1.** Kernel access to user memory uses MVCOS (facility 27). The kernel
runs in home-space mode (:doc:`z-entry-boot`), so user memory is not directly
addressable. MVCOS names the user space and key per operand. ``[PoP]``

**Z-COPY-2.** MVCOS moves at most 4096 bytes per execution and sets condition
code 3 if more remains. The kernel routine loops on the length register.
``[PoP]``

**Z-COPY-3.** A specification exception (special operation) is recognized if
DAT is off or, in problem state, if an operand uses home-space mode. If the
storage-key-removal facility is installed, a nonzero key also causes it.
The kernel always runs with DAT on and always uses key 0 for kernel operands,
so these do not occur on correct paths. ``[PoP]``

**Z-COPY-4.** A translation or protection exception inside a copy routine is
caught by a fixup table keyed on the instruction address and returns ``fault``
(ABI-2). ``[Design]``

Vector and floating-point state
-------------------------------

**Z-VEC-1.** The kernel is built for the softfloat target and never uses
floating-point or vector registers for computation. The initial switch
path saves and restores the enabled user floating-point and vector state,
including FPC, at every Thread switch. ``[Design]``

**Z-VEC-2.** The PoP has a *vector-enablement control* in control register 0.
When it is off, a vector instruction in the problem state raises a
data exception. A future lazy switch path MAY use the exception to trap
first use after a switch. ``[PoP]`` for the existence of the
control; the bit number is OQ-10 (the AFP-register control is bit 45;
the vector control is believed to be bit 46, ``[Unverified]``).

**Z-VEC-3.** Only the owning Thread may observe its floating-point and
vector state. A newly created Thread sees initialized registers. The same
guarantee applies to any lazy switch path.

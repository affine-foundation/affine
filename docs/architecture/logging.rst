Logging
=======

This chapter is part of the Standard. It defines the message line, the state
values and their transitions, the catalog, emission, freeform trace lines, and
the host tools. Nothing here depends on a specific console interface. The
kernel's sink writes the console's EBCDIC codepage. The host sees the same text.

Message line
------------

**LOG-1.** A message line has this layout. Fields sit at fixed columns and are
separated by one space. The text field is last and may contain spaces.

.. code-block:: text

   N 26128 11:09:42.56 C000 AFNHLIR006C TIMING FACILITY DAMAGE

.. list-table::
   :header-rows: 1
   :widths: 12 10 22 56

   * - Columns
     - Width
     - Field
     - Format
   * - 1
     - 1
     - State
     - ``I``, ``N``, ``D`` or ``Q`` (LOG-4)
   * - 3-7
     - 5
     - Date
     - ``YYDDD`` (LOG-9)
   * - 9-19
     - 11
     - Time
     - ``HH:MM:SS.hh``, UTC (LOG-10)
   * - 21-24
     - 4
     - CPU
     - ``C`` and three hex digits (LOG-12)
   * - 26-36
     - 11
     - Identifier
     - Message identifier (LOG-15)
   * - 38 onward
     - variable
     - Text
     - Rendered template (LOG-25)

**LOG-2.** Readers take fields by column position. They never split on spaces,
because the text field contains spaces.

**LOG-3.** A field whose value is unknown is written as dashes of the field's
width: state ``-``, date ``-----``, time ``--:--:--.--``, CPU ``C---``,
identifier ``-----------``. Each field is unknown independently of the others.

State
-----

**LOG-4.** There are four states. The letter is the only form that appears in a
line. The names are fixed by this chapter and are not configurable.

.. list-table::
   :header-rows: 1
   :widths: 10 20 70

   * - Letter
     - Name
     - Meaning
   * - ``I``
     - INITIALIZING
     - IPL has not completed.
   * - ``N``
     - NORMAL
     - Running normally.
   * - ``D``
     - DEGRADED
     - Running with a reduced resource or a recoverable fault.
   * - ``Q``
     - QUIESCE
     - Normal execution has stopped (panic or machine-level failure).

**LOG-5.** The state is one global value. It changes only when a message whose
catalog entry sets ``sets_state`` is emitted.

**LOG-6.** These are the only allowed transitions:

.. list-table::
   :header-rows: 1
   :widths: 20 80

   * - Transition
     - Cause
   * - I to N
     - IPL completes.
   * - I to D, N to D
     - A subsystem reports a degraded resource or a recoverable fault, such as
       a recovered machine check.
   * - D to N
     - The subsystem that degraded the system reports that every degraded
       resource is restored. The logger applies the transition. The emitting
       subsystem decides when it is true.
   * - I, N, D to Q
     - Panic or quiesce.

Q is terminal. No transition leaves Q. Any other transition is rejected by
``msg check`` at build time. At run time a rejected transition leaves the state
unchanged and the message is still emitted.

**LOG-7.** A line shows the state after its own message's transition has been
applied. A message that moves the system to D is emitted in D.

**LOG-8.** In Q, the emitting CPU is the only CPU that writes to the sink. Other
CPUs are parked by the panic path before the first Q line is written. Q lines
are written synchronously in emission order (LOG-34). The terminal owner
saves the fatal record before attempting peer stop and console output. If
peer stop cannot be confirmed, it adds the first unconfirmed CPU's address to
the crash record and enters disabled wait with an operator reason code.

**LOG-48.** The crash record has a versioned, fixed-size format. It stores
the terminal diagnostic and available interruption context. The terminal
CPU may collect a bounded stack trace from validated supervisor stack
addresses. Record capture requires no allocation or ordinary lock and
completes before disabled wait. See :doc:`binding/z-diagnostics`.

Date and time
-------------

**LOG-9.** The date is ``YYDDD``: a two-digit year and a three-digit day of
year, 001 to 365, or 366 in a leap year. The year is 2000 plus ``YY``, valid
through 2099.

**LOG-10.** The time is UTC, written ``HH:MM:SS.hh`` in hundredths of a second,
truncated. The kernel never formats local time, because local time needs a
locale and the kernel has none.

**LOG-11.** Date and time come from the TOD clock. If the clock is not set or
not trusted, the record clears its TOD-valid flag and the date and time print as
dashes (LOG-3).

The IPL option ``afn.hal.zarch.clock=host-tod`` permits the nucleus to
interpret unshifted guest TOD as UTC when synchronized STP is unavailable.
Hercules formats its own ``MSG FROM`` headers in the host process's local
timezone and to whole seconds. Run Hercules with ``TZ=UTC`` to display
both clocks in UTC. Keep the guest TOD timezone and epoch at their default
settings for this fallback.

CPU
---

**LOG-12.** The CPU field is ``C`` followed by three hexadecimal digits: the
logical CPU number from ``000`` to ``FFF``. The kernel refuses to boot a
configuration with more than 4096 logical CPUs.

**LOG-13.** The CPU field is dashes when the emitting context has no CPU
identity yet.

Identifier
----------

**LOG-14.** The identifier is 11 characters: package (3 letters), subsystem
(2 letters), class (2 letters), number (3 decimal digits, 000 to 999) and
severity (1 letter). ``AFNHLIR006C`` splits as ``AFN`` (package), ``HL``
(subsystem), ``IR`` (class), ``006`` (number) and ``C`` (severity).

**LOG-15.** The identifier is the stable name of a message. It appears in
source, in logs, in the catalog and in the generated reference. Its parts are
the only things that identify a message.

**LOG-16.** Severity letters are fixed by this chapter:

.. list-table::
   :header-rows: 1
   :widths: 10 20 70

   * - Letter
     - Name
     - Meaning
   * - ``I``
     - Information
     - Normal event, recorded for the record.
   * - ``W``
     - Warning
     - Unexpected, but the system keeps its promises.
   * - ``E``
     - Error
     - A requested operation failed. The subsystem keeps running.
   * - ``C``
     - Critical
     - A protection or resource promise is broken. Follow with a state change
       or an operator action.

Catalog
-------

**LOG-17.** The catalog is one file per class at
``catalog/<PACKAGE>/<SUBSYSTEM>/<CLASS>.toml``. The header of each file must
match its path.

.. code-block:: toml

   # catalog/AFN/HL/IR.toml
   [class]
   package   = "AFN"
   subsystem = "HL"
   class     = "IR"

   [[message]]
   number      = 6
   severity    = "C"
   status      = "active"
   text        = "TIMING FACILITY DAMAGE"
   description = "The CPU timer or TOD clock reported damage. Timing services are withdrawn."
   solution    = "Check the machine's hardware status. Restart the partition after repair."
   hint        = "Often follows a machine check. Look for the MCIC message just before."
   sets_state  = "D"

   [[message]]
   number      = 7
   severity    = "E"
   status      = "active"
   text        = "MACHINE CHECK MCIC={mcic} CPU={cpu}"
   args        = [ { name = "mcic", ty = "u64", fmt = "hex" },
                   { name = "cpu",  ty = "u16", fmt = "hex" } ]
   description = "A machine check was recorded on the CPU named in the line."
   solution    = "Collect the MCIC value and the machine-check save area."

**LOG-18.** Numbers are unique within a class and are never reused. A message is
retired by setting ``status = "retired"``. Its text and description stay in the
catalog, so old logs keep parsing.

**LOG-19.** Severity is part of the identifier. Changing a message's severity
means retiring it and creating a new number.

**LOG-20.** Required fields are ``number``, ``severity``, ``status``, ``text``
and ``description``. ``solution`` is required when severity is ``E`` or ``C``.
``hint`` is optional and short. ``args`` is optional and holds at most four
entries. ``sets_state`` is optional and must be a state letter from LOG-4.

**LOG-21.** A template is at most 60 characters and uses only the characters of
LOG-27.

Namespaces
----------

**LOG-22.** ``catalog/namespaces.toml`` declares every package, subsystem and
class, each with a name. A value that is not declared fails validation.

.. code-block:: toml

   # catalog/namespaces.toml
   [package.AFN]
   name = "Affine Nucleus"

   [subsystem.HL]
   name = "HAL"

   [subsystem.LG]
   name = "Logging"

   [class.IR]
   name = "Interruption"

   [class.MS]
   name = "Logger messages"

   [class.IN]
   name = "Logger initialization"

**LOG-23.** Subsystem ``LG`` belongs to the logging crate. Its messages
(``AFNLGMS001W``, ``AFNLGIN001I``) are ordinary catalog entries. Only the logging
crate may emit them. ``msg check`` rejects any ``log!`` call that names an
``LG`` identifier outside that crate.

Arguments and text
------------------

**LOG-24.** Arguments are unsigned integers, ``u8`` to ``u64``. A message has at
most four. A message has no string argument. User data never reaches a message
line as text.

**LOG-25.** Placeholders in a template are ``{name}`` and must match an entry in
``args`` by name. Rendering replaces each placeholder with its formatted
argument. The build fails if the two disagree.

**LOG-26.** Each argument format is either ``hex`` or ``dec``. ``hex`` is
uppercase and zero-padded to the type's width: ``u8`` 2 digits, ``u16`` 4,
``u32`` 8, ``u64`` 16. ``dec`` has no leading zeros.

**LOG-27.** Template characters are uppercase letters, digits, space and the
punctuation list ``.,-()/=:``. The list is fixed by this chapter. Each of these
characters has the same code point in the EBCDIC pages the kernel's sink uses,
so message text needs no conversion table.

Emission
--------

**LOG-28.** ``log!(ID)`` or ``log!(ID, arg, ...)`` emits one message. The macro
expands to a call on the generated type for ``ID``. The compiler checks the
number and types of the arguments, so a mismatch fails the build.

**LOG-29.** The ``affine-msgs`` crate's ``build.rs`` reads the catalog and writes
generated Rust to ``OUT_DIR``. For each active message it generates a zero-sized
type named by its identifier, an ``Args`` tuple type, the template, and a doc
comment taken from ``description``. Retired messages get no type, so emitting
one does not compile. Generated code is never committed.

**LOG-30.** The emitted record is a fixed 56-byte ``repr(C)`` structure:

.. code-block:: rust

   #[repr(C)]
   pub struct Packet {
       pub tod: u64,        // TOD value; valid only when FLAG_TOD_VALID is set
       pub seq: u64,        // global sequence number
       pub id: u32,         // dense index of the message, generated by build.rs
       pub cpu: u16,        // logical CPU number, or CPU_NONE
       pub state: u8,       // state after the transition (LOG-7)
       pub flags: u8,       // bit 0 TOD_VALID, bit 1 STATE_CHANGED
       pub args: [u64; 4],  // unused slots are zero
   }

The dense index is internal. The textual identifier is the only name host tools
use.

**LOG-31.** Emission follows these steps in order:

1. Apply ``sets_state`` if the message has one and the transition is allowed
   (LOG-6).
2. Take the next value of the global sequence counter.
3. Build the record.
4. If the state is Q, render the line and write it to the sink. Return.
5. If this CPU's message ring exists, push the record into it. If the ring is
   full, increment this CPU's drop counter. Return.
6. Otherwise, before rings exist, render the line and write it to the sink.

**LOG-32.** Records are never allocated. Each CPU has one fixed-size message
ring, created at boot before the root task starts. Its size is a boot parameter
with a documented default. Each ring has one producer, the CPU that owns it, and
one consumer, the logging service. The ring memory is a Region that the service
maps read-only.

**LOG-33.** The kernel raises a Signal when a ring goes from empty to non-empty.
Repeated raises coalesce (SIG-1), so a burst wakes the service once.

**LOG-34.** Logging never fails its caller. A full ring is counted, not
returned. When the service drains a ring with a nonzero drop count, it emits
``AFNLGMS001W`` with the count as its argument. Q lines are never queued and
preserved through the terminal path (LOG-8).

**LOG-35.** Emission is valid in interrupt and machine-check context. It does
not allocate, take an ordinary lock, or do unbounded work (POOL-3, CON-8). It
touches only the sequence counter, the state value and the CPU's own ring.

**LOG-36.** Outside Q, a write to the sink is bounded. A write that exceeds its
bound is abandoned and counted. Inside Q, a write is never abandoned. The other
CPUs are parked, so the sink's own time limit is the only limit, and a sink that
cannot accept a Q line stops the CPU. A silently lost panic line is not allowed.

Trace lines
-----------

Messages need a catalog entry. Debugging does not. ``trace!`` is freeform text
for development, and it is not a message.

**LOG-37.** ``trace!(subsystem, fmt, args...)`` takes an emitting subsystem,
a format string and its arguments. It has no catalog entry, no identifier
and no severity. The IPL option ``afn.sys.logging.trace`` accepts ``all``,
``off``, or a comma-separated list of catalog subsystem codes. An omitted
option leaves tracing off. The macro skips argument evaluation when its
subsystem is disabled.

**LOG-38.** A trace line has this layout, the same as a message line with the
state and the identifier unknown (LOG-3):

.. code-block:: text

   - 26128 11:09:42.56 C000 ----------- text of the trace, free form

``TH`` in the layout is the hundredths of a second, written as ``hh`` in LOG-10.

**LOG-39.** Trace text is formatted into a fixed 120-byte buffer. A longer text is
truncated, and the record's flags say so. Bytes outside printable ASCII are
written as ``?``. This keeps trace text in the sink's codepage without a
conversion table.

**LOG-40.** Trace records use a separate per-CPU trace ring, so tracing cannot
push out a message record. Trace is off in Q. Trace records are not emitted in Q,
because Q lines are the ones that must survive.

Host tools
----------

**LOG-41.** ``cargo xtask msg parse "<line>"`` prints two blocks. The raw block
is decoded from the line alone, using the format rules of this chapter. It never
reads the catalog. The lookup block is then produced by looking up the
identifier, and only by that. If the identifier is not in the catalog, the lookup
block says ``not found``.

For a message line the raw block is:

.. code-block:: text

   [raw]
   State: N (NORMAL)
   Date: Friday, May 8th, 2026 (Day 128)
   Time: 11:09:42.56 UTC
   Cpu: 000
   Package: AFN
   Subsystem: HL
   Class: IR
   Message Number: 006
   Severity: Critical
   Message: TIMING FACILITY DAMAGE
   [lookup]
   Code: AFNHLIR006C
   Class: HL/IR (HAL/Interruption)
   Description: The CPU timer or TOD clock reported damage. Timing services are withdrawn.
   Solution: Check the machine's hardware status. Restart the partition after repair.
   Hint: Often follows a machine check. Look for the MCIC message just before.

**LOG-42.** A field whose value is unknown prints as ``unknown`` in the raw block.
The date line is computed from ``YYDDD``: weekday, month, the day of the month
with its ordinal suffix, the year, and the day of the year. Suffixes follow the
usual rules, so 11, 12 and 13 take ``th``.

**LOG-43.** A trace line is decoded in the raw block as ``Kind: trace``, with its
text shown as written. Its lookup block is ``not applicable``.

**LOG-44.** ``cargo xtask msg lookup <ID>`` prints the lookup block only. It
prints ``not found`` for an identifier not in the catalog. A retired message
prints ``Status: retired``.

**LOG-45.** ``cargo xtask msg digest`` prints the digest of the local catalog. The
kernel writes the same digest at IPL in ``AFNLGIN001I CATALOG DIGEST {digest}``.
``parse`` does not compare the two. A reader who wants to check compares them
by hand.

**LOG-46.** ``cargo xtask msg check`` validates the catalog and reports:

* duplicate or reused numbers (LOG-18),
* values not declared in ``namespaces.toml`` (LOG-22),
* placeholders and ``args`` that disagree (LOG-25),
* characters outside the set of LOG-27,
* a missing ``solution`` on an E or C message (LOG-20),
* a ``sets_state`` that is not an allowed transition (LOG-6),
* a ``log!`` call that names an LG identifier outside the logging crate
  (LOG-23),
* messages that no source file uses (warning).

**LOG-47.** ``cargo xtask msg new <PKG> <SUB> <CLASS>`` allocates the next free
number and writes a prefilled entry. ``cargo xtask msg list`` accepts ``--sub``
and ``--sev`` filters. ``cargo xtask msg docs`` generates the reference chapter
from the catalog.

Edge cases
----------

1. **Clock invalid at IPL.** Date and time print as dashes. The sequence number
   still orders records (LOG-11, LOG-31).
2. **Ring full during a burst.** The drop is counted and reported (LOG-34).
3. **Panic.** The other CPUs are parked and the panicking CPU writes Q lines
   synchronously (LOG-8, LOG-31 step 4).
4. **Sink fails in Q.** The CPU stops. The line is not silently lost (LOG-36).
5. **Transition not allowed.** The state is unchanged and the message is still
   emitted (LOG-6).
6. **Retired message in an old binary.** The retired entry lets the parser decode
   and look up the identifier (LOG-18).
7. **Trace enabled in a subsystem during a burst.** Trace has its own ring, so
   message records are not displaced (LOG-40).
8. **CPU above FFF.** Boot refuses the configuration (LOG-12).

Drawbacks
---------

* Every message needs a catalog entry first. ``msg new`` lowers the cost but does
  not remove it. ``trace!`` is the way around that during development.
* Free-form text is impossible in a message. Strings never leave the kernel as
  arguments.
* Parsing an old log needs the catalog that produced it. The IPL digest line
  shows which catalog that was. Nothing enforces the match.
* The ``affine-msgs`` build depends on ``build.rs`` and on the host parser crate,
  which adds build complexity.
  

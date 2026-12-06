Memory
======

Regions
-------

**MEM-1.** At boot the kernel hands the root task root Regions covering RAM
available for userspace allocation after accounting for boot reservations,
the root image and the kernel bookkeeping reserve. The bootstrap manifest
describes memory already assigned to the root image. A userspace allocator
splits the free Regions with ``region_split``.

**MEM-2.** A Region carries a granule size. The granule is the unit of
mapping, windows and DMA binding for that Region. The set of granule sizes is
defined by the machine (``machine_info``); the binding states which sizes
z/Architecture offers.

**MEM-3.** Regions split and merge only at granule boundaries. A Region is
never partially freed.

**MEM-4.** Each physical page has an *incarnation* counter that advances when
the page changes owner. Futex keys use Region page incarnation plus offset so
a futex on a recycled page cannot be confused with the old one.

Spaces
------

**MEM-5.** ``space_map(space, va, region, off, len, rights)`` creates a
mapping. Translation tables are taken from the Space's Pool charge.
``space_unmap`` and ``space_protect`` modify existing mappings.
Failure from Pool exhaustion is ``out_of_pool`` at syscall time.

**MEM-6.** The kernel MUST NOT require the caller to supply table memory.
Userspace never names a translation level.

**MEM-7.** **W^X.** A physical page MUST NOT be simultaneously writable and
executable through any combination of mappings, windows and device-write
bindings.

On z/Architecture, hardware enforcement of execute permissions requires
instruction-execution protection. When that facility is absent, the
nucleus still enforces DAT write protection, capability rights, and the
exclusion of writable aliases for mappings granted execute rights. Data
and stack mappings can be fetched as instructions in this profile.

**MEM-8.** Mapping a Region needs ``READ``/``WRITE``/``EXEC`` rights on the
Region capability that cover the requested mapping rights.

**MEM-9.** A Region owns its physical backing. Each Space mapping holds a
reference to that backing and to the authorizing lineage. An unmap or Space
teardown drops the reference only after invalidation completes. Backing
remains owned until its other mappings, window and DMA bindings, and
in-flight references have drained. A permission change MUST preserve W^X
across the nucleus direct map as well as user and device aliases.

**MEM-10.** ``space_unmap`` requires ``MANAGE`` on the Space in R2.
R3 holds the virtual base, R4 holds the byte length, and R5 and R6 must be
zero. A zero length selects the single-mapping form. Both the base and
the nonzero length must be aligned to the base page size. If the end
overflows or the range falls outside the Space's translation root, the
call returns ``invalid_address`` before changing any mapping.

The range form removes Region-backed mappings only and skips holes and
nucleus-owned mappings. It returns the number of removed mappings in R3
and zeros in R4 and R5. Each removal becomes visible after its
invalidation completes. The Thread's control page already has room for
the cursor, so admitting the range requires no new Pool charge. The
calling Thread retains its cursor across
preemption, budget replenishment and stop/resume. It resolves the same
generation-checked Space handle before each batch. Moving or closing that
handle between batches ends the call with ``invalid_handle``.
If another CPU owns the Space edit lock, scheduled unmap yields and retries
with the same cursor on a later dispatch. This also applies to the
single-mapping removal and its separate reclamation step.

Killing the Thread discards the cursor and leaves completed removals in
effect. The kernel performs the usual capability teardown for a private
execution domain. For a surviving Space, a holder with ``MANAGE`` can submit
the range again. With the range held stable against new mappings, the new
call removes and counts the remaining mappings. An empty table left by a
completed leaf removal remains attached and charged to the Space. A later
range unmap covering the table can reclaim it, or Space teardown can release
it. Single-mapping unmap also separates leaf removal from empty-table
reclamation. Once the leaf removal commits, a later handle change may
skip the reclamation step and the single-mapping call still succeeds.

Invalidation contract
---------------------

Changing a mapping can leave stale translations in CPUs. The Standard
expresses this as a contract.

**INV-1.** The kernel invalidates a translation by calling an *invalidation*
with a virtual-address range (or whole space), and a set of CPUs that may hold
the translation.

**INV-2.** When an invalidation *completes*, no CPU in the set can perform any
access using the old translation, including accesses through windows.

**INV-3.** Making an invalid translation valid requires no invalidation.

**INV-4.** A physical page MUST NOT be reused, reassigned to another Region or
returned to userspace until every invalidation that covered it has completed.

**INV-5.** An invalidation is *scoped* by its CPU set. A binding SHOULD make
the cost proportional to the set. In particular, a Space whose CPU set is one
CPU SHOULD NOT cause cross-CPU communication.

**INV-6.** The kernel tracks, per Space and per Thread, the set of CPUs that
may hold translations (the *history mask*). The mask only grows during
a run and shrinks when an invalidation covering the whole set completes.

**INV-7.** Map and protect operations MUST NOT stop every thread of the Space.
Remote CPU activity is limited to the reasons listed in SMP-3
(:doc:`scheduling`).

Page-fault handling
-------------------

Demand faults go to the fault Port of the faulting thread as a call
(:doc:`faults-boot`). Filling an unmapped page follows INV-3. For
copy-on-write, the pager handles a write-protection fault by copying the
data to privately owned backing and replacing the faulting thread's
Space mapping with ``space_replace``. The caller provides the expected old
Region incarnation to avoid overwriting a mapping another handler has already
replaced. The old Region stays pinned until invalidation completes. The pager
can also restore write access when the backing is already
exclusive and the rights allow it. Replacing or changing a valid mapping
follows INV-2 and INV-5.

Device-visible memory
---------------------

DMA bindings pin pages. A pinned page cannot be unmapped from the *device*
until the Transfer using it reaches a terminal state (:doc:`devices`). Pinning
does not block CPU-side invalidation. The two sides are independent.

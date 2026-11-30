# Affine Current State

Updated 2026-11-22. This file records source state and verification evidence. It does not claim architectural completion from a successful package or IPL.

## Project structure

Independent crates (no root Cargo workspace; `cargo xtask` is an alias in `.cargo/config.toml`):
- `abi/` - Stable loader/kernel ABI
- `messages/` - `no_std` message catalog crate. TOML in `messages/catalog/`; `build.rs` generates the IDs. Used by `abi` and `nucleus`
- `nucleus/` - Freestanding z/Architecture microkernel
- `tools/msg-catalog/` - Catalog generator library (used by `messages/build.rs` and xtask)
- `xtask/` - Build automation
- `deps/affine-tools/zxfl/` - IPL loader (separate C project)

## Execution checkpoint

- ZXFL v4 transfers control to the Rust nucleus with five-level DAT enabled. It preserves ELF `PT_LOAD` permissions across the identity and higher-half aliases, uses 4 KiB leaves around the kernel image and 1 MiB EDAT leaves elsewhere, and rejects writable-executable segments and overlapping load pages. When IEP is absent, ZXFL reports that W^X cannot be enforced.
- `abi/src/protocol.rs` defines the shared protocol. Its CPU map is fixed at 768 entries for the loader ABI. `CONFIG_NR_CPUS` remains a separate kernel configuration.
- `nucleus/src/hal/zarch/init/entry.rs` is the assembly-facing Rust entry. `start.rs` validates the IPL protocol, memory map, facility list and initial control-register state. Each typed error implements `affine_messages::Diagnostic` in its owning module. Nested errors delegate to the inner error. IPL passes a terminal diagnostic to the panic path, which first attempts to stop the other CPUs.
- HAL reserves AP lowcores and stacks and hands the IPL ledger, validated ZXFL protocol, DAT and BSP state to `sys::execution::start()`. That entry validates a staged `ZXF.INIT` ELF, reserves its final Region, copies initialized bytes and zeros the remaining load pages. It divides the remaining pages between the bitmap frame allocator and free root Regions. With explicit development execution and IEP, it builds the root Space, CSpace and Thread and queues the Thread on the BSP. The default release IPL waits for external calls.
- `log!(ID)`, `log!(ID, args...)` and `log!(error)` are the one logging entry point. Argument-less IDs are `Record` constants, IDs with arguments are typed functions, and both carry the generated Rustdoc. The `afn.sys.logging.trace` parmfile option controls freeform debugging by subsystem. The checked-in parmfile enables all trace categories.
- The DIAG 8 console writes fixed-column messages and traces synchronously.
- Facility discovery returns a value to the IPL initializer. There is no global `spin::Once` or `spin` crate dependency in the nucleus.

## Verification

- `cargo xtask build --only nucleus` and `cargo xtask msg check` succeed. Compile checks reject unknown or retired IDs and wrong argument types or counts.
- `cargo xtask package` succeeds, and ABI host tests pass (15 tests).
- `cargo xtask test` built and packaged the RX-only root test as `ZXF.INIT`. On 4 and 256 Hercules CPUs, suite 13 dispatched that ELF on the BSP, exercised Region, Space, CSpace and Pool calls, and checked exit status and quota recovery. Suite 12 independently verifies priority, Thread switching, register restoration, Budget exhaustion and replenishment, user faults and exit teardown. Normal root dispatch with a writable stack remains unverified.
- `cargo xtask test --root-image ELF` validates caller-supplied staging and checks initialized bytes and zero fill. The 16 MiB ELF spanning 342 DASD tracks completed the staging checks. An ELF truncated inside `PT_LOAD` reached `AFNSYEX003E` before backing initialization.
- The default debug package reached `AFNHLIN003I` under Hercules with host TOD timestamps and the HAL trace enabled by `affine.parm`. Separate IPLs verified that omitting the option or selecting `off` suppresses traces, `HL` enables the HAL trace, and `MM,SY` excludes it. Invalid, missing and duplicate values emit `AFNSYLG001W` and disable traces. Catalog messages still appeared in each case.
- `cargo xtask test --cpus 4` builds a freestanding IPL test image and boots it through ZXFL on four Hercules CPUs. The DAT suite checks both loader aliases, all five table indices, 4 KiB and 1 MiB mappings, write protection, IPTE invalidation, stale-translation removal, executable-alias sealing and reopening, and frame reuse. The 2 GiB region leaf is checked by encoding only because the default fixture has no aligned 2 GiB extent. Hercules does not provide IEP, so this run verifies the no-IEP policy path, not hardware-enforced NX behavior. A fault-injected handoff that reclassified the live DAT pool as usable previously reached the expected diagnostic and disabled wait. The packaged loader booted with 16 MiB, including with EDAT-1 disabled, and rejected a 2 MiB configuration with no room for the pool.
- The packaged nucleus reported 1/1, 2/2 and 256/256 CPUs online on Hercules. A separate IPL from CPU address `0001` brought both CPUs online and logged under logical CPU `001`. Dropping the AP's startup acknowledgment made the BSP stop that AP and continue with 1/2 online. Injected program interruptions on the BSP and on a starting AP each stopped the peer, recorded the interruption ID and old PSW address, and reached terminal wait.
- The opt-in ALB purge self-test ran on Hercules with one, two and 256 CPUs. The two-CPU processor trace showed one external call for startup and one for the pair of purge requests. Both requests were acknowledged. Dropping the mailbox acknowledgment produced `AFNHLCP061E` and terminal failure.
- The IPL suite forces a pending waiter and a late-linking queue successor, then checks mutual exclusion, nested lock counts and IRQ-mask restoration. It passed with four, 32 and 256 Hercules CPUs. A disposable image with a z196-built loader passed with STFLE facility 49 disabled. Unsupported DIAG fault injection exercised recovery for both yield instructions. A separate program fault reached terminal diagnostics. Earlier target compile checks rejected equal and descending ranks, locks in interrupt context, and purge waits inside a lock scope.
- The four-CPU IPL suite checks all GPRs and the PSW condition code across external-call and program-interruption return. It also checks all access registers across the external call and all vector registers and FPC across a program interruption when the CPU enables them.
- The IPL suite loads a problem-state PSW in an owned primary DAT space, executes `time_now` through SVC 0 from an initialized Region page, and checks the return registers and time against kernel readings. It also checks an unknown selector with high bits set and a nonzero SVC immediate. All eleven suites passed on 4 and 256 Hercules CPUs, and the separately packaged 256-CPU release IPL reached `AFNHLIN003I`.
- The Pool suite checks failed delegation, partially allocated DAT branch rollback, pruning, deferred quota return and a merge racing Space creation on an AP. The DAT suite checks two Spaces sharing initialized backing, rejects conflicting write and execute permissions, and verifies that the last executable detach restores the direct map and releases any split table. ZXFL uses 4 KiB real-address leaves for both aliases of the lowcore segment so address zero applies the current CPU's prefix on hardware.
- The boot-memory and frame allocation tests cover fragmented reserves, failed reservations, separation from AP stacks and lowcores, concurrent frame allocation and charge recovery. With 4 GiB and 256 CPUs, the default release reserved 64 MiB. A 16 MiB fixture with four CPUs accepted a 2 MiB override and rejected a 16 MiB override and a zero value with the expected IPL diagnostics.
- A Hercules fixture forced peer stop to remain unconfirmed. CPU 0 entered disabled wait with PSW address `0xAF0002`, and the storage dump recovered the fatal, stop-failure and original diagnostics from lowcore. An injected terminal console fault also preserved the saved diagnostics.
- Rustdoc generated the message pages with console text, argument types and formats, and operator guidance.

## Implemented foundations

- `hal/zarch/cpu/lowcore.rs` defines the full 8 KiB `Lowcore` from the ZXFoundation `zlowcore` table. A `const` assertion pins its size, alignment and every field offset. Accessors use volatile raw-pointer access. `percpu_ptr` (0x400) holds the executing CPU's `PerCpu` address, and zero means unbound. AP restart passes the logical ID through `cpu_id` (928). IPL installs lowcore interruption vectors and dedicated external and emergency stacks.

- ABI address types, checked HHDM translations, ZXFL v4 protocol layout and structural validation.
- z/Architecture PSW, control-register, facility, DIAG and interrupt-mask wrappers.
- IPL entry assembly, loader handoff validation and the emergency DIAG 8 console path.
- External, program, I/O and SVC entry share an interrupt frame containing the old PSW, GPRs and access registers. External calls, registered program fixups and `time_now` return through the saved frame. The same-thread return path leaves FP, vector and control registers in place.
- `nucleus/src/mm/boot.rs` cross-checks the ZXFL v4 memory map against live IPL storage. Its extent allocator hands out aligned, contiguous pages with an exclusive address ceiling and carries the free and owned lists forward. ZXFL tests the selected DAT pool pages for writability and reserves the pool before initializing it.
- `nucleus/src/hal/zarch/cpu/dat.rs` defines native region-first, region-second, region-third, segment and page table formats, IPTE, IDTE and CSPG operands, and ASCE clearing. `nucleus/src/mm/dat.rs` owns address-space roots, table pages and backing leases. It uses IPTE and selective IDTE to detach entries, CSPG to replace live direct-map entries and as a fallback for private tables, and IDTE clearing-by-ASCE for Space teardown. Address and permission errors have `MM/DT` catalog records.
- `nucleus/src/mm/pool.rs` exposes split, merge, duplicate, close and usage operations. One lock commits frame allocation and quota accounting. The parent pays for one descriptor page until the last reference to the child and its outstanding charges have drained. The Space's Pool pays for its private DAT tables. The root Pool pays for temporary direct-map tables, which are returned when the segment can use its original leaf again.
- CSpace stores generation-checked handles in a Pool-backed paged array from `libk`. Growth preserves existing slots and retires exhausted generations permanently. IPL tests exercise moves within and between CSpaces, directory rollback on quota failure, and frame return on teardown.
- CPU discovery walks the 16-bit hardware address space and uses the 768-entry v4 limit for the number of records. The nucleus checks uniqueness. `CpuInventory` under `hal/zarch/cpu` owns the validated hardware addresses and CPU lifecycle in one permanent table. APs publish their own online state after acknowledging an external call. STSI topology hints in v4 remain loader metadata.
- The z/Architecture CPU HAL provides checked STCK, STCKF and STCKE samples, a PTFF-QPT elapsed clock with a nucleus IPL epoch, and UNIX time conversion for synchronized STP snapshots or operator-selected host TOD. Hercules IPL verified elapsed time during a backward TOD step, UTC conversion with a synthetic synchronized block, and fixed-column dates and times in the host-TOD logging path.
- Timing conditions and failures use `HL/TM`, CPU and SIGP failures use `HL/CP`, and STFLE uses `HL/SF`. The catalog retains the original initialization IDs as retired entries.
- The typed SIGP binding validates Set Prefix addresses, decodes condition codes and status, and bounds busy retries by attempt count. A two-CPU Hercules fixture verified Sense on stopped and absent CPUs and Set Prefix on a stopped CPU.
- `hal/zarch/cpu/ipi.rs` implements local PALB and coalesced remote purge requests against the online inventory. Requesters acquire a completion generation after the target executes PALB. The boot self-test covers delivery and acknowledgment. The window unbind sequence still needs a runtime caller and end-to-end verification under WIN-6 and WIN-12.
- `nucleus/src/sync/qspinlock.rs` provides ranked scopes with IRQ save and restore, a compact lock word, and one stable queue node per CPU. The bitmap frame allocator uses the lock. Slow paths use NIAI when facility 49 is present and offer DIAG 44 or 9C yields on supported systems. Interrupt dispatch uses `IrqContext`. A purge wait requires an unlocked `KernelContext` and external interruptions enabled.
- `abi::StatusCode` for syscall-visible status values. Address, protocol, facility and IPL operations use typed Rust errors.

## Missing foundations

- Raw STSI topology delivery to the root task and runtime CPU lifecycle beyond IPL startup and terminal stop.
- Scheduling still needs a measured timer overshoot bound, AP dispatch, remote wakeups, and public Thread and Budget object operations. Timing support still needs clock-source validation across APs. Hercules provides host-backed TOD. The synchronized STP path still needs real-hardware validation and support for active primary-reference-time correction.
- Object SVC calls use the active CSpace to create and query Pool-backed
  Spaces and CSpaces, grow CSpaces, delegate and merge Pools, and move,
  close or drop handles. CSpace descriptors contain an intrusive link
  for iterative teardown. The IPL fixture exercises the calls from problem state
  through SVC 0.
- I/O dispatch, recoverable machine checks, user fault Ports, reschedule IPIs, capability lineage, the full root capability manifest and a root service executable.
- Shared runtime address-space activation, per-address-space active CPU sets and scoped remote shootdown acknowledgments. Current DAT mutation uses synchronous architectural broadcast invalidation.
- Per-CPU message and trace rings, logging service notification and SMP-safe output. The current synchronous sink renders UTC date and time from an IPL-selected clock source. Queued logging still needs to preserve event-time clock corrections across rendering.
- Shared runtime objects still need concrete lock consumers. Qspinlock latency on shared LPAR hardware remains unmeasured.


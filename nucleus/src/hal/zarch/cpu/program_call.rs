// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

//! Thread-owned z/Architecture stacking PROGRAM CALL state.

use super::{
    ctlreg::{Asce, Cr1, Cr3, Cr4, Cr5, Cr7, Cr8, Cr14, Cr15},
    facility::Facility,
};
use crate::{
    mm::{
        boot::PAGE_SIZE,
        dat::{AddressSpace, LinkageRoot, SpaceRef},
        frames::FrameRun,
        hhdm::KERNEL_VIRTUAL_OFFSET,
        pool::Pool,
    },
    sync::KernelContext,
};
use affine_uf::{
    address::{PhysAddr, VirtAddr},
    status::StatusCode,
};
use core::{
    mem::offset_of,
    ptr::{self, NonNull},
};

const CALLER_ASN: u16 = 1;
const CALLEE_ASN: u16 = 2;
pub(crate) const CALLER_INSTANCE: u32 = 1;
const CALLEE_INSTANCE: u32 = 2;
const KEY_ZERO: u16 = 0x8000;
const INVALID: u32 = 1 << 31;
const SUBSYSTEM_LINKAGE: u32 = 1 << 31;
const STACKING_64_BIT: u32 = 0xc000_0000;
#[cfg(feature = "ipl-tests")]
const BASIC_64_BIT: u32 = 0x4000_0000;
const REPLACE_KEY_MASK: u32 = 1 << 27;
const SECONDARY_IS_CALLEE: u32 = 1 << 24;
const ENTRY_PROBLEM_STATE: u64 = 1;
const HEADER: u8 = 9;
const TRAILER: u8 = 10;
const STATE_BYTES: usize = 296;
const ASN_SECOND_ENTRIES: usize = 64;

#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct AddressSpaceEntry {
    authority: u32,
    authorization_index: u32,
    asce: u64,
    primary_access_list: u64,
    linkage: u32,
    reserved: [u32; 4],
    instance: u32,
    reserved_tail: [u32; 4],
}

impl AddressSpaceEntry {
    const INVALID: Self = Self {
        authority: INVALID,
        authorization_index: 0,
        asce: 0,
        primary_access_list: 0,
        linkage: 0,
        reserved: [0; 4],
        instance: 0,
        reserved_tail: [0; 4],
    };

    fn new(asce: Asce, linkage: u32, access_list: u32, authority: u32, instance: u32) -> Self {
        Self {
            authority,
            authorization_index: 0,
            asce: asce.into_bits(),
            primary_access_list: u64::from(access_list) << 32,
            linkage,
            reserved: [0; 4],
            instance,
            reserved_tail: [0; 4],
        }
    }
}

type AsnSecondTable = [AddressSpaceEntry; ASN_SECOND_ENTRIES];

#[repr(C, align(256))]
struct LinkageFirst([u32; 64]);

#[repr(C, align(256))]
struct LinkageSecond([u64; 32]);

#[repr(C)]
#[derive(Clone, Copy)]
struct Entry {
    address: u64,
    authorization_and_asn: u32,
    entry_key_mask: u32,
    controls: u32,
    aste_origin: u32,
    parameter: u64,
}

impl Entry {
    const DENIED: Self = Self {
        address: 0,
        authorization_and_asn: 0,
        entry_key_mask: 0,
        controls: STACKING_64_BIT,
        aste_origin: 0,
        parameter: 0,
    };
}

// ETL zero authorizes a 128-byte table. Each unused entry has a zero AKM.
#[repr(C, align(128))]
struct EntryTable([Entry; 4]);

#[repr(C, align(128))]
struct PrimaryAccessList([[u32; 4]; 8]);

#[repr(C)]
struct Descriptor {
    kind: u8,
    section: u8,
    free: u16,
    next: u16,
    reserved: u16,
}

#[repr(C, align(8))]
struct LinkageStack {
    backward: u64,
    header: Descriptor,
    state: [u8; STATE_BYTES],
    forward: u64,
    trailer: Descriptor,
}

#[repr(C)]
struct Tables {
    first: LinkageFirst,
    second: LinkageSecond,
    entry: EntryTable,
    authority: u32,
    #[cfg(feature = "ipl-tests")]
    return_authority: u32,
    #[cfg(feature = "ipl-tests")]
    return_linkage: LinkageFirst,
    access_list: PrimaryAccessList,
    stack: LinkageStack,
}

const _: () = {
    assert!(size_of::<AddressSpaceEntry>() == 64);
    assert!(size_of::<AsnSecondTable>() == PAGE_SIZE as usize);
    assert!(offset_of!(AddressSpaceEntry, primary_access_list) == 16);
    assert!(offset_of!(AddressSpaceEntry, linkage) == 24);
    assert!(offset_of!(AddressSpaceEntry, instance) == 44);
    assert!(size_of::<Entry>() == 32);
    assert!(offset_of!(Entry, parameter) == 24);
    assert!(size_of::<Descriptor>() == 8);
    assert!(size_of::<Storage<'_, '_>>() <= PAGE_SIZE as usize);
    assert!(align_of::<Storage<'_, '_>>() <= PAGE_SIZE as usize);
    assert!(offset_of!(Storage<'_, '_>, hardware) == 0);
};

#[derive(Clone, Copy)]
struct Registers {
    primary: Cr1,
    key_mask_and_secondary_asn: Cr3,
    primary_asn_and_instance: Cr4,
    primary_aste: Cr5,
    secondary: Cr7,
    extended_authorization: Cr8,
    stack: Cr15,
}

impl Registers {
    unsafe fn read() -> Self {
        unsafe {
            Self {
                primary: Cr1::read(),
                key_mask_and_secondary_asn: Cr3::read(),
                primary_asn_and_instance: Cr4::read(),
                primary_aste: Cr5::read(),
                secondary: Cr7::read(),
                extended_authorization: Cr8::read(),
                stack: Cr15::read(),
            }
        }
    }

    unsafe fn write(self) {
        unsafe {
            self.primary.write();
            self.key_mask_and_secondary_asn.write();
            self.primary_asn_and_instance.write();
            self.primary_aste.write();
            self.secondary.write();
            self.extended_authorization.write();
            self.stack.write();
        }
    }
}

#[repr(C)]
struct Storage<'a, 'ipl> {
    hardware: Tables,
    first: FrameRun<'a, 'ipl>,
    second: FrameRun<'a, 'ipl>,
    tables: FrameRun<'a, 'ipl>,
    caller: LinkageRoot<'a, 'ipl>,
    callee: LinkageRoot<'a, 'ipl>,
    registers: Registers,
}

/// An unpublished, single-entry linkage table and one private linkage stack.
/// The scheduler retains both address-space roots while this is live.
#[must_use = "release the linkage frames in kernel context"]
pub(crate) struct ProgramCall<'a, 'ipl>(NonNull<Storage<'a, 'ipl>>);

#[derive(Clone, Copy)]
enum CallType {
    Stacking,
    #[cfg(feature = "ipl-tests")]
    Basic,
}

// The Thread owner is the only accessor. Context switch restores the CPU
// registers before Thread ownership can transfer.
unsafe impl Send for ProgramCall<'_, '_> {}

impl<'a, 'ipl> ProgramCall<'a, 'ipl> {
    pub fn allocate(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        caller: &SpaceRef<'a, 'ipl>,
        callee: &SpaceRef<'a, 'ipl>,
        entry: VirtAddr,
    ) -> Result<Self, StatusCode> {
        Self::allocate_for(context, pool, caller, callee, entry, CallType::Stacking)
    }

    #[cfg(feature = "ipl-tests")]
    pub(crate) fn allocate_basic(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        caller: &SpaceRef<'a, 'ipl>,
        callee: &SpaceRef<'a, 'ipl>,
        entry: VirtAddr,
    ) -> Result<Self, StatusCode> {
        Self::allocate_for(context, pool, caller, callee, entry, CallType::Basic)
    }

    fn allocate_for(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        caller: &SpaceRef<'a, 'ipl>,
        callee: &SpaceRef<'a, 'ipl>,
        entry: VirtAddr,
        call: CallType,
    ) -> Result<Self, StatusCode> {
        if !context.cpu().facilities.has(Facility::AsnLxReuse) {
            return Err(StatusCode::UNSUPPORTED);
        }
        if ptr::eq(caller.get(), callee.get()) {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        if entry.get() >= KERNEL_VIRTUAL_OFFSET
            || !entry.get().is_multiple_of(2)
            || !callee
                .get()
                .mapping(context, entry)
                .is_some_and(|mapping| mapping.executable)
        {
            return Err(StatusCode::INVALID_ADDRESS);
        }
        let below = PhysAddr::new(1 << 31);
        let first = pool.allocate_page_below(context, below)?;
        let second = match pool.allocate_page_below(context, below) {
            Ok(second) => second,
            Err(error) => {
                unsafe { first.release(context) };
                return Err(error.into());
            }
        };
        let tables = match pool.allocate_page_below(context, below) {
            Ok(tables) => tables,
            Err(error) => {
                unsafe {
                    second.release(context);
                    first.release(context);
                }
                return Err(error.into());
            }
        };
        let roots = (|| {
            let caller = caller.pin_linkage(context)?;
            match callee.pin_linkage(context) {
                Ok(callee) => Ok((caller, callee)),
                Err(error) => {
                    caller.release(context);
                    Err(error)
                }
            }
        })();
        let (caller, callee) = match roots {
            Ok(roots) => roots,
            Err(error) => {
                unsafe {
                    tables.release(context);
                    second.release(context);
                    first.release(context);
                }
                return Err(error.into());
            }
        };
        let caller_asce = caller.get().asce();
        let callee_asce = callee.get().asce();
        let real = tables.physical().start().get() as u32;
        let addr = |offset: usize| real + offset as u32;
        let second_origin = second.physical().start().get() as u32;
        let aste = |asn| second_origin + u32::from(asn) * size_of::<AddressSpaceEntry>() as u32;
        let caller_origin = aste(CALLER_ASN);
        let callee_origin = aste(CALLEE_ASN);
        let access_list = addr(offset_of!(Tables, access_list));
        let authority = addr(offset_of!(Tables, authority));
        let (caller_authority, callee_linkage, entry_key_mask, controls) = match call {
            CallType::Stacking => (
                authority,
                0,
                u32::from(KEY_ZERO) << 16,
                STACKING_64_BIT | REPLACE_KEY_MASK | SECONDARY_IS_CALLEE,
            ),
            #[cfg(feature = "ipl-tests")]
            CallType::Basic => (
                addr(offset_of!(Tables, return_authority)),
                SUBSYSTEM_LINKAGE | addr(offset_of!(Tables, return_linkage)),
                0,
                BASIC_64_BIT,
            ),
        };
        let first_words = first.virtual_range().start().get() as *mut u32;
        let asn_entries = second.virtual_range().start().get() as *mut AddressSpaceEntry;
        let storage = tables.virtual_range().start().get() as *mut Storage<'a, 'ipl>;
        let table = storage.cast::<Tables>();
        // Every ASN index has allocated table storage. Unused slots start
        // invalid, and the authority table grants no secondary translation.
        unsafe {
            for index in 0..PAGE_SIZE as usize / size_of::<u32>() {
                first_words.add(index).write(INVALID);
            }
            for index in 0..ASN_SECOND_ENTRIES {
                asn_entries.add(index).write(AddressSpaceEntry::INVALID);
            }
            asn_entries
                .add(usize::from(CALLER_ASN))
                .write(AddressSpaceEntry::new(
                    caller_asce,
                    SUBSYSTEM_LINKAGE | addr(offset_of!(Tables, first)),
                    access_list,
                    caller_authority,
                    CALLER_INSTANCE,
                ));
            asn_entries
                .add(usize::from(CALLEE_ASN))
                .write(AddressSpaceEntry::new(
                    callee_asce,
                    callee_linkage,
                    access_list,
                    authority,
                    CALLEE_INSTANCE,
                ));
            first_words.write(second_origin);
            ptr::addr_of_mut!((*table).authority).write(0);
            #[cfg(feature = "ipl-tests")]
            {
                // PTI from the benchmark callee may return to the caller.
                // Its linkage table denies every PROGRAM CALL.
                ptr::addr_of_mut!((*table).return_authority).write(0x8000_0000);
                ptr::addr_of_mut!((*table).return_linkage).write(LinkageFirst([INVALID; 64]));
            }
            ptr::addr_of_mut!((*table).access_list)
                .write(PrimaryAccessList([[INVALID, 0, 0, 0]; 8]));
            let mut first_entries = [INVALID; 64];
            first_entries[0] = addr(offset_of!(Tables, second));
            ptr::addr_of_mut!((*table).first).write(LinkageFirst(first_entries));
            let mut linkage_second = [u64::from(INVALID) << 32; 32];
            linkage_second[0] = u64::from(addr(offset_of!(Tables, entry))) << 32;
            ptr::addr_of_mut!((*table).second).write(LinkageSecond(linkage_second));
            let mut entry_table = [Entry::DENIED; 4];
            entry_table[0] = Entry {
                address: entry.get() | ENTRY_PROBLEM_STATE,
                authorization_and_asn: (u32::from(KEY_ZERO) << 16) | u32::from(CALLEE_ASN),
                entry_key_mask,
                controls,
                aste_origin: callee_origin,
                parameter: 0,
            };
            ptr::addr_of_mut!((*table).entry).write(EntryTable(entry_table));
            ptr::addr_of_mut!((*table).stack).write(LinkageStack {
                backward: 0,
                header: Descriptor {
                    kind: HEADER,
                    section: 0,
                    free: STATE_BYTES as u16,
                    next: 0,
                    reserved: 0,
                },
                state: [0; STATE_BYTES],
                forward: 0,
                trailer: Descriptor {
                    kind: TRAILER,
                    section: 0,
                    free: 0,
                    next: 0,
                    reserved: 0,
                },
            });
        }
        let stack = table.addr() + offset_of!(Tables, stack) + offset_of!(LinkageStack, header);
        let registers = Registers {
            primary: Cr1::from(caller_asce),
            key_mask_and_secondary_asn: Cr3::new()
                .with_psw_key_mask(KEY_ZERO)
                .with_secondary_asn(CALLER_ASN)
                .with_secondary_asn_instance_num(CALLER_INSTANCE),
            primary_asn_and_instance: Cr4::new()
                .with_primary_asn(CALLER_ASN)
                .with_primary_asn_instance_num(CALLER_INSTANCE),
            primary_aste: Cr5::from_bits(u64::from(caller_origin)),
            secondary: Cr7::from(caller_asce),
            extended_authorization: Cr8::new(),
            stack: Cr15::from_bits(stack as u64),
        };
        unsafe {
            (&raw mut (*storage).first).write(first);
            (&raw mut (*storage).second).write(second);
            (&raw mut (*storage).tables).write(tables);
            (&raw mut (*storage).caller).write(caller);
            (&raw mut (*storage).callee).write(callee);
            (&raw mut (*storage).registers).write(registers);
            Ok(Self(NonNull::new_unchecked(storage)))
        }
    }

    pub fn in_callee(&self) -> bool {
        let registers = unsafe { (&raw const (*self.0.as_ptr()).registers).read() };
        registers.primary_asn_and_instance.primary_asn() == CALLEE_ASN
    }

    pub fn callee(&self) -> &AddressSpace<'a, 'ipl> {
        // This storage owns the Space reference for the lifetime of the call.
        unsafe { (*self.0.as_ptr()).callee.get() }
    }

    #[cfg(feature = "ipl-tests")]
    pub(crate) fn returned_to(&self, caller: &AddressSpace<'a, 'ipl>) -> bool {
        let storage = self.0.as_ptr();
        let registers = unsafe { (&raw const (*storage).registers).read() };
        let header = unsafe { (&raw const (*storage).hardware.stack.header).addr() };
        registers.primary.0 == caller.asce()
            && registers.primary_asn_and_instance.primary_asn() == CALLER_ASN
            && registers.stack.into_bits() == header as u64
    }

    /// The published CSpace and alternate translation root must remain
    /// live. The owner runs on this CPU with asynchronous interrupts masked
    /// in the supervisor and restores all state before releasing either root.
    pub unsafe fn run(&self, operation: impl FnOnce()) {
        let control = unsafe { Cr14::read() };
        let saved = unsafe { Registers::read() };
        let storage = self.0.as_ptr();
        unsafe {
            control
                .with_asn_translation_ctl(true)
                .with_asn_first_table_origin(
                    ((*storage).first.physical().start().get() >> 12) as u32,
                )
                .write();
            (&raw const (*storage).registers).read().write();
        }
        operation();
        unsafe {
            (&raw mut (*storage).registers).write(Registers::read());
            saved.write();
            control.write();
        }
    }

    pub fn release<const RANK: u8>(self, context: &mut KernelContext<'_, RANK>) {
        // The scheduler owns this continuation and has restored its CRs.
        let storage = self.0.as_ptr();
        unsafe {
            let first = (&raw const (*storage).first).read();
            let second = (&raw const (*storage).second).read();
            let tables = (&raw const (*storage).tables).read();
            let caller = (&raw const (*storage).caller).read();
            let callee = (&raw const (*storage).callee).read();
            first.release(context);
            second.release(context);
            tables.release(context);
            callee.release(context);
            caller.release(context);
        }
    }
}

// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

//! z/Architecture access-register translation for bounded Thread windows.

use super::program_call::ProgramCall;
use crate::{
    mm::{
        dat::{Dat, Permissions, Root, SpaceOwner},
        frames::FrameRun,
        lineage::{Lineage, LiveUse, PublishedUse},
        pool::{Pool, PoolError},
        region::RegionRef,
    },
    sync::KernelContext,
    sys::objects::PublishedThread,
};
use affine_abi::address::{PhysAddr, PhysRange, VirtAddr};
use affine_messages::{Diagnostic, Record, ids};
use core::{
    mem::{offset_of, size_of},
    ptr::NonNull,
    sync::atomic::{Ordering, fence},
};

pub const MAX_WINDOWS: usize = 8;
pub const ART_STORAGE_PAGES: usize = 5;

const FIRST_ALE: usize = 3;
const ACCESS_LIST_ENTRIES: usize = 1024;
const ALE_GENERATIONS: u16 = 256;
const PAGE_BYTES: u64 = 4096;
const ASTE_BYTES: u64 = 64;
const STORAGE_BYTES: usize = ART_STORAGE_PAGES * PAGE_BYTES as usize;

const ALE_INVALID: u32 = 0x8000_0000;
const ALE_FETCH_ONLY: u32 = 0x0200_0000;
const ASTE_INVALID: u32 = 0x8000_0000;
const ASTE_SEQUENCE: u32 = 1;

#[repr(C, align(128))]
struct ArtStorage {
    duct: [u32; 16],
    ale_alignment: [u32; 16],
    ales: [Ale; ACCESS_LIST_ENTRIES],
    ale_generations: [u16; ACCESS_LIST_ENTRIES],
    primary_ales: [Ale; 8],
    astes: [Aste; MAX_WINDOWS + 1],
}

#[repr(C)]
struct AddressSpaceStorage<'a, 'ipl> {
    art: ArtStorage,
    // Keep software ownership outside the hardware table layout.
    program_call: Option<ProgramCall<'a, 'ipl>>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Ale {
    words: [u32; 4],
}

impl Ale {
    const INVALID: Self = Self {
        words: [ALE_INVALID, 0, 0, 0],
    };

    unsafe fn install(entry: *mut Self, sequence: u8, aste_origin: u32, writable: bool) {
        let words = entry.cast::<u32>();
        let first =
            (u32::from(sequence) << 16) | if writable { 0 } else { ALE_FETCH_ONLY } | ALE_INVALID;
        unsafe {
            words.write_volatile(first.to_be());
            words.add(1).write_volatile(0);
            words.add(2).write_volatile(aste_origin.to_be());
            words.add(3).write_volatile(ASTE_SEQUENCE.to_be());
        }
        fence(Ordering::Release);
        unsafe { words.write_volatile((first & !ALE_INVALID).to_be()) };
        super::serialize_execution();
    }

    unsafe fn invalidate(entry: *mut Self) {
        let first = u32::from_be(unsafe { entry.cast::<u32>().read_volatile() });
        unsafe {
            entry
                .cast::<u32>()
                .write_volatile((first | ALE_INVALID).to_be());
        }
        fence(Ordering::Release);
        super::serialize_execution();
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Aste {
    words: [u32; 16],
}

impl Aste {
    const INVALID: Self = Self {
        words: [ASTE_INVALID, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    };

    unsafe fn install_asce(entry: *mut Self, asce: u64, primary_ald: u32) {
        let words = entry.cast::<u32>();
        unsafe {
            words.write_volatile(ASTE_INVALID.to_be());
            words.add(1).write_volatile(0);
            words.add(2).write_volatile(((asce >> 32) as u32).to_be());
            words.add(3).write_volatile((asce as u32).to_be());
            words.add(4).write_volatile(primary_ald.to_be());
            words.add(5).write_volatile(ASTE_SEQUENCE.to_be());
            for index in 6..16 {
                words.add(index).write_volatile(0);
            }
        }
        fence(Ordering::Release);
        unsafe { words.write_volatile(0) };
        super::serialize_execution();
    }

    unsafe fn invalidate(entry: *mut Self) {
        let first = u32::from_be(unsafe { entry.cast::<u32>().read_volatile() });
        unsafe {
            entry
                .cast::<u32>()
                .write_volatile((first | ASTE_INVALID).to_be());
        }
        fence(Ordering::Release);
        super::serialize_execution();
    }
}

const _: () = {
    assert!(MAX_WINDOWS <= u8::BITS as usize);
    assert!(size_of::<Ale>() == 16);
    assert!(size_of::<Aste>() == 64);
    assert!(offset_of!(ArtStorage, ales) == 128);
    assert!(offset_of!(ArtStorage, primary_ales).is_multiple_of(128));
    assert!(offset_of!(ArtStorage, astes) % 128 == 0);
    assert!(offset_of!(ArtStorage, astes) % ASTE_BYTES as usize == 0);
    assert!(offset_of!(AddressSpaceStorage<'_, '_>, art) == 0);
    assert!(size_of::<AddressSpaceStorage<'_, '_>>() <= STORAGE_BYTES);
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowView {
    pub physical: PhysRange,
    pub offset: u64,
    pub length: u64,
    pub region_incarnation: u64,
    pub writable: bool,
    pub alet: u32,
}

struct WindowSlot<'a, 'ipl> {
    view: WindowView,
    space: SpaceOwner<'a, 'ipl>,
    region: RegionRef<'a, 'ipl>,
    lineage: Lineage<'a, 'ipl>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArtError {
    Pool(PoolError),
    Mapping(crate::mm::dat::DatError),
    StorageAddress,
    Slot,
    AlreadyBound,
    AccessListExhausted,
    Alignment,
    Length,
    Address,
    Revoked,
}

impl From<PoolError> for ArtError {
    fn from(error: PoolError) -> Self {
        Self::Pool(error)
    }
}

impl From<ArtError> for affine_abi::status::StatusCode {
    fn from(error: ArtError) -> Self {
        match error {
            ArtError::Pool(error) => error.into(),
            ArtError::Mapping(error) => error.into(),
            ArtError::StorageAddress => Self::INTERNAL_FAILURE,
            ArtError::Slot | ArtError::Alignment | ArtError::Length | ArtError::Address => {
                Self::INVALID_ARGUMENT
            }
            ArtError::AlreadyBound => Self::NO_WINDOW_SLOT,
            ArtError::AccessListExhausted => Self::LIMIT_EXCEEDED,
            ArtError::Revoked => Self::CAP_REVOKED,
        }
    }
}

impl Diagnostic for ArtError {
    fn record(&self) -> Record {
        match self {
            Self::Pool(error) => error.record(),
            Self::Mapping(error) => error.record(),
            Self::StorageAddress => ids::AFNHLAR001E,
            Self::AccessListExhausted => ids::AFNHLAR002E,
            _ => ids::AFNHLAR003E,
        }
    }
}

/// One private DUCT, DU-AL and ASTE set for one scheduler Thread.
pub struct ArtContext<'a, 'ipl> {
    backing: FrameRun<'a, 'ipl>,
    pool: Pool<'a, 'ipl>,
    dat: &'a Dat,
    physical: PhysAddr,
    storage: NonNull<ArtStorage>,
    views: [Option<WindowSlot<'a, 'ipl>>; MAX_WINDOWS],
    uses: [LiveUse; MAX_WINDOWS],
    lend_slots: u8,
}

unsafe impl Send for ArtContext<'_, '_> {}

impl<'a, 'ipl> ArtContext<'a, 'ipl> {
    pub fn allocate(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        dat: &'a Dat,
    ) -> Result<Self, ArtError> {
        let owner = pool.duplicate(context).map_err(ArtError::Pool)?;
        let pages = core::num::NonZeroUsize::new(ART_STORAGE_PAGES).unwrap();
        let backing = match owner.allocate_run(context, pages, PhysAddr::new(1 << 31)) {
            Ok(backing) => backing,
            Err(error) => {
                owner.close(context);
                return Err(ArtError::Pool(error));
            }
        };
        unsafe { Self::from_backing(context, backing, owner, dat) }
    }

    /// The backing run must be a writable direct alias and must remain below
    /// the 31-bit real-address limit used by CR2, ALE and ASTE origins.
    pub unsafe fn from_backing(
        context: &mut KernelContext<'_>,
        backing: FrameRun<'a, 'ipl>,
        pool: Pool<'a, 'ipl>,
        dat: &'a Dat,
    ) -> Result<Self, ArtError> {
        let physical_range = backing.physical();
        let physical = physical_range.start();
        let virtual_range = backing.virtual_range();
        if physical.get() >= (1 << 31)
            || physical_range.end().get() > (1 << 31)
            || !physical.get().is_multiple_of(128)
            || virtual_range.byte_len() < STORAGE_BYTES as u64
        {
            unsafe { backing.release(context) };
            pool.close(context);
            return Err(ArtError::StorageAddress);
        }
        let Some(storage) = NonNull::new(virtual_range.start().get() as *mut ArtStorage) else {
            unsafe { backing.release(context) };
            pool.close(context);
            return Err(ArtError::StorageAddress);
        };
        unsafe { ArtStorage::initialize(storage.as_ptr(), physical.get()) };
        let context = Self {
            backing,
            pool,
            dat,
            physical,
            storage,
            views: core::array::from_fn(|_| None),
            uses: core::array::from_fn(|_| LiveUse::new()),
            lend_slots: 0,
        };
        unsafe { context.program_call_slot().write(None) };
        Ok(context)
    }

    /// The owning scheduler must detach every registered window before moving
    /// the context out of the pinned Thread.
    pub unsafe fn release<const RANK: u8>(mut self, context: &mut KernelContext<'_, RANK>) {
        // A configuration can be torn down before its Thread is started. Do
        // not rely on callers to remember a separate detach step in that
        // path, and never drop a live mapping without unregistering it.
        self.detach_all(context);
        if let Some(call) = unsafe { self.program_call_slot().replace(None) } {
            call.release(context);
        }
        self.pool.close(context);
        unsafe { self.backing.release(context) };
    }

    pub const fn duct_origin(&self) -> u32 {
        (self.physical.get() >> 6) as u32
    }

    pub const fn primary_origin(&self) -> u32 {
        ((self.physical.get() + offset_of_astes()) >> 6) as u32
    }

    fn program_call_slot(&self) -> *mut Option<ProgramCall<'a, 'ipl>> {
        let storage = self
            .storage
            .cast::<AddressSpaceStorage<'a, 'ipl>>()
            .as_ptr();
        unsafe { &raw mut (*storage).program_call }
    }

    pub(crate) fn install_program_call(&mut self, call: ProgramCall<'a, 'ipl>) {
        let slot = unsafe { &mut *self.program_call_slot() };
        assert!(slot.is_none(), "PROGRAM CALL LINKAGE ALREADY INSTALLED");
        *slot = Some(call);
    }

    pub(crate) fn program_call(&self) -> Option<&ProgramCall<'a, 'ipl>> {
        unsafe { &*self.program_call_slot() }.as_ref()
    }

    pub fn prepare_primary(&mut self, asce: u64) {
        let primary_ald =
            (self.physical.get() + offset_of!(ArtStorage, primary_ales) as u64) as u32;
        let primary = unsafe { self.storage.as_mut().astes.as_mut_ptr() };
        unsafe { Aste::install_asce(primary, asce, primary_ald) };
    }

    pub fn view(&self, slot: usize) -> Result<Option<WindowView>, ArtError> {
        if slot >= MAX_WINDOWS {
            return Err(ArtError::Slot);
        }
        Ok(match &self.views[slot] {
            Some(window) => Some(window.view),
            None => None,
        })
    }

    pub(crate) fn set_lend_slots(&mut self, slots: u8) {
        self.lend_slots = slots;
    }

    pub(crate) fn lend_slots(&self) -> u8 {
        self.lend_slots
    }

    pub(crate) fn is_lend_slot(&self, slot: usize) -> bool {
        slot < MAX_WINDOWS && self.lend_slots & (1 << slot) != 0
    }

    pub(crate) fn lend_revoked(&self, slots: u8) -> bool {
        self.views.iter().enumerate().any(|(slot, view)| {
            slots & (1 << slot) != 0
                && view
                    .as_ref()
                    .is_some_and(|view| view.lineage.check_live().is_err())
        })
    }

    pub(crate) fn detach_lent(&mut self, context: &mut KernelContext<'_>, slots: u8) {
        for slot in 0..MAX_WINDOWS {
            if slots & (1 << slot) != 0 {
                let _ = self.unbind(context, slot);
            }
        }
    }

    pub fn bind(
        &mut self,
        context: &mut KernelContext<'_>,
        target: PublishedThread,
        slot: usize,
        region: RegionRef<'a, 'ipl>,
        lineage: &Lineage<'a, 'ipl>,
        offset: u64,
        length: u64,
        writable: bool,
    ) -> Result<u32, ArtError> {
        match self.bind_inner(
            context, target, slot, &region, lineage, offset, length, writable,
        ) {
            Ok((alet, view, space, retained)) => {
                self.views[slot] = Some(WindowSlot {
                    view,
                    space,
                    region,
                    lineage: retained,
                });
                Ok(alet)
            }
            Err(error) => {
                region.release(context, |_, _| {});
                Err(error)
            }
        }
    }

    fn bind_inner(
        &mut self,
        context: &mut KernelContext<'_>,
        target: PublishedThread,
        slot: usize,
        region: &RegionRef<'a, 'ipl>,
        lineage: &Lineage<'a, 'ipl>,
        offset: u64,
        length: u64,
        writable: bool,
    ) -> Result<(u32, WindowView, SpaceOwner<'a, 'ipl>, Lineage<'a, 'ipl>), ArtError> {
        if slot >= MAX_WINDOWS {
            return Err(ArtError::Slot);
        }
        if self.views[slot].is_some() {
            return Err(ArtError::AlreadyBound);
        }
        if length == 0 {
            return Err(ArtError::Length);
        }
        let region_range = region.get().physical();
        let start = region_range
            .start()
            .get()
            .checked_add(offset)
            .ok_or(ArtError::Address)?;
        let physical = PhysRange::from_start_len(PhysAddr::new(start), length)
            .map_err(|_| ArtError::Address)?;
        if physical.end() > region_range.end() {
            return Err(ArtError::Address);
        }
        if !offset.is_multiple_of(PAGE_BYTES)
            || !length.is_multiple_of(PAGE_BYTES)
            || !physical.start().get().is_multiple_of(PAGE_BYTES)
        {
            return Err(ArtError::Alignment);
        }
        lineage.check_live().map_err(|_| ArtError::Revoked)?;
        let (ale_index, sequence) = self.next_ale()?;
        let aste_origin = self.aste_phys(slot + 1)?;

        let mut view_space = self
            .dat
            .new_space_owner(&self.pool, context, Root::RegionFirst)
            .map_err(ArtError::Mapping)?;
        let permissions = if writable {
            Permissions::ReadWrite
        } else {
            Permissions::ReadOnly
        };
        // This private Space is reachable only through this ALE. The window
        // publication orders revocation of all its mappings together.
        let private = Lineage::new();
        let mut page = 0;
        while page < length {
            let page_physical = match PhysRange::from_start_len(
                PhysAddr::new(physical.start().get() + page),
                PAGE_BYTES,
            ) {
                Ok(page_physical) => page_physical,
                Err(_) => {
                    view_space.close(context);
                    return Err(ArtError::Address);
                }
            };
            if let Err(error) = view_space.map_physical_region(
                context,
                VirtAddr::new(page),
                region,
                page_physical,
                &private,
                permissions,
            ) {
                view_space.close(context);
                return Err(ArtError::Mapping(error));
            }
            page += PAGE_BYTES;
        }

        let retained = match lineage.admit() {
            Ok(retained) => retained,
            Err(_) => {
                view_space.close(context);
                return Err(ArtError::Revoked);
            }
        };
        unsafe {
            if retained
                .register_use(context, &self.uses[slot], PublishedUse::Window(target))
                .is_err()
            {
                retained.release(context);
                view_space.close(context);
                return Err(ArtError::Revoked);
            }
        }
        let astes = unsafe { self.storage.as_mut().astes.as_mut_ptr() };
        let ale = unsafe { self.storage.as_mut().ales.as_mut_ptr().add(ale_index) };
        unsafe {
            Aste::install_asce(astes.add(slot + 1), view_space.asce_bits(), 0);
            Ale::install(ale, sequence, aste_origin, writable);
        }
        let alet = make_alet(sequence, ale_index);
        let view = WindowView {
            physical,
            offset,
            length,
            region_incarnation: region.get().incarnation(),
            writable,
            alet,
        };
        Ok((alet, view, view_space, retained))
    }

    pub fn unbind<const RANK: u8>(
        &mut self,
        context: &mut KernelContext<'_, RANK>,
        slot: usize,
    ) -> Result<Option<WindowView>, ArtError> {
        let Some(window) = self.views.get_mut(slot).ok_or(ArtError::Slot)?.take() else {
            return Ok(None);
        };
        Ok(Some(self.detach(context, slot, window)))
    }

    pub fn detach_revoked(&mut self, context: &mut KernelContext<'_>) {
        for slot in 0..MAX_WINDOWS {
            if !self.is_lend_slot(slot)
                && self.views[slot]
                    .as_ref()
                    .is_some_and(|window| window.lineage.check_live().is_err())
                && let Some(window) = self.views[slot].take()
            {
                self.detach(context, slot, window);
            }
        }
    }

    pub fn detach_all<const RANK: u8>(&mut self, context: &mut KernelContext<'_, RANK>) {
        for slot in 0..MAX_WINDOWS {
            if let Some(window) = self.views[slot].take() {
                self.detach(context, slot, window);
            }
        }
    }

    fn detach<const RANK: u8>(
        &mut self,
        context: &mut KernelContext<'_, RANK>,
        slot: usize,
        window: WindowSlot<'a, 'ipl>,
    ) -> WindowView {
        let ale_index = alet_index(window.view.alet);
        let ale = unsafe { self.storage.as_mut().ales.as_mut_ptr().add(ale_index) };
        let aste = unsafe { self.storage.as_mut().astes.as_mut_ptr().add(slot + 1) };
        unsafe { Ale::invalidate(ale) };
        // Each Thread stays on its assigned CPU. Dispatch and return purge
        // locally as well, before this DUCT can be attached again.
        super::ipi::purge_local_alb();
        let generations = unsafe { &mut self.storage.as_mut().ale_generations };
        generations[ale_index] = generations[ale_index]
            .saturating_add(1)
            .min(ALE_GENERATIONS);
        unsafe { Aste::invalidate(aste) };
        window.space.close(context);
        window.region.release(context, |_, _| {});
        unsafe { window.lineage.unregister_use(context, &self.uses[slot]) };
        window.lineage.release(context);
        window.view
    }

    fn aste_phys(&self, index: usize) -> Result<u32, ArtError> {
        let address = self.physical.get() + offset_of_astes() + index as u64 * ASTE_BYTES;
        u32::try_from(address)
            .ok()
            .filter(|address| *address < (1 << 31) && address & 0x3f == 0)
            .ok_or(ArtError::Address)
    }

    fn next_ale(&self) -> Result<(usize, u8), ArtError> {
        let generations = unsafe { &self.storage.as_ref().ale_generations };
        for index in FIRST_ALE..ACCESS_LIST_ENTRIES {
            if generations[index] >= ALE_GENERATIONS
                || self
                    .views
                    .iter()
                    .flatten()
                    .any(|window| alet_index(window.view.alet) == index)
            {
                continue;
            }
            return Ok((index, generations[index] as u8));
        }
        Err(ArtError::AccessListExhausted)
    }
}

impl ArtStorage {
    unsafe fn initialize(storage: *mut Self, physical: u64) {
        unsafe {
            core::ptr::addr_of_mut!((*storage).duct).write([0; 16]);
            core::ptr::addr_of_mut!((*storage).ale_alignment).write([0; 16]);
            for index in 0..ACCESS_LIST_ENTRIES {
                core::ptr::addr_of_mut!((*storage).ales[index]).write(Ale::INVALID);
            }
            core::ptr::addr_of_mut!((*storage).ale_generations).write([0; ACCESS_LIST_ENTRIES]);
            core::ptr::addr_of_mut!((*storage).primary_ales).write([Ale::INVALID; 8]);
            for index in 0..=MAX_WINDOWS {
                core::ptr::addr_of_mut!((*storage).astes[index]).write(Aste::INVALID);
            }
            core::ptr::addr_of_mut!((*storage).duct[4])
                .write(access_list_designation(physical + offset_of_ales()));
        }
    }
}

const fn offset_of_ales() -> u64 {
    offset_of!(ArtStorage, ales) as u64
}

const fn offset_of_astes() -> u64 {
    offset_of!(ArtStorage, astes) as u64
}

const fn access_list_designation(origin: u64) -> u32 {
    ((origin as u32) & 0x7fff_ff80) | ((ACCESS_LIST_ENTRIES as u32 / 8) - 1)
}

const fn make_alet(sequence: u8, index: usize) -> u32 {
    ((sequence as u32) << 16) | index as u32
}

const fn alet_index(alet: u32) -> usize {
    (alet & 0xffff) as usize
}

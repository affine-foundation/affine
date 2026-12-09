// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    libk::paged_array::{ArrayGrowth, GrowError, PagedArray},
    mm::pool::{Pool, PoolError},
    mm::{frames::FrameRun, lineage::CapabilitySlot},
    sync::KernelContext,
};
use affine_uf::{object::Handle, status::StatusCode};
use core::{num::NonZeroU64, ptr::NonNull};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CSpaceError {
    InvalidHandle,
    InvalidCount,
    LimitExceeded,
    SlotOccupied,
    SlotRetired,
    Allocation(PoolError),
}

impl From<GrowError> for CSpaceError {
    fn from(error: GrowError) -> Self {
        match error {
            GrowError::Shrink => Self::InvalidCount,
            GrowError::Limit => Self::LimitExceeded,
            GrowError::Allocation(error) => Self::Allocation(error),
        }
    }
}

impl From<CSpaceError> for StatusCode {
    fn from(error: CSpaceError) -> Self {
        match error {
            CSpaceError::InvalidHandle | CSpaceError::SlotRetired => Self::INVALID_HANDLE,
            CSpaceError::InvalidCount => Self::INVALID_ARGUMENT,
            CSpaceError::LimitExceeded => Self::LIMIT_EXCEEDED,
            CSpaceError::SlotOccupied => Self::BUSY,
            CSpaceError::Allocation(error) => error.into(),
        }
    }
}

pub(super) struct Slot<T> {
    generation: u32,
    value: Option<T>,
    reserved: bool,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self {
            generation: 1,
            value: None,
            reserved: false,
        }
    }
}

impl<T> Slot<T> {
    fn get(&self, handle: Handle) -> Result<&T, CSpaceError> {
        if self.generation != handle.generation() {
            return Err(CSpaceError::InvalidHandle);
        }
        self.value.as_ref().ok_or(CSpaceError::InvalidHandle)
    }

    fn get_mut(&mut self, handle: Handle) -> Result<&mut T, CSpaceError> {
        if self.generation != handle.generation() {
            return Err(CSpaceError::InvalidHandle);
        }
        self.value.as_mut().ok_or(CSpaceError::InvalidHandle)
    }

    fn take(&mut self, handle: Handle) -> Result<T, CSpaceError> {
        if self.generation != handle.generation() {
            return Err(CSpaceError::InvalidHandle);
        }
        let value = self.value.take().ok_or(CSpaceError::InvalidHandle)?;
        // Zero is reserved for a retired slot and is never issued.
        self.generation = self.generation.checked_add(1).unwrap_or(0);
        Ok(value)
    }
}

/// Pool-backed CSpace slot storage. The owner serializes operations and
/// supplies the capability value, including its object and lineage reference.
/// Moving between tables requires exclusive access to both until publication.
#[must_use]
pub struct CSpace<'a, 'ipl, T> {
    slots: PagedArray<'a, 'ipl, Slot<T>>,
    incarnation: NonZeroU64,
    descriptor: Option<NonNull<()>>,
}

pub(super) type SlotGrowth<'a, 'ipl, T> = ArrayGrowth<'a, 'ipl, Slot<T>>;

impl<'a, 'ipl, T> CSpace<'a, 'ipl, T> {
    pub fn new(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        initial: u32,
        maximum: u32,
    ) -> Result<Self, CSpaceError> {
        let incarnation = NonZeroU64::new(
            pool.new_incarnation(context)
                .map_err(CSpaceError::Allocation)?,
        )
        .ok_or(CSpaceError::Allocation(PoolError::IncarnationLimit))?;
        Ok(Self {
            slots: PagedArray::new(context, pool, initial, maximum)?,
            incarnation,
            descriptor: None,
        })
    }

    pub(super) fn set_descriptor(&mut self, descriptor: NonNull<()>) {
        self.descriptor = Some(descriptor);
    }

    pub(super) fn incarnation(&self) -> NonZeroU64 {
        self.incarnation
    }

    #[cfg(feature = "ipl-tests")]
    pub fn slot_count(&self) -> u32 {
        self.slots.len()
    }

    pub fn grow(&mut self, context: &mut KernelContext<'_>, count: u32) -> Result<(), CSpaceError> {
        Ok(self.slots.grow(context, count)?)
    }

    pub(super) fn grow_one_page(
        &mut self,
        context: &mut KernelContext<'_>,
        target: u32,
    ) -> Result<bool, StatusCode> {
        self.slots.grow_one_page(context, target)
            .map_err(|error| CSpaceError::from(error).into())
    }

    pub(super) fn reserve_growth(
        &self,
        count: u32,
    ) -> Result<Option<SlotGrowth<'a, 'ipl, T>>, CSpaceError> {
        Ok(self.slots.reserve_growth(count)?)
    }

    pub(super) fn reserve_growth_page(
        &self,
        context: &mut KernelContext<'_>,
        growth: &mut SlotGrowth<'a, 'ipl, T>,
    ) -> Result<bool, CSpaceError> {
        Ok(self.slots.reserve_growth_page(context, growth)?)
    }

    pub(super) fn publish_growth(
        &mut self,
        growth: &mut SlotGrowth<'a, 'ipl, T>,
    ) -> Result<bool, CSpaceError> {
        let len = self.slots.len();
        if len > growth.target() {
            return Err(CSpaceError::InvalidCount);
        }
        if len != growth.base() {
            return Ok(false);
        }
        self.slots.publish_growth(growth);
        Ok(true)
    }

    pub(super) fn growth_base(&self, target: u32) -> Result<u32, CSpaceError> {
        let len = self.slots.len();
        if len > target {
            return Err(CSpaceError::InvalidCount);
        }
        Ok(len)
    }

    pub fn insert(&mut self, index: u32, value: T) -> Result<Handle, (CSpaceError, T)> {
        let slot = match self.vacant_slot(index) {
            Ok(slot) => slot,
            Err(error) => return Err((error, value)),
        };
        slot.value = Some(value);
        Ok(Handle::new(index, slot.generation))
    }

    pub fn get(&self, handle: Handle) -> Result<&T, CSpaceError> {
        self.slot(handle.index())?.get(handle)
    }

    pub(super) fn locate(&self, handle: Handle) -> Result<(&T, CapabilitySlot), CSpaceError> {
        let slot = self.slot(handle.index())?;
        let value = slot.get(handle)?;
        Ok((
            value,
            CapabilitySlot {
                cspace: self.incarnation,
                descriptor: self.descriptor,
                handle,
            },
        ))
    }

    pub fn get_mut(&mut self, handle: Handle) -> Result<&mut T, CSpaceError> {
        self.slot_mut(handle.index())?.get_mut(handle)
    }

    pub(super) fn get_mut_with_storage(
        &mut self,
        handle: Handle,
    ) -> Result<(&mut T, &FrameRun<'a, 'ipl>), CSpaceError> {
        let (slot, storage) = self
            .slots
            .get_mut_with_storage(handle.index())
            .ok_or(CSpaceError::InvalidHandle)?;
        Ok((slot.get_mut(handle)?, storage))
    }

    pub fn get_pair_mut(
        &mut self,
        first: Handle,
        second: Handle,
    ) -> Result<(&mut T, &mut T), CSpaceError> {
        let (first_slot, second_slot) = self
            .slots
            .get_pair_mut(first.index(), second.index())
            .ok_or(CSpaceError::InvalidHandle)?;
        Ok((first_slot.get_mut(first)?, second_slot.get_mut(second)?))
    }

    /// Reserve a destination in this exclusive table borrow before invoking
    /// the fallible operation. A failure leaves both slots untouched.
    pub fn insert_from<E: From<CSpaceError>>(
        &mut self,
        source: Handle,
        index: u32,
        create: impl FnOnce(&mut T) -> Result<T, E>,
    ) -> Result<Handle, E> {
        self.insert_from_with_storage(source, index, |value, _, _| create(value))
    }

    pub(super) fn insert_from_with_storage<E: From<CSpaceError>>(
        &mut self,
        source: Handle,
        index: u32,
        create: impl FnOnce(&mut T, &FrameRun<'a, 'ipl>, CapabilitySlot) -> Result<T, E>,
    ) -> Result<Handle, E> {
        if source.index() == index {
            self.get(source)?;
            return Err(CSpaceError::SlotOccupied.into());
        }
        let (from, to, storage) = self
            .slots
            .get_pair_mut_with_storage(source.index(), index)
            .ok_or(CSpaceError::InvalidHandle)?;
        let value = from.get_mut(source)?;
        Self::require_vacant(to)?;
        let handle = Handle::new(index, to.generation);
        let location = CapabilitySlot {
            cspace: self.incarnation,
            descriptor: self.descriptor,
            handle,
        };
        to.value = Some(create(value, storage, location)?);
        Ok(handle)
    }

    /// Transfer the second value into an operation on the first. Advance
    /// the consumed slot's generation only after the transfer commits.
    pub fn consume_with<E: From<CSpaceError>>(
        &mut self,
        target: Handle,
        consumed: Handle,
        operation: impl FnOnce(&mut T, T) -> Result<(), (E, T)>,
    ) -> Result<(), E> {
        let (target_slot, consumed_slot) = self
            .slots
            .get_pair_mut(target.index(), consumed.index())
            .ok_or(CSpaceError::InvalidHandle)?;
        let target = target_slot.get_mut(target)?;
        let value = consumed_slot.take(consumed)?;
        match operation(target, value) {
            Ok(()) => Ok(()),
            Err((error, value)) => {
                consumed_slot.generation = consumed.generation();
                consumed_slot.value = Some(value);
                Err(error)
            }
        }
    }

    pub fn remove(&mut self, handle: Handle) -> Result<T, CSpaceError> {
        self.slot_mut(handle.index())?.take(handle)
    }

    pub(crate) fn reserve<const N: usize>(
        &mut self,
        indices: [Option<u32>; N],
    ) -> Result<SlotReservation<'_, 'a, 'ipl, T, N>, CSpaceError> {
        for (position, index) in indices.iter().enumerate() {
            let Some(&index) = index.as_ref() else {
                continue;
            };
            if indices[..position].contains(&Some(index)) {
                return Err(CSpaceError::SlotOccupied);
            }
            Self::require_vacant(self.slot(index)?)?;
        }
        for index in indices.into_iter().flatten() {
            self.slot_mut(index)?.reserved = true;
        }
        Ok(SlotReservation {
            cspace: self,
            indices,
            exposed: false,
        })
    }

    pub fn move_to(
        &mut self,
        source: Handle,
        destination: &mut Self,
        index: u32,
    ) -> Result<Handle, CSpaceError> {
        let target = destination.vacant_slot(index)?;
        target.value = Some(self.remove(source)?);
        Ok(Handle::new(index, target.generation))
    }

    pub fn move_within(&mut self, source: Handle, index: u32) -> Result<Handle, CSpaceError> {
        Self::require_vacant(self.slot(index)?)?;
        let (from, to) = self
            .slots
            .get_pair_mut(source.index(), index)
            .ok_or(CSpaceError::InvalidHandle)?;
        to.value = Some(from.take(source)?);
        Ok(Handle::new(index, to.generation))
    }

    pub fn destroy(
        self,
        context: &mut KernelContext<'_>,
        mut release: impl FnMut(T, &mut KernelContext<'_>),
    ) {
        self.slots.destroy(context, |slot, context| {
            if let Some(value) = slot.value {
                release(value, context);
            }
        });
    }

    pub(super) fn pop_retiring(&mut self, context: &mut KernelContext<'_>) -> Option<Option<T>> {
        self.slots.pop(context).map(|slot| slot.value)
    }

    pub(super) fn check_vacant(&self, index: u32) -> Result<(), CSpaceError> {
        Self::require_vacant(self.slot(index)?)
    }

    fn vacant_slot(&mut self, index: u32) -> Result<&mut Slot<T>, CSpaceError> {
        let slot = self.slot_mut(index)?;
        Self::require_vacant(slot)?;
        Ok(slot)
    }

    fn require_vacant(slot: &Slot<T>) -> Result<(), CSpaceError> {
        if slot.generation == 0 {
            return Err(CSpaceError::SlotRetired);
        }
        if slot.value.is_some() || slot.reserved {
            return Err(CSpaceError::SlotOccupied);
        }
        Ok(())
    }

    fn slot(&self, index: u32) -> Result<&Slot<T>, CSpaceError> {
        self.slots.get(index).ok_or(CSpaceError::InvalidHandle)
    }

    fn slot_mut(&mut self, index: u32) -> Result<&mut Slot<T>, CSpaceError> {
        self.slots.get_mut(index).ok_or(CSpaceError::InvalidHandle)
    }

    #[cfg(feature = "ipl-tests")]
    pub fn test_slots_per_page() -> u32 {
        PagedArray::<Slot<T>>::elements_per_page()
    }

    #[cfg(feature = "ipl-tests")]
    pub fn set_test_generation(&mut self, index: u32, generation: u32) {
        let slot = self.vacant_slot(index).unwrap();
        assert_ne!(generation, 0);
        slot.generation = generation;
    }
}

/// Keeps a set of vacant slots unavailable until a multi-capability delivery
/// commits or rolls back. Exposed generations are consumed on rollback.
#[must_use]
pub(crate) struct SlotReservation<'s, 'a, 'ipl, T, const N: usize> {
    cspace: &'s mut CSpace<'a, 'ipl, T>,
    indices: [Option<u32>; N],
    exposed: bool,
}

impl<'s, 'a, 'ipl, T, const N: usize> SlotReservation<'s, 'a, 'ipl, T, N> {
    #[cfg(feature = "ipl-tests")]
    pub(crate) fn handle(&self, position: usize) -> Option<Handle> {
        self.location(position).map(|location| location.handle)
    }

    pub(crate) fn location(&self, position: usize) -> Option<CapabilitySlot> {
        let index = self.indices.get(position).copied().flatten()?;
        let slot = self.cspace.slot(index).ok()?;
        Some(CapabilitySlot {
            cspace: self.cspace.incarnation,
            descriptor: self.cspace.descriptor,
            handle: Handle::new(index, slot.generation),
        })
    }

    pub(crate) fn expose(&mut self) {
        self.exposed = true;
    }

    /// Install the value for each reserved slot. Values without a slot
    /// stay with the caller, including temporary IPC lends.
    pub(crate) fn install(&mut self, values: &mut [Option<T>; N]) {
        for (index, value) in self.indices.iter_mut().zip(values) {
            let Some(index) = index.take() else { continue };
            let value = value.take().expect("RESERVED SLOT REQUIRES A CAPABILITY");
            let slot = self.cspace.slot_mut(index).unwrap();
            slot.value = Some(value);
            slot.reserved = false;
        }
    }

    #[cfg(feature = "ipl-tests")]
    pub(crate) fn storage(
        &mut self,
        position: usize,
    ) -> Option<(&FrameRun<'a, 'ipl>, CapabilitySlot)> {
        let index = *self.indices.get(position)?.as_ref()?;
        let cspace = self.cspace.incarnation;
        let descriptor = self.cspace.descriptor;
        let (slot, storage) = self.cspace.slots.get_mut_with_storage(index)?;
        if !slot.reserved || slot.generation == 0 || slot.value.is_some() {
            return None;
        }
        Some((
            storage,
            CapabilitySlot {
                cspace,
                descriptor,
                handle: Handle::new(index, slot.generation),
            },
        ))
    }
}

impl<T, const N: usize> Drop for SlotReservation<'_, '_, '_, T, N> {
    fn drop(&mut self) {
        for position in 0..N {
            let Some(index) = self.indices[position] else {
                continue;
            };
            let Some(slot) = self.cspace.slot_mut(index).ok() else {
                continue;
            };
            slot.reserved = false;
            if self.exposed {
                slot.generation = slot.generation.checked_add(1).unwrap_or(0);
            }
        }
    }
}

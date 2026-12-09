// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    mm::{
        boot::PAGE_SIZE,
        frames::FrameRun,
        pool::{Pool, PoolError},
    },
    sync::KernelContext,
};
use core::{
    mem::offset_of,
    ptr::{self, NonNull},
    sync::atomic::{AtomicUsize, Ordering},
};

struct Record<'a, 'ipl, T> {
    references: AtomicUsize,
    backing: FrameRun<'a, 'ipl>,
    value: T,
}

/// An owning reference to a stable Pool-funded value. Release explicitly
/// with kernel context so finalization can use ranked locks and return the
/// frame charge. The finalizer runs once and sees the original value.
#[repr(transparent)]
#[must_use]
pub struct ObjectRef<'a, 'ipl, T>(NonNull<Record<'a, 'ipl, T>>);

/// The final owner after the count reaches zero. Published lookups can no
/// longer retain the record. Its address stays stable until finalization.
#[must_use]
pub(crate) struct RetiredRef<'a, 'ipl, T>(ObjectRef<'a, 'ipl, T>);

impl<T> RetiredRef<'_, '_, T> {
    pub(crate) fn get(&self) -> &T {
        self.0.get()
    }

    pub(crate) fn get_mut(&mut self) -> &mut T {
        // The final decrement acquired the prior owners' releases. A
        // published lookup can still read the count, but cannot borrow T.
        let ObjectRef(record) = &self.0;
        unsafe { &mut *ptr::addr_of_mut!((*record.as_ptr()).value) }
    }

    pub(crate) fn finish<const RANK: u8>(self, context: &mut KernelContext<'_, RANK>) {
        let Record { backing, value, .. } = unsafe { self.0.take_record() };
        drop(value);
        unsafe { backing.release(context) };
    }
}

impl<'a, 'ipl, T> RetiredRef<'a, 'ipl, T> {
    pub(crate) fn into_raw(self) -> *const T {
        self.0.into_raw()
    }

    /// The pointer carries the unique retired reference transferred by `into_raw`.
    pub(crate) unsafe fn from_raw(value: *const T) -> Self {
        Self(unsafe { ObjectRef::from_raw(value) })
    }
}

// References may be sent or shared only if the value itself supports both
// operations. The final decrement transfers ownership of the value.
unsafe impl<T: Send + Sync> Send for ObjectRef<'_, '_, T> {}
unsafe impl<T: Send + Sync> Sync for ObjectRef<'_, '_, T> {}

impl<'a, 'ipl, T> ObjectRef<'a, 'ipl, T> {
    pub fn new(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        value: T,
    ) -> Result<Self, (PoolError, T)> {
        let backing = match pool.allocate_page(context) {
            Ok(backing) => backing,
            Err(error) => return Err((error, value)),
        };
        Ok(Self::initialize(backing, value))
    }

    pub fn try_new_with<E: From<PoolError>>(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        initialize: impl FnOnce(&mut KernelContext<'_>) -> Result<T, E>,
    ) -> Result<Self, E> {
        let backing = pool.allocate_page(context)?;
        match initialize(context) {
            Ok(value) => Ok(Self::initialize(backing, value)),
            Err(error) => {
                // The reserved page has no references or mappings.
                unsafe { backing.release(context) };
                Err(error)
            }
        }
    }

    fn initialize(backing: FrameRun<'a, 'ipl>, value: T) -> Self {
        const {
            assert!(size_of::<Record<'_, '_, T>>() <= PAGE_SIZE as usize);
            assert!(align_of::<Record<'_, '_, T>>() <= PAGE_SIZE as usize);
        }
        let record = backing.virtual_range().start().get() as *mut Record<'a, 'ipl, T>;
        // This frame is exclusively leased, aligned and large enough.
        unsafe {
            record.write(Record {
                references: AtomicUsize::new(1),
                backing,
                value,
            });
            Self(NonNull::new_unchecked(record))
        }
    }

    pub fn get(&self) -> &T {
        // This reference keeps the initialized record alive.
        unsafe { &self.0.as_ref().value }
    }

    pub fn ptr_eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }

    pub fn get_mut(&mut self) -> Option<&mut T> {
        // With the sole reference exclusively borrowed, no other reference
        // can be retained. Acquire pairs with earlier owners' releases.
        let count = unsafe { self.0.as_ref() }
            .references
            .load(Ordering::Acquire);
        (count == 1).then(|| unsafe { &mut self.0.as_mut().value })
    }

    pub fn try_clone(&self) -> Result<Self, PoolError> {
        let record = unsafe { self.0.as_ref() };
        record
            .references
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                count.checked_add(1)
            })
            .map_err(|_| PoolError::ReferenceLimit)?;
        Ok(Self(self.0))
    }

    pub(crate) fn published_address(&self) -> NonNull<()> {
        self.0.cast()
    }

    /// Transfer this reference into an intrusive collection.
    pub(crate) fn into_raw(self) -> *const T {
        unsafe { ptr::addr_of!((*self.0.as_ptr()).value) }
    }

    /// Reclaim the owning reference transferred by `into_raw`.
    pub(crate) unsafe fn from_raw(value: *const T) -> Self {
        let record = unsafe { value.byte_sub(offset_of!(Record<'a, 'ipl, T>, value)) };
        Self(unsafe { NonNull::new_unchecked(record.cast_mut().cast()) })
    }

    /// The caller must protect a publication of this record against removal
    /// by the finalizer, which must remove the publication before moving
    /// the value or freeing the page.
    pub(crate) unsafe fn retain_published(address: NonNull<()>) -> Option<Self> {
        let record = address.cast::<Record<'a, 'ipl, T>>();
        unsafe { &*ptr::addr_of!((*record.as_ptr()).references) }
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                if count == 0 {
                    None
                } else {
                    count.checked_add(1)
                }
            })
            .ok()?;
        Some(Self(record))
    }

    pub fn release<const RANK: u8>(
        self,
        context: &mut KernelContext<'_, RANK>,
        finalize: impl FnOnce(T, &mut KernelContext<'_, RANK>),
    ) {
        let count = unsafe { &self.0.as_ref().references };
        if count.fetch_sub(1, Ordering::AcqRel) == 1 {
            // The final decrement owns the record.
            let Record { backing, value, .. } = unsafe { self.take_record() };
            finalize(value, context);
            unsafe { backing.release(context) };
        }
    }

    /// Finalize a value at its stable address before releasing its frame.
    /// The finalizer must unlink any externally published fields before it
    /// returns. Shared access through those fields can finish during cleanup.
    pub fn release_in_place<const RANK: u8>(
        self,
        context: &mut KernelContext<'_, RANK>,
        finalize: impl FnOnce(&T, &mut KernelContext<'_, RANK>),
    ) {
        self.release_after_unpublish(context, finalize, |value, _| drop(value));
    }

    pub(crate) fn release_after_unpublish<const RANK: u8>(
        self,
        context: &mut KernelContext<'_, RANK>,
        unpublish: impl FnOnce(&T, &mut KernelContext<'_, RANK>),
        finalize: impl FnOnce(T, &mut KernelContext<'_, RANK>),
    ) {
        let record = self.0.as_ptr();
        let count = unsafe { &(*record).references };
        if count.fetch_sub(1, Ordering::AcqRel) == 1 {
            unpublish(unsafe { &(*record).value }, context);
            let Record { backing, value, .. } = unsafe { self.take_record() };
            finalize(value, context);
            unsafe { backing.release(context) };
        }
    }

    pub(crate) fn retire(self) -> Option<RetiredRef<'a, 'ipl, T>> {
        let count = unsafe { &self.0.as_ref().references };
        (count.fetch_sub(1, Ordering::AcqRel) == 1).then_some(RetiredRef(self))
    }

    pub fn try_unwrap(self, context: &mut KernelContext<'_>) -> Result<T, Self> {
        let count = unsafe { &self.0.as_ref().references };
        if count
            .compare_exchange(1, 0, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return Err(self);
        }
        // The exclusive transition to zero owns the record.
        let Record { backing, value, .. } = unsafe { self.take_record() };
        unsafe { backing.release(context) };
        Ok(value)
    }

    /// The caller must have performed the unique transition to zero.
    unsafe fn take_record(self) -> Record<'a, 'ipl, T> {
        unsafe { self.0.as_ptr().read() }
    }
}

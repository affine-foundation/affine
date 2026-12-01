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
    marker::PhantomData,
    mem,
    ptr::{self, NonNull},
    slice,
};

const RADIX_BITS: u32 = 8;
const ENTRIES: usize = 1 << RADIX_BITS;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GrowError {
    Shrink,
    Limit,
    Allocation(PoolError),
}

/// A dense, grow-only array with stable element indices. All directory and
/// data pages are charged to the supplied Pool. A failed grow publishes no
/// indices and returns any pages reserved for that request.
#[must_use]
pub struct PagedArray<'a, 'ipl, T> {
    root: Page<'a, 'ipl, Directory<'a, 'ipl, T>>,
    levels: u32,
    len: u32,
    maximum: u32,
}

impl<'a, 'ipl, T: Default> PagedArray<'a, 'ipl, T> {
    const PAGE_ITEMS: u32 = Page::<T>::CAPACITY as u32;

    pub fn new(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        initial: u32,
        maximum: u32,
    ) -> Result<Self, GrowError> {
        const {
            assert!(
                Self::PAGE_ITEMS > 0,
                "PAGED ARRAY ELEMENT MUST FIT IN ONE PAGE"
            );
            assert!(Page::<Directory<'a, 'ipl, T>>::CAPACITY >= 1);
        }
        if initial > maximum {
            return Err(GrowError::Limit);
        }
        let last_page = maximum.saturating_sub(1) / Self::PAGE_ITEMS;
        let levels = (u32::BITS - last_page.leading_zeros())
            .div_ceil(RADIX_BITS)
            .max(1);
        let frame = pool.allocate_page(context).map_err(GrowError::Allocation)?;
        let mut array = Self {
            root: Directory::new(frame, levels - 1),
            levels,
            len: 0,
            maximum,
        };
        if let Err(error) = array.grow(context, initial) {
            array.destroy(context, |_, _| {});
            return Err(error);
        }
        Ok(array)
    }

    pub fn len(&self) -> u32 {
        self.len
    }

    /// Remove the final initialized element. The caller owns the returned
    /// value, while an empty leaf and its empty directories can be freed.
    pub fn pop(&mut self, context: &mut KernelContext<'_>) -> Option<T> {
        let index = self.len.checked_sub(1)?;
        let item = mem::take(self.get_mut(index).unwrap());
        self.len = index;
        let (page, offset) = Self::position(index);
        if offset == 0 {
            self.root.as_mut_slice()[0].remove_page(context, self.levels - 1, page);
        }
        Some(item)
    }

    pub fn grow(&mut self, context: &mut KernelContext<'_>, len: u32) -> Result<(), GrowError> {
        if len < self.len {
            return Err(GrowError::Shrink);
        }
        if len > self.maximum {
            return Err(GrowError::Limit);
        }
        let first_new = self.len.div_ceil(Self::PAGE_ITEMS);
        let limit = len.div_ceil(Self::PAGE_ITEMS);
        for page in first_new..limit {
            if let Err(error) = Directory::append(&mut self.root, context, self.levels - 1, page) {
                // The failed path can already contain new directories.
                for reserved in (first_new..=page).rev() {
                    self.root.as_mut_slice()[0].remove_page(context, self.levels - 1, reserved);
                }
                return Err(GrowError::Allocation(error));
            }
        }
        self.len = len;
        Ok(())
    }

    pub fn get(&self, index: u32) -> Option<&T> {
        if index >= self.len {
            return None;
        }
        let (page, offset) = Self::position(index);
        let leaf = self.root.as_slice()[0].leaf(self.levels - 1, page)?;
        leaf.as_slice().get(offset)
    }

    pub fn get_mut(&mut self, index: u32) -> Option<&mut T> {
        if index >= self.len {
            return None;
        }
        let (page, offset) = Self::position(index);
        let leaf = self.root.as_mut_slice()[0].leaf_mut(self.levels - 1, page)?;
        leaf.as_mut_slice().get_mut(offset)
    }

    pub(crate) fn get_mut_with_storage(
        &mut self,
        index: u32,
    ) -> Option<(&mut T, &FrameRun<'a, 'ipl>)> {
        if index >= self.len {
            return None;
        }
        let (page, offset) = Self::position(index);
        let (storage, root) = self.root.parts_mut();
        let leaf = root[0].leaf_mut(self.levels - 1, page)?;
        Some((leaf.as_mut_slice().get_mut(offset)?, storage))
    }

    pub fn get_pair_mut(&mut self, first: u32, second: u32) -> Option<(&mut T, &mut T)> {
        self.get_pair_mut_with_storage(first, second)
            .map(|(first, second, _)| (first, second))
    }

    pub fn get_pair_mut_with_storage(
        &mut self,
        first: u32,
        second: u32,
    ) -> Option<(&mut T, &mut T, &FrameRun<'a, 'ipl>)> {
        if first >= self.len || second >= self.len || first == second {
            return None;
        }
        let (first_page, first_offset) = Self::position(first);
        let (second_page, second_offset) = Self::position(second);
        let (storage, root) = self.root.parts_mut();
        let directory = &mut root[0];
        if first_page == second_page {
            let leaf = directory.leaf_mut(self.levels - 1, first_page)?;
            let [first, second] = leaf
                .as_mut_slice()
                .get_disjoint_mut([first_offset, second_offset])
                .ok()?;
            return Some((first, second, storage));
        }
        let (first_leaf, second_leaf) =
            directory.leaf_pair_mut(self.levels - 1, first_page, second_page)?;
        Some((
            first_leaf.as_mut_slice().get_mut(first_offset)?,
            second_leaf.as_mut_slice().get_mut(second_offset)?,
            storage,
        ))
    }

    pub fn destroy(
        self,
        context: &mut KernelContext<'_>,
        mut release: impl FnMut(T, &mut KernelContext<'_>),
    ) {
        let mut remaining = self.len as usize;
        self.root.release(context, |nodes, context| {
            nodes[0].destroy(context, &mut remaining, &mut release)
        });
    }

    fn position(index: u32) -> (u32, usize) {
        (
            index / Self::PAGE_ITEMS,
            (index % Self::PAGE_ITEMS) as usize,
        )
    }

    #[cfg(feature = "ipl-tests")]
    pub fn elements_per_page() -> u32 {
        Self::PAGE_ITEMS
    }
}

enum Children<'a, 'ipl, T> {
    Directories([Option<Page<'a, 'ipl, Directory<'a, 'ipl, T>>>; ENTRIES]),
    Leaves([Option<Page<'a, 'ipl, T>>; ENTRIES]),
}

struct Directory<'a, 'ipl, T> {
    children: Children<'a, 'ipl, T>,
    populated: usize,
}

impl<'a, 'ipl, T: Default> Directory<'a, 'ipl, T> {
    fn new(frame: FrameRun<'a, 'ipl>, level: u32) -> Page<'a, 'ipl, Self> {
        Page::new(frame, 1, || Self {
            children: if level == 0 {
                Children::Leaves([const { None }; ENTRIES])
            } else {
                Children::Directories([const { None }; ENTRIES])
            },
            populated: 0,
        })
    }

    fn index(page: u32, level: u32) -> usize {
        ((page >> (level * RADIX_BITS)) & (ENTRIES - 1) as u32) as usize
    }

    fn leaf(&self, level: u32, page: u32) -> Option<&Page<'a, 'ipl, T>> {
        let index = Self::index(page, level);
        match &self.children {
            Children::Leaves(children) => children[index].as_ref(),
            Children::Directories(children) => {
                children[index].as_ref()?.as_slice()[0].leaf(level - 1, page)
            }
        }
    }

    fn leaf_mut(&mut self, level: u32, page: u32) -> Option<&mut Page<'a, 'ipl, T>> {
        let index = Self::index(page, level);
        match &mut self.children {
            Children::Leaves(children) => children[index].as_mut(),
            Children::Directories(children) => {
                children[index].as_mut()?.as_mut_slice()[0].leaf_mut(level - 1, page)
            }
        }
    }

    fn leaf_pair_mut(
        &mut self,
        level: u32,
        first: u32,
        second: u32,
    ) -> Option<(&mut Page<'a, 'ipl, T>, &mut Page<'a, 'ipl, T>)> {
        let first_index = Self::index(first, level);
        let second_index = Self::index(second, level);
        match &mut self.children {
            Children::Leaves(children) => {
                let [first, second] = children
                    .get_disjoint_mut([first_index, second_index])
                    .ok()?;
                Some((first.as_mut()?, second.as_mut()?))
            }
            Children::Directories(children) if first_index == second_index => children[first_index]
                .as_mut()?
                .as_mut_slice()[0]
                .leaf_pair_mut(level - 1, first, second),
            Children::Directories(children) => {
                let [left, right] = children
                    .get_disjoint_mut([first_index, second_index])
                    .ok()?;
                Some((
                    left.as_mut()?.as_mut_slice()[0].leaf_mut(level - 1, first)?,
                    right.as_mut()?.as_mut_slice()[0].leaf_mut(level - 1, second)?,
                ))
            }
        }
    }

    fn append(
        directory: &mut Page<'a, 'ipl, Self>,
        context: &mut KernelContext<'_>,
        level: u32,
        page: u32,
    ) -> Result<(), PoolError> {
        let index = Self::index(page, level);
        let (frame, nodes) = directory.parts_mut();
        let node = &mut nodes[0];
        match &mut node.children {
            Children::Leaves(children) => {
                debug_assert!(children[index].is_none(), "PAGED ARRAY LEAF ALREADY EXISTS");
                let backing = frame.allocate_page(context)?;
                children[index] = Some(Page::new(backing, Page::<T>::CAPACITY, T::default));
                node.populated += 1;
                Ok(())
            }
            Children::Directories(children) => {
                let child = &mut children[index];
                if child.is_none() {
                    *child = Some(Self::new(frame.allocate_page(context)?, level - 1));
                    node.populated += 1;
                }
                if let Some(child) = child {
                    Self::append(child, context, level - 1, page)?;
                }
                Ok(())
            }
        }
    }

    fn remove_page(&mut self, context: &mut KernelContext<'_>, level: u32, page: u32) -> bool {
        let index = Self::index(page, level);
        match &mut self.children {
            Children::Leaves(children) => {
                if let Some(leaf) = children[index].take() {
                    leaf.release(context, |_, _| {});
                    self.populated -= 1;
                }
            }
            Children::Directories(children) => {
                let child = &mut children[index];
                if let Some(mut directory) = child.take() {
                    if directory.as_mut_slice()[0].remove_page(context, level - 1, page) {
                        directory.release(context, |_, _| {});
                        self.populated -= 1;
                    } else {
                        *child = Some(directory);
                    }
                }
            }
        }
        self.populated == 0
    }

    fn destroy(
        &mut self,
        context: &mut KernelContext<'_>,
        remaining: &mut usize,
        release: &mut impl FnMut(T, &mut KernelContext<'_>),
    ) {
        match &mut self.children {
            Children::Directories(children) => {
                for directory in children.iter_mut().filter_map(Option::take) {
                    directory.release(context, |nodes, context| {
                        nodes[0].destroy(context, remaining, release)
                    });
                }
            }
            Children::Leaves(children) => {
                for leaf in children.iter_mut().filter_map(Option::take) {
                    leaf.release(context, |items, context| {
                        let count = items.len().min(*remaining);
                        for item in &mut items[..count] {
                            release(mem::take(item), context);
                        }
                        *remaining -= count;
                    });
                }
            }
        }
    }
}

struct PageHeader<'a, 'ipl> {
    frame: FrameRun<'a, 'ipl>,
    len: usize,
}

/// Owns one frame, with its lease and element count stored before its data.
/// Release explicitly with a kernel context so element and Pool teardown can
/// use the normal accounting path.
#[must_use]
struct Page<'a, 'ipl, T> {
    header: NonNull<PageHeader<'a, 'ipl>>,
    values: PhantomData<T>,
}

// This is the unique owner of the frame and its initialized elements.
unsafe impl<T: Send> Send for Page<'_, '_, T> {}

impl<'a, 'ipl, T> Page<'a, 'ipl, T> {
    const OFFSET: usize = size_of::<PageHeader<'a, 'ipl>>().next_multiple_of(align_of::<T>());
    const CAPACITY: usize = if size_of::<T>() == 0 {
        0
    } else {
        (PAGE_SIZE as usize).saturating_sub(Self::OFFSET) / size_of::<T>()
    };

    fn new(frame: FrameRun<'a, 'ipl>, len: usize, mut init: impl FnMut() -> T) -> Self {
        assert_eq!(frame.virtual_range().byte_len(), PAGE_SIZE);
        assert!(
            len <= Self::CAPACITY && len != 0,
            "INVALID TYPED PAGE LENGTH"
        );
        let addr = frame.virtual_range().start().get() as *mut PageHeader<'a, 'ipl>;
        // This exclusive direct-mapped frame accommodates the aligned
        // header and all elements. Neither region is accessed before init.
        unsafe {
            addr.write(PageHeader { frame, len });
            let page = Self {
                header: NonNull::new_unchecked(addr),
                values: PhantomData,
            };
            for index in 0..len {
                page.data().add(index).write(init());
            }
            page
        }
    }

    fn data(&self) -> *mut T {
        self.header
            .as_ptr()
            .cast::<u8>()
            .wrapping_add(Self::OFFSET)
            .cast()
    }

    fn as_slice(&self) -> &[T] {
        // The page owns its initialized elements for the entire borrow.
        unsafe { slice::from_raw_parts(self.data(), self.header.as_ref().len) }
    }

    fn as_mut_slice(&mut self) -> &mut [T] {
        self.parts_mut().1
    }

    fn parts_mut(&mut self) -> (&FrameRun<'a, 'ipl>, &mut [T]) {
        // Header and elements occupy disjoint parts of this exclusive frame.
        unsafe {
            let header = self.header.as_ref();
            (
                &header.frame,
                slice::from_raw_parts_mut(self.data(), header.len),
            )
        }
    }

    fn release(
        mut self,
        context: &mut KernelContext<'_>,
        release: impl FnOnce(&mut [T], &mut KernelContext<'_>),
    ) {
        release(self.as_mut_slice(), context);
        // Consuming the page leaves no outstanding element or header borrow.
        // Drop elements before returning the frame to the allocator.
        unsafe {
            let header = self.header.as_ptr().read();
            ptr::drop_in_place(ptr::slice_from_raw_parts_mut(self.data(), header.len));
            header.frame.release(context);
        }
    }
}

// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::*;
use heapless::Vec;

const PATH_TABLES: usize = 5;

pub(super) struct RootVersion {
    origin: AtomicU64,
    pub(super) history: CpuHistory,
    pub(super) active: CpuHistory,
}

impl RootVersion {
    pub(super) const fn new(origin: PhysAddr) -> Self {
        Self {
            origin: AtomicU64::new(origin.get()),
            history: CpuHistory::new(),
            active: CpuHistory::new(),
        }
    }

    fn table(&self, level: Level) -> Table {
        Table {
            origin: PhysAddr::new(self.origin.load(Ordering::Relaxed)),
            level,
        }
    }

    pub(super) fn asce(&self, level: Level) -> Asce {
        level
            .asce(self.table(level).origin)
            .with_private_space_ctl(true)
    }
}

impl AddressSpace<'_, '_> {
    pub(super) fn current_version(&self) -> &RootVersion {
        &self.roots[usize::from(self.current_root.load(Ordering::Acquire))]
    }

    pub(super) fn root(&self) -> Table {
        self.current_version().table(self.root_level)
    }

    /// The edit lock excludes other publishers and new root attachments.
    pub(super) fn publish_revocation(
        &self,
        context: &mut KernelContext<'_, SPACE_EDIT_RANK>,
        address: VirtAddr,
        leaf: Slot,
        key: (VirtAddr, NonZeroU64),
    ) -> Option<RetiredRoot> {
        let current = self.current_root.load(Ordering::Relaxed);
        if self.linkage_roots.load(Ordering::Acquire) != 0
            || self
                .current_version()
                .history
                .local(context.cpu().logical_id)
        {
            return None;
        }

        let mut path = Vec::<Table, PATH_TABLES>::new();
        let mut table = self.root();
        while table.level != leaf.table.level {
            path.push(table).unwrap();
            let child = self.dat.load(table, table.level.index(address));
            table = table.child(child, table.level.child().unwrap());
        }
        path.push(leaf.table).unwrap();

        // Omit the empty suffix. The root remains allocated even when this
        // edit removes the last mapping from the Space.
        let mut copied = path.len();
        while copied > 1 {
            let table = path[copied - 1];
            if !self.table_empty_except(table, table.level.index(address)) {
                break;
            }
            copied -= 1;
        }
        let mut requests = Vec::<_, PATH_TABLES>::new();
        for table in &path[..copied] {
            let pages = table_pages(table.level, true);
            let alignment = if table.level == Level::Page {
                NonZeroUsize::MIN
            } else {
                pages
            };
            requests.push((pages, alignment)).unwrap();
        }
        let runs = self
            .frames
            .try_allocate_dat_path::<PATH_TABLES>(context, self.pool, &requests)?;

        let mut child: Option<Table> = None;
        for (old, run) in path[..copied].iter().zip(runs).rev() {
            let table = Table {
                origin: run.physical().start(),
                level: old.level,
            };
            let changed = table.level.index(address);
            for index in 0..table.level.entries() {
                let entry = if index == changed {
                    child.map_or(table.level.invalid(), |next| table.level.table(next.origin))
                } else {
                    self.dat.load(*old, index)
                };
                self.dat.store(table, index, entry);
            }
            if table.level == Level::Page {
                for index in 0..Level::Page.entries() {
                    // The live tree owns surviving metadata exactly once.
                    // Hardware reading the retired PTEs only needs the
                    // Region pins, which the live tree keeps until purge.
                    let mapping = if index == changed {
                        None
                    } else {
                        unsafe { self.dat.region_slot(*old, index).replace(None) }
                    };
                    unsafe { self.dat.region_slot(table, index).write(mapping) };
                }
            }
            // The fully charged run becomes the live tree's table lease.
            child = Some(table);
        }

        let next = child.unwrap();
        let new_version = &self.roots[usize::from(!current)];
        new_version
            .origin
            .store(next.origin.get(), Ordering::Relaxed);
        serialize_execution();
        self.current_root.store(!current, Ordering::Release);
        Some(RetiredRoot {
            key,
            version: usize::from(current),
            path,
            leaf,
            purge: TranslationPurge::new(),
        })
    }
}

pub(super) struct RetiredRoot {
    pub(super) key: (VirtAddr, NonZeroU64),
    version: usize,
    path: Vec<Table, PATH_TABLES>,
    leaf: Slot,
    purge: TranslationPurge,
}

impl RetiredRoot {
    pub(super) fn poll<const RANK: u8>(
        &mut self,
        space: &AddressSpace<'_, '_>,
        context: &KernelContext<'_, RANK>,
    ) -> bool {
        let root = &space.roots[self.version];
        self.purge.poll(context, &root.history, &root.active)
    }

    /// Synchronous final close has exclusive ownership and no active attachments.
    pub(super) fn invalidate<const RANK: u8>(
        &self,
        space: &AddressSpace<'_, '_>,
        context: &KernelContext<'_, RANK>,
    ) {
        let root = &space.roots[self.version];
        let scope = space.invalidation_scope_for(context, &root.history);
        unsafe { dat::clear_asce(root.asce(space.root_level), scope) };
    }

    pub(super) fn release<const RANK: u8>(
        self,
        space: &AddressSpace<'_, '_>,
        context: &mut KernelContext<'_, RANK>,
    ) {
        let root = &space.roots[self.version];
        assert!(root.active.next_cpu(0).is_none());
        space.release_region(context, self.leaf);
        for table in self.path {
            space
                .dat
                .release_table(space.frames, space.pool, context, table, true);
        }
        root.history.clear();
        root.origin.store(0, Ordering::Relaxed);
    }
}

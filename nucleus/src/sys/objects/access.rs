// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::*;
use crate::mm::dat::DatError;
use crate::sys::{syscall::CallError, task::Task};

impl<'a, 'ipl> ObjectAccess<'_, 'a, 'ipl> {
    pub(crate) fn begin_space_edit(
        &mut self,
        context: &mut KernelContext<'_>,
        space_handle: Handle,
        edit: crate::hal::zarch::cpu::user::SpaceEdit,
    ) -> Result<Option<SpaceQuiesce<'a, 'ipl>>, CallError> {
        use crate::hal::zarch::cpu::user::SpaceEdit;

        let (address, region, rights) = match edit {
            SpaceEdit::Protect {
                address,
                region,
                rights,
            }
            | SpaceEdit::Replace {
                address,
                region,
                rights,
                ..
            } => (address, region, rights),
        };
        mapping_permissions(rights)?;
        let ((space, _), _, _) = self.mapping_objects(space_handle, region, rights)?;
        Ok(space.begin_edit_quiesce(context, address).transpose()?)
    }

    pub(crate) fn finish_space_edit(
        &mut self,
        context: &mut KernelContext<'_>,
        space_handle: Handle,
        edit: crate::hal::zarch::cpu::user::SpaceEdit,
        pending: &mut SpaceQuiesce<'a, 'ipl>,
    ) -> Result<Option<()>, SpaceEditError> {
        use crate::hal::zarch::cpu::user::SpaceEdit;

        match edit {
            SpaceEdit::Protect {
                address,
                region,
                rights,
            } => {
                let permissions = mapping_permissions(rights)
                    .map_err(SpaceEditError::Rejected)?;
                let ((space, _), owner, lineage) =
                    self.mapping_objects(space_handle, region, rights)
                        .map_err(SpaceEditError::Rejected)?;
                space.finish_protect_quiesced(
                    context,
                    address,
                    owner,
                    lineage,
                    permissions,
                    pending,
                )
                .map_err(|error| match error {
                    DatError::EditContended => SpaceEditError::Contended,
                    error => SpaceEditError::Rejected(error.into()),
                })
            }
            SpaceEdit::Replace {
                address,
                region,
                expected,
                rights,
            } => {
                let permissions = mapping_permissions(rights)
                    .map_err(SpaceEditError::Rejected)?;
                let ((space, _), owner, lineage) =
                    self.mapping_objects(space_handle, region, rights)
                        .map_err(SpaceEditError::Rejected)?;
                space.finish_replace_quiesced(
                    context,
                    address,
                    owner,
                    lineage,
                    expected,
                    permissions,
                    pending,
                )
                .map_err(|error| match error {
                    DatError::EditContended => SpaceEditError::Contended,
                    error => SpaceEditError::Rejected(error.into()),
                })
            }
        }
    }

    pub(in crate::sys) fn cspace_incarnation(&self) -> core::num::NonZeroU64 {
        self.slots.incarnation()
    }

    pub(in crate::sys) fn track_device(
        &self,
        device: &DeviceRef<'a, 'ipl>,
    ) -> Result<(), StatusCode> {
        let mut devices = self.slots.0.devices.borrow_mut();
        if devices.iter().any(|tracked| tracked.ptr_eq(device)) {
            return Ok(());
        }
        if devices.is_full() {
            return Err(StatusCode::LIMIT_EXCEEDED);
        }
        devices.push(device.try_clone()?).ok().unwrap();
        Ok(())
    }

    pub(in crate::sys) fn untrack_device(
        &self,
        context: &mut KernelContext<'_>,
        device: &DeviceRef<'a, 'ipl>,
    ) {
        let mut devices = self.slots.0.devices.borrow_mut();
        if let Some(index) = devices.iter().position(|tracked| tracked.ptr_eq(device)) {
            super::super::device::release(devices.swap_remove(index), context);
        }
    }

    pub(crate) fn prepare_ipc_capability(
        &mut self,
        context: &mut KernelContext<'_>,
        handle: Handle,
        rights: Rights,
    ) -> Result<Capability<'a, 'ipl>, StatusCode> {
        let (source, storage) = self.slots.get_mut_with_storage(handle)?;
        source.derive(context, storage, None, rights, None)
    }

    pub(in crate::sys) fn prepare_ipc_lend(
        &mut self,
        context: &mut KernelContext<'_>,
        transfer: affine_uf::ipc::CapabilityTransfer,
    ) -> Result<Capability<'a, 'ipl>, StatusCode> {
        let required = Rights::READ | Rights::WINDOW;
        let end = transfer.region_offset.checked_add(transfer.region_length);
        if !transfer.rights.contains(required)
            || !(required | Rights::WRITE).contains(transfer.rights)
            || transfer.region_length == 0
            || !transfer.region_length.is_multiple_of(PAGE_SIZE)
            || !transfer.region_offset.is_multiple_of(PAGE_SIZE)
        {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        let (source, storage) = self.slots.get_mut_with_storage(transfer.handle)?;
        source.require(transfer.rights)?;
        let Object::Region(region) = &source.object else {
            return Err(StatusCode::WRONG_TYPE);
        };
        if end.is_none_or(|end| end > region.get().physical().byte_len()) {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        let region = region.try_clone()?;
        match source.lineage.derive(context, storage, None) {
            Ok(lineage) => Ok(Capability {
                object: Object::Region(region),
                rights: transfer.rights,
                lineage,
            }),
            Err(status) => {
                region.release(context, |_, _| {});
                Err(status)
            }
        }
    }

    pub(crate) fn reserve_ipc_slots<const N: usize>(
        &mut self,
        indices: [Option<u32>; N],
    ) -> Result<SlotReservation<'_, 'a, 'ipl, Capability<'a, 'ipl>, N>, StatusCode> {
        self.slots.reserve(indices).map_err(Into::into)
    }

    pub fn window_bind(
        &mut self,
        context: &mut KernelContext<'_>,
        art: &mut ArtContext<'a, 'ipl>,
        thread: PublishedThread,
        region_handle: Handle,
        slot: usize,
        offset: u64,
        length: u64,
        rights: Rights,
    ) -> Result<u64, StatusCode> {
        if !rights.contains(Rights::READ)
            || rights.contains(Rights::EXEC)
            || rights.intersects(Rights::MANAGE | Rights::QUERY | Rights::DUP | Rights::REVOKE)
        {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        let cap = self.slots.get(region_handle)?;
        cap.require(Rights::WINDOW | rights)?;
        if rights.contains(Rights::WRITE) {
            cap.require(Rights::WRITE)?;
        }
        let Object::Region(region) = &cap.object else {
            return Err(StatusCode::WRONG_TYPE);
        };
        let region = region.try_clone()?;
        art.bind(
            context,
            thread,
            slot,
            region,
            &cap.lineage,
            offset,
            length,
            rights.contains(Rights::WRITE),
        )
        .map(|alet| u64::from(alet))
        .map_err(StatusCode::from)
    }

    pub fn create_port(
        &mut self,
        context: &mut KernelContext<'_>,
        funding: Handle,
        index: u32,
        rights: Rights,
        capacity: usize,
    ) -> Result<Handle, StatusCode> {
        let valid = Rights::READ
            | Rights::WRITE
            | Rights::QUERY
            | Rights::DUP
            | Rights::SET_BADGE
            | Rights::REVOKE;
        if !valid.contains(rights) || capacity > affine_uf::syscall::PORT_CAPACITY_MAX {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        self.slots.insert_from(funding, index, |cap| {
            let pool = cap.pool(Rights::MANAGE)?;
            Ok(Capability::root(
                Object::Port {
                    port: Port::allocate(context, pool, rights.contains(Rights::READ), capacity)?,
                    badge: 0,
                    receive_closed: false,
                },
                rights,
            ))
        })
    }

    pub fn derive_cap(
        &mut self,
        context: &mut KernelContext<'_>,
        source: Handle,
        index: u32,
        rights: Rights,
        new_badge: Option<u64>,
    ) -> Result<Handle, StatusCode> {
        self.slots
            .insert_from_with_storage(source, index, |cap, storage, location| {
                cap.derive(context, storage, Some(location), rights, new_badge)
            })
    }

    pub fn derive_device_extent(
        &mut self,
        context: &mut KernelContext<'_>,
        source: Handle,
        index: u32,
        rights: Rights,
        requested: EckdExtent,
    ) -> Result<Handle, StatusCode> {
        self.slots
            .insert_from_with_storage(source, index, |cap, storage, location| {
                let Object::Device { scope, .. } = cap.object else {
                    return Err(StatusCode::WRONG_TYPE);
                };
                cap.require(rights | Rights::DUP)?;
                if !scope.contains_css_extent(requested) {
                    return Err(StatusCode::MISSING_RIGHT);
                }
                let mut derived = cap.derive(context, storage, Some(location), rights, None)?;
                let Object::Device { scope, .. } = &mut derived.object else {
                    unreachable!("DERIVED DEVICE CAPABILITY CHANGED TYPE");
                };
                *scope = DeviceScope::CssExtent(requested);
                Ok(derived)
            })
    }

    #[cfg(feature = "ipl-tests")]
    pub fn ancestry(&self, handle: Handle) -> Result<(Option<u64>, usize), StatusCode> {
        let (root, depth) = self.slots.get(handle)?.lineage.ancestry();
        Ok((root.map(core::num::NonZeroU64::get), depth))
    }

    #[cfg(feature = "ipl-tests")]
    pub fn test_lineage(&self, handle: Handle) -> Result<&Lineage<'a, 'ipl>, StatusCode> {
        Ok(&self.slots.get(handle)?.lineage)
    }

    pub fn create_signal(
        &mut self,
        context: &mut KernelContext<'_>,
        funding: Handle,
        index: u32,
        rights: Rights,
    ) -> Result<Handle, StatusCode> {
        let valid = Rights::READ
            | Rights::WRITE
            | Rights::MANAGE
            | Rights::QUERY
            | Rights::DUP
            | Rights::REVOKE;
        if !valid.contains(rights) {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        self.slots.insert_from(funding, index, |cap| {
            let pool = cap.pool(Rights::MANAGE)?;
            Ok(Capability::root(
                Object::Signal(SignalRef::allocate(context, pool)?),
                rights,
            ))
        })
    }

    pub(crate) fn signal_source(
        &self,
        context: &mut KernelContext<'_>,
        signal: Handle,
        pool: Option<Handle>,
        threshold: u64,
    ) -> Result<(), StatusCode> {
        let (signal, lineage) = self.signal_authority(signal, Rights::MANAGE)?;
        let pool = pool
            .map(|handle| {
                let cap = self.slots.get(handle)?;
                Ok::<_, StatusCode>((cap.pool(Rights::QUERY)?, &cap.lineage))
            })
            .transpose()?;
        signal.set_pool_source(
            context,
            pool.map(|(pool, pool_lineage)| (pool, [lineage, pool_lineage])),
            threshold,
        )
    }

    pub(crate) fn bind_signal(
        &self,
        context: &mut KernelContext<'_>,
        signal: Handle,
        port: Handle,
        badge: u64,
        timing: &TimingFacilities,
    ) -> Result<(), StatusCode> {
        let (signal, signal_lineage) = self.signal_authority(signal, Rights::MANAGE)?;
        let (port, _, port_lineage) = self.port_authority(port, Rights::READ)?;
        signal.bind(context, port, [signal_lineage, port_lineage], badge, timing)
    }

    pub(crate) fn signal(
        &self,
        handle: Handle,
        rights: Rights,
    ) -> Result<&SignalRef<'a, 'ipl>, StatusCode> {
        Ok(self.signal_authority(handle, rights)?.0)
    }

    pub(crate) fn signal_authority(
        &self,
        handle: Handle,
        rights: Rights,
    ) -> Result<(&SignalRef<'a, 'ipl>, &Lineage<'a, 'ipl>), StatusCode> {
        let cap = self.slots.get(handle)?;
        let Object::Signal(signal) = &cap.object else {
            return Err(StatusCode::WRONG_TYPE);
        };
        cap.require(rights)?;
        Ok((signal, &cap.lineage))
    }

    pub(crate) fn port_authority(
        &self,
        handle: Handle,
        rights: Rights,
    ) -> Result<(&PortRef<'a, 'ipl>, u64, &Lineage<'a, 'ipl>), StatusCode> {
        let cap = self.slots.get(handle)?;
        let Object::Port { port, badge, .. } = &cap.object else {
            return Err(StatusCode::WRONG_TYPE);
        };
        cap.require(rights)?;
        Ok((port, *badge, &cap.lineage))
    }

    pub(crate) fn install_reply(
        &mut self,
        slot: u32,
        reply: Reply<'a, 'ipl>,
    ) -> Result<Handle, (StatusCode, Reply<'a, 'ipl>)> {
        let capability = Capability::root(Object::Reply(reply), Rights::WRITE);
        self.slots
            .insert(slot, capability)
            .map_err(|(error, capability)| {
                let Object::Reply(reply) = capability.object else {
                    unreachable!("REPLY INSERTION RETURNED A DIFFERENT OBJECT");
                };
                (error.into(), reply)
            })
    }

    pub(crate) fn send_reply(
        &mut self,
        context: &mut KernelContext<'_>,
        handle: Handle,
        words: [u64; 3],
    ) -> Result<(), CallError> {
        let cap = self.slots.get(handle)?;
        let Object::Reply(reply) = &cap.object else {
            return Err(StatusCode::WRONG_TYPE.into());
        };
        cap.require(Rights::WRITE)?;
        let timing = TimingFacilities::detect(&context.cpu().facilities);
        let result = reply.send(context, words, &timing);
        if matches!(result, Ok(()) | Err(CallError::Rejected(StatusCode::CALL_CANCELLED))) {
            let Object::Reply(reply) = self.slots.remove(handle).unwrap().object else {
                unreachable!("REPLY SLOT CHANGED WHILE EXCLUSIVELY OWNED");
            };
            reply.release(context);
        }
        result
    }

    pub fn create_space(
        &mut self,
        context: &mut KernelContext<'_>,
        funding: Handle,
        index: u32,
        rights: Rights,
    ) -> Result<Handle, StatusCode> {
        if !MANAGE_QUERY.contains(rights) {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        let dat = self.dat;
        self.slots.insert_from(funding, index, |cap| {
            let pool = cap.pool(Rights::MANAGE)?;
            let space = dat.new_space_owner(pool, context, Root::RegionFirst)?;
            Ok(Capability::root(Object::Space(space), rights))
        })
    }

    pub(crate) fn install_boot_space(
        &mut self,
        context: &mut KernelContext<'_>,
        index: u32,
        space: SpaceOwner<'a, 'ipl>,
    ) -> Result<Handle, StatusCode> {
        let capability = Capability::root(Object::Space(space), MANAGE_QUERY);
        self.slots
            .insert(index, capability)
            .map_err(|(error, capability)| {
                let Object::Space(space) = capability.object else {
                    unreachable!()
                };
                space.close(context);
                error.into()
            })
    }

    pub(crate) fn boot_space(
        &mut self,
        handle: Handle,
    ) -> Result<&mut SpaceOwner<'a, 'ipl>, StatusCode> {
        self.managed_space(handle)
    }

    pub(in crate::sys) fn install_device_inventory(
        &mut self,
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        index: u32,
    ) -> Result<Handle, StatusCode> {
        let object = Object::DeviceInventory(pool.new_incarnation(context)?);
        self.slots.insert(index, Capability::root(object, MANAGE_QUERY))
            .map_err(|(error, _)| error.into())
    }

    pub(in crate::sys) fn require_device_inventory(
        &self,
        handle: Handle,
        rights: Rights,
    ) -> Result<(), StatusCode> {
        let cap = self.slots.get(handle)?;
        if !matches!(cap.object, Object::DeviceInventory(_)) {
            return Err(StatusCode::WRONG_TYPE);
        }
        cap.require(rights)
    }

    pub(in crate::sys) fn acquire_css_device(
        &mut self,
        context: &mut KernelContext<'_>,
        inventory: Handle,
        funding: Handle,
        index: u32,
        id: u32,
        expected: u16,
    ) -> Result<Handle, StatusCode> {
        self.require_device_inventory(inventory, Rights::MANAGE)?;
        let rights = Rights::QUERY
            | Rights::DUP
            | Rights::REVOKE
            | Rights::MANAGE
            | Rights::READ
            | Rights::WRITE;
        self.slots.insert_from(funding, index, |cap| {
            let pool = cap.pool(Rights::MANAGE)?;
            let (claim, info) = crate::hal::zarch::css::Claim::acquire(id, expected)?;
            let device = crate::sys::device::Device::new_css(context, pool, claim, info)?;
            Ok(Capability::root(Object::Device { device, scope: DeviceScope::Whole }, rights))
        })
    }

    pub(in crate::sys) fn css_device_info(
        &self,
        handle: Handle,
    ) -> Result<affine_uf::device::CssDeviceInfo, StatusCode> {
        self.device_authority(handle, Rights::QUERY)
            .map(|access| access.device.get().css_info())
    }

    pub(in crate::sys) fn device_authority(
        &self,
        handle: Handle,
        rights: Rights,
    ) -> Result<crate::sys::device::Authority<'_, 'a, 'ipl>, StatusCode> {
        let cap = self.slots.get(handle)?;
        let Object::Device { device, scope } = &cap.object else {
            return Err(StatusCode::WRONG_TYPE);
        };
        cap.require(rights)?;
        Ok(crate::sys::device::Authority {
            device,
            lineage: &cap.lineage,
            scope: *scope,
        })
    }

    /// Install an initial Region grant supplied by the kernel at boot.
    pub fn install_region(
        &mut self,
        index: u32,
        region: RegionRef<'a, 'ipl>,
        rights: Rights,
    ) -> Result<Handle, (StatusCode, RegionRef<'a, 'ipl>)> {
        let valid = Rights::READ
            | Rights::WRITE
            | Rights::EXEC
            | Rights::QUERY
            | Rights::MANAGE
            | Rights::DUP
            | Rights::REVOKE
            | Rights::WINDOW;
        if !valid.contains(rights) {
            return Err((StatusCode::INVALID_ARGUMENT, region));
        }
        let cap = Capability::root(Object::Region(region), rights);
        self.slots.insert(index, cap).map_err(|(error, cap)| {
            let Object::Region(region) = cap.object else {
                unreachable!()
            };
            (error.into(), region)
        })
    }

    pub fn region_split(
        &mut self,
        context: &mut KernelContext<'_>,
        region: Handle,
        offset: u64,
        index: u32,
        funding: Handle,
    ) -> Result<Handle, StatusCode> {
        let pool = self
            .slots
            .get(funding)?
            .pool(Rights::MANAGE)?
            .duplicate(context)?;
        let result = self.slots.insert_from(region, index, |cap| {
            cap.lineage.check_live()?;
            let Object::Region(owner) = &mut cap.object else {
                return Err(StatusCode::WRONG_TYPE);
            };
            if !cap.rights.contains(Rights::MANAGE) {
                return Err(StatusCode::MISSING_RIGHT);
            }
            let lower = owner.get_mut().ok_or(StatusCode::BUSY)?;
            if offset == 0
                || offset >= lower.physical().byte_len()
                || !offset.is_multiple_of(PAGE_SIZE)
            {
                return Err(StatusCode::INVALID_ARGUMENT);
            }
            let incarnation = pool.new_incarnation(context)?;
            let upper = ObjectRef::try_new_with(context, &pool, |_| {
                lower.split_at(offset, incarnation).ok_or(StatusCode::BUSY)
            })?;
            Ok(Capability::root(Object::Region(upper), cap.rights))
        });
        pool.close(context);
        result
    }

    pub fn region_merge(
        &mut self,
        context: &mut KernelContext<'_>,
        lower: Handle,
        upper: Handle,
    ) -> Result<(), StatusCode> {
        if lower == upper {
            self.slots.get(lower)?;
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        self.slots.consume_with(lower, upper, |lower, upper| {
            if let Err(error) = lower
                .lineage
                .check_live()
                .and_then(|()| upper.lineage.check_live())
            {
                return Err((error, upper));
            }
            let Object::Region(lower_region) = &mut lower.object else {
                return Err((StatusCode::WRONG_TYPE, upper));
            };
            let Capability {
                object,
                rights,
                lineage,
            } = upper;
            let Object::Region(region) = object else {
                return Err((
                    StatusCode::WRONG_TYPE,
                    Capability {
                        object,
                        rights,
                        lineage,
                    },
                ));
            };
            let restore = |error, region, lineage| {
                (
                    error,
                    Capability {
                        object: Object::Region(region),
                        rights,
                        lineage,
                    },
                )
            };
            if !rights.contains(Rights::MANAGE) || lower.rights != rights {
                return Err(restore(StatusCode::MISSING_RIGHT, region, lineage));
            }
            let Some(lower) = lower_region.get_mut() else {
                return Err(restore(StatusCode::BUSY, region, lineage));
            };
            match lower.merge_upper(context, region) {
                Ok(()) => {
                    lineage.set_slot(context, None);
                    lineage.release(context);
                    Ok(())
                }
                Err((error, region)) => Err(restore(error, region, lineage)),
            }
        })
    }

    pub(crate) fn futex_region(
        &self,
        handle: Handle,
        offset: u64,
        right: Rights,
    ) -> Result<(&RegionRef<'a, 'ipl>, VirtAddr, &Lineage<'a, 'ipl>), StatusCode> {
        let cap = self.slots.get(handle)?;
        cap.require(right)?;
        let Object::Region(region) = &cap.object else {
            return Err(StatusCode::WRONG_TYPE);
        };
        let address = self.dat.futex_word(region.get(), offset)?;
        Ok((region, address, &cap.lineage))
    }

    pub(in crate::sys) fn region_authority(
        &self,
        handle: Handle,
        rights: Rights,
    ) -> Result<(&RegionRef<'a, 'ipl>, &Lineage<'a, 'ipl>), StatusCode> {
        let cap = self.slots.get(handle)?;
        let Object::Region(region) = &cap.object else {
            return Err(StatusCode::WRONG_TYPE);
        };
        cap.require(rights)?;
        Ok((region, &cap.lineage))
    }

    pub fn region_info(&self, handle: Handle) -> Result<(u64, u64), StatusCode> {
        let (region, _) = self.region_authority(handle, Rights::QUERY)?;
        Ok((region.get().physical().byte_len(), PAGE_SIZE))
    }

    pub fn region_load(
        &mut self,
        context: &mut KernelContext<'_>,
        handle: Handle,
        space: &AddressSpace<'_, '_>,
        source: VirtAddr,
        length: usize,
    ) -> Result<(), StatusCode> {
        if !(1..=PAGE_SIZE as usize).contains(&length) {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        let dat = self.dat;
        let region = self.writable_region_page(handle)?;
        let mut buffer = [0; PAGE_SIZE as usize];
        let contents = &mut buffer[..length];
        // Stage the entire input first. MVCOS can fault after copying a prefix.
        space
            .copy_from_user(context, contents, source)
            .map_err(|error| match error {
                UserCopyError::Address => StatusCode::INVALID_ADDRESS,
                UserCopyError::Fault { .. } => StatusCode::FAULT,
                UserCopyError::FacilityUnavailable => StatusCode::UNSUPPORTED,
                UserCopyError::Activation(error) => error.into(),
            })?;
        Ok(dat.initialize_region_page(region, contents)?)
    }

    pub fn region_zero(&mut self, handle: Handle) -> Result<(), StatusCode> {
        let dat = self.dat;
        Ok(dat.initialize_region_page(self.writable_region_page(handle)?, &[])?)
    }

    fn writable_region_page(&mut self, handle: Handle) -> Result<&mut Region, StatusCode> {
        let cap = self.slots.get_mut(handle)?;
        cap.lineage.check_live()?;
        let Object::Region(owner) = &mut cap.object else {
            return Err(StatusCode::WRONG_TYPE);
        };
        if !cap.rights.contains(Rights::WRITE) {
            return Err(StatusCode::MISSING_RIGHT);
        }
        let region = owner.get_mut().ok_or(StatusCode::BUSY)?;
        if region.physical().byte_len() != PAGE_SIZE {
            return Err(StatusCode::UNSUPPORTED);
        }
        Ok(region)
    }

    pub(crate) fn space_map(
        &mut self,
        context: &mut KernelContext<'_>,
        space: Handle,
        address: VirtAddr,
        region: Handle,
        offset: u64,
        rights: Rights,
    ) -> Result<(), CallError> {
        let permissions = mapping_permissions(rights)?;
        let ((space, _), owner, lineage) = self.mapping_objects(space, region, rights)?;
        let physical = mapping_page(owner, offset)?;
        Ok(space.map_physical_region(context, address, owner, physical, lineage, permissions)?)
    }

    pub(in crate::sys) fn fault_map_retry(
        &mut self,
        context: &mut KernelContext<'_>,
        reply: &Reply<'a, 'ipl>,
        space: Handle,
        region: Handle,
        offset: u64,
        rights: Rights,
    ) -> Result<(), CallError> {
        let port = reply.port.get();
        let notice = port.inspect_fault(context, reply.token)?;
        let (incarnation, address) = notice.mapping(rights)?;
        let permissions = mapping_permissions(rights)?;
        let ((space, space_lineage), owner, lineage) =
            self.mapping_objects(space, region, rights)?;
        if space.incarnation() != incarnation {
            return Err(StatusCode::INVALID_ARGUMENT.into());
        }
        let physical = mapping_page(owner, offset)?;
        space.map_fault_page(
            context, address, owner, physical, lineage, permissions,
            |held, leaf| {
                port.resolve_mapped_fault(held, reply.token, notice, leaf, || {
                    space_lineage.check_live()?;
                    lineage.check_live()
                })
            },
        )
    }

    pub(crate) fn space_protect(
        &mut self,
        context: &mut KernelContext<'_>,
        space: Handle,
        address: VirtAddr,
        region: Handle,
        rights: Rights,
    ) -> Result<(), CallError> {
        let permissions = mapping_permissions(rights)?;
        let ((space, _), owner, lineage) = self.mapping_objects(space, region, rights)?;
        Ok(space.protect_region(context, address, owner, lineage, permissions)?)
    }

    pub(crate) fn space_replace(
        &mut self,
        context: &mut KernelContext<'_>,
        space: Handle,
        address: VirtAddr,
        region: Handle,
        expected: u64,
        rights: Rights,
    ) -> Result<(), CallError> {
        let permissions = mapping_permissions(rights)?;
        let ((space, _), owner, lineage) = self.mapping_objects(space, region, rights)?;
        Ok(space.replace_region(context, address, owner, lineage, expected, permissions)?)
    }

    fn mapping_objects(
        &mut self,
        space: Handle,
        region: Handle,
        rights: Rights,
    ) -> Result<
        (
            (&mut SpaceOwner<'a, 'ipl>, &Lineage<'a, 'ipl>),
            &RegionRef<'a, 'ipl>,
            &Lineage<'a, 'ipl>,
        ),
        StatusCode,
    > {
        if space == region {
            self.slots.get(space)?;
            return Err(StatusCode::WRONG_TYPE);
        }
        let (space, region) = self.slots.get_pair_mut(space, region)?;
        let space = space.managed_space()?;
        let Object::Region(owner) = &region.object else {
            return Err(StatusCode::WRONG_TYPE);
        };
        region.require(rights)?;
        Ok((space, owner, &region.lineage))
    }

    pub(crate) fn space_query(
        &self,
        context: &mut KernelContext<'_>,
        handle: Handle,
        address: VirtAddr,
    ) -> Result<Mapping, CallError> {
        let cap = self.slots.get(handle).map_err(StatusCode::from)?;
        let Object::Space(space) = &cap.object else {
            return Err(StatusCode::WRONG_TYPE.into());
        };
        cap.require(Rights::QUERY)?;
        Ok(space.query(context, address)?)
    }

    pub fn space_unmap(
        &mut self,
        context: &mut KernelContext<'_>,
        handle: Handle,
        address: VirtAddr,
    ) -> Result<(), StatusCode> {
        self.managed_space(handle)?.unmap(context, address)?;
        Ok(())
    }

    pub(crate) fn managed_space(
        &mut self,
        handle: Handle,
    ) -> Result<&mut SpaceOwner<'a, 'ipl>, StatusCode> {
        self.slots.get_mut(handle)?.managed_space().map(|(space, _)| space)
    }

    pub fn create_thread(
        &mut self,
        context: &mut KernelContext<'_>,
        funding: Handle,
        index: u32,
        rights: Rights,
    ) -> Result<Handle, StatusCode> {
        if !MANAGE_QUERY.contains(rights) {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        self.slots.insert_from(funding, index, |cap| {
            let pool = cap.pool(Rights::MANAGE)?;
            let incarnation = pool.new_incarnation(context)?;
            let thread = ObjectRef::try_new_with(context, pool, |context| {
                let control = pool.allocate_page(context).map_err(|error| {
                    crate::sys::logging::log!(error);
                    StatusCode::from(error)
                })?;
                let art = match ArtContext::allocate(context, pool, self.dat) {
                    Ok(art) => art,
                    Err(error) => {
                        crate::sys::logging::log!(error);
                        unsafe { control.release(context) };
                        return Err(StatusCode::from(error));
                    }
                };
                Ok(ThreadRecord {
                    incarnation,
                    active: AtomicPtr::new(ptr::null_mut()),
                    window_inbox: AtomicPtr::new(ptr::null_mut()),
                    window_link: LinkedListAtomicLink::new(),
                    task_link: LinkedListAtomicLink::new(),
                    task_close_link: LinkedListAtomicLink::new(),
                    window_request: QSpinLock::new(None),
                    frames: pool.allocator(),
                    snapshot: QSpinLock::new(ThreadSnapshot::Inactive),
                    fault: QSpinLock::new(FaultState {
                        binding: None,
                        status: StatusCode::OK,
                        generation: 0,
                        closed: false,
                    }),
                    fault_entry: LiveUse::new(),
                    ipc_transfer_uses: [const { LiveUse::new() };
                        affine_uf::ipc::MESSAGE_TRANSFERS_MAX],
                    lend_wake: crate::sys::port::LendWake::new(),
                    setup: QSpinLock::new(ThreadSetup {
                        cpu: None,
                        control: Some(control),
                        art: Some(art),
                        configuration: None,
                    }),
                })
            })?;
            Ok(Capability::root(Object::Thread(thread), rights))
        })
    }

    #[cfg(feature = "ipl-tests")]
    pub(crate) fn take_scheduler_identity(
        &mut self,
        context: &mut KernelContext<'_>,
        handle: Handle,
    ) -> Result<ThreadRef<'a, 'ipl>, StatusCode> {
        let (identity, control, art) = self.take_unconfigured_thread(context, handle)?;
        unsafe { control.release(context) };
        unsafe { art.release(context) };
        Ok(identity)
    }

    fn take_unconfigured_thread(
        &self,
        context: &mut KernelContext<'_>,
        handle: Handle,
    ) -> Result<(ThreadRef<'a, 'ipl>, FrameRun<'a, 'ipl>, ArtContext<'a, 'ipl>), StatusCode> {
        let thread = self.thread_authority(handle, Rights::MANAGE)?;
        thread.get().setup.with(context, |setup, _| {
            setup.check_configurable()?;
            Ok((
                thread.try_clone()?,
                setup.control.take().unwrap(),
                setup.art.take().unwrap(),
            ))
        })
    }

    pub(crate) fn configure_thread(
        &mut self,
        context: &mut KernelContext<'_>,
        thread: Handle,
        target: ThreadTarget,
        budget: Handle,
        initial: InitialRegisters,
        lend_slots: u8,
    ) -> Result<(), StatusCode> {
        let thread = self.thread_authority(thread, Rights::MANAGE)?;
        thread
            .get()
            .setup
            .with(context, |setup, _| setup.check_configurable())?;
        let budget = self.slots.get(budget)?;
        budget.require(Rights::MANAGE)?;
        let Object::Budget(budget) = &budget.object else {
            return Err(StatusCode::WRONG_TYPE);
        };
        let space = match target {
            ThreadTarget::Private { space, cspace } => {
                let cspace = self.slots.get(cspace)?;
                cspace.require(Rights::MANAGE)?;
                if !matches!(cspace.object, Object::CSpace(_)) {
                    return Err(StatusCode::WRONG_TYPE);
                }
                let space = self.slots.get(space)?;
                space.require(Rights::MANAGE)?;
                let Object::Space(space) = &space.object else {
                    return Err(StatusCode::WRONG_TYPE);
                };
                space.reference().try_clone()?
            }
            ThreadTarget::Shared(task) => self.task_authority(task, Rights::MANAGE)?
                .get()
                .retain_space(context)?,
        };
        let reserved = (|| {
            let registers = initial_context(context, space.get(), initial)?;
            let identity = thread.try_clone()?;
            match Budget::bind(budget, context, initial.priority) {
                Ok(budget) => Ok((registers, identity, budget)),
                Err(error) => {
                    identity.release(context, |_, _| unreachable!("THREAD CAPABILITY LOST"));
                    Err(StatusCode::from(error))
                }
            }
        })();
        let (registers, identity, budget) = match reserved {
            Ok(reserved) => reserved,
            Err(error) => {
                space.close(context);
                return Err(error);
            }
        };

        let record = identity.get();
        let mut space = Some(space);
        let mut budget = Some(budget);
        let result = record.setup.with(context, |setup, held| {
            setup.check_configurable()?;
            let domain = match target {
                ThreadTarget::Private { cspace, .. } => {
                    // The CSpace gate protects the checked slot through commit.
                    let Ok(Capability { object: Object::CSpace(table), .. }) =
                        self.slots.remove(cspace)
                    else {
                        unreachable!("CHECKED CSPACE SLOT CHANGED");
                    };
                    ThreadDomain::Private(Task::new(
                        space.take().unwrap(),
                        ObjectSpace { table, dat: self.dat },
                    ))
                }
                ThreadTarget::Shared(task) => ThreadDomain::Shared(SharedTask::admit(
                    self.task_authority(task, Rights::MANAGE)?, &identity, held,
                )?),
            };
            let budget = budget.take().unwrap();
            let mut art = setup.art.take().unwrap();
            art.set_lend_slots(lend_slots);
            setup.cpu = Some(budget.cpu());
            setup.configuration = Some(ThreadConfiguration {
                registers,
                art,
                domain,
                priority: initial.priority,
                budget,
            });
            record.publish_snapshot(
                held, ThreadState::Configured, [initial.entry, initial.stack], 0,
            );
            Ok(())
        });
        if let Some(space) = space {
            space.close(context);
        }
        if let Some(budget) = budget {
            budget.release(context);
        }
        identity.release(context, |_, _| unreachable!("THREAD CAPABILITY LOST"));
        result
    }

    pub(crate) fn prepare_start<const RANK: u8>(
        &mut self,
        context: &mut KernelContext<'_, RANK>,
        handle: Handle,
        notify: impl FnOnce() -> Result<(), StatusCode>,
    ) -> Result<PreparedThread<'a, 'ipl>, StatusCode> {
        let cap = self.slots.get_mut(handle)?;
        cap.require(Rights::MANAGE)?;
        let Object::Thread(thread) = &mut cap.object else {
            return Err(StatusCode::WRONG_TYPE);
        };
        let record = thread.get();
        let (identity, control, configuration) = record.setup.with(context, |setup, held| {
            let configuration = setup.configuration.as_ref().ok_or_else(|| setup.inactive_status())?;
            configuration.domain.admit_start(held)?;
            let identity = thread.try_clone()?;
            // A failed notification leaves the prepared resources attached.
            if let Err(status) = notify() {
                identity.release(held, |_, _| unreachable!("THREAD CAPABILITY LOST"));
                return Err(status);
            }
            Ok((
                identity,
                setup.control.take().unwrap(),
                setup.configuration.take().unwrap(),
            ))
        })?;
        record.publish_snapshot(
            context,
            ThreadState::Runnable,
            configuration.registers.instruction_and_stack(),
            0,
        );
        Ok(PreparedThread::new(identity, control, configuration))
    }

    pub(crate) fn thread_authority(
        &self,
        handle: Handle,
        rights: Rights,
    ) -> Result<&ThreadRef<'a, 'ipl>, StatusCode> {
        let cap = self.slots.get(handle)?;
        cap.require(rights)?;
        let Object::Thread(thread) = &cap.object else {
            return Err(StatusCode::WRONG_TYPE);
        };
        Ok(thread)
    }

    pub(crate) fn bind_fault(
        &self,
        context: &mut KernelContext<'_>,
        thread: Handle,
        port: Option<Handle>,
        actions: Actions,
    ) -> Result<(), StatusCode> {
        let thread = self.thread_authority(thread, Rights::MANAGE)?;
        let target = thread.get();
        let mut binding = match port {
            Some(handle) => {
                let (port, _, lineage) = self.port_authority(handle, Rights::WRITE)?;
                let (port, lineage) = lineage.retain_with(context, || port.try_clone())?;
                Some(Binding {
                    port,
                    actions,
                    lineage,
                })
            }
            None => None,
        };
        let changed = target.fault.with(context, |fault, held| {
            if fault.closed {
                return Err(StatusCode::PEER_CLOSED);
            }
            unsafe {
                target.frames.replace_fault_use(
                    held,
                    &target.fault_entry,
                    PublishedThread(thread.published_address()),
                    fault.binding.as_ref().map(|binding| &binding.lineage),
                    binding.as_ref().map(|binding| &binding.lineage),
                )?;
            }
            core::mem::swap(&mut fault.binding, &mut binding);
            Ok(())
        });
        if let Some(binding) = binding {
            binding.release(context);
        }
        changed
    }

    pub(crate) fn set_initial_priority(
        &mut self,
        context: &mut KernelContext<'_>,
        handle: Handle,
        priority: u8,
    ) -> Result<(), StatusCode> {
        let cap = self.slots.get_mut(handle)?;
        cap.require(Rights::MANAGE)?;
        let Object::Thread(thread) = &mut cap.object else {
            return Err(StatusCode::WRONG_TYPE);
        };
        thread.get().setup.with(context, |setup, _| {
            let status = setup.inactive_status();
            let config = setup.configuration.as_mut().ok_or(status)?;
            if !config.budget.permits_priority(priority) {
                return Err(StatusCode::MISSING_RIGHT);
            }
            config.priority = priority;
            Ok(())
        })
    }

    pub(in crate::sys) fn retire_before_start(
        &self,
        context: &mut KernelContext<'_>,
        handle: Handle,
    ) -> Result<(ThreadRef<'a, 'ipl>, UnstartedRetirement<'a, 'ipl>), StatusCode> {
        let identity = self.thread_authority(handle, Rights::MANAGE)?.try_clone()?;
        if let Some(work) = identity.get().retire_before_start(context) {
            Ok((identity, work))
        } else {
            identity.release(context, |_, _| unreachable!("THREAD CAPABILITY LOST"));
            Err(StatusCode::PEER_CLOSED)
        }
    }

    pub fn create_budget(
        &mut self,
        context: &mut KernelContext<'_>,
        funding: Handle,
        index: u32,
        rights: Rights,
    ) -> Result<Handle, StatusCode> {
        if !MANAGE_QUERY.contains(rights) {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        self.slots.insert_from(funding, index, |cap| {
            let pool = cap.pool(Rights::MANAGE)?;
            let budget = Budget::allocate(context, pool)?;
            Ok(Capability::root(Object::Budget(budget), rights))
        })
    }

    pub fn configure_budget(
        &self,
        context: &mut KernelContext<'_>,
        handle: Handle,
        cpu: LogicalCpuId,
        quota: u64,
        period: u64,
        ceiling: u8,
    ) -> Result<(), StatusCode> {
        let cap = self.slots.get(handle)?;
        let Object::Budget(budget) = &cap.object else {
            return Err(StatusCode::WRONG_TYPE);
        };
        cap.require(Rights::MANAGE)?;
        Ok(budget
            .get()
            .configure(context, cpu, quota, period, ceiling)?)
    }

    pub fn create_cspace(
        &mut self,
        context: &mut KernelContext<'_>,
        funding: Handle,
        index: u32,
        rights: Rights,
        size: CSpaceSize,
    ) -> Result<Handle, StatusCode> {
        if !MANAGE_QUERY.contains(rights) {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        self.slots.insert_from(funding, index, |cap| {
            let pool = cap.pool(Rights::MANAGE)?;
            let cspace = OwnedCSpace::new(context, pool, size)?;
            Ok(Capability::root(Object::CSpace(cspace), rights))
        })
    }

    pub(in crate::sys) fn prepare_cspace(
        &self,
        context: &mut KernelContext<'_>,
        create: CSpaceCreation,
    ) -> Result<OwnedCSpace<'a, 'ipl>, StatusCode> {
        if !MANAGE_QUERY.contains(create.rights) {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        let pool = self.slots.get(create.funding)?.pool(Rights::MANAGE)?;
        self.slots.check_vacant(create.slot)?;
        if create.size.initial > create.size.maximum {
            return Err(StatusCode::LIMIT_EXCEEDED);
        }
        OwnedCSpace::new(context, pool, CSpaceSize {
            initial: 0,
            maximum: create.size.maximum,
        })
    }

    pub(in crate::sys) fn publish_cspace(
        &mut self,
        context: &mut KernelContext<'_>,
        allocator: &FrameAllocator<'_>,
        create: CSpaceCreation,
        draft: &mut Option<OwnedCSpace<'a, 'ipl>>,
        caller_open: impl FnOnce() -> bool,
    ) -> Result<Handle, CallError> {
        allocator.try_publication_barrier(context, || {
            if !caller_open() {
                return Err(StatusCode::CANCELLED.into());
            }
            self.slots.insert_from(create.funding, create.slot, |cap| {
                cap.pool(Rights::MANAGE)?;
                let cspace = draft.take().unwrap();
                Ok::<_, CallError>(Capability::root(Object::CSpace(cspace), create.rights))
            })
        }).ok_or(CallError::Contended)?
    }

    pub(crate) fn grow_cspace(
        &mut self,
        context: &mut KernelContext<'_>,
        handle: Handle,
        count: u32,
    ) -> Result<(), CallError> {
        let mut slots = self
            .slots
            .get(handle)?
            .managed_cspace()?
            .try_access()
            .ok_or(CallError::Contended)?;
        Ok(slots.grow(context, count)?)
    }

    pub(in crate::sys) fn reserve_cspace_growth(
        &self,
        handle: Handle,
        count: u32,
    ) -> Result<Option<CSpaceGrowth<'a, 'ipl>>, CallError> {
        let slots = self.slots.get(handle)?.managed_cspace()?.try_access()
            .ok_or(CallError::Contended)?;
        Ok(slots.reserve_growth(count)?)
    }

    pub(in crate::sys) fn publish_cspace_growth(
        &self,
        context: &mut KernelContext<'_>,
        allocator: &FrameAllocator<'_>,
        handle: Handle,
        growth: &mut CSpaceGrowth<'a, 'ipl>,
        caller_open: impl FnOnce() -> bool,
    ) -> Result<bool, CallError> {
        let cap = self.slots.get(handle)?;
        let mut slots = cap.managed_cspace()?.try_access().ok_or(CallError::Contended)?;
        allocator.try_publication_barrier(context, || {
            if !caller_open() {
                return Err(StatusCode::CANCELLED.into());
            }
            cap.require(Rights::MANAGE)?;
            Ok(slots.publish_growth(growth)?)
        }).ok_or(CallError::Contended)?
    }

    pub(in crate::sys) fn with_cspace_growth(
        &self,
        handle: Handle,
        growth: &mut CSpaceGrowth<'a, 'ipl>,
        reserve: impl FnOnce(
            &CSpace<'a, 'ipl, Capability<'a, 'ipl>>,
            &mut CSpaceGrowth<'a, 'ipl>,
        ) -> Result<bool, CallError>,
    ) -> Result<Option<bool>, CallError> {
        let slots = self.slots.get(handle)?.managed_cspace()?.try_access()
            .ok_or(CallError::Contended)?;
        if slots.growth_base(growth.target())? == growth.base() {
            reserve(&slots, growth).map(Some)
        } else {
            Ok(None)
        }
    }

    pub(crate) fn move_cap(
        &mut self,
        context: &mut KernelContext<'_>,
        source: Handle,
        from: Option<Handle>,
        to: Option<Handle>,
        index: u32,
    ) -> Result<Handle, CallError> {
        if from.is_none() && to == Some(source) {
            self.slots.get(source)?;
            return Err(StatusCode::INVALID_ARGUMENT.into());
        }
        if to.is_none() && from.is_some_and(|table| table.index() == index) {
            return Err(StatusCode::BUSY.into());
        }

        let record = |table: Handle| -> Result<_, StatusCode> {
            self.slots.get(table)?.managed_cspace().map(NonNull::from)
        };
        let source_table = from.map(record).transpose()?;
        let target_table = to.map(record).transpose()?;

        // The active table gate keeps both descriptors pinned and excludes
        // any concurrent move or close of their sole administration handles.
        let acquire = |table: Option<NonNull<CSpaceRecord<'a, 'ipl>>>| {
            table.map(|record| unsafe { record.as_ref() }.try_access().ok_or(CallError::Contended))
                .transpose()
        };
        let mut source_access = acquire(source_table)?;
        if source_table == target_table {
            let table = source_access.as_deref_mut().unwrap_or(&mut *self.slots);
            table.get(source)?.lineage.check_live()?;
            let moved = table.move_within(source, index)?;
            let (cap, location) = table.locate(moved)?;
            cap.lineage.set_slot(context, Some(location));
            return Ok(moved);
        }
        let mut target_access = acquire(target_table)?;
        let (source_slots, target_slots) =
            match (source_access.as_deref_mut(), target_access.as_deref_mut()) {
                (Some(from), Some(to)) => (from, to),
                (Some(from), None) => (from, &mut *self.slots),
                (None, Some(to)) => (&mut *self.slots, to),
                (None, None) => unreachable!("DISTINCT CSPACES REQUIRE AT LEAST ONE NESTED TABLE"),
            };
        source_slots.get(source)?.lineage.check_live()?;
        let moved = source_slots.move_to(source, target_slots, index)?;
        let (cap, location) = target_slots.locate(moved)?;
        cap.lineage.set_slot(context, Some(location));
        Ok(moved)
    }

    pub fn info(
        &self,
        context: &mut KernelContext<'_>,
        handle: Handle,
    ) -> Result<(ObjectType, Rights, u64), StatusCode> {
        let cap = self.slots.get(handle)?;
        cap.require(Rights::QUERY)?;
        let (kind, incarnation) = match &cap.object {
            Object::Pool(pool) => (ObjectType::Pool, pool.info(context)?.incarnation),
            Object::Region(region) => (ObjectType::Region, region.get().incarnation()),
            Object::Space(space) => (ObjectType::Space, space.incarnation().get()),
            Object::CSpace(cspace) => (ObjectType::CSpace, cspace.incarnation()),
            Object::Budget(budget) => (ObjectType::Budget, budget.get().incarnation()),
            Object::Port { port, .. } => (ObjectType::Port, port.get().incarnation()),
            Object::Signal(signal) => (ObjectType::Signal, signal.incarnation()),
            Object::Device { device, .. } => (ObjectType::Device, device.get().incarnation),
            Object::DeviceInventory(incarnation) => (ObjectType::DeviceInventory, *incarnation),
            Object::Reply(_) => return Err(StatusCode::MISSING_RIGHT),
            Object::Thread(thread) => (ObjectType::Thread, thread.get().incarnation),
            Object::Task(task) => (ObjectType::Task, task.get().incarnation),
        };
        Ok((kind, cap.rights, incarnation))
    }

    pub fn pool_split(
        &mut self,
        context: &mut KernelContext<'_>,
        parent: Handle,
        quota: u64,
        index: u32,
        rights: Rights,
    ) -> Result<Handle, StatusCode> {
        if !POOL_RIGHTS.contains(rights) {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        self.slots.insert_from(parent, index, |cap| {
            let parent = cap.pool(Rights::MANAGE | rights)?;
            let pool = parent.split(context, quota)?;
            Ok(Capability::root(Object::Pool(pool), rights))
        })
    }

    pub fn pool_merge(
        &self,
        context: &mut KernelContext<'_>,
        parent: Handle,
        child: Handle,
    ) -> Result<(), StatusCode> {
        let parent = self.slots.get(parent)?.pool(Rights::MANAGE)?;
        let child = self.slots.get(child)?.pool(Rights::MANAGE)?;
        Ok(parent.merge(context, child)?)
    }

    pub fn pool_usage(
        &self,
        context: &mut KernelContext<'_>,
        handle: Handle,
    ) -> Result<PoolUsage, StatusCode> {
        let pool = self.slots.get(handle)?.pool(Rights::QUERY)?;
        Ok(pool.usage(context)?)
    }

    pub fn close(
        &mut self,
        context: &mut KernelContext<'_>,
        handle: Handle,
    ) -> Result<(), StatusCode> {
        if let Some(work) = self.begin_close(context, handle)? {
            work.drain(context);
        }
        Ok(())
    }

    pub(in crate::sys) fn begin_close(
        &mut self,
        context: &mut KernelContext<'_>,
        handle: Handle,
    ) -> Result<Option<ObjectRetirement<'a, 'ipl>>, StatusCode> {
        if self
            .slots
            .get(handle)?
            .lineage
            .active_revocation()
            .is_some()
        {
            return Err(StatusCode::BUSY);
        }
        // Removing the slot advances its generation. The retirement
        // cursor owns any unfinished work without holding this CSpace gate.
        let mut work = ObjectRetirement::new();
        self.slots.remove(handle)?.retire(context, &mut work);
        Ok((!work.is_empty()).then_some(work))
    }

    pub(crate) fn revoke(
        &self,
        context: &mut KernelContext<'_>,
        handle: Handle,
        close: bool,
    ) -> Result<Option<Revocation<'a, 'ipl>>, StatusCode> {
        let cap = self.slots.get(handle)?;
        if close {
            return Ok(cap.lineage.resume_revocation());
        }
        cap.require(Rights::REVOKE)?;
        Revocation::begin(context, &cap.lineage)
    }

    #[cfg(feature = "ipl-tests")]
    pub fn retire_revoked(
        &mut self,
        context: &mut KernelContext<'_>,
        table: Option<Handle>,
        target: CapabilitySlot,
        branch: &Lineage<'a, 'ipl>,
    ) -> Result<bool, StatusCode> {
        let mut nested;
        let slots = if let Some(table) = table {
            nested = self.slots.get(table)?.managed_cspace()?.access();
            &mut *nested
        } else {
            &mut *self.slots
        };
        if slots.incarnation() != target.cspace {
            return Ok(false);
        }
        let Ok((capability, location)) = slots.locate(target.handle) else {
            return Ok(false);
        };
        if !capability.lineage.revoked_by(branch) {
            return Ok(false);
        }
        assert_eq!(capability.lineage.slot(context), Some(location));
        let mut pending = ObjectRetirement::new();
        slots.remove(target.handle)?.retire(context, &mut pending);
        pending.drain(context);
        Ok(true)
    }
}

impl<'a, 'ipl> PreparedThread<'a, 'ipl> {
    pub(in crate::sys) fn initial(
        context: &mut KernelContext<'_>,
        handle: Handle,
        task: Task<'a, 'ipl>,
        registers: Context,
        priority: u8,
        budget: BoundBudget<'a, 'ipl>,
    ) -> Result<Self, StatusCode> {
        let reserved = task
            .objects
            .access()
            .take_unconfigured_thread(context, handle);
        match reserved {
            Ok((identity, control, art)) => Ok(Self::new(
                identity,
                control,
                ThreadConfiguration {
                    registers,
                    art,
                    domain: ThreadDomain::Private(task),
                    priority,
                    budget,
                },
            )),
            Err(status) => {
                budget.release(context);
                task.destroy(context);
                Err(status)
            }
        }
    }
}

fn mapping_page(
    owner: &RegionRef<'_, '_>,
    offset: u64,
) -> Result<affine_uf::address::PhysRange, StatusCode> {
    use affine_uf::address::{PhysAddr, PhysRange};

    let extent = owner.get().physical();
    if offset >= extent.byte_len() || !offset.is_multiple_of(PAGE_SIZE) {
        return Err(StatusCode::INVALID_ADDRESS);
    }
    PhysRange::from_start_len(PhysAddr::new(extent.start().get() + offset), PAGE_SIZE)
        .map_err(|_| StatusCode::INVALID_ADDRESS)
}

fn initial_context(
    context: &mut KernelContext<'_>,
    space: &AddressSpace<'_, '_>,
    initial: InitialRegisters,
) -> Result<Context, StatusCode> {
    let entry = VirtAddr::new(initial.entry);
    let stack = VirtAddr::new(initial.stack);
    if initial.entry >= KERNEL_VIRTUAL_OFFSET
        || !initial.entry.is_multiple_of(2)
        || !space
            .mapping(context, entry)
            .is_some_and(|mapping| mapping.executable)
    {
        return Err(StatusCode::INVALID_ADDRESS);
    }
    if initial.stack != 0 {
        let last = initial
            .stack
            .checked_add(STACK_FRAME_SIZE as u64 - 1)
            .filter(|address| *address < KERNEL_VIRTUAL_OFFSET)
            .ok_or(StatusCode::INVALID_ADDRESS)?;
        if !initial.stack.is_multiple_of(8)
            || initial.stack / PAGE_SIZE != last / PAGE_SIZE
            || !space
                .mapping(context, stack)
                .is_some_and(|mapping| mapping.writable && !mapping.executable)
        {
            return Err(StatusCode::INVALID_ADDRESS);
        }
    }

    Ok(Context::new(entry, stack, initial.arguments))
}

// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{Deadline, Delivery, LentWindows, Port, PortRef, Request, Thread, Wait, WaitTarget};
use crate::{
    hal::zarch::cpu::clock::TimingFacilities,
    mm::{dat::UserCopyError, lineage::Lineage},
    sync::KernelContext,
    sys::{
        objects::{IpcTransfers, PublishedThread, close_thread, release_ipc_transfers},
        port::{CallPayload, LendTarget, RecordReceive},
    },
};
use affine_abi::{
    address::VirtAddr,
    ipc::{
        LentWindow, MESSAGE_HEADER_BYTES, MESSAGE_RECORD_MAX_BYTES, MESSAGE_TRANSFERS_MAX,
        MessageRecord, TransferMode,
    },
    object::{Handle, Rights},
    status::StatusCode,
};

impl<'a, 'ipl> Thread<'a, 'ipl> {
    /// The running Thread owns the idle wait and pins its storage.
    pub(super) unsafe fn submit_record_call(
        &mut self,
        context: &mut KernelContext<'_>,
        wait: *mut Wait<'a, 'ipl>,
        handle: Handle,
        address: u64,
        length: u64,
        deadline_ns: u64,
        timing: &TimingFacilities,
    ) -> Result<Option<Delivery>, StatusCode> {
        let deadline = Deadline::decode(deadline_ns)?;
        let generation = self.next_wait_generation()?;
        let length = usize::try_from(length).map_err(|_| StatusCode::INVALID_ARGUMENT)?;
        if !(MESSAGE_HEADER_BYTES..=MESSAGE_RECORD_MAX_BYTES).contains(&length) {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        let mut bytes = [0; MESSAGE_RECORD_MAX_BYTES];
        Self::primary_space(&self.space, &self.art)
            .copy_from_user(context, &mut bytes[..length], VirtAddr::new(address))
            .map_err(user_copy_status)?;
        let message =
            MessageRecord::from_send_bytes(&bytes[..length]).ok_or(StatusCode::INVALID_ARGUMENT)?;
        let view = message.view().ok_or(StatusCode::INVALID_ARGUMENT)?;
        let mut transfers: IpcTransfers<'a, 'ipl> = [const { None }; MESSAGE_TRANSFERS_MAX];
        let mut objects = self.objects.access();
        let (port, badge, lineage) = objects.port_authority(handle, Rights::WRITE)?;
        let (port, lineage) = lineage.retain_with(context, || port.try_clone())?;
        let target = WaitTarget::Port(port, lineage);
        let prepared = (|| {
            for (position, transfer) in view.transfers().enumerate() {
                let transfer = transfer.ok_or(StatusCode::INVALID_ARGUMENT)?;
                transfers[position] = Some(match transfer.mode {
                    TransferMode::Copy => {
                        objects.prepare_ipc_capability(context, transfer.handle, transfer.rights)?
                    }
                    TransferMode::Lend if crate::sys::machine::art_verified() => {
                        objects.prepare_ipc_lend(context, transfer)?
                    }
                    TransferMode::Lend => return Err(StatusCode::UNSUPPORTED),
                });
            }
            Ok(())
        })();
        drop(objects);
        if let Err(status) = prepared {
            release_ipc_transfers(context, transfers);
            target.release(context);
            return Err(status);
        }

        // Until the Port links the wait, a revoker can only mark it revoked.
        let node = unsafe { &*wait };
        node.message.set(Some(message));
        node.revoked
            .store(false, core::sync::atomic::Ordering::Release);
        let result = unsafe { target.register_transfers(context, wait, &transfers) };
        node.transfers.set(transfers);
        let result = result.and_then(|()| unsafe {
            target.queue().submit(
                context,
                wait,
                Request::CallRecord { badge },
                deadline,
                timing,
            )
        });
        match result {
            Ok(true) => {
                self.park_wait(target, generation, deadline);
                Ok(None)
            }
            result => {
                // Keep the Port pinned until both wait publications are gone.
                let transfers = unsafe { node.take_transfers(context) };
                unsafe { target.lineage().unregister_use(context, &node.revocation) };
                node.message.set(None);
                release_ipc_transfers(context, transfers);
                target.release(context);
                result.and(Err(StatusCode::INTERNAL_FAILURE))
            }
        }
    }

    /// The running Thread owns the idle wait and pins its storage.
    pub(super) unsafe fn receive_record(
        &mut self,
        context: &mut KernelContext<'_>,
        wait: *mut Wait<'a, 'ipl>,
        handle: Handle,
        address: u64,
        capacity: u64,
        slots_address: u64,
        deadline_ns: u64,
        timing: &TimingFacilities,
    ) -> Result<Option<Delivery>, StatusCode> {
        if self.reply.is_some() {
            return Err(StatusCode::BUSY);
        }
        let generation = self.next_wait_generation()?;
        let deadline = Deadline::decode(deadline_ns)?;
        let slots = if slots_address == 0 {
            [None; MESSAGE_TRANSFERS_MAX]
        } else {
            let mut bytes = [[0_u8; size_of::<u32>()]; MESSAGE_TRANSFERS_MAX];
            Self::primary_space(&self.space, &self.art)
                .copy_from_user(
                    context,
                    bytes.as_flattened_mut(),
                    VirtAddr::new(slots_address),
                )
                .map_err(user_copy_status)?;
            bytes.map(|slot| Some(u32::from_be_bytes(slot)))
        };
        let objects = self.objects.access();
        let (port, _, lineage) = objects.port_authority(handle, Rights::READ)?;
        let (port, lineage) = lineage.retain_with(context, || port.try_clone())?;
        drop(objects);

        let receive = RecordReceive {
            address,
            capacity,
            slots,
        };
        let target = WaitTarget::Port(port, lineage);
        let node = unsafe { &*wait };
        let result = unsafe {
            target
                .register(context, wait)
                .and_then(|()| target.queue().receive(context, wait, deadline, timing))
        };
        match result {
            Ok(None) => {
                node.record_receive.set(Some(receive));
                self.park_wait(target, generation, deadline);
                Ok(None)
            }
            Ok(Some(Delivery::CallRecord { token })) => {
                unsafe { target.lineage().unregister_use(context, &node.revocation) };
                let WaitTarget::Port(port, lineage) = target else {
                    unreachable!("RECORD RECEIVE COMPLETED ON A SIGNAL");
                };
                self.wait_generation = generation;
                self.receive_record_call(context, port, lineage, token, receive)
                    .map(Some)
            }
            result => self.finish_receive(
                context,
                target,
                &node.revocation,
                generation,
                deadline,
                result,
            ),
        }
    }

    pub(super) fn receive_record_call(
        &mut self,
        context: &mut KernelContext<'_>,
        port: PortRef<'a, 'ipl>,
        lineage: Lineage<'a, 'ipl>,
        token: u64,
        receive: RecordReceive,
    ) -> Result<Delivery, StatusCode> {
        let timing = TimingFacilities::detect(&context.cpu().facilities);
        let mut authority = Some(lineage);
        let mut lent = 0;
        let result = port
            .get()
            .take_call_record(context, token)
            .and_then(|mut payload| {
                let result = self.deliver_record(
                    context,
                    &port,
                    &mut authority,
                    token,
                    receive,
                    &mut payload,
                    &timing,
                    &mut lent,
                );
                release_ipc_transfers(context, payload.transfers);
                result
            });
        if let Some(lineage) = authority {
            lineage.release(context);
        }
        match result {
            Ok(()) => {
                if lent != 0 {
                    self.lent = Some(LentWindows {
                        port: port.get().incarnation(),
                        token,
                        slots: lent,
                    });
                }
                Ok(self.arm_reply(port, token, 0, Delivery::CallRecord { token }))
            }
            Err(status) => {
                self.art.detach_lent(context, lent);
                Self::fail_record_call(context, port, token, status, &timing)
            }
        }
    }

    fn deliver_record(
        &mut self,
        context: &mut KernelContext<'_>,
        port: &PortRef<'a, 'ipl>,
        authority: &mut Option<Lineage<'a, 'ipl>>,
        token: u64,
        receive: RecordReceive,
        payload: &mut CallPayload<'a, 'ipl>,
        timing: &TimingFacilities,
        lent: &mut u8,
    ) -> Result<(), StatusCode> {
        if payload.message.as_bytes().len() as u64 > receive.capacity {
            return Err(StatusCode::BUFFER_TOO_SMALL);
        }

        let view = payload.message.view().ok_or(StatusCode::INTERNAL_FAILURE)?;
        let mut records = [None; MESSAGE_TRANSFERS_MAX];
        let mut indices = [None; MESSAGE_TRANSFERS_MAX];
        let mut lend_count = 0;
        for (position, record) in view.transfers().enumerate() {
            let record = record.ok_or(StatusCode::INTERNAL_FAILURE)?;
            match record.mode {
                TransferMode::Copy => {
                    indices[position] =
                        Some(receive.slots[position].ok_or(StatusCode::INVALID_HANDLE)?);
                }
                TransferMode::Lend => lend_count += 1,
            }
            records[position] = Some(record);
        }
        let available = self.art.lend_slots();
        if lend_count > available.count_ones() {
            return Err(StatusCode::NO_WINDOW_SLOT);
        }
        if lend_count != 0 && self.lent.is_some() {
            return Err(StatusCode::BUSY);
        }
        let owner = self.identity.as_ref().map(PublishedThread::from_ref);
        let mut objects = self.objects.access();
        let mut reservation = objects.reserve_ipc_slots(indices)?;
        if lend_count != 0 {
            let cpu = crate::hal::zarch::cpu::inventory::CPUS
                .online(context.cpu().logical_id)
                .ok_or(StatusCode::INTERNAL_FAILURE)?;
            let receiver = self
                .identity
                .as_ref()
                .ok_or(StatusCode::UNSUPPORTED)?
                .try_clone()?;
            let port_ref = match port.try_clone() {
                Ok(port) => port,
                Err(error) => {
                    close_thread(context, receiver);
                    return Err(error.into());
                }
            };
            // Order cleanup before the first ART bind, including when the
            // caller times out during preparation or output copy.
            port.get().begin_lend(
                context,
                token,
                timing,
                LendTarget {
                    receiver,
                    cpu,
                    port: port_ref,
                },
            )?;
        }
        let mut handles = [0; MESSAGE_TRANSFERS_MAX];
        for (position, record) in records.into_iter().enumerate() {
            let Some(record) = record else { continue };
            let transfer = payload.transfers[position]
                .as_ref()
                .ok_or(StatusCode::INTERNAL_FAILURE)?;
            transfer.lineage().check_live()?;
            match record.mode {
                TransferMode::Copy => {
                    let location = reservation
                        .location(position)
                        .ok_or(StatusCode::INTERNAL_FAILURE)?;
                    transfer.lineage().set_slot(context, Some(location));
                    handles[position] = location.handle.raw();
                }
                TransferMode::Lend => {
                    let owner = owner.ok_or(StatusCode::UNSUPPORTED)?;
                    let slot = (available & !*lent).trailing_zeros();
                    let region = transfer.lend_region()?;
                    let alet = self.art.bind(
                        context,
                        owner,
                        slot as usize,
                        region,
                        transfer.lineage(),
                        record.region_offset,
                        record.region_length,
                        record.rights.contains(Rights::WRITE),
                    )?;
                    *lent |= 1 << slot;
                    handles[position] = LentWindow { slot, alet }.raw();
                }
            }
        }
        payload
            .message
            .set_received(payload.badge, handles)
            .ok_or(StatusCode::INTERNAL_FAILURE)?;

        // The CSpace gate excludes other handle users and revocation's slot
        // removal until the whole delivery commits or rolls back.
        reservation.expose();
        Self::primary_space(&self.space, &self.art)
            .copy_to_user(
                context,
                VirtAddr::new(receive.address),
                payload.message.as_bytes(),
            )
            .map_err(user_copy_status)?;
        let lineage = authority
            .take()
            .expect("RECORD DELIVERY OWNS REPLY AUTHORITY");
        Port::attach_reply_authority(
            port,
            context,
            token,
            lineage,
            Some((&payload.transfers, timing)),
        )?;
        // Lent Regions remain pinned by their windows and never occupy CSpace slots.
        let mut copies = core::array::from_fn(|position| {
            indices[position].and_then(|_| payload.transfers[position].take())
        });
        reservation.install(&mut copies);
        Ok(())
    }

    pub(super) fn reject_record_call(
        &mut self,
        context: &mut KernelContext<'_>,
        port: PortRef<'a, 'ipl>,
        lineage: Lineage<'a, 'ipl>,
        token: u64,
    ) -> Result<Delivery, StatusCode> {
        let timing = TimingFacilities::detect(&context.cpu().facilities);
        lineage.release(context);
        Self::fail_record_call(context, port, token, StatusCode::INVALID_ARGUMENT, &timing)
    }

    fn fail_record_call(
        context: &mut KernelContext<'_>,
        port: PortRef<'a, 'ipl>,
        token: u64,
        status: StatusCode,
        timing: &TimingFacilities,
    ) -> Result<Delivery, StatusCode> {
        let _ = port.get().reply(context, token, Err(status), timing);
        port.release(context, |_, _| {});
        Err(status)
    }
}

impl<'a, 'ipl> WaitTarget<'a, 'ipl> {
    /// The submitting Thread owns the idle wait and retains this Port.
    unsafe fn register_transfers(
        &self,
        context: &mut KernelContext<'_>,
        wait: *mut Wait<'a, 'ipl>,
        transfers: &IpcTransfers<'a, 'ipl>,
    ) -> Result<(), StatusCode> {
        let Self::Port(port, _) = self else {
            unreachable!("RECORD TRANSFERS REQUIRE A PORT");
        };
        let node = unsafe { &*wait };
        let target = crate::mm::lineage::PublishedUse::PortWait(
            port.published_address(),
            core::ptr::NonNull::from(node).cast(),
        );
        unsafe { self.register(context, wait)? };
        for (position, transfer) in transfers.iter().enumerate() {
            if let Some(transfer) = transfer {
                let entry = node
                    .transfer_use(position)
                    .ok_or(StatusCode::INTERNAL_FAILURE)?;
                unsafe { transfer.lineage().register_use(context, entry, target)? };
            }
        }
        Ok(())
    }
}

fn user_copy_status(error: UserCopyError) -> StatusCode {
    match error {
        UserCopyError::Address => StatusCode::INVALID_ADDRESS,
        UserCopyError::Fault { .. } => StatusCode::FAULT,
        UserCopyError::FacilityUnavailable => StatusCode::UNSUPPORTED,
        UserCopyError::Activation(error) => error.into(),
    }
}

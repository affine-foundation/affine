// SPDX-License-Identifier: Apache-2.0

use super::{Image, Process, Slots, close, create, grant, handle, image::PAGE};
use affine_uf::{
    device::{CssDeviceInfo, EckdExtent},
    object::{Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{
        CAP_DUP, CAP_REVOKE, DEVICE_CSS_INFO, DEVICE_FENCE, DEVICE_RESET, POOL_USAGE, PORT_RECV,
        REGION_MERGE, REGION_SPLIT, REGION_ZERO, SPACE_MAP, SPACE_UNMAP, THREAD_YIELD,
    },
};
use affine_demo::{
    control::{NULL, now},
    evidence::{self, BLOCK_BYTES, LABEL_READ, Samples},
};
use affine_uf::{
    css,
    dasd::{Read, ReadRecords},
    syscall,
};

const DRIVER_RIGHTS: Rights = Rights::READ.union(Rights::WRITE).union(Rights::MANAGE);
const OUTPUT: u64 = 0x00A0_0000;
const DMA_BYTES: u64 = 2 * PAGE;
const EXEC_CHECK: u64 = OUTPUT + DMA_BYTES;
const TRACK: EckdExtent = EckdExtent::new(0, 1).unwrap();
const READ_TIMEOUT_NS: u64 = 2_000_000_000;
const FAULT_ARM_NS: u64 = 200_000_000;
const CHANNEL_START_GRACE_NS: u64 = 50_000_000;
const RECOVERY_LIMIT_NS: u64 = 4_000_000_000;
const RECOVERY_POLL_NS: u64 = 5_000_000;

struct Driver {
    process: Process,
    branch: Handle,
    witness: Handle,
    baseline: [u64; 3],
}

pub(super) struct Storage<'a> {
    pool: Handle,
    space: Handle,
    disk: Handle,
    image: &'a Image,
    buffer: Handle,
    cpu: u16,
    driver: Option<Driver>,
    requests: Handle,
    recovery_wait: Handle,
    info: CssDeviceInfo,
    generation: u64,
    checks: u64,
    record: [u8; LABEL_READ.count as usize],
    reads: u64,
    last_read_ns: u64,
    separate: Samples,
    chained: Samples,
    fence_ns: u64,
    restart_ns: u64,
    fault_status: StatusCode,
}

impl<'a> Storage<'a> {
    pub(super) fn open(
        pool: Handle,
        space: Handle,
        disk: Handle,
        image: &'a Image,
        slots: &mut Slots,
        cpu: u16,
    ) -> Result<Self, StatusCode> {
        let info = CssDeviceInfo::from_words(syscall::call(DEVICE_CSS_INFO, disk, [0; 4])?)
            .ok_or(StatusCode::INTERNAL_FAILURE)?;
        let requests = create(
            pool,
            slots,
            ObjectType::Port,
            Rights::READ | Rights::WRITE | Rights::DUP,
            0,
        )?;
        let recovery_wait = create(pool, slots, ObjectType::Port, Rights::READ, 0)?;
        let buffer = image.scratch().ok_or(StatusCode::INVALID_HANDLE)?;
        let mut storage = Self {
            pool,
            space,
            disk,
            image,
            buffer,
            cpu,
            info,
            requests,
            recovery_wait,
            driver: None,
            generation: 0,
            checks: 0,
            record: [0; LABEL_READ.count as usize],
            reads: 0,
            last_read_ns: 0,
            separate: Samples::default(),
            chained: Samples::default(),
            fence_ns: 0,
            restart_ns: 0,
            fault_status: StatusCode::WOULD_BLOCK,
        };
        storage.start(slots)?;
        Ok(storage)
    }

    pub(super) fn request_port(&self) -> Handle {
        self.requests
    }

    fn map(&self, address: u64, offset: u64, rights: Rights) -> Result<(), StatusCode> {
        syscall::call(
            SPACE_MAP,
            self.space,
            [address, self.buffer.raw(), offset, u64::from(rights.bits())],
        )
        .map(|_| ())
    }

    fn unmap(&self, address: u64, bytes: u64) -> Result<(), StatusCode> {
        syscall::call(SPACE_UNMAP, self.space, [address, bytes, 0, 0]).map(|_| ())
    }

    fn usage(&self) -> Result<[u64; 3], StatusCode> {
        syscall::call(POOL_USAGE, self.pool, [0; 4])
    }

    fn start(&mut self, slots: &mut Slots) -> Result<(), StatusCode> {
        let baseline = self.usage()?;
        let buffer = self.buffer;
        let upper = handle(
            REGION_SPLIT,
            buffer,
            [PAGE, slots.take()?, self.pool.raw(), 0],
        )?;
        for region in [buffer, upper] {
            syscall::call(REGION_ZERO, region, [0; 4])?;
        }
        syscall::call(REGION_MERGE, buffer, [upper.raw(), 0, 0, 0])?;
        slots.put(upper.index())?;
        for offset in [0, PAGE] {
            self.map(OUTPUT + offset, offset, Rights::READ)?;
        }
        let branch = css::derive_extent(
            self.disk,
            slots.take()? as u32,
            DRIVER_RIGHTS | Rights::DUP | Rights::REVOKE | Rights::QUERY,
            TRACK,
        )?;
        let slot = slots.take()? as u32;
        if css::derive_extent(branch, slot, Rights::READ, EckdExtent::new(0, 2).unwrap())
            != Err(StatusCode::MISSING_RIGHT)
            || syscall::call(DEVICE_RESET, branch, [0; 4]) != Err(StatusCode::MISSING_RIGHT)
        {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        slots.put(slot)?;
        let witness = handle(
            CAP_DUP,
            branch,
            [slots.take()?, u64::from(Rights::QUERY.bits()), 0, 0],
        )?;
        if syscall::call(DEVICE_CSS_INFO, witness, [0; 4])? != self.info.words() {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        let read_only = handle(
            CAP_DUP,
            branch,
            [slots.take()?, u64::from(Rights::READ.bits()), 0, 0],
        )?;
        let query = syscall::call(DEVICE_CSS_INFO, read_only, [0; 4]);
        close(read_only, slots)?;
        if query != Err(StatusCode::MISSING_RIGHT) {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        let requests = self.requests;
        let process = Process::start(self.pool, self.image, slots, self.cpu, None, |cspace, slots| {
            let completion = create(self.pool, slots, ObjectType::Port, Rights::READ, 0)?;
            let completion = super::move_to(completion, slots, cspace, 1)?;
            Ok([
                grant(requests, slots, cspace, 0, Rights::READ)?,
                completion,
                grant(branch, slots, cspace, 2, DRIVER_RIGHTS)?,
                grant(buffer, slots, cspace, 3, Rights::WRITE)?,
                DMA_BYTES,
            ])
        })?;
        self.driver = Some(Driver {
            process,
            branch,
            witness,
            baseline,
        });
        self.read()?;
        self.verify_denial()?;
        if self.map(EXEC_CHECK, 0, Rights::READ | Rights::EXEC) != Err(StatusCode::BUSY) {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        self.checks |= evidence::RANGE_LIMITED
            | evidence::OUTSIDE_DENIED
            | evidence::RESET_DENIED
            | evidence::QUERY_DENIED
            | evidence::DMA_EXEC_DENIED;
        self.generation += 1;
        Ok(())
    }

    fn request(&self, read: Read) -> Result<u16, StatusCode> {
        self.driver.as_ref().ok_or(StatusCode::SERVER_GONE)?;
        read.call(self.requests, now()?.saturating_add(READ_TIMEOUT_NS))
    }

    fn verify_denial(&self) -> Result<(), StatusCode> {
        match self.request(Read {
            head: 1,
            ..LABEL_READ
        }) {
            Err(StatusCode::MISSING_RIGHT) => Ok(()),
            Err(status) => Err(status),
            Ok(_) => Err(StatusCode::INTERNAL_FAILURE),
        }
    }

    fn read(&mut self) -> Result<(), StatusCode> {
        let started = now()?;
        let count = self.request(LABEL_READ)?;
        self.last_read_ns = now()?.saturating_sub(started);
        if count != LABEL_READ.count {
            return Err(StatusCode::DEVICE_ERROR);
        }
        // The successful reply follows channel completion. No new request
        // is sent by the demo while the supervisor reads the label.
        for (index, byte) in self.record.iter_mut().enumerate() {
            *byte = unsafe { (OUTPUT as *const u8).add(index).read_volatile() };
        }
        if self.record[..4] != [0xE5, 0xD6, 0xD3, 0xF1] {
            return Err(StatusCode::DEVICE_ERROR);
        }
        self.reads += 1;
        Ok(())
    }

    fn retire(&mut self, slots: &mut Slots, in_flight: bool) -> Result<bool, StatusCode> {
        let driver = self.driver.as_ref().ok_or(StatusCode::SERVER_GONE)?;
        driver.process.stop()?;
        let retained = in_flight && self.executable_mapping_denied()?;
        let start = now()?;
        let first_fence = syscall::call(DEVICE_FENCE, self.disk, [0; 4]);
        self.fence(first_fence, start)?;
        self.fence_ns = now()?.saturating_sub(start);
        syscall::call(CAP_REVOKE, driver.branch, [0; 4])?;
        if !matches!(
            syscall::call(DEVICE_CSS_INFO, driver.witness, [0; 4]),
            Err(StatusCode::INVALID_HANDLE | StatusCode::CAP_REVOKED)
        ) {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        slots.put(driver.witness.index())?;
        self.checks |= evidence::GRANT_REVOKED;

        self.unmap(OUTPUT, DMA_BYTES)?;
        self.map(EXEC_CHECK, 0, Rights::READ | Rights::EXEC)?;
        self.unmap(EXEC_CHECK, PAGE)?;
        self.checks |= evidence::DMA_RELEASED;
        let driver = self.driver.take().ok_or(StatusCode::INTERNAL_FAILURE)?;
        driver.process.close(slots)?;
        close(driver.branch, slots)?;
        if self.usage()? != driver.baseline {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        self.checks |= evidence::POOL_RECLAIMED;
        Ok(retained)
    }

    fn executable_mapping_denied(&self) -> Result<bool, StatusCode> {
        match self.map(EXEC_CHECK, 0, Rights::READ | Rights::EXEC) {
            Err(StatusCode::BUSY) => Ok(true),
            Ok(()) => {
                self.unmap(EXEC_CHECK, PAGE)?;
                Ok(false)
            }
            Err(status) => Err(status),
        }
    }

    fn fence(
        &self,
        mut result: Result<[u64; 3], StatusCode>,
        start: u64,
    ) -> Result<(), StatusCode> {
        let deadline = start.saturating_add(RECOVERY_LIMIT_NS);
        loop {
            match result {
                Ok(_) => return Ok(()),
                Err(StatusCode::NOT_QUIESCENT) => {}
                Err(status) => return Err(status),
            }
            match syscall::call(DEVICE_RESET, self.disk, [0; 4]) {
                Ok(_) | Err(StatusCode::BUSY | StatusCode::NOT_QUIESCENT) => {}
                Err(status) => return Err(status),
            }
            let tick = now()?;
            if tick >= deadline {
                return Err(StatusCode::NOT_QUIESCENT);
            }
            self.pause_until(tick + RECOVERY_POLL_NS)?;
            result = syscall::call(DEVICE_FENCE, self.disk, [0; 4]);
        }
    }

    fn pause_until(&self, deadline: u64) -> Result<(), StatusCode> {
        match syscall::call(PORT_RECV, self.recovery_wait, [0, 0, 0, deadline]) {
            Err(StatusCode::TIMED_OUT) => Ok(()),
            Err(status) => Err(status),
            Ok(_) => Err(StatusCode::INTERNAL_FAILURE),
        }
    }

    pub(super) fn close(mut self, slots: &mut Slots) -> Result<(), StatusCode> {
        self.retire(slots, false)?;
        close(self.requests, slots)?;
        close(self.recovery_wait, slots)
    }

    pub(super) fn fault(&mut self, slots: &mut Slots) {
        self.checks &= !evidence::DMA_RETAINED;
        self.fault_status = self.fault_inner(slots).err().unwrap_or(StatusCode::OK);
    }

    fn fault_inner(&mut self, slots: &mut Slots) -> Result<(), StatusCode> {
        let deadline = now()?.saturating_add(FAULT_ARM_NS);
        loop {
            match syscall::call(DEVICE_RESET, self.disk, [0; 4]) {
                Err(StatusCode::BUSY) => break,
                Ok(_) if now()? < deadline => {
                    syscall::call(THREAD_YIELD, NULL, [0; 4]).map(|_| ())?
                }
                Ok(_) => return Err(StatusCode::TIMED_OUT),
                Err(status) => return Err(status),
            }
        }
        // Allow Hercules to begin the accepted channel program before
        // terminating the driver. The pin check after termination is the proof.
        self.pause_until(now()?.saturating_add(CHANNEL_START_GRACE_NS))?;
        if syscall::call(DEVICE_RESET, self.disk, [0; 4]) != Err(StatusCode::BUSY) {
            return Err(StatusCode::WOULD_BLOCK);
        }
        let retained = self.replace(slots, true)?;
        if !retained {
            return Err(StatusCode::WOULD_BLOCK);
        }
        self.checks |= evidence::DMA_RETAINED;
        Ok(())
    }

    fn replace(&mut self, slots: &mut Slots, in_flight: bool) -> Result<bool, StatusCode> {
        let record = self.record;
        let start = now()?;
        let retained = self.retire(slots, in_flight)?;
        self.start(slots)?;
        if self.record != record {
            return Err(StatusCode::DEVICE_ERROR);
        }
        self.restart_ns = now()?.saturating_sub(start);
        Ok(retained)
    }

    fn benchmark(&mut self) -> Result<(), StatusCode> {
        let first = Read {
            record: 4,
            count: BLOCK_BYTES,
            ..LABEL_READ
        };
        let second = Read { record: 5, ..first };
        let chain = ReadRecords {
            read: first,
            records: 2,
        };
        let separate = || {
            if self.request(first)? != BLOCK_BYTES || self.request(second)? != BLOCK_BYTES {
                return Err(StatusCode::DEVICE_ERROR);
            }
            Ok(())
        };
        let chained = || {
            if chain.call(self.requests, now()?.saturating_add(READ_TIMEOUT_NS))? != 2 * BLOCK_BYTES
            {
                return Err(StatusCode::DEVICE_ERROR);
            }
            Ok(())
        };
        // Both variants read the same two cached records. The chained variant
        // puts them in adjacent DMA pages with one service call.
        let separate = Samples::measure(separate)?;
        let chained = Samples::measure(chained)?;
        self.separate = separate;
        self.chained = chained;
        Ok(())
    }

    pub(super) fn action(&mut self, operation: u64, slots: &mut Slots) -> Result<(), StatusCode> {
        match operation {
            evidence::READ => self.read(),
            evidence::DENY => self.verify_denial(),
            evidence::BENCH => self.benchmark(),
            evidence::FAILOVER => self.replace(slots, false).map(|_| ()),
            _ => Err(StatusCode::UNSUPPORTED),
        }
    }

    pub(super) fn snapshot(&self, operation: u64) -> Option<[u64; 3]> {
        Some(match operation {
            evidence::STORAGE => [self.generation, self.reads, u64::from(self.info.subchannel)],
            evidence::CAPABILITIES => [
                self.checks,
                u64::from(TRACK.first()),
                u64::from(TRACK.tracks()),
            ],
            evidence::STORAGE_TIMING => [
                self.last_read_ns,
                self.separate.median,
                self.separate.maximum,
            ],
            evidence::CHAIN_TIMING => [self.chained.median, self.chained.maximum, 0],
            evidence::STORAGE_RECOVERY => [self.restart_ns, self.fence_ns, self.checks],
            evidence::FAULT_RESULT => [u64::from(self.fault_status.raw()), 0, 0],
            evidence::VOLUME => [
                u64::from_be_bytes(self.record[4..12].try_into().unwrap()),
                u64::from_be_bytes(self.record[40..48].try_into().unwrap()),
                u64::from(LABEL_READ.count),
            ],
            _ => return None,
        })
    }
}

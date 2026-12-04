// SPDX-License-Identifier: Apache-2.0

use affine_abi::{
    device::{
        CSS_3270_ERASE_WRITE, CSS_3270_READ_MODIFIED, CSS_SENSE_ID, DEVICE_ATTENTION,
        DEVICE_COMPLETE,
    },
    object::Handle,
    status::StatusCode,
    syscall::{
        DEVICE_BIND, DEVICE_EVENTS, DEVICE_LISTEN, PORT_RECV, SIGNAL_LABEL, THREAD_YIELD,
        TRANSFER_QUERY,
    },
};
use affine_zx::{css, syscall};

use affine_demo::control::{NULL, now};
const BADGE: u64 = 1;
const TRANSFER_TIMEOUT_NS: u64 = 750_000_000;
const WAIT_TIMEOUT_NS: u64 = 2_000_000_000;
#[cfg(feature = "recovery-test")]
const PROBE_TIMEOUT_NS: u64 = 300_000_000;

pub struct Terminal {
    device: Handle,
    port: Handle,
}

impl Terminal {
    pub fn open(device: Handle, port: Handle) -> Result<Self, StatusCode> {
        let terminal = Self { device, port };
        syscall::call(DEVICE_BIND, device, [port.raw(), BADGE, 0, 0])?;
        let [length, first, _] = terminal.transfer(CSS_SENSE_ID, 0, 0, [0, 0])?;
        let [_, _, _, _, major, minor, ..] = first.to_be_bytes();
        if length < 7 || !matches!([major, minor], [0x32, 0x78 | 0x79]) {
            return Err(StatusCode::UNSUPPORTED);
        }
        syscall::call(DEVICE_LISTEN, device, [0; 4])?;
        Ok(terminal)
    }

    #[cfg(feature = "recovery-test")]
    pub fn probe(&self) -> Result<u64, StatusCode> {
        let submitted = now()?;
        css::submit(self.device, CSS_3270_READ_MODIFIED, 0, 64, PROBE_TIMEOUT_NS)?;
        Ok(submitted)
    }

    pub fn wait_events(&self) -> Result<u64, StatusCode> {
        loop {
            let [events, ..] = syscall::call(DEVICE_EVENTS, self.device, [0; 4])?;
            if events != 0 {
                return Ok(events);
            }
            self.receive(u64::MAX)?;
        }
    }

    pub fn write(&self, buffer: &[u8]) -> Result<(), StatusCode> {
        let length = buffer.len() as u64;
        let [written, ..] = self.transfer(
            CSS_3270_ERASE_WRITE,
            buffer.as_ptr().addr() as u64,
            length,
            [0, 0],
        )?;
        if written == length {
            Ok(())
        } else {
            Err(StatusCode::DEVICE_ERROR)
        }
    }

    pub fn read<'a>(&self, buffer: &'a mut [u8]) -> Result<&'a [u8], StatusCode> {
        let length = buffer.len() as u64;
        let output = [buffer.as_mut_ptr().addr() as u64, length];
        let [read, ..] = self.transfer(CSS_3270_READ_MODIFIED, 0, length, output)?;
        buffer
            .get(..read as usize)
            .ok_or(StatusCode::INTERNAL_FAILURE)
    }

    fn transfer(
        &self,
        operation: u64,
        address: u64,
        length: u64,
        [output, capacity]: [u64; 2],
    ) -> Result<[u64; 3], StatusCode> {
        let deadline = now()?.saturating_add(WAIT_TIMEOUT_NS);
        let ticket = loop {
            match css::submit(self.device, operation, address, length, TRANSFER_TIMEOUT_NS) {
                Err(StatusCode::BUSY) if now()? < deadline => {
                    syscall::call(THREAD_YIELD, NULL, [0; 4])?;
                }
                result => break result?,
            }
        };
        loop {
            match syscall::call(TRANSFER_QUERY, self.device, [ticket, output, capacity, 0]) {
                Err(StatusCode::WOULD_BLOCK) => self.receive(deadline)?,
                result => return result,
            }
        }
    }

    fn receive(&self, deadline: u64) -> Result<(), StatusCode> {
        match syscall::call_registers(PORT_RECV, self.port.raw(), [0, 0, 0, deadline])? {
            [SIGNAL_LABEL, BADGE, bits, 0]
                if bits != 0 && bits & !(DEVICE_COMPLETE | DEVICE_ATTENTION) == 0 =>
            {
                Ok(())
            }
            _ => Err(StatusCode::INTERNAL_FAILURE),
        }
    }
}

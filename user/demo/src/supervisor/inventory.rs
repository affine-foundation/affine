// SPDX-License-Identifier: Apache-2.0

use super::slots::Slots;
use affine_uf::{
    bootstrap::Manifest,
    css,
    device::CssDeviceInfo,
    object::{Handle, ObjectType},
    status::StatusCode,
};

const PROFILE: &[u8; 4] =
    include_bytes!(env!("AFFINE_DEMO_DEVICES", "Build with cargo xtask demo"));

pub(super) struct Inventory {
    authority: Handle,
    pub console: Handle,
    pub disk: Handle,
    console_number: u16,
    disk_number: u16,
    count: usize,
}

impl Inventory {
    pub fn discover(
        manifest: &Manifest<'_>,
        pool: Handle,
        slots: &mut Slots,
    ) -> Result<Self, StatusCode> {
        let authority = manifest
            .grants()
            .find(|grant| grant.kind() == Some(ObjectType::DeviceInventory))
            .ok_or(StatusCode::INVALID_HANDLE)?
            .handle;
        let &[c0, c1, d0, d1] = PROFILE;
        let console_number = u16::from_be_bytes([c0, c1]);
        let disk_number = u16::from_be_bytes([d0, d1]);
        let mut console = None;
        let mut disk = None;
        let mut count = 0;
        let mut cursor = 0;
        while let Some(info) = css::next_device(authority, &mut cursor)? {
            count += 1;
            match (info.set, info.device_number) {
                (0, number) if number == console_number => console = Some(info),
                (0, number) if number == disk_number => disk = Some(info),
                _ => {}
            }
        }
        Ok(Self {
            authority,
            console: css::acquire(
                authority,
                pool,
                slots.take()?,
                console.ok_or(StatusCode::HANDLER_UNAVAILABLE)?,
            )?,
            disk: css::acquire(
                authority,
                pool,
                slots.take()?,
                disk.ok_or(StatusCode::HANDLER_UNAVAILABLE)?,
            )?,
            console_number,
            disk_number,
            count,
        })
    }

    pub fn summary(&self) -> [u64; 3] {
        [
            self.count as u64,
            self.console_number.into(),
            self.disk_number.into(),
        ]
    }

    pub fn entry(&self, index: u64) -> Result<CssDeviceInfo, StatusCode> {
        if index >= self.count as u64 {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        let mut cursor = 0;
        for _ in 0..index {
            css::next_device(self.authority, &mut cursor)?.ok_or(StatusCode::VALUE_CHANGED)?;
        }
        css::next_device(self.authority, &mut cursor)?.ok_or(StatusCode::VALUE_CHANGED)
    }
}

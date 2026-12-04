// SPDX-License-Identifier: Apache-2.0

use affine_abi::{
    bootstrap::Manifest,
    device::CssDeviceInfo,
    object::{Handle, ObjectType},
    status::StatusCode,
    syscall::DEVICE_CSS_INFO,
};
use affine_zx::syscall;

const PROFILE: &[u8; 4] =
    include_bytes!(env!("AFFINE_DEMO_DEVICES", "Build with cargo xtask demo"));

pub(super) struct Inventory<'a> {
    manifest: &'a Manifest<'a>,
    pub console: Handle,
    pub disk: Handle,
    console_number: u16,
    disk_number: u16,
    count: usize,
}

impl<'a> Inventory<'a> {
    pub fn discover(manifest: &'a Manifest<'a>) -> Result<Self, StatusCode> {
        let &[c0, c1, d0, d1] = PROFILE;
        let console_number = u16::from_be_bytes([c0, c1]);
        let disk_number = u16::from_be_bytes([d0, d1]);
        let mut console = None;
        let mut disk = None;
        let mut count = 0;
        for handle in devices(manifest) {
            let info = info(handle)?;
            count += 1;
            match (info.set, info.device_number) {
                (0, number) if number == console_number => console = Some(handle),
                (0, number) if number == disk_number => disk = Some(handle),
                _ => {}
            }
        }
        Ok(Self {
            manifest,
            console: console.ok_or(StatusCode::HANDLER_UNAVAILABLE)?,
            disk: disk.ok_or(StatusCode::HANDLER_UNAVAILABLE)?,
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
        let index = usize::try_from(index).map_err(|_| StatusCode::INVALID_ARGUMENT)?;
        info(
            devices(self.manifest)
                .nth(index)
                .ok_or(StatusCode::INVALID_ARGUMENT)?,
        )
    }
}

fn devices<'a>(manifest: &'a Manifest<'_>) -> impl Iterator<Item = Handle> + 'a {
    manifest
        .grants()
        .filter(|grant| grant.kind() == Some(ObjectType::Device))
        .map(|grant| grant.handle)
}

fn info(handle: Handle) -> Result<CssDeviceInfo, StatusCode> {
    CssDeviceInfo::from_words(syscall::call(DEVICE_CSS_INFO, handle, [0; 4])?)
        .ok_or(StatusCode::INTERNAL_FAILURE)
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{Counters, DiskSpace, HostHealth, Power};
use std::{
    ffi::OsString,
    fs::OpenOptions,
    io,
    os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Component, Path, PathBuf, Prefix},
};
use windows_sys::Win32::{
    Foundation::FILETIME,
    NetworkManagement::{
        IpHelper::{
            GetBestInterfaceEx, GetBestRoute2, GetIfEntry2, IF_TYPE_SOFTWARE_LOOPBACK, MIB_IF_ROW2,
            MIB_IPFORWARD_ROW2,
        },
        Ndis::IfOperStatusUp,
    },
    Networking::WinSock::{
        AF_INET, AF_INET6, IN_ADDR, IN_ADDR_0, IN6_ADDR, IN6_ADDR_0, SOCKADDR_IN, SOCKADDR_IN6,
        SOCKADDR_INET,
    },
    Storage::FileSystem::{
        DISK_SPACE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_NAME_OPENED, GetDriveTypeW,
        GetFinalPathNameByHandleW, VOLUME_NAME_GUID,
    },
    System::{
        LibraryLoader::{GetModuleHandleW, GetProcAddress},
        Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS},
        SystemInformation::{GetSystemWindowsDirectoryW, GlobalMemoryStatusEx, MEMORYSTATUSEX},
        Threading::{GetActiveProcessorGroupCount, GetSystemTimes},
        WindowsProgramming::{DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE},
    },
};

fn cpu() -> Option<[u64; 8]> {
    // GetSystemTimes covers only the calling thread's group on a multi-group host.
    if unsafe { GetActiveProcessorGroupCount() } != 1 {
        return None;
    }
    let (mut idle, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let ticks =
        |value: FILETIME| (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime);
    let idle = ticks(idle);
    // Windows kernel ticks include idle time. The shared rate counts idle separately.
    Some([
        ticks(user),
        0,
        ticks(kernel).checked_sub(idle)?,
        idle,
        0,
        0,
        0,
        0,
    ])
}

fn route(destination: &SOCKADDR_INET) -> Option<(u64, (u32, u64, u64))> {
    let mut index = 0;
    let mut route = MIB_IPFORWARD_ROW2::default();
    let mut source = SOCKADDR_INET::default();
    // Both calls consult the local route table. They do not send traffic.
    if unsafe { GetBestInterfaceEx(std::ptr::from_ref(destination).cast(), &mut index) } != 0
        || index == 0
    {
        return None;
    }
    if unsafe {
        GetBestRoute2(
            std::ptr::null(),
            index,
            std::ptr::null(),
            destination,
            0,
            &mut route,
            &mut source,
        )
    } != 0
        || route.InterfaceIndex != index
        || route.Loopback
        || route.DestinationPrefix.PrefixLength != 0
    {
        return None;
    }
    let mut interface = MIB_IF_ROW2 {
        InterfaceLuid: route.InterfaceLuid,
        ..Default::default()
    };
    // The LUID pins the kernel adapter even if the display index is recycled.
    if unsafe { GetIfEntry2(&mut interface) } != 0
        || interface.InterfaceIndex != index
        || interface.OperStatus != IfOperStatusUp
        || interface.Type == IF_TYPE_SOFTWARE_LOOPBACK
    {
        return None;
    }
    let luid = unsafe { interface.InterfaceLuid.Value };
    (luid != 0).then_some((luid, (index, interface.InOctets, interface.OutOctets)))
}

pub(super) fn counters() -> Counters {
    // These reserved documentation addresses select an IPv4 or IPv6 route. A more
    // specific route for the address is ineligible as evidence of a default route.
    let ipv4 = SOCKADDR_INET {
        Ipv4: SOCKADDR_IN {
            sin_family: AF_INET,
            sin_addr: IN_ADDR {
                S_un: IN_ADDR_0 {
                    S_addr: u32::from_ne_bytes([192, 0, 2, 1]),
                },
            },
            ..Default::default()
        },
    };
    let ipv6 = SOCKADDR_INET {
        Ipv6: SOCKADDR_IN6 {
            sin6_family: AF_INET6,
            sin6_addr: IN6_ADDR {
                u: IN6_ADDR_0 {
                    Byte: [0x20, 1, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
                },
            },
            ..Default::default()
        },
    };
    let (network_luid, network) = route(&ipv4).or_else(|| route(&ipv6)).unzip();
    Counters {
        cpu: cpu(),
        network,
        network_luid,
    }
}

fn power(status: SYSTEM_POWER_STATUS) -> Power {
    let known_battery = status.BatteryFlag != 255 && status.BatteryFlag & 128 == 0;
    Power {
        external_power: match status.ACLineStatus {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        },
        battery_percent: (known_battery && status.BatteryLifePercent <= 100)
            .then_some(status.BatteryLifePercent),
        charging: known_battery.then_some(status.BatteryFlag & 8 != 0),
        ..Power::default()
    }
}

pub(super) fn gauges() -> HostHealth {
    let mut memory = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    let memory_ok = unsafe { GlobalMemoryStatusEx(&mut memory) } != 0
        && memory.ullTotalPhys > 0
        && memory.ullAvailPhys <= memory.ullTotalPhys;
    let mut status = SYSTEM_POWER_STATUS::default();
    let power = if unsafe { GetSystemPowerStatus(&mut status) } != 0 {
        power(status)
    } else {
        Power::default()
    };
    HostHealth {
        memory_total_bytes: memory_ok.then_some(memory.ullTotalPhys),
        memory_available_bytes: memory_ok.then_some(memory.ullAvailPhys),
        power,
        ..HostHealth::default()
    }
}

pub(super) fn system_directory() -> Option<PathBuf> {
    let mut name = vec![0u16; 32768];
    let n = unsafe { GetSystemWindowsDirectoryW(name.as_mut_ptr(), name.len() as u32) } as usize;
    (n > 0 && n < name.len()).then(|| PathBuf::from(OsString::from_wide(&name[..n])))
}

fn local_drive(path: &Path) -> bool {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let letter = match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
        _ => return false,
    };
    let root = [u16::from(letter), b':' as u16, b'\\' as u16, 0];
    matches!(
        unsafe { GetDriveTypeW(root.as_ptr()) },
        DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK
    )
}

fn volume_name(directory: &std::fs::File) -> Option<Vec<u16>> {
    let mut name = vec![0u16; 32768];
    let len = unsafe {
        GetFinalPathNameByHandleW(
            directory.as_raw_handle(),
            name.as_mut_ptr(),
            name.len() as u32,
            VOLUME_NAME_GUID | FILE_NAME_OPENED,
        )
    } as usize;
    if len == 0 || len >= name.len() {
        return None;
    }
    let prefix = r"\\?\Volume{";
    if !prefix
        .encode_utf16()
        .eq(name.get(..prefix.len())?.iter().copied())
    {
        return None;
    }
    let end = name[..len].iter().position(|x| *x == u16::from(b'}'))?;
    if name.get(end + 1) != Some(&u16::from(b'\\')) {
        return None;
    }
    name.truncate(end + 2);
    name.push(0);
    Some(name)
}

fn capacity(volume: &[u16]) -> Option<DiskSpace> {
    // Resolve this newer API at use time. An older system can still start all other
    // commands. It returns actual volume capacity and separately accounts for quotas.
    type GetSpace = unsafe extern "system" fn(*const u16, *mut DISK_SPACE_INFORMATION) -> i32;
    let kernel = unsafe { GetModuleHandleW(windows_sys::w!("kernel32.dll")) };
    if kernel.is_null() {
        return None;
    }
    let proc = unsafe { GetProcAddress(kernel, c"GetDiskSpaceInformationW".as_ptr().cast()) }?;
    // SAFETY: the export is from the loaded system kernel32 with the documented HRESULT signature.
    let get: GetSpace = unsafe { std::mem::transmute(proc) };
    let mut info = DISK_SPACE_INFORMATION::default();
    if unsafe { get(volume.as_ptr(), &mut info) } < 0 {
        return None;
    }
    let unit = u64::from(info.BytesPerSector) * u64::from(info.SectorsPerAllocationUnit);
    if unit == 0
        || info.ActualTotalAllocationUnits == 0
        || info.CallerAvailableAllocationUnits > info.ActualAvailableAllocationUnits
    {
        return None;
    }
    Some(DiskSpace {
        total_bytes: info.ActualTotalAllocationUnits.checked_mul(unit)?,
        used_bytes: info
            .ActualTotalAllocationUnits
            .checked_sub(info.ActualAvailableAllocationUnits)?
            .checked_mul(unit)?,
        available_bytes: info.CallerAvailableAllocationUnits.checked_mul(unit)?,
    })
}

pub(super) fn open_disk(path: &Path) -> io::Result<Option<DiskSpace>> {
    if !local_drive(path) {
        return Ok(None);
    }
    let file = OpenOptions::new()
        .read(true)
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    if !file.metadata()?.is_dir() {
        return Ok(None);
    }
    Ok(volume_name(&file).and_then(|volume| capacity(&volume)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unknown_and_absent_batteries_preserve_only_the_known_source() {
        for flag in [128, 255] {
            let value = power(SYSTEM_POWER_STATUS {
                ACLineStatus: 1,
                BatteryFlag: flag,
                BatteryLifePercent: 100,
                ..Default::default()
            });
            assert_eq!(value.external_power, Some(true));
            assert_eq!(value.battery_percent, None);
            assert_eq!(value.charging, None);
        }
        let v = power(SYSTEM_POWER_STATUS {
            ACLineStatus: 255,
            BatteryFlag: 8,
            BatteryLifePercent: 51,
            ..Default::default()
        });
        assert_eq!(v.external_power, None);
        assert_eq!(v.battery_percent, Some(51));
        assert_eq!(v.charging, Some(true));
        assert_eq!(v.charging_milliwatts, None);
    }
}

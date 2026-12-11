// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{Counters, HostHealth, Power, ThermalPressure};

unsafe extern "C" {
    fn vapor_host_cpu(ticks: *mut u64) -> bool;
    fn vapor_host_network(index: *mut u32, rx: *mut u64, tx: *mut u64) -> bool;
    fn vapor_host_memory(total: *mut u64, free: *mut u64) -> bool;
    fn vapor_host_power(
        external: *mut i64,
        percent: *mut i64,
        charging: *mut i64,
        milliwatts: *mut i64,
    );
    fn vapor_host_thermal() -> i32;
    fn vapor_host_input_idle() -> f64;
}

pub(super) fn counters() -> Counters {
    let mut ticks = [0u64; 8];
    let (mut index, mut rx, mut tx) = (0, 0, 0);
    // SAFETY: each out-pointer refers to a separate writable slot of the declared size.
    unsafe {
        Counters {
            network_luid: None,
            cpu: vapor_host_cpu(ticks.as_mut_ptr()).then_some(ticks),
            network: vapor_host_network(&mut index, &mut rx, &mut tx).then_some((index, rx, tx)),
        }
    }
}

pub(super) fn gauges() -> HostHealth {
    let (mut total, mut free) = (0, 0);
    let (mut external, mut percent, mut charging, mut mw) = (-1, -1, -1, -1);
    // SAFETY: the platform adapter writes only its typed output slots; no pointers escape.
    let (memory, thermal, idle) = unsafe {
        vapor_host_power(&mut external, &mut percent, &mut charging, &mut mw);
        (
            vapor_host_memory(&mut total, &mut free),
            vapor_host_thermal(),
            vapor_host_input_idle(),
        )
    };
    let flag = |v| match v {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    };
    HostHealth {
        memory_total_bytes: memory.then_some(total),
        memory_free_bytes: memory.then_some(free),
        thermal_pressure: match thermal {
            0 => Some(ThermalPressure::Nominal),
            1 => Some(ThermalPressure::Fair),
            2 => Some(ThermalPressure::Serious),
            3 => Some(ThermalPressure::Critical),
            _ => None,
        },
        input_idle_seconds: (idle.is_finite() && (0.0..u64::MAX as f64).contains(&idle))
            .then_some(idle as u64),
        power: Power {
            external_power: flag(external),
            battery_percent: u8::try_from(percent).ok().filter(|n| *n <= 100),
            charging: flag(charging),
            charging_milliwatts: u64::try_from(mw).ok(),
        },
        ..HostHealth::default()
    }
}

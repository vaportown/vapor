// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The pilot accepts a strict subset of the group's canonical records. A
//! fresh Wasm instance replays the complete bounded chain for every update.

use std::cell::RefCell;
use vapor_device::sealed_profile as profile;

#[derive(Default)]
struct Instance {
    input: Vec<u8>,
    replay: profile::Replay,
    output: Vec<u8>,
    stopped: bool,
}

thread_local! {
    static INSTANCE: RefCell<Instance> = RefCell::new(Instance::default());
}

// These four symbols are the complete ABI. Each buffer belongs to this
// instance. The host copies in or out between calls and retains no pointers.
// No native pointers or host functions are imported into Wasm.
#[unsafe(no_mangle)]
pub extern "C" fn vapor_group_abi() -> u32 {
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn vapor_group_input(size: usize) -> *mut u8 {
    INSTANCE.with_borrow_mut(|state| {
        if state.stopped || !state.input.is_empty() || !(1..=profile::LIMIT).contains(&size) {
            state.stopped = true;
            return std::ptr::null_mut();
        }
        state.output.clear();
        state.input.resize(size, 0);
        state.input.as_mut_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn vapor_group_accept() -> usize {
    INSTANCE.with_borrow_mut(|state| {
        if state.stopped {
            return 0;
        }
        let Some(result) = state.replay.accept(&state.input) else {
            state.stopped = true;
            return 0;
        };
        state.input.clear();
        state.output = result;
        state.output.len()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn vapor_group_output() -> *const u8 {
    INSTANCE.with_borrow(|state| state.output.as_ptr())
}

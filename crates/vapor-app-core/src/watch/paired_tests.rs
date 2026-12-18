// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{Path, Role, Watch, tests::negotiate};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

mod embedded;

#[derive(Default)]
struct Carrier {
    packets: VecDeque<Vec<u8>>,
    received: usize,
}

impl Carrier {
    fn poll(&mut self, watch: &mut Watch, outgoing: &mut Self) -> Vec<u8> {
        let event = watch.step(4, &[]).unwrap();
        match event[0] {
            4 => {
                assert!((2..=2048).contains(&event.len()));
                assert!(outgoing.packets.len() < 64);
                outgoing.packets.push_back(event[1..].to_vec());
            }
            5 => {
                if let Some(packet) = self.packets.pop_front() {
                    assert!(watch.step(7, &packet).unwrap().is_empty());
                    self.received += 1;
                }
            }
            _ => {}
        }
        event
    }
}

#[test]
fn paired_watch_only_moves_ice_data_and_video_through_caller_packets() {
    if !vapor_os::watch::SUPPORTED {
        assert!(Watch::paired(Role::Viewer).is_none());
        return;
    }
    let mut viewer = Watch::paired(Role::Viewer).unwrap();
    let mut host = Watch::paired(Role::Host).unwrap();
    assert_eq!(viewer.local, host.remote);
    assert_eq!(host.local, viewer.remote);
    negotiate(&mut viewer, &mut host);
    let (mut to_viewer, mut to_host) = (Carrier::default(), Carrier::default());
    let until = Instant::now() + Duration::from_secs(4);
    let mut tick = None;
    let mut acknowledged = false;
    let mut received = false;
    let picture = [0, 0, 0, 1, 0x65, 1, 2, 3, 0x80];
    while Instant::now() < until && !(received && acknowledged) {
        let a = to_viewer.poll(&mut viewer, &mut to_host);
        let b = to_host.poll(&mut host, &mut to_viewer);
        match a[0] {
            1 => {
                viewer.step(5, b"request").unwrap();
            }
            2 => {
                assert_eq!(&a[1..], b"receipt");
                acknowledged = true;
            }
            3 => {
                assert_eq!(Some(a[1..5].to_vec()), tick);
                assert_eq!(a[13..], picture);
                received = true;
            }
            _ => {}
        }
        if b[0] == 2 {
            assert_eq!(&b[1..], b"request");
            host.step(5, b"receipt").unwrap();
            tick = host.step(6, &picture);
            assert!(tick.is_some());
        }
        std::thread::yield_now();
    }
    assert!(to_host.received > 0 && to_viewer.received > 0);
    assert!(received && acknowledged);
}

#[test]
fn paired_watch_rejects_unsolicited_oversized_or_late_input() {
    if !vapor_os::watch::SUPPORTED {
        return;
    }
    let mut viewer = Watch::paired(Role::Viewer).unwrap();
    let mut host = Watch::paired(Role::Host).unwrap();
    assert!(viewer.step(7, b"packet").is_none());
    negotiate(&mut viewer, &mut host);
    let until = Instant::now() + Duration::from_secs(2);
    while viewer.step(4, &[]).unwrap()[0] != 5 {
        assert!(Instant::now() < until);
    }
    assert!(viewer.step(7, &[0; 2048]).is_none());
    assert!(matches!(
        viewer.path,
        Path::Paired {
            awaiting_input: false
        }
    ));
    assert!(viewer.step(7, &[]).is_none());
    viewer.deadline = Instant::now();
    assert!(viewer.step(4, &[]).is_none());
    assert!(viewer.step(7, b"stale").is_none());
}

#[test]
fn paired_watch_cannot_select_a_destination_from_sdp() {
    if !vapor_os::watch::SUPPORTED {
        return;
    }
    let mut viewer = Watch::paired(Role::Viewer).unwrap();
    let mut host = Watch::paired(Role::Host).unwrap();
    let offer = viewer.step(1, &[]).unwrap();
    let text = std::str::from_utf8(&offer[32..]).unwrap();
    for wrong in ["192.0.2.2 41002", "127.0.0.1 41001", "127.0.0.1 25000"] {
        let replaced = text.replace("127.0.0.1 41002", wrong);
        assert_ne!(text, replaced);
        assert!(host.step(2, replaced.as_bytes()).is_none());
    }
}

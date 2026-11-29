// SPDX-License-Identifier: GPL-3.0-only
#![no_std]

extern crate std;
pub(crate) use std::println;

#[path = "../../common/net_wire.rs"]
mod net_wire;
#[path = "../../common/net_wire_probe.rs"]
mod net_wire_probe;

#[test]
fn two_ethernet_endpoints_exchange_udp_and_tcp_payloads() {
    let mut storage = net_wire_probe::ProbeStorage::new();
    for _ in 0..2 {
        let result = net_wire_probe::verify(&mut storage).unwrap();
        assert_eq!(result.tcp_bytes, 11);
        assert_eq!(result.udp_bytes, 13);
        assert!(result.arp_frames >= 2);
        assert!(result.ipv4_frames >= 5);
    }
}

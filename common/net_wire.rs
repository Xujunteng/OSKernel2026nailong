// SPDX-License-Identifier: GPL-3.0-only
//! Frame adapter used by both virtual platforms and the protocol regression.

use smoltcp::phy::{DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::time::Instant;

/// Ethernet frame capacity, including the link header and excluding FCS.
pub const FRAME_BYTES: usize = 1514;

pub trait Ethernet {
    /// Copy one Ethernet frame, or return `None` if receive would block.
    fn receive(&mut self, frame: &mut [u8]) -> Result<Option<usize>, &'static str>;
    /// Send the complete frame or return a device error.
    fn send(&mut self, frame: &[u8]) -> Result<(), &'static str>;
}

pub struct DeviceBuffers {
    receive: [u8; FRAME_BYTES],
    send: [u8; FRAME_BYTES],
}

impl DeviceBuffers {
    pub const fn new() -> Self {
        Self {
            receive: [0; FRAME_BYTES],
            send: [0; FRAME_BYTES],
        }
    }
}

pub struct Device<'a, Link> {
    link: &'a mut Link,
    buffers: &'a mut DeviceBuffers,
    error: Option<&'static str>,
}

impl<'a, Link: Ethernet> Device<'a, Link> {
    pub fn new(link: &'a mut Link, buffers: &'a mut DeviceBuffers) -> Self {
        Self {
            link,
            buffers,
            error: None,
        }
    }

    /// Check after polling the interface. smoltcp's token API carries the
    /// closure result, so the adapter records device failures separately.
    pub fn take_error(&mut self) -> Option<&'static str> {
        self.error.take()
    }
}

pub struct Receive<'a>(&'a [u8]);

impl RxToken for Receive<'_> {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, process: F) -> R {
        process(self.0)
    }
}

pub struct Send<'a, Link> {
    link: &'a mut Link,
    buffer: &'a mut [u8],
    error: &'a mut Option<&'static str>,
}

impl<Link: Ethernet> TxToken for Send<'_, Link> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, emit: F) -> R {
        let frame = &mut self.buffer[..len];
        let result = emit(frame);
        if let Err(error) = self.link.send(frame) {
            self.error.get_or_insert(error);
        }
        result
    }
}

impl<Link: Ethernet> smoltcp::phy::Device for Device<'_, Link> {
    type RxToken<'a>
        = Receive<'a>
    where
        Self: 'a;
    type TxToken<'a>
        = Send<'a, Link>
    where
        Self: 'a;

    fn receive(&mut self, _: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let len = match self.link.receive(&mut self.buffers.receive) {
            Ok(Some(len)) if (14..=FRAME_BYTES).contains(&len) => len,
            Ok(None) => return None,
            Ok(Some(_)) => {
                self.error.get_or_insert("invalid Ethernet frame length");
                return None;
            }
            Err(error) => {
                self.error.get_or_insert(error);
                return None;
            }
        };
        Some((
            Receive(&self.buffers.receive[..len]),
            Send {
                link: self.link,
                buffer: &mut self.buffers.send,
                error: &mut self.error,
            },
        ))
    }

    fn transmit(&mut self, _: Instant) -> Option<Self::TxToken<'_>> {
        Some(Send {
            link: self.link,
            buffer: &mut self.buffers.send,
            error: &mut self.error,
        })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut capabilities = DeviceCapabilities::default();
        capabilities.medium = Medium::Ethernet;
        capabilities.max_transmission_unit = FRAME_BYTES;
        capabilities.max_burst_size = Some(1);
        capabilities
    }
}

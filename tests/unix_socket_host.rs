// SPDX-License-Identifier: GPL-3.0-only
//! AF_UNIX through the shared VFS syscall entry, without a network driver.
use super::{Ext4, FILES, HostUser, Image, ext4, sample, vfs};
use vfs::User;

const AF_UNIX: usize = 1;
const AF_INET: usize = 2;
const SOCK_STREAM: usize = 1;
const SOCK_DGRAM: usize = 2;
const SOCK_SEQPACKET: usize = 5;
const NONBLOCK: usize = 0o4000;
const CLOEXEC: usize = 0o2000000;
const MSG_PEEK: usize = 2;
const MSG_TRUNC: usize = 0x20;
const MSG_DONTWAIT: usize = 0x40;
const MSG_NOSIGNAL: usize = 0x4000;
const MSG_CMSG_CLOEXEC: usize = 0x4000_0000;
const EAGAIN: isize = -11;
const EFAULT: isize = -14;
const POLLIN: u16 = 1;
const POLLOUT: u16 = 4;
const POLLHUP: u16 = 0x10;

// Disjoint regions of HostUser's 1024-byte address space.
const PAIR: usize = 32;
const VALUE: usize = 48;
const LEN: usize = 52;
const POLLFD: usize = 64;
const TIMEOUT: usize = 80;
const TX: usize = 128;
const RX: usize = 256;
const MSG: usize = 768;
const CONTROL: usize = 896;

fn load<const N: usize>(addr: usize) -> [u8; N] {
    let mut bytes = [0; N];
    HostUser::load(addr, &mut bytes).unwrap();
    bytes
}

fn word(addr: usize) -> usize {
    u32::from_ne_bytes(load(addr)) as usize
}

struct Vfs<'a, 'disk> {
    files: &'a mut vfs::FileState,
    fs: &'a mut Ext4<'disk, Image>,
}

fn with_vfs(run: impl FnOnce(&mut Vfs<'_, '_>)) {
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|err| err.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    run(&mut Vfs {
        files: &mut files,
        fs: &mut fs,
    });
}

impl Vfs<'_, '_> {
    // Keep a scheduler retry distinct from a completed syscall returning EAGAIN.
    fn attempt(&mut self, id: usize, args: [usize; 6]) -> Option<isize> {
        self.files
            .syscall_may_block::<HostUser, _>(self.fs, id, args, 0)
    }

    #[track_caller]
    fn call(&mut self, id: usize, args: [usize; 6]) -> isize {
        self.attempt(id, args)
            .unwrap_or_else(|| panic!("unexpected wait on syscall {id} {args:?}"))
    }

    #[track_caller]
    fn pair(&mut self, kind: usize) -> [usize; 2] {
        HostUser::store(PAIR, &[0xff; 8]).unwrap();
        assert_eq!(
            self.call(199, [AF_UNIX, kind, 0, PAIR, 0, 0]),
            0,
            "socketpair type {kind:#x}"
        );
        [word(PAIR), word(PAIR + 4)]
    }

    #[track_caller]
    fn close(&mut self, fd: usize) {
        assert_eq!(self.call(57, [fd, 0, 0, 0, 0, 0]), 0);
    }

    #[track_caller]
    fn poll(&mut self, fd: usize, expected: u16) {
        HostUser::store(POLLFD, &(fd as u32).to_ne_bytes()).unwrap();
        HostUser::store(POLLFD + 4, &(POLLIN | POLLOUT).to_ne_bytes()).unwrap();
        HostUser::store(POLLFD + 6, &[0xff; 2]).unwrap();
        HostUser::store(TIMEOUT, &[0; 16]).unwrap();
        assert_eq!(
            self.call(73, [POLLFD, 1, TIMEOUT, 0, 0, 0]),
            isize::from(expected != 0)
        );
        assert_eq!(u16::from_ne_bytes(load(POLLFD + 6)), expected);
    }

    #[track_caller]
    fn pending(&mut self, fd: usize, bytes: usize) {
        HostUser::store(VALUE, &[0xff; 4]).unwrap();
        assert_eq!(self.call(29, [fd, 0x541b, VALUE, 0, 0, 0]), 0); // FIONREAD
        assert_eq!(word(VALUE), bytes);
    }
}

#[test]
fn socketpair_distinguishes_invalid_type_protocol_and_unsupported_pair() {
    with_vfs(|v| {
        // Distinguish a malformed socket from a valid socket without a pair operation.
        let errors = [
            (0, SOCK_STREAM, 0),
            (AF_INET, 75, 0), // invalid type bits
            (AF_INET, 3, 0),  // SOCK_RAW without a protocol
            (AF_INET, SOCK_DGRAM, 6),
            (AF_INET, SOCK_STREAM, 1),
            (AF_INET, SOCK_DGRAM, 17),
            (AF_INET, SOCK_STREAM, 6),
        ]
        .map(|(domain, kind, protocol)| v.call(199, [domain, kind, protocol, PAIR, 0, 0]));
        assert_eq!(errors, [-97, -22, -93, -93, -93, -95, -95]);
    });
}

fn check_pair_flags(kind: usize) {
    with_vfs(|v| {
        for flags in [0, NONBLOCK, CLOEXEC, NONBLOCK | CLOEXEC] {
            let pair = v.pair(kind | flags);
            assert_eq!(pair, [3, 4]);
            for fd in pair {
                let fd_flags = v.call(25, [fd, 1, 0, 0, 0, 0]); // F_GETFD
                let status = v.call(25, [fd, 3, 0, 0, 0, 0]); // F_GETFL
                assert_eq!(fd_flags, isize::from(flags & CLOEXEC != 0));
                assert_eq!(status, (2 | (flags & NONBLOCK)) as isize);
                v.close(fd);
            }
        }
    });
}

#[test]
fn stream_pair_descriptor_and_status_flags() {
    check_pair_flags(SOCK_STREAM);
}

#[test]
fn datagram_pair_descriptor_and_status_flags() {
    check_pair_flags(SOCK_DGRAM);
}

#[test]
fn socketpair_bad_output_does_not_install_either_fd() {
    with_vfs(|v| {
        for kind in [SOCK_STREAM, SOCK_DGRAM] {
            // Address 7 is mapped by HostUser. Cross its upper bound for an unaligned fault.
            for ptr in [0, 1021] {
                assert_eq!(v.call(199, [AF_UNIX, kind, 0, ptr, 0, 0]), -14);
            }
            let pair = v.pair(kind);
            assert_eq!(pair, [3, 4]);
            for fd in pair {
                v.close(fd);
            }
        }
    });
}

#[test]
fn stream_splice_keeps_the_tail_until_eof_after_last_close() {
    with_vfs(|v| {
        let [a, b] = v.pair(SOCK_STREAM | NONBLOCK);
        check_stream(v, a, b);
    });
}

// Stream read/write dispatch lives in the target-only socket adapter. Exercise
// the real stream queues on the host by transferring through a pipe instead.
fn check_stream(v: &mut Vfs<'_, '_>, a: usize, b: usize) {
    assert_eq!(v.call(59, [PAIR, NONBLOCK, 0, 0, 0, 0]), 0);
    let (r, w) = (word(PAIR), word(PAIR + 4));
    v.poll(b, POLLOUT);
    assert_eq!(v.call(76, [b, 0, w, 0, 1, 0]), EAGAIN);
    HostUser::store(TX, b"abcde").unwrap();
    assert_eq!(v.call(64, [w, TX, 5, 0, 0, 0]), 5);
    assert_eq!(v.call(76, [r, 0, a, 0, 5, 0]), 5);
    v.poll(b, POLLIN | POLLOUT);
    assert_eq!(v.call(76, [b, 0, w, 0, 2, 0]), 2);
    v.pending(b, 3);
    let alias = v.call(23, [a, 0, 0, 0, 0, 0]);
    assert!(alias >= 0);
    v.close(a);
    v.poll(b, POLLIN | POLLOUT);
    v.close(alias as usize);
    v.poll(b, POLLIN | POLLOUT | POLLHUP);
    assert_eq!(v.call(76, [b, 0, w, 0, 8, 0]), 3);
    assert_eq!(v.call(76, [b, 0, w, 0, 8, 0]), 0);
    assert_eq!(v.call(63, [r, RX, 8, 0, 0, 0]), 5);
    assert_eq!(&load::<5>(RX), b"abcde");
}

#[test]
fn datagram_pair_reports_type_and_unnamed_addresses() {
    with_vfs(|v| {
        let [a, b] = v.pair(SOCK_DGRAM | NONBLOCK);
        for fd in [a, b] {
            for (option, expected) in [(3, SOCK_DGRAM), (39, AF_UNIX)] {
                HostUser::store(LEN, &4u32.to_ne_bytes()).unwrap();
                assert_eq!(v.call(209, [fd, 1, option, VALUE, LEN, 0]), 0);
                assert_eq!((word(LEN), word(VALUE)), (4, expected));
            }
            for id in [204, 205] {
                // getsockname, getpeername
                HostUser::store(LEN, &110u32.to_ne_bytes()).unwrap();
                HostUser::store(RX, &[0xaa; 4]).unwrap();
                assert_eq!(v.call(id, [fd, RX, LEN, 0, 0, 0]), 0);
                assert_eq!(word(LEN), 2);
                assert_eq!(load::<4>(RX), [1, 0, 0xaa, 0xaa]);
            }
        }
        // recvfrom on an unnamed datagram reports no source address.
        HostUser::store(LEN, &110u32.to_ne_bytes()).unwrap();
        HostUser::store(TX, b"x").unwrap();
        assert_eq!(v.call(64, [a, TX, 1, 0, 0, 0]), 1);
        assert_eq!(v.call(207, [b, RX, 1, 0, TX, LEN]), 1);
        assert_eq!(word(LEN), 0);
        assert_eq!(&load::<1>(RX), b"x");
    });
}

#[test]
fn datagram_peek_and_truncation_preserve_record_boundaries() {
    with_vfs(|v| {
        let [a, b] = v.pair(SOCK_DGRAM | NONBLOCK);
        HostUser::store(TX, b"abcdeXY").unwrap();
        assert_eq!(v.call(206, [a, TX, 5, MSG_NOSIGNAL, 0, 0]), 5);
        assert_eq!(v.call(64, [a, TX + 5, 2, 0, 0, 0]), 2);
        assert_eq!(v.call(63, [b, RX, 0, 0, 0, 0]), 0);
        // A faulting peek must leave the first record available.
        assert_eq!(v.call(207, [b, 1023, 2, MSG_PEEK, 0, 0]), -14);
        // A small buffer copies a prefix. MSG_TRUNC changes only the reported length.
        for (flags, len) in [(MSG_PEEK, 2), (MSG_PEEK | MSG_TRUNC, 5), (0, 2)] {
            HostUser::store(RX, &[0xcc; 5]).unwrap();
            assert_eq!(v.call(207, [b, RX, 2, flags, 0, 0]), len);
            assert_eq!(&load::<5>(RX), b"ab\xcc\xcc\xcc");
        }
        // A consuming short receive discarded "cde", leaving the next datagram intact.
        HostUser::store(RX, &[0xcc; 2]).unwrap();
        assert_eq!(v.call(207, [b, RX, 1, MSG_TRUNC, 0, 0]), 2);
        assert_eq!(&load::<2>(RX), b"X\xcc");
        assert_eq!(v.call(207, [b, RX, 8, 0, 0, 0]), EAGAIN);
    });
}

#[test]
fn datagram_bidirectional_io_and_per_call_nonblocking() {
    with_vfs(|v| {
        let [a, b] = v.pair(SOCK_DGRAM);
        let recv = [b, RX, 16, 0, 0, 0];
        assert_eq!(v.attempt(207, recv), None);
        assert_eq!(v.call(207, [b, RX, 16, MSG_DONTWAIT, 0, 0]), EAGAIN);
        assert_eq!(v.attempt(207, recv), None);
        HostUser::store(TX, b"abcXYZ!").unwrap();
        assert_eq!(v.call(64, [a, TX, 3, 0, 0, 0]), 3);
        assert_eq!(v.call(64, [a, TX + 3, 3, 0, 0, 0]), 3);
        assert_eq!(v.call(206, [b, TX + 6, 1, 0, 0, 0]), 1);
        assert_eq!(v.call(63, [a, RX, 16, 0, 0, 0]), 1);
        assert_eq!(&load::<1>(RX), b"!");
        assert_eq!(v.call(207, recv), 3);
        assert_eq!(&load::<3>(RX), b"abc");
        assert_eq!(v.call(63, [b, RX, 16, 0, 0, 0]), 3);
        assert_eq!(&load::<3>(RX), b"XYZ");
        assert_eq!(v.attempt(63, [b, RX, 16, 0, 0, 0]), None);
        assert_eq!(v.call(25, [b, 4, NONBLOCK, 0, 0, 0]), 0);
        assert_eq!(v.call(63, [b, RX, 16, 0, 0, 0]), EAGAIN);
        assert_eq!(v.attempt(63, [a, RX, 16, 0, 0, 0]), None);
    });
}

#[test]
fn datagram_vector_io_transfers_one_record_per_call() {
    with_vfs(|v| {
        let [a, b] = v.pair(SOCK_DGRAM | NONBLOCK);
        const IOV: usize = 688;
        let set_vectors = |base: usize, last_len: usize| {
            for (i, field) in [base, 2, base + 4, last_len].into_iter().enumerate() {
                HostUser::store(IOV + i * 8, &field.to_ne_bytes()).unwrap();
            }
        };
        HostUser::store(TX, b"ab__cde!").unwrap();
        set_vectors(TX, 3);
        assert_eq!(v.call(66, [a, IOV, 2, 0, 0, 0]), 5);
        assert_eq!(v.call(64, [a, TX + 7, 1, 0, 0, 0]), 1);
        HostUser::store(RX, b"......").unwrap();
        set_vectors(RX, 2);
        assert_eq!(v.call(65, [b, IOV, 2, 0, 0, 0]), 4);
        assert_eq!(&load::<6>(RX), b"ab..cd");
        assert_eq!(v.call(63, [b, RX, 8, 0, 0, 0]), 1);
        assert_eq!(&load::<1>(RX), b"!");
    });
}

// A Linux LP64 msghdr followed immediately by its iovec array.
fn msghdr(iov: &[[usize; 2]], control: usize, len: usize) {
    let header = [0, 0, MSG + 56, iov.len(), control, len, 0];
    for (i, &field) in header.iter().chain(iov.as_flattened()).enumerate() {
        HostUser::store(MSG + 8 * i, &(field as u64).to_ne_bytes()).unwrap();
    }
}

#[test]
fn message_vectors_preserve_records_and_leave_no_prefix_on_fault() {
    for kind in [SOCK_DGRAM, SOCK_SEQPACKET] {
        with_vfs(|v| {
            let [a, b] = v.pair(kind);
            let send = [a, MSG, 0, 0, 0, 0];
            let recv = [b, MSG, 0, 0, 0, 0];
            HostUser::store(TX, b"ab__cde!").unwrap();
            HostUser::store(RX, b"........").unwrap();
            msghdr(&[[TX, 2], [1023, 3]], 0, 0);
            assert_eq!(v.call(211, send), EFAULT);
            let scatter = [[RX, 1], [RX + 3, 5]];
            msghdr(&scatter, 0, 0);
            let before = load::<56>(MSG);
            assert_eq!(v.call(212, [b, MSG, MSG_DONTWAIT, 0, 0, 0]), EAGAIN);
            assert_eq!(v.attempt(212, recv), None);
            assert_eq!(load::<56>(MSG), before);
            assert_eq!(&load::<8>(RX), b"........");

            msghdr(&[[TX, 2], [TX + 4, 3]], 0, 0);
            assert_eq!(v.call(211, send), 5);
            assert_eq!(v.call(64, [a, TX + 7, 1, 0, 0, 0]), 1);
            msghdr(&scatter, 0, 0);
            assert_eq!(v.call(212, recv), 5);
            assert_eq!(&load::<8>(RX), b"a..bcde.");
            assert_eq!(v.call(212, recv), 1);
            assert_eq!(&load::<1>(RX), b"!");
        });
    }
}

// One SCM_RIGHTS writer. A nonblocking read distinguishes a live reference
// (EAGAIN) from the last close (EOF), even if the fd number gets reused.
fn writer_message(v: &mut Vfs<'_, '_>) -> [usize; 2] {
    assert_eq!(v.call(59, [PAIR, NONBLOCK, 0, 0, 0, 0]), 0);
    let writer = word(PAIR + 4);
    rights_message(writer);
    [word(PAIR), writer]
}

fn rights_message(fd: usize) {
    HostUser::store(TX, b"fd").unwrap();
    HostUser::store(CONTROL, &20u64.to_ne_bytes()).unwrap();
    for (i, field) in [1u32, 1, fd as u32].into_iter().enumerate() {
        HostUser::store(CONTROL + 8 + 4 * i, &field.to_ne_bytes()).unwrap();
    }
    msghdr(&[[TX, 2]], CONTROL, 24);
}

#[test]
fn discarding_last_queued_right_releases_ofd_lock() {
    with_vfs(|v| {
        let [a, b] = v.pair(SOCK_DGRAM);
        HostUser::store(TX, b"/tmp/ofd\0").unwrap();
        let open = [(-100isize) as usize, TX, 0o102, 0o600, 0, 0];
        let owner = v.call(56, open) as usize;
        let other = v.call(56, open) as usize;
        let mut lock = [0; 32];
        lock[0] = 1; // F_WRLCK
        HostUser::store(RX, &lock).unwrap();
        assert_eq!(v.call(25, [owner, 37, RX, 0, 0, 0]), 0);
        rights_message(owner);
        assert_eq!(v.call(211, [a, MSG, 0, 0, 0, 0]), 2);
        v.close(owner);
        let acquire = [other, 37, RX, 0, 0, 0];
        assert_eq!(v.call(25, acquire), EAGAIN);
        v.close(b);
        assert_eq!(v.call(25, acquire), 0);
    });
}

#[test]
fn stream_coalesces_credentials_but_bounds_and_drains_rights() {
    with_vfs(|v| {
        let [a, b] = v.pair(SOCK_STREAM | NONBLOCK);
        HostUser::store(VALUE, &1u32.to_ne_bytes()).unwrap();
        assert_eq!(v.call(208, [b, 1, 16, VALUE, 4, 0]), 0);
        let send = [a, MSG, 0, 0, 0, 0];
        let recv = [b, MSG, 0, 0, 0, 0];
        msghdr(&[[TX, 1]], 0, 0);
        for _ in 0..256 {
            assert_eq!(v.call(211, send), 1);
        }
        msghdr(&[[RX, 256]], 0, 0);
        assert_eq!(v.call(212, recv), 256);

        let [reader, writer] = writer_message(v);
        for _ in 0..128 {
            assert_eq!(v.call(211, send), 2);
        }
        assert_eq!(v.call(211, send), -105); // ENOBUFS, no extra data or right
        v.close(writer);
        msghdr(&[[RX, 2]], 0, 0);
        for _ in 0..127 {
            assert_eq!(v.call(212, recv), 2);
        }
        let read = [reader, RX, 1, 0, 0, 0];
        assert_eq!(v.call(63, read), EAGAIN);
        msghdr(&[[RX, 1]], 0, 0);
        assert_eq!(v.call(212, recv), 1);
        assert_eq!(v.call(63, read), 0); // only credentials remain
        assert_eq!(v.call(212, recv), 1);
        assert_eq!(v.call(212, recv), EAGAIN);
        v.close(b);
    });
}

#[test]
fn blocked_rights_send_rejects_shared_fd_replacement() {
    with_vfs(|v| {
        v.files
            .clone_files(100, 100, 101, true, true, true)
            .unwrap();
        let [a, _] = v.pair(SOCK_DGRAM);
        for _ in 0..128 {
            assert_eq!(v.call(64, [a, TX, 1, 0, 0, 0]), 1);
        }
        let [reader, writer] = writer_message(v);
        let send = [a, MSG, 0, 0, 0, 0];
        let batch = [a, MSG, 1, 0, 0, 0];
        assert_eq!(v.attempt(211, send), None);
        let rights = v.files.unix_wait(211, &send).unwrap();
        assert_eq!(v.attempt(269, batch), None);
        let rights_batch = v.files.unix_wait(269, &batch).unwrap();
        v.files.select_task(100, 101).unwrap();
        msghdr(&[[TX, 1]], 0, 0);
        assert_eq!(v.attempt(211, send), None);
        let plain = v.files.unix_wait(211, &send).unwrap();
        assert_eq!(v.files.check_unix_wait(rights, 211, &send), Ok(()));
        assert_eq!(v.call(24, [reader, writer, 0, 0, 0, 0]), writer as isize);
        v.files.select_task(100, 100).unwrap();
        assert_eq!(v.files.check_unix_wait(rights, 211, &send), Err(-9));
        assert_eq!(v.files.check_unix_wait(rights_batch, 269, &batch), Err(-9));
        assert_eq!(v.files.check_unix_wait(plain, 211, &send), Ok(()));
        assert_eq!(v.call(63, [reader, RX, 1, 0, 0, 0]), 0);
    });
}

#[test]
fn faulting_peek_keeps_rights_queued_until_cloexec_receive() {
    with_vfs(|v| {
        let [a, b] = v.pair(SOCK_DGRAM | NONBLOCK);
        let [reader, writer] = writer_message(v);
        assert_eq!(v.call(211, [a, MSG, 0, 0, 0, 0]), 2);
        v.close(writer);
        let read = [reader, RX, 1, 0, 0, 0];
        assert_eq!(v.call(63, read), EAGAIN);

        HostUser::store(CONTROL, &[0xff; 32]).unwrap();
        msghdr(&[[1023, 2]], CONTROL, 32);
        let peek = [b, MSG, MSG_PEEK | MSG_CMSG_CLOEXEC, 0, 0, 0];
        assert_eq!(v.call(212, peek), EFAULT);
        assert_eq!(load::<32>(CONTROL), [0xff; 32]);
        v.pending(b, 2);
        assert_eq!(v.call(25, [writer, 1, 0, 0, 0, 0]), -9); // no fd installed

        msghdr(&[[RX, 2]], CONTROL, 32);
        assert_eq!(v.call(212, [b, MSG, MSG_CMSG_CLOEXEC, 0, 0, 0]), 2);
        assert_eq!(&load::<2>(RX), b"fd");
        assert_eq!(u64::from_ne_bytes(load(MSG + 40)), 24);
        assert_eq!(u64::from_ne_bytes(load(CONTROL)), 20);
        assert_eq!((word(CONTROL + 8), word(CONTROL + 12)), (1, 1));
        let received = word(CONTROL + 16);
        assert_eq!(v.call(25, [received, 1, 0, 0, 0, 0]), 1); // FD_CLOEXEC
        assert_eq!(v.call(64, [received, TX, 1, 0, 0, 0]), 1);
        assert_eq!(v.call(63, read), 1);
        assert_eq!(v.call(63, read), EAGAIN);
        v.files.close_on_exec();
        assert_eq!(v.call(25, [received, 1, 0, 0, 0, 0]), -9);
        assert_eq!(v.call(63, read), 0);
    });
}

#[test]
fn full_datagram_queue_holds_only_accepted_rights_until_close() {
    with_vfs(|v| {
        let [a, b] = v.pair(SOCK_DGRAM | NONBLOCK);
        let send = [a, MSG, 0, 0, 0, 0];
        let [queued, writer] = writer_message(v);
        assert_eq!(v.call(211, send), 2);
        v.close(writer);
        for _ in 0..1024 {
            match v.call(64, [a, TX, 1, 0, 0, 0]) {
                EAGAIN => break,
                n => assert_eq!(n, 1),
            }
        }
        let [rejected, writer] = writer_message(v);
        assert_eq!(v.call(211, send), EAGAIN);
        v.close(writer);
        assert_eq!(v.call(63, [rejected, RX, 1, 0, 0, 0]), 0);
        let read = [queued, RX, 1, 0, 0, 0];
        assert_eq!(v.call(63, read), EAGAIN);
        v.close(b);
        assert_eq!(v.call(63, read), 0);
    });
}

#[test]
fn datagram_write_shutdown_keeps_the_reverse_direction_open() {
    with_vfs(|v| {
        let [a, b] = v.pair(SOCK_DGRAM | NONBLOCK);
        assert_eq!(v.call(210, [a, 1, 0, 0, 0, 0]), 0); // SHUT_WR
        HostUser::store(TX, b"x").unwrap();
        assert_eq!(v.call(206, [a, TX, 1, MSG_NOSIGNAL, 0, 0]), -32); // EPIPE
        assert_eq!(v.call(207, [b, RX, 1, 0, 0, 0]), EAGAIN);
        assert_eq!(v.call(64, [b, TX, 1, 0, 0, 0]), 1);
        assert_eq!(v.call(63, [a, RX, 1, 0, 0, 0]), 1);
        assert_eq!(&load::<1>(RX), b"x");
    });
}

#[test]
fn datagram_empty_record_is_readable_and_fionread_counts_only_the_head() {
    with_vfs(|v| {
        let [a, b] = v.pair(SOCK_DGRAM | NONBLOCK);
        v.poll(b, POLLOUT);
        assert_eq!(v.call(206, [a, TX, 0, 0, 0, 0]), 0);
        v.poll(b, POLLIN | POLLOUT);
        assert_eq!(v.call(207, [b, RX, 1, MSG_PEEK, 0, 0]), 0);
        v.poll(b, POLLIN | POLLOUT);
        assert_eq!(v.call(207, [b, RX, 1, 0, 0, 0]), 0);
        v.poll(b, POLLOUT);
        assert_eq!(v.call(207, [b, RX, 1, 0, 0, 0]), EAGAIN);

        HostUser::store(TX, b"abcdef").unwrap();
        assert_eq!(v.call(64, [a, TX, 4, 0, 0, 0]), 4);
        assert_eq!(v.call(64, [a, TX + 4, 2, 0, 0, 0]), 2);
        v.pending(b, 4);
        assert_eq!(v.call(63, [b, RX, 1, 0, 0, 0]), 1);
        assert_eq!(&load::<1>(RX), b"a");
        v.pending(b, 2);
        assert_eq!(v.call(63, [b, RX, 8, 0, 0, 0]), 2);
        assert_eq!(&load::<2>(RX), b"ef");
        v.pending(b, 0);
    });
}

#[test]
fn datagram_last_close_allows_drain_and_isolates_reused_fds() {
    with_vfs(|v| {
        let [a, b] = v.pair(SOCK_DGRAM | NONBLOCK);
        let alias = v.call(23, [a, 0, 0, 0, 0, 0]);
        assert!(alias >= 0);
        v.close(a);
        HostUser::store(TX, b"abcd").unwrap();
        assert_eq!(v.call(64, [b, TX, 1, 0, 0, 0]), 1);
        assert_eq!(v.call(64, [alias as usize, TX + 1, 3, 0, 0, 0]), 3);
        v.close(alias as usize);
        let [new_a, new_b] = v.pair(SOCK_DGRAM | NONBLOCK);
        assert_eq!(new_a, a);
        v.poll(b, POLLIN | POLLOUT);
        assert_eq!(v.call(63, [b, RX, 8, 0, 0, 0]), 3);
        assert_eq!(&load::<3>(RX), b"bcd");
        v.poll(b, POLLOUT);
        assert_eq!(v.call(63, [b, RX, 8, 0, 0, 0]), EAGAIN);
        let send = [b, TX, 1, MSG_NOSIGNAL, 0, 0];
        assert_eq!(v.call(206, send), -111); // ECONNREFUSED disconnects the dead peer
        assert_eq!(v.call(206, send), -107); // ENOTCONN
        for fd in [new_a, new_b] {
            assert_eq!(v.call(63, [fd, RX, 8, 0, 0, 0]), EAGAIN);
        }
    });
}

#[test]
fn datagram_backpressure_applies_to_sendfile_without_advancing_the_input() {
    with_vfs(|v| {
        let [a, b] = v.pair(SOCK_DGRAM | NONBLOCK);
        HostUser::store(TX, b"/file\0").unwrap();
        let input = v.call(56, [(-100isize) as usize, TX, 0, 0, 0, 0]);
        assert!(input >= 0);
        let input = input as usize;

        // Bound the probe even if a broken sender silently drops packets.
        let mut count = 0;
        loop {
            match v.call(64, [a, TX, 1, 0, 0, 0]) {
                EAGAIN => break,
                1 => count += 1,
                result => panic!("one-byte datagram write returned {result}"),
            }
            assert!(count < 1 << 20, "datagram queue never filled");
        }
        assert!(count > 0);
        let sendfile = [a, input, 0, 1, 0, 0];
        assert_eq!(v.call(71, sendfile), EAGAIN);
        assert_eq!(v.call(62, [input, 0, 1, 0, 0, 0]), 0); // SEEK_CUR
        for _ in 0..count {
            assert_eq!(v.call(63, [b, RX, 8, 0, 0, 0]), 1);
            assert_eq!(&load::<1>(RX), b"/");
        }
        assert_eq!(v.call(71, sendfile), 1);
        assert_eq!(v.call(62, [input, 0, 1, 0, 0, 0]), 1);
        assert_eq!(v.call(63, [b, RX, 8, 0, 0, 0]), 1);
        assert_eq!(load::<1>(RX), [0]); // first byte of sample()'s /file
    });
}

// Use a full sockaddr_un at bind. A pathname ends at its first NUL, while
// abstract names include every byte up to the supplied length, even trailing NULs.
const LOCAL: usize = 400;
const PEER: usize = 528;
const ADDR_LEN: usize = 110;

fn bind(v: &mut Vfs<'_, '_>, kind: usize, name: &[u8]) -> usize {
    let fd = v.call(198, [AF_UNIX, kind, 0, 0, 0, 0]);
    assert!(fd >= 0);
    let mut addr = [0u8; ADDR_LEN];
    addr[..2].copy_from_slice(&(AF_UNIX as u16).to_ne_bytes());
    addr[2..2 + name.len()].copy_from_slice(name);
    HostUser::store(LOCAL, &addr).unwrap();
    assert_eq!(v.call(200, [fd as usize, LOCAL, ADDR_LEN, 0, 0, 0]), 0);
    fd as usize
}

fn check_address(addr: usize, name: &[u8]) {
    let len = if name[0] == 0 {
        ADDR_LEN
    } else {
        2 + name.len() + 1
    };
    assert_eq!(word(LEN), len);
    let bytes = load::<ADDR_LEN>(addr);
    assert_eq!(&bytes[..2], &(AF_UNIX as u16).to_ne_bytes());
    assert_eq!(&bytes[2..2 + name.len()], name);
    assert!(bytes[2 + name.len()..len].iter().all(|&b| b == 0));
}

fn datagram_round_trip(name: &[u8]) {
    with_vfs(|v| {
        let server = bind(v, SOCK_DGRAM, name);
        let client = bind(v, SOCK_DGRAM, b"/tmp/client.sock");
        // Connect to the address returned by getsockname, then reply to recvfrom's source.
        HostUser::store(LOCAL, &[0xcc; ADDR_LEN]).unwrap();
        HostUser::store(LEN, &(ADDR_LEN as u32).to_ne_bytes()).unwrap();
        assert_eq!(v.call(204, [server, LOCAL, LEN, 0, 0, 0]), 0);
        check_address(LOCAL, name);
        assert_eq!(v.call(203, [client, LOCAL, word(LEN), 0, 0, 0]), 0);
        HostUser::store(TX, b"pingpong").unwrap();
        assert_eq!(v.call(64, [client, TX, 4, 0, 0, 0]), 4);
        HostUser::store(PEER, &[0xcc; ADDR_LEN]).unwrap();
        HostUser::store(LEN, &(ADDR_LEN as u32).to_ne_bytes()).unwrap();
        assert_eq!(v.call(207, [server, RX, 8, 0, PEER, LEN]), 4);
        assert_eq!(&load::<4>(RX), b"ping");
        check_address(PEER, b"/tmp/client.sock");
        assert_eq!(v.call(206, [server, TX + 4, 4, 0, PEER, word(LEN)]), 4);
        assert_eq!(v.call(63, [client, RX, 8, 0, 0, 0]), 4);
        assert_eq!(&load::<4>(RX), b"pong");
        assert_eq!(v.call(64, [client, TX, 8, 0, 0, 0]), 8);
        v.close(client);
        assert_eq!(v.call(63, [server, RX, 16, 0, 0, 0]), 8);
        assert_eq!(&load::<8>(RX), b"pingpong");
        v.close(server);
    });
}

#[test]
fn pathname_datagram_reply_to_bound_sender() {
    datagram_round_trip(b"/tmp/service.sock");
}

#[test]
fn abstract_datagram_reply_to_bound_sender() {
    datagram_round_trip(b"\0service\0tag");
}

#[test]
fn pathname_stream_listen_connect_and_accept_keep_stream_semantics() {
    with_vfs(|v| {
        let listener = bind(v, SOCK_STREAM, b"/tmp/listener.sock");
        assert_eq!(v.call(201, [listener, 1, 0, 0, 0, 0]), 0);
        let client = v.call(198, [AF_UNIX, SOCK_STREAM | NONBLOCK, 0, 0, 0, 0]);
        assert!(client >= 0);
        let client = client as usize;
        assert_eq!(v.call(203, [client, LOCAL, ADDR_LEN, 0, 0, 0]), 0);
        let accepted = v.call(202, [listener, 0, 0, 0, 0, 0]);
        assert!(accepted >= 0);
        v.close(listener);
        check_stream(v, accepted as usize, client);
    });
}

#[test]
fn datagram_writable_edge_survives_a_full_queue_between_waits() {
    with_vfs(|v| {
        let [a, b] = v.pair(SOCK_DGRAM | NONBLOCK);
        let ep = v.call(20, [0; 6]) as usize;
        let events = u32::from(POLLOUT) | 1 << 31;
        HostUser::store(POLLFD, &events.to_ne_bytes()).unwrap();
        HostUser::store(POLLFD + 8, &99u64.to_ne_bytes()).unwrap();
        assert_eq!(v.call(21, [ep, 1, a, POLLFD, 0, 0]), 0);
        let wait = [ep, RX, 1, 0, 0, 0];
        assert_eq!(v.call(22, wait), 1);
        assert_eq!(v.call(22, wait), 0);
        let send = [a, TX, 1, 0, 0, 0];
        let receive = [b, RX, 1, 0, 0, 0];
        for _ in 0..1024 {
            if v.call(64, send) == EAGAIN {
                break;
            }
        }
        assert_eq!(v.call(64, send), EAGAIN);
        // No intervening epoll_wait sampled the not-writable state.
        assert_eq!(v.call(63, receive), 1);
        assert_eq!(v.call(22, wait), 1);
        assert_eq!(word(RX), usize::from(POLLOUT));
        assert_eq!(v.call(22, wait), 0);
        // Draining a queue which still has room is not another edge.
        assert_eq!(v.call(63, receive), 1);
        assert_eq!(v.call(22, wait), 0);
    });
}

#[test]
fn blocked_datagram_receive_checks_open_identity_before_retry() {
    with_vfs(|v| {
        let [a, b] = v.pair(SOCK_DGRAM);
        let [c, d] = v.pair(SOCK_DGRAM);
        let args = [b, RX, 1, 0, 0, 0];
        assert_eq!(v.attempt(207, args), None);
        let waiting = v.files.unix_wait(207, &args).unwrap();
        let alias = v.call(23, [b, 0, 0, 0, 0, 0]) as usize;
        assert_eq!(v.call(24, [alias, b, 0, 0, 0, 0]), b as isize);
        assert_eq!(v.files.check_unix_wait(waiting, 207, &args), Ok(()));
        v.close(alias);
        HostUser::store(TX, b"Q").unwrap();
        assert_eq!(v.call(64, [c, TX, 1, 0, 0, 0]), 1);
        assert_eq!(v.call(24, [d, b, 0, 0, 0, 0]), b as isize);
        assert_eq!(v.files.check_unix_wait(waiting, 207, &args), Err(-9));
        // A fresh receive, and only a fresh one, can read the replacement.
        assert_eq!(v.call(207, args), 1);
        assert_eq!(&load::<1>(RX), b"Q");
        v.close(a);
    });
}

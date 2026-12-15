// SPDX-License-Identifier: GPL-3.0-only
//! Public fallback account records. No login secrets or kernel UID overrides.
//! Pass basenames and LF-terminated bytes to FileState::start_with_config.
//! Each missing file is installed as a whole, never merged into an existing one.

pub(crate) const ETC_FILES: &[(&[u8], &[u8])] = &[
    (
        b"passwd",
        b"root:!:0:0:root:/root:/bin/sh\ndaemon:!:1:1:daemon:/usr/sbin:/usr/sbin/nologin\nbin:!:2:2:bin:/bin:/usr/sbin/nologin\nnobody:!:65534:65534:Unprivileged user:/nonexistent:/usr/sbin/nologin\n",
    ),
    (
        b"group",
        b"root:!:0:\ndaemon:!:1:\nbin:!:2:\nusers:!:100:\nnobody:!:65534:\n",
    ),
];

#[test]
fn fallback_users_have_matching_primary_groups() {
    let records = |name: &[u8]| {
        let data = ETC_FILES.iter().find(|(file, _)| *file == name).unwrap().1;
        assert!(data.ends_with(b"\n") && !data.iter().any(|b| matches!(b, 0 | b'\r')));
        core::str::from_utf8(data).unwrap()
    };
    let passwd = records(b"passwd");
    let group = records(b"group");
    // Service and ordinary group records carry no implicit memberships.
    for (name, gid) in [("daemon", "1"), ("users", "100")] {
        assert!(
            group
                .lines()
                .any(|line| line.split(':').eq([name, "!", gid, ""]))
        );
    }
    for (user, id) in [
        ("root", "0"),
        ("daemon", "1"),
        ("bin", "2"),
        ("nobody", "65534"),
    ] {
        assert!(passwd.lines().any(|line| {
            let fields: Vec<_> = line.split(':').collect();
            fields.len() == 7 && fields[..4] == [user, "!", id, id]
        }));
        assert!(
            group
                .lines()
                .any(|line| line.split(':').eq([user, "!", id, ""]))
        );
    }
}

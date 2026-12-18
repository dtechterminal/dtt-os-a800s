//! Linux capabilities by name, and the privilege drop done in the child between
//! fork and exec (Linux only). Ambient capabilities need Linux 4.3; the stock
//! kernel is 4.9.84, so a non-root service can keep exactly the capabilities it
//! is given across `execve`.

/// Capability numbers from `<linux/capability.h>` (all exist in 4.9).
pub const NAMES: &[(&str, u32)] = &[
    ("CAP_CHOWN", 0),
    ("CAP_DAC_OVERRIDE", 1),
    ("CAP_DAC_READ_SEARCH", 2),
    ("CAP_FOWNER", 3),
    ("CAP_FSETID", 4),
    ("CAP_KILL", 5),
    ("CAP_SETGID", 6),
    ("CAP_SETUID", 7),
    ("CAP_SETPCAP", 8),
    ("CAP_NET_BIND_SERVICE", 10),
    ("CAP_NET_BROADCAST", 11),
    ("CAP_NET_ADMIN", 12),
    ("CAP_NET_RAW", 13),
    ("CAP_IPC_LOCK", 14),
    ("CAP_SYS_MODULE", 16),
    ("CAP_SYS_RAWIO", 17),
    ("CAP_SYS_CHROOT", 18),
    ("CAP_SYS_PTRACE", 19),
    ("CAP_SYS_ADMIN", 21),
    ("CAP_SYS_BOOT", 22),
    ("CAP_SYS_NICE", 23),
    ("CAP_SYS_RESOURCE", 24),
    ("CAP_SYS_TIME", 25),
    ("CAP_MKNOD", 27),
    ("CAP_WAKE_ALARM", 35),
    ("CAP_BLOCK_SUSPEND", 36),
];

/// Highest capability number in Linux 4.9 (CAP_AUDIT_READ).
pub const LAST_CAP_4_9: u32 = 37;

pub fn number(name: &str) -> Option<u32> {
    NAMES.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
}

/// Everything the child needs, computed before fork (no allocation after it).
#[derive(Clone, Debug, Default)]
pub struct Drop {
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub groups: Vec<u32>,
    pub caps: Vec<u32>,
    pub nice: i32,
}

/// Runs in the child after fork, before exec. Only async-signal-safe libc calls.
///
/// Order matters: the bounding set can only be reduced while we still have
/// CAP_SETPCAP (as root); KEEPCAPS keeps the permitted set across setuid; the
/// ambient set can only hold capabilities that are permitted and inheritable;
/// the parent-death signal is cleared by a credential change, so it comes last.
#[cfg(target_os = "linux")]
pub fn apply_in_child(d: &Drop) -> std::io::Result<()> {
    use std::io::Error;
    // SAFETY: plain syscalls on this (child) process with valid arguments.
    unsafe {
        if libc::setsid() < 0 {
            return Err(Error::last_os_error());
        }
        if d.nice != 0 {
            libc::setpriority(libc::PRIO_PROCESS, 0, d.nice);
        }
        if let Some(uid) = d.uid {
            for c in 0..=LAST_CAP_4_9 {
                if !d.caps.contains(&c) {
                    libc::prctl(libc::PR_CAPBSET_DROP, c as libc::c_ulong, 0, 0, 0);
                }
            }
            if libc::prctl(libc::PR_SET_KEEPCAPS, 1, 0, 0, 0) != 0 {
                return Err(Error::last_os_error());
            }
            if libc::setgroups(d.groups.len(), d.groups.as_ptr()) != 0 {
                return Err(Error::last_os_error());
            }
            if let Some(gid) = d.gid
                && libc::setresgid(gid, gid, gid) != 0
            {
                return Err(Error::last_os_error());
            }
            if libc::setresuid(uid, uid, uid) != 0 {
                return Err(Error::last_os_error());
            }
            let mut mask = [0u32; 2];
            for &c in &d.caps {
                mask[(c / 32) as usize] |= 1 << (c % 32);
            }
            #[repr(C)]
            struct Header {
                version: u32,
                pid: i32,
            }
            #[repr(C)]
            struct Data {
                effective: u32,
                permitted: u32,
                inheritable: u32,
            }
            let hdr = Header {
                version: 0x2008_0522,
                pid: 0,
            }; // _LINUX_CAPABILITY_VERSION_3
            let data = [
                Data {
                    effective: mask[0],
                    permitted: mask[0],
                    inheritable: mask[0],
                },
                Data {
                    effective: mask[1],
                    permitted: mask[1],
                    inheritable: mask[1],
                },
            ];
            if libc::syscall(libc::SYS_capset, &hdr as *const Header, data.as_ptr()) != 0 {
                return Err(Error::last_os_error());
            }
            for &c in &d.caps {
                if libc::prctl(
                    libc::PR_CAP_AMBIENT,
                    libc::PR_CAP_AMBIENT_RAISE,
                    c as libc::c_ulong,
                    0,
                    0,
                ) != 0
                {
                    return Err(Error::last_os_error());
                }
            }
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(Error::last_os_error());
            }
        }
        // A service never outlives a crashed supervisor (busybox init restarts the
        // supervisor, which would otherwise start a second copy).
        libc::prctl(
            libc::PR_SET_PDEATHSIG,
            libc::SIGTERM as libc::c_ulong,
            0,
            0,
            0,
        );
    }
    Ok(())
}

/// Non-Linux hosts (development, tests): new session only; no user switch.
#[cfg(not(target_os = "linux"))]
pub fn apply_in_child(d: &Drop) -> std::io::Result<()> {
    // SAFETY: setsid on the child.
    if unsafe { libc::setsid() } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if d.uid.is_some() {
        return Err(std::io::Error::other(
            "user switching is only implemented on Linux",
        ));
    }
    Ok(())
}

/// Looks a user up in `/etc/passwd`: (uid, primary gid).
pub fn lookup_user(passwd: &str, name: &str) -> Option<(u32, u32)> {
    passwd.lines().find_map(|l| {
        let f: Vec<&str> = l.split(':').collect();
        (f.len() >= 4 && f[0] == name).then(|| Some((f[2].parse().ok()?, f[3].parse().ok()?)))?
    })
}

pub fn lookup_group(group: &str, name: &str) -> Option<u32> {
    group.lines().find_map(|l| {
        let f: Vec<&str> = l.split(':').collect();
        (f.len() >= 3 && f[0] == name).then(|| f[2].parse().ok())?
    })
}

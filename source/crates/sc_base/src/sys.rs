//! The C library's calls that std has no equal for, on 64-bit Linux with glibc 2.31 or newer.
//! Records and constants are compared with the system's own headers by the test below.

#![allow(non_camel_case_types)]

use std::ffi::{c_char, c_int, c_long, c_short, c_uint, c_ulong, c_void};

#[cfg(not(all(target_os = "linux", target_env = "gnu", target_pointer_width = "64")))]
compile_error!("only 64-bit Linux with glibc");

macro_rules! records {
    ($($name:ident { $($field:ident: $type:ty,)* })*) => {
        $(#[repr(C)] #[derive(Clone, Copy)] pub struct $name { $(pub $field: $type,)* }

        impl $name {
            /// All zero: numbers, and pointers to nothing.
            pub const fn zeroed() -> $name {
                // SAFETY: every field is a number, an array of them or a raw pointer.
                unsafe { std::mem::zeroed() }
            }
        })*

        /// The same layout as C assertions.
        #[cfg(test)]
        fn record_checks() -> String {
            fn size<S, T>(_: fn(&S) -> &T) -> usize {
                size_of::<T>()
            }
            let mut c = String::new();
            $(
                let n = stringify!($name);
                c += &format!("_Static_assert(sizeof(struct {n}) == {}, \"{n}\");\n", size_of::<$name>());
                $(
                    let f = stringify!($field);
                    // Reserved space is named differently from version to version.
                    if !f.starts_with('_') {
                        c += &format!("_Static_assert(offsetof(struct {n}, {f}) == {}, \"{n}.{f}\");\n", std::mem::offset_of!($name, $field));
                        c += &format!("_Static_assert(sizeof(((struct {n} *)0)->{f}) == {}, \"size of {n}.{f}\");\n", size(|r: &$name| &r.$field));
                    }
                )*
            )*
            c
        }
    };
}

macro_rules! constants {
    ($($type:ty { $($name:ident = $value:expr,)* })*) => {
        $($(pub const $name: $type = $value;)*)*

        #[cfg(test)]
        fn constant_checks() -> String {
            let mut c = String::new();
            $($(c += &format!("_Static_assert({n} == {}, \"{n}\");\n", $name, n = stringify!($name));)*)*
            c
        }
    };
}

records! {
    tm {
        tm_sec: c_int,
        tm_min: c_int,
        tm_hour: c_int,
        tm_mday: c_int,
        tm_mon: c_int,
        tm_year: c_int,
        tm_wday: c_int,
        tm_yday: c_int,
        tm_isdst: c_int,
        tm_gmtoff: c_long,
        tm_zone: *const c_char,
    }
    statvfs {
        f_bsize: c_ulong,
        f_frsize: c_ulong,
        f_blocks: u64,
        f_bfree: u64,
        f_bavail: u64,
        f_files: u64,
        f_ffree: u64,
        f_favail: u64,
        f_fsid: c_ulong,
        f_flag: c_ulong,
        f_namemax: c_ulong,
        __f_spare: [c_int; 6],
    }
    passwd {
        pw_name: *mut c_char,
        pw_passwd: *mut c_char,
        pw_uid: u32,
        pw_gid: u32,
        pw_gecos: *mut c_char,
        pw_dir: *mut c_char,
        pw_shell: *mut c_char,
    }
    group {
        gr_name: *mut c_char,
        gr_passwd: *mut c_char,
        gr_gid: u32,
        gr_mem: *mut *mut c_char,
    }
    pollfd {
        fd: c_int,
        events: c_short,
        revents: c_short,
    }
    sockaddr {
        sa_family: u16,
        sa_data: [c_char; 14],
    }
    sockaddr_in {
        sin_family: u16,
        sin_port: u16,
        // In network order.
        sin_addr: u32,
        sin_zero: [u8; 8],
    }
    sockaddr_ll {
        sll_family: u16,
        sll_protocol: u16,
        sll_ifindex: c_int,
        sll_hatype: u16,
        sll_pkttype: u8,
        sll_halen: u8,
        sll_addr: [u8; 8],
    }
    ifaddrs {
        ifa_next: *mut ifaddrs,
        ifa_name: *mut c_char,
        ifa_flags: c_uint,
        ifa_addr: *mut sockaddr,
        ifa_netmask: *mut sockaddr,
        ifa_ifu: *mut sockaddr,
        ifa_data: *mut c_void,
    }
    iovec {
        iov_base: *mut c_void,
        iov_len: usize,
    }
    msghdr {
        msg_name: *mut c_void,
        msg_namelen: u32,
        msg_iov: *mut iovec,
        msg_iovlen: usize,
        msg_control: *mut c_void,
        msg_controllen: usize,
        msg_flags: c_int,
    }
    cmsghdr {
        cmsg_len: usize,
        cmsg_level: c_int,
        cmsg_type: c_int,
    }
}

constants! {
    c_int {
        EPERM = 1,
        ENOENT = 2,
        ENXIO = 6,
        EBUSY = 16,
        EEXIST = 17,
        ENODEV = 19,
        EINVAL = 22,
        ENOSYS = 38,
        EOPNOTSUPP = 95,
        ESHUTDOWN = 108,
        ENOMEDIUM = 123,
        O_EXCL = 0o200,
        O_DIRECT = if cfg!(target_arch = "aarch64") { 0o200000 } else { 0o40000 },
        AT_FDCWD = -100,
        R_OK = 4,
        W_OK = 2,
        X_OK = 1,
        POSIX_FADV_DONTNEED = 4,
        UMOUNT_NOFOLLOW = 8,
        SIGTERM = 15,
        RTLD_LAZY = 1,
        RTLD_LOCAL = 0,
        AF_INET = 2,
        AF_PACKET = 17,
        SOCK_DGRAM = 2,
        SOCK_CLOEXEC = 0o2000000,
        IPPROTO_IP = 0,
        IPPROTO_ICMP = 1,
        IP_TTL = 2,
        IP_RECVTTL = 12,
        NI_NAMEREQD = 8,
    }
    c_short {
        POLLIN = 1,
        POLLPRI = 2,
    }
    c_uint {
        S_ISVTX = 0o1000,
        RENAME_NOREPLACE = 1,
        SYNC_FILE_RANGE_WAIT_BEFORE = 1,
        SYNC_FILE_RANGE_WRITE = 2,
        SYNC_FILE_RANGE_WAIT_AFTER = 4,
        IFF_UP = 1,
        IFF_LOOPBACK = 8,
    }
    c_ulong {
        FICLONE = 0x4004_9409,
        BLKRRPART = 0x125F,
        BLKFLSBUF = 0x1261,
    }
}

// A library of its own before glibc 2.34.
#[link(name = "dl")]
extern "C" {
    pub fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
    pub fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
    pub fn dlerror() -> *mut c_char;
    pub fn dlclose(library: *mut c_void) -> c_int;
}

extern "C" {
    pub fn localtime_r(time: *const i64, out: *mut tm) -> *mut tm;
    pub fn mktime(t: *mut tm) -> i64;

    pub fn statvfs(path: *const c_char, out: *mut statvfs) -> c_int;
    pub fn access(path: *const c_char, mode: c_int) -> c_int;
    pub fn getxattr(path: *const c_char, name: *const c_char, value: *mut c_void, size: usize) -> isize;
    pub fn setxattr(path: *const c_char, name: *const c_char, value: *const c_void, size: usize, flags: c_int) -> c_int;
    pub fn listxattr(path: *const c_char, list: *mut c_char, size: usize) -> isize;
    pub fn renameat2(from_dir: c_int, from: *const c_char, to_dir: c_int, to: *const c_char, flags: c_uint) -> c_int;
    pub fn copy_file_range(from: c_int, from_at: *mut i64, to: c_int, to_at: *mut i64, len: usize, flags: c_uint) -> isize;
    pub fn sync_file_range(fd: c_int, at: i64, len: i64, flags: c_uint) -> c_int;
    /// Returns the error itself; errno stays.
    pub fn posix_fadvise(fd: c_int, at: i64, len: i64, advice: c_int) -> c_int;
    pub fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    pub fn umount2(at: *const c_char, flags: c_int) -> c_int;

    pub fn getuid() -> u32;
    pub fn geteuid() -> u32;
    pub fn getpwuid_r(id: u32, out: *mut passwd, buf: *mut c_char, len: usize, found: *mut *mut passwd) -> c_int;
    pub fn getgrgid_r(id: u32, out: *mut group, buf: *mut c_char, len: usize, found: *mut *mut group) -> c_int;
    pub fn kill(pid: i32, signal: c_int) -> c_int;

    pub fn poll(fds: *mut pollfd, count: c_ulong, timeout: c_int) -> c_int;
    pub fn socket(family: c_int, kind: c_int, protocol: c_int) -> c_int;
    pub fn setsockopt(fd: c_int, level: c_int, name: c_int, value: *const c_void, len: u32) -> c_int;
    pub fn connect(fd: c_int, to: *const sockaddr, len: u32) -> c_int;
    pub fn send(fd: c_int, buf: *const c_void, len: usize, flags: c_int) -> isize;
    pub fn recvmsg(fd: c_int, msg: *mut msghdr, flags: c_int) -> isize;
    pub fn getifaddrs(list: *mut *mut ifaddrs) -> c_int;
    pub fn freeifaddrs(list: *mut ifaddrs);
    pub fn getnameinfo(of: *const sockaddr, len: u32, host: *mut c_char, host_len: u32, service: *mut c_char, service_len: u32, flags: c_int) -> c_int;
}

/// The two halves of a device number: "8:1".
pub fn device(dev: u64) -> (u32, u32) {
    ((dev >> 32) as u32 & !0xfff | (dev >> 8) as u32 & 0xfff, (dev >> 12) as u32 & !0xff | dev as u32 & 0xff)
}

/// The control messages of a received packet: level, type, and where the data starts.
///
/// # Safety
/// `m` is as `recvmsg` left it, its control buffer alive and aligned to 8 bytes.
pub unsafe fn controls(m: &msghdr) -> Vec<(c_int, c_int, *const u8)> {
    let (start, len, head) = (m.msg_control.cast::<u8>().cast_const(), m.msg_controllen, size_of::<cmsghdr>());
    let (mut at, mut out) = (0, Vec::new());
    while len.saturating_sub(at) >= head {
        let c = &*start.add(at).cast::<cmsghdr>();
        if c.cmsg_len < head || c.cmsg_len > len - at {
            break;
        }
        out.push((c.cmsg_level, c.cmsg_type, start.add(at + head)));
        at += c.cmsg_len.next_multiple_of(8);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    /// `SC_CC`: the compiler and its arguments, for a CPU other than this machine's.
    #[test]
    fn records_and_constants_are_those_of_the_headers() {
        // sys/mount.h before linux/fs.h: older ones clash the other way round.
        let headers = ["arpa/inet.h", "dlfcn.h", "errno.h", "fcntl.h", "grp.h", "ifaddrs.h", "sys/mount.h", "linux/fs.h", "net/if.h", "netdb.h", "netinet/in.h", "netpacket/packet.h", "poll.h", "pwd.h", "signal.h", "stddef.h", "stdio.h", "sys/socket.h", "sys/stat.h", "sys/statvfs.h", "sys/uio.h", "time.h", "unistd.h"];
        let mut c = String::from("#define _GNU_SOURCE\n");
        headers.iter().for_each(|h| c += &format!("#include <{h}>\n"));
        c += &record_checks();
        c += &constant_checks();
        c += if cfg!(target_arch = "aarch64") { "#ifndef __aarch64__\n#error another CPU\n#endif\n" } else { "#ifndef __x86_64__\n#error another CPU\n#endif\n" };
        let compiler = std::env::var("SC_CC").unwrap_or("cc".into());
        let mut words = compiler.split_whitespace();
        let mut run = Command::new(words.next().unwrap()).args(words).args(["-fsyntax-only", "-x", "c", "-"]).stdin(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        run.stdin.take().unwrap().write_all(c.as_bytes()).unwrap();
        let out = run.wait_with_output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn device_numbers_are_split() {
        assert_eq!(device(0x801), (8, 1));
        extern "C" {
            fn gnu_dev_major(dev: u64) -> c_uint;
            fn gnu_dev_minor(dev: u64) -> c_uint;
        }
        for dev in [0x1_0302, 0x1234_5678_9abc_def0, u64::MAX] {
            // SAFETY: numbers only.
            assert_eq!(device(dev), unsafe { (gnu_dev_major(dev), gnu_dev_minor(dev)) });
        }
    }

    #[test]
    fn control_messages_are_walked_and_a_cut_one_ends_it() {
        // Two of four bytes each (padded to eight), then one that claims more than there is.
        let mut buf = [0u64; 8];
        for (at, len, kind) in [(0, 20, 2), (3, 20, 7), (6, 99, 9)] {
            buf[at] = len;
            buf[at + 1] = (kind as u64) << 32;
        }
        (buf[2], buf[5]) = (64, 65);
        let mut m = msghdr::zeroed();
        m.msg_control = buf.as_mut_ptr().cast();
        m.msg_controllen = size_of_val(&buf);
        // SAFETY: the buffer above.
        let got: Vec<_> = unsafe { controls(&m).iter().map(|c| (c.0, c.1, *c.2)).collect() };
        assert_eq!(got, [(0, 2, 64), (0, 7, 65)]);
        m.msg_controllen = 0;
        // SAFETY: nothing to read.
        assert!(unsafe { controls(&m) }.is_empty());
    }
}

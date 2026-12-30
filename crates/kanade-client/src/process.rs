//! What this process uses of the system.

use tokio::net::TcpStream;

pub(crate) use system::{give_back, memory, memory_left};

/// Whether the process has three quarters of the files that it may have open,
/// of which a connection is one. iOS allows 256. `newest` is the last of them:
/// each gets the lowest number that is free.
#[cfg(unix)]
pub(crate) fn many_files(newest: &TcpStream) -> bool {
    use std::os::fd::AsRawFd;

    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: the system only writes to the limit.
    let known = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0;
    known && newest.as_raw_fd() as libc::rlim_t >= limit.rlim_cur / 4 * 3
}

#[cfg(not(unix))]
pub(crate) fn many_files(_: &TcpStream) -> bool {
    false
}

#[cfg(target_vendor = "apple")]
mod system {
    use std::ffi::c_void;
    use std::ptr;

    const TASK_VM_INFO: u32 = 22;
    /// `task_vm_info` up to `phys_footprint`, which is the last of these. The
    /// second one is two halves.
    const WORDS: usize = 19;

    unsafe extern "C" {
        static mach_task_self_: u32;
        fn task_info(task: u32, flavor: u32, info: *mut i32, count: *mut u32) -> i32;
        fn malloc_zone_pressure_relief(zone: *mut c_void, goal: usize) -> usize;
        #[cfg(target_os = "ios")]
        fn os_proc_available_memory() -> usize;
    }

    /// What counts against the limit of a process.
    pub(crate) fn memory() -> Option<u64> {
        let mut info = [0_u64; WORDS];
        let mut count = (size_of_val(&info) / size_of::<i32>()) as u32;
        // SAFETY: the system writes at most `count` integers, and there is
        // room for them. It writes fewer rather than more for a caller that
        // knows a shorter version of this.
        let result = unsafe {
            task_info(
                mach_task_self_,
                TASK_VM_INFO,
                info.as_mut_ptr().cast(),
                &mut count,
            )
        };
        (result == 0).then_some(info[WORDS - 1])
    }

    /// How much more until the system ends the process, if it does that.
    pub(crate) fn memory_left() -> Option<u64> {
        #[cfg(target_os = "ios")]
        // SAFETY: it takes nothing and may be called at any time.
        let left = unsafe { os_proc_available_memory() } as u64;
        #[cfg(not(target_os = "ios"))]
        let left = 0;
        // Also what it says if there is no limit, as in a simulator.
        Some(left).filter(|left| *left > 0)
    }

    /// Return memory that is free to the system.
    pub(crate) fn give_back() {
        // SAFETY: null stands for all zones, and 0 for as much as possible.
        unsafe { malloc_zone_pressure_relief(ptr::null_mut(), 0) };
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod system {
    /// Without what comes from files, which the system can take away.
    pub(crate) fn memory() -> Option<u64> {
        let pages = std::fs::read_to_string("/proc/self/statm").ok()?;
        let mut pages = pages.split(' ').skip(1).map(str::parse::<u64>);
        let (resident, shared) = (pages.next()?.ok()?, pages.next()?.ok()?);
        // SAFETY: it only returns a number.
        let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        Some(resident.saturating_sub(shared) * u64::try_from(size).ok()?)
    }

    /// Android ends processes when the device needs memory, not at a limit.
    pub(crate) fn memory_left() -> Option<u64> {
        None
    }

    /// Return memory that is free to the system.
    pub(crate) fn give_back() {
        #[cfg(target_os = "android")]
        {
            type Mallopt = unsafe extern "C" fn(libc::c_int, libc::c_int) -> libc::c_int;
            const M_PURGE: libc::c_int = -101;
            // SAFETY: Android before 8 does not have the function, and before
            // 9 it does nothing for this. Its type is the one in malloc.h.
            unsafe {
                let mallopt = libc::dlsym(libc::RTLD_DEFAULT, c"mallopt".as_ptr());
                if !mallopt.is_null() {
                    std::mem::transmute::<*mut libc::c_void, Mallopt>(mallopt)(M_PURGE, 0);
                }
            }
        }
        #[cfg(target_env = "gnu")]
        // SAFETY: it may be called at any time.
        unsafe {
            libc::malloc_trim(0);
        }
    }
}

#[cfg(windows)]
mod system {
    use std::ffi::c_void;

    /// `PROCESS_MEMORY_COUNTERS_EX`.
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        _size: u32,
        _page_faults: u32,
        _others: [usize; 8],
        private: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn K32GetProcessMemoryInfo(process: *mut c_void, counters: *mut Counters, size: u32)
        -> i32;
    }

    /// What no other process shares.
    pub(crate) fn memory() -> Option<u64> {
        let size = size_of::<Counters>() as u32;
        let mut counters = Counters {
            _size: size,
            ..Counters::default()
        };
        // SAFETY: the system writes at most `size` bytes to the counters.
        let known = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
        (known != 0).then_some(counters.private as u64)
    }

    pub(crate) fn memory_left() -> Option<u64> {
        None
    }

    pub(crate) fn give_back() {}
}

#[cfg(not(any(
    target_vendor = "apple",
    target_os = "linux",
    target_os = "android",
    windows
)))]
mod system {
    pub(crate) fn memory() -> Option<u64> {
        None
    }

    pub(crate) fn memory_left() -> Option<u64> {
        None
    }

    pub(crate) fn give_back() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_high_number_means_many_files() {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tcp = TcpStream::connect(listener.local_addr().unwrap());
        let tcp = tcp.await.unwrap();
        assert!(!many_files(&tcp));
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: the system writes to the limit, and makes a number that
        // nothing else owns.
        let copy = unsafe {
            assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit), 0);
            let least = i32::try_from(limit.rlim_cur / 4 * 3).unwrap();
            let copy = libc::fcntl(tcp.as_raw_fd(), libc::F_DUPFD_CLOEXEC, least);
            assert!(copy >= least, "{copy}, {least}");
            OwnedFd::from_raw_fd(copy)
        };
        let copy = std::net::TcpStream::from(copy);
        assert!(many_files(&TcpStream::from_std(copy).unwrap()));
    }

    #[test]
    fn memory_that_is_used_counts() {
        let before = memory().unwrap();
        assert!((1..1 << 36).contains(&before), "{before}");
        let used = std::hint::black_box(vec![1_u8; 64 << 20]);
        let more = memory().unwrap() - before;
        assert!((60 << 20..90 << 20).contains(&more), "{more}");
        drop(used);
        give_back();
        assert!(memory().unwrap() < before + (30 << 20));
    }
}

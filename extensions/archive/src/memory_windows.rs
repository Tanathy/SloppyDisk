//! Free memory on Windows.

/// What programs can get without swapping; 0: unknown.
pub fn free_memory() -> u64 {
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        load: u32,
        total_phys: u64,
        avail_phys: u64,
        rest: [u64; 5],
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalMemoryStatusEx(s: *mut MemoryStatusEx) -> i32;
    }
    let mut s = MemoryStatusEx { length: std::mem::size_of::<MemoryStatusEx>() as u32, load: 0, total_phys: 0, avail_phys: 0, rest: [0; 5] };
    // SAFETY: `s` has the documented layout and its length is set.
    if unsafe { GlobalMemoryStatusEx(&mut s) } == 0 { 0 } else { s.avail_phys }
}

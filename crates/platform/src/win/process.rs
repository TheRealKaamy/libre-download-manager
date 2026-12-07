//! This process's memory (`GetProcessMemoryInfo`).

use windows_sys::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::process::ProcessMemory;

pub fn memory() -> Option<ProcessMemory> {
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>();
    let mut c = PROCESS_MEMORY_COUNTERS_EX {
        cb: u32::try_from(size).ok()?,
        ..Default::default()
    };
    // SAFETY: the pseudo-handle from GetCurrentProcess needs no closing; `c` is a
    // PROCESS_MEMORY_COUNTERS_EX whose `cb` says its size, which the call may fill
    // through the PROCESS_MEMORY_COUNTERS pointer (the _EX struct starts with it).
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&raw mut c).cast::<PROCESS_MEMORY_COUNTERS>(),
            c.cb,
        )
    };
    (ok != 0).then_some(ProcessMemory {
        resident: c.WorkingSetSize as u64,
        private: c.PrivateUsage as u64,
        threads: None,
    })
}

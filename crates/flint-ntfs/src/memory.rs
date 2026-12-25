//! Windows process memory telemetry and working-set trimming for ultra-low background RAM.

use std::mem::size_of;

use windows_sys::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};

#[derive(Clone, Copy, Debug, Default)]
pub struct ProcessMemory {
    /// Current resident Working Set (includes shared/mmap pages currently mapped).
    pub working_set_bytes: u64,
    /// Private committed bytes (heap/stack exclusive to this process — the true RAM footprint!).
    pub private_bytes: u64,
    /// Peak working set since process start.
    pub peak_working_set_bytes: u64,
}

pub fn current_process_memory() -> ProcessMemory {
    let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        PageFaultCount: 0,
        PeakWorkingSetSize: 0,
        WorkingSetSize: 0,
        QuotaPeakPagedPoolUsage: 0,
        QuotaPagedPoolUsage: 0,
        QuotaPeakNonPagedPoolUsage: 0,
        QuotaNonPagedPoolUsage: 0,
        PagefileUsage: 0,
        PeakPagefileUsage: 0,
        PrivateUsage: 0,
    };

    // SAFETY: `pmc` is properly initialized with its byte size and valid for the call duration.
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
            size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        )
    };
    if ok == 0 {
        return ProcessMemory::default();
    }
    ProcessMemory {
        working_set_bytes: pmc.WorkingSetSize as u64,
        private_bytes: pmc.PrivateUsage as u64,
        peak_working_set_bytes: pmc.PeakWorkingSetSize as u64,
    }
}

/// Hints Windows to trim idle pages (including untouched mmap views) out of the process working set.
/// Called when FLINT hides to the system tray so idle RAM drops to < 10 MB.
pub fn trim_working_set() -> bool {
    // SAFETY: Passing `(usize::MAX, usize::MAX)` to `SetProcessWorkingSetSize` is the documented
    // Win32 mechanism to empty the current process working set cleanly without corrupting memory.
    unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) != 0 }
}

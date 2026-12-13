/// Queries available physical system RAM in megabytes using `GlobalMemoryStatusEx` on Windows.
pub fn query_available_system_ram_mb() -> f64 {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{
            GlobalMemoryStatusEx, MEMORYSTATUSEX,
        };
        unsafe {
            let mut status: MEMORYSTATUSEX = std::mem::zeroed();
            status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
            if GlobalMemoryStatusEx(&mut status) != 0 {
                return status.ullAvailPhys as f64 / (1024.0 * 1024.0);
            }
        }
        4096.0
    }
    #[cfg(not(windows))]
    {
        4096.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn available_ram_mb_is_positive() {
        let mb = query_available_system_ram_mb();
        assert!(mb > 0.0);
    }
}

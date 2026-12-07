//! How much memory this process uses, for the About page in Options.
//! Linux reads `/proc/self/status`, Windows asks `GetProcessMemoryInfo`, macOS
//! is not done yet.

/// Memory of the running rdm process, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessMemory {
    /// In RAM right now (Linux `VmRSS`, Windows working set), shared library pages
    /// included.
    pub resident: u64,
    /// Memory that belongs to rdm alone (Linux `RssAnon`, Windows private bytes):
    /// heap, buffers and driver allocations, not program code.
    pub private: u64,
    /// Threads, where the OS says.
    pub threads: Option<u32>,
}

/// `None` where the OS gives no answer.
pub fn memory() -> Option<ProcessMemory> {
    #[cfg(target_os = "linux")]
    {
        parse_status(&std::fs::read_to_string("/proc/self/status").ok()?)
    }
    #[cfg(windows)]
    {
        crate::win::process::memory()
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        None
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_status(text: &str) -> Option<ProcessMemory> {
    let field = |name: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
            .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
    };
    Some(ProcessMemory {
        resident: field("VmRSS")? * 1024,
        private: field("RssAnon")? * 1024,
        threads: field("Threads").and_then(|n| u32::try_from(n).ok()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_status() {
        let s = "Name:\trdm\nVmRSS:\t  190236 kB\nRssAnon:\t   46620 kB\nRssFile:\t  1 kB\nThreads:\t25\n";
        assert_eq!(
            parse_status(s),
            Some(ProcessMemory {
                resident: 190_236 * 1024,
                private: 46_620 * 1024,
                threads: Some(25),
            })
        );
        assert_eq!(parse_status("Name:\trdm\n"), None);
    }

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn reads_our_own_memory() {
        let m = memory().unwrap();
        assert!(m.resident > 0 && m.private > 0 && m.private <= m.resident * 4);
    }
}

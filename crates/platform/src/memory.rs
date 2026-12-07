//! Give memory that rdm has freed back to the system.
//!
//! On Linux, glibc's malloc keeps freed memory inside the process to reuse it
//! later. After a big burst (the window open, or many downloads at once) that can
//! be tens of MiB that rdm no longer uses. `malloc_trim` hands it back. Other
//! systems give memory back on their own, so there this does nothing.

/// Hand freed memory back to the system. Call it when rdm goes quiet (the window
/// closed, downloads stopped), not in a loop: it locks the allocator while it
/// walks the heap.
pub fn give_back() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    gnu::trim();
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
mod gnu {
    pub fn trim() {
        // SAFETY: malloc_trim takes no pointers. It only changes glibc's own
        // allocator state, under the allocator's own locks, and any thread may
        // call it at any time.
        unsafe {
            libc::malloc_trim(0);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn give_back_is_safe_to_call_any_time() {
        let v: Vec<Vec<u8>> = (0..64).map(|_| vec![1u8; 256 << 10]).collect();
        drop(v);
        super::give_back();
        super::give_back();
    }
}

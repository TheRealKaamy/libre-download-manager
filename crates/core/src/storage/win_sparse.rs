//! Sparse part files on Windows. The only `unsafe` in the engine.
//!
//! Segmented downloads write far into the file right away. On NTFS, writing past
//! the valid data length makes the kernel zero-fill the gap first, which stalls a
//! large download for as long as writing gigabytes of zeros takes. A sparse file
//! skips that. Failure (FAT/exFAT, some network shares) is harmless: the caller logs
//! it and continues with a normal file.
#![allow(unsafe_code)]

use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;

use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;

/// Mark `f` sparse. Call before `set_len`.
pub fn set_sparse(f: &File) -> io::Result<()> {
    let mut returned: u32 = 0;
    // SAFETY: the handle is valid for as long as `f` is borrowed. FSCTL_SET_SPARSE
    // with no input buffer (null, 0) sets the sparse flag and has no output buffer
    // (null, 0). `returned` is a valid u32 for the call's duration. The overlapped
    // pointer is null because std opens files for synchronous I/O.
    let ok = unsafe {
        DeviceIoControl(
            f.as_raw_handle(),
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &raw mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

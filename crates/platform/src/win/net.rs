//! "Is there a network?" on Windows: does the routing table have a route
//! to a public address? `GetBestInterface` / `GetBestInterfaceEx` only look the
//! route up; nothing is sent. Same meaning as the Linux check (a default route).

use windows_sys::Win32::Foundation::NO_ERROR;
use windows_sys::Win32::NetworkManagement::IpHelper::{GetBestInterface, GetBestInterfaceEx};
use windows_sys::Win32::Networking::WinSock::{
    AF_INET6, IN6_ADDR, IN6_ADDR_0, SOCKADDR, SOCKADDR_IN6,
};

/// True when IPv4 or IPv6 traffic to the internet has a route.
pub fn has_route() -> bool {
    let mut index = 0u32;
    // 1.1.1.1 in network byte order (the bytes as they are in memory).
    let v4 = u32::from_ne_bytes([1, 1, 1, 1]);
    // SAFETY: plain value in, a valid `&mut u32` out.
    if unsafe { GetBestInterface(v4, &mut index) } == NO_ERROR {
        return true;
    }
    // 2606:4700:4700::1111
    let addr = SOCKADDR_IN6 {
        sin6_family: AF_INET6,
        sin6_addr: IN6_ADDR {
            u: IN6_ADDR_0 {
                Byte: [
                    0x26, 0x06, 0x47, 0x00, 0x47, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0x11, 0x11,
                ],
            },
        },
        ..SOCKADDR_IN6::default()
    };
    // SAFETY: `addr` is a complete SOCKADDR_IN6 (family set), which is what
    // GetBestInterfaceEx reads through the SOCKADDR pointer; `index` is a valid out
    // pointer. Both outlive the call.
    unsafe {
        GetBestInterfaceEx(
            (&addr as *const SOCKADDR_IN6).cast::<SOCKADDR>(),
            &mut index,
        ) == NO_ERROR
    }
}

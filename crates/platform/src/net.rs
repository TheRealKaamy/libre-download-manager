//! Is there a network? Linux: a default route in `/proc/net/route`
//! or `/proc/net/ipv6_route` (works with `NetworkManager`, systemd-networkd, iwd and
//! others; no D-Bus needed). Windows: a route to a public address in the routing
//! table (`GetBestInterface`, nothing is sent). Other systems: unknown for now
//! (`None`), so rdm never treats them as offline.

/// `Some(true)` when the system has a default route, `Some(false)` when it has
/// none, `None` when this system can't tell.
pub fn has_default_route() -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        let v4 = std::fs::read_to_string("/proc/net/route").ok();
        let v6 = std::fs::read_to_string("/proc/net/ipv6_route").ok();
        if v4.is_none() && v6.is_none() {
            return None;
        }
        Some(v4.as_deref().is_some_and(v4_has_default) || v6.as_deref().is_some_and(v6_has_default))
    }
    #[cfg(windows)]
    {
        Some(crate::win::net::has_route())
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        None
    }
}

/// `/proc/net/route`: a line with destination 00000000, mask 00000000 and the
/// `RTF_UP` flag, on an interface other than `lo`.
pub fn v4_has_default(text: &str) -> bool {
    text.lines().skip(1).any(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        f.len() >= 8
            && f[0] != "lo"
            && f[1] == "00000000"
            && f[7] == "00000000"
            && u32::from_str_radix(f[3], 16).is_ok_and(|flags| flags & 0x1 != 0)
    })
}

/// `/proc/net/ipv6_route`: destination `::/0` with a real next hop or device route,
/// not on `lo`, not a reject route (flag 0x200).
pub fn v6_has_default(text: &str) -> bool {
    text.lines().any(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        f.len() >= 10
            && f[0].bytes().all(|b| b == b'0')
            && f[1] == "00"
            && f[9] != "lo"
            && u32::from_str_radix(f[8], 16)
                .is_ok_and(|flags| flags & 0x1 != 0 && flags & 0x200 == 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const V4: &str =
        "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT
wlan0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0
wlan0\t0001A8C0\t00000000\t0001\t0\t0\t600\t00FFFFFF\t0\t0\t0
";
    const V4_LAN_ONLY: &str =
        "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT
wlan0\t0001A8C0\t00000000\t0001\t0\t0\t600\t00FFFFFF\t0\t0\t0
";
    const V6: &str = "00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000001 00000400 00000001 00000000 00000003 wlan0
00000000000000000000000000000000 00 00000000000000000000000000000000 00 00000000000000000000000000000000 ffffffff 00000001 00000000 00200200       lo
";
    const V6_REJECT_ONLY: &str = "00000000000000000000000000000000 00 00000000000000000000000000000000 00 00000000000000000000000000000000 ffffffff 00000001 00000000 00200200       lo
";

    #[test]
    fn default_routes_are_found() {
        assert!(v4_has_default(V4));
        assert!(!v4_has_default(V4_LAN_ONLY));
        assert!(v6_has_default(V6));
        assert!(!v6_has_default(V6_REJECT_ONLY));
        assert!(!v4_has_default(""));
    }
}

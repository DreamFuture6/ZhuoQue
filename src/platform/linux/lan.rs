//! 和 Windows 一样，只允许物理以太网和 Wi-Fi 上的私有直连地址。
use super::{Ipv4Addr, Lan, Result};
use std::{ffi::CStr, net::UdpSocket, os::fd::AsRawFd};

pub(super) fn interfaces() -> Vec<Lan> {
    let mut head = std::ptr::null_mut();
    let mut lans = Vec::new();
    // getifaddrs 返回的地址、掩码和设备名均由同一链表持有。
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return lans;
        }
        let mut next = head;
        while let Some(iface) = next.as_ref() {
            next = iface.ifa_next;
            let flags = iface.ifa_flags as i32;
            if flags & (libc::IFF_UP | libc::IFF_RUNNING) != libc::IFF_UP | libc::IFF_RUNNING
                || flags & (libc::IFF_LOOPBACK | libc::IFF_POINTOPOINT) != 0
                || iface.ifa_addr.is_null()
                || iface.ifa_netmask.is_null()
                || (*iface.ifa_addr).sa_family != libc::AF_INET as u16
            {
                continue;
            }
            let ip = Ipv4Addr::from(
                (*iface.ifa_addr.cast::<libc::sockaddr_in>())
                    .sin_addr
                    .s_addr
                    .to_ne_bytes(),
            );
            let mask = u32::from_be(
                (*iface.ifa_netmask.cast::<libc::sockaddr_in>())
                    .sin_addr
                    .s_addr,
            );
            let prefix = mask.leading_ones();
            if !ip.is_private() || !(1..=30).contains(&prefix) || mask.count_ones() != prefix {
                continue;
            }
            let Ok(name) = CStr::from_ptr(iface.ifa_name).to_str() else {
                continue;
            };
            let sys = std::path::Path::new("/sys/class/net").join(name);
            if sys.join("device").exists()
                && std::fs::read_to_string(sys.join("type")).is_ok_and(|s| s.trim() == "1")
            {
                lans.push(Lan {
                    ip,
                    prefix: prefix as u8,
                    index: libc::if_nametoindex(iface.ifa_name),
                });
            }
        }
        libc::freeifaddrs(head);
    }
    lans
}

pub(super) fn route(peer: Ipv4Addr) -> Result<Lan> {
    let lans = interfaces();
    if lans.iter().any(|l| l.ip == peer) || !lans.iter().any(|l| l.allows(peer)) {
        return Err("请输入同网段其他设备的私有 IPv4".into());
    }
    // UDP connect 只做路由选择，不发送数据。要求普通路由和禁止网关的路由一致。
    let source = |direct| -> Result<_> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        let on = 1i32;
        if direct
            && unsafe {
                libc::setsockopt(
                    socket.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_DONTROUTE,
                    (&raw const on).cast(),
                    size_of_val(&on) as _,
                )
            } != 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        socket.connect((peer, super::PORT))?;
        Ok(socket.local_addr()?.ip())
    };
    let ip = source(true)?;
    if source(false)? == ip
        && let Some(l) = lans.into_iter().find(|l| l.ip == ip && l.allows(peer))
    {
        return Ok(l);
    }
    Err("只允许同一以太网或 Wi-Fi 直连网段".into())
}

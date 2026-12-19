//! getifaddrs/freeifaddrs для Android API < 24: в bionic они появились только в API 24,
//! а Станция 1 работает на Android 6.0.1 (API 23). Достаточно IPv4 через SIOCGIFCONF.

use std::ffi::{CStr, CString};
use std::{mem, ptr};

#[repr(C)]
#[derive(Clone, Copy)]
struct IfReq {
    name: [libc::c_char; 16],
    data: [u8; 24],
}

#[repr(C)]
struct IfConf {
    len: libc::c_int,
    buf: *mut IfReq,
}

fn sockaddr_copy(data: &[u8; 24]) -> *mut libc::sockaddr {
    let mut sa: libc::sockaddr_in = unsafe { mem::zeroed() };
    unsafe { ptr::copy_nonoverlapping(data.as_ptr(), (&mut sa as *mut libc::sockaddr_in).cast::<u8>(), mem::size_of::<libc::sockaddr_in>()) };
    Box::into_raw(Box::new(sa)).cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getifaddrs(out: *mut *mut libc::ifaddrs) -> libc::c_int {
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return -1;
        }
        let mut reqs: [IfReq; 32] = mem::zeroed();
        let mut conf = IfConf { len: mem::size_of_val(&reqs) as libc::c_int, buf: reqs.as_mut_ptr() };
        if libc::ioctl(fd, libc::SIOCGIFCONF as _, &mut conf as *mut IfConf) < 0 {
            libc::close(fd);
            return -1;
        }
        let count = (conf.len.max(0) as usize / mem::size_of::<IfReq>()).min(reqs.len());
        let mut head: *mut libc::ifaddrs = ptr::null_mut();
        let mut tail: *mut *mut libc::ifaddrs = &mut head;
        for req in &reqs[..count] {
            if req.data[0] != libc::AF_INET as u8 {
                continue;
            }
            let mut flags_req = IfReq { name: req.name, data: [0; 24] };
            let flags = if libc::ioctl(fd, libc::SIOCGIFFLAGS as _, &mut flags_req as *mut IfReq) == 0 {
                u16::from_ne_bytes([flags_req.data[0], flags_req.data[1]]) as libc::c_uint
            } else {
                0
            };
            let mut mask_req = IfReq { name: req.name, data: [0; 24] };
            let netmask = if libc::ioctl(fd, libc::SIOCGIFNETMASK as _, &mut mask_req as *mut IfReq) == 0 {
                sockaddr_copy(&mask_req.data)
            } else {
                ptr::null_mut()
            };
            let mut entry: libc::ifaddrs = mem::zeroed();
            entry.ifa_name = CString::from(CStr::from_ptr(req.name.as_ptr())).into_raw();
            entry.ifa_flags = flags;
            entry.ifa_addr = sockaddr_copy(&req.data);
            entry.ifa_netmask = netmask;
            let node = Box::into_raw(Box::new(entry));
            *tail = node;
            tail = &mut (*node).ifa_next;
        }
        libc::close(fd);
        *out = head;
        0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn freeifaddrs(list: *mut libc::ifaddrs) {
    unsafe {
        let mut cur = list;
        while !cur.is_null() {
            let node = Box::from_raw(cur);
            cur = node.ifa_next;
            if !node.ifa_name.is_null() {
                drop(CString::from_raw(node.ifa_name));
            }
            for sa in [node.ifa_addr, node.ifa_netmask] {
                if !sa.is_null() {
                    drop(Box::from_raw(sa.cast::<libc::sockaddr_in>()));
                }
            }
        }
    }
}

//! The sockets this process is listening on, as the kernel reports them.
//!
//! [`own`] walks the process's open descriptors (`/dev/fd`, on macOS and
//! Linux) and asks the kernel about each socket: TCP sockets accepting
//! connections, and UDP sockets bound to a port and not connected to a peer,
//! are listeners. It reads; it never changes a descriptor. A descriptor that
//! another thread closes meanwhile answers `EBADF` and is skipped; one reused
//! meanwhile is reported as what it then is.

use std::mem::{MaybeUninit, size_of};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Protocol {
    Tcp,
    Udp,
}

impl std::fmt::Display for Protocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
        })
    }
}

/// One listening socket of this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Listener {
    pub protocol: Protocol,
    pub address: SocketAddr,
}

impl std::fmt::Display for Listener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.protocol, self.address)
    }
}

/// Every TCP and UDP listener this process has open right now.
pub fn own() -> std::io::Result<Vec<Listener>> {
    let mut listeners = Vec::new();
    for entry in std::fs::read_dir("/dev/fd")? {
        let Some(fd) = entry?
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        if let Some(listener) = listener(fd) {
            listeners.push(listener);
        }
    }
    Ok(listeners)
}

fn listener(fd: libc::c_int) -> Option<Listener> {
    let protocol = match socket_option(fd, libc::SO_TYPE)? {
        libc::SOCK_STREAM if socket_option(fd, libc::SO_ACCEPTCONN)? != 0 => Protocol::Tcp,
        libc::SOCK_DGRAM if !connected(fd) => Protocol::Udp,
        _ => return None,
    };
    let address = local_address(fd)?;
    (address.port() != 0).then_some(Listener { protocol, address })
}

/// An integer socket option, or `None` when `fd` is not a socket.
fn socket_option(fd: libc::c_int, option: libc::c_int) -> Option<libc::c_int> {
    let mut value: libc::c_int = 0;
    let mut length = size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `value` and `length` are live locals that outlive the call, and
    // `length` holds the size of `value`. A closed or non-socket `fd` only
    // makes the call fail.
    let result = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            option,
            (&raw mut value).cast(),
            &raw mut length,
        )
    };
    (result == 0).then_some(value)
}

fn connected(fd: libc::c_int) -> bool {
    let mut storage = MaybeUninit::<libc::sockaddr_storage>::zeroed();
    let mut length = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    // SAFETY: `storage` is a zeroed sockaddr_storage and `length` its size;
    // both outlive the call.
    unsafe { libc::getpeername(fd, storage.as_mut_ptr().cast(), &raw mut length) == 0 }
}

fn local_address(fd: libc::c_int) -> Option<SocketAddr> {
    let mut storage = MaybeUninit::<libc::sockaddr_storage>::zeroed();
    let mut length = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    // SAFETY: as in `connected`.
    if unsafe { libc::getsockname(fd, storage.as_mut_ptr().cast(), &raw mut length) } != 0 {
        return None;
    }
    // SAFETY: the storage started zeroed and getsockname filled at most
    // `length` bytes of it, so every byte is initialised.
    let storage = unsafe { storage.assume_init() };
    match libc::c_int::from(storage.ss_family) {
        libc::AF_INET => {
            // SAFETY: the family says the storage holds a sockaddr_in, which
            // is smaller than sockaddr_storage and needs no stricter alignment.
            let v4 = unsafe { *(&raw const storage).cast::<libc::sockaddr_in>() };
            Some(SocketAddr::V4(SocketAddrV4::new(
                Ipv4Addr::from(u32::from_be(v4.sin_addr.s_addr)),
                u16::from_be(v4.sin_port),
            )))
        }
        libc::AF_INET6 => {
            // SAFETY: as above, for sockaddr_in6.
            let v6 = unsafe { *(&raw const storage).cast::<libc::sockaddr_in6>() };
            Some(SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::from(v6.sin6_addr.s6_addr),
                u16::from_be(v6.sin6_port),
                v6.sin6_flowinfo,
                v6.sin6_scope_id,
            )))
        }
        _ => None,
    }
}

//! A port of ours alone, even while the service is not running.
//!
//! Windows reconnects to the port after a crash. Whoever answered in our place could pass for the
//! drive, so the port is reserved: to listen there one needs a token, which only administrators can
//! ask for.

use super::error;
use std::{
    io,
    net::TcpListener,
    os::windows::io::{AsRawSocket, FromRawSocket},
};
use windows::Win32::{NetworkManagement::IpHelper::*, Networking::WinSock::*};

fn check(what: &str, code: u32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(error(format!("{what}: {}", io::Error::from_raw_os_error(code as i32))))
    }
}

/// Finds a free port, from `first` on, and reserves it until [`release`], across restarts too.
pub fn reserve(first: u16) -> io::Result<u16> {
    let mut last = Err(error("no local port can be reserved"));
    for port in first..first.saturating_add(100) {
        last = reserve_only(port).map(|()| port);
        if last.is_ok() {
            break;
        }
    }
    last
}

/// Reserves this port and no other.
pub fn reserve_only(port: u16) -> io::Result<()> {
    let mut token = 0;
    // SAFETY: the token is valid for the call.
    check("no local port can be reserved", unsafe { CreatePersistentTcpPortReservation(port.to_be(), 1, &mut token) })?;
    // It may be in use already, by who took it before.
    listen_on(port).map(drop).inspect_err(|_| release(port))?;
    super::settle();
    Ok(())
}

/// Whether the port is still reserved. Resetting the network of Windows takes that away.
pub fn reserved(port: u16) -> bool {
    let mut token = 0;
    // SAFETY: the token is valid for the call.
    unsafe { LookupPersistentTcpPortReservation(port.to_be(), 1, &mut token) == 0 }
}

pub fn release(port: u16) {
    // SAFETY: plain values.
    unsafe { DeletePersistentTcpPortReservation(port.to_be(), 1) };
}

/// Listens on a reserved port, reachable from this computer only.
pub fn listen_on(port: u16) -> io::Result<TcpListener> {
    let mut token = INET_PORT_RESERVATION_TOKEN::default();
    // SAFETY: the token is valid for the call.
    check("the local port is not reserved any more", unsafe { LookupPersistentTcpPortReservation(port.to_be(), 1, &mut token.Token) })?;
    let failed = || Err(io::Error::last_os_error());
    // Any socket of the standard library starts the network of the process.
    drop(std::net::UdpSocket::bind("127.0.0.1:0"));
    // SAFETY: the socket is owned by the listener from the start, which closes it; the structures
    // live as long as the calls and have the sizes stated.
    unsafe {
        let s = WSASocketW(i32::from(AF_INET.0), SOCK_STREAM.0, IPPROTO_TCP.0, None, 0, WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT)?;
        let listener = TcpListener::from_raw_socket(s.0 as _);
        let s = SOCKET(listener.as_raw_socket() as _);
        let (mut out, mut returned) = (INET_PORT_RESERVATION_INSTANCE::default(), 0);
        if WSAIoctl(s, SIO_ASSOCIATE_PORT_RESERVATION, Some((&raw const token).cast()), size_of_val(&token) as u32, Some((&raw mut out).cast()), size_of_val(&out) as u32, &mut returned, None, None) != 0 {
            return failed();
        }
        // Not together with anyone who listens on every address.
        if setsockopt(s, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, Some(&1i32.to_ne_bytes())) != 0 {
            return failed();
        }
        let address = SOCKADDR_IN { sin_family: AF_INET, sin_port: port.to_be(), sin_addr: IN_ADDR { S_un: IN_ADDR_0 { S_addr: u32::from_ne_bytes([127, 0, 0, 1]) } }, sin_zero: [0; 8] };
        if bind(s, (&raw const address).cast(), size_of_val(&address) as i32) != 0 || listen(s, 16) != 0 {
            return failed();
        }
        Ok(listener)
    }
}

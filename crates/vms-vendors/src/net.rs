use std::io::{self, ErrorKind};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};

/// Reads one datagram, waiting up to the socket's read timeout.
///
/// On Windows a read that times out as a datagram arrives can lose it. A peek that times out
/// leaves it queued, so the wait is a peek and the read follows it. Windows also reports the
/// "port unreachable" answer to an earlier datagram as an error of the next read. That says
/// nothing about what is still to come, so it is read past. Only a read takes it off the
/// queue: every peek returns it again.
pub(crate) fn read_datagram(socket: &UdpSocket, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
    loop {
        match socket.peek_from(buf) {
            Err(e) if e.kind() != ErrorKind::ConnectionReset => return Err(e),
            _ => {}
        }
        match socket.recv_from(buf) {
            Err(e) if e.kind() == ErrorKind::ConnectionReset => {}
            read => return read,
        }
    }
}

/// Whether `ip` is a public address. A vendor's service may name the hosts to connect to, and
/// must not lead the app to a device on its own network.
pub(crate) fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => match ip.segments() {
            [0, 0, 0, 0, 0, 0xFFFF, a, b] | [0x64, 0xFF9B, 0, 0, 0, 0, a, b] => {
                public_v4(Ipv4Addr::from(u32::from(a) << 16 | u32::from(b)))
            }
            [0x2002, a, b, ..] => public_v4(Ipv4Addr::from(u32::from(a) << 16 | u32::from(b))),
            // Teredo carries an IPv4 address too, scrambled.
            [0x2001, 0, ..] => false,
            // Global unicast is all in 2000::/3.
            [first, ..] => first & 0xE000 == 0x2000,
        },
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || a == 0
        || (a == 100 && (64..128).contains(&b))
        || (a, b, c) == (192, 0, 0)
        || (a == 198 && (18..20).contains(&b))
        // Multicast, reserved and broadcast.
        || a >= 224)
}

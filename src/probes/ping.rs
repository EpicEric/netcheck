use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use socket2::{Domain, Protocol, Socket, Type};
use tokio::sync::oneshot;

use super::{command, elapsed_ms};
use crate::os::{Host, Os};

// ponytail: TCP fallback uses port 53, routers and public resolvers answer it, ISP hops do not
const TCP_PORT: u16 = 53;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Method {
    Icmp,
    Binary,
    Tcp,
}

static SEQUENCE: AtomicU16 = AtomicU16::new(1);
static PENDING: Mutex<Vec<(u16, Ipv4Addr, oneshot::Sender<Instant>)>> = Mutex::new(Vec::new());

fn icmp_socket() -> Option<UdpSocket> {
    Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::ICMPV4))
        .ok()
        .map(UdpSocket::from)
}

pub fn method() -> Method {
    static METHOD: OnceLock<Method> = OnceLock::new();
    *METHOD.get_or_init(|| {
        if icmp_socket().is_some() {
            return Method::Icmp;
        }
        let has_ping = std::process::Command::new("ping")
            .args(Host::ping("127.0.0.1", Duration::from_secs(1)))
            .output()
            .is_ok_and(|output| output.status.success());
        if has_ping {
            Method::Binary
        } else {
            Method::Tcp
        }
    })
}

pub async fn ping(ip: IpAddr, timeout: Duration) -> Option<f64> {
    match (method(), ip) {
        (Method::Icmp, IpAddr::V4(ip)) => icmp(ip, timeout).await,
        (Method::Binary, _) => binary(ip, timeout).await,
        // ponytail: no ICMPv6 socket, every probed target is IPv4 today
        _ => tcp(ip, timeout).await,
    }
}

pub fn echo_request(sequence: u16) -> Vec<u8> {
    let mut packet = vec![8, 0, 0, 0, 0x4e, 0x43];
    packet.extend(sequence.to_be_bytes());
    packet.extend(b"netcheck");
    let checksum = checksum(&packet);
    packet[2..4].copy_from_slice(&checksum.to_be_bytes());
    packet
}

pub fn checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = data
        .chunks(2)
        .map(|pair| u32::from(u16::from_be_bytes([pair[0], *pair.get(1).unwrap_or(&0)])))
        .sum();
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

// Linux hands the ICMP message alone, macOS keeps the IPv4 header in front of it
pub fn echo_reply_sequence(packet: &[u8]) -> Option<u16> {
    let packet = match packet.first() {
        Some(byte) if byte >> 4 == 4 => packet.get(usize::from(byte & 0x0f) * 4..)?,
        _ => packet,
    };
    if packet.len() < 8 || packet[0] != 0 {
        return None;
    }
    Some(u16::from_be_bytes([packet[6], packet[7]]))
}

// One socket for every target, like a long running ping. A socket per probe is a new
// NAT session every time and some routers drop bursts of new sessions.
fn shared_socket() -> Option<&'static UdpSocket> {
    static SOCKET: OnceLock<Option<UdpSocket>> = OnceLock::new();
    SOCKET
        .get_or_init(|| {
            let socket = icmp_socket()?;
            let receiver = socket.try_clone().ok()?;
            std::thread::spawn(move || receive(receiver));
            Some(socket)
        })
        .as_ref()
}

fn receive(socket: UdpSocket) {
    let mut buffer = [0u8; 1500];
    while let Ok((size, from)) = socket.recv_from(&mut buffer) {
        let arrived = Instant::now();
        let Some(sequence) = echo_reply_sequence(&buffer[..size]) else {
            continue;
        };
        let mut pending = PENDING.lock().expect("pending pings lock poisoned");
        let position = pending
            .iter()
            .position(|(expected, ip, _)| *expected == sequence && from.ip() == IpAddr::V4(*ip));
        if let Some(position) = position {
            // The caller may have timed out already, nothing to deliver then
            pending.swap_remove(position).2.send(arrived).ok();
        }
    }
}

async fn icmp(ip: Ipv4Addr, timeout: Duration) -> Option<f64> {
    let socket = shared_socket()?;
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let (sender, receiver) = oneshot::channel();
    PENDING
        .lock()
        .expect("pending pings lock poisoned")
        .push((sequence, ip, sender));
    let start = Instant::now();
    let reply = match socket.send_to(&echo_request(sequence), (ip, 0)) {
        Ok(_) => tokio::time::timeout(timeout, receiver)
            .await
            .ok()
            .and_then(Result::ok),
        Err(_) => None,
    };
    PENDING
        .lock()
        .expect("pending pings lock poisoned")
        .retain(|(expected, ..)| *expected != sequence);
    Some(reply?.duration_since(start).as_secs_f64() * 1000.0)
}

async fn binary(ip: IpAddr, timeout: Duration) -> Option<f64> {
    let output = command("ping", &Host::ping(&ip.to_string(), timeout)).await?;
    parse_ping_time(&output)
}

async fn tcp(ip: IpAddr, timeout: Duration) -> Option<f64> {
    let start = Instant::now();
    match tokio::time::timeout(timeout, tokio::net::TcpStream::connect((ip, TCP_PORT))).await {
        // A refused connection is still a round trip
        Ok(Ok(_)) => Some(elapsed_ms(start)),
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::ConnectionRefused => {
            Some(elapsed_ms(start))
        }
        _ => None,
    }
}

// Windows also prints "time<1ms" and translates the word, "tempo=14ms" in Portuguese
pub fn parse_ping_time(output: &str) -> Option<f64> {
    if let Some((_, rest)) = output.split_once("time=") {
        return rest
            .split(|character: char| character.is_whitespace() || character == 'm')
            .next()?
            .parse()
            .ok();
    }
    output.split_whitespace().find_map(|field| {
        let (_, time) = field.strip_suffix("ms")?.rsplit_once(['=', '<'])?;
        time.parse().ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_checksum() {
        let packet = echo_request(0x0102);
        assert_eq!(packet[0], 8);
        assert_eq!(&packet[6..8], &[1, 2]);
        // A packet carrying its own checksum sums to zero
        assert_eq!(checksum(&packet), 0);
        assert_eq!(checksum(&[0x45, 0x00, 0x00]), !0x4500);
    }

    #[test]
    fn linux_reply() {
        let mut reply = echo_request(77);
        reply[0] = 0;
        assert_eq!(echo_reply_sequence(&reply), Some(77));
        assert_eq!(echo_reply_sequence(&echo_request(77)), None);
        assert_eq!(echo_reply_sequence(&reply[..4]), None);
    }

    #[test]
    fn macos_reply_with_ip_header() {
        let mut reply = vec![
            0x45, 0, 0, 36, 0, 0, 0, 0, 64, 1, 0, 0, 1, 1, 1, 1, 10, 0, 0, 2,
        ];
        let mut icmp = echo_request(300);
        icmp[0] = 0;
        reply.extend(icmp);
        assert_eq!(echo_reply_sequence(&reply), Some(300));
    }

    #[test]
    fn ping_output() {
        let linux = "PING 192.168.10.1 (192.168.10.1) 56(84) bytes of data.
64 bytes from 192.168.10.1: icmp_seq=1 ttl=64 time=1.41 ms

--- 192.168.10.1 ping statistics ---
1 packets transmitted, 1 received, 0% packet loss, time 0ms
rtt min/avg/max/mdev = 1.411/1.411/1.411/0.000 ms
";
        assert_eq!(parse_ping_time(linux), Some(1.41));
        let macos = "PING 1.1.1.1 (1.1.1.1): 56 data bytes
64 bytes from 1.1.1.1: icmp_seq=0 ttl=57 time=14.213 ms

--- 1.1.1.1 ping statistics ---
1 packets transmitted, 1 packets received, 0.0% packet loss
round-trip min/avg/max/stddev = 14.213/14.213/14.213/0.000 ms
";
        assert_eq!(parse_ping_time(macos), Some(14.213));
        assert_eq!(
            parse_ping_time("64 bytes from ::1: icmp_seq=1 time=0.040ms"),
            Some(0.04)
        );
        assert_eq!(parse_ping_time("Request timeout for icmp_seq 0"), None);
        let windows = "
Pinging 1.1.1.1 with 32 bytes of data:
Reply from 1.1.1.1: bytes=32 time=14ms TTL=57

Ping statistics for 1.1.1.1:
    Packets: Sent = 1, Received = 1, Lost = 0 (0% loss),
Approximate round trip times in milli-seconds:
    Minimum = 14ms, Maximum = 14ms, Average = 14ms
";
        assert_eq!(parse_ping_time(windows), Some(14.0));
        assert_eq!(
            parse_ping_time("Reply from 192.168.1.1: bytes=32 time<1ms TTL=64"),
            Some(1.0)
        );
        assert_eq!(
            parse_ping_time("Resposta de 1.1.1.1: bytes=32 tempo=14ms TTL=57"),
            Some(14.0)
        );
        assert_eq!(
            parse_ping_time("Reply from 192.168.1.1: Destination host unreachable."),
            None
        );
    }
}

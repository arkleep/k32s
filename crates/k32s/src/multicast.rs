use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

use anyhow::Result;
use proto::mdns;

const REJOIN: Duration = Duration::from_secs(5);

fn listen_mdns() -> Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket.set_reuse_port(true)?;
    socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, mdns::PORT).into())?;
    socket.set_read_timeout(Some(REJOIN))?;
    Ok(socket.into())
}

fn join_networks(socket: &UdpSocket) -> bool {
    let mut joined = false;
    for interface in if_addrs::get_if_addrs().unwrap_or_default() {
        let std::net::IpAddr::V4(address) = interface.ip() else { continue };
        if !address.is_loopback() {
            joined |= match socket.join_multicast_v4(&mdns::GROUP.into(), &address) {
                Ok(()) => true,
                Err(e) => e.kind() == ErrorKind::AddrInUse,
            };
        }
    }
    joined
}

fn answer_mdns(socket: UdpSocket, port: u16) {
    let mut buffer = [0; 1500];
    let (mut joined, mut checked) = (true, None::<Instant>);
    loop {
        if checked.is_none_or(|at| at.elapsed() >= REJOIN) {
            let now = join_networks(&socket);
            if now != joined {
                eprintln!("{}", if now { "nodes can find this server again" } else { "no network, so nodes can't find this server yet" });
            }
            (joined, checked) = (now, Some(Instant::now()));
        }
        match socket.recv_from(&mut buffer) {
            Ok((len, from)) => {
                if let Some(answer) = mdns::answer(&buffer[..len], port) {
                    let _ = socket.send_to(&answer, from);
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => std::thread::sleep(Duration::from_secs(1)),
        }
    }
}

pub fn advertise(port: u16) {
    match listen_mdns() {
        Ok(socket) => drop(std::thread::spawn(move || answer_mdns(socket, port))),
        Err(e) => eprintln!("nodes can't find this server by themselves: {e:#}"),
    }
}

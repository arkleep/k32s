use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::time::{Duration, Instant};

use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sys;
use proto::NodeConfig;

use crate::workload;

const ADDRESS: &str = "127.0.0.1:6532";
const CHUNK: usize = 256;
const IDLE: Duration = Duration::from_secs(20);

pub struct Network;

impl Network {
    pub fn new(_: &NodeConfig, _: EspDefaultNvsPartition) -> Self {
        sys::esp!(unsafe { sys::esp_netif_init() }).expect("netif");
        sys::esp!(unsafe { sys::uart_driver_install(0, 8192, 0, 0, core::ptr::null_mut(), 0) }).expect("uart");
        let listener = TcpListener::bind(ADDRESS).expect("listen");
        workload::spawn_on(Core::Core0, workload::AGENT_PRIORITY, c"usblink", 8192, move || listener.incoming().flatten().for_each(relay));
        Network
    }
    pub fn ensure_up(&mut self) -> Result<(), String> {
        Ok(())
    }
    pub fn find_server(&self, _: &NodeConfig) -> Option<String> {
        Some(ADDRESS.into())
    }
}

fn send(kind: char, data: &[u8]) {
    let mut line = format!("\n~{kind}");
    data.iter().for_each(|b| line.push_str(&format!("{b:02x}")));
    let sum = data.iter().fold(0u32, |s, b| s.wrapping_mul(31).wrapping_add(*b as u32));
    line.push_str(&format!(" {sum:08x}\n"));
    let _ = std::io::stdout().write_all(line.as_bytes());
    let _ = std::io::stdout().flush();
}

fn relay(mut stream: TcpStream) {
    let _ = stream.set_nonblocking(true);
    let mut input = Vec::new();
    unsafe { sys::uart_flush_input(0) };
    send('+', &[]);
    let (mut expected, mut active) = (0u32, Instant::now());
    let mut buffer = [0; CHUNK];
    while active.elapsed() < IDLE {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(len) => {
                send('>', &buffer[..len]);
                active = Instant::now();
                continue;
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            Err(_) => break,
        }
        let mut raw = [0u8; 512];
        let len = unsafe { sys::uart_read_bytes(0, raw.as_mut_ptr().cast(), raw.len() as u32, 5) };
        input.extend(&raw[..len.max(0) as usize]);
        while let Some(end) = input.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = input.drain(..=end).collect();
            let Some((number, data)) = parse(&line) else { continue };
            active = Instant::now();
            if number == expected {
                expected += 1;
                if data.is_empty() {
                    let _ = stream.shutdown(Shutdown::Write);
                    send('.', &number.to_be_bytes());
                    return;
                }
                let _ = stream.set_nonblocking(false);
                if stream.write_all(&data).is_err() {
                    break;
                }
                let _ = stream.set_nonblocking(true);
            }
            send('.', &number.to_be_bytes());
        }
    }
    send('-', &[]);
}

fn parse(line: &[u8]) -> Option<(u32, Vec<u8>)> {
    let text = core::str::from_utf8(line).ok()?.trim().strip_prefix('~')?;
    let (payload, sum) = text.split_once(' ')?;
    let bytes: Option<Vec<u8>> =
        (0..payload.len()).step_by(2).map(|i| u8::from_str_radix(payload.get(i..i + 2)?, 16).ok()).collect();
    let bytes = bytes?;
    let actual = bytes.iter().fold(0u32, |s, b| s.wrapping_mul(31).wrapping_add(*b as u32));
    (u32::from_str_radix(sum, 16).ok()? == actual && bytes.len() >= 4)
        .then(|| (u32::from_be_bytes(bytes[..4].try_into().unwrap()), bytes[4..].to_vec()))
}

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(10);
const LONGEST_HEADER: u64 = 8192;

pub struct Body {
    stream: BufReader<TcpStream>,
    left: usize,
}

impl Body {
    pub fn read(&mut self, buffer: &mut [u8]) -> Result<usize, String> {
        let len = buffer.len().min(self.left);
        if len == 0 {
            return Ok(0);
        }
        match self.stream.read(&mut buffer[..len]).map_err(text)? {
            0 => Err("the connection closed early".into()),
            got => {
                self.left -= got;
                Ok(got)
            }
        }
    }

    pub fn read_all(mut self, limit: usize) -> Result<Vec<u8>, String> {
        if self.left > limit {
            return Err("the answer is too long".into());
        }
        let mut out = vec![0; self.left];
        let mut at = 0;
        while at < out.len() {
            at += self.read(&mut out[at..])?;
        }
        Ok(out)
    }
}

fn text(e: std::io::Error) -> String {
    e.to_string()
}

pub fn request(server: &str, method: &str, path: &str, body: &[u8]) -> Result<Body, String> {
    let address = server.to_socket_addrs().map_err(text)?.next().ok_or("unknown address")?;
    let mut stream = TcpStream::connect_timeout(&address, TIMEOUT).map_err(text)?;
    stream.set_read_timeout(Some(TIMEOUT)).map_err(text)?;
    stream.set_write_timeout(Some(TIMEOUT)).map_err(text)?;
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {server}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).map_err(text)?;
    stream.write_all(body).map_err(text)?;

    let mut stream = BufReader::new(stream);
    let mut header = stream.by_ref().take(LONGEST_HEADER);
    let mut line = String::new();
    header.read_line(&mut line).map_err(text)?;
    let status: u32 = line.split(' ').nth(1).and_then(|s| s.parse().ok()).ok_or("not an HTTP answer")?;
    if status != 200 {
        return Err(format!("the server answered {status}"));
    }
    let mut left = None;
    loop {
        line.clear();
        if header.read_line(&mut line).map_err(text)? == 0 {
            return Err("the answer has a bad header".into());
        }
        if line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                left = value.trim().parse().ok();
            }
        }
    }
    Ok(Body { stream, left: left.ok_or("the answer has no length")? })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn ask(answer: &'static [u8]) -> Result<Vec<u8>, String> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let server = std::thread::spawn(move || {
            let mut stream = listener.accept().unwrap().0;
            let mut asked = vec![0; 1000];
            let len = stream.read(&mut asked).unwrap();
            stream.write_all(answer).unwrap();
            String::from_utf8(asked[..len].to_vec()).unwrap()
        });
        let result = request(&address, "GET", "/x", b"").and_then(|b| b.read_all(100));
        assert!(server.join().unwrap().starts_with("GET /x HTTP/1.1\r\n"));
        result
    }

    #[test]
    fn reads_an_answer() {
        assert_eq!(ask(b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\nhello"), Ok(b"hello".to_vec()));
        assert_eq!(ask(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"), Ok(vec![]));
    }

    #[test]
    fn refuses_bad_answers() {
        for answer in [
            b"HTTP/1.1 404 Not Found\r\n\r\n".as_slice(),
            b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\nhel",
            b"HTTP/1.1 200 OK\r\ncontent-length: 999\r\n\r\n",
            b"HTTP/1.1 200 OK\r\n\r\nhello",
            b"HTTP/1.1 200 OK\r\ncontent-len",
            b"nonsense\r\n\r\n",
            b"",
        ] {
            assert!(ask(answer).is_err(), "{}", String::from_utf8_lossy(answer));
        }
    }
}

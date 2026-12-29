use proto::LogChunk;

pub const CRASH_TAIL: usize = 2048;
const CAPACITY: usize = 4096;

#[derive(Default)]
pub struct LogBuffer {
    from: u64,
    text: String,
    partial: Vec<u8>,
    mirror: Option<fn(&[u8])>,
}

impl LogBuffer {
    pub fn push(&mut self, bytes: &[u8]) {
        self.partial.extend(bytes);
        let mut rest = core::mem::take(&mut self.partial);
        loop {
            match core::str::from_utf8(&rest) {
                Ok(text) => {
                    self.text.push_str(text);
                    break;
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    self.text.push_str(core::str::from_utf8(&rest[..valid]).unwrap());
                    let Some(bad) = e.error_len() else {
                        self.partial = rest.split_off(valid);
                        break;
                    };
                    self.text.push(char::REPLACEMENT_CHARACTER);
                    rest.drain(..valid + bad);
                }
            }
        }
        if self.text.len() > CAPACITY {
            self.drop_front(self.text.len() - CAPACITY);
        }
        self.sync_tail();
    }

    pub fn mirror(&mut self, write: fn(&[u8])) {
        self.mirror = Some(write);
        self.sync_tail();
    }

    fn sync_tail(&self) {
        if let Some(write) = self.mirror {
            let mut start = self.text.len().saturating_sub(CRASH_TAIL);
            while !self.text.is_char_boundary(start) {
                start += 1;
            }
            write(&self.text.as_bytes()[start..]);
        }
    }

    fn drop_front(&mut self, mut len: usize) {
        while !self.text.is_char_boundary(len) {
            len += 1;
        }
        self.text.drain(..len);
        self.from += len as u64;
    }

    pub fn chunk(&self) -> Option<LogChunk> {
        (!self.text.is_empty()).then(|| LogChunk { from: self.from, text: self.text.clone() })
    }

    pub fn acknowledge(&mut self, sent: &LogChunk) {
        let end = sent.from + sent.text.len() as u64;
        if end > self.from {
            self.drop_front((end - self.from) as usize);
            self.sync_tail();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_what_was_not_sent() {
        let mut log = LogBuffer::default();
        log.push(b"one ");
        let sent = log.chunk().unwrap();
        log.push(b"two");
        log.acknowledge(&sent);
        assert_eq!(log.chunk(), Some(LogChunk { from: 4, text: "two".into() }));
        log.acknowledge(&log.chunk().unwrap());
        assert_eq!(log.chunk(), None);
    }

    #[test]
    fn crash_log_tracks_only_the_pending_tail_across_restarts() {
        static TAIL: std::sync::Mutex<Vec<u8>> = std::sync::Mutex::new(Vec::new());
        let mut log = LogBuffer::default();
        log.push(b"previous");
        log.acknowledge(&log.chunk().unwrap());
        log.mirror(|tail| *TAIL.lock().unwrap() = tail.to_vec());
        log.push(b"new data");
        assert_eq!(*TAIL.lock().unwrap(), b"new data");
        let sent = log.chunk().unwrap();
        log.push(b"more");
        log.acknowledge(&sent);
        assert_eq!(*TAIL.lock().unwrap(), b"more");
        log.push(&[b'x'; 5000]);
        assert_eq!(*TAIL.lock().unwrap(), vec![b'x'; 2048]);
        log.acknowledge(&log.chunk().unwrap());
        assert!(TAIL.lock().unwrap().is_empty());
    }

    #[test]
    fn overwrites_the_oldest() {
        let mut log = LogBuffer::default();
        for i in 0..2000 {
            log.push(format!("é{i}\n").as_bytes());
        }
        let sent = log.chunk().unwrap();
        assert!(sent.text.len() <= CAPACITY && sent.text.ends_with("é1999\n"));
        log.push(&[b'x'; CAPACITY]);
        log.acknowledge(&sent);
        assert_eq!(log.chunk().unwrap().text, "x".repeat(CAPACITY));
    }

    #[test]
    fn joins_split_characters_and_replaces_bad_ones() {
        let mut log = LogBuffer::default();
        log.push(&"é".as_bytes()[..1]);
        assert_eq!(log.chunk(), None);
        log.push(&"é".as_bytes()[1..]);
        log.push(b"a\xFFb");
        assert_eq!(log.chunk().unwrap().text, "éa\u{FFFD}b");
    }
}

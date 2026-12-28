use sha2::{Digest as _, Sha256};

pub const SLOT: u32 = 0x1_0000;
pub const SECTOR: u32 = 0x1000;
const HEADER: u32 = SLOT;
const MAGIC: u32 = 0x6B33_3273;
const ENTRY: usize = 40;
const MAX_ENTRIES: usize = (SECTOR as usize - 16) / ENTRY;

pub type Digest = [u8; 32];

pub trait Flash {
    type Error: core::fmt::Debug;
    fn size(&self) -> u32;
    fn read(&mut self, offset: u32, data: &mut [u8]) -> Result<(), Self::Error>;
    fn write(&mut self, offset: u32, data: &[u8]) -> Result<(), Self::Error>;
    fn erase(&mut self, offset: u32, len: u32) -> Result<(), Self::Error>;
}

#[derive(Debug, PartialEq)]
pub enum Error<E> {
    Flash(E),
    NoSpace,
    TooLong,
    WrongLength,
    WrongHash,
}
impl<E> From<E> for Error<E> {
    fn from(e: E) -> Self {
        Error::Flash(e)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Blob {
    pub digest: Digest,
    pub offset: u32,
    pub size: u32,
}
impl Blob {
    fn end(&self) -> u32 {
        self.offset + self.size.div_ceil(SLOT).max(1) * SLOT
    }
}

pub struct Upload {
    blob: Blob,
    written: u32,
}

pub struct Store<F> {
    flash: F,
    sequence: u32,
    entries: Vec<Blob>,
    held: Vec<Blob>,
}

impl<F: Flash> Store<F> {
    pub fn open(mut flash: F) -> Result<Self, F::Error> {
        let mut best: Option<(u32, Vec<Blob>)> = None;
        for copy in 0..2 {
            let mut sector = vec![0; SECTOR as usize];
            flash.read(copy * SECTOR, &mut sector)?;
            if let Some(found) = decode(&sector, flash.size()) {
                if best.as_ref().is_none_or(|(sequence, _)| found.0.wrapping_sub(*sequence) as i32 > 0) {
                    best = Some(found);
                }
            }
        }
        let (sequence, entries) = best.unwrap_or_default();
        Ok(Store { flash, sequence, entries, held: Vec::new() })
    }

    pub fn blobs(&self) -> &[Blob] {
        &self.entries
    }

    pub fn find(&self, digest: &Digest) -> Option<Blob> {
        self.entries.iter().find(|b| b.digest == *digest).copied()
    }

    pub fn capacity(&self) -> u32 {
        self.flash.size() / SLOT * SLOT - HEADER
    }

    pub fn hold(&mut self, digest: &Digest) -> Option<Blob> {
        let blob = self.find(digest)?;
        self.held.push(blob);
        Some(blob)
    }

    pub fn release(&mut self, blob: &Blob) {
        if let Some(i) = self.held.iter().position(|h| h == blob) {
            self.held.swap_remove(i);
        }
    }

    pub fn largest_gap(&self, keep: &[Digest]) -> u32 {
        let kept = self.entries.iter().filter(|b| keep.contains(&b.digest));
        self.gaps(kept).into_iter().map(|(from, to)| to - from).max().unwrap_or(0)
    }

    fn gaps<'a>(&'a self, kept: impl Iterator<Item = &'a Blob>) -> Vec<(u32, u32)> {
        let mut taken: Vec<(u32, u32)> = kept.chain(&self.held).map(|b| (b.offset, b.end())).collect();
        taken.sort();
        let end = self.flash.size() / SLOT * SLOT;
        taken.push((end, end));
        let mut gaps = Vec::new();
        let mut at = HEADER;
        for (from, to) in taken {
            if from > at {
                gaps.push((at, from));
            }
            at = at.max(to);
        }
        gaps
    }

    pub fn begin(&self, digest: Digest, size: u32) -> Result<Upload, Error<F::Error>> {
        let need = size.div_ceil(SLOT).max(1).checked_mul(SLOT).ok_or(Error::NoSpace)?;
        if self.entries.len() == MAX_ENTRIES {
            return Err(Error::NoSpace);
        }
        let (offset, _) = self.gaps(self.entries.iter()).into_iter().find(|(from, to)| to - from >= need).ok_or(Error::NoSpace)?;
        Ok(Upload { blob: Blob { digest, offset, size }, written: 0 })
    }

    pub fn write(&mut self, upload: &mut Upload, mut data: &[u8]) -> Result<(), Error<F::Error>> {
        if data.len() as u64 + upload.written as u64 > upload.blob.size as u64 {
            return Err(Error::TooLong);
        }
        while !data.is_empty() {
            let at = upload.blob.offset + upload.written;
            if at.is_multiple_of(SECTOR) {
                self.flash.erase(at, SECTOR)?;
            }
            let len = data.len().min((SECTOR - at % SECTOR) as usize);
            self.flash.write(at, &data[..len])?;
            upload.written += len as u32;
            data = &data[len..];
        }
        Ok(())
    }

    pub fn commit(&mut self, upload: Upload) -> Result<Blob, Error<F::Error>> {
        let blob = upload.blob;
        if upload.written != blob.size {
            return Err(Error::WrongLength);
        }
        let mut hash = Sha256::new();
        let mut buffer = [0; 1024];
        for at in (0..blob.size).step_by(buffer.len()) {
            let part = &mut buffer[..(blob.size - at).min(1024) as usize];
            self.flash.read(blob.offset + at, part)?;
            hash.update(part);
        }
        if hash.finalize()[..] != blob.digest {
            return Err(Error::WrongHash);
        }
        let mut entries = self.entries.clone();
        entries.push(blob);
        self.save(entries)?;
        Ok(blob)
    }

    pub fn remove(&mut self, digest: &Digest) -> Result<(), F::Error> {
        let entries: Vec<Blob> = self.entries.iter().filter(|b| b.digest != *digest).copied().collect();
        if entries.len() == self.entries.len() {
            return Ok(());
        }
        self.save(entries)
    }

    fn save(&mut self, entries: Vec<Blob>) -> Result<(), F::Error> {
        let sequence = self.sequence.wrapping_add(1);
        let at = sequence % 2 * SECTOR;
        self.flash.erase(at, SECTOR)?;
        self.flash.write(at, &encode(sequence, &entries))?;
        self.sequence = sequence;
        self.entries = entries;
        Ok(())
    }
}

fn encode(sequence: u32, entries: &[Blob]) -> Vec<u8> {
    let mut out: Vec<u8> = [MAGIC, sequence, entries.len() as u32].iter().flat_map(|w| w.to_le_bytes()).collect();
    for e in entries {
        out.extend(e.digest);
        out.extend(e.offset.to_le_bytes());
        out.extend(e.size.to_le_bytes());
    }
    out.extend(crc32(&out).to_le_bytes());
    out
}

fn decode(sector: &[u8], flash_size: u32) -> Option<(u32, Vec<Blob>)> {
    let word = |at: usize| u32::from_le_bytes(sector[at..at + 4].try_into().unwrap());
    let count = word(8) as usize;
    if word(0) != MAGIC || count > MAX_ENTRIES {
        return None;
    }
    let end = 12 + count * ENTRY;
    if crc32(&sector[..end]) != word(end) {
        return None;
    }
    let entries = (0..count).map(|i| {
        let at = 12 + i * ENTRY;
        Blob { digest: sector[at..at + 32].try_into().unwrap(), offset: word(at + 32), size: word(at + 36) }
    });
    let entries: Vec<Blob> = entries.collect();
    let valid = |b: &Blob| b.offset.is_multiple_of(SLOT) && b.offset >= HEADER && b.size <= flash_size && b.end() <= flash_size;
    entries.iter().all(valid).then_some((word(4), entries))
}

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0, |crc, b| (0..8).fold(crc ^ *b as u32, |c, _| c >> 1 ^ (0xEDB8_8320 & (c & 1).wrapping_neg())))
}

pub fn digest(data: &[u8]) -> Digest {
    Sha256::digest(data).into()
}

pub fn to_hex(digest: &Digest) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn from_hex(text: &str) -> Option<Digest> {
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    let mut out = [0; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Clone)]
    struct Ram {
        bytes: Rc<RefCell<Vec<u8>>>,
        budget: Rc<RefCell<usize>>,
    }
    impl Ram {
        fn new(slots: usize) -> Self {
            Ram { bytes: Rc::new(RefCell::new(vec![0x5A; slots * SLOT as usize])), budget: Rc::new(RefCell::new(usize::MAX)) }
        }
        fn spend(&self) -> Result<(), &'static str> {
            let mut left = self.budget.borrow_mut();
            *left = left.checked_sub(1).ok_or("power cut")?;
            Ok(())
        }
    }
    impl Flash for Ram {
        type Error = &'static str;
        fn size(&self) -> u32 {
            self.bytes.borrow().len() as u32
        }
        fn read(&mut self, offset: u32, data: &mut [u8]) -> Result<(), Self::Error> {
            data.copy_from_slice(&self.bytes.borrow()[offset as usize..][..data.len()]);
            Ok(())
        }
        fn write(&mut self, offset: u32, data: &[u8]) -> Result<(), Self::Error> {
            for (i, b) in data.iter().enumerate() {
                self.spend()?;
                let at = &mut self.bytes.borrow_mut()[offset as usize + i];
                assert_eq!(*at, 0xFF, "written twice without an erase");
                *at = *b;
            }
            Ok(())
        }
        fn erase(&mut self, offset: u32, len: u32) -> Result<(), Self::Error> {
            assert_eq!((offset % SECTOR, len % SECTOR), (0, 0));
            self.spend()?;
            self.bytes.borrow_mut()[offset as usize..][..len as usize].fill(0xFF);
            Ok(())
        }
    }

    fn content(seed: u8, len: usize) -> Vec<u8> {
        (0..len).map(|i| (i as u8).wrapping_mul(31) ^ seed ^ (i >> 8) as u8).collect()
    }
    fn put(store: &mut Store<Ram>, data: &[u8]) -> Result<Blob, Error<&'static str>> {
        let mut upload = store.begin(digest(data), data.len() as u32)?;
        for part in data.chunks(1000) {
            store.write(&mut upload, part)?;
        }
        store.commit(upload)
    }

    #[test]
    fn survives_reopening() {
        let ram = Ram::new(8);
        let mut store = Store::open(ram.clone()).unwrap();
        assert!(store.blobs().is_empty());
        let (a, b) = (content(1, 100_000), content(2, 5));
        let first = put(&mut store, &a).unwrap();
        let second = put(&mut store, &b).unwrap();
        assert_eq!((first.offset, second.offset), (SLOT, 3 * SLOT));
        let store = Store::open(ram.clone()).unwrap();
        assert_eq!(store.find(&digest(&a)), Some(first));
        assert_eq!(store.find(&digest(&b)), Some(second));
        assert_eq!(ram.bytes.borrow()[SLOT as usize..][..a.len()], a);
    }

    #[test]
    fn follows_the_walkthrough() {
        let mut store = Store::open(Ram::new(12)).unwrap();
        let kb = |seed: u8, kb: usize| content(seed, kb * 1024);
        let (alpha, beta, gamma, delta) = (kb(1, 100), kb(2, 200), kb(3, 180), kb(4, 110));
        assert_eq!(put(&mut store, &alpha).unwrap().offset, SLOT);
        assert_eq!(put(&mut store, &beta).unwrap().offset, 3 * SLOT);
        let open = store.hold(&digest(&alpha)).unwrap();
        store.remove(&digest(&alpha)).unwrap();
        assert_eq!(store.find(&digest(&alpha)), None);
        assert_eq!(store.begin(digest(&delta), delta.len() as u32).unwrap().blob.offset, 7 * SLOT);
        store.release(&open);
        assert_eq!(put(&mut store, &gamma).unwrap().offset, 7 * SLOT);
        assert_eq!(put(&mut store, &delta).unwrap().offset, SLOT);
        let all = [&beta, &gamma, &delta].map(|b| digest(b));
        assert_eq!(store.largest_gap(&all), 2 * SLOT);
        assert_eq!(store.largest_gap(&all[1..]), 4 * SLOT);
        let open = store.hold(&all[0]).unwrap();
        assert_eq!(store.largest_gap(&all[1..]), 2 * SLOT);
        store.release(&open);
        assert_eq!(put(&mut store, &kb(5, 129)), Err(Error::NoSpace));
    }

    #[test]
    fn rejects_bad_uploads() {
        let mut store = Store::open(Ram::new(4)).unwrap();
        let data = content(1, 3000);
        let mut upload = store.begin([7; 32], 3000).unwrap();
        store.write(&mut upload, &data).unwrap();
        assert_eq!(store.commit(upload), Err(Error::WrongHash));
        let mut upload = store.begin(digest(&data), 3000).unwrap();
        store.write(&mut upload, &data[..2999]).unwrap();
        assert_eq!(store.write(&mut upload, &data[..2]), Err(Error::TooLong));
        assert_eq!(store.commit(upload), Err(Error::WrongLength));
        assert!(store.blobs().is_empty());
        put(&mut store, &data).unwrap();
    }

    #[test]
    fn a_power_cut_never_loses_the_directory() {
        let (a, b) = (content(1, 50), content(2, 60));
        for budget in 0..400 {
            let ram = Ram::new(6);
            put(&mut Store::open(ram.clone()).unwrap(), &a).unwrap();
            *ram.budget.borrow_mut() = budget;
            let done = put(&mut Store::open(ram.clone()).unwrap(), &b).is_ok();
            *ram.budget.borrow_mut() = usize::MAX;
            let mut store = Store::open(ram.clone()).unwrap();
            assert!(store.find(&digest(&a)).is_some(), "lost the old blob at {budget}");
            assert_eq!(store.find(&digest(&b)).is_some(), done, "at {budget}");
            if !done {
                put(&mut store, &b).unwrap();
            }
        }
    }

    #[test]
    fn hex_round_trip() {
        let d = digest(b"k32s");
        assert_eq!(from_hex(&to_hex(&d)), Some(d));
        assert_eq!(from_hex("zz"), None);
        assert_eq!(from_hex(&"é".repeat(32)), None);
    }
}

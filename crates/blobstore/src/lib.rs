use sha2::{Digest as _, Sha256};

pub const PAGE: u32 = 0x1_0000;
pub const SECTOR: u32 = 0x1000;
const HEADER: u32 = PAGE;
const MAGIC: u32 = 0x6B33_3273;
const MOVING: u32 = 0x6B33_3274;
const ENTRY: usize = 40;
const MAX_ENTRIES: usize = (SECTOR as usize - 24) / ENTRY;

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
    InUse,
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
    pub packed: bool,
}
impl Blob {
    fn alignment(&self) -> u32 {
        if self.packed { SECTOR } else { PAGE }
    }
    fn space(&self) -> u32 {
        self.size.max(1).next_multiple_of(self.alignment())
    }
    fn end(&self) -> u32 {
        self.offset + self.space()
    }
}

pub struct Upload {
    blob: Blob,
    written: u32,
}

#[derive(Clone, Copy)]
struct Move {
    source: Blob,
    target: u32,
    copied: u32,
}

#[derive(Default)]
struct Directory {
    sequence: u32,
    entries: Vec<Blob>,
    moving: Option<Move>,
}

pub struct Store<F> {
    flash: F,
    sequence: u32,
    entries: Vec<Blob>,
    moving: Option<Move>,
    held: Vec<Blob>,
}

impl<F: Flash> Store<F> {
    pub fn open(mut flash: F) -> Result<Self, F::Error> {
        let mut best: Option<Directory> = None;
        for copy in 0..2 {
            let mut sector = vec![0; SECTOR as usize];
            flash.read(copy * SECTOR, &mut sector)?;
            if let Some(found) = decode(&sector, flash.size()) {
                if best.as_ref().is_none_or(|dir| found.sequence.wrapping_sub(dir.sequence) as i32 > 0) {
                    best = Some(found);
                }
            }
        }
        let Directory { sequence, entries, moving } = best.unwrap_or_default();
        Ok(Store { flash, sequence, entries, moving, held: Vec::new() })
    }

    pub fn blobs(&self) -> &[Blob] {
        &self.entries
    }

    pub fn find(&self, digest: &Digest) -> Option<Blob> {
        self.entries.iter().find(|b| b.digest == *digest).copied()
    }

    pub fn capacity(&self) -> u32 {
        (self.flash.size() / PAGE * PAGE).saturating_sub(HEADER)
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

    /// Retain the requested images in physical order and close all holes.
    /// The caller serializes this with uploads. A live mapping must stay put.
    pub fn compact(&mut self, keep: &[Digest]) -> Result<(), Error<F::Error>> {
        if let Some(m) = self.moving {
            if keep.contains(&m.source.digest) {
                self.relocate(m)?;
            } else {
                self.save(self.entries.clone(), None)?;
            }
        }
        // Grow from opposite ends. There is one free extent in the middle,
        // with no alignment gaps even when XIP and packed pulls alternate.
        let mut retained = Vec::with_capacity(self.entries.len());
        let mut moves = Vec::new();
        let mut low = HEADER;
        let mut high = HEADER + self.capacity();
        for blob in &self.entries {
            if !keep.contains(&blob.digest) {
                if self.held.contains(blob) {
                    return Err(Error::InUse);
                }
                continue;
            }
            retained.push(*blob);
            if !blob.packed {
                if blob.offset != low {
                    moves.push((*blob, low));
                }
                low += blob.space();
            }
        }
        for blob in retained.iter().rev().take_while(|b| b.packed) {
            high -= blob.space();
            if blob.offset != high {
                moves.push((*blob, high));
            }
        }
        if moves.iter().any(|(b, _)| self.held.contains(b)) {
            return Err(Error::InUse);
        }
        // Unpublish obsolete images before overwriting any of their sectors.
        if retained.len() != self.entries.len() {
            self.save(retained, None)?;
        }
        for (source, target) in moves {
            self.relocate(Move { source, target, copied: 0 })?;
        }
        Ok(())
    }

    fn erase_padding(&mut self, blob: Blob) -> Result<(), F::Error> {
        // A later XIP allocation can reuse an area that held several packed
        // images. Do not expose their residual bytes in its final MMU page.
        let from = blob.offset + blob.size.next_multiple_of(SECTOR);
        if from < blob.end() {
            self.flash.erase(from, blob.end() - from)?;
        }
        Ok(())
    }

    fn relocate(&mut self, mut m: Move) -> Result<(), Error<F::Error>> {
        let blob = Blob { offset: m.target, ..m.source };
        let mut others = self.entries.clone();
        others.retain(|b| *b != m.source);
        let mut sector = vec![0; SECTOR as usize];
        let span = blob.size.next_multiple_of(SECTOR);
        let gap = m.source.offset.abs_diff(m.target);
        // As with memmove, copy away from the destination. Checkpoint before
        // overwriting any source bytes needed to retry the current batch.
        while m.copied < span {
            let at = if blob.packed { span - m.copied - SECTOR } else { m.copied };
            let part = &mut sector[..(blob.size - at).min(SECTOR) as usize];
            self.flash.read(m.source.offset + at, part)?;
            self.flash.erase(blob.offset + at, SECTOR)?;
            self.flash.write(blob.offset + at, part)?;
            m.copied += SECTOR;
            if m.copied < span && m.copied.is_multiple_of(gap) {
                self.save(others.clone(), Some(m))?;
            }
        }
        self.erase_padding(blob)?;
        if !self.verified(blob)? {
            // Leave a corrupt image out of the directory so it can be pulled again.
            self.save(others, None)?;
            return Err(Error::WrongHash);
        }
        others.push(blob);
        others.sort_unstable_by_key(|b| b.offset);
        self.save(others, None)?;
        Ok(())
    }

    pub fn begin(&self, digest: Digest, size: u32, packed: bool) -> Result<Upload, Error<F::Error>> {
        if self.moving.is_some() {
            return Err(Error::InUse);
        }
        let low = self.entries.iter().rev().find(|b| !b.packed).map_or(HEADER, Blob::end);
        let high = self.entries.iter().find(|b| b.packed).map_or(HEADER + self.capacity(), |b| b.offset);
        let mut blob = Blob { digest, offset: low, size, packed };
        let need = size.max(1).checked_next_multiple_of(blob.alignment()).ok_or(Error::NoSpace)?;
        if self.entries.len() >= MAX_ENTRIES || need > high - low {
            return Err(Error::NoSpace);
        }
        if packed {
            blob.offset = high - need;
        }
        Ok(Upload { blob, written: 0 })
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
        if !self.verified(blob)? {
            return Err(Error::WrongHash);
        }
        self.erase_padding(blob)?;
        let mut entries = self.entries.clone();
        entries.push(blob);
        entries.sort_unstable_by_key(|b| b.offset);
        self.save(entries, None)?;
        Ok(blob)
    }

    fn verified(&mut self, blob: Blob) -> Result<bool, F::Error> {
        let mut hash = Sha256::new();
        let mut buffer = [0; 1024];
        for at in (0..blob.size).step_by(buffer.len()) {
            let part = &mut buffer[..(blob.size - at).min(1024) as usize];
            self.flash.read(blob.offset + at, part)?;
            hash.update(part);
        }
        Ok(hash.finalize()[..] == blob.digest)
    }

    fn save(&mut self, entries: Vec<Blob>, moving: Option<Move>) -> Result<(), F::Error> {
        let sequence = self.sequence.wrapping_add(1);
        let at = sequence % 2 * SECTOR;
        self.flash.erase(at, SECTOR)?;
        self.flash.write(at, &encode(sequence, &entries, moving))?;
        self.sequence = sequence;
        self.entries = entries;
        self.moving = moving;
        Ok(())
    }
}

// Completed directories keep the original wire format. During an overlapping
// move the final record is the source, followed by the target and progress.
fn encode(sequence: u32, entries: &[Blob], moving: Option<Move>) -> Vec<u8> {
    let magic = if moving.is_some() { MOVING } else { MAGIC };
    let count = entries.len() as u32 + u32::from(moving.is_some());
    let mut out: Vec<u8> = [magic, sequence, count].iter().flat_map(|w| w.to_le_bytes()).collect();
    for e in entries.iter().chain(moving.iter().map(|m| &m.source)) {
        out.extend(e.digest);
        // Offsets are sector aligned. Bit zero tags RAM-loaded images,
        // leaving existing XIP records byte-for-byte compatible.
        out.extend((e.offset | u32::from(e.packed)).to_le_bytes());
        out.extend(e.size.to_le_bytes());
    }
    if let Some(m) = moving {
        out.extend(m.target.to_le_bytes());
        out.extend(m.copied.to_le_bytes());
    }
    out.extend(crc32(&out).to_le_bytes());
    out
}

fn decode(sector: &[u8], flash_size: u32) -> Option<Directory> {
    let word = |at: usize| u32::from_le_bytes(sector[at..at + 4].try_into().unwrap());
    let count = word(8) as usize;
    let moving = match word(0) {
        MAGIC => false,
        MOVING => true,
        _ => return None,
    };
    if count > MAX_ENTRIES {
        return None;
    }
    let end = 12 + count * ENTRY;
    let crc = end + if moving { 8 } else { 0 };
    if crc + 4 > sector.len() || crc32(&sector[..crc]) != word(crc) {
        return None;
    }
    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let at = 12 + i * ENTRY;
        let tagged = word(at + 32);
        let blob = Blob {
            digest: sector[at..at + 32].try_into().unwrap(),
            offset: tagged & !1,
            packed: tagged & 1 != 0,
            size: word(at + 36),
        };
        let space = blob.size.max(1).checked_next_multiple_of(blob.alignment())?;
        if !blob.offset.is_multiple_of(blob.alignment()) || blob.offset < HEADER || blob.offset.checked_add(space)? > flash_size {
            return None;
        }
        entries.push(blob);
    }
    let moving = if moving {
        let source = entries.pop()?;
        let (target, copied) = (word(end), word(end + 4));
        if target < HEADER
            || !target.is_multiple_of(source.alignment())
            || target.checked_add(source.space())? > flash_size
            || if source.packed { target <= source.offset } else { target >= source.offset }
            || copied == 0
            || copied >= source.size
            || !copied.is_multiple_of(target.abs_diff(source.offset))
            || entries.iter().any(|b| b.end() > target.min(source.offset) && b.offset < target.max(source.offset) + source.space())
        {
            return None;
        }
        Some(Move { source, target, copied })
    } else {
        None
    };
    entries.sort_unstable_by_key(|b| b.offset);
    if entries.windows(2).any(|w| w[0].end() > w[1].offset || (w[0].packed && !w[1].packed)) {
        return None;
    }
    Some(Directory { sequence: word(4), entries, moving })
}

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0, |crc, b| (0..8).fold(crc ^ *b as u32, |c, _| c >> 1 ^ (0xEDB8_8320 & (c & 1).wrapping_neg())))
}

pub fn digest(data: &[u8]) -> Digest {
    Sha256::digest(data).into()
}

pub fn to_hex(digest: &[u8]) -> String {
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
        fn new(pages: usize) -> Self {
            Ram { bytes: Rc::new(RefCell::new(vec![0x5A; pages * PAGE as usize])), budget: Rc::new(RefCell::new(usize::MAX)) }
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
        (0..len).map(|i| (i as u8).wrapping_mul(31) ^ seed ^ (i >> 8) as u8 ^ (i >> 16) as u8).collect()
    }
    fn put(store: &mut Store<Ram>, data: &[u8]) -> Result<Blob, Error<&'static str>> {
        let mut upload = store.begin(digest(data), data.len() as u32, false)?;
        for part in data.chunks(1000) {
            store.write(&mut upload, part)?;
        }
        store.commit(upload)
    }

    fn packed(store: &mut Store<Ram>, data: &[u8]) -> Blob {
        let mut upload = store.begin(digest(data), data.len() as u32, true).unwrap();
        store.write(&mut upload, data).unwrap();
        store.commit(upload).unwrap()
    }

    #[test]
    fn mixed_images_share_capacity_but_never_an_xip_page() {
        let ram = Ram::new(4);
        let mut store = Store::open(ram.clone()).unwrap();
        let a = packed(&mut store, b"a");
        let x = put(&mut store, b"x").unwrap();
        let b = packed(&mut store, &content(2, 4097));
        let y = put(&mut store, b"y").unwrap();
        let c = packed(&mut store, &content(3, 13 * SECTOR as usize));
        assert_eq!((x.offset, y.offset, c.offset), (PAGE, 2 * PAGE, 3 * PAGE));
        assert_eq!((a.offset, b.offset), (4 * PAGE - SECTOR, 4 * PAGE - 3 * SECTOR));
        assert!(matches!(store.begin([0; 32], 1, true), Err(Error::NoSpace)));
        let mut store = Store::open(ram.clone()).unwrap();
        store.compact(&[y.digest, c.digest]).unwrap();
        check(&mut store, b"y", PAGE);
        check(&mut store, &content(3, 13 * SECTOR as usize), 3 * PAGE + 3 * SECTOR);
        store.compact(&[y.digest]).unwrap();
        put(&mut store, b"new").unwrap();
        let last = put(&mut store, b"last").unwrap();
        assert_eq!(last.offset, 3 * PAGE);
        assert!(ram.bytes.borrow()[3 * PAGE as usize + 4..].iter().all(|b| *b == 0xff));
    }

    #[test]
    fn packed_moves_resume_from_the_high_end_after_power_loss() {
        let ram = Ram::new(3);
        let mut store = Store::open(ram.clone()).unwrap();
        let first = packed(&mut store, b"stay");
        packed(&mut store, b"delete");
        let data = content(9, 3 * SECTOR as usize + 77);
        let last = packed(&mut store, &data);
        let keep = [first.digest, last.digest];
        let initial = ram.bytes.borrow().clone();
        let mut interrupted = 0;
        for budget in [0, 100, 190, 300, 2350, 4400, 4520, 8499, 10_000, 12_920, 15_000] {
            ram.bytes.borrow_mut().copy_from_slice(&initial);
            *ram.budget.borrow_mut() = budget;
            let mut store = Store::open(ram.clone()).unwrap();
            let result = store.compact(&keep);
            assert!(matches!(result, Ok(()) | Err(Error::Flash("power cut"))));
            *ram.budget.borrow_mut() = usize::MAX;
            let mut store = Store::open(ram.clone()).unwrap();
            if store.moving.is_some() {
                interrupted += 1;
                assert!(store.find(&last.digest).is_none());
            }
            store.compact(&keep).unwrap();
            check(&mut store, b"stay", first.offset);
            check(&mut store, &data, last.offset + SECTOR);
        }
        assert!(interrupted >= 3);
    }

    #[test]
    fn survives_reopening() {
        let ram = Ram::new(8);
        let mut store = Store::open(ram.clone()).unwrap();
        assert!(store.blobs().is_empty());
        let (a, b) = (content(1, 100_000), content(2, 5));
        let first = put(&mut store, &a).unwrap();
        let second = put(&mut store, &b).unwrap();
        assert_eq!((first.offset, second.offset), (PAGE, 3 * PAGE));
        let store = Store::open(ram.clone()).unwrap();
        assert_eq!(store.find(&digest(&a)), Some(first));
        assert_eq!(store.find(&digest(&b)), Some(second));
        assert_eq!(ram.bytes.borrow()[PAGE as usize..][..a.len()], a);
    }

    fn check(store: &mut Store<Ram>, data: &[u8], offset: u32) {
        let blob = store.find(&digest(data)).unwrap();
        assert_eq!((blob.offset, blob.size), (offset, data.len() as u32));
        assert!(store.verified(blob).unwrap());
    }

    #[test]
    fn packs_in_physical_order_and_appends_into_the_combined_space() {
        let ram = Ram::new(9);
        let mut store = Store::open(ram.clone()).unwrap();
        let (a, b, c, d) = (content(1, 100), content(2, 150_000), content(3, 5), content(4, 76_000));
        for data in [&a, &b, &c, &d] {
            put(&mut store, data).unwrap();
        }
        let new = content(5, 3 * PAGE as usize);
        assert_eq!(put(&mut store, &new), Err(Error::NoSpace));
        // Older directories list images in upload order, which can differ
        // from the physical layout after reusing a hole.
        let mut entries = store.blobs().to_vec();
        entries.reverse();
        store.save(entries, None).unwrap();
        let mut store = Store::open(ram.clone()).unwrap();
        let keep = [&d, &b, &d, &new].map(|data| digest(data));
        store.compact(&keep).unwrap();
        assert_eq!(store.blobs().len(), 2);
        assert_eq!(put(&mut store, &new).unwrap().offset, 6 * PAGE);
        assert_eq!(put(&mut store, &a), Err(Error::NoSpace));
        let mut store = Store::open(ram.clone()).unwrap();
        check(&mut store, &b, PAGE);
        check(&mut store, &d, 4 * PAGE);
        check(&mut store, &new, 6 * PAGE);
        *ram.budget.borrow_mut() = 0;
        store.compact(&keep).unwrap(); // No erase or write for an already packed deployment.
    }

    #[test]
    fn never_moves_or_evicts_a_mapped_image() {
        let ram = Ram::new(5);
        let mut store = Store::open(ram.clone()).unwrap();
        let (a, b) = (content(1, 20), content(2, 40));
        let first = put(&mut store, &a).unwrap();
        let second = put(&mut store, &b).unwrap();
        let held = store.hold(&second.digest).unwrap();
        store.hold(&second.digest).unwrap();
        assert_eq!(store.compact(&[first.digest]), Err(Error::InUse));
        store.release(&held);
        assert_eq!(store.compact(&[second.digest]), Err(Error::InUse));
        check(&mut store, &a, PAGE);
        check(&mut store, &b, 2 * PAGE);
        // A reboot clears all mappings. An unmoved prefix can stay mapped.
        let mut store = Store::open(ram).unwrap();
        store.compact(&[second.digest]).unwrap();
        check(&mut store, &b, PAGE);
        store.hold(&second.digest).unwrap();
        put(&mut store, &a).unwrap();
        store.compact(&[second.digest]).unwrap();
        assert_eq!(store.blobs().len(), 1);
    }

    #[test]
    fn resumes_overlapping_moves_after_torn_data_and_directory_writes() {
        let ram = Ram::new(6);
        let mut store = Store::open(ram.clone()).unwrap();
        let (a, b, c) = (content(1, 7), content(2, 140_000), content(3, 40));
        for data in [&a, &b, &c] {
            put(&mut store, data).unwrap();
        }
        let keep = [&b, &c].map(|data| digest(data));
        let initial = ram.bytes.borrow().clone();
        // One budget unit per erased sector and per written byte.
        let prune = 1 + 16 + 2 * ENTRY;
        let checkpoint = prune + 8;
        let page = PAGE as usize + (PAGE / SECTOR) as usize;
        let first = prune + page;
        let second = first + checkpoint + page;
        let last = second + checkpoint + b.len() - 2 * PAGE as usize + 3;
        for boundary in [0, prune, first, first + checkpoint, second, second + checkpoint, last, last + prune] {
            for budget in [boundary.saturating_sub(1), boundary, boundary + 37, boundary + 1024] {
                ram.bytes.borrow_mut().copy_from_slice(&initial);
                *ram.budget.borrow_mut() = budget;
                let mut store = Store::open(ram.clone()).unwrap();
                let result = store.compact(&keep);
                assert!(matches!(result, Ok(()) | Err(Error::Flash("power cut"))));
                *ram.budget.borrow_mut() = usize::MAX;
                let mut store = Store::open(ram.clone()).unwrap();
                for blob in store.blobs().to_vec() {
                    assert!(store.verified(blob).unwrap(), "published corrupt image at budget {budget}");
                }
                if store.moving.is_some() {
                    assert!(store.find(&keep[0]).is_none());
                    assert!(matches!(store.begin([0; 32], 1, false), Err(Error::InUse)));
                }
                store.compact(&keep).unwrap();
                check(&mut store, &b, PAGE);
                check(&mut store, &c, 4 * PAGE);
            }
        }
    }

    #[test]
    fn can_drop_an_interrupted_move_when_assignments_change() {
        let ram = Ram::new(5);
        let mut store = Store::open(ram.clone()).unwrap();
        put(&mut store, b"removed").unwrap();
        let image = put(&mut store, &content(2, 70_000)).unwrap();
        let last = put(&mut store, b"last").unwrap();
        *ram.budget.borrow_mut() = PAGE as usize + 1024;
        assert_eq!(store.compact(&[image.digest, last.digest]), Err(Error::Flash("power cut")));
        *ram.budget.borrow_mut() = usize::MAX;
        let mut store = Store::open(ram).unwrap();
        assert!(store.moving.is_some());
        store.compact(&[last.digest]).unwrap();
        check(&mut store, b"last", PAGE);
        assert!(store.find(&image.digest).is_none());
        assert_eq!(put(&mut store, b"new").unwrap().offset, 2 * PAGE);
    }

    #[test]
    fn discards_a_corrupt_copy_before_it_can_run() {
        let ram = Ram::new(5);
        let mut store = Store::open(ram.clone()).unwrap();
        put(&mut store, b"old").unwrap();
        let data = content(5, 70_000);
        let blob = put(&mut store, &data).unwrap();
        ram.bytes.borrow_mut()[blob.offset as usize] ^= 1;
        assert_eq!(store.compact(&[blob.digest]), Err(Error::WrongHash));
        let mut store = Store::open(ram).unwrap();
        assert!(store.find(&blob.digest).is_none());
        assert_eq!(put(&mut store, &data).unwrap().offset, PAGE);
    }

    #[test]
    fn rejects_bad_uploads() {
        let mut store = Store::open(Ram::new(4)).unwrap();
        let data = content(1, 3000);
        let mut upload = store.begin([7; 32], 3000, false).unwrap();
        store.write(&mut upload, &data).unwrap();
        assert_eq!(store.commit(upload), Err(Error::WrongHash));
        let mut upload = store.begin(digest(&data), 3000, false).unwrap();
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

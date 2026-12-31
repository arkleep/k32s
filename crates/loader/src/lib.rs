#![cfg_attr(not(test), no_std)]

pub const FLASH_PAGE: u32 = 0x1_0000;
const MAX_SEGMENTS: usize = 8;
const EM_XTENSA: u16 = 94;
const PT_LOAD: u32 = 1;
const PF_X: u32 = 1;
const PF_W: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub start: u32,
    pub len: u32,
}

impl Window {
    fn holds(&self, addr: u32, len: u32) -> bool {
        addr >= self.start && len <= self.len && addr - self.start <= self.len - len
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub code: Window,
    pub rodata: Window,
    pub data: Window,
}

pub const ESP32: Layout = Layout {
    code: Window { start: 0x4040_0000, len: 64 * FLASH_PAGE },
    rodata: Window { start: 0x3F40_0000, len: 16 * FLASH_PAGE },
    data: Window { start: 0x3FA0_0000, len: 0x20_0000 },
};
// The low 0x500 bytes of the sandbox IRAM page belong to the vectors.
pub const IRAM_CODE: Window = Window { start: 0x4009_E500, len: 0x1B00 };
const ESP32_PACKED: Layout = Layout {
    code: IRAM_CODE,
    rodata: Window { start: 0, len: 0 },
    data: ESP32.data,
};
pub const ESP32_TRUSTED: Layout = Layout {
    code: Window { start: 0x4030_0000, len: 16 * FLASH_PAGE },
    rodata: Window { start: 0x3F70_0000, len: 16 * FLASH_PAGE },
    data: Window { start: 0x3FA1_0000, len: 62 * 0x8000 },
};
pub const TRUSTED_TLS: u32 = 128;
const TRUSTED_HEADER: u32 = 0x3F70_0100;
pub const ESP32_MIN_STACK: u32 = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Truncated,
    NotElf,
    WrongMachine,
    NotExecutable,
    TooManySegments,
    OutsideWindow,
    WritableCode,
    ExecutableData,
    Misaligned,
    BadSize,
    Overlap,
    NoCode,
    BadEntry,
    RamTooSmall,
    NoHeader,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Code,
    Rodata,
    Data,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub kind: Kind,
    pub vaddr: u32,
    pub offset: u32,
    pub file_len: u32,
    pub mem_len: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct Plan {
    pub entry: u32,
    segments: [Segment; MAX_SEGMENTS],
    count: usize,
}

impl Plan {
    pub fn packed(&self) -> bool {
        IRAM_CODE.holds(self.entry, 1)
    }

    pub fn segments(&self) -> &[Segment] {
        &self.segments[..self.count]
    }

    pub fn stack_top(&self, layout: &Layout, ram: u32, min_stack: u32) -> Result<u32, Error> {
        let used = self.segments().iter().filter(|s| s.kind == Kind::Data);
        let used = used.map(|s| s.vaddr - layout.data.start + s.mem_len).max().unwrap_or(0);
        match used.checked_add(min_stack) {
            Some(need) if need <= ram && ram <= layout.data.len => Ok((layout.data.start + ram) & !15),
            _ => Err(Error::RamTooSmall),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trusted {
    pub agent: [u8; 8],
    pub stack: u32,
    pub heap: u32,
    pub tls: u32,
    pub tls_len: u32,
    pub stop: u32,
}

impl Trusted {
    pub fn check_limits(&self, memory: u32, sram: u32) -> Result<(), &'static str> {
        const SMALLEST_HEAP: u32 = 4096;
        if self.stack == 0 || self.stack >= sram {
            return Err("the main task's stack must fit inside the sram limit");
        }
        if memory > ESP32_TRUSTED.data.len || self.heap + SMALLEST_HEAP > ESP32_TRUSTED.data.start + memory {
            return Err("the memory limit is too small for the app's data and a heap");
        }
        Ok(())
    }

    pub fn read(elf: &[u8], plan: &Plan) -> Result<Trusted, Error> {
        let holds = |s: &&Segment| s.vaddr <= TRUSTED_HEADER && TRUSTED_HEADER - s.vaddr + 32 <= s.file_len;
        let constants = plan.segments().iter().find(holds).ok_or(Error::NoHeader)?;
        let at = constants.offset + (TRUSTED_HEADER - constants.vaddr);
        if bytes(elf, at)? != *b"K32T" {
            return Err(Error::NoHeader);
        }
        let word = |i: u32| u32_at(elf, at + 12 + i * 4);
        let trusted =
            Trusted { agent: bytes(elf, at + 4)?, stack: word(0)?, heap: word(1)?, tls: word(2)?, tls_len: word(3)?, stop: word(4)? };
        let tls_ok = trusted.tls_len <= TRUSTED_TLS - 4
            && ESP32_TRUSTED.rodata.holds(trusted.tls, trusted.tls_len)
            && (trusted.tls_len == 0 || Window { start: constants.vaddr, len: constants.file_len }.holds(trusted.tls, trusted.tls_len));
        if !tls_ok || !ESP32_TRUSTED.data.holds(trusted.heap, 0) {
            return Err(Error::NoHeader);
        }
        Ok(trusted)
    }
}

fn bytes<const N: usize>(elf: &[u8], at: u32) -> Result<[u8; N], Error> {
    let at = at as usize;
    let end = at.checked_add(N).ok_or(Error::Truncated)?;
    elf.get(at..end).and_then(|b| b.try_into().ok()).ok_or(Error::Truncated)
}
fn u16_at(elf: &[u8], at: u32) -> Result<u32, Error> {
    Ok(u16::from_le_bytes(bytes(elf, at)?) as u32)
}
fn u32_at(elf: &[u8], at: u32) -> Result<u32, Error> {
    Ok(u32::from_le_bytes(bytes(elf, at)?))
}

fn overlap(a: u32, a_len: u32, b: u32, b_len: u32) -> bool {
    (a as u64) < b as u64 + b_len as u64 && (b as u64) < a as u64 + a_len as u64
}

pub fn plan(elf: &[u8], layout: &Layout) -> Result<Plan, Error> {
    let ident: [u8; 7] = bytes(elf, 0)?;
    if ident != [0x7F, b'E', b'L', b'F', 1, 1, 1] {
        return Err(Error::NotElf);
    }
    if u16_at(elf, 18)? != EM_XTENSA as u32 {
        return Err(Error::WrongMachine);
    }
    if u16_at(elf, 16)? != 2 || u16_at(elf, 42)? != 32 {
        return Err(Error::NotExecutable);
    }
    let entry = u32_at(elf, 24)?;
    // Packed images have no user flash mappings. Select one layout for
    // the whole image so mixed IRAM/flash program headers cannot sneak in.
    let layout = if layout.code == ESP32.code && IRAM_CODE.holds(entry, 1) { &ESP32_PACKED } else { layout };
    let table = u32_at(elf, 28)?;
    let empty = Segment { kind: Kind::Data, vaddr: 0, offset: 0, file_len: 0, mem_len: 0 };
    let mut plan = Plan { entry, segments: [empty; MAX_SEGMENTS], count: 0 };

    for i in 0..u16_at(elf, 44)? {
        let at = table.checked_add(i * 32).ok_or(Error::Truncated)?;
        let header: [u8; 32] = bytes(elf, at)?;
        let word = |n: usize| u32::from_le_bytes([header[n * 4], header[n * 4 + 1], header[n * 4 + 2], header[n * 4 + 3]]);
        let (offset, vaddr, file_len, mem_len, flags) = (word(1), word(2), word(4), word(5), word(6));
        if word(0) != PT_LOAD || mem_len == 0 {
            continue;
        }
        if plan.count == MAX_SEGMENTS {
            return Err(Error::TooManySegments);
        }
        let segment = check(layout, Segment { kind: Kind::Data, vaddr, offset, file_len, mem_len }, flags)?;
        match offset.checked_add(file_len) {
            Some(end) if end as usize <= elf.len() => {}
            _ => return Err(Error::Truncated),
        }
        for other in plan.segments() {
            if conflicts(&segment, other) {
                return Err(Error::Overlap);
            }
        }
        plan.segments[plan.count] = segment;
        plan.count += 1;
    }

    let mut code = plan.segments().iter().filter(|s| s.kind == Kind::Code).peekable();
    if code.peek().is_none() {
        return Err(Error::NoCode);
    }
    if !code.any(|s| entry >= s.vaddr && entry - s.vaddr < s.mem_len) {
        return Err(Error::BadEntry);
    }
    Ok(plan)
}

fn check(layout: &Layout, mut s: Segment, flags: u32) -> Result<Segment, Error> {
    if s.file_len > s.mem_len {
        return Err(Error::BadSize);
    }
    let (_, kind) = [(layout.code, Kind::Code), (layout.rodata, Kind::Rodata), (layout.data, Kind::Data)]
        .into_iter()
        .find(|(w, _)| w.holds(s.vaddr, s.mem_len))
        .ok_or(Error::OutsideWindow)?;
    s.kind = kind;
    if kind == Kind::Code && flags & PF_W != 0 {
        return Err(Error::WritableCode);
    }
    if kind == Kind::Rodata && flags & PF_W != 0 {
        return Err(Error::OutsideWindow);
    }
    if kind != Kind::Code && flags & PF_X != 0 {
        return Err(Error::ExecutableData);
    }
    if kind != Kind::Data {
        if layout.code == IRAM_CODE {
            if flags & PF_X == 0 || !s.vaddr.is_multiple_of(4) || !s.file_len.is_multiple_of(4) {
                return Err(Error::Misaligned);
            }
        } else if s.offset % FLASH_PAGE != s.vaddr % FLASH_PAGE {
            return Err(Error::Misaligned);
        }
        if s.file_len != s.mem_len {
            return Err(Error::BadSize);
        }
    }
    Ok(s)
}

fn conflicts(a: &Segment, b: &Segment) -> bool {
    if overlap(a.vaddr, a.mem_len, b.vaddr, b.mem_len) {
        return true;
    }
    if a.kind != b.kind || a.kind == Kind::Data {
        return false;
    }
    let pages = |s: &Segment| {
        let first = s.vaddr / FLASH_PAGE;
        (first, (s.vaddr + s.mem_len - 1) / FLASH_PAGE - first + 1)
    };
    let ((a_page, a_count), (b_page, b_count)) = (pages(a), pages(b));
    let shift = |s: &Segment| s.vaddr.wrapping_sub(s.offset);
    overlap(a_page, a_count, b_page, b_count) && shift(a) != shift(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAYOUT: Layout = ESP32;
    const RX: u32 = 5;
    const R: u32 = 4;
    const RW: u32 = 6;

    type Ph = (u32, u32, u32, u32, u32);
    const RODATA: Ph = (0x3F40_0200, 0x200, 0x100, 0x100, R);
    const CODE: Ph = (0x4040_0300, 0x300, 0x100, 0x100, RX);
    const DATA: Ph = (0x3FA0_0000, 0x400, 0x20, 0x80, RW);

    fn elf(segments: &[Ph]) -> Vec<u8> {
        let mut f = vec![0u8; 0x500];
        f[..7].copy_from_slice(&[0x7F, b'E', b'L', b'F', 1, 1, 1]);
        let mut put = |at: usize, v: u32| f[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put(16, 2 | (EM_XTENSA as u32) << 16);
        put(24, 0x4040_0310);
        put(28, 52);
        put(40, 52 | 32 << 16);
        put(44, segments.len() as u32);
        for (i, s) in segments.iter().enumerate() {
            for (j, v) in [PT_LOAD, s.1, s.0, s.0, s.2, s.3, s.4, 4].into_iter().enumerate() {
                put(52 + i * 32 + j * 4, v);
            }
        }
        f
    }
    fn fails(segments: &[Ph]) -> Error {
        plan(&elf(segments), &LAYOUT).unwrap_err()
    }

    #[test]
    fn packed_code_stays_out_of_vectors_and_never_maps_flash() {
        let start = IRAM_CODE.start;
        let code = (start, 0x200, 0x100, 0x100, RX);
        let packed = |segments: &[Ph]| {
            let mut f = elf(segments);
            f[24..28].copy_from_slice(&start.to_le_bytes());
            plan(&f, &LAYOUT)
        };
        let p = packed(&[DATA, code]).unwrap();
        assert!(p.packed());
        assert!(!plan(&elf(&[CODE]), &LAYOUT).unwrap().packed());
        for extra in [RODATA, CODE, (start - 4, 0x100, 4, 4, RX), (start + IRAM_CODE.len, 0x100, 4, 4, RX)] {
            assert_eq!(packed(&[code, extra]).unwrap_err(), Error::OutsideWindow);
        }
        assert_eq!(packed(&[(start, 0x200, 5, 5, RX)]).unwrap_err(), Error::Misaligned);
        assert_eq!(packed(&[(start, 0x200, 4, 4, 7)]).unwrap_err(), Error::WritableCode);
    }

    #[test]
    fn accepts_a_normal_workload() {
        let p = plan(&elf(&[RODATA, CODE, DATA]), &LAYOUT).unwrap();
        assert_eq!(p.entry, 0x4040_0310);
        let kinds: Vec<_> = p.segments().iter().map(|s| s.kind).collect();
        assert_eq!(kinds, [Kind::Rodata, Kind::Code, Kind::Data]);
        assert_eq!(p.segments()[2].mem_len, 0x80);
    }

    #[test]
    fn stack_goes_at_the_top_of_ram() {
        let p = plan(&elf(&[CODE, DATA]), &LAYOUT).unwrap();
        assert_eq!(p.stack_top(&LAYOUT, 0x8000, 0x1000), Ok(0x3FA0_8000));
        assert_eq!(p.stack_top(&LAYOUT, 0x1080, 0x1000), Ok(0x3FA0_1080));
        assert_eq!(p.stack_top(&LAYOUT, 0x1070, 0x1000), Err(Error::RamTooSmall));
        assert_eq!(p.stack_top(&LAYOUT, 0x20_8000, 0x1000), Err(Error::RamTooSmall));
        assert_eq!(p.stack_top(&LAYOUT, 0x8000, u32::MAX), Err(Error::RamTooSmall));
    }

    #[test]
    fn rejects_other_files() {
        assert_eq!(plan(b"", &LAYOUT).unwrap_err(), Error::Truncated);
        assert_eq!(plan(&[0; 100], &LAYOUT).unwrap_err(), Error::NotElf);
        let mut arm = elf(&[CODE]);
        arm[18] = 40;
        assert_eq!(plan(&arm, &LAYOUT).unwrap_err(), Error::WrongMachine);
        let mut shared = elf(&[CODE]);
        shared[16] = 3;
        assert_eq!(plan(&shared, &LAYOUT).unwrap_err(), Error::NotExecutable);
    }

    #[test]
    fn rejects_wrong_places() {
        for vaddr in [0x3FFB_0000, 0x4080_0000, 0x3F50_0000, 0x4000_0000, 0] {
            assert_eq!(fails(&[CODE, (vaddr, 0x400, 0x20, 0x20, R)]), Error::OutsideWindow, "{vaddr:x}");
        }
        assert_eq!(fails(&[CODE, (0x3FBF_FFF0, 0x400, 0x10, 0x20, RW)]), Error::OutsideWindow);
        assert_eq!(fails(&[CODE, (0x3FA0_0000, 0x400, 0x10, 0xFFFF_FFFF, RW)]), Error::OutsideWindow);
        assert_eq!(fails(&[CODE, (0xFFFF_FFF0, 0x400, 0x10, 0x20, RW)]), Error::OutsideWindow);
    }

    #[test]
    fn rejects_wrong_permissions() {
        assert_eq!(fails(&[(CODE.0, CODE.1, 0x100, 0x100, 7)]), Error::WritableCode);
        assert_eq!(fails(&[CODE, (DATA.0, DATA.1, 0x20, 0x80, 7)]), Error::ExecutableData);
        assert_eq!(fails(&[CODE, (RODATA.0, RODATA.1, 0x100, 0x100, RX)]), Error::ExecutableData);
        assert_eq!(fails(&[CODE, (RODATA.0, RODATA.1, 0x100, 0x100, RW)]), Error::OutsideWindow);
    }

    #[test]
    fn rejects_bad_alignment_and_sizes() {
        assert_eq!(fails(&[(CODE.0 + 4, CODE.1, 0x100, 0x100, RX)]), Error::Misaligned);
        assert_eq!(fails(&[(CODE.0, CODE.1, 0x80, 0x100, RX)]), Error::BadSize);
        assert_eq!(fails(&[CODE, (DATA.0, DATA.1, 0x80, 0x20, RW)]), Error::BadSize);
        assert_eq!(fails(&[CODE, (DATA.0, 0x4F0, 0x20, 0x20, RW)]), Error::Truncated);
        assert_eq!(fails(&[CODE, (DATA.0, 0xFFFF_FFF0, 0x20, 0x20, RW)]), Error::Truncated);
    }

    #[test]
    fn rejects_overlaps() {
        assert_eq!(fails(&[CODE, DATA, (0x3FA0_0040, 0x400, 0x20, 0x20, RW)]), Error::Overlap);
        let mut big = elf(&[CODE, (0x4040_0500, 0x1_0500, 0x10, 0x10, RX)]);
        big.resize(0x2_0000, 0);
        assert_eq!(plan(&big, &LAYOUT).unwrap_err(), Error::Overlap);
    }

    #[test]
    fn rejects_bad_entry() {
        assert_eq!(fails(&[RODATA, DATA]), Error::NoCode);
        assert_eq!(fails(&[]), Error::NoCode);
        assert_eq!(fails(&[(0x4040_0400, 0x400, 0x10, 0x10, RX)]), Error::BadEntry);
        assert_eq!(fails(&[CODE; 9]), Error::Overlap);
    }

    #[test]
    fn survives_damaged_files() {
        let good = elf(&[RODATA, CODE, DATA]);
        for len in 0..good.len() {
            let _ = plan(&good[..len], &LAYOUT);
        }
        for at in 0..160 {
            for v in [0, 1, 0x7F, 0x80, 0xFF] {
                let mut bad = good.clone();
                bad[at] = v;
                if let Ok(p) = plan(&bad, &LAYOUT) {
                    for s in p.segments() {
                        assert!(s.offset as usize + s.file_len as usize <= bad.len());
                        assert!([LAYOUT.code, LAYOUT.rodata, LAYOUT.data].iter().any(|w| w.holds(s.vaddr, s.mem_len)));
                    }
                }
            }
        }
    }
}

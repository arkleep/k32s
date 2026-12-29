use loader::FLASH_PAGE as PAGE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    None,
    ReadExecute,
    ReadWrite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub start: u32,
    pub pages: u32,
    pub world1: Access,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Misaligned,
    Empty,
    OutOfRange,
}

pub fn regions(capacity: u32, start: u32, len: u32, access: Access) -> Result<impl Iterator<Item = Region>, Error> {
    if len == 0 {
        return Err(Error::Empty);
    }
    if (capacity | start | len) & (PAGE - 1) != 0 {
        return Err(Error::Misaligned);
    }
    let end = start.checked_add(len).ok_or(Error::OutOfRange)?;
    if capacity >= 1 << 30 || end > capacity {
        return Err(Error::OutOfRange);
    }
    Ok([
        Region {
            start: 0,
            pages: start / PAGE,
            world1: Access::None,
        },
        Region {
            start,
            pages: len / PAGE,
            world1: access,
        },
        Region {
            start: end,
            pages: (capacity - end) / PAGE,
            world1: Access::None,
        },
    ]
    .into_iter()
    .filter(|r| r.pages > 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_active_pages_are_accessible() {
        for start in 0..8 {
            for len in 1..=8 - start {
                for access in [Access::ReadExecute, Access::ReadWrite] {
                    let plan = regions(8 * PAGE, start * PAGE, len * PAGE, access).unwrap();
                    let mut next = 0;
                    for region in plan {
                        assert_eq!(region.start, next * PAGE);
                        assert_ne!(region.pages, 0);
                        for page in next..next + region.pages {
                            let active = (start..start + len).contains(&page);
                            assert_eq!(region.world1, if active { access } else { Access::None });
                        }
                        next += region.pages;
                    }
                    assert_eq!(next, 8);
                }
            }
        }
    }

    #[test]
    fn rejects_partial_pages_and_invalid_physical_ranges() {
        let check = |size, start, len| regions(size, start, len, Access::ReadWrite).err();
        assert_eq!(check(PAGE, 0, 0), Some(Error::Empty));
        assert_eq!(check(PAGE, 0, PAGE / 2), Some(Error::Misaligned));
        assert_eq!(check(2 * PAGE, PAGE / 2, PAGE), Some(Error::Misaligned));
        assert_eq!(check(PAGE + 1, 0, PAGE), Some(Error::Misaligned));
        assert_eq!(check(PAGE, PAGE, PAGE), Some(Error::OutOfRange));
        assert_eq!(check(PAGE, u32::MAX - PAGE + 1, PAGE), Some(Error::OutOfRange));
        assert_eq!(check(1 << 30, 0, PAGE), Some(Error::OutOfRange));
    }
}

use blobstore::Flash;
use esp_idf_svc::sys::{self, esp, EspError};

#[derive(Clone, Copy)]
pub struct Partition(&'static sys::esp_partition_t);
unsafe impl Send for Partition {}

impl Partition {
    #[cfg(not(feature = "selftest"))]
    pub fn find(name: &core::ffi::CStr) -> Option<Partition> {
        let any = sys::esp_partition_subtype_t_ESP_PARTITION_SUBTYPE_ANY;
        let data = sys::esp_partition_type_t_ESP_PARTITION_TYPE_DATA;
        unsafe { sys::esp_partition_find_first(data, any, name.as_ptr()).as_ref().map(Partition) }
    }
    #[cfg(feature = "selftest")]
    pub fn agent() -> Partition {
        let app = sys::esp_partition_type_t_ESP_PARTITION_TYPE_APP;
        let factory = sys::esp_partition_subtype_t_ESP_PARTITION_SUBTYPE_APP_FACTORY;
        unsafe { Partition(sys::esp_partition_find_first(app, factory, c"agent".as_ptr()).as_ref().expect("agent partition")) }
    }
    pub fn address(&self) -> u32 {
        self.0.address
    }
    pub fn map(&self, offset: u32, len: u32) -> Result<Mapped, EspError> {
        let (mut data, mut handle) = (core::ptr::null(), 0);
        let data_map = sys::esp_partition_mmap_flag_t_ESP_PARTITION_MMAP_DATA;
        esp!(unsafe { sys::esp_partition_mmap(self.0, offset as usize, len as usize, data_map, &mut data, &mut handle) })?;
        Ok(Mapped { data: data.cast(), len: len as usize, handle })
    }
}

pub struct Mapped {
    data: *const u8,
    len: usize,
    handle: sys::esp_partition_mmap_handle_t,
}
impl core::ops::Deref for Mapped {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.data, self.len) }
    }
}
impl Drop for Mapped {
    fn drop(&mut self) {
        unsafe { sys::esp_partition_munmap(self.handle) };
    }
}

impl Flash for Partition {
    type Error = EspError;
    fn size(&self) -> u32 {
        self.0.size
    }
    fn read(&mut self, offset: u32, data: &mut [u8]) -> Result<(), EspError> {
        esp!(unsafe { sys::esp_partition_read(self.0, offset as usize, data.as_mut_ptr().cast(), data.len()) })
    }
    fn write(&mut self, offset: u32, data: &[u8]) -> Result<(), EspError> {
        esp!(unsafe { sys::esp_partition_write(self.0, offset as usize, data.as_ptr().cast(), data.len()) })
    }
    fn erase(&mut self, offset: u32, len: u32) -> Result<(), EspError> {
        esp!(unsafe { sys::esp_partition_erase_range(self.0, offset as usize, len as usize) })
    }
}

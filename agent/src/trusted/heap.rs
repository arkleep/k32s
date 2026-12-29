use core::ffi::c_void;
use core::ptr::{addr_of_mut, null_mut};
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

use esp_idf_svc::sys;

use node::trusted::{allocation, Allocation};

use super::owned;
pub use node::trusted::Memory as Kind;

struct Arena {
    heap: sys::multi_heap_handle_t,
    start: u32,
    end: u32,
}
const NONE: Arena = Arena { heap: null_mut(), start: 0, end: 0 };

static mut ARENAS: [Arena; 2] = [NONE; 2];
static mut LOCKS: [sys::portMUX_TYPE; 2] = [UNLOCKED; 2];
const UNLOCKED: sys::portMUX_TYPE = sys::portMUX_TYPE { owner: 0xB33F_FFFF, count: 0 };
pub static EXHAUSTED: AtomicU32 = AtomicU32::new(0);

type Ptr = *mut c_void;

const NOT_PRIVATE: u32 = sys::MALLOC_CAP_EXEC | sys::MALLOC_CAP_IRAM_8BIT | sys::MALLOC_CAP_RTCRAM;

extern "C" {
    fn __real_heap_caps_malloc(size: usize, caps: u32) -> Ptr;
    fn __real_heap_caps_malloc_default(size: usize) -> Ptr;
    fn __real_heap_caps_malloc_prefer(size: usize, num: usize, a: u32, b: u32, c: u32) -> Ptr;
    fn __real_heap_caps_calloc(n: usize, size: usize, caps: u32) -> Ptr;
    fn __real_heap_caps_calloc_prefer(n: usize, size: usize, num: usize, a: u32, b: u32, c: u32) -> Ptr;
    fn __real_heap_caps_realloc(ptr: Ptr, size: usize, caps: u32) -> Ptr;
    fn __real_heap_caps_realloc_default(ptr: Ptr, size: usize) -> Ptr;
    fn __real_heap_caps_realloc_prefer(ptr: Ptr, size: usize, num: usize, a: u32, b: u32, c: u32) -> Ptr;
    fn __real_heap_caps_aligned_alloc(align: usize, size: usize, caps: u32) -> Ptr;
    fn __real_heap_caps_aligned_alloc_default(align: usize, size: usize) -> Ptr;
    fn __real_heap_caps_aligned_calloc(align: usize, n: usize, size: usize, caps: u32) -> Ptr;
    fn __real_heap_caps_aligned_free(ptr: Ptr);
    fn __real_heap_caps_free(ptr: Ptr);
    fn __real_heap_caps_get_allocated_size(ptr: Ptr) -> usize;
    fn __real_heap_caps_get_free_size(caps: u32) -> usize;
    fn __real_heap_caps_get_minimum_free_size(caps: u32) -> usize;
    fn __real_heap_caps_get_largest_free_block(caps: u32) -> usize;
}

pub unsafe fn add(kind: Kind, start: u32, end: u32) -> bool {
    let heap = sys::multi_heap_register(start as Ptr, (end - start) as usize);
    if heap.is_null() {
        return false;
    }
    sys::multi_heap_set_lock(heap, addr_of_mut!(LOCKS[kind as usize]).cast());
    ARENAS[kind as usize] = Arena { heap, start, end };
    true
}

#[inline(always)]
unsafe fn heap(kind: Kind) -> sys::multi_heap_handle_t {
    (*addr_of_mut!(ARENAS).cast::<Arena>().add(kind as usize)).heap
}

#[inline(always)]
unsafe fn home(ptr: Ptr) -> Option<Kind> {
    let arenas = addr_of_mut!(ARENAS).cast::<Arena>();
    let holds = |a: &Arena| (ptr as u32).wrapping_sub(a.start) < a.end.wrapping_sub(a.start);
    if holds(&*arenas) {
        Some(Kind::Slow)
    } else if holds(&*arenas.add(1)) {
        Some(Kind::Fast)
    } else {
        None
    }
}

#[inline(always)]
fn target(caps: u32) -> Allocation {
    allocation(owned(), caps & NOT_PRIVATE != 0, caps & (sys::MALLOC_CAP_INTERNAL | sys::MALLOC_CAP_DMA) != 0)
}

#[inline(always)]
fn route<T: Default>(caps: u32, app: impl FnOnce(Kind) -> T, agent: impl FnOnce() -> T) -> T {
    match target(caps) {
        Allocation::App(kind) => app(kind),
        Allocation::Reject => T::default(),
        Allocation::Agent => agent(),
    }
}

#[link_section = ".iram1.k32s_take"]
#[inline(never)]
unsafe fn take(kind: Kind, align: usize, size: usize) -> Ptr {
    if size == 0 {
        return null_mut();
    }
    let ptr = if align <= 4 { sys::multi_heap_malloc(heap(kind), size) } else { sys::multi_heap_aligned_alloc(heap(kind), size, align) };
    if ptr.is_null() {
        EXHAUSTED.store(EXHAUSTED.load(Relaxed) | 1 << kind as u32, Relaxed);
    }
    ptr
}

unsafe fn zeroed(kind: Kind, align: usize, n: usize, size: usize) -> Ptr {
    let Some(total) = n.checked_mul(size) else { return null_mut() };
    let ptr = take(kind, align, total);
    if !ptr.is_null() {
        ptr.cast::<u8>().write_bytes(0, total);
    }
    ptr
}

unsafe fn resize(ptr: Ptr, size: usize, wanted: Allocation, real: impl FnOnce() -> Ptr) -> Ptr {
    let from = home(ptr);
    let to = match (from, wanted) {
        (_, Allocation::Reject) => return null_mut(),
        (None, Allocation::Agent) => return real(),
        (_, Allocation::App(kind)) | (Some(kind), Allocation::Agent) => kind,
    };
    if ptr.is_null() {
        return take(to, 4, size);
    }
    if size == 0 {
        __wrap_heap_caps_free(ptr);
        return null_mut();
    }
    if from == Some(to) {
        let moved = sys::multi_heap_realloc(heap(to), ptr, size);
        if moved.is_null() {
            EXHAUSTED.store(EXHAUSTED.load(Relaxed) | 1 << to as u32, Relaxed);
        }
        return moved;
    }
    let old = __wrap_heap_caps_get_allocated_size(ptr);
    let moved = take(to, 4, size);
    if !moved.is_null() {
        core::ptr::copy_nonoverlapping(ptr.cast::<u8>(), moved.cast(), old.min(size));
        __wrap_heap_caps_free(ptr);
    }
    moved
}

#[no_mangle]
#[link_section = ".iram1.k32s_heap"]
unsafe extern "C" fn __wrap_heap_caps_malloc(size: usize, caps: u32) -> Ptr {
    route(caps, |kind| take(kind, 4, size), || __real_heap_caps_malloc(size, caps))
}
#[no_mangle]
#[link_section = ".iram1.k32s_heap"]
unsafe extern "C" fn __wrap_heap_caps_malloc_default(size: usize) -> Ptr {
    route(0, |kind| take(kind, 4, size), || __real_heap_caps_malloc_default(size))
}
#[no_mangle]
#[link_section = ".iram1.k32s_heap"]
unsafe extern "C" fn __wrap_heap_caps_malloc_prefer(size: usize, num: usize, a: u32, b: u32, c: u32) -> Ptr {
    route(a, |kind| take(kind, 4, size), || __real_heap_caps_malloc_prefer(size, num, a, b, c))
}
#[no_mangle]
#[link_section = ".iram1.k32s_heap"]
unsafe extern "C" fn __wrap_heap_caps_calloc(n: usize, size: usize, caps: u32) -> Ptr {
    route(caps, |kind| zeroed(kind, 4, n, size), || __real_heap_caps_calloc(n, size, caps))
}
#[no_mangle]
#[link_section = ".iram1.k32s_heap"]
unsafe extern "C" fn __wrap_heap_caps_calloc_prefer(n: usize, size: usize, num: usize, a: u32, b: u32, c: u32) -> Ptr {
    route(a, |kind| zeroed(kind, 4, n, size), || __real_heap_caps_calloc_prefer(n, size, num, a, b, c))
}
#[no_mangle]
unsafe extern "C" fn __wrap_heap_caps_realloc(ptr: Ptr, size: usize, caps: u32) -> Ptr {
    resize(ptr, size, target(caps), || __real_heap_caps_realloc(ptr, size, caps))
}
#[no_mangle]
#[link_section = ".iram1.k32s_heap"]
unsafe extern "C" fn __wrap_heap_caps_realloc_default(ptr: Ptr, size: usize) -> Ptr {
    resize(ptr, size, target(0), || __real_heap_caps_realloc_default(ptr, size))
}
#[no_mangle]
unsafe extern "C" fn __wrap_heap_caps_realloc_prefer(ptr: Ptr, size: usize, num: usize, a: u32, b: u32, c: u32) -> Ptr {
    resize(ptr, size, target(a), || __real_heap_caps_realloc_prefer(ptr, size, num, a, b, c))
}
#[no_mangle]
unsafe extern "C" fn __wrap_heap_caps_aligned_alloc(align: usize, size: usize, caps: u32) -> Ptr {
    route(caps, |kind| take(kind, align, size), || __real_heap_caps_aligned_alloc(align, size, caps))
}
#[no_mangle]
unsafe extern "C" fn __wrap_heap_caps_aligned_alloc_default(align: usize, size: usize) -> Ptr {
    route(0, |kind| take(kind, align, size), || __real_heap_caps_aligned_alloc_default(align, size))
}
#[no_mangle]
unsafe extern "C" fn __wrap_heap_caps_aligned_calloc(align: usize, n: usize, size: usize, caps: u32) -> Ptr {
    route(caps, |kind| zeroed(kind, align, n, size), || __real_heap_caps_aligned_calloc(align, n, size, caps))
}
#[no_mangle]
#[link_section = ".iram1.k32s_heap"]
unsafe extern "C" fn __wrap_heap_caps_free(ptr: Ptr) {
    match home(ptr) {
        Some(kind) => sys::multi_heap_free(heap(kind), ptr),
        None => __real_heap_caps_free(ptr),
    }
}
#[no_mangle]
unsafe extern "C" fn __wrap_heap_caps_aligned_free(ptr: Ptr) {
    match home(ptr) {
        Some(kind) => sys::multi_heap_free(heap(kind), ptr),
        None => __real_heap_caps_aligned_free(ptr),
    }
}
#[no_mangle]
unsafe extern "C" fn __wrap_heap_caps_get_allocated_size(ptr: Ptr) -> usize {
    match home(ptr) {
        Some(kind) => sys::multi_heap_get_allocated_size(heap(kind), ptr),
        None => __real_heap_caps_get_allocated_size(ptr),
    }
}
#[no_mangle]
unsafe extern "C" fn __wrap_heap_caps_get_free_size(caps: u32) -> usize {
    route(caps, |kind| sys::multi_heap_free_size(heap(kind)), || __real_heap_caps_get_free_size(caps))
}
#[no_mangle]
unsafe extern "C" fn __wrap_heap_caps_get_minimum_free_size(caps: u32) -> usize {
    route(caps, |kind| sys::multi_heap_minimum_free_size(heap(kind)), || __real_heap_caps_get_minimum_free_size(caps))
}
#[no_mangle]
unsafe extern "C" fn __wrap_heap_caps_get_largest_free_block(caps: u32) -> usize {
    route(
        caps,
        |kind| {
            let mut info = Default::default();
            sys::multi_heap_get_info(heap(kind), &mut info);
            info.largest_free_block
        },
        || __real_heap_caps_get_largest_free_block(caps),
    )
}

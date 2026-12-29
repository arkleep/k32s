use std::ffi::{c_char, c_void};
use std::ptr;
use std::time::Duration;

type Service = *mut c_void;
type Reply = unsafe extern "C" fn(Service, u32, i32, *const c_char, *const c_char, *const c_char, *mut c_void);

extern "C" {
    fn DNSServiceRegister(
        service: *mut Service,
        flags: u32,
        interface: u32,
        name: *const c_char,
        kind: *const c_char,
        domain: *const c_char,
        host: *const c_char,
        port: u16,
        txt_len: u16,
        txt: *const c_void,
        reply: Reply,
        context: *mut c_void,
    ) -> i32;
    fn DNSServiceProcessResult(service: Service) -> i32;
    fn DNSServiceRefDeallocate(service: Service);
}

unsafe extern "C" fn registered(
    _: Service,
    _: u32,
    error: i32,
    _: *const c_char,
    _: *const c_char,
    _: *const c_char,
    context: *mut c_void,
) {
    *context.cast::<i32>() = error;
}

fn publish(port: u16) -> i32 {
    let mut service = ptr::null_mut();
    let mut status = 0i32;
    unsafe {
        let error = DNSServiceRegister(
            &mut service,
            0,
            0,
            c"k32s".as_ptr(),
            c"_k32s._tcp".as_ptr(),
            c"local.".as_ptr(),
            ptr::null(),
            port.to_be(),
            0,
            ptr::null(),
            registered,
            ptr::addr_of_mut!(status).cast(),
        );
        if error != 0 {
            return error;
        }
        let failure = loop {
            let error = DNSServiceProcessResult(service);
            if error != 0 {
                break error;
            }
            if status != 0 {
                break status;
            }
            eprintln!("Bonjour registered _k32s._tcp.local on port {port}");
        };
        DNSServiceRefDeallocate(service);
        failure
    }
}

pub fn advertise(port: u16) {
    std::thread::spawn(move || loop {
        let error = publish(port);
        eprintln!("Bonjour registration failed ({error}), retrying in 5 s");
        std::thread::sleep(Duration::from_secs(5));
    });
}

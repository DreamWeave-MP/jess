//! Temporary, trial branch only: says what a test was doing when Windows ended the process.

use std::backtrace::Backtrace;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::io::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

#[repr(C)]
struct Record {
    code: u32,
    flags: u32,
    inner: *mut Record,
    address: *mut c_void,
    count: u32,
    information: [usize; 15],
}

#[repr(C)]
struct Pointers {
    record: *mut Record,
    context: *mut c_void,
}

type Handler = unsafe extern "system" fn(*mut Pointers) -> i32;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn AddVectoredExceptionHandler(first: u32, handler: Handler) -> *mut c_void;
    fn SetErrorMode(mode: u32) -> u32;
}

static SAID: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static TOLD: AtomicUsize = AtomicUsize::new(0);

unsafe extern "system" fn handler(pointers: *mut Pointers) -> i32 {
    let record = unsafe { &*(*pointers).record };
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("?");
    match record.code {
        // OutputDebugStringA: a length and a pointer.
        0x4001_0006 if record.count >= 2 => {
            let bytes = unsafe {
                std::slice::from_raw_parts(record.information[1] as *const u8, record.information[0])
            };
            let text = format!("[{name}] {}", String::from_utf8_lossy(bytes).trim_end_matches(['\0', '\n']));
            if let Ok(mut said) = SAID.try_lock() {
                if said.len() == 60 {
                    said.pop_front();
                }
                said.push_back(text);
            }
        }
        // Rust and C++ unwinding, thread names, and the wide copy of the message above.
        0xE06D_7363 | 0x406D_1388 | 0x4001_000A => {}
        code => {
            if TOLD.fetch_add(1, Ordering::SeqCst) < 4 {
                let mut out = std::io::stderr().lock();
                let _ = writeln!(
                    out,
                    "HUNT exception {code:#x} flags {:#x} at {:?} on [{name}] information {:x?}",
                    record.flags,
                    record.address,
                    &record.information[..(record.count as usize).min(15)]
                );
                let _ = writeln!(out, "HUNT stack\n{}", Backtrace::force_capture());
                if let Ok(said) = SAID.try_lock() {
                    for line in said.iter() {
                        let _ = writeln!(out, "HUNT said {line}");
                    }
                }
                let _ = writeln!(out, "HUNT end");
            }
        }
    }
    0
}

extern "C" fn install() {
    unsafe {
        SetErrorMode(0);
        AddVectoredExceptionHandler(1, handler);
    }
}

#[used]
#[unsafe(link_section = ".CRT$XCU")]
static INSTALL: extern "C" fn() = install;

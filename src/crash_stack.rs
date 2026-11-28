//! Extra crash information: on an access violation, log every value on the stack that points into
//! dmc3.exe's code, as dmc3.exe+offset. Those are mostly return addresses, so they show which game
//! functions led to the crash (randomizer_utilities' handler only logs the crashing instruction).
//! Runs before that handler and lets it carry on as before.

use crate::utilities::DMC3_ADDRESS;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

const EXCEPTION_ACCESS_VIOLATION: u32 = 0xC000_0005;
const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
/// CONTEXT.Rsp on x64
const CONTEXT_RSP: usize = 0x98;
/// How much of the stack to look through
const STACK_BYTES: usize = 0x800;
/// Most stack entries to log
const MAX_ENTRIES: usize = 48;

#[repr(C)]
struct ExceptionPointers {
    record: *const u32, // EXCEPTION_RECORD, ExceptionCode first
    context: *const u8,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn AddVectoredExceptionHandler(
        first: u32,
        handler: unsafe extern "system" fn(*mut ExceptionPointers) -> i32,
    ) -> *mut c_void;
}

static LOGGED: AtomicBool = AtomicBool::new(false);

pub(crate) fn install() {
    unsafe {
        AddVectoredExceptionHandler(1, handler);
    }
}

/// dmc3.exe's base and size (SizeOfImage from its PE header)
fn module_range() -> Option<(usize, usize)> {
    let base = *DMC3_ADDRESS;
    let mut buf = [0u8; 4];
    if !crate::skill_manager::safe_read(base + 0x3C, &mut buf) {
        return None;
    }
    let nt = base + u32::from_le_bytes(buf) as usize;
    // IMAGE_NT_HEADERS64: signature (4) + file header (0x14), optional header SizeOfImage at +0x38
    if !crate::skill_manager::safe_read(nt + 0x18 + 0x38, &mut buf) {
        return None;
    }
    Some((base, u32::from_le_bytes(buf) as usize))
}

unsafe extern "system" fn handler(info: *mut ExceptionPointers) -> i32 {
    if info.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let info = unsafe { &*info };
    if info.record.is_null() || info.context.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let code = unsafe { info.record.read_unaligned() };
    if code != EXCEPTION_ACCESS_VIOLATION || LOGGED.swap(true, Ordering::SeqCst) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let rsp = unsafe { (info.context.add(CONTEXT_RSP) as *const u64).read_unaligned() } as usize;
    let Some((base, size)) = module_range() else {
        return EXCEPTION_CONTINUE_SEARCH;
    };
    let mut stack = vec![0u8; STACK_BYTES];
    if !crate::skill_manager::safe_read(rsp, &mut stack) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let entries: Vec<String> = stack
        .chunks_exact(8)
        .enumerate()
        .filter_map(|(i, word)| {
            let value = u64::from_le_bytes(word.try_into().unwrap()) as usize;
            (value > base && value < base + size).then(|| format!("[rsp+{:#X}] dmc3.exe+{:#X}", i * 8, value - base))
        })
        .take(MAX_ENTRIES)
        .collect();
    log::error!("Crash stack (values pointing into dmc3.exe): {}", entries.join(", "));
    EXCEPTION_CONTINUE_SEARCH
}

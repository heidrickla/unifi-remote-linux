//! Asks PAM whether someone is who they say. The library is opened when it is needed, so the agent
//! also runs where there is none.

use libloading::{Library, Symbol};
use nix::libc::{self, c_char, c_int, c_void};
use std::{
    ffi::{CStr, CString},
    ptr,
};

const SUCCESS: c_int = 0;
const BUFFER_ERROR: c_int = 5;
const CONVERSATION_ERROR: c_int = 19;
/// An account without a password must not be opened by typing nothing.
const DISALLOW_EMPTY: c_int = 1;
const ECHO_OFF: c_int = 1;
const ECHO_ON: c_int = 2;
/// More questions at once than any module asks.
const MOST_MESSAGES: c_int = 32;

/// What a PAM module says or asks.
pub enum Prompt<'a> {
    Hidden(&'a str),
    Shown(&'a str),
    Note(&'a str),
}

/// Answers a prompt. `None` gives up.
type Answer<'a> = &'a mut dyn FnMut(Prompt) -> Option<String>;

#[repr(C)]
struct Message {
    style: c_int,
    text: *const c_char,
}

#[repr(C)]
struct Response {
    text: *mut c_char,
    code: c_int,
}

#[repr(C)]
struct Conversation {
    ask: unsafe extern "C" fn(c_int, *mut *const Message, *mut *mut Response, *mut c_void) -> c_int,
    data: *mut c_void,
}

type Handle = *mut c_void;
type Start =
    unsafe extern "C" fn(*const c_char, *const c_char, *const Conversation, *mut Handle) -> c_int;
type Step = unsafe extern "C" fn(Handle, c_int) -> c_int;

/// Whether PAM accepts this user with the answers given. Every failure to ask is an error, and
/// only an outright yes is `true`.
pub fn accepts(service: &str, user: &str, mut answer: Answer) -> Result<bool, String> {
    let words = |error: &dyn std::fmt::Display| error.to_string();
    let service = CString::new(service).map_err(|e| words(&e))?;
    let user = CString::new(user).map_err(|e| words(&e))?;
    // SAFETY: the signatures are those of pam_appl.h, `answer` and `conversation` outlive the
    // handle, and the handle is ended once and not used after.
    unsafe {
        let library = Library::new("libpam.so.0").map_err(|e| words(&e))?;
        let start: Symbol<Start> = library.get(b"pam_start\0").map_err(|e| words(&e))?;
        let authenticate: Symbol<Step> =
            library.get(b"pam_authenticate\0").map_err(|e| words(&e))?;
        let account: Symbol<Step> = library.get(b"pam_acct_mgmt\0").map_err(|e| words(&e))?;
        let end: Symbol<Step> = library.get(b"pam_end\0").map_err(|e| words(&e))?;

        let conversation = Conversation {
            ask: converse,
            data: ptr::from_mut(&mut answer).cast(),
        };
        let mut handle: Handle = ptr::null_mut();
        let started = start(service.as_ptr(), user.as_ptr(), &conversation, &mut handle);
        if started != SUCCESS || handle.is_null() {
            return Err(format!("PAM did not start ({started})"));
        }
        let mut result = authenticate(handle, DISALLOW_EMPTY);
        if result == SUCCESS {
            result = account(handle, DISALLOW_EMPTY);
        }
        end(handle, result);
        Ok(result == SUCCESS)
    }
}

unsafe extern "C" fn converse(
    count: c_int,
    messages: *mut *const Message,
    responses: *mut *mut Response,
    data: *mut c_void,
) -> c_int {
    if !(1..=MOST_MESSAGES).contains(&count) || messages.is_null() || responses.is_null() {
        return CONVERSATION_ERROR;
    }
    let count = count as usize;
    // SAFETY: PAM passes `count` messages and the pointer given to pam_start, and it frees the
    // responses and their texts, which is why they come from the C allocator.
    unsafe {
        let answer = &mut *data.cast::<Answer>();
        let made = libc::calloc(count, size_of::<Response>()).cast::<Response>();
        if made.is_null() {
            return BUFFER_ERROR;
        }
        for i in 0..count {
            let message = &**messages.add(i);
            let text = if message.text.is_null() {
                String::new()
            } else {
                CStr::from_ptr(message.text).to_string_lossy().into_owned()
            };
            let said = match message.style {
                ECHO_OFF => answer(Prompt::Hidden(&text)),
                ECHO_ON => answer(Prompt::Shown(&text)),
                _ => {
                    answer(Prompt::Note(&text));
                    continue;
                }
            };
            let Some(said) = said.and_then(|said| CString::new(said).ok()) else {
                release(made, i);
                return CONVERSATION_ERROR;
            };
            (*made.add(i)).text = libc::strdup(said.as_ptr());
            wipe(said);
        }
        *responses = made;
    }
    SUCCESS
}

/// Frees the first `count` answers and the list itself.
unsafe fn release(made: *mut Response, count: usize) {
    // SAFETY: the caller made both with the C allocator.
    unsafe {
        for i in 0..count {
            let text = (*made.add(i)).text;
            if !text.is_null() {
                libc::explicit_bzero(text.cast(), libc::strlen(text));
                libc::free(text.cast());
            }
        }
        libc::free(made.cast());
    }
}

fn wipe(text: CString) {
    let mut bytes = text.into_bytes();
    // SAFETY: the bytes are ours until they are dropped.
    unsafe { libc::explicit_bzero(bytes.as_mut_ptr().cast(), bytes.len()) };
}

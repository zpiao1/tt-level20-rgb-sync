//! The Win32 calls tt-keyboard-sync needs: registry reads, change
//! notifications and the low-level keyboard hook.
//!
//! The only module allowed `unsafe` (main.rs denies it everywhere else).
//! Every block is a direct Win32 call; its SAFETY comment says why the
//! pointers and handles it passes are valid for the duration of the call.
#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, HANDLE, INVALID_HANDLE_VALUE, LPARAM, LRESULT, WAIT_OBJECT_0, WPARAM,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FindCloseChangeNotification,
    FindFirstChangeNotificationW, FindNextChangeNotification,
};
use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET, RRF_RT_REG_BINARY, RegCloseKey, RegGetValueW,
    RegNotifyChangeKeyValue, RegOpenKeyExW,
};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, MSG, SetWindowsHookExW, WH_KEYBOARD_LL, WM_KEYDOWN,
    WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

/// Built for the windows subsystem (no console at login); when run from a
/// terminal, write output to that terminal.
pub fn attach_parent_console() {
    // SAFETY: neither call takes pointers; both are harmless if there is no
    // parent console (AttachConsole just fails).
    unsafe {
        if GetStdHandle(STD_OUTPUT_HANDLE).is_null() {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

/// A REG_BINARY value under HKCU.
pub fn read_binary(subkey: &str, value: &str) -> Option<Vec<u8>> {
    let (key, name) = (wide(subkey), wide(value));
    let mut size = 0u32;
    // SAFETY: key and name are NUL-terminated and outlive the closure; `buf`
    // is null (size query) or points to a buffer of at least `*size` bytes.
    let query = |buf: *mut u8, size: &mut u32| unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_BINARY,
            std::ptr::null_mut(),
            buf.cast(),
            size,
        )
    };
    if query(std::ptr::null_mut(), &mut size) != ERROR_SUCCESS {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    if query(buf.as_mut_ptr(), &mut size) != ERROR_SUCCESS {
        return None;
    }
    buf.truncate(size as usize);
    Some(buf)
}

// --- Change notifications --------------------------------------------------
//
// Each watcher blocks a thread on one notification handle and calls `notify`
// per change. A notification only means "something under this key/folder
// changed", so the receiver compares a change token before acting.

/// Calls `notify` whenever a value directly under HKCU\`subkey` is set.
pub fn watch_registry(subkey: &str, notify: impl Fn() -> bool + Send + 'static) -> Result<(), String> {
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: subkey is NUL-terminated and outlives the call; `key` is a
    // valid out-pointer.
    let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, wide(subkey).as_ptr(), 0, KEY_NOTIFY, &mut key) };
    if rc != ERROR_SUCCESS {
        return Err(format!("RegOpenKeyExW({subkey}) failed ({rc})"));
    }
    // SAFETY: null security attributes and name are allowed: an unnamed
    // auto-reset event.
    let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    if event.is_null() {
        let err = std::io::Error::last_os_error();
        // SAFETY: `key` was opened above and is not used after this.
        unsafe { RegCloseKey(key) };
        return Err(format!("CreateEventW failed: {err}"));
    }
    let (key, event) = (key as usize, event as usize); // raw handles aren't Send
    // Registered (and re-registered after each signal) from the watcher
    // thread, which lives as long as the registration, as the API requires.
    // SAFETY: the watcher thread owns `key` and `event` and closes them only
    // after its last call to this.
    let arm = move || unsafe {
        RegNotifyChangeKeyValue(key as HKEY, 0, REG_NOTIFY_CHANGE_LAST_SET, event as HANDLE, 1) == ERROR_SUCCESS
    };
    // SAFETY: runs once, on the watcher thread, after its last use of either handle.
    let close = move || unsafe {
        CloseHandle(event as HANDLE);
        RegCloseKey(key as HKEY);
    };
    spawn_watcher(event, arm, arm, close, notify)
}

/// Calls `notify` whenever a file in `dir` is written or replaced.
pub fn watch_directory(dir: &Path, notify: impl Fn() -> bool + Send + 'static) -> Result<(), String> {
    // Windows may replace the file, or rewrite it in place.
    let filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE;
    // SAFETY: the path is a NUL-terminated temporary that outlives the call.
    let handle = unsafe { FindFirstChangeNotificationW(wide(dir).as_ptr(), 0, filter) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(format!(
            "FindFirstChangeNotificationW({}) failed: {}",
            dir.display(),
            std::io::Error::last_os_error()
        ));
    }
    let handle = handle as usize;
    // SAFETY: the watcher thread owns `handle` and calls this before `close`.
    let rearm = move || unsafe { FindNextChangeNotification(handle as HANDLE) != 0 };
    // SAFETY: runs once, on the watcher thread, after its last use of `handle`.
    let close = move || unsafe {
        FindCloseChangeNotification(handle as HANDLE);
    };
    spawn_watcher(handle, || true, rearm, close, notify)
}

/// Waits on `handle` (signalled per change). `arm` registers the notification
/// on the watcher thread; `rearm` runs after each signal, BEFORE notifying, so
/// a change made while the receiver works is not lost. `notify` returning
/// false (receiver gone) ends the thread. `close` releases the handles when
/// the thread ends, including when arming fails.
fn spawn_watcher(
    handle: usize,
    arm: impl FnOnce() -> bool + Send + 'static,
    rearm: impl Fn() -> bool + Send + 'static,
    close: impl FnOnce() + Send + 'static,
    notify: impl Fn() -> bool + Send + 'static,
) -> Result<(), String> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let armed = arm();
        let _ = ready_tx.send(armed);
        // SAFETY: `handle` stays open until `close` below.
        while armed && unsafe { WaitForSingleObject(handle as HANDLE, INFINITE) } == WAIT_OBJECT_0 {
            if !rearm() || !notify() {
                break;
            }
        }
        close();
    });
    // Don't return until the notification is registered; a change made
    // between spawning and arming would otherwise be missed.
    match ready_rx.recv() {
        Ok(true) => Ok(()),
        _ => Err("could not register the change notification".into()),
    }
}

// --- Keypress hook ---------------------------------------------------------
//
// Listens for key events purely to know that *a* key was pressed. Held keys
// are tracked by virtual-key code only so auto-repeat isn't counted as a new
// press; that state is 256 in-memory flags, never logged or stored, and key
// identity is not used for anything else. The hook procedure does no more
// than flip a flag and call `on_press`, because Windows waits on it for every
// keystroke system-wide (and silently removes hooks that are too slow).

struct HookState {
    held: [AtomicBool; 256],
    on_press: Box<dyn Fn() + Send + Sync>,
}

static HOOK: OnceLock<HookState> = OnceLock::new();

/// # Safety
/// Only for Windows to call, as the WH_KEYBOARD_LL hook procedure.
unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32
        && let Some(state) = HOOK.get()
    {
        // SAFETY: for WH_KEYBOARD_LL with HC_ACTION, lParam points to a
        // KBDLLHOOKSTRUCT that is valid for the duration of this call.
        let vk = (unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) }.vkCode & 0xFF) as usize;
        match wparam as u32 {
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                if !state.held[vk].swap(true, Ordering::Relaxed) {
                    (state.on_press)();
                }
            }
            WM_KEYUP | WM_SYSKEYUP => state.held[vk].store(false, Ordering::Relaxed),
            _ => {}
        }
    }
    // SAFETY: passes Windows' own arguments on unchanged, as hooks must.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

/// Install the hook on its own thread (low-level hooks are called on the
/// installing thread, which must pump messages).
pub fn start_key_hook(on_press: impl Fn() + Send + Sync + 'static) -> Result<(), String> {
    if HOOK.set(HookState { held: [const { AtomicBool::new(false) }; 256], on_press: Box::new(on_press) }).is_err() {
        return Err("keyboard hook already installed".into());
    }
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // SAFETY: keyboard_proc has the HOOKPROC signature, and a low-level
        // hook needs no DLL, so this module's own handle is accepted.
        let hook =
            unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), GetModuleHandleW(std::ptr::null()), 0) };
        let _ = ready_tx.send(if hook.is_null() { Err(std::io::Error::last_os_error().to_string()) } else { Ok(()) });
        if hook.is_null() {
            return;
        }
        // SAFETY: MSG is plain data, for which all-zero bytes are valid.
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        // SAFETY: `msg` is a valid out-pointer for every call.
        while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {}
    });
    ready_rx.recv().map_err(|e| e.to_string())?
}

/// Returns `true` when `pid` refers to a live OS process (`pid == 0` always returns `false`).
pub fn is_pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    if pid == 0 {
        return false;
    }
    // SAFETY: `OpenProcess` is called with `PROCESS_QUERY_LIMITED_INFORMATION` and no inheritance.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return false;
    }
    let mut exit_code = 0u32;
    // SAFETY: `handle` is non-null from `OpenProcess` and `exit_code` is a valid out pointer.
    let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) } != 0;
    // SAFETY: `handle` was returned non-null by `OpenProcess` and is closed once here.
    unsafe { CloseHandle(handle) };
    ok && exit_code == STILL_ACTIVE as u32
}

#[cfg(test)]
mod pid_tests {
    use super::is_pid_alive;

    #[test]
    fn current_process_is_alive_and_zero_is_not() {
        assert!(!is_pid_alive(0));
        assert!(is_pid_alive(std::process::id()));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;
    use std::time::Duration;

    use windows_sys::Win32::System::Registry::{RegDeleteTreeW, RegSetKeyValueW};

    use super::*;

    const KEY: &str = r"Software\tt-keyboard-sync-test";

    fn set(value: u32) {
        let data = value.to_le_bytes();
        // SAFETY: NUL-terminated names; `data` is the 4 bytes passed.
        let rc = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                wide(KEY).as_ptr(),
                wide("v").as_ptr(),
                4, /* REG_DWORD */
                data.as_ptr().cast(),
                4,
            )
        };
        assert_eq!(rc, ERROR_SUCCESS);
    }

    #[test]
    fn registry_watcher_fires_on_every_change() {
        set(0);
        let (tx, rx) = channel();
        watch_registry(KEY, move || tx.send(()).is_ok()).unwrap();
        for i in 1..=3 {
            set(i); // each change must re-arm, not just the first
            rx.recv_timeout(Duration::from_secs(2)).unwrap_or_else(|_| panic!("no notification for change {i}"));
            while rx.try_recv().is_ok() {}
        }
        // SAFETY: NUL-terminated temporary that outlives the call.
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(KEY).as_ptr()) };
    }

    #[test]
    fn directory_watcher_fires_on_write_and_replace() {
        let dir = std::env::temp_dir().join(format!("tt-sync-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, rx) = channel();
        watch_directory(&dir, move || tx.send(()).is_ok()).unwrap();
        std::fs::write(dir.join("a"), "1").unwrap();
        rx.recv_timeout(Duration::from_secs(2)).expect("no notification for write");
        while rx.try_recv().is_ok() {}
        std::fs::write(dir.join("b.tmp"), "2").unwrap();
        std::fs::rename(dir.join("b.tmp"), dir.join("a")).unwrap();
        rx.recv_timeout(Duration::from_secs(2)).expect("no notification for replace");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

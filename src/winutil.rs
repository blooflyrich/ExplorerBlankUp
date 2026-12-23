use std::path::Path;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{BOOL, CloseHandle, GetLastError, HWND, LPARAM, POINT};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, VIRTUAL_KEY, VK_BACK, VK_LMENU, VK_UP,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetAncestor, GetClassNameW, GetDlgCtrlID, GetForegroundWindow,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsWindow, SetForegroundWindow,
    GA_ROOT, SW_SHOWNORMAL,
};

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn hwnd_to_usize(h: HWND) -> usize {
    h.0 as usize
}

pub fn usize_to_hwnd(v: usize) -> HWND {
    HWND(v as *mut core::ffi::c_void)
}

pub fn is_window_valid(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    unsafe { IsWindow(hwnd).as_bool() }
}

pub fn root_window_of(hwnd: HWND) -> HWND {
    if hwnd.0.is_null() {
        return HWND::default();
    }
    unsafe { GetAncestor(hwnd, GA_ROOT) }
}

pub fn root_window_at(pt: POINT) -> HWND {
    unsafe {
        let w = windows::Win32::UI::WindowsAndMessaging::WindowFromPoint(pt);
        if w.0.is_null() {
            HWND::default()
        } else {
            GetAncestor(w, GA_ROOT)
        }
    }
}

pub fn get_class_name(hwnd: HWND) -> String {
    if hwnd.0.is_null() {
        return String::new();
    }
    let mut buf = [0u16; 256];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

pub fn get_dialog_address(root: HWND) -> Option<String> {
    struct SearchState {
        found: Option<String>,
    }
    unsafe extern "system" fn enum_child_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = &mut *(lparam.0 as *mut SearchState);
        if GetDlgCtrlID(hwnd) == 1001 && get_class_name(hwnd) == "ToolbarWindow32" {
            let txt = get_window_text(hwnd);
            if !txt.is_empty() {
                state.found = Some(txt);
                return BOOL(0);
            }
        }
        BOOL(1)
    }

    let mut state = SearchState { found: None };
    unsafe {
        let _ = EnumChildWindows(root, Some(enum_child_cb), LPARAM(&mut state as *mut _ as isize));
    }
    state.found
}

pub fn get_window_text(hwnd: HWND) -> String {
    if hwnd.0.is_null() {
        return String::new();
    }
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 2];
    let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..copied as usize])
}

pub fn get_process_exe_name(hwnd: HWND) -> String {
    if hwnd.0.is_null() {
        return String::new();
    }
    let mut pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 {
        return String::new();
    }
    let Ok(proc) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return String::new();
    };
    let mut buf = [0u16; 512];
    let mut size = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(proc, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut size) };
    unsafe {
        let _ = CloseHandle(proc);
    }
    if ok.is_err() || size == 0 {
        return String::new();
    }
    let full = String::from_utf16_lossy(&buf[..size as usize]);
    Path::new(&full)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

pub fn ensure_foreground(root: HWND) {
    let fg = unsafe { GetForegroundWindow() };
    let fg_root = root_window_of(fg);
    if fg_root != root {
        unsafe {
            let _ = SetForegroundWindow(root);
        }
    }
}

fn key_input(vk: VIRTUAL_KEY, extended: bool, key_up: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut flags = windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS(0);
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

pub fn send_alt_up(root: HWND) -> (u32, usize, u32) {
    ensure_foreground(root);
    let inputs = [
        key_input(VK_LMENU, false, false),
        key_input(VK_UP, true, false),
        key_input(VK_UP, true, true),
        key_input(VK_LMENU, false, true),
    ];
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    let err = if sent as usize == inputs.len() {
        0
    } else {
        unsafe { GetLastError().0 }
    };
    (sent, inputs.len(), err)
}

pub fn send_backspace(root: HWND) {
    ensure_foreground(root);
    let inputs = [
        key_input(VK_BACK, false, false),
        key_input(VK_BACK, false, true),
    ];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

pub fn shell_open(target: &str) {
    let wide = to_wide(target);
    let open = to_wide("open");
    unsafe {
        ShellExecuteW(
            HWND::default(),
            PCWSTR(open.as_ptr()),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

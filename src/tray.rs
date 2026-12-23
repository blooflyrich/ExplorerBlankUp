use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

const CREATE_NO_WINDOW: u32 = 0x08000000;
const TASK_NAME: &str = "ExplorerBlankUp";

use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    IShellLinkW, SHGetStockIconInfo, ShellLink, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP,
    NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, SHGSI_ICON, SHGSI_SMALLICON,
    SHSTOCKICONINFO, SIID_FOLDEROPEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CheckMenuItem, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos,
    LoadIconW, RegisterWindowMessageW, SetForegroundWindow, TrackPopupMenu, HICON, IDI_APPLICATION,
    MF_BYCOMMAND, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, TPM_BOTTOMALIGN,
    TPM_RIGHTBUTTON, WM_APP, WM_NULL,
};

use crate::updater;
use crate::winutil::to_wide;

pub const WM_APP_TRAY: u32 = WM_APP + 1;

pub const IDM_TOGGLE_ENABLED: usize = 1001;
pub const IDM_RELOAD_CONFIG: usize = 1002;
pub const IDM_OPEN_LOG: usize = 1003;
pub const IDM_OPEN_CONFIG: usize = 1004;
pub const IDM_OPEN_FOLDER: usize = 1005;
pub const IDM_TOGGLE_AUTOSTART: usize = 1006;
pub const IDM_EXIT: usize = 1007;
pub const IDM_CHECK_UPDATE: usize = 1008;

pub struct TrayIcon {
    hwnd: HWND,
    hicon: HICON,
    owns_icon: bool,
    pub taskbar_created_msg: u32,
}

impl TrayIcon {
    pub fn new(hwnd: HWND, enabled: bool) -> Self {
        let (hicon, owns_icon) = load_tray_icon();
        let taskbar_msg_name = to_wide("TaskbarCreated");
        let taskbar_created_msg = unsafe { RegisterWindowMessageW(PCWSTR(taskbar_msg_name.as_ptr())) };

        let tray = Self {
            hwnd,
            hicon,
            owns_icon,
            taskbar_created_msg,
        };
        tray.add(enabled);
        tray
    }

    pub fn add(&self, enabled: bool) {
        let mut nid = self.base_nid();
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_APP_TRAY;
        nid.hIcon = self.hicon;
        set_tip(&mut nid, enabled);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        }
    }

    pub fn update_tip(&self, enabled: bool) {
        let mut nid = self.base_nid();
        nid.uFlags = NIF_TIP;
        set_tip(&mut nid, enabled);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    pub fn show_menu(&self, enabled: bool) {
        let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
            return;
        };

        let autostart = is_autostart_enabled();
        unsafe {
            let _ = AppendMenuW(menu, MF_STRING, IDM_TOGGLE_ENABLED, PCWSTR(to_wide("启用").as_ptr()));
            let _ = CheckMenuItem(
                menu,
                IDM_TOGGLE_ENABLED as u32,
                MF_BYCOMMAND.0 | if enabled { MF_CHECKED.0 } else { MF_UNCHECKED.0 },
            );

            let _ = AppendMenuW(
                menu,
                MF_STRING,
                IDM_TOGGLE_AUTOSTART,
                PCWSTR(to_wide("开机自启").as_ptr()),
            );
            let _ = CheckMenuItem(
                menu,
                IDM_TOGGLE_AUTOSTART as u32,
                MF_BYCOMMAND.0 | if autostart { MF_CHECKED.0 } else { MF_UNCHECKED.0 },
            );

            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                IDM_RELOAD_CONFIG,
                PCWSTR(to_wide("重载配置").as_ptr()),
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                IDM_OPEN_CONFIG,
                PCWSTR(to_wide("打开配置文件").as_ptr()),
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                IDM_OPEN_LOG,
                PCWSTR(to_wide("查看日志").as_ptr()),
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                IDM_OPEN_FOLDER,
                PCWSTR(to_wide("打开所在文件夹").as_ptr()),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let busy = updater::is_busy();
            let update_label = if busy {
                format!("正在检查/更新… (v{})", updater::CURRENT_VERSION)
            } else {
                format!("检查更新 (v{})", updater::CURRENT_VERSION)
            };
            let update_flags = if busy { MF_STRING | MF_GRAYED } else { MF_STRING };
            let _ = AppendMenuW(
                menu,
                update_flags,
                IDM_CHECK_UPDATE,
                PCWSTR(to_wide(&update_label).as_ptr()),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, IDM_EXIT, PCWSTR(to_wide("退出").as_ptr()));

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
                pt.x,
                pt.y,
                0,
                self.hwnd,
                None,
            );
            let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                self.hwnd,
                WM_NULL,
                windows::Win32::Foundation::WPARAM(0),
                windows::Win32::Foundation::LPARAM(0),
            );
            let _ = DestroyMenu(menu);
        }
    }

    fn base_nid(&self) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW::default();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = self.hwnd;
        nid.uID = 1;
        nid
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        let nid = self.base_nid();
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            if self.owns_icon && !self.hicon.0.is_null() {
                let _ = DestroyIcon(self.hicon);
            }
        }
    }
}

fn set_tip(nid: &mut NOTIFYICONDATAW, enabled: bool) {
    let tip = if enabled {
        "双击空白返回上级（已启用）"
    } else {
        "双击空白返回上级（已暂停）"
    };
    let wide: Vec<u16> = tip.encode_utf16().collect();
    let max = nid.szTip.len().saturating_sub(1);
    let len = wide.len().min(max);
    nid.szTip[..len].copy_from_slice(&wide[..len]);
    nid.szTip[len] = 0;
}

fn load_tray_icon() -> (HICON, bool) {
    let mut sii = SHSTOCKICONINFO {
        cbSize: std::mem::size_of::<SHSTOCKICONINFO>() as u32,
        ..Default::default()
    };
    if unsafe { SHGetStockIconInfo(SIID_FOLDEROPEN, SHGSI_ICON | SHGSI_SMALLICON, &mut sii) }.is_ok()
        && !sii.hIcon.0.is_null()
    {
        return (sii.hIcon, true);
    }
    let fallback = unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default();
    (fallback, false)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn startup_lnk_path() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(
        PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("Startup")
            .join("双击空白返回上级.lnk"),
    )
}

pub fn is_autostart_enabled() -> bool {
    let task_ok = Command::new("schtasks")
        .args(["/Query", "/TN", TASK_NAME])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if task_ok {
        return true;
    }
    startup_lnk_path().map(|p| p.exists()).unwrap_or(false)
}

pub fn set_autostart(enable: bool) -> bool {
    if !enable {
        let _ = Command::new("schtasks")
            .args(["/Delete", "/TN", TASK_NAME, "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        if let Some(lnk) = startup_lnk_path() {
            let _ = std::fs::remove_file(lnk);
        }
        return true;
    }

    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe_str = exe.to_string_lossy();
    let dir_str = exe
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n\
<Task version=\"1.3\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\r\n\
  <Triggers><LogonTrigger><Enabled>true</Enabled></LogonTrigger></Triggers>\r\n\
  <Principals><Principal id=\"Author\"><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>\r\n\
  <Settings>\r\n\
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\r\n\
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\r\n\
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\r\n\
    <AllowHardTerminate>false</AllowHardTerminate>\r\n\
    <StartWhenAvailable>true</StartWhenAvailable>\r\n\
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\r\n\
    <Enabled>true</Enabled>\r\n\
  </Settings>\r\n\
  <Actions Context=\"Author\">\r\n\
    <Exec>\r\n\
      <Command>{}</Command>\r\n\
      <WorkingDirectory>{}</WorkingDirectory>\r\n\
    </Exec>\r\n\
  </Actions>\r\n\
</Task>\r\n",
        xml_escape(&exe_str),
        xml_escape(&dir_str)
    );

    let xml_path = std::env::temp_dir().join("ExplorerBlankUp-task.xml");
    let mut utf16_bytes = Vec::with_capacity(2 + xml.len() * 2);
    utf16_bytes.extend_from_slice(&[0xFF, 0xFE]); // UTF-16 LE BOM for schtasks /XML
    for u in xml.encode_utf16() {
        utf16_bytes.extend_from_slice(&u.to_le_bytes());
    }
    let task_created = if std::fs::write(&xml_path, &utf16_bytes).is_ok() {
        let ok = Command::new("schtasks")
            .args([
                "/Create",
                "/TN",
                TASK_NAME,
                "/XML",
                &xml_path.to_string_lossy(),
                "/F",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        let _ = std::fs::remove_file(&xml_path);
        ok
    } else {
        false
    };

    if task_created {
        if let Some(lnk) = startup_lnk_path() {
            let _ = std::fs::remove_file(lnk);
        }
        return true;
    }

    // 非管理员权限时退回启动文件夹快捷方式
    let Some(lnk_path) = startup_lnk_path() else {
        return false;
    };
    let dir = exe.parent().map(|p| p.to_path_buf()).unwrap_or_default();

    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let com_ok = hr.is_ok();
    let res = (|| -> windows::core::Result<()> {
        let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)? };
        let exe_w = to_wide(&exe.to_string_lossy());
        let dir_w = to_wide(&dir.to_string_lossy());
        let desc_w = to_wide("双击空白返回上级");
        unsafe {
            link.SetPath(PCWSTR(exe_w.as_ptr()))?;
            link.SetWorkingDirectory(PCWSTR(dir_w.as_ptr()))?;
            link.SetDescription(PCWSTR(desc_w.as_ptr()))?;
        }
        let pf: IPersistFile = link.cast()?;
        let lnk_w = to_wide(&lnk_path.to_string_lossy());
        unsafe { pf.Save(PCWSTR(lnk_w.as_ptr()), true)? };
        Ok(())
    })();

    if com_ok {
        unsafe { CoUninitialize() };
    }
    res.is_ok()
}

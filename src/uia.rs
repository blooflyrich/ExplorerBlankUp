use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use windows::core::{BSTR, VARIANT};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern,
    IUIAutomationTreeWalker, TreeScope_Descendants, UIA_AutomationIdPropertyId,
    UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId, UIA_ClassNamePropertyId,
    UIA_ComboBoxControlTypeId, UIA_CONTROLTYPE_ID, UIA_ControlTypePropertyId,
    UIA_DataGridControlTypeId, UIA_DataItemControlTypeId, UIA_EditControlTypeId,
    UIA_GroupControlTypeId, UIA_HeaderControlTypeId, UIA_HeaderItemControlTypeId,
    UIA_HyperlinkControlTypeId, UIA_InvokePatternId, UIA_ListControlTypeId,
    UIA_ListItemControlTypeId, UIA_MenuBarControlTypeId, UIA_MenuItemControlTypeId,
    UIA_RadioButtonControlTypeId, UIA_ScrollBarControlTypeId, UIA_SliderControlTypeId,
    UIA_SpinnerControlTypeId, UIA_SplitButtonControlTypeId, UIA_StatusBarControlTypeId,
    UIA_TabControlTypeId, UIA_TabItemControlTypeId, UIA_TextControlTypeId,
    UIA_ThumbControlTypeId, UIA_TitleBarControlTypeId, UIA_ToolBarControlTypeId,
    UIA_TreeControlTypeId, UIA_TreeItemControlTypeId, UIA_WindowControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::config::Config;
use crate::winutil::{self, hwnd_to_usize, usize_to_hwnd};

pub const WM_APP_VERDICT: u32 = WM_APP + 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Explorer,
    FileDialog,
    Archive7Zip,
    ArchiveHaoZip,
    ArchiveWinRar,
    ArchiveBandizip,
}

impl TargetKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            TargetKind::Explorer => "Explorer",
            TargetKind::FileDialog => "FileDialog",
            TargetKind::Archive7Zip => "7-Zip",
            TargetKind::ArchiveHaoZip => "HaoZip",
            TargetKind::ArchiveWinRar => "WinRAR",
            TargetKind::ArchiveBandizip => "Bandizip",
        }
    }
}

pub fn classify_window(root: HWND, cfg: &Config) -> Option<TargetKind> {
    let cls = winutil::get_class_name(root);
    if cls == "CabinetWClass" || cls == "ExploreWClass" {
        return if cfg.support_explorer {
            Some(TargetKind::Explorer)
        } else {
            None
        };
    }
    if cls == "#32770" {
        return if cfg.support_file_dialog {
            Some(TargetKind::FileDialog)
        } else {
            None
        };
    }
    if cfg.support_archive_managers {
        let exe = winutil::get_process_exe_name(root);
        if exe == "7zfm.exe" {
            return Some(TargetKind::Archive7Zip);
        }
        if exe == "winrar.exe" {
            return Some(TargetKind::ArchiveWinRar);
        }
        if exe == "bandizip.exe" || exe == "bz.exe" {
            return Some(TargetKind::ArchiveBandizip);
        }
        if exe.contains("haozip") || exe.contains("好压") {
            return Some(TargetKind::ArchiveHaoZip);
        }
    }
    None
}

#[derive(Debug, Clone)]
pub enum Verdict {
    Blank { kind: TargetKind },
    Item,
    Unknown(String),
}

#[derive(Debug, Clone)]
pub struct VerdictMsg {
    pub seq: u64,
    pub verdict: Verdict,
}

pub enum WorkerCmd {
    Evaluate {
        seq: u64,
        pt: POINT,
        expected_root: usize,
        kind: TargetKind,
    },
    ExecuteDialogUp {
        root: usize,
        kind: TargetKind,
    },
    Shutdown,
}

pub struct UiaWorker {
    tx: Sender<WorkerCmd>,
    verdict_rx: Receiver<VerdictMsg>,
    handle: Option<thread::JoinHandle<()>>,
}

impl UiaWorker {
    pub fn start(notify_hwnd: HWND) -> Self {
        let notify_raw = hwnd_to_usize(notify_hwnd);
        let (tx, rx) = mpsc::channel::<WorkerCmd>();
        let (vtx, vrx) = mpsc::channel::<VerdictMsg>();

        let handle = thread::spawn(move || {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let com_ok = hr.is_ok();
            let uia: Option<IUIAutomation> = if com_ok {
                unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok() }
            } else {
                None
            };
            let walker: Option<IUIAutomationTreeWalker> =
                uia.as_ref().and_then(|u| unsafe { u.ControlViewWalker().ok() });

            while let Ok(cmd) = rx.recv() {
                match cmd {
                    WorkerCmd::Shutdown => break,
                    WorkerCmd::Evaluate {
                        seq,
                        pt,
                        expected_root,
                        kind,
                    } => {
                        let verdict = match (&uia, &walker) {
                            (Some(u), Some(w)) => {
                                evaluate_hit(u, w, pt, usize_to_hwnd(expected_root), kind)
                            }
                            _ => Verdict::Unknown("uia-init-failed".to_string()),
                        };
                        let _ = vtx.send(VerdictMsg { seq, verdict });
                        let target_hwnd = usize_to_hwnd(notify_raw);
                        if winutil::is_window_valid(target_hwnd) {
                            unsafe {
                                let _ = PostMessageW(
                                    target_hwnd,
                                    WM_APP_VERDICT,
                                    windows::Win32::Foundation::WPARAM(seq as usize),
                                    windows::Win32::Foundation::LPARAM(0),
                                );
                            }
                        }
                    }
                    WorkerCmd::ExecuteDialogUp { root, kind } => {
                        if let Some(u) = &uia {
                            let root_hwnd = usize_to_hwnd(root);
                            execute_up_via_uia(u, root_hwnd, kind);
                        }
                    }
                }
            }

            drop(walker);
            drop(uia);
            if com_ok {
                unsafe { CoUninitialize() };
            }
        });

        Self {
            tx,
            verdict_rx: vrx,
            handle: Some(handle),
        }
    }

    pub fn ask(&self, seq: u64, pt: POINT, expected_root: HWND, kind: TargetKind) {
        let _ = self.tx.send(WorkerCmd::Evaluate {
            seq,
            pt,
            expected_root: hwnd_to_usize(expected_root),
            kind,
        });
    }

    pub fn execute_uia_up(&self, root: HWND, kind: TargetKind) {
        let _ = self.tx.send(WorkerCmd::ExecuteDialogUp {
            root: hwnd_to_usize(root),
            kind,
        });
    }

    pub fn try_recv_verdict(&self) -> Option<VerdictMsg> {
        self.verdict_rx.try_recv().ok()
    }

    pub fn shutdown(&mut self) {
        let _ = self.tx.send(WorkerCmd::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn is_item_control(ct: UIA_CONTROLTYPE_ID) -> bool {
    ct == UIA_ListItemControlTypeId
        || ct == UIA_TreeItemControlTypeId
        || ct == UIA_DataItemControlTypeId
        || ct == UIA_HeaderItemControlTypeId
        || ct == UIA_HeaderControlTypeId
        || ct == UIA_EditControlTypeId
        || ct == UIA_ButtonControlTypeId
        || ct == UIA_HyperlinkControlTypeId
        || ct == UIA_SplitButtonControlTypeId
        || ct == UIA_TabItemControlTypeId
        || ct == UIA_MenuItemControlTypeId
        || ct == UIA_CheckBoxControlTypeId
        || ct == UIA_RadioButtonControlTypeId
        || ct == UIA_ComboBoxControlTypeId
        || ct == UIA_SliderControlTypeId
        || ct == UIA_SpinnerControlTypeId
        || ct == UIA_ScrollBarControlTypeId
        || ct == UIA_ThumbControlTypeId
}

fn is_chrome_control(ct: UIA_CONTROLTYPE_ID) -> bool {
    ct == UIA_TreeControlTypeId
        || ct == UIA_ToolBarControlTypeId
        || ct == UIA_StatusBarControlTypeId
        || ct == UIA_MenuBarControlTypeId
        || ct == UIA_TitleBarControlTypeId
        || ct == UIA_TabControlTypeId
}

fn rect_contains(r: &RECT, pt: POINT) -> bool {
    pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom
}

fn bstr_to_string(b: windows::core::Result<BSTR>) -> String {
    b.map(|s| s.to_string()).unwrap_or_default()
}

pub fn evaluate_hit(
    uia: &IUIAutomation,
    walker: &IUIAutomationTreeWalker,
    pt: POINT,
    expected_root: HWND,
    kind: TargetKind,
) -> Verdict {
    let actual_root = winutil::root_window_at(pt);
    if actual_root.0.is_null() {
        return Verdict::Unknown("no-window".to_string());
    }
    if !expected_root.0.is_null() && actual_root != expected_root {
        return Verdict::Unknown("other-window".to_string());
    }

    let mut hit: Option<IUIAutomationElement> = None;
    for attempt in 0..2 {
        if let Ok(el) = unsafe { uia.ElementFromPoint(pt) } {
            hit = Some(el);
            break;
        }
        if attempt == 0 {
            thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    let Some(start_el) = hit else {
        return Verdict::Unknown("uia-from-point".to_string());
    };

    let start_ct = unsafe { start_el.CurrentControlType() }.unwrap_or(UIA_CONTROLTYPE_ID(0));
    let mut list_el: Option<IUIAutomationElement> = None;
    let mut cur: Option<IUIAutomationElement> = Some(start_el);
    let mut saw_group_before_list = false;

    for depth in 0..18 {
        let Some(el) = cur else {
            break;
        };
        let Ok(ct) = (unsafe { el.CurrentControlType() }) else {
            break;
        };

        if ct == UIA_WindowControlTypeId {
            break;
        }
        if is_item_control(ct) {
            return Verdict::Item;
        }
        if list_el.is_none() && is_chrome_control(ct) {
            return Verdict::Unknown("in-chrome".to_string());
        }
        if ct == UIA_GroupControlTypeId && list_el.is_none() {
            let gcls = bstr_to_string(unsafe { el.CurrentClassName() });
            // 分组标题栏（如“今天/上周”）点击会折叠/展开分组，不能触发返回上级
            if gcls == "UIGroupHeader" || (depth > 0 && start_ct == UIA_TextControlTypeId) {
                return Verdict::Item;
            }
            saw_group_before_list = true;
        }
        if (ct == UIA_ListControlTypeId || ct == UIA_DataGridControlTypeId) && list_el.is_none() {
            let lcls = bstr_to_string(unsafe { el.CurrentClassName() });
            if !is_valid_file_list_class(kind, &lcls) {
                return Verdict::Unknown(format!("non-file-list-{}", lcls));
            }
            list_el = Some(el.clone());
            break;
        }

        cur = unsafe { walker.GetParentElement(&el).ok() };
    }

    let Some(list) = list_el else {
        return Verdict::Unknown("not-in-list".to_string());
    };

    // 如果分组视图中点击在分组头部顶部区域（即使底层报告为 Group），再通过子元素特征做额外保险：
    // 只要 List 本身包含点即可；若点击在空白区，这里正常通过。
    let _ = saw_group_before_list;

    let Ok(rect) = (unsafe { list.CurrentBoundingRectangle() }) else {
        return Verdict::Unknown("rect".to_string());
    };
    if (rect.right - rect.left) < 80 || (rect.bottom - rect.top) < 60 || !rect_contains(&rect, pt)
    {
        return Verdict::Unknown("outside-list".to_string());
    }

    // 对于文件对话框，提前确认存在可用的“向上”按钮，避免非文件型 #32770 对话框误触发
    if kind == TargetKind::FileDialog && find_up_button(uia, expected_root, kind).is_none() {
        return Verdict::Unknown("dialog-no-up-button".to_string());
    }

    Verdict::Blank { kind }
}

fn is_valid_file_list_class(kind: TargetKind, cls: &str) -> bool {
    match kind {
        // Explorer / 系统文件对话框里，顶部标签栏等也会上报为 ListView，这里严格限定为项目视图
        TargetKind::Explorer | TargetKind::FileDialog => {
            cls == "UIItemsView" || cls == "SysListView32"
        }
        TargetKind::Archive7Zip
        | TargetKind::ArchiveHaoZip
        | TargetKind::ArchiveWinRar
        | TargetKind::ArchiveBandizip => cls == "SysListView32" || cls.contains("List"),
    }
}

fn find_up_button(
    uia: &IUIAutomation,
    root: HWND,
    kind: TargetKind,
) -> Option<IUIAutomationElement> {
    let root_el = unsafe { uia.ElementFromHandle(root).ok()? };
    let cond_btn = unsafe {
        uia.CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_ButtonControlTypeId.0),
        )
        .ok()?
    };

    // 0. Windows 11/10 资源管理器：优先按 AutomationId="upButton" 精确定位（与系统语言无关）
    if kind == TargetKind::Explorer {
        if let Ok(up_cond) = unsafe {
            uia.CreatePropertyCondition(
                UIA_AutomationIdPropertyId,
                &VARIANT::from(BSTR::from("upButton")),
            )
        } {
            if let Ok(btn) = unsafe { root_el.FindFirst(TreeScope_Descendants, &up_cond) } {
                let enabled = unsafe {
                    btn.CurrentIsEnabled()
                        .map(|b| b.as_bool())
                        .unwrap_or(false)
                };
                if enabled {
                    return Some(btn);
                }
                // upButton 存在但禁用（例如已在顶层），直接返回 None
                return None;
            }
        }
    }

    // 1. 系统现代文件对话框优先按 UpBand 容器精确定位（与系统语言无关）
    if kind == TargetKind::FileDialog {
        if let Ok(upband_cond) = unsafe {
            uia.CreatePropertyCondition(
                UIA_ClassNamePropertyId,
                &VARIANT::from(BSTR::from("UpBand")),
            )
        } {
            if let Ok(upband) = unsafe { root_el.FindFirst(TreeScope_Descendants, &upband_cond) } {
                if let Ok(btn) = unsafe { upband.FindFirst(TreeScope_Descendants, &cond_btn) } {
                    let enabled = unsafe {
                        btn.CurrentIsEnabled()
                            .map(|b| b.as_bool())
                            .unwrap_or(false)
                    };
                    if enabled {
                        return Some(btn);
                    }
                    // UpBand 存在但禁用（例如已在“此电脑”顶层），直接返回 None，不退回乱找其他按钮
                    return None;
                }
            }
        }
    }

    // 2. 7-Zip 文件管理器：地址栏旁的 Toolbar (AutomationId="1002") 中的向上按钮
    if kind == TargetKind::Archive7Zip {
        if let Ok(tb_cond) = unsafe {
            uia.CreatePropertyCondition(
                UIA_AutomationIdPropertyId,
                &VARIANT::from(BSTR::from("1002")),
            )
        } {
            if let Ok(tb) = unsafe { root_el.FindFirst(TreeScope_Descendants, &tb_cond) } {
                if let Ok(btn) = unsafe { tb.FindFirst(TreeScope_Descendants, &cond_btn) } {
                    let enabled = unsafe {
                        btn.CurrentIsEnabled()
                            .map(|b| b.as_bool())
                            .unwrap_or(false)
                    };
                    if enabled {
                        return Some(btn);
                    }
                    return None;
                }
            }
        }
    }

    // 3. 经典对话框或其余压缩软件：按按钮名称/AutomationId 匹配
    let arr = unsafe { root_el.FindAll(TreeScope_Descendants, &cond_btn).ok()? };
    let count = unsafe { arr.Length().unwrap_or(0) };

    for i in 0..count {
        let Ok(btn) = (unsafe { arr.GetElement(i) }) else {
            continue;
        };
        let enabled = unsafe { btn.CurrentIsEnabled().map(|b| b.as_bool()).unwrap_or(false) };
        if !enabled {
            continue;
        }
        let name = bstr_to_string(unsafe { btn.CurrentName() });
        let auto_id = bstr_to_string(unsafe { btn.CurrentAutomationId() });

        if is_up_button_match(kind, &name, &auto_id) {
            return Some(btn);
        }
    }
    None
}

fn is_up_button_match(kind: TargetKind, name: &str, auto_id: &str) -> bool {
    let n = name.trim();
    let nl = n.to_ascii_lowercase();

    match kind {
        TargetKind::FileDialog => {
            // 排除“后退/前进/关闭/取消/打开/保存”等按钮
            if n.contains("后退")
                || n.contains("前进")
                || nl.starts_with("back")
                || nl.starts_with("forward")
            {
                return false;
            }
            // Win10/11 现代 Common Item Dialog（中文/英文）及经典对话框
            n.starts_with("上移到")
                || n.starts_with("上一级")
                || n.starts_with("向上")
                || n.contains("转到上一级")
                || n.contains("返回上一级")
                || nl.starts_with("up to ")
                || nl == "up"
                || nl.contains("up one level")
                || auto_id == "UpButton"
        }
        TargetKind::Archive7Zip
        | TargetKind::ArchiveHaoZip
        | TargetKind::ArchiveWinRar
        | TargetKind::ArchiveBandizip => {
            n == "向上"
                || n == "上一级"
                || n.contains("上级文件夹")
                || n.contains("上一级目录")
                || n.contains("向上一级")
                || nl == "up"
                || nl.contains("up one level")
                || nl.contains("parent folder")
        }
        TargetKind::Explorer => {
            if n.contains("后退")
                || n.contains("前进")
                || nl.starts_with("back")
                || nl.starts_with("forward")
            {
                return false;
            }
            n.starts_with("上移到")
                || n.starts_with("上一级")
                || n.starts_with("向上")
                || nl.starts_with("up to ")
                || nl == "up"
                || nl.contains("up one level")
                || auto_id == "upButton"
                || auto_id == "UpButton"
        }
    }
}

pub fn execute_up_via_uia(uia: &IUIAutomation, root: HWND, kind: TargetKind) {
    if !winutil::is_window_valid(root) {
        return;
    }
    if let Some(btn) = find_up_button(uia, root, kind) {
        if let Ok(invoke) =
            unsafe { btn.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) }
        {
            if unsafe { invoke.Invoke() }.is_ok() {
                if kind == TargetKind::Explorer {
                    crate::logger::log_line("Explorer 已通过 UIA upButton.Invoke 返回上一级");
                }
                return;
            }
        }
    }

    // 对话框找不到可用向上按钮时安全跳过（不乱发按键）；
    // Explorer 找不到按钮或 Invoke 失败时回退到 Alt+Up，并记录 SendInput 返回值；
    // 压缩软件白名单兜底：确认当前窗口就是对应压缩软件后再发 Backspace
    match kind {
        TargetKind::Explorer => {
            let (sent, expected, err) = winutil::send_alt_up(root);
            crate::logger::log_line(&format!(
                "Explorer 回退 Alt+Up sent={}/{} err={}",
                sent, expected, err
            ));
        }
        TargetKind::Archive7Zip
        | TargetKind::ArchiveHaoZip
        | TargetKind::ArchiveWinRar
        | TargetKind::ArchiveBandizip => {
            winutil::send_backspace(root);
        }
        TargetKind::FileDialog => {}
    }
}

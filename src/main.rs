#![windows_subsystem = "windows"]

use explorer_blank_up::{config, logger, tray, uia, updater, winutil};

use std::cell::RefCell;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetMessageW, GetSystemMetrics, KillTimer, MessageBoxW, PostQuitMessage, RegisterClassExW,
    SetTimer, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, HHOOK, IDYES,
    LLMHF_INJECTED, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MB_YESNO, MSG, MSLLHOOKSTRUCT,
    SM_CXDOUBLECLK, SM_CYDOUBLECLK, WH_MOUSE_LL, WM_COMMAND, WM_DESTROY, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_RBUTTONUP, WM_TIMER, WNDCLASSEXW,
};

use config::Config;
use tray::{
    TrayIcon, IDM_CHECK_UPDATE, IDM_EXIT, IDM_OPEN_CONFIG, IDM_OPEN_FOLDER, IDM_OPEN_LOG,
    IDM_RELOAD_CONFIG, IDM_TOGGLE_AUTOSTART, IDM_TOGGLE_ENABLED, WM_APP_TRAY,
};
use uia::{TargetKind, UiaWorker, Verdict, WM_APP_VERDICT};
use updater::{UpdateEvent, WM_APP_UPDATE_RESULT};
use winutil::{
    get_dialog_address, get_window_text, is_window_valid, root_window_at, shell_open, to_wide,
};

const TIMER_SETTLE_ID: usize = 1;
const TIMER_ASK_TIMEOUT_ID: usize = 2;
const ASK_TIMEOUT_MS: u32 = 1200;

struct AppState {
    cfg: Config,
    enabled: bool,
    hwnd: HWND,
    hook: HHOOK,
    tray: Option<TrayIcon>,
    worker: Option<UiaWorker>,

    // 上次已知窗口分类缓存，避免同窗口连续点击重复查询进程名
    cached_root: HWND,
    cached_kind: Option<TargetKind>,

    // 候选第一下点击
    has_cand: bool,
    cand_tick: u64,
    cand_pt: POINT,
    cand_root: HWND,
    cand_seq: u64,
    cand_verdict: Option<Verdict>,
    cand_location: String,

    // 第二次按下到抬起的在途手势
    pending: bool,
    pend_pt: POINT,
    pend_root: HWND,
    pend_kind: Option<TargetKind>,
    pend_location: String,
    up_ok: bool,
    up_tick: u64,
    suppress_till: u64,

    // UIA 判定与延迟执行锁定
    ask_seq: u64,
    ask_seq_sent: u64,
    verdict: Option<Verdict>,
    act_scheduled: bool,
    act_root: HWND,
    act_kind: Option<TargetKind>,
    act_location: String,
}

fn location_key(root: HWND, kind: TargetKind) -> String {
    if kind == TargetKind::FileDialog {
        if let Some(addr) = get_dialog_address(root) {
            return addr;
        }
    }
    get_window_text(root)
}

impl AppState {
    fn new(cfg: Config) -> Self {
        Self {
            cfg,
            enabled: true,
            hwnd: HWND::default(),
            hook: HHOOK::default(),
            tray: None,
            worker: None,
            cached_root: HWND::default(),
            cached_kind: None,
            has_cand: false,
            cand_tick: 0,
            cand_pt: POINT::default(),
            cand_root: HWND::default(),
            cand_seq: 0,
            cand_verdict: None,
            cand_location: String::new(),
            pending: false,
            pend_pt: POINT::default(),
            pend_root: HWND::default(),
            pend_kind: None,
            pend_location: String::new(),
            up_ok: false,
            up_tick: 0,
            suppress_till: 0,
            ask_seq: 0,
            ask_seq_sent: 0,
            verdict: None,
            act_scheduled: false,
            act_root: HWND::default(),
            act_kind: None,
            act_location: String::new(),
        }
    }

    fn classify_cached(&mut self, root: HWND) -> Option<TargetKind> {
        if root == self.cached_root {
            return self.cached_kind;
        }
        let kind = uia::classify_window(root, &self.cfg);
        self.cached_root = root;
        self.cached_kind = kind;
        kind
    }

    fn on_lbutton_down(&mut self, pt: POINT) {
        let now = unsafe { GetTickCount64() };
        if !self.enabled || now < self.suppress_till {
            self.has_cand = false;
            return;
        }

        let root = root_window_at(pt);
        if root.0.is_null() {
            self.has_cand = false;
            return;
        }
        let Some(kind) = self.classify_cached(root) else {
            self.has_cand = false;
            return;
        };

        if self.has_cand && root == self.cand_root {
            let max_dt = if self.cfg.double_click_ms > 0 {
                self.cfg.double_click_ms as u64
            } else {
                unsafe { GetDoubleClickTime() as u64 }
            };
            let half_x = unsafe { GetSystemMetrics(SM_CXDOUBLECLK) } / 2;
            let half_y = unsafe { GetSystemMetrics(SM_CYDOUBLECLK) } / 2;

            if now.saturating_sub(self.cand_tick) <= max_dt
                && (pt.x - self.cand_pt.x).abs() <= half_x
                && (pt.y - self.cand_pt.y).abs() <= half_y
            {
                self.has_cand = false;

                // 如果第一下预检已确认命中项/非空白，则本次必然是在双击文件/文件夹，直接放弃
                if let Some(cv) = &self.cand_verdict {
                    if !matches!(cv, Verdict::Blank { .. }) {
                        return;
                    }
                }

                let cur_loc = location_key(root, kind);
                if cur_loc != self.cand_location {
                    return;
                }

                self.pending = true;
                self.pend_pt = pt;
                self.pend_root = root;
                self.pend_kind = Some(kind);
                self.pend_location = cur_loc;
                self.up_ok = false;
                self.verdict = None;
                self.act_scheduled = false;

                self.ask_seq = self.ask_seq.wrapping_add(1);
                self.ask_seq_sent = self.ask_seq;
                if let Some(worker) = &self.worker {
                    worker.ask(self.ask_seq_sent, pt, root, kind);
                    unsafe {
                        let _ = SetTimer(self.hwnd, TIMER_ASK_TIMEOUT_ID, ASK_TIMEOUT_MS, None);
                    }
                }
                return;
            }
        }

        self.has_cand = true;
        self.cand_tick = now;
        self.cand_pt = pt;
        self.cand_root = root;
        self.cand_verdict = None;
        self.cand_location = location_key(root, kind);
        self.ask_seq = self.ask_seq.wrapping_add(1);
        self.cand_seq = self.ask_seq;
        if let Some(worker) = &self.worker {
            worker.ask(self.cand_seq, pt, root, kind);
        }
    }

    fn on_lbutton_up(&mut self, pt: POINT) {
        if !self.pending {
            if self.has_cand
                && ((pt.x - self.cand_pt.x).abs() > self.cfg.drag_px
                    || (pt.y - self.cand_pt.y).abs() > self.cfg.drag_px)
            {
                self.has_cand = false;
                self.cand_seq = 0;
                self.cand_verdict = None;
            }
            return;
        }
        self.pending = false;

        if (pt.x - self.pend_pt.x).abs() > self.cfg.drag_px
            || (pt.y - self.pend_pt.y).abs() > self.cfg.drag_px
        {
            self.has_cand = false;
            self.up_ok = false;
            return;
        }

        self.has_cand = false;
        self.up_ok = true;
        self.up_tick = unsafe { GetTickCount64() };
        self.suppress_till = self.up_tick + self.cfg.cooldown_ms as u64;
        self.maybe_act();
    }

    fn on_verdict_ready(&mut self) {
        let mut latest_second = None;
        if let Some(worker) = &self.worker {
            while let Some(msg) = worker.try_recv_verdict() {
                if msg.seq == self.cand_seq {
                    self.cand_verdict = Some(msg.verdict);
                } else if msg.seq == self.ask_seq_sent {
                    latest_second = Some(msg.verdict);
                }
            }
        }
        let Some(v) = latest_second else {
            return;
        };
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_ASK_TIMEOUT_ID);
        }

        match &v {
            Verdict::Blank { kind } => {
                logger::log_line(&format!(
                    "判定 Blank  kind={}  hwnd={:?}",
                    kind.as_str(),
                    self.pend_root.0
                ));
            }
            Verdict::Item => {
                logger::log_line(&format!("判定 Item   hwnd={:?}", self.pend_root.0));
            }
            Verdict::Unknown(reason) => {
                logger::log_line(&format!(
                    "判定 Unknown:{}  hwnd={:?}",
                    reason, self.pend_root.0
                ));
            }
        }

        self.verdict = Some(v);
        self.maybe_act();
    }

    fn maybe_act(&mut self) {
        if !self.up_ok {
            return;
        }
        let Some(v) = self.verdict.take() else {
            return;
        };
        let Verdict::Blank { kind } = v else {
            return;
        };
        match &self.cand_verdict {
            Some(Verdict::Blank { .. }) => {}
            Some(_) => {
                logger::log_line("第一下非空白，跳过（防双击文件夹弹回）");
                return;
            }
            None => {
                logger::log_line("第一下预检未就绪，安全跳过");
                return;
            }
        }
        self.schedule_go_up(kind);
    }

    fn schedule_go_up(&mut self, kind: TargetKind) {
        if self.act_scheduled {
            return;
        }
        if !is_window_valid(self.pend_root) {
            logger::log_line("窗口已关闭，跳过");
            return;
        }
        let now_loc = location_key(self.pend_root, kind);
        if now_loc != self.pend_location {
            logger::log_line(&format!(
                "目录已变化（{} → {}），跳过",
                self.pend_location, now_loc
            ));
            return;
        }

        self.act_root = self.pend_root;
        self.act_kind = Some(kind);
        self.act_location = self.pend_location.clone();
        self.act_scheduled = true;

        if self.cfg.settle_ms > 0 {
            unsafe {
                let _ = SetTimer(self.hwnd, TIMER_SETTLE_ID, self.cfg.settle_ms, None);
            }
        } else {
            self.do_go_up();
        }
    }

    fn do_go_up(&mut self) {
        self.act_scheduled = false;
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_SETTLE_ID);
        }
        let Some(kind) = self.act_kind else {
            return;
        };
        if !is_window_valid(self.act_root) {
            logger::log_line("窗口已关闭，跳过");
            return;
        }
        let now_loc = location_key(self.act_root, kind);
        if now_loc != self.act_location {
            logger::log_line(&format!(
                "目录已变化（{} → {}），跳过",
                self.act_location, now_loc
            ));
            return;
        }

        let elapsed = unsafe { GetTickCount64() }.saturating_sub(self.up_tick);
        match kind {
            TargetKind::Explorer
            | TargetKind::FileDialog
            | TargetKind::Archive7Zip
            | TargetKind::ArchiveHaoZip
            | TargetKind::ArchiveWinRar
            | TargetKind::ArchiveBandizip => {
                if let Some(worker) = &self.worker {
                    worker.execute_uia_up(self.act_root, kind);
                }
                logger::log_line(&format!(
                    "已触发 {} 返回上一级 (+{}ms)",
                    kind.as_str(),
                    elapsed
                ));
            }
        }
    }

    fn reload_config(&mut self) {
        self.cfg = Config::load();
        self.cached_root = HWND::default();
        self.cached_kind = None;
        logger::set_enabled(self.cfg.log_enabled);
        logger::log_line("配置已重载");
    }
}

thread_local! {
    static APP: RefCell<Option<AppState>> = const { RefCell::new(None) };
}

unsafe extern "system" fn mouse_hook_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 {
        let msg = wparam.0 as u32;
        if msg == WM_LBUTTONDOWN || msg == WM_LBUTTONUP {
            let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
            if (info.flags & LLMHF_INJECTED) == 0 {
                let pt = info.pt;
                APP.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut() {
                        if let Some(state) = guard.as_mut() {
                            if msg == WM_LBUTTONDOWN {
                                state.on_lbutton_down(pt);
                            } else {
                                state.on_lbutton_up(pt);
                            }
                        }
                    }
                });
            }
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_APP_UPDATE_RESULT {
        handle_update_event(hwnd, lparam);
        return LRESULT(0);
    }

    let mut handled = false;
    let mut show_no_log_msg = false;
    APP.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            if let Some(state) = guard.as_mut() {
                if let Some(tray) = &state.tray {
                    if tray.taskbar_created_msg != 0 && msg == tray.taskbar_created_msg {
                        tray.add(state.enabled);
                        handled = true;
                        return;
                    }
                }
                match msg {
                    WM_APP_TRAY => {
                        if lparam.0 as u32 == WM_RBUTTONUP {
                            let enabled = state.enabled;
                            if let Some(tray) = &state.tray {
                                tray.show_menu(enabled);
                            }
                        } else if lparam.0 as u32 == windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONDBLCLK {
                            state.enabled = !state.enabled;
                            if let Some(tray) = &state.tray {
                                tray.update_tip(state.enabled);
                            }
                            logger::log_line(&format!("enabled={}", state.enabled));
                        }
                        handled = true;
                    }
                    WM_APP_VERDICT => {
                        state.on_verdict_ready();
                        handled = true;
                    }
                    WM_TIMER => {
                        if wparam.0 == TIMER_SETTLE_ID {
                            state.do_go_up();
                            handled = true;
                        } else if wparam.0 == TIMER_ASK_TIMEOUT_ID {
                            let _ = KillTimer(hwnd, TIMER_ASK_TIMEOUT_ID);
                            state.verdict = None;
                            logger::log_line("判定超时，跳过");
                            handled = true;
                        }
                    }
                    WM_COMMAND => {
                        let cmd_id = wparam.0 & 0xFFFF;
                        match cmd_id {
                            IDM_TOGGLE_ENABLED => {
                                state.enabled = !state.enabled;
                                if let Some(tray) = &state.tray {
                                    tray.update_tip(state.enabled);
                                }
                                logger::log_line(&format!("enabled={}", state.enabled));
                            }
                            IDM_TOGGLE_AUTOSTART => {
                                let target = !tray::is_autostart_enabled();
                                let ok = tray::set_autostart(target);
                                logger::log_line(&format!("autostart={} ok={}", target, ok));
                            }
                            IDM_RELOAD_CONFIG => {
                                state.reload_config();
                            }
                            IDM_OPEN_CONFIG => {
                                let p = config::config_path();
                                config::ensure_config_exists(&p);
                                shell_open(&p.to_string_lossy());
                            }
                            IDM_OPEN_LOG => {
                                if let Some(p) = logger::log_path() {
                                    if p.exists() {
                                        shell_open(&p.to_string_lossy());
                                    } else {
                                        show_no_log_msg = true;
                                    }
                                }
                            }
                            IDM_OPEN_FOLDER => {
                                shell_open(&config::app_dir().to_string_lossy());
                            }
                            IDM_CHECK_UPDATE => {
                                if !updater::is_busy() {
                                    logger::log_line("手动检查更新…");
                                    updater::spawn_check_update(hwnd);
                                }
                            }
                            IDM_EXIT => {
                                let _ = DestroyWindow(hwnd);
                            }
                            _ => {}
                        }
                        handled = true;
                    }
                    WM_DESTROY => {
                        logger::log_line("---- exit");
                        if !state.hook.0.is_null() {
                            let _ = UnhookWindowsHookEx(state.hook);
                            state.hook = HHOOK::default();
                        }
                        if let Some(mut worker) = state.worker.take() {
                            worker.shutdown();
                        }
                        state.tray.take();
                        PostQuitMessage(0);
                        handled = true;
                    }
                    _ => {}
                }
            }
        }
    });

    if show_no_log_msg {
        let txt = to_wide("还没有日志。");
        let cap = to_wide("双击空白返回上级");
        MessageBoxW(hwnd, PCWSTR(txt.as_ptr()), PCWSTR(cap.as_ptr()), MB_OK | MB_ICONINFORMATION);
    }

    if handled {
        LRESULT(0)
    } else {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

unsafe fn handle_update_event(hwnd: HWND, lparam: LPARAM) {
    let Some(ev) = updater::take_event(lparam) else {
        return;
    };
    let cap = to_wide("双击空白返回上级 - 检查更新");
    match ev {
        UpdateEvent::UpToDate { latest_tag } => {
            updater::end_task();
            logger::log_line(&format!("当前已是最新版本（{}）", latest_tag));
            let msg = format!(
                "当前已是最新版本（v{}）。",
                updater::CURRENT_VERSION
            );
            let txt = to_wide(&msg);
            MessageBoxW(hwnd, PCWSTR(txt.as_ptr()), PCWSTR(cap.as_ptr()), MB_OK | MB_ICONINFORMATION);
        }
        UpdateEvent::UpdateAvailable(info) => {
            logger::log_line(&format!(
                "发现新版本 {}（当前 v{}）",
                info.tag_name,
                updater::CURRENT_VERSION
            ));
            let mut summary = info.notes.trim().to_string();
            if summary.chars().count() > 600 {
                summary = summary.chars().take(600).collect::<String>() + "…";
            }
            let size_hint = info
                .asset_size
                .map(|b| format!("（约 {:.0} KB）", b as f64 / 1024.0))
                .unwrap_or_default();
            let prompt = if summary.is_empty() {
                format!(
                    "发现新版本：{}{}\n当前版本：v{}\n\n是否立即下载校验并自动替换重启？",
                    info.tag_name,
                    size_hint,
                    updater::CURRENT_VERSION
                )
            } else {
                format!(
                    "发现新版本：{}{}\n当前版本：v{}\n\n更新说明：\n{}\n\n是否立即下载校验并自动替换重启？",
                    info.tag_name,
                    size_hint,
                    updater::CURRENT_VERSION,
                    summary
                )
            };
            let txt = to_wide(&prompt);
            let choice = MessageBoxW(
                hwnd,
                PCWSTR(txt.as_ptr()),
                PCWSTR(cap.as_ptr()),
                MB_YESNO | MB_ICONINFORMATION,
            );
            updater::end_task();
            if choice == IDYES {
                logger::log_line(&format!("开始下载并安装 {}", info.tag_name));
                updater::spawn_download_and_install(hwnd, info);
            } else {
                logger::log_line("用户取消更新");
            }
        }
        UpdateEvent::InstallSucceeded { new_tag } => {
            updater::end_task();
            logger::log_line(&format!("已替换为 {} 并启动新进程，即将退出旧进程", new_tag));
            let _ = DestroyWindow(hwnd);
        }
        UpdateEvent::Failed { stage, message } => {
            updater::end_task();
            logger::log_line(&format!("{}失败：{}", stage, message.replace('\n', " ")));
            let msg = format!("{}失败：\n\n{}", stage, message);
            let txt = to_wide(&msg);
            MessageBoxW(hwnd, PCWSTR(txt.as_ptr()), PCWSTR(cap.as_ptr()), MB_OK | MB_ICONERROR);
        }
    }
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let post_updated = updater::handle_post_update_startup();

    let mutex_name = to_wide("Local\\ExplorerBlankUp_SingleInstance_v2");
    let _mutex = unsafe { CreateMutexW(None, true, PCWSTR(mutex_name.as_ptr())) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return;
    }

    let cfg = Config::load();
    logger::init(config::writable_data_dir(), cfg.log_enabled);
    if post_updated {
        logger::log_line(&format!("---- start after update (v{})", updater::CURRENT_VERSION));
    } else {
        logger::log_line(&format!("---- start (Rust native v{})", updater::CURRENT_VERSION));
    }

    let hinst = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
    let cls_name = to_wide("ExplorerBlankUpMainWnd");
    let wnd_name = to_wide("ExplorerBlankUp");

    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinst.into(),
        lpszClassName: PCWSTR(cls_name.as_ptr()),
        ..Default::default()
    };

    if unsafe { RegisterClassExW(&wc) } == 0 {
        logger::log_line("RegisterClassExW failed");
        return;
    }

    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_name.as_ptr()),
            PCWSTR(wnd_name.as_ptr()),
            Default::default(),
            0,
            0,
            0,
            0,
            HWND::default(),
            None,
            hinst,
            None,
        )
    }
    .unwrap_or_default();

    if hwnd.0.is_null() {
        logger::log_line("CreateWindowExW failed");
        return;
    }

    let mut state = AppState::new(cfg);
    state.hwnd = hwnd;
    state.tray = Some(TrayIcon::new(hwnd, true));
    state.worker = Some(UiaWorker::start(hwnd));

    let hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), hinst, 0) }
        .unwrap_or_default();
    if hook.0.is_null() {
        logger::log_line("SetWindowsHookExW failed");
        return;
    }
    state.hook = hook;

    APP.with(|cell| {
        *cell.borrow_mut() = Some(state);
    });

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

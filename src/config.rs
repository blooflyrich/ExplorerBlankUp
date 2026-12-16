use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Config {
    pub settle_ms: u32,
    pub cooldown_ms: u32,
    pub drag_px: i32,
    pub double_click_ms: u32,
    pub support_explorer: bool,
    pub support_file_dialog: bool,
    pub support_archive_managers: bool,
    pub log_enabled: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            settle_ms: 0,
            cooldown_ms: 180,
            drag_px: 4,
            double_click_ms: 0,
            support_explorer: true,
            support_file_dialog: true,
            support_archive_managers: true,
            log_enabled: true,
        }
    }
}

pub fn app_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn writable_data_dir() -> PathBuf {
    let dir = app_dir();
    let probe = dir.join(".write-probe.tmp");
    if fs::write(&probe, b"1").is_ok() {
        let _ = fs::remove_file(&probe);
        dir
    } else {
        std::env::temp_dir()
    }
}

pub fn config_path() -> PathBuf {
    app_dir().join("ExplorerBlankUp.ini")
}

pub fn default_ini_text() -> &'static str {
    "; ExplorerBlankUp 配置文件（支持托盘右键“重载配置”热生效）\r\n\
; \r\n\
; SettleMs               判定为空白后再等多久复核一次标题（毫秒）；0=最快，慢盘/网络盘可设 25~90\r\n\
; CooldownMs             触发后忽略后续点击的毫秒数，用来吃掉三连击和多余点击\r\n\
; DragPx                 两次点击之间允许的最大位移（像素），超过算拖拽框选\r\n\
; DoubleClickMs          0=跟随系统“双击速度”；也可写死毫秒数（如 400）\r\n\
; SupportExplorer        1=启用 Windows 资源管理器（含多标签页）\r\n\
; SupportFileDialog      1=启用系统“打开/保存/另存为/选文件夹”对话框\r\n\
; SupportArchiveManagers 1=启用常见压缩/文件管理软件（7-Zip、好压、WinRAR、Bandizip 等）\r\n\
; LogEnabled             1=记录运行日志到 ExplorerBlankUp.log；0=关闭日志\r\n\
\r\n\
[ExplorerBlankUp]\r\n\
SettleMs=0\r\n\
CooldownMs=180\r\n\
DragPx=4\r\n\
DoubleClickMs=0\r\n\
SupportExplorer=1\r\n\
SupportFileDialog=1\r\n\
SupportArchiveManagers=1\r\n\
LogEnabled=1\r\n"
}

pub fn ensure_config_exists(path: &Path) {
    if !path.exists() {
        let _ = fs::write(path, default_ini_text());
    }
}

impl Config {
    pub fn load() -> Self {
        let path = config_path();
        ensure_config_exists(&path);
        let mut cfg = Self::default();
        let Ok(content) = fs::read_to_string(&path) else {
            return cfg;
        };

        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') || line.starts_with('[') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim();
            match key {
                "SettleMs" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.settle_ms = n.min(2000);
                    }
                }
                "CooldownMs" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.cooldown_ms = n.min(2000);
                    }
                }
                "DragPx" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.drag_px = n.clamp(0, 64);
                    }
                }
                "DoubleClickMs" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.double_click_ms = n.min(2000);
                    }
                }
                "SupportExplorer" => cfg.support_explorer = val != "0",
                "SupportFileDialog" => cfg.support_file_dialog = val != "0",
                "SupportArchiveManagers" => cfg.support_archive_managers = val != "0",
                "LogEnabled" => cfg.log_enabled = val != "0",
                _ => {}
            }
        }
        cfg
    }
}

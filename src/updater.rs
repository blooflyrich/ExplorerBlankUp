use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
    WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};
use windows::Win32::Security::Cryptography::{
    BCryptCloseAlgorithmProvider, BCryptHash, BCryptOpenAlgorithmProvider, BCRYPT_ALG_HANDLE,
    BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS, BCRYPT_SHA256_ALGORITHM,
};
use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::winutil::{hwnd_to_usize, to_wide, usize_to_hwnd};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPO_OWNER: &str = "blooflyrich";
pub const REPO_NAME: &str = "ExplorerBlankUp";
pub const ASSET_NAME: &str = "ExplorerBlankUp.exe";

pub const WM_APP_UPDATE_RESULT: u32 = WM_APP + 3;

const MAX_API_BYTES: usize = 512 * 1024;
const MAX_EXE_BYTES: usize = 64 * 1024 * 1024;
const MIN_EXE_BYTES: usize = 64 * 1024;

static UPDATE_BUSY: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub version: (u32, u32, u32),
    pub notes: String,
    pub download_url: String,
    pub expected_sha256: Option<String>,
    pub asset_size: Option<u64>,
}

#[derive(Debug)]
pub enum UpdateEvent {
    UpToDate { latest_tag: String },
    UpdateAvailable(ReleaseInfo),
    InstallSucceeded { new_tag: String },
    Failed { stage: &'static str, message: String },
}

pub fn is_busy() -> bool {
    UPDATE_BUSY.load(Ordering::Relaxed)
}

pub fn try_begin_task() -> bool {
    UPDATE_BUSY
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
}

pub fn end_task() {
    UPDATE_BUSY.store(false, Ordering::SeqCst);
}

/// 若由更新流程重启，等待旧进程退出，并清理残留的 `.old` 文件。
pub fn handle_post_update_startup() -> bool {
    let args: Vec<String> = std::env::args().collect();
    let mut updated = false;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--updated-from" {
            if let Some(pid_str) = args.get(i + 1) {
                if let Ok(pid) = pid_str.parse::<u32>() {
                    wait_for_process_exit(pid, 5000);
                    updated = true;
                }
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    cleanup_old_binary();
    updated
}

fn wait_for_process_exit(pid: u32, timeout_ms: u32) {
    if pid == 0 {
        return;
    }
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let _ = WaitForSingleObject(h, timeout_ms);
            let _ = CloseHandle(h);
        }
    }
}

pub fn cleanup_old_binary() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let old = sidecar_path(&exe, "old");
    if old.exists() {
        for _ in 0..10 {
            if fs::remove_file(&old).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(150));
        }
    }
    let tmp = sidecar_path(&exe, "new");
    if tmp.exists() {
        let _ = fs::remove_file(&tmp);
    }
}

fn sidecar_path(exe: &Path, ext_suffix: &str) -> PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_os_string();
    name.push(".");
    name.push(ext_suffix);
    exe.with_file_name(name)
}

pub fn spawn_check_update(notify_hwnd: HWND) {
    if !try_begin_task() {
        return;
    }
    let notify_raw = hwnd_to_usize(notify_hwnd);
    thread::spawn(move || {
        let ev = match check_latest_release() {
            Ok(info) => {
                let cur = parse_version(CURRENT_VERSION).unwrap_or((0, 0, 0));
                if info.version > cur {
                    UpdateEvent::UpdateAvailable(info)
                } else {
                    UpdateEvent::UpToDate {
                        latest_tag: info.tag_name,
                    }
                }
            }
            Err(e) => UpdateEvent::Failed {
                stage: "检查更新",
                message: e,
            },
        };
        post_event(usize_to_hwnd(notify_raw), ev);
    });
}

pub fn spawn_download_and_install(notify_hwnd: HWND, info: ReleaseInfo) {
    if !try_begin_task() {
        return;
    }
    let notify_raw = hwnd_to_usize(notify_hwnd);
    thread::spawn(move || {
        let ev = match download_verify_and_replace(&info) {
            Ok(()) => UpdateEvent::InstallSucceeded {
                new_tag: info.tag_name,
            },
            Err(e) => UpdateEvent::Failed {
                stage: "下载安装更新",
                message: e,
            },
        };
        post_event(usize_to_hwnd(notify_raw), ev);
    });
}

fn post_event(hwnd: HWND, ev: UpdateEvent) {
    let boxed = Box::new(ev);
    let ptr = Box::into_raw(boxed);
    let ok = unsafe { PostMessageW(hwnd, WM_APP_UPDATE_RESULT, WPARAM(0), LPARAM(ptr as isize)) };
    if ok.is_err() {
        unsafe {
            let _ = Box::from_raw(ptr);
        }
        end_task();
    }
}

pub fn take_event(lparam: LPARAM) -> Option<UpdateEvent> {
    if lparam.0 == 0 {
        return None;
    }
    let ev = unsafe { *Box::from_raw(lparam.0 as *mut UpdateEvent) };
    Some(ev)
}

pub fn check_latest_release() -> Result<ReleaseInfo, String> {
    let url = format!(
        "https://api.github.com/repos/{}/{}/releases/latest",
        REPO_OWNER, REPO_NAME
    );
    let body = http_get_bytes(
        &url,
        &[
            ("Accept", "application/vnd.github+json"),
            ("X-GitHub-Api-Version", "2022-11-28"),
        ],
        MAX_API_BYTES,
    )?;
    let text = String::from_utf8(body).map_err(|_| "GitHub 返回内容不是有效的 UTF-8".to_string())?;
    parse_release_json(&text)
}

pub fn download_and_verify(info: &ReleaseInfo) -> Result<Vec<u8>, String> {
    let data = http_get_bytes(
        &info.download_url,
        &[("Accept", "application/octet-stream")],
        MAX_EXE_BYTES,
    )?;

    if data.len() < MIN_EXE_BYTES || !data.starts_with(b"MZ") {
        return Err("下载的文件不是有效的 Windows 可执行程序".to_string());
    }
    if let Some(expected_len) = info.asset_size {
        if expected_len > 0 && data.len() as u64 != expected_len {
            return Err(format!(
                "文件大小不一致（期望 {} 字节，实际 {} 字节）",
                expected_len,
                data.len()
            ));
        }
    }
    if let Some(expected_hash) = &info.expected_sha256 {
        let actual_hash = sha256_hex(&data)?;
        if !actual_hash.eq_ignore_ascii_case(expected_hash) {
            return Err(format!(
                "SHA-256 校验失败，已中止更新\n期望：{}\n实际：{}",
                expected_hash, actual_hash
            ));
        }
    }
    Ok(data)
}

fn download_verify_and_replace(info: &ReleaseInfo) -> Result<(), String> {
    let data = download_and_verify(info)?;

    let exe = std::env::current_exe().map_err(|e| format!("无法获取当前程序路径：{e}"))?;
    let new_path = sidecar_path(&exe, "new");
    let old_path = sidecar_path(&exe, "old");

    fs::write(&new_path, &data).map_err(|e| {
        format!("无法写入更新文件 {}：{e}\n请确认程序目录可写", new_path.display())
    })?;

    if old_path.exists() {
        let _ = fs::remove_file(&old_path);
    }

    if let Err(e) = fs::rename(&exe, &old_path) {
        let _ = fs::remove_file(&new_path);
        return Err(format!("无法备份当前程序文件：{e}"));
    }

    if let Err(e) = fs::rename(&new_path, &exe) {
        let _ = fs::rename(&old_path, &exe);
        let _ = fs::remove_file(&new_path);
        return Err(format!("无法替换程序文件：{e}"));
    }

    let my_pid = std::process::id().to_string();
    if let Err(e) = Command::new(&exe)
        .arg("--updated-from")
        .arg(&my_pid)
        .current_dir(exe.parent().unwrap_or_else(|| Path::new(".")))
        .spawn()
    {
        let _ = fs::rename(&exe, &new_path);
        let _ = fs::rename(&old_path, &exe);
        let _ = fs::remove_file(&new_path);
        return Err(format!("新版本启动失败，已自动回滚：{e}"));
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// WinHTTP HTTPS 客户端（自动跟随系统代理和重定向）
// ---------------------------------------------------------------------------

struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn parse_https_url(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| format!("仅支持 HTTPS 地址：{url}"))?;
    let (host_port, path_part) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (
            h.to_string(),
            p.parse::<u16>()
                .map_err(|_| format!("无效端口号：{p}"))?,
        ),
        None => (host_port.to_string(), 443u16),
    };
    if host.is_empty() {
        return Err("URL 缺少主机名".to_string());
    }
    Ok((host, port, path_part.to_string()))
}

fn http_get_bytes(url: &str, headers: &[(&str, &str)], max_bytes: usize) -> Result<Vec<u8>, String> {
    let (host, port, path) = parse_https_url(url)?;
    let ua = to_wide(&format!("{}/{}", REPO_NAME, CURRENT_VERSION));

    let raw_session = unsafe {
        let s = WinHttpOpen(
            PCWSTR(ua.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if s.is_null() {
            WinHttpOpen(
                PCWSTR(ua.as_ptr()),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        } else {
            s
        }
    };
    if raw_session.is_null() {
        return Err("初始化 WinHTTP 失败".to_string());
    }
    let session = WinHttpHandle(raw_session);

    unsafe {
        let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000);
    }

    let host_w = to_wide(&host);
    let raw_connect = unsafe { WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), port, 0) };
    if raw_connect.is_null() {
        return Err(format!("无法连接服务器 {host}"));
    }
    let connect = WinHttpHandle(raw_connect);

    let verb_w = to_wide("GET");
    let path_w = to_wide(&path);
    let raw_req = unsafe {
        WinHttpOpenRequest(
            connect.0,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    };
    if raw_req.is_null() {
        return Err("创建 HTTPS 请求失败".to_string());
    }
    let req = WinHttpHandle(raw_req);

    let mut hdr_block = String::new();
    for (k, v) in headers {
        hdr_block.push_str(k);
        hdr_block.push_str(": ");
        hdr_block.push_str(v);
        hdr_block.push_str("\r\n");
    }
    let hdr_slice = if hdr_block.is_empty() {
        None
    } else {
        Some(hdr_block.encode_utf16().collect::<Vec<u16>>())
    };

    let send_ok = unsafe {
        WinHttpSendRequest(
            req.0,
            hdr_slice.as_deref(),
            None,
            0,
            0,
            0,
        )
    };
    if send_ok.is_err() {
        return Err("网络请求发送失败，请检查网络连接或代理设置".to_string());
    }

    if unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) }.is_err() {
        return Err("未收到服务器响应，请稍后重试".to_string());
    }

    let mut status_code: u32 = 0;
    let mut status_size = std::mem::size_of::<u32>() as u32;
    let q_ok = unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut c_void),
            &mut status_size,
            std::ptr::null_mut(),
        )
    };
    if q_ok.is_err() {
        return Err("读取 HTTP 状态码失败".to_string());
    }
    if status_code != 200 {
        return Err(format!("服务器返回 HTTP {status_code}"));
    }

    let mut out = Vec::new();
    loop {
        let mut avail: u32 = 0;
        if unsafe { WinHttpQueryDataAvailable(req.0, &mut avail) }.is_err() {
            return Err("读取响应数据大小失败".to_string());
        }
        if avail == 0 {
            break;
        }
        if out.len().saturating_add(avail as usize) > max_bytes {
            return Err("响应内容超过安全大小上限".to_string());
        }
        let start = out.len();
        out.resize(start + avail as usize, 0);
        let mut read: u32 = 0;
        if unsafe { WinHttpReadData(req.0, out[start..].as_mut_ptr() as *mut c_void, avail, &mut read) }
            .is_err()
        {
            return Err("下载数据时发生网络中断".to_string());
        }
        out.truncate(start + read as usize);
        if read == 0 {
            break;
        }
    }

    Ok(out)
}

// ---------------------------------------------------------------------------
// Windows CNG BCrypt SHA-256
// ---------------------------------------------------------------------------

pub fn sha256_hex(data: &[u8]) -> Result<String, String> {
    let mut alg = BCRYPT_ALG_HANDLE::default();
    let status = unsafe {
        BCryptOpenAlgorithmProvider(
            &mut alg,
            BCRYPT_SHA256_ALGORITHM,
            PCWSTR::null(),
            BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0),
        )
    };
    if status.is_err() {
        return Err(format!("初始化 SHA-256 失败: {:?}", status));
    }

    let mut hash = [0u8; 32];
    let h_status = unsafe { BCryptHash(alg, None, data, &mut hash) };
    unsafe {
        let _ = BCryptCloseAlgorithmProvider(alg, 0);
    }
    if h_status.is_err() {
        return Err(format!("计算 SHA-256 失败: {:?}", h_status));
    }

    let mut hex = String::with_capacity(64);
    for b in hash {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

// ---------------------------------------------------------------------------
// 版本号与最小 JSON 解析（零第三方依赖）
// ---------------------------------------------------------------------------

pub fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    let trimmed = s.trim();
    let no_prefix = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let core = no_prefix
        .split(['-', '+'])
        .next()
        .unwrap_or(no_prefix);
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    Some((major, minor, patch))
}

pub fn parse_release_json(json: &str) -> Result<ReleaseInfo, String> {
    let tag_name = find_json_string_field(json, "tag_name")
        .ok_or_else(|| "Release JSON 缺少 tag_name 字段".to_string())?;
    let version = parse_version(&tag_name)
        .ok_or_else(|| format!("无法解析版本号：{tag_name}"))?;
    let notes = find_json_string_field(json, "body").unwrap_or_default();

    let assets_slice = find_json_array_slice(json, "assets")
        .ok_or_else(|| "Release JSON 缺少 assets 列表".to_string())?;
    let mut download_url = None;
    let mut expected_sha256 = None;
    let mut asset_size = None;

    for obj in iter_json_objects(assets_slice) {
        if find_json_string_field(obj, "name").as_deref() == Some(ASSET_NAME) {
            download_url = find_json_string_field(obj, "browser_download_url");
            expected_sha256 = find_json_string_field(obj, "digest").and_then(|d| {
                d.strip_prefix("sha256:")
                    .or_else(|| d.strip_prefix("SHA256:"))
                    .map(|h| h.trim().to_ascii_lowercase())
                    .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            });
            asset_size = find_json_u64_field(obj, "size");
            break;
        }
    }

    let download_url = download_url
        .ok_or_else(|| format!("最新版本 {tag_name} 中未找到 {ASSET_NAME} 附件"))?;

    Ok(ReleaseInfo {
        tag_name,
        version,
        notes,
        download_url,
        expected_sha256,
        asset_size,
    })
}

fn find_json_string_field(src: &str, key: &str) -> Option<String> {
    let val_start = find_top_level_field_value_start(src, key)?;
    let bytes = src.as_bytes();
    if *bytes.get(val_start)? != b'"' {
        return None;
    }
    let (decoded, _) = decode_json_string(&src[val_start..])?;
    Some(decoded)
}

fn find_json_u64_field(src: &str, key: &str) -> Option<u64> {
    let val_start = find_top_level_field_value_start(src, key)?;
    let rest = &src[val_start..];
    let end = rest
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if end == 0 {
        return None;
    }
    rest[..end].parse::<u64>().ok()
}

fn find_json_array_slice<'a>(src: &'a str, key: &str) -> Option<&'a str> {
    let val_start = find_top_level_field_value_start(src, key)?;
    let rest = &src[val_start..];
    if !rest.starts_with('[') {
        return None;
    }
    let end = find_matching_delim(rest, b'[', b']')?;
    Some(&rest[..=end])
}

fn find_top_level_field_value_start(src: &str, key: &str) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut depth: i32 = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                let (decoded, next) = decode_json_string(&src[i..])?;
                let abs_next = i + next;
                if depth == 1 && decoded == key {
                    let mut j = abs_next;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < bytes.len() && bytes[j] == b':' {
                        j += 1;
                        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                            j += 1;
                        }
                        return Some(j);
                    }
                }
                i = abs_next;
                continue;
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    None
}

fn iter_json_objects<'a>(array_slice: &'a str) -> Vec<&'a str> {
    let mut items = Vec::new();
    let bytes = array_slice.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                if let Some((_, next)) = decode_json_string(&array_slice[i..]) {
                    i += next;
                    continue;
                }
                break;
            }
            b'{' => {
                if let Some(rel_end) = find_matching_delim(&array_slice[i..], b'{', b'}') {
                    items.push(&array_slice[i..=i + rel_end]);
                    i += rel_end + 1;
                    continue;
                }
                break;
            }
            _ => {}
        }
        i += 1;
    }
    items
}

fn find_matching_delim(s: &str, open: u8, close: u8) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut depth = 0i32;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                let (_, next) = decode_json_string(&s[i..])?;
                i += next;
                continue;
            }
            b if b == open => depth += 1,
            b if b == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn decode_json_string(s: &str) -> Option<(String, usize)> {
    let mut chars = s.char_indices();
    let (_, first) = chars.next()?;
    if first != '"' {
        return None;
    }
    let mut out = String::new();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '"' => return Some((out, idx + 1)),
            '\\' => {
                let (_, esc) = chars.next()?;
                match esc {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'b' => out.push('\u{0008}'),
                    'f' => out.push('\u{000C}'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        let code = read_hex4(&mut chars)?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            // UTF-16 代理对
                            if let (Some((_, '\\')), Some((_, 'u'))) = (chars.next(), chars.next()) {
                                let low = read_hex4(&mut chars)?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    let cp = 0x10000
                                        + (((code as u32 - 0xD800) << 10)
                                            | (low as u32 - 0xDC00));
                                    if let Some(c) = char::from_u32(cp) {
                                        out.push(c);
                                    }
                                }
                            }
                        } else if let Some(c) = char::from_u32(code as u32) {
                            out.push(c);
                        }
                    }
                    other => out.push(other),
                }
            }
            c => out.push(c),
        }
    }
    None
}

fn read_hex4(chars: &mut std::str::CharIndices<'_>) -> Option<u16> {
    let mut val = 0u16;
    for _ in 0..4 {
        let (_, c) = chars.next()?;
        val = (val << 4) | (c.to_digit(16)? as u16);
    }
    Some(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_version() {
        assert_eq!(parse_version("v2.0.1"), Some((2, 0, 1)));
        assert_eq!(parse_version("2.1.0"), Some((2, 1, 0)));
        assert_eq!(parse_version("v2.1.3-beta.1"), Some((2, 1, 3)));
        assert_eq!(parse_version("V1.2"), Some((1, 2, 0)));
        assert!(parse_version("v2.1.0").unwrap() > parse_version("v2.0.1").unwrap());
        assert_eq!(parse_version("invalid"), None);
    }

    #[test]
    fn test_parse_release_json() {
        let sample = r#"{
            "tag_name": "v2.1.0",
            "name": "v2.1.0",
            "body": "新增：\n- 托盘检查更新\u0021\n- \"零黑框\"重启",
            "assets": [
                {
                    "name": "other.txt",
                    "browser_download_url": "https://example.com/other.txt"
                },
                {
                    "name": "ExplorerBlankUp.exe",
                    "size": 345600,
                    "digest": "sha256:8c748aa1e583b3390fd885b052ac0e54e415a70f94174cfb28f4c9219a503700",
                    "browser_download_url": "https://github.com/blooflyrich/ExplorerBlankUp/releases/download/v2.1.0/ExplorerBlankUp.exe"
                }
            ]
        }"#;
        let info = parse_release_json(sample).unwrap();
        assert_eq!(info.tag_name, "v2.1.0");
        assert_eq!(info.version, (2, 1, 0));
        assert_eq!(info.asset_size, Some(345600));
        assert_eq!(
            info.expected_sha256.as_deref(),
            Some("8c748aa1e583b3390fd885b052ac0e54e415a70f94174cfb28f4c9219a503700")
        );
        assert!(info.notes.contains("零黑框"));
        assert!(info.notes.contains("托盘检查更新!"));
    }

    #[test]
    fn test_sha256_empty_and_abc() {
        assert_eq!(
            sha256_hex(b"").unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}

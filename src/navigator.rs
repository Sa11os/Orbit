//! Native desktop session navigation for ChatGPT (OpenAI Codex Desktop) and Antigravity.

use crate::task::TaskTarget;

pub fn open_target(target: &TaskTarget) -> Result<String, String> {
    match target {
        TaskTarget::Url(url) => {
            open_uri(url.as_str())?;
            Ok("已打开会话链接".to_owned())
        }
        TaskTarget::ChatGptSession {
            thread_id,
            host_id,
            fallback_url,
        } => {
            let uri = build_codex_uri(thread_id, host_id.as_deref());
            if is_protocol_registered("codex") && open_uri(&uri).is_ok() {
                return Ok("已跳转至 ChatGPT 会话".to_owned());
            }
            if let Some(url) = fallback_url
                && open_uri(url.as_str()).is_ok()
            {
                return Ok("已在浏览器中打开 ChatGPT 会话".to_owned());
            }
            if focus_process_window("chatgpt.exe", None) {
                return Ok("已切换至 ChatGPT 窗口".to_owned());
            }
            Err("未检测到 ChatGPT 桌面端，请先安装或启动 ChatGPT".to_owned())
        }
        TaskTarget::AntigravitySession {
            conversation_id,
            title,
        } => {
            // If an Antigravity window already displays this conversation, activate it directly.
            if focus_process_window("antigravity.exe", Some(title)) {
                return Ok("已切换至 Antigravity 会话窗口".to_owned());
            }
            // Otherwise route through the native `antigravity://` protocol handler, which brings
            // Antigravity to the foreground and forwards the conversation deep link to the app.
            let uri = build_antigravity_uri(conversation_id);
            if is_protocol_registered("antigravity") && open_uri(&uri).is_ok() {
                return Ok("已跳转至 Antigravity".to_owned());
            }
            if focus_process_window("antigravity.exe", None) {
                return Ok("已切换至 Antigravity 窗口".to_owned());
            }
            Err("未检测到 Antigravity 桌面端，请先启动 Antigravity".to_owned())
        }
    }
}

pub fn build_codex_uri(thread_id: &str, host_id: Option<&str>) -> String {
    let mut uri = format!("codex://threads/{}", percent_encode(thread_id.trim()));
    if let Some(host) = host_id
        .map(str::trim)
        .filter(|h| !h.is_empty() && *h != "local")
    {
        uri.push_str("?hostId=");
        uri.push_str(&percent_encode(host));
    }
    uri
}

pub fn build_antigravity_uri(conversation_id: &str) -> String {
    format!(
        "antigravity://conversations/{}",
        percent_encode(conversation_id.trim())
    )
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub fn title_matches_window(window_title: &str, session_title: &str) -> bool {
    let win = window_title
        .trim()
        .trim_end_matches("...")
        .trim_end_matches('…')
        .trim();
    let ses = session_title.trim();
    if win.is_empty() || ses.is_empty() {
        return false;
    }
    let win_lower = win.to_lowercase();
    let ses_lower = ses.to_lowercase();
    if win_lower == ses_lower {
        return true;
    }
    let win_chars = win_lower.chars().count();
    let ses_chars = ses_lower.chars().count();
    (win_chars >= 6 && ses_lower.starts_with(&win_lower))
        || (ses_chars >= 6 && win_lower.starts_with(&ses_lower))
}

#[cfg(windows)]
fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn open_uri(uri: &str) -> Result<(), String> {
    use std::ffi::c_void;
    use std::ptr;

    const SW_SHOWNORMAL: i32 = 1;

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: *mut c_void,
            lp_operation: *const u16,
            lp_file: *const u16,
            lp_parameters: *const u16,
            lp_directory: *const u16,
            n_show_cmd: i32,
        ) -> isize;
    }

    let op = to_wide("open");
    let target = to_wide(uri);
    let rc = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            op.as_ptr(),
            target.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if rc > 32 {
        Ok(())
    } else {
        Err(format!("系统无法打开会话链接 (错误码 {rc})"))
    }
}

#[cfg(not(windows))]
fn open_uri(_uri: &str) -> Result<(), String> {
    Err("仅支持在 Windows 上执行原生应用跳转".to_owned())
}

#[cfg(windows)]
fn is_protocol_registered(scheme: &str) -> bool {
    use std::ffi::c_void;
    use std::ptr;

    const HKEY_CLASSES_ROOT: *mut c_void = 0x8000_0000usize as *mut c_void;
    const HKEY_CURRENT_USER: *mut c_void = 0x8000_0001usize as *mut c_void;
    const KEY_READ: u32 = 0x0002_0019;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(
            h_key: *mut c_void,
            lp_sub_key: *const u16,
            ul_options: u32,
            sam_desired: u32,
            phk_result: *mut *mut c_void,
        ) -> i32;
        fn RegCloseKey(h_key: *mut c_void) -> i32;
    }

    let check = |root: *mut c_void, subkey: &str| -> bool {
        let wide = to_wide(subkey);
        let mut handle: *mut c_void = ptr::null_mut();
        let rc = unsafe { RegOpenKeyExW(root, wide.as_ptr(), 0, KEY_READ, &mut handle) };
        if rc == 0 && !handle.is_null() {
            unsafe { RegCloseKey(handle) };
            true
        } else {
            false
        }
    };

    check(HKEY_CLASSES_ROOT, scheme)
        || check(HKEY_CURRENT_USER, &format!(r"Software\Classes\{scheme}"))
}

#[cfg(not(windows))]
fn is_protocol_registered(_scheme: &str) -> bool {
    false
}

#[cfg(windows)]
fn focus_process_window(exe_name_lower: &str, expected_title: Option<&str>) -> bool {
    use std::ffi::c_void;

    type Hwnd = *mut c_void;
    type Handle = *mut c_void;

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const SW_RESTORE: i32 = 9;
    const SW_SHOW: i32 = 5;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumWindows(
            lp_enum_func: unsafe extern "system" fn(Hwnd, isize) -> i32,
            l_param: isize,
        ) -> i32;
        fn IsWindowVisible(hwnd: Hwnd) -> i32;
        fn IsIconic(hwnd: Hwnd) -> i32;
        fn GetWindowTextLengthW(hwnd: Hwnd) -> i32;
        fn GetWindowTextW(hwnd: Hwnd, lp_string: *mut u16, n_max_count: i32) -> i32;
        fn GetWindowThreadProcessId(hwnd: Hwnd, lpdw_process_id: *mut u32) -> u32;
        fn ShowWindow(hwnd: Hwnd, n_cmd_show: i32) -> i32;
        fn BringWindowToTop(hwnd: Hwnd) -> i32;
        fn SetForegroundWindow(hwnd: Hwnd) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32)
        -> Handle;
        fn QueryFullProcessImageNameW(
            h_process: Handle,
            dw_flags: u32,
            lp_exe_name: *mut u16,
            lpdw_size: *mut u32,
        ) -> i32;
        fn CloseHandle(h_object: Handle) -> i32;
    }

    struct SearchState<'a> {
        exe_name_lower: &'a str,
        expected_title: Option<&'a str>,
        matched: Hwnd,
    }

    unsafe extern "system" fn enum_cb(hwnd: Hwnd, lparam: isize) -> i32 {
        let state = unsafe { &mut *(lparam as *mut SearchState<'_>) };
        if unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        let title_len = unsafe { GetWindowTextLengthW(hwnd) };
        if title_len <= 0 {
            return 1;
        }

        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == 0 {
            return 1;
        }

        let proc = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if proc.is_null() {
            return 1;
        }
        let mut path_buf = vec![0u16; 512];
        let mut size = path_buf.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(proc, 0, path_buf.as_mut_ptr(), &mut size) };
        unsafe { CloseHandle(proc) };
        if ok == 0 || size == 0 {
            return 1;
        }

        let full_path = String::from_utf16_lossy(&path_buf[..size as usize]);
        let file_name = full_path
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if file_name != state.exe_name_lower {
            return 1;
        }

        let mut title_buf = vec![0u16; (title_len + 1) as usize];
        let got = unsafe { GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32) };
        if got <= 0 {
            return 1;
        }
        let win_title = String::from_utf16_lossy(&title_buf[..got as usize]);

        let matched = match state.expected_title {
            Some(expected) => title_matches_window(&win_title, expected),
            None => true,
        };
        if matched {
            state.matched = hwnd;
            return 0;
        }
        1
    }

    let mut state = SearchState {
        exe_name_lower,
        expected_title,
        matched: std::ptr::null_mut(),
    };
    unsafe {
        EnumWindows(enum_cb, (&mut state as *mut SearchState<'_>) as isize);
    }

    if state.matched.is_null() {
        return false;
    }

    unsafe {
        if IsIconic(state.matched) != 0 {
            ShowWindow(state.matched, SW_RESTORE);
        } else {
            ShowWindow(state.matched, SW_SHOW);
        }
        BringWindowToTop(state.matched);
        SetForegroundWindow(state.matched);
    }
    true
}

#[cfg(not(windows))]
fn focus_process_window(_exe_name_lower: &str, _expected_title: Option<&str>) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_native_session_uris() {
        assert_eq!(
            build_codex_uri("01a2cf7c-95d3", None),
            "codex://threads/01a2cf7c-95d3"
        );
        assert_eq!(
            build_codex_uri("01a2cf7c-95d3", Some("local")),
            "codex://threads/01a2cf7c-95d3"
        );
        assert_eq!(
            build_codex_uri("6b3390c8", Some("chatgpt:abc:user-1")),
            "codex://threads/6b3390c8?hostId=chatgpt%3Aabc%3Auser-1"
        );
        assert_eq!(
            build_antigravity_uri("1a3ffb31-89b4"),
            "antigravity://conversations/1a3ffb31-89b4"
        );
    }

    #[test]
    fn matches_truncated_window_titles() {
        assert!(title_matches_window(
            "Real-Time Task Monitoring...",
            "Real-Time Task Monitoring And Navigation"
        ));
        assert!(title_matches_window(
            "Argus UI Style Reference",
            "Argus UI Style Reference"
        ));
        assert!(!title_matches_window(
            "ChatGPT",
            "Real-Time Task Monitoring"
        ));
    }
}

//! Lightweight Windows native window helpers (always-on-top, desktop lyrics-style screen lock,
//! Win+D / Aero Peek desktop persistence, hover-to-unlock click-through, global hotkey,
//! DWM dark frame & rounded corners, and system dark theme detection) using direct Win32 FFI.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LockPollResult {
    /// True if the global toggle-lock shortcut (`Ctrl+Alt+L`) was pressed since the last poll.
    pub hotkey_toggled: bool,
    /// True if the mouse cursor is currently hovering over the top-right unlock hotspot.
    pub cursor_in_unlock_zone: bool,
}

#[cfg(windows)]
mod imp {
    use super::{LockPollResult, clamp_position_to_virtual_screen, is_desktop_class_name};
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    type Hwnd = *mut c_void;
    type HwinEventHook = *mut c_void;

    const HWND_TOPMOST: Hwnd = -1isize as Hwnd;
    const HWND_NOTOPMOST: Hwnd = -2isize as Hwnd;

    const GWL_STYLE: i32 = -16;
    const GWL_EXSTYLE: i32 = -20;

    const WS_MINIMIZEBOX: isize = 0x0002_0000;
    const WS_MAXIMIZEBOX: isize = 0x0001_0000;
    // Keep WS_THICKFRAME intact so Windows 11 native DWM rounded corners & drop shadow stay crisp;
    // resizing and moving are blocked in WM_NCHITTEST / WM_SYSCOMMAND / WM_WINDOWPOSCHANGING.
    const LOCK_STRIPPED_STYLES: isize = WS_MINIMIZEBOX | WS_MAXIMIZEBOX;

    const WS_EX_TOPMOST: isize = 0x0000_0008;
    const WS_EX_TRANSPARENT: isize = 0x0000_0020;
    const WS_EX_TOOLWINDOW: isize = 0x0000_0080;
    const WS_EX_APPWINDOW: isize = 0x0004_0000;
    const WS_EX_LAYERED: isize = 0x0008_0000;

    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const SWP_FRAMECHANGED: u32 = 0x0020;
    const SWP_SHOWWINDOW: u32 = 0x0040;
    const SWP_HIDEWINDOW: u32 = 0x0080;

    const SW_HIDE: i32 = 0;
    const SW_SHOWNOACTIVATE: i32 = 4;
    const SW_SHOW: i32 = 5;
    const SW_RESTORE: i32 = 9;

    const WM_SIZE: u32 = 0x0005;
    const WM_SHOWWINDOW: u32 = 0x0018;
    const WM_WINDOWPOSCHANGING: u32 = 0x0046;
    const WM_SETICON: u32 = 0x0080;
    const WM_NCDESTROY: u32 = 0x0082;
    const WM_NCHITTEST: u32 = 0x0084;
    const WM_SYSCOMMAND: u32 = 0x0112;
    const WM_HOTKEY: u32 = 0x0312;

    const ICON_SMALL: usize = 0;
    const ICON_BIG: usize = 1;

    const SIZE_MINIMIZED: usize = 1;
    const HTCLIENT: isize = 1;

    const SC_SIZE: u32 = 0xF000;
    const SC_MOVE: u32 = 0xF010;
    const SC_MINIMIZE: u32 = 0xF020;
    const SC_MAXIMIZE: u32 = 0xF030;
    const SC_CLOSE: u32 = 0xF060;

    const DWMWA_EXCLUDED_FROM_PEEK: u32 = 12;
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWCP_ROUND: u32 = 2;

    const HKEY_CURRENT_USER: *mut c_void = 0x8000_0001usize as *mut c_void;
    const RRF_RT_REG_DWORD: u32 = 0x0000_0010;

    const SM_XVIRTUALSCREEN: i32 = 76;
    const SM_YVIRTUALSCREEN: i32 = 77;
    const SM_CXVIRTUALSCREEN: i32 = 78;
    const SM_CYVIRTUALSCREEN: i32 = 79;

    const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
    const EVENT_SYSTEM_MINIMIZESTART: u32 = 0x0016;
    const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
    const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;

    const MOD_ALT: u32 = 0x0001;
    const MOD_CONTROL: u32 = 0x0002;
    const MOD_NOREPEAT: u32 = 0x4000;
    const VK_L: u32 = 0x4C;
    const HOTKEY_ID_TOGGLE_LOCK: i32 = 0x4F52; // "OR"
    const SUBCLASS_ID: usize = 0x4F52_4254; // "ORBT"

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct WindowPos {
        hwnd: Hwnd,
        hwnd_insert_after: Hwnd,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        flags: u32,
    }

    type SubclassProc = unsafe extern "system" fn(Hwnd, u32, usize, isize, usize, usize) -> isize;
    type WinEventProc = unsafe extern "system" fn(HwinEventHook, u32, Hwnd, i32, i32, u32, u32);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcessId() -> u32;
        fn GetCurrentThreadId() -> u32;
    }

    #[link(name = "comctl32")]
    unsafe extern "system" {
        fn SetWindowSubclass(
            hwnd: Hwnd,
            pfn_subclass: SubclassProc,
            u_id_subclass: usize,
            dw_ref_data: usize,
        ) -> i32;
        fn RemoveWindowSubclass(
            hwnd: Hwnd,
            pfn_subclass: SubclassProc,
            u_id_subclass: usize,
        ) -> i32;
        fn DefSubclassProc(hwnd: Hwnd, u_msg: u32, w_param: usize, l_param: isize) -> isize;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumThreadWindows(
            dw_thread_id: u32,
            lpfn: unsafe extern "system" fn(Hwnd, isize) -> i32,
            l_param: isize,
        ) -> i32;
        fn GetActiveWindow() -> Hwnd;
        fn GetForegroundWindow() -> Hwnd;
        fn GetWindowTextLengthW(hwnd: Hwnd) -> i32;
        fn GetClassNameW(hwnd: Hwnd, lp_class_name: *mut u16, n_max_count: i32) -> i32;
        fn IsWindow(hwnd: Hwnd) -> i32;
        fn IsWindowVisible(hwnd: Hwnd) -> i32;
        fn IsIconic(hwnd: Hwnd) -> i32;
        fn ShowWindow(hwnd: Hwnd, n_cmd_show: i32) -> i32;
        fn BringWindowToTop(hwnd: Hwnd) -> i32;
        fn SetForegroundWindow(hwnd: Hwnd) -> i32;
        fn SendMessageW(hwnd: Hwnd, msg: u32, w_param: usize, l_param: isize) -> isize;
        fn DestroyIcon(h_icon: *mut c_void) -> i32;
        fn SetWindowPos(
            hwnd: Hwnd,
            hwnd_insert_after: Hwnd,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            u_flags: u32,
        ) -> i32;
        fn GetWindowLongPtrW(hwnd: Hwnd, n_index: i32) -> isize;
        fn SetWindowLongPtrW(hwnd: Hwnd, n_index: i32, dw_new_long: isize) -> isize;
        fn GetWindowRect(hwnd: Hwnd, lp_rect: *mut Rect) -> i32;
        fn GetClientRect(hwnd: Hwnd, lp_rect: *mut Rect) -> i32;
        fn ClientToScreen(hwnd: Hwnd, lp_point: *mut Point) -> i32;
        fn GetCursorPos(lp_point: *mut Point) -> i32;
        fn GetDpiForWindow(hwnd: Hwnd) -> u32;
        fn GetSystemMetrics(n_index: i32) -> i32;
        fn RegisterHotKey(hwnd: Hwnd, id: i32, fs_modifiers: u32, vk: u32) -> i32;
        fn UnregisterHotKey(hwnd: Hwnd, id: i32) -> i32;
        fn SetWinEventHook(
            event_min: u32,
            event_max: u32,
            hmod_win_event_proc: *mut c_void,
            pfn_win_event_proc: WinEventProc,
            id_process: u32,
            id_thread: u32,
            dw_flags: u32,
        ) -> HwinEventHook;
        fn UnhookWinEvent(h_win_event_hook: HwinEventHook) -> i32;
    }

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: Hwnd,
            dw_attribute: u32,
            pv_attribute: *const c_void,
            cb_attribute: u32,
        ) -> i32;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(
            h_key: *mut c_void,
            lp_sub_key: *const u16,
            lp_value: *const u16,
            dw_flags: u32,
            pdw_type: *mut u32,
            pv_data: *mut c_void,
            pcb_data: *mut u32,
        ) -> i32;
    }

    #[derive(Default)]
    struct WindowRuntime {
        hwnd: usize,
        hooks_installed: bool,
        hotkey_registered: bool,
        fg_hook: usize,
        min_hook: usize,
        saved_style_bits: Option<isize>,
        added_layered_style: bool,
        click_through_active: bool,
        last_fg_hwnd: usize,
        window_icon: usize,
    }

    static RUNTIME: Mutex<WindowRuntime> = Mutex::new(WindowRuntime {
        hwnd: 0,
        hooks_installed: false,
        hotkey_registered: false,
        fg_hook: 0,
        min_hook: 0,
        saved_style_bits: None,
        added_layered_style: false,
        click_through_active: false,
        last_fg_hwnd: 0,
        window_icon: 0,
    });

    static SCREEN_LOCKED: AtomicBool = AtomicBool::new(false);
    static HIDDEN_TO_TRAY: AtomicBool = AtomicBool::new(false);
    static CLICK_THROUGH_ENABLED: AtomicBool = AtomicBool::new(true);
    static INTERNAL_POS_UPDATE: AtomicBool = AtomicBool::new(false);
    static HOTKEY_TOGGLE_PENDING: AtomicBool = AtomicBool::new(false);

    fn tracked_hwnd() -> Hwnd {
        if let Ok(rt) = RUNTIME.lock()
            && rt.hwnd != 0
        {
            let h = rt.hwnd as Hwnd;
            if unsafe { IsWindow(h) } != 0 {
                return h;
            }
        }
        let h = current_thread_window();
        if !h.is_null()
            && let Ok(mut rt) = RUNTIME.lock()
        {
            rt.hwnd = h as usize;
        }
        h
    }

    fn current_thread_window() -> Hwnd {
        let active = unsafe { GetActiveWindow() };
        if !active.is_null() {
            return active;
        }

        struct State {
            found: Hwnd,
            fallback: Hwnd,
        }

        unsafe extern "system" fn visit(hwnd: Hwnd, lparam: isize) -> i32 {
            let state = unsafe { &mut *(lparam as *mut State) };
            if state.fallback.is_null() {
                state.fallback = hwnd;
            }
            if unsafe { GetWindowTextLengthW(hwnd) } > 0 {
                state.found = hwnd;
                return 0;
            }
            1
        }

        let mut state = State {
            found: ptr::null_mut(),
            fallback: ptr::null_mut(),
        };
        unsafe {
            EnumThreadWindows(
                GetCurrentThreadId(),
                visit,
                (&mut state as *mut State) as isize,
            );
        }
        if !state.found.is_null() {
            state.found
        } else {
            state.fallback
        }
    }

    fn is_desktop_shell_window(hwnd: Hwnd) -> bool {
        if hwnd.is_null() {
            return false;
        }
        let mut buf = [0u16; 64];
        let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if len <= 0 {
            return false;
        }
        let name = String::from_utf16_lossy(&buf[..len as usize]);
        is_desktop_class_name(&name)
    }

    fn force_topmost_visible(hwnd: Hwnd) {
        if HIDDEN_TO_TRAY.load(Ordering::Acquire)
            || hwnd.is_null()
            || unsafe { IsWindow(hwnd) } == 0
        {
            return;
        }
        INTERNAL_POS_UPDATE.store(true, Ordering::SeqCst);
        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                if IsIconic(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                }
            }
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        INTERNAL_POS_UPDATE.store(false, Ordering::SeqCst);
    }

    unsafe extern "system" fn win_event_callback(
        _hook: HwinEventHook,
        event: u32,
        hwnd: Hwnd,
        _id_object: i32,
        _id_child: i32,
        _event_thread: u32,
        _event_time: u32,
    ) {
        if !SCREEN_LOCKED.load(Ordering::Acquire) || HIDDEN_TO_TRAY.load(Ordering::Acquire) {
            return;
        }
        let target = tracked_hwnd();
        if target.is_null() {
            return;
        }
        match event {
            EVENT_SYSTEM_FOREGROUND => {
                if is_desktop_shell_window(hwnd) {
                    force_topmost_visible(target);
                }
            }
            EVENT_SYSTEM_MINIMIZESTART => {
                if hwnd == target {
                    force_topmost_visible(target);
                }
            }
            _ => {}
        }
    }

    unsafe extern "system" fn orbit_subclass_proc(
        hwnd: Hwnd,
        msg: u32,
        wparam: usize,
        lparam: isize,
        _uid: usize,
        _ref_data: usize,
    ) -> isize {
        match msg {
            WM_HOTKEY if wparam == HOTKEY_ID_TOGGLE_LOCK as usize => {
                HOTKEY_TOGGLE_PENDING.store(true, Ordering::Release);
                return 0;
            }
            WM_SYSCOMMAND if SCREEN_LOCKED.load(Ordering::Acquire) => {
                let cmd = (wparam & 0xFFF0) as u32;
                if matches!(
                    cmd,
                    SC_MOVE | SC_SIZE | SC_MINIMIZE | SC_MAXIMIZE | SC_CLOSE
                ) {
                    return 0;
                }
            }
            WM_NCHITTEST if SCREEN_LOCKED.load(Ordering::Acquire) => {
                // Disable dragging (HTCAPTION) and all window resize borders while locked.
                return HTCLIENT;
            }
            WM_WINDOWPOSCHANGING
                if SCREEN_LOCKED.load(Ordering::Acquire)
                    && !HIDDEN_TO_TRAY.load(Ordering::Acquire)
                    && !INTERNAL_POS_UPDATE.load(Ordering::Acquire) =>
            {
                if lparam != 0 {
                    let wp = unsafe { &mut *(lparam as *mut WindowPos) };
                    wp.flags &= !SWP_HIDEWINDOW;
                    wp.flags |= SWP_NOMOVE | SWP_NOSIZE;
                    if (wp.flags & SWP_NOZORDER) == 0 {
                        wp.hwnd_insert_after = HWND_TOPMOST;
                    }
                }
            }
            WM_SIZE
                if SCREEN_LOCKED.load(Ordering::Acquire)
                    && !HIDDEN_TO_TRAY.load(Ordering::Acquire)
                    && wparam == SIZE_MINIMIZED =>
            {
                force_topmost_visible(hwnd);
                return 0;
            }
            WM_SHOWWINDOW
                if SCREEN_LOCKED.load(Ordering::Acquire)
                    && !HIDDEN_TO_TRAY.load(Ordering::Acquire)
                    && !INTERNAL_POS_UPDATE.load(Ordering::Acquire)
                    && wparam == 0 =>
            {
                force_topmost_visible(hwnd);
                return 0;
            }
            WM_NCDESTROY => {
                cleanup_hooks(hwnd);
            }
            _ => {}
        }
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    fn cleanup_hooks(hwnd: Hwnd) {
        if let Ok(mut rt) = RUNTIME.lock() {
            if rt.hotkey_registered {
                unsafe { UnregisterHotKey(hwnd, HOTKEY_ID_TOGGLE_LOCK) };
                rt.hotkey_registered = false;
            }
            if rt.fg_hook != 0 {
                unsafe { UnhookWinEvent(rt.fg_hook as HwinEventHook) };
                rt.fg_hook = 0;
            }
            if rt.min_hook != 0 {
                unsafe { UnhookWinEvent(rt.min_hook as HwinEventHook) };
                rt.min_hook = 0;
            }
            if rt.hooks_installed {
                unsafe { RemoveWindowSubclass(hwnd, orbit_subclass_proc, SUBCLASS_ID) };
                rt.hooks_installed = false;
            }
            if rt.window_icon != 0 {
                unsafe { DestroyIcon(rt.window_icon as *mut c_void) };
                rt.window_icon = 0;
            }
            rt.hwnd = 0;
        }
    }

    pub fn ensure_hooks_installed() {
        let hwnd = tracked_hwnd();
        if hwnd.is_null() {
            return;
        }
        let Ok(mut rt) = RUNTIME.lock() else {
            return;
        };
        if rt.hooks_installed {
            return;
        }
        rt.hwnd = hwnd as usize;
        if unsafe { SetWindowSubclass(hwnd, orbit_subclass_proc, SUBCLASS_ID, 0) } != 0 {
            rt.hooks_installed = true;
        }
        if unsafe {
            RegisterHotKey(
                hwnd,
                HOTKEY_ID_TOGGLE_LOCK,
                MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                VK_L,
            )
        } != 0
        {
            rt.hotkey_registered = true;
        }
        let fg_hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                ptr::null_mut(),
                win_event_callback,
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        if !fg_hook.is_null() {
            rt.fg_hook = fg_hook as usize;
        }
        let pid = unsafe { GetCurrentProcessId() };
        let min_hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_MINIMIZESTART,
                EVENT_SYSTEM_MINIMIZESTART,
                ptr::null_mut(),
                win_event_callback,
                pid,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        if !min_hook.is_null() {
            rt.min_hook = min_hook as usize;
        }
    }

    fn set_click_through_raw(hwnd: Hwnd, enable: bool) {
        let Ok(mut rt) = RUNTIME.lock() else {
            return;
        };
        if rt.click_through_active == enable {
            return;
        }
        let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
        let next = if enable {
            if (ex & WS_EX_LAYERED) == 0 {
                rt.added_layered_style = true;
            }
            ex | WS_EX_LAYERED | WS_EX_TRANSPARENT
        } else {
            let mut cleared = ex & !WS_EX_TRANSPARENT;
            if rt.added_layered_style {
                cleared &= !WS_EX_LAYERED;
                rt.added_layered_style = false;
            }
            cleared
        };
        if next != ex {
            INTERNAL_POS_UPDATE.store(true, Ordering::SeqCst);
            unsafe {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
                SetWindowPos(
                    hwnd,
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
            INTERNAL_POS_UPDATE.store(false, Ordering::SeqCst);
        }
        rt.click_through_active = enable;
    }

    pub fn set_always_on_top(on: bool) -> bool {
        let hwnd = tracked_hwnd();
        if hwnd.is_null() {
            return false;
        }
        let effective = on || SCREEN_LOCKED.load(Ordering::Acquire);
        let insert_after = if effective {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        INTERNAL_POS_UPDATE.store(true, Ordering::SeqCst);
        let ok = unsafe {
            SetWindowPos(
                hwnd,
                insert_after,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            ) != 0
        };
        INTERNAL_POS_UPDATE.store(false, Ordering::SeqCst);
        ok
    }

    pub fn apply_lock_mode(locked: bool, always_on_top: bool, click_through: bool) -> bool {
        ensure_hooks_installed();
        let hwnd = tracked_hwnd();
        if hwnd.is_null() {
            return false;
        }

        SCREEN_LOCKED.store(locked, Ordering::Release);
        CLICK_THROUGH_ENABLED.store(click_through, Ordering::Release);

        let exclude_peek: i32 = i32::from(locked);
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_EXCLUDED_FROM_PEEK,
                (&exclude_peek as *const i32).cast(),
                size_of::<i32>() as u32,
            );
        }

        if let Ok(mut rt) = RUNTIME.lock() {
            let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
            let next_style = if locked {
                if rt.saved_style_bits.is_none() {
                    rt.saved_style_bits = Some(style & LOCK_STRIPPED_STYLES);
                }
                style & !LOCK_STRIPPED_STYLES
            } else if let Some(saved) = rt.saved_style_bits.take() {
                (style & !LOCK_STRIPPED_STYLES) | saved
            } else {
                style
            };
            if next_style != style {
                unsafe { SetWindowLongPtrW(hwnd, GWL_STYLE, next_style) };
            }
        }

        if !locked || !click_through {
            set_click_through_raw(hwnd, false);
        }

        let insert_after = if locked || always_on_top {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        let show_flag = if locked && !HIDDEN_TO_TRAY.load(Ordering::Acquire) {
            SWP_SHOWWINDOW
        } else {
            0
        };
        INTERNAL_POS_UPDATE.store(true, Ordering::SeqCst);
        let ok = unsafe {
            SetWindowPos(
                hwnd,
                insert_after,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED | show_flag,
            ) != 0
        };
        INTERNAL_POS_UPDATE.store(false, Ordering::SeqCst);
        ok
    }

    pub fn set_window_icon(hicon: *mut c_void) {
        if hicon.is_null() {
            return;
        }
        let hwnd = tracked_hwnd();
        if hwnd.is_null() {
            unsafe { DestroyIcon(hicon) };
            return;
        }
        let mut old_icon = 0usize;
        if let Ok(mut rt) = RUNTIME.lock() {
            if rt.window_icon == hicon as usize {
                return;
            }
            old_icon = rt.window_icon;
            rt.window_icon = hicon as usize;
        }
        unsafe {
            SendMessageW(hwnd, WM_SETICON, ICON_BIG, hicon as isize);
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL, hicon as isize);
            if old_icon != 0 {
                DestroyIcon(old_icon as *mut c_void);
            }
        }
    }

    pub fn set_hide_from_taskbar(hide: bool) {
        let hwnd = tracked_hwnd();
        if hwnd.is_null() {
            return;
        }
        let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
        let next = if hide {
            (ex | WS_EX_TOOLWINDOW) & !WS_EX_APPWINDOW
        } else {
            (ex | WS_EX_APPWINDOW) & !WS_EX_TOOLWINDOW
        };
        if next == ex {
            return;
        }
        let was_visible =
            !HIDDEN_TO_TRAY.load(Ordering::Acquire) && unsafe { IsWindowVisible(hwnd) != 0 };
        let insert_after = if SCREEN_LOCKED.load(Ordering::Acquire) || (ex & WS_EX_TOPMOST) != 0 {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        INTERNAL_POS_UPDATE.store(true, Ordering::SeqCst);
        unsafe {
            if was_visible {
                ShowWindow(hwnd, SW_HIDE);
            }
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
            if was_visible {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                SetWindowPos(
                    hwnd,
                    insert_after,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
        }
        INTERNAL_POS_UPDATE.store(false, Ordering::SeqCst);
    }

    pub fn mark_started_hidden() {
        HIDDEN_TO_TRAY.store(true, Ordering::Release);
    }

    pub fn hide_window_to_tray() {
        HIDDEN_TO_TRAY.store(true, Ordering::Release);
        let hwnd = tracked_hwnd();
        if hwnd.is_null() {
            return;
        }
        set_click_through_raw(hwnd, false);
        INTERNAL_POS_UPDATE.store(true, Ordering::SeqCst);
        unsafe {
            ShowWindow(hwnd, SW_HIDE);
        }
        INTERNAL_POS_UPDATE.store(false, Ordering::SeqCst);
    }

    pub fn show_window_from_tray(locked: bool, always_on_top: bool, click_through: bool) {
        HIDDEN_TO_TRAY.store(false, Ordering::Release);
        let hwnd = tracked_hwnd();
        if hwnd.is_null() {
            return;
        }
        INTERNAL_POS_UPDATE.store(true, Ordering::SeqCst);
        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            } else {
                ShowWindow(hwnd, SW_SHOW);
            }
            BringWindowToTop(hwnd);
            SetForegroundWindow(hwnd);
        }
        INTERNAL_POS_UPDATE.store(false, Ordering::SeqCst);
        apply_lock_mode(locked, always_on_top, click_through);
    }

    pub fn get_window_position() -> Option<(i32, i32)> {
        let hwnd = tracked_hwnd();
        if hwnd.is_null() {
            return None;
        }
        let mut rect = Rect::default();
        if unsafe { GetWindowRect(hwnd, &mut rect) } != 0 {
            Some((rect.left, rect.top))
        } else {
            None
        }
    }

    pub fn restore_window_position(pos: (i32, i32)) {
        let hwnd = tracked_hwnd();
        if hwnd.is_null() {
            return;
        }
        let mut rect = Rect::default();
        if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
            return;
        }
        let win_w = (rect.right - rect.left).max(200);

        let vx = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
        let vy = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
        let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) };
        let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) };
        let (x, y) = clamp_position_to_virtual_screen(pos, win_w, (vx, vy, vw, vh));

        INTERNAL_POS_UPDATE.store(true, Ordering::SeqCst);
        unsafe {
            SetWindowPos(
                hwnd,
                ptr::null_mut(),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        INTERNAL_POS_UPDATE.store(false, Ordering::SeqCst);
    }

    pub fn poll_lock_controls(unlock_zone_w_px: f32, unlock_zone_h_px: f32) -> LockPollResult {
        let hotkey_toggled = HOTKEY_TOGGLE_PENDING.swap(false, Ordering::AcqRel);
        if !SCREEN_LOCKED.load(Ordering::Acquire) || HIDDEN_TO_TRAY.load(Ordering::Acquire) {
            return LockPollResult {
                hotkey_toggled,
                cursor_in_unlock_zone: false,
            };
        }

        let hwnd = tracked_hwnd();
        if hwnd.is_null() {
            return LockPollResult {
                hotkey_toggled,
                cursor_in_unlock_zone: false,
            };
        }

        // Belt-and-suspenders guard: keep Orbit visible above desktop after Win+D / Win+M,
        // without spamming SetWindowPos when already visible & topmost.
        let fg = unsafe { GetForegroundWindow() };
        let fg_changed = RUNTIME
            .lock()
            .map(|mut rt| {
                let prev = rt.last_fg_hwnd;
                rt.last_fg_hwnd = fg as usize;
                prev != fg as usize
            })
            .unwrap_or(false);
        let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
        let needs_restore = unsafe { IsIconic(hwnd) != 0 || IsWindowVisible(hwnd) == 0 }
            || (ex_style & WS_EX_TOPMOST) == 0
            || (fg_changed && is_desktop_shell_window(fg));
        if needs_restore {
            force_topmost_visible(hwnd);
        }

        let mut cursor_in_unlock_zone = false;
        let mut cursor = Point::default();
        let mut client = Rect::default();
        let mut top_left = Point::default();
        if unsafe { GetCursorPos(&mut cursor) } != 0
            && unsafe { GetClientRect(hwnd, &mut client) } != 0
            && unsafe { ClientToScreen(hwnd, &mut top_left) } != 0
        {
            let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32;
            let scale = dpi / 96.0;
            let zone_w = (unlock_zone_w_px * scale).round() as i32;
            let zone_h = (unlock_zone_h_px * scale).round() as i32;
            let right_x = top_left.x + (client.right - client.left);
            let left_x = (right_x - zone_w).max(top_left.x);
            let bottom_y = top_left.y + zone_h;
            cursor_in_unlock_zone = cursor.x >= left_x
                && cursor.x <= right_x
                && cursor.y >= top_left.y
                && cursor.y <= bottom_y;
        }

        if CLICK_THROUGH_ENABLED.load(Ordering::Acquire) {
            set_click_through_raw(hwnd, !cursor_in_unlock_zone);
        } else {
            set_click_through_raw(hwnd, false);
        }

        LockPollResult {
            hotkey_toggled,
            cursor_in_unlock_zone,
        }
    }

    pub fn apply_window_chrome(dark: bool) {
        let hwnd = tracked_hwnd();
        if hwnd.is_null() {
            return;
        }
        let dark_val: i32 = i32::from(dark);
        let corner_val: u32 = DWMWCP_ROUND;
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&dark_val as *const i32).cast(),
                size_of::<i32>() as u32,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&corner_val as *const u32).cast(),
                size_of::<u32>() as u32,
            );
        }
    }

    pub fn system_uses_dark_theme() -> bool {
        let subkey: Vec<u16> = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let value: Vec<u16> = "AppsUseLightTheme"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut light: u32 = 0;
        let mut size: u32 = size_of::<u32>() as u32;
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_DWORD,
                ptr::null_mut(),
                (&mut light as *mut u32).cast(),
                &mut size,
            )
        };
        if rc == 0 { light == 0 } else { true }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{LockPollResult, clamp_position_to_virtual_screen, is_desktop_class_name};

    pub fn ensure_hooks_installed() {}

    pub fn set_always_on_top(_on: bool) -> bool {
        false
    }

    pub fn apply_lock_mode(_locked: bool, _always_on_top: bool, _click_through: bool) -> bool {
        false
    }

    pub fn set_window_icon(_hicon: *mut std::ffi::c_void) {}

    pub fn set_hide_from_taskbar(_hide: bool) {}

    pub fn mark_started_hidden() {}

    pub fn hide_window_to_tray() {}

    pub fn show_window_from_tray(_locked: bool, _always_on_top: bool, _click_through: bool) {}

    pub fn get_window_position() -> Option<(i32, i32)> {
        None
    }

    pub fn restore_window_position(_pos: (i32, i32)) {}

    pub fn poll_lock_controls(_unlock_zone_w_px: f32, _unlock_zone_h_px: f32) -> LockPollResult {
        LockPollResult::default()
    }

    pub fn apply_window_chrome(_dark: bool) {}

    pub fn system_uses_dark_theme() -> bool {
        true
    }
}

pub use imp::{
    apply_lock_mode, apply_window_chrome, ensure_hooks_installed, get_window_position,
    hide_window_to_tray, mark_started_hidden, poll_lock_controls, restore_window_position,
    set_always_on_top, set_hide_from_taskbar, set_window_icon, show_window_from_tray,
    system_uses_dark_theme,
};

#[allow(dead_code)]
fn is_desktop_class_name(name: &str) -> bool {
    matches!(name, "WorkerW" | "Progman")
}

#[allow(dead_code)]
fn clamp_position_to_virtual_screen(
    pos: (i32, i32),
    win_w: i32,
    virtual_rect: (i32, i32, i32, i32),
) -> (i32, i32) {
    let (vx, vy, vw, vh) = virtual_rect;
    if vw > 0 && vh > 0 {
        let max_x = (vx + vw - 120).max(vx);
        let min_x = (vx - win_w + 120).min(max_x);
        let max_y = (vy + vh - 80).max(vy);
        let min_y = vy.min(max_y);
        (pos.0.clamp(min_x, max_x), pos.1.clamp(min_y, max_y))
    } else {
        pos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_windows_desktop_shell_classes() {
        assert!(is_desktop_class_name("WorkerW"));
        assert!(is_desktop_class_name("Progman"));
        assert!(!is_desktop_class_name("Zed::Window"));
        assert!(!is_desktop_class_name("Shell_TrayWnd"));
    }

    #[test]
    fn clamps_restored_window_position_within_virtual_screen() {
        let screen = (0, 0, 1920, 1080);
        assert_eq!(
            clamp_position_to_virtual_screen((1400, 60), 460, screen),
            (1400, 60)
        );
        assert_eq!(
            clamp_position_to_virtual_screen((5000, 2000), 460, screen),
            (1800, 1000)
        );
        assert_eq!(
            clamp_position_to_virtual_screen((-1000, -200), 460, screen),
            (-340, 0)
        );
    }
}

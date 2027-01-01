//! Lightweight Windows native window helpers (always-on-top, DWM dark frame & rounded corners,
//! and system dark theme detection) using direct Win32 FFI with zero extra crate dependencies.

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::ptr;

    type Hwnd = *mut c_void;

    const HWND_TOPMOST: Hwnd = -1isize as Hwnd;
    const HWND_NOTOPMOST: Hwnd = -2isize as Hwnd;

    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOACTIVATE: u32 = 0x0010;

    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWCP_ROUND: u32 = 2;

    const HKEY_CURRENT_USER: *mut c_void = 0x8000_0001usize as *mut c_void;
    const RRF_RT_REG_DWORD: u32 = 0x0000_0010;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumThreadWindows(
            dw_thread_id: u32,
            lpfn: unsafe extern "system" fn(Hwnd, isize) -> i32,
            l_param: isize,
        ) -> i32;
        fn GetActiveWindow() -> Hwnd;
        fn GetWindowTextLengthW(hwnd: Hwnd) -> i32;
        fn SetWindowPos(
            hwnd: Hwnd,
            hwnd_insert_after: Hwnd,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            u_flags: u32,
        ) -> i32;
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

    pub fn set_always_on_top(on: bool) -> bool {
        let hwnd = current_thread_window();
        if hwnd.is_null() {
            return false;
        }
        let insert_after = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
        unsafe {
            SetWindowPos(
                hwnd,
                insert_after,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            ) != 0
        }
    }

    pub fn apply_window_chrome(dark: bool) {
        let hwnd = current_thread_window();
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
    pub fn set_always_on_top(_on: bool) -> bool {
        false
    }

    pub fn apply_window_chrome(_dark: bool) {}

    pub fn system_uses_dark_theme() -> bool {
        true
    }
}

pub use imp::{apply_window_chrome, set_always_on_top, system_uses_dark_theme};

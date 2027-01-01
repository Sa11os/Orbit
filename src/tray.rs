//! Native Windows system tray (notification area) icon, tooltip, balloon notifications,
//! and context menu for Orbit. Runs a lightweight hidden Win32 window on a dedicated
//! thread so it never blocks GPUI and automatically recovers if Explorer restarts.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayAction {
    ToggleShow,
    Show,
    Hide,
    ToggleLock,
    TogglePin,
    CheckUpdates,
    ShowUpdate,
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrayStatus {
    pub visible: bool,
    pub locked: bool,
    pub pinned: bool,
    pub running_count: usize,
    pub waiting_count: usize,
}

impl Default for TrayStatus {
    fn default() -> Self {
        Self {
            visible: true,
            locked: false,
            pinned: false,
            running_count: 0,
            waiting_count: 0,
        }
    }
}

#[allow(dead_code)]
fn format_tooltip(status: TrayStatus) -> String {
    let mut parts = Vec::new();
    if status.running_count > 0 {
        parts.push(format!("{} 进行中", status.running_count));
    }
    if status.waiting_count > 0 {
        parts.push(format!("{} 待确认", status.waiting_count));
    }
    if parts.is_empty() {
        "Orbit · AI 任务桌面组件".to_owned()
    } else {
        format!("Orbit · {}", parts.join(" · "))
    }
}

#[allow(dead_code)]
fn wide_field<const N: usize>(text: &str) -> [u16; N] {
    let mut field = [0; N];
    let mut offset = 0;
    for ch in text.chars() {
        if offset + ch.len_utf16() >= N {
            break;
        }
        offset += ch.encode_utf16(&mut field[offset..]).len();
    }
    field
}

#[cfg(windows)]
mod imp {
    use super::{TrayAction, TrayStatus, format_tooltip, wide_field};
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread::{self, JoinHandle};

    type Hwnd = *mut c_void;
    type Hicon = *mut c_void;
    type Hbitmap = *mut c_void;
    type Hmenu = *mut c_void;
    type Hdc = *mut c_void;
    type Hmodule = *mut c_void;
    type WndProc = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;

    const WM_NULL: u32 = 0x0000;
    const WM_DESTROY: u32 = 0x0002;
    const WM_CLOSE: u32 = 0x0010;
    const WM_CONTEXTMENU: u32 = 0x007B;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_LBUTTONDBLCLK: u32 = 0x0203;
    const WM_RBUTTONUP: u32 = 0x0205;
    const WM_USER: u32 = 0x0400;
    const WM_TRAY: u32 = WM_USER + 1;
    const WM_TRAY_UPDATE: u32 = WM_USER + 2;

    const WS_OVERLAPPED: u32 = 0x0000_0000;
    const GWLP_USERDATA: i32 = -21;

    const NIF_MESSAGE: u32 = 0x0000_0001;
    const NIF_ICON: u32 = 0x0000_0002;
    const NIF_TIP: u32 = 0x0000_0004;
    const NIF_INFO: u32 = 0x0000_0010;

    const NIIF_INFO: u32 = 0x0000_0001;
    const NIIF_NOSOUND: u32 = 0x0000_0010;
    const NIIF_RESPECT_QUIET_TIME: u32 = 0x0000_0080;

    const NIM_ADD: u32 = 0x0000_0000;
    const NIM_MODIFY: u32 = 0x0000_0001;
    const NIM_DELETE: u32 = 0x0000_0002;

    const NIN_BALLOONUSERCLICK: u32 = 0x0405;

    const MF_STRING: u32 = 0x0000_0000;
    const MF_SEPARATOR: u32 = 0x0000_0800;
    const TPM_RIGHTBUTTON: u32 = 0x0002;
    const TPM_NONOTIFY: u32 = 0x0080;
    const TPM_RETURNCMD: u32 = 0x0100;

    const BI_RGB: u32 = 0;
    const DIB_RGB_COLORS: u32 = 0;

    const ID_SHOW_HIDE: usize = 1001;
    const ID_LOCK: usize = 1002;
    const ID_PIN: usize = 1003;
    const ID_CHECK_UPDATE: usize = 1004;
    const ID_QUIT: usize = 1005;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub(super) struct Guid {
        d1: u32,
        d2: u16,
        d3: u16,
        d4: [u8; 8],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(super) struct NotifyIconDataW {
        pub(super) cb_size: u32,
        pub(super) h_wnd: Hwnd,
        pub(super) u_id: u32,
        pub(super) u_flags: u32,
        pub(super) u_callback_message: u32,
        pub(super) h_icon: Hicon,
        pub(super) sz_tip: [u16; 128],
        pub(super) dw_state: u32,
        pub(super) dw_state_mask: u32,
        pub(super) sz_info: [u16; 256],
        pub(super) u_timeout_or_version: u32,
        pub(super) sz_info_title: [u16; 64],
        pub(super) dw_info_flags: u32,
        pub(super) guid_item: Guid,
        pub(super) h_balloon_icon: Hicon,
    }

    impl Default for NotifyIconDataW {
        fn default() -> Self {
            Self {
                cb_size: size_of::<Self>() as u32,
                h_wnd: null_mut(),
                u_id: 1,
                u_flags: 0,
                u_callback_message: 0,
                h_icon: null_mut(),
                sz_tip: [0; 128],
                dw_state: 0,
                dw_state_mask: 0,
                sz_info: [0; 256],
                u_timeout_or_version: 0,
                sz_info_title: [0; 64],
                dw_info_flags: 0,
                guid_item: Guid::default(),
                h_balloon_icon: null_mut(),
            }
        }
    }

    #[repr(C)]
    struct WndClassW {
        style: u32,
        lpfn_wnd_proc: Option<WndProc>,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: Hmodule,
        h_icon: Hicon,
        h_cursor: *mut c_void,
        hbr_background: *mut c_void,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
    }

    #[repr(C)]
    #[derive(Default)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct Msg {
        hwnd: Hwnd,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        pt: Point,
    }

    #[repr(C)]
    struct BitmapInfoHeader {
        bi_size: u32,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: u32,
        bi_size_image: u32,
        bi_x_pels_per_meter: i32,
        bi_y_pels_per_meter: i32,
        bi_clr_used: u32,
        bi_clr_important: u32,
    }

    #[repr(C)]
    struct RgbQuad {
        blue: u8,
        green: u8,
        red: u8,
        reserved: u8,
    }

    #[repr(C)]
    struct BitmapInfo {
        bmi_header: BitmapInfoHeader,
        bmi_colors: [RgbQuad; 1],
    }

    #[repr(C)]
    struct IconInfo {
        f_icon: i32,
        x_hotspot: u32,
        y_hotspot: u32,
        hbm_mask: Hbitmap,
        hbm_color: Hbitmap,
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn Shell_NotifyIconW(dw_message: u32, lp_data: *const NotifyIconDataW) -> i32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateDIBSection(
            hdc: Hdc,
            pbmi: *const BitmapInfo,
            usage: u32,
            ppv_bits: *mut *mut c_void,
            h_section: *mut c_void,
            offset: u32,
        ) -> Hbitmap;
        fn CreateBitmap(
            n_width: i32,
            n_height: i32,
            n_planes: u32,
            n_bit_count: u32,
            lp_bits: *const c_void,
        ) -> Hbitmap;
        fn DeleteObject(ho: *mut c_void) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassW(lp_wnd_class: *const WndClassW) -> u16;
        fn CreateWindowExW(
            dw_ex_style: u32,
            lp_class_name: *const u16,
            lp_window_name: *const u16,
            dw_style: u32,
            x: i32,
            y: i32,
            n_width: i32,
            n_height: i32,
            h_wnd_parent: Hwnd,
            h_menu: Hmenu,
            h_instance: Hmodule,
            lp_param: *const c_void,
        ) -> Hwnd;
        fn DestroyWindow(hwnd: Hwnd) -> i32;
        fn DefWindowProcW(hwnd: Hwnd, msg: u32, w_param: usize, l_param: isize) -> isize;
        fn GetMessageW(lp_msg: *mut Msg, hwnd: Hwnd, w_msg_min: u32, w_msg_max: u32) -> i32;
        fn TranslateMessage(lp_msg: *const Msg) -> i32;
        fn DispatchMessageW(lp_msg: *const Msg) -> isize;
        fn PostMessageW(hwnd: Hwnd, msg: u32, w_param: usize, l_param: isize) -> i32;
        fn PostQuitMessage(n_exit_code: i32);
        fn GetWindowLongPtrW(hwnd: Hwnd, n_index: i32) -> isize;
        fn SetWindowLongPtrW(hwnd: Hwnd, n_index: i32, dw_new_long: isize) -> isize;
        fn RegisterWindowMessageW(lp_string: *const u16) -> u32;
        fn CreateIconIndirect(piconinfo: *const IconInfo) -> Hicon;
        fn DestroyIcon(h_icon: Hicon) -> i32;
        fn CreatePopupMenu() -> Hmenu;
        fn DestroyMenu(h_menu: Hmenu) -> i32;
        fn AppendMenuW(
            h_menu: Hmenu,
            u_flags: u32,
            u_id_new_item: usize,
            lp_new_item: *const u16,
        ) -> i32;
        fn SetMenuDefaultItem(h_menu: Hmenu, u_item: u32, f_by_pos: u32) -> i32;
        fn TrackPopupMenuEx(
            h_menu: Hmenu,
            u_flags: u32,
            x: i32,
            y: i32,
            hwnd: Hwnd,
            lptpm: *const c_void,
        ) -> i32;
        fn GetCursorPos(lp_point: *mut Point) -> i32;
        fn SetForegroundWindow(hwnd: Hwnd) -> i32;
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn dist_to_circle(x: f32, y: f32, cx: f32, cy: f32, r: f32) -> f32 {
        (x - cx).hypot(y - cy) - r
    }

    fn smooth_alpha(sdf: f32) -> f32 {
        (0.5 - sdf).clamp(0.0, 1.0)
    }

    fn blend(dst: &mut [f32; 4], rgb: [f32; 3], alpha: f32) {
        let a = alpha.clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }
        let inv = 1.0 - a;
        let out_a = a + dst[3] * inv;
        if out_a > 0.0 {
            for i in 0..3 {
                dst[i] = (rgb[i] * a + dst[i] * dst[3] * inv) / out_a;
            }
            dst[3] = out_a;
        }
    }

    /// Generates a crisp 32x32 ARGB HICON matching Orbit's orbital badge branding.
    pub fn create_orbit_hicon() -> *mut c_void {
        const SZ: usize = 32;
        let info = BitmapInfo {
            bmi_header: BitmapInfoHeader {
                bi_size: size_of::<BitmapInfoHeader>() as u32,
                bi_width: SZ as i32,
                bi_height: -(SZ as i32), // top-down DIB
                bi_planes: 1,
                bi_bit_count: 32,
                bi_compression: BI_RGB,
                bi_size_image: 0,
                bi_x_pels_per_meter: 0,
                bi_y_pels_per_meter: 0,
                bi_clr_used: 0,
                bi_clr_important: 0,
            },
            bmi_colors: [RgbQuad {
                blue: 0,
                green: 0,
                red: 0,
                reserved: 0,
            }],
        };

        unsafe {
            let mut bits: *mut c_void = null_mut();
            let color_bmp =
                CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if color_bmp.is_null() || bits.is_null() {
                if !color_bmp.is_null() {
                    DeleteObject(color_bmp);
                }
                return null_mut();
            }

            let slice = std::slice::from_raw_parts_mut(bits.cast::<u8>(), SZ * SZ * 4);
            let center = (SZ as f32) * 0.5;
            let half_box = (SZ as f32) * 0.44;
            let corner_r = (SZ as f32) * 0.22;
            let orbit_r = (SZ as f32) * 0.30;
            let ring_half_w = 1.05;
            let sat1_x = center + orbit_r * (-45.0f32).to_radians().cos();
            let sat1_y = center + orbit_r * (-45.0f32).to_radians().sin();
            let sat2_x = center + orbit_r * (135.0f32).to_radians().cos();
            let sat2_y = center + orbit_r * (135.0f32).to_radians().sin();

            for py in 0..SZ {
                for px in 0..SZ {
                    let x = px as f32 + 0.5;
                    let y = py as f32 + 0.5;
                    let mut col = [0.0f32; 4];

                    // Rounded square tile (#182030 with subtle diagonal gradient)
                    let qx = (x - center).abs() - (half_box - corner_r);
                    let qy = (y - center).abs() - (half_box - corner_r);
                    let rounded_sdf =
                        qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - corner_r;
                    let t = ((x + y) / (2.0 * SZ as f32)).clamp(0.0, 1.0);
                    let bg_r = (28.0 * (1.0 - t) + 16.0 * t) / 255.0;
                    let bg_g = (36.0 * (1.0 - t) + 20.0 * t) / 255.0;
                    let bg_b = (52.0 * (1.0 - t) + 30.0 * t) / 255.0;
                    blend(&mut col, [bg_r, bg_g, bg_b], smooth_alpha(rounded_sdf));

                    // Soft cyan border stroke
                    let border_sdf = (rounded_sdf + 0.45).abs() - 0.45;
                    blend(
                        &mut col,
                        [96.0 / 255.0, 205.0 / 255.0, 255.0 / 255.0],
                        smooth_alpha(border_sdf) * 0.55,
                    );

                    // Two orbital arcs leaving clean gaps around the two satellites
                    let angle = (y - center).atan2(x - center).to_degrees();
                    let in_arc =
                        (-18.0..=108.0).contains(&angle) || angle >= 162.0 || angle <= -72.0;
                    if in_arc {
                        let ring_sdf = (x - center).hypot(y - center) - orbit_r;
                        blend(
                            &mut col,
                            [96.0 / 255.0, 205.0 / 255.0, 255.0 / 255.0],
                            smooth_alpha(ring_sdf.abs() - ring_half_w) * 0.92,
                        );
                    }

                    // Central bright core
                    let core_sdf = dist_to_circle(x, y, center, center, 3.6);
                    blend(
                        &mut col,
                        [240.0 / 255.0, 248.0 / 255.0, 255.0 / 255.0],
                        smooth_alpha(core_sdf),
                    );

                    // Top-right cyan satellite (#60CDFF)
                    let sat1_sdf = dist_to_circle(x, y, sat1_x, sat1_y, 2.5);
                    blend(
                        &mut col,
                        [96.0 / 255.0, 205.0 / 255.0, 255.0 / 255.0],
                        smooth_alpha(sat1_sdf),
                    );

                    // Bottom-left violet satellite (#A78BFA)
                    let sat2_sdf = dist_to_circle(x, y, sat2_x, sat2_y, 2.0);
                    blend(
                        &mut col,
                        [167.0 / 255.0, 139.0 / 255.0, 250.0 / 255.0],
                        smooth_alpha(sat2_sdf),
                    );

                    let idx = (py * SZ + px) * 4;
                    slice[idx] = (col[2] * 255.0).round().clamp(0.0, 255.0) as u8; // B
                    slice[idx + 1] = (col[1] * 255.0).round().clamp(0.0, 255.0) as u8; // G
                    slice[idx + 2] = (col[0] * 255.0).round().clamp(0.0, 255.0) as u8; // R
                    slice[idx + 3] = (col[3] * 255.0).round().clamp(0.0, 255.0) as u8; // A
                }
            }

            let mask_bmp = CreateBitmap(SZ as i32, SZ as i32, 1, 1, null());
            let icon_info = IconInfo {
                f_icon: 1,
                x_hotspot: 0,
                y_hotspot: 0,
                hbm_mask: mask_bmp,
                hbm_color: color_bmp,
            };
            let hicon = CreateIconIndirect(&icon_info);
            DeleteObject(color_bmp);
            if !mask_bmp.is_null() {
                DeleteObject(mask_bmp);
            }
            hicon
        }
    }

    #[cfg(test)]
    pub fn destroy_hicon(hicon: *mut c_void) {
        if !hicon.is_null() {
            unsafe {
                DestroyIcon(hicon);
            }
        }
    }

    struct TrayContext {
        tx: mpsc::Sender<TrayAction>,
        icon: Hicon,
        taskbar_created: u32,
        status: Arc<Mutex<TrayStatus>>,
    }

    pub struct TrayIcon {
        hwnd: isize,
        status: Arc<Mutex<TrayStatus>>,
        thread: Option<JoinHandle<()>>,
    }

    impl TrayIcon {
        pub fn spawn(tx: mpsc::Sender<TrayAction>) -> Option<Self> {
            let status = Arc::new(Mutex::new(TrayStatus::default()));
            let shared = Arc::clone(&status);
            let (ready_tx, ready_rx) = mpsc::sync_channel::<Option<isize>>(1);
            let thread = thread::Builder::new()
                .name("orbit-tray".into())
                .spawn(move || run_tray(tx, shared, ready_tx))
                .ok()?;
            let hwnd = ready_rx.recv().ok().flatten()?;
            Some(Self {
                hwnd,
                status,
                thread: Some(thread),
            })
        }

        pub fn update_status(&self, next: TrayStatus) {
            if let Ok(mut guard) = self.status.lock() {
                *guard = next;
            }
            if self.hwnd != 0 {
                unsafe {
                    PostMessageW(self.hwnd as Hwnd, WM_TRAY_UPDATE, 0, 0);
                }
            }
        }

        pub fn notify_update(&self, version: &str) {
            if self.hwnd == 0 {
                return;
            }
            let body = format!("v{version} 已发布，点击查看更新说明和下载选项。");
            let data = NotifyIconDataW {
                h_wnd: self.hwnd as Hwnd,
                u_flags: NIF_INFO,
                dw_info_flags: NIIF_INFO | NIIF_NOSOUND | NIIF_RESPECT_QUIET_TIME,
                sz_info_title: wide_field("Orbit 发现新版本"),
                sz_info: wide_field(&body),
                ..Default::default()
            };
            unsafe {
                Shell_NotifyIconW(NIM_MODIFY, &data);
            }
        }
    }

    impl Drop for TrayIcon {
        fn drop(&mut self) {
            if self.hwnd != 0 {
                unsafe {
                    PostMessageW(self.hwnd as Hwnd, WM_CLOSE, 0, 0);
                }
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }

    fn notify_data(hwnd: Hwnd, icon: Hicon, status: TrayStatus) -> NotifyIconDataW {
        let tip = format_tooltip(status);
        NotifyIconDataW {
            h_wnd: hwnd,
            u_flags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            u_callback_message: WM_TRAY,
            h_icon: icon,
            sz_tip: wide_field(&tip),
            ..Default::default()
        }
    }

    fn show_context_menu(hwnd: Hwnd, ctx: &TrayContext) {
        let st = ctx.status.lock().map(|g| *g).unwrap_or_default();
        let show_hide = to_wide(if st.visible {
            "隐藏到托盘"
        } else {
            "显示 Orbit"
        });
        let lock_label = to_wide(if st.locked {
            "解除屏幕锁定"
        } else {
            "锁定到屏幕"
        });
        let pin_label = to_wide(if st.pinned {
            "取消窗口置顶"
        } else {
            "钉在桌面最前"
        });
        let update_label = to_wide("检查更新");
        let quit_label = to_wide("退出 Orbit");

        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            AppendMenuW(menu, MF_STRING, ID_SHOW_HIDE, show_hide.as_ptr());
            AppendMenuW(menu, MF_STRING, ID_LOCK, lock_label.as_ptr());
            AppendMenuW(menu, MF_STRING, ID_PIN, pin_label.as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(menu, MF_STRING, ID_CHECK_UPDATE, update_label.as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(menu, MF_STRING, ID_QUIT, quit_label.as_ptr());
            SetMenuDefaultItem(menu, ID_SHOW_HIDE as u32, 0);

            let mut pt = Point::default();
            GetCursorPos(&mut pt);
            SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenuEx(
                menu,
                TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                pt.x,
                pt.y,
                hwnd,
                null(),
            ) as usize;
            PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);

            let action = match cmd {
                ID_SHOW_HIDE => Some(if st.visible {
                    TrayAction::Hide
                } else {
                    TrayAction::Show
                }),
                ID_LOCK => Some(TrayAction::ToggleLock),
                ID_PIN => Some(TrayAction::TogglePin),
                ID_CHECK_UPDATE => Some(TrayAction::CheckUpdates),
                ID_QUIT => Some(TrayAction::Quit),
                _ => None,
            };
            if let Some(a) = action {
                let _ = ctx.tx.send(a);
            }
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: Hwnd,
        msg: u32,
        w_param: usize,
        l_param: isize,
    ) -> isize {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut TrayContext;
        if !ptr.is_null() {
            let ctx = unsafe { &*ptr };
            if msg == WM_TRAY {
                let event = (l_param as u32) & 0xFFFF;
                match event {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                        let _ = ctx.tx.send(TrayAction::ToggleShow);
                    }
                    NIN_BALLOONUSERCLICK => {
                        let _ = ctx.tx.send(TrayAction::ShowUpdate);
                    }
                    WM_RBUTTONUP | WM_CONTEXTMENU => show_context_menu(hwnd, ctx),
                    _ => {}
                }
                return 0;
            }
            if msg == WM_TRAY_UPDATE {
                let st = ctx.status.lock().map(|g| *g).unwrap_or_default();
                let data = notify_data(hwnd, ctx.icon, st);
                unsafe {
                    Shell_NotifyIconW(NIM_MODIFY, &data);
                }
                return 0;
            }
            if ctx.taskbar_created != 0 && msg == ctx.taskbar_created {
                let st = ctx.status.lock().map(|g| *g).unwrap_or_default();
                let data = notify_data(hwnd, ctx.icon, st);
                unsafe {
                    Shell_NotifyIconW(NIM_ADD, &data);
                }
                return 0;
            }
        }
        match msg {
            WM_CLOSE => {
                unsafe {
                    DestroyWindow(hwnd);
                }
                0
            }
            WM_DESTROY => {
                if !ptr.is_null() {
                    let ctx = unsafe { Box::from_raw(ptr) };
                    let data = NotifyIconDataW {
                        h_wnd: hwnd,
                        ..Default::default()
                    };
                    unsafe {
                        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                        Shell_NotifyIconW(NIM_DELETE, &data);
                        if !ctx.icon.is_null() {
                            DestroyIcon(ctx.icon);
                        }
                    }
                }
                unsafe {
                    PostQuitMessage(0);
                }
                0
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, w_param, l_param) },
        }
    }

    fn run_tray(
        tx: mpsc::Sender<TrayAction>,
        status: Arc<Mutex<TrayStatus>>,
        ready: mpsc::SyncSender<Option<isize>>,
    ) {
        let class_name = to_wide("OrbitTrayWindow");
        let window_title = to_wide("OrbitTray");
        let taskbar_msg = to_wide("TaskbarCreated");

        unsafe {
            let wc = WndClassW {
                style: 0,
                lpfn_wnd_proc: Some(wnd_proc),
                cb_cls_extra: 0,
                cb_wnd_extra: 0,
                h_instance: null_mut(),
                h_icon: null_mut(),
                h_cursor: null_mut(),
                hbr_background: null_mut(),
                lpsz_menu_name: null(),
                lpsz_class_name: class_name.as_ptr(),
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                window_title.as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            );
            if hwnd.is_null() {
                let _ = ready.send(None);
                return;
            }
            let icon = create_orbit_hicon();
            let taskbar_created = RegisterWindowMessageW(taskbar_msg.as_ptr());
            let initial_status = status.lock().map(|g| *g).unwrap_or_default();
            let ctx = Box::new(TrayContext {
                tx,
                icon,
                taskbar_created,
                status,
            });
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(ctx) as isize);
            let data = notify_data(hwnd, icon, initial_status);
            if Shell_NotifyIconW(NIM_ADD, &data) == 0 {
                DestroyWindow(hwnd);
                let _ = ready.send(None);
                return;
            }
            let _ = ready.send(Some(hwnd as isize));

            let mut msg = Msg {
                hwnd: null_mut(),
                message: 0,
                w_param: 0,
                l_param: 0,
                time: 0,
                pt: Point::default(),
            };
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{TrayAction, TrayStatus};
    use std::ffi::c_void;
    use std::ptr::null_mut;
    use std::sync::mpsc;

    pub fn create_orbit_hicon() -> *mut c_void {
        null_mut()
    }

    pub fn destroy_hicon(_hicon: *mut c_void) {}

    pub struct TrayIcon;

    impl TrayIcon {
        pub fn spawn(_tx: mpsc::Sender<TrayAction>) -> Option<Self> {
            None
        }

        pub fn update_status(&self, _status: TrayStatus) {}

        pub fn notify_update(&self, _version: &str) {}
    }
}

pub use imp::{TrayIcon, create_orbit_hicon};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_field_keeps_terminator_and_complete_characters() {
        assert_eq!(wide_field::<4>("abcd"), [97, 98, 99, 0]);
        assert_eq!(wide_field::<4>("ab🚀"), [97, 98, 0, 0]);
    }

    #[test]
    fn format_tooltip_reflects_active_counts() {
        assert_eq!(
            format_tooltip(TrayStatus::default()),
            "Orbit · AI 任务桌面组件"
        );
        assert_eq!(
            format_tooltip(TrayStatus {
                running_count: 2,
                waiting_count: 1,
                ..Default::default()
            }),
            "Orbit · 2 进行中 · 1 待确认"
        );
        assert_eq!(
            format_tooltip(TrayStatus {
                waiting_count: 3,
                ..Default::default()
            }),
            "Orbit · 3 待确认"
        );
    }

    #[cfg(all(windows, target_pointer_width = "64"))]
    #[test]
    fn notify_icon_data_w_size_matches_win32_abi() {
        assert_eq!(size_of::<imp::NotifyIconDataW>(), 976);
    }

    #[cfg(windows)]
    #[test]
    fn creates_and_destroys_orbit_hicon() {
        let icon = create_orbit_hicon();
        assert!(
            !icon.is_null(),
            "create_orbit_hicon should return valid HICON"
        );
        imp::destroy_hicon(icon);
    }
}

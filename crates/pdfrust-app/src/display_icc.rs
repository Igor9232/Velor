//! Display ICC colour management for the window's active monitor.
//!
//! Queries the monitor's assigned ICC/ICM profile (via Win32 GDI/ICM on
//! Windows) and builds a `33 × 33 × 33` sRGB-to-monitor 3D LUT via
//! [`pdfrust_scene::prepress::build_display_lut`]. Standard sRGB monitors and
//! HDR/PQ/HLG profiles are detected and bypassed cleanly so SDR rendering stays
//! exact and zero-overhead, while calibrated wide-gamut studio displays (Adobe
//! RGB, Display P3, hardware-calibrated EIZO/BenQ/Dell monitors) map page
//! pixels accurately into the monitor's gamut without oversaturation.

use std::path::PathBuf;

/// Tracks the monitor and ICC profile currently applied to the window.
#[derive(Default)]
pub struct DisplayColor {
    /// `(monitor_device_name, icc_profile_path)` of the last synced monitor.
    last_key: Option<(String, Option<PathBuf>)>,
}

impl DisplayColor {
    /// Inspect the monitor hosting `hwnd`.
    ///
    /// Returns:
    /// - `None` if the monitor and its ICC profile did not change (no work).
    /// - `Some(None)` if the monitor changed to sRGB, has no SDR profile, or
    ///   uses an identity profile (clears any active 3D LUT).
    /// - `Some(Some((size, rgba)))` if a non-identity SDR display 3D LUT should
    ///   be uploaded to the GPU compositor and prepress renderer.
    pub fn sync(&mut self, hwnd: isize) -> Option<Option<(u32, Vec<u8>)>> {
        #[cfg(windows)]
        {
            if hwnd == 0 {
                return None;
            }
            let key = monitor_icc_for_hwnd(hwnd)?;
            if self.last_key.as_ref() == Some(&key) {
                return None;
            }
            let (device, path) = key.clone();
            self.last_key = Some(key);
            let Some(path) = path else {
                log::info!("display colour: {device} has no ICC profile (using sRGB)");
                return Some(None);
            };
            let Ok(bytes) = std::fs::read(&path) else {
                log::warn!("display colour: could not read {} for {device}", path.display());
                return Some(None);
            };
            let Some(lut) = pdfrust_scene::prepress::build_display_lut(&bytes, pdfrust_scene::prepress::DISPLAY_LUT_SIZE) else {
                log::info!("display colour: skipping non-SDR/unusable profile {} on {device} (using sRGB)", path.display());
                return Some(None);
            };
            let name = lut.description.as_deref().unwrap_or("unnamed profile");
            if lut.is_identity {
                log::info!("display colour: {device} -> {name} (sRGB identity, GPU LUT bypassed)");
                Some(None)
            } else {
                log::info!("display colour: {device} -> {name} ({}³ GPU 3D LUT active)", lut.size);
                Some(Some((lut.size, lut.rgba)))
            }
        }
        #[cfg(not(windows))]
        {
            let _ = hwnd;
            None
        }
    }
}

#[cfg(windows)]
fn monitor_icc_for_hwnd(hwnd: isize) -> Option<(String, Option<PathBuf>)> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    const MONITOR_DEFAULTTONEAREST: u32 = 2;
    const CCHDEVICENAME: usize = 32;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct RectW {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct MonitorInfoExW {
        cb_size: u32,
        rc_monitor: RectW,
        rc_work: RectW,
        dw_flags: u32,
        sz_device: [u16; CCHDEVICENAME],
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn MonitorFromWindow(hwnd: isize, dw_flags: u32) -> isize;
        fn GetMonitorInfoW(hmonitor: isize, lpmi: *mut MonitorInfoExW) -> i32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateDCW(
            pwsz_driver: *const u16,
            pwsz_device: *const u16,
            psz_port: *const u16,
            pdm: *const std::ffi::c_void,
        ) -> isize;
        fn DeleteDC(hdc: isize) -> i32;
        fn GetICMProfileW(hdc: isize, p_buf_size: *mut u32, psz_filename: *mut u16) -> i32;
    }

    // SAFETY: Win32 GDI/User32 queries on a valid HWND; handles are checked
    // for zero and the DC is always deleted before returning.
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if hmon == 0 {
            return None;
        }
        let mut info = MonitorInfoExW {
            cb_size: std::mem::size_of::<MonitorInfoExW>() as u32,
            rc_monitor: RectW { left: 0, top: 0, right: 0, bottom: 0 },
            rc_work: RectW { left: 0, top: 0, right: 0, bottom: 0 },
            dw_flags: 0,
            sz_device: [0u16; CCHDEVICENAME],
        };
        if GetMonitorInfoW(hmon, &mut info) == 0 {
            return None;
        }
        let dev_len = info.sz_device.iter().position(|&c| c == 0).unwrap_or(CCHDEVICENAME);
        let device = String::from_utf16_lossy(&info.sz_device[..dev_len]);

        let hdc = CreateDCW(std::ptr::null(), info.sz_device.as_ptr(), std::ptr::null(), std::ptr::null());
        if hdc == 0 {
            return Some((device, None));
        }
        let mut buf = vec![0u16; 512];
        let mut cap = buf.len() as u32;
        let mut ok = GetICMProfileW(hdc, &mut cap, buf.as_mut_ptr());
        if ok == 0 && cap as usize > buf.len() && cap <= 32768 {
            buf.resize(cap as usize, 0);
            ok = GetICMProfileW(hdc, &mut cap, buf.as_mut_ptr());
        }
        DeleteDC(hdc);

        if ok == 0 {
            return Some((device, None));
        }
        let path_len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if path_len == 0 {
            return Some((device, None));
        }
        let path = PathBuf::from(OsString::from_wide(&buf[..path_len]));
        Some((device, Some(path)))
    }
}

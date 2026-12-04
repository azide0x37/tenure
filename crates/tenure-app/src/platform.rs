//! The few things that need the operating system directly. Windows is the product; the other
//! branches exist so the interface can be developed and screenshotted elsewhere.

use std::path::Path;

/// Whether the user has turned off "Show animations in Windows".
pub fn reduce_motion() -> bool {
    #[cfg(windows)]
    return win::reduce_motion();
    #[cfg(not(windows))]
    false
}

/// Installed memory in bytes.
pub fn physical_memory() -> u64 {
    #[cfg(windows)]
    if let Some(bytes) = win::physical_memory() {
        return bytes;
    }
    16 << 30
}

/// Colour the native title bar to match the window layer. `rgb` is 0xRRGGBB.
pub fn tint_title_bar(frame: &eframe::Frame, dark: bool, rgb: u32) {
    #[cfg(windows)]
    win::tint_title_bar(frame, dark, rgb);
    #[cfg(not(windows))]
    let _ = (frame, dark, rgb);
}

/// Show a file in the system file manager.
pub fn reveal(path: &Path) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg("-R").arg(path).spawn();
    #[cfg(windows)]
    win::reveal(path);
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = path;
}

/// Make `println!` reach the terminal the program was started from. The release binary is a
/// GUI-subsystem program, so Windows gives it no console of its own.
pub fn attach_console() {
    #[cfg(windows)]
    win::attach_console();
}

/// Tell the user something went wrong before there is a window to say it in.
pub fn fatal(message: &str) {
    eprintln!("tenure: {message}");
    #[cfg(windows)]
    win::message_box("Tenure", message);
}

#[cfg(windows)]
mod win {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::OnceLock;

    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HWND, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows_sys::Win32::System::Console::{AttachConsole, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows_sys::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        LoadImageW, MessageBoxW, SendMessageW, SystemParametersInfoW, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, MB_ICONERROR, MB_OK,
        SM_CXICON, SM_CXSMICON, SPI_GETCLIENTAREAANIMATION, WM_SETICON,
    };

    fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
        s.as_ref().encode_wide().chain([0]).collect()
    }

    pub fn reduce_motion() -> bool {
        let mut animate = 1i32;
        // SAFETY: SPI_GETCLIENTAREAANIMATION writes one BOOL to the pointer.
        let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&mut animate as *mut i32).cast(), 0) };
        ok != 0 && animate == 0
    }

    pub fn physical_memory() -> Option<u64> {
        // SAFETY: MEMORYSTATUSEX is plain data; dwLength must be set before the call.
        unsafe {
            let mut status: MEMORYSTATUSEX = std::mem::zeroed();
            status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
            (GlobalMemoryStatusEx(&mut status) != 0).then_some(status.ullTotalPhys)
        }
    }

    fn hwnd(frame: &eframe::Frame) -> Option<HWND> {
        match frame.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(h.hwnd.get() as HWND),
            _ => None,
        }
    }

    pub fn tint_title_bar(frame: &eframe::Frame, dark: bool, rgb: u32) {
        let Some(hwnd) = hwnd(frame) else { return };
        let set = |attribute: i32, value: u32| {
            // SAFETY: every attribute used here takes a 4-byte BOOL or COLORREF.
            unsafe { DwmSetWindowAttribute(hwnd, attribute as u32, (&value as *const u32).cast(), 4) }
        };
        // Attribute 20 since Windows 10 20H1; 19 before it. Unknown attributes just fail.
        if set(DWMWA_USE_IMMERSIVE_DARK_MODE, dark as u32) != 0 {
            set(19, dark as u32);
        }
        // Windows 11 only (fails harmlessly on 10): caption the colour of the window layer,
        // with the interface's primary text colour. COLORREF is 0x00BBGGRR.
        let colorref = |rgb: u32| (rgb & 0xFF) << 16 | (rgb & 0xFF00) | (rgb >> 16) & 0xFF;
        set(DWMWA_CAPTION_COLOR, colorref(rgb));
        set(DWMWA_TEXT_COLOR, colorref(if dark { 0xF2F2F5 } else { 0x1B1B20 }));
        set_icons(hwnd);
    }

    /// The window icon from the executable's own resources, at the exact sizes for the
    /// window's DPI: the hand-tuned 16-48 px images instead of a scaled-down 256 px one.
    fn set_icons(hwnd: HWND) {
        static ICONS: OnceLock<Option<(isize, isize)>> = OnceLock::new();
        let icons = ICONS.get_or_init(|| {
            // SAFETY: plain Win32 calls; the icon (resource id 1, see build.rs) lives as long as
            // the process, which is why it is loaded once and never destroyed.
            unsafe {
                let dpi = GetDpiForWindow(hwnd).max(96);
                let module = GetModuleHandleW(std::ptr::null());
                let load = |metric| {
                    let size = GetSystemMetricsForDpi(metric, dpi);
                    LoadImageW(module, 1 as _, IMAGE_ICON, size, size, LR_DEFAULTCOLOR) as isize
                };
                let (big, small) = (load(SM_CXICON), load(SM_CXSMICON));
                (big != 0 && small != 0).then_some((big, small))
            }
        });
        if let Some((big, small)) = *icons {
            // SAFETY: WM_SETICON takes an HICON in lParam; the window is ours.
            unsafe {
                SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, big);
                SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, small);
            }
        }
    }

    /// Open the folder in Explorer with the file selected. The shell call takes the path as one
    /// string, so spaces and commas need no quoting; it runs on its own thread because COM
    /// start-up and the shell can take a moment.
    pub fn reveal(path: &Path) {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let _ = std::thread::Builder::new().name("reveal".into()).spawn(move || {
            let w = wide(&path);
            // SAFETY: COM is initialised for this thread and released before it ends; the
            // item list is freed after use.
            let shown = unsafe {
                let com = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
                let pidl = ILCreateFromPathW(w.as_ptr());
                let shown = !pidl.is_null() && SHOpenFolderAndSelectItems(pidl, 0, std::ptr::null(), 0) >= 0;
                if !pidl.is_null() {
                    ILFree(pidl);
                }
                if com >= 0 {
                    CoUninitialize();
                }
                shown
            };
            if !shown {
                // Explorer splits its arguments on commas; quoting the path keeps it whole.
                use std::os::windows::process::CommandExt;
                let mut arg = std::ffi::OsString::from("/select,\"");
                arg.push(path.as_os_str());
                arg.push("\"");
                let _ = std::process::Command::new("explorer.exe").raw_arg(arg).spawn();
            }
        });
    }

    /// Attach to the parent's console when there is one (started from cmd or PowerShell) and
    /// standard output is not already redirected. Started from Explorer there is no parent
    /// console, the call fails, and no console window appears.
    pub fn attach_console() {
        // SAFETY: plain Win32 calls on this process's standard handles.
        unsafe {
            let out = GetStdHandle(STD_OUTPUT_HANDLE);
            if !out.is_null() && out != INVALID_HANDLE_VALUE {
                return; // redirected to a file or pipe: keep it
            }
            if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
                return;
            }
            let conout = wide("CONOUT$");
            let h = CreateFileW(conout.as_ptr(), GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut());
            if h != INVALID_HANDLE_VALUE {
                SetStdHandle(STD_OUTPUT_HANDLE, h);
                let err = GetStdHandle(STD_ERROR_HANDLE);
                if err.is_null() || err == INVALID_HANDLE_VALUE {
                    SetStdHandle(STD_ERROR_HANDLE, h);
                }
            }
        }
    }

    pub fn message_box(title: &str, text: &str) {
        let (title, text) = (wide(title), wide(text));
        // SAFETY: both strings are NUL-terminated UTF-16 that outlive the call.
        unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR) };
    }
}

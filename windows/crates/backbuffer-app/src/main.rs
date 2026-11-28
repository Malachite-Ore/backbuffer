#![deny(warnings)]
#![windows_subsystem = "windows"]

use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Once;

use backbuffer_app::console_ui::{draw_console_ui, ConsoleAction, ConsoleTelemetry, ConsoleUiState};
use backbuffer_app::d3d11_egui::D3D11EguiHost;
use backbuffer_app::hotkeys::{register_global_hotkey, unregister_global_hotkey};
use backbuffer_capture::capture_wgc::enumerate_capturable_windows;
use backbuffer_capture::coordinator::CaptureCoordinator;
use backbuffer_core::model::{CaptureSettings, CaptureTargetKind, EngineState};
use backbuffer_core::settings::{sync_windows_run_entry, AppPaths, SettingsStore};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{SetProcessWorkingSetSizeEx, SETPROCESSWORKINGSETSIZEEX_FLAGS};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, ReleaseMutex};
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetWindowLongPtrW, LoadIconW, PeekMessageW, PostQuitMessage,
    RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, SetWindowLongPtrW,
    TrackPopupMenu, TranslateMessage, WaitMessage, CREATESTRUCTW, GWLP_USERDATA, IDI_APPLICATION,
    MF_STRING, MSG, PM_REMOVE, SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD,
    WM_APP, WM_DESTROY, WM_DISPLAYCHANGE, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_RBUTTONUP, WNDCLASSW,
};

const HOTKEY_SAVE_ID: i32 = 1;
const WM_TRAY_ICON: u32 = WM_APP + 1;

const CMD_OPEN: usize = 1001;
const CMD_SAVE_CLIP: usize = 1002;
const CMD_TOGGLE_PAUSE: usize = 1003;
const CMD_OPEN_MASTERS: usize = 1004;
const CMD_QUIT: usize = 1005;

static REGISTER_TRAY_CLASS: Once = Once::new();
static OPEN_CONSOLE_FLAG: AtomicBool = AtomicBool::new(false);
static QUIT_FLAG: AtomicBool = AtomicBool::new(false);
static SAVE_CLIP_FLAG: AtomicBool = AtomicBool::new(false);
static TOGGLE_PAUSE_FLAG: AtomicBool = AtomicBool::new(false);
static DISPLAY_CHANGED_FLAG: AtomicBool = AtomicBool::new(false);

struct TrayState {
    wm_show_existing: u32,
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let start_minimized = args.iter().any(|a| a == "--minimized");

    let mutex_name = w!("Local\\io.malachiteore.backbuffer.win");
    let mutex = unsafe { CreateMutexW(None, false, mutex_name) };
    let already_running = unsafe { GetLastError() == ERROR_ALREADY_EXISTS };

    let wm_show_existing = unsafe { RegisterWindowMessageW(w!("BackbufferShowExistingInstance")) };
    if already_running {
        if wm_show_existing != 0 {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                    Some(HWND(0xFFFF as *mut c_void)),
                    wm_show_existing,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
        if let Ok(h) = mutex {
            unsafe {
                let _ = ReleaseMutex(h);
            }
        }
        return;
    }

    let mut settings = SettingsStore::load_from(&AppPaths::settings_path());

    let mut startup_error: Option<String> = None;
    let mut coordinator = match CaptureCoordinator::start(settings.clone()) {
        Ok(c) => Some(c),
        Err(e) => {
            startup_error = Some(e.to_string());
            None
        }
    };

    let tray_hwnd = create_tray_window(wm_show_existing).expect("Failed to create tray window");
    add_tray_icon(tray_hwnd);
    let _ = register_global_hotkey(tray_hwnd, HOTKEY_SAVE_ID, &settings.hotkey);

    let mut console_host: Option<D3D11EguiHost> = None;
    let mut console_state: Option<ConsoleUiState> = None;
    let mut current_target = CaptureTargetKind::FullDisplay;

    if !start_minimized {
        OPEN_CONSOLE_FLAG.store(true, Ordering::Relaxed);
    } else {
        unsafe {
            let _ = SetProcessWorkingSetSizeEx(
                GetCurrentProcess(),
                usize::MAX,
                usize::MAX,
                SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
            );
        }
    }

    while !QUIT_FLAG.load(Ordering::Relaxed) {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, Some(tray_hwnd), 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        if DISPLAY_CHANGED_FLAG.swap(false, Ordering::Relaxed) {
            if let Some(coord) = &mut coordinator {
                coord.notify_display_change();
            }
        }

        if SAVE_CLIP_FLAG.swap(false, Ordering::Relaxed) {
            if let Some(coord) = &coordinator {
                coord.save_clip_async(AppPaths::masters_dir());
            }
        }

        if TOGGLE_PAUSE_FLAG.swap(false, Ordering::Relaxed) {
            if let Some(coord) = &mut coordinator {
                let paused = matches!(coord.stats().state, EngineState::Paused);
                coord.set_paused(!paused);
            }
        }

        if OPEN_CONSOLE_FLAG.swap(false, Ordering::Relaxed) && console_host.is_none() {
            let windows_list = enumerate_capturable_windows()
                .into_iter()
                .map(|w| (w.hwnd_raw, w.title))
                .collect();
            let telemetry = current_telemetry(coordinator.as_ref(), startup_error.as_deref());
            let target = current_target.clone();
            if let Ok(host) = D3D11EguiHost::create("Backbuffer", 780, 560, true) {
                console_host = Some(host);
                console_state = Some(ConsoleUiState::new(
                    settings.clone(),
                    telemetry,
                    windows_list,
                    target,
                ));
            }
        }

        if let (Some(host), Some(ui_state)) = (console_host.as_mut(), console_state.as_mut()) {
            ui_state.telemetry = current_telemetry(coordinator.as_ref(), startup_error.as_deref());
            match host.render_frame(|ui| draw_console_ui(ui, ui_state)) {
                Ok(true) => {
                    for action in ui_state.take_actions() {
                        match action {
                            ConsoleAction::SaveClipNow => {
                                if let Some(coord) = &coordinator {
                                    coord.save_clip_async(AppPaths::masters_dir());
                                }
                            }
                            ConsoleAction::TogglePause => {
                                if let Some(coord) = &mut coordinator {
                                    let paused = matches!(coord.stats().state, EngineState::Paused);
                                    coord.set_paused(!paused);
                                }
                            }
                            ConsoleAction::OpenMastersFolder => {
                                open_folder(&AppPaths::masters_dir());
                            }
                            ConsoleAction::RefreshWindows => {
                                ui_state.windows_list = enumerate_capturable_windows()
                                    .into_iter()
                                    .map(|w| (w.hwnd_raw, w.title))
                                    .collect();
                            }
                            ConsoleAction::SelectTarget(target) => {
                                current_target = target.clone();
                                if let Some(coord) = &mut coordinator {
                                    coord.set_target(target);
                                }
                            }
                            ConsoleAction::ApplySettings(new_settings) => {
                                handle_settings_update(
                                    tray_hwnd,
                                    &mut settings,
                                    new_settings,
                                    coordinator.as_mut(),
                                );
                            }
                            ConsoleAction::Quit => {
                                QUIT_FLAG.store(true, Ordering::Relaxed);
                            }
                        }
                    }
                }
                Ok(false) | Err(_) => {
                    if let Some(h) = console_host.take() {
                        h.teardown();
                    }
                    console_state = None;
                }
            }
        } else {
            unsafe {
                let _ = WaitMessage();
            }
        }
    }

    if let Some(h) = console_host.take() {
        h.teardown();
    }
    unregister_global_hotkey(tray_hwnd, HOTKEY_SAVE_ID);
    remove_tray_icon(tray_hwnd);
    unsafe {
        let _ = DestroyWindow(tray_hwnd);
    }
    if let Ok(h) = mutex {
        unsafe {
            let _ = ReleaseMutex(h);
        }
    }
}

fn current_telemetry(
    coordinator: Option<&CaptureCoordinator>,
    startup_error: Option<&str>,
) -> ConsoleTelemetry {
    if let Some(coord) = coordinator {
        let s = coord.stats();
        ConsoleTelemetry {
            state: s.state,
            active_fps: s.active_fps,
            gpu_name: s.gpu_name,
            capture_strategy: s.capture_strategy,
            hdr_tonemap_active: s.hdr_tonemap_active,
        }
    } else {
        ConsoleTelemetry {
            state: EngineState::Error(
                startup_error
                    .unwrap_or("CaptureCoordinator unavailable")
                    .to_string(),
            ),
            active_fps: 0.0,
            gpu_name: "Unknown GPU".to_string(),
            capture_strategy: "None".to_string(),
            hdr_tonemap_active: false,
        }
    }
}

fn handle_settings_update(
    tray_hwnd: HWND,
    current: &mut CaptureSettings,
    new_settings: CaptureSettings,
    coordinator: Option<&mut CaptureCoordinator>,
) {
    if new_settings.hotkey != current.hotkey {
        unregister_global_hotkey(tray_hwnd, HOTKEY_SAVE_ID);
        let _ = register_global_hotkey(tray_hwnd, HOTKEY_SAVE_ID, &new_settings.hotkey);
    }
    if new_settings.start_with_windows != current.start_with_windows {
        if let Ok(exe) = std::env::current_exe() {
            let _ = sync_windows_run_entry(new_settings.start_with_windows, &exe);
        }
    }
    *current = new_settings.clone();
    let _ = SettingsStore::save_to(&AppPaths::settings_path(), current);
    if let Some(coord) = coordinator {
        coord.update_settings(new_settings);
    }
}

fn open_folder(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let wide: Vec<u16> = dir
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

fn create_tray_window(wm_show_existing: u32) -> Result<HWND, String> {
    let hinstance = unsafe { GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))? };
    let class_name = w!("BackbufferTrayMessageWindow");

    REGISTER_TRAY_CLASS.call_once(|| unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });

    let state = Box::new(TrayState { wm_show_existing });
    let ptr = Box::into_raw(state);

    unsafe {
        CreateWindowExW(
            Default::default(),
            class_name,
            w!("BackbufferTray"),
            Default::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            Some(ptr as *const c_void),
        )
        .map_err(|e| format!("CreateWindowExW tray: {e}"))
    }
}

fn add_tray_icon(hwnd: HWND) {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY_ICON,
        hIcon: unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() },
        ..Default::default()
    };
    let tip: Vec<u16> = "Backbuffer".encode_utf16().collect();
    let len = tip.len().min(nid.szTip.len() - 1);
    nid.szTip[..len].copy_from_slice(&tip[..len]);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn remove_tray_icon(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == windows::Win32::UI::WindowsAndMessaging::WM_CREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return LRESULT(0);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TrayState;
    if !ptr.is_null() {
        let state = &*ptr;
        if state.wm_show_existing != 0 && msg == state.wm_show_existing {
            OPEN_CONSOLE_FLAG.store(true, Ordering::Relaxed);
            return LRESULT(0);
        }
    }

    match msg {
        WM_HOTKEY => {
            if wparam.0 as i32 == HOTKEY_SAVE_ID {
                SAVE_CLIP_FLAG.store(true, Ordering::Relaxed);
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            DISPLAY_CHANGED_FLAG.store(true, Ordering::Relaxed);
            LRESULT(0)
        }
        WM_TRAY_ICON => {
            let ev = lparam.0 as u32;
            if ev == WM_LBUTTONDBLCLK {
                OPEN_CONSOLE_FLAG.store(true, Ordering::Relaxed);
            } else if ev == WM_RBUTTONUP {
                show_tray_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if !ptr.is_null() {
                drop(Box::from_raw(ptr));
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn show_tray_menu(hwnd: HWND) {
    if let Ok(menu) = CreatePopupMenu() {
        let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN, w!("Open Backbuffer"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_SAVE_CLIP, w!("Save Clip Now"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_TOGGLE_PAUSE, w!("Pause / Resume"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN_MASTERS, w!("Open Masters Folder"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, w!("Quit"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);

        match cmd.0 as usize {
            CMD_OPEN => OPEN_CONSOLE_FLAG.store(true, Ordering::Relaxed),
            CMD_SAVE_CLIP => SAVE_CLIP_FLAG.store(true, Ordering::Relaxed),
            CMD_TOGGLE_PAUSE => TOGGLE_PAUSE_FLAG.store(true, Ordering::Relaxed),
            CMD_OPEN_MASTERS => {
                open_folder(&AppPaths::masters_dir());
            }
            CMD_QUIT => QUIT_FLAG.store(true, Ordering::Relaxed),
            _ => {}
        }
    }
}

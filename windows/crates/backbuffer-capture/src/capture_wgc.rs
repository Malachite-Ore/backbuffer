use crate::CaptureError;
use crate::capture_dxgi::{AcquiredFrame, CaptureSelectionStrategy, CaptureSource};
use crate::d3d11_device::NvidiaGpuDevice;
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetWindowLongW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsWindowVisible, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, GUID, HSTRING, HRESULT, IInspectable, IUnknown, Interface};

#[link(name = "d3d11")]
unsafe extern "system" {
    fn CreateDirect3D11DeviceFromDXGIDevice(
        dxgiDevice: *mut c_void,
        graphicsDevice: *mut *mut c_void,
    ) -> HRESULT;
}

const IID_DIRECT3D_DXGI_INTERFACE_ACCESS: GUID =
    GUID::from_u128(0xA9B3D012_3DF2_4EE3_B8D1_8695F457D3C1);

unsafe fn dxgi_interface_from_surface<T: Interface>(surface: &IInspectable) -> Result<T, CaptureError> {
    let mut access_ptr: *mut c_void = std::ptr::null_mut();
    unsafe {
        surface
            .query(&IID_DIRECT3D_DXGI_INTERFACE_ACCESS, &mut access_ptr)
            .ok()?;
    }
    #[repr(C)]
    struct Vtbl {
        _base: [usize; 3],
        get_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    }
    let vtbl = unsafe { &**(access_ptr as *const *const Vtbl) };
    let mut out: *mut c_void = std::ptr::null_mut();
    let hr = unsafe { (vtbl.get_interface)(access_ptr, &T::IID, &mut out) };
    let _access: IUnknown = unsafe { IUnknown::from_raw(access_ptr) };
    hr.ok()?;
    Ok(unsafe { T::from_raw(out) })
}

#[derive(Debug, Clone)]
pub struct CapturableWindow {
    pub hwnd_raw: isize,
    pub pid: u32,
    pub title: String,
    pub exe_name: String,
}

unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let list = unsafe { &mut *(lparam.0 as *mut Vec<CapturableWindow>) };
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            return BOOL(1);
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err()
            || (rect.right - rect.left) <= 0
            || (rect.bottom - rect.top) <= 0
        {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == std::process::id() {
            return BOOL(1);
        }
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return BOOL(1);
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        if copied <= 0 {
            return BOOL(1);
        }
        let title = String::from_utf16_lossy(&buf[..copied as usize]);
        if title.trim().is_empty() {
            return BOOL(1);
        }
        list.push(CapturableWindow {
            hwnd_raw: hwnd.0 as isize,
            pid,
            title,
            exe_name: String::new(),
        });
    }
    BOOL(1)
}

pub fn enumerate_capturable_windows() -> Vec<CapturableWindow> {
    let mut list = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(enum_windows_cb), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

pub struct WgcCaptureSource {
    frame_pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    closed: Arc<AtomicBool>,
    size: (u32, u32),
    strategy: CaptureSelectionStrategy,
}

unsafe impl Send for WgcCaptureSource {}

impl WgcCaptureSource {
    pub fn for_window(gpu: &NvidiaGpuDevice, hwnd_raw: isize) -> Result<Self, CaptureError> {
        let interop: IGraphicsCaptureItemInterop =
            windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem =
            unsafe { interop.CreateForWindow(HWND(hwnd_raw as *mut _)) }?;
        Self::from_item(gpu, item, CaptureSelectionStrategy::WgcExplicitWindow, false)
    }

    pub fn for_primary_monitor(
        gpu: &NvidiaGpuDevice,
        hmonitor_raw: isize,
        is_hdr: bool,
    ) -> Result<Self, CaptureError> {
        let interop: IGraphicsCaptureItemInterop =
            windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        #[repr(C)]
        struct Vtbl {
            _base: [usize; 3],
            _create_for_window: usize,
            create_for_monitor: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *const GUID,
                *mut *mut c_void,
            ) -> HRESULT,
        }
        let interop_ptr = interop.as_raw();
        let vtbl = unsafe { &**(interop_ptr as *const *const Vtbl) };
        let mut raw_item: *mut c_void = std::ptr::null_mut();
        unsafe {
            (vtbl.create_for_monitor)(
                interop_ptr,
                hmonitor_raw as *mut c_void,
                &GraphicsCaptureItem::IID,
                &mut raw_item,
            )
            .ok()?;
        }
        let item: GraphicsCaptureItem = unsafe { GraphicsCaptureItem::from_raw(raw_item) };
        Self::from_item(gpu, item, CaptureSelectionStrategy::WgcOptimusFallback, is_hdr)
    }

    fn from_item(
        gpu: &NvidiaGpuDevice,
        item: GraphicsCaptureItem,
        strategy: CaptureSelectionStrategy,
        is_hdr: bool,
    ) -> Result<Self, CaptureError> {
        let dxgi_device: IDXGIDevice = gpu.device.cast()?;
        let mut raw_d3d: *mut c_void = std::ptr::null_mut();
        unsafe {
            CreateDirect3D11DeviceFromDXGIDevice(dxgi_device.as_raw(), &mut raw_d3d).ok()?;
        }
        let inspectable: IInspectable = unsafe { IInspectable::from_raw(raw_d3d) };
        let d3d_device: IDirect3DDevice = inspectable.cast()?;

        let item_size = item.Size()?;
        let size = (item_size.Width.max(2) as u32, item_size.Height.max(2) as u32);

        let pix_fmt = if is_hdr {
            DirectXPixelFormat::R16G16B16A16Float
        } else {
            DirectXPixelFormat::B8G8R8A8UIntNormalized
        };
        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &d3d_device,
            pix_fmt,
            2,
            item_size,
        )?;
        let session = frame_pool.CreateCaptureSession(&item)?;
        // Hide the yellow Windows Graphics Capture border on Windows 11 (build 20348+).
        // Older Windows 10 builds return E_NOINTERFACE from IGraphicsCaptureSession3, so ignore errors.
        let _ = session.SetIsBorderRequired(false);

        let closed = Arc::new(AtomicBool::new(false));
        let closed_clone = Arc::clone(&closed);
        let _ = item.Closed(&TypedEventHandler::new(move |_, _| {
            closed_clone.store(true, Ordering::Release);
            Ok(())
        }));

        session.StartCapture()?;

        Ok(Self {
            frame_pool,
            session,
            closed,
            size,
            strategy,
        })
    }

    /// Returns whether Windows reports the WGC capture border as active (`Some(false)` on Windows 11+).
    pub fn is_border_required(&self) -> Option<bool> {
        self.session.IsBorderRequired().ok()
    }

    pub fn format_display_title() -> HSTRING {
        HSTRING::from("Display")
    }
}

impl CaptureSource for WgcCaptureSource {
    fn acquire_frame(&mut self, _timeout_ms: u32) -> Result<AcquiredFrame<'_>, CaptureError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(CaptureError::TargetClosed);
        }
        match self.frame_pool.TryGetNextFrame() {
            Ok(frame) => {
                let surface = frame.Surface()?;
                let surface_insp: IInspectable = surface.cast()?;
                let texture: ID3D11Texture2D = unsafe { dxgi_interface_from_surface(&surface_insp) }?;
                let qpc_hns = frame.SystemRelativeTime()?.Duration;
                Ok(AcquiredFrame::Frame {
                    texture,
                    is_hdr_scrgb: false,
                    sdr_white_nits: 80.0,
                    qpc_hns,
                    _marker: std::marker::PhantomData,
                })
            }
            Err(_) => Ok(AcquiredFrame::Timeout),
        }
    }

    fn release_frame(&mut self) -> Result<(), CaptureError> {
        Ok(())
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn strategy(&self) -> CaptureSelectionStrategy {
        self.strategy
    }

    fn source_size(&self) -> (u32, u32) {
        self.size
    }
}

impl Drop for WgcCaptureSource {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
    }
}

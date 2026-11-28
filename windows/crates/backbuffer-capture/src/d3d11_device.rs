use crate::CaptureError;
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, DXGI_ERROR_NOT_FOUND,
};
use windows::core::Interface;

const NVIDIA_VENDOR_ID: u32 = 0x10DE;

pub struct NvidiaGpuDevice {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub adapter_luid: LUID,
    pub description: String,
}

pub fn is_same_adapter_luid(a: LUID, b: LUID) -> bool {
    a.LowPart == b.LowPart && a.HighPart == b.HighPart
}

fn enable_multithread_protection(device: &ID3D11Device) {
    if let Ok(mt) = device.cast::<ID3D11Multithread>() {
        unsafe {
            let _ = mt.SetMultithreadProtected(true);
        }
    }
}

impl NvidiaGpuDevice {
    pub fn create_first_nvidia() -> Result<Self, CaptureError> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }?;
        let mut idx = 0u32;
        loop {
            let adapter: IDXGIAdapter1 = match unsafe { factory.EnumAdapters1(idx) } {
                Ok(a) => a,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => {
                    return Err(CaptureError::UnsupportedGpu(
                        "No NVIDIA (0x10DE) DXGI adapter found".to_string(),
                    ));
                }
                Err(e) => return Err(CaptureError::Windows(e)),
            };
            idx += 1;

            let desc = unsafe { adapter.GetDesc1() }?;
            if desc.VendorId != NVIDIA_VENDOR_ID {
                continue;
            }

            let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            let flags = (D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT).0;

            unsafe {
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    windows::Win32::Foundation::HMODULE::default(),
                    windows::Win32::Graphics::Direct3D11::D3D11_CREATE_DEVICE_FLAG(flags),
                    Some(&feature_levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )?;
            }

            let device = device.ok_or_else(|| {
                CaptureError::Graphics("D3D11CreateDevice returned null device".to_string())
            })?;
            let context = context.ok_or_else(|| {
                CaptureError::Graphics("D3D11CreateDevice returned null context".to_string())
            })?;
            enable_multithread_protection(&device);

            let end = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let description = String::from_utf16_lossy(&desc.Description[..end]);

            return Ok(Self {
                device,
                context,
                adapter_luid: desc.AdapterLuid,
                description,
            });
        }
    }

    pub fn create_warp_for_tests() -> Result<Self, CaptureError> {
        let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT.0;

        let res = unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                windows::Win32::Foundation::HMODULE::default(),
                windows::Win32::Graphics::Direct3D11::D3D11_CREATE_DEVICE_FLAG(flags),
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };

        if res.is_err() {
            // Fallback to hardware if WARP is unavailable
            unsafe {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    windows::Win32::Foundation::HMODULE::default(),
                    windows::Win32::Graphics::Direct3D11::D3D11_CREATE_DEVICE_FLAG(flags),
                    Some(&feature_levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )?;
            }
        }

        let device = device.ok_or_else(|| {
            CaptureError::Graphics("WARP D3D11CreateDevice returned null device".to_string())
        })?;
        let context = context.ok_or_else(|| {
            CaptureError::Graphics("WARP D3D11CreateDevice returned null context".to_string())
        })?;
        enable_multithread_protection(&device);

        Ok(Self {
            device,
            context,
            adapter_luid: LUID {
                LowPart: 0,
                HighPart: 0,
            },
            description: "Microsoft Basic Render Driver (WARP)".to_string(),
        })
    }

    pub fn check_device_removed(&self) -> Result<(), CaptureError> {
        let reason = unsafe { self.device.GetDeviceRemovedReason() };
        if reason.is_err() {
            return Err(CaptureError::DeviceRemoved(format!("{reason:?}")));
        }
        Ok(())
    }
}

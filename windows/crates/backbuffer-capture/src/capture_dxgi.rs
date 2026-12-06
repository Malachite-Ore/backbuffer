use crate::CaptureError;
use crate::d3d11_device::{NvidiaGpuDevice, is_same_adapter_luid};
use windows::Win32::Foundation::{HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_CPU_ACCESS_WRITE,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAP_WRITE_DISCARD,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DYNAMIC,
    D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16B16A16_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_FOUND,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1,
    IDXGIOutput, IDXGIOutput1, IDXGIOutput5, IDXGIOutputDuplication,
};
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::core::{Interface, PCWSTR};

const NVIDIA_VENDOR_ID: u32 = 0x10DE;
const WINDOWS_BORDERLESS_WGC_MIN_BUILD: u32 = 20348;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureSelectionStrategy {
    DxgiDuplication,
    DxgiOptimusIgpu,
    WgcOptimusFallback,
    WgcExplicitWindow,
}

pub fn choose_display_strategy(
    output_adapter_luid: LUID,
    nv_adapter_luid: LUID,
) -> CaptureSelectionStrategy {
    if is_same_adapter_luid(output_adapter_luid, nv_adapter_luid) {
        CaptureSelectionStrategy::DxgiDuplication
    } else {
        CaptureSelectionStrategy::WgcOptimusFallback
    }
}

/// Selects the optimal Optimus full-display strategy based on the Windows build number.
///
/// Matches the `20348` build threshold used in `audio_wasapi::supports_process_loopback`:
/// - Windows 11 / Server 2022 (`build >= 20348`): WGC supports `SetIsBorderRequired(false)`,
///   so keep zero-copy borderless `WgcOptimusFallback`.
/// - Windows 10 (`build < 20348`): WGC forces a yellow border, so prefer `DxgiOptimusIgpu`
///   (DXGI Desktop Duplication on the display-owning iGPU copied onto the NVIDIA device).
pub fn choose_optimus_display_strategy(windows_build: u32) -> CaptureSelectionStrategy {
    if windows_build >= WINDOWS_BORDERLESS_WGC_MIN_BUILD {
        CaptureSelectionStrategy::WgcOptimusFallback
    } else {
        CaptureSelectionStrategy::DxgiOptimusIgpu
    }
}

fn read_build_number_from_registry() -> Option<u32> {
    let subkey: Vec<u16> = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\0"
        .encode_utf16()
        .collect();
    let value_name: Vec<u16> = "CurrentBuildNumber\0".encode_utf16().collect();
    let mut buf = [0u16; 64];
    let mut cb_data = (buf.len() * std::mem::size_of::<u16>()) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value_name.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut cb_data),
        )
    };
    if status.is_err() {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let text = String::from_utf16_lossy(&buf[..end]);
    text.trim().parse::<u32>().ok()
}

/// Returns the true Windows OS build number (e.g., `19045` on Windows 10 22H2, `22631`/`26100`
/// on Windows 11) via `RtlGetVersion`, with a `CurrentBuildNumber` registry fallback.
pub fn current_windows_build_number() -> u32 {
    #[repr(C)]
    struct RtlOsVersionInfoW {
        dw_os_version_info_size: u32,
        dw_major_version: u32,
        dw_minor_version: u32,
        dw_build_number: u32,
        dw_platform_id: u32,
        sz_csd_version: [u16; 128],
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(lp_version_information: *mut RtlOsVersionInfoW) -> i32;
    }

    let mut info = RtlOsVersionInfoW {
        dw_os_version_info_size: std::mem::size_of::<RtlOsVersionInfoW>() as u32,
        dw_major_version: 0,
        dw_minor_version: 0,
        dw_build_number: 0,
        dw_platform_id: 0,
        sz_csd_version: [0u16; 128],
    };

    let status = unsafe { RtlGetVersion(&mut info) };
    if status == 0 && info.dw_build_number > 0 {
        return info.dw_build_number;
    }
    read_build_number_from_registry().unwrap_or(0)
}

fn bytes_per_pixel(format: DXGI_FORMAT) -> Result<usize, CaptureError> {
    match format {
        DXGI_FORMAT_B8G8R8A8_UNORM
        | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
        | DXGI_FORMAT_R8G8B8A8_UNORM
        | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
        | DXGI_FORMAT_R10G10B10A2_UNORM => Ok(4),
        DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_UNORM => Ok(8),
        other => Err(CaptureError::Graphics(format!(
            "Unsupported DXGI format for cross-device transfer: {other:?}"
        ))),
    }
}

struct MappedSubresourceGuard<'a> {
    context: &'a ID3D11DeviceContext,
    resource: &'a ID3D11Texture2D,
}

impl Drop for MappedSubresourceGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            self.context.Unmap(self.resource, 0);
        }
    }
}

/// Copies `src_texture` (resident on `src_device`) through a `D3D11_USAGE_STAGING` texture on
/// `src_device` into a `D3D11_USAGE_DYNAMIC` shader-resource texture on `dst_device`.
///
/// Automatically reallocates `staging_tex` and `dst_tex` whenever the source dimensions or DXGI
/// format change, and respects `RowPitch` on both mapped textures.
pub fn transfer_cross_device_frame(
    src_device: &ID3D11Device,
    src_context: &ID3D11DeviceContext,
    src_texture: &ID3D11Texture2D,
    staging_tex: &mut Option<ID3D11Texture2D>,
    dst_device: &ID3D11Device,
    dst_context: &ID3D11DeviceContext,
    dst_tex: &mut Option<ID3D11Texture2D>,
) -> Result<ID3D11Texture2D, CaptureError> {
    let mut src_desc = D3D11_TEXTURE2D_DESC::default();
    unsafe {
        src_texture.GetDesc(&mut src_desc);
    }
    if src_desc.Width == 0 || src_desc.Height == 0 {
        return Err(CaptureError::Graphics(
            "Source texture has zero dimensions".to_string(),
        ));
    }
    let bpp = bytes_per_pixel(src_desc.Format)?;

    let needs_staging = match staging_tex.as_ref() {
        Some(existing) => {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            unsafe {
                existing.GetDesc(&mut d);
            }
            d.Width != src_desc.Width || d.Height != src_desc.Height || d.Format != src_desc.Format
        }
        None => true,
    };
    if needs_staging {
        *staging_tex = None;
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: src_desc.Width,
            Height: src_desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: src_desc.Format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut created: Option<ID3D11Texture2D> = None;
        unsafe {
            src_device.CreateTexture2D(&staging_desc, None, Some(&mut created))?;
        }
        *staging_tex = Some(created.ok_or_else(|| {
            CaptureError::Graphics("CreateTexture2D returned null staging texture".to_string())
        })?);
    }

    let needs_dst = match dst_tex.as_ref() {
        Some(existing) => {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            unsafe {
                existing.GetDesc(&mut d);
            }
            d.Width != src_desc.Width || d.Height != src_desc.Height || d.Format != src_desc.Format
        }
        None => true,
    };
    if needs_dst {
        *dst_tex = None;
        let dst_desc = D3D11_TEXTURE2D_DESC {
            Width: src_desc.Width,
            Height: src_desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: src_desc.Format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
        };
        let mut created: Option<ID3D11Texture2D> = None;
        unsafe {
            dst_device.CreateTexture2D(&dst_desc, None, Some(&mut created))?;
        }
        *dst_tex = Some(created.ok_or_else(|| {
            CaptureError::Graphics("CreateTexture2D returned null destination texture".to_string())
        })?);
    }

    let staging = staging_tex.as_ref().unwrap();
    let dst = dst_tex.as_ref().unwrap();

    unsafe {
        src_context.CopySubresourceRegion(staging, 0, 0, 0, 0, src_texture, 0, None);
    }

    let mut src_mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe {
        src_context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut src_mapped))?;
    }
    let _src_guard = MappedSubresourceGuard {
        context: src_context,
        resource: staging,
    };

    let mut dst_mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe {
        dst_context.Map(dst, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut dst_mapped))?;
    }
    let _dst_guard = MappedSubresourceGuard {
        context: dst_context,
        resource: dst,
    };

    let width = src_desc.Width as usize;
    let height = src_desc.Height as usize;
    let row_bytes = width
        .checked_mul(bpp)
        .ok_or_else(|| CaptureError::Graphics("Cross-device row byte size overflow".to_string()))?;
    let src_pitch = src_mapped.RowPitch as usize;
    let dst_pitch = dst_mapped.RowPitch as usize;

    if src_mapped.pData.is_null() || dst_mapped.pData.is_null() {
        return Err(CaptureError::Graphics(
            "Mapped cross-device texture returned null data pointer".to_string(),
        ));
    }
    if src_pitch < row_bytes || dst_pitch < row_bytes {
        return Err(CaptureError::Graphics(format!(
            "Mapped RowPitch smaller than row bytes (src={src_pitch}, dst={dst_pitch}, row_bytes={row_bytes})"
        )));
    }

    unsafe {
        let src_base = src_mapped.pData as *const u8;
        let dst_base = dst_mapped.pData as *mut u8;
        if src_pitch == row_bytes && dst_pitch == row_bytes {
            std::ptr::copy_nonoverlapping(src_base, dst_base, row_bytes * height);
        } else {
            for y in 0..height {
                std::ptr::copy_nonoverlapping(
                    src_base.add(y * src_pitch),
                    dst_base.add(y * dst_pitch),
                    row_bytes,
                );
            }
        }
    }

    drop(_dst_guard);
    drop(_src_guard);

    Ok(dst.clone())
}

pub enum AcquiredFrame<'a> {
    Frame {
        texture: ID3D11Texture2D,
        is_hdr_scrgb: bool,
        sdr_white_nits: f32,
        qpc_hns: i64,
        _marker: std::marker::PhantomData<&'a ()>,
    },
    Timeout,
}

pub trait CaptureSource: Send {
    fn acquire_frame(&mut self, timeout_ms: u32) -> Result<AcquiredFrame<'_>, CaptureError>;
    fn release_frame(&mut self) -> Result<(), CaptureError>;
    fn is_closed(&self) -> bool;
    fn strategy(&self) -> CaptureSelectionStrategy;
    fn source_size(&self) -> (u32, u32);
    fn refresh_hdr_metadata(&mut self) {}
}

pub struct DxgiDuplicationSource {
    dupl: IDXGIOutputDuplication,
    size: (u32, u32),
    is_hdr: bool,
    sdr_white_nits: f32,
    frame_acquired: bool,
}

unsafe impl Send for DxgiDuplicationSource {}

impl DxgiDuplicationSource {
    pub fn new(gpu: &NvidiaGpuDevice, output_index: u32) -> Result<Self, CaptureError> {
        let dxgi_device: IDXGIDevice = gpu.device.cast()?;
        let adapter = unsafe { dxgi_device.GetAdapter() }?;
        let output: IDXGIOutput = unsafe { adapter.EnumOutputs(output_index) }?;
        let output5: IDXGIOutput5 = output.cast()?;

        let formats = [DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM];
        let dupl = unsafe { output5.DuplicateOutput1(&gpu.device, 0, &formats) }?;

        let is_hdr = false;
        let sdr_white_nits = 80.0f32;
        let mut size = (1920u32, 1080u32);
        let dupl_desc = unsafe { dupl.GetDesc() };
        if dupl_desc.ModeDesc.Width > 0 && dupl_desc.ModeDesc.Height > 0 {
            size = (dupl_desc.ModeDesc.Width, dupl_desc.ModeDesc.Height);
        }

        Ok(Self {
            dupl,
            size,
            is_hdr,
            sdr_white_nits,
            frame_acquired: false,
        })
    }
}

impl CaptureSource for DxgiDuplicationSource {
    fn acquire_frame(&mut self, timeout_ms: u32) -> Result<AcquiredFrame<'_>, CaptureError> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        let res = unsafe { self.dupl.AcquireNextFrame(timeout_ms, &mut info, &mut resource) };
        match res {
            Ok(()) => {
                self.frame_acquired = true;
                let res = resource.ok_or_else(|| {
                    CaptureError::Graphics("AcquireNextFrame returned null resource".to_string())
                })?;
                let texture: ID3D11Texture2D = res.cast()?;
                let mut tex_desc = Default::default();
                unsafe {
                    texture.GetDesc(&mut tex_desc);
                }
                let is_hdr_scrgb = tex_desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT || self.is_hdr;
                Ok(AcquiredFrame::Frame {
                    texture,
                    is_hdr_scrgb,
                    sdr_white_nits: self.sdr_white_nits,
                    qpc_hns: info.LastPresentTime,
                    _marker: std::marker::PhantomData,
                })
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => Ok(AcquiredFrame::Timeout),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => Err(CaptureError::AccessLost),
            Err(e) => Err(CaptureError::Windows(e)),
        }
    }

    fn release_frame(&mut self) -> Result<(), CaptureError> {
        if self.frame_acquired {
            self.frame_acquired = false;
            unsafe {
                self.dupl.ReleaseFrame()?;
            }
        }
        Ok(())
    }

    fn is_closed(&self) -> bool {
        false
    }

    fn strategy(&self) -> CaptureSelectionStrategy {
        CaptureSelectionStrategy::DxgiDuplication
    }

    fn source_size(&self) -> (u32, u32) {
        self.size
    }
}

fn create_igpu_duplication(
    nv_adapter_luid: LUID,
) -> Result<(ID3D11Device, ID3D11DeviceContext, IDXGIOutputDuplication), CaptureError> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }?;
    let mut adapter_idx = 0u32;
    let mut last_err: Option<CaptureError> = None;

    loop {
        let adapter: IDXGIAdapter1 = match unsafe { factory.EnumAdapters1(adapter_idx) } {
            Ok(a) => a,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(e) => return Err(CaptureError::Windows(e)),
        };
        adapter_idx += 1;

        let desc = unsafe { adapter.GetDesc1() }?;
        let is_software = (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0;
        if is_software
            || desc.VendorId == NVIDIA_VENDOR_ID
            || is_same_adapter_luid(desc.AdapterLuid, nv_adapter_luid)
        {
            continue;
        }

        // Collect outputs on this non-NVIDIA adapter starting at output 0.
        let mut outputs: Vec<IDXGIOutput> = Vec::new();
        let mut out_idx = 0u32;
        loop {
            match unsafe { adapter.EnumOutputs(out_idx) } {
                Ok(o) => {
                    outputs.push(o);
                    out_idx += 1;
                }
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => {
                    last_err = Some(CaptureError::Windows(e));
                    break;
                }
            }
        }
        if outputs.is_empty() {
            continue;
        }

        let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut igpu_device: Option<ID3D11Device> = None;
        let mut igpu_context: Option<ID3D11DeviceContext> = None;
        let create_res = unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut igpu_device),
                None,
                Some(&mut igpu_context),
            )
        };
        if let Err(e) = create_res {
            last_err = Some(CaptureError::Windows(e));
            continue;
        }

        let (Some(igpu_device), Some(igpu_context)) = (igpu_device, igpu_context) else {
            last_err = Some(CaptureError::Graphics(
                "D3D11CreateDevice returned null iGPU device or context".to_string(),
            ));
            continue;
        };

        if let Ok(mt) = igpu_device.cast::<ID3D11Multithread>() {
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }

        for output in &outputs {
            match duplicate_output_on_device(output, &igpu_device) {
                Ok(dupl) => return Ok((igpu_device, igpu_context, dupl)),
                Err(e) => last_err = Some(e),
            }
        }
    }

    Err(last_err.unwrap_or_else(|| {
        CaptureError::Graphics(
            "No non-NVIDIA DXGI adapter owning a desktop output found".to_string(),
        )
    }))
}

fn duplicate_output_on_device(
    output: &IDXGIOutput,
    device: &ID3D11Device,
) -> Result<IDXGIOutputDuplication, CaptureError> {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetThreadDpiAwarenessContext(dpiContext: isize) -> isize;
    }
    // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = -4
    // DuplicateOutput1 requires Per-Monitor DPI awareness on scaled displays.
    let prev_dpi = unsafe { SetThreadDpiAwarenessContext(-4) };

    let formats = [DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM];
    let result = if let Ok(output5) = output.cast::<IDXGIOutput5>() {
        match unsafe { output5.DuplicateOutput1(device, 0, &formats) } {
            Ok(dupl) => Ok(dupl),
            Err(_) => {
                let output1: IDXGIOutput1 = output.cast()?;
                unsafe { output1.DuplicateOutput(device) }.map_err(CaptureError::Windows)
            }
        }
    } else {
        let output1: IDXGIOutput1 = output.cast()?;
        unsafe { output1.DuplicateOutput(device) }.map_err(CaptureError::Windows)
    };

    if prev_dpi != 0 {
        unsafe {
            let _ = SetThreadDpiAwarenessContext(prev_dpi);
        }
    }
    result
}

/// Borderless full-display DXGI Desktop Duplication source for Windows 10 Optimus laptops.
///
/// Captures desktop output 0 on the display-owning iGPU via DXGI Desktop Duplication, copies
/// each frame to an iGPU staging texture, and transfers pixel data into a shader-resource
/// texture on the NVIDIA D3D11 device so NVENC can encode without WGC's forced yellow border.
pub struct DxgiOptimusIgpuSource {
    igpu_device: ID3D11Device,
    igpu_context: ID3D11DeviceContext,
    dupl: IDXGIOutputDuplication,
    nv_device: ID3D11Device,
    nv_context: ID3D11DeviceContext,
    staging_tex: Option<ID3D11Texture2D>,
    nv_tex: Option<ID3D11Texture2D>,
    size: (u32, u32),
    is_hdr: bool,
    sdr_white_nits: f32,
    frame_acquired: bool,
}

unsafe impl Send for DxgiOptimusIgpuSource {}

impl DxgiOptimusIgpuSource {
    pub fn new(gpu: &NvidiaGpuDevice) -> Result<Self, CaptureError> {
        let (igpu_device, igpu_context, dupl) = create_igpu_duplication(gpu.adapter_luid)?;

        let mut size = (1920u32, 1080u32);
        let dupl_desc = unsafe { dupl.GetDesc() };
        if dupl_desc.ModeDesc.Width > 0 && dupl_desc.ModeDesc.Height > 0 {
            size = (dupl_desc.ModeDesc.Width, dupl_desc.ModeDesc.Height);
        }

        let sdr_white_nits = crate::hdr_tonemap::query_sdr_white_level_nits(&[]);

        Ok(Self {
            igpu_device,
            igpu_context,
            dupl,
            nv_device: gpu.device.clone(),
            nv_context: gpu.context.clone(),
            staging_tex: None,
            nv_tex: None,
            size,
            is_hdr: false,
            sdr_white_nits,
            frame_acquired: false,
        })
    }
}

impl CaptureSource for DxgiOptimusIgpuSource {
    fn acquire_frame(&mut self, timeout_ms: u32) -> Result<AcquiredFrame<'_>, CaptureError> {
        if self.frame_acquired {
            let _ = self.release_frame();
        }
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        let res = unsafe { self.dupl.AcquireNextFrame(timeout_ms, &mut info, &mut resource) };
        match res {
            Ok(()) => {
                self.frame_acquired = true;
                let res = match resource {
                    Some(r) => r,
                    None => {
                        let _ = self.release_frame();
                        return Err(CaptureError::Graphics(
                            "AcquireNextFrame returned null resource".to_string(),
                        ));
                    }
                };
                let igpu_texture: ID3D11Texture2D = match res.cast() {
                    Ok(t) => t,
                    Err(e) => {
                        let _ = self.release_frame();
                        return Err(CaptureError::Windows(e));
                    }
                };
                let mut tex_desc = D3D11_TEXTURE2D_DESC::default();
                unsafe {
                    igpu_texture.GetDesc(&mut tex_desc);
                }
                if tex_desc.Width > 0 && tex_desc.Height > 0 {
                    self.size = (tex_desc.Width, tex_desc.Height);
                }
                let is_hdr_scrgb = tex_desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT || self.is_hdr;

                let nv_texture = match transfer_cross_device_frame(
                    &self.igpu_device,
                    &self.igpu_context,
                    &igpu_texture,
                    &mut self.staging_tex,
                    &self.nv_device,
                    &self.nv_context,
                    &mut self.nv_tex,
                ) {
                    Ok(t) => t,
                    Err(e) => {
                        let _ = self.release_frame();
                        return Err(e);
                    }
                };

                Ok(AcquiredFrame::Frame {
                    texture: nv_texture,
                    is_hdr_scrgb,
                    sdr_white_nits: self.sdr_white_nits,
                    qpc_hns: info.LastPresentTime,
                    _marker: std::marker::PhantomData,
                })
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => Ok(AcquiredFrame::Timeout),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => Err(CaptureError::AccessLost),
            Err(e) => Err(CaptureError::Windows(e)),
        }
    }

    fn release_frame(&mut self) -> Result<(), CaptureError> {
        if self.frame_acquired {
            self.frame_acquired = false;
            unsafe {
                self.dupl.ReleaseFrame()?;
            }
        }
        Ok(())
    }

    fn is_closed(&self) -> bool {
        false
    }

    fn strategy(&self) -> CaptureSelectionStrategy {
        CaptureSelectionStrategy::DxgiOptimusIgpu
    }

    fn source_size(&self) -> (u32, u32) {
        self.size
    }

    fn refresh_hdr_metadata(&mut self) {
        self.sdr_white_nits = crate::hdr_tonemap::query_sdr_white_level_nits(&[]);
    }
}

impl Drop for DxgiOptimusIgpuSource {
    fn drop(&mut self) {
        if self.frame_acquired {
            let _ = self.release_frame();
        }
    }
}

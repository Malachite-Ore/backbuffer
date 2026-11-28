use crate::CaptureError;
use crate::d3d11_device::{NvidiaGpuDevice, is_same_adapter_luid};
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIDevice,
    IDXGIOutput, IDXGIOutput5, IDXGIOutputDuplication,
};
use windows::core::Interface;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureSelectionStrategy {
    DxgiDuplication,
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

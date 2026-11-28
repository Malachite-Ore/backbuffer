use crate::CaptureError;
use crate::hdr_tonemap::HdrToneMapper;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

pub struct FrameVideoProcessor {
    tonemapper: HdrToneMapper,
    output_tex: Option<ID3D11Texture2D>,
    output_size: (u32, u32),
}

impl FrameVideoProcessor {
    pub fn new(device: &ID3D11Device) -> Result<Self, CaptureError> {
        Ok(Self {
            tonemapper: HdrToneMapper::new(device)?,
            output_tex: None,
            output_size: (0, 0),
        })
    }

    fn ensure_output_texture(
        &mut self,
        device: &ID3D11Device,
        dst_size: (u32, u32),
    ) -> Result<&ID3D11Texture2D, CaptureError> {
        if self.output_tex.is_none() || self.output_size != dst_size {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: dst_size.0.max(2),
                Height: dst_size.1.max(2),
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex: Option<ID3D11Texture2D> = None;
            unsafe {
                device.CreateTexture2D(&desc, None, Some(&mut tex))?;
            }
            self.output_tex = tex;
            self.output_size = dst_size;
        }
        Ok(self.output_tex.as_ref().unwrap())
    }

    pub fn process_frame(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        is_hdr_scrgb: bool,
        sdr_white_nits: f32,
        dst_size: (u32, u32),
    ) -> Result<&ID3D11Texture2D, CaptureError> {
        let _ = self.ensure_output_texture(device, dst_size)?;
        let dst = self.output_tex.as_ref().unwrap().clone();
        self.tonemapper
            .render_pass(device, context, src, &dst, is_hdr_scrgb, sdr_white_nits)?;
        Ok(self.output_tex.as_ref().unwrap())
    }

    pub fn last_processed_texture(&self) -> Option<&ID3D11Texture2D> {
        self.output_tex.as_ref()
    }
}

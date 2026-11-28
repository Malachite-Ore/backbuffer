use crate::CaptureError;
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_HEADER,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SDR_WHITE_LEVEL,
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
    QueryDisplayConfig,
};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP, ID3DBlob};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BUFFER_DESC, D3D11_COMPARISON_NEVER, D3D11_CPU_ACCESS_WRITE,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SAMPLER_DESC, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DYNAMIC, D3D11_VIEWPORT,
    ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader, ID3D11RenderTargetView,
    ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
};
use windows::core::PCSTR;

const VS_SOURCE: &str = r#"
struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};
VSOut main(uint id : SV_VertexID) {
    VSOut o;
    float2 uv = float2((id << 1) & 2, id & 2);
    o.uv = uv;
    o.pos = float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    return o;
}
"#;

const PS_TONEMAP_SOURCE: &str = r#"
Texture2D<float4> SrcTex : register(t0);
SamplerState LinearSamp : register(s0);
cbuffer Params : register(b0) {
    float sdrWhiteNits;
    float isHdrScrgb;
    float2 _pad;
};

float3 sanitize(float3 c) {
    // Replace NaN/Inf with 0.0 and clamp negative wide-gamut values
    bool3 bad = isnan(c) || isinf(c);
    c = bad ? float3(0.0, 0.0, 0.0) : c;
    return max(c, 0.0);
}

float3 linearToSrgb(float3 c) {
    c = saturate(c);
    float3 lo = c * 12.92;
    float3 hi = 1.055 * pow(c, 1.0 / 2.4) - 0.055;
    return (c <= 0.0031308) ? lo : hi;
}

float4 main(float4 pos : SV_Position, float2 uv : TEXCOORD0) : SV_Target {
    float4 raw = SrcTex.Sample(LinearSamp, uv);
    float3 rgb = sanitize(raw.rgb);
    if (isHdrScrgb > 0.5) {
        // scRGB 1.0 = 80 nits. Normalize by SDR white level so SDR white = 1.0.
        float sdrScale = max(sdrWhiteNits, 80.0) / 80.0;
        float3 norm = rgb / sdrScale;
        // Soft Reinhard-style highlight roll-off above 0.85 to preserve 1000-nit detail
        float peak = max(norm.r, max(norm.g, norm.b));
        if (peak > 0.85) {
            float mappedPeak = 0.85 + (peak - 0.85) / (1.0 + (peak - 0.85) * 0.35);
            // Compress towards 1.0 smoothly without crushing SDR white
            mappedPeak = mappedPeak / (1.0 + max(0.0, mappedPeak - 1.0) * 0.25);
            norm *= (mappedPeak / max(peak, 1e-5));
        }
        rgb = linearToSrgb(norm);
    }
    return float4(saturate(rgb), 1.0);
}
"#;

#[repr(C)]
struct ToneMapParams {
    sdr_white_nits: f32,
    is_hdr_scrgb: f32,
    _pad: [f32; 2],
}

pub fn clamp_sdr_white_level_nits(raw_level: u32) -> f32 {
    if raw_level == 0 {
        return 80.0;
    }
    let nits = (raw_level as f32 / 1000.0) * 80.0;
    nits.clamp(80.0, 480.0)
}

pub fn probe_primary_display_info() -> (isize, bool, f32) {
    let sdr_white_nits = query_sdr_white_level_nits(&[]);
    (0, false, sdr_white_nits)
}

pub fn query_sdr_white_level_nits(_gdi_device_name: &[u16]) -> f32 {
    unsafe {
        let mut num_paths = 0u32;
        let mut num_modes = 0u32;
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut num_paths, &mut num_modes)
            .is_err()
        {
            return 80.0;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); num_paths as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); num_modes as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut num_paths,
            paths.as_mut_ptr(),
            &mut num_modes,
            modes.as_mut_ptr(),
            None,
        )
        .is_err()
        {
            return 80.0;
        }
        for path in paths.iter().take(num_paths as usize) {
            let mut info = DISPLAYCONFIG_SDR_WHITE_LEVEL {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                    size: std::mem::size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                    adapterId: path.targetInfo.adapterId,
                    id: path.targetInfo.id,
                },
                SDRWhiteLevel: 0,
            };
            if DisplayConfigGetDeviceInfo(&mut info.header) == 0 && info.SDRWhiteLevel > 0 {
                return clamp_sdr_white_level_nits(info.SDRWhiteLevel);
            }
        }
    }
    80.0
}

fn compile_shader(source: &str, entry: &str, target: &str) -> Result<ID3DBlob, CaptureError> {
    let mut blob: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    let entry_c = std::ffi::CString::new(entry).unwrap();
    let target_c = std::ffi::CString::new(target).unwrap();
    let res = unsafe {
        D3DCompile(
            source.as_ptr() as *const _,
            source.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(entry_c.as_ptr() as *const u8),
            PCSTR(target_c.as_ptr() as *const u8),
            0,
            0,
            &mut blob,
            Some(&mut err),
        )
    };
    if let Err(e) = res {
        let msg = err
            .map(|b| unsafe {
                let s = std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize());
                String::from_utf8_lossy(s).to_string()
            })
            .unwrap_or_else(|| e.to_string());
        return Err(CaptureError::Shader(msg));
    }
    blob.ok_or_else(|| CaptureError::Shader("D3DCompile returned null blob".to_string()))
}

pub struct HdrToneMapper {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    cbuf: ID3D11Buffer,
}

impl HdrToneMapper {
    pub fn new(device: &ID3D11Device) -> Result<Self, CaptureError> {
        let vs_blob = compile_shader(VS_SOURCE, "main", "vs_5_0")?;
        let ps_blob = compile_shader(PS_TONEMAP_SOURCE, "main", "ps_5_0")?;

        let mut vs: Option<ID3D11VertexShader> = None;
        let mut ps: Option<ID3D11PixelShader> = None;
        unsafe {
            device.CreateVertexShader(
                std::slice::from_raw_parts(
                    vs_blob.GetBufferPointer() as *const u8,
                    vs_blob.GetBufferSize(),
                ),
                None,
                Some(&mut vs),
            )?;
            device.CreatePixelShader(
                std::slice::from_raw_parts(
                    ps_blob.GetBufferPointer() as *const u8,
                    ps_blob.GetBufferSize(),
                ),
                None,
                Some(&mut ps),
            )?;
        }

        let samp_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let mut sampler: Option<ID3D11SamplerState> = None;
        unsafe {
            device.CreateSamplerState(&samp_desc, Some(&mut sampler))?;
        }

        let cbuf_desc = D3D11_BUFFER_DESC {
            ByteWidth: std::mem::size_of::<ToneMapParams>() as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            ..Default::default()
        };
        let mut cbuf: Option<ID3D11Buffer> = None;
        unsafe {
            device.CreateBuffer(&cbuf_desc, None, Some(&mut cbuf))?;
        }

        Ok(Self {
            vs: vs.unwrap(),
            ps: ps.unwrap(),
            sampler: sampler.unwrap(),
            cbuf: cbuf.unwrap(),
        })
    }

    pub fn tonemap(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        dst: &ID3D11Texture2D,
        sdr_white_nits: f32,
    ) -> Result<(), CaptureError> {
        self.render_pass(device, context, src, dst, true, sdr_white_nits)
    }

    pub fn render_pass(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        dst: &ID3D11Texture2D,
        is_hdr_scrgb: bool,
        sdr_white_nits: f32,
    ) -> Result<(), CaptureError> {
        let mut dst_desc = Default::default();
        unsafe {
            dst.GetDesc(&mut dst_desc);
        }

        let mut srv: Option<ID3D11ShaderResourceView> = None;
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        unsafe {
            device.CreateShaderResourceView(src, None, Some(&mut srv))?;
            device.CreateRenderTargetView(dst, None, Some(&mut rtv))?;
        }

        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(&self.cbuf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            let params = mapped.pData as *mut ToneMapParams;
            *params = ToneMapParams {
                sdr_white_nits,
                is_hdr_scrgb: if is_hdr_scrgb { 1.0 } else { 0.0 },
                _pad: [0.0; 2],
            };
            context.Unmap(&self.cbuf, 0);

            let vp = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: dst_desc.Width as f32,
                Height: dst_desc.Height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            context.IASetInputLayout(None);
            context.VSSetShader(&self.vs, None);
            context.PSSetShader(&self.ps, None);
            context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            context.PSSetConstantBuffers(0, Some(&[Some(self.cbuf.clone())]));
            context.PSSetShaderResources(0, Some(&[srv.clone()]));
            context.RSSetViewports(Some(&[vp]));
            context.OMSetRenderTargets(Some(&[rtv.clone()]), None);
            context.Draw(3, 0);

            // Unbind SRV/RTV so dst can be bound as SRV or copied immediately
            context.OMSetRenderTargets(Some(&[None]), None);
            context.PSSetShaderResources(0, Some(&[None]));
        }
        Ok(())
    }
}

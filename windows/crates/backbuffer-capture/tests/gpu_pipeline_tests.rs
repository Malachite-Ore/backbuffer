use backbuffer_capture::d3d11_device::{is_same_adapter_luid, NvidiaGpuDevice};
use backbuffer_capture::hdr_tonemap::{clamp_sdr_white_level_nits, HdrToneMapper};
use backbuffer_capture::video_processor::FrameVideoProcessor;
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};

fn f32_to_f16_bits(v: f32) -> u16 {
    if v.is_nan() {
        return 0x7E00;
    }
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x7FFFFF;
    if exp == 0xFF {
        return sign | 0x7C00 | if mant != 0 { 0x0200 } else { 0 };
    }
    let new_exp = exp - 127 + 15;
    if new_exp >= 31 {
        return sign | 0x7C00;
    }
    if new_exp <= 0 {
        return sign;
    }
    sign | ((new_exp as u16) << 10) | ((mant >> 13) as u16)
}

#[test]
fn luid_equality_rejects_mismatched_adapters() {
    let a = LUID {
        LowPart: 0x1234,
        HighPart: 0,
    };
    let b = LUID {
        LowPart: 0x1234,
        HighPart: 0,
    };
    let c = LUID {
        LowPart: 0x5678,
        HighPart: 0,
    };
    let d = LUID {
        LowPart: 0x1234,
        HighPart: 1,
    };
    assert!(is_same_adapter_luid(a, b));
    assert!(!is_same_adapter_luid(a, c));
    assert!(!is_same_adapter_luid(a, d));
}

#[test]
fn sdr_white_level_clamps_to_safe_nits_range() {
    assert_eq!(clamp_sdr_white_level_nits(0), 80.0);
    assert_eq!(clamp_sdr_white_level_nits(500), 80.0);
    assert_eq!(clamp_sdr_white_level_nits(2500), 200.0);
    assert_eq!(clamp_sdr_white_level_nits(50_000), 480.0);
}

#[test]
fn hdr_tonemap_handles_sdr_white_highlights_negative_gamut_and_nan_on_warp() {
    let gpu = NvidiaGpuDevice::create_warp_for_tests().expect("WARP D3D11 device");
    let mut tonemapper = HdrToneMapper::new(&gpu.device).expect("compile HLSL shader");

    let sdr_white_nits = 200.0f32;
    let sdr_white_scrgb = sdr_white_nits / 80.0; // 2.5

    // 64x64 scRGB texture, 4 regions/columns:
    // x < 16: dark (0.05)
    // 16..32: SDR white (2.5)
    // 32..48: HDR highlight (12.5 = 1000 nits)
    // 48..64: negative wide-gamut (-0.25) on y < 32, NaN on y >= 32
    let mut pixels = vec![0u16; 64 * 64 * 4];
    for y in 0..64 {
        for x in 0..64 {
            let idx = (y * 64 + x) * 4;
            let (r, g, b) = if x < 16 {
                (0.05, 0.05, 0.05)
            } else if x < 32 {
                (sdr_white_scrgb, sdr_white_scrgb, sdr_white_scrgb)
            } else if x < 48 {
                (12.5, 12.5, 12.5)
            } else if y < 32 {
                (-0.25, 0.5, -0.1)
            } else {
                (f32::NAN, f32::NAN, f32::NAN)
            };
            pixels[idx] = f32_to_f16_bits(r);
            pixels[idx + 1] = f32_to_f16_bits(g);
            pixels[idx + 2] = f32_to_f16_bits(b);
            pixels[idx + 3] = f32_to_f16_bits(1.0);
        }
    }

    let src_desc = D3D11_TEXTURE2D_DESC {
        Width: 64,
        Height: 64,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let init_data = D3D11_SUBRESOURCE_DATA {
        pSysMem: pixels.as_ptr() as *const _,
        SysMemPitch: 64 * 8,
        SysMemSlicePitch: 0,
    };
    let mut src_tex: Option<ID3D11Texture2D> = None;
    unsafe {
        gpu.device
            .CreateTexture2D(&src_desc, Some(&init_data), Some(&mut src_tex))
            .expect("create src texture");
    }
    let src_tex = src_tex.unwrap();

    let dst_desc = D3D11_TEXTURE2D_DESC {
        Width: 64,
        Height: 64,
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
    let mut dst_tex: Option<ID3D11Texture2D> = None;
    unsafe {
        gpu.device
            .CreateTexture2D(&dst_desc, None, Some(&mut dst_tex))
            .expect("create dst texture");
    }
    let dst_tex = dst_tex.unwrap();

    tonemapper
        .tonemap(&gpu.device, &gpu.context, &src_tex, &dst_tex, sdr_white_nits)
        .expect("tonemap pass");

    let staging_desc = D3D11_TEXTURE2D_DESC {
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        ..dst_desc
    };
    let mut staging: Option<ID3D11Texture2D> = None;
    unsafe {
        gpu.device
            .CreateTexture2D(&staging_desc, None, Some(&mut staging))
            .expect("create staging");
    }
    let staging = staging.unwrap();

    unsafe {
        gpu.context.CopyResource(&staging, &dst_tex);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        gpu.context
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .expect("map staging");
        let row_pitch = mapped.RowPitch as usize;
        let ptr = mapped.pData as *const u8;

        let sample = |x: usize, y: usize| -> [u8; 4] {
            let offset = y * row_pitch + x * 4;
            [*ptr.add(offset), *ptr.add(offset + 1), *ptr.add(offset + 2), *ptr.add(offset + 3)]
        };

        let dark = sample(8, 8);
        let sdr_white = sample(24, 8);
        let highlight = sample(40, 8);
        let neg_gamut = sample(56, 8);
        let nan_px = sample(56, 48);

        gpu.context.Unmap(&staging, 0);

        // Dark should be > 0 and < SDR white
        assert!(dark[2] > 0 && dark[2] < sdr_white[2], "dark={dark:?}, sdr={sdr_white:?}");
        // SDR white should map cleanly (~200..255) without clipping midtones
        assert!(sdr_white[2] >= 180, "sdr_white={sdr_white:?}");
        // 1000-nit highlight should be >= SDR white (detail preserved, not crushed)
        assert!(highlight[2] >= sdr_white[2], "highlight={highlight:?}, sdr={sdr_white:?}");
        // Negative gamut & NaN must not crash and must produce finite clamped bytes
        assert_eq!(neg_gamut[2], 0, "negative R should clamp to 0: {neg_gamut:?}");
        assert_eq!(nan_px[2], 0, "NaN R should sanitize to 0: {nan_px:?}");
    }
}

#[test]
fn video_processor_handles_midstream_hdr_sdr_flip_and_resize() {
    let gpu = NvidiaGpuDevice::create_warp_for_tests().expect("WARP D3D11 device");
    let mut proc = FrameVideoProcessor::new(&gpu.device).expect("create FrameVideoProcessor");

    let make_tex = |w: u32, h: u32, fmt| -> ID3D11Texture2D {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: fmt,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex = None;
        unsafe {
            gpu.device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .expect("CreateTexture2D");
        }
        tex.unwrap()
    };

    let hdr_tex = make_tex(256, 256, DXGI_FORMAT_R16G16B16A16_FLOAT);
    let sdr_tex = make_tex(256, 256, DXGI_FORMAT_B8G8R8A8_UNORM);

    assert!(proc.last_processed_texture().is_none());

    proc.process_frame(&gpu.device, &gpu.context, &hdr_tex, true, 200.0, (128, 72))
        .expect("HDR -> 128x72");
    assert!(proc.last_processed_texture().is_some());

    proc.process_frame(&gpu.device, &gpu.context, &sdr_tex, false, 80.0, (128, 72))
        .expect("SDR -> 128x72");

    proc.process_frame(&gpu.device, &gpu.context, &hdr_tex, true, 240.0, (192, 108))
        .expect("HDR -> 192x108 resize");
}

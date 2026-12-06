use backbuffer_capture::audio_wasapi::{WasapiAudioCapture, supports_process_loopback};
use backbuffer_capture::capture_dxgi::{
    AcquiredFrame, CaptureSelectionStrategy, CaptureSource, DxgiDuplicationSource,
    DxgiOptimusIgpuSource, choose_display_strategy, choose_optimus_display_strategy,
    current_windows_build_number, transfer_cross_device_frame,
};
use backbuffer_capture::capture_wgc::{WgcCaptureSource, enumerate_capturable_windows};
use backbuffer_capture::d3d11_device::{NvidiaGpuDevice, is_same_adapter_luid};
use backbuffer_core::ring_buffer::RingBufferSink;
use std::sync::Arc;
use std::time::Duration;
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
    ID3D11Device, ID3D11DeviceContext, ID3D11ShaderResourceView, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::core::Interface;

#[test]
fn choose_display_strategy_detects_optimus_luid_mismatch() {
    let a = LUID {
        LowPart: 0x1111,
        HighPart: 0,
    };
    let b = LUID {
        LowPart: 0x2222,
        HighPart: 0,
    };
    assert_eq!(
        choose_display_strategy(a, a),
        CaptureSelectionStrategy::DxgiDuplication
    );
    assert_eq!(
        choose_display_strategy(a, b),
        CaptureSelectionStrategy::WgcOptimusFallback
    );
}

#[test]
fn supports_process_loopback_gates_on_build_20348() {
    assert!(!supports_process_loopback(19045)); // Windows 10 22H2
    assert!(supports_process_loopback(20348)); // Windows Server 2022 / Win11 threshold
    assert!(supports_process_loopback(22631)); // Windows 11
}

#[test]
fn enumerate_capturable_windows_skips_own_pid() {
    let own_pid = std::process::id();
    let windows = enumerate_capturable_windows();
    for w in &windows {
        assert!(!w.title.is_empty(), "empty title should be skipped");
        assert_ne!(w.hwnd_raw, 0);
        // Verify none belong to own_pid
        assert_ne!(w.pid, own_pid);
    }
}

#[test]
#[ignore = "requires live desktop session and audio device"]
fn live_dxgi_and_wasapi_smoke_test() {
    let gpu = NvidiaGpuDevice::create_first_nvidia().expect("NVIDIA GPU");
    if let Ok(mut dxgi) = DxgiDuplicationSource::new(&gpu, 0) {
        let _ = dxgi.acquire_frame(100);
        let _ = dxgi.release_frame();
    }

    let sink = Arc::new(RingBufferSink::new(10 * 10_000_000));
    let audio = WasapiAudioCapture::start(sink).expect("WasapiAudioCapture::start");
    std::thread::sleep(Duration::from_millis(500));
    drop(audio);
}

#[test]
#[ignore = "requires live Windows 11 desktop session and NVIDIA GPU"]
fn live_wgc_disables_yellow_border_on_windows_11() {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MonitorFromPoint(pt: windows::Win32::Foundation::POINT, dwFlags: u32) -> isize;
    }
    let gpu = NvidiaGpuDevice::create_first_nvidia().expect("NVIDIA GPU");
    let hmon = unsafe { MonitorFromPoint(windows::Win32::Foundation::POINT { x: 0, y: 0 }, 1) };
    let wgc = WgcCaptureSource::for_primary_monitor(&gpu, hmon, false)
        .expect("WgcCaptureSource::for_primary_monitor");
    assert_eq!(
        wgc.is_border_required(),
        Some(false),
        "Windows 11 WGC capture session must disable the yellow border"
    );
}

#[test]
fn choose_optimus_display_strategy_prefers_igpu_dxgi_on_win10_and_wgc_on_win11() {
    assert_eq!(
        choose_optimus_display_strategy(19041),
        CaptureSelectionStrategy::DxgiOptimusIgpu
    );
    assert_eq!(
        choose_optimus_display_strategy(19045),
        CaptureSelectionStrategy::DxgiOptimusIgpu
    );
    assert_eq!(
        choose_optimus_display_strategy(20347),
        CaptureSelectionStrategy::DxgiOptimusIgpu
    );
    assert_eq!(
        choose_optimus_display_strategy(20348),
        CaptureSelectionStrategy::WgcOptimusFallback
    );
    assert_eq!(
        choose_optimus_display_strategy(22631),
        CaptureSelectionStrategy::WgcOptimusFallback
    );
    assert_eq!(
        choose_optimus_display_strategy(26100),
        CaptureSelectionStrategy::WgcOptimusFallback
    );

    let detected = current_windows_build_number();
    assert!(
        detected >= 10240,
        "expected a valid Windows 10/11 build number, got {detected}"
    );
}

fn create_populated_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    bpp: usize,
    pixels: &[u8],
) -> ID3D11Texture2D {
    assert_eq!(pixels.len(), width as usize * height as usize * bpp);
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: pixels.as_ptr() as *const _,
        SysMemPitch: (width as usize * bpp) as u32,
        SysMemSlicePitch: 0,
    };
    let mut tex: Option<ID3D11Texture2D> = None;
    unsafe {
        device
            .CreateTexture2D(&desc, Some(&init), Some(&mut tex))
            .expect("CreateTexture2D source");
    }
    tex.expect("non-null source texture")
}

fn readback_texture_tight(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    tex: &ID3D11Texture2D,
    bpp: usize,
) -> (D3D11_TEXTURE2D_DESC, Vec<u8>) {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe {
        tex.GetDesc(&mut desc);
    }
    let staging_desc = D3D11_TEXTURE2D_DESC {
        Width: desc.Width,
        Height: desc.Height,
        MipLevels: 1,
        ArraySize: 1,
        Format: desc.Format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut staging: Option<ID3D11Texture2D> = None;
    unsafe {
        device
            .CreateTexture2D(&staging_desc, None, Some(&mut staging))
            .expect("CreateTexture2D readback staging");
    }
    let staging = staging.expect("non-null readback staging");
    unsafe {
        context.CopySubresourceRegion(&staging, 0, 0, 0, 0, tex, 0, None);
    }
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe {
        context
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .expect("Map readback staging");
    }
    let row_bytes = desc.Width as usize * bpp;
    let pitch = mapped.RowPitch as usize;
    let mut out = vec![0u8; row_bytes * desc.Height as usize];
    unsafe {
        let base = mapped.pData as *const u8;
        for y in 0..desc.Height as usize {
            std::ptr::copy_nonoverlapping(
                base.add(y * pitch),
                out.as_mut_ptr().add(y * row_bytes),
                row_bytes,
            );
        }
        context.Unmap(&staging, 0);
    }
    (desc, out)
}

#[test]
fn cross_device_staging_transfer_copies_pixels_and_handles_resize_on_warp() {
    let dev_a = NvidiaGpuDevice::create_warp_for_tests().expect("WARP device A");
    let dev_b = NvidiaGpuDevice::create_warp_for_tests().expect("WARP device B");

    let mut staging_cache: Option<ID3D11Texture2D> = None;
    let mut dst_cache: Option<ID3D11Texture2D> = None;

    // Pass 1: odd non-aligned BGRA dimensions (17x13) to exercise RowPitch padding
    let (w1, h1) = (17u32, 13u32);
    let mut pattern1 = Vec::with_capacity((w1 * h1 * 4) as usize);
    for y in 0..h1 {
        for x in 0..w1 {
            pattern1.push(((x * 13 + y * 7) & 0xFF) as u8); // B
            pattern1.push(((x * 5 + y * 19) & 0xFF) as u8); // G
            pattern1.push(((x * 23 + y * 3) & 0xFF) as u8); // R
            pattern1.push(0xFF); // A
        }
    }
    let src1 = create_populated_texture(
        &dev_a.device,
        w1,
        h1,
        DXGI_FORMAT_B8G8R8A8_UNORM,
        4,
        &pattern1,
    );
    let dst1 = transfer_cross_device_frame(
        &dev_a.device,
        &dev_a.context,
        &src1,
        &mut staging_cache,
        &dev_b.device,
        &dev_b.context,
        &mut dst_cache,
    )
    .expect("transfer pass 1");

    // Verify SRV creation succeeds on device B (required by FrameVideoProcessor / HdrToneMapper)
    let mut srv: Option<ID3D11ShaderResourceView> = None;
    unsafe {
        dev_b
            .device
            .CreateShaderResourceView(&dst1, None, Some(&mut srv))
            .expect("SRV on destination device B");
    }
    assert!(srv.is_some());

    let (desc1, read1) = readback_texture_tight(&dev_b.device, &dev_b.context, &dst1, 4);
    assert_eq!((desc1.Width, desc1.Height), (w1, h1));
    assert_eq!(desc1.Format, DXGI_FORMAT_B8G8R8A8_UNORM);
    assert_eq!(read1, pattern1);

    // Pass 2: resize to 35x21 BGRA, reusing staging_cache & dst_cache
    let (w2, h2) = (35u32, 21u32);
    let mut pattern2 = Vec::with_capacity((w2 * h2 * 4) as usize);
    for y in 0..h2 {
        for x in 0..w2 {
            pattern2.push(((x * 3 + y * 11 + 42) & 0xFF) as u8);
            pattern2.push(((x * 17 + y * 2 + 99) & 0xFF) as u8);
            pattern2.push(((x * 7 + y * 29 + 13) & 0xFF) as u8);
            pattern2.push(0xEE);
        }
    }
    let src2 = create_populated_texture(
        &dev_a.device,
        w2,
        h2,
        DXGI_FORMAT_B8G8R8A8_UNORM,
        4,
        &pattern2,
    );
    let dst2 = transfer_cross_device_frame(
        &dev_a.device,
        &dev_a.context,
        &src2,
        &mut staging_cache,
        &dev_b.device,
        &dev_b.context,
        &mut dst_cache,
    )
    .expect("transfer pass 2 (resize)");

    let (desc2, read2) = readback_texture_tight(&dev_b.device, &dev_b.context, &dst2, 4);
    assert_eq!((desc2.Width, desc2.Height), (w2, h2));
    assert_eq!(desc2.Format, DXGI_FORMAT_B8G8R8A8_UNORM);
    assert_eq!(read2, pattern2);

    // Pass 3: format change to 11x7 R16G16B16A16_FLOAT (8 bpp HDR scRGB)
    let (w3, h3) = (11u32, 7u32);
    let mut pattern3 = Vec::with_capacity((w3 * h3 * 8) as usize);
    for y in 0..h3 {
        for x in 0..w3 {
            let base = ((y * w3 + x) & 0xFF) as u8;
            pattern3.extend_from_slice(&[
                base,
                0x3C, // ~1.0f16-ish pattern
                base.wrapping_add(1),
                0x38,
                base.wrapping_add(2),
                0x34,
                0x00,
                0x3C,
            ]);
        }
    }
    let src3 = create_populated_texture(
        &dev_a.device,
        w3,
        h3,
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        8,
        &pattern3,
    );
    let dst3 = transfer_cross_device_frame(
        &dev_a.device,
        &dev_a.context,
        &src3,
        &mut staging_cache,
        &dev_b.device,
        &dev_b.context,
        &mut dst_cache,
    )
    .expect("transfer pass 3 (format change)");

    let (desc3, read3) = readback_texture_tight(&dev_b.device, &dev_b.context, &dst3, 8);
    assert_eq!((desc3.Width, desc3.Height), (w3, h3));
    assert_eq!(desc3.Format, DXGI_FORMAT_R16G16B16A16_FLOAT);
    assert_eq!(read3, pattern3);
}

#[test]
#[ignore = "requires live Optimus laptop session with iGPU desktop output + NVIDIA GPU"]
fn live_optimus_igpu_dxgi_captures_frame_onto_nvidia() {
    let gpu = NvidiaGpuDevice::create_first_nvidia().expect("NVIDIA GPU");
    let mut source = DxgiOptimusIgpuSource::new(&gpu).expect("DxgiOptimusIgpuSource::new");
    assert_eq!(source.strategy(), CaptureSelectionStrategy::DxgiOptimusIgpu);

    let mut captured_tex: Option<ID3D11Texture2D> = None;
    for _ in 0..30 {
        match source.acquire_frame(100).expect("acquire_frame") {
            AcquiredFrame::Frame { texture, .. } => {
                captured_tex = Some(texture);
                break;
            }
            AcquiredFrame::Timeout => continue,
        }
    }

    let texture = captured_tex.expect("expected at least one desktop frame from iGPU DXGI");
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe {
        texture.GetDesc(&mut desc);
    }
    assert!(desc.Width > 0 && desc.Height > 0, "invalid frame dimensions");
    assert_eq!(source.source_size(), (desc.Width, desc.Height));

    // Confirm the returned texture genuinely belongs to the NVIDIA D3D11 device
    let tex_dev = unsafe { texture.GetDevice() }.expect("texture.GetDevice");
    let dxgi_dev: IDXGIDevice = tex_dev.cast().expect("IDXGIDevice cast");
    let adapter = unsafe { dxgi_dev.GetAdapter() }.expect("GetAdapter");
    let adapter_desc = unsafe { adapter.GetDesc() }.expect("GetDesc");
    assert!(
        is_same_adapter_luid(adapter_desc.AdapterLuid, gpu.adapter_luid),
        "captured texture must reside on the NVIDIA D3D11 device"
    );

    // Confirm the NVIDIA device can bind it as an SRV for video processing / NVENC
    let mut srv: Option<ID3D11ShaderResourceView> = None;
    unsafe {
        gpu.device
            .CreateShaderResourceView(&texture, None, Some(&mut srv))
            .expect("CreateShaderResourceView on NVIDIA device");
    }
    assert!(srv.is_some());

    source.release_frame().expect("release_frame");
}

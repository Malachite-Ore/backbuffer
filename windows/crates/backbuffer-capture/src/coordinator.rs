use crate::CaptureError;
use crate::audio_wasapi::{WasapiAudioCapture, qpc_hns};
use crate::capture_dxgi::{AcquiredFrame, CaptureSelectionStrategy, CaptureSource};
use crate::d3d11_device::NvidiaGpuDevice;
use crate::encoder_nvenc::{EncoderConfig, NvencEncoder, VideoEncoder};
use crate::video_processor::FrameVideoProcessor;
use backbuffer_core::model::{
    CaptureSettings, CaptureTargetKind, EngineState, bitrate_pair, compute_target_dimensions,
};
use backbuffer_core::muxer::{MuxConfig, default_clip_filename, mux_snapshot_to_mp4};
use backbuffer_core::ring_buffer::{PacketSink, RingBufferSink};
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct CoordinatorStats {
    pub state: EngineState,
    pub buffered_seconds: f64,
    pub ram_bytes: u64,
    pub active_fps: f32,
    pub gpu_name: String,
    pub capture_strategy: String,
    pub hdr_tonemap_active: bool,
}

enum CoordinatorCmd {
    UpdateSettings(CaptureSettings),
    SetTarget(CaptureTargetKind),
    SetPaused(bool),
    RefreshHdr,
}

pub struct CaptureCoordinator {
    stop: Arc<AtomicBool>,
    stats: Arc<Mutex<CoordinatorStats>>,
    sink: Arc<RingBufferSink>,
    settings: Arc<Mutex<CaptureSettings>>,
    active_dst_size: Arc<Mutex<(u32, u32)>>,
    _audio: Option<WasapiAudioCapture>,
    cmd_tx: std::sync::mpsc::Sender<CoordinatorCmd>,
    thread: Option<JoinHandle<()>>,
}

impl CaptureCoordinator {
    pub fn start(settings: CaptureSettings) -> Result<Self, CaptureError> {
        let gpu = NvidiaGpuDevice::create_first_nvidia()?;
        let (w, h) = compute_target_dimensions(1920, 1080, settings.cap);
        let (v_bps, _) = bitrate_pair(settings.quality, settings.cap, settings.fps, Some((w, h)));
        let enc_cfg = EncoderConfig {
            width: w,
            height: h,
            fps: settings.fps.as_u32(),
            bitrate_bps: v_bps,
            codec: settings.codec,
        };
        let encoder = Box::new(NvencEncoder::new(&gpu, enc_cfg)?);
        let shared_gpu = NvidiaGpuDevice {
            device: gpu.device.clone(),
            context: gpu.context.clone(),
            adapter_luid: gpu.adapter_luid,
            description: gpu.description.clone(),
        };
        let enc_gpu = NvidiaGpuDevice {
            device: gpu.device.clone(),
            context: gpu.context.clone(),
            adapter_luid: gpu.adapter_luid,
            description: gpu.description.clone(),
        };
        let source_factory: Box<
            dyn FnMut(&CaptureTargetKind) -> Result<Box<dyn CaptureSource>, CaptureError> + Send,
        > = Box::new(move |target| match target {
            CaptureTargetKind::FullDisplay => {
                if let Ok(dxgi) = crate::capture_dxgi::DxgiDuplicationSource::new(&shared_gpu, 0) {
                    Ok(Box::new(dxgi))
                } else {
                    let win_build = crate::capture_dxgi::current_windows_build_number();
                    if crate::capture_dxgi::choose_optimus_display_strategy(win_build)
                        == CaptureSelectionStrategy::DxgiOptimusIgpu
                    {
                        if let Ok(igpu_dxgi) =
                            crate::capture_dxgi::DxgiOptimusIgpuSource::new(&shared_gpu)
                        {
                            return Ok(Box::new(igpu_dxgi));
                        }
                    }
                    // Optimus fallback: primary monitor via WGC on the NVIDIA D3D11 device
                    // (borderless & zero-copy on Windows 11; fallback if iGPU DXGI fails on Windows 10)
                    #[link(name = "user32")]
                    unsafe extern "system" {
                        fn MonitorFromPoint(pt: windows::Win32::Foundation::POINT, dwFlags: u32) -> isize;
                    }
                    let hmon = unsafe {
                        MonitorFromPoint(windows::Win32::Foundation::POINT { x: 0, y: 0 }, 1)
                    };
                    let (_, is_hdr, _) = crate::hdr_tonemap::probe_primary_display_info();
                    Ok(Box::new(
                        crate::capture_wgc::WgcCaptureSource::for_primary_monitor(
                            &shared_gpu,
                            hmon,
                            is_hdr,
                        )?,
                    ))
                }
            }
            CaptureTargetKind::Window { hwnd_raw, .. } => Ok(Box::new(
                crate::capture_wgc::WgcCaptureSource::for_window(&shared_gpu, *hwnd_raw)?,
            )),
        });
        let encoder_factory: Box<
            dyn FnMut(u32, u32, u32, backbuffer_core::model::VideoCodec, u32) -> Result<Box<dyn VideoEncoder>, CaptureError>
                + Send,
        > = Box::new(move |width, height, fps, codec, bitrate_bps| {
            Ok(Box::new(NvencEncoder::new(
                &enc_gpu,
                EncoderConfig {
                    width,
                    height,
                    fps,
                    bitrate_bps,
                    codec,
                },
            )?))
        });
        let epoch_hns = qpc_hns();
        let mut coord = Self::start_with_components_ex(
            settings,
            gpu,
            encoder,
            Some(encoder_factory),
            source_factory,
            epoch_hns,
        )?;
        coord._audio = WasapiAudioCapture::start_with_epoch(
            Arc::clone(&coord.sink) as Arc<dyn PacketSink>,
            epoch_hns,
        )
        .ok();
        Ok(coord)
    }

    pub fn start_with_components(
        settings: CaptureSettings,
        gpu: NvidiaGpuDevice,
        encoder: Box<dyn VideoEncoder>,
        source_factory: Box<
            dyn FnMut(&CaptureTargetKind) -> Result<Box<dyn CaptureSource>, CaptureError> + Send,
        >,
    ) -> Result<Self, CaptureError> {
        Self::start_with_components_ex(settings, gpu, encoder, None, source_factory, qpc_hns())
    }

    fn start_with_components_ex(
        settings: CaptureSettings,
        gpu: NvidiaGpuDevice,
        mut encoder: Box<dyn VideoEncoder>,
        mut encoder_factory: Option<
            Box<
                dyn FnMut(
                        u32,
                        u32,
                        u32,
                        backbuffer_core::model::VideoCodec,
                        u32,
                    ) -> Result<Box<dyn VideoEncoder>, CaptureError>
                    + Send,
            >,
        >,
        mut source_factory: Box<
            dyn FnMut(&CaptureTargetKind) -> Result<Box<dyn CaptureSource>, CaptureError> + Send,
        >,
        epoch_hns: i64,
    ) -> Result<Self, CaptureError> {
        let cap_hns = (settings.duration.as_secs() as i64) * 10_000_000;
        let sink = Arc::new(RingBufferSink::new(cap_hns));
        let stop = Arc::new(AtomicBool::new(false));
        let settings_arc = Arc::new(Mutex::new(settings.clone()));
        let active_dst_size = Arc::new(Mutex::new(compute_target_dimensions(1920, 1080, settings.cap)));
        let stats = Arc::new(Mutex::new(CoordinatorStats {
            state: EngineState::Buffering {
                seconds: 0.0,
                ram_bytes: 0,
            },
            buffered_seconds: 0.0,
            ram_bytes: 0,
            active_fps: settings.fps.as_u32() as f32,
            gpu_name: gpu.description.clone(),
            capture_strategy: "DxgiDuplication".to_string(),
            hdr_tonemap_active: false,
        }));

        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<CoordinatorCmd>();

        let stop_c = Arc::clone(&stop);
        let stats_c = Arc::clone(&stats);
        let sink_c = Arc::clone(&sink);
        let settings_c = Arc::clone(&settings_arc);
        let dst_size_c = Arc::clone(&active_dst_size);

        let thread = thread::Builder::new()
            .name("backbuffer-coordinator".to_string())
            .spawn(move || {
                unsafe {
                    let _ = windows::Win32::System::Com::CoInitializeEx(
                        None,
                        windows::Win32::System::Com::COINIT_MULTITHREADED,
                    );
                }
                let mut processor = match FrameVideoProcessor::new(&gpu.device) {
                    Ok(p) => p,
                    Err(e) => {
                        stats_c.lock().state = EngineState::Error(e.to_string());
                        return;
                    }
                };
                let mut target = CaptureTargetKind::FullDisplay;
                let mut source = source_factory(&target).ok();
                let mut paused = false;
                let mut idle = false;
                let mut frame_idx = 0i64;
                let start_instant = Instant::now();
                let init_s = settings_c.lock().clone();
                let mut active_enc_key = (
                    compute_target_dimensions(1920, 1080, init_s.cap),
                    init_s.fps.as_u32(),
                    init_s.codec,
                );

                while !stop_c.load(Ordering::Acquire) {
                    while let Ok(cmd) = cmd_rx.try_recv() {
                        match cmd {
                            CoordinatorCmd::UpdateSettings(new_s) => {
                                sink_c.set_capacity_hns((new_s.duration.as_secs() as i64) * 10_000_000);
                                *settings_c.lock() = new_s;
                            }
                            CoordinatorCmd::SetTarget(new_t) => {
                                target = new_t;
                                idle = false;
                                source = source_factory(&target).ok();
                            }
                            CoordinatorCmd::SetPaused(p) => {
                                paused = p;
                                if paused {
                                    stats_c.lock().state = EngineState::Paused;
                                }
                            }
                            CoordinatorCmd::RefreshHdr => {
                                if let Some(ref mut s) = source {
                                    s.refresh_hdr_metadata();
                                }
                            }
                        }
                    }

                    let fps = settings_c.lock().fps.as_u32().max(1);
                    let frame_interval = Duration::from_secs_f64(1.0 / fps as f64);
                    let tick_start = Instant::now();

                    if paused || idle {
                        thread::sleep(Duration::from_millis(20));
                        continue;
                    }

                    let Some(src) = source.as_mut() else {
                        source = source_factory(&target).ok();
                        thread::sleep(Duration::from_millis(50));
                        continue;
                    };

                    if src.is_closed() {
                        idle = true;
                        source = None;
                        stats_c.lock().state = EngineState::Idle;
                        continue;
                    }

                    let strat = match src.strategy() {
                        CaptureSelectionStrategy::DxgiDuplication => "DxgiDuplication",
                        CaptureSelectionStrategy::DxgiOptimusIgpu => "DxgiOptimusIgpu",
                        CaptureSelectionStrategy::WgcOptimusFallback => "WgcOptimusFallback",
                        CaptureSelectionStrategy::WgcExplicitWindow => "WgcExplicitWindow",
                    };

                    let mut hdr_active = false;
                    match src.acquire_frame(16) {
                        Ok(AcquiredFrame::Frame {
                            texture,
                            is_hdr_scrgb,
                            sdr_white_nits,
                            ..
                        }) => {
                            hdr_active = is_hdr_scrgb;
                            let s_now = settings_c.lock().clone();
                            let (sw, sh) = src.source_size();
                            let dst_size = compute_target_dimensions(sw, sh, s_now.cap);
                            *dst_size_c.lock() = dst_size;
                            let new_key = (dst_size, fps, s_now.codec);
                            if new_key != active_enc_key {
                                if let Some(ref mut ef) = encoder_factory {
                                    let _ = encoder.flush();
                                    let (v_bps, _) = bitrate_pair(
                                        s_now.quality,
                                        s_now.cap,
                                        s_now.fps,
                                        Some(dst_size),
                                    );
                                    if let Ok(new_enc) =
                                        ef(dst_size.0, dst_size.1, fps, s_now.codec, v_bps)
                                    {
                                        encoder = new_enc;
                                        active_enc_key = new_key;
                                    }
                                }
                            }
                            if let Ok(processed) = processor.process_frame(
                                &gpu.device,
                                &gpu.context,
                                &texture,
                                is_hdr_scrgb,
                                sdr_white_nits,
                                dst_size,
                            ) {
                                let frame_step_hns = 10_000_000 / fps as i64;
                                let elapsed_hns = (qpc_hns() - epoch_hns).max(0);
                                let target_idx = (elapsed_hns / frame_step_hns).max(frame_idx);
                                let catch_up = (target_idx - frame_idx).min(4);
                                for _ in 0..=catch_up {
                                    let pts_hns = frame_idx * frame_step_hns;
                                    let force_idr = frame_idx % (fps as i64) == 0;
                                    if let Ok(pkts) =
                                        encoder.encode_texture(processed, pts_hns, force_idr)
                                    {
                                        for pkt in pkts {
                                            sink_c.push_video(pkt);
                                        }
                                        frame_idx += 1;
                                    }
                                }
                            }
                            let _ = src.release_frame();
                        }
                        Ok(AcquiredFrame::Timeout) => {
                            // CFR keepalive: repeat last processed texture if available
                            if let Some(last_tex) = processor.last_processed_texture() {
                                let frame_step_hns = 10_000_000 / fps as i64;
                                let pts_hns = frame_idx * frame_step_hns;
                                let force_idr = frame_idx % (fps as i64) == 0;
                                if let Ok(pkts) = encoder.encode_texture(last_tex, pts_hns, force_idr)
                                {
                                    for pkt in pkts {
                                        sink_c.push_video(pkt);
                                    }
                                    frame_idx += 1;
                                }
                            }
                        }
                        Err(CaptureError::TargetClosed) => {
                            idle = true;
                            source = None;
                            stats_c.lock().state = EngineState::Idle;
                            continue;
                        }
                        Err(CaptureError::AccessLost) => {
                            match source_factory(&target) {
                                Ok(new_src) => source = Some(new_src),
                                Err(e) => {
                                    source = None;
                                    stats_c.lock().state = EngineState::Error(e.to_string());
                                }
                            }
                            continue;
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(10));
                        }
                    }

                    let (buffered_seconds, ram_bytes) = sink_c.stats();
                    let elapsed = start_instant.elapsed().as_secs_f32().max(0.001);
                    let mut st = stats_c.lock();
                    st.buffered_seconds = buffered_seconds;
                    st.ram_bytes = ram_bytes;
                    st.active_fps = (frame_idx as f32 / elapsed).min(fps as f32);
                    st.capture_strategy = strat.to_string();
                    st.hdr_tonemap_active = hdr_active;
                    st.state = EngineState::Buffering {
                        seconds: buffered_seconds,
                        ram_bytes,
                    };
                    drop(st);

                    let spent = tick_start.elapsed();
                    if spent < frame_interval {
                        thread::sleep(frame_interval - spent);
                    }
                }
            })
            .map_err(|e| CaptureError::Graphics(e.to_string()))?;

        Ok(Self {
            stop,
            stats,
            sink,
            settings: settings_arc,
            active_dst_size,
            _audio: None,
            cmd_tx,
            thread: Some(thread),
        })
    }

    pub fn update_settings(&mut self, settings: CaptureSettings) {
        let _ = self.cmd_tx.send(CoordinatorCmd::UpdateSettings(settings));
    }

    pub fn set_target(&mut self, target: CaptureTargetKind) {
        let _ = self.cmd_tx.send(CoordinatorCmd::SetTarget(target));
    }

    pub fn set_paused(&mut self, paused: bool) {
        let _ = self.cmd_tx.send(CoordinatorCmd::SetPaused(paused));
    }

    pub fn notify_display_change(&self) {
        let _ = self.cmd_tx.send(CoordinatorCmd::RefreshHdr);
    }

    pub fn save_clip_async(&self, output_dir: PathBuf) {
        let snap = self.sink.snapshot();
        let s = self.settings.lock().clone();
        let (w, h) = *self.active_dst_size.lock();
        let (v_bps, a_bps) = bitrate_pair(s.quality, s.cap, s.fps, Some((w, h)));
        let cfg = MuxConfig {
            width: w,
            height: h,
            fps: s.fps.as_u32(),
            codec: s.codec,
            video_bitrate_bps: v_bps,
            audio_bitrate_bps: a_bps,
        };
        std::thread::Builder::new()
            .name("backbuffer-save-clip".to_string())
            .spawn(move || {
                let out_path = output_dir.join(default_clip_filename());
                let _ = mux_snapshot_to_mp4(&snap, &out_path, &cfg);
            })
            .ok();
    }

    pub fn save_clip(&self, output_dir: &std::path::Path) -> Result<PathBuf, CaptureError> {
        let snap = self.sink.snapshot();
        let s = self.settings.lock().clone();
        let (w, h) = *self.active_dst_size.lock();
        let (v_bps, a_bps) = bitrate_pair(s.quality, s.cap, s.fps, Some((w, h)));
        let cfg = MuxConfig {
            width: w,
            height: h,
            fps: s.fps.as_u32(),
            codec: s.codec,
            video_bitrate_bps: v_bps,
            audio_bitrate_bps: a_bps,
        };
        let out_path = output_dir.join(default_clip_filename());
        Ok(mux_snapshot_to_mp4(&snap, &out_path, &cfg)?)
    }

    pub fn stats(&self) -> CoordinatorStats {
        self.stats.lock().clone()
    }
}

impl Drop for CaptureCoordinator {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

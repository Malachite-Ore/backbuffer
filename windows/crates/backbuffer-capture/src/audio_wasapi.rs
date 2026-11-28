use crate::CaptureError;
use backbuffer_core::audio_mixer::{
    AudioSampleFormat, convert_to_stereo_i16, generate_silence, resample_stereo_linear,
};
use backbuffer_core::ring_buffer::{PacketSink, PcmAudioChunk};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
    eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::core::GUID;

// KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: {00000003-0000-0010-8000-00aa00389b71}
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
    GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
// WAVE_FORMAT_EXTENSIBLE = 0xFFFE
const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;
// WAVE_FORMAT_IEEE_FLOAT = 0x0003
const WAVE_FORMAT_IEEE_FLOAT_TAG: u16 = 0x0003;

#[repr(C)]
#[derive(Clone, Copy)]
struct WaveFormatExtensible {
    format: WAVEFORMATEX,
    valid_bits_per_sample: u16,
    channel_mask: u32,
    sub_format: GUID,
}

pub fn supports_process_loopback(build_number: u32) -> bool {
    build_number >= 20348
}

pub struct WasapiAudioCapture {
    stop_flag: Arc<AtomicBool>,
    last_error: Arc<Mutex<Option<String>>>,
    thread: Option<JoinHandle<()>>,
}

impl WasapiAudioCapture {
    pub fn start(sink: Arc<dyn PacketSink>) -> Result<Self, CaptureError> {
        Self::start_with_epoch(sink, qpc_hns())
    }

    pub fn start_with_epoch(sink: Arc<dyn PacketSink>, epoch_hns: i64) -> Result<Self, CaptureError> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let last_error = Arc::new(Mutex::new(None));
        let err_clone = Arc::clone(&last_error);

        let thread = thread::Builder::new()
            .name("backbuffer-wasapi".to_string())
            .spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                while !stop_clone.load(Ordering::Acquire) {
                    if let Err(e) = run_wasapi_loop(&sink, &stop_clone, epoch_hns) {
                        *err_clone.lock() = Some(e.to_string());
                        thread::sleep(Duration::from_millis(350));
                    }
                }
                unsafe {
                    CoUninitialize();
                }
            })
            .map_err(|e| CaptureError::Audio(e.to_string()))?;

        Ok(Self {
            stop_flag,
            last_error,
            thread: Some(thread),
        })
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().clone()
    }
}

impl Drop for WasapiAudioCapture {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn qpc_hns() -> i64 {
    let mut counter = 0i64;
    let mut freq = 1i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut counter);
        let _ = QueryPerformanceFrequency(&mut freq);
    }
    ((counter as i128 * 10_000_000) / freq.max(1) as i128) as i64
}

unsafe fn detect_sample_format(mix_fmt_ptr: *const WAVEFORMATEX) -> AudioSampleFormat {
    let fmt = unsafe { *mix_fmt_ptr };
    if fmt.wFormatTag == WAVE_FORMAT_IEEE_FLOAT_TAG {
        return AudioSampleFormat::F32;
    }
    if fmt.wFormatTag == WAVE_FORMAT_EXTENSIBLE_TAG && fmt.cbSize >= 22 {
        let ext = unsafe { &*(mix_fmt_ptr as *const WaveFormatExtensible) };
        if ext.sub_format == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
            return AudioSampleFormat::F32;
        }
    }
    match fmt.wBitsPerSample {
        16 => AudioSampleFormat::I16,
        24 => AudioSampleFormat::I24,
        32 => AudioSampleFormat::I32,
        _ => AudioSampleFormat::I16,
    }
}

fn default_endpoint_id(enumerator: &IMMDeviceEnumerator) -> Result<String, CaptureError> {
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }?;
    let id_pwstr = unsafe { device.GetId() }?;
    let s = unsafe { id_pwstr.to_string() }.unwrap_or_default();
    unsafe {
        CoTaskMemFree(Some(id_pwstr.0 as *const _));
    }
    Ok(s)
}

fn run_wasapi_loop(
    sink: &Arc<dyn PacketSink>,
    stop: &AtomicBool,
    epoch_hns: i64,
) -> Result<(), CaptureError> {
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }?;
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }?;
    let initial_id = default_endpoint_id(&enumerator).unwrap_or_default();

    let audio_client: IAudioClient = {
        use windows::core::{GUID, HRESULT, Interface};
        #[repr(C)]
        struct Vtbl {
            _base: [usize; 3],
            activate: unsafe extern "system" fn(
                *mut std::ffi::c_void,
                *const GUID,
                u32,
                *const std::ffi::c_void,
                *mut *mut std::ffi::c_void,
            ) -> HRESULT,
        }
        let raw = device.as_raw();
        let vtbl = unsafe { &**(raw as *const *const Vtbl) };
        let mut out: *mut std::ffi::c_void = std::ptr::null_mut();
        unsafe {
            (vtbl.activate)(raw, &IAudioClient::IID, CLSCTX_ALL.0, std::ptr::null(), &mut out)
                .ok()?;
            IAudioClient::from_raw(out)
        }
    };

    let mix_fmt_ptr = unsafe { audio_client.GetMixFormat() }?;
    if mix_fmt_ptr.is_null() {
        return Err(CaptureError::Audio("GetMixFormat returned null".to_string()));
    }

    let mix_fmt = unsafe { *mix_fmt_ptr };
    let sample_rate = mix_fmt.nSamplesPerSec;
    let channels = mix_fmt.nChannels;
    let bits = mix_fmt.wBitsPerSample;
    let fmt = unsafe { detect_sample_format(mix_fmt_ptr) };

    unsafe {
        audio_client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            200_000, // 20ms
            0,
            mix_fmt_ptr,
            None,
        )?;
        CoTaskMemFree(Some(mix_fmt_ptr as *const _));
    }

    let capture_client: IAudioCaptureClient = unsafe { audio_client.GetService() }?;
    unsafe {
        audio_client.Start()?;
    }

    let mut last_route_check = Instant::now();
    while !stop.load(Ordering::Acquire) {
        // 350 ms debounced default-output route check for headset/earbud hot-swap
        if last_route_check.elapsed() >= Duration::from_millis(350) {
            last_route_check = Instant::now();
            if let Ok(current_id) = default_endpoint_id(&enumerator) {
                if !current_id.is_empty() && current_id != initial_id {
                    break;
                }
            }
        }

        let mut packet_len = unsafe { capture_client.GetNextPacketSize() }.unwrap_or(0);
        while packet_len > 0 && !stop.load(Ordering::Acquire) {
            let mut data_ptr = std::ptr::null_mut();
            let mut num_frames = 0u32;
            let mut flags = 0u32;
            let res = unsafe {
                capture_client.GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
            };
            if res.is_err() {
                break;
            }
            let pts = (qpc_hns() - epoch_hns).max(0);
            let samples = if (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null()
            {
                let out_frames = ((num_frames as u64 * 48_000) / sample_rate.max(1) as u64) as usize;
                generate_silence(out_frames.max(1))
            } else {
                let byte_len = num_frames as usize * channels as usize * (bits as usize / 8);
                let bytes = unsafe { std::slice::from_raw_parts(data_ptr, byte_len) };
                let stereo = convert_to_stereo_i16(bytes, fmt, channels as usize, false);
                if sample_rate == 48_000 {
                    stereo
                } else {
                    resample_stereo_linear(&stereo, sample_rate, 48_000)
                }
            };
            let duration_hns = (samples.len() as i64 / 2) * 10_000_000 / 48_000;
            sink.push_audio(PcmAudioChunk {
                pts_hns: pts,
                duration_hns,
                samples,
            });
            unsafe {
                let _ = capture_client.ReleaseBuffer(num_frames);
            }
            packet_len = unsafe { capture_client.GetNextPacketSize() }.unwrap_or(0);
        }
        thread::sleep(Duration::from_millis(5));
    }

    unsafe {
        let _ = audio_client.Stop();
    }
    Ok(())
}

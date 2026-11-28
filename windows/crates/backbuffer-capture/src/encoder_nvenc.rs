use crate::CaptureError;
use crate::d3d11_device::NvidiaGpuDevice;
use crate::nvenc_ffi::{
    NV_ENC_BUFFER_FORMAT_ARGB, NV_ENC_CODEC_H264_GUID, NV_ENC_CODEC_HEVC_GUID,
    NV_ENC_CREATE_BITSTREAM_BUFFER, NV_ENC_DEVICE_TYPE_DIRECTX, NV_ENC_ERR_NEED_MORE_INPUT,
    NV_ENC_INITIALIZE_PARAMS, NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX, NV_ENC_LOCK_BITSTREAM,
    NV_ENC_MAP_INPUT_RESOURCE, NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS, NV_ENC_PARAMS_RC_VBR,
    NV_ENC_PIC_FLAG_EOS, NV_ENC_PIC_FLAG_FORCEIDR, NV_ENC_PIC_PARAMS, NV_ENC_PIC_STRUCT_FRAME,
    NV_ENC_PIC_TYPE_IDR, NV_ENC_PRESET_CONFIG, NV_ENC_PRESET_P3_GUID, NV_ENC_REGISTER_RESOURCE,
    NV_ENC_SEQUENCE_PARAM_PAYLOAD, NV_ENC_SUCCESS, NV_ENC_TUNING_INFO_LOW_LATENCY,
    NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION, NVENCAPI_VERSION, NvencApi,
    nv_enc_struct_version,
};
use backbuffer_core::model::VideoCodec;
use backbuffer_core::ring_buffer::EncodedVideoPacket;
use std::ffi::c_void;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::core::Interface;

#[derive(Debug, Clone, Copy)]
pub struct EncoderConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
    pub codec: VideoCodec,
}

pub trait VideoEncoder: Send {
    fn encode_texture(
        &mut self,
        texture: &ID3D11Texture2D,
        pts_hns: i64,
        force_idr: bool,
    ) -> Result<Vec<EncodedVideoPacket>, CaptureError>;
    fn sequence_header(&self) -> Vec<u8>;
    fn codec(&self) -> VideoCodec;
    fn flush(&mut self) -> Result<Vec<EncodedVideoPacket>, CaptureError>;
}

struct PooledSurface {
    texture: ID3D11Texture2D,
    registered_resource: *mut c_void,
    bitstream_buffer: *mut c_void,
}

unsafe impl Send for PooledSurface {}

pub struct NvencEncoder {
    api: NvencApi,
    encoder: *mut c_void,
    context: ID3D11DeviceContext,
    config: EncoderConfig,
    pool: Vec<PooledSurface>,
    pool_idx: usize,
    frame_idx: u32,
    seq_header: Vec<u8>,
}

unsafe impl Send for NvencEncoder {}

impl NvencEncoder {
    pub fn new(gpu: &NvidiaGpuDevice, config: EncoderConfig) -> Result<Self, CaptureError> {
        let api = NvencApi::load()?;

        let mut open_params = NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS {
            version: nv_enc_struct_version(NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION, 1),
            deviceType: NV_ENC_DEVICE_TYPE_DIRECTX,
            device: gpu.device.as_raw(),
            apiVersion: NVENCAPI_VERSION,
            ..Default::default()
        };

        let mut encoder: *mut c_void = std::ptr::null_mut();
        let open_fn = api
            .fns
            .nvEncOpenEncodeSessionEx
            .ok_or_else(|| CaptureError::Nvenc("nvEncOpenEncodeSessionEx missing".to_string()))?;
        let status = unsafe { open_fn(&mut open_params, &mut encoder) };
        if status != NV_ENC_SUCCESS || encoder.is_null() {
            return Err(CaptureError::Nvenc(format!(
                "nvEncOpenEncodeSessionEx failed: {status}"
            )));
        }

        let encode_guid = match config.codec {
            VideoCodec::H264 => NV_ENC_CODEC_H264_GUID,
            VideoCodec::Hevc => NV_ENC_CODEC_HEVC_GUID,
        };

        let mut preset_cfg = NV_ENC_PRESET_CONFIG {
            version: nv_enc_struct_version(NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION, 4),
            ..Default::default()
        };
        preset_cfg.presetCfg.version =
            nv_enc_struct_version(NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION, 8);

        if let Some(get_preset_ex) = api.fns.nvEncGetEncodePresetConfigEx {
            let st = unsafe {
                get_preset_ex(
                    encoder,
                    encode_guid,
                    NV_ENC_PRESET_P3_GUID,
                    NV_ENC_TUNING_INFO_LOW_LATENCY,
                    &mut preset_cfg,
                )
            };
            if st != NV_ENC_SUCCESS {
                let err_str = api
                    .fns
                    .nvEncGetLastErrorString
                    .map(|f| unsafe {
                        let p = f(encoder);
                        if p.is_null() {
                            String::new()
                        } else {
                            std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
                        }
                    })
                    .unwrap_or_default();
                if let Some(destroy) = api.fns.nvEncDestroyEncoder {
                    unsafe {
                        destroy(encoder);
                    }
                }
                return Err(CaptureError::Nvenc(format!(
                    "nvEncGetEncodePresetConfigEx failed: {st} ({err_str})"
                )));
            }
        }

        let mut enc_cfg = preset_cfg.presetCfg;
        enc_cfg.version = nv_enc_struct_version(NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION, 8);
        enc_cfg.gopLength = config.fps.max(1);
        enc_cfg.frameIntervalP = 1; // 0 B-frames
        enc_cfg.rcParams.version =
            nv_enc_struct_version(NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION, 1);
        enc_cfg.rcParams.rateControlMode = NV_ENC_PARAMS_RC_VBR;
        enc_cfg.rcParams.averageBitRate = config.bitrate_bps;
        enc_cfg.rcParams.maxBitRate = ((config.bitrate_bps as f64) * 1.15) as u32;

        let mut init_params = NV_ENC_INITIALIZE_PARAMS {
            version: nv_enc_struct_version(NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION, 5),
            encodeGUID: encode_guid,
            presetGUID: NV_ENC_PRESET_P3_GUID,
            encodeWidth: config.width,
            encodeHeight: config.height,
            darWidth: config.width,
            darHeight: config.height,
            frameRateNum: config.fps.max(1),
            frameRateDen: 1,
            enablePTD: 1,
            encodeConfig: &mut enc_cfg,
            maxEncodeWidth: config.width,
            maxEncodeHeight: config.height,
            tuningInfo: NV_ENC_TUNING_INFO_LOW_LATENCY,
            ..Default::default()
        };

        let init_fn = api
            .fns
            .nvEncInitializeEncoder
            .ok_or_else(|| CaptureError::Nvenc("nvEncInitializeEncoder missing".to_string()))?;
        let st = unsafe { init_fn(encoder, &mut init_params) };
        if st != NV_ENC_SUCCESS {
            if let Some(destroy) = api.fns.nvEncDestroyEncoder {
                unsafe {
                    destroy(encoder);
                }
            }
            return Err(CaptureError::Nvenc(format!(
                "nvEncInitializeEncoder failed: {st}"
            )));
        }

        // Retrieve sequence header (SPS/PPS/VPS)
        let mut seq_buf = vec![0u8; 4096];
        let mut seq_size = 0u32;
        let mut seq_payload = NV_ENC_SEQUENCE_PARAM_PAYLOAD {
            version: nv_enc_struct_version(NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION, 1),
            inBufferSize: seq_buf.len() as u32,
            spsppsBuffer: seq_buf.as_mut_ptr() as *mut c_void,
            outSPSPPSPayloadSize: &mut seq_size,
            ..Default::default()
        };
        if let Some(get_seq) = api.fns.nvEncGetSequenceParams {
            let st = unsafe { get_seq(encoder, &mut seq_payload) };
            if st == NV_ENC_SUCCESS {
                seq_buf.truncate(seq_size as usize);
            } else {
                seq_buf.clear();
            }
        } else {
            seq_buf.clear();
        }

        // Pre-allocate 3-surface D3D11 pool
        let mut pool = Vec::with_capacity(3);
        for _ in 0..3 {
            pool.push(Self::create_pooled_surface(&api, encoder, &gpu.device, config)?);
        }

        Ok(Self {
            api,
            encoder,
            context: gpu.context.clone(),
            config,
            pool,
            pool_idx: 0,
            frame_idx: 0,
            seq_header: seq_buf,
        })
    }

    fn create_pooled_surface(
        api: &NvencApi,
        encoder: *mut c_void,
        device: &ID3D11Device,
        config: EncoderConfig,
    ) -> Result<PooledSurface, CaptureError> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: config.width,
            Height: config.height,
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
        let mut texture: Option<ID3D11Texture2D> = None;
        unsafe {
            device.CreateTexture2D(&desc, None, Some(&mut texture))?;
        }
        let texture = texture.unwrap();

        let mut reg = NV_ENC_REGISTER_RESOURCE {
            version: nv_enc_struct_version(NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION, 3),
            resourceType: NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX,
            width: config.width,
            height: config.height,
            resourceToRegister: texture.as_raw(),
            bufferFormat: NV_ENC_BUFFER_FORMAT_ARGB,
            ..Default::default()
        };
        let reg_fn = api
            .fns
            .nvEncRegisterResource
            .ok_or_else(|| CaptureError::Nvenc("nvEncRegisterResource missing".to_string()))?;
        let st = unsafe { reg_fn(encoder, &mut reg) };
        if st != NV_ENC_SUCCESS {
            return Err(CaptureError::Nvenc(format!(
                "nvEncRegisterResource failed: {st}"
            )));
        }

        let mut bs = NV_ENC_CREATE_BITSTREAM_BUFFER {
            version: nv_enc_struct_version(NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION, 1),
            ..Default::default()
        };
        let bs_fn = api
            .fns
            .nvEncCreateBitstreamBuffer
            .ok_or_else(|| CaptureError::Nvenc("nvEncCreateBitstreamBuffer missing".to_string()))?;
        let st = unsafe { bs_fn(encoder, &mut bs) };
        if st != NV_ENC_SUCCESS {
            return Err(CaptureError::Nvenc(format!(
                "nvEncCreateBitstreamBuffer failed: {st}"
            )));
        }

        Ok(PooledSurface {
            texture,
            registered_resource: reg.registeredResource,
            bitstream_buffer: bs.bitstreamBuffer,
        })
    }
}

impl VideoEncoder for NvencEncoder {
    fn encode_texture(
        &mut self,
        texture: &ID3D11Texture2D,
        pts_hns: i64,
        force_idr: bool,
    ) -> Result<Vec<EncodedVideoPacket>, CaptureError> {
        let slot = &self.pool[self.pool_idx];
        self.pool_idx = (self.pool_idx + 1) % self.pool.len();

        // Zero-CPU GPU-to-GPU copy into registered NVENC surface
        unsafe {
            self.context.CopyResource(&slot.texture, texture);
        }

        let mut map = NV_ENC_MAP_INPUT_RESOURCE {
            version: nv_enc_struct_version(NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION, 4),
            registeredResource: slot.registered_resource,
            ..Default::default()
        };
        let map_fn = self.api.fns.nvEncMapInputResource.unwrap();
        let st = unsafe { map_fn(self.encoder, &mut map) };
        if st != NV_ENC_SUCCESS {
            return Err(CaptureError::Nvenc(format!(
                "nvEncMapInputResource failed: {st}"
            )));
        }

        let mut pic = NV_ENC_PIC_PARAMS {
            version: nv_enc_struct_version(NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION, 4),
            inputWidth: self.config.width,
            inputHeight: self.config.height,
            encodePicFlags: if force_idr { NV_ENC_PIC_FLAG_FORCEIDR } else { 0 },
            frameIdx: self.frame_idx,
            inputTimeStamp: pts_hns.max(0) as u64,
            inputBuffer: map.mappedResource,
            outputBitstream: slot.bitstream_buffer,
            bufferFmt: map.mappedBufferFmt,
            pictureStruct: NV_ENC_PIC_STRUCT_FRAME,
            ..Default::default()
        };
        self.frame_idx = self.frame_idx.wrapping_add(1);

        let enc_fn = self.api.fns.nvEncEncodePicture.unwrap();
        let st = unsafe { enc_fn(self.encoder, &mut pic) };

        let unmap_fn = self.api.fns.nvEncUnmapInputResource.unwrap();
        if st == NV_ENC_ERR_NEED_MORE_INPUT {
            unsafe {
                unmap_fn(self.encoder, map.mappedResource);
            }
            return Ok(Vec::new());
        }
        if st != NV_ENC_SUCCESS {
            unsafe {
                unmap_fn(self.encoder, map.mappedResource);
            }
            return Err(CaptureError::Nvenc(format!(
                "nvEncEncodePicture failed: {st}"
            )));
        }

        let mut lock = NV_ENC_LOCK_BITSTREAM {
            version: nv_enc_struct_version(NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION, 1),
            outputBitstream: slot.bitstream_buffer,
            ..Default::default()
        };
        let lock_fn = self.api.fns.nvEncLockBitstream.unwrap();
        let st = unsafe { lock_fn(self.encoder, &mut lock) };
        if st != NV_ENC_SUCCESS {
            unsafe {
                unmap_fn(self.encoder, map.mappedResource);
            }
            return Err(CaptureError::Nvenc(format!(
                "nvEncLockBitstream failed: {st}"
            )));
        }

        let data = unsafe {
            std::slice::from_raw_parts(
                lock.bitstreamBufferPtr as *const u8,
                lock.bitstreamSizeInBytes as usize,
            )
            .to_vec()
        };
        let is_keyframe = lock.pictureType == NV_ENC_PIC_TYPE_IDR;
        let out_pts = lock.outputTimeStamp as i64;

        let unlock_fn = self.api.fns.nvEncUnlockBitstream.unwrap();
        unsafe {
            unlock_fn(self.encoder, slot.bitstream_buffer);
            unmap_fn(self.encoder, map.mappedResource);
        }

        Ok(vec![EncodedVideoPacket {
            pts_hns: out_pts,
            duration_hns: 10_000_000 / self.config.fps.max(1) as i64,
            is_keyframe,
            data,
            sequence_header: if is_keyframe {
                Some(self.seq_header.clone())
            } else {
                None
            },
        }])
    }

    fn sequence_header(&self) -> Vec<u8> {
        self.seq_header.clone()
    }

    fn codec(&self) -> VideoCodec {
        self.config.codec
    }

    fn flush(&mut self) -> Result<Vec<EncodedVideoPacket>, CaptureError> {
        let mut pic = NV_ENC_PIC_PARAMS {
            version: nv_enc_struct_version(NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION, 4),
            encodePicFlags: NV_ENC_PIC_FLAG_EOS,
            ..Default::default()
        };
        if let Some(enc_fn) = self.api.fns.nvEncEncodePicture {
            unsafe {
                let _ = enc_fn(self.encoder, &mut pic);
            }
        }
        Ok(Vec::new())
    }
}

impl Drop for NvencEncoder {
    fn drop(&mut self) {
        for slot in &self.pool {
            if let Some(destroy_bs) = self.api.fns.nvEncDestroyBitstreamBuffer {
                unsafe {
                    let _ = destroy_bs(self.encoder, slot.bitstream_buffer);
                }
            }
            if let Some(unreg) = self.api.fns.nvEncUnregisterResource {
                unsafe {
                    let _ = unreg(self.encoder, slot.registered_resource);
                }
            }
        }
        if !self.encoder.is_null() {
            if let Some(destroy_enc) = self.api.fns.nvEncDestroyEncoder {
                unsafe {
                    let _ = destroy_enc(self.encoder);
                }
            }
        }
    }
}

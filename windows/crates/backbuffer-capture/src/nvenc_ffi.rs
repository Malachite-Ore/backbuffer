#![allow(non_camel_case_types, non_snake_case, dead_code)]

use crate::CaptureError;
use std::ffi::c_void;
use windows::Win32::Foundation::HMODULE;
use windows::core::{GUID, HSTRING, PCSTR, PCWSTR};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(lpLibFileName: PCWSTR) -> HMODULE;
    fn GetProcAddress(hModule: HMODULE, lpProcName: PCSTR) -> *const c_void;
    fn FreeLibrary(hLibModule: HMODULE) -> i32;
}

pub const NVENCAPI_MAJOR_VERSION: u32 = 12;
pub const NVENCAPI_MINOR_VERSION: u32 = 0;

pub const fn nvenc_api_version(major: u32, minor: u32) -> u32 {
    major | (minor << 24)
}

pub const fn nv_enc_struct_version(api_major: u32, api_minor: u32, struct_ver: u32) -> u32 {
    nvenc_api_version(api_major, api_minor) | (struct_ver << 16) | (0x7 << 28)
}

pub const NVENCAPI_VERSION: u32 = nvenc_api_version(NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION);

pub const NV_ENC_PRESET_CONFIG_VER: u32 = nv_enc_struct_version(12, 0, 4) | (1 << 31);
pub const NV_ENC_CONFIG_VER: u32 = nv_enc_struct_version(12, 0, 8) | (1 << 31);
pub const NV_ENC_RC_PARAMS_VER: u32 = nv_enc_struct_version(12, 0, 1);
pub const NV_ENC_INITIALIZE_PARAMS_VER: u32 = nv_enc_struct_version(12, 0, 5) | (1 << 31);
pub const NV_ENC_REGISTER_RESOURCE_VER: u32 = nv_enc_struct_version(12, 0, 4);
pub const NV_ENC_MAP_INPUT_RESOURCE_VER: u32 = nv_enc_struct_version(12, 0, 4);
pub const NV_ENC_CREATE_BITSTREAM_BUFFER_VER: u32 = nv_enc_struct_version(12, 0, 1);
pub const NV_ENC_PIC_PARAMS_VER: u32 = nv_enc_struct_version(12, 0, 6) | (1 << 31);
pub const NV_ENC_LOCK_BITSTREAM_VER: u32 = nv_enc_struct_version(12, 0, 2);
pub const NV_ENC_SEQUENCE_PARAM_PAYLOAD_VER: u32 = nv_enc_struct_version(12, 0, 1);
pub const NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER: u32 = nv_enc_struct_version(12, 0, 1);
pub const NV_ENCODE_API_FUNCTION_LIST_VER: u32 = nv_enc_struct_version(12, 0, 2);

pub const NV_ENC_SUCCESS: u32 = 0;
pub const NV_ENC_ERR_NEED_MORE_INPUT: u32 = 17;

pub const NV_ENC_DEVICE_TYPE_DIRECTX: u32 = 0;
pub const NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX: u32 = 0;
pub const NV_ENC_BUFFER_FORMAT_ARGB: u32 = 0x0100_0000;
pub const NV_ENC_PARAMS_RC_VBR: u32 = 2;
pub const NV_ENC_PIC_STRUCT_FRAME: u32 = 1;
pub const NV_ENC_PIC_TYPE_IDR: u32 = 3;
pub const NV_ENC_PIC_FLAG_FORCEIDR: u32 = 1 << 1;
pub const NV_ENC_PIC_FLAG_EOS: u32 = 1 << 3;
pub const NV_ENC_TUNING_INFO_LOW_LATENCY: u32 = 2;

pub const NV_ENC_CODEC_H264_GUID: GUID = GUID::from_u128(0x6BC82762_4E63_4CA4_AA85_1E50F321F6BF);
pub const NV_ENC_CODEC_HEVC_GUID: GUID = GUID::from_u128(0x790CDC88_4522_4D7B_9425_BDA9975F7603);
pub const NV_ENC_PRESET_P3_GUID: GUID = GUID::from_u128(0x36850110_3A07_441F_94D5_3670631F91F6);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS {
    pub version: u32,
    pub deviceType: u32,
    pub device: *mut c_void,
    pub reserved: *mut c_void,
    pub apiVersion: u32,
    pub reserved1: [u32; 253],
    pub reserved2: [*mut c_void; 64],
}

impl Default for NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_QP {
    pub qpInterP: u32,
    pub qpInterB: u32,
    pub qpIntra: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_RC_PARAMS {
    pub version: u32,
    pub rateControlMode: u32,
    pub constQP: NV_ENC_QP,
    pub averageBitRate: u32,
    pub maxBitRate: u32,
    pub vbvBufferSize: u32,
    pub vbvInitialDelay: u32,
    pub flags: u32,
    pub minQP: NV_ENC_QP,
    pub maxQP: NV_ENC_QP,
    pub initialRCQP: NV_ENC_QP,
    pub temporallayerIdxMask: u32,
    pub temporalLayerQP: [u8; 8],
    pub targetQuality: u8,
    pub targetQualityLSB: u8,
    pub lookaheadDepth: u16,
    pub lowDelayKeyFrameScale: u8,
    pub yDcQPIndexOffset: i8,
    pub uDcQPIndexOffset: i8,
    pub vDcQPIndexOffset: i8,
    pub qpMapMode: u32,
    pub multiPass: u32,
    pub alphaLayerBitrateRatio: u32,
    pub cbQPIndexOffset: i8,
    pub crQPIndexOffset: i8,
    pub reserved2: u16,
    pub reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_CONFIG {
    pub version: u32,
    pub profileGUID: GUID,
    pub gopLength: u32,
    pub frameIntervalP: i32,
    pub monoChromeEncoding: u32,
    pub frameFieldMode: u32,
    pub mvPrecision: u32,
    pub rcParams: NV_ENC_RC_PARAMS,
    pub encodeCodecConfig: [u64; 224],
    pub reserved: [u32; 278],
    pub reserved2: [*mut c_void; 64],
}

impl Default for NV_ENC_CONFIG {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_PRESET_CONFIG {
    pub version: u32,
    pub presetCfg: NV_ENC_CONFIG,
    pub reserved1: [u32; 255],
    pub reserved2: [*mut c_void; 64],
}

impl Default for NV_ENC_PRESET_CONFIG {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_INITIALIZE_PARAMS {
    pub version: u32,
    pub encodeGUID: GUID,
    pub presetGUID: GUID,
    pub encodeWidth: u32,
    pub encodeHeight: u32,
    pub darWidth: u32,
    pub darHeight: u32,
    pub frameRateNum: u32,
    pub frameRateDen: u32,
    pub enableEncodeAsync: u32,
    pub enablePTD: u32,
    pub bitfields: u32,
    pub privDataSize: u32,
    pub privData: *mut c_void,
    pub encodeConfig: *mut NV_ENC_CONFIG,
    pub maxEncodeWidth: u32,
    pub maxEncodeHeight: u32,
    pub maxMEHintCountsPerBlock: [u32; 8],
    pub tuningInfo: u32,
    pub bufferFormat: u32,
    pub reserved: [u32; 287],
    pub reserved2: [*mut c_void; 64],
}

impl Default for NV_ENC_INITIALIZE_PARAMS {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_REGISTER_RESOURCE {
    pub version: u32,
    pub resourceType: u32,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub subResourceIndex: u32,
    pub resourceToRegister: *mut c_void,
    pub registeredResource: *mut c_void,
    pub bufferFormat: u32,
    pub bufferUsage: u32,
    pub pInputFencePoint: *mut c_void,
    pub reserved1: [u32; 247],
    pub reserved2: [*mut c_void; 61],
}

impl Default for NV_ENC_REGISTER_RESOURCE {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_MAP_INPUT_RESOURCE {
    pub version: u32,
    pub subResourceIndex: u32,
    pub inputResource: *mut c_void,
    pub registeredResource: *mut c_void,
    pub mappedResource: *mut c_void,
    pub mappedBufferFmt: u32,
    pub reserved1: [u32; 251],
    pub reserved2: [*mut c_void; 63],
}

impl Default for NV_ENC_MAP_INPUT_RESOURCE {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_CREATE_BITSTREAM_BUFFER {
    pub version: u32,
    pub size: u32,
    pub memoryHeap: u32,
    pub reserved: u32,
    pub bitstreamBuffer: *mut c_void,
    pub bitstreamBufferPtr: *mut c_void,
    pub reserved1: [u32; 58],
    pub reserved2: [*mut c_void; 64],
}

impl Default for NV_ENC_CREATE_BITSTREAM_BUFFER {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_PIC_PARAMS {
    pub version: u32,
    pub inputWidth: u32,
    pub inputHeight: u32,
    pub inputPitch: u32,
    pub encodePicFlags: u32,
    pub frameIdx: u32,
    pub inputTimeStamp: u64,
    pub inputDuration: u64,
    pub inputBuffer: *mut c_void,
    pub outputBitstream: *mut c_void,
    pub completionEvent: *mut c_void,
    pub bufferFmt: u32,
    pub pictureStruct: u32,
    pub pictureType: u32,
    pub codecPicParams: [u64; 194],
    pub meHintCountsPerBlock: [u32; 8],
    pub meExternalHints: *mut c_void,
    pub reserved1: [u32; 6],
    pub reserved2: [*mut c_void; 2],
    pub qpDeltaMap: *mut i8,
    pub qpDeltaMapSize: u32,
    pub reservedBitFields: u32,
    pub meHintRefPicDist: [u16; 2],
    pub alphaBuffer: *mut c_void,
    pub meExternalSbHints: *mut c_void,
    pub meSbHintsCount: u32,
    pub reserved3: [u32; 285],
    pub reserved4: [*mut c_void; 58],
}

impl Default for NV_ENC_PIC_PARAMS {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_LOCK_BITSTREAM {
    pub version: u32,
    pub bitFields: u32,
    pub outputBitstream: *mut c_void,
    pub sliceOffsets: *mut u32,
    pub frameIdx: u32,
    pub hwEncodeStatus: u32,
    pub numSlices: u32,
    pub bitstreamSizeInBytes: u32,
    pub outputTimeStamp: u64,
    pub outputDuration: u64,
    pub bitstreamBufferPtr: *mut c_void,
    pub pictureType: u32,
    pub pictureStruct: u32,
    pub frameAvgQP: u32,
    pub frameSatd: u32,
    pub ltrFrameIdx: u32,
    pub ltrFrameOffset: u32,
    pub reserved: [u32; 236],
    pub reserved2: [*mut c_void; 64],
}

impl Default for NV_ENC_LOCK_BITSTREAM {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_SEQUENCE_PARAM_PAYLOAD {
    pub version: u32,
    pub inBufferSize: u32,
    pub spsId: u32,
    pub ppsId: u32,
    pub spsppsBuffer: *mut c_void,
    pub outSPSPPSPayloadSize: *mut u32,
    pub reserved: [u32; 250],
    pub reserved2: [*mut c_void; 64],
}

impl Default for NV_ENC_SEQUENCE_PARAM_PAYLOAD {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
pub struct NV_ENCODE_API_FUNCTION_LIST {
    pub version: u32,
    pub reserved: u32,
    pub nvEncOpenEncodeSession: Option<unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> u32>,
    pub nvEncGetEncodeGUIDCount: Option<unsafe extern "system" fn(*mut c_void, *mut u32) -> u32>,
    pub nvEncGetEncodeProfileGUIDCount: Option<unsafe extern "system" fn(*mut c_void, GUID, *mut u32) -> u32>,
    pub nvEncGetEncodeProfileGUIDs: Option<unsafe extern "system" fn(*mut c_void, GUID, *mut GUID, u32, *mut u32) -> u32>,
    pub nvEncGetEncodeGUIDs: Option<unsafe extern "system" fn(*mut c_void, *mut GUID, u32, *mut u32) -> u32>,
    pub nvEncGetInputFormatCount: Option<unsafe extern "system" fn(*mut c_void, GUID, *mut u32) -> u32>,
    pub nvEncGetInputFormats: Option<unsafe extern "system" fn(*mut c_void, GUID, *mut u32, u32, *mut u32) -> u32>,
    pub nvEncGetEncodeCaps: Option<unsafe extern "system" fn(*mut c_void, GUID, *mut c_void, *mut i32) -> u32>,
    pub nvEncGetEncodePresetCount: Option<unsafe extern "system" fn(*mut c_void, GUID, *mut u32) -> u32>,
    pub nvEncGetEncodePresetGUIDs: Option<unsafe extern "system" fn(*mut c_void, GUID, *mut GUID, u32, *mut u32) -> u32>,
    pub nvEncGetEncodePresetConfig: Option<unsafe extern "system" fn(*mut c_void, GUID, GUID, *mut NV_ENC_PRESET_CONFIG) -> u32>,
    pub nvEncInitializeEncoder: Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_INITIALIZE_PARAMS) -> u32>,
    pub nvEncCreateInputBuffer: Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32>,
    pub nvEncDestroyInputBuffer: Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32>,
    pub nvEncCreateBitstreamBuffer: Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_CREATE_BITSTREAM_BUFFER) -> u32>,
    pub nvEncDestroyBitstreamBuffer: Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32>,
    pub nvEncEncodePicture: Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_PIC_PARAMS) -> u32>,
    pub nvEncLockBitstream: Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_LOCK_BITSTREAM) -> u32>,
    pub nvEncUnlockBitstream: Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32>,
    pub nvEncLockInputBuffer: Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32>,
    pub nvEncUnlockInputBuffer: Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32>,
    pub nvEncGetEncodeStats: Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32>,
    pub nvEncGetSequenceParams: Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_SEQUENCE_PARAM_PAYLOAD) -> u32>,
    pub nvEncRegisterAsyncEvent: Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32>,
    pub nvEncUnregisterAsyncEvent: Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32>,
    pub nvEncMapInputResource: Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_MAP_INPUT_RESOURCE) -> u32>,
    pub nvEncUnmapInputResource: Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32>,
    pub nvEncDestroyEncoder: Option<unsafe extern "system" fn(*mut c_void) -> u32>,
    pub nvEncInvalidateRefFrames: Option<unsafe extern "system" fn(*mut c_void, u64) -> u32>,
    pub nvEncOpenEncodeSessionEx: Option<unsafe extern "system" fn(*mut NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS, *mut *mut c_void) -> u32>,
    pub nvEncRegisterResource: Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_REGISTER_RESOURCE) -> u32>,
    pub nvEncUnregisterResource: Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32>,
    pub nvEncReconfigureEncoder: Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32>,
    pub reserved1: *mut c_void,
    pub nvEncCreateMVBuffer: Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32>,
    pub nvEncDestroyMVBuffer: Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32>,
    pub nvEncRunMotionEstimationOnly: Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32>,
    pub nvEncGetLastErrorString: Option<unsafe extern "system" fn(*mut c_void) -> *const i8>,
    pub nvEncSetIOCudaStreams: Option<unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> u32>,
    pub nvEncGetEncodePresetConfigEx: Option<unsafe extern "system" fn(*mut c_void, GUID, GUID, u32, *mut NV_ENC_PRESET_CONFIG) -> u32>,
    pub nvEncGetSequenceParamEx: Option<unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *mut u32) -> u32>,
    pub reserved2: [*mut c_void; 277],
}

impl Default for NV_ENCODE_API_FUNCTION_LIST {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

// Compile-time NVENC 12.0 ABI size & offset assertions
const _: () = assert!(std::mem::size_of::<NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS>() == 1552);
const _: () = assert!(std::mem::size_of::<NV_ENC_RC_PARAMS>() == 128);
const _: () = assert!(std::mem::offset_of!(NV_ENC_RC_PARAMS, qpMapMode) == 96);
const _: () = assert!(std::mem::offset_of!(NV_ENC_RC_PARAMS, multiPass) == 100);
const _: () = assert!(std::mem::size_of::<NV_ENC_CONFIG>() == 3584);
const _: () = assert!(std::mem::offset_of!(NV_ENC_CONFIG, rcParams) == 40);
const _: () = assert!(std::mem::offset_of!(NV_ENC_CONFIG, encodeCodecConfig) == 168);
const _: () = assert!(std::mem::size_of::<NV_ENC_PRESET_CONFIG>() == 5128);
const _: () = assert!(std::mem::offset_of!(NV_ENC_PRESET_CONFIG, presetCfg) == 8);
const _: () = assert!(std::mem::size_of::<NV_ENC_INITIALIZE_PARAMS>() == 1808);
const _: () = assert!(std::mem::offset_of!(NV_ENC_INITIALIZE_PARAMS, encodeConfig) == 88);
const _: () = assert!(std::mem::offset_of!(NV_ENC_INITIALIZE_PARAMS, maxEncodeWidth) == 96);
const _: () = assert!(std::mem::offset_of!(NV_ENC_INITIALIZE_PARAMS, tuningInfo) == 136);
const _: () = assert!(std::mem::size_of::<NV_ENC_REGISTER_RESOURCE>() == 1536);
const _: () = assert!(std::mem::offset_of!(NV_ENC_REGISTER_RESOURCE, registeredResource) == 32);
const _: () = assert!(std::mem::offset_of!(NV_ENC_REGISTER_RESOURCE, bufferFormat) == 40);
const _: () = assert!(std::mem::size_of::<NV_ENC_MAP_INPUT_RESOURCE>() == 1544);
const _: () = assert!(std::mem::offset_of!(NV_ENC_MAP_INPUT_RESOURCE, mappedResource) == 24);
const _: () = assert!(std::mem::size_of::<NV_ENC_CREATE_BITSTREAM_BUFFER>() == 776);
const _: () = assert!(std::mem::offset_of!(NV_ENC_CREATE_BITSTREAM_BUFFER, bitstreamBuffer) == 16);
const _: () = assert!(std::mem::size_of::<NV_ENC_PIC_PARAMS>() == 3360);
const _: () = assert!(std::mem::offset_of!(NV_ENC_PIC_PARAMS, codecPicParams) == 80);
const _: () = assert!(std::mem::offset_of!(NV_ENC_PIC_PARAMS, alphaBuffer) == 1736);
const _: () = assert!(std::mem::size_of::<NV_ENC_LOCK_BITSTREAM>() == 1544);
const _: () = assert!(std::mem::offset_of!(NV_ENC_LOCK_BITSTREAM, bitstreamSizeInBytes) == 36);
const _: () = assert!(std::mem::offset_of!(NV_ENC_LOCK_BITSTREAM, outputTimeStamp) == 40);
const _: () = assert!(std::mem::offset_of!(NV_ENC_LOCK_BITSTREAM, bitstreamBufferPtr) == 56);
const _: () = assert!(std::mem::offset_of!(NV_ENC_LOCK_BITSTREAM, pictureType) == 64);
const _: () = assert!(std::mem::size_of::<NV_ENC_SEQUENCE_PARAM_PAYLOAD>() == 1544);
const _: () = assert!(std::mem::size_of::<NV_ENCODE_API_FUNCTION_LIST>() == 2552);
const _: () = assert!(std::mem::offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncOpenEncodeSessionEx) == 240);
const _: () = assert!(std::mem::offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetEncodePresetConfigEx) == 320);

pub struct NvencApi {
    module: HMODULE,
    pub fns: NV_ENCODE_API_FUNCTION_LIST,
}

unsafe impl Send for NvencApi {}
unsafe impl Sync for NvencApi {}

impl NvencApi {
    pub fn load() -> Result<Self, CaptureError> {
        Self::load_from_name("nvEncodeAPI64.dll")
    }

    pub fn load_from_name(dll_name: &str) -> Result<Self, CaptureError> {
        let wide = HSTRING::from(dll_name);
        let module = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) };
        if module.is_invalid() {
            return Err(CaptureError::UnsupportedGpu(format!(
                "{dll_name} not found (NVIDIA driver required)"
            )));
        }

        let max_ver_proc = unsafe {
            GetProcAddress(module, PCSTR(b"NvEncodeAPIGetMaxSupportedVersion\0".as_ptr()))
        };
        if !max_ver_proc.is_null() {
            let get_max: unsafe extern "system" fn(*mut u32) -> u32 =
                unsafe { std::mem::transmute(max_ver_proc) };
            let mut max_ver = 0u32;
            let status = unsafe { get_max(&mut max_ver) };
            if status == NV_ENC_SUCCESS {
                let major = (max_ver >> 4) & 0xF;
                let minor = max_ver & 0xF;
                if major < NVENCAPI_MAJOR_VERSION && max_ver < NVENCAPI_VERSION {
                    unsafe {
                        let _ = FreeLibrary(module);
                    }
                    return Err(CaptureError::UnsupportedGpu(format!(
                        "NVENC driver version {major}.{minor} < 12.0"
                    )));
                }
            }
        }

        let create_proc = unsafe {
            GetProcAddress(module, PCSTR(b"NvEncodeAPICreateInstance\0".as_ptr()))
        };
        if create_proc.is_null() {
            unsafe {
                let _ = FreeLibrary(module);
            }
            return Err(CaptureError::Nvenc(
                "NvEncodeAPICreateInstance export missing".to_string(),
            ));
        }

        let create_instance: unsafe extern "system" fn(*mut NV_ENCODE_API_FUNCTION_LIST) -> u32 =
            unsafe { std::mem::transmute(create_proc) };

        let mut fns = NV_ENCODE_API_FUNCTION_LIST {
            version: NV_ENCODE_API_FUNCTION_LIST_VER,
            ..Default::default()
        };
        let status = unsafe { create_instance(&mut fns) };
        if status != NV_ENC_SUCCESS {
            unsafe {
                let _ = FreeLibrary(module);
            }
            return Err(CaptureError::Nvenc(format!(
                "NvEncodeAPICreateInstance failed with status {status}"
            )));
        }

        Ok(Self { module, fns })
    }
}

impl Drop for NvencApi {
    fn drop(&mut self) {
        if !self.module.is_invalid() {
            unsafe {
                let _ = FreeLibrary(self.module);
            }
        }
    }
}

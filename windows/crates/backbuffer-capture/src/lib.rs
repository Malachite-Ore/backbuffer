#![deny(warnings)]

pub mod audio_wasapi;
pub mod capture_dxgi;
pub mod capture_wgc;
pub mod coordinator;
pub mod d3d11_device;
pub mod encoder_nvenc;
pub mod hdr_tonemap;
pub mod nvenc_ffi;
pub mod video_processor;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("Unsupported GPU: {0}")]
    UnsupportedGpu(String),
    #[error("D3D11/DXGI error: {0}")]
    Graphics(String),
    #[error("Shader compilation error: {0}")]
    Shader(String),
    #[error("NVENC error: {0}")]
    Nvenc(String),
    #[error("DXGI access lost")]
    AccessLost,
    #[error("Device removed: {0}")]
    DeviceRemoved(String),
    #[error("Capture target closed")]
    TargetClosed,
    #[error("WASAPI audio error: {0}")]
    Audio(String),
    #[error("Core error: {0}")]
    Core(#[from] backbuffer_core::model::CoreError),
    #[error("Windows API error: {0}")]
    Windows(#[from] windows::core::Error),
}

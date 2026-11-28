use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::Once;

use egui::{ClippedPrimitive, Context, ImageData, Key, Pos2, RawInput, Rect, TextureId, Ui, Vec2};
use windows::core::{s, w, Interface, PCSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D11_SRV_DIMENSION_TEXTURE2D, D3D_DRIVER_TYPE_HARDWARE,
    D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11BlendState, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext,
    ID3D11InputLayout, ID3D11PixelShader, ID3D11RasterizerState, ID3D11RenderTargetView,
    ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_INDEX_BUFFER, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BIND_VERTEX_BUFFER, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD,
    D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_COMPARISON_ALWAYS, D3D11_CPU_ACCESS_WRITE,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CULL_NONE, D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_LINEAR,
    D3D11_INPUT_ELEMENT_DESC, D3D11_INPUT_PER_VERTEX_DATA, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_WRITE_DISCARD, D3D11_RENDER_TARGET_BLEND_DESC, D3D11_RASTERIZER_DESC,
    D3D11_SAMPLER_DESC, D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA,
    D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
    D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R32G32_FLOAT, DXGI_FORMAT_R32_UINT,
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIAdapter, IDXGIFactory2, IDXGISwapChain1, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{SetProcessWorkingSetSizeEx, SETPROCESSWORKINGSETSIZEEX_FLAGS};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_RETURN, VK_RIGHT, VK_TAB, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetWindowLongPtrW,
    LoadCursorW, PeekMessageW, RegisterClassW, SetWindowLongPtrW, ShowWindow, TranslateMessage,
    CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, IDC_ARROW, MSG, PM_REMOVE, SW_SHOW,
    WM_CHAR, WM_CLOSE, WM_CREATE, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SIZE, WNDCLASSW, WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW,
};

const EGUI_HLSL: &str = r#"
cbuffer ScreenParams : register(b0) {
    float2 screen_size;
    float2 _pad;
};

struct VSInput {
    float2 pos : POSITION;
    float2 uv  : TEXCOORD0;
    float4 col : COLOR0;
};

struct PSInput {
    float4 pos : SV_POSITION;
    float2 uv  : TEXCOORD0;
    float4 col : COLOR0;
};

PSInput vs_main(VSInput input) {
    PSInput output;
    float2 ndc = (input.pos / screen_size) * float2(2.0, -2.0) + float2(-1.0, 1.0);
    output.pos = float4(ndc, 0.0, 1.0);
    output.uv = input.uv;
    output.col = input.col;
    return output;
}

Texture2D tex0 : register(t0);
SamplerState samp0 : register(s0);

float4 ps_main(PSInput input) : SV_TARGET {
    return input.col * tex0.Sample(samp0, input.uv);
}
"#;

static REGISTER_CLASS: Once = Once::new();
const WINDOW_CLASS_NAME: windows::core::PCWSTR = w!("BackbufferEguiConsoleWindow");

struct WindowInputState {
    events: Vec<egui::Event>,
    should_close: bool,
    pending_resize: Option<(u32, u32)>,
}

impl WindowInputState {
    fn new() -> Self {
        Self {
            events: Vec::new(),
            should_close: false,
            pending_resize: None,
        }
    }
}

pub struct D3D11EguiHost {
    hwnd: HWND,
    input_state: Box<WindowInputState>,
    egui_ctx: Context,
    device: Option<ID3D11Device>,
    context: Option<ID3D11DeviceContext>,
    swapchain: Option<IDXGISwapChain1>,
    rtv: Option<ID3D11RenderTargetView>,
    vs: Option<ID3D11VertexShader>,
    ps: Option<ID3D11PixelShader>,
    input_layout: Option<ID3D11InputLayout>,
    cbuffer: Option<ID3D11Buffer>,
    blend_state: Option<ID3D11BlendState>,
    raster_state: Option<ID3D11RasterizerState>,
    sampler_state: Option<ID3D11SamplerState>,
    vb: Option<ID3D11Buffer>,
    vb_capacity: usize,
    ib: Option<ID3D11Buffer>,
    ib_capacity: usize,
    textures: HashMap<TextureId, (ID3D11Texture2D, ID3D11ShaderResourceView)>,
    width: u32,
    height: u32,
    start_time: std::time::Instant,
}

impl D3D11EguiHost {
    pub fn create(title: &str, width: u32, height: u32, visible: bool) -> Result<Self, String> {
        let hinstance = unsafe { GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))? };

        REGISTER_CLASS.call_once(|| unsafe {
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinstance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: WINDOW_CLASS_NAME,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
        });

        let mut input_state = Box::new(WindowInputState::new());
        let state_ptr: *mut WindowInputState = &mut *input_state;

        let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_APPWINDOW,
                WINDOW_CLASS_NAME,
                windows::core::PCWSTR(title_wide.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                120,
                120,
                width as i32,
                height as i32,
                None,
                None,
                Some(hinstance.into()),
                Some(state_ptr as *const c_void),
            )
            .map_err(|e| format!("CreateWindowExW: {e}"))?
        };

        if visible {
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
        }

        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut rect);
        }
        let client_w = (rect.right - rect.left).max(1) as u32;
        let client_h = (rect.bottom - rect.top).max(1) as u32;

        let (device, context) = create_d3d11_device()?;
        let swapchain = create_swapchain(&device, hwnd, client_w, client_h)?;
        let rtv = create_rtv(&device, &swapchain)?;
        let (vs, ps, input_layout) = create_shaders_and_layout(&device)?;
        let cbuffer = create_cbuffer(&device)?;
        let (blend_state, raster_state, sampler_state) = create_pipeline_states(&device)?;

        Ok(Self {
            hwnd,
            input_state,
            egui_ctx: Context::default(),
            device: Some(device),
            context: Some(context),
            swapchain: Some(swapchain),
            rtv: Some(rtv),
            vs: Some(vs),
            ps: Some(ps),
            input_layout: Some(input_layout),
            cbuffer: Some(cbuffer),
            blend_state: Some(blend_state),
            raster_state: Some(raster_state),
            sampler_state: Some(sampler_state),
            vb: None,
            vb_capacity: 0,
            ib: None,
            ib_capacity: 0,
            textures: HashMap::new(),
            width: client_w,
            height: client_h,
            start_time: std::time::Instant::now(),
        })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn render_frame(&mut self, mut run_ui: impl FnMut(&mut Ui)) -> Result<bool, String> {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, Some(self.hwnd), 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        if self.input_state.should_close {
            return Ok(false);
        }

        if let Some((new_w, new_h)) = self.input_state.pending_resize.take() {
            if new_w > 0 && new_h > 0 && (new_w != self.width || new_h != self.height) {
                self.resize(new_w, new_h)?;
            }
        }

        let events = std::mem::take(&mut self.input_state.events);
        let raw_input = RawInput {
            screen_rect: Some(Rect::from_min_size(
                Pos2::ZERO,
                Vec2::new(self.width as f32, self.height as f32),
            )),
            time: Some(self.start_time.elapsed().as_secs_f64()),
            events,
            ..Default::default()
        };

        let mut full_output = self.egui_ctx.run_ui(raw_input, |ui| {
            run_ui(ui);
        });

        self.apply_textures_delta(&full_output.textures_delta)?;
        full_output.textures_delta.clear();
        let primitives = self.egui_ctx.tessellate(full_output.shapes, full_output.pixels_per_point);
        self.render_primitives(&primitives)?;

        if let Some(sc) = &self.swapchain {
            unsafe {
                let _ = sc.Present(1, windows::Win32::Graphics::Dxgi::DXGI_PRESENT(0));
            }
        }

        Ok(!self.input_state.should_close)
    }

    fn resize(&mut self, new_w: u32, new_h: u32) -> Result<(), String> {
        if let Some(ctx) = &self.context {
            unsafe {
                ctx.OMSetRenderTargets(None, None);
            }
        }
        self.rtv = None;

        if let (Some(sc), Some(dev)) = (&self.swapchain, &self.device) {
            unsafe {
                sc.ResizeBuffers(2, new_w, new_h, DXGI_FORMAT_B8G8R8A8_UNORM, Default::default())
                    .map_err(|e| format!("ResizeBuffers: {e}"))?;
            }
            self.rtv = Some(create_rtv(dev, sc)?);
            self.width = new_w;
            self.height = new_h;
        }
        Ok(())
    }

    fn apply_textures_delta(&mut self, delta: &egui::TexturesDelta) -> Result<(), String> {
        let device = self.device.as_ref().ok_or("Device missing")?;
        for (id, image_deltas) in &delta.set {
            for image_delta in image_deltas {
                let rgba_bytes: Vec<u8> = match &image_delta.image {
                    ImageData::Color(color_img) => {
                        let mut bytes = Vec::with_capacity(color_img.pixels.len() * 4);
                        for p in &color_img.pixels {
                            bytes.extend_from_slice(&p.to_array());
                        }
                        bytes
                    }
                };

                let [w, h] = image_delta.image.size();
                if let Some(pos) = image_delta.pos {
                if let Some((tex, _)) = self.textures.get(id) {
                    if let Some(ctx) = &self.context {
                        let box_region = windows::Win32::Graphics::Direct3D11::D3D11_BOX {
                            left: pos[0] as u32,
                            top: pos[1] as u32,
                            front: 0,
                            right: (pos[0] + w) as u32,
                            bottom: (pos[1] + h) as u32,
                            back: 1,
                        };
                        unsafe {
                            ctx.UpdateSubresource(
                                tex,
                                0,
                                Some(&box_region),
                                rgba_bytes.as_ptr() as *const c_void,
                                (w * 4) as u32,
                                0,
                            );
                        }
                    }
                }
            } else {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w as u32,
                    Height: h as u32,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    ..Default::default()
                };
                let init_data = D3D11_SUBRESOURCE_DATA {
                    pSysMem: rgba_bytes.as_ptr() as *const c_void,
                    SysMemPitch: (w * 4) as u32,
                    SysMemSlicePitch: 0,
                };
                let mut tex: Option<ID3D11Texture2D> = None;
                unsafe {
                    device
                        .CreateTexture2D(&desc, Some(&init_data), Some(&mut tex))
                        .map_err(|e| format!("CreateTexture2D: {e}"))?;
                }
                let tex = tex.ok_or("CreateTexture2D returned None")?;
                let mut srv_desc = windows::Win32::Graphics::Direct3D11::D3D11_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                srv_desc.Anonymous.Texture2D.MipLevels = 1;
                let mut srv: Option<ID3D11ShaderResourceView> = None;
                unsafe {
                    device
                        .CreateShaderResourceView(&tex, Some(&srv_desc), Some(&mut srv))
                        .map_err(|e| format!("CreateShaderResourceView: {e}"))?;
                }
                let srv = srv.ok_or("CreateShaderResourceView returned None")?;
                self.textures.insert(*id, (tex, srv));
            }
            }
        }

        for id in &delta.free {
            self.textures.remove(id);
        }
        Ok(())
    }

    fn render_primitives(&mut self, primitives: &[ClippedPrimitive]) -> Result<(), String> {
        let context = self.context.clone().ok_or("Context missing")?;
        let rtv = self.rtv.clone().ok_or("RTV missing")?;

        let clear_color = [0.094_f32, 0.094, 0.102, 1.0]; // #18181A Graphite
        unsafe {
            context.ClearRenderTargetView(&rtv, &clear_color);
            context.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            let viewport = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: self.width as f32,
                Height: self.height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            context.RSSetViewports(Some(&[viewport]));

            if let Some(cb) = &self.cbuffer {
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                if context.Map(cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped)).is_ok() {
                    let data = [self.width as f32, self.height as f32, 0.0f32, 0.0f32];
                    ptr::copy_nonoverlapping(data.as_ptr(), mapped.pData as *mut f32, 4);
                    context.Unmap(cb, 0);
                }
                context.VSSetConstantBuffers(0, Some(&[Some(cb.clone())]));
            }

            context.IASetInputLayout(self.input_layout.as_ref());
            context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(self.vs.as_ref(), None);
            context.PSSetShader(self.ps.as_ref(), None);
            context.PSSetSamplers(0, Some(&[self.sampler_state.clone()]));
            context.OMSetBlendState(self.blend_state.as_ref(), None, 0xFFFFFFFF);
            context.RSSetState(self.raster_state.as_ref());
        }

        for clipped in primitives {
            if let egui::epaint::Primitive::Mesh(mesh) = &clipped.primitive {
                if mesh.vertices.is_empty() || mesh.indices.is_empty() {
                    continue;
                }
                self.ensure_buffers(mesh.vertices.len(), mesh.indices.len())?;

                let vb = self.vb.as_ref().unwrap();
                let ib = self.ib.as_ref().unwrap();
                unsafe {
                    let mut mapped_v = D3D11_MAPPED_SUBRESOURCE::default();
                    if context.Map(vb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped_v)).is_ok() {
                        ptr::copy_nonoverlapping(
                            mesh.vertices.as_ptr(),
                            mapped_v.pData as *mut egui::epaint::Vertex,
                            mesh.vertices.len(),
                        );
                        context.Unmap(vb, 0);
                    }

                    let mut mapped_i = D3D11_MAPPED_SUBRESOURCE::default();
                    if context.Map(ib, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped_i)).is_ok() {
                        ptr::copy_nonoverlapping(
                            mesh.indices.as_ptr(),
                            mapped_i.pData as *mut u32,
                            mesh.indices.len(),
                        );
                        context.Unmap(ib, 0);
                    }

                    let stride = size_of::<egui::epaint::Vertex>() as u32;
                    let offset = 0u32;
                    context.IASetVertexBuffers(0, 1, Some(&Some(vb.clone())), Some(&stride), Some(&offset));
                    context.IASetIndexBuffer(ib, DXGI_FORMAT_R32_UINT, 0);

                    let scissor = RECT {
                        left: (clipped.clip_rect.min.x.max(0.0) as i32),
                        top: (clipped.clip_rect.min.y.max(0.0) as i32),
                        right: (clipped.clip_rect.max.x.min(self.width as f32) as i32),
                        bottom: (clipped.clip_rect.max.y.min(self.height as f32) as i32),
                    };
                    context.RSSetScissorRects(Some(&[scissor]));

                    if let Some((_, srv)) = self.textures.get(&mesh.texture_id) {
                        context.PSSetShaderResources(0, Some(&[Some(srv.clone())]));
                        context.DrawIndexed(mesh.indices.len() as u32, 0, 0);
                    }
                }
            }
        }

        Ok(())
    }

    fn ensure_buffers(&mut self, v_count: usize, i_count: usize) -> Result<(), String> {
        let device = self.device.as_ref().ok_or("Device missing")?;
        if v_count > self.vb_capacity {
            let cap = v_count.next_power_of_two().max(1024);
            let desc = windows::Win32::Graphics::Direct3D11::D3D11_BUFFER_DESC {
                ByteWidth: (cap * size_of::<egui::epaint::Vertex>()) as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut buf: Option<ID3D11Buffer> = None;
            unsafe {
                device
                    .CreateBuffer(&desc, None, Some(&mut buf))
                    .map_err(|e| format!("CreateBuffer VB: {e}"))?;
            }
            self.vb = buf;
            self.vb_capacity = cap;
        }

        if i_count > self.ib_capacity {
            let cap = i_count.next_power_of_two().max(2048);
            let desc = windows::Win32::Graphics::Direct3D11::D3D11_BUFFER_DESC {
                ByteWidth: (cap * size_of::<u32>()) as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_INDEX_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut buf: Option<ID3D11Buffer> = None;
            unsafe {
                device
                    .CreateBuffer(&desc, None, Some(&mut buf))
                    .map_err(|e| format!("CreateBuffer IB: {e}"))?;
            }
            self.ib = buf;
            self.ib_capacity = cap;
        }
        Ok(())
    }

    /// Strict teardown: ClearState -> Flush -> drop all COM refs -> DestroyWindow -> trim working set.
    pub fn teardown(mut self) {
        if let Some(ctx) = &self.context {
            unsafe {
                ctx.ClearState();
                ctx.Flush();
            }
        }
        self.textures.clear();
        self.vb = None;
        self.ib = None;
        self.sampler_state = None;
        self.raster_state = None;
        self.blend_state = None;
        self.cbuffer = None;
        self.input_layout = None;
        self.ps = None;
        self.vs = None;
        self.rtv = None;
        self.swapchain = None;
        self.context = None;
        self.device = None;

        unsafe {
            let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
            let _ = SetProcessWorkingSetSizeEx(
                GetCurrentProcess(),
                usize::MAX,
                usize::MAX,
                SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
            );
        }
    }
}

fn create_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    let feature_levels = [D3D_FEATURE_LEVEL_11_0];
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
    }
    Ok((
        device.ok_or("D3D11Device is None")?,
        context.ok_or("D3D11DeviceContext is None")?,
    ))
}

fn create_swapchain(
    device: &ID3D11Device,
    hwnd: HWND,
    width: u32,
    height: u32,
) -> Result<IDXGISwapChain1, String> {
    let dxgi_device: IDXGIDevice = device.cast().map_err(|e| format!("cast IDXGIDevice: {e}"))?;
    let adapter: IDXGIAdapter = unsafe { dxgi_device.GetAdapter().map_err(|e| format!("GetAdapter: {e}"))? };
    let factory: IDXGIFactory2 = unsafe { adapter.GetParent().map_err(|e| format!("GetParent IDXGIFactory2: {e}"))? };

    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: width,
        Height: height,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        ..Default::default()
    };

    unsafe {
        factory
            .CreateSwapChainForHwnd(device, hwnd, &desc, None, None)
            .map_err(|e| format!("CreateSwapChainForHwnd: {e}"))
    }
}

fn create_rtv(device: &ID3D11Device, swapchain: &IDXGISwapChain1) -> Result<ID3D11RenderTargetView, String> {
    let backbuffer: ID3D11Texture2D = unsafe { swapchain.GetBuffer(0).map_err(|e| format!("GetBuffer(0): {e}"))? };
    let mut rtv: Option<ID3D11RenderTargetView> = None;
    unsafe {
        device
            .CreateRenderTargetView(&backbuffer, None, Some(&mut rtv))
            .map_err(|e| format!("CreateRenderTargetView: {e}"))?;
    }
    rtv.ok_or_else(|| "RTV is None".to_string())
}

fn compile_shader(entry: PCSTR, target: PCSTR) -> Result<Vec<u8>, String> {
    let mut blob = None;
    let mut err_blob = None;
    let res = unsafe {
        D3DCompile(
            EGUI_HLSL.as_ptr() as *const c_void,
            EGUI_HLSL.len(),
            None,
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut blob,
            Some(&mut err_blob),
        )
    };
    if let Err(e) = res {
        let msg = err_blob
            .map(|b| unsafe {
                let slice = std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize());
                String::from_utf8_lossy(slice).into_owned()
            })
            .unwrap_or_default();
        return Err(format!("D3DCompile failed: {e} {msg}"));
    }
    let blob = blob.ok_or("Shader blob is None")?;
    let bytes = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize()).to_vec()
    };
    Ok(bytes)
}

fn create_shaders_and_layout(
    device: &ID3D11Device,
) -> Result<(ID3D11VertexShader, ID3D11PixelShader, ID3D11InputLayout), String> {
    let vs_bytes = compile_shader(s!("vs_main"), s!("vs_5_0"))?;
    let ps_bytes = compile_shader(s!("ps_main"), s!("ps_5_0"))?;

    let mut vs: Option<ID3D11VertexShader> = None;
    let mut ps: Option<ID3D11PixelShader> = None;
    unsafe {
        device
            .CreateVertexShader(&vs_bytes, None, Some(&mut vs))
            .map_err(|e| format!("CreateVertexShader: {e}"))?;
        device
            .CreatePixelShader(&ps_bytes, None, Some(&mut ps))
            .map_err(|e| format!("CreatePixelShader: {e}"))?;
    }

    let layout_desc = [
        D3D11_INPUT_ELEMENT_DESC {
            SemanticName: s!("POSITION"),
            SemanticIndex: 0,
            Format: DXGI_FORMAT_R32G32_FLOAT,
            InputSlot: 0,
            AlignedByteOffset: 0,
            InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
            InstanceDataStepRate: 0,
        },
        D3D11_INPUT_ELEMENT_DESC {
            SemanticName: s!("TEXCOORD"),
            SemanticIndex: 0,
            Format: DXGI_FORMAT_R32G32_FLOAT,
            InputSlot: 0,
            AlignedByteOffset: 8,
            InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
            InstanceDataStepRate: 0,
        },
        D3D11_INPUT_ELEMENT_DESC {
            SemanticName: s!("COLOR"),
            SemanticIndex: 0,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            InputSlot: 0,
            AlignedByteOffset: 16,
            InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
            InstanceDataStepRate: 0,
        },
    ];

    let mut input_layout: Option<ID3D11InputLayout> = None;
    unsafe {
        device
            .CreateInputLayout(&layout_desc, &vs_bytes, Some(&mut input_layout))
            .map_err(|e| format!("CreateInputLayout: {e}"))?;
    }

    Ok((
        vs.ok_or("VS None")?,
        ps.ok_or("PS None")?,
        input_layout.ok_or("InputLayout None")?,
    ))
}

fn create_cbuffer(device: &ID3D11Device) -> Result<ID3D11Buffer, String> {
    let desc = windows::Win32::Graphics::Direct3D11::D3D11_BUFFER_DESC {
        ByteWidth: 16,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        ..Default::default()
    };
    let mut cb: Option<ID3D11Buffer> = None;
    unsafe {
        device
            .CreateBuffer(&desc, None, Some(&mut cb))
            .map_err(|e| format!("CreateBuffer CB: {e}"))?;
    }
    cb.ok_or_else(|| "CB None".to_string())
}

fn create_pipeline_states(
    device: &ID3D11Device,
) -> Result<(ID3D11BlendState, ID3D11RasterizerState, ID3D11SamplerState), String> {
    let mut blend_desc = windows::Win32::Graphics::Direct3D11::D3D11_BLEND_DESC::default();
    blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
        BlendEnable: true.into(),
        SrcBlend: D3D11_BLEND_ONE,
        DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
        BlendOp: D3D11_BLEND_OP_ADD,
        SrcBlendAlpha: D3D11_BLEND_ONE,
        DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
        BlendOpAlpha: D3D11_BLEND_OP_ADD,
        RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
    };
    let mut blend_state: Option<ID3D11BlendState> = None;
    unsafe {
        device
            .CreateBlendState(&blend_desc, Some(&mut blend_state))
            .map_err(|e| format!("CreateBlendState: {e}"))?;
    }

    let raster_desc = D3D11_RASTERIZER_DESC {
        FillMode: D3D11_FILL_SOLID,
        CullMode: D3D11_CULL_NONE,
        ScissorEnable: true.into(),
        DepthClipEnable: true.into(),
        ..Default::default()
    };
    let mut raster_state: Option<ID3D11RasterizerState> = None;
    unsafe {
        device
            .CreateRasterizerState(&raster_desc, Some(&mut raster_state))
            .map_err(|e| format!("CreateRasterizerState: {e}"))?;
    }

    let sampler_desc = D3D11_SAMPLER_DESC {
        Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
        ComparisonFunc: D3D11_COMPARISON_ALWAYS,
        MaxLOD: f32::MAX,
        ..Default::default()
    };
    let mut sampler_state: Option<ID3D11SamplerState> = None;
    unsafe {
        device
            .CreateSamplerState(&sampler_desc, Some(&mut sampler_state))
            .map_err(|e| format!("CreateSamplerState: {e}"))?;
    }

    Ok((
        blend_state.ok_or("BlendState None")?,
        raster_state.ok_or("RasterState None")?,
        sampler_state.ok_or("SamplerState None")?,
    ))
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_CREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return LRESULT(0);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowInputState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;

    match msg {
        WM_CLOSE | WM_DESTROY => {
            state.should_close = true;
            LRESULT(0)
        }
        WM_SIZE => {
            let w = (lparam.0 & 0xFFFF) as u32;
            let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
            state.pending_resize = Some((w, h));
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            state.events.push(egui::Event::PointerMoved(Pos2::new(x, y)));
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let (button, pressed) = match msg {
                WM_LBUTTONDOWN => (egui::PointerButton::Primary, true),
                WM_LBUTTONUP => (egui::PointerButton::Primary, false),
                WM_RBUTTONDOWN => (egui::PointerButton::Secondary, true),
                WM_RBUTTONUP => (egui::PointerButton::Secondary, false),
                WM_MBUTTONDOWN => (egui::PointerButton::Middle, true),
                _ => (egui::PointerButton::Middle, false),
            };
            state.events.push(egui::Event::PointerButton {
                pos: Pos2::new(x, y),
                button,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as f32 / 120.0 * 32.0;
            state.events.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: Vec2::new(0.0, delta),
                phase: egui::TouchPhase::Move,
                modifiers: egui::Modifiers::NONE,
                source: egui::MouseWheelSource::Wheel,
            });
            LRESULT(0)
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wparam.0 as u32) {
                if !ch.is_control() {
                    state.events.push(egui::Event::Text(ch.to_string()));
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 {
                state.should_close = true;
                return LRESULT(0);
            }
            if let Some(key) = map_vk_to_egui(vk) {
                state.events.push(egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn map_vk_to_egui(vk: u16) -> Option<Key> {
    match vk {
        x if x == VK_BACK.0 => Some(Key::Backspace),
        x if x == VK_DELETE.0 => Some(Key::Delete),
        x if x == VK_RETURN.0 => Some(Key::Enter),
        x if x == VK_TAB.0 => Some(Key::Tab),
        x if x == VK_LEFT.0 => Some(Key::ArrowLeft),
        x if x == VK_RIGHT.0 => Some(Key::ArrowRight),
        x if x == VK_UP.0 => Some(Key::ArrowUp),
        x if x == VK_DOWN.0 => Some(Key::ArrowDown),
        x if x == VK_HOME.0 => Some(Key::Home),
        x if x == VK_END.0 => Some(Key::End),
        _ => None,
    }
}

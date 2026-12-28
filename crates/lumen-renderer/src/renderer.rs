use std::mem::size_of;
use windows::core::{s, Interface, Result};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    ID3DBlob, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_0,
    D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader,
    ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D,
    ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BUFFER_DESC, D3D11_COMPARISON_NEVER, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_WRITE_DISCARD,
    D3D11_SAMPLER_DESC, D3D11_SDK_VERSION, D3D11_SHADER_RESOURCE_VIEW_DESC,
    D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_TEX2D_SRV, D3D11_TEXTURE2D_DESC,
    D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12,
    DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIAdapter3, IDXGIDevice, IDXGIFactory2, IDXGIFactory6,
    IDXGISwapChain1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_GPU_PREFERENCE_MINIMUM_POWER,
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, DXGI_PRESENT,
    DXGI_QUERY_VIDEO_MEMORY_INFO, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

const SHADER_SOURCE: &str = r#"
cbuffer Params : register(b0) {
    float u_time;
    float u_aspect;
    float2 _pad;
};

struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

VSOut vs_main(uint vid : SV_VertexID) {
    // Fullscreen triangle without a vertex buffer
    float2 p = float2((vid << 1) & 2, vid & 2);
    VSOut o;
    o.pos = float4(p * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    o.uv = p;
    return o;
}

float4 ps_main(VSOut i) : SV_Target {
    float2 uv = i.uv;
    float2 c = (uv - 0.5) * float2(u_aspect, 1.0);

    // Slow drifting aurora waves (Lumen ambient proof-of-concept)
    float t = u_time * 0.35;
    float w1 = sin(c.x * 2.2 + t) * cos(c.y * 1.8 - t * 0.7);
    float w2 = sin((c.x + c.y) * 2.7 - t * 0.85);
    float glow = saturate(0.5 + 0.35 * w1 + 0.25 * w2);

    float3 deep_navy = float3(0.035, 0.045, 0.095);
    float3 lumen_indigo = float3(0.11, 0.17, 0.38);
    float3 lumen_amber = float3(0.88, 0.52, 0.18);

    float3 col = lerp(deep_navy, lumen_indigo, smoothstep(0.15, 0.75, glow));
    float ember = smoothstep(0.72, 1.0, glow) * (1.0 - smoothstep(0.0, 0.9, length(c)));
    col = lerp(col, lumen_amber, ember * 0.55);

    return float4(col, 1.0);
}
"#;

const NV12_SHADER_SOURCE: &str = r#"
cbuffer VideoParams : register(b0) {
    float2 u_uv_scale;
    float2 u_uv_offset;
};

Texture2D<float>  tex_y  : register(t0);
Texture2D<float2> tex_uv : register(t1);
SamplerState      samp   : register(s0);

struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

VSOut vs_main(uint vid : SV_VertexID) {
    float2 p = float2((vid << 1) & 2, vid & 2);
    VSOut o;
    o.pos = float4(p * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    o.uv = p;
    return o;
}

float4 ps_nv12(VSOut i) : SV_Target {
    // Aspect-ratio Fit / Fill / Stretch / Center UV mapping
    float2 uv = i.uv * u_uv_scale + u_uv_offset;
    if (uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0) {
        return float4(0.0, 0.0, 0.0, 1.0);
    }

    float y_raw = tex_y.Sample(samp, uv);
    float2 uv_raw = tex_uv.Sample(samp, uv);

    // BT.709 limited-range YCbCr -> RGB
    float y = (y_raw - 0.0627451) * 1.1643836;
    float u = uv_raw.x - 0.5019608;
    float v = uv_raw.y - 0.5019608;

    float r = y + 1.792741 * v;
    float g = y - 0.213249 * u - 0.532909 * v;
    float b = y + 2.112402 * u;

    return float4(saturate(float3(r, g, b)), 1.0);
}
"#;

#[repr(C)]
#[derive(Clone, Copy)]
struct ShaderParams {
    time: f32,
    aspect: f32,
    resolution: [f32; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FitMode {
    Fill,
    Fit,
    Stretch,
    Center,
}

impl FitMode {
    pub fn from_str(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "fit" => Self::Fit,
            "stretch" => Self::Stretch,
            "center" => Self::Center,
            _ => Self::Fill,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VideoParams {
    uv_scale: [f32; 2],
    uv_offset: [f32; 2],
}

struct Nv12Resources {
    tex: ID3D11Texture2D,
    y_srv: ID3D11ShaderResourceView,
    uv_srv: ID3D11ShaderResourceView,
    width: u32,
    height: u32,
}

pub struct D3D11Renderer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain1,
    rtv: Option<ID3D11RenderTargetView>,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    custom_ps: Option<ID3D11PixelShader>,
    nv12_ps: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    cbuffer: ID3D11Buffer,
    nv12_res: Option<Nv12Resources>,
    width: u32,
    height: u32,
    pub adapter_name: String,
}

fn select_power_saving_adapter() -> Option<(IDXGIAdapter1, String)> {
    // SAFETY: CreateDXGIFactory1 creates a standard DXGI factory COM object.
    let factory6: IDXGIFactory6 = unsafe { CreateDXGIFactory1() }.ok()?;
    let mut index = 0u32;
    loop {
        // SAFETY: EnumAdapterByGpuPreference iterates hardware adapters ordered by minimum power (iGPU first).
        let adapter: IDXGIAdapter1 = unsafe {
            factory6.EnumAdapterByGpuPreference(index, DXGI_GPU_PREFERENCE_MINIMUM_POWER)
        }
        .ok()?;
        index += 1;

        // SAFETY: GetDesc1 populates DXGI_ADAPTER_DESC1 for a valid adapter.
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
            continue;
        }
        let nul = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..nul]);
        let vram_mb = desc.DedicatedVideoMemory / (1024 * 1024);
        let shared_mb = desc.SharedSystemMemory / (1024 * 1024);
        let info = format!(
            "{name} (Vendor=0x{:04X}, Device=0x{:04X}, DedicatedVRAM={} MB, SharedSys={} MB)",
            desc.VendorId, desc.DeviceId, vram_mb, shared_mb
        );
        return Some((adapter, info));
    }
}

impl D3D11Renderer {
    pub fn new(hwnd: HWND, width: u32, height: u32) -> Result<Self> {
        let width = width.max(1);
        let height = height.max(1);

        let feature_levels = [D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_0];
        let mut device = None;
        let mut context = None;

        let chosen = select_power_saving_adapter();
        let (adapter_ref, driver_type, adapter_name) = match &chosen {
            Some((adapter, info)) => (
                Some(adapter.cast::<windows::Win32::Graphics::Dxgi::IDXGIAdapter>()?),
                D3D_DRIVER_TYPE_UNKNOWN,
                info.clone(),
            ),
            None => (
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                "Default Hardware Adapter".to_string(),
            ),
        };

        // SAFETY: D3D11CreateDevice initializes COM interfaces into valid Option outputs.
        unsafe {
            D3D11CreateDevice(
                adapter_ref.as_ref(),
                driver_type,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }

        let device = device.expect("D3D11CreateDevice succeeded without device");
        let context = context.expect("D3D11CreateDevice succeeded without context");

        let dxgi_device: IDXGIDevice = device.cast()?;
        // SAFETY: GetAdapter and GetParent follow standard DXGI COM hierarchy traversal.
        let factory: IDXGIFactory2 = unsafe {
            let adapter = dxgi_device.GetAdapter()?;
            adapter.GetParent()?
        };

        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: 0,
        };

        // SAFETY: hwnd is a valid window handle on this thread and desc is initialized.
        let swap_chain = unsafe { factory.CreateSwapChainForHwnd(&device, hwnd, &desc, None, None)? };

        let rtv = create_rtv(&device, &swap_chain)?;

        let vs_blob = compile_shader(SHADER_SOURCE, "vs_main", "vs_5_0")?;
        let ps_blob = compile_shader(SHADER_SOURCE, "ps_main", "ps_5_0")?;
        let nv12_ps_blob = compile_shader(NV12_SHADER_SOURCE, "ps_nv12", "ps_5_0")?;

        let mut vs = None;
        let mut ps = None;
        let mut nv12_ps = None;
        // SAFETY: vs_blob, ps_blob, and nv12_ps_blob contain valid compiled DXBC bytecode from D3DCompile.
        unsafe {
            let vs_bytes = std::slice::from_raw_parts(
                vs_blob.GetBufferPointer() as *const u8,
                vs_blob.GetBufferSize(),
            );
            let ps_bytes = std::slice::from_raw_parts(
                ps_blob.GetBufferPointer() as *const u8,
                ps_blob.GetBufferSize(),
            );
            let nv12_bytes = std::slice::from_raw_parts(
                nv12_ps_blob.GetBufferPointer() as *const u8,
                nv12_ps_blob.GetBufferSize(),
            );
            device.CreateVertexShader(vs_bytes, None, Some(&mut vs))?;
            device.CreatePixelShader(ps_bytes, None, Some(&mut ps))?;
            device.CreatePixelShader(nv12_bytes, None, Some(&mut nv12_ps))?;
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
        let mut sampler = None;
        // SAFETY: samp_desc is a valid D3D11_SAMPLER_DESC.
        unsafe {
            device.CreateSamplerState(&samp_desc, Some(&mut sampler))?;
        }

        let cb_desc = D3D11_BUFFER_DESC {
            ByteWidth: size_of::<ShaderParams>() as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: windows::Win32::Graphics::Direct3D11::D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut cbuffer = None;
        // SAFETY: cb_desc is valid 16-byte aligned constant buffer description.
        unsafe {
            device.CreateBuffer(&cb_desc, None, Some(&mut cbuffer))?;
        }

        Ok(Self {
            device,
            context,
            swap_chain,
            rtv: Some(rtv),
            vs: vs.expect("VS created"),
            ps: ps.expect("PS created"),
            custom_ps: None,
            nv12_ps: nv12_ps.expect("NV12 PS created"),
            sampler: sampler.expect("Sampler created"),
            cbuffer: cbuffer.expect("CBuffer created"),
            nv12_res: None,
            width,
            height,
            adapter_name,
        })
    }

    pub fn load_custom_shader(&mut self, hlsl_source: &str) -> std::result::Result<(), String> {
        let blob = compile_shader_msg(hlsl_source, "ps_main", "ps_5_0")?;
        let mut ps = None;
        // SAFETY: blob contains valid DXBC bytecode from D3DCompile.
        unsafe {
            let bytes =
                std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize());
            self.device
                .CreatePixelShader(bytes, None, Some(&mut ps))
                .map_err(|e| format!("CreatePixelShader failed: {e}"))?;
        }
        self.custom_ps = Some(ps.expect("Custom PS created"));
        Ok(())
    }

    pub fn clear_custom_shader(&mut self) {
        self.custom_ps = None;
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    /// Returns `(local_vram_mb, shared_gpu_mem_mb)` for this process on the active DXGI adapter.
    pub fn query_gpu_memory_mb(&self) -> Option<(f64, f64)> {
        let dxgi_dev: IDXGIDevice = self.device.cast().ok()?;
        // SAFETY: GetAdapter returns the IDXGIAdapter for this D3D11 device.
        let adapter3: IDXGIAdapter3 = unsafe { dxgi_dev.GetAdapter().ok()?.cast().ok()? };
        let mut local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let mut non_local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: QueryVideoMemoryInfo populates DXGI_QUERY_VIDEO_MEMORY_INFO for node 0.
        unsafe {
            adapter3
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local)
                .ok()?;
            let _ = adapter3.QueryVideoMemoryInfo(
                0,
                DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
                &mut non_local,
            );
        }
        Some((
            local.CurrentUsage as f64 / (1024.0 * 1024.0),
            non_local.CurrentUsage as f64 / (1024.0 * 1024.0),
        ))
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        let width = width.max(1);
        let height = height.max(1);
        if width == self.width && height == self.height {
            return Ok(());
        }

        // Release the backbuffer reference before ResizeBuffers.
        self.rtv = None;
        // SAFETY: All outstanding RTVs referencing the swap chain backbuffer have been dropped.
        unsafe {
            self.swap_chain
                .ResizeBuffers(0, width, height, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0))?;
        }
        self.rtv = Some(create_rtv(&self.device, &self.swap_chain)?);
        self.width = width;
        self.height = height;
        Ok(())
    }

    pub fn render(&self, time_sec: f32) -> Result<()> {
        let Some(rtv) = &self.rtv else {
            return Ok(());
        };

        let params = ShaderParams {
            time: time_sec,
            aspect: self.width as f32 / self.height.max(1) as f32,
            resolution: [self.width as f32, self.height as f32],
        };

        // SAFETY: Map/Unmap writes a single ShaderParams struct to our dynamic constant buffer.
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.cbuffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            std::ptr::copy_nonoverlapping(&params, mapped.pData as *mut ShaderParams, 1);
            self.context.Unmap(&self.cbuffer, 0);

            let viewport = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: self.width as f32,
                Height: self.height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            self.context.RSSetViewports(Some(&[viewport]));
            self.context
                .OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            self.context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.context.VSSetShader(&self.vs, None);
            let active_ps = self.custom_ps.as_ref().unwrap_or(&self.ps);
            self.context.PSSetShader(active_ps, None);
            self.context
                .PSSetConstantBuffers(0, Some(&[Some(self.cbuffer.clone())]));
            self.context.Draw(3, 0);
            self.swap_chain.Present(0, DXGI_PRESENT(0)).ok()?;
        }

        Ok(())
    }

    /// Renders a hardware-decoded NV12 GPU texture directly to the swap chain with the chosen FitMode.
    pub fn render_nv12(
        &mut self,
        src_tex: &ID3D11Texture2D,
        subresource_idx: u32,
        video_w: u32,
        video_h: u32,
        fit_mode: FitMode,
    ) -> Result<()> {
        if self.rtv.is_none() {
            return Ok(());
        }

        let needs_alloc = match &self.nv12_res {
            Some(res) => res.width != video_w || res.height != video_h,
            None => true,
        };
        if needs_alloc {
            self.nv12_res = Some(create_nv12_resources(&self.device, video_w, video_h)?);
        }

        let nv12 = self.nv12_res.as_ref().expect("nv12_res initialized");
        let rtv = self.rtv.as_ref().expect("rtv present");

        let video_aspect = video_w as f32 / video_h.max(1) as f32;
        let screen_aspect = self.width as f32 / self.height.max(1) as f32;
        let (uv_scale, uv_offset) = match fit_mode {
            FitMode::Fill => {
                if video_aspect > screen_aspect {
                    let sx = screen_aspect / video_aspect;
                    ([sx, 1.0], [(1.0 - sx) * 0.5, 0.0])
                } else {
                    let sy = video_aspect / screen_aspect;
                    ([1.0, sy], [0.0, (1.0 - sy) * 0.5])
                }
            }
            FitMode::Fit => {
                if video_aspect > screen_aspect {
                    let sy = video_aspect / screen_aspect;
                    ([1.0, sy], [0.0, (1.0 - sy) * 0.5])
                } else {
                    let sx = screen_aspect / video_aspect;
                    ([sx, 1.0], [(1.0 - sx) * 0.5, 0.0])
                }
            }
            FitMode::Stretch => ([1.0, 1.0], [0.0, 0.0]),
            FitMode::Center => {
                let sx = self.width as f32 / video_w.max(1) as f32;
                let sy = self.height as f32 / video_h.max(1) as f32;
                ([sx, sy], [(1.0 - sx) * 0.5, (1.0 - sy) * 0.5])
            }
        };

        let params = VideoParams {
            uv_scale,
            uv_offset,
        };

        // SAFETY: CopySubresourceRegion is a pure GPU-to-GPU copy; SRVs and constant buffer are valid.
        unsafe {
            self.context.CopySubresourceRegion(
                &nv12.tex,
                0,
                0,
                0,
                0,
                src_tex,
                subresource_idx,
                None,
            );

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.cbuffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            std::ptr::copy_nonoverlapping(&params, mapped.pData as *mut VideoParams, 1);
            self.context.Unmap(&self.cbuffer, 0);

            let viewport = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: self.width as f32,
                Height: self.height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            self.context.RSSetViewports(Some(&[viewport]));
            self.context
                .OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            self.context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.context.VSSetShader(&self.vs, None);
            self.context.PSSetShader(&self.nv12_ps, None);
            self.context
                .PSSetConstantBuffers(0, Some(&[Some(self.cbuffer.clone())]));
            self.context.PSSetShaderResources(
                0,
                Some(&[Some(nv12.y_srv.clone()), Some(nv12.uv_srv.clone())]),
            );
            self.context
                .PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            self.context.Draw(3, 0);
            // Unbind SRVs so the next frame's CopySubresourceRegion has no hazard warnings.
            self.context.PSSetShaderResources(0, Some(&[None, None]));
            self.swap_chain.Present(0, DXGI_PRESENT(0)).ok()?;
        }

        Ok(())
    }
}

fn create_nv12_resources(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<Nv12Resources> {
    let tex_desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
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
    // SAFETY: tex_desc is a valid NV12 texture description with SHADER_RESOURCE bind flag.
    unsafe {
        device.CreateTexture2D(&tex_desc, None, Some(&mut tex))?;
    }
    let tex = tex.expect("NV12 texture created");

    let y_srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R8_UNORM,
        ViewDimension: windows::Win32::Graphics::Direct3D::D3D11_SRV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
            },
        },
    };
    let uv_srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R8G8_UNORM,
        ViewDimension: windows::Win32::Graphics::Direct3D::D3D11_SRV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
            },
        },
    };

    let mut y_srv = None;
    let mut uv_srv = None;
    // SAFETY: y_srv_desc and uv_srv_desc are valid NV12 plane views on `tex`.
    unsafe {
        device.CreateShaderResourceView(&tex, Some(&y_srv_desc), Some(&mut y_srv))?;
        device.CreateShaderResourceView(&tex, Some(&uv_srv_desc), Some(&mut uv_srv))?;
    }

    Ok(Nv12Resources {
        tex,
        y_srv: y_srv.expect("Y SRV created"),
        uv_srv: uv_srv.expect("UV SRV created"),
        width,
        height,
    })
}

fn create_rtv(
    device: &ID3D11Device,
    swap_chain: &IDXGISwapChain1,
) -> Result<ID3D11RenderTargetView> {
    // SAFETY: Buffer 0 is the primary swap chain backbuffer; CreateRenderTargetView initializes rtv.
    unsafe {
        let backbuffer: ID3D11Texture2D = swap_chain.GetBuffer(0)?;
        let mut rtv = None;
        device.CreateRenderTargetView(&backbuffer, None, Some(&mut rtv))?;
        Ok(rtv.expect("RTV created"))
    }
}

fn compile_shader_msg(source: &str, entry: &str, target: &str) -> std::result::Result<ID3DBlob, String> {
    let entry_c = std::ffi::CString::new(entry).map_err(|e| e.to_string())?;
    let target_c = std::ffi::CString::new(target).map_err(|e| e.to_string())?;
    let mut code = None;
    let mut err = None;
    // SAFETY: source bytes, entry_c, and target_c are valid pointers for D3DCompile.
    let hr = unsafe {
        D3DCompile(
            source.as_ptr() as *const _,
            source.len(),
            s!("lumen_wallpaper.hlsl"),
            None,
            None,
            windows::core::PCSTR(entry_c.as_ptr() as *const u8),
            windows::core::PCSTR(target_c.as_ptr() as *const u8),
            0,
            0,
            &mut code,
            Some(&mut err),
        )
    };
    if let Err(e) = hr {
        if let Some(err_blob) = err {
            // SAFETY: err_blob is a null-terminated ANSI error string from D3DCompile.
            let msg = unsafe {
                std::slice::from_raw_parts(
                    err_blob.GetBufferPointer() as *const u8,
                    err_blob.GetBufferSize(),
                )
            };
            return Err(format!("HLSL compile error: {}", String::from_utf8_lossy(msg)));
        }
        return Err(format!("D3DCompile failed: {e}"));
    }
    Ok(code.expect("D3DCompile succeeded without code blob"))
}

fn compile_shader(source: &str, entry: &str, target: &str) -> Result<ID3DBlob> {
    let entry_c = std::ffi::CString::new(entry).expect("valid entry");
    let target_c = std::ffi::CString::new(target).expect("valid target");
    let mut code = None;
    let mut err = None;
    // SAFETY: source bytes, entry_c, and target_c are valid pointers for D3DCompile.
    let hr = unsafe {
        D3DCompile(
            source.as_ptr() as *const _,
            source.len(),
            s!("lumen_phase1.hlsl"),
            None,
            None,
            windows::core::PCSTR(entry_c.as_ptr() as *const u8),
            windows::core::PCSTR(target_c.as_ptr() as *const u8),
            0,
            0,
            &mut code,
            Some(&mut err),
        )
    };
    if let Err(e) = hr {
        if let Some(err_blob) = err {
            // SAFETY: err_blob is a null-terminated ANSI error string from D3DCompile.
            let msg = unsafe {
                std::slice::from_raw_parts(
                    err_blob.GetBufferPointer() as *const u8,
                    err_blob.GetBufferSize(),
                )
            };
            eprintln!("HLSL compile error: {}", String::from_utf8_lossy(msg));
        }
        return Err(e);
    }
    Ok(code.expect("D3DCompile succeeded without code blob"))
}

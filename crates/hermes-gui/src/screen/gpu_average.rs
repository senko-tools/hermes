//! Shrinking a BGRA picture on the GPU by an area average: every pixel of the smaller picture is
//! the average of all the pixels it covers, each counting by how much of it is covered (what
//! [`super::scale`] does on the CPU). The Direct3D 11 video processor averages like that only at
//! some ratios; at others (1920 to 1000 pixels, say) it takes about one sample per pixel, which
//! turns fine lines (a terminal's scanlines, thin text) into wide, clear stripes. One draw of a
//! small pixel shader, so it costs the GPU next to nothing.

// Direct3D is a COM API: every call is `unsafe`.
#![allow(unsafe_code)]

use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D::D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{ID3DBlob, ID3DInclude};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BUFFER_DESC, D3D11_CULL_NONE, D3D11_FILL_SOLID, D3D11_RASTERIZER_DESC,
    D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_IMMUTABLE,
    D3D11_VIEWPORT, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11PixelShader, ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11ShaderResourceView,
    ID3D11Texture2D, ID3D11VertexShader,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::core::{Interface, PCSTR, s};

/// A quad over the whole target from the vertex index (a 4-vertex strip, no vertex buffer); each
/// target pixel sums the source pixels its area covers, weighted by the covered part.
const SHADER: &str = r"
cbuffer Sizes : register(b0) {
    float2 scale; // source pixels per target pixel
    float2 size;  // the source's size
    int turn;     // quarter turns clockwise instead, at the same size
    int3 unused;
};
Texture2D<float4> source : register(t0);
float4 vs(uint id : SV_VertexID) : SV_Position {
    float2 uv = float2(id & 1, id >> 1);
    return float4(uv.x * 2 - 1, 1 - uv.y * 2, 0, 1);
}
float4 ps(float4 pos : SV_Position) : SV_Target {
    if (turn != 0) {
        int2 p = int2(pos.xy);
        int2 end = int2(size) - 1;
        int2 from = turn == 1 ? int2(p.y, end.y - p.x)
            : turn == 2 ? end - p
            : int2(end.x - p.y, p.x);
        return source.Load(int3(from, 0));
    }
    float2 lo = floor(pos.xy) * scale;
    float2 hi = lo + scale;
    int2 first = int2(floor(lo));
    int2 last = min(int2(ceil(hi)) - 1, int2(size) - 1);
    float4 sum = 0;
    float total = 0;
    [loop] for (int y = first.y; y <= last.y; y++) {
        float wy = min(hi.y, y + 1) - max(lo.y, y);
        [loop] for (int x = first.x; x <= last.x; x++) {
            float w = wy * (min(hi.x, x + 1) - max(lo.x, x));
            sum += source.Load(int3(x, y, 0)) * w;
            total += w;
        }
    }
    return sum / max(total, 1e-6);
}
";

/// The compiled shaders, made once per process.
/// The vertex and pixel shader code.
type Code = (Vec<u8>, Vec<u8>);

fn shaders() -> Result<&'static Code, String> {
    static CODE: OnceLock<Result<Code, String>> = OnceLock::new();
    CODE.get_or_init(|| {
        Ok((
            compile(s!("vs"), s!("vs_5_0"))?,
            compile(s!("ps"), s!("ps_5_0"))?,
        ))
    })
    .as_ref()
    .map_err(Clone::clone)
}

fn compile(entry: PCSTR, profile: PCSTR) -> Result<Vec<u8>, String> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    let read = |blob: &ID3DBlob| {
        // SAFETY: the blob's pointer and size describe its own buffer, alive while `blob` is.
        unsafe {
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
                .to_vec()
        }
    };
    // SAFETY: the source pointer and length are those of `SHADER`, a static string; the entry
    // point and profile are NUL-terminated literals; the out-pointers live through the call.
    let result = unsafe {
        D3DCompile(
            SHADER.as_ptr().cast(),
            SHADER.len(),
            PCSTR::null(),
            None,
            None::<&ID3DInclude>,
            entry,
            profile,
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(err) = result {
        let detail = errors
            .map(|e| String::from_utf8_lossy(&read(&e)).into_owned())
            .unwrap_or_default();
        return Err(format!("averaging shader: {err} {detail}"));
    }
    code.map(|c| read(&c))
        .ok_or_else(|| "averaging shader: no code".into())
}

fn failed(what: &str) -> impl Fn(windows::core::Error) -> String + '_ {
    move |err| format!("{what}: {err}")
}

/// Shrinks BGRA pictures of one size to BGRA pictures of one smaller size.
pub struct GpuAverage {
    context: ID3D11DeviceContext,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    rasterizer: ID3D11RasterizerState,
    sizes: ID3D11Buffer,
    output: (u32, u32),
    target: ID3D11Texture2D,
    target_view: ID3D11RenderTargetView,
    /// The view of the last source texture (callers pass the same one every time).
    source: Option<(ID3D11Texture2D, ID3D11ShaderResourceView)>,
    /// A copy of the source that shaders can read, for a source they cannot.
    copy: Option<(ID3D11Texture2D, ID3D11ShaderResourceView)>,
}

impl GpuAverage {
    pub fn new(
        device: &ID3D11Device,
        input: (u32, u32),
        output: (u32, u32),
    ) -> Result<GpuAverage, String> {
        GpuAverage::make(device, input, output, 0)
    }

    /// Turns pictures of `input` size by quarter turns clockwise (1 to 3) instead.
    pub fn turning(
        device: &ID3D11Device,
        input: (u32, u32),
        turn: u8,
    ) -> Result<GpuAverage, String> {
        let output = if turn == 2 { input } else { (input.1, input.0) };
        GpuAverage::make(device, input, output, turn)
    }

    pub fn output(&self) -> (u32, u32) {
        self.output
    }

    /// Lets go of the last source texture, for one that is only lent.
    pub fn forget_source(&mut self) {
        self.source = None;
    }

    fn make(
        device: &ID3D11Device,
        input: (u32, u32),
        output: (u32, u32),
        turn: u8,
    ) -> Result<GpuAverage, String> {
        let (vs_code, ps_code) = shaders()?;
        // SAFETY: COM calls on the live device, with descriptions, initial data and out-pointers
        // that live through each call.
        unsafe {
            let context = device
                .GetImmediateContext()
                .map_err(failed("no device context"))?;
            let mut vs = None;
            device
                .CreateVertexShader(vs_code, None, Some(&mut vs))
                .map_err(failed("averaging vertex shader"))?;
            let mut ps = None;
            device
                .CreatePixelShader(ps_code, None, Some(&mut ps))
                .map_err(failed("averaging pixel shader"))?;
            let rasterizer_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                DepthClipEnable: true.into(),
                ..Default::default()
            };
            let mut rasterizer = None;
            device
                .CreateRasterizerState(&rasterizer_desc, Some(&mut rasterizer))
                .map_err(failed("averaging rasterizer"))?;
            // The turn is read as a whole number: its bits, not its value.
            let turn = f32::from_bits(u32::from(turn));
            let values: [f32; 8] = [
                input.0 as f32 / output.0 as f32,
                input.1 as f32 / output.1 as f32,
                input.0 as f32,
                input.1 as f32,
                turn,
                0.0,
                0.0,
                0.0,
            ];
            let buffer_desc = D3D11_BUFFER_DESC {
                ByteWidth: 32,
                Usage: D3D11_USAGE_IMMUTABLE,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            let data = D3D11_SUBRESOURCE_DATA {
                pSysMem: values.as_ptr().cast(),
                ..Default::default()
            };
            let mut sizes = None;
            device
                .CreateBuffer(&buffer_desc, Some(&data), Some(&mut sizes))
                .map_err(failed("averaging sizes"))?;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: output.0,
                Height: output.1,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut target = None;
            device
                .CreateTexture2D(&desc, None, Some(&mut target))
                .map_err(failed("averaged picture"))?;
            let target = target.ok_or("no averaged picture")?;
            let mut target_view = None;
            device
                .CreateRenderTargetView(&target, None, Some(&mut target_view))
                .map_err(failed("averaged picture view"))?;
            Ok(GpuAverage {
                context,
                vs: vs.ok_or("no averaging vertex shader")?,
                ps: ps.ok_or("no averaging pixel shader")?,
                rasterizer: rasterizer.ok_or("no averaging rasterizer")?,
                sizes: sizes.ok_or("no averaging sizes")?,
                output,
                target,
                target_view: target_view.ok_or("no averaged picture view")?,
                source: None,
                copy: None,
            })
        }
    }

    /// A view shaders read `source` through: its own, or one of a copy made for it.
    fn view_of(&mut self, source: &ID3D11Texture2D) -> Result<ID3D11ShaderResourceView, String> {
        self.copy = None;
        // SAFETY: COM calls on live objects; descriptions and out-pointers live through each.
        unsafe {
            let device = source.GetDevice().map_err(failed("no device"))?;
            let mut view = None;
            if device
                .CreateShaderResourceView(source, None, Some(&mut view))
                .is_ok()
                && let Some(view) = view
            {
                return Ok(view);
            }
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            source.GetDesc(&mut desc);
            desc.Usage = D3D11_USAGE_DEFAULT;
            desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
            desc.CPUAccessFlags = 0;
            desc.MiscFlags = 0;
            desc.MipLevels = 1;
            desc.ArraySize = 1;
            let mut copy = None;
            device
                .CreateTexture2D(&desc, None, Some(&mut copy))
                .map_err(failed("copy for averaging"))?;
            let copy = copy.ok_or("no copy for averaging")?;
            let mut view = None;
            device
                .CreateShaderResourceView(&copy, None, Some(&mut view))
                .map_err(failed("picture for averaging"))?;
            let view = view.ok_or("no picture for averaging")?;
            self.copy = Some((copy, view.clone()));
            Ok(view)
        }
    }

    /// Queues the shrinking of `source` (a BGRA texture of the input size that shaders can read)
    /// and returns the texture it goes to, which is overwritten by the next call.
    pub fn average(&mut self, source: &ID3D11Texture2D) -> Result<&ID3D11Texture2D, String> {
        let cached = self.source.as_ref().is_some_and(|(t, _)| t == source);
        if !cached {
            self.source = Some((source.clone(), self.view_of(source)?));
        }
        let Some((_, view)) = &self.source else {
            return Err("no picture for averaging".into());
        };
        // A texture shaders cannot read is copied into one they can first.
        if let Some((copy, _)) = &self.copy {
            // SAFETY: a copy between two live textures of the same size and format.
            unsafe { self.context.CopyResource(copy, source) };
        }
        let view = view.clone();
        let viewport = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: self.output.0 as f32,
            Height: self.output.1 as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        // Other threads (an encoder, a decoder) use the same context.
        let multithread = self.context.cast::<ID3D11Multithread>().ok();
        // SAFETY: state and draw calls on the live context with objects this owns, inside the
        // device's multithread lock (`Enter` and `Leave` paired); what is bound is unbound again.
        unsafe {
            if let Some(m) = &multithread {
                m.Enter();
            }
            let context = &self.context;
            context.OMSetRenderTargets(Some(&[Some(self.target_view.clone())]), None);
            context.RSSetViewports(Some(&[viewport]));
            context.RSSetState(&self.rasterizer);
            context.IASetInputLayout(None);
            context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            context.VSSetShader(&self.vs, None);
            context.PSSetShader(&self.ps, None);
            context.PSSetConstantBuffers(0, Some(&[Some(self.sizes.clone())]));
            context.PSSetShaderResources(0, Some(&[Some(view)]));
            context.OMSetBlendState(None, None, u32::MAX);
            context.Draw(4, 0);
            context.PSSetShaderResources(0, Some(&[None]));
            context.OMSetRenderTargets(None, None);
            if let Some(m) = &multithread {
                m.Leave();
            }
        }
        Ok(&self.target)
    }
}

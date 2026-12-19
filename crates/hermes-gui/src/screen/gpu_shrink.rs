//! A decoded share picture made ready to show on the GPU: converted to BGRA by the Direct3D 11
//! video processor, shrunk to the size it shows at by an area average ([`GpuAverage`]), then
//! read back. That replaces converting every pixel to BGRA on the CPU, and averaging all the
//! pixels a shown pixel covers keeps fine lines (a terminal's scanlines, thin text) as faint as
//! they were. Drawing a bigger picture smaller lets the GPU take one sample per screen pixel,
//! which turns them into wide, clear stripes.

// Direct3D is a COM API: every call is `unsafe`.
#![allow(unsafe_code)]

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    ID3D11VideoContext, ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::core::Interface;

use super::gpu_average::GpuAverage;

fn failed(what: &str) -> impl Fn(windows::core::Error) -> String + '_ {
    move |err| format!("{what}: {err}")
}

/// Input views kept for the decoder's textures (it cycles through a few, or slices of one).
const VIEWS: usize = 32;

/// Shrinks decoded NV12 pictures of one size to BGRA pictures of one smaller size.
pub struct GpuShrink {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    /// The picture's size (the decoder's textures may have a few more rows).
    input: (u32, u32),
    output: (u32, u32),
    /// The whole picture in colours.
    target: ID3D11Texture2D,
    target_view: ID3D11VideoProcessorOutputView,
    average: GpuAverage,
    staging: ID3D11Texture2D,
    /// Views of the decoder's textures, by texture and slice.
    views: Vec<(ID3D11Texture2D, u32, ID3D11VideoProcessorInputView)>,
}

impl GpuShrink {
    /// For limited-range BT.601 NV12 pictures of `input` size on `device` (what the share's
    /// encoders make), shown at `output`.
    pub fn new(
        device: &ID3D11Device,
        input: (u32, u32),
        output: (u32, u32),
    ) -> Result<GpuShrink, String> {
        // SAFETY: COM calls on the live device and the video objects made from it, with
        // descriptions and out-pointers that live through each call.
        unsafe {
            let video_device: ID3D11VideoDevice =
                device.cast().map_err(failed("no video device"))?;
            let context = device
                .GetImmediateContext()
                .map_err(failed("no device context"))?;
            let video_context: ID3D11VideoContext =
                context.cast().map_err(failed("no video context"))?;
            let rate = DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            };
            let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: input.0,
                InputHeight: input.1,
                OutputFrameRate: rate,
                OutputWidth: input.0,
                OutputHeight: input.1,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            };
            let enumerator = video_device
                .CreateVideoProcessorEnumerator(&content)
                .map_err(failed("video processor"))?;
            let processor = video_device
                .CreateVideoProcessor(&enumerator, 0)
                .map_err(failed("video processor"))?;
            if let Ok(context1) = video_context.cast::<ID3D11VideoContext1>() {
                context1.VideoProcessorSetStreamColorSpace1(
                    &processor,
                    0,
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
                );
                context1.VideoProcessorSetOutputColorSpace1(
                    &processor,
                    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                );
            }
            video_context.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            video_context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            // Only the picture, not the rows the decoder adds below it.
            let whole = RECT {
                left: 0,
                top: 0,
                right: input.0 as i32,
                bottom: input.1 as i32,
            };
            video_context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&whole));

            let desc =
                |(width, height): (u32, u32), usage, bind: u32, cpu: u32| D3D11_TEXTURE2D_DESC {
                    Width: width,
                    Height: height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: usage,
                    BindFlags: bind,
                    CPUAccessFlags: cpu,
                    MiscFlags: 0,
                };
            let mut target = None;
            device
                .CreateTexture2D(
                    &desc(
                        input,
                        D3D11_USAGE_DEFAULT,
                        (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                        0,
                    ),
                    None,
                    Some(&mut target),
                )
                .map_err(failed("picture texture"))?;
            let target = target.ok_or("no picture texture")?;
            let mut staging = None;
            device
                .CreateTexture2D(
                    &desc(
                        output,
                        D3D11_USAGE_STAGING,
                        0,
                        D3D11_CPU_ACCESS_READ.0 as u32,
                    ),
                    None,
                    Some(&mut staging),
                )
                .map_err(failed("readback texture"))?;
            let staging = staging.ok_or("no readback texture")?;
            let view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };
            let mut target_view = None;
            video_device
                .CreateVideoProcessorOutputView(
                    &target,
                    &enumerator,
                    &view_desc,
                    Some(&mut target_view),
                )
                .map_err(failed("picture view"))?;
            let target_view = target_view.ok_or("no picture view")?;
            Ok(GpuShrink {
                device: device.clone(),
                context,
                video_device,
                video_context,
                enumerator,
                processor,
                input,
                output,
                target,
                target_view,
                average: GpuAverage::new(device, input, output)?,
                staging,
                views: Vec::new(),
            })
        }
    }

    /// Whether this shrinks pictures of `input` size to `output`.
    pub fn fits(&self, device: &ID3D11Device, input: (u32, u32), output: (u32, u32)) -> bool {
        &self.device == device && self.input == input && self.output == output
    }

    /// Slice `index` of the decoder's `texture`, shrunk and read back as BGRA rows without
    /// padding.
    pub fn shrink(&mut self, texture: &ID3D11Texture2D, index: u32) -> Result<Vec<u8>, String> {
        // SAFETY: COM calls on this converter's own objects. The stream's `pInputSurface` holds one
        // reference of its own (a clone of the view), released after the call by dropping its
        // `ManuallyDrop`. The staging texture is mapped for reading only while its rows are
        // copied out, with the row pitch the map gives.
        unsafe {
            let view = match self
                .views
                .iter()
                .find(|(t, i, _)| t == texture && *i == index)
            {
                Some((_, _, view)) => view.clone(),
                None => {
                    let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                        FourCC: 0,
                        ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                        Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                            Texture2D: D3D11_TEX2D_VPIV {
                                MipSlice: 0,
                                ArraySlice: index,
                            },
                        },
                    };
                    let mut view = None;
                    self.video_device
                        .CreateVideoProcessorInputView(
                            texture,
                            &self.enumerator,
                            &desc,
                            Some(&mut view),
                        )
                        .map_err(failed("decoded picture view"))?;
                    let view = view.ok_or("no decoded picture view")?;
                    if self.views.len() >= VIEWS {
                        self.views.remove(0);
                    }
                    self.views.push((texture.clone(), index, view.clone()));
                    view
                }
            };
            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(Some(view)),
                ..D3D11_VIDEO_PROCESSOR_STREAM::default()
            };
            let streams = [stream];
            let result = self.video_context.VideoProcessorBlt(
                &self.processor,
                &self.target_view,
                0,
                &streams,
            );
            let [mut stream] = streams;
            std::mem::ManuallyDrop::drop(&mut stream.pInputSurface);
            result.map_err(failed("colouring the picture"))?;
            let small = self.average.average(&self.target)?;
            self.context.CopyResource(&self.staging, small);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(failed("reading the picture"))?;
            let (w, h) = (self.output.0 as usize, self.output.1 as usize);
            let pitch = mapped.RowPitch as usize;
            let mut out = Vec::with_capacity(w * h * 4);
            for row in 0..h {
                let from = mapped.pData.cast::<u8>().add(row * pitch);
                out.extend_from_slice(std::slice::from_raw_parts(from, w * 4));
            }
            self.context.Unmap(&self.staging, 0);
            // The video processor leaves alpha as it likes; the picture is opaque.
            for px in out.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
            Ok(out)
        }
    }
}

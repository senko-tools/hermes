//! Picture quality of the GPU share path, measured on made-up pictures (nothing is captured and
//! no window opens): how scaling treats fine lines, and how a keyframe compares with the frames
//! around it. They need a GPU with video support and a hardware H.264 encoder, so they are
//! ignored by default: `cargo test -p hermes-gui gpu_quality -- --ignored --nocapture`.

#![allow(unsafe_code)]

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};

use super::dxgi::{CaptureDevice, capture_device};
use super::gpu_convert::{GpuConvert, Nv12};

/// A device on the first GPU that can convert video.
fn device() -> CaptureDevice {
    // SAFETY: plain DXGI calls; the factory and adapters come back owned.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().unwrap();
        let mut n = 0;
        while let Ok(adapter) = factory.EnumAdapters1(n) {
            n += 1;
            if let Ok(device) = capture_device(&adapter)
                && device.video
            {
                return device;
            }
        }
    }
    panic!("no GPU with video support");
}

/// A BGRA texture holding `pixels` (`w` x `h`, 4 bytes each).
fn bgra(device: &CaptureDevice, w: u32, h: u32, pixels: &[u8]) -> ID3D11Texture2D {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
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
    let mut texture = None;
    // SAFETY: the description and the pixels live through the calls.
    unsafe {
        device
            .device
            .CreateTexture2D(&desc, None, Some(&mut texture))
            .unwrap();
        let texture = texture.unwrap();
        device
            .context
            .UpdateSubresource(&texture, 0, None, pixels.as_ptr().cast(), w * 4, 0);
        texture
    }
}

/// The luma plane of an NV12 picture, read back from the GPU.
fn luma(device: &CaptureDevice, picture: &Nv12) -> Vec<u8> {
    planes(device, picture).0
}

/// The luma and the interleaved chroma plane of an NV12 picture, read back from the GPU.
fn planes(device: &CaptureDevice, picture: &Nv12) -> (Vec<u8>, Vec<u8>) {
    let (w, h) = (picture.width as usize, picture.height as usize);
    let desc = D3D11_TEXTURE2D_DESC {
        Width: picture.width,
        Height: picture.height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut out = vec![0u8; w * h];
    let mut chroma = vec![0u8; w * h / 2];
    // SAFETY: the staging texture is mapped for reading only while its rows are copied out; the
    // row pitch comes from the map, and the chroma rows follow the luma rows in the same pitch.
    unsafe {
        let mut staging = None;
        device
            .device
            .CreateTexture2D(&desc, None, Some(&mut staging))
            .unwrap();
        let staging = staging.unwrap();
        device.context.CopyResource(&staging, &picture.texture);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        device
            .context
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .unwrap();
        let pitch = mapped.RowPitch as usize;
        for (y, row) in out.chunks_exact_mut(w).enumerate() {
            let from = mapped.pData.cast::<u8>().add(y * pitch);
            row.copy_from_slice(std::slice::from_raw_parts(from, w));
        }
        for (y, row) in chroma.chunks_exact_mut(w).enumerate() {
            let from = mapped.pData.cast::<u8>().add((h + y) * pitch);
            row.copy_from_slice(std::slice::from_raw_parts(from, w));
        }
        device.context.Unmap(&staging, 0);
    }
    (out, chroma)
}

/// A grey screen with scanlines: `dark` rows out of every `period` a little darker, like a
/// terminal's retro filter.
fn scanlines(w: usize, h: usize, period: usize, dark_rows: usize, light: u8, dark: u8) -> Vec<u8> {
    let mut pixels = vec![255u8; w * h * 4];
    for (y, row) in pixels.chunks_exact_mut(w * 4).enumerate() {
        let v = if y % period < dark_rows { dark } else { light };
        for px in row.as_chunks_mut::<4>().0 {
            px[..3].fill(v);
        }
    }
    pixels
}

/// The average of each row's middle half.
fn row_means(values: impl Fn(usize, usize) -> f64, w: usize, h: usize) -> Vec<f64> {
    (0..h)
        .map(|y| (w / 4..3 * w / 4).map(|x| values(x, y)).sum::<f64>() / (w / 2) as f64)
        .collect()
}

/// Scanlines of several spacings on a 1440p screen, shared smaller: each row must come out as
/// the exact area average says (every source row counting by how much of it the row covers),
/// within a few levels. A scaler that takes a few samples per pixel instead turns fine lines
/// into wide, clear bands of light and dark rows.
#[test]
#[ignore = "needs a GPU with video support"]
fn gpu_quality_scanlines_stay_faint_when_scaled() {
    let device = device();
    let (sw, sh) = (2560usize, 1440usize);
    let (light, dark) = (110u8, 80u8);
    let mut worst = Vec::new();
    for (period, dark_rows) in [(2, 1), (3, 1), (4, 1), (4, 2), (5, 2), (6, 1)] {
        let pixels = scanlines(sw, sh, period, dark_rows, light, dark);
        let source = bgra(&device, sw as u32, sh as u32, &pixels);
        for (ow, oh) in [
            (1920usize, 1080usize),
            (1440, 810),
            (1280, 720),
            (1000, 562),
        ] {
            let mut convert = GpuConvert::new(
                &device.device,
                (sw as u32, sh as u32),
                (ow as u32, oh as u32),
                60,
            )
            .unwrap();
            let picture = convert.convert(&source).unwrap();
            let got = luma(&device, &picture);
            let got = row_means(|x, y| f64::from(got[y * ow + x]), ow, oh);
            // The exact area average, in the same limited-range luma.
            let want = super::scale::down(&pixels, sw as u32, sh as u32, ow as u32, oh as u32);
            let want = row_means(
                |x, y| 16.0 + 219.0 / 255.0 * f64::from(want[(y * ow + x) * 4 + 1]),
                ow,
                oh,
            );
            let off = got
                .iter()
                .zip(&want)
                .skip(2)
                .take(oh - 4)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0, f64::max);
            let swing = |v: &[f64]| {
                let v = &v[oh / 4..3 * oh / 4];
                v.iter().cloned().fold(f64::MIN, f64::max)
                    - v.iter().cloned().fold(f64::MAX, f64::min)
            };
            println!(
                "lines {dark_rows} of {period} -> {ow}x{oh}: rows off by up to {off:.1}, \
                 swing {:.1} (area average {:.1})",
                swing(&got),
                swing(&want)
            );
            worst.push((period, dark_rows, ow, off));
        }
    }
    for (period, dark_rows, ow, off) in worst {
        assert!(
            off <= 4.0,
            "lines {dark_rows} of {period} at width {ow}: rows off by {off:.1}"
        );
    }
}

/// `pixels` (BGRA, `w` x `h`) drawn at `to` the way gpui draws a picture smaller than it is:
/// one bilinear sample per screen pixel, at its centre.
fn bilinear(pixels: &[u8], w: usize, h: usize, to: (usize, usize)) -> Vec<u8> {
    let (tw, th) = to;
    let mut out = vec![255u8; tw * th * 4];
    let at = |x: usize, y: usize, c: usize| f64::from(pixels[(y * w + x) * 4 + c]);
    for ty in 0..th {
        let sy = ((ty as f64 + 0.5) * h as f64 / th as f64 - 0.5).clamp(0.0, (h - 1) as f64);
        let (y0, fy) = (sy.floor() as usize, sy.fract());
        let y1 = (y0 + 1).min(h - 1);
        for tx in 0..tw {
            let sx = ((tx as f64 + 0.5) * w as f64 / tw as f64 - 0.5).clamp(0.0, (w - 1) as f64);
            let (x0, fx) = (sx.floor() as usize, sx.fract());
            let x1 = (x0 + 1).min(w - 1);
            for c in 0..3 {
                let top = at(x0, y0, c) * (1.0 - fx) + at(x1, y0, c) * fx;
                let bottom = at(x0, y1, c) * (1.0 - fx) + at(x1, y1, c) * fx;
                out[(ty * tw + tx) * 4 + c] = (top * (1.0 - fy) + bottom * fy).round() as u8;
            }
        }
    }
    out
}

/// How far the middle rows' average green swings: visible stripes.
fn swing(pixels: &[u8], w: usize, h: usize) -> f64 {
    let means = row_means(|x, y| f64::from(pixels[(y * w + x) * 4 + 1]), w, h);
    let middle = &means[h / 4..3 * h / 4];
    middle.iter().cloned().fold(f64::MIN, f64::max)
        - middle.iter().cloned().fold(f64::MAX, f64::min)
}

/// Where faint scanlines turn into clear stripes, stage by stage: scaled and encoded by the
/// sharer, decoded, shrunk by whole steps by the watcher, then drawn at the tile's size. Each
/// is compared with the exact area average of the original at the size shown (what a sharp
/// screenshot at that size looks like).
#[test]
#[ignore = "needs a GPU with a hardware H.264 encoder"]
fn gpu_quality_scanline_stages() {
    use super::mf_encode::MfEncoder;
    let device = device();
    let (sw, sh) = (2560usize, 1440usize);
    let (ow, oh) = (1920usize, 1080usize);
    for (period, dark_rows) in [(2, 1), (3, 1), (4, 1)] {
        let pixels = scanlines(sw, sh, period, dark_rows, 100, 88);
        let source = bgra(&device, sw as u32, sh as u32, &pixels);
        let mut convert = GpuConvert::new(
            &device.device,
            (sw as u32, sh as u32),
            (ow as u32, oh as u32),
            60,
        )
        .unwrap();
        for bitrate in [2_400_000u32, 8_000_000] {
            let mut encoder = MfEncoder::new(
                &device.device,
                device.luid,
                (ow as u32, oh as u32),
                60,
                bitrate,
                hermes_client_core::proto::voice::VideoCodec::H264,
            )
            .unwrap();
            let mut stream = Vec::new();
            for n in 0..30 {
                let nv12 = convert.convert(&source).unwrap();
                stream.extend(
                    encoder
                        .encode_plain(&nv12, n == 0)
                        .unwrap()
                        .into_iter()
                        .map(|e| e.0),
                );
            }
            let mut decoder = super::codec::Decoder::software().unwrap();
            let mut last = None;
            for data in &stream {
                if let Some(p) = decoder.decode(data).unwrap() {
                    last = Some(p);
                }
            }
            let picture = last.expect("a decoded picture");
            let (_, _, full) = super::to_bgra(&picture, 1);
            println!(
                "lines {dark_rows} of {period}, {} kbit/s: decoded 1080p swing {:.1}",
                bitrate / 1000,
                swing(&full, ow, oh)
            );
            for tw in [776usize, 1000, 1400] {
                let th = tw * 9 / 16;
                let skip = super::skip_for((ow as u32, oh as u32), (tw as u32, th as u32));
                let (bw, bh, shrunk) = super::to_bgra(&picture, skip);
                let drawn = bilinear(&shrunk, bw as usize, bh as usize, (tw, th));
                let exact = super::scale::down(&pixels, sw as u32, sh as u32, tw as u32, th as u32);
                let begin = std::time::Instant::now();
                let (fw, fh, fitted) =
                    super::to_shown_bgra(picture.clone(), (tw as u32, th as u32));
                let took = begin.elapsed();
                let fitted_drawn = bilinear(&fitted, fw as usize, fh as usize, (tw, th));
                // Windows' decoder, scaling on the GPU itself.
                let mut gpu =
                    super::codec::Decoder::new(hermes_client_core::proto::voice::VideoCodec::H264)
                        .unwrap();
                gpu.set_shown((tw as u32, th as u32));
                let mut gpu_picture = None;
                let mut gpu_took = std::time::Duration::ZERO;
                for data in &stream {
                    let begin = std::time::Instant::now();
                    if let Some(p) = gpu.decode(data).unwrap() {
                        gpu_took = begin.elapsed();
                        gpu_picture = Some(p);
                    }
                }
                let gpu_picture = gpu_picture.expect("a picture from the GPU decoder");
                assert!(
                    gpu_picture.bgra,
                    "the GPU decoder scaled the picture ({})",
                    gpu.kind()
                );
                let gpu_drawn = bilinear(
                    &gpu_picture.planes,
                    gpu_picture.width as usize,
                    gpu_picture.height as usize,
                    (tw, th),
                );
                println!(
                    "      GPU decoder: {}x{} drawn {:.1} (decode + scale {gpu_took:?})",
                    gpu_picture.width,
                    gpu_picture.height,
                    swing(&gpu_drawn, tw, th)
                );
                println!(
                    "    shown {tw}x{th}: skip {skip} -> swing {:.1}, drawn {:.1}; \
                     fitted {fw}x{fh} drawn {:.1} ({took:?}); area average of the original {:.1}",
                    swing(&shrunk, bw as usize, bh as usize),
                    swing(&drawn, tw, th),
                    swing(&fitted_drawn, tw, th),
                    swing(&exact, tw, th)
                );
                if bitrate == 8_000_000 {
                    let (got, want) = (swing(&gpu_drawn, tw, th), swing(&exact, tw, th));
                    assert!(
                        got <= want + 4.0,
                        "GPU: lines {dark_rows} of {period} shown at {tw}: stripes {got:.1} \
                         where the original has {want:.1}"
                    );
                    let (got, want) = (swing(&fitted_drawn, tw, th), swing(&exact, tw, th));
                    assert!(
                        got <= want + 4.0,
                        "lines {dark_rows} of {period} shown at {tw}: stripes {got:.1} \
                         where the original has {want:.1}"
                    );
                }
            }
        }
    }
}

/// A desktop-like 1080p picture: flat panels in a few colours with lines of small "glyphs"
/// (short dark strokes on light, light on dark), like windows full of text.
fn desktop(w: usize, h: usize) -> Vec<u8> {
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let panels: [([u8; 3], [u8; 3]); 4] = [
        ([30, 30, 34], [210, 210, 200]),
        ([245, 245, 245], [40, 40, 40]),
        ([60, 40, 120], [250, 220, 120]),
        ([20, 90, 60], [230, 240, 230]),
    ];
    let mut pixels = vec![255u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let (bg, fg) = panels[(x * 2 / w) + (y * 2 / h) * 2];
            // 8x16 cells, each with a random 5x9 glyph of strokes in its middle.
            let (cx, cy) = (x / 8, y / 16);
            let glyph =
                (cx as u64).wrapping_mul(0x9E37_79B9) ^ (cy as u64).wrapping_mul(0x85EB_CA6B);
            let (gx, gy) = (x % 8, y % 16);
            let ink = (1..6).contains(&gx)
                && (3..12).contains(&gy)
                && (glyph >> ((gx - 1) * 9 + (gy - 3)) & 1) == 1
                && cx % 11 != 0;
            let c = if ink { fg } else { bg };
            let at = (y * w + x) * 4;
            // A touch of noise, like anti-aliasing and gradients.
            let n = (random() % 5) as u8;
            pixels[at] = c[2].saturating_add(n);
            pixels[at + 1] = c[1].saturating_add(n);
            pixels[at + 2] = c[0].saturating_add(n);
        }
    }
    pixels
}

/// PSNR of a decoded plane against a reference plane.
fn psnr(got: &[u8], want: &[u8]) -> f64 {
    let error: f64 = got
        .iter()
        .zip(want)
        .map(|(a, b)| (f64::from(*a) - f64::from(*b)).powi(2))
        .sum::<f64>()
        / got.len() as f64;
    10.0 * (255.0f64.powi(2) / error.max(1e-9)).log10()
}

/// A keyframe sent to a still screen (someone started watching) must not look much worse than
/// the frames before it (it was 14 dB worse before the encoder got a quality floor): a coarse,
/// discoloured keyframe that later frames sharpen again is the "pulse" watchers see. Prints each frame's size and PSNR (luma and chroma) around it.
#[test]
#[ignore = "needs a GPU with a hardware H.264 encoder"]
fn gpu_quality_keyframes_look_like_the_frames_around_them() {
    use super::mf_encode::MfEncoder;
    let device = device();
    let (w, h) = (1920usize, 1080usize);
    let pixels = desktop(w, h);
    let source = bgra(&device, w as u32, h as u32, &pixels);
    let mut convert = GpuConvert::new(
        &device.device,
        (w as u32, h as u32),
        (w as u32, h as u32),
        60,
    )
    .unwrap();
    let reference = convert.convert(&source).unwrap();
    let (want_y, want_uv) = planes(&device, &reference);
    for bitrate in [2_400_000u32, 8_000_000] {
        let mut encoder = MfEncoder::new(
            &device.device,
            device.luid,
            (w as u32, h as u32),
            60,
            bitrate,
            hermes_client_core::proto::voice::VideoCodec::H264,
        )
        .unwrap();
        println!("{} kbit/s: {}", bitrate / 1000, encoder.settings());
        let mut stream = Vec::new();
        for n in 0..60 {
            let nv12 = convert.convert(&source).unwrap();
            for (data, key) in encoder.encode_plain(&nv12, n == 0 || n == 30).unwrap() {
                stream.push((n, data, key));
            }
        }
        let mut decoder = super::codec::Decoder::software().unwrap();
        let mut worst_key = f64::MAX;
        let mut before = 0.0;
        for (n, data, key) in &stream {
            let Some(p) = decoder.decode(data).unwrap() else {
                continue;
            };
            let uv: Vec<u8> = if p.nv12 {
                p.planes[w * h..].to_vec()
            } else {
                p.u()
                    .iter()
                    .zip(p.v())
                    .flat_map(|(u, v)| [*u, *v])
                    .collect()
            };
            let (py, puv) = (psnr(p.y(), &want_y), psnr(&uv, &want_uv));
            if [0, 1, 5, 29, 30, 31, 35, 59].contains(n) {
                println!(
                    "  frame {n:2}{}: {:7} bytes, luma {py:.1} dB, chroma {puv:.1} dB",
                    if *key { " (key)" } else { "" },
                    data.len()
                );
            }
            if *n == 29 {
                before = py;
            }
            if *n == 30 {
                worst_key = py;
            }
        }
        if bitrate == 8_000_000 {
            assert!(
                worst_key >= before - 5.0,
                "the keyframe is {:.1} dB worse than the frame before it",
                before - worst_key
            );
        }
    }
}

/// Which hardware encoders and decoders Media Foundation lists for each codec (a probe, prints
/// only): `cargo test -p hermes-gui gpu_probe -- --ignored --nocapture`.
#[test]
#[ignore = "needs a GPU; prints what it finds"]
fn gpu_probe_codecs() {
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
    // SAFETY: as in mf_encode's enumeration: each activation object is taken out once and the
    // array is freed once.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_LITE).unwrap();
        for (name, format) in [
            ("H.264", MFVideoFormat_H264),
            ("HEVC", MFVideoFormat_HEVC),
            ("AV1", MFVideoFormat_AV1),
        ] {
            for (what, category, input, output) in [
                (
                    "encoder",
                    MFT_CATEGORY_VIDEO_ENCODER,
                    MFVideoFormat_NV12,
                    format,
                ),
                (
                    "decoder",
                    MFT_CATEGORY_VIDEO_DECODER,
                    format,
                    MFVideoFormat_NV12,
                ),
            ] {
                for (flags_name, flags) in [
                    ("hardware", MFT_ENUM_FLAG_HARDWARE),
                    (
                        "software+store",
                        MFT_ENUM_FLAG_SYNCMFT
                            | MFT_ENUM_FLAG_ASYNCMFT
                            | MFT_ENUM_FLAG_LOCALMFT
                            | MFT_ENUM_FLAG_UNTRUSTED_STOREMFT,
                    ),
                ] {
                    let i = MFT_REGISTER_TYPE_INFO {
                        guidMajorType: MFMediaType_Video,
                        guidSubtype: input,
                    };
                    let o = MFT_REGISTER_TYPE_INFO {
                        guidMajorType: MFMediaType_Video,
                        guidSubtype: output,
                    };
                    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
                    let mut count = 0u32;
                    let found = MFTEnumEx(
                        category,
                        flags | MFT_ENUM_FLAG_SORTANDFILTER,
                        Some(&i),
                        Some(&o),
                        &mut list,
                        &mut count,
                    );
                    let mut names = Vec::new();
                    if found.is_ok() && !list.is_null() {
                        for n in 0..count as usize {
                            if let Some(a) = (*list.add(n)).take() {
                                let mut name = windows::core::PWSTR::null();
                                let mut len = 0;
                                if a.GetAllocatedString(
                                    &MFT_FRIENDLY_NAME_Attribute,
                                    &mut name,
                                    &mut len,
                                )
                                .is_ok()
                                {
                                    names.push(name.to_string().unwrap_or_default());
                                    CoTaskMemFree(Some(name.0 as *const _));
                                }
                            }
                        }
                        CoTaskMemFree(Some(list as *const _));
                    }
                    println!("{name} {what} ({flags_name}): {names:?} {found:?}");
                }
            }
        }
        let made: windows::core::Result<IMFTransform> =
            windows::Win32::System::Com::CoCreateInstance(
                &CLSID_MSH265DecoderMFT,
                None,
                windows::Win32::System::Com::CLSCTX_INPROC_SERVER,
            );
        println!(
            "CLSID_MSH265DecoderMFT: {}",
            if made.is_ok() { "made" } else { "refused" }
        );
        if let Ok(t) = made
            && let Ok(a) = t.GetAttributes()
        {
            println!("  D3D11 aware: {:?}", a.GetUINT32(&MF_SA_D3D11_AWARE));
        }
    }
}

/// A watcher that missed frames of a scrolling screen carries on at a recovery frame (it
/// refers only to the long-term reference the watcher still has) instead of a keyframe, in
/// H.264 and in HEVC: its picture is whole again, and the recovery frame is smaller than a
/// keyframe. `cargo test -p hermes-gui gpu_quality_recovery -- --ignored --nocapture`.
#[test]
#[ignore = "needs a GPU with hardware H.264 and HEVC encoders"]
fn gpu_quality_recovery_frames_replace_keyframes() {
    use super::mf_encode::{FrameKind, MfEncoder};
    use hermes_client_core::proto::voice::VideoCodec;
    let device = device();
    let (w, h) = (1280usize, 720usize);
    let base = desktop(w, h * 2);
    // A still desktop with one window whose text scrolls (the middle third).
    let shot = |n: usize| -> Vec<u8> {
        let mut pixels = base[..h * w * 4].to_vec();
        let off = (n * 4) % h;
        for y in h / 3..2 * h / 3 {
            let from = ((y + off) % (2 * h)) * w * 4;
            pixels[y * w * 4..(y + 1) * w * 4].copy_from_slice(&base[from..from + w * 4]);
        }
        pixels
    };
    let mut convert = GpuConvert::new(
        &device.device,
        (w as u32, h as u32),
        (w as u32, h as u32),
        60,
    )
    .unwrap();
    for codec in [VideoCodec::H264, VideoCodec::Hevc] {
        let mut encoder = MfEncoder::new(
            &device.device,
            device.luid,
            (w as u32, h as u32),
            60,
            6_000_000,
            codec,
        )
        .unwrap();
        println!("{}: {}", encoder.name, encoder.settings());
        assert!(encoder.long_term, "the encoder keeps a long-term reference");
        let mut watcher = super::codec::Decoder::new(codec).unwrap();
        let mut sizes = std::collections::HashMap::new();
        let mut quality = std::collections::HashMap::new();
        for n in 0..70usize {
            let source = bgra(&device, w as u32, h as u32, &shot(n));
            let nv12 = convert.convert(&source).unwrap();
            let want = luma(&device, &nv12);
            let kind = FrameKind {
                // A new reference now and then, as a share makes one (frame 15, which the
                // watcher still gets); frame 45 is a keyframe for comparison.
                keyframe: n == 0 || n == 45,
                reference: n == 0 || n == 15,
                recovery: n == 40,
            };
            for out in encoder.encode(&nv12, kind).unwrap() {
                sizes.insert(n, out.data.len());
                if n == 40 {
                    assert!(
                        out.recovery && !out.keyframe,
                        "frame 40 is a recovery frame"
                    );
                }
                if n == 0 {
                    assert!(out.keyframe && out.reference);
                }
                // Frames 20 to 39 never reach this watcher.
                if (20..40).contains(&n) {
                    continue;
                }
                if let Some(p) = watcher.decode(&out.data).unwrap()
                    && p.y().len() >= want.len()
                {
                    quality.insert(n, psnr(&p.y()[..want.len()], &want));
                }
            }
        }
        let q = |n| quality.get(&n).copied().unwrap_or(0.0);
        println!(
            "{}: frame 19 {:.1} dB; recovery frame 40: {} bytes, {:.1} dB, frame 44 {:.1} dB; \
             keyframe 45: {} bytes",
            codec.label(),
            q(19),
            sizes[&40],
            q(40),
            q(44),
            sizes[&45],
        );
        assert!(q(40) > 28.0, "the watcher's picture is whole again");
        assert!(q(44) > 28.0);
        assert!(
            sizes[&40] < sizes[&45],
            "a recovery frame is smaller than a keyframe"
        );
    }
}

/// A monitor standing on its side: its picture comes lying down and is turned upright.
#[test]
#[ignore = "needs a GPU with video support"]
fn gpu_portrait_pictures_are_turned_upright() {
    use super::gpu_average::GpuAverage;

    let device = device();
    // Three by two pixels, each its own colour: 0 1 2 / 3 4 5.
    let pixels: Vec<u8> = (0..6u8).flat_map(|n| [n * 40, 0, 0, 255]).collect();
    let lying = bgra(&device, 3, 2, &pixels);
    let want: [(u8, (u32, u32), [u8; 6]); 3] = [
        (1, (2, 3), [3, 0, 4, 1, 5, 2]),
        (2, (3, 2), [5, 4, 3, 2, 1, 0]),
        (3, (2, 3), [2, 5, 1, 4, 0, 3]),
    ];
    for (turn, size, order) in want {
        let mut turner = GpuAverage::turning(&device.device, (3, 2), turn).unwrap();
        assert_eq!(turner.output(), size);
        let upright = turner.average(&lying).unwrap();
        let got = read_bgra(&device, upright, size);
        let got: Vec<u8> = got.as_chunks::<4>().0.iter().map(|p| p[0] / 40).collect();
        assert_eq!(got, order, "{turn} quarter turns");
    }
}

/// The pixels of a BGRA texture.
fn read_bgra(device: &CaptureDevice, texture: &ID3D11Texture2D, (w, h): (u32, u32)) -> Vec<u8> {
    // SAFETY: a staging copy of the live texture, mapped for reading while its rows are copied.
    unsafe {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut desc);
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging = None;
        let made = device
            .device
            .CreateTexture2D(&desc, None, Some(&mut staging));
        made.unwrap();
        let staging = staging.unwrap();
        device.context.CopyResource(&staging, texture);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let map = device
            .context
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped));
        map.unwrap();
        let mut out = Vec::new();
        for row in 0..h as usize {
            let from = mapped
                .pData
                .cast::<u8>()
                .add(row * mapped.RowPitch as usize);
            out.extend_from_slice(std::slice::from_raw_parts(from, w as usize * 4));
        }
        device.context.Unmap(&staging, 0);
        out
    }
}

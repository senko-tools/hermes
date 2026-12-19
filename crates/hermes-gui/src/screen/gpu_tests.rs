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
            )
            .unwrap();
            let mut stream = Vec::new();
            for n in 0..30 {
                let nv12 = convert.convert(&source).unwrap();
                stream.extend(
                    encoder
                        .encode(&nv12, n == 0)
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
                let mut gpu = super::codec::Decoder::new().unwrap();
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
        )
        .unwrap();
        println!("{} kbit/s: {}", bitrate / 1000, encoder.settings());
        let mut stream = Vec::new();
        for n in 0..60 {
            let nv12 = convert.convert(&source).unwrap();
            for (data, key) in encoder.encode(&nv12, n == 0 || n == 30).unwrap() {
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

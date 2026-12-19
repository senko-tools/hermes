//! Capturing one window with Windows Graphics Capture (Windows 10 1903 and later): the
//! compositor hands over each new picture of the window as a GPU texture, games and video
//! players included, covered parts too. It replaces xcap's GDI `PrintWindow` per frame, which
//! took about 1.8 s a picture for GPU-drawn windows (issue #104).
//!
//! One session lasts the whole share. Its pictures are copied (cropped to the window's content)
//! into one texture of our own, which feeds the same GPU path as a screen: the video processor
//! ([`super::gpu_convert`]) and the GPU's encoder ([`super::mf_encode`]). The compositor only
//! makes a picture when the window changed, so an unchanged window costs nothing.
//!
//! The mouse pointer is drawn by Windows itself (where the session allows it), when it is over
//! the window.

// Direct3D, DXGI and the WinRT interop interfaces are COM APIs: every call is `unsafe`.
#![allow(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, sync_channel};
use std::time::Duration;

use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HWND, LUID};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, IDXGIDevice,
    IDXGIFactory1,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::IsWindow;
use windows::core::Interface;

use super::dxgi::{CaptureDevice, GpuShot};

/// Pictures the frame pool holds: one being read while the compositor writes the next.
const BUFFERS: i32 = 2;
const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

/// Why [`WindowCapture::next_gpu`] failed.
#[derive(Debug)]
pub enum Error {
    /// The GPU device was lost (a driver update or reset): open a new capture.
    Lost,
    /// The window was closed: the share ends.
    Closed,
    Other(String),
}

impl From<windows::core::Error> for Error {
    fn from(err: windows::core::Error) -> Error {
        let code = err.code();
        if code == DXGI_ERROR_DEVICE_REMOVED || code == DXGI_ERROR_DEVICE_RESET {
            Error::Lost
        } else {
            Error::Other(err.to_string())
        }
    }
}

fn failed(what: &str) -> impl Fn(windows::core::Error) -> String + '_ {
    move |err| format!("{what}: {err}")
}

/// Captures one window.
pub struct WindowCapture {
    /// The window's handle, kept as a number: it is only passed to `IsWindow`.
    hwnd: isize,
    fps: u32,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    luid: LUID,
    video: bool,
    /// `device` as WinRT sees it, to recreate the pool with.
    winrt_device: IDirect3DDevice,
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    /// The size the pool's buffers were made for.
    pool_size: SizeInt32,
    /// A message for each picture the compositor made (at most one waits).
    arrived: Receiver<()>,
    arrived_token: i64,
    /// Set when the window goes away.
    closed: Arc<AtomicBool>,
    closed_token: i64,
    /// The last picture, cropped to the window's content: what [`WindowCapture::next_gpu`]
    /// returns, reused while the size stays.
    copy: Option<(ID3D11Texture2D, u32, u32)>,
}

impl WindowCapture {
    /// Starts capturing the window `hwnd` (as the number xcap gives it), at most `fps` pictures
    /// a second where Windows can be told so. The device is on the first GPU, the one the
    /// compositor runs on.
    pub fn open(hwnd: isize, fps: u32) -> Result<WindowCapture, String> {
        // SAFETY: initialization without pointers; an apartment already set up another way is
        // fine (Media Foundation does the same on this thread).
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            return Err("Windows Graphics Capture is not supported on this system".into());
        }
        // SAFETY: COM calls on live objects; `hwnd` is only handed to Windows, which checks it.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(failed("DXGI factory"))?;
            let adapter = factory.EnumAdapters1(0).map_err(failed("first GPU"))?;
            let CaptureDevice {
                device,
                context,
                luid,
                video,
            } = super::dxgi::capture_device(&adapter)?;
            let dxgi_device: IDXGIDevice = device.cast().map_err(failed("DXGI device"))?;
            let winrt_device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)
                .and_then(|inspectable| inspectable.cast())
                .map_err(failed("WinRT device"))?;
            let interop =
                windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                    .map_err(failed("capture item factory"))?;
            let item: GraphicsCaptureItem = interop
                .CreateForWindow(HWND(hwnd as *mut core::ffi::c_void))
                .map_err(failed("capture item for the window"))?;
            let pool_size = item.Size().map_err(failed("window size"))?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &winrt_device,
                FORMAT,
                BUFFERS,
                pool_size,
            )
            .map_err(failed("frame pool"))?;
            let (signal, arrived) = sync_channel(1);
            let arrived_token = pool
                .FrameArrived(&TypedEventHandler::new(move |_, _| {
                    let _ = signal.try_send(());
                    Ok(())
                }))
                .map_err(failed("frame events"))?;
            let closed = Arc::new(AtomicBool::new(false));
            let closed_token = {
                let closed = closed.clone();
                item.Closed(&TypedEventHandler::new(move |_, _| {
                    closed.store(true, Ordering::Relaxed);
                    Ok(())
                }))
                .map_err(failed("close events"))?
            };
            let session = pool
                .CreateCaptureSession(&item)
                .map_err(failed("capture session"))?;
            // The pointer, as screens show it (Windows 10 2004 and later).
            let _ = session.SetIsCursorCaptureEnabled(true);
            // No yellow frame around the shared window (Windows 11).
            let _ = session.SetIsBorderRequired(false);
            // No more pictures than the share sends (Windows 11 24H2).
            if fps > 0 {
                let _ = session.SetMinUpdateInterval(TimeSpan {
                    Duration: 10_000_000 / i64::from(fps),
                });
            }
            session.StartCapture().map_err(failed("start capture"))?;
            Ok(WindowCapture {
                hwnd,
                fps,
                device,
                context,
                luid,
                video,
                winrt_device,
                item,
                pool,
                session,
                pool_size,
                arrived,
                arrived_token,
                closed,
                closed_token,
                copy: None,
            })
        }
    }

    /// The same window again, on a new device (after [`Error::Lost`]).
    pub fn open_again(&self) -> Result<WindowCapture, String> {
        WindowCapture::open(self.hwnd, self.fps)
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    /// The GPU the device is on.
    pub fn luid(&self) -> LUID {
        self.luid
    }

    /// Whether the device can convert and encode video on the GPU.
    pub fn video(&self) -> bool {
        self.video
    }

    /// The window's newest picture, waiting at most `timeout_ms` for one; `None` if the window
    /// did not change meanwhile (or is minimized: the watchers keep the last picture).
    pub fn next_gpu(&mut self, timeout_ms: u32) -> Result<Option<GpuShot>, Error> {
        if self.gone() {
            return Err(Error::Closed);
        }
        // Messages for pictures already in the pool: those are taken now.
        while self.arrived.try_recv().is_ok() {}
        let mut frame = self.newest()?;
        if frame.is_none() {
            let _ = self
                .arrived
                .recv_timeout(Duration::from_millis(u64::from(timeout_ms)));
            if self.gone() {
                return Err(Error::Closed);
            }
            frame = self.newest()?;
        }
        let Some(frame) = frame else {
            return Ok(None);
        };
        let content = frame.ContentSize()?;
        let shot = self.take(&frame, content);
        // Back to the pool at once, for the compositor's next picture.
        let _ = frame.Close();
        // The window changed size: buffers of the new size for the next pictures.
        if (content.Width, content.Height) != (self.pool_size.Width, self.pool_size.Height)
            && content.Width > 0
            && content.Height > 0
        {
            self.pool
                .Recreate(&self.winrt_device, FORMAT, BUFFERS, content)?;
            self.pool_size = content;
        }
        shot
    }

    fn gone(&self) -> bool {
        // SAFETY: `IsWindow` takes any value and only says whether it is a window.
        let window = unsafe { IsWindow(Some(HWND(self.hwnd as *mut core::ffi::c_void))) };
        self.closed.load(Ordering::Relaxed) || !window.as_bool()
    }

    /// The newest picture in the pool, the older ones going back to it.
    fn newest(&self) -> Result<Option<Direct3D11CaptureFrame>, Error> {
        let mut newest: Option<Direct3D11CaptureFrame> = None;
        loop {
            match self.pool.TryGetNextFrame() {
                Ok(frame) => {
                    if let Some(older) = newest.replace(frame) {
                        let _ = older.Close();
                    }
                }
                // Null: no more pictures.
                Err(err) if err.code().is_ok() => return Ok(newest),
                Err(err) => return Err(err.into()),
            }
        }
    }

    /// Copies a picture's content into [`WindowCapture::copy`].
    fn take(
        &mut self,
        frame: &Direct3D11CaptureFrame,
        content: SizeInt32,
    ) -> Result<Option<GpuShot>, Error> {
        // SAFETY: COM calls on the frame's live surface and this capture's own device, context
        // and textures; `desc` and the box are locals living through the calls.
        unsafe {
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let texture: ID3D11Texture2D = access.GetInterface()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            let Some((width, height)) =
                copy_size((content.Width, content.Height), (desc.Width, desc.Height))
            else {
                return Ok(None);
            };
            let copy = self.texture(width, height)?;
            let region = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: width,
                bottom: height,
                back: 1,
            };
            self.context
                .CopySubresourceRegion(&copy, 0, 0, 0, 0, &texture, 0, Some(&region));
            Ok(Some(GpuShot {
                texture: copy,
                width,
                height,
            }))
        }
    }

    /// The copy texture, made again when the size changes.
    fn texture(&mut self, width: u32, height: u32) -> Result<ID3D11Texture2D, Error> {
        if let Some((texture, w, h)) = &self.copy
            && (*w, *h) == (width, height)
        {
            return Ok(texture.clone());
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture = None;
        // SAFETY: `desc` and `texture` are locals living through the call.
        unsafe {
            self.device
                .CreateTexture2D(&desc, None, Some(&mut texture))?;
        }
        let texture = texture.ok_or(Error::Other("no copy texture".into()))?;
        self.copy = Some((texture.clone(), width, height));
        Ok(texture)
    }
}

impl Drop for WindowCapture {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.arrived_token);
        let _ = self.item.RemoveClosed(self.closed_token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// What of a pool buffer of `texture` size holds a `content`-sized picture: the content, cut
/// to the buffer (it is larger until the pool is made again after the window grew, smaller
/// after it shrank); `None` for an empty window.
fn copy_size(content: (i32, i32), texture: (u32, u32)) -> Option<(u32, u32)> {
    let width = u32::try_from(content.0).ok()?.min(texture.0);
    let height = u32::try_from(content.1).ok()?.min(texture.1);
    (width > 0 && height > 0).then_some((width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_size_cuts_to_the_buffer() {
        assert_eq!(copy_size((1594, 930), (1594, 930)), Some((1594, 930)));
        // Grown: the buffer is still the old size until the pool is made again.
        assert_eq!(copy_size((1920, 1080), (1594, 930)), Some((1594, 930)));
        // Shrunk: only the content, not the rest of the buffer.
        assert_eq!(copy_size((800, 600), (1594, 930)), Some((800, 600)));
        assert_eq!(copy_size((0, 600), (1594, 930)), None);
        assert_eq!(copy_size((-1, 600), (1594, 930)), None);
    }

    /// Opens a window of its own, shares it through Windows Graphics Capture, the video
    /// processor and the hardware encoder for three seconds (changing its title every few
    /// milliseconds so it keeps making pictures), and prints the frame rate and encode times.
    /// Needs a desktop session and a GPU with a hardware H.264 encoder:
    ///
    /// `cargo test -p hermes-gui --bin hermes wgc::tests::shares_own_window -- --ignored --nocapture`
    #[test]
    #[ignore = "opens a window on the desktop; run by hand on Windows"]
    fn shares_own_window() {
        use std::time::Instant;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
            SetWindowTextW, TranslateMessage, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
        };
        use windows::core::{HSTRING, w};

        use crate::screen::gpu_convert::GpuConvert;
        use crate::screen::mf_encode::MfEncoder;

        const SIZE: (u32, u32) = (1594, 930);
        const FPS: u32 = 60;
        // SAFETY: a top-level window of the system's static class, owned and destroyed by this
        // test; messages are pumped on the thread that made it.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("Hermes WGC test"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                100,
                100,
                SIZE.0 as i32,
                SIZE.1 as i32,
                None,
                None,
                None,
                None,
            )
        }
        .expect("test window");
        let pump = || {
            let mut msg = MSG::default();
            // SAFETY: `msg` lives through the calls; only this thread's own window gets messages.
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        };
        pump();

        let mut capture = WindowCapture::open(hwnd.0 as isize, FPS).expect("capture");
        println!("video support: {}", capture.video());
        let mut convert: Option<GpuConvert> = None;
        let mut encoder: Option<MfEncoder> = None;
        let (mut captured, mut encoded, mut bytes) = (0u32, 0u32, 0usize);
        let (mut capture_time, mut encode_time) = (Duration::ZERO, Duration::ZERO);
        let mut size = (0, 0);
        let started = Instant::now();
        let mut n = 0u32;
        while started.elapsed() < Duration::from_secs(3) {
            n += 1;
            // SAFETY: the test's own window.
            unsafe {
                let _ = SetWindowTextW(hwnd, &HSTRING::from(format!("Hermes WGC test {n}")));
            }
            pump();
            let begin = Instant::now();
            let Some(shot) = capture.next_gpu(1000 / FPS).expect("next picture") else {
                continue;
            };
            capture_time += begin.elapsed();
            captured += 1;
            size = (shot.width & !1, shot.height & !1);
            if !capture.video() {
                continue;
            }
            if convert
                .as_ref()
                .is_none_or(|c| c.input_size() != (shot.width, shot.height))
            {
                convert = Some(
                    GpuConvert::new(capture.device(), (shot.width, shot.height), size, FPS)
                        .expect("converter"),
                );
                encoder = MfEncoder::new(
                    capture.device(),
                    capture.luid(),
                    size,
                    FPS,
                    8_000_000,
                    hermes_client_core::proto::voice::VideoCodec::H264,
                )
                .inspect_err(|err| println!("no hardware encoder: {err}"))
                .ok();
            }
            let (Some(convert), Some(encoder)) = (convert.as_mut(), encoder.as_mut()) else {
                continue;
            };
            let nv12 = convert.convert(&shot.texture).expect("conversion");
            let begin = Instant::now();
            let out = encoder.encode_plain(&nv12, encoded == 0).expect("encoding");
            encode_time += begin.elapsed();
            encoded += 1;
            bytes += out.iter().map(|(data, _)| data.len()).sum::<usize>();
        }
        let secs = started.elapsed().as_secs_f64();
        println!(
            "{}x{}: captured {captured} pictures ({:.1} fps, {:.2} ms each), encoded {encoded} \
             ({:.2} ms each, {:.0} kbit/s) with {}",
            size.0,
            size.1,
            f64::from(captured) / secs,
            capture_time.as_secs_f64() * 1000.0 / f64::from(captured.max(1)),
            encode_time.as_secs_f64() * 1000.0 / f64::from(encoded.max(1)),
            bytes as f64 * 8.0 / 1000.0 / secs,
            encoder.as_ref().map_or("no encoder", |e| e.name.as_str()),
        );
        drop(capture);
        // SAFETY: the test's own window, destroyed on the thread that made it.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        assert!(captured > 0, "no pictures from the window");
    }
}

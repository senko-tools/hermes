//! Cameras through Media Foundation's source reader, which also unpacks what they send (MJPEG,
//! YUY2, NV12) into plain colours.

// Media Foundation is a COM API: every call is `unsafe`.
#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFActivate, IMFMediaSource, IMFMediaType, IMFSourceReader,
    MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, MF_MT_DEFAULT_STRIDE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READERF_ERROR, MF_VERSION, MFCreateAttributes, MFCreateMediaType,
    MFCreateSourceReaderFromMediaSource, MFEnumDeviceSources, MFMediaType_Video, MFSTARTUP_LITE,
    MFShutdown, MFStartup, MFVideoFormat_RGB32,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::core::{GUID, HRESULT, Interface, PWSTR};

use super::{CameraInfo, StopSlot, lock, score};
use crate::screen::codec::Frame;

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// Shuts the camera down, also while a read waits for it.
pub struct StopHandle(IMFMediaSource);

// SAFETY: Media Foundation's sources are free-threaded; only `Shutdown` is called through this.
unsafe impl Send for StopHandle {}

pub fn shut_down(handle: StopHandle) {
    // SAFETY: a call on an owned interface; a second shutdown answers with an error.
    unsafe {
        let _ = handle.0.Shutdown();
    }
}

/// Media Foundation, for as long as this lives.
struct Started;

impl Started {
    fn new() -> Result<Started, String> {
        // SAFETY: balanced by the MFShutdown in `drop`.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_LITE).map_err(words)?;
        }
        Ok(Started)
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        // SAFETY: balances `new`.
        unsafe {
            let _ = MFShutdown();
        }
    }
}

/// What went wrong, for people.
fn words(err: windows::core::Error) -> String {
    const DENIED: HRESULT = HRESULT(0x8007_0005_u32 as i32);
    /// `MF_E_HW_MFT_FAILED_START_STREAMING`, `MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED` and
    /// `ERROR_BUSY`, `ERROR_SHARING_VIOLATION`.
    const BUSY: [HRESULT; 4] = [
        HRESULT(0xC00D_3704_u32 as i32),
        HRESULT(0xC00D_3EA3_u32 as i32),
        HRESULT(0x8007_00AA_u32 as i32),
        HRESULT(0x8007_0020_u32 as i32),
    ];
    /// `MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED`, `MF_E_SHUTDOWN`, `ERROR_DEVICE_NOT_CONNECTED`.
    const GONE: [HRESULT; 3] = [
        HRESULT(0xC00D_3EA2_u32 as i32),
        HRESULT(0xC00D_3E85_u32 as i32),
        HRESULT(0x8007_048F_u32 as i32),
    ];
    match err.code() {
        DENIED => {
            "Windows keeps apps from the camera. Allow it in Settings > Privacy > Camera.".into()
        }
        code if BUSY.contains(&code) => "Another app is using the camera.".into(),
        code if GONE.contains(&code) => "The camera was unplugged.".into(),
        _ => format!("The camera cannot be opened: {err}"),
    }
}

/// Every camera's activation object.
fn devices() -> Result<Vec<IMFActivate>, String> {
    // SAFETY: MFEnumDeviceSources returns a CoTaskMem array of `count` objects with one reference
    // each: every one is moved out once, then the array is freed once.
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1).map_err(words)?;
        let attributes = attributes.ok_or("no attributes")?;
        attributes
            .SetGUID(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            )
            .map_err(words)?;
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        MFEnumDeviceSources(&attributes, &mut list, &mut count).map_err(words)?;
        let mut found = Vec::new();
        if !list.is_null() {
            for i in 0..count as usize {
                found.extend((*list.add(i)).take());
            }
            CoTaskMemFree(Some(list as *const _));
        }
        Ok(found)
    }
}

fn text(device: &IMFActivate, key: &GUID) -> String {
    // SAFETY: the string comes back as CoTaskMem with its length; it is copied, then freed once.
    unsafe {
        let mut value = PWSTR::null();
        let mut len = 0u32;
        if device
            .GetAllocatedString(key, &mut value, &mut len)
            .is_err()
            || value.is_null()
        {
            return String::new();
        }
        let text = value.to_string().unwrap_or_default();
        CoTaskMemFree(Some(value.0 as *const _));
        text
    }
}

fn id_of(device: &IMFActivate) -> String {
    text(
        device,
        &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
    )
}

pub fn list() -> Vec<CameraInfo> {
    let Ok(_started) = Started::new() else {
        return Vec::new();
    };
    let devices = devices().unwrap_or_else(|err| {
        tracing::warn!("listing cameras: {err}");
        Vec::new()
    });
    devices
        .iter()
        .map(|device| CameraInfo {
            id: id_of(device),
            name: text(device, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME),
        })
        .collect()
}

/// Reads camera `id` until `stop`.
pub fn run(
    id: &str,
    stop: &AtomicBool,
    slot: &StopSlot,
    each: &mut dyn FnMut(Frame),
) -> Result<(), String> {
    let _started = Started::new()?;
    let device = devices()?
        .into_iter()
        .find(|d| id_of(d) == id)
        .ok_or("The camera was unplugged.")?;
    // SAFETY: COM calls on interfaces owned here.
    let reader = unsafe {
        let source: IMFMediaSource = device.ActivateObject().map_err(words)?;
        *lock(slot) = Some(StopHandle(source.clone()));
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1).map_err(words)?;
        let attributes = attributes.ok_or("no attributes")?;
        attributes
            .SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)
            .map_err(words)?;
        MFCreateSourceReaderFromMediaSource(&source, &attributes).map_err(words)?
    };
    read(&reader, stop, each)
}

/// Two numbers in one, as Media Foundation keeps sizes and rates.
fn pair(kind: &IMFMediaType, key: &GUID) -> (u32, u32) {
    // SAFETY: reads a value of an owned media type.
    let both = unsafe { kind.GetUINT64(key) }.unwrap_or(0);
    ((both >> 32) as u32, both as u32)
}

/// Asks for the format that suits best, in plain colours.
fn choose(reader: &IMFSourceReader) -> Result<(), String> {
    // SAFETY: COM calls on interfaces owned here.
    unsafe {
        let mut best: Option<(i64, IMFMediaType)> = None;
        for i in 0.. {
            let Ok(kind) = reader.GetNativeMediaType(VIDEO, i) else {
                break;
            };
            let (width, height) = pair(&kind, &MF_MT_FRAME_SIZE);
            let (num, den) = pair(&kind, &MF_MT_FRAME_RATE);
            let fps = f64::from(num) / f64::from(den.max(1));
            let score = score((width, height, fps));
            if width > 0 && best.as_ref().is_none_or(|(s, _)| score > *s) {
                best = Some((score, kind));
            }
        }
        let (_, native) = best.ok_or("The camera offers no pictures.")?;
        reader
            .SetCurrentMediaType(VIDEO, None, &native)
            .map_err(words)?;
        let wanted = MFCreateMediaType().map_err(words)?;
        let set = || -> windows::core::Result<()> {
            wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            for key in [&MF_MT_FRAME_SIZE, &MF_MT_FRAME_RATE] {
                if let Ok(value) = native.GetUINT64(key) {
                    wanted.SetUINT64(key, value)?;
                }
            }
            reader.SetCurrentMediaType(VIDEO, None, &wanted)
        };
        set().map_err(words)
    }
}

/// The size of the pictures, and the bytes from one row to the next (negative: bottom row first).
fn layout(reader: &IMFSourceReader) -> Result<((u32, u32), i32), String> {
    // SAFETY: COM calls on interfaces owned here.
    unsafe {
        let kind = reader.GetCurrentMediaType(VIDEO).map_err(words)?;
        let size = pair(&kind, &MF_MT_FRAME_SIZE);
        if size.0 == 0 || size.1 == 0 || size.0 > 8192 || size.1 > 8192 {
            return Err(format!("The camera sends {}x{} pictures.", size.0, size.1));
        }
        let stride = kind.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32);
        Ok((size, stride.unwrap_or(size.0 as i32 * 4)))
    }
}

/// Pictures until `stop`, or an error once there are no more.
fn read(
    reader: &IMFSourceReader,
    stop: &AtomicBool,
    each: &mut dyn FnMut(Frame),
) -> Result<(), String> {
    choose(reader)?;
    let (mut size, mut stride) = layout(reader)?;
    tracing::info!("camera: {}x{}", size.0, size.1);
    while !stop.load(Ordering::Relaxed) {
        let (mut flags, mut sample) = (0u32, None);
        // SAFETY: the out-pointers are locals living through the call; the sample comes back owned.
        unsafe {
            reader
                .ReadSample(
                    VIDEO,
                    0,
                    None,
                    Some(&raw mut flags),
                    None,
                    Some(&raw mut sample),
                )
                .map_err(words)?;
        }
        let has = |flag: i32| flags & flag as u32 != 0;
        if has(MF_SOURCE_READERF_ERROR.0) || has(MF_SOURCE_READERF_ENDOFSTREAM.0) {
            return Err("The camera was unplugged.".into());
        }
        if has(MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0) {
            (size, stride) = layout(reader)?;
        }
        let Some(sample) = sample else {
            continue;
        };
        // SAFETY: the buffer is locked while its rows are copied and unlocked once after. For a 2D
        // buffer Windows gives the first row and the step to the next; for a plain one the length
        // is checked against the rows read.
        let pixels = unsafe {
            let buffer = sample.ConvertToContiguousBuffer().map_err(words)?;
            if let Ok(flat) = buffer.cast::<IMF2DBuffer>() {
                let (mut first, mut pitch) = (std::ptr::null_mut(), 0i32);
                flat.Lock2D(&mut first, &mut pitch).map_err(words)?;
                let pixels = rows(first, pitch, size);
                let _ = flat.Unlock2D();
                pixels
            } else {
                let (mut data, mut len) = (std::ptr::null_mut(), 0u32);
                buffer
                    .Lock(&mut data, None, Some(&raw mut len))
                    .map_err(words)?;
                let step = stride.unsigned_abs() as usize;
                let enough = step >= size.0 as usize * 4 && len as usize >= step * size.1 as usize;
                let first = match stride < 0 {
                    true => data.add(step * (size.1 as usize - 1)),
                    false => data,
                };
                let pixels = enough.then(|| rows(first, stride, size));
                let _ = buffer.Unlock();
                match pixels {
                    Some(pixels) => pixels,
                    None => continue,
                }
            }
        };
        each(Frame {
            width: size.0,
            height: size.1,
            bgra: true,
            pixels,
        });
    }
    Ok(())
}

/// # Safety
/// `first` is the first byte of the top row; every row of `size.0` pixels, `pitch` bytes apart, must
/// be readable.
unsafe fn rows(first: *const u8, pitch: i32, size: (u32, u32)) -> Vec<u8> {
    let row = size.0 as usize * 4;
    let mut pixels = Vec::with_capacity(row * size.1 as usize);
    for y in 0..size.1 as isize {
        // SAFETY: what the caller promises.
        pixels.extend_from_slice(unsafe {
            std::slice::from_raw_parts(first.offset(y * pitch as isize), row)
        });
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only lists them: no camera is turned on.
    #[test]
    fn cameras_are_listed() {
        for camera in list() {
            assert!(!camera.id.is_empty() && !camera.name.is_empty());
        }
    }

    /// The reading, with a video file in place of a camera:
    /// `HERMES_TEST_VIDEO=<file> cargo test -p hermes-gui a_video_file -- --ignored`.
    #[test]
    #[ignore = "needs a video file"]
    fn a_video_file_reads_like_a_camera() {
        use windows::Win32::Media::MediaFoundation::MFCreateSourceReaderFromURL;
        use windows::core::HSTRING;
        let file = HSTRING::from(std::env::var("HERMES_TEST_VIDEO").unwrap());
        let _started = Started::new().unwrap();
        // SAFETY: COM calls on interfaces owned here.
        let reader = unsafe {
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 1).unwrap();
            let attributes = attributes.unwrap();
            let key = &MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING;
            attributes.SetUINT32(key, 1).unwrap();
            MFCreateSourceReaderFromURL(&file, &attributes).unwrap()
        };
        let mut frames = Vec::new();
        let ended = read(&reader, &AtomicBool::new(false), &mut |f| frames.push(f));
        assert!(ended.is_err(), "the file ends");
        assert!(frames.len() > 5, "{} frames", frames.len());
        let f = &frames[0];
        assert_eq!(f.pixels.len(), (f.width * f.height * 4) as usize);
        // The test file is red above and blue below (BGRA).
        let at = |y: u32| {
            let i = ((y * f.width + f.width / 2) * 4) as usize;
            (f.pixels[i], f.pixels[i + 2])
        };
        let (top, bottom) = (at(f.height / 4), at(f.height * 3 / 4));
        assert!(top.1 > 200 && top.0 < 60, "red on top: {top:?}");
        assert!(bottom.0 > 200 && bottom.1 < 60, "blue below: {bottom:?}");
    }
}

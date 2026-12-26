//! Cameras through PipeWire, which the desktops of today already use for them (V4L2 and libcamera
//! ones alike), so a camera can be open in several apps.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::spa;
use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use spa::param::video::{VideoFormat, VideoInfoRaw};

use super::{CameraInfo, StopSlot, pixels};
use crate::screen::codec::Frame;

/// The timer below ends the read; nothing has to be shut down from outside.
pub type StopHandle = ();
pub fn shut_down((): ()) {}

/// How long a camera has to send its first picture.
const FIRST: Duration = Duration::from_secs(10);

pub fn list() -> Vec<CameraInfo> {
    match nodes() {
        Ok(found) => found,
        Err(err) => {
            tracing::warn!("listing cameras: PipeWire: {err}");
            Vec::new()
        }
    }
}

fn nodes() -> Result<Vec<CameraInfo>, String> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|e| e.to_string())?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(|e| e.to_string())?;
    let core = context.connect_rc(None).map_err(|e| e.to_string())?;
    let registry = core.get_registry_rc().map_err(|e| e.to_string())?;
    let found = Rc::new(RefCell::new(Vec::new()));
    let _globals = registry
        .add_listener_local()
        .global({
            let found = found.clone();
            move |global| {
                let Some(props) = global.props else {
                    return;
                };
                let camera = global.type_ == pw::types::ObjectType::Node
                    && props.get("media.class") == Some("Video/Source")
                    && props.get("media.role").is_none_or(|role| role == "Camera");
                if let Some(id) = props.get("node.name").filter(|_| camera) {
                    let name = props.get("node.description").unwrap_or(id);
                    found.borrow_mut().push(CameraInfo {
                        id: id.to_owned(),
                        name: name.to_owned(),
                    });
                }
            }
        })
        .register();
    // Everything there is has been told once this comes back.
    let pending = core.sync(0).map_err(|e| e.to_string())?;
    let _done = core
        .add_listener_local()
        .done({
            let mainloop = mainloop.clone();
            move |id, seq| {
                if id == pw::core::PW_ID_CORE && seq == pending {
                    mainloop.quit();
                }
            }
        })
        .register();
    let late = mainloop.loop_().add_timer({
        let mainloop = mainloop.clone();
        move |_| mainloop.quit()
    });
    let _ = late.update_timer(Some(Duration::from_secs(3)), None);
    mainloop.run();
    drop(late);
    Ok(found.take())
}

/// What the stream's callbacks share (all on this thread).
#[derive(Default)]
struct State {
    /// `None`: each picture is a JPEG, which knows its own size.
    raw: Option<VideoInfoRaw>,
    fresh: Option<Frame>,
    started: bool,
    error: Option<String>,
}

/// Reads camera `id` until `stop`.
pub fn run(
    id: &str,
    stop: &AtomicBool,
    _slot: &StopSlot,
    each: &mut dyn FnMut(Frame),
) -> Result<(), String> {
    // The session manager would take any other camera for one that is gone.
    if !nodes()?.iter().any(|camera| camera.id == id) {
        return Err("The camera was unplugged.".into());
    }
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|e| e.to_string())?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(|e| e.to_string())?;
    let core = context
        .connect_rc(None)
        .map_err(|e| format!("No PipeWire: {e}"))?;
    let stream = pw::stream::StreamBox::new(
        &core,
        "Hermes camera",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Camera",
            "target.object" => id,
            // Unplugged: not another camera instead.
            "node.dont-reconnect" => "true",
            "node.dont-fallback" => "true",
        },
    )
    .map_err(|e| e.to_string())?;
    let state = Rc::new(RefCell::new(State::default()));
    let _listener = stream
        .add_local_listener_with_user_data(state.clone())
        .state_changed(|_, state, old, new| {
            tracing::debug!("camera stream: {old:?} -> {new:?}");
            let mut state = state.borrow_mut();
            match new {
                pw::stream::StreamState::Error(err) => {
                    state.error = Some(format!("The camera cannot be opened: {err}"));
                }
                pw::stream::StreamState::Unconnected => {
                    state.error = Some("The camera was unplugged.".into());
                }
                _ => {}
            }
        })
        .param_changed(|_, state, id, param| {
            let Some(param) = param.filter(|_| id == spa::param::ParamType::Format.as_raw()) else {
                return;
            };
            let mut raw = VideoInfoRaw::default();
            let jpeg = spa::param::format_utils::parse_format(param)
                .is_ok_and(|(_, kind)| kind == MediaSubtype::Mjpg);
            state.borrow_mut().raw = (!jpeg && raw.parse(param).is_ok()).then_some(raw);
        })
        .process(|stream, state| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let Some(data) = buffer.datas_mut().first_mut() else {
                return;
            };
            let chunk = data.chunk();
            if chunk.size() == 0 || chunk.flags().contains(spa::buffer::ChunkFlags::CORRUPTED) {
                return;
            }
            let (offset, len) = (chunk.offset() as usize, chunk.size() as usize);
            let stride = usize::try_from(chunk.stride()).unwrap_or(0);
            let Some(bytes) = data.data().and_then(|d| d.get(offset..)?.get(..len)) else {
                return;
            };
            let mut state = state.borrow_mut();
            let frame = match &state.raw {
                Some(raw) => plain(raw, bytes, stride),
                None => jpeg(bytes),
            };
            state.fresh = frame.or(state.fresh.take());
        })
        .register()
        .map_err(|e| e.to_string())?;

    let formats = [format_pod(true)?, format_pod(false)?];
    let mut params = Vec::new();
    for format in &formats {
        params.push(spa::pod::Pod::from_bytes(format).ok_or("bad format")?);
    }
    stream
        .connect(
            spa::utils::Direction::Input,
            None,
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(|e| e.to_string())?;

    // The loop is run in short steps, so `stop` ends it also when no picture comes.
    let begin = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        mainloop
            .loop_()
            .iterate(pw::loop_::Timeout::Finite(Duration::from_millis(20)));
        let mut state = state.borrow_mut();
        if let Some(err) = state.error.take() {
            return Err(err);
        }
        let fresh = state.fresh.take();
        state.started |= fresh.is_some();
        if !state.started && begin.elapsed() > FIRST {
            return Err("The camera sends no picture. Is another app using it?".into());
        }
        drop(state);
        if let Some(frame) = fresh {
            each(frame);
        }
    }
    Ok(())
}

fn plain(raw: &VideoInfoRaw, bytes: &[u8], stride: usize) -> Option<Frame> {
    let (width, height) = (raw.size().width, raw.size().height);
    if width == 0 || height == 0 || width > 8192 || height > 8192 {
        return None;
    }
    let format = raw.format();
    let at_least = width as usize
        * match format {
            VideoFormat::NV12 => 1,
            VideoFormat::YUY2 | VideoFormat::UYVY => 2,
            _ => 4,
        };
    let stride = stride.max(at_least);
    let pixels = match format {
        VideoFormat::YUY2 => pixels::yuy2(bytes, stride, width, height)?,
        VideoFormat::UYVY => pixels::uyvy(bytes, stride, width, height)?,
        VideoFormat::NV12 => pixels::nv12(bytes, stride, width, height)?,
        _ => {
            let mut out = Vec::with_capacity(at_least * height as usize);
            for y in 0..height as usize {
                out.extend_from_slice(bytes.get(y * stride..)?.get(..at_least)?);
            }
            out
        }
    };
    Some(Frame {
        width,
        height,
        bgra: !matches!(format, VideoFormat::RGBx | VideoFormat::RGBA),
        pixels,
    })
}

fn jpeg(bytes: &[u8]) -> Option<Frame> {
    let picture = image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg).ok()?;
    let picture = picture.into_rgba8();
    Some(Frame {
        width: picture.width(),
        height: picture.height(),
        bgra: false,
        pixels: picture.into_raw(),
    })
}

/// What Hermes takes, best near 720p at 30: JPEGs (the only way most webcams reach that), or plain.
fn format_pod(jpeg: bool) -> Result<Vec<u8>, String> {
    use spa::pod::{self, serialize::PodSerializer};
    use spa::utils::{Fraction, Rectangle, SpaTypes};

    let size = |width, height| Rectangle { width, height };
    let fps = |num| Fraction { num, denom: 1 };
    let mut object = pod::object!(
        SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        pod::property!(
            FormatProperties::MediaSubtype,
            Id,
            match jpeg {
                true => MediaSubtype::Mjpg,
                false => MediaSubtype::Raw,
            }
        ),
    );
    if !jpeg {
        object.properties.push(pod::property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::YUY2,
            VideoFormat::YUY2,
            VideoFormat::UYVY,
            VideoFormat::NV12,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA
        ));
    }
    object.properties.push(pod::property!(
        FormatProperties::VideoSize,
        Choice,
        Range,
        Rectangle,
        size(1280, 720),
        size(160, 120),
        size(1920, 1920)
    ));
    object.properties.push(pod::property!(
        FormatProperties::VideoFramerate,
        Choice,
        Range,
        Fraction,
        fps(30),
        fps(0),
        fps(60)
    ));
    PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &pod::Value::Object(object),
    )
    .map(|(cursor, _)| cursor.into_inner())
    .map_err(|e| format!("{e:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With a PipeWire that has a camera (or its test source): lists it and reads for a moment.
    #[test]
    #[ignore = "needs PipeWire with a camera"]
    fn a_pipewire_camera_is_read() {
        let found = list();
        let camera = found.first().expect("a camera");
        let stop = AtomicBool::new(false);
        let mut sizes = Vec::new();
        run(&camera.id, &stop, &StopSlot::default(), &mut |f| {
            assert_eq!(f.pixels.len(), (f.width * f.height * 4) as usize);
            sizes.push((f.width, f.height));
            if sizes.len() == 20 {
                stop.store(true, Ordering::Relaxed);
            }
        })
        .unwrap();
        println!("{camera:?}: {:?}", sizes[0]);
        assert!(
            run(
                "no such camera",
                &AtomicBool::new(false),
                &StopSlot::default(),
                &mut |_| { panic!("another camera instead") }
            )
            .is_err()
        );
    }
}

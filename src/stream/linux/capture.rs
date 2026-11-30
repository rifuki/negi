//! A Wayland output, copied by the compositor into GPU buffers (ext-image-copy-capture) and
//! encoded as each copy arrives. A copy is asked for and comes only once the screen has
//! changed, so a still screen sends nothing; the last picture is kept to make a keyframe from
//! on demand.

use std::os::fd::AsFd;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use wayland_client::protocol::{wl_buffer, wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_image_capture_source_v1::ExtImageCaptureSourceV1, ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::{self as frame, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::{self as manager, ExtImageCopyCaptureManagerV1},
    ext_image_copy_capture_session_v1::{self as session, ExtImageCopyCaptureSessionV1},
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{self as params, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};

use super::encode::{self, Encoded, Encoder};
use super::{gbm, va, wl};

/// What the capture is: its size in pixels, and the output it shows, by the compositor's
/// name for it (the same in every connection), so input can be aimed at the same one.
#[derive(Clone, Copy, Debug)]
pub struct Geometry {
    pub width: u32,
    pub height: u32,
    pub output: u32,
}

const CAPTURE: &str = "ext_image_copy_capture_manager_v1";
const SOURCE: &str = "ext_output_image_capture_source_manager_v1";
const DMABUF: &str = "zwp_linux_dmabuf_v1";

/// Whether live video can start here: the libraries, a compositor that lets negi copy the
/// screen into GPU buffers, and an H.264 encoder on the GPU.
pub fn may_record() -> bool {
    if !gbm::available() || va::libs().is_none() {
        return false;
    }
    let Some(globals) = wl::globals() else { return false };
    if ![CAPTURE, SOURCE, DMABUF].iter().all(|g| globals.has(g)) {
        return false;
    }
    // Opening the encoder loads the GPU's driver; once per process is enough.
    static ENCODES: OnceLock<bool> = OnceLock::new();
    *ENCODES.get_or_init(|| gbm::render_node(None).is_some_and(|node| encode::can_encode(&node)))
}

/// The most pictures a second, as on macOS.
const EVERY: Duration = Duration::from_micros(33_333);
/// When the next copy is asked for after one arrives: on a 60 Hz screen it then comes with
/// the frame 33 ms after the last, where asking 33 ms later would wait for the one after that.
const ASK_AFTER: Duration = Duration::from_millis(20);
/// A copy this much early still goes out at once.
const EARLY: Duration = Duration::from_millis(4);
/// Screen buffers: one being copied into, one being encoded, one to spare.
const POOL: usize = 3;

struct Shared {
    encoder: Mutex<Option<Encoder>>,
    started: Instant,
    want_key: AtomicBool,
    // While set, pictures are kept but not encoded: every one encoded must reach the page, or
    // the ones after it cannot be decoded, so a clogged link is met here and not by dropping.
    paused: AtomicBool,
    /// When the last picture was encoded, and whether it has been sent again since.
    encoded: Mutex<(Instant, bool)>,
    stopped: AtomicBool,
}

impl Shared {
    fn micros(&self) -> u64 {
        self.started.elapsed().as_micros() as u64
    }

    fn encoder(&self) -> std::sync::MutexGuard<'_, Option<Encoder>> {
        self.encoder.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Encodes the last picture again, if there is one.
    fn again(&self, key: bool) -> bool {
        let mut encoder = self.encoder();
        let Some(e) = encoder.as_mut().filter(|e| e.has_picture()) else { return false };
        if let Err(why) = e.encode(self.micros(), key) {
            eprintln!("video: {why}");
        }
        true
    }
}

pub struct Capture {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    pub geometry: Geometry,
}

impl Capture {
    /// Starts capturing the output named in `NEGI_OUTPUT`, or the first, `width` pixels wide
    /// (at most its own pixels), with the pointer drawn in when `cursor`. Fails when the
    /// compositor, the GPU or the libraries cannot.
    pub fn start(width: u32, bitrate: u32, cursor: bool, sink: impl Fn(Encoded) + Send + Sync + 'static) -> Result<Self, String> {
        let shared = Arc::new(Shared {
            encoder: Mutex::new(None),
            started: Instant::now(),
            want_key: AtomicBool::new(true),
            paused: AtomicBool::new(false),
            encoded: Mutex::new((Instant::now(), true)),
            stopped: AtomicBool::new(false),
        });
        let (tx, rx) = std::sync::mpsc::channel();
        let running = shared.clone();
        let sink: encode::Sink = Box::new(sink);
        let thread = std::thread::Builder::new()
            .name("negi-capture".into())
            .spawn(move || {
                if let Err(why) = run(width, bitrate, cursor, sink, &running, &tx) {
                    let _ = tx.send(Err(why.clone()));
                    eprintln!("video: capture ended: {why}");
                }
                *running.encoder() = None;
            })
            .map_err(|e| e.to_string())?;
        let geometry = match rx.recv() {
            Ok(Ok(geometry)) => geometry,
            Ok(Err(why)) => {
                let _ = thread.join();
                return Err(why);
            }
            Err(_) => return Err("the capture failed to start".into()),
        };
        let nudging = shared.clone();
        std::thread::spawn(move || nudge(&nudging));
        Ok(Self { shared, thread: Some(thread), geometry })
    }

    /// A keyframe as soon as possible: from the last picture now, so a still screen shows at
    /// once, or from the next one when there is none yet.
    pub fn keyframe(&self) {
        if !self.shared.again(true) {
            self.shared.want_key.store(true, Ordering::Release);
        }
    }

    /// Stops encoding until [`Capture::resume`]; the screen is still watched.
    pub fn pause(&self) {
        self.shared.paused.store(true, Ordering::Release);
    }

    /// Encodes again, starting with the screen as it is now, as a change from the last picture
    /// sent rather than a keyframe.
    pub fn resume(&self) {
        if !self.shared.paused.swap(false, Ordering::AcqRel) {
            return;
        }
        let key = self.shared.want_key.swap(false, Ordering::AcqRel);
        if !self.shared.again(key) && key {
            self.shared.want_key.store(true, Ordering::Release);
        }
    }

    /// When the capture's clock, which stamps each picture, started.
    pub fn started(&self) -> Instant {
        self.shared.started
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// How long the screen stays still after a change before that picture is sent once more.
const NUDGE_AFTER: Duration = Duration::from_millis(100);

/// Safari on iOS keeps the newest picture inside its decoder until another arrives. A screen
/// sends one only when it changes, so the last change of a burst showed only with the next
/// one. A copy of it once the screen settles, an empty change of a few dozen bytes, pushes it out.
fn nudge(shared: &Shared) {
    while !shared.stopped.load(Ordering::Acquire) {
        std::thread::sleep(NUDGE_AFTER / 2);
        if shared.paused.load(Ordering::Acquire) {
            continue;
        }
        let due = {
            let mut encoded = shared.encoded.lock().unwrap_or_else(|e| e.into_inner());
            let due = !encoded.1 && encoded.0.elapsed() >= NUDGE_AFTER;
            if due {
                encoded.1 = true;
            }
            due
        };
        if due {
            shared.again(false);
        }
    }
}

#[derive(Default)]
struct State {
    outputs: Vec<(wl_output::WlOutput, u32, String)>,
    dmabuf: Option<ZwpLinuxDmabufV1>,
    sources: Option<ExtOutputImageCaptureSourceManagerV1>,
    capture: Option<ExtImageCopyCaptureManagerV1>,
    constraints: Constraints,
    /// Set by `done`: the next constraint event starts a new set.
    settled: bool,
    rounds: u32,
    stopped: bool,
    frame: Option<Result<(), String>>,
    refused: bool,
}

#[derive(Default, Clone)]
struct Constraints {
    size: Option<(u32, u32)>,
    device: Option<u64>,
    formats: Vec<(u32, Vec<u64>)>,
}

impl State {
    fn constraint(&mut self) -> &mut Constraints {
        if self.settled {
            self.constraints = Constraints::default();
            self.settled = false;
        }
        &mut self.constraints
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(s: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "wl_output" if version >= 4 => s.outputs.push((registry.bind(name, 4, qh, ()), name, String::new())),
                DMABUF if version >= 3 => s.dmabuf = Some(registry.bind(name, 3, qh, ())),
                SOURCE => s.sources = Some(registry.bind(name, 1, qh, ())),
                CAPTURE => s.capture = Some(registry.bind(name, 1, qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for State {
    fn event(s: &mut Self, output: &wl_output::WlOutput, event: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_output::Event::Name { name } = event
            && let Some(entry) = s.outputs.iter_mut().find(|(o, _, _)| o == output)
        {
            entry.2 = name;
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for State {
    fn event(s: &mut Self, _: &ExtImageCopyCaptureSessionV1, event: session::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            session::Event::BufferSize { width, height } => s.constraint().size = Some((width, height)),
            session::Event::DmabufDevice { device } => {
                s.constraint().device = device.get(..8).and_then(|d| d.try_into().ok()).map(u64::from_ne_bytes);
            }
            session::Event::DmabufFormat { format, modifiers } => {
                let modifiers = modifiers.as_chunks::<8>().0.iter().map(|c| u64::from_ne_bytes(*c)).collect();
                s.constraint().formats.push((format, modifiers));
            }
            session::Event::Done => {
                s.settled = true;
                s.rounds += 1;
            }
            session::Event::Stopped => s.stopped = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for State {
    fn event(s: &mut Self, _: &ExtImageCopyCaptureFrameV1, event: frame::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            frame::Event::Ready => s.frame = Some(Ok(())),
            frame::Event::Failed { reason } => {
                s.frame = Some(Err(match reason.into_result() {
                    Ok(frame::FailureReason::BufferConstraints) => "constraints".into(),
                    Ok(frame::FailureReason::Stopped) => "stopped".into(),
                    Ok(other) => format!("{other:?}"),
                    Err(e) => e.to_string(),
                }))
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, ()> for State {
    fn event(s: &mut Self, _: &ZwpLinuxBufferParamsV1, event: params::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let params::Event::Failed = event {
            s.refused = true;
        }
    }
}

macro_rules! no_events {
    ($($t:ty),*) => {$(
        impl Dispatch<$t, ()> for State {
            fn event(_: &mut Self, _: &$t, _: <$t as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
    )*};
}
no_events!(wl_buffer::WlBuffer, ZwpLinuxDmabufV1, ExtOutputImageCaptureSourceManagerV1, ExtImageCaptureSourceV1, ExtImageCopyCaptureManagerV1);

/// Reads what the compositor sent within `timeout`, and handles it.
fn dispatch_for(queue: &mut EventQueue<State>, state: &mut State, timeout: Duration) -> Result<(), String> {
    queue.dispatch_pending(state).map_err(|e| e.to_string())?;
    queue.flush().map_err(|e| e.to_string())?;
    if let Some(guard) = queue.prepare_read() {
        let mut fd = libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let ready = unsafe { libc::poll(&mut fd, 1, timeout.as_millis().min(i32::MAX as u128) as i32) };
        if ready > 0 {
            guard.read().map_err(|e| e.to_string())?;
        }
    }
    queue.dispatch_pending(state).map_err(|e| e.to_string())?;
    Ok(())
}

fn wait_for(queue: &mut EventQueue<State>, state: &mut State, within: Duration, done: impl Fn(&State) -> bool) -> Result<(), String> {
    let until = Instant::now() + within;
    while !done(state) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("the compositor did not answer in time".into());
        }
        dispatch_for(queue, state, left)?;
    }
    Ok(())
}

struct Slot {
    gbm: gbm::Buffer,
    wl: wl_buffer::WlBuffer,
}

/// The screen buffers for the session's current constraints, each imported into the encoder.
/// Y-tiled first, which the GPU reads fastest, then linear; never a modifier with more than
/// one plane.
fn pool(
    state: &mut State,
    queue: &mut EventQueue<State>,
    device: &gbm::Device,
    encoder: &mut Encoder,
) -> Result<Vec<Slot>, String> {
    let c = state.constraints.clone();
    let (width, height) = c.size.ok_or("the compositor gave no buffer size")?;
    let offered = c.formats.iter().find(|(f, _)| *f == gbm::XRGB8888).map(|(_, m)| m.clone()).ok_or("the compositor offers no XRGB8888 buffers")?;
    let dmabuf = state.dmabuf.clone().ok_or("the compositor takes no dmabufs")?;
    let mut why = String::from("no modifier offered");
    for modifier in [gbm::Y_TILED, gbm::LINEAR].into_iter().filter(|m| offered.contains(m)) {
        let mut buffers = Vec::new();
        for _ in 0..POOL {
            match device.buffer(width, height, modifier) {
                Ok(b) => buffers.push(b),
                Err(e) => {
                    why = e;
                    break;
                }
            }
        }
        if buffers.len() < POOL {
            continue;
        }
        encoder.forget_buffers();
        if let Some(e) = buffers.iter().enumerate().find_map(|(i, b)| encoder.import(i, b).err()) {
            why = e;
            continue;
        }
        let qh = queue.handle();
        state.refused = false;
        let slots: Vec<Slot> = buffers
            .into_iter()
            .map(|b| {
                let p = dmabuf.create_params(&qh, ());
                p.add(b.fd.as_fd(), 0, b.offset, b.pitch, (b.modifier >> 32) as u32, b.modifier as u32);
                let wl = p.create_immed(width as i32, height as i32, gbm::XRGB8888, params::Flags::empty(), &qh, ());
                p.destroy();
                Slot { gbm: b, wl }
            })
            .collect();
        queue.roundtrip(state).map_err(|e| e.to_string())?;
        if state.refused {
            for s in &slots {
                s.wl.destroy();
            }
            why = format!("the compositor refused {modifier:#x} buffers");
            continue;
        }
        return Ok(slots);
    }
    Err(why)
}

fn run(
    width: u32,
    bitrate: u32,
    cursor: bool,
    sink: encode::Sink,
    shared: &Shared,
    started: &std::sync::mpsc::Sender<Result<Geometry, String>>,
) -> Result<(), String> {
    let connection = wl::connect().ok_or("no Wayland compositor to capture")?;
    let mut queue = connection.new_event_queue();
    let qh = queue.handle();
    let mut state = State::default();
    connection.display().get_registry(&qh, ());
    queue.roundtrip(&mut state).map_err(|e| e.to_string())?;
    queue.roundtrip(&mut state).map_err(|e| e.to_string())?;

    let wanted = std::env::var("NEGI_OUTPUT").ok();
    let (output, output_name) = state
        .outputs
        .iter()
        .find(|(_, _, name)| wanted.as_deref().is_none_or(|w| w == name))
        .map(|(o, n, _)| (o.clone(), *n))
        .ok_or("no output to capture")?;
    let source = state.sources.as_ref().ok_or("the compositor cannot capture an output")?.create_source(&output, &qh, ());
    // The compositor's own cursor in the picture: a game's cursor, a text beam, none while an
    // app hides it. Hyprland's cursor sessions copy only cursors apps draw themselves, so the
    // picture is the one place the theme's arrows show.
    let options = if cursor { manager::Options::PaintCursors } else { manager::Options::empty() };
    let session = state.capture.as_ref().ok_or("the compositor cannot capture an output")?.create_session(&source, options, &qh, ());
    wait_for(&mut queue, &mut state, Duration::from_secs(2), |s| s.rounds > 0 || s.stopped)?;
    if state.stopped {
        return Err("the compositor stopped the capture".into());
    }
    let (source_w, source_h) = state.constraints.size.ok_or("the compositor gave no buffer size")?;
    let node = gbm::render_node(state.constraints.device).ok_or("no GPU render node")?;
    let open = || std::fs::OpenOptions::new().read(true).write(true).open(&node).map_err(|e| format!("{}: {e}", node.display()));
    let device = gbm::Device::open(open()?)?;

    // Even sizes: the encoder works in 2x2 blocks of colour.
    let width = width.clamp(320, source_w.max(320)) & !1;
    let height = ((u64::from(width) * u64::from(source_h) / u64::from(source_w.max(1))) as u32).max(2) & !1;
    let mut encoder = Encoder::new(&node, (source_w, source_h), width, height, bitrate, sink)?;
    let mut slots = pool(&mut state, &mut queue, &device, &mut encoder)?;
    let mut built = state.rounds;
    let mut size = (source_w, source_h);
    eprintln!(
        "video: {source_w}x{source_h} {} buffers, {width}x{height} H.264 {:?}",
        if slots[0].gbm.modifier == gbm::Y_TILED { "Y-tiled" } else { "linear" },
        encoder.profile()
    );
    *shared.encoder() = Some(encoder);
    let geometry = Geometry { width, height, output: output_name };
    started.send(Ok(geometry)).map_err(|_| "nobody waits for the capture")?;

    let mut in_flight: Option<(ExtImageCopyCaptureFrameV1, usize)> = None;
    let mut next = 0;
    let mut not_before = Instant::now();
    // A picture that came too soon after the last one encoded waits here for its turn, unless
    // a newer one replaces it first; on a fast screen that keeps the rate at 30 a second.
    let mut held: Option<u64> = None;
    let mut last = Instant::now() - EVERY;
    let encode = |micros: u64| {
        let mut guard = shared.encoder();
        let Some(e) = guard.as_mut() else { return };
        let key = shared.want_key.swap(false, Ordering::AcqRel);
        if let Err(why) = e.encode(micros, key) {
            eprintln!("video: {why}");
        }
        *shared.encoded.lock().unwrap_or_else(|e| e.into_inner()) = (Instant::now(), false);
    };
    while !shared.stopped.load(Ordering::Acquire) {
        let now = Instant::now();
        if let Some(micros) = held
            && now >= last + EVERY
        {
            held = None;
            last = now;
            if !shared.paused.load(Ordering::Acquire) {
                encode(micros);
            }
        }
        if in_flight.is_none() && now >= not_before {
            let f = session.create_frame(&qh, ());
            f.attach_buffer(&slots[next].wl);
            f.damage_buffer(0, 0, size.0 as i32, size.1 as i32);
            f.capture();
            in_flight = Some((f, next));
            next = (next + 1) % slots.len();
        }
        let mut wait = if in_flight.is_some() { Duration::from_millis(100) } else { not_before.saturating_duration_since(now) };
        if held.is_some() {
            wait = wait.min((last + EVERY).saturating_duration_since(now));
        }
        dispatch_for(&mut queue, &mut state, wait.min(Duration::from_millis(100)))?;
        if state.stopped {
            return Err("the compositor stopped the capture".into());
        }
        let Some(end) = state.frame.take() else { continue };
        let Some((f, index)) = in_flight.take() else { continue };
        f.destroy();
        match end {
            Ok(()) => {
                let micros = shared.micros();
                let now = Instant::now();
                not_before = now + ASK_AFTER;
                {
                    let mut guard = shared.encoder();
                    let Some(e) = guard.as_mut() else { break };
                    if let Err(why) = e.convert(index) {
                        eprintln!("video: {why}");
                        continue;
                    }
                }
                held = None;
                if shared.paused.load(Ordering::Acquire) {
                    continue;
                }
                if now + EARLY >= last + EVERY {
                    last = now;
                    encode(micros);
                } else {
                    held = Some(micros);
                }
            }
            // The output changed size or format: new buffers for the new constraints. The
            // video keeps its size; the scaler fits the new picture into it.
            Err(why) if why == "constraints" => {
                wait_for(&mut queue, &mut state, Duration::from_secs(2), |s| s.rounds > built && s.settled)?;
                for s in slots.drain(..) {
                    s.wl.destroy();
                }
                let mut guard = shared.encoder();
                let e = guard.as_mut().ok_or("the encoder is gone")?;
                slots = pool(&mut state, &mut queue, &device, e)?;
                built = state.rounds;
                size = state.constraints.size.unwrap_or(size);
                next = 0;
                shared.want_key.store(true, Ordering::Release);
            }
            Err(why) if why == "stopped" => return Err("the compositor stopped the capture".into()),
            Err(why) => {
                eprintln!("video: a copy failed ({why})");
                not_before = Instant::now() + Duration::from_millis(100);
            }
        }
    }
    if let Some((f, _)) = in_flight {
        f.destroy();
    }
    for s in slots {
        s.wl.destroy();
    }
    session.destroy();
    source.destroy();
    let _ = queue.roundtrip(&mut state);
    Ok(())
}

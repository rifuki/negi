//! The screen as live H.264 over the socket, and input back the other way. The wire format
//! is in docs/SPEC.md, under `/api/screen`.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Once};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::App;
use super::screen::{refuse, say};
use crate::store::Device;
use crate::stream::capture::Capture;
use crate::stream::encode::Encoded;
use crate::stream::input::{self, Input};
use crate::stream::login;

/// About what a desktop needs while it moves; still, it costs nothing.
const BITRATE: u32 = 3_000_000;
/// Pictures waiting for the socket. More would only be latency.
const QUEUE: usize = 4;
/// Captures running at once. Each holds the hardware encoder; a pile of them stalls the next.
const AT_ONCE: usize = 2;
static RUNNING: AtomicUsize = AtomicUsize::new(0);
/// How long a capture may take to start before the phone is told to use screen sharing.
const START_WITHIN: Duration = Duration::from_secs(5);

/// How much longer than its quickest trip a picture may go unacknowledged before the link
/// counts as clogged and encoding pauses until every picture sent has arrived.
const SLACK: Duration = Duration::from_millis(250);

/// Pictures sent and not yet acknowledged by the page. The socket, the kernel and the tailnet
/// proxy between them buffer far more than [`QUEUE`], so a send finishes long before the phone
/// has the picture; without acks a slow link builds seconds of delay the server never sees.
struct Flight {
    sent: VecDeque<(u64, Instant)>,
    quickest: Option<Duration>,
    /// Trips since the page last reported, for the log line its report makes.
    trips: Vec<Duration>,
}

impl Flight {
    fn new() -> Self {
        Self { sent: VecDeque::new(), quickest: None, trips: Vec::new() }
    }

    fn sent(&mut self, micros: u64, at: Instant) {
        self.sent.push_back((micros, at));
    }

    /// The page has every picture up to `micros`.
    fn acked(&mut self, micros: u64, now: Instant) {
        while let Some(&(m, at)) = self.sent.front() {
            if m > micros {
                break;
            }
            let trip = now - at;
            self.quickest = Some(self.quickest.map_or(trip, |q| q.min(trip)));
            self.trips.push(trip);
            self.sent.pop_front();
        }
    }

    fn clogged(&self, now: Instant) -> bool {
        let base = self.quickest.unwrap_or_default();
        self.sent.front().is_some_and(|&(_, at)| now - at > base + SLACK)
    }

    /// The middle and longest trip since the last call, in milliseconds.
    fn take_trips(&mut self) -> (u128, u128) {
        let mut t = std::mem::take(&mut self.trips);
        t.sort();
        let ms = |d: Option<&Duration>| d.map_or(0, Duration::as_millis);
        (ms(t.get(t.len() / 2)), ms(t.last()))
    }

    fn empty(&self) -> bool {
        self.sent.is_empty()
    }
}

/// The screen each device has open, told to end when the same device opens another.
static SHOWING: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Notify>>>> = LazyLock::new(Default::default);

/// This connection's entry in [`SHOWING`], taken out when it ends unless a newer one replaced it.
struct Showing(String, Arc<tokio::sync::Notify>);
impl Drop for Showing {
    fn drop(&mut self) {
        let mut showing = SHOWING.lock().unwrap_or_else(|e| e.into_inner());
        if showing.get(&self.0).is_some_and(|n| Arc::ptr_eq(n, &self.1)) {
            showing.remove(&self.0);
        }
    }
}

/// How often a screen without control looks again for the permission.
const RECHECK: Duration = Duration::from_secs(2);

/// One of the captures allowed at once, given back when dropped.
struct Slot;
impl Slot {
    fn take() -> Option<Self> {
        RUNNING
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < AT_ONCE).then_some(n + 1))
            .ok()
            .map(|_| Slot)
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) async fn bridge(app: Arc<App>, mut ws: WebSocket, device: Device, token: String, hello: &Value) {
    // `NEGI_NO_VIDEO` makes the server refuse, as a Mac without the permission does; the
    // tests use it to check that the page falls back to screen sharing.
    if std::env::var_os("NEGI_NO_VIDEO").is_some() {
        refuse(&mut ws, json!({ "error": "negi may not record the screen (NEGI_NO_VIDEO)", "video": false })).await;
        return;
    }
    // Over video a paired phone sees and drives the computer, so it first proves the
    // account's own password once, as screen sharing would have asked for it.
    if !device.screen {
        let account = login::account().unwrap_or_default();
        refuse(&mut ws, json!({ "error": "the computer's password is needed", "password": account })).await;
        return;
    }
    let width = hello.get("width").and_then(Value::as_u64).unwrap_or(1280).min(4096) as u32;
    let (tx, mut rx) = mpsc::channel::<Encoded>(QUEUE);
    // After a picture is dropped the ones that follow cannot be decoded; they are dropped
    // too, until the keyframe asked for arrives.
    let skipping = Arc::new(AtomicBool::new(false));
    let behind = Arc::new(AtomicBool::new(false));
    let sink = {
        let (skipping, behind) = (skipping.clone(), behind.clone());
        move |picture: Encoded| {
            if picture.key {
                skipping.store(false, Ordering::Release);
            } else if skipping.load(Ordering::Acquire) {
                return;
            }
            if let Err(mpsc::error::TrySendError::Full(_)) = tx.try_send(picture) {
                skipping.store(true, Ordering::Release);
                behind.store(true, Ordering::Release);
            }
        }
    };
    // A device has one screen at a time: a page that reconnects, or opens again, ends the one it
    // had, whose socket may not have closed yet. Counted against the limit, it sent the phone
    // to screen sharing.
    let ours = Arc::new(tokio::sync::Notify::new());
    if let Some(before) = SHOWING.lock().unwrap_or_else(|e| e.into_inner()).insert(device.id.clone(), ours.clone()) {
        before.notify_one();
    }
    let _showing = Showing(device.id.clone(), ours.clone());
    let mut slot = Slot::take();
    for _ in 0..40 {
        if slot.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        slot = Slot::take();
    }
    let Some(slot) = slot else {
        eprintln!("video {}: refused, the screen is already shown on two devices", device.label);
        refuse(&mut ws, json!({ "error": "the screen is already shown on two devices", "video": false })).await;
        return;
    };
    // On Linux the picture carries the computer's real cursor, which the page asks for; on
    // macOS the page draws the Mac's arrow itself, at once.
    let cursor = cfg!(target_os = "linux") && hello.get("cursor").and_then(Value::as_bool).unwrap_or(false);
    let starting = tokio::task::spawn_blocking(move || Capture::start(width, BITRATE, cursor, sink));
    let capture = match tokio::time::timeout(START_WITHIN, starting).await {
        Err(_) => {
            eprintln!("video {}: refused, the capture did not start in time", device.label);
            refuse(&mut ws, json!({ "error": "the capture did not start in time", "video": false })).await;
            return;
        }
        Ok(Ok(Ok(capture))) => capture,
        Ok(Ok(Err(why))) => {
            eprintln!("video {}: refused, {}", device.label, why);
            refuse(&mut ws, json!({ "error": why, "video": false })).await;
            return;
        }
        Ok(Err(_)) => {
            eprintln!("video {}: refused, the capture failed to start", device.label);
            refuse(&mut ws, json!({ "error": "the capture failed to start", "video": false })).await;
            return;
        }
    };
    // macOS offers to open the setting once per run; after that the page says what is missing.
    static ASKED: Once = Once::new();
    let mut ask = false;
    ASKED.call_once(|| ask = true);
    let mut control = tokio::task::spawn_blocking(move || input::may_control(ask)).await.unwrap_or(false);
    let g = capture.geometry;
    let ok = json!({ "ok": true, "build": super::build(), "video": { "width": g.width, "height": g.height }, "input": control, "cursor": cursor });
    if say(&mut ws, ok).await.is_err() {
        return;
    }
    // The first picture is a keyframe already; it waits in the queue for this ok.
    app.store.audit(&device.id, "screen opened (video)");
    let mut input = Input::new(g);
    // A page that acknowledges pictures says so; an older one is sent everything, as before.
    let paced = hello.get("acks").and_then(Value::as_bool).unwrap_or(false);
    let mut flight = Flight::new();
    let mut check = tokio::time::interval(Duration::from_secs(15));
    check.reset();
    // Until control is allowed, it is looked for again, and the page told the moment it is.
    let mut recheck = tokio::time::interval(RECHECK);
    recheck.reset();
    let why = loop {
        tokio::select! {
            picture = rx.recv() => {
                let Some(picture) = picture else { break "the capture ended" };
                if paced {
                    let now = Instant::now();
                    flight.sent(picture.micros, now);
                    if flight.clogged(now) {
                        capture.pause();
                    }
                }
                let mut message = Vec::with_capacity(9 + picture.data.len());
                message.push(u8::from(picture.key));
                message.extend_from_slice(&picture.micros.to_be_bytes());
                message.extend_from_slice(&picture.data);
                if ws.send(Message::Binary(message.into())).await.is_err() {
                    break "the page went away";
                }
                if behind.swap(false, Ordering::AcqRel) {
                    capture.keyframe();
                }
            }
            msg = ws.recv() => match msg {
                Some(Ok(Message::Text(text))) => {
                    let Ok(said) = serde_json::from_str::<Value>(&text) else { continue };
                    if let Some([x, y, mask]) = said.get("p").and_then(Value::as_array).map(Vec::as_slice) {
                        input.pointer(x.as_f64().unwrap_or(0.0), y.as_f64().unwrap_or(0.0), mask.as_u64().unwrap_or(0) as u8);
                    } else if let Some([sym, down]) = said.get("k").and_then(Value::as_array).map(Vec::as_slice) {
                        input.key(sym.as_u64().unwrap_or(0) as u32, down.as_bool().unwrap_or(false));
                    } else if let Some(micros) = said.get("a").and_then(Value::as_u64) {
                        flight.acked(micros, Instant::now());
                        if flight.empty() {
                            capture.resume();
                        }
                    } else if let Some(stats) = said.get("stats") {
                        // Where a slow screen spends its time, the page's half from its report.
                        let (mid, most) = flight.take_trips();
                        eprintln!(
                            "video {}: trip {mid}/{most} ms, page {stats}",
                            device.label
                        );
                        // The page shows it beside the title, so a slow link is seen as one.
                        if say(&mut ws, json!({ "trip": mid })).await.is_err() {
                            break "the page went away";
                        }
                    } else if said.get("key").is_some() {
                        capture.keyframe();
                    }
                }
                Some(Ok(Message::Close(_)) | Err(_)) | None => break "the page closed it",
                Some(Ok(_)) => {}
            },
            // The same device opened the screen again, in another tab or after a reload: this
            // page is told, so it does not take the screen back and start a tug of war.
            _ = ours.notified() => {
                let _ = say(&mut ws, json!({ "replaced": true })).await;
                break "the same device opened it again";
            }
            _ = recheck.tick(), if !control => {
                control = tokio::task::spawn_blocking(|| input::may_control(false)).await.unwrap_or(false);
                if control && say(&mut ws, json!({ "input": true })).await.is_err() {
                    break "the page went away";
                }
            }
            // A device unpaired while it watches stops watching.
            _ = check.tick() => {
                if app.store.device(&token).is_none() {
                    break "the device was unpaired";
                }
            }
        }
    };
    eprintln!("video {}: closed, {why}", device.label);
    // Let go of anything still held, so the computer is not left with a button or key down.
    input.release();
    // Stopping waits on macOS; it does so off the server's own threads.
    tokio::task::spawn_blocking(move || {
        drop(capture);
        drop(slot);
    });
    app.store.audit(&device.id, "screen closed");
}

/// Wrong passwords a device may try before it waits.
const TRIES: u32 = 5;
const WAIT: Duration = Duration::from_secs(300);

/// Password tries per device. A try is taken before the password is checked, so requests
/// sent together cannot all pass the count while the slow check runs.
#[derive(Default)]
struct Tries(Mutex<HashMap<String, (u32, Instant)>>);

impl Tries {
    /// Takes one try, or says the device must wait.
    fn take(&self, device: &str) -> bool {
        let mut tries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let entry = tries.entry(device.to_owned()).or_insert((0, Instant::now()));
        if entry.1.elapsed() >= WAIT {
            *entry = (0, Instant::now());
        }
        if entry.0 >= TRIES {
            return false;
        }
        entry.0 += 1;
        entry.1 = Instant::now();
        true
    }

    /// The right password: the device starts afresh.
    fn clear(&self, device: &str) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(device);
    }
}

static TRIED: LazyLock<Tries> = LazyLock::new(Tries::default);
/// One password check at a time, each one as slow as the system makes a wrong one.
static CHECKING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Deserialize)]
pub(super) struct Proof {
    password: String,
}

/// `POST /api/screen/verify`: the account's password, checked by the system (PAM), lets the
/// sending device use live video from now on. The password is not kept.
pub(super) async fn verify(State(app): State<Arc<App>>, headers: HeaderMap, Json(proof): Json<Proof>) -> Response {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    let Some(device) = token.and_then(|t| app.store.device(t)) else {
        return super::refuse(StatusCode::UNAUTHORIZED, "this device is not paired");
    };
    if proof.password.len() > 256 {
        return super::refuse(StatusCode::BAD_REQUEST, "too long");
    }
    if !TRIED.take(&device.id) {
        return super::refuse(StatusCode::TOO_MANY_REQUESTS, "too many wrong passwords; try again in a few minutes");
    }
    let right = {
        let _one = CHECKING.lock().await;
        tokio::task::spawn_blocking(move || login::check(&proof.password)).await.unwrap_or(false)
    };
    if !right {
        app.store.audit(&device.id, "screen password refused");
        return super::refuse(StatusCode::FORBIDDEN, "wrong password");
    }
    TRIED.clear(&device.id);
    if let Err(e) = app.store.allow_screen(&device.id) {
        return super::refuse(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
    }
    app.store.audit(&device.id, "screen allowed by the computer's password");
    Json(json!({ "ok": true })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tries_sent_together_stop_at_the_limit() {
        let tries = Arc::new(Tries::default());
        let taken: usize = (0..12)
            .map(|_| {
                let tries = tries.clone();
                std::thread::spawn(move || tries.take("phone"))
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|t| usize::from(t.join().unwrap()))
            .sum();
        assert_eq!(taken, TRIES as usize);
        assert!(!tries.take("phone"), "the sixth waits");
        assert!(tries.take("other"), "another device has its own tries");
        tries.clear("phone");
        assert!(tries.take("phone"), "the right password starts it afresh");
    }
}

#[cfg(test)]
mod flight_tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn a_link_that_keeps_up_is_never_clogged() {
        let t0 = Instant::now();
        let mut f = Flight::new();
        for i in 0..100u64 {
            let at = t0 + MS * (i as u32 * 33);
            f.sent(i, at);
            // Each picture reaches the phone 120 ms after it left.
            f.acked(i, at + MS * 120);
            assert!(!f.clogged(at + MS * 130), "picture {i}");
        }
    }

    #[test]
    fn pictures_piling_up_behind_a_slow_link_clog_it() {
        let t0 = Instant::now();
        let mut f = Flight::new();
        f.sent(0, t0);
        f.acked(0, t0 + MS * 100);
        // Then the link slows: pictures leave every 33 ms and nothing comes back.
        for i in 1..12u64 {
            f.sent(i, t0 + MS * (100 + i as u32 * 33));
        }
        assert!(!f.clogged(t0 + MS * 400), "within its usual trip and the slack");
        assert!(f.clogged(t0 + MS * 500));
        f.acked(11, t0 + MS * 600);
        assert!(f.empty() && !f.clogged(t0 + MS * 600));
    }
}

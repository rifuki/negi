//! `negi video-check`: live video's parts on this Linux machine tried without a phone. It
//! says what is available, records the screen through the same capture and encoder the
//! server uses, and moves the pointer and types through the same input.

use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use negi::stream::capture::{self, Capture};
use negi::stream::encode::Encoded;
use negi::stream::input::{self, Input};

pub struct Check {
    pub seconds: f64,
    pub width: u32,
    pub out: Option<PathBuf>,
    pub pointer: Option<(f64, f64)>,
    pub text: Option<String>,
    pub stick: Option<char>,
}

fn cpu_ticks() -> u64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let after = stat.rsplit_once(')').map_or("", |s| s.1);
    let fields: Vec<&str> = after.split_whitespace().collect();
    let tick = |i: usize| fields.get(i).and_then(|f| f.parse::<u64>().ok()).unwrap_or(0);
    tick(11) + tick(12)
}

fn keysym(c: char) -> u32 {
    match c {
        '\n' => 0xff0d,
        ' '..='~' | '\u{a0}'..='\u{ff}' => c as u32,
        _ => 0x0100_0000 + c as u32,
    }
}

pub fn run(check: Check) -> Result<(), String> {
    let record = capture::may_record();
    let control = input::may_control(false);
    println!("{}", serde_json::json!({ "record": record, "control": control }));
    if !record && check.seconds > 0.0 {
        return Err("live video is not available here".into());
    }
    if check.seconds <= 0.0 && check.pointer.is_none() && check.text.is_none() && check.stick.is_none() {
        return Ok(());
    }
    let got: Arc<Mutex<Vec<(Instant, Encoded)>>> = Arc::default();
    let into = got.clone();
    let capture = Capture::start(check.width, 3_000_000, false, move |e| into.lock().unwrap().push((Instant::now(), e)))?;
    let g = capture.geometry;
    println!("{}", serde_json::json!({ "width": g.width, "height": g.height }));

    let mut input = Input::new(g);
    if let Some((x, y)) = check.pointer {
        input.pointer(x, y, 0);
    }
    for c in check.text.iter().flat_map(|t| t.chars()) {
        input.key(keysym(c), true);
        std::thread::sleep(Duration::from_millis(15));
        input.key(keysym(c), false);
        std::thread::sleep(Duration::from_millis(15));
    }
    if let Some(c) = check.stick {
        // Down and never up: only `release` lets go of it.
        input.key(keysym(c), true);
        std::thread::sleep(Duration::from_millis(100));
        input.release();
    }

    let ticks = cpu_ticks();
    let from = Instant::now();
    std::thread::sleep(Duration::from_secs_f64(check.seconds.max(0.0)));
    let elapsed = from.elapsed().as_secs_f64();
    let used = cpu_ticks() - ticks;
    let started = capture.started();
    drop(input);
    drop(capture);

    let got = std::mem::take(&mut *got.lock().unwrap());
    if let Some(path) = &check.out {
        let mut file = std::fs::File::create(path).map_err(|e| e.to_string())?;
        for (_, e) in &got {
            file.write_all(&e.data).map_err(|e| e.to_string())?;
        }
    }
    // Only pictures from the measured window count toward the rates.
    let window: Vec<&(Instant, Encoded)> = got.iter().filter(|(at, _)| *at >= from).collect();
    let mut late: Vec<f64> = window
        .iter()
        .map(|(at, e)| at.saturating_duration_since(started + Duration::from_micros(e.micros)).as_secs_f64() * 1000.0)
        .collect();
    late.sort_by(f64::total_cmp);
    let at = |p: f64| late.get(((late.len().max(1) - 1) as f64 * p).round() as usize).copied().unwrap_or(0.0);
    let bytes: usize = window.iter().map(|(_, e)| e.data.len()).sum();
    let small: Vec<usize> = got.iter().map(|(_, e)| e.data.len()).filter(|&n| n < 200).collect();
    let tick = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
    println!(
        "{}",
        serde_json::json!({
            "pictures": got.len(),
            "keyframes": got.iter().filter(|(_, e)| e.key).count(),
            "window_s": (elapsed * 100.0).round() / 100.0,
            "fps": ((window.len() as f64 / elapsed.max(0.001)) * 10.0).round() / 10.0,
            "kbit_s": (bytes as f64 * 8.0 / elapsed.max(0.001) / 1000.0).round(),
            "capture_to_packet_ms": { "median": (at(0.5) * 10.0).round() / 10.0, "p95": (at(0.95) * 10.0).round() / 10.0 },
            "cpu_percent": (used as f64 / tick / elapsed.max(0.001) * 1000.0).round() / 10.0,
            "small_pictures": { "count": small.len(), "largest": small.iter().max() },
        })
    );
    Ok(())
}

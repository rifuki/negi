//! Pointer and keys as a virtual pointer and keyboard of the Wayland compositor
//! (wlr-virtual-pointer, virtual-keyboard), from what a VNC client sends (a button mask, X11
//! keysyms), so the page drives either path the same.

use std::io::Write;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::time::Instant;

use wayland_client::protocol::{wl_output, wl_pointer, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1, zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

use super::capture::Geometry;
use super::wl;

const POINTERS: &str = "zwlr_virtual_pointer_manager_v1";
const KEYBOARDS: &str = "zwp_virtual_keyboard_manager_v1";

/// Whether the compositor takes a virtual pointer and keyboard from negi.
pub fn may_control(_ask: bool) -> bool {
    wl::globals().is_some_and(|g| g.has(POINTERS) && g.has(KEYBOARDS) && g.has("wl_seat"))
}

const LEFT: u8 = 1;
const MIDDLE: u8 = 2;
const RIGHT: u8 = 4;
const WHEEL_UP: u8 = 8;
const WHEEL_DOWN: u8 = 16;
const WHEEL_LEFT: u8 = 32;
const WHEEL_RIGHT: u8 = 64;

/// Linux's codes for the buttons, `BTN_LEFT` and on.
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

/// The buttons that went down or up between two VNC masks, as Linux button codes.
fn buttons(before: u8, after: u8) -> Vec<(u32, bool)> {
    [(LEFT, BTN_LEFT), (MIDDLE, BTN_MIDDLE), (RIGHT, BTN_RIGHT)]
        .into_iter()
        .filter(|(bit, _)| (before ^ after) & bit != 0)
        .map(|(bit, code)| (code, after & bit != 0))
        .collect()
}

/// Wheel steps in a new mask, as (vertical, horizontal) steps: down and right positive. VNC
/// presses and lets go of a wheel "button" for each step.
fn wheel(before: u8, after: u8) -> (i32, i32) {
    let pressed = after & !before;
    let steps = |back: u8, on: u8| i32::from(pressed & on != 0) - i32::from(pressed & back != 0);
    (steps(WHEEL_UP, WHEEL_DOWN), steps(WHEEL_LEFT, WHEEL_RIGHT))
}

/// The modifier a keysym is, as its bit in the core modifier mask.
fn modifier(keysym: u32) -> Option<u32> {
    Some(match keysym {
        0xffe1 | 0xffe2 => 1,          // Shift
        0xffe3 | 0xffe4 => 1 << 2,     // Control
        0xffe9 | 0xffea => 1 << 3,     // Alt, Mod1
        0xffe7 | 0xffe8 => 1 << 6,     // Meta, taken as Super as a Mac's Command is
        0xffeb | 0xffec => 1 << 6,     // Super, Mod4
        _ => return None,
    })
}

const MODIFIER_MAP: [(u32, &str); 4] = [(1, "Shift"), (1 << 2, "Control"), (1 << 3, "Mod1"), (1 << 6, "Mod4")];

/// A keymap negi writes itself: each keysym the page has sent gets a key of its own, so any
/// character types whatever the layout, and a new keysym means a new keymap.
pub struct Keymap {
    keysyms: Vec<u32>,
}

/// Evdev codes stay below what X clients (through Xwayland) can address.
const MOST_KEYS: usize = 240;

impl Keymap {
    pub fn new() -> Self {
        Self { keysyms: vec![0xffe1, 0xffe3, 0xffe9, 0xffeb, 0xff0d, 0xff08, 0xff09, 0xff1b] }
    }

    /// The evdev code for `keysym`, and whether the keymap grew to give it one.
    pub fn code(&mut self, keysym: u32) -> (u32, bool) {
        let keysym = match keysym {
            0xffe7 | 0xffe8 => 0xffeb,
            k => k,
        };
        if let Some(i) = self.keysyms.iter().position(|&k| k == keysym) {
            return (i as u32 + 1, false);
        }
        if self.keysyms.len() >= MOST_KEYS {
            self.keysyms.truncate(Self::new().keysyms.len());
        }
        self.keysyms.push(keysym);
        (self.keysyms.len() as u32, true)
    }

    /// The keymap in XKB's text form. Key `<Kn>` is XKB keycode n + 8, evdev code n.
    pub fn text(&self) -> String {
        let mut t = String::from("xkb_keymap {\nxkb_keycodes \"negi\" {\nminimum = 8;\n");
        t += &format!("maximum = {};\n", self.keysyms.len() + 8);
        for i in 1..=self.keysyms.len() {
            t += &format!("<K{i}> = {};\n", i + 8);
        }
        t += "};\nxkb_types \"negi\" { include \"complete\" };\nxkb_compatibility \"negi\" { include \"complete\" };\nxkb_symbols \"negi\" {\n";
        for (i, keysym) in self.keysyms.iter().enumerate() {
            t += &format!("key <K{}> {{[ {keysym:#x} ]}};\n", i + 1);
        }
        for (bit, name) in MODIFIER_MAP {
            let keys: Vec<String> = self
                .keysyms
                .iter()
                .enumerate()
                .filter(|(_, k)| modifier(**k) == Some(bit))
                .map(|(i, _)| format!("<K{}>", i + 1))
                .collect();
            if !keys.is_empty() {
                t += &format!("modifier_map {name} {{ {} }};\n", keys.join(", "));
            }
        }
        t += "};\n};\n";
        t
    }
}

impl Default for Keymap {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Default)]
struct Found {
    seat: Option<wl_seat::WlSeat>,
    output: Option<wl_output::WlOutput>,
    pointers: Option<(ZwlrVirtualPointerManagerV1, u32)>,
    keyboards: Option<ZwpVirtualKeyboardManagerV1>,
    want_output: u32,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Found {
    fn event(s: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "wl_seat" if s.seat.is_none() => s.seat = Some(registry.bind(name, 1, qh, ())),
                "wl_output" if name == s.want_output => s.output = Some(registry.bind(name, 1, qh, ())),
                POINTERS => {
                    let version = version.min(2);
                    s.pointers = Some((registry.bind(name, version, qh, ()), version));
                }
                KEYBOARDS => s.keyboards = Some(registry.bind(name, 1, qh, ())),
                _ => {}
            }
        }
    }
}

macro_rules! no_events {
    ($($t:ty),*) => {$(
        impl Dispatch<$t, ()> for Found {
            fn event(_: &mut Self, _: &$t, _: <$t as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
    )*};
}
no_events!(
    wl_seat::WlSeat,
    wl_output::WlOutput,
    ZwlrVirtualPointerManagerV1,
    ZwlrVirtualPointerV1,
    ZwpVirtualKeyboardManagerV1,
    ZwpVirtualKeyboardV1
);

struct Live {
    connection: Connection,
    queue: EventQueue<Found>,
    pointer: Option<(ZwlrVirtualPointerV1, u32)>,
    keyboard: Option<ZwpVirtualKeyboardV1>,
}

impl Live {
    fn open(geometry: Geometry) -> Option<Self> {
        let connection = wl::connect()?;
        let mut queue = connection.new_event_queue();
        let qh = queue.handle();
        connection.display().get_registry(&qh, ());
        let mut found = Found { want_output: geometry.output, ..Default::default() };
        queue.roundtrip(&mut found).ok()?;
        let seat = found.seat.clone()?;
        let pointer = found.pointers.as_ref().map(|(manager, version)| {
            // Aimed at the output the video shows, the pointer's coordinates are the video's.
            let pointer = match (&found.output, version) {
                (Some(output), 2..) => manager.create_virtual_pointer_with_output(Some(&seat), Some(output), &qh, ()),
                _ => manager.create_virtual_pointer(Some(&seat), &qh, ()),
            };
            (pointer, *version)
        });
        let keyboard = found.keyboards.as_ref().map(|m| m.create_virtual_keyboard(&seat, &qh, ()));
        queue.roundtrip(&mut found).ok()?;
        Some(Self { connection, queue, pointer, keyboard })
    }
}

pub struct Input {
    live: Option<Live>,
    geometry: Geometry,
    mask: u8,
    at: Option<(u32, u32)>,
    keymap: Keymap,
    uploaded: bool,
    /// Keys down, by evdev code.
    held: Vec<u32>,
    /// Modifier keys down, by keysym.
    modifiers: Vec<u32>,
    started: Instant,
}

impl Input {
    pub fn new(geometry: Geometry) -> Self {
        Self {
            live: Live::open(geometry),
            geometry,
            mask: 0,
            at: None,
            keymap: Keymap::new(),
            uploaded: false,
            held: Vec::new(),
            modifiers: Vec::new(),
            started: Instant::now(),
        }
    }

    fn time(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

    fn flush(&self) {
        if let Some(live) = &self.live {
            let _ = live.connection.flush();
        }
    }

    /// The pointer at (`x`, `y`) in the video's pixels, with the buttons in `mask` down.
    pub fn pointer(&mut self, x: f64, y: f64, mask: u8) {
        let before = self.mask;
        self.mask = mask;
        let time = self.time();
        let g = self.geometry;
        let Some((pointer, version)) = self.live.as_ref().and_then(|l| l.pointer.as_ref()) else { return };
        let to = (
            x.clamp(0.0, f64::from(g.width.max(1) - 1)).round() as u32,
            y.clamp(0.0, f64::from(g.height.max(1) - 1)).round() as u32,
        );
        if self.at != Some(to) {
            pointer.motion_absolute(time, to.0, to.1, g.width, g.height);
            self.at = Some(to);
        }
        for (code, down) in buttons(before, mask) {
            let state = if down { wl_pointer::ButtonState::Pressed } else { wl_pointer::ButtonState::Released };
            pointer.button(time, code, state);
        }
        let (vertical, horizontal) = wheel(before, mask);
        for (steps, axis) in [(vertical, wl_pointer::Axis::VerticalScroll), (horizontal, wl_pointer::Axis::HorizontalScroll)] {
            if steps == 0 {
                continue;
            }
            if *version >= 2 {
                pointer.axis_source(wl_pointer::AxisSource::Wheel);
                pointer.axis_discrete(time, axis, 15.0 * f64::from(steps), steps);
            } else {
                pointer.axis(time, axis, 15.0 * f64::from(steps));
            }
        }
        pointer.frame();
        self.flush();
    }

    fn upload(&mut self) {
        let Some(keyboard) = self.live.as_ref().and_then(|l| l.keyboard.as_ref()) else { return };
        let mut text = self.keymap.text().into_bytes();
        text.push(0);
        let fd = unsafe { libc::memfd_create(c"negi-keymap".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return;
        }
        let file = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut writer = std::fs::File::from(file);
        if writer.write_all(&text).is_err() {
            return;
        }
        // XKB_KEYMAP_FORMAT_TEXT_V1.
        keyboard.keymap(1, writer.as_fd(), text.len() as u32);
        self.uploaded = true;
        // A new keymap starts the compositor's modifiers afresh.
        keyboard.modifiers(self.mask_of_modifiers(), 0, 0, 0);
    }

    fn mask_of_modifiers(&self) -> u32 {
        self.modifiers.iter().filter_map(|&k| modifier(k)).fold(0, |m, b| m | b)
    }

    /// The key `keysym` going down or up.
    pub fn key(&mut self, keysym: u32, down: bool) {
        if self.live.as_ref().and_then(|l| l.keyboard.as_ref()).is_none() {
            return;
        }
        let (code, grew) = self.keymap.code(keysym);
        if grew || !self.uploaded {
            self.upload();
        }
        let time = self.time();
        let Some(keyboard) = self.live.as_ref().and_then(|l| l.keyboard.as_ref()) else { return };
        keyboard.key(time, code, u32::from(down));
        if down && !self.held.contains(&code) {
            self.held.push(code);
        } else if !down {
            self.held.retain(|&c| c != code);
        }
        // The compositor takes the modifiers from this, not from the keys.
        if modifier(keysym).is_some() {
            self.modifiers.retain(|&k| k != keysym);
            if down {
                self.modifiers.push(keysym);
            }
            let mask = self.mask_of_modifiers();
            if let Some(keyboard) = self.live.as_ref().and_then(|l| l.keyboard.as_ref()) {
                keyboard.modifiers(mask, 0, 0, 0);
            }
        }
        self.flush();
    }

    /// Lets go of every button, key and modifier still down: the compositor does not do it
    /// for a virtual keyboard that goes away.
    pub fn release(&mut self) {
        if self.mask & (LEFT | MIDDLE | RIGHT) != 0 {
            let (x, y) = self.at.unwrap_or((self.geometry.width / 2, self.geometry.height / 2));
            self.pointer(f64::from(x), f64::from(y), 0);
        }
        let time = self.time();
        if let Some(keyboard) = self.live.as_ref().and_then(|l| l.keyboard.as_ref()) {
            for code in self.held.drain(..) {
                keyboard.key(time, code, 0);
            }
            if self.uploaded {
                keyboard.modifiers(0, 0, 0, 0);
            }
        }
        self.held.clear();
        self.modifiers.clear();
        self.flush();
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        self.release();
        if let Some(mut live) = self.live.take() {
            // Destroyed at once, a device lost the last events sent to it about a third of
            // the time; once the compositor has answered, it has taken them.
            let _ = live.queue.roundtrip(&mut Found::default());
            if let Some((pointer, _)) = live.pointer {
                pointer.destroy();
            }
            if let Some(keyboard) = live.keyboard {
                keyboard.destroy();
            }
            let _ = live.connection.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vnc_mask_becomes_linux_buttons() {
        assert_eq!(buttons(0, LEFT), [(BTN_LEFT, true)]);
        assert_eq!(buttons(LEFT, 0), [(BTN_LEFT, false)]);
        assert_eq!(buttons(LEFT, LEFT | RIGHT), [(BTN_RIGHT, true)]);
        assert_eq!(buttons(MIDDLE | RIGHT, LEFT), [(BTN_LEFT, true), (BTN_MIDDLE, false), (BTN_RIGHT, false)]);
        assert!(buttons(LEFT, LEFT | WHEEL_UP).is_empty(), "the wheel is not a button");
    }

    #[test]
    fn wheel_steps_count_once_per_press() {
        assert_eq!(wheel(0, WHEEL_UP), (-1, 0));
        assert_eq!(wheel(0, WHEEL_DOWN), (1, 0));
        assert_eq!(wheel(WHEEL_DOWN, WHEEL_DOWN), (0, 0), "held, not pressed again");
        assert_eq!(wheel(0, WHEEL_LEFT | LEFT), (0, -1));
        assert_eq!(wheel(0, WHEEL_RIGHT), (0, 1));
    }

    #[test]
    fn each_keysym_gets_its_own_key() {
        let mut keymap = Keymap::new();
        let seeded = keymap.keysyms.len() as u32;
        assert_eq!(keymap.code(0xffe1), (1, false), "Shift is there from the start");
        assert_eq!(keymap.code(0x61), (seeded + 1, true));
        assert_eq!(keymap.code(0x61), (seeded + 1, false));
        assert_eq!(keymap.code(0x0100_3042), (seeded + 2, true));
        assert_eq!(keymap.code(0xffe7), keymap.code(0xffeb), "Meta is Super");
        let text = keymap.text();
        assert!(text.contains(&format!("maximum = {};", seeded + 2 + 8)));
        assert!(text.contains(&format!("<K{}> = {};", seeded + 1, seeded + 9)));
        assert!(text.contains(&format!("key <K{}> {{[ 0x61 ]}};", seeded + 1)));
        assert!(text.contains(&format!("key <K{}> {{[ 0x1003042 ]}};", seeded + 2)));
        assert!(text.contains("modifier_map Shift { <K1> };"));
        assert!(text.contains("modifier_map Mod4 { <K4> };"));
        assert_eq!(text.matches('{').count(), text.matches('}').count());
    }

    #[test]
    fn a_full_keymap_starts_over() {
        let mut keymap = Keymap::new();
        for k in 0..(MOST_KEYS as u32) {
            keymap.code(0x0100_0100 + k);
        }
        assert!(keymap.keysyms.len() <= MOST_KEYS);
        assert_eq!(keymap.code(0xffe1), (1, false), "the modifiers stay where they were");
    }

    #[test]
    fn modifiers_are_core_mask_bits() {
        assert_eq!(modifier(0xffe1), Some(1));
        assert_eq!(modifier(0xffe4), Some(4));
        assert_eq!(modifier(0xffe9), Some(8));
        assert_eq!(modifier(0xffeb), Some(64));
        assert_eq!(modifier(0x61), None);
    }
}

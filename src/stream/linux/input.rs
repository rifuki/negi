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

/// Where a keysym sits on a US keyboard: its evdev code, and whether it needs Shift.
///
/// The compositor matches its keybinds by key code read through its own layout, not through
/// the keymap a virtual keyboard uploads; a keymap of made-up codes typed fine but turned
/// Super+2 into Super+8. Real evdev codes keep binds and typing in agreement.
fn us_key(keysym: u32) -> Option<(u32, bool)> {
    const ROW: [(u8, u8, u32); 47] = [
        (b'`', b'~', 41), (b'1', b'!', 2), (b'2', b'@', 3), (b'3', b'#', 4), (b'4', b'$', 5),
        (b'5', b'%', 6), (b'6', b'^', 7), (b'7', b'&', 8), (b'8', b'*', 9), (b'9', b'(', 10),
        (b'0', b')', 11), (b'-', b'_', 12), (b'=', b'+', 13), (b'q', b'Q', 16), (b'w', b'W', 17),
        (b'e', b'E', 18), (b'r', b'R', 19), (b't', b'T', 20), (b'y', b'Y', 21), (b'u', b'U', 22),
        (b'i', b'I', 23), (b'o', b'O', 24), (b'p', b'P', 25), (b'[', b'{', 26), (b']', b'}', 27),
        (b'a', b'A', 30), (b's', b'S', 31), (b'd', b'D', 32), (b'f', b'F', 33), (b'g', b'G', 34),
        (b'h', b'H', 35), (b'j', b'J', 36), (b'k', b'K', 37), (b'l', b'L', 38), (b';', b':', 39),
        (b'\'', b'"', 40), (b'\\', b'|', 43), (b'z', b'Z', 44), (b'x', b'X', 45), (b'c', b'C', 46),
        (b'v', b'V', 47), (b'b', b'B', 48), (b'n', b'N', 49), (b'm', b'M', 50), (b',', b'<', 51),
        (b'.', b'>', 52), (b'/', b'?', 53),
    ];
    if keysym == 0x20 {
        return Some((57, false));
    }
    if let Ok(c) = u8::try_from(keysym) {
        for (plain, shifted, code) in ROW {
            if c == plain {
                return Some((code, false));
            }
            if c == shifted {
                return Some((code, true));
            }
        }
    }
    let code = match keysym {
        0xff08 => 14,              // BackSpace
        0xff09 => 15,              // Tab
        0xff0d => 28,              // Return
        0xff1b => 1,               // Escape
        0xff13 => 119,             // Pause
        0xff50 => 102,             // Home
        0xff51 => 105,             // Left
        0xff52 => 103,             // Up
        0xff53 => 106,             // Right
        0xff54 => 108,             // Down
        0xff55 => 104,             // Prior
        0xff56 => 109,             // Next
        0xff57 => 107,             // End
        0xff61 => 99,              // Print
        0xff63 => 110,             // Insert
        0xff67 => 127,             // Menu
        0xffff => 111,             // Delete
        0xffe1 => 42,              // Shift_L
        0xffe2 => 54,              // Shift_R
        0xffe3 => 29,              // Control_L
        0xffe4 => 97,              // Control_R
        0xffe5 => 58,              // Caps_Lock
        0xffe7 | 0xffeb => 125,    // Meta_L taken as Super_L, as a Mac's Command is
        0xffe8 | 0xffec => 126,    // Meta_R, Super_R
        0xffe9 => 56,              // Alt_L
        0xffea => 100,             // Alt_R
        0xffbe..=0xffc7 => 59 + (keysym - 0xffbe), // F1 to F10
        0xffc8 => 87,              // F11
        0xffc9 => 88,              // F12
        _ => return None,
    };
    Some((code, false))
}

/// Keys with no meaning on a US keyboard, lent to the characters it has no key for. Named
/// keys such as F13 do not work: terminals read their code as a function key and send an
/// escape sequence instead of the character. These carry no symbol in pc+us+inet and stay
/// under keycode 255, where X clients (through Xwayland) can still address them.
const SPARE: [(u32, &str); 10] = [
    (112, "I120"), (141, "I149"), (160, "I168"), (175, "I183"), (176, "I184"),
    (222, "I230"), (227, "I235"), (228, "I236"), (229, "I237"), (230, "I238"),
];

/// A US keymap from the system's XKB data, with the spare keys carrying whatever characters
/// the page sent that a US keyboard lacks (é, あ); a new such character means a new keymap.
pub struct Keymap {
    /// The keysym each spare key carries, in `SPARE` order.
    lent: Vec<u32>,
}

impl Keymap {
    pub fn new() -> Self {
        Self { lent: Vec::new() }
    }

    /// The evdev code for `keysym`, whether it needs Shift, and whether the keymap changed.
    pub fn code(&mut self, keysym: u32) -> (u32, bool, bool) {
        if let Some((code, shift)) = us_key(keysym) {
            return (code, shift, false);
        }
        if let Some(i) = self.lent.iter().position(|&k| k == keysym) {
            return (SPARE[i].0, false, false);
        }
        // All lent out: the oldest character gives its key back.
        if self.lent.len() == SPARE.len() {
            self.lent.remove(0);
        }
        self.lent.push(keysym);
        (SPARE[self.lent.len() - 1].0, false, true)
    }

    /// The keymap in XKB's text form, compiled by the compositor from its own XKB data.
    pub fn text(&self) -> String {
        let mut t = String::from(
            "xkb_keymap {\nxkb_keycodes { include \"evdev+aliases(qwerty)\" };\nxkb_types { include \"complete\" };\nxkb_compat { include \"complete\" };\nxkb_symbols {\ninclude \"pc+us+inet(evdev)\"\n",
        );
        for (keysym, (_, name)) in self.lent.iter().zip(SPARE) {
            t += &format!("key <{name}> {{[ {keysym:#x} ]}};\n");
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
        let (code, shift, changed) = self.keymap.code(keysym);
        if changed || !self.uploaded {
            self.upload();
        }
        if modifier(keysym).is_some() {
            self.modifiers.retain(|&k| k != keysym);
            if down {
                self.modifiers.push(keysym);
            }
        }
        // A character that needs Shift on a US keyboard ('A', '!') gets it for its own press
        // when the page did not hold Shift; the compositor reads modifiers from this, not keys.
        let mut mask = self.mask_of_modifiers();
        if shift && down {
            mask |= 1;
        }
        let time = self.time();
        let Some(keyboard) = self.live.as_ref().and_then(|l| l.keyboard.as_ref()) else { return };
        keyboard.modifiers(mask, 0, 0, 0);
        keyboard.key(time, code, u32::from(down));
        if shift && down {
            keyboard.modifiers(self.mask_of_modifiers(), 0, 0, 0);
        }
        if down && !self.held.contains(&code) {
            self.held.push(code);
        } else if !down {
            self.held.retain(|&c| c != code);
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
    fn us_keys_use_their_evdev_codes() {
        assert_eq!(us_key(u32::from(b'2')), Some((3, false)), "the digit 2 is KEY_2, so Super+2 stays Super+2");
        assert_eq!(us_key(u32::from(b'@')), Some((3, true)));
        assert_eq!(us_key(u32::from(b'a')), Some((30, false)));
        assert_eq!(us_key(u32::from(b'A')), Some((30, true)));
        assert_eq!(us_key(0x20), Some((57, false)));
        assert_eq!(us_key(0xff51), Some((105, false)), "Left");
        assert_eq!(us_key(0xff53), Some((106, false)), "Right");
        assert_eq!(us_key(0xff61), Some((99, false)), "Print");
        assert_eq!(us_key(0xffeb), Some((125, false)), "Super_L");
        assert_eq!(us_key(0xffe7), us_key(0xffeb), "Meta is Super");
        assert_eq!(us_key(0xffbe), Some((59, false)), "F1");
        assert_eq!(us_key(0xffc9), Some((88, false)), "F12");
        assert_eq!(us_key(0x0100_00e9), None, "é is not on a US keyboard");
    }

    #[test]
    fn characters_off_the_layout_borrow_spare_keys() {
        let mut keymap = Keymap::new();
        assert_eq!(keymap.code(u32::from(b'x')), (45, false, false), "on the layout: no new keymap");
        assert_eq!(keymap.code(0x0100_00e9), (112, false, true));
        assert_eq!(keymap.code(0x0100_00e9), (112, false, false));
        assert_eq!(keymap.code(0x0100_3042), (141, false, true));
        let text = keymap.text();
        assert!(text.contains("include \"evdev+aliases(qwerty)\""));
        assert!(text.contains("include \"pc+us+inet(evdev)\""));
        assert!(text.contains("key <I120> {[ 0x10000e9 ]};"));
        assert!(text.contains("key <I149> {[ 0x1003042 ]};"));
        assert_eq!(text.matches('{').count(), text.matches('}').count());
    }

    #[test]
    fn a_full_set_of_spare_keys_lends_the_oldest_again() {
        let mut keymap = Keymap::new();
        for k in 0..SPARE.len() as u32 {
            keymap.code(0x0100_0100 + k);
        }
        let (code, _, changed) = keymap.code(0x0100_0200);
        assert!(changed);
        assert_eq!(keymap.lent.len(), SPARE.len());
        assert!(SPARE.iter().any(|(c, _)| *c == code));
        assert!(!keymap.lent.contains(&0x0100_0100), "the oldest went");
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

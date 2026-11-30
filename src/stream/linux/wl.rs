//! The connection to the Wayland compositor whose screen negi shows. A service started by
//! the user's systemd may lack `WAYLAND_DISPLAY`; then the socket is looked for where the
//! compositor puts it.

use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, QueueHandle};

pub fn connect() -> Option<Connection> {
    if let Ok(c) = Connection::connect_to_env() {
        return Some(c);
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })));
    let mut sockets: Vec<PathBuf> = std::fs::read_dir(&dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("wayland-") && !n.ends_with(".lock")))
        .collect();
    sockets.sort();
    sockets.into_iter().find_map(|p| UnixStream::connect(p).ok().and_then(|s| Connection::from_socket(s).ok()))
}

/// The interfaces the compositor offers, by name.
#[derive(Default)]
pub struct Globals(pub Vec<String>);

impl Globals {
    pub fn has(&self, interface: &str) -> bool {
        self.0.iter().any(|i| i == interface)
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for Globals {
    fn event(state: &mut Self, _: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { interface, .. } = event {
            state.0.push(interface);
        }
    }
}

/// What the compositor offers, or `None` when there is no compositor to ask.
pub fn globals() -> Option<Globals> {
    let connection = connect()?;
    let mut queue = connection.new_event_queue();
    connection.display().get_registry(&queue.handle(), ());
    let mut globals = Globals::default();
    queue.roundtrip(&mut globals).ok()?;
    Some(globals)
}

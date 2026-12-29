//! Keep the seat and clipboard on a connection of their own. An unplug can
//! race a screencopy request and Hyprland closes that client's connection.

mod capture;
mod clipboard;
mod control;
mod instance;
mod output;

pub use instance::{Instance, discover};
pub use output::pack;

use crate::Msg;
use crate::capture::Capture;
use crate::compositor::{Fault, Signal};
use crate::monitors::{Monitor, Shot};
use rustix::event::{EventfdFlags, PollFd, PollFlags, eventfd, poll};
use std::collections::BTreeMap;
use std::os::fd::OwnedFd;
use std::sync::{
    Arc,
    mpsc::{Receiver, Sender, channel},
};
use wayland_client::backend::WaylandError;
use wayland_client::globals::{GlobalList, registry_queue_init};
use wayland_client::protocol::{
    wl_compositor::WlCompositor, wl_seat::WlSeat, wl_shm::WlShm, wl_surface::WlSurface,
};
use wayland_client::{Connection, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
};
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_manager_v1::ZxdgOutputManagerV1;

delegate_noop!(State: ignore WlCompositor);
delegate_noop!(State: ignore WlSurface);
delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ignore ZwpIdleInhibitManagerV1);
delegate_noop!(State: ignore ZwpIdleInhibitorV1);

type Request = Box<dyn FnOnce(&mut State) + Send>;

#[derive(Clone)]
pub struct Bus(Arc<Link>);

struct Link {
    send: Sender<Option<Request>>,
    thread: Option<std::thread::JoinHandle<()>>,
    wake: Arc<OwnedFd>,
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.send.send(None);
        let _ = rustix::io::write(&self.wake, &1u64.to_ne_bytes());
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            eprintln!("the Wayland thread broke");
        }
    }
}

struct State {
    connection: Connection,
    globals: GlobalList,
    shm: WlShm,
    qh: QueueHandle<Self>,
    xdg: ZxdgOutputManagerV1,
    outputs: BTreeMap<u32, output::Output>,
    instance: Instance,
    to: Sender<Msg>,
    path: String,
    generation: u64,
    keyboards: Option<control::Keyboards>,
    controls: Option<control::Controls>,
    clipboard: Option<clipboard::Clipboard>,
    capture: Option<capture::Screen>,
}

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl Bus {
    pub fn connect(instance: Instance, to: Sender<Msg>) -> Result<Self, Fault> {
        Self::start(instance, to, None)
    }

    fn start(instance: Instance, to: Sender<Msg>, shot: Option<Shot>) -> Result<Self, Fault> {
        let wake = Arc::new(eventfd(0, EventfdFlags::CLOEXEC).map_err(|e| Fault::Bus(error(e)))?);
        let (send, from) = channel();
        let (ready, started) = channel();
        let listen = wake.clone();
        let thread = std::thread::Builder::new()
            .name(
                if shot.is_some() {
                    "screencopy"
                } else {
                    "wayland"
                }
                .into(),
            )
            .spawn(move || {
                let (mut state, mut queue) = match State::connect(instance, to) {
                    Ok(pair) => pair,
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                };
                if let Some(shot) = &shot {
                    match capture::Screen::new(&state, shot) {
                        Ok(screen) => state.capture = Some(screen),
                        Err(e) => {
                            let _ = ready.send(Err(e));
                            return;
                        }
                    }
                }
                let _ = ready.send(Ok(()));
                if let Err(e) = state.work(&mut queue, &from, &listen) {
                    if shot.is_some() {
                        eprintln!("lost the screen cast: {e}");
                        state.signal(Signal::MonitorsChanged);
                    } else {
                        eprintln!("lost Hyprland: {e}");
                        state.signal(Signal::Closed {
                            session: state.path.clone(),
                        });
                    }
                }
            })
            .map_err(|e| Fault::Bus(error(e)))?;
        started
            .recv()
            .map_err(|e| Fault::Bus(error(e)))?
            .map_err(Fault::Bus)?;
        Ok(Self(Arc::new(Link {
            send,
            wake,
            thread: Some(thread),
        })))
    }

    // Wake the event queue even when the screen is still.
    fn post(&self, run: impl FnOnce(&mut State) + Send + 'static) -> Result<(), String> {
        self.0.send.send(Some(Box::new(run))).map_err(error)?;
        rustix::io::write(&self.0.wake, &1u64.to_ne_bytes()).map_err(error)?;
        Ok(())
    }

    fn call<T: Send + 'static>(
        &self,
        run: impl FnOnce(&mut State) -> T + Send + 'static,
    ) -> Result<T, String> {
        let (reply, result) = channel();
        self.post(move |s| {
            let _ = reply.send(run(s));
        })?;
        result.recv().map_err(error)
    }

    pub fn stay_awake(&self) {
        if let Err(e) = self.call(State::inhibit).and_then(|result| result) {
            eprintln!("the screen may lock itself during the session: {e}");
        }
    }

    pub fn monitors(&self) -> Result<Vec<Monitor>, Fault> {
        self.call(|s| s.monitors()).map_err(Fault::Bus)
    }
}

impl State {
    fn connect(instance: Instance, to: Sender<Msg>) -> Result<(Self, EventQueue<Self>), String> {
        let connection =
            Connection::from_socket(instance.connect().map_err(error)?).map_err(error)?;
        let (globals, mut queue) = registry_queue_init(&connection).map_err(error)?;
        let qh = queue.handle();
        let shm = globals.bind(&qh, 1..=1, ()).map_err(error)?;
        let xdg = globals.bind(&qh, 3..=3, ()).map_err(error)?;
        let mut s = Self {
            connection,
            globals,
            shm,
            qh,
            xdg,
            outputs: BTreeMap::new(),
            instance,
            to,
            path: String::new(),
            generation: 0,
            keyboards: None,
            controls: None,
            clipboard: None,
            capture: None,
        };
        for global in s.globals.contents().clone_list() {
            if global.interface == "wl_output" {
                s.add(global.name, global.version);
            }
        }
        queue.roundtrip(&mut s).map_err(error)?;
        Ok((s, queue))
    }

    fn work(
        &mut self,
        queue: &mut EventQueue<Self>,
        from: &Receiver<Option<Request>>,
        wake: &OwnedFd,
    ) -> Result<(), String> {
        loop {
            queue.dispatch_pending(self).map_err(error)?;
            let mut interest = PollFlags::IN;
            match queue.flush() {
                Ok(()) => {}
                Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    interest |= PollFlags::OUT;
                }
                Err(e) => return Err(error(e)),
            }
            let Some(read) = queue.prepare_read() else {
                continue;
            };
            let mut fds = [
                PollFd::new(&self.connection, interest),
                PollFd::new(wake, PollFlags::IN),
            ];
            match poll(&mut fds, None) {
                Ok(_) => {}
                Err(rustix::io::Errno::INTR) => continue,
                Err(e) => return Err(error(e)),
            }
            if fds[0]
                .revents()
                .intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR)
            {
                match read.read() {
                    Ok(_) => {}
                    // A read may have handled only object deletions.
                    Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(error(e)),
                }
            } else {
                drop(read);
            }
            if !fds[1].revents().is_empty() {
                rustix::io::read(wake, &mut [0; 8]).map_err(error)?;
                for request in from.try_iter() {
                    let Some(request) = request else {
                        return Ok(());
                    };
                    request(self);
                }
            }
        }
    }

    fn signal(&self, signal: Signal) {
        let _ = self.to.send(Msg::Signal(signal));
    }

    fn inhibit(&mut self) -> Result<(), String> {
        let compositor: WlCompositor = self.globals.bind(&self.qh, 1..=1, ()).map_err(error)?;
        let manager: ZwpIdleInhibitManagerV1 =
            self.globals.bind(&self.qh, 1..=1, ()).map_err(error)?;
        // Hyprland counts a surface without a desktop role. Never map it.
        let surface = compositor.create_surface(&self.qh, ());
        manager.create_inhibitor(&surface, &self.qh, ());
        self.connection.flush().map_err(error)
    }

    fn open(
        &mut self,
        shot: Shot,
        control: bool,
        clipboard: bool,
    ) -> Result<(String, bool), String> {
        if control || clipboard {
            let seat: WlSeat = self.globals.bind(&self.qh, 5..=5, ()).map_err(error)?;
            if control {
                self.controls = Some(control::Controls::new(self, &seat, &shot)?);
            }
            if clipboard && self.clipboard.is_none() {
                self.clipboard = Some(clipboard::Clipboard::new(self, &seat)?);
            }
            seat.release();
        }
        self.generation += 1;
        self.path = format!("wayland-{}", self.generation);
        self.signal(Signal::Node {
            stream: self.path.clone(),
            node: None,
        });
        Ok((
            self.path.clone(),
            self.controls
                .as_ref()
                .is_some_and(control::Controls::caps_lock),
        ))
    }
}

pub struct Session {
    bus: Bus,
    screen: Bus,
    pub path: String,
    pub caps_lock: bool,
}

impl Session {
    pub fn open(bus: &Bus, shot: &Shot, control: bool, clipboard: bool) -> Result<Self, Fault> {
        let (instance, to) = bus
            .call(|s| (s.instance.clone(), s.to.clone()))
            .map_err(Fault::Bus)?;
        let screen = Bus::start(instance, to, Some(shot.clone()))?;
        let shot = shot.clone();
        let (path, caps_lock) = bus
            .call(move |s| s.open(shot, control, clipboard))
            .and_then(|result| result)
            .map_err(Fault::Bus)?;
        Ok(Self {
            bus: bus.clone(),
            screen,
            path,
            caps_lock,
        })
    }

    pub fn capture(&self, number: u64) -> Result<Capture, String> {
        self.screen.call(move |s| {
            let screen = s.capture.as_mut().ok_or("screen cast stopped")?;
            Ok(screen.start(number, &s.qh))
        })?
    }

    pub fn remote(&self) -> Remote {
        Remote(self.bus.clone())
    }

    // The name and size may be unchanged after unplugging and reconnecting.
    pub fn current(&self) -> bool {
        self.screen.call(|s| s.capture.is_some()).unwrap_or(false)
    }

    pub fn stop(&self) {
        let _ = self.screen.call(|s| {
            s.capture = None;
            let _ = s.connection.flush();
        });
        let path = self.path.clone();
        let _ = self.bus.call(move |s| {
            if s.path == path {
                s.controls = None;
                s.path.clear();
                let _ = s.connection.flush();
            }
        });
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct Remote(Bus);

impl Remote {
    pub fn settle(&self) {
        let _ = self.0.call(|s| s.connection.roundtrip());
    }
}

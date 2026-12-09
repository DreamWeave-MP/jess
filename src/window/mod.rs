//! Windows: native windows through winit, each with a GPU surface, and their keyboard and pointer
//! as input.
//!
//! A window is what a person sees an application in. The kernel opens one, sizes its surface with
//! it, shows a plan in it every frame, reports what happens to it and what the person does in it,
//! and keeps it through a reload when the application asks; which windows an application has,
//! what they hold, and when they close are the application's, in Luau.
//!
//! # Keeping windows
//!
//! A window opened with a key ([`WindowDesc::key`]) belongs to the window system, not to the
//! handles to it: when the code that opened it is replaced, it stays open, still drawing its last
//! plan, and the new code opening the same key gets it back, size and place and all. An
//! application restarting runs its load inside [`reclaim`], which closes the kept windows the new
//! code didn't open again once it has loaded, and none if it failed to.
//!
//! # The event loop
//!
//! winit allows one event loop per process, on the thread that made it. Jess makes it when the
//! first window opens and pumps it, never blocking, from whoever drives the frames: an
//! application's host does it before every frame ([`pump`]) and draws every window after it
//! ([`present`]); a script with no host calls `jess.gpu.pump()`. The loop never runs a script and
//! never waits on one, and the host stays the one loop of the application, windowed or not.
//!
//! # Showing a plan
//!
//! A window shows a plan ([`SharedPlan`]) whose graph imports the window's image as one of its
//! targets. The presenter, a thread of its own, draws it when something is new: a commit of the
//! plan's device changed something, or the window was shown it or resized. It takes the surface's
//! next image, runs the plan into it with the draw sets as the last commit left them, and presents
//! it. Nothing on that path enters Luau, and a static scene draws nothing at all. A resized window
//! resizes the plan with it, for every holder of the plan.
//!
//! # Input
//!
//! What a person does in a window reaches the application two ways, for two kinds of code.
//!
//! Its keys, pointer buttons, pointer, and wheel reach the host's input service through
//! [`WindowInput`], a [`Backend`] that stamps them with the host's clock, as devices of the window
//! they happened in: each window has a keyboard and a pointer of its own, which connect at its first
//! input and disconnect when it closes. A binding to a control on any device, which is what a game
//! binds, sees every window; one to a device sees one. A window's pointer is where the pointer is
//! in that window, and nowhere once it leaves. Keys are named by position, as every jess backend
//! names them.
//!
//! The same input, and the text it types, also arrives in order among the window's own events
//! ([`Window::events`]): keys with their repeats, the text a key or an input method typed, an input
//! method's composition in progress, the pointer entering, moving, and leaving, its buttons, the
//! wheel, and the modifiers. That is what a text field, an editor, or anything else that is about
//! one window reads. An input method composes only for a window that asked for text
//! ([`Window::text_input`]).
//!
//! # Holding the pointer
//!
//! A window shows the pointer and lets it go where it likes until it is asked otherwise
//! ([`Window::set_cursor`]): to hide it, or to capture it, which hides it and keeps it in the
//! window, held still where the window system can hold it and kept inside the window's edges
//! where it can only do that. A captured pointer has no place worth reporting, so what the mouse
//! does arrives as its own motion ([`WindowEvent::PointerDelta`]), which no edge of any screen
//! stops. A window that loses the keyboard lets the pointer go and says so
//! ([`WindowEvent::Cursor`]): the person went elsewhere, and takes the pointer with them.

#![warn(missing_docs)]

mod presenter;

use std::cell::RefCell;
use std::fmt;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{
    DeviceEvent, DeviceId as RawDeviceId, ElementState, Ime, MouseButton, MouseScrollDelta, WindowEvent as RawEvent,
};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::monitor::MonitorHandle;
use winit::platform::pump_events::EventLoopExtPumpEvents;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{CursorGrabMode, Fullscreen as RawFullscreen, Window as RawWindow, WindowAttributes, WindowId};

use crate::gpu::{Buffer, DrawSets, Gpu, GpuError, PresentMode, SharedPlan, Surface, Texture};
use crate::input::{
    Backend, BackendError, Control, DeviceDescriptor, DeviceId, DeviceIdentity, EventSender, Key, PointerAxis,
    PointerButton, Timestamp,
};
use crate::render::{Extent, ResourceOrigin, TargetDesc, TextureFormat};
use presenter::{Incoming, Shared};

/// Why a window couldn't open or draw.
#[derive(Debug)]
pub enum WindowError {
    /// The machine has no window system jess can reach, or the event loop belongs to another
    /// thread.
    System(String),
    /// The GPU refused the window's surface, or a frame of it.
    Gpu(GpuError),
    /// A plan that can't be shown in the window.
    Invalid(String),
}

impl fmt::Display for WindowError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WindowError::System(message) | WindowError::Invalid(message) => formatter.write_str(message),
            WindowError::Gpu(problem) => problem.fmt(formatter),
        }
    }
}

impl std::error::Error for WindowError {}

impl From<GpuError> for WindowError {
    fn from(problem: GpuError) -> Self {
        WindowError::Gpu(problem)
    }
}

/// What a window opens as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowDesc {
    /// Its title.
    pub title: String,
    /// Its inner width, in physical pixels.
    pub width: u32,
    /// Its inner height, in physical pixels.
    pub height: u32,
    /// Whether the person can resize it.
    pub resizable: bool,
    /// When a presented image reaches the screen.
    pub present: PresentMode,
    /// The format its surface draws in, or `None` for the first plain 8-bit one it offers.
    pub format: Option<TextureFormat>,
    /// Whether the person asking it to close closes it, or only says so in its events, for the
    /// application to decide.
    pub closes: bool,
    /// What the application calls it, if it keeps it: a window with a key stays open when every
    /// handle to it drops, still showing what it showed, and opening the key again hands it back
    /// instead of opening another. That is how a window outlives the generation of code that
    /// opened it: see [`reclaim`].
    pub key: Option<String>,
    /// Whether it opens over a whole display, and how.
    pub fullscreen: Fullscreen,
    /// Whether it asks to open maximized: a window among windows, as large as the window system
    /// lets one be.
    ///
    /// A request made once, as the window opens, and not a state it keeps: the window system may
    /// decline (one may not maximize a window that isn't [`resizable`](Self::resizable)), and the
    /// person may restore it to [`width`](Self::width) by [`height`](Self::height), which is the
    /// size it asks for otherwise. [`Window::size`] says what it got. Only a
    /// [`Fullscreen::Windowed`] window asks: a fullscreen one asks for its display instead. A key
    /// that hands back a kept window doesn't ask again, so a window reclaimed across generations
    /// keeps the size it has.
    pub maximized: bool,
}

/// How much of a display a window takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Fullscreen {
    /// A window among windows.
    #[default]
    Windowed,
    /// The whole of the display it is on, as a window without edges: the display keeps its mode,
    /// and other windows come and go over it as the window system likes.
    Borderless,
    /// The display itself, in its own mode at its fastest rate, for as long as the window has it.
    Exclusive,
}

impl Fullscreen {
    /// Its name, as `GpuWindow:fullscreen` gives it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Fullscreen::Windowed => "windowed",
            Fullscreen::Borderless => "borderless",
            Fullscreen::Exclusive => "exclusive",
        }
    }
}

/// A display the window system has.
#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    /// What the window system calls it, if it calls it anything.
    pub name: Option<String>,
    /// Its width in physical pixels, in the mode it is in.
    pub width: u32,
    /// Its height in physical pixels.
    pub height: u32,
    /// Where its left edge is among the displays, in physical pixels.
    pub x: i32,
    /// Where its top edge is.
    pub y: i32,
    /// How many physical pixels a logical one is on it.
    pub scale: f64,
    /// How many images a second it shows, where the window system says.
    pub refresh: Option<f64>,
    /// Whether it is the one the window system calls primary, where it calls one that.
    pub primary: bool,
}

impl Monitor {
    fn of(raw: &MonitorHandle, primary: Option<&MonitorHandle>) -> Monitor {
        let (size, position) = (raw.size(), raw.position());
        Monitor {
            name: raw.name(),
            width: size.width,
            height: size.height,
            x: position.x,
            y: position.y,
            scale: raw.scale_factor(),
            refresh: raw.refresh_rate_millihertz().map(|millihertz| f64::from(millihertz) / 1000.0),
            primary: primary == Some(raw),
        }
    }
}

/// The display `raw` is on taken whole in its own mode at its fastest rate, where the window
/// system gives a display to a window at all: Wayland doesn't, and winit says nothing when asked.
fn exclusive(raw: &RawWindow) -> Option<RawFullscreen> {
    if matches!(
        raw.window_handle().map(|handle| handle.as_raw()),
        Ok(RawWindowHandle::Wayland(_))
    ) {
        return None;
    }
    // Taking a display on macOS changes its mode through calls winit asserts on, and lists
    // modes through one that panics on encodings it doesn't know: borderless is what a Mac
    // application wants anyway.
    if cfg!(target_os = "macos") {
        return None;
    }
    let monitor = raw.current_monitor()?;
    let size = monitor.size();
    let modes: Vec<_> = monitor.video_modes().collect();
    let chosen = fastest(
        (size.width, size.height),
        modes.iter().map(|mode| {
            let size = mode.size();
            ((size.width, size.height), mode.refresh_rate_millihertz(), mode.bit_depth())
        }),
    )?;
    modes.into_iter().nth(chosen).map(RawFullscreen::Exclusive)
}

/// Which of a display's `modes` (each a size, a rate in millihertz, and bits a pixel) shows
/// `size` fastest, the deepest of those that tie.
fn fastest(size: (u32, u32), modes: impl Iterator<Item = ((u32, u32), u32, u16)>) -> Option<usize> {
    modes
        .enumerate()
        .filter(|(_, (offered, ..))| *offered == size)
        .max_by_key(|(_, (_, rate, depth))| (*rate, *depth))
        .map(|(index, _)| index)
}

/// What happened to a window, in the order it happened, for whoever drives it to read.
#[derive(Clone, Debug, PartialEq)]
pub enum WindowEvent {
    /// Its inner size changed, to this many physical pixels; the plan it shows resized with it.
    Resized(Extent),
    /// The display it is on has this many physical pixels to a logical one now.
    ScaleChanged(f64),
    /// It gained or lost the keyboard.
    Focused(bool),
    /// The person asked it to close: with [`WindowDesc::closes`], it did.
    CloseRequested,
    /// The window system closed it, or a close request did.
    Closed,
    /// A key was pressed, held (`repeat`), or released while it had the keyboard.
    Key {
        /// The key, by position.
        key: Key,
        /// Pressed or held, rather than released.
        pressed: bool,
        /// Held: the system's repeat of a key still down.
        repeat: bool,
    },
    /// Text was typed into it, by a key or by an input method finishing a composition. Control
    /// characters (backspace, return, escape) are keys, not text.
    Text(String),
    /// An input method's composition in progress, shown where the text goes until it is typed or
    /// abandoned; empty when there is none any more.
    Preedit {
        /// The composition so far.
        text: String,
        /// The byte range of `text` the input method's cursor selects, if it shows one; empty
        /// where it is a caret.
        cursor: Option<(usize, usize)>,
    },
    /// An input method started or stopped composing for it.
    InputMethod(bool),
    /// The pointer came over it.
    PointerEntered,
    /// The pointer moved over it, to this position in physical pixels from its top left.
    PointerMoved {
        /// Pixels from the left.
        x: f64,
        /// Pixels from the top.
        y: f64,
    },
    /// The pointer left it.
    PointerLeft,
    /// The mouse moved while the window had the pointer captured: its own motion since the last
    /// such event, unaccelerated where the window system offers that, in no particular unit.
    PointerDelta {
        /// Motion to the right.
        dx: f64,
        /// Motion down.
        dy: f64,
    },
    /// How it holds the pointer changed without its being asked: it lost the keyboard, or the
    /// code that captured the pointer was replaced, and the pointer was let go.
    Cursor(Cursor),
    /// A pointer button was pressed or released over it.
    PointerButton {
        /// The button.
        button: PointerButton,
        /// Pressed, rather than released.
        pressed: bool,
    },
    /// The wheel turned over it, in lines: up and right are positive.
    Wheel {
        /// Lines to the right.
        x: f32,
        /// Lines up.
        y: f32,
    },
    /// The modifier keys held changed.
    Modifiers(Modifiers),
}

/// How a window holds the pointer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Cursor {
    /// Shown, and free to leave.
    #[default]
    Normal,
    /// Hidden while it is over the window, and free to leave.
    Hidden,
    /// Captured: hidden, and held where it was.
    Locked,
    /// Captured where the window system holds no pointer still: hidden, and kept inside the
    /// window.
    Confined,
}

impl Cursor {
    /// Its name, as `GpuWindow:cursor` gives it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Cursor::Normal => "normal",
            Cursor::Hidden => "hidden",
            Cursor::Locked => "locked",
            Cursor::Confined => "confined",
        }
    }

    /// Whether the window has the pointer captured, one way or the other.
    #[must_use]
    pub fn is_captured(self) -> bool {
        matches!(self, Cursor::Locked | Cursor::Confined)
    }
}

/// What a window is asked to do with the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CursorRequest {
    /// Show it and let it go.
    Normal,
    /// Hide it over the window.
    Hidden,
    /// Capture it: [`Cursor::Locked`] where the window system can, [`Cursor::Confined`] where it
    /// can only do that.
    Captured,
}

/// What holding the pointer asks of a window: winit's window, or a test's.
trait Pointer {
    fn grab(&self, mode: CursorGrabMode) -> Result<(), String>;
    fn show(&self, visible: bool);
    fn place(&self, x: f64, y: f64);
}

impl Pointer for RawWindow {
    fn grab(&self, mode: CursorGrabMode) -> Result<(), String> {
        self.set_cursor_grab(mode).map_err(|problem| match problem {
            // winit's own text for this names the line of its source that failed.
            winit::error::ExternalError::Os(problem) => {
                let text = problem.to_string();
                text.split_once(": ").map_or(text.as_str(), |(_, reason)| reason).to_owned()
            }
            other => other.to_string(),
        })
    }

    fn show(&self, visible: bool) {
        self.set_cursor_visible(visible);
    }

    fn place(&self, x: f64, y: f64) {
        // Not every window system places a pointer (Wayland places only a locked one): where it
        // can't, the pointer stays where it ended up.
        drop(self.set_cursor_position(PhysicalPosition::new(x, y)));
    }
}

/// Has `pointer`, held as `held`, do what `wanted` asks; how it is held afterwards. A confined
/// pointer wandered while it was hidden, so letting it go puts it back at `home`, where it was
/// captured.
fn hold(
    pointer: &impl Pointer,
    held: Cursor,
    wanted: CursorRequest,
    home: Option<(f64, f64)>,
) -> Result<Cursor, WindowError> {
    if wanted == CursorRequest::Captured {
        if held.is_captured() {
            return Ok(held);
        }
        let captured = match pointer.grab(CursorGrabMode::Locked) {
            Ok(()) => Cursor::Locked,
            Err(locking) => match pointer.grab(CursorGrabMode::Confined) {
                Ok(()) => Cursor::Confined,
                Err(confining) => {
                    return Err(WindowError::System(format!(
                        "the window system captured no pointer: it holds none still ({locking}) and keeps none \
                         inside a window ({confining})"
                    )));
                }
            },
        };
        pointer.show(false);
        return Ok(captured);
    }
    if held.is_captured() {
        // Letting go of a pointer is never refused where capturing it wasn't.
        drop(pointer.grab(CursorGrabMode::None));
        if let (Cursor::Confined, Some((x, y))) = (held, home) {
            pointer.place(x, y);
        }
    }
    pointer.show(wanted == CursorRequest::Normal);
    Ok(if wanted == CursorRequest::Normal {
        Cursor::Normal
    } else {
        Cursor::Hidden
    })
}

/// Which modifier keys are held, on either side.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[allow(clippy::struct_excessive_bools)] // four keys, each held or not
pub struct Modifiers {
    /// Shift.
    pub shift: bool,
    /// Control.
    pub control: bool,
    /// Alt, Option on a Mac.
    pub alt: bool,
    /// The logo key: Windows, Command, Super.
    pub meta: bool,
}

/// Where in a window text goes, in physical pixels from its top left: an input method shows its
/// composition and candidates beside it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextArea {
    /// Pixels from the left.
    pub x: u32,
    /// Pixels from the top.
    pub y: u32,
    /// Its width.
    pub width: u32,
    /// Its height.
    pub height: u32,
}

/// The most events a window keeps for whoever hasn't read them: the oldest go first.
const EVENTS: usize = 256;

/// The named event an application's host posts when a window has news: what happened to it
/// waits in [`Window::events`], for a handler of this event to read.
pub const NEWS: &str = "jess.window";

impl Default for WindowDesc {
    fn default() -> Self {
        WindowDesc {
            title: "jess".to_owned(),
            width: 800,
            height: 600,
            resizable: true,
            present: PresentMode::Vsync,
            format: None,
            closes: true,
            key: None,
            fullscreen: Fullscreen::Windowed,
            maximized: false,
        }
    }
}

/// A resource a shown plan imports besides the window's image, held while it is shown.
#[derive(Clone, Debug)]
pub enum Imported {
    /// A texture, for an imported target.
    Texture(String, Arc<Texture>),
    /// A buffer, for an imported buffer.
    Buffer(String, Arc<Buffer>),
}

/// What a window draws every frame: a plan, the draw sets its draw passes choose from, the
/// target its image is, and the rest of what it imports.
#[derive(Debug)]
pub struct Showing {
    /// The plan, resized with the window: whoever else holds it holds the plan the window draws.
    pub plan: Arc<SharedPlan>,
    /// The draw sets.
    pub sets: Arc<DrawSets>,
    /// The imported target the window's image is.
    pub target: String,
    /// Everything else it imports.
    pub imports: Vec<Imported>,
    /// The window it is shown in, once it is.
    window: Option<u64>,
}

impl Showing {
    /// What a window shows: `plan`, drawing `sets`, its image as the plan's imported target
    /// `target`, with `imports` for the rest of what the plan imports.
    #[must_use]
    pub fn new(plan: Arc<SharedPlan>, sets: Arc<DrawSets>, target: String, imports: Vec<Imported>) -> Showing {
        Showing {
            plan,
            sets,
            target,
            imports,
            window: None,
        }
    }
}

impl Drop for Showing {
    /// The plan is free to be shown elsewhere once no window shows it.
    fn drop(&mut self) {
        if let Some(window) = self.window {
            self.plan.release(window);
        }
    }
}

/// One window's state, shared by its handle and the event loop; what it draws with is the
/// presenter's too.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is its own fact about the window, not a mode"
)]
struct State {
    raw: Option<Arc<RawWindow>>,
    shared: Arc<Shared>,
    title: String,
    size: Extent,
    scale: f64,
    /// What happened to it since the last read, oldest first.
    events: Vec<WindowEvent>,
    /// Whether [`news`] reported the events since they were last read.
    announced: bool,
    closes: bool,
    key: Option<String>,
    /// The present mode asked for, which a surface made again is made in.
    present: PresentMode,
    /// Whether its surface offers a present mode that doesn't wait for the display.
    offers_immediate: bool,
    /// The format its surface draws in, `None` once it is closed.
    format: Option<TextureFormat>,
    /// Whether it asked to pace the application's frames.
    paces: bool,
    /// When it opened among the process's windows: the first open one paces when none asks to.
    opened: u64,
    /// How long a refresh of the display it is on is, where the window system says.
    refresh: Option<Refresh>,
    /// How it holds the pointer.
    cursor: Cursor,
    /// Where the pointer last was in it, while it is over it.
    pointer: Option<(f64, f64)>,
    /// Where the pointer was when it was captured, which a confined one goes back to.
    home: Option<(f64, f64)>,
    /// How it was held before it was captured, shown or hidden, which it is again when the
    /// window lets it go by itself.
    before: CursorRequest,
}

impl Drop for State {
    /// The surface goes here, on the window's thread, never on the presenter's: it holds the
    /// window, which macOS lets go only on the thread that made it.
    fn drop(&mut self) {
        close(self);
    }
}

impl State {
    fn happened(&mut self, event: WindowEvent) {
        happen(&mut self.events, event);
    }

    /// Asks the window system again how fast the display it is on is: it may be on another.
    fn measure_refresh(&mut self) {
        if let Some(raw) = &self.raw {
            self.refresh = refresh_of(raw);
        }
    }

    /// The pointer moved over it to `place`, or left it.
    fn pointed(&mut self, place: Option<(f64, f64)>) {
        self.pointer = place;
        self.happened(match place {
            Some((x, y)) => WindowEvent::PointerMoved { x, y },
            None => WindowEvent::PointerLeft,
        });
    }

    /// Lets a captured pointer go, saying so in its events: nobody asked it to.
    fn let_go(&mut self) {
        if self.cursor.is_captured() {
            self.release(self.before);
        }
    }

    /// Has the pointer, however it is held, shown or hidden as `wanted` says, saying so in its
    /// events if that changes anything: nobody asked it to.
    fn release(&mut self, wanted: CursorRequest) {
        let held = self.cursor;
        self.cursor = if wanted == CursorRequest::Hidden {
            Cursor::Hidden
        } else {
            Cursor::Normal
        };
        self.before = CursorRequest::Normal;
        if self.cursor == held {
            return;
        }
        if let Some(raw) = &self.raw {
            // Showing and hiding a pointer, and letting one go, are never refused.
            drop(hold(&**raw, held, wanted, self.home));
        }
        self.home = None;
        self.happened(WindowEvent::Cursor(self.cursor));
    }
}

/// How long a refresh of a window's display is, and whether the window system said so of the
/// display the window is on or it is a guess from the displays there are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refresh {
    /// The refresh's length.
    pub duration: Duration,
    /// Whether it is the refresh of the display the window is on, not a guess.
    pub confirmed: bool,
}

/// How long a refresh of the display `raw` is on is, where the window system says: nothing for a
/// rate outside 1 to 1000 a second, which is no display's.
fn refresh_of(raw: &RawWindow) -> Option<Refresh> {
    let duration = |millihertz: u32| {
        (1_000..=1_000_000)
            .contains(&millihertz)
            .then(|| Duration::from_secs(1000) / millihertz)
    };
    if let Some(duration) = raw
        .current_monitor()
        .and_then(|monitor| monitor.refresh_rate_millihertz())
        .and_then(duration)
    {
        return Some(Refresh {
            duration,
            confirmed: true,
        });
    }
    // A window not yet mapped (Wayland's, until its first frame) is on no display yet: the
    // primary display, or the fastest, is the guess until it is.
    let guess = raw
        .primary_monitor()
        .and_then(|monitor| monitor.refresh_rate_millihertz())
        .or_else(|| {
            raw.available_monitors()
                .filter_map(|monitor| monitor.refresh_rate_millihertz())
                .max()
        })
        .and_then(duration)?;
    Some(Refresh {
        duration: guess,
        confirmed: false,
    })
}

/// Adds `event` to a window's `events`, the oldest going when there are [`EVENTS`].
fn happen(events: &mut Vec<WindowEvent>, event: WindowEvent) {
    // Where the pointer is now is all a move says: a run of them is the last one.
    if matches!(event, WindowEvent::PointerMoved { .. })
        && let Some(last @ WindowEvent::PointerMoved { .. }) = events.last_mut()
    {
        *last = event;
        return;
    }
    // How far the mouse went is all a run of its motion says: the sum.
    if let WindowEvent::PointerDelta { dx, dy } = event
        && let Some(WindowEvent::PointerDelta { dx: x, dy: y }) = events.last_mut()
    {
        *x += dx;
        *y += dy;
        return;
    }
    if events.len() == EVENTS {
        events.remove(0);
    }
    events.push(event);
}

/// A window on the screen. Dropping every handle to it closes it.
#[derive(Clone)]
pub struct Window {
    id: WindowId,
    state: Rc<RefCell<State>>,
}

impl fmt::Debug for Window {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state.borrow();
        formatter
            .debug_struct("Window")
            .field("title", &state.title)
            .field("size", &state.size)
            .field("open", &state.raw.is_some())
            .finish_non_exhaustive()
    }
}

/// The event loop and the windows it serves.
struct System {
    event_loop: EventLoop<()>,
    windows: Vec<(WindowId, Weak<RefCell<State>>)>,
    /// The windows opened with a key, held open for whoever opens the key next.
    kept: Vec<Kept>,
}

/// A window opened with a key, and whether code opened the key since the last [`reclaim`] began.
struct Kept {
    key: String,
    window: Window,
    claimed: bool,
}

thread_local! {
    static SYSTEM: RefCell<Option<System>> = const { RefCell::new(None) };
}

/// Whether the event loop has been made, on any thread: winit allows it once per process.
static MADE: AtomicBool = AtomicBool::new(false);

/// What winit calls back with, for one pump.
struct Handler<'a> {
    windows: &'a [(WindowId, Weak<RefCell<State>>)],
    /// A window to open at the first callback that can, and what opening it gave.
    opening: Option<WindowAttributes>,
    opened: Option<Result<Arc<RawWindow>, String>>,
    /// The displays, listed at the first callback that can if they are asked for.
    listing: bool,
    listed: Option<Vec<Monitor>>,
}

impl Handler<'_> {
    fn open_pending(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(attributes) = self.opening.take() {
            self.opened = Some(
                event_loop
                    .create_window(attributes)
                    .map(Arc::new)
                    .map_err(|problem| problem.to_string()),
            );
        }
        if std::mem::take(&mut self.listing) {
            let primary = event_loop.primary_monitor();
            self.listed = Some(
                event_loop
                    .available_monitors()
                    .map(|monitor| Monitor::of(&monitor, primary.as_ref()))
                    .collect(),
            );
        }
    }

    fn state(&self, id: WindowId) -> Option<Rc<RefCell<State>>> {
        self.windows
            .iter()
            .find(|(known, _)| *known == id)
            .and_then(|(_, state)| state.upgrade())
    }
}

impl ApplicationHandler for Handler<'_> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.open_pending(event_loop);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.open_pending(event_loop);
    }

    fn window_event(&mut self, _event_loop: &ActiveEventLoop, id: WindowId, event: RawEvent) {
        let Some(state) = self.state(id) else {
            return;
        };
        let number = u64::from(id);
        match event {
            RawEvent::Resized(size) => resized(&mut state.borrow_mut(), size),
            RawEvent::Moved(_) => state.borrow_mut().measure_refresh(),
            RawEvent::ScaleFactorChanged { scale_factor, .. } => {
                let mut state = state.borrow_mut();
                state.scale = scale_factor;
                state.happened(WindowEvent::ScaleChanged(scale_factor));
            }
            RawEvent::CloseRequested => {
                let mut state = state.borrow_mut();
                state.happened(WindowEvent::CloseRequested);
                if state.closes {
                    close(&mut state);
                    state.happened(WindowEvent::Closed);
                }
            }
            RawEvent::Destroyed => {
                let mut state = state.borrow_mut();
                if state.raw.is_some() {
                    close(&mut state);
                    state.happened(WindowEvent::Closed);
                }
            }
            RawEvent::Focused(focused) => {
                let mut state = state.borrow_mut();
                state.happened(WindowEvent::Focused(focused));
                if !focused {
                    state.let_go();
                }
                queue(Raw::Focus(number, focused));
            }
            RawEvent::KeyboardInput { event, .. } => {
                let pressed = event.state == ElementState::Pressed;
                let mut state = state.borrow_mut();
                if let PhysicalKey::Code(code) = event.physical_key
                    && let Some(key) = key(code)
                {
                    state.happened(WindowEvent::Key {
                        key,
                        pressed,
                        repeat: event.repeat,
                    });
                    if !event.repeat {
                        queue(Raw::Key(number, key, pressed));
                    }
                }
                if pressed && let Some(text) = event.text.as_deref().and_then(typed) {
                    state.happened(WindowEvent::Text(text));
                }
            }
            RawEvent::Ime(ime) => state.borrow_mut().happened(composed(ime)),
            RawEvent::ModifiersChanged(modifiers) => {
                let held = modifiers.state();
                state.borrow_mut().happened(WindowEvent::Modifiers(Modifiers {
                    shift: held.shift_key(),
                    control: held.control_key(),
                    alt: held.alt_key(),
                    meta: held.super_key(),
                }));
            }
            RawEvent::MouseInput {
                state: pressed, button, ..
            } => {
                if let Some(button) = pointer_button(button) {
                    let pressed = pressed == ElementState::Pressed;
                    state.borrow_mut().happened(WindowEvent::PointerButton { button, pressed });
                    queue(Raw::Button(number, button, pressed));
                }
            }
            RawEvent::CursorEntered { .. } => state.borrow_mut().happened(WindowEvent::PointerEntered),
            RawEvent::CursorMoved { position, .. } => {
                // A confined pointer still moves, under the mouse's own motion: its place says
                // nothing while it is captured, and would crowd out what does.
                let mut state = state.borrow_mut();
                if !state.cursor.is_captured() {
                    state.pointed(Some((position.x, position.y)));
                }
                drop(state);
                // Positions are pixels: a window wider than f32 counts exactly is no window.
                #[allow(clippy::cast_possible_truncation)]
                queue(Raw::Position(number, position.x as f32, position.y as f32));
            }
            RawEvent::CursorLeft { .. } => {
                state.borrow_mut().pointed(None);
                queue(Raw::Left(number));
            }
            RawEvent::MouseWheel { delta, .. } => {
                let (x, y) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x, y),
                    // A line is about 20 pixels on every desktop jess draws on.
                    #[allow(clippy::cast_possible_truncation)]
                    MouseScrollDelta::PixelDelta(pixels) => ((pixels.x / 20.0) as f32, (pixels.y / 20.0) as f32),
                };
                state.borrow_mut().happened(WindowEvent::Wheel { x, y });
                queue(Raw::Wheel(number, x, y));
            }
            _ => {}
        }
    }

    fn device_event(&mut self, _event_loop: &ActiveEventLoop, _device: RawDeviceId, event: DeviceEvent) {
        if let DeviceEvent::MouseMotion { delta: (x, y) } = event {
            // Motion is pixels since the last event: small numbers.
            #[allow(clippy::cast_possible_truncation)]
            queue(Raw::Motion(x as f32, y as f32));
            // The mouse belongs to no window; its motion is news to the one that captured it.
            for state in self.windows.iter().filter_map(|(_, state)| state.upgrade()) {
                let mut state = state.borrow_mut();
                if state.cursor.is_captured() {
                    state.happened(WindowEvent::PointerDelta { dx: x, dy: y });
                }
            }
        }
    }
}

/// `state` at its new `size`: its surface, and the plan it shows, sized again.
fn resized(state: &mut State, size: PhysicalSize<u32>) {
    // Going fullscreen or back resizes it, and may change the display's mode.
    state.measure_refresh();
    let size = Extent {
        width: size.width.max(1),
        height: size.height.max(1),
    };
    if size == state.size {
        return;
    }
    state.size = size;
    state.happened(WindowEvent::Resized(size));
    // Its presenter sizes the surface and the plan before it next draws: the screen may be held
    // for a refresh while it waits for an image, and the event loop doesn't wait on that.
    state.shared.ask_size(size);
}

fn close(state: &mut State) {
    if let Some(raw) = &state.raw {
        queue(Raw::Closed(u64::from(raw.id())));
        // What holds a pointer is the process's on some window systems, not the window's, and
        // would outlive it.
        drop(hold(&**raw, state.cursor, CursorRequest::Normal, state.home));
    }
    state.cursor = Cursor::Normal;
    state.before = CursorRequest::Normal;
    state.home = None;
    state.shared.arrive(Incoming::Hide);
    {
        // The surface goes before the window it was made from.
        let mut screen = state.shared.screen();
        screen.showing = None;
        screen.surface = None;
    }
    state.shared.retire();
    state.format = None;
    state.raw = None;
}

/// What the window system is asked to open for `desc`. A fullscreen is asked for once the window
/// is open, so a fullscreen window asks for no maximized window first.
fn attributes(desc: &WindowDesc) -> WindowAttributes {
    WindowAttributes::default()
        .with_title(desc.title.clone())
        .with_inner_size(PhysicalSize::new(desc.width.max(1), desc.height.max(1)))
        .with_resizable(desc.resizable)
        .with_maximized(desc.maximized && desc.fullscreen == Fullscreen::Windowed)
}

/// Opens a window on `gpu` as `desc` describes, making the event loop on this thread if it is the
/// first.
///
/// # Errors
///
/// No window system (no display), an event loop another thread made, a window the system
/// refuses to open, or a surface the device can't present to.
pub fn open(gpu: &Arc<Gpu>, desc: &WindowDesc) -> Result<Window, WindowError> {
    SYSTEM.with_borrow_mut(|system| {
        if system.is_none() {
            *system = Some(System::new()?);
        }
        let Some(system) = system else {
            unreachable!("made above");
        };
        if let Some(key) = &desc.key
            && let Some(window) = system.claim(gpu, key, &desc.title)?
        {
            return Ok(window);
        }
        let mut handler = Handler {
            windows: &system.windows,
            opening: Some(attributes(desc)),
            opened: None,
            listing: false,
            listed: None,
        };
        // The first pump of a loop resumes it, which opens the window; later ones open it before
        // they wait. Either way one pump does it, and a few more only cover a slow compositor.
        for _ in 0..8 {
            system.event_loop.pump_app_events(Some(Duration::ZERO), &mut handler);
            if handler.opened.is_some() {
                break;
            }
        }
        let raw = handler
            .opened
            .take()
            .ok_or_else(|| WindowError::System("the window system never opened the window".to_owned()))?
            .map_err(|problem| WindowError::System(format!("the window system refused the window: {problem}")))?;
        let size = raw.inner_size();
        let refresh = refresh_of(&raw);
        let surface = gpu.surface(Arc::clone(&raw), size.width, size.height, desc.format, desc.present)?;
        let id = raw.id();
        let offers_immediate = !surface.waits_for(PresentMode::Immediate);
        let format = Some(surface.format());
        let shared = Arc::new(Shared::new(
            Some(surface),
            Arc::clone(gpu),
            waits(desc.present, offers_immediate),
        ));
        presenter::serve(&shared);
        let state = Rc::new(RefCell::new(State {
            scale: raw.scale_factor(),
            raw: Some(raw),
            shared,
            title: desc.title.clone(),
            size: Extent {
                width: size.width.max(1),
                height: size.height.max(1),
            },
            events: Vec::new(),
            announced: false,
            closes: desc.closes,
            key: desc.key.clone(),
            present: desc.present,
            offers_immediate,
            format,
            paces: false,
            opened: OPENED.fetch_add(1, Ordering::Relaxed),
            refresh,
            cursor: Cursor::Normal,
            pointer: None,
            home: None,
            before: CursorRequest::Normal,
        }));
        system.windows.push((id, Rc::downgrade(&state)));
        let window = Window { id, state };
        if desc.fullscreen != Fullscreen::Windowed {
            let _ = window.set_fullscreen(desc.fullscreen);
        }
        if let Some(key) = &desc.key {
            system.kept.push(Kept {
                key: key.clone(),
                window: window.clone(),
                claimed: true,
            });
        }
        Ok(window)
    })
}

/// Runs `load`, then closes every kept window it didn't open again.
///
/// `load` is the next generation of an application's code loading: a window the new code still
/// wants keeps its place, its size, and what it was showing until the new code shows something
/// else.
///
/// A load that fails closes nothing: the windows keep showing the last code that worked, for
/// the next load to take back.
///
/// The code that captured or hid a pointer is the code being replaced, so every kept window
/// shows its pointer and lets it go first: nothing is left holding it if the new code fails to
/// load, and code that loads hides or captures it again when it wants to.
///
/// # Errors
///
/// What `load` returns.
pub fn reclaim<T, E>(load: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    SYSTEM.with_borrow_mut(|system| {
        for kept in system.iter_mut().flat_map(|system| &mut system.kept) {
            kept.claimed = false;
            kept.window.state.borrow_mut().release(CursorRequest::Normal);
        }
    });
    let loaded = load();
    if loaded.is_ok() {
        SYSTEM.with_borrow_mut(|system| {
            if let Some(system) = system {
                system.kept.retain(|kept| {
                    if kept.claimed {
                        return true;
                    }
                    close(&mut kept.window.state.borrow_mut());
                    false
                });
            }
        });
    }
    loaded
}

/// The keys of the open windows kept by one, in the order they opened.
#[must_use]
pub fn kept() -> Vec<String> {
    SYSTEM.with_borrow(|system| {
        system
            .iter()
            .flat_map(|system| &system.kept)
            .filter(|kept| kept.window.is_open())
            .map(|kept| kept.key.clone())
            .collect()
    })
}

/// Closes every window kept by a key, as an application that stops does.
pub fn release() {
    SYSTEM.with_borrow_mut(|system| {
        for kept in system.iter_mut().flat_map(|system| system.kept.drain(..)) {
            close(&mut kept.window.state.borrow_mut());
        }
    });
}

/// What `make` makes, if `claimed` says nothing was made before: the first success claims it, and a
/// failure leaves it for the next try. What winit allows once per process is tried this way, so a
/// first try without a display doesn't stop a later one.
fn once<T>(claimed: &AtomicBool, make: impl FnOnce() -> Result<T, WindowError>) -> Result<T, WindowError> {
    if claimed.swap(true, Ordering::AcqRel) {
        return Err(WindowError::System(
            "windows belong to the thread that opened the first one".to_owned(),
        ));
    }
    let made_now = make();
    if made_now.is_err() {
        claimed.store(false, Ordering::Release);
    }
    made_now
}

/// Puts what `new` makes in `slot` in place of what is there, which goes first: a window has one
/// surface at a time. If `new` fails, `slot` gets what `old` makes again, or nothing if that fails
/// too, and the error is `new`'s.
fn replace<T, E>(
    slot: &mut Option<T>,
    new: impl FnOnce() -> Result<T, E>,
    old: impl FnOnce() -> Result<T, E>,
) -> Result<(), E> {
    *slot = None;
    match new() {
        Ok(made) => {
            *slot = Some(made);
            Ok(())
        }
        Err(problem) => {
            *slot = old().ok();
            Err(problem)
        }
    }
}

impl System {
    fn new() -> Result<System, WindowError> {
        once(&MADE, System::build)
    }

    fn build() -> Result<System, WindowError> {
        // macOS has one thread a window system may run on, and winit panics on any other.
        #[cfg(target_os = "macos")]
        if std::thread::current().name() != Some("main") {
            return Err(WindowError::System(
                "on macOS, windows open on the process's main thread".to_owned(),
            ));
        }
        let mut builder = EventLoop::builder();
        // Tests and workers aren't the main thread; on the desktops that allow it, neither need
        // the first window's thread be.
        #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
        winit::platform::x11::EventLoopBuilderExtX11::with_any_thread(&mut builder, true);
        #[cfg(target_os = "windows")]
        winit::platform::windows::EventLoopBuilderExtWindows::with_any_thread(&mut builder, true);
        let event_loop = builder
            .build()
            .map_err(|problem| WindowError::System(format!("no window system: {problem}")))?;
        Ok(System {
            event_loop,
            windows: Vec::new(),
            kept: Vec::new(),
        })
    }

    /// The open window kept by `key`, claimed for `gpu`, its title made `title`; `None` when
    /// there is none, after forgetting one that closed.
    ///
    /// Claimed for another device than its own, its surface is made again on that one and it
    /// stops showing the plan it showed, which was the other device's. If the new device can't
    /// present to it, it keeps its device, its surface (made again there), and what it showed.
    fn claim(&mut self, gpu: &Arc<Gpu>, key: &str, title: &str) -> Result<Option<Window>, WindowError> {
        let Some(position) = self.kept.iter().position(|kept| kept.key == key) else {
            return Ok(None);
        };
        let kept = &mut self.kept[position];
        let mut state = kept.window.state.borrow_mut();
        let Some(raw) = state.raw.clone() else {
            drop(state);
            self.kept.remove(position);
            return Ok(None);
        };
        let shared = Arc::clone(&state.shared);
        let mut screen = shared.screen();
        let before = shared.device();
        if !Arc::ptr_eq(&before, gpu) {
            let format = screen.surface.as_ref().map(Surface::format);
            let (width, height, present) = (state.size.width, state.size.height, state.present);
            let replaced = replace(
                &mut screen.surface,
                || gpu.surface(raw.clone(), width, height, format, present),
                || before.surface(raw.clone(), width, height, format, present),
            );
            // Either way the surface is new and has drawn nothing yet.
            screen.stale = true;
            replaced?;
            shared.migrate(&mut screen, Arc::clone(gpu));
            if let Some(surface) = &screen.surface {
                state.offers_immediate = !surface.waits_for(PresentMode::Immediate);
                // Made in the mode asked for, as far as the new device's surface offers it.
                shared.set_applied(surface.vsync());
                shared.ask_present(state.present, waits(state.present, state.offers_immediate));
            }
            screen.showing = None;
            shared.arrive(Incoming::Hide);
        }
        drop(screen);
        if state.title != title {
            raw.set_title(title);
            title.clone_into(&mut state.title);
        }
        drop(state);
        kept.claimed = true;
        Ok(Some(kept.window.clone()))
    }
}

/// Handles everything the window system reported since the last pump, without waiting: sizes,
/// closes, and input. Nothing happens on a thread that never opened a window.
pub fn pump() {
    SYSTEM.with_borrow_mut(|system| {
        let Some(system) = system else {
            return;
        };
        system.windows.retain(|(_, state)| state.strong_count() > 0);
        let mut handler = Handler {
            windows: &system.windows,
            opening: None,
            opened: None,
            listing: false,
            listed: None,
        };
        system.event_loop.pump_app_events(Some(Duration::ZERO), &mut handler);
    });
}

/// The displays the window system has, making the event loop on this thread if nothing has yet.
///
/// # Errors
///
/// No window system, or an event loop another thread made.
pub fn monitors() -> Result<Vec<Monitor>, WindowError> {
    SYSTEM.with_borrow_mut(|system| {
        if system.is_none() {
            *system = Some(System::new()?);
        }
        let Some(system) = system else {
            unreachable!("made above");
        };
        let mut handler = Handler {
            windows: &system.windows,
            opening: None,
            opened: None,
            listing: true,
            listed: None,
        };
        // As a window opens: one pump does it, and a few more cover a slow compositor.
        for _ in 0..8 {
            system.event_loop.pump_app_events(Some(Duration::ZERO), &mut handler);
            if handler.listed.is_some() {
                break;
            }
        }
        handler
            .listed
            .ok_or_else(|| WindowError::System("the window system never listed its displays".to_owned()))
    })
}

/// Ends a frame for the windows, without waiting for them to draw it.
///
/// It commits what changed on each window's device and has the presenter draw whatever is
/// new, each window on the presenter's thread, at the display's pace.
///
/// # Errors
///
/// Each window whose drawing or resizing failed since the last call, or whose device refused a
/// change, by title, and why; the others drew.
pub fn present() -> Result<(), Vec<(String, WindowError)>> {
    let mut failures = Vec::new();
    let mut devices: Vec<(String, Arc<Gpu>)> = Vec::new();
    for state in open_states() {
        let state = state.borrow();
        let (problem, device) = presenter::ending(&state.shared);
        if let Some(problem) = problem {
            failures.push((state.title.clone(), problem));
        }
        if !devices.iter().any(|(_, gpu)| Arc::ptr_eq(gpu, &device)) {
            devices.push((state.title.clone(), device));
        }
    }
    // What the frame changed, all of it, before the presenter draws it.
    for (title, gpu) in devices {
        if let Err(problem) = gpu.commit() {
            failures.push((title, problem.into()));
        }
    }
    presenter::wake();
    if failures.is_empty() { Ok(()) } else { Err(failures) }
}

/// Waits, up to `timeout`, until the presenter has drawn everything there is to draw in every
/// window: what a script that drives its own frames waits on to go at the display's pace.
pub fn wait_presented(timeout: Duration) {
    let shared: Vec<Arc<Shared>> = open_states().iter().map(|state| Arc::clone(&state.borrow().shared)).collect();
    presenter::wait(&shared, timeout);
}

/// The window that paces an application's frames under display pacing.
///
/// It is the open window that asked to ([`Window::set_paces`]), or else the first of this
/// thread's open windows to open. Only it is waited on; no other window's display, or its failing to draw, holds frames up.
#[derive(Clone)]
pub struct Pacer {
    shared: Arc<Shared>,
    refresh: Option<Refresh>,
}

impl fmt::Debug for Pacer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pacer")
            .field("refresh", &self.refresh)
            .field("waits", &self.waits())
            .finish_non_exhaustive()
    }
}

impl Pacer {
    /// How long a refresh of its display is, where the window system says, and whether that is
    /// its display's or a guess.
    #[must_use]
    pub fn refresh(&self) -> Option<Refresh> {
        self.refresh
    }

    /// Whether its presenting waits for its display now: the mode its surface is configured in,
    /// not the one asked for and not yet applied.
    #[must_use]
    pub fn waits(&self) -> bool {
        self.shared.applied()
    }

    /// The commit of its device a frame ending now submitted to it: what
    /// [`Pacer::wait_presented`] waits to see drawn.
    #[must_use]
    pub fn submitted(&self) -> u64 {
        self.shared.device().commits()
    }

    /// How many frames it has presented.
    #[must_use]
    pub fn frames(&self) -> u64 {
        self.shared.frames()
    }

    /// Whether it has something to draw that it hasn't presented. Never waits: a window its
    /// presenter holds is drawing, so it has.
    #[must_use]
    pub fn pending(&self) -> bool {
        !self.shared.settled()
    }

    /// Waits until it has presented a frame that drew `commit` or a later commit, or `deadline`
    /// passes: whether it did. Waits on nothing but it.
    #[must_use]
    pub fn wait_presented(&self, commit: u64, deadline: Instant) -> bool {
        self.shared.wait_presented(commit, deadline)
    }
}

/// The window that paces frames now, if one is open: see [`Pacer`].
#[must_use]
pub fn pacer() -> Option<Pacer> {
    let states = open_states();
    let chosen = states
        .iter()
        .find(|state| state.borrow().paces)
        .or_else(|| states.iter().min_by_key(|state| state.borrow().opened))?;
    let state = chosen.borrow();
    Some(Pacer {
        shared: Arc::clone(&state.shared),
        // Asked again until it is confirmed: a window is on a display only once it is mapped.
        refresh: match state.refresh {
            Some(refresh) if refresh.confirmed => Some(refresh),
            unconfirmed => state.raw.as_deref().and_then(refresh_of).or(unconfirmed),
        },
    })
}

/// Whether presenting in `mode` waits for the display, on a surface that does or doesn't offer a
/// mode that doesn't.
fn waits(mode: PresentMode, offers_immediate: bool) -> bool {
    mode == PresentMode::Vsync || !offers_immediate
}

/// How many windows have opened in the process, which orders them.
static OPENED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The windows with events nobody has read or heard of yet, by title and key, each once until
/// its events are read: what an application's host posts as [`NEWS`].
#[must_use]
pub fn news() -> Vec<(String, Option<String>)> {
    let states: Vec<Rc<RefCell<State>>> = SYSTEM.with_borrow(|system| {
        system
            .iter()
            .flat_map(|system| &system.windows)
            .filter_map(|(_, state)| state.upgrade())
            .collect()
    });
    let mut news = Vec::new();
    for state in states {
        let mut state = state.borrow_mut();
        if state.events.is_empty() || state.announced {
            continue;
        }
        state.announced = true;
        news.push((state.title.clone(), state.key.clone()));
    }
    news
}

/// Every window this thread has open, oldest first: what a host looks over, what a test counts.
#[must_use]
pub fn windows() -> Vec<Window> {
    SYSTEM.with_borrow(|system| {
        system
            .iter()
            .flat_map(|system| &system.windows)
            .filter_map(|(id, state)| state.upgrade().map(|state| Window { id: *id, state }))
            .filter(Window::is_open)
            .collect()
    })
}

/// The windows this thread has open.
fn open_states() -> Vec<Rc<RefCell<State>>> {
    SYSTEM.with_borrow(|system| {
        system
            .iter()
            .flat_map(|system| &system.windows)
            .filter_map(|(_, state)| state.upgrade())
            .filter(|state| state.borrow().raw.is_some())
            .collect()
    })
}

impl Window {
    /// Its title.
    #[must_use]
    pub fn title(&self) -> String {
        self.state.borrow().title.clone()
    }

    /// Its inner size in physical pixels, what its surface and the plan it shows are sized to.
    #[must_use]
    pub fn size(&self) -> Extent {
        self.state.borrow().size
    }

    /// How many physical pixels a logical one is on the display it is on.
    #[must_use]
    pub fn scale(&self) -> f64 {
        self.state.borrow().scale
    }

    /// The format its images are in, which the target a shown plan imports it as must have;
    /// `None` once it is closed.
    #[must_use]
    pub fn format(&self) -> Option<TextureFormat> {
        self.state.borrow().format
    }

    /// How many frames it presented: one for each commit, show, and resize there was something
    /// new to draw for, so a scene nothing changes adds none.
    #[must_use]
    pub fn frames(&self) -> u64 {
        self.state.borrow().shared.frames()
    }

    /// Asks the window system for an inner size of `width` by `height` physical pixels. It may
    /// give another, or none (a tiled window, say); whatever it gives arrives as a
    /// [`WindowEvent::Resized`], and the shown plan is resized with it.
    pub fn request_size(&self, width: u32, height: u32) {
        let raw = self.state.borrow().raw.clone();
        let Some(raw) = raw else {
            return;
        };
        if let Some(given) = raw.request_inner_size(PhysicalSize::new(width.max(1), height.max(1))) {
            resized(&mut self.state.borrow_mut(), given);
        }
    }

    /// The key it is kept by, if it was opened with one.
    #[must_use]
    pub fn key(&self) -> Option<String> {
        self.state.borrow().key.clone()
    }

    /// What happened to it since the last call, oldest first: at most the last 256 of it.
    #[must_use]
    pub fn events(&self) -> Vec<WindowEvent> {
        let mut state = self.state.borrow_mut();
        state.announced = false;
        std::mem::take(&mut state.events)
    }

    /// Whether it is open: neither closed by the person nor by [`Window::close`].
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.state.borrow().raw.is_some()
    }

    /// Draws `showing` in it from now on, its plan resized to the window, in place of whatever
    /// it showed.
    ///
    /// # Errors
    ///
    /// A closed window, or a plan whose graph has no imported target called `showing.target` of
    /// the window's format.
    pub fn show(&self, showing: Showing) -> Result<(), WindowError> {
        let showing = self.prepared(showing)?;
        let state = self.state.borrow();
        state.shared.arrive(Incoming::Show(Box::new(showing)));
        state.shared.wake();
        Ok(())
    }

    /// Draws `showing` in it from its device's next commit on, as [`Window::show`] does, with the
    /// rest of what that commit changes: checked now.
    ///
    /// # Errors
    ///
    /// As [`Window::show`], or no room before the next commit.
    pub fn show_later(&self, showing: Showing) -> Result<(), WindowError> {
        let showing = self.prepared(showing)?;
        let state = self.state.borrow();
        let shared = Arc::clone(&state.shared);
        let gpu = shared.device();
        gpu.defer(0, move |_| {
            shared.arrive(Incoming::Show(Box::new(showing)));
            Ok(())
        })?;
        Ok(())
    }

    /// Stops drawing what it shows from its device's next commit on.
    ///
    /// # Errors
    ///
    /// No room before the next commit.
    pub fn hide_later(&self) -> Result<(), WindowError> {
        let shared = Arc::clone(&self.state.borrow().shared);
        let gpu = shared.device();
        gpu.defer(0, move |_| {
            shared.arrive(Incoming::Hide);
            Ok(())
        })?;
        Ok(())
    }

    /// `showing`, checked against the window, resized to it, and marked shown in it.
    fn prepared(&self, mut showing: Showing) -> Result<Showing, WindowError> {
        let state = self.state.borrow();
        let Some(format) = state.format else {
            return Err(WindowError::Invalid(format!("the window {} is closed", state.title)));
        };
        let gpu = state.shared.device();
        let plan = showing.plan.get();
        let graph = plan.graph();
        let declared = graph
            .resource_id(&showing.target)
            .map(|id| &graph.resources()[id.index()])
            .filter(|resource| resource.origin == ResourceOrigin::Imported);
        let Some(resource) = declared else {
            return Err(WindowError::Invalid(format!(
                "the plan imports no target called {}, which the window's image would be",
                showing.target
            )));
        };
        if !matches!(resource.target(), Some(target) if target == TargetDesc::new(format, target.size)) {
            return Err(WindowError::Invalid(format!(
                "the plan's {} isn't a {format} target of one level, one layer, and one sample, which the window's image is",
                showing.target
            )));
        }
        showing.plan.show_in(u64::from(self.id))?;
        showing.window = Some(u64::from(self.id));
        if plan.viewport() != state.size {
            showing.plan.set(plan.resized(&gpu, state.size)?);
        }
        Ok(showing)
    }

    /// Stops drawing what it shows; it keeps its last image.
    pub fn hide(&self) {
        let state = self.state.borrow();
        state.shared.arrive(Incoming::Hide);
        state.shared.wake();
    }

    /// Closes it.
    pub fn close(&self) {
        close(&mut self.state.borrow_mut());
    }

    /// The id the window system knows it by.
    #[must_use]
    pub fn id(&self) -> WindowId {
        self.id
    }

    /// Its number, which no other window of the process has: its input devices are
    /// `window:<number>:keyboard` and `window:<number>:pointer`, and their backend is
    /// `window:<number>`.
    #[must_use]
    pub fn number(&self) -> u64 {
        u64::from(self.id)
    }

    /// Whether presenting to it waits for its display: its present mode in effect, which is
    /// what was asked for as far as its surface offers it.
    #[must_use]
    pub fn vsync(&self) -> bool {
        self.state.borrow().shared.waits()
    }

    /// Asks for presenting to it to wait for its display, or not, from its next drawing on;
    /// whether it will. A surface that offers no mode that doesn't wait waits whatever is asked,
    /// and says so. Its surface is configured again by its presenter, before it takes its next
    /// image, not while one is taken; a surface made again (lost, or moved to another device) is
    /// made in the mode asked for.
    #[must_use]
    pub fn set_vsync(&self, vsync: bool) -> bool {
        let mut state = self.state.borrow_mut();
        let present = if vsync { PresentMode::Vsync } else { PresentMode::Immediate };
        let waits = waits(present, state.offers_immediate);
        state.present = present;
        if state.raw.is_some() {
            state.shared.ask_present(present, waits);
        }
        waits
    }

    /// Its vsync three ways: what was asked for, what the surface's modes make of that, and what
    /// its surface is configured for now, which lags the other two until its presenter has applied
    /// a change before its next image.
    #[must_use]
    pub fn vsync_state(&self) -> (bool, bool, bool) {
        let state = self.state.borrow();
        (
            state.present == PresentMode::Vsync,
            state.shared.waits(),
            state.shared.applied(),
        )
    }

    /// Whether it asked to pace the application's frames under display pacing ([`pacer`]).
    #[must_use]
    pub fn paces(&self) -> bool {
        self.state.borrow().paces
    }

    /// Asks for it to pace the application's frames, or stops asking. One window at a time asks:
    /// asking takes it from any other of this thread's windows.
    pub fn set_paces(&self, paces: bool) {
        if paces {
            for state in open_states() {
                if let Ok(mut state) = state.try_borrow_mut() {
                    state.paces = false;
                }
            }
        }
        self.state.borrow_mut().paces = paces;
    }

    /// How much of a display it takes now, as the window system has it: `Windowed` once it is
    /// closed.
    #[must_use]
    pub fn fullscreen(&self) -> Fullscreen {
        match self.state.borrow().raw.as_ref().and_then(|raw| raw.fullscreen()) {
            None => Fullscreen::Windowed,
            Some(RawFullscreen::Borderless(_)) => Fullscreen::Borderless,
            Some(RawFullscreen::Exclusive(_)) => Fullscreen::Exclusive,
        }
    }

    /// Asks the window system to give it the whole display it is on, or to make it a window
    /// again; what was asked of it, which for `Exclusive` is `Borderless` where the window system
    /// gives no window a display of its own (Wayland) or the display lists no mode. Its new size
    /// arrives as a [`WindowEvent::Resized`] when the window system has done it.
    #[must_use]
    pub fn set_fullscreen(&self, wanted: Fullscreen) -> Fullscreen {
        let Some(raw) = self.state.borrow().raw.clone() else {
            return Fullscreen::Windowed;
        };
        let (asked, mode) = match wanted {
            Fullscreen::Windowed => (wanted, None),
            Fullscreen::Borderless => (wanted, Some(RawFullscreen::Borderless(None))),
            Fullscreen::Exclusive => exclusive(&raw).map_or_else(
                || (Fullscreen::Borderless, Some(RawFullscreen::Borderless(None))),
                |mode| (wanted, Some(mode)),
            ),
        };
        raw.set_fullscreen(mode);
        asked
    }

    /// The display most of it is on, if the window system says: `None` once it is closed.
    #[must_use]
    pub fn monitor(&self) -> Option<Monitor> {
        let raw = self.state.borrow().raw.clone()?;
        let primary = raw.primary_monitor();
        raw.current_monitor().map(|monitor| Monitor::of(&monitor, primary.as_ref()))
    }

    /// How it holds the pointer.
    #[must_use]
    pub fn cursor(&self) -> Cursor {
        self.state.borrow().cursor
    }

    /// Shows the pointer, hides it over the window, or captures it; how the window holds it
    /// afterwards, which for a capture is [`Cursor::Locked`] where the window system holds a
    /// pointer still and [`Cursor::Confined`] where it only keeps one inside a window. While it
    /// is captured the mouse's motion arrives as [`WindowEvent::PointerDelta`], and the window
    /// losing the keyboard lets it go ([`WindowEvent::Cursor`]). A closed window holds nothing.
    ///
    /// # Errors
    ///
    /// A window system that captures no pointer either way: the pointer is left as it was.
    pub fn set_cursor(&self, wanted: CursorRequest) -> Result<Cursor, WindowError> {
        let Some(raw) = self.state.borrow().raw.clone() else {
            return Ok(Cursor::Normal);
        };
        if wanted == CursorRequest::Captured && !self.state.borrow().cursor.is_captured() {
            if !raw.has_focus() {
                return Err(WindowError::Invalid(format!(
                    "the window {} hasn't the keyboard, and would never know to let the pointer go: capture it when \
                     the person clicks in the window",
                    self.state.borrow().title
                )));
            }
            // What holds a pointer is the process's on some window systems: one window has it.
            for other in open_states() {
                if !Rc::ptr_eq(&other, &self.state) {
                    other.borrow_mut().let_go();
                }
            }
        }
        let mut state = self.state.borrow_mut();
        let held = state.cursor;
        let home = if held.is_captured() { state.home } else { state.pointer };
        let cursor = hold(&*raw, held, wanted, home)?;
        if cursor.is_captured() && !held.is_captured() {
            state.before = if held == Cursor::Hidden {
                CursorRequest::Hidden
            } else {
                CursorRequest::Normal
            };
        }
        state.home = cursor.is_captured().then_some(home).flatten();
        state.cursor = cursor;
        Ok(cursor)
    }

    /// Asks for text, or stops: while it is `enabled`, an input method may compose for it, and
    /// what it composes arrives as [`WindowEvent::Preedit`] and [`WindowEvent::Text`]. `area` is
    /// where the text goes, which the input method shows its composition and candidates beside.
    /// Keys type text either way.
    pub fn text_input(&self, enabled: bool, area: Option<TextArea>) {
        let state = self.state.borrow();
        let Some(raw) = &state.raw else {
            return;
        };
        raw.set_ime_allowed(enabled);
        if let Some(area) = area {
            raw.set_ime_cursor_area(
                PhysicalPosition::new(area.x, area.y),
                PhysicalSize::new(area.width, area.height),
            );
        }
    }
}

/// The text a key typed, without the control characters that are keys and not text, if any is
/// left.
fn typed(text: &str) -> Option<String> {
    let text: String = text.chars().filter(|character| !character.is_control()).collect();
    (!text.is_empty()).then_some(text)
}

/// What an input method did, as a window's event.
fn composed(ime: Ime) -> WindowEvent {
    match ime {
        Ime::Enabled => WindowEvent::InputMethod(true),
        Ime::Disabled => WindowEvent::InputMethod(false),
        Ime::Preedit(text, cursor) => WindowEvent::Preedit { text, cursor },
        Ime::Commit(text) => WindowEvent::Text(text),
    }
}

/// What a window reported, before a host's clock stamps it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Raw {
    Key(u64, Key, bool),
    Button(u64, PointerButton, bool),
    Position(u64, f32, f32),
    /// The pointer left the window.
    Left(u64),
    /// Motion of the mouse itself, not of the pointer in any window.
    Motion(f32, f32),
    Wheel(u64, f32, f32),
    Focus(u64, bool),
    Closed(u64),
}

/// The most input kept for a host that hasn't polled: a frame's worth many times over.
const QUEUED: usize = 4096;

/// Input waiting for each [`WindowInput`] that listens, in a queue of its own: every one gets
/// every window's input, and polling one takes nothing from another. Without one, window input
/// is dropped, not kept: what happened while nobody listened never reaches a backend made later.
static QUEUES: Mutex<Queues> = Mutex::new(Queues {
    next: 0,
    listening: Vec::new(),
});

struct Queues {
    /// The number the next backend listens by.
    next: u64,
    /// Each listening backend's number and what it hasn't polled yet.
    listening: Vec<(u64, Vec<Raw>)>,
}

fn queues() -> std::sync::MutexGuard<'static, Queues> {
    QUEUES.lock().unwrap_or_else(PoisonError::into_inner)
}

fn queue(raw: Raw) {
    for (_, raws) in &mut queues().listening {
        if raws.len() < QUEUED {
            raws.push(raw);
        }
    }
}

/// A host's input backend for its windows, polled with any other backend it wraps.
///
/// Each window has a keyboard and a pointer, connected at its first input and disconnected when
/// it closes. The host is focused while any window has the keyboard. Each backend has every
/// window's input from when it is made until it is dropped, in a queue of its own: two hosts each
/// see all of it, polling one takes nothing from the other, and a backend made later starts with
/// nothing, never with what an earlier one left unpolled.
#[derive(Debug)]
pub struct WindowInput {
    inner: Option<Box<dyn Backend>>,
    /// The number its queue is listed by.
    listener: u64,
    /// Each window's keyboard and pointer, by window number.
    devices: Vec<(u64, DeviceId, DeviceId)>,
    /// The windows that have the keyboard.
    focused: Vec<u64>,
    /// Whether the host was last told it is focused.
    focus: bool,
    /// The window the mouse's own motion goes to: the last one focused or touched.
    current: Option<u64>,
}

impl WindowInput {
    /// The backend for windows, polling `inner` (the platform's, say) first.
    #[must_use]
    pub fn new(inner: Option<Box<dyn Backend>>) -> WindowInput {
        let mut queues = queues();
        let listener = queues.next;
        queues.next += 1;
        queues.listening.push((listener, Vec::new()));
        drop(queues);
        WindowInput {
            inner,
            listener,
            devices: Vec::new(),
            focused: Vec::new(),
            focus: true,
            current: None,
        }
    }

    /// The keyboard and pointer of window `number`, connected if this is its first input.
    fn devices(&mut self, sender: &EventSender, number: u64, now: Timestamp) -> (DeviceId, DeviceId) {
        self.current = Some(number);
        if let Some((_, keyboard, pointer)) = self.devices.iter().find(|(known, ..)| *known == number) {
            return (*keyboard, *pointer);
        }
        let connect = |kind: &str, descriptor: DeviceDescriptor| {
            let descriptor = DeviceDescriptor {
                backend: Some(format!("window:{number}")),
                ..descriptor
            };
            sender.connect(&DeviceIdentity::new(format!("window:{number}:{kind}")), descriptor, now)
        };
        let keyboard = connect("keyboard", DeviceDescriptor::keyboard(format!("window {number} keyboard")));
        let pointer = connect("pointer", DeviceDescriptor::pointer(format!("window {number} pointer")));
        self.devices.push((number, keyboard, pointer));
        (keyboard, pointer)
    }
}

impl Drop for WindowInput {
    /// It stops listening, and what it never polled goes with its queue.
    fn drop(&mut self) {
        queues().listening.retain(|(listener, _)| *listener != self.listener);
    }
}

impl Backend for WindowInput {
    fn name(&self) -> &'static str {
        "window"
    }

    fn poll(&mut self, sender: &EventSender, now: Timestamp) -> Result<(), BackendError> {
        if let Some(inner) = &mut self.inner {
            inner.poll(sender, now)?;
        }
        let drained = queues()
            .listening
            .iter_mut()
            .find(|(listener, _)| *listener == self.listener)
            .map(|(_, raws)| std::mem::take(raws))
            .unwrap_or_default();
        let mut refocused = false;
        for raw in drained {
            match raw {
                Raw::Key(number, key, pressed) => {
                    let (keyboard, _) = self.devices(sender, number, now);
                    sender.button(keyboard, Control::Key(key), pressed, now);
                }
                Raw::Button(number, button, pressed) => {
                    let (_, pointer) = self.devices(sender, number, now);
                    sender.button(pointer, Control::PointerButton(button), pressed, now);
                }
                Raw::Position(number, x, y) => {
                    let (_, pointer) = self.devices(sender, number, now);
                    sender.axis(pointer, Control::PointerAxis(PointerAxis::X), x, now);
                    sender.axis(pointer, Control::PointerAxis(PointerAxis::Y), y, now);
                }
                Raw::Left(number) => {
                    // A pointer at no place in this window: a binding to any pointer's position
                    // takes the window the pointer is in, the furthest from zero.
                    if let Some((_, _, pointer)) = self.devices.iter().find(|(known, ..)| *known == number) {
                        sender.axis(*pointer, Control::PointerAxis(PointerAxis::X), 0.0, now);
                        sender.axis(*pointer, Control::PointerAxis(PointerAxis::Y), 0.0, now);
                    }
                }
                Raw::Motion(x, y) => {
                    let Some(number) = self.focused.last().copied().or(self.current) else {
                        continue;
                    };
                    let (_, pointer) = self.devices(sender, number, now);
                    sender.axis(pointer, Control::PointerAxis(PointerAxis::DeltaX), x, now);
                    sender.axis(pointer, Control::PointerAxis(PointerAxis::DeltaY), y, now);
                }
                Raw::Wheel(number, x, y) => {
                    let (_, pointer) = self.devices(sender, number, now);
                    sender.axis(pointer, Control::PointerAxis(PointerAxis::WheelX), x, now);
                    sender.axis(pointer, Control::PointerAxis(PointerAxis::WheelY), y, now);
                }
                Raw::Focus(number, focused) => {
                    refocused = true;
                    self.focused.retain(|known| *known != number);
                    if focused {
                        self.focused.push(number);
                        self.current = Some(number);
                    }
                }
                Raw::Closed(number) => {
                    let had = self.focused.len();
                    self.focused.retain(|known| *known != number);
                    refocused |= self.focused.len() != had;
                    if self.current == Some(number) {
                        self.current = None;
                    }
                    let Some(position) = self.devices.iter().position(|(known, ..)| *known == number) else {
                        continue;
                    };
                    let (_, keyboard, pointer) = self.devices.remove(position);
                    sender.disconnect(keyboard, now);
                    sender.disconnect(pointer, now);
                }
            }
        }
        // One window losing the keyboard to another is no change to the host: it is told only
        // when no window has the keyboard, or one has it again.
        let focus = !self.focused.is_empty();
        if refocused && focus != self.focus {
            self.focus = focus;
            sender.focus(focus, now);
        }
        Ok(())
    }
}

fn pointer_button(button: MouseButton) -> Option<PointerButton> {
    Some(match button {
        MouseButton::Left => PointerButton::Primary,
        MouseButton::Right => PointerButton::Secondary,
        MouseButton::Middle => PointerButton::Middle,
        MouseButton::Back => PointerButton::Back,
        MouseButton::Forward => PointerButton::Forward,
        MouseButton::Other(_) => return None,
    })
}

/// The key at `code`, which winit names by position after the same W3C list jess does.
#[allow(clippy::too_many_lines)] // one arm per key
const fn key(code: KeyCode) -> Option<Key> {
    Some(match code {
        KeyCode::KeyA => Key::KeyA,
        KeyCode::KeyB => Key::KeyB,
        KeyCode::KeyC => Key::KeyC,
        KeyCode::KeyD => Key::KeyD,
        KeyCode::KeyE => Key::KeyE,
        KeyCode::KeyF => Key::KeyF,
        KeyCode::KeyG => Key::KeyG,
        KeyCode::KeyH => Key::KeyH,
        KeyCode::KeyI => Key::KeyI,
        KeyCode::KeyJ => Key::KeyJ,
        KeyCode::KeyK => Key::KeyK,
        KeyCode::KeyL => Key::KeyL,
        KeyCode::KeyM => Key::KeyM,
        KeyCode::KeyN => Key::KeyN,
        KeyCode::KeyO => Key::KeyO,
        KeyCode::KeyP => Key::KeyP,
        KeyCode::KeyQ => Key::KeyQ,
        KeyCode::KeyR => Key::KeyR,
        KeyCode::KeyS => Key::KeyS,
        KeyCode::KeyT => Key::KeyT,
        KeyCode::KeyU => Key::KeyU,
        KeyCode::KeyV => Key::KeyV,
        KeyCode::KeyW => Key::KeyW,
        KeyCode::KeyX => Key::KeyX,
        KeyCode::KeyY => Key::KeyY,
        KeyCode::KeyZ => Key::KeyZ,
        KeyCode::Digit0 => Key::Digit0,
        KeyCode::Digit1 => Key::Digit1,
        KeyCode::Digit2 => Key::Digit2,
        KeyCode::Digit3 => Key::Digit3,
        KeyCode::Digit4 => Key::Digit4,
        KeyCode::Digit5 => Key::Digit5,
        KeyCode::Digit6 => Key::Digit6,
        KeyCode::Digit7 => Key::Digit7,
        KeyCode::Digit8 => Key::Digit8,
        KeyCode::Digit9 => Key::Digit9,
        KeyCode::Minus => Key::Minus,
        KeyCode::Equal => Key::Equal,
        KeyCode::BracketLeft => Key::BracketLeft,
        KeyCode::BracketRight => Key::BracketRight,
        KeyCode::Backslash => Key::Backslash,
        KeyCode::Semicolon => Key::Semicolon,
        KeyCode::Quote => Key::Quote,
        KeyCode::Backquote => Key::Backquote,
        KeyCode::Comma => Key::Comma,
        KeyCode::Period => Key::Period,
        KeyCode::Slash => Key::Slash,
        KeyCode::IntlBackslash => Key::IntlBackslash,
        KeyCode::IntlRo => Key::IntlRo,
        KeyCode::IntlYen => Key::IntlYen,
        KeyCode::Space => Key::Space,
        KeyCode::Enter => Key::Enter,
        KeyCode::Tab => Key::Tab,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Escape => Key::Escape,
        KeyCode::CapsLock => Key::CapsLock,
        KeyCode::ShiftLeft => Key::ShiftLeft,
        KeyCode::ShiftRight => Key::ShiftRight,
        KeyCode::ControlLeft => Key::ControlLeft,
        KeyCode::ControlRight => Key::ControlRight,
        KeyCode::AltLeft => Key::AltLeft,
        KeyCode::AltRight => Key::AltRight,
        KeyCode::SuperLeft => Key::MetaLeft,
        KeyCode::SuperRight => Key::MetaRight,
        KeyCode::ContextMenu => Key::ContextMenu,
        KeyCode::ArrowUp => Key::ArrowUp,
        KeyCode::ArrowDown => Key::ArrowDown,
        KeyCode::ArrowLeft => Key::ArrowLeft,
        KeyCode::ArrowRight => Key::ArrowRight,
        KeyCode::Insert => Key::Insert,
        KeyCode::Delete => Key::Delete,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        KeyCode::F1 => Key::F1,
        KeyCode::F2 => Key::F2,
        KeyCode::F3 => Key::F3,
        KeyCode::F4 => Key::F4,
        KeyCode::F5 => Key::F5,
        KeyCode::F6 => Key::F6,
        KeyCode::F7 => Key::F7,
        KeyCode::F8 => Key::F8,
        KeyCode::F9 => Key::F9,
        KeyCode::F10 => Key::F10,
        KeyCode::F11 => Key::F11,
        KeyCode::F12 => Key::F12,
        KeyCode::F13 => Key::F13,
        KeyCode::F14 => Key::F14,
        KeyCode::F15 => Key::F15,
        KeyCode::F16 => Key::F16,
        KeyCode::F17 => Key::F17,
        KeyCode::F18 => Key::F18,
        KeyCode::F19 => Key::F19,
        KeyCode::F20 => Key::F20,
        KeyCode::F21 => Key::F21,
        KeyCode::F22 => Key::F22,
        KeyCode::F23 => Key::F23,
        KeyCode::F24 => Key::F24,
        KeyCode::PrintScreen => Key::PrintScreen,
        KeyCode::ScrollLock => Key::ScrollLock,
        KeyCode::Pause => Key::Pause,
        KeyCode::NumLock => Key::NumLock,
        KeyCode::Numpad0 => Key::Numpad0,
        KeyCode::Numpad1 => Key::Numpad1,
        KeyCode::Numpad2 => Key::Numpad2,
        KeyCode::Numpad3 => Key::Numpad3,
        KeyCode::Numpad4 => Key::Numpad4,
        KeyCode::Numpad5 => Key::Numpad5,
        KeyCode::Numpad6 => Key::Numpad6,
        KeyCode::Numpad7 => Key::Numpad7,
        KeyCode::Numpad8 => Key::Numpad8,
        KeyCode::Numpad9 => Key::Numpad9,
        KeyCode::NumpadAdd => Key::NumpadAdd,
        KeyCode::NumpadSubtract => Key::NumpadSubtract,
        KeyCode::NumpadMultiply => Key::NumpadMultiply,
        KeyCode::NumpadDivide => Key::NumpadDivide,
        KeyCode::NumpadDecimal => Key::NumpadDecimal,
        KeyCode::NumpadEnter => Key::NumpadEnter,
        KeyCode::NumpadEqual => Key::NumpadEqual,
        KeyCode::NumpadComma => Key::NumpadComma,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a windowed window asks to open maximized, and asking leaves the rest as described:
    /// the size it asks for otherwise, whether it may be resized, its title.
    #[test]
    fn only_a_windowed_window_asks_to_open_maximized() {
        let plain = attributes(&WindowDesc::default());
        assert!(!plain.maximized && plain.resizable && plain.fullscreen.is_none());
        assert_eq!(plain.inner_size, Some(PhysicalSize::new(800, 600).into()));

        for resizable in [true, false] {
            let desc = WindowDesc {
                title: "asks".to_owned(),
                width: 640,
                height: 0,
                resizable,
                maximized: true,
                ..WindowDesc::default()
            };
            let asked = attributes(&desc);
            assert!(asked.maximized, "resizable: {resizable}");
            assert_eq!(asked.resizable, resizable);
            assert_eq!(asked.title, "asks");
            assert_eq!(asked.inner_size, Some(PhysicalSize::new(640, 1).into()));
            assert!(asked.fullscreen.is_none(), "a fullscreen is asked for once it is open");
        }

        for fullscreen in [Fullscreen::Borderless, Fullscreen::Exclusive] {
            let desc = WindowDesc {
                fullscreen,
                maximized: true,
                ..WindowDesc::default()
            };
            assert!(!attributes(&desc).maximized, "{fullscreen:?} wins");
        }
        let windowed = WindowDesc {
            fullscreen: Fullscreen::Windowed,
            maximized: false,
            ..WindowDesc::default()
        };
        assert!(!attributes(&windowed).maximized);
    }

    #[test]
    fn a_window_system_that_failed_to_start_can_be_started_again() {
        let made = AtomicBool::new(false);
        let failed = once(&made, || Err::<(), _>(WindowError::System("no display".to_owned())));
        assert!(failed.is_err_and(|problem| problem.to_string() == "no display"));
        assert!(!made.load(Ordering::Acquire), "a failed start claims nothing");

        assert!(once(&made, || Ok(())).is_ok());
        let again = once(&made, || Ok(()));
        assert!(again.is_err_and(|problem| problem.to_string().contains("the thread that opened the first one")));
    }

    /// It opens a real window, so it runs only where `JESS_WINDOW_TESTS` is set, on a desktop.
    #[test]
    fn a_lost_surface_is_made_again_on_its_window() {
        if std::env::var_os("JESS_WINDOW_TESTS").is_none() {
            eprintln!("SKIPPED a_lost_surface_is_made_again_on_its_window: set JESS_WINDOW_TESTS on a desktop");
            return;
        }
        let gpu = Arc::new(Gpu::for_windows().expect("a device"));
        let window = open(&gpu, &WindowDesc::default()).expect("a window");
        let state = window.state.borrow();
        let mut screen = state.shared.screen();
        let surface = screen.surface.as_mut().expect("a surface");
        surface.lose();
        assert!(
            surface.frame(&gpu).expect("made again").is_none(),
            "the frame it was lost in has no image"
        );
        let mut frame = None;
        for _ in 0..50 {
            frame = surface.frame(&gpu).expect("a surface made again");
            if frame.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let frame = frame.expect("an image from the surface made again");
        assert_eq!((frame.texture().desc().width, frame.texture().desc().height), surface.size());
        drop(frame);
        drop(screen);
        drop(state);
        window.close();
        vsync_changes_on_an_open_window_and_survives_a_lost_surface(&gpu);
    }

    /// A window's vsync changes while it is open, without making it or its surface again: its
    /// presenter configures the surface before its next image, the window says what is in effect
    /// (all a surface that offers only waiting can say is that it waits), and a surface lost and
    /// made again is made in the mode asked for. Part of `a_lost_surface_is_made_again_on_its_window`,
    /// on the thread its windows are on.
    fn vsync_changes_on_an_open_window_and_survives_a_lost_surface(gpu: &Arc<Gpu>) {
        let gpu = Arc::clone(gpu);
        let window = open(&gpu, &WindowDesc::default()).expect("a window");
        assert!(window.vsync(), "a window waits on its display by default");
        let id = window.number();
        let effective = window.set_vsync(false);
        assert_eq!(window.vsync(), effective);
        let shared = Arc::clone(&window.state.borrow().shared);
        presenter::wait(std::slice::from_ref(&shared), Duration::from_secs(30));
        assert_eq!(window.vsync_state(), (false, effective, effective), "applied once settled");
        {
            let mut screen = shared.screen();
            let surface = screen.surface.as_mut().expect("the same surface");
            assert_eq!(surface.vsync(), effective, "the surface presents as the window says");
            surface.lose();
            assert!(surface.frame(&gpu).expect("made again").is_none());
            assert_eq!(surface.vsync(), effective, "made again in the mode asked for");
            drop(screen);
        }
        assert!(window.set_vsync(true));
        presenter::wait(std::slice::from_ref(&shared), Duration::from_secs(30));
        assert!(shared.screen().surface.as_ref().expect("a surface").vsync());
        assert_eq!(window.number(), id, "the window was never made again");
        assert!(pacer().is_some_and(|pacer| pacer.waits()), "it paces, being the only window");
        // A second window paces only when it asks to, and holds nothing up while it can't draw.
        let second = open(&gpu, &WindowDesc::default()).expect("a second window");
        let paced_by =
            |window: &Window| pacer().is_some_and(|pacer| Arc::ptr_eq(&pacer.shared, &window.state.borrow().shared));
        assert!(paced_by(&window), "the first window to open paces");
        second.set_paces(true);
        assert!(paced_by(&second) && !window.paces());
        let effective = second.set_vsync(false);
        let second_shared = Arc::clone(&second.state.borrow().shared);
        presenter::wait(std::slice::from_ref(&second_shared), Duration::from_secs(30));
        assert_eq!(
            second.vsync_state(),
            (false, effective, effective),
            "asked, resolved, applied"
        );
        assert_eq!(
            pacer().map(|pacer| pacer.waits()),
            Some(effective),
            "display pacing goes by the pacing window's own vsync, as applied"
        );
        second.close();
        assert!(paced_by(&window), "with the one that asked closed, the first paces again");
        window.close();
    }

    /// Something only one of may exist at a time, as a window's surface.
    struct Only(Rc<std::cell::Cell<u32>>, &'static str);

    impl Only {
        fn make(live: &Rc<std::cell::Cell<u32>>, name: &'static str) -> Result<Only, String> {
            if live.get() > 0 {
                return Err(format!("{name} made while another lives"));
            }
            live.set(live.get() + 1);
            Ok(Only(Rc::clone(live), name))
        }
    }

    impl Drop for Only {
        fn drop(&mut self) {
            self.0.set(self.0.get() - 1);
        }
    }

    #[test]
    fn a_replacement_that_fails_puts_the_old_one_back() {
        let live = Rc::new(std::cell::Cell::new(0));
        let mut slot = Some(Only::make(&live, "old").unwrap());

        let failed = replace(
            &mut slot,
            || Err("the new device can't present".to_owned()),
            || Only::make(&live, "old"),
        );
        assert_eq!(failed, Err("the new device can't present".to_owned()));
        assert_eq!(slot.as_ref().map(|only| only.1), Some("old"));
        assert_eq!(live.get(), 1);

        replace(&mut slot, || Only::make(&live, "new"), || Only::make(&live, "old")).unwrap();
        assert_eq!(
            slot.as_ref().map(|only| only.1),
            Some("new"),
            "the old one went before the new was made"
        );
        assert_eq!(live.get(), 1);

        let lost = replace(
            &mut slot,
            || Err("refused".to_owned()),
            || Err::<Only, _>("gone too".to_owned()),
        );
        assert_eq!(lost, Err("refused".to_owned()), "the new one's failure is the one reported");
        assert!(slot.is_none());
    }

    #[test]
    fn keys_are_named_by_position() {
        assert_eq!(key(KeyCode::KeyW), Some(Key::KeyW));
        assert_eq!(key(KeyCode::SuperLeft), Some(Key::MetaLeft));
        assert_eq!(key(KeyCode::NumpadEnter), Some(Key::NumpadEnter));
        assert_eq!(key(KeyCode::MediaPlayPause), None, "media keys aren't jess keys");
    }

    /// The window input queue is the process's: its tests take turns.
    static INPUT: Mutex<()> = Mutex::new(());

    #[test]
    fn a_new_input_backend_gets_nothing_an_old_one_left() {
        let _turn = INPUT.lock().unwrap_or_else(PoisonError::into_inner);
        let input = crate::input::InputQueue::new();
        let mut events = Vec::new();

        queue(Raw::Key(1, Key::KeyA, true));
        let backend = WindowInput::new(None);
        queue(Raw::Key(1, Key::KeyB, true));
        drop(backend);
        queue(Raw::Key(1, Key::KeyC, true));

        let mut backend = WindowInput::new(None);
        queue(Raw::Key(1, Key::KeyD, true));
        backend.poll(&input.sender(), Timestamp::ZERO).unwrap();
        input.drain(&mut events);
        let keys: Vec<Key> = events
            .iter()
            .filter_map(|event| match event.kind {
                crate::input::InputEventKind::Button {
                    control: Control::Key(key),
                    ..
                } => Some(key),
                _ => None,
            })
            .collect();
        assert_eq!(
            keys,
            [Key::KeyD],
            "nothing from before the first backend, while none listened, or left by one dropped"
        );
    }

    #[test]
    fn every_input_backend_gets_every_window_input_on_its_own() {
        let _turn = INPUT.lock().unwrap_or_else(PoisonError::into_inner);
        let keys = |backend: &mut WindowInput| -> Vec<Key> {
            let input = crate::input::InputQueue::new();
            let mut events = Vec::new();
            backend.poll(&input.sender(), Timestamp::ZERO).unwrap();
            input.drain(&mut events);
            events
                .iter()
                .filter_map(|event| match event.kind {
                    crate::input::InputEventKind::Button {
                        control: Control::Key(key),
                        ..
                    } => Some(key),
                    _ => None,
                })
                .collect()
        };
        let mut first = WindowInput::new(None);
        let mut second = WindowInput::new(None);
        queue(Raw::Key(1, Key::KeyA, true));
        queue(Raw::Key(2, Key::KeyB, true));

        assert_eq!(keys(&mut first), [Key::KeyA, Key::KeyB]);
        assert_eq!(
            keys(&mut second),
            [Key::KeyA, Key::KeyB],
            "the first polling took nothing from it"
        );
        assert_eq!(keys(&mut first), [], "each takes its own once");

        drop(first);
        queue(Raw::Key(1, Key::KeyC, true));
        assert_eq!(keys(&mut second), [Key::KeyC], "one going stops nothing for the other");
    }

    #[test]
    fn each_window_has_its_own_keyboard_and_pointer() {
        use crate::input::InputEventKind as Kind;

        let _turn = INPUT.lock().unwrap_or_else(PoisonError::into_inner);
        let mut backend = WindowInput::new(None);
        let input = crate::input::InputQueue::new();
        let now = Timestamp::ZERO + Duration::from_millis(16);
        for raw in [
            Raw::Focus(1, true),
            Raw::Key(1, Key::KeyW, true),
            Raw::Position(1, 10.0, 20.0),
            Raw::Position(2, 5.0, 6.0),
            Raw::Motion(3.0, -2.0),
            Raw::Focus(1, false),
            Raw::Focus(2, true),
            Raw::Left(1),
            Raw::Closed(1),
        ] {
            queue(raw);
        }
        backend.poll(&input.sender(), now).unwrap();
        let mut events = Vec::new();
        input.drain(&mut events);
        assert!(
            events.iter().all(|event| event.timestamp == now),
            "stamped at the host's clock"
        );
        let connected: Vec<(DeviceId, String, Option<String>)> = events
            .iter()
            .filter_map(|event| match &event.kind {
                Kind::Connected { device, descriptor } => {
                    Some((*device, descriptor.name.clone(), descriptor.backend.clone()))
                }
                _ => None,
            })
            .collect();
        let names: Vec<&str> = connected.iter().map(|(_, name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            [
                "window 1 keyboard",
                "window 1 pointer",
                "window 2 keyboard",
                "window 2 pointer"
            ]
        );
        assert_eq!(connected[3].2.as_deref(), Some("window:2"));
        let (keyboard, pointer, other) = (connected[0].0, connected[1].0, connected[3].0);

        let axes = |device: DeviceId, axis: PointerAxis| -> Vec<f32> {
            events
                .iter()
                .filter_map(|event| match event.kind {
                    Kind::Axis {
                        device: on,
                        control,
                        value,
                    } if on == device && control == Control::PointerAxis(axis) => Some(value),
                    _ => None,
                })
                .collect()
        };
        assert!(events.iter().any(|event| matches!(
            event.kind,
            Kind::Button { device, control: Control::Key(Key::KeyW), pressed: true } if device == keyboard
        )));
        assert_eq!(
            axes(pointer, PointerAxis::X),
            [10.0, 0.0],
            "where it was, then nowhere once it left"
        );
        assert_eq!(
            axes(other, PointerAxis::X),
            [5.0],
            "each window's pointer is where it is in that window"
        );
        assert_eq!(
            axes(pointer, PointerAxis::DeltaY),
            [-2.0],
            "the mouse moves the focused window's pointer"
        );
        let disconnected: Vec<DeviceId> = events
            .iter()
            .filter_map(|event| match event.kind {
                Kind::Disconnected { device } => Some(device),
                _ => None,
            })
            .collect();
        assert_eq!(disconnected, [keyboard, pointer], "a closed window's devices go with it");
        assert!(
            !events.iter().any(|event| matches!(event.kind, Kind::Focus { .. })),
            "the keyboard moving from one window to another is no change to the host"
        );

        queue(Raw::Closed(3));
        queue(Raw::Focus(2, false));
        backend.poll(&input.sender(), now).unwrap();
        events.clear();
        input.drain(&mut events);
        let kinds: Vec<&Kind> = events.iter().map(|event| &event.kind).collect();
        assert!(
            matches!(kinds.as_slice(), [Kind::Focus { focused: false }]),
            "no window has the keyboard: {kinds:?}"
        );
    }

    #[test]
    fn text_is_what_a_key_or_an_input_method_typed() {
        assert_eq!(typed("é"), Some("é".to_owned()));
        assert_eq!(typed("\u{8}"), None, "backspace is a key");
        assert_eq!(typed("\r"), None);
        assert_eq!(composed(Ime::Commit("日本".to_owned())), WindowEvent::Text("日本".to_owned()));
        assert_eq!(
            composed(Ime::Preedit("にほ".to_owned(), Some((3, 6)))),
            WindowEvent::Preedit {
                text: "にほ".to_owned(),
                cursor: Some((3, 6))
            }
        );
        assert_eq!(composed(Ime::Enabled), WindowEvent::InputMethod(true));
    }

    /// A window system that holds a pointer still, keeps one inside a window, or neither, and
    /// what it was asked to do.
    struct Fake {
        locks: bool,
        confines: bool,
        asked: RefCell<Vec<String>>,
    }

    impl Fake {
        fn new(locks: bool, confines: bool) -> Fake {
            Fake {
                locks,
                confines,
                asked: RefCell::default(),
            }
        }

        fn asked(&self) -> Vec<String> {
            std::mem::take(&mut self.asked.borrow_mut())
        }
    }

    impl Pointer for Fake {
        fn grab(&self, mode: CursorGrabMode) -> Result<(), String> {
            let supported = match mode {
                CursorGrabMode::None => true,
                CursorGrabMode::Locked => self.locks,
                CursorGrabMode::Confined => self.confines,
            };
            if !supported {
                return Err(format!("no {mode:?}"));
            }
            self.asked.borrow_mut().push(format!("grab {mode:?}"));
            Ok(())
        }

        fn show(&self, visible: bool) {
            self.asked.borrow_mut().push(format!("show {visible}"));
        }

        fn place(&self, x: f64, y: f64) {
            self.asked.borrow_mut().push(format!("place {x} {y}"));
        }
    }

    #[test]
    fn a_captured_pointer_is_locked_where_it_can_be_and_confined_where_it_cannot() {
        let home = Some((3.0, 4.0));
        let locking = Fake::new(true, true);
        let held = hold(&locking, Cursor::Normal, CursorRequest::Captured, home).unwrap();
        assert_eq!(held, Cursor::Locked);
        assert_eq!(locking.asked(), ["grab Locked", "show false"]);
        assert_eq!(hold(&locking, held, CursorRequest::Captured, home).unwrap(), Cursor::Locked);
        assert!(locking.asked().is_empty(), "a captured pointer is captured once");
        assert_eq!(hold(&locking, held, CursorRequest::Normal, home).unwrap(), Cursor::Normal);
        assert_eq!(
            locking.asked(),
            ["grab None", "show true"],
            "a locked pointer never left where it was"
        );

        let confining = Fake::new(false, true);
        let held = hold(&confining, Cursor::Hidden, CursorRequest::Captured, home).unwrap();
        assert_eq!(held, Cursor::Confined);
        assert_eq!(confining.asked(), ["grab Confined", "show false"]);
        assert_eq!(hold(&confining, held, CursorRequest::Hidden, home).unwrap(), Cursor::Hidden);
        assert_eq!(
            confining.asked(),
            ["grab None", "place 3 4", "show false"],
            "a confined pointer goes back where it was captured, and stays hidden if asked"
        );

        let neither = Fake::new(false, false);
        let refused = hold(&neither, Cursor::Normal, CursorRequest::Captured, home).unwrap_err();
        assert_eq!(
            refused.to_string(),
            "the window system captured no pointer: it holds none still (no Locked) and keeps none inside a window \
             (no Confined)"
        );
        assert!(neither.asked().is_empty(), "a refused capture leaves the pointer as it was");
        assert_eq!(
            hold(&neither, Cursor::Normal, CursorRequest::Hidden, None).unwrap(),
            Cursor::Hidden
        );
        assert_eq!(neither.asked(), ["show false"]);
    }

    #[test]
    fn a_display_taken_whole_shows_its_own_size_fastest_and_deepest() {
        let (full, half) = ((1920, 1080), (960, 540));
        let modes = [
            (half, 240_000, 32),
            (full, 60_000, 32),
            (full, 120_000, 32),
            (full, 120_000, 16),
            (full, 120_000, 8),
            (full, 59_940, 32),
        ];
        assert_eq!(fastest(full, modes.into_iter()), Some(2));
        assert_eq!(fastest(full, modes.into_iter().rev()), Some(3), "whatever order they come in");
        assert_eq!(
            fastest((1280, 720), modes.into_iter()),
            None,
            "a display in a mode it doesn't list"
        );
    }

    #[test]
    fn a_run_of_mouse_motion_is_its_sum() {
        let moved = |dx: f64, dy: f64| WindowEvent::PointerDelta { dx, dy };
        let mut events = Vec::new();
        happen(&mut events, moved(1.0, -2.0));
        happen(&mut events, moved(0.5, 0.5));
        happen(&mut events, WindowEvent::Cursor(Cursor::Normal));
        happen(&mut events, moved(4.0, 0.0));
        assert_eq!(
            events,
            [moved(1.5, -1.5), WindowEvent::Cursor(Cursor::Normal), moved(4.0, 0.0)]
        );
    }

    #[test]
    fn a_run_of_pointer_moves_keeps_the_last() {
        let moved = |x: f64| WindowEvent::PointerMoved { x, y: 0.0 };
        let mut events = vec![moved(1.0)];
        happen(&mut events, moved(2.0));
        happen(&mut events, WindowEvent::PointerLeft);
        happen(&mut events, moved(3.0));
        assert_eq!(events, [moved(2.0), WindowEvent::PointerLeft, moved(3.0)]);

        for line in 0..EVENTS {
            #[allow(clippy::cast_precision_loss)] // a few hundred
            happen(&mut events, WindowEvent::Wheel { x: 0.0, y: line as f32 });
        }
        assert_eq!(events.len(), EVENTS);
        assert_eq!(events[0], WindowEvent::Wheel { x: 0.0, y: 0.0 }, "the oldest went");
    }
}

//! The focused application and web page on Linux, for dictation modes.
//! X11 reports the active window's process and title. On Wayland the
//! compositor's foreign-toplevel list (wlroots compositors, niri,
//! Hyprland) reports the activated window's app ID and title; GNOME
//! reports nothing there, so with the `gnome-focus` Lab on Hex asks the
//! separately installed Hex Focus Bridge extension for the window's
//! identities, process, and title, and KDE falls back to the global
//! settings. AT-SPI then finds that window's page address.

use std::collections::HashMap;
use std::sync::mpsc;
use std::time::Duration;

use wayland_client::backend::ObjectId;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, event_created_child};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_handle_v1::{
    self, ZwlrForeignToplevelHandleV1,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_manager_v1::{
    self, EVT_TOPLEVEL_OPCODE, ZwlrForeignToplevelManagerV1,
};
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, Window};

use crate::dictation::context::ContextSnapshot;
use crate::linux::atspi::{AccessibleWindow, WindowHint};

/// The focused window as the display server reports it, or as the GNOME
/// focus bridge resolves it.
#[derive(Debug, Default)]
struct FocusedWindow {
    pid: Option<u32>,
    app_id: Option<String>,
    title: Option<String>,
    /// The executable name Modes match, when the focus bridge already
    /// resolved it through ADR-0011's fallbacks. Display-server windows
    /// leave it `None`; their identity comes from `pid` and `app_id`.
    application: Option<String>,
}

/// What the Wayland compositor offers for focus: its foreign-toplevel list,
/// or nothing at all. GNOME and KDE keep focus private and advertise no such
/// protocol.
#[derive(Debug)]
enum WaylandFocus {
    /// `zwlr_foreign_toplevel_manager_v1` is advertised; this is its
    /// activated window, when one exists.
    Supported(Option<FocusedWindow>),
    /// The compositor advertises no foreign-toplevel protocol.
    Unsupported,
}

/// The focused window's application, and its page when `read_page` says
/// processing uses it (`ModeRuntime::reads_page`). AT-SPI is asked only for
/// the page, or for the process of a window the display server names no
/// other way; its walk runs before the paste, for up to its deadline.
pub(crate) fn capture(read_page: bool) -> ContextSnapshot {
    begin_capture(read_page).finish()
}

/// The browser's page while it holds the microphone, for meeting detection.
/// GNOME and KDE Wayland name no focused window; the microphone still names
/// the browser's process, and its accessible windows carry their pages'
/// addresses. Falls back to the focused window where a display server names
/// one.
pub(crate) fn capture_for_meeting_for_process(pid: i32, application: &str) -> ContextSnapshot {
    if crate::linux::session::LinuxSession::detect().is_wayland()
        && !matches!(wayland_focused_window(), WaylandFocus::Supported(Some(_)))
        && let Some(pages) = crate::linux::atspi::browser_pages(pid)
    {
        let (browser_url, window_title) = crate::meeting::detection::call_page(&pages);
        if browser_url.is_some() || window_title.is_some() {
            return ContextSnapshot {
                application: Some(application.to_string()),
                browser_url,
                window_title,
                ..Default::default()
            };
        }
    }
    capture(true)
}

#[derive(Default)]
pub(crate) struct PendingContext {
    snapshot: ContextSnapshot,
    accessible: Option<mpsc::Receiver<Option<AccessibleWindow>>>,
    read_page: bool,
    needs_process: bool,
    /// A capture whose slow reads (the focus bridge, then AT-SPI) run on a
    /// worker thread, so `begin_capture` never blocks the dictation event
    /// loop. `finish` joins it.
    worker: Option<std::thread::JoinHandle<PendingContext>>,
}

impl PendingContext {
    pub(crate) fn finish(self) -> ContextSnapshot {
        if let Some(worker) = self.worker {
            return match worker.join() {
                Ok(pending) => pending.finish(),
                Err(_) => ContextSnapshot::default(),
            };
        }
        let accessible = self.accessible.and_then(|receiver| {
            receiver
                .recv_timeout(Duration::from_millis(500))
                .ok()
                .flatten()
        });
        ContextSnapshot {
            application: self
                .needs_process
                .then(|| {
                    accessible
                        .as_ref()
                        .and_then(|window| window.pid)
                        .and_then(process_name)
                })
                .flatten()
                .or(self.snapshot.application),
            browser_url: accessible
                .filter(|_| self.read_page)
                .and_then(|window| window.url),
            ..self.snapshot
        }
    }
}

/// Pin the window at stop; its bounded accessibility read overlaps inference
/// and never looks up a later foreground window from the output queue.
pub(crate) fn begin_capture(read_page: bool) -> PendingContext {
    if crate::linux::session::LinuxSession::detect().is_wayland() {
        begin_wayland_capture(
            wayland_focused_window(),
            crate::labs::gnome_focus(),
            read_page,
            crate::linux::gnome_focus::focused_window,
            x11_focused_window,
            read_accessible,
        )
    } else {
        x11_capture(read_page)
    }
}

/// The X11 path, and the Wayland path's last fallback: the active X server
/// window, read on the calling thread as stock does.
fn x11_capture(read_page: bool) -> PendingContext {
    pending_context(x11_focused_window(), read_page, read_accessible)
}

/// The Wayland capture paths. A compositor that offers foreign-toplevel owns
/// the window (or the absence of one), so the bridge is never asked, even
/// with its Lab on. Only a compositor that keeps focus private gets the
/// bridge, and only while its Lab is on; its bounded call, the XWayland
/// fallback, and the page read chain then run on a worker thread, so a hung
/// GNOME Shell never blocks the event loop that submitted the dictation.
fn begin_wayland_capture(
    wayland: WaylandFocus,
    lab_on: bool,
    read_page: bool,
    bridge: impl FnOnce() -> Option<crate::linux::gnome_focus::BridgeFocus> + Send + 'static,
    x11: impl FnOnce() -> Option<FocusedWindow> + Send + 'static,
    read_accessible: impl FnOnce(WindowHint) -> Option<mpsc::Receiver<Option<AccessibleWindow>>>
    + Send
    + 'static,
) -> PendingContext {
    match wayland {
        WaylandFocus::Supported(window) => {
            pending_context(window.or_else(x11), read_page, read_accessible)
        }
        WaylandFocus::Unsupported if lab_on => {
            deferred_context(bridge, x11, read_page, read_accessible)
        }
        WaylandFocus::Unsupported => pending_context(x11(), read_page, read_accessible),
    }
}

/// A GNOME Wayland capture: the bridge, the XWayland fallback, and the page
/// read chain on one worker thread. `begin_capture` returns at once, and
/// `finish` joins the worker before waiting for the page.
fn deferred_context(
    bridge: impl FnOnce() -> Option<crate::linux::gnome_focus::BridgeFocus> + Send + 'static,
    x11: impl FnOnce() -> Option<FocusedWindow> + Send + 'static,
    read_page: bool,
    read_accessible: impl FnOnce(WindowHint) -> Option<mpsc::Receiver<Option<AccessibleWindow>>>
    + Send
    + 'static,
) -> PendingContext {
    let worker = std::thread::Builder::new()
        .name("linux-gnome-focus".into())
        .spawn(move || {
            let window = bridge().and_then(bridge_focused_window).or_else(x11);
            pending_context(window, read_page, read_accessible)
        });
    match worker {
        Ok(worker) => PendingContext {
            worker: Some(worker),
            ..Default::default()
        },
        Err(_) => PendingContext::default(),
    }
}

/// The context from one capture's window. The accessibility read is a
/// parameter, so tests drive every branch without a display or a bus.
fn pending_context(
    window: Option<FocusedWindow>,
    read_page: bool,
    read_accessible: impl FnOnce(WindowHint) -> Option<mpsc::Receiver<Option<AccessibleWindow>>>,
) -> PendingContext {
    let Some(FocusedWindow {
        pid,
        app_id,
        title,
        application,
    }) = window
    else {
        return PendingContext::default();
    };
    let desktop_name = app_id
        .as_deref()
        .and_then(crate::application_catalog::desktop_application_name);
    // A bridge-resolved window already names the application Modes match,
    // so only a page the user's settings use is worth a read. Elsewhere an
    // unnamed window is looked up for its process.
    let needs_process = application.is_none() && desktop_name.is_none() && pid.is_none();
    let accessible = (read_page || needs_process)
        .then(|| {
            read_accessible(WindowHint {
                pid,
                title: title.clone(),
            })
        })
        .flatten();
    let application = application.or_else(|| {
        desktop_name
            .or_else(|| pid.and_then(process_name))
            .or_else(|| app_id.as_deref().map(str::to_lowercase))
    });
    PendingContext {
        snapshot: ContextSnapshot {
            application,
            window_title: title,
            ..Default::default()
        },
        accessible,
        read_page,
        needs_process,
        worker: None,
    }
}

/// Ask AT-SPI for the hinted window's page on its own thread, so the read
/// overlaps inference and the paste waits at most its deadline.
fn read_accessible(hint: WindowHint) -> Option<mpsc::Receiver<Option<AccessibleWindow>>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("linux-atspi-context".into())
        .spawn(move || {
            let _ = sender.send(crate::linux::atspi::focused_window(&hint));
        })
        .ok()
        .map(|_| receiver)
}

fn x11_focused_window() -> Option<FocusedWindow> {
    let (connection, screen) = x11rb::connect(None).ok()?;
    let root = connection.setup().roots.get(screen)?.root;
    let active = intern(&connection, b"_NET_ACTIVE_WINDOW")?;
    let pid = intern(&connection, b"_NET_WM_PID")?;
    let name = intern(&connection, b"_NET_WM_NAME")?;
    let utf8 = intern(&connection, b"UTF8_STRING")?;
    let window = property(&connection, root, active, AtomEnum::WINDOW.into())?;
    if window == 0 {
        return None;
    }
    Some(FocusedWindow {
        pid: property(&connection, window, pid, AtomEnum::CARDINAL.into()),
        app_id: None,
        title: text_property(&connection, window, name, utf8),
        application: None,
    })
}

fn intern(connection: &impl x11rb::connection::Connection, name: &[u8]) -> Option<u32> {
    Some(connection.intern_atom(true, name).ok()?.reply().ok()?.atom)
}

fn property(
    connection: &impl x11rb::connection::Connection,
    window: Window,
    property: u32,
    kind: u32,
) -> Option<u32> {
    connection
        .get_property(false, window, property, kind, 0, 1)
        .ok()?
        .reply()
        .ok()?
        .value32()?
        .next()
}

fn text_property(
    connection: &impl x11rb::connection::Connection,
    window: Window,
    property: u32,
    kind: u32,
) -> Option<String> {
    let reply = connection
        .get_property(false, window, property, kind, 0, 1024)
        .ok()?
        .reply()
        .ok()?;
    String::from_utf8(reply.value)
        .ok()
        .filter(|title| !title.is_empty())
}

#[derive(Default)]
struct Toplevel {
    app_id: Option<String>,
    title: Option<String>,
    activated: bool,
}

#[derive(Default)]
struct Toplevels(HashMap<ObjectId, Toplevel>);

impl Dispatch<WlRegistry, GlobalListContents> for Toplevels {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for Toplevels {
    fn event(
        _: &mut Self,
        _: &ZwlrForeignToplevelManagerV1,
        _: zwlr_foreign_toplevel_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }

    event_created_child!(Toplevels, ZwlrForeignToplevelManagerV1, [
        EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for Toplevels {
    fn event(
        toplevels: &mut Self,
        handle: &ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let toplevel = toplevels.0.entry(handle.id()).or_default();
        match event {
            zwlr_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                toplevel.app_id = Some(app_id);
            }
            zwlr_foreign_toplevel_handle_v1::Event::Title { title } => {
                toplevel.title = Some(title);
            }
            zwlr_foreign_toplevel_handle_v1::Event::State { state } => {
                toplevel.activated = state
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|bytes| u32::from_ne_bytes(*bytes))
                    .any(|state| state == zwlr_foreign_toplevel_handle_v1::State::Activated as u32);
            }
            zwlr_foreign_toplevel_handle_v1::Event::Closed => {
                toplevels.0.remove(&handle.id());
                handle.destroy();
            }
            _ => {}
        }
    }
}

/// The compositor's foreign-toplevel state: its activated toplevel when the
/// protocol is advertised, or `Unsupported` when it is not.
fn wayland_focused_window() -> WaylandFocus {
    let Some(connection) = Connection::connect_to_env().ok() else {
        return WaylandFocus::Unsupported;
    };
    let Ok((globals, mut queue)) = registry_queue_init::<Toplevels>(&connection) else {
        return WaylandFocus::Unsupported;
    };
    let Ok(manager) =
        globals.bind::<ZwlrForeignToplevelManagerV1, _, _>(&queue.handle(), 1..=3, ())
    else {
        return WaylandFocus::Unsupported;
    };
    let mut toplevels = Toplevels::default();
    // The first roundtrip announces each toplevel, the second delivers
    // their app IDs, titles, and states.
    if queue.roundtrip(&mut toplevels).is_err() || queue.roundtrip(&mut toplevels).is_err() {
        return WaylandFocus::Supported(None);
    }
    manager.stop();
    let focused = toplevels
        .0
        .into_values()
        .find(|toplevel| toplevel.activated);
    WaylandFocus::Supported(focused.map(|focused| FocusedWindow {
        pid: None,
        app_id: focused.app_id.filter(|app_id| !app_id.is_empty()),
        title: focused.title.filter(|title| !title.is_empty()),
        application: None,
    }))
}

/// The process's executable name, lowercased, as the application catalog
/// names applications ("code", "firefox").
fn process_name(pid: u32) -> Option<String> {
    let executable = std::fs::read_link(format!("/proc/{pid}/exe")).ok();
    executable
        .as_deref()
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .or_else(|| std::fs::read_to_string(format!("/proc/{pid}/comm")).ok())
        .map(|name| name.trim().to_lowercase())
        .filter(|name| !name.is_empty())
}

/// The executable name Modes match, from the bridge's identities in the
/// order ADR-0011 fixes: the desktop entry, the app id or window class
/// through a desktop entry, the process, then the lowercased app id.
fn bridge_application(
    focus: &crate::linux::gnome_focus::BridgeFocus,
    desktop_name: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let desktop_id = focus.desktop_id.trim();
    let desktop_id = desktop_id.strip_suffix(".desktop").unwrap_or(desktop_id);
    let entry = |id: &str| {
        let id = id.trim();
        (!id.is_empty()).then(|| desktop_name(id)).flatten()
    };
    entry(desktop_id)
        .or_else(|| entry(&focus.app_id))
        .or_else(|| entry(&focus.wm_class))
        .or_else(|| {
            u32::try_from(focus.pid)
                .ok()
                .filter(|pid| *pid > 0)
                .and_then(process_name)
        })
        .or_else(|| {
            let app_id = focus.app_id.trim();
            (!app_id.is_empty()).then(|| app_id.to_lowercase())
        })
}

/// The bridge's reply as a display-server window: its application named the
/// way Modes match one, with the process and title the AT-SPI page lookup
/// matches the focused window by. A process of `0` or less and a blank
/// title name nothing; the title is never logged or stored.
fn bridge_focused_window(focus: crate::linux::gnome_focus::BridgeFocus) -> Option<FocusedWindow> {
    let application =
        bridge_application(&focus, crate::application_catalog::desktop_application_name)?;
    Some(FocusedWindow {
        pid: u32::try_from(focus.pid).ok().filter(|pid| *pid > 0),
        app_id: None,
        title: Some(focus.title).filter(|title| !title.trim().is_empty()),
        application: Some(application),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::linux::gnome_focus::BridgeFocus;

    #[test]
    fn queued_context_keeps_the_stopped_window_and_its_page() {
        let (sender, receiver) = mpsc::channel();
        let pending = PendingContext {
            snapshot: ContextSnapshot {
                application: Some("editor".into()),
                window_title: Some("Draft".into()),
                ..Default::default()
            },
            accessible: Some(receiver),
            read_page: true,
            needs_process: false,
            worker: None,
        };
        sender
            .send(Some(crate::linux::atspi::AccessibleWindow {
                pid: None,
                url: Some(url::Url::parse("https://example.com/draft").unwrap()),
            }))
            .unwrap();
        let context = pending.finish();
        assert_eq!(context.application.as_deref(), Some("editor"));
        assert_eq!(context.window_title.as_deref(), Some("Draft"));
        assert_eq!(context.browser_host(), Some("example.com"));
    }

    #[test]
    fn a_failed_page_read_keeps_the_stopped_application() {
        let (sender, receiver) = mpsc::channel();
        drop(sender);
        let pending = PendingContext {
            snapshot: ContextSnapshot {
                application: Some("editor".into()),
                ..Default::default()
            },
            accessible: Some(receiver),
            read_page: true,
            needs_process: false,
            worker: None,
        };
        let context = pending.finish();
        assert_eq!(context.application.as_deref(), Some("editor"));
        assert_eq!(context.browser_host(), None);
    }

    #[test]
    fn the_current_process_has_a_name() {
        assert!(super::process_name(std::process::id()).is_some());
    }

    fn focus(desktop_id: &str, app_id: &str, wm_class: &str, title: &str, pid: i32) -> BridgeFocus {
        BridgeFocus {
            desktop_id: desktop_id.into(),
            app_id: app_id.into(),
            wm_class: wm_class.into(),
            title: title.into(),
            pid,
        }
    }

    /// A private `XDG_DATA_HOME` holding the desktop entries one test needs.
    /// nextest gives each test its own process, so nothing else reads the
    /// environment meanwhile; the lock serializes the tests that use it under
    /// a plain `cargo test` run.
    struct DesktopEntries {
        directory: std::path::PathBuf,
        previous: Option<std::ffi::OsString>,
    }

    static DESKTOP_ENTRIES: std::sync::Mutex<()> = std::sync::Mutex::new(());

    impl DesktopEntries {
        fn new(name: &str, entries: &[(&str, &str)]) -> Self {
            let directory =
                std::env::temp_dir().join(format!("hex-gnome-focus-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&directory);
            let applications = directory.join("applications");
            std::fs::create_dir_all(&applications).unwrap();
            for (id, exec) in entries {
                std::fs::write(
                    applications.join(format!("{id}.desktop")),
                    format!("[Desktop Entry]\nType=Application\nName={id}\nExec={exec}\n"),
                )
                .unwrap();
            }
            let previous = std::env::var_os("XDG_DATA_HOME");
            // SAFETY: the caller holds DESKTOP_ENTRIES for the whole test,
            // and nextest runs each test in its own process.
            unsafe { std::env::set_var("XDG_DATA_HOME", &directory) };
            Self {
                directory,
                previous,
            }
        }
    }

    impl Drop for DesktopEntries {
        fn drop(&mut self) {
            // SAFETY: as in `new`.
            unsafe {
                match &self.previous {
                    Some(previous) => std::env::set_var("XDG_DATA_HOME", previous),
                    None => std::env::remove_var("XDG_DATA_HOME"),
                }
            }
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }

    #[test]
    fn a_desktop_id_loses_its_suffix_before_the_lookup() {
        let looked_up = std::cell::RefCell::new(Vec::new());
        let application =
            bridge_application(&focus("org.example.Editor.desktop", "", "", "", 0), |id| {
                looked_up.borrow_mut().push(id.to_owned());
                (id == "org.example.Editor").then(|| "editor".to_owned())
            });
        assert_eq!(application.as_deref(), Some("editor"));
        assert_eq!(looked_up.into_inner(), ["org.example.Editor"]);
    }

    #[test]
    fn a_desktop_id_resolves_through_its_entries_exec_line() {
        let _serial = DESKTOP_ENTRIES.lock().unwrap();
        let _entries = DesktopEntries::new(
            "herdr",
            &[("herdr-app", "/home/example/.local/bin/herdr-app")],
        );
        assert_eq!(
            bridge_application(
                &focus("herdr-app.desktop", "", "", "", 0),
                crate::application_catalog::desktop_application_name,
            )
            .as_deref(),
            Some("herdr-app")
        );
    }

    #[test]
    fn a_flatpak_exec_line_reduces_to_the_application_name() {
        let _serial = DESKTOP_ENTRIES.lock().unwrap();
        let _entries = DesktopEntries::new(
            "flatpak",
            &[(
                "org.mozilla.firefox",
                "/usr/bin/flatpak run --branch=stable --arch=x86_64 org.mozilla.firefox @@u %u @@",
            )],
        );
        assert_eq!(
            bridge_application(
                &focus("org.mozilla.firefox.desktop", "", "", "", 0),
                crate::application_catalog::desktop_application_name,
            )
            .as_deref(),
            Some("firefox")
        );
    }

    #[test]
    fn the_app_id_or_window_class_resolves_through_its_desktop_entry() {
        let _serial = DESKTOP_ENTRIES.lock().unwrap();
        let _entries =
            DesktopEntries::new("firefox", &[("org.mozilla.firefox", "/usr/bin/firefox %u")]);
        let resolve = |desktop_id: &str, app_id: &str, wm_class: &str| {
            bridge_application(
                &focus(desktop_id, app_id, wm_class, "", 0),
                crate::application_catalog::desktop_application_name,
            )
        };
        assert_eq!(
            resolve("", "org.mozilla.firefox", "").as_deref(),
            Some("firefox")
        );
        assert_eq!(
            resolve("", "not.installed", "org.mozilla.firefox").as_deref(),
            Some("firefox")
        );
        assert_eq!(
            resolve("not-installed.desktop", "org.mozilla.firefox", "").as_deref(),
            Some("firefox")
        );
    }

    #[test]
    fn the_process_names_the_application_when_no_entry_does() {
        let name = std::fs::read_link("/proc/self/exe")
            .expect("the test process has an executable")
            .file_name()
            .and_then(|name| name.to_str())
            .expect("the executable has a name")
            .to_lowercase();
        let application = bridge_application(
            &focus("", "hex-bridge-test", "", "", std::process::id() as i32),
            |_| None,
        );
        assert_eq!(application.as_deref(), Some(name.as_str()));
        assert_ne!(application.as_deref(), Some("hex-bridge-test"));
    }

    #[test]
    fn the_lowercased_app_id_is_the_last_resort() {
        assert_eq!(
            bridge_application(&focus("", "Herdr-App", "", "", 0), |_| None).as_deref(),
            Some("herdr-app")
        );
        // A nonsense process id is never read from `/proc`.
        assert_eq!(
            bridge_application(&focus("", "Herdr-App", "", "", -12), |_| None).as_deref(),
            Some("herdr-app")
        );
    }

    #[test]
    fn an_empty_or_whitespace_reply_names_no_application() {
        let unresolved = |id: &str| -> Option<String> { panic!("looked up {id:?}") };
        assert_eq!(
            bridge_application(&focus("  ", "\t", " ", "Draft", 0), unresolved),
            None
        );
        assert_eq!(
            bridge_application(&focus("", "", "", "", -1), |_| None),
            None
        );
    }

    /// How often a test focus source was asked, counted across the worker
    /// thread.
    #[derive(Clone, Default)]
    struct Asked(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    impl Asked {
        fn bump(&self) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }

        fn count(&self) -> usize {
            self.0.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    fn display_window(app_id: &str, pid: Option<u32>, title: &str) -> FocusedWindow {
        FocusedWindow {
            pid,
            app_id: Some(app_id.into()),
            title: Some(title.into()),
            application: None,
        }
    }

    #[test]
    fn a_compositors_foreign_toplevel_never_asks_the_bridge() {
        let pid = std::process::id();
        let name = process_name(pid).expect("the test process has a name");
        let asked = Asked::default();
        let bridge_asked = asked.clone();
        let pending = begin_wayland_capture(
            WaylandFocus::Supported(None),
            true,
            false,
            move || {
                bridge_asked.bump();
                panic!("the bridge must not be asked")
            },
            move || {
                Some(display_window(
                    "com.example.HexContextTest",
                    Some(pid),
                    "Draft",
                ))
            },
            |_| panic!("no page is read"),
        );
        let context = pending.finish();
        assert_eq!(context.application.as_deref(), Some(name.as_str()));
        assert_eq!(context.window_title.as_deref(), Some("Draft"));
        assert_eq!(asked.count(), 0);
    }

    #[test]
    fn a_compositors_activated_window_wins_its_identity() {
        let window = display_window("Herdr-App", None, "Draft");
        let pending = begin_wayland_capture(
            WaylandFocus::Supported(Some(window)),
            true,
            false,
            || panic!("the bridge must not be asked"),
            || panic!("the X11 fallback must not be asked"),
            |hint| {
                assert_eq!(hint.title.as_deref(), Some("Draft"));
                None
            },
        );
        let context = pending.finish();
        assert_eq!(context.application.as_deref(), Some("herdr-app"));
        assert_eq!(context.window_title.as_deref(), Some("Draft"));
    }

    #[test]
    fn the_bridge_is_not_asked_while_the_lab_is_off() {
        let asked = Asked::default();
        let bridge_asked = asked.clone();
        let pending = begin_wayland_capture(
            WaylandFocus::Unsupported,
            false,
            false,
            move || {
                bridge_asked.bump();
                panic!("the bridge must not be asked while the Lab is off")
            },
            || Some(display_window("Herdr-App", None, "Draft")),
            |_| None,
        );
        let context = pending.finish();
        assert_eq!(context.application.as_deref(), Some("herdr-app"));
        assert_eq!(context.window_title.as_deref(), Some("Draft"));
        assert_eq!(asked.count(), 0);
    }

    #[test]
    fn a_bridge_reply_reaches_the_snapshot_and_the_page_lookup() {
        let (sender, receiver) = mpsc::channel();
        let hint = std::sync::Arc::new(std::sync::Mutex::new(None));
        let seen = hint.clone();
        let pending = begin_wayland_capture(
            WaylandFocus::Unsupported,
            true,
            true,
            || Some(focus("", "Herdr-App", "", "Draft", 4242)),
            || panic!("the bridge names the window"),
            move |hinted| {
                *seen.lock().unwrap() = Some(hinted);
                Some(receiver)
            },
        );
        sender
            .send(Some(AccessibleWindow {
                pid: Some(999),
                url: Some(url::Url::parse("https://example.com/doc").unwrap()),
            }))
            .unwrap();
        let context = pending.finish();
        let hinted = hint
            .lock()
            .unwrap()
            .take()
            .expect("AT-SPI sees the bridge window");
        assert_eq!(hinted.pid, Some(4242));
        assert_eq!(hinted.title.as_deref(), Some("Draft"));
        assert_eq!(context.application.as_deref(), Some("herdr-app"));
        assert_eq!(context.window_title.as_deref(), Some("Draft"));
        assert_eq!(context.browser_host(), Some("example.com"));
    }

    #[test]
    fn a_bridge_that_names_nothing_falls_back_to_x11() {
        let pid = std::process::id();
        let name = process_name(pid).expect("the test process has a name");
        let asked = Asked::default();
        let bridge_asked = asked.clone();
        let pending = begin_wayland_capture(
            WaylandFocus::Unsupported,
            true,
            false,
            move || {
                bridge_asked.bump();
                None
            },
            move || {
                Some(display_window(
                    "com.example.HexContextTest",
                    Some(pid),
                    "Draft",
                ))
            },
            |_| panic!("no page is read"),
        );
        let context = pending.finish();
        assert_eq!(context.application.as_deref(), Some(name.as_str()));
        assert_eq!(context.window_title.as_deref(), Some("Draft"));
        assert_eq!(asked.count(), 1);
    }

    #[test]
    fn a_slow_bridge_does_not_block_the_caller() {
        let started = std::time::Instant::now();
        let pending = begin_wayland_capture(
            WaylandFocus::Unsupported,
            true,
            false,
            || {
                std::thread::sleep(Duration::from_millis(300));
                None
            },
            || {
                Some(display_window(
                    "com.example.HexContextTest",
                    Some(std::process::id()),
                    "Draft",
                ))
            },
            |_| panic!("no page is read"),
        );
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "begin_capture blocked the caller: {:?}",
            started.elapsed()
        );
        assert_eq!(pending.finish().window_title.as_deref(), Some("Draft"));
    }

    #[test]
    fn a_bridge_reply_names_the_application_and_keeps_its_window() {
        let window = bridge_focused_window(focus("", "Herdr-App", "", "Draft", 4242))
            .expect("the reply names an application");
        assert_eq!(window.application.as_deref(), Some("herdr-app"));
        assert_eq!(window.app_id, None);
        assert_eq!(window.pid, Some(4242));
        assert_eq!(window.title.as_deref(), Some("Draft"));

        assert!(bridge_focused_window(focus("", "", "", "Draft", 4242)).is_none());
    }

    #[test]
    fn the_bridge_process_and_title_reach_the_page_lookup() {
        let window = bridge_focused_window(focus("", "Herdr-App", "", "Draft", 4242))
            .expect("the reply names an application");
        let (sender, receiver) = mpsc::channel();
        let mut asked = None;
        let pending = pending_context(Some(window), true, |hint| {
            asked = Some(hint);
            Some(receiver)
        });
        let hint = asked.expect("the focused window's page is looked up");
        assert_eq!(hint.pid, Some(4242));
        assert_eq!(hint.title.as_deref(), Some("Draft"));
        assert_eq!(pending.snapshot.application.as_deref(), Some("herdr-app"));
        drop(sender);
    }

    #[test]
    fn the_bridge_process_and_title_are_optional() {
        let window = bridge_focused_window(focus("", "Herdr-App", "", "", 0))
            .expect("the reply names an application");
        assert_eq!(window.pid, None);
        assert_eq!(window.title, None);

        let window = bridge_focused_window(focus("", "Herdr-App", "", " \t ", -12))
            .expect("the reply names an application");
        assert_eq!(window.pid, None);
        assert_eq!(window.title, None);
    }

    #[test]
    fn an_unnamed_bridge_reply_is_named_by_its_process_and_keeps_the_title() {
        let pid = std::process::id();
        let name = std::fs::read_link("/proc/self/exe")
            .expect("the test process has an executable")
            .file_name()
            .and_then(|name| name.to_str())
            .expect("the executable has a name")
            .to_lowercase();
        let window = bridge_focused_window(focus("", "", "", "Draft", pid as i32))
            .expect("the process names the application");
        assert_eq!(window.application.as_deref(), Some(name.as_str()));
        assert_eq!(window.pid, Some(pid));
        assert_eq!(window.title.as_deref(), Some("Draft"));
    }

    #[test]
    fn a_bridge_named_application_needs_no_accessibility_read() {
        let window = bridge_focused_window(focus("", "Bridge-Test-App", "", "Draft", 0))
            .expect("the reply names an application");
        let pending = pending_context(Some(window), false, |_| {
            panic!("the application is already named")
        });
        assert_eq!(
            pending.snapshot.application.as_deref(),
            Some("bridge-test-app")
        );
        assert_eq!(pending.snapshot.window_title.as_deref(), Some("Draft"));
        assert!(pending.accessible.is_none());
        assert!(!pending.needs_process);
    }

    #[test]
    fn a_page_from_the_bridge_window_keeps_the_application() {
        let window = bridge_focused_window(focus("", "Herdr-App", "", "Draft", 4242))
            .expect("the reply names an application");
        let (sender, receiver) = mpsc::channel();
        let pending = pending_context(Some(window), true, |_| Some(receiver));
        sender
            .send(Some(AccessibleWindow {
                // Whatever process the accessible window names, the
                // application stays the one the bridge resolved.
                pid: Some(999),
                url: Some(url::Url::parse("https://example.com/doc").unwrap()),
            }))
            .unwrap();
        let context = pending.finish();
        assert_eq!(context.application.as_deref(), Some("herdr-app"));
        assert_eq!(context.window_title.as_deref(), Some("Draft"));
        assert_eq!(context.browser_host(), Some("example.com"));
    }

    #[test]
    fn an_unreadable_page_keeps_the_bridge_application() {
        let window = bridge_focused_window(focus("", "Herdr-App", "", "Draft", 4242))
            .expect("the reply names an application");
        let (sender, receiver) = mpsc::channel();
        let pending = pending_context(Some(window), true, |_| Some(receiver));
        drop(sender);
        let context = pending.finish();
        assert_eq!(context.application.as_deref(), Some("herdr-app"));
        assert_eq!(context.browser_host(), None);

        let window = bridge_focused_window(focus("", "Herdr-App", "", "Draft", 4242))
            .expect("the reply names an application");
        let (sender, receiver) = mpsc::channel();
        let pending = pending_context(Some(window), true, |_| Some(receiver));
        sender.send(None).unwrap();
        let context = pending.finish();
        assert_eq!(context.application.as_deref(), Some("herdr-app"));
        assert_eq!(context.browser_host(), None);
    }

    #[test]
    fn a_display_server_window_still_reads_its_process_when_unnamed() {
        let window = FocusedWindow {
            pid: None,
            app_id: Some("org.example.App".into()),
            title: Some("Draft".into()),
            application: None,
        };
        let (sender, receiver) = mpsc::channel();
        let pending = pending_context(Some(window), false, |hint| {
            assert_eq!(hint.pid, None);
            assert_eq!(hint.title.as_deref(), Some("Draft"));
            Some(receiver)
        });
        assert!(pending.needs_process);
        assert!(pending.accessible.is_some());
        assert_eq!(
            pending.snapshot.application.as_deref(),
            Some("org.example.app")
        );
        drop(sender);
    }

    #[test]
    fn no_focused_window_asks_nothing() {
        let pending = pending_context(None, true, |_| panic!("there is no window to read"));
        assert!(pending.accessible.is_none());
        assert!(pending.snapshot.application.is_none());
        assert!(pending.snapshot.window_title.is_none());
    }

    /// Manual probe: `cargo test linux_context_reads_the_focused_window --
    /// --ignored --nocapture` prints what modes would see right now.
    #[test]
    #[ignore]
    fn linux_context_reads_the_focused_window() {
        let started = std::time::Instant::now();
        println!("{:?} in {:?}", super::capture(true), started.elapsed());
    }
}

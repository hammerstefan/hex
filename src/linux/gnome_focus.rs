//! The focused window as the Hex Focus Bridge GNOME Shell extension reports
//! it. GNOME Wayland offers no foreign-toplevel protocol, and the Shell's
//! `org.gnome.Shell.Introspect` refuses this use, so a separately installed
//! extension asks `global.display.focus_window` in-process and exports one
//! method over the session bus.
//!
//! Every call is bounded like the AT-SPI reads: a 150 ms per-call timeout
//! inside a 400 ms deadline. A missing extension, a malformed reply, or a
//! hung Shell yields no window and never blocks the paste. Window titles
//! travel with the reply and are never logged.

use std::time::Duration;

use zbus::Connection;

const SERVICE: &str = "org.hex.Focus1";
const PATH: &str = "/org/hex/Focus1";
const INTERFACE: &str = "org.hex.Focus1";
const DBUS: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const CALL_TIMEOUT: Duration = Duration::from_millis(150);
const DEADLINE: Duration = Duration::from_millis(400);

/// What the bridge reports about the focused window: every identity GNOME
/// can produce, with the title and process carried for the page lookup.
#[derive(Debug, PartialEq)]
pub(crate) struct BridgeFocus {
    pub(crate) desktop_id: String,
    pub(crate) app_id: String,
    pub(crate) wm_class: String,
    /// The focused window's title, matched against AT-SPI once the page
    /// lookup follows (hex-extensions#5). Never logged.
    #[allow(dead_code)]
    pub(crate) title: String,
    pub(crate) pid: i32,
}

/// The focused window from the bridge, or `None` when it doesn't answer.
pub(crate) fn focused_window() -> Option<BridgeFocus> {
    focused_window_on(None)
}

/// [`focused_window`] on `address`, or the session bus when `None`.
pub(crate) fn focused_window_on(address: Option<&str>) -> Option<BridgeFocus> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    runtime.block_on(async {
        tokio::time::timeout(DEADLINE, read_focused_window(address))
            .await
            .ok()
            .flatten()
    })
}

/// `Focused() -> (s desktop_id, s app_id, s wm_class, s title, i pid)`.
async fn read_focused_window(address: Option<&str>) -> Option<BridgeFocus> {
    let bus = connect(address).await?;
    let call = bus.call_method(Some(SERVICE), PATH, Some(INTERFACE), "Focused", &());
    let reply = tokio::time::timeout(CALL_TIMEOUT, call).await.ok()?.ok()?;
    let (desktop_id, app_id, wm_class, title, pid): (String, String, String, String, i32) =
        reply.body().deserialize().ok()?;
    Some(BridgeFocus {
        desktop_id,
        app_id,
        wm_class,
        title,
        pid,
    })
}

/// Whether the bridge owns its session-bus name, for the Lab's install note.
pub(crate) fn bridge_available() -> bool {
    bridge_available_on(None)
}

/// [`bridge_available`] on `address`, or the session bus when `None`.
pub(crate) fn bridge_available_on(address: Option<&str>) -> bool {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return false;
    };
    runtime.block_on(async {
        tokio::time::timeout(DEADLINE, name_has_owner(address))
            .await
            .ok()
            .flatten()
            .unwrap_or(false)
    })
}

/// `NameHasOwner(s name) -> b`, answered by the bus daemon itself, so an
/// extension that is installed but not loaded reads as absent.
async fn name_has_owner(address: Option<&str>) -> Option<bool> {
    let bus = connect(address).await?;
    let call = bus.call_method(
        Some(DBUS),
        DBUS_PATH,
        Some(DBUS),
        "NameHasOwner",
        &(SERVICE,),
    );
    let reply = tokio::time::timeout(CALL_TIMEOUT, call).await.ok()?.ok()?;
    let (owned,): (bool,) = reply.body().deserialize().ok()?;
    Some(owned)
}

/// The session bus, or the private bus at `address` (`None` in production,
/// so the tests exercise this same path against a fake service).
async fn connect(address: Option<&str>) -> Option<Connection> {
    match address {
        Some(address) => zbus::connection::Builder::address(address)
            .build()
            .await
            .ok(),
        None => Connection::session().await.ok(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Instant;

    use futures_util::StreamExt;
    use zbus::{MessageStream, message};

    use super::*;

    /// A private session bus, killed when the guard drops. `None` on a
    /// machine without `dbus-daemon`, so the test skips instead of failing.
    struct PrivateBus {
        address: String,
        pid: i32,
    }

    impl PrivateBus {
        fn start() -> Option<Self> {
            let daemon = ["/bin/dbus-daemon", "/usr/bin/dbus-daemon"]
                .into_iter()
                .find(|path| std::path::Path::new(path).exists())?;
            // The descriptors are explicit: some dbus-daemon versions read a
            // bare `--print-pid` after `--print-address` as its descriptor.
            let output = crate::desktop::background_process::command(daemon)
                .args(["--session", "--fork", "--print-address=1", "--print-pid=1"])
                .output()
                .expect("dbus-daemon starts");
            assert!(
                output.status.success(),
                "dbus-daemon failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let text = String::from_utf8_lossy(&output.stdout);
            let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
            let address = lines.next()?.to_owned();
            let pid = lines.next()?.parse().ok()?;
            Some(Self { address, pid })
        }
    }

    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = crate::desktop::background_process::command("kill")
                .args(["-TERM", &self.pid.to_string()])
                .status();
        }
    }

    /// How the fake bridge answers the one `Focused()` call it serves.
    enum Reply {
        Focused(String, String, String, String, i32),
        /// A reply the client cannot deserialize.
        Malformed,
        /// Accept the call and never answer, as a stuck Shell would.
        Silence,
    }

    /// A fake `org.hex.Focus1` on `address` that owns the name and answers
    /// one `Focused()` call as `reply` says. Returns once the name is owned;
    /// drop the sender to let the thread finish.
    fn fake_bridge(address: &str, reply: Reply) -> (mpsc::Sender<()>, std::thread::JoinHandle<()>) {
        let address = address.to_owned();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let connection = zbus::connection::Builder::address(address.as_str())
                    .name(SERVICE)
                    .build()
                    .await
                    .unwrap();
                let mut stream = MessageStream::from(&connection);
                ready_tx.send(()).unwrap();
                loop {
                    // The stop channel is a standard one, so poll it beside
                    // the stream: the test may end without a call arriving.
                    let polled =
                        tokio::time::timeout(Duration::from_millis(100), stream.next()).await;
                    let msg = match polled {
                        Ok(Some(Ok(msg))) => msg,
                        // The bus or the client went away.
                        Ok(_) => break,
                        Err(_) => {
                            if stop_rx.try_recv() != Err(mpsc::TryRecvError::Empty) {
                                break;
                            }
                            continue;
                        }
                    };
                    let header = msg.header();
                    if header.message_type() != message::Type::MethodCall
                        || header.member().map(|member| member.as_str()) != Some("Focused")
                    {
                        continue;
                    }
                    match &reply {
                        Reply::Focused(desktop_id, app_id, wm_class, title, pid) => {
                            connection
                                .reply(&header, &(desktop_id, app_id, wm_class, title, pid))
                                .await
                                .unwrap();
                            break;
                        }
                        Reply::Malformed => {
                            connection.reply(&header, &(42_u32,)).await.unwrap();
                            break;
                        }
                        // Hold the call open until the test releases it, as a
                        // stuck Shell would.
                        Reply::Silence => {}
                    }
                }
            });
        });
        ready_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the fake bridge owns its name");
        (stop_tx, server)
    }

    fn finish(stop: mpsc::Sender<()>, server: std::thread::JoinHandle<()>) {
        drop(stop);
        server.join().unwrap();
    }

    #[test]
    fn the_bridge_reply_names_every_identity_it_has() {
        let Some(bus) = PrivateBus::start() else {
            return;
        };
        let (stop, server) = fake_bridge(
            &bus.address,
            Reply::Focused(
                "herdr-app.desktop".into(),
                "herdr-app".into(),
                "herdr-app".into(),
                "Draft".into(),
                4242,
            ),
        );
        assert_eq!(
            focused_window_on(Some(&bus.address)),
            Some(BridgeFocus {
                desktop_id: "herdr-app.desktop".into(),
                app_id: "herdr-app".into(),
                wm_class: "herdr-app".into(),
                title: "Draft".into(),
                pid: 4242,
            })
        );
        finish(stop, server);
    }

    #[test]
    fn an_unanswered_call_returns_within_the_deadline() {
        let Some(bus) = PrivateBus::start() else {
            return;
        };
        let (stop, server) = fake_bridge(&bus.address, Reply::Silence);
        let started = Instant::now();
        let focus = focused_window_on(Some(&bus.address));
        let elapsed = started.elapsed();
        assert_eq!(focus, None);
        assert!(
            elapsed < Duration::from_secs(1),
            "the call was not bounded: {elapsed:?}"
        );
        finish(stop, server);
    }

    #[test]
    fn a_malformed_reply_names_no_window() {
        let Some(bus) = PrivateBus::start() else {
            return;
        };
        let (stop, server) = fake_bridge(&bus.address, Reply::Malformed);
        assert_eq!(focused_window_on(Some(&bus.address)), None);
        finish(stop, server);
    }

    #[test]
    fn the_bridge_is_available_only_while_it_owns_its_name() {
        let Some(bus) = PrivateBus::start() else {
            return;
        };
        assert!(!bridge_available_on(Some(&bus.address)));
        assert_eq!(focused_window_on(Some(&bus.address)), None);

        let (stop, server) = fake_bridge(
            &bus.address,
            Reply::Focused(
                String::new(),
                "herdr-app".into(),
                String::new(),
                String::new(),
                4242,
            ),
        );
        assert!(bridge_available_on(Some(&bus.address)));
        finish(stop, server);
    }
}

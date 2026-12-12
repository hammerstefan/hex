//! The focused window's process and web page through AT-SPI, the desktop
//! accessibility bus, on X11 and Wayland. The compositor, X server, or the
//! GNOME focus bridge names the focused window; this finds the accessible
//! window with the same title (and process, when known), then reads the
//! address of its showing web document. Firefox exposes pages whenever the
//! accessibility bus is up; Chromium browsers only with
//! `--force-renderer-accessibility` or a running screen reader. Every call
//! is bounded, so a hung application costs at most the deadline.
//!
//! Where the display server names no focused window (GNOME and KDE
//! Wayland), [`browser_pages`] reads the pages of the browser that holds
//! the microphone instead: its process is known, and the accessibility bus
//! names its windows without the compositor's help.

use std::collections::HashMap;
use std::time::Duration;

use url::Url;
use zbus::{Connection, OwnedObjectPath, OwnedVariant};

use crate::dictation::browser_page::BrowserPages;

const REGISTRY: &str = "org.a11y.atspi.Registry";
const ROOT: &str = "/org/a11y/atspi/accessible/root";
const NULL: &str = "/org/a11y/atspi/null";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const STATE_ACTIVE: u32 = 1;
const STATE_SHOWING: u32 = 25;
const ROLE_DOCUMENT_WEB: u32 = 95;
const MATCH_ALL: i32 = 1;
const MATCH_ANY: i32 = 2;
const SORT_CANONICAL: u32 = 1;
const CALL_TIMEOUT: Duration = Duration::from_millis(150);
const DEADLINE: Duration = Duration::from_millis(400);
/// One browser's pages for meeting detection: off the controller thread,
/// so it may read a few windows and their documents.
const BROWSER_DEADLINE: Duration = Duration::from_millis(700);

type Reference = (String, OwnedObjectPath);

/// An AT-SPI collection match rule: states, attributes, roles, and
/// interfaces, each with its match type, then whether to invert.
type MatchRule = (
    Vec<i32>,
    i32,
    HashMap<String, String>,
    i32,
    Vec<i32>,
    i32,
    Vec<String>,
    i32,
    bool,
);

/// What the display server reports about the focused window.
#[derive(Debug, Default)]
pub(crate) struct WindowHint {
    pub(crate) pid: Option<u32>,
    pub(crate) title: Option<String>,
}

/// The focused window as AT-SPI sees it.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct AccessibleWindow {
    pub(crate) pid: Option<u32>,
    pub(crate) url: Option<Url>,
}

/// The accessible window matching `hint`, or `None` without an
/// accessibility bus, a hint, or a match.
pub(crate) fn focused_window(hint: &WindowHint) -> Option<AccessibleWindow> {
    if hint.pid.is_none() && hint.title.is_none() {
        return None;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    runtime.block_on(async {
        tokio::time::timeout(DEADLINE, read_window(hint))
            .await
            .ok()
            .flatten()
    })
}

/// The web pages the browser owning process `pid` shows, read from the
/// accessibility bus. The microphone's stream may belong to a child of the
/// window's own process (Chromium's audio service is), so the app is the
/// one whose process is `pid` or an ancestor of it. `None` without an
/// accessibility bus, or when no window of that app shows a page.
pub(crate) fn browser_pages(pid: i32) -> Option<BrowserPages> {
    let ancestors = process_ancestors(pid)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    runtime.block_on(async {
        tokio::time::timeout(BROWSER_DEADLINE, read_browser_pages(&ancestors))
            .await
            .ok()
            .flatten()
    })
}

/// `pid` and its ancestors, up to the session's first process. The browser
/// that holds the microphone can be any of them: its window belongs to the
/// top process, while the audio stream belongs to a child.
fn process_ancestors(pid: i32) -> Option<Vec<u32>> {
    let mut current = u32::try_from(pid).ok().filter(|pid| *pid > 1);
    let mut ancestors = Vec::new();
    while let Some(pid) = current {
        if pid <= 1 || ancestors.len() >= 16 {
            break;
        }
        ancestors.push(pid);
        current = parent_process_id(pid);
    }
    (!ancestors.is_empty()).then_some(ancestors)
}

fn parent_process_id(pid: u32) -> Option<u32> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    status.lines().find_map(|line| {
        line.strip_prefix("PPid:")?
            .trim()
            .parse()
            .ok()
            .filter(|parent| *parent > 0)
    })
}

async fn read_browser_pages(ancestors: &[u32]) -> Option<BrowserPages> {
    let session = Connection::session().await.ok()?;
    let address: String = call(
        &session,
        "org.a11y.Bus",
        "/org/a11y/bus",
        "org.a11y.Bus",
        "GetAddress",
        &(),
    )
    .await?;
    let bus = zbus::connection::Builder::address(address.as_str())
        .build()
        .await
        .ok()?;
    let applications: Vec<Reference> =
        call(&bus, REGISTRY, ROOT, ACCESSIBLE, "GetChildren", &()).await?;
    let pids =
        futures_util::future::join_all(applications.iter().map(|(name, _)| process_id(&bus, name)))
            .await;
    // The nearest ancestor registered on the bus owns the window: the audio
    // service's parent is the browser, and a terminal the browser was
    // launched from must not be read in its place.
    let mut matched: Option<(usize, &Reference)> = None;
    for (application, pid) in applications.iter().zip(pids) {
        let position = pid.and_then(|pid| ancestors.iter().position(|ancestor| *ancestor == pid));
        let Some(position) = position else {
            continue;
        };
        if matched.is_none_or(|(nearest, _)| position < nearest) {
            matched = Some((position, application));
        }
    }
    let (_, (name, root)) = matched?;
    let windows = read_app_windows(&bus, name, root).await;
    let mut pages = BrowserPages::default();
    for (title, urls) in windows {
        pages.push_title(title);
        for url in urls {
            pages.push_url(Some(url.to_string()));
        }
    }
    (!pages.urls.is_empty() || !pages.titles.is_empty()).then_some(pages)
}

/// One application's windows as their titles and showing web documents'
/// addresses.
async fn read_app_windows(
    bus: &Connection,
    name: &str,
    root: &OwnedObjectPath,
) -> Vec<(Option<String>, Vec<Url>)> {
    let windows: Vec<Reference> = call(bus, name, root.as_str(), ACCESSIBLE, "GetChildren", &())
        .await
        .unwrap_or_default();
    futures_util::future::join_all(windows.iter().map(|window| async move {
        let title = accessible_name(bus, &window.0, &window.1).await;
        let urls = page_urls(bus, window).await;
        (title, urls)
    }))
    .await
}

async fn read_window(hint: &WindowHint) -> Option<AccessibleWindow> {
    let session = Connection::session().await.ok()?;
    let address: String = call(
        &session,
        "org.a11y.Bus",
        "/org/a11y/bus",
        "org.a11y.Bus",
        "GetAddress",
        &(),
    )
    .await?;
    let bus = zbus::connection::Builder::address(address.as_str())
        .build()
        .await
        .ok()?;
    let applications: Vec<Reference> =
        call(&bus, REGISTRY, ROOT, ACCESSIBLE, "GetChildren", &()).await?;
    let candidates = futures_util::future::join_all(
        applications
            .iter()
            .map(|(name, root)| matching_window(&bus, name, root, hint)),
    )
    .await;
    // An application can keep reporting a window active after focus moved
    // to a window it doesn't own, so activity only breaks ties.
    let window = candidates
        .iter()
        .flatten()
        .find(|window| window.active)
        .or_else(|| candidates.iter().flatten().next())?;
    let url = page_url(&bus, &window.reference).await;
    Some(AccessibleWindow {
        pid: window.pid,
        url,
    })
}

struct Candidate {
    reference: Reference,
    pid: Option<u32>,
    active: bool,
}

/// The application's top-level window matching `hint`, if any.
async fn matching_window(
    bus: &Connection,
    name: &str,
    root: &OwnedObjectPath,
    hint: &WindowHint,
) -> Option<Candidate> {
    let pid = process_id(bus, name).await;
    // The window's own process owns the accessible application: Mutter's
    // window pid and X11's `_NET_WM_PID` both name the client that exports
    // its accessibility tree. The meeting path walks ancestors instead,
    // because there the known pid is the microphone's, a child of the
    // browser. The exact match keeps X11 and wlroots unchanged.
    if hint.pid.is_some() && pid != hint.pid {
        return None;
    }
    let windows: Vec<Reference> =
        call(bus, name, root.as_str(), ACCESSIBLE, "GetChildren", &()).await?;
    let mut matched = None;
    for (window_name, window) in windows {
        if window.as_str() == NULL {
            continue;
        }
        if let Some(title) = &hint.title
            && accessible_name(bus, &window_name, &window).await.as_deref() != Some(title.as_str())
        {
            continue;
        }
        let states: Vec<u32> = call(
            bus,
            &window_name,
            window.as_str(),
            ACCESSIBLE,
            "GetState",
            &(),
        )
        .await
        .unwrap_or_default();
        let candidate = Candidate {
            reference: (window_name, window),
            pid,
            active: has_state(&states, STATE_ACTIVE),
        };
        if candidate.active {
            return Some(candidate);
        }
        matched.get_or_insert(candidate);
    }
    matched
}

async fn process_id(bus: &Connection, name: &str) -> Option<u32> {
    call(
        bus,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "GetConnectionUnixProcessID",
        &(name,),
    )
    .await
}

async fn accessible_name(bus: &Connection, name: &str, path: &OwnedObjectPath) -> Option<String> {
    let value: OwnedVariant = call(
        bus,
        name,
        path.as_str(),
        "org.freedesktop.DBus.Properties",
        "Get",
        &(ACCESSIBLE, "Name"),
    )
    .await?;
    <&str>::try_from(&value).ok().map(str::to_owned)
}

/// The first showing web document's http(s) address.
async fn page_url(bus: &Connection, reference: &Reference) -> Option<Url> {
    page_urls(bus, reference).await.into_iter().next()
}

/// The showing web documents' http(s) addresses, the most likely first.
async fn page_urls(bus: &Connection, (name, window): &Reference) -> Vec<Url> {
    let documents: Vec<Reference> = match call(
        bus,
        name,
        window.as_str(),
        "org.a11y.atspi.Collection",
        "GetMatches",
        &(document_rule(), SORT_CANONICAL, 8_i32, true),
    )
    .await
    {
        Some(documents) => documents,
        None => return Vec::new(),
    };
    let mut urls = Vec::new();
    for (document_name, document) in documents {
        let attributes: HashMap<String, String> = call(
            bus,
            &document_name,
            document.as_str(),
            "org.a11y.atspi.Document",
            "GetAttributes",
            &(),
        )
        .await
        .unwrap_or_default();
        if let Some(url) = web_url(&attributes)
            && !urls.contains(&url)
        {
            urls.push(url);
        }
    }
    urls
}

fn document_rule() -> MatchRule {
    (
        bitset::<2>(STATE_SHOWING),
        MATCH_ALL,
        HashMap::new(),
        MATCH_ALL,
        bitset::<4>(ROLE_DOCUMENT_WEB),
        MATCH_ANY,
        Vec::new(),
        MATCH_ALL,
        false,
    )
}

/// AT-SPI's bit-array encoding of one member across `WORDS` 32-bit words.
fn bitset<const WORDS: usize>(member: u32) -> Vec<i32> {
    let mut words = vec![0_i32; WORDS];
    words[(member / 32) as usize] = (1_u32 << (member % 32)).cast_signed();
    words
}

fn has_state(states: &[u32], state: u32) -> bool {
    states
        .get((state / 32) as usize)
        .is_some_and(|word| word & (1 << (state % 32)) != 0)
}

/// The page address from a document's `DocURL` (Firefox) or `URI`
/// (Chromium) attribute; browser-internal pages have none.
fn web_url(attributes: &HashMap<String, String>) -> Option<Url> {
    ["DocURL", "URI"]
        .iter()
        .filter_map(|key| attributes.get(*key))
        .filter_map(|value| Url::parse(value.trim()).ok())
        .find(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
}

async fn call<B, R>(
    bus: &Connection,
    destination: &str,
    path: &str,
    interface: &str,
    method: &str,
    body: &B,
) -> Option<R>
where
    B: serde::Serialize + zbus::Type,
    R: for<'d> serde::Deserialize<'d> + zbus::Type,
{
    let call = bus.call_method(Some(destination), path, Some(interface), method, body);
    let reply = tokio::time::timeout(CALL_TIMEOUT, call).await.ok()?.ok()?;
    reply.body().deserialize().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_encode_as_atspi_bit_arrays() {
        assert_eq!(bitset::<2>(STATE_SHOWING), vec![1 << 25, 0]);
        assert_eq!(bitset::<4>(ROLE_DOCUMENT_WEB), vec![0, 0, i32::MIN, 0]);
        assert!(has_state(&[1 << STATE_ACTIVE, 0], STATE_ACTIVE));
        assert!(!has_state(&[1 << STATE_SHOWING], STATE_ACTIVE));
        assert!(!has_state(&[], STATE_ACTIVE));
    }

    #[test]
    fn a_process_is_its_first_ancestor_and_the_chain_reaches_up() {
        let pid = std::process::id();
        if pid <= 1 {
            return;
        }
        let ancestors = process_ancestors(pid as i32).expect("the test process has ancestors");
        assert_eq!(ancestors.first().copied(), Some(pid));
        assert_eq!(
            ancestors.get(1).copied(),
            Some(std::os::unix::process::parent_id())
        );
        assert!(ancestors.iter().all(|pid| *pid > 1));
    }

    #[test]
    fn the_kernel_and_nonsense_pids_have_no_ancestors() {
        assert_eq!(process_ancestors(0), None);
        assert_eq!(process_ancestors(-1), None);
        assert_eq!(process_ancestors(1), None);
    }

    #[test]
    fn only_web_addresses_count() {
        let attributes = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
            pairs
                .iter()
                .map(|(key, value)| ((*key).into(), (*value).into()))
                .collect()
        };
        assert_eq!(
            web_url(&attributes(&[("URI", "https://example.com/a")])).map(String::from),
            Some("https://example.com/a".into())
        );
        assert_eq!(
            web_url(&attributes(&[
                ("DocURL", "https://x.com/home"),
                ("URI", "https://example.com/")
            ]))
            .map(String::from),
            Some("https://x.com/home".into())
        );
        assert_eq!(
            web_url(&attributes(&[(
                "URI",
                "chrome://omnibox-popup.top-chrome/"
            )])),
            None
        );
        assert_eq!(web_url(&attributes(&[("DocURL", "about:blank")])), None);
    }
}

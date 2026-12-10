//! The fixed-port listener for the browser speaker-names extension.
//!
//! The extension cannot read Hex's owner-only local API discovery file and
//! cannot start a native host under Snap confinement, so it posts to one
//! fixed loopback address. The port is not the authority: a scoped bearer
//! token, minted by a short-lived pairing window, is. The listener exposes
//! two routes and nothing else:
//!
//! - `POST /pair` exchanges a one-time eight-digit code for a token;
//! - `POST /observe` adds one batch of browser looks to the recording.
//!
//! The listener runs only while Labs › Browser speaker names is on. A busy
//! port leaves the feature unavailable and says why; it never moves to
//! another port silently. Tokens are stored as SHA-256 hashes in an
//! owner-only file, and the raw token exists only in the pairing response
//! and the extension's storage. Names and tokens are never logged.

use std::fmt::Write as FmtWrite;
use std::fs;
use std::io::Write as IoWrite;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use color_eyre::eyre::{Result, eyre};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::http::{self, HttpResponse, RequestReadError};
use super::{constant_time_eq, loopback_host};
use crate::meeting::{BrowserAppended, BrowserObservation, append_browser_observations};

/// The port the extension is built against. Changing it is a protocol
/// change, not a setting.
const PORT: u16 = 49731;
const ADDRESS: &str = "http://127.0.0.1:49731";
const API_VERSION: u32 = 1;
const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_OBSERVATIONS: usize = 20;
const PAIR_TTL: Duration = Duration::from_secs(120);
const MAX_PAIR_ATTEMPTS: u8 = 5;
const REQUESTS_PER_SECOND: u32 = 5;
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(2);
const TOKENS_FILE: &str = "browser-speaker-tokens.json";
const TOKEN_VERSION: u8 = 1;
const MAX_TOKENS: usize = 16;
const LAST_USED_RESOLUTION_MS: u64 = 60_000;

/// Whether the supervisor has a bound listener.
static RUNNING: AtomicBool = AtomicBool::new(false);
/// Why the listener is not running, for the pairing command.
static UNAVAILABLE: Mutex<Option<String>> = Mutex::new(None);
/// The one pairing window, if the user opened one.
static PAIRING: Mutex<Option<PairingWindow>> = Mutex::new(None);
/// Per-token request windows.
static RATE: Mutex<Vec<RateWindow>> = Mutex::new(Vec::new());
/// Serializes token-file rewrites.
static TOKEN_WRITE: Mutex<()> = Mutex::new(());
#[cfg(test)]
static TEST_TOKENS_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

struct PairingWindow {
    code_sha256: String,
    expires: Instant,
    attempts: u8,
}

struct RateWindow {
    token_sha256: String,
    started: Instant,
    count: u32,
}

/// A pairing window the CLI can show: the address, the one-time code, and
/// when it closes.
pub(crate) struct BrowserPairing {
    pub(crate) url: String,
    pub(crate) code: String,
    pub(crate) expires_at_ms: u64,
}

#[derive(Serialize, Deserialize)]
struct TokenFile {
    version: u8,
    tokens: Vec<StoredToken>,
}

#[derive(Clone, Serialize, Deserialize)]
struct StoredToken {
    sha256: String,
    created_at_ms: u64,
    #[serde(default)]
    last_used_at_ms: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PairResponse {
    token: String,
    api_version: u32,
}

#[derive(Serialize)]
struct RecordingResponse {
    recording: bool,
}

#[derive(Deserialize)]
struct PairRequest {
    code: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ObserveRequest {
    token: String,
    api_version: u32,
    site: String,
    observations: Vec<BrowserObservation>,
}

enum CodeCheck {
    Ok,
    Wrong,
    Closed,
}

/// Starts the supervisor thread. It polls the Labs gate, binds the fixed
/// port while the feature is on, and drops the listener when it turns off.
pub(crate) fn serve() {
    let _ = thread::Builder::new()
        .name("hex-browser-speakers".into())
        .spawn(supervise);
}

fn supervise() {
    let mut listener: Option<TcpListener> = None;
    loop {
        let wanted = crate::labs::browser_speaker_names();
        if wanted && listener.is_none() {
            match TcpListener::bind((Ipv4Addr::LOCALHOST, PORT)) {
                Ok(bound) => {
                    let _ = bound.set_nonblocking(true);
                    RUNNING.store(true, Ordering::Release);
                    set_unavailable(None);
                    listener = Some(bound);
                }
                Err(error) => {
                    let reason = format!("port {PORT} is unavailable ({})", error.kind());
                    if unavailable().as_deref() != Some(reason.as_str()) {
                        tracing::warn!(port = PORT, %error, "could not bind the browser speaker listener");
                    }
                    set_unavailable(Some(reason));
                    thread::sleep(Duration::from_millis(500));
                    continue;
                }
            }
        } else if !wanted && listener.is_some() {
            listener = None;
            RUNNING.store(false, Ordering::Release);
            set_unavailable(Some("Browser speaker names is off".into()));
        }

        match listener.as_ref() {
            Some(bound) => match bound.accept() {
                Ok((stream, _)) => handle(stream),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(100));
                }
                Err(error) => {
                    tracing::debug!(%error, "browser speaker listener accept failed");
                    thread::sleep(Duration::from_millis(200));
                }
            },
            None => {
                if !wanted {
                    set_unavailable(Some("Browser speaker names is off".into()));
                }
                thread::sleep(Duration::from_millis(500));
            }
        }
    }
}

fn unavailable() -> Option<String> {
    UNAVAILABLE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

fn set_unavailable(reason: Option<String>) {
    *UNAVAILABLE
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = reason;
}

fn pairing() -> MutexGuard<'static, Option<PairingWindow>> {
    PAIRING.lock().unwrap_or_else(|error| error.into_inner())
}

fn handle(mut stream: TcpStream) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(CONNECTION_TIMEOUT));
    let _ = stream.set_write_timeout(Some(CONNECTION_TIMEOUT));
    let _ = stream.set_nodelay(true);
    let shutdown = AtomicBool::new(false);
    let request = match http::read_request(&mut stream, &shutdown) {
        Ok(request) => request,
        Err(RequestReadError::TooLarge) => {
            let _ = http::write_response(&mut stream, HttpResponse::empty(431));
            return;
        }
        Err(RequestReadError::Invalid) => {
            let _ = http::write_response(&mut stream, HttpResponse::empty(400));
            return;
        }
        Err(RequestReadError::Deadline) => {
            let _ = http::write_response(&mut stream, HttpResponse::empty(408));
            return;
        }
        Err(RequestReadError::Shutdown | RequestReadError::Io(_)) => return,
    };
    let response = route(&mut stream, request, &shutdown);
    if let Err(error) = http::write_response(&mut stream, response) {
        tracing::debug!(%error, "browser speaker client disconnected");
    }
}

fn route(
    stream: &mut TcpStream,
    request: http::HttpRequest,
    shutdown: &AtomicBool,
) -> HttpResponse {
    let path = request.path.split('?').next().unwrap_or("/");
    if request
        .host
        .as_deref()
        .is_some_and(|host| !loopback_host(host))
    {
        return HttpResponse::code(403, "invalid-host");
    }
    if request.method != "POST" {
        return HttpResponse::empty(404);
    }
    match path {
        "/pair" => pair(stream, request, shutdown),
        "/observe" => observe(stream, request, shutdown),
        _ => HttpResponse::empty(404),
    }
}

fn read_body(
    stream: &mut TcpStream,
    request: &http::HttpRequest,
    shutdown: &AtomicBool,
) -> std::result::Result<Vec<u8>, HttpResponse> {
    let length = request.content_length.unwrap_or(0);
    if length > MAX_BODY_BYTES {
        return Err(HttpResponse::code(413, "resource-exhausted"));
    }
    let mut body = request.body_prefix.clone();
    if body.len() > length {
        return Err(HttpResponse::empty(400));
    }
    http::read_body_bounded(
        stream,
        length,
        &mut body,
        shutdown,
        MAX_BODY_BYTES,
        CONNECTION_TIMEOUT,
    )
    .map_err(http::body_read_response)?;
    Ok(body)
}

fn pair(stream: &mut TcpStream, request: http::HttpRequest, shutdown: &AtomicBool) -> HttpResponse {
    let body = match read_body(stream, &request, shutdown) {
        Ok(body) => body,
        Err(response) => return response,
    };
    let Ok(pair) = serde_json::from_slice::<PairRequest>(&body) else {
        return HttpResponse::empty(400);
    };
    if pair.code.len() != 8 || !pair.code.bytes().all(|byte| byte.is_ascii_digit()) {
        return HttpResponse::empty(401);
    }
    let mut window = pairing();
    match check_code(&mut window, &pair.code, Instant::now()) {
        CodeCheck::Closed => return HttpResponse::empty(404),
        CodeCheck::Wrong => return HttpResponse::empty(401),
        CodeCheck::Ok => {}
    }
    let token = match generate_token() {
        Ok(token) => token,
        Err(error) => {
            tracing::warn!(%error, "could not mint a browser speaker token");
            *window = None;
            return HttpResponse::empty(500);
        }
    };
    let stored = StoredToken {
        sha256: sha256_hex(&token),
        created_at_ms: crate::desktop::events::now_ms(),
        last_used_at_ms: 0,
    };
    if let Err(error) = add_token(stored) {
        tracing::warn!(%error, "could not save a browser speaker token");
        *window = None;
        return HttpResponse::empty(500);
    }
    *window = None;
    HttpResponse::json(
        200,
        &PairResponse {
            token,
            api_version: API_VERSION,
        },
    )
}

fn observe(
    stream: &mut TcpStream,
    request: http::HttpRequest,
    shutdown: &AtomicBool,
) -> HttpResponse {
    let body = match read_body(stream, &request, shutdown) {
        Ok(body) => body,
        Err(response) => return response,
    };
    let Ok(observe) = serde_json::from_slice::<ObserveRequest>(&body) else {
        return HttpResponse::empty(400);
    };
    if observe.api_version != API_VERSION {
        return HttpResponse::empty(400);
    }
    if observe.observations.is_empty() || observe.observations.len() > MAX_OBSERVATIONS {
        return HttpResponse::empty(400);
    }
    if !token_is_known(&observe.token) {
        return HttpResponse::empty(401);
    }
    if !rate_allows(&observe.token) {
        return HttpResponse::code(429, "rate-limited");
    }
    match append_browser_observations(&observe.site, &observe.observations) {
        Ok(BrowserAppended::Recorded) => {
            HttpResponse::json(200, &RecordingResponse { recording: true })
        }
        Ok(BrowserAppended::NotRecording | BrowserAppended::SiteMismatch) => {
            HttpResponse::json(200, &RecordingResponse { recording: false })
        }
        Err(error) => {
            tracing::warn!(%error, "could not append browser speaker evidence");
            HttpResponse::json(500, &RecordingResponse { recording: false })
        }
    }
}

/// Whether `code` opens `window`, and what a refusal means. A wrong code
/// spends an attempt; the window closes after five. A window past its TTL
/// is closed and forgotten.
fn check_code(window: &mut Option<PairingWindow>, code: &str, now: Instant) -> CodeCheck {
    let Some(open) = window.as_mut() else {
        return CodeCheck::Closed;
    };
    if now >= open.expires {
        *window = None;
        return CodeCheck::Closed;
    }
    if constant_time_eq(&sha256_hex(code), &open.code_sha256) {
        return CodeCheck::Ok;
    }
    open.attempts += 1;
    if open.attempts >= MAX_PAIR_ATTEMPTS {
        *window = None;
        return CodeCheck::Closed;
    }
    CodeCheck::Wrong
}

/// Opens a two-minute pairing window and returns the code to print. The
/// code is never written to a file or a log.
pub(crate) fn open_pairing() -> std::result::Result<BrowserPairing, String> {
    if !crate::labs::browser_speaker_names() {
        return Err("Browser speaker names is off; turn it on in Labs first".into());
    }
    wait_for_listener(Duration::from_millis(1500))?;
    let code = generate_pairing_code().map_err(|error| format!("{error:#}"))?;
    let expires_at_ms = crate::desktop::events::now_ms()
        .saturating_add(PAIR_TTL.as_millis().try_into().unwrap_or(u64::MAX));
    *pairing() = Some(PairingWindow {
        code_sha256: sha256_hex(&code),
        expires: Instant::now() + PAIR_TTL,
        attempts: 0,
    });
    Ok(BrowserPairing {
        url: ADDRESS.into(),
        code,
        expires_at_ms,
    })
}

/// Removes every token and closes any pairing window. Deleting the file is
/// enough for the running listener, which reads it on every request.
pub(crate) fn revoke_tokens() -> std::result::Result<(), String> {
    *pairing() = None;
    RATE.lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
    let path = tokens_path().map_err(|error| format!("{error:#}"))?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("could not remove browser speaker tokens: {error}")),
    }
}

fn wait_for_listener(limit: Duration) -> std::result::Result<(), String> {
    let started = Instant::now();
    while started.elapsed() < limit {
        if RUNNING.load(Ordering::Acquire) {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
    Err(unavailable()
        .unwrap_or_else(|| format!("the browser speaker listener is not ready on port {PORT}")))
}

fn tokens_path() -> Result<PathBuf> {
    #[cfg(test)]
    if let Some(path) = TEST_TOKENS_PATH
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
    {
        return Ok(path);
    }
    Ok(crate::app_paths::support_dir()?.join(TOKENS_FILE))
}

fn valid_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn load_tokens() -> Vec<StoredToken> {
    let Ok(path) = tokens_path() else {
        return Vec::new();
    };
    let Ok(data) = fs::read(path) else {
        return Vec::new();
    };
    match serde_json::from_slice::<TokenFile>(&data) {
        Ok(file) if file.version == TOKEN_VERSION => file
            .tokens
            .into_iter()
            .filter(|token| valid_hash(&token.sha256))
            .collect(),
        Ok(_) => {
            tracing::warn!("browser speaker token store has an unknown version");
            Vec::new()
        }
        Err(_) => {
            tracing::warn!("browser speaker token store is unreadable");
            Vec::new()
        }
    }
}

fn write_tokens(tokens: &[StoredToken]) -> Result<()> {
    let path = tokens_path()?;
    let parent = path
        .parent()
        .ok_or_else(|| eyre!("browser speaker token file has no folder"))?;
    crate::app_paths::create_private_dir(parent)?;
    let temporary = parent.join(format!("{TOKENS_FILE}.tmp"));
    let data = serde_json::to_vec(&TokenFile {
        version: TOKEN_VERSION,
        tokens: tokens.to_vec(),
    })?;
    {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temporary)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(&data)?;
        file.sync_all()?;
    }
    crate::durable::rename_atomic(&temporary, &path)?;
    crate::durable::sync_directory(parent)?;
    Ok(())
}

fn add_token(token: StoredToken) -> Result<()> {
    let _guard = TOKEN_WRITE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut tokens = load_tokens();
    tokens.retain(|saved| saved.sha256 != token.sha256);
    tokens.push(token);
    if tokens.len() > MAX_TOKENS {
        tokens.remove(0);
    }
    write_tokens(&tokens)
}

fn token_is_known(token: &str) -> bool {
    if !valid_hash(token) {
        return false;
    }
    let hash = sha256_hex(token);
    let known = load_tokens()
        .iter()
        .any(|saved| constant_time_eq(&saved.sha256, &hash));
    if known {
        touch_token(&hash);
    }
    known
}

/// Records that a token was used, at most once a minute, so the file does
/// not churn on every request.
fn touch_token(hash: &str) {
    let _guard = TOKEN_WRITE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut tokens = load_tokens();
    let now = crate::desktop::events::now_ms();
    let Some(saved) = tokens
        .iter_mut()
        .find(|saved| constant_time_eq(&saved.sha256, hash))
    else {
        return;
    };
    if now.saturating_sub(saved.last_used_at_ms) < LAST_USED_RESOLUTION_MS {
        return;
    }
    saved.last_used_at_ms = now;
    if let Err(error) = write_tokens(&tokens) {
        tracing::debug!(%error, "could not update browser speaker token use");
    }
}

fn rate_allows(token: &str) -> bool {
    let hash = sha256_hex(token);
    let now = Instant::now();
    let mut windows = RATE.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(window) = windows
        .iter_mut()
        .find(|window| window.token_sha256 == hash)
    {
        return allow_in_window(window, now);
    }
    windows.push(RateWindow {
        token_sha256: hash,
        started: now,
        count: 1,
    });
    if windows.len() > MAX_TOKENS * 2 {
        windows.remove(0);
    }
    true
}

fn allow_in_window(window: &mut RateWindow, now: Instant) -> bool {
    if now.duration_since(window.started) >= Duration::from_secs(1) {
        window.started = now;
        window.count = 1;
        return true;
    }
    if window.count < REQUESTS_PER_SECOND {
        window.count += 1;
        return true;
    }
    false
}

fn generate_token() -> Result<String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|error| eyre!("could not generate a browser speaker token: {error}"))?;
    Ok(hex(&bytes))
}

fn generate_pairing_code() -> Result<String> {
    let mut bytes = [0_u8; 4];
    getrandom::fill(&mut bytes)
        .map_err(|error| eyre!("could not generate a pairing code: {error}"))?;
    Ok(format!("{:08}", u32::from_le_bytes(bytes) % 100_000_000))
}

fn sha256_hex(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pairing_code_is_eight_digits() {
        for _ in 0..20 {
            let code = generate_pairing_code().unwrap();
            assert_eq!(code.len(), 8);
            assert!(code.bytes().all(|byte| byte.is_ascii_digit()));
        }
    }

    #[test]
    fn a_pairing_code_opens_once_and_then_the_window_is_gone() {
        let code = "48219037";
        let mut window = Some(PairingWindow {
            code_sha256: sha256_hex(code),
            expires: Instant::now() + PAIR_TTL,
            attempts: 0,
        });
        assert!(matches!(
            check_code(&mut window, code, Instant::now()),
            CodeCheck::Ok
        ));
        // The caller closes the window after a successful exchange.
        window = None;
        assert!(matches!(
            check_code(&mut window, code, Instant::now()),
            CodeCheck::Closed
        ));
    }

    #[test]
    fn five_wrong_codes_close_the_window() {
        let mut window = Some(PairingWindow {
            code_sha256: sha256_hex("48219037"),
            expires: Instant::now() + PAIR_TTL,
            attempts: 0,
        });
        for attempt in 0..4 {
            assert!(matches!(
                check_code(&mut window, "00000000", Instant::now()),
                CodeCheck::Wrong
            ));
            assert!(window.is_some(), "attempt {attempt}");
        }
        assert!(matches!(
            check_code(&mut window, "00000000", Instant::now()),
            CodeCheck::Closed
        ));
        assert!(window.is_none());
    }

    #[test]
    fn an_expired_window_is_closed() {
        let mut window = Some(PairingWindow {
            code_sha256: sha256_hex("48219037"),
            expires: Instant::now() - Duration::from_millis(1),
            attempts: 0,
        });
        assert!(matches!(
            check_code(&mut window, "48219037", Instant::now()),
            CodeCheck::Closed
        ));
        assert!(window.is_none());
    }

    #[test]
    fn a_token_is_thirty_two_random_bytes_in_hex() {
        let token = generate_token().unwrap();
        assert_eq!(token.len(), 64);
        assert!(valid_hash(&token));
        assert_ne!(token, generate_token().unwrap());
    }

    #[test]
    fn a_rate_window_allows_five_requests_a_second() {
        let now = Instant::now();
        let mut window = RateWindow {
            token_sha256: "a".repeat(64),
            started: now,
            count: 0,
        };
        for _ in 0..REQUESTS_PER_SECOND {
            assert!(allow_in_window(&mut window, now));
        }
        assert!(!allow_in_window(&mut window, now));
        assert!(allow_in_window(&mut window, now + Duration::from_secs(1)));
    }

    #[test]
    fn the_token_file_round_trips_without_the_raw_token() {
        let token = generate_token().unwrap();
        let file = TokenFile {
            version: TOKEN_VERSION,
            tokens: vec![StoredToken {
                sha256: sha256_hex(&token),
                created_at_ms: 1,
                last_used_at_ms: 2,
            }],
        };
        let saved = serde_json::to_string(&file).unwrap();
        assert!(!saved.contains(&token));
        let read: TokenFile = serde_json::from_str(&saved).unwrap();
        assert_eq!(read.version, TOKEN_VERSION);
        assert_eq!(read.tokens.len(), 1);
        assert_eq!(read.tokens[0].sha256, sha256_hex(&token));
    }

    #[test]
    fn only_a_sixty_four_digit_hex_string_is_a_token_hash() {
        assert!(valid_hash(&"a".repeat(64)));
        assert!(!valid_hash(&"a".repeat(63)));
        assert!(!valid_hash(&"g".repeat(64)));
        assert!(!valid_hash(""));
    }

    #[test]
    fn the_sha256_of_a_known_string_is_stable() {
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    static TEST_SERIAL: Mutex<()> = Mutex::new(());

    fn post(path: &str, host: &str, body: &str) -> String {
        format!(
            "POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn round_trip(request: &str) -> String {
        use std::io::{Read, Write};
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let worker = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handle(stream);
        });
        let mut client = TcpStream::connect(address).unwrap();
        client.write_all(request.as_bytes()).unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        worker.join().unwrap();
        response
    }

    fn status_line(response: &str) -> &str {
        response.lines().next().unwrap_or("")
    }

    #[test]
    fn a_non_loopback_host_is_refused_before_any_body_is_read() {
        let _guard = TEST_SERIAL
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let response = round_trip(&post("/pair", "evil.example", "{}"));
        assert_eq!(status_line(&response), "HTTP/1.1 403 Forbidden");
    }

    #[test]
    fn only_post_is_routed() {
        let _guard = TEST_SERIAL
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let response = round_trip("GET /pair HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert_eq!(status_line(&response), "HTTP/1.1 404 Not Found");
    }

    #[test]
    fn an_unknown_route_is_not_found() {
        let _guard = TEST_SERIAL
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let response = round_trip(&post("/control", "127.0.0.1", "{}"));
        assert_eq!(status_line(&response), "HTTP/1.1 404 Not Found");
    }

    #[test]
    fn pairing_without_a_window_is_not_found() {
        let _guard = TEST_SERIAL
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *pairing() = None;
        let response = round_trip(&post("/pair", "127.0.0.1", r#"{"code":"48219037"}"#));
        assert_eq!(status_line(&response), "HTTP/1.1 404 Not Found");
    }

    #[test]
    fn a_malformed_observe_body_is_refused() {
        let _guard = TEST_SERIAL
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let response = round_trip(&post("/observe", "127.0.0.1", "not json"));
        assert_eq!(status_line(&response), "HTTP/1.1 400 Bad Request");
    }

    #[test]
    fn an_unknown_token_is_unauthorized() {
        let _guard = TEST_SERIAL
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let body = format!(
            r#"{{"token":"{}","apiVersion":1,"site":"meet.google.com","observations":[{{"atMs":1,"roster":[],"floor":null,"localSpeaking":false}}]}}"#,
            "a".repeat(64)
        );
        let response = round_trip(&post("/observe", "127.0.0.1", &body));
        assert_eq!(status_line(&response), "HTTP/1.1 401 Unauthorized");
    }

    #[test]
    fn a_body_over_the_cap_is_refused() {
        let _guard = TEST_SERIAL
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let request = format!(
            "POST /observe HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY_BYTES + 1
        );
        let response = round_trip(&request);
        assert_eq!(status_line(&response), "HTTP/1.1 413 Content Too Large");
    }

    #[test]
    fn a_paired_extension_can_observe_and_revocation_stops_it() {
        let _guard = TEST_SERIAL
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let folder =
            std::env::temp_dir().join(format!("hex-browser-listener-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let tokens = folder.join(TOKENS_FILE);
        *TEST_TOKENS_PATH.lock().unwrap() = Some(tokens.clone());
        *pairing() = Some(PairingWindow {
            code_sha256: sha256_hex("48219037"),
            expires: Instant::now() + PAIR_TTL,
            attempts: 0,
        });

        let paired = round_trip(&post("/pair", "127.0.0.1", r#"{"code":"48219037"}"#));
        assert_eq!(status_line(&paired), "HTTP/1.1 200 OK");
        let body = paired.split("\r\n\r\n").nth(1).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(body).unwrap();
        let token = parsed["token"].as_str().unwrap().to_owned();
        assert_eq!(parsed["apiVersion"], 1);
        assert!(valid_hash(&token));
        let saved = fs::read_to_string(&tokens).unwrap();
        assert!(!saved.contains(&token));
        assert!(saved.contains(&sha256_hex(&token)));

        let observe = format!(
            r#"{{"token":"{token}","apiVersion":1,"site":"meet.google.com","observations":[{{"atMs":1,"roster":[],"floor":null,"localSpeaking":false}}]}}"#
        );
        let observed = round_trip(&post("/observe", "127.0.0.1", &observe));
        assert_eq!(status_line(&observed), "HTTP/1.1 200 OK");
        let body = observed.split("\r\n\r\n").nth(1).unwrap();
        assert_eq!(body, r#"{"recording":false}"#);

        revoke_tokens().unwrap();
        assert!(!tokens.exists());
        let rejected = round_trip(&post("/observe", "127.0.0.1", &observe));
        assert_eq!(status_line(&rejected), "HTTP/1.1 401 Unauthorized");

        *TEST_TOKENS_PATH.lock().unwrap() = None;
        let _ = fs::remove_dir_all(&folder);
    }
}

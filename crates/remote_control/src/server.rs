use std::io::Read as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use futures::channel::mpsc::UnboundedSender;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tiny_http::{Header, Method, Request, Response};

use crate::hub::WaitError;
use crate::{
    ActionError, ActionRequest, Hub, InputAnswer, Pairing, PushNotifications, RemoteAction,
};

const LONG_POLL_TIMEOUT: Duration = Duration::from_secs(25);
const ACTION_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(250);
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_secs(1);
const MAX_ACTIVE_REQUESTS: usize = 16;
const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_MESSAGE_BYTES: usize = 16 * 1024;
const MAX_REQUEST_ID_BYTES: usize = 64;
const BIND_ATTEMPTS: u32 = 10;
const BIND_RETRY_DELAY: Duration = Duration::from_millis(200);

const INDEX_HTML: &str = include_str!("../web/index.html");
const MANIFEST: &str = include_str!("../web/manifest.webmanifest");
const ICON_SVG: &str = include_str!("../web/icon.svg");
const FIGTREE_WOFF2: &[u8] = include_bytes!("../web/figtree.woff2");
const SERVICE_WORKER: &str = include_str!("../web/service-worker.js");

/// The HTTP server. It listens on loopback only: `tailscale serve` is the only way in from
/// other devices. Dropping it stops accepting connections within [`ACCEPT_POLL_INTERVAL`].
pub struct RemoteControlServer {
    port: u16,
    stop: Arc<AtomicBool>,
}

struct ServerContext {
    hub: Arc<Hub>,
    pairing: Arc<Pairing>,
    push: Arc<PushNotifications>,
    actions: UnboundedSender<ActionRequest>,
}

impl RemoteControlServer {
    /// Binds the port and starts the accept thread. Blocks for up to two seconds while a
    /// previous server on the same port shuts down, so call it off the UI thread.
    pub fn start(
        port: u16,
        hub: Arc<Hub>,
        pairing: Arc<Pairing>,
        push: Arc<PushNotifications>,
        actions: UnboundedSender<ActionRequest>,
    ) -> Result<Self> {
        let address = format!("127.0.0.1:{port}");
        let mut attempt = 0;
        let server = loop {
            attempt += 1;
            match tiny_http::Server::http(&address) {
                Ok(server) => break server,
                Err(error) if attempt >= BIND_ATTEMPTS => {
                    return Err(anyhow!(error)).context(format!("failed to listen on {address}"));
                }
                Err(_) => std::thread::sleep(BIND_RETRY_DELAY),
            }
        };
        let stop = Arc::new(AtomicBool::new(false));
        let context = Arc::new(ServerContext {
            hub,
            pairing,
            push,
            actions,
        });
        std::thread::Builder::new()
            .name("remote-control-accept".to_string())
            .spawn({
                let stop = stop.clone();
                move || accept_loop(server, context, stop)
            })
            .context("failed to start the remote control thread")?;
        Ok(Self { port, stop })
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for RemoteControlServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

struct ActiveRequestGuard(Arc<AtomicUsize>);

impl Drop for ActiveRequestGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn accept_loop(server: tiny_http::Server, context: Arc<ServerContext>, stop: Arc<AtomicBool>) {
    let active_requests = Arc::new(AtomicUsize::new(0));
    while !stop.load(Ordering::SeqCst) {
        let request = match server.recv_timeout(ACCEPT_POLL_INTERVAL) {
            Ok(Some(request)) => request,
            Ok(None) => continue,
            Err(error) => {
                log::error!("remote control: failed to accept a request: {error}");
                std::thread::sleep(ACCEPT_ERROR_BACKOFF);
                continue;
            }
        };
        if active_requests.fetch_add(1, Ordering::SeqCst) >= MAX_ACTIVE_REQUESTS {
            active_requests.fetch_sub(1, Ordering::SeqCst);
            respond(
                request,
                error_reply(503, "Troppe richieste aperte, riprova."),
            );
            continue;
        }
        let guard = ActiveRequestGuard(active_requests.clone());
        let context = context.clone();
        // If the thread cannot start, the closure is dropped: the guard releases its slot and
        // tiny_http answers the dropped request with a 500.
        let spawned = std::thread::Builder::new()
            .name("remote-control-request".to_string())
            .spawn(move || {
                let _guard = guard;
                handle(request, &context);
            });
        if let Err(error) = spawned {
            log::error!("remote control: failed to start a request thread: {error}");
        }
    }
}

struct Reply {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
    headers: Vec<(&'static str, String)>,
}

fn respond(request: Request, reply: Reply) {
    // Bodies are always fully in memory, so send Content-Length instead of letting
    // tiny_http switch to chunked encoding for anything over 32 KiB (like the page).
    let mut response = Response::from_data(reply.body)
        .with_status_code(reply.status)
        .with_chunked_threshold(usize::MAX);
    let mut headers = vec![
        ("Content-Type", reply.content_type.to_string()),
        ("X-Content-Type-Options", "nosniff".to_string()),
        ("Referrer-Policy", "no-referrer".to_string()),
    ];
    headers.extend(reply.headers);
    for (name, value) in headers {
        match Header::from_bytes(name.as_bytes(), value.as_bytes()) {
            Ok(header) => response.add_header(header),
            Err(()) => log::error!("remote control: invalid header {name}"),
        }
    }
    if let Err(error) = request.respond(response) {
        log::debug!("remote control: client went away: {error}");
    }
}

fn handle(mut request: Request, context: &ServerContext) {
    let reply = route(&mut request, context);
    respond(request, reply);
}

fn route(request: &mut Request, context: &ServerContext) -> Reply {
    let url = request.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((url.as_str(), ""));
    let method = request.method().clone();

    match (&method, path) {
        (Method::Get, "/" | "/index.html") => {
            return static_asset(request, INDEX_HTML.as_bytes(), "text/html; charset=utf-8");
        }
        (Method::Get, "/manifest.webmanifest") => {
            return static_asset(request, MANIFEST.as_bytes(), "application/manifest+json");
        }
        (Method::Get, "/icon.svg") => {
            return static_asset(request, ICON_SVG.as_bytes(), "image/svg+xml");
        }
        (Method::Get, "/figtree.woff2") => {
            return static_asset(request, FIGTREE_WOFF2, "font/woff2");
        }
        (Method::Get, "/service-worker.js") => {
            return static_asset(
                request,
                SERVICE_WORKER.as_bytes(),
                "text/javascript; charset=utf-8",
            );
        }
        (Method::Post, "/api/pair") => return pair(request, context),
        _ => {}
    }

    let Some(rest) = path.strip_prefix("/api/") else {
        return error_reply(404, "Pagina non trovata.");
    };
    let Some(token) = authorized_token(request, context) else {
        return error_reply(401, "Dispositivo non abbinato.");
    };

    let segments: Vec<&str> = rest.split('/').collect();
    match (&method, segments.as_slice()) {
        (Method::Get, ["push", "key"]) => json_reply(
            200,
            &PushKeyReply {
                public_key: context.push.public_key(),
            },
        ),
        (Method::Post, ["push", "subscription"]) => {
            let subscription: serde_json::Value = match read_json(request) {
                Ok(subscription) => subscription,
                Err(reply) => return reply,
            };
            match context.push.subscribe(&token, subscription) {
                Ok(()) => json_reply(200, &OkBody { ok: true }),
                Err(message) => error_reply(400, &message),
            }
        }
        (Method::Delete, ["push", "subscription"]) => match context.push.unsubscribe(&token) {
            Ok(()) => json_reply(200, &OkBody { ok: true }),
            Err(error) => {
                log::error!("remote control: {error:#}");
                error_reply(500, "Zed non è riuscito a togliere l'iscrizione.")
            }
        },
        (Method::Get, ["conversations"]) => {
            let since = query_number(query, "since").unwrap_or(0);
            match context.hub.wait_for_list(since, LONG_POLL_TIMEOUT) {
                Ok(Some(list)) => json_reply(200, &list),
                Ok(None) => no_change(),
                Err(error) => wait_error_reply(error),
            }
        }
        (Method::Get, ["conversations", id]) => {
            let Some(id) = decode_segment(id) else {
                return error_reply(400, "Indirizzo non valido.");
            };
            if let Some(before) = query_number(query, "before") {
                let before = usize::try_from(before).unwrap_or(usize::MAX);
                return match context.hub.older_entries(&id, before) {
                    Ok(response) => json_reply(200, &response),
                    Err(error) => wait_error_reply(error),
                };
            }
            let since = query_number(query, "since").unwrap_or(0);
            match context
                .hub
                .wait_for_conversation(&id, since, LONG_POLL_TIMEOUT)
            {
                Ok(Some(response)) => json_reply(200, &response),
                Ok(None) => no_change(),
                Err(error) => wait_error_reply(error),
            }
        }
        (Method::Post, ["conversations", id, "message"]) => {
            let Some(id) = decode_segment(id) else {
                return error_reply(400, "Indirizzo non valido.");
            };
            send_message(request, context, id)
        }
        (Method::Post, ["conversations", id, "permission"]) => {
            let Some(id) = decode_segment(id) else {
                return error_reply(400, "Indirizzo non valido.");
            };
            let body: PermissionBody = match read_json(request) {
                Ok(body) => body,
                Err(reply) => return reply,
            };
            dispatch(
                context,
                RemoteAction::ResolvePermission {
                    conversation_id: id,
                    permission_request_id: body.request_id,
                    allow: body.allow,
                },
            )
        }
        (Method::Post, ["conversations", id, "input"]) => {
            let Some(id) = decode_segment(id) else {
                return error_reply(400, "Indirizzo non valido.");
            };
            answer_input(request, context, id)
        }
        (Method::Post, ["conversations", id, "stop"]) => {
            let Some(id) = decode_segment(id) else {
                return error_reply(400, "Indirizzo non valido.");
            };
            dispatch(
                context,
                RemoteAction::Stop {
                    conversation_id: id,
                },
            )
        }
        _ => error_reply(404, "Pagina non trovata."),
    }
}

#[derive(Deserialize)]
struct PairBody {
    code: String,
    device_name: String,
}

#[derive(Serialize)]
struct PairReply {
    token: String,
}

#[derive(Deserialize)]
struct MessageBody {
    request_id: String,
    text: String,
}

#[derive(Deserialize)]
struct PermissionBody {
    request_id: String,
    allow: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum InputChoice {
    Submit,
    Decline,
    Cancel,
}

#[derive(Deserialize)]
struct InputBody {
    input_id: String,
    action: InputChoice,
    #[serde(default)]
    values: serde_json::Map<String, serde_json::Value>,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    error: &'a str,
}

#[derive(Serialize)]
struct PushKeyReply<'a> {
    public_key: &'a str,
}

#[derive(Serialize)]
struct OkBody {
    ok: bool,
}

fn pair(request: &mut Request, context: &ServerContext) -> Reply {
    let body: PairBody = match read_json(request) {
        Ok(body) => body,
        Err(reply) => return reply,
    };
    match context.pairing.redeem(&body.code, &body.device_name) {
        Ok(token) => json_reply(200, &PairReply { token }),
        Err(error) => {
            let status = match error {
                crate::PairingError::Storage(_) => 500,
                crate::PairingError::TooManyAttempts => 429,
                _ => 403,
            };
            error_reply(status, error.message())
        }
    }
}

fn answer_input(request: &mut Request, context: &ServerContext, conversation_id: String) -> Reply {
    let body: InputBody = match read_json(request) {
        Ok(body) => body,
        Err(reply) => return reply,
    };
    if body.input_id.is_empty() || body.input_id.len() > MAX_REQUEST_ID_BYTES {
        return error_reply(400, "Richiesta non valida.");
    }
    let answer = match body.action {
        InputChoice::Submit => InputAnswer::Submit(body.values),
        InputChoice::Decline => InputAnswer::Decline,
        InputChoice::Cancel => InputAnswer::Cancel,
    };
    dispatch(
        context,
        RemoteAction::AnswerInput {
            conversation_id,
            input_id: body.input_id,
            answer,
        },
    )
}

fn send_message(request: &mut Request, context: &ServerContext, conversation_id: String) -> Reply {
    let body: MessageBody = match read_json(request) {
        Ok(body) => body,
        Err(reply) => return reply,
    };
    let text = body.text.trim();
    if text.is_empty() {
        return error_reply(400, "Il messaggio è vuoto.");
    }
    if text.len() > MAX_MESSAGE_BYTES {
        return error_reply(413, "Il messaggio è troppo lungo.");
    }
    if body.request_id.is_empty() || body.request_id.len() > MAX_REQUEST_ID_BYTES {
        return error_reply(400, "Richiesta non valida.");
    }
    if !context
        .hub
        .reserve_request_id(&conversation_id, &body.request_id)
    {
        return json_reply(200, &OkBody { ok: true });
    }
    let (reply, outcome) = dispatch_with_outcome(
        context,
        RemoteAction::SendMessage {
            conversation_id: conversation_id.clone(),
            text: text.to_string(),
        },
    );
    // After a timeout Zed may still deliver the message, so the id stays reserved and a retry
    // cannot send it twice; only a definite failure frees it.
    if outcome == DispatchOutcome::Failed {
        context
            .hub
            .release_request_id(&conversation_id, &body.request_id);
    }
    reply
}

#[derive(PartialEq, Eq)]
enum DispatchOutcome {
    Applied,
    Failed,
    Unknown,
}

fn dispatch(context: &ServerContext, action: RemoteAction) -> Reply {
    dispatch_with_outcome(context, action).0
}

fn dispatch_with_outcome(
    context: &ServerContext,
    action: RemoteAction,
) -> (Reply, DispatchOutcome) {
    let (reply_sender, reply_receiver) = std::sync::mpsc::sync_channel(1);
    if context
        .actions
        .unbounded_send(ActionRequest {
            action,
            reply: reply_sender,
        })
        .is_err()
    {
        return (
            error_reply(503, "Il remote control si sta spegnendo."),
            DispatchOutcome::Failed,
        );
    }
    match reply_receiver.recv_timeout(ACTION_TIMEOUT) {
        Ok(Ok(())) => (
            json_reply(200, &OkBody { ok: true }),
            DispatchOutcome::Applied,
        ),
        Ok(Err(ActionError::NotFound)) => (
            error_reply(
                404,
                "Conversazione non trovata: forse è stata chiusa sul PC.",
            ),
            DispatchOutcome::Failed,
        ),
        Ok(Err(ActionError::Conflict(message))) => {
            (error_reply(409, &message), DispatchOutcome::Failed)
        }
        Ok(Err(ActionError::Failed(message))) => {
            (error_reply(500, &message), DispatchOutcome::Failed)
        }
        Err(_) => (
            error_reply(503, "Zed non ha risposto in tempo: controlla sul PC."),
            DispatchOutcome::Unknown,
        ),
    }
}

fn authorized_token(request: &Request, context: &ServerContext) -> Option<String> {
    request
        .headers()
        .iter()
        .find(|header| header.field.equiv("Authorization"))
        .and_then(|header| header.value.as_str().strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|token| context.pairing.is_authorized(token))
        .map(str::to_string)
}

fn read_json<T: serde::de::DeserializeOwned>(request: &mut Request) -> Result<T, Reply> {
    if request
        .body_length()
        .is_some_and(|length| length > MAX_BODY_BYTES)
    {
        return Err(error_reply(413, "Richiesta troppo grande."));
    }
    let mut body = Vec::new();
    let limit = u64::try_from(MAX_BODY_BYTES + 1).unwrap_or(u64::MAX);
    if let Err(error) = request.as_reader().take(limit).read_to_end(&mut body) {
        log::debug!("remote control: failed to read request body: {error}");
        return Err(error_reply(400, "Richiesta incompleta."));
    }
    if body.len() > MAX_BODY_BYTES {
        return Err(error_reply(413, "Richiesta troppo grande."));
    }
    serde_json::from_slice(&body).map_err(|_| error_reply(400, "Richiesta non valida."))
}

/// `worker-src` is explicit because it otherwise falls back to `script-src`, which allows only
/// inline scripts and so blocks the service worker that notifications need.
const PAGE_CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
     img-src 'self' data:; connect-src 'self'; worker-src 'self'; base-uri 'none'; \
     frame-ancestors 'none'";

fn static_asset(request: &Request, content: &'static [u8], content_type: &'static str) -> Reply {
    let is_page = content_type.starts_with("text/html");
    let mut digest = Sha256::new();
    digest.update(content);
    if is_page {
        // Browsers keep the cached policy on a 304, so a new policy needs a new tag.
        digest.update(PAGE_CONTENT_SECURITY_POLICY);
    }
    let digest = digest.finalize();
    let tag: String = digest
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let etag = format!("\"{tag}\"");
    let not_modified = request
        .headers()
        .iter()
        .any(|header| header.field.equiv("If-None-Match") && header.value.as_str() == etag);
    let mut headers = vec![("ETag", etag), ("Cache-Control", "no-cache".to_string())];
    if is_page {
        headers.push((
            "Content-Security-Policy",
            PAGE_CONTENT_SECURITY_POLICY.to_string(),
        ));
    }
    Reply {
        status: if not_modified { 304 } else { 200 },
        content_type,
        body: if not_modified {
            Vec::new()
        } else {
            content.to_vec()
        },
        headers,
    }
}

fn json_reply<T: Serialize>(status: u16, value: &T) -> Reply {
    match serde_json::to_vec(value) {
        Ok(body) => Reply {
            status,
            content_type: "application/json",
            body,
            headers: vec![("Cache-Control", "no-store".to_string())],
        },
        Err(error) => {
            log::error!("remote control: failed to serialize a response: {error}");
            Reply {
                status: 500,
                content_type: "application/json",
                body: br#"{"error":"Errore interno."}"#.to_vec(),
                headers: Vec::new(),
            }
        }
    }
}

fn error_reply(status: u16, message: &str) -> Reply {
    json_reply(status, &ErrorBody { error: message })
}

fn no_change() -> Reply {
    Reply {
        status: 204,
        content_type: "application/json",
        body: Vec::new(),
        headers: vec![("Cache-Control", "no-store".to_string())],
    }
}

fn wait_error_reply(error: WaitError) -> Reply {
    match error {
        WaitError::NotFound => error_reply(
            404,
            "Conversazione non trovata: forse è stata chiusa sul PC.",
        ),
        WaitError::Closed => error_reply(503, "Il remote control è stato spento."),
    }
}

fn query_number(query: &str, key: &str) -> Option<u64> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(name, _)| *name == key)
        .and_then(|(_, value)| value.parse().ok())
}

fn decode_segment(segment: &str) -> Option<String> {
    let decoded = urlencoding::decode(segment).ok()?.into_owned();
    (!decoded.is_empty()).then_some(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConversationStatus, ConversationSummary};
    use futures::StreamExt as _;
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::net::TcpStream;

    struct Fixture {
        server: RemoteControlServer,
        hub: Arc<Hub>,
        push: Arc<PushNotifications>,
        token: String,
        directory: std::path::PathBuf,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.hub.close();
            std::fs::remove_dir_all(&self.directory).ok();
        }
    }

    fn fixture(
        port: u16,
    ) -> Result<(
        Fixture,
        futures::channel::mpsc::UnboundedReceiver<ActionRequest>,
    )> {
        let directory = std::env::temp_dir().join(format!(
            "remote_control_server_{port}_{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&directory).ok();
        let pairing = Arc::new(Pairing::load(&directory)?);
        let push = Arc::new(PushNotifications::load(&directory)?);
        let code = pairing.start_pairing();
        let token = pairing
            .redeem(&code, "test")
            .map_err(|error| anyhow!("{error:?}"))?;
        let hub = Arc::new(Hub::new());
        hub.set_conversations(vec![ConversationSummary {
            id: "sessione/1".to_string(),
            title: "Prova".to_string(),
            project: "zed".to_string(),
            status: ConversationStatus::Idle,
            permission: None,
            input: None,
        }]);
        let (sender, receiver) = futures::channel::mpsc::unbounded();
        let server = RemoteControlServer::start(port, hub.clone(), pairing, push.clone(), sender)?;
        Ok((
            Fixture {
                server,
                hub,
                push,
                token,
                directory,
            },
            receiver,
        ))
    }

    fn http(port: u16, request: &str) -> Result<(u16, String)> {
        let mut stream = TcpStream::connect(("127.0.0.1", port))?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.write_all(request.as_bytes())?;
        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        reader.read_line(&mut status_line)?;
        let status = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .context("missing status")?;
        let mut content_length = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line)?;
            if line.trim().is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                content_length = value.trim().parse()?;
            }
        }
        let mut body = vec![0; content_length];
        reader.read_exact(&mut body)?;
        Ok((status, String::from_utf8(body)?))
    }

    fn get(port: u16, path: &str, token: Option<&str>) -> Result<(u16, String)> {
        let authorization = token
            .map(|token| format!("Authorization: Bearer {token}\r\n"))
            .unwrap_or_default();
        http(
            port,
            &format!(
                "GET {path} HTTP/1.1\r\nHost: localhost\r\n{authorization}Connection: close\r\n\r\n"
            ),
        )
    }

    fn post(port: u16, path: &str, token: &str, body: &str) -> Result<(u16, String)> {
        http(
            port,
            &format!(
                "POST {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\n\
                 Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ),
        )
    }

    #[test]
    fn serves_page_and_requires_a_token() -> Result<()> {
        let (fixture, _receiver) = fixture(47401)?;
        let port = fixture.server.port();
        let (status, body) = get(port, "/", None)?;
        assert_eq!(status, 200);
        assert!(body.contains("<html"));
        assert_eq!(get(port, "/api/conversations", None)?.0, 401);
        assert_eq!(get(port, "/api/conversations", Some("sbagliato"))?.0, 401);
        let (status, body) = get(port, "/api/conversations", Some(&fixture.token))?;
        assert_eq!(status, 200);
        assert!(body.contains("Prova"));
        let (status, _) = get(
            port,
            "/api/conversations/sessione%2F1",
            Some(&fixture.token),
        )?;
        assert_eq!(status, 200);
        assert_eq!(
            get(port, "/api/conversations/altra", Some(&fixture.token))?.0,
            404
        );
        Ok(())
    }

    #[test]
    fn duplicate_messages_reach_zed_once() -> Result<()> {
        let (fixture, mut receiver) = fixture(47402)?;
        let port = fixture.server.port();
        let responder = std::thread::spawn(move || {
            let mut received = Vec::new();
            while let Some(request) = futures::executor::block_on(receiver.next()) {
                received.push(request.action.clone());
                request.reply.send(Ok(())).ok();
            }
            received
        });
        let body = r#"{"request_id":"r1","text":"ciao"}"#;
        assert_eq!(
            post(
                port,
                "/api/conversations/sessione%2F1/message",
                &fixture.token,
                body
            )?
            .0,
            200
        );
        assert_eq!(
            post(
                port,
                "/api/conversations/sessione%2F1/message",
                &fixture.token,
                body
            )?
            .0,
            200
        );
        assert_eq!(
            post(
                port,
                "/api/conversations/sessione%2F1/message",
                &fixture.token,
                r#"{"request_id":"r2","text":"   "}"#
            )?
            .0,
            400
        );
        drop(fixture);
        let received = responder
            .join()
            .map_err(|_| anyhow!("responder panicked"))?;
        assert_eq!(
            received,
            vec![RemoteAction::SendMessage {
                conversation_id: "sessione/1".to_string(),
                text: "ciao".to_string(),
            }]
        );
        Ok(())
    }

    #[test]
    fn input_answers_reach_zed() -> Result<()> {
        let (fixture, mut receiver) = fixture(47404)?;
        let port = fixture.server.port();
        let responder = std::thread::spawn(move || {
            let mut received = Vec::new();
            while let Some(request) = futures::executor::block_on(receiver.next()) {
                received.push(request.action.clone());
                request.reply.send(Ok(())).ok();
            }
            received
        });
        let path = "/api/conversations/sessione%2F1/input";
        let submit = r#"{"input_id":"e1","action":"submit","values":{"scelta":"a","altro":true}}"#;
        assert_eq!(post(port, path, &fixture.token, submit)?.0, 200);
        assert_eq!(
            post(
                port,
                path,
                &fixture.token,
                r#"{"input_id":"e1","action":"decline"}"#
            )?
            .0,
            200
        );
        assert_eq!(
            post(
                port,
                path,
                &fixture.token,
                r#"{"input_id":"","action":"cancel"}"#
            )?
            .0,
            400
        );
        drop(fixture);
        let received = responder
            .join()
            .map_err(|_| anyhow!("responder panicked"))?;
        let mut values = serde_json::Map::new();
        values.insert("scelta".to_string(), serde_json::Value::from("a"));
        values.insert("altro".to_string(), serde_json::Value::from(true));
        assert_eq!(
            received,
            vec![
                RemoteAction::AnswerInput {
                    conversation_id: "sessione/1".to_string(),
                    input_id: "e1".to_string(),
                    answer: InputAnswer::Submit(values),
                },
                RemoteAction::AnswerInput {
                    conversation_id: "sessione/1".to_string(),
                    input_id: "e1".to_string(),
                    answer: InputAnswer::Decline,
                },
            ]
        );
        Ok(())
    }

    #[test]
    fn phones_subscribe_to_notifications() -> Result<()> {
        let (fixture, _receiver) = fixture(47405)?;
        let port = fixture.server.port();

        let (status, body) = get(port, "/api/push/key", Some(&fixture.token))?;
        assert_eq!(status, 200);
        let key: serde_json::Value = serde_json::from_str(&body)?;
        assert_eq!(key["public_key"], fixture.push.public_key());
        let (status, _) = get(port, "/api/push/key", None)?;
        assert_eq!(status, 401);

        let subscription = serde_json::json!({
            "endpoint": "https://web.push.apple.com/prova",
            "expirationTime": null,
            "keys": {
                "p256dh": "BLn9b-VR0ca83knDNZ32dCHGyjJp-1riX9ZTN40MqV8K_LpQmLqxC_DoHvqvFXO_nGdAB4W9dogZb_sM-uV4JbY",
                "auth": "_ordMnz7uTCmrpBTeUV4Bw",
            },
        })
        .to_string();
        let (status, _) = post(
            port,
            "/api/push/subscription",
            &fixture.token,
            &subscription,
        )?;
        assert_eq!(status, 200);
        assert!(fixture.push.has_subscriptions());

        let (status, _) = post(port, "/api/push/subscription", &fixture.token, "{}")?;
        assert_eq!(status, 400);

        let (status, _) = http(
            port,
            &format!(
                "DELETE /api/push/subscription HTTP/1.1\r\nHost: localhost\r\n\
                 Authorization: Bearer {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                fixture.token
            ),
        )?;
        assert_eq!(status, 200);
        assert!(!fixture.push.has_subscriptions());

        let (status, body) = get(port, "/service-worker.js", None)?;
        assert_eq!(status, 200);
        assert!(body.contains("push"));
        Ok(())
    }

    #[test]
    fn page_policy_allows_the_service_worker() -> Result<()> {
        let (fixture, _receiver) = fixture(47406)?;
        let mut stream = TcpStream::connect(("127.0.0.1", fixture.server.port()))?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
        let mut policy = None;
        for line in BufReader::new(stream).lines() {
            let line = line?;
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-security-policy")
            {
                policy = Some(value.trim().to_string());
            }
        }
        let policy = policy.context("missing content security policy")?;
        assert!(
            policy
                .split(';')
                .any(|directive| directive.trim() == "worker-src 'self'"),
            "{policy}"
        );
        Ok(())
    }

    #[test]
    fn rejects_oversized_bodies() -> Result<()> {
        let (fixture, _receiver) = fixture(47403)?;
        let port = fixture.server.port();
        let text = "a".repeat(MAX_BODY_BYTES + 10);
        let body = format!(r#"{{"request_id":"r1","text":"{text}"}}"#);
        assert_eq!(
            post(
                port,
                "/api/conversations/sessione%2F1/message",
                &fixture.token,
                &body
            )?
            .0,
            413
        );
        Ok(())
    }
}

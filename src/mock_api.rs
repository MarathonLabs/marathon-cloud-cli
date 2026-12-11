//! A stand-in for the Marathon Cloud API in tests: a local HTTP server that answers requests
//! with canned replies by method and path, and records the requests it handled. Also the log of
//! the test binary, as `marathon-cloud -vvvv` would print it.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use crate::secrets::RedactingLogger;

use reqwest::StatusCode;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};

/// How the server answers a request.
#[derive(Clone)]
pub(crate) enum Reply {
    /// A response with this status and body.
    Status(u16, String),
    /// The reply after a delay, as from a server that takes that long to handle the request.
    Delay(Duration, Box<Reply>),
    /// A redirect with this status to this URL.
    Redirect(u16, String),
    /// Closes the connection without answering.
    Disconnect,
}

impl Reply {
    pub(crate) fn json(status: u16, body: &str) -> Self {
        Reply::Status(status, body.to_owned())
    }

    pub(crate) fn no_content() -> Self {
        Reply::Status(204, String::new())
    }

    pub(crate) fn after(self, delay: Duration) -> Self {
        Reply::Delay(delay, Box::new(self))
    }
}

/// A request the server handled. A delayed one counts as handled once its delay is over.
#[derive(Clone, Debug)]
pub(crate) struct Request {
    /// Method and path, without the query: `GET /v1/run/run-1`.
    pub(crate) route: String,
    /// The path and the query, as requested.
    pub(crate) target: String,
    /// The `X-API-Key` header.
    pub(crate) api_key_header: Option<String>,
    /// The `api_key` query parameter.
    pub(crate) api_key_query: Option<String>,
    pub(crate) authorization: Option<String>,
    /// The body, as text.
    pub(crate) body: String,
}

pub(crate) struct MockApi {
    pub(crate) base_url: String,
    requests: Arc<Mutex<Vec<Request>>>,
    server: JoinHandle<()>,
}

impl MockApi {
    /// Starts a server that answers the requests to each route with its reply, and the requests
    /// to any other route with a 404.
    pub(crate) async fn start(routes: impl IntoIterator<Item = (&'static str, Reply)>) -> Self {
        let routes: Arc<HashMap<_, _>> = Arc::new(routes.into_iter().collect());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let server = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(answer(socket, routes.clone(), recorded.clone()));
            }
        });
        Self {
            base_url,
            requests,
            server,
        }
    }

    pub(crate) fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    /// The routes of the requests handled so far, in order.
    pub(crate) fn routes(&self) -> Vec<String> {
        self.requests().into_iter().map(|r| r.route).collect()
    }

    /// The routes of the requests handled so far, in order, each with where it carried
    /// `api_key`: `GET /v1/run/run-1 header`, or `query`, `both`, `none`.
    pub(crate) fn keyed(&self, api_key: &str) -> Vec<String> {
        let keyed = |request: Request| {
            let in_header = request.api_key_header.as_deref() == Some(api_key);
            let in_query = request.api_key_query.as_deref() == Some(api_key);
            let carried = match (in_header, in_query) {
                (true, false) => "header",
                (false, true) => "query",
                (true, true) => "both",
                (false, false) => "none",
            };
            format!("{} {carried}", request.route)
        };
        self.requests().into_iter().map(keyed).collect()
    }
}

impl Drop for MockApi {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn answer(
    mut socket: TcpStream,
    routes: Arc<HashMap<&'static str, Reply>>,
    requests: Arc<Mutex<Vec<Request>>>,
) {
    let Some(request) = read_request(&mut socket).await else {
        return;
    };
    let mut reply = routes
        .get(request.route.as_str())
        .cloned()
        .unwrap_or(Reply::Status(404, String::new()));
    while let Reply::Delay(delay, delayed) = reply {
        tokio::time::sleep(delay).await;
        reply = *delayed;
    }
    requests.lock().unwrap().push(request);

    match reply {
        Reply::Status(status, body) => {
            let reason = StatusCode::from_u16(status)
                .ok()
                .and_then(|s| s.canonical_reason())
                .unwrap_or("");
            let content_length = match status {
                204 => String::new(),
                _ => format!("Content-Length: {}\r\n", body.len()),
            };
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n{content_length}Connection: close\r\n\r\n{body}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }
        Reply::Redirect(status, location) => {
            let reason = StatusCode::from_u16(status)
                .ok()
                .and_then(|s| s.canonical_reason())
                .unwrap_or("");
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }
        Reply::Delay(..) => unreachable!("delays are over"),
        Reply::Disconnect => {}
    }
}

/// A `log` backend that keeps each record as `LEVEL target: message`.
#[derive(Default)]
pub(crate) struct LogCapture(Mutex<Vec<String>>);

impl LogCapture {
    pub(crate) fn lines(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

impl log::Log for LogCapture {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        let line = format!("{} {}: {}", record.level(), record.target(), record.args());
        self.0.lock().unwrap().push(line);
    }

    fn flush(&self) {}
}

/// The log of the whole test binary from the first call on, at the most verbose level and through
/// the redacting logger, as `marathon-cloud -vvvv` prints it.
pub(crate) fn logs() -> &'static LogCapture {
    static LOGGER: OnceLock<&'static RedactingLogger<LogCapture>> = OnceLock::new();
    let logger = LOGGER.get_or_init(|| {
        let logger = Box::leak(Box::new(RedactingLogger(LogCapture::default())));
        log::set_logger(logger).expect("the only logger of the tests");
        log::set_max_level(log::LevelFilter::Trace);
        logger
    });
    &logger.0
}

/// Reads a request, including its body, and returns its route and where it carries credentials.
async fn read_request(socket: &mut TcpStream) -> Option<Request> {
    let mut data = Vec::new();
    let mut buffer = [0; 4096];
    let head_length = loop {
        let read = socket.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..read]);
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break end + 4;
        }
    };

    let head = String::from_utf8_lossy(&data[..head_length]).into_owned();
    let mut lines = head.lines();
    let mut request_line = lines.next()?.split(' ');
    let (method, target) = (request_line.next()?, request_line.next()?);
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let api_key_query = url::form_urlencoded::parse(query.as_bytes())
        .find(|(name, _)| name == "api_key")
        .map(|(_, value)| value.into_owned());
    let mut content_length = 0;
    let mut api_key_header = None;
    let mut authorization = None;
    for (name, value) in lines.filter_map(|line| line.split_once(':')) {
        if name.eq_ignore_ascii_case("content-length") {
            content_length = value.trim().parse().ok()?;
        } else if name.eq_ignore_ascii_case("x-api-key") {
            api_key_header = Some(value.trim().to_owned());
        } else if name.eq_ignore_ascii_case("authorization") {
            authorization = Some(value.trim().to_owned());
        }
    }

    while data.len() - head_length < content_length {
        let read = socket.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..read]);
    }
    let body = String::from_utf8_lossy(&data[head_length..]).into_owned();

    Some(Request {
        route: format!("{method} {path}"),
        target: target.to_owned(),
        api_key_header,
        api_key_query,
        authorization,
        body,
    })
}

//! The `marathon-cloud` binary redacts credentials from its log, at any verbosity, and from the
//! message of a panic, which still exits with code 101.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    process::Command,
    sync::{Arc, Mutex},
    thread,
};

const API_KEY: &str = "binary-test-key-0123456789abcdef";
/// Shaped like a JWT, but never obtained.
const SOME_JWT: &str = "eyJhbGciOiJub25lIn0.eyJzdWIiOiJwYW5pYyJ9.c2ln";
/// How a panic report ends without `RUST_BACKTRACE`.
const NOTE: &str =
    "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n";

#[test]
fn the_most_verbose_log_has_credentials_redacted() {
    let download = download(&with_credentials(), "{}", &["-vvvv"], None);

    assert_eq!(download.code, Some(0), "{}", download.stderr);
    // Each request with the API key in the header, none for a session.
    assert_eq!(
        download.routes,
        [
            "GET /v1/run/run-1 header",
            "GET /v2/artifact/run-1/download-config header",
            "GET /v1/artifact/run-1/ header",
            "GET /v1/artifact header",
        ]
    );
    // The artifact's ID, as simple_logger writes it to stdout after the level.
    let logged =
        "[marathon_cloud::artifacts] run-1/report/allure-results/<redacted>_<redacted>.json";
    assert!(download.stdout.contains(logged), "{}", download.stdout);
    for secret in [API_KEY, SOME_JWT] {
        let printed = format!("{}{}", download.stdout, download.stderr);
        assert!(!printed.contains(secret), "{secret} in {printed}");
    }
}

#[test]
fn a_panic_prints_credentials_redacted_and_exits_with_101() {
    let download = download(&with_credentials(), "not JSON", &[], None);

    let stderr = &download.stderr;
    assert_eq!(download.code, Some(101), "{stderr}");
    assert!(
        stderr.starts_with("\nthread 'main' panicked at "),
        "{stderr}"
    );
    assert!(stderr.contains("artifacts.rs:"), "{stderr}");
    assert!(stderr.contains("Failed to patch file"), "{stderr}");
    assert!(stderr.contains("<redacted>_<redacted>.json"), "{stderr}");
    assert!(stderr.ends_with(NOTE), "{stderr}");
    for secret in [API_KEY, SOME_JWT] {
        assert!(!stderr.contains(secret), "{secret} in {stderr}");
    }
    assert_eq!(download.routes.len(), 4, "{:?}", download.routes);
}

#[test]
fn a_panic_without_credentials_prints_as_by_default() {
    let download = download("result.json", "not JSON", &[], None);

    let stderr = &download.stderr;
    assert_eq!(download.code, Some(101), "{stderr}");
    // Printed by the default hook, which names the thread's ID too, unlike the redacting one.
    assert!(stderr.starts_with("\nthread 'main' ("), "{stderr}");
    assert!(stderr.contains("Failed to patch file"), "{stderr}");
    assert!(stderr.contains("result.json"), "{stderr}");
    assert!(stderr.ends_with(NOTE), "{stderr}");
}

#[test]
fn with_rust_backtrace_1_a_redacted_panic_has_the_default_hook_s_short_backtrace() {
    let redacted = download(&with_credentials(), "not JSON", &[], Some("1"));
    let by_default = download("result.json", "not JSON", &[], Some("1"));

    assert_eq!(redacted.code, Some(101), "{}", redacted.stderr);
    assert!(redacted.stderr.contains("<redacted>_<redacted>.json"));
    // The same panic, so the same frames: from the panic to `main`, without addresses.
    let frames = backtrace(&redacted.stderr);
    assert!(frames.contains("patch_allure_paths"), "{frames}");
    assert!(!frames.contains("0x"), "{frames}");
    assert_eq!(frames, backtrace(&by_default.stderr));
}

#[test]
fn with_rust_backtrace_full_a_redacted_panic_has_a_full_backtrace() {
    let redacted = download(&with_credentials(), "not JSON", &[], Some("full"));
    let by_default = download("result.json", "not JSON", &[], Some("full"));

    assert_eq!(redacted.code, Some(101), "{}", redacted.stderr);
    for stderr in [&redacted.stderr, &by_default.stderr] {
        // Every frame, each with its address, and no note: the panic machinery's frames too,
        // which a short backtrace leaves out. (Not the runtime's, at the bottom of the stack: a
        // stack walk on 32-bit Windows doesn't reach them.)
        let frames = backtrace(stderr);
        let first = frames.lines().next().unwrap_or_default();
        assert!(
            first.starts_with("   0: ") && first.contains("0x"),
            "{stderr}"
        );
        assert!(frames.contains("__rust_end_short_backtrace"), "{stderr}");
        assert!(!stderr.contains("Some details are omitted"), "{stderr}");
    }
}

/// The name of an Allure result that holds credentials.
fn with_credentials() -> String {
    format!("{API_KEY}_{SOME_JWT}.json")
}

/// What follows `stack backtrace:` in a panic's report.
fn backtrace(stderr: &str) -> &str {
    let backtrace = stderr.split_once("stack backtrace:\n");
    backtrace.map_or("", |(_, backtrace)| backtrace)
}

/// What `marathon-cloud download` printed, and the requests the API received meanwhile, each
/// with where it carried the API key: `GET /v1/run/run-1 header`, or `query`, `none`.
struct Download {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    routes: Vec<String>,
}

/// Runs `marathon-cloud <verbosity> download`, with `RUST_BACKTRACE=<backtrace>`, against a
/// stand-in for the API whose run has one artifact: an Allure result named `file_name` with
/// `content`, which patching it after the download parses as JSON. When it isn't, that panics
/// with the result's path in the message.
fn download(
    file_name: &str,
    content: &'static str,
    verbosity: &[&str],
    backtrace: Option<&str>,
) -> Download {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let id = format!("run-1/report/allure-results/{file_name}");
    let listing = format!(r#"[{{"id":"{id}","name":"{file_name}","is_file":true}}]"#);
    let routes = Arc::new(Mutex::new(Vec::new()));
    let received = routes.clone();
    thread::spawn(move || {
        for connection in listener.incoming().flatten() {
            let (listing, received) = (listing.clone(), received.clone());
            thread::spawn(move || answer(connection, &listing, content, &received));
        }
    });
    let output = tempfile::tempdir().unwrap();

    let mut marathon_cloud = Command::new(env!("CARGO_BIN_EXE_marathon-cloud"));
    marathon_cloud
        .args(verbosity)
        .args(["download", "--id", "run-1", "--no-progress-bars"])
        .args(["--api-key", API_KEY, "--base-url", &base_url, "--output"])
        .arg(output.path())
        .env_remove("RUST_LOG");
    match backtrace {
        Some(backtrace) => marathon_cloud.env("RUST_BACKTRACE", backtrace),
        None => marathon_cloud.env_remove("RUST_BACKTRACE"),
    };
    let marathon_cloud = marathon_cloud.output().unwrap();

    let routes = routes.lock().unwrap().clone();
    Download {
        code: marathon_cloud.status.code(),
        stdout: String::from_utf8(marathon_cloud.stdout).unwrap(),
        stderr: String::from_utf8(marathon_cloud.stderr).unwrap(),
        routes,
    }
}

/// Answers the request on `connection` by its method and path, as the API would.
fn answer(mut connection: TcpStream, listing: &str, content: &str, received: &Mutex<Vec<String>>) {
    let Some((route, key_in)) = read_route(&connection) else {
        return;
    };
    let (status, body) = match route.as_str() {
        "GET /v1/run/run-1" => (
            "200 OK",
            r#"{"id":"run-1","state":"passed","completed":"2026-11-28T12:00:00Z"}"#.to_owned(),
        ),
        "GET /v1/artifact/run-1/" => ("200 OK", listing.to_owned()),
        "GET /v1/artifact" => ("200 OK", content.to_owned()),
        // The download config among others, so the download takes the legacy path.
        _ => ("404 Not Found", String::new()),
    };
    received.lock().unwrap().push(format!("{route} {key_in}"));
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = connection.write_all(response.as_bytes());
}

/// Reads a request, including its body, and returns its method and path, `GET /v1/run/run-1`,
/// and where it carried the API key: `header`, `query`, `both` or `none`.
fn read_route(connection: &TcpStream) -> Option<(String, &'static str)> {
    let mut reader = BufReader::new(connection);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut request_line = line.split(' ');
    let (method, target) = (request_line.next()?, request_line.next()?);
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let route = format!("{method} {path}");
    let in_query = query.contains(&format!("api_key={API_KEY}"));

    let mut content_length = 0;
    let mut in_header = false;
    loop {
        line.clear();
        reader.read_line(&mut line).ok()?;
        let Some((name, value)) = line.split_once(':') else {
            break; // the blank line that ends the head
        };
        if name.eq_ignore_ascii_case("content-length") {
            content_length = value.trim().parse().ok()?;
        } else if name.eq_ignore_ascii_case("x-api-key") {
            in_header = value.trim() == API_KEY;
        }
    }
    reader.read_exact(&mut vec![0; content_length]).ok()?;
    let key_in = match (in_header, in_query) {
        (true, false) => "header",
        (false, true) => "query",
        (true, true) => "both",
        (false, false) => "none",
    };
    Some((route, key_in))
}

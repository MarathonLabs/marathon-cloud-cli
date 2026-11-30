//! Redaction of credentials from the text the CLI prints.
//!
//! An error can quote what the server sent, and a server or proxy can echo the request, the API
//! key included. Error messages, log records ([`RedactingLogger`]) and panic messages
//! ([`redact_panics`]) pass through [`redact`] before they're printed, which replaces the
//! credentials registered here, JWTs, and the signature of presigned URLs. It also cuts what it
//! returns after [`MAX_PRINTED_LEN`] bytes: it can be given a whole body a server sent, as long
//! as the server liked.
//!
//! What a command outputs from successful responses is printed as the API sent it, unredacted:
//! a run's id and state, the device list, the result file, the names of downloaded files. The
//! threat guarded against is a server or proxy echoing credentials in an error; the API itself
//! putting credentials in successful data is an accepted risk. A failed run's error message,
//! free text describing an error, is redacted nonetheless, as is every log record, whatever it
//! quotes.
//!
//! Another accepted risk, a bounded one: rust-s3, which fetches artifacts from the storage with
//! the temporary credentials of the API's download config, follows up to ten redirects with a
//! client of its own that rust-s3 0.37 lets no one configure. On a redirect to another host the
//! request loses its `Authorization` header, the access key ID and signature, but keeps
//! `x-amz-security-token`, the session token. The credentials are temporary and scoped to the
//! run's files, and the storage's endpoint is the one the API's download config names.

use std::{
    backtrace::Backtrace,
    borrow::Cow,
    ffi::OsStr,
    fmt::Write as _,
    io::Write as _,
    ops::Range,
    panic::{self, Location},
    sync::{LazyLock, PoisonError, RwLock, TryLockError},
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD_INDIFFERENT, Engine};
use regex::Regex;

/// What a credential is replaced with.
pub(crate) const REDACTED: &str = "<redacted>";

/// How many bytes of a redacted text are printed at most.
const MAX_PRINTED_LEN: usize = 4096;

/// What follows a text cut after [`MAX_PRINTED_LEN`] bytes.
const TRUNCATED: &str = "… (truncated)";

/// Credentials that this process obtains (as opposed to the API key it's given) are ignored when
/// shorter: they can't be credentials, and replacing them would mangle the text.
const MIN_SECRET_LEN: usize = 8;

/// The longest JOSE header looked for, base64url-encoded. Real ones have a few dozen bytes.
const MAX_JOSE_HEADER_LEN: usize = 8192;

/// The credentials registered so far.
static SECRETS: RwLock<Vec<String>> = RwLock::new(Vec::new());

/// The signing parameters of a presigned URL, such as an upload URL from the API, whose values
/// let whoever has them make the signed request until it expires.
static PRESIGNED_URL_SIGNATURE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\bX-Amz-(?:Credential|Security-Token|Signature)=([^&\s"'<>)]+)"#)
        .expect("valid regex")
});

/// Registers a credential this process obtained, such as the storage's temporary credentials,
/// so that it's redacted from now on, unless it's shorter than [`MIN_SECRET_LEN`].
pub(crate) fn register(secret: &str) {
    if secret.len() >= MIN_SECRET_LEN {
        add(secret);
    }
}

/// Registers the API key, as is and URL-encoded, the form a server or proxy quoting a URL would
/// echo. Whatever its length: it's the credential the user supplied.
pub(crate) fn register_api_key(api_key: &str) {
    let form_encoded: String = url::form_urlencoded::byte_serialize(api_key.as_bytes()).collect();
    add(api_key);
    add(&form_encoded);
    // The same with a space percent-encoded, as outside a form: a `+` there stands only for a
    // space, since a literal `+` is encoded as `%2B`.
    add(&form_encoded.replace('+', "%20"));
}

/// Adds `secret` to the registry, unless it's empty: an empty one would match everywhere.
fn add(secret: &str) {
    if secret.is_empty() {
        return;
    }
    let mut secrets = SECRETS.write().unwrap_or_else(PoisonError::into_inner);
    if !secrets.iter().any(|known| known == secret) {
        secrets.push(secret.to_owned());
    }
}

/// `text` with the registered credentials, JWTs, and the values of the signing parameters of
/// presigned URLs replaced by [`REDACTED`], and cut after [`MAX_PRINTED_LEN`] bytes. Borrowed
/// when that changes nothing.
pub(crate) fn redact(text: &str) -> Cow<'_, str> {
    redact_with(
        text,
        &SECRETS.read().unwrap_or_else(PoisonError::into_inner),
    )
}

/// The matches of one kind in a text, by start.
type Matches<'a> = Box<dyn Iterator<Item = Range<usize>> + 'a>;

/// [`redact`], with `secrets` as the registered credentials.
///
/// Matches are looked for in `text` only, never in a replacement, and each run of overlapping or
/// adjacent matches becomes a single [`REDACTED`]: a short credential can neither split a longer
/// one nor alter [`REDACTED`], and text made of matches doesn't grow. The matches of all kinds
/// are merged in order as they're found, straight into the output, and the search stops once the
/// output is full: the time is about linear in `text`, and the memory bounded by the output.
fn redact_with<'t>(text: &'t str, secrets: &[String]) -> Cow<'t, str> {
    let mut kinds: Vec<Matches<'_>> = secrets
        .iter()
        .map(|secret| occurrences(text, secret))
        .chain([jwts(text), signatures(text)])
        .collect();
    // The next match of each kind.
    let mut next: Vec<Option<Range<usize>>> = kinds.iter_mut().map(Iterator::next).collect();
    if next.iter().all(Option::is_none) && text.len() <= MAX_PRINTED_LEN {
        return Cow::Borrowed(text);
    }

    let mut printed = Printed::new(text);
    let mut region: Option<Range<usize>> = None; // matches merged, not yet written
    loop {
        let first = next
            .iter()
            .enumerate()
            .filter_map(|(kind, found)| Some((found.as_ref()?.start, kind)))
            .min();
        let Some((_, kind)) = first else { break };
        let Some(found) = next[kind].take() else {
            break;
        };
        next[kind] = kinds[kind].next();
        match &mut region {
            Some(open) if found.start <= open.end => open.end = open.end.max(found.end),
            _ => {
                if let Some(done) = region.replace(found) {
                    if !printed.redacted(done) {
                        break;
                    }
                }
            }
        }
    }
    Cow::Owned(printed.finish(region))
}

/// A redacted text being written, up to [`MAX_PRINTED_LEN`] bytes.
struct Printed<'t> {
    text: &'t str,
    /// Where what's written of `text`, as is or redacted, ends.
    done: usize,
    out: String,
    /// Whether `out` is full, and so cut.
    full: bool,
}

impl<'t> Printed<'t> {
    fn new(text: &'t str) -> Self {
        Self {
            text,
            done: 0,
            out: String::new(),
            full: false,
        }
    }

    /// Writes the text before `region` as is, and [`REDACTED`] for it. False once full.
    fn redacted(&mut self, region: Range<usize>) -> bool {
        let before = self.text.get(self.done..region.start).unwrap_or_default();
        self.done = region.end;
        self.write(before) && self.write_whole(REDACTED)
    }

    /// Writes `part`, or as much of it as fits, cut on a char boundary. False once full.
    fn write(&mut self, part: &str) -> bool {
        let room = MAX_PRINTED_LEN.saturating_sub(self.out.len());
        if part.len() <= room {
            self.out.push_str(part);
            return true;
        }
        let mut end = room;
        while !part.is_char_boundary(end) {
            end -= 1;
        }
        self.out.push_str(part.get(..end).unwrap_or_default());
        self.full = true;
        false
    }

    /// Writes `marker` whole, or nothing: cut, it would read as text. False once full.
    fn write_whole(&mut self, marker: &str) -> bool {
        if self.out.len() + marker.len() > MAX_PRINTED_LEN {
            self.full = true;
            return false;
        }
        self.out.push_str(marker);
        true
    }

    /// The text, with `region` and the rest written unless it's full, and [`TRUNCATED`] if so.
    fn finish(mut self, region: Option<Range<usize>>) -> String {
        if !self.full && region.is_none_or(|region| self.redacted(region)) {
            let rest = self.text.get(self.done..).unwrap_or_default();
            self.write(rest);
        }
        if self.full {
            self.out.push_str(TRUNCATED);
        }
        self.out
    }
}

/// Where `secret` occurs in `text`, overlapping occurrences included.
fn occurrences<'a>(text: &'a str, secret: &'a str) -> Matches<'a> {
    // The next search starts a char after an occurrence's start; an empty `secret` is nowhere.
    let step = secret.chars().next().map_or(0, char::len_utf8);
    let mut from = 0;
    Box::new(std::iter::from_fn(move || {
        if step == 0 {
            return None;
        }
        let start = from + text.get(from..)?.find(secret)?;
        from = start + step;
        Some(start..start + secret.len())
    }))
}

/// The JWTs in `text`: a JOSE header, `.`, a payload, `.`, and a signature, maybe empty, all
/// base64url.
///
/// A base64url word followed by `.` and a payload is tried once as the header: from its first
/// `eyJ` (`{"` encoded) no more than [`MAX_JOSE_HEADER_LEN`] before its end. Rejected, the search
/// goes on with the next word, the payload, which can be a JWT's header in turn. So every word is
/// read a few times and decoded once at most, however many lookalikes the text holds, rather than
/// once for every `eyJ` before it: only a JWT glued behind another `eyJ` in one word is missed.
fn jwts(text: &str) -> Matches<'_> {
    let bytes = text.as_bytes();
    let mut at = 0;
    Box::new(std::iter::from_fn(move || loop {
        let start = at + bytes.get(at..)?.iter().position(|&b| is_base64url(b))?;
        let end = word_end(bytes, start);
        at = end;
        if bytes.get(end) != Some(&b'.') {
            continue;
        }
        let payload_end = word_end(bytes, end + 1);
        if payload_end == end + 1 || bytes.get(payload_end) != Some(&b'.') {
            continue;
        }
        let from = start.max(end.saturating_sub(MAX_JOSE_HEADER_LEN));
        let Some(header) = text.get(from..end).and_then(|word| word.find("eyJ")) else {
            continue;
        };
        let header = from + header;
        if !has_jose_header(text.get(header..end).unwrap_or_default()) {
            // On with the next word, the payload.
            continue;
        }
        at = word_end(bytes, payload_end + 1);
        return Some(header..at);
    }))
}

/// Where the base64url word starting at `start` in `bytes` ends.
fn word_end(bytes: &[u8], start: usize) -> usize {
    let word = bytes.get(start..).unwrap_or_default();
    start + word.iter().take_while(|&&b| is_base64url(b)).count()
}

fn is_base64url(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
}

/// Whether `header` is a JOSE header: base64url JSON with an `alg`, as every JWT has. Something
/// merely shaped like a JWT, such as an identifier, isn't redacted.
fn has_jose_header(header: &str) -> bool {
    URL_SAFE_NO_PAD_INDIFFERENT
        .decode(header)
        .ok()
        .and_then(|header| {
            serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&header).ok()
        })
        .is_some_and(|header| header.contains_key("alg"))
}

/// The values of the signing parameters of presigned URLs in `text`.
fn signatures(text: &str) -> Matches<'_> {
    let parameters = PRESIGNED_URL_SIGNATURE.captures_iter(text);
    Box::new(parameters.filter_map(|parameter| Some(parameter.get(1)?.range())))
}

/// A `log` backend that redacts each record's message before the wrapped backend writes it, so
/// that no log line can print a credential, whichever crate logs it.
pub(crate) struct RedactingLogger<L>(pub(crate) L);

impl<L: log::Log> log::Log for RedactingLogger<L> {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        self.0.enabled(metadata)
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let message = record.args().to_string();
        self.0.log(
            &log::Record::builder()
                .metadata(record.metadata().clone())
                .args(format_args!("{}", redact(&message)))
                .module_path(record.module_path())
                .file(record.file())
                .line(record.line())
                .build(),
        );
    }

    fn flush(&self) {
        self.0.flush();
    }
}

/// What a panic prints instead of its message while the registry of credentials is locked.
const MESSAGE_WITHHELD: &str = "<message withheld: credential registry busy>";

/// How a panic's report ends, as `RUST_BACKTRACE` makes the default hook end it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum BacktraceStyle {
    /// A note on how to get a backtrace.
    Off,
    /// The frames between those of the panic machinery and those of the runtime.
    Short,
    /// Every frame, with its address.
    Full,
}

impl BacktraceStyle {
    /// As std reads it for a panic: off when unset or `0`, full with `full`, short otherwise.
    /// `RUST_LIB_BACKTRACE` is about other backtraces.
    fn from_rust_backtrace(value: Option<&OsStr>) -> Self {
        match value {
            None => Self::Off,
            Some(value) if value == "0" => Self::Off,
            Some(value) if value == "full" => Self::Full,
            Some(_) => Self::Short,
        }
    }
}

/// Makes a panic print its message redacted. A message with nothing to redact is printed by the
/// default hook, exactly as before; another in the report of [`panic_report`], which has the
/// default hook's format. Unwinding, and so exit code 101, stays as it was.
///
/// The hook never blocks: should the registry be locked, maybe by the panicking thread, it
/// withholds the message. Nor can it panic: it writes with `write!`, ignoring errors, and
/// `thread::current` would panic only in a thread's teardown, after its handle is dropped, where
/// a panic aborts the process anyway, a thread-local destructor being unable to unwind.
pub(crate) fn redact_panics() {
    let style = BacktraceStyle::from_rust_backtrace(std::env::var_os("RUST_BACKTRACE").as_deref());
    // Built now, rather than in the hook of a panic during its building.
    LazyLock::force(&PRESIGNED_URL_SIGNATURE);
    let default_hook = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let message = info.payload_as_str().unwrap_or_default();
        let Some(message) = printed_panic_message(message, &SECRETS) else {
            return default_hook(info);
        };
        let thread = std::thread::current();
        let report = panic_report(thread.name(), info.location(), &message, style);
        let _ = std::io::stderr().write_all(report.as_bytes());
    }));
}

/// The panic `message` as the hook prints it: redacted, or withheld whole without waiting while
/// `secrets` is locked. `None` when it has nothing to redact, for the default hook to print.
fn printed_panic_message<'m>(
    message: &'m str,
    secrets: &RwLock<Vec<String>>,
) -> Option<Cow<'m, str>> {
    let secrets = match secrets.try_read() {
        Ok(secrets) => secrets,
        Err(TryLockError::Poisoned(secrets)) => secrets.into_inner(),
        Err(TryLockError::WouldBlock) => return Some(Cow::Borrowed(MESSAGE_WITHHELD)),
    };
    match redact_with(message, &secrets) {
        Cow::Borrowed(_) => None,
        redacted => Some(redacted),
    }
}

/// What the default panic hook prints, but with `message`, without the thread's ID, which stable
/// Rust can't get, and with a backtrace of this point in `style`.
///
/// A short backtrace leaves out the frames that the default hook leaves out ([`shortened`]); its
/// limit of 100 frames and its note on frames omitted in the middle aren't reproduced. A full one
/// lists this hook's frames where the default hook lists its own. And the note on
/// `RUST_BACKTRACE` ends every report, where the default hook prints it for the first panic only.
fn panic_report(
    thread: Option<&str>,
    location: Option<&Location<'_>>,
    message: &str,
    style: BacktraceStyle,
) -> String {
    let thread = thread.unwrap_or("<unnamed>");
    let mut report = String::new();
    // `write!`, rather than `format!`, which panics when a formatter fails.
    let _ = match location {
        Some(location) => write!(
            report,
            "\nthread '{thread}' panicked at {location}:\n{message}\n"
        ),
        None => write!(report, "\nthread '{thread}' panicked:\n{message}\n"),
    };
    match style {
        BacktraceStyle::Off => report.push_str(
            "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n",
        ),
        BacktraceStyle::Short => {
            let mut backtrace = String::new();
            let _ = write!(backtrace, "{}", Backtrace::force_capture());
            report.push_str("stack backtrace:\n");
            report.push_str(&shortened(&backtrace));
            report.push_str(
                "note: Some details are omitted, run with `RUST_BACKTRACE=full` for a verbose \
                 backtrace.\n",
            );
        }
        BacktraceStyle::Full => {
            let _ = write!(report, "stack backtrace:\n{:#}", Backtrace::force_capture());
        }
    }
    report
}

/// `backtrace`, in short format, with only the frames that the default hook prints in short:
/// those after `__rust_end_short_backtrace`, which ends the panic machinery, and before
/// `__rust_begin_short_backtrace`, which begins the runtime, numbered from 0. Without the former,
/// none, as from the default hook.
fn shortened(backtrace: &str) -> String {
    // A frame is its numbered line, `  12: name`, and the lines that follow, `      at file`.
    let mut frames: Vec<(&str, Vec<&str>)> = Vec::new();
    for line in backtrace.lines() {
        match frame_symbol(line) {
            Some(symbol) => frames.push((symbol, Vec::new())),
            None => {
                if let Some((_, lines)) = frames.last_mut() {
                    lines.push(line);
                }
            }
        }
    }
    let first = frames
        .iter()
        .position(|(symbol, _)| symbol.contains("__rust_end_short_backtrace"))
        .map_or(frames.len(), |end| end + 1);
    let printed = frames.get(first..).unwrap_or_default().iter();
    let mut shortened = String::new();
    for (index, (symbol, lines)) in printed
        .take_while(|(symbol, _)| !symbol.contains("__rust_begin_short_backtrace"))
        .enumerate()
    {
        let _ = writeln!(shortened, "{index:4}: {symbol}");
        for line in lines {
            let _ = writeln!(shortened, "{line}");
        }
    }
    shortened
}

/// The symbol of a numbered line of a backtrace, `  12: name`.
fn frame_symbol(line: &str) -> Option<&str> {
    let (index, symbol) = line.trim_start().split_once(": ")?;
    let numbered = !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit());
    numbered.then_some(symbol)
}

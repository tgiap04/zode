//! The browser's debugging pipe: JSON messages, each ended by a NUL byte.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow};
use futures::channel::oneshot;
use futures::future::{Either, select};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// What the longest message may be. A longer one is passed over unkept.
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    /// Screenshots and printed pages.
    pub(crate) answer: usize,
    pub(crate) event: usize,
}

pub(crate) const LIMITS: Limits = Limits {
    answer: 256 * 1024 * 1024,
    event: 64 * 1024 * 1024,
};

/// What a page writes to its console, which nothing here reads and which may be
/// of any size.
const UNREAD_EVENTS: [&[u8]; 2] = [
    br#"{"method":"Runtime.consoleAPICalled""#,
    br#"{"method":"Runtime.exceptionThrown""#,
];

/// Kept of each end of a message that is passed over, to say whose it was.
const KEPT_OF_SKIPPED: usize = 256;

pub(crate) type Reply = Box<dyn FnOnce(Result<Value>) + Send>;

pub(crate) struct Event {
    pub(crate) session: Option<String>,
    pub(crate) method: String,
    /// Null for an event too long to keep.
    pub(crate) params: Value,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) struct Connection {
    state: Mutex<State>,
    /// When the browser last said anything.
    heard: Mutex<Instant>,
}

struct State {
    next_id: u64,
    waiting: HashMap<u64, (String, Reply)>,
    /// `None` once nothing more can be sent.
    outgoing: Option<mpsc::Sender<Vec<u8>>>,
}

fn gone() -> anyhow::Error {
    anyhow!("the browser is no longer running")
}

/// A command's session, method and parameters.
pub(crate) type Command<'a> = (Option<&'a str>, &'a str, Value);

fn encode(bytes: &mut Vec<u8>, id: u64, (session, method, params): Command<'_>) {
    let mut command = json!({"id": id, "method": method});
    if let Some(command) = command.as_object_mut() {
        if !params.is_null() {
            command.insert("params".into(), params);
        }
        if let Some(session) = session {
            command.insert("sessionId".into(), session.into());
        }
    }
    bytes.extend_from_slice(command.to_string().as_bytes());
    bytes.push(0);
}

impl Connection {
    pub(crate) fn new(writer: impl Write + Send + 'static) -> Result<Arc<Self>> {
        let (outgoing, queued) = mpsc::channel::<Vec<u8>>();
        let mut writer = writer;
        std::thread::Builder::new()
            .name("headless-browser-write".into())
            .spawn(move || {
                // Ending, the thread drops the writer, which tells the browser.
                for message in queued {
                    if let Err(error) = writer.write_all(&message).and_then(|()| writer.flush()) {
                        log::debug!("headless browser pipe: {error}");
                        break;
                    }
                }
            })
            .context("couldn't start a thread")?;
        let connection = Arc::new(Self {
            state: Mutex::new(State {
                next_id: 0,
                waiting: HashMap::new(),
                outgoing: Some(outgoing),
            }),
            heard: Mutex::new(Instant::now()),
        });
        Ok(connection)
    }

    /// Reads until the browser closes the pipe, then fails what still waits and
    /// calls `on_event` once with `None`.
    pub(crate) fn listen(
        self: &Arc<Self>,
        reader: impl Read + Send + 'static,
        limits: Limits,
        mut on_event: impl FnMut(Option<Event>) + Send + 'static,
    ) -> Result<()> {
        let connection = self.clone();
        let reader = Heard {
            reader,
            connection: self.clone(),
        };
        std::thread::Builder::new()
            .name("headless-browser-read".into())
            .spawn(move || {
                let mut reader = BufReader::with_capacity(64 * 1024, reader);
                let mut message = Vec::new();
                // Once: a page can cause these forever.
                let mut complained = false;
                loop {
                    let complaint = match read_message(&mut reader, &mut message, limits) {
                        Ok(Incoming::Message) => connection.receive(&message, &mut on_event),
                        Ok(Incoming::Skipped { tail }) => {
                            connection.skipped(&message, &tail, &mut on_event)
                        }
                        Ok(Incoming::End) => break,
                        Err(error) => {
                            log::warn!("headless browser: {error:#}");
                            break;
                        }
                    };
                    if let Some(complaint) = complaint
                        && !std::mem::replace(&mut complained, true)
                    {
                        log::warn!("headless browser sent {complaint}");
                    }
                    message.clear();
                    message.shrink_to(1024 * 1024);
                }
                connection.fail_all();
                on_event(None);
            })
            .context("couldn't start a thread")?;
        Ok(())
    }

    /// Answers what was wrong with the message, if anything was.
    fn receive(
        &self,
        bytes: &[u8],
        on_event: &mut impl FnMut(Option<Event>),
    ) -> Option<&'static str> {
        let mut message: Value = match parse(bytes) {
            Ok(message) => message,
            Err(_) => {
                self.fail(answered(bytes), "the browser's answer is unreadable");
                return Some("what is not JSON");
            }
        };
        if let Some(id) = message["id"].as_u64() {
            let Some((method, reply)) = lock(&self.state).waiting.remove(&id) else {
                return None;
            };
            reply(match message.get("error") {
                Some(error) => Err(anyhow!(
                    "{method}: {}",
                    error["message"].as_str().unwrap_or("failed")
                )),
                None => Ok(message["result"].take()),
            });
        } else if let Some(method) = message["method"].as_str() {
            on_event(Some(Event {
                session: message["sessionId"].as_str().map(str::to_string),
                method: method.to_string(),
                params: message["params"].take(),
            }));
        }
        None
    }

    fn skipped(
        &self,
        head: &[u8],
        tail: &[u8],
        on_event: &mut impl FnMut(Option<Event>),
    ) -> Option<&'static str> {
        if UNREAD_EVENTS.iter().any(|event| head.starts_with(event)) {
            return None;
        }
        if let Some(method) = between(head, br#"{"method":""#, b'"') {
            let session = tail
                .windows(SESSION.len())
                .rposition(|window| window == SESSION)
                .and_then(|at| between(tail.get(at..)?, SESSION, b'"'));
            on_event(Some(Event {
                session,
                method,
                params: Value::Null,
            }));
        } else {
            self.fail(answered(head), "the browser's answer is too large");
        }
        Some("a message too large to keep")
    }

    fn fail(&self, id: Option<u64>, why: &str) {
        let waiting = id.and_then(|id| lock(&self.state).waiting.remove(&id));
        if let Some((method, reply)) = waiting {
            reply(Err(anyhow!("{method}: {why}")));
        }
    }

    /// How long since the browser last said anything.
    pub(crate) fn quiet_for(&self) -> Duration {
        lock(&self.heard).elapsed()
    }

    /// Gives up on the browser: what waits fails now, and nothing more is sent.
    pub(crate) fn abandon(&self) {
        self.fail_all();
    }

    fn fail_all(&self) {
        let waiting = {
            let mut state = lock(&self.state);
            state.outgoing = None;
            std::mem::take(&mut state.waiting)
        };
        for (_, reply) in waiting.into_values() {
            reply(Err(gone()));
        }
    }

    /// Queues the command; `reply` is called exactly once, on the reading thread
    /// or, when the browser is already gone, at once.
    pub(crate) fn send(&self, session: Option<&str>, method: &str, params: Value, reply: Reply) {
        self.send_behind(None, (session, method, params), reply);
    }

    /// As [`Connection::send`], with `first` ahead of it in the same write, so
    /// that the browser has both however busy this side is. What `first` answers
    /// is not listened for.
    pub(crate) fn send_behind(&self, first: Option<Command<'_>>, then: Command<'_>, reply: Reply) {
        let mut state = lock(&self.state);
        let Some(outgoing) = state.outgoing.clone() else {
            drop(state);
            reply(Err(gone()));
            return;
        };
        let mut bytes = Vec::new();
        if let Some(first) = first {
            state.next_id += 1;
            encode(&mut bytes, state.next_id, first);
        }
        state.next_id += 1;
        let id = state.next_id;
        let method = then.1.to_string();
        encode(&mut bytes, id, then);
        state.waiting.insert(id, (method, reply));
        // Fails only once the pipe broke, and then the reader fails what waits.
        outgoing.send(bytes).ok();
    }

    pub(crate) fn request(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> oneshot::Receiver<Result<Value>> {
        let (sender, receiver) = oneshot::channel();
        self.send(
            session,
            method,
            params,
            Box::new(move |result| {
                sender.send(result).ok();
            }),
        );
        receiver
    }

    pub(crate) async fn call(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        self.request(session, method, params)
            .await
            .unwrap_or_else(|_| Err(gone()))
    }

    /// A command whose answer only matters when it is a failure.
    pub(crate) fn notify(&self, session: Option<&str>, method: &str, params: Value) {
        self.send(
            session,
            method,
            params,
            Box::new(|result| {
                if let Err(error) = result {
                    log::debug!("headless browser: {error:#}");
                }
            }),
        );
    }

    /// Writes what is queued, then closes the browser's end of the pipe.
    pub(crate) fn close(&self) {
        lock(&self.state).outgoing = None;
    }

    pub(crate) fn is_closed(&self) -> bool {
        lock(&self.state).outgoing.is_none()
    }
}

/// Notes when the browser last said anything, part of a message included.
struct Heard<R> {
    reader: R,
    connection: Arc<Connection>,
}

impl<R: Read> Read for Heard<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let read = self.reader.read(buffer)?;
        *lock(&self.connection.heard) = Instant::now();
        Ok(read)
    }
}

const SESSION: &[u8] = br#""sessionId":""#;

/// What follows `before` at the start of `bytes`, up to `end`.
fn between(bytes: &[u8], before: &[u8], end: u8) -> Option<String> {
    let rest = bytes.strip_prefix(before)?;
    let length = rest.iter().position(|byte| *byte == end)?;
    String::from_utf8(rest.get(..length)?.to_vec()).ok()
}

/// The command an answer that could not be read is to.
fn answered(message: &[u8]) -> Option<u64> {
    let rest = message.strip_prefix(br#"{"id":"#)?;
    let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
    std::str::from_utf8(rest.get(..digits)?).ok()?.parse().ok()
}

/// Reads JSON the browser or a page wrote.
pub(crate) fn parse<T: DeserializeOwned>(json: &[u8]) -> serde_json::Result<T> {
    serde_json::from_slice(json)
        .or_else(|error| serde_json::from_slice(&without_half_pairs(json)).map_err(|_| error))
}

/// Half a surrogate pair is a string to JavaScript and nothing to UTF-8, so
/// each becomes the replacement character.
fn without_half_pairs(json: &[u8]) -> Vec<u8> {
    let unit = |bytes: &[u8], at: usize| {
        let digits = bytes.get(at..at + 6)?.strip_prefix(b"\\u")?;
        u16::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
    };
    let mut json = json.to_vec();
    let mut at = 0;
    while let Some(&byte) = json.get(at) {
        if byte != b'\\' {
            at += 1;
            continue;
        }
        let Some(first) = unit(&json, at) else {
            // Some other escape, a backslash's own among them.
            at += 2;
            continue;
        };
        let paired = (0xd800..0xdc00).contains(&first)
            && unit(&json, at + 6).is_some_and(|second| (0xdc00..0xe000).contains(&second));
        if paired {
            at += 12;
            continue;
        }
        if (0xd800..0xe000).contains(&first)
            && let Some(escape) = json.get_mut(at..at + 6)
        {
            escape.copy_from_slice(b"\\ufffd");
        }
        at += 6;
    }
    json
}

/// `None` if `work` takes longer than `limit`.
pub(crate) async fn within<T>(limit: Duration, work: impl Future<Output = T>) -> Option<T> {
    // Dropped with this future, which ends the thread.
    let (watched, watch) = mpsc::channel::<()>();
    let (late, lateness) = oneshot::channel();
    let timer = std::thread::Builder::new()
        .name("headless-browser-timer".into())
        .spawn(move || {
            if watch.recv_timeout(limit) == Err(mpsc::RecvTimeoutError::Timeout) {
                late.send(()).ok();
            }
        });
    if let Err(error) = timer {
        log::warn!("headless browser: couldn't start a thread: {error}");
        return Some(work.await);
    }
    let answered = match select(pin!(work), lateness).await {
        Either::Left((answer, _)) => Some(answer),
        Either::Right(_) => None,
    };
    drop(watched);
    answered
}

enum Incoming {
    Message,
    /// Too long to keep; `message` holds its start.
    Skipped {
        tail: Vec<u8>,
    },
    End,
}

/// Reads one message, without its NUL, into `message`.
fn read_message(
    reader: &mut impl BufRead,
    message: &mut Vec<u8>,
    limits: Limits,
) -> std::io::Result<Incoming> {
    message.clear();
    let mut tail: Option<Vec<u8>> = None;
    loop {
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if available.is_empty() {
            return Ok(Incoming::End);
        }
        let end = available.iter().position(|byte| *byte == 0);
        let part = available
            .get(..end.unwrap_or(available.len()))
            .unwrap_or_default();
        match &mut tail {
            Some(tail) => {
                tail.extend_from_slice(part);
                tail.drain(..tail.len().saturating_sub(KEPT_OF_SKIPPED));
            }
            None => {
                message.extend_from_slice(part);
                let limit = if UNREAD_EVENTS.iter().any(|event| message.starts_with(event)) {
                    0
                } else if message.starts_with(br#"{"method":"#) {
                    limits.event
                } else {
                    limits.answer
                };
                if message.len() > limit {
                    let from = message.len().saturating_sub(KEPT_OF_SKIPPED);
                    tail = Some(message.get(from..).unwrap_or_default().to_vec());
                    message.truncate(KEPT_OF_SKIPPED);
                    message.shrink_to_fit();
                }
            }
        }
        let used = part.len() + usize::from(end.is_some());
        reader.consume(used);
        if end.is_some() {
            return Ok(match tail {
                Some(tail) => Incoming::Skipped { tail },
                None => Incoming::Message,
            });
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::{PipeReader, PipeWriter, pipe};
    use std::time::Duration;

    pub(crate) fn wait<T: Send + 'static>(future: impl Future<Output = T> + Send + 'static) -> T {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            sender.send(futures::executor::block_on(future)).ok();
        });
        receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("an answer within five seconds")
    }

    /// The browser's side of the pipe.
    pub(crate) struct Peer {
        pub(crate) commands: mpsc::Receiver<Value>,
        pub(crate) writer: PipeWriter,
    }

    impl Peer {
        pub(crate) fn pipes() -> (Self, PipeReader, PipeWriter) {
            let (commands_reader, commands_writer) = pipe().expect("a pipe");
            let (answers_reader, answers_writer) = pipe().expect("a pipe");
            let (sender, commands) = mpsc::channel();
            std::thread::spawn(move || {
                for message in BufReader::new(commands_reader).split(0) {
                    let Ok(message) = message else { break };
                    let command = serde_json::from_slice(&message).expect("a JSON command");
                    if sender.send(command).is_err() {
                        break;
                    }
                }
            });
            let peer = Self {
                commands,
                writer: answers_writer,
            };
            (peer, answers_reader, commands_writer)
        }

        pub(crate) fn command(&self) -> Value {
            self.commands
                .recv_timeout(Duration::from_secs(5))
                .expect("a command within five seconds")
        }

        pub(crate) fn say(&mut self, message: Value) {
            self.write(message.to_string());
        }

        pub(crate) fn write(&mut self, message: String) {
            let mut bytes = message.into_bytes();
            bytes.push(0);
            self.writer.write_all(&bytes).expect("the pipe is open");
        }
    }

    fn start(limits: Limits) -> (Peer, Arc<Connection>, mpsc::Receiver<Option<String>>) {
        let (peer, reader, writer) = Peer::pipes();
        let connection = Connection::new(writer).expect("a connection");
        let (sender, events) = mpsc::channel();
        connection
            .listen(reader, limits, move |event| {
                sender
                    .send(event.map(|event| {
                        format!(
                            "{} {} {}",
                            event.session.unwrap_or_default(),
                            event.method,
                            event.params
                        )
                    }))
                    .ok();
            })
            .expect("listening");
        (peer, connection, events)
    }

    #[test]
    fn answers_reach_their_own_command_in_any_order() {
        let (mut peer, connection, _events) = start(LIMITS);
        let first = connection.request(None, "One", json!({"a": 1}));
        let second = connection.request(Some("s"), "Two", Value::Null);
        let one = peer.command();
        let two = peer.command();
        assert_eq!(one["method"], "One");
        assert_eq!(one["params"]["a"], 1);
        assert!(one.get("sessionId").is_none());
        assert_eq!(two["sessionId"], "s");
        peer.say(json!({"id": two["id"], "error": {"message": "no such thing"}}));
        peer.say(json!({"id": one["id"], "result": {"value": 7}}));
        let error = wait(second).expect("not cancelled").expect_err("an error");
        assert!(error.to_string().contains("no such thing"), "{error:#}");
        assert!(error.to_string().contains("Two"), "{error:#}");
        assert_eq!(wait(first).expect("kept").expect("a result")["value"], 7);
    }

    #[test]
    fn two_commands_sent_together_are_one_write() {
        struct Writes(mpsc::Sender<Vec<u8>>);
        impl Write for Writes {
            fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
                self.0.send(buffer.to_vec()).ok();
                Ok(buffer.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (sender, writes) = mpsc::channel();
        let connection = Connection::new(Writes(sender)).expect("a connection");
        connection.send_behind(
            Some((None, "Close", Value::Null)),
            (Some("s"), "Release", Value::Null),
            Box::new(|_| {}),
        );
        let write = writes
            .recv_timeout(Duration::from_secs(5))
            .expect("a write");
        let methods: Vec<Value> = write
            .split(|byte| *byte == 0)
            .filter(|message| !message.is_empty())
            .map(|message| serde_json::from_slice::<Value>(message).expect("JSON"))
            .map(|message| message["method"].clone())
            .collect();
        assert_eq!(methods, ["Close", "Release"]);
    }

    #[test]
    fn events_carry_their_session() {
        let (mut peer, _connection, events) = start(LIMITS);
        peer.say(json!({"method": "Page.thing", "sessionId": "s1", "params": {"n": 1}}));
        let event = events.recv_timeout(Duration::from_secs(5));
        assert_eq!(event, Ok(Some("s1 Page.thing {\"n\":1}".to_string())));
    }

    #[test]
    fn a_browser_that_goes_fails_what_waits_and_what_comes_after() {
        let (peer, connection, events) = start(LIMITS);
        let waiting = connection.request(None, "One", Value::Null);
        peer.command();
        drop(peer);
        assert!(wait(waiting).expect("answered").is_err());
        assert_eq!(events.recv_timeout(Duration::from_secs(5)), Ok(None));
        assert!(connection.is_closed());
        let later = connection.request(None, "Two", Value::Null);
        assert!(wait(later).expect("answered at once").is_err());
    }

    const SMALL: Limits = Limits {
        answer: 1024,
        event: 1024,
    };

    fn event(events: &mpsc::Receiver<Option<String>>) -> Option<String> {
        events
            .recv_timeout(Duration::from_secs(5))
            .expect("an event")
    }

    #[test]
    fn a_message_past_the_limit_is_passed_over_and_says_whose_it_was() {
        let (mut peer, connection, events) = start(SMALL);
        let first = connection.request(None, "One", Value::Null);
        let second = connection.request(None, "Two", Value::Null);
        let (one, two) = (peer.command(), peer.command());
        let long = "x".repeat(200 * 1024);
        peer.say(json!({"id": one["id"], "result": {"text": long}}));
        let error = wait(first).expect("answered").expect_err("too large");
        assert!(error.to_string().contains("too large"), "{error:#}");
        peer.write(format!(
            r#"{{"method":"Page.thing","params":"{long}","sessionId":"s9"}}"#
        ));
        assert_eq!(event(&events).as_deref(), Some("s9 Page.thing null"));
        peer.say(json!({"id": two["id"], "result": {"value": 2}}));
        assert_eq!(wait(second).expect("kept").expect("a result")["value"], 2);
        assert!(!connection.is_closed());
    }

    #[test]
    fn what_a_page_writes_to_its_console_is_never_kept() {
        let (mut peer, _connection, events) = start(LIMITS);
        peer.write(r#"{"method":"Runtime.consoleAPICalled","params":{}}"#.to_string());
        peer.write(r#"{"method":"Runtime.exceptionThrown","params":{}}"#.to_string());
        peer.write(r#"{"method":"Page.next","params":{}}"#.to_string());
        assert_eq!(event(&events).as_deref(), Some(" Page.next {}"));
    }

    #[test]
    fn half_a_surrogate_pair_is_read_as_the_replacement_character() {
        let (mut peer, connection, events) = start(LIMITS);
        let waiting = connection.request(None, "One", Value::Null);
        let id = peer.command()["id"].clone();
        peer.write(format!(
            r#"{{"id":{id},"result":["\ud83d","a\udc00b","\ud83d\ude00","\\ud83d"]}}"#
        ));
        assert_eq!(
            wait(waiting).expect("answered").expect("readable"),
            json!(["\u{fffd}", "a\u{fffd}b", "\u{1f600}", "\\ud83d"])
        );
        let unreadable = connection.request(None, "Two", Value::Null);
        let id = peer.command()["id"].clone();
        peer.write(format!(r#"{{"id":{id},"result":nonsense}}"#));
        assert!(wait(unreadable).expect("answered").is_err());
        drop(peer);
        assert_eq!(event(&events), None);
    }

    #[test]
    fn what_takes_too_long_is_given_up() {
        let never = std::future::pending::<()>();
        assert_eq!(wait(within(Duration::from_millis(20), never)), None);
        assert_eq!(
            wait(within(Duration::from_secs(60), std::future::ready(1))),
            Some(1)
        );
    }
}

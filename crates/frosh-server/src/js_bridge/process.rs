use std::collections::HashMap;
use std::io;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::{BridgeRequest, JsBridgeError, lock_unpoisoned, random_hex};

const MAX_REPLY_BYTES: usize = 64 << 20;
const MAX_LOGGED_BYTES: usize = 8 << 10;

type Reply = Result<Value, JsBridgeError>;

/// The calls a worker still owes a reply, or `None` once it is gone, so that a
/// late call fails instead of waiting for nobody.
#[derive(Clone, Default)]
struct OpenCalls(Arc<Mutex<Option<CallTable>>>);

#[derive(Default)]
struct CallTable {
    next_id: u64,
    replies: HashMap<u64, oneshot::Sender<Reply>>,
}

/// Forgets the call when its caller stops waiting.
struct OpenCall<'a> {
    calls: &'a OpenCalls,
    id: u64,
}

impl Drop for OpenCall<'_> {
    fn drop(&mut self) {
        self.calls.take(self.id);
    }
}

impl OpenCalls {
    fn open(&self) -> Option<(OpenCall<'_>, oneshot::Receiver<Reply>)> {
        let mut table = lock_unpoisoned(&self.0);
        let table = table.as_mut()?;
        let id = table.next_id;
        table.next_id += 1;
        let (tx, rx) = oneshot::channel();
        table.replies.insert(id, tx);
        Some((OpenCall { calls: self, id }, rx))
    }

    fn take(&self, id: u64) -> Option<oneshot::Sender<Reply>> {
        lock_unpoisoned(&self.0).as_mut()?.replies.remove(&id)
    }

    fn close(&self) {
        lock_unpoisoned(&self.0).take();
    }
}

/// A running worker and the pipes to it. Dropping it ends the worker.
pub(super) struct WorkerProcess {
    requests: mpsc::UnboundedSender<String>,
    calls: OpenCalls,
    stop: Mutex<Option<oneshot::Sender<()>>>,
}

impl WorkerProcess {
    // [spec:frosh:req:islands.js-bridge-isolation]
    pub(super) fn spawn(mut cmd: Command) -> Result<Self, JsBridgeError> {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(JsBridgeError::Spawn)?;
        let missing = || JsBridgeError::Io(io::Error::other("missing pipe to the JS worker"));
        let stdin = child.stdin.take().ok_or_else(missing)?;
        let stdout = child.stdout.take().ok_or_else(missing)?;
        let stderr = child.stderr.take().ok_or_else(missing)?;

        let calls = OpenCalls(Arc::new(Mutex::new(Some(CallTable::default()))));
        // Modules write to the same stdout. The worker learns the mark that
        // tells its replies apart before it loads any of them.
        let mark = random_hex::<16>();
        let (requests, queued) = mpsc::unbounded_channel();
        let _ = requests.send(format!("{mark}\n"));
        let (stop, stopped) = oneshot::channel();
        let replies = tokio::spawn(read_replies(stdout, mark, calls.clone()));
        tokio::spawn(write_requests(stdin, queued, calls.clone()));
        tokio::spawn(log_stderr(stderr));
        tokio::spawn(supervise(child, stopped, replies, calls.clone()));
        Ok(Self {
            requests,
            calls,
            stop: Mutex::new(Some(stop)),
        })
    }

    pub(super) fn is_gone(&self) -> bool {
        lock_unpoisoned(&self.calls.0).is_none()
    }

    #[cfg(test)]
    pub(super) fn open_calls(&self) -> usize {
        let table = lock_unpoisoned(&self.calls.0);
        table.as_ref().map_or(0, |table| table.replies.len())
    }

    /// Ends the worker and every call it has open.
    pub(super) fn stop(&self) {
        self.calls.close();
        lock_unpoisoned(&self.stop).take();
    }

    pub(super) async fn exchange(
        &self,
        mut req: BridgeRequest<'_>,
        deadline: Instant,
        timeout: Duration,
    ) -> Reply {
        let (call, reply) = self.calls.open().ok_or(JsBridgeError::WorkerExited)?;
        req.id = call.id;
        let mut frame = serde_json::to_string(&req).map_err(JsBridgeError::Deserialize)?;
        frame.push('\n');
        self.requests
            .send(frame)
            .map_err(|_| JsBridgeError::WorkerExited)?;
        match tokio::time::timeout_at(deadline, reply).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => Err(JsBridgeError::WorkerExited),
            Err(_) => Err(JsBridgeError::Timeout(timeout)),
        }
    }
}

/// The only writer to the worker. A caller that stops waiting must not leave
/// half a request in the pipe, and one that writes must still see its timeout.
async fn write_requests(
    mut stdin: ChildStdin,
    mut requests: mpsc::UnboundedReceiver<String>,
    calls: OpenCalls,
) {
    while let Some(request) = requests.recv().await {
        if stdin.write_all(request.as_bytes()).await.is_err() {
            calls.close();
            return;
        }
    }
}

async fn read_replies(stdout: impl AsyncRead + Unpin, mark: String, calls: OpenCalls) {
    let mut stdout = BufReader::new(stdout);
    while let Ok(Some(line)) = read_line(&mut stdout, MAX_REPLY_BYTES).await {
        match parse_reply(&line, &mark) {
            Some((id, reply)) => {
                if let Some(caller) = calls.take(id) {
                    let _ = caller.send(reply);
                }
            }
            None => log_output(&line.bytes),
        }
    }
    calls.close();
}

async fn log_stderr(stderr: impl AsyncRead + Unpin) {
    let mut stderr = BufReader::new(stderr);
    while let Ok(Some(line)) = read_line(&mut stderr, MAX_LOGGED_BYTES).await {
        log_output(&line.bytes);
    }
}

async fn supervise(
    mut child: Child,
    stopped: oneshot::Receiver<()>,
    replies: JoinHandle<()>,
    calls: OpenCalls,
) {
    tokio::select! {
        _ = child.wait() => {
            // The worker's last replies are still in the pipe. A process it
            // started can hold the pipe open, so the end may never come.
            let _ = tokio::time::timeout(Duration::from_secs(1), replies).await;
        }
        _ = stopped => {
            let _ = child.kill().await;
        }
    }
    calls.close();
}

fn log_output(output: &[u8]) {
    let output = &output[..output.len().min(MAX_LOGGED_BYTES)];
    if !output.is_empty() {
        tracing::debug!(target: "frosh::js_bridge", "{}", String::from_utf8_lossy(output));
    }
}

struct Line {
    bytes: Vec<u8>,
    is_cut: bool,
}

/// Reads a line, but keeps no more than `limit` bytes of it.
async fn read_line(
    reader: &mut (impl AsyncBufRead + Unpin),
    limit: usize,
) -> io::Result<Option<Line>> {
    let mut line = Line {
        bytes: Vec::new(),
        is_cut: false,
    };
    let mut is_empty = true;
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            return Ok((!is_empty).then_some(line));
        }
        is_empty = false;
        let newline = chunk.iter().position(|byte| *byte == b'\n');
        let part = &chunk[..newline.unwrap_or(chunk.len())];
        let kept = part.len().min(limit - line.bytes.len());
        line.bytes.extend_from_slice(&part[..kept]);
        line.is_cut |= kept < part.len();
        let read = part.len() + usize::from(newline.is_some());
        reader.consume(read);
        if newline.is_some() {
            return Ok(Some(line));
        }
    }
}

#[derive(Deserialize)]
struct ReplyBody {
    #[serde(default)]
    result: Value,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    stack: Option<String>,
}

/// Reads `<mark> <id> <json>`. Anything else on stdout is a module's output.
// [spec:frosh:req:islands.js-bridge-isolation]
fn parse_reply(line: &Line, mark: &str) -> Option<(u64, Reply)> {
    let reply = line
        .bytes
        .strip_prefix(mark.as_bytes())?
        .strip_prefix(b" ")?;
    let id_len = reply.iter().position(|byte| *byte == b' ')?;
    let id = std::str::from_utf8(&reply[..id_len]).ok()?.parse().ok()?;
    if line.is_cut {
        let error = format!("the reply is larger than {} MiB", MAX_REPLY_BYTES >> 20);
        return Some((id, Err(JsBridgeError::Remote(error))));
    }
    let reply = match serde_json::from_slice::<ReplyBody>(&reply[id_len + 1..]) {
        Ok(ReplyBody {
            error: None,
            result,
            ..
        }) => Ok(result),
        Ok(ReplyBody {
            error: Some(error),
            stack,
            ..
        }) => {
            if let Some(stack) = stack {
                let stack = &stack.as_bytes()[..stack.len().min(MAX_LOGGED_BYTES)];
                tracing::warn!(target: "frosh::js_bridge", "{}", String::from_utf8_lossy(stack));
            }
            Err(JsBridgeError::Remote(error))
        }
        Err(err) => Err(JsBridgeError::Remote(format!(
            "the reply is garbled: {err}"
        ))),
    };
    Some((id, reply))
}

#[cfg(test)]
mod tests {
    use super::{Line, parse_reply, read_line};

    // [spec:frosh:req:islands.js-bridge-isolation/test]
    #[tokio::test]
    async fn worker_lines_are_cut_and_told_apart() -> Result<(), String> {
        struct Report {
            lines: Vec<(usize, bool)>,
            replies: Vec<Option<(u64, String)>>,
        }

        async fn produce() -> Report {
            let mut lines = Vec::new();
            // A reader that hands out four bytes at a time splits every line.
            let mut output =
                tokio::io::BufReader::with_capacity(4, &b"1234\n\n123456789\n12345"[..]);
            while let Ok(Some(Line { bytes, is_cut })) = read_line(&mut output, 5).await {
                lines.push((bytes.len(), is_cut));
            }
            let replies = [
                (r#"mark 3 {"result":"own"}"#, false),
                (r#"mark 4 {"error":"no","stack":"at x"}"#, false),
                (r#"mark 5 {"result":"ow"#, true),
                (r#"mark 6 {"res50% done"#, false),
                (r#"{"id":7,"ok":true,"result":"forged"}"#, false),
                ("mark", false),
            ]
            .map(|(line, is_cut)| {
                let bytes = line.as_bytes().to_vec();
                let (id, reply) = parse_reply(&Line { bytes, is_cut }, "mark")?;
                let reply = match reply {
                    Ok(value) => value.to_string(),
                    Err(err) => err.to_string(),
                };
                Some((id, reply))
            });
            Report {
                lines,
                replies: replies.into(),
            }
        }

        fn assert_report(Report { lines, replies }: Report) -> Result<(), String> {
            if lines != [(4, false), (0, false), (5, true), (5, false)] {
                return Err(format!("lines were cut in the wrong place: {lines:?}"));
            }
            let expected = [
                Some((3, "own")),
                Some((4, "JS bridge error: no")),
                Some((5, "larger than 64 MiB")),
                Some((6, "garbled")),
                None,
                None,
            ];
            for (reply, expected) in replies.iter().zip(expected) {
                let correct = match (reply, expected) {
                    (Some((id, text)), Some((expected_id, part))) => {
                        *id == expected_id && text.contains(part)
                    }
                    (reply, expected) => reply.is_none() && expected.is_none(),
                };
                if !correct {
                    return Err(format!("expected {expected:?}, read {reply:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}

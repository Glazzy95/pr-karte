use std::fmt;
use std::io::{ErrorKind, Read, Write};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    Help(&'static str),
    Other(String),
}

pub type R<T> = Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Help(s) => f.write_str(s),
            Error::Other(s) => f.write_str(s),
        }
    }
}

impl From<String> for Error {
    fn from(s: String) -> Self {
        Error::Other(s)
    }
}

impl From<&str> for Error {
    fn from(s: &str) -> Self {
        Error::Other(s.into())
    }
}

pub struct Output {
    pub ok: bool,
    pub out: String,
    pub errors: String,
}

fn run_process(command: &mut Command, input: &str, timeout: Duration) -> std::io::Result<Output> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());

    thread::scope(|s| {
        s.spawn(move || stdin.map(|mut r| r.write_all(input.as_bytes())));
        let out = s.spawn(|| read_pipe(stdout));
        let errors = s.spawn(|| read_pipe(stderr));
        let start = Instant::now();
        let end = loop {
            let state = child.try_wait();
            if let Ok(Some(end)) = state {
                break Ok(end);
            }
            if state.is_err() || start.elapsed() > timeout {
                let _ = child.kill();
                let _ = child.wait();
                break match state {
                    Err(e) => Err(e),
                    Ok(_) => Err(std::io::Error::from(ErrorKind::TimedOut)),
                };
            }
            thread::sleep(Duration::from_millis(20));
        };
        let out = out.join().unwrap_or_default();
        let errors = errors.join().unwrap_or_default();
        let end = end?;
        Ok(Output {
            ok: end.success(),
            out,
            errors,
        })
    })
}

fn read_pipe(pipe: Option<impl Read>) -> String {
    let mut raw = Vec::new();
    if let Some(mut l) = pipe {
        let _ = l.read_to_end(&mut raw);
    }
    String::from_utf8_lossy(&raw).into_owned()
}

pub fn gh(body: &str) -> R<Output> {
    let mut command = Command::new("gh");
    command.args(["api", "graphql", "--input", "-"]);
    run_process(&mut command, body, Duration::from_secs(90)).map_err(|e| match e.kind() {
        ErrorKind::NotFound => Error::Help("gh-fehlt"),
        ErrorKind::TimedOut => "timeout".into(),
        _ => format!("gh: {e}").into(),
    })
}

pub fn fetch_web(url: &str) -> R<String> {
    let mut command = Command::new("curl");
    command.args([
        "-fsSL",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-time",
        "20",
        "--max-filesize",
        "3000000",
    ]);
    command.args(["-A", "pr-karte", "--", url]);
    let run =
        run_process(&mut command, "", Duration::from_secs(25)).map_err(|e| format!("curl: {e}"))?;
    if run.ok {
        Ok(run.out)
    } else {
        Err(format!("curl: {}", run.errors.trim()).into())
    }
}

pub fn parallel<T: Sync, E: Send>(entries: &[T], f: impl Fn(&T) -> E + Sync) -> Vec<E> {
    let f = &f;
    thread::scope(|s| {
        let handles: Vec<_> = entries.iter().map(|x| s.spawn(move || f(x))).collect();
        handles.into_iter().map(wait_for).collect()
    })
}

pub fn wait_for<E>(handle: thread::ScopedJoinHandle<E>) -> E {
    handle
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e))
}

pub fn text<'a>(v: &'a Value, field: &str) -> R<&'a str> {
    v[field]
        .as_str()
        .ok_or_else(|| format!("missing field: {field}").into())
}

pub fn int(v: &Value, field: &str) -> R<i64> {
    v[field]
        .as_i64()
        .ok_or_else(|| format!("missing field: {field}").into())
}

pub fn list_nodes<'a>(v: &'a Value, field: &str) -> R<Vec<&'a Value>> {
    let items = v[field]["nodes"]
        .as_array()
        .ok_or_else(|| format!("missing list: {field}"))?;
    Ok(items.iter().filter(|n| !n.is_null()).collect())
}

pub fn author(v: &Value) -> &str {
    v["author"]["login"].as_str().unwrap_or("ghost")
}

pub fn is_bot(v: &Value) -> bool {
    v["author"]["__typename"] == "Bot"
}

pub fn key(p: &Value) -> String {
    format!("{}#{}", p["r"].as_str().unwrap_or_default(), p["n"])
}

pub fn repo_of(key: &str) -> &str {
    key.split('#').next().unwrap_or_default()
}

pub fn items(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

#[macro_export]
macro_rules! re {
    ($pattern:expr) => {{
        static R: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new($pattern).expect("fixed pattern"));
        &*R
    }};
}

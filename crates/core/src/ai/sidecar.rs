//! Fork: the `limusic-ai` sidecar (contract §1), a Bun program around pi-ai that holds the AI
//! provider logins and does the model calls. Line-delimited JSON over its stdin/stdout.
//!
//! Started on the first call, restarted on the call after it dies, and stopped after
//! [`IDLE_SHUTDOWN`] with nothing pending: most sessions never translate anything, and the ones
//! that do translate a song every few minutes.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::oneshot;

/// How long the sidecar may sit with nothing pending before it is stopped.
const IDLE_SHUTDOWN: Duration = Duration::from_secs(10 * 60);
const IDLE_CHECK: Duration = Duration::from_secs(30);
const TRANSLATE_TIMEOUT: Duration = Duration::from_secs(180);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// A failed call: the sidecar's own error codes (contract §1), plus `unavailable` (no sidecar to
/// run, or it would not start), `timeout` and `exited` from this side.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RpcError {
    pub code: String,
    pub message: String,
}

impl RpcError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl From<RpcError> for String {
    fn from(e: RpcError) -> Self {
        e.to_string()
    }
}

/// The sidecar's `hello`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hello {
    pub version: String,
    pub pi_ai: String,
}

/// How to start the sidecar: a program and the arguments before `--data-dir`.
#[derive(Debug, Clone, PartialEq)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

impl Launch {
    /// An executable, or a TypeScript/JavaScript entry point run with `bun`.
    fn of_path(path: PathBuf) -> Option<Self> {
        let script = path.extension().is_some_and(|e| e == "ts" || e == "js");
        if script {
            let bun = find_bun()?;
            Some(Self { program: bun, args: vec![path.into_os_string()] })
        } else {
            Some(Self { program: path, args: Vec::new() })
        }
    }
}

const EXE: &str = if cfg!(windows) { "limusic-ai.exe" } else { "limusic-ai" };

/// Where the sidecar is: `LIMUSIC_AI_SIDECAR` (an executable or a `.ts` entry point), else next to
/// this executable (where the scripts in `native/packaging/` put it on every platform, the AppImage included),
/// else, in debug builds, the compiled one in `sidecar/dist/` or `bun sidecar/src/main.ts`.
pub fn locate() -> Result<Launch, String> {
    if let Some(p) = std::env::var_os("LIMUSIC_AI_SIDECAR").filter(|p| !p.is_empty()) {
        let path = PathBuf::from(p);
        if !path.is_file() {
            return Err(format!("LIMUSIC_AI_SIDECAR {} does not exist", path.display()));
        }
        return Launch::of_path(path).ok_or_else(|| "bun is not on PATH".into());
    }
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf))
    {
        let p = dir.join(EXE);
        if p.is_file() {
            return Ok(Launch { program: p, args: Vec::new() });
        }
    }
    if cfg!(debug_assertions) {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let triple = env!("LIMUSIC_TARGET_TRIPLE");
        let ext = if cfg!(windows) { ".exe" } else { "" };
        let p = manifest.join("../../sidecar/dist").join(format!("limusic-ai-{triple}{ext}"));
        if p.is_file() {
            return Ok(Launch { program: p, args: Vec::new() });
        }
        if let Some(l) = dev_launch() {
            return Ok(l);
        }
    }
    Err("the limusic-ai sidecar is not installed".into())
}

/// `bun <repo>/sidecar/src/main.ts`, when both are there.
pub fn dev_launch() -> Option<Launch> {
    let main = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sidecar/src/main.ts");
    main.is_file().then(|| Launch::of_path(main)).flatten()
}

/// `bun` on PATH, or where its installer puts it (a GUI launch has a short PATH).
fn find_bun() -> Option<PathBuf> {
    let name = if cfg!(windows) { "bun.exe" } else { "bun" };
    let on_path = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).map(|d| d.join(name)).collect::<Vec<_>>())
        .unwrap_or_default();
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(|h| PathBuf::from(h).join(".bun").join("bin").join(name));
    on_path.into_iter().chain(home).find(|p| p.is_file())
}

/// What the sidecar sends besides responses: `(event name, data)`.
pub type EventSink = Arc<dyn Fn(&str, Value) + Send + Sync>;

type Reply = oneshot::Sender<Result<Value, RpcError>>;

struct Proc {
    child: Child,
    stdin: ChildStdin,
    generation: u64,
    alive: Arc<AtomicBool>,
}

struct Inner {
    data_dir: PathBuf,
    /// Fixed launch (tests); `None` = [`locate`] at every start.
    launch: Option<Launch>,
    events: EventSink,
    proc: tokio::sync::Mutex<Option<Proc>>,
    /// Request id → (generation it went to, where the answer goes).
    pending: Mutex<HashMap<u64, (u64, Reply)>>,
    next_id: AtomicU64,
    generation: AtomicU64,
    last_used: Mutex<Instant>,
    hello: Mutex<Option<Hello>>,
}

/// Handle to the sidecar; clones share one process.
#[derive(Clone)]
pub struct Sidecar(Arc<Inner>);

impl Sidecar {
    pub fn new(data_dir: PathBuf, launch: Option<Launch>, events: EventSink) -> Self {
        Self(Arc::new(Inner {
            data_dir,
            launch,
            events,
            proc: tokio::sync::Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            generation: AtomicU64::new(0),
            last_used: Mutex::new(Instant::now()),
            hello: Mutex::new(None),
        }))
    }

    /// Starts the sidecar if it isn't running; its `hello`.
    pub async fn hello(&self) -> Result<Hello, RpcError> {
        let mut guard = self.0.proc.lock().await;
        self.ensure(&mut guard).await?;
        drop(guard);
        self.0.hello.lock().unwrap().clone().ok_or_else(|| RpcError::new("internal", "no hello"))
    }

    /// One request, with the method's timeout (`translate` 180 s, `login` none, the rest 30 s).
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let timeout = match method {
            "translate" => Some(TRANSLATE_TIMEOUT),
            "login" => None,
            _ => Some(DEFAULT_TIMEOUT),
        };
        let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
        let rx = {
            let mut guard = self.0.proc.lock().await;
            let generation = self.ensure(&mut guard).await?;
            let (tx, rx) = oneshot::channel();
            self.0.pending.lock().unwrap().insert(id, (generation, tx));
            self.touch();
            let line = request_line(id, method, params);
            let proc = guard.as_mut().expect("ensured");
            if let Err(e) = write_line(&mut proc.stdin, &line).await {
                self.0.pending.lock().unwrap().remove(&id);
                // A broken pipe is a dead sidecar: the next call starts a new one.
                *guard = None;
                return Err(RpcError::new("exited", format!("sidecar stdin: {e}")));
            }
            rx
        };
        let answer = match timeout {
            Some(t) => match tokio::time::timeout(t, rx).await {
                Ok(a) => a,
                Err(_) => {
                    self.0.pending.lock().unwrap().remove(&id);
                    return Err(RpcError::new("timeout", format!("{method} took over {t:?}")));
                }
            },
            None => rx.await,
        };
        self.touch();
        answer.unwrap_or_else(|_| Err(RpcError::new("exited", "the sidecar stopped")))
    }

    /// Stops the sidecar if it runs (`shutdown`, then closing its stdin, then a kill).
    pub async fn stop(&self) {
        let proc = self.0.proc.lock().await.take();
        if let Some(p) = proc {
            shutdown(p).await;
        }
    }

    fn touch(&self) {
        *self.0.last_used.lock().unwrap() = Instant::now();
    }

    /// The running process's generation, starting one (and saying `hello`) when there is none or
    /// the last one died.
    async fn ensure(&self, slot: &mut Option<Proc>) -> Result<u64, RpcError> {
        if let Some(p) = slot.as_mut() {
            let exited =
                !p.alive.load(Ordering::Acquire) || matches!(p.child.try_wait(), Ok(Some(_)));
            if !exited {
                return Ok(p.generation);
            }
            tracing::info!("ai sidecar: exited, restarting");
            *slot = None;
        }
        let mut proc = self.spawn()?;
        let generation = proc.generation;
        let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.0.pending.lock().unwrap().insert(id, (generation, tx));
        let hello = async {
            write_line(&mut proc.stdin, &request_line(id, "hello", json!({})))
                .await
                .map_err(|e| RpcError::new("unavailable", format!("sidecar stdin: {e}")))?;
            match tokio::time::timeout(DEFAULT_TIMEOUT, rx).await {
                Ok(Ok(r)) => r,
                Ok(Err(_)) => Err(RpcError::new("unavailable", "the sidecar exited on start")),
                Err(_) => Err(RpcError::new("unavailable", "the sidecar did not answer hello")),
            }
        };
        let hello = match hello.await {
            Ok(v) => serde_json::from_value::<Hello>(v)
                .map_err(|e| RpcError::new("unavailable", format!("bad hello: {e}"))),
            Err(e) => Err(e),
        };
        let hello = match hello {
            Ok(h) => h,
            Err(e) => {
                self.0.pending.lock().unwrap().remove(&id);
                shutdown(proc).await;
                return Err(e);
            }
        };
        tracing::info!(version = %hello.version, pi_ai = %hello.pi_ai, "ai sidecar: started");
        *self.0.hello.lock().unwrap() = Some(hello);
        *slot = Some(proc);
        self.touch();
        self.watch_idle(generation);
        Ok(generation)
    }

    fn spawn(&self) -> Result<Proc, RpcError> {
        let launch = match &self.0.launch {
            Some(l) => l.clone(),
            None => locate().map_err(|e| RpcError::new("unavailable", e))?,
        };
        std::fs::create_dir_all(&self.0.data_dir).map_err(|e| {
            RpcError::new("unavailable", format!("{}: {e}", self.0.data_dir.display()))
        })?;
        let mut cmd = Command::new(&launch.program);
        cmd.args(&launch.args)
            .arg("--data-dir")
            .arg(&self.0.data_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn().map_err(|e| {
            RpcError::new("unavailable", format!("starting {}: {e}", launch.program.display()))
        })?;
        let generation = self.0.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let stderr = child.stderr.take().expect("piped");
        let alive = Arc::new(AtomicBool::new(true));
        tracing::debug!(program = %launch.program.display(), generation, "ai sidecar: spawned");

        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::debug!(target: "limusic_ai", "{line}");
            }
        });

        let inner = Arc::clone(&self.0);
        let flag = Arc::clone(&alive);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                dispatch(&inner, &line);
            }
            flag.store(false, Ordering::Release);
            // Whatever was still waiting on this process gets its answer now, not at its timeout.
            let dead: Vec<Reply> = {
                let mut pending = inner.pending.lock().unwrap();
                let ids: Vec<u64> = pending
                    .iter()
                    .filter(|(_, (g, _))| *g == generation)
                    .map(|(id, _)| *id)
                    .collect();
                ids.into_iter().filter_map(|id| pending.remove(&id)).map(|(_, tx)| tx).collect()
            };
            for tx in dead {
                let _ = tx.send(Err(RpcError::new("exited", "the sidecar stopped")));
            }
            tracing::debug!(generation, "ai sidecar: stdout closed");
        });

        Ok(Proc { child, stdin, generation, alive })
    }

    /// Stops this generation once nothing has been pending for [`IDLE_SHUTDOWN`].
    fn watch_idle(&self, generation: u64) {
        let inner = Arc::clone(&self.0);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(IDLE_CHECK).await;
                let mut slot = inner.proc.lock().await;
                if slot.as_ref().map(|p| p.generation) != Some(generation) {
                    return;
                }
                let busy = inner.pending.lock().unwrap().values().any(|(g, _)| *g == generation);
                let idle_for = inner.last_used.lock().unwrap().elapsed();
                if !busy && idle_for >= IDLE_SHUTDOWN {
                    if let Some(p) = slot.take() {
                        drop(slot);
                        tracing::debug!(generation, "ai sidecar: idle, stopping");
                        shutdown(p).await;
                    }
                    return;
                }
            }
        });
    }
}

fn request_line(id: u64, method: &str, params: Value) -> String {
    let mut line = json!({"id": id, "method": method, "params": params}).to_string();
    line.push('\n');
    line
}

async fn write_line(stdin: &mut ChildStdin, line: &str) -> std::io::Result<()> {
    stdin.write_all(line.as_bytes()).await?;
    stdin.flush().await
}

/// One stdout line: a response to its request, or an event to the sink.
fn dispatch(inner: &Inner, line: &str) {
    let Ok(msg) = serde_json::from_str::<Value>(line) else {
        tracing::debug!(line, "ai sidecar: not JSON on stdout");
        return;
    };
    if let Some(id) = msg.get("id").and_then(Value::as_u64) {
        let Some((_, tx)) = inner.pending.lock().unwrap().remove(&id) else { return };
        let answer = if msg.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(msg.get("result").cloned().unwrap_or(Value::Null))
        } else {
            Err(msg
                .get("error")
                .cloned()
                .and_then(|e| serde_json::from_value::<RpcError>(e).ok())
                .unwrap_or_else(|| RpcError::new("internal", "malformed error")))
        };
        let _ = tx.send(answer);
    } else if let Some(name) = msg.get("event").and_then(Value::as_str) {
        (inner.events)(name, msg.get("data").cloned().unwrap_or(Value::Null));
    }
}

async fn shutdown(mut p: Proc) {
    let _ = write_line(&mut p.stdin, &request_line(0, "shutdown", json!({}))).await;
    drop(p.stdin);
    if tokio::time::timeout(Duration::from_secs(3), p.child.wait()).await.is_err() {
        let _ = p.child.kill().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sink() -> (EventSink, Arc<Mutex<Vec<(String, Value)>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = Arc::clone(&seen);
        (Arc::new(move |n: &str, d: Value| s.lock().unwrap().push((n.to_owned(), d))), seen)
    }

    #[test]
    fn dispatch_routes_responses_and_events() {
        let (events, seen) = sink();
        let sc = Sidecar::new(PathBuf::from("/nonexistent"), None, events);
        let (tx, mut rx) = oneshot::channel();
        sc.0.pending.lock().unwrap().insert(7, (1, tx));
        let (tx2, mut rx2) = oneshot::channel();
        sc.0.pending.lock().unwrap().insert(8, (1, tx2));
        dispatch(&sc.0, r#"{"id":7,"ok":true,"result":{"x":1}}"#);
        dispatch(
            &sc.0,
            r#"{"id":8,"ok":false,"error":{"code":"not_configured","message":"log in"}}"#,
        );
        dispatch(&sc.0, r#"{"event":"login","data":{"loginId":"a","type":"progress"}}"#);
        dispatch(&sc.0, "garbage");
        assert_eq!(rx.try_recv().unwrap().unwrap(), json!({"x":1}));
        let err = rx2.try_recv().unwrap().unwrap_err();
        assert_eq!(err.code, "not_configured");
        assert_eq!(err.to_string(), "not_configured: log in");
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, "login");
        assert_eq!(seen[0].1["type"], "progress");
    }

    #[tokio::test]
    async fn missing_sidecar_is_unavailable() {
        let (events, _) = sink();
        let launch = Launch { program: PathBuf::from("/nonexistent/limusic-ai"), args: Vec::new() };
        let dir = std::env::temp_dir().join("limusic-ai-test-missing");
        let sc = Sidecar::new(dir, Some(launch), events);
        let err = sc.call("providers", json!({})).await.unwrap_err();
        assert_eq!(err.code, "unavailable");
    }

    /// A stand-in sidecar (a shell script) checks the plumbing: hello, a call, a crash, a restart.
    #[cfg(unix)]
    #[tokio::test]
    async fn restarts_after_a_crash() {
        let dir = std::env::temp_dir().join(format!("limusic-ai-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("fake.sh");
        std::fs::write(
            &script,
            r#"while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -E 's/.*"id":([0-9]+).*/\1/')
  case "$line" in
    *'"hello"'*) printf '{"id":%s,"ok":true,"result":{"version":"0.0.0","piAi":"x"}}\n' "$id" ;;
    *'"crash"'*) exit 1 ;;
    *) printf '{"event":"login","data":{"loginId":"l","type":"progress"}}\n{"id":%s,"ok":true,"result":{"echo":true}}\n' "$id" ;;
  esac
done
"#,
        )
        .unwrap();
        let launch = Launch { program: "sh".into(), args: vec![script.into_os_string()] };
        let (events, seen) = sink();
        let sc = Sidecar::new(dir.join("data"), Some(launch), events);
        assert_eq!(sc.hello().await.unwrap().version, "0.0.0");
        assert_eq!(sc.call("providers", json!({})).await.unwrap(), json!({"echo": true}));
        assert_eq!(seen.lock().unwrap().len(), 1);
        let gen1 = sc.0.generation.load(Ordering::Relaxed);
        let err = sc.call("crash", json!({})).await.unwrap_err();
        assert_eq!(err.code, "exited");
        assert_eq!(sc.call("providers", json!({})).await.unwrap(), json!({"echo": true}));
        assert_eq!(sc.0.generation.load(Ordering::Relaxed), gen1 + 1);
        sc.stop().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The real sidecar through `bun sidecar/src/main.ts`. Needs bun and the sidecar's
    /// dependencies installed (`bun install` in `sidecar/`).
    #[tokio::test]
    #[ignore]
    async fn real_sidecar_hello_and_providers() {
        let launch = dev_launch().expect("bun and sidecar/src/main.ts");
        let dir = std::env::temp_dir().join(format!("limusic-ai-real-{}", std::process::id()));
        let (events, _) = sink();
        let sc = Sidecar::new(dir.clone(), Some(launch), events);
        let hello = sc.hello().await.unwrap();
        assert!(!hello.version.is_empty() && !hello.pi_ai.is_empty(), "{hello:?}");
        let providers = sc.call("providers", json!({})).await.unwrap();
        let providers: Vec<super::super::translate::AiProvider> =
            serde_json::from_value(providers).unwrap();
        assert!(providers.iter().any(|p| p.id == "openai-codex"), "{providers:?}");
        let classifiers = sc.call("classifier_providers", json!({})).await.unwrap();
        let classifiers: Vec<super::super::translate::AiClassifierProvider> =
            serde_json::from_value(classifiers).unwrap();
        let typesafe = classifiers.iter().find(|c| c.provider.id == "typesafe").unwrap();
        assert!(typesafe.provider.api_key && !typesafe.models.is_empty(), "{typesafe:?}");
        let line = json!({ "original": ["雨が", "止んだら"], "translated": ["비가 ", "그치면"] });
        let unpaid = json!({ "provider": "typesafe", "model": null, "lines": [line] });
        assert_eq!(sc.call("match_words", unpaid).await.unwrap_err().code, "not_configured");
        sc.stop().await;
        std::fs::remove_dir_all(&dir).ok();
    }
}

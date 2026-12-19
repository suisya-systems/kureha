//! The model, run as child processes, and the registry of those processes, which also holds
//! the gate.
//!
//! Only the runner task that owns a child, while the child is not yet reaped, signals its
//! process group: its pid, which is the group id, cannot be reused before the reap. Stop never
//! signals a group itself; it asks each runner to.

use super::isolate::Isolation;
use std::collections::HashMap;
use std::future::Future;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::{oneshot, watch};

/// Why a model call gave no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelError {
    /// The gate is closed: no model call is started.
    GateClosed,
    /// Stop killed the call: nothing is to be sent for it.
    Stopped,
    /// The call's own deadline passed: its child, if any, was killed and reaped.
    TimedOut,
    /// The day's cap of model calls (this many) is used up: no child was started.
    CapReached(u32),
    /// The model failed (it could not start, exited with an error, or printed no UTF-8).
    Failed(String),
}

/// Asks the model. The children registry is passed so that a model run as a process registers
/// there, where stop finds it.
pub trait Model: Send + Sync + 'static {
    fn ask(
        &self,
        children: &Arc<Children>,
        prompt: String,
    ) -> impl Future<Output = Result<String, ModelError>> + Send;

    /// Like `ask`, but ends with `TimedOut` once `deadline` passes. The default only drops the
    /// wait; a model run as a process overrides it so that its child is killed too.
    fn ask_within(
        &self,
        children: &Arc<Children>,
        prompt: String,
        deadline: Duration,
    ) -> impl Future<Output = Result<String, ModelError>> + Send {
        let ask = self.ask(children, prompt);
        async move {
            tokio::time::timeout(deadline, ask)
                .await
                .unwrap_or(Err(ModelError::TimedOut))
        }
    }
}

/// The model as a command: the prompt on its stdin, its stdout (trimmed) the answer.
#[derive(Debug, Clone)]
pub struct ChildModel {
    argv: Vec<String>,
    isolation: Option<Arc<Isolation>>,
}

impl ChildModel {
    /// A model child with no Landlock isolation (the tests' stand-ins). The bot builds its
    /// model with [`ChildModel::isolated`] and [`Isolation::for_bot`].
    pub fn new(argv: Vec<String>) -> Self {
        ChildModel {
            argv,
            isolation: None,
        }
    }

    /// A model child that runs under `isolation`.
    pub fn isolated(argv: Vec<String>, isolation: Isolation) -> Self {
        ChildModel {
            argv,
            isolation: Some(Arc::new(isolation)),
        }
    }
}

impl Model for ChildModel {
    async fn ask(&self, children: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        let rx = children.spawn(&self.argv, prompt, None, self.isolation.as_deref())?;
        match rx.await {
            Ok(result) => result,
            Err(_) => Err(ModelError::Stopped),
        }
    }

    async fn ask_within(
        &self,
        children: &Arc<Children>,
        prompt: String,
        deadline: Duration,
    ) -> Result<String, ModelError> {
        let rx = children.spawn(
            &self.argv,
            prompt,
            Some(deadline),
            self.isolation.as_deref(),
        )?;
        match rx.await {
            Ok(result) => result,
            Err(_) => Err(ModelError::Stopped),
        }
    }
}

/// What a stop found and did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stopped {
    /// Whether the gate was open before this stop.
    pub was_open: bool,
    /// How many runners were asked to kill their child.
    pub asked: usize,
    /// How many children were not reaped within the limit.
    pub left: usize,
}

struct Entry {
    pgid: i32,
    kill: Option<oneshot::Sender<()>>,
}

struct State {
    open: bool,
    next_id: u64,
    spawned: u64,
    entries: HashMap<u64, Entry>,
}

/// The running model processes and the gate, under one lock.
pub struct Children {
    state: Mutex<State>,
    count: watch::Sender<usize>,
    env_allow: Vec<String>,
}

/// The variables a model child gets from the bot's environment; every other one is cleared.
pub const DEFAULT_ENV_ALLOW: [&str; 3] = ["PATH", "HOME", "LANG"];

impl Default for Children {
    fn default() -> Self {
        Self::new()
    }
}

impl Children {
    pub fn new() -> Self {
        Children {
            state: Mutex::new(State {
                open: true,
                next_id: 0,
                spawned: 0,
                entries: HashMap::new(),
            }),
            count: watch::Sender::new(0),
            env_allow: DEFAULT_ENV_ALLOW.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// Replaces the allow-list of variables a model child inherits.
    pub fn with_env_allow(mut self, names: Vec<String>) -> Self {
        self.env_allow = names;
        self
    }

    /// Whether the gate is open.
    pub fn is_open(&self) -> bool {
        self.state.lock().unwrap().open
    }

    /// Sets the gate without touching any process: closed at a start whose stored gate is
    /// closed, open on the person's resume word. Returns whether it was open before.
    pub fn set_open(&self, open: bool) -> bool {
        let mut state = self.state.lock().unwrap();
        std::mem::replace(&mut state.open, open)
    }

    /// How many model processes were started in all.
    pub fn spawned(&self) -> u64 {
        self.state.lock().unwrap().spawned
    }

    /// The pids (each also its process group id) of the model processes not yet reaped.
    pub fn pids(&self) -> Vec<i32> {
        let state = self.state.lock().unwrap();
        let mut pids: Vec<i32> = state.entries.values().map(|e| e.pgid).collect();
        pids.sort_unstable();
        pids
    }

    /// Starts `argv` in a process group of its own with `prompt` on its stdin, unless the gate
    /// is closed. The gate check and the registration happen under the lock `stop_all` takes,
    /// so no process starts after a stop closed the gate. With a `deadline`, the runner kills
    /// and reaps this child's group when it passes and answers `TimedOut`; nothing else is
    /// touched and the gate stays open.
    pub fn run(
        self: &Arc<Self>,
        argv: &[String],
        prompt: String,
        deadline: Option<Duration>,
    ) -> Result<oneshot::Receiver<Result<String, ModelError>>, ModelError> {
        self.spawn(argv, prompt, deadline, None)
    }

    /// `run`, with the child put under `isolation` between fork and exec when one is given.
    /// When the ruleset cannot be built or applied, no model program runs.
    fn spawn(
        self: &Arc<Self>,
        argv: &[String],
        prompt: String,
        deadline: Option<Duration>,
        isolation: Option<&Isolation>,
    ) -> Result<oneshot::Receiver<Result<String, ModelError>>, ModelError> {
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| ModelError::Failed("no model command".into()))?;
        // The environment is cleared and the working folder is fresh and empty. With an
        // isolation, Landlock refuses the child the DB and the token file (`isolate.rs`); the
        // ruleset was built at startup, and only this folder is added to it here.
        let dir = TempDir::new()
            .map_err(|e| ModelError::Failed(format!("no working folder for {program}: {e}")))?;
        let ruleset = isolation
            .map(|i| i.for_child(&dir.0))
            .transpose()
            .map_err(|e| ModelError::Failed(format!("no isolation for {program}: {e}")))?;
        let mut state = self.state.lock().unwrap();
        if !state.open {
            return Err(ModelError::GateClosed);
        }
        let mut command = Command::new(program);
        if let Some(fd) = ruleset {
            // SAFETY: the hook makes two plain system calls and touches no memory of the
            // parent; the ruleset is held open by `isolation` until `spawn` below returns.
            unsafe {
                command.pre_exec(move || super::isolate::restrict_self(fd));
            }
        }
        command.env_clear();
        for name in &self.env_allow {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let child = command
            .args(args)
            .current_dir(&dir.0)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| ModelError::Failed(format!("{program}: {e}")))?;
        let pgid = child
            .id()
            .and_then(|p| i32::try_from(p).ok())
            .ok_or_else(|| ModelError::Failed("the model exited before it was seen".into()))?;
        let id = state.next_id;
        state.next_id += 1;
        state.spawned += 1;
        let (kill_tx, kill_rx) = oneshot::channel();
        state.entries.insert(
            id,
            Entry {
                pgid,
                kill: Some(kill_tx),
            },
        );
        self.count.send_replace(state.entries.len());
        drop(state);

        let (tx, rx) = oneshot::channel();
        let guard = Guard {
            children: self.clone(),
            id,
            pgid,
            armed: true,
            _dir: dir,
        };
        tokio::spawn(runner(guard, child, kill_rx, prompt, deadline, tx));
        Ok(rx)
    }

    /// Closes the gate, asks every runner to kill its child's group, and waits at most `limit`
    /// until every child is reaped.
    pub async fn stop_all(&self, limit: Duration) -> Stopped {
        let (was_open, asked) = {
            let mut state = self.state.lock().unwrap();
            let was_open = state.open;
            state.open = false;
            let mut asked = 0;
            for entry in state.entries.values_mut() {
                if let Some(kill) = entry.kill.take() {
                    let _ = kill.send(());
                    asked += 1;
                }
            }
            (was_open, asked)
        };
        // The watch channel holds the count, so a removal before this wait is not missed.
        let mut count = self.count.subscribe();
        let reaped = tokio::time::timeout(limit, count.wait_for(|n| *n == 0))
            .await
            .is_ok();
        let left = if reaped { 0 } else { *count.borrow() };
        Stopped {
            was_open,
            asked,
            left,
        }
    }

    fn remove(&self, id: u64) {
        let mut state = self.state.lock().unwrap();
        state.entries.remove(&id);
        self.count.send_replace(state.entries.len());
    }
}

/// Sends SIGKILL to a process group. Refuses a group id below 2: 0 and 1 would name the
/// caller's own group or init.
fn kill_group(pgid: i32) {
    if pgid < 2 {
        return;
    }
    // SAFETY: killpg has no memory effects; the group's leader is unreaped (see the callers).
    unsafe {
        libc::killpg(pgid, libc::SIGKILL);
    }
}

/// Removes a runner's entry when the runner ends, and kills the group if the runner ends
/// (panic, or the runtime dropping it) while the child is not yet reaped.
struct Guard {
    children: Arc<Children>,
    id: u64,
    pgid: i32,
    armed: bool,
    /// Dropped last: the folder goes when the runner ends, after the child is reaped or killed.
    _dir: TempDir,
}

/// A fresh empty folder under the temp folder, removed on drop.
struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new() -> std::io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "kureha-model-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        // A folder left by a crashed bot whose pid was reused: start from an empty one.
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir(&path)?;
        Ok(TempDir(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if self.armed {
            kill_group(self.pgid);
        }
        self.children.remove(self.id);
    }
}

async fn runner(
    mut guard: Guard,
    mut child: Child,
    kill: oneshot::Receiver<()>,
    prompt: String,
    deadline: Option<Duration>,
    tx: oneshot::Sender<Result<String, ModelError>>,
) {
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    // Write and read at once, so a long prompt cannot block against a model that writes early.
    let writer = tokio::spawn(async move {
        if let Some(mut stdin) = stdin {
            let _ = stdin.write_all(prompt.as_bytes()).await;
            let _ = stdin.shutdown().await;
        }
    });
    let mut reader = tokio::spawn(async move {
        let mut out = Vec::new();
        if let Some(mut stdout) = stdout {
            let _ = stdout.read_to_end(&mut out).await;
        }
        out
    });

    // A `wait` that has not returned Ready has not reaped the child.
    // One absolute deadline for the whole call, output collection included.
    let end = deadline.map(|d| tokio::time::Instant::now() + d);
    let expiry = async {
        match end {
            Some(end) => tokio::time::sleep_until(end).await,
            None => std::future::pending().await,
        }
    };
    let (status, killed, timed_out) = tokio::select! {
        status = child.wait() => (status, false, false),
        _ = kill => {
            kill_group(guard.pgid);
            (child.wait().await, true, false)
        }
        _ = expiry => {
            kill_group(guard.pgid);
            (child.wait().await, true, true)
        }
    };
    guard.armed = false;

    if killed {
        writer.abort();
        reader.abort();
        if timed_out {
            let _ = tx.send(Err(ModelError::TimedOut));
        }
        // Dropping `tx` unsent tells the asker it was stopped.
        return;
    }
    let grace = Duration::from_secs(2);
    let budget = match end {
        Some(end) => grace.min(end.saturating_duration_since(tokio::time::Instant::now())),
        None => grace,
    };
    let out = match tokio::time::timeout(budget, &mut reader).await {
        Ok(Ok(out)) => out,
        // The deadline, not the grace, ended the wait: the call is late. The leader is already
        // reaped, so its group is not signalled.
        _ if end.is_some_and(|end| tokio::time::Instant::now() >= end) => {
            reader.abort();
            writer.abort();
            let _ = tx.send(Err(ModelError::TimedOut));
            return;
        }
        // A descendant that left the group may hold stdout: take nothing more from it.
        _ => Vec::new(),
    };
    reader.abort();
    writer.abort();
    let result = match status {
        Err(e) => Err(ModelError::Failed(format!("wait: {e}"))),
        Ok(s) if !s.success() => Err(ModelError::Failed(format!("the model exited with {s}"))),
        Ok(_) => String::from_utf8(out)
            .map(|s| s.trim().to_string())
            .map_err(|_| ModelError::Failed("the model printed no UTF-8".into())),
    };
    let _ = tx.send(result);
}

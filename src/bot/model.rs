//! The model, run as child processes, and the registry of those processes, which also holds
//! the gate.
//!
//! Only the runner task that owns a child, while the child is not yet reaped, signals its
//! process group: its pid, which is the group id, cannot be reused before the reap. Stop never
//! signals a group itself; it asks each runner to.

use super::egress::Door;
use super::isolate::{Isolation, NoInherited};
use super::netns::Bound;
use super::no_model::Why;
use std::collections::HashMap;
use std::future::Future;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::{oneshot, watch};

/// Why a model call gave no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelError {
    /// The gate is closed: no model call is started.
    GateClosed,
    /// This run has no model ([`Children::set_no_model`]): nothing was handed over or counted.
    NoModel,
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

/// The model of a start that may have none (kureha#335): without one every call is refused, and the
/// program holds nothing that could start a child.
impl<M: Model> Model for Option<M> {
    async fn ask(&self, children: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        match self {
            Some(model) => model.ask(children, prompt).await,
            None => Err(ModelError::NoModel),
        }
    }

    async fn ask_within(
        &self,
        children: &Arc<Children>,
        prompt: String,
        deadline: Duration,
    ) -> Result<String, ModelError> {
        match self {
            Some(model) => model.ask_within(children, prompt, deadline).await,
            None => Err(ModelError::NoModel),
        }
    }
}

/// The model as a command: the prompt on its stdin, its stdout (trimmed) the answer.
#[derive(Debug, Clone)]
pub struct ChildModel {
    argv: Vec<String>,
    isolation: Option<Arc<Isolation>>,
    bound: Option<Arc<Bound>>,
    /// Variables passed from the bot's environment besides the children registry's own
    /// (`KUREHA_MODEL_ENV`, kureha#160).
    env: Vec<String>,
}

impl ChildModel {
    /// A model child with no isolation (the tests' stand-ins). The bot builds its
    /// model with [`ChildModel::isolated`] and [`Isolation::for_bot`], bounded by
    /// [`ChildModel::with_bound`].
    pub fn new(argv: Vec<String>) -> Self {
        ChildModel {
            argv,
            isolation: None,
            bound: None,
            env: Vec::new(),
        }
    }

    /// A model child that runs under `isolation`: it writes only its own fresh working folder,
    /// which is also its `HOME` and `TMPDIR` (kureha#160).
    pub fn isolated(argv: Vec<String>, isolation: Isolation) -> Self {
        ChildModel {
            argv,
            isolation: Some(Arc::new(isolation)),
            bound: None,
            env: Vec::new(),
        }
    }

    /// The same model, each child also given these variables from the bot's environment (a
    /// CLI's credential, as `KUREHA_MODEL_ENV` names them). Those kureha sets for the child
    /// itself (`HOME`, `TMPDIR`, the proxies) are set after them and win.
    pub fn with_env(mut self, names: Vec<String>) -> Self {
        self.env = names;
        self
    }

    /// The same model, each child's only way out being the bot's relay to the allowed API hosts:
    /// on Linux from a network namespace of its own (kureha#155, `netns.rs`), on macOS by the
    /// sandbox profile it is isolated with (kureha#221, `netns_macos.rs`), so there every call of
    /// a model that is not [`ChildModel::isolated`] fails.
    pub fn with_bound(mut self, bound: Bound) -> Self {
        self.bound = Some(Arc::new(bound));
        self
    }
}

impl Model for ChildModel {
    async fn ask(&self, children: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        let rx = children.spawn(
            &self.argv,
            prompt,
            None,
            self.isolation.as_deref(),
            self.bound.as_deref(),
            &self.env,
        )?;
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
            self.bound.as_deref(),
            &self.env,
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
    /// How many times the gate was closed, or asked to close.
    closings: u64,
    next_id: u64,
    spawned: u64,
    entries: HashMap<u64, Entry>,
}

/// The stops as a piece of work began (kureha#483): how often the gate was closed by then, and how
/// many stops were asked for. A stop moves the second as it arrives and the first as it closes the
/// gate, and no resume moves either back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Began {
    pub(super) closings: u64,
    pub(super) asked: u64,
}

/// What a message is held to since its arrival (`answer::StopCount`). The cancels in it are the
/// outbox's and say nothing about a child.
impl From<(u64, u64, u64)> for Began {
    fn from((closings, asked, _cancels): (u64, u64, u64)) -> Self {
        Began { closings, asked }
    }
}

/// The running model processes and the gate, under one lock. A handle: [`Children::held_to`] makes
/// another one on the same processes and the same gate.
pub struct Children {
    shared: Arc<Shared>,
    env_allow: Vec<String>,
    /// The beginning of the work this handle is for; no child starts through it once a stop came
    /// since. `None` looks at the gate alone.
    began: Option<Began>,
}

struct Shared {
    state: Mutex<State>,
    /// How many stops were asked for (`stop::Stops`, which counts them).
    stops_asked: Arc<AtomicU64>,
    /// Why this run has no model (kureha#335). Not the gate: a resume lifts nothing of it.
    no_model: OnceLock<Why>,
    count: watch::Sender<usize>,
    /// How many relays of bounded children are alive (kureha#155).
    relays: watch::Sender<usize>,
    /// What the relays refused, each once, in the order first refused: a host name, or `None`
    /// for a target that does not read as one.
    refused: watch::Sender<Vec<Option<String>>>,
    /// The part of `refused` the person is to be told about (kureha#172): a target a call that
    /// failed had refused, or one noted with [`Children::note_refused`]. A target refused in a
    /// call that still ended ok is listed in `refused` only: nothing is asked of the person.
    to_tell: watch::Sender<Vec<Option<String>>>,
}

impl Shared {
    /// Whether a stop came since `began`; `state` is this one's, locked by the caller.
    fn stopped_since(&self, state: &State, began: Began) -> bool {
        state.closings != began.closings || self.stops_asked.load(Ordering::SeqCst) != began.asked
    }
}

/// The most refused targets listed in a bot run (and in one call's failure): a child that names
/// host after host brings at most this many DMs.
pub const MAX_REFUSED: usize = 20;

/// Adds `target` to a bounded list of refused targets, once.
fn push_once(list: &watch::Sender<Vec<Option<String>>>, target: Option<String>) {
    list.send_if_modified(|list| {
        if list.len() >= MAX_REFUSED || list.contains(&target) {
            false
        } else {
            list.push(target);
            true
        }
    });
}

/// The door of a bounded child: the relay socket on its own loopback, where no other program is.
#[cfg(target_os = "linux")]
fn door_of(_ours: &std::os::fd::OwnedFd) -> Door {
    Door {
        port: super::egress::PORT,
        word: None,
        held: None,
    }
}

/// The door of a bounded child: a port of the machine's loopback, lent to it with a word.
#[cfg(target_os = "macos")]
fn door_of(ours: &super::netns::Lent) -> Door {
    ours.door()
}

/// The command line that starts `argv` in `dir`. What bounds the network is applied between fork
/// and exec, not here.
#[cfg(target_os = "linux")]
fn command_line(
    dir: &WorkDir,
    argv: &[String],
    _door: Option<&Door>,
) -> std::io::Result<Vec<String>> {
    match dir {
        WorkDir::Isolated(child) => child.command(argv),
        WorkDir::Plain(_) => Ok(argv.to_vec()),
    }
}

/// The command line that starts `argv` in `dir`. The isolation's sandbox profile holds the
/// network's bound too, so a child with a `door` and no isolation is refused.
#[cfg(target_os = "macos")]
fn command_line(
    dir: &WorkDir,
    argv: &[String],
    door: Option<&Door>,
) -> std::io::Result<Vec<String>> {
    match (dir, door) {
        (WorkDir::Isolated(child), door) => child.command(argv, door.map(|d| d.port)),
        (WorkDir::Plain(_), None) => Ok(argv.to_vec()),
        (WorkDir::Plain(_), Some(_)) => Err(std::io::Error::other(
            "on macOS a network bound needs the isolation",
        )),
    }
}

/// Lowers the count of live relays when the relay task ends, whichever way.
struct RelayAlive(Arc<Children>);

impl Drop for RelayAlive {
    fn drop(&mut self) {
        self.0
            .shared
            .relays
            .send_modify(|n| *n = n.saturating_sub(1));
    }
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
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    open: true,
                    closings: 0,
                    next_id: 0,
                    spawned: 0,
                    entries: HashMap::new(),
                }),
                stops_asked: Arc::default(),
                no_model: OnceLock::new(),
                count: watch::Sender::new(0),
                relays: watch::Sender::new(0),
                refused: watch::Sender::new(Vec::new()),
                to_tell: watch::Sender::new(Vec::new()),
            }),
            env_allow: DEFAULT_ENV_ALLOW.iter().map(|s| s.to_string()).collect(),
            began: None,
        }
    }

    /// The count of the stops asked for, for the one that counts them.
    pub(super) fn stops_asked(&self) -> Arc<AtomicU64> {
        self.shared.stops_asked.clone()
    }

    /// The handle for a call of the work that began at `began`: a child starts through it only
    /// while no stop has come since, also when a resume followed (kureha#483). Refused at once when
    /// one has, so that such a call is not counted; `None` is work that a stop met as it began.
    pub(super) fn held_to(&self, began: Option<Began>) -> Result<Arc<Self>, ModelError> {
        let state = self.shared.state.lock().unwrap();
        match began {
            Some(began) if self.shared.stopped_since(&state, began) => Err(ModelError::Stopped),
            _ if !state.open => Err(ModelError::GateClosed),
            None => Err(ModelError::Stopped),
            Some(_) => Ok(Arc::new(Children {
                shared: self.shared.clone(),
                env_allow: self.env_allow.clone(),
                began,
            })),
        }
    }

    /// Whether the gate is open and no stop has come since `began`.
    pub(super) fn unstopped_since(&self, began: Began) -> bool {
        let state = self.shared.state.lock().unwrap();
        state.open && !self.shared.stopped_since(&state, began)
    }

    /// How many relays of bounded children are alive now.
    pub fn relays(&self) -> usize {
        *self.shared.relays.borrow()
    }

    /// Waits until exactly `n` relays are alive.
    pub async fn wait_relays(&self, n: usize) {
        let mut rx = self.shared.relays.subscribe();
        let _ = rx.wait_for(|alive| *alive == n).await;
    }

    /// What the relays refused in this run, each once, in the order first refused: a host name,
    /// or `None` for a target that does not read as one.
    pub fn refused(&self) -> Vec<Option<String>> {
        self.shared.refused.borrow().clone()
    }

    /// Notes a target a relay refused (it is listed once, and only while fewer than
    /// [`MAX_REFUSED`] are listed).
    pub fn note_refused(&self, target: Option<String>) {
        self.list_refused(target.clone());
        self.tell_refused(target);
    }

    /// Lists a refused target without asking anything of the person.
    fn list_refused(&self, target: Option<String>) {
        push_once(&self.shared.refused, target);
    }

    /// Marks a refused target as one the person is to be told about.
    fn tell_refused(&self, target: Option<String>) {
        push_once(&self.shared.to_tell, target);
    }

    /// Wakes on each new refused target the person is to be told about.
    pub fn watch_refused(&self) -> watch::Receiver<Vec<Option<String>>> {
        self.shared.to_tell.subscribe()
    }

    /// Replaces the allow-list of variables a model child inherits.
    pub fn with_env_allow(mut self, names: Vec<String>) -> Self {
        self.env_allow = names;
        self
    }

    /// Whether the gate is open.
    pub fn is_open(&self) -> bool {
        self.shared.state.lock().unwrap().open
    }

    /// `None` while the gate is closed, else how many times it was closed before, both read at
    /// once. The same answer later means that it has not been closed in between, also when a
    /// resume followed a close (kureha#309).
    pub(super) fn open_since(&self) -> Option<u64> {
        let state = self.shared.state.lock().unwrap();
        state.open.then_some(state.closings)
    }

    /// Sets the gate without touching any process: closed at a start whose stored gate is
    /// closed, open on the person's resume word. Returns whether it was open before.
    pub fn set_open(&self, open: bool) -> bool {
        let mut state = self.shared.state.lock().unwrap();
        if !open {
            state.closings += 1;
        }
        std::mem::replace(&mut state.open, open)
    }

    /// Marks this run as one with no model, for good: no child starts in it, whatever the gate is.
    /// To be set before anything can ask the model; a second mark changes nothing.
    pub fn set_no_model(&self, why: Why) {
        let _ = self.shared.no_model.set(why);
    }

    /// Why this run has no model; `None` in a run with one. Whoever asks the model, or hands a text
    /// out, asks this first: before a call is counted, a cost or a `handover` row is written, or a
    /// slot is used up.
    pub fn no_model(&self) -> Option<Why> {
        self.shared.no_model.get().copied()
    }

    /// How many model processes were started in all.
    pub fn spawned(&self) -> u64 {
        self.shared.state.lock().unwrap().spawned
    }

    /// The pids (each also its process group id) of the model processes not yet reaped.
    pub fn pids(&self) -> Vec<i32> {
        let state = self.shared.state.lock().unwrap();
        let mut pids: Vec<i32> = state.entries.values().map(|e| e.pgid).collect();
        pids.sort_unstable();
        pids
    }

    /// Starts `argv` in a process group of its own with `prompt` on its stdin, unless the gate
    /// is closed or the run has no model. The gate check and the registration happen under the lock `stop_all` takes,
    /// so no process starts after a stop closed the gate. With a `deadline`, the runner kills
    /// and reaps this child's group when it passes and answers `TimedOut`; nothing else is
    /// touched and the gate stays open.
    pub fn run(
        self: &Arc<Self>,
        argv: &[String],
        prompt: String,
        deadline: Option<Duration>,
    ) -> Result<oneshot::Receiver<Result<String, ModelError>>, ModelError> {
        self.spawn(argv, prompt, deadline, None, None, &[])
    }

    /// `run`, with the child put under `isolation` between fork and exec when one is given, and
    /// in the network `bound` when one is given. With either, the child gets no descriptor but its
    /// stdin, stdout and stderr. When one of these cannot be applied, no model program runs; when a
    /// bounded child hands over no relay socket, it is killed and reaped and the call fails.
    /// `extra_env` names variables passed from the bot's environment besides `env_allow`.
    fn spawn(
        self: &Arc<Self>,
        argv: &[String],
        prompt: String,
        deadline: Option<Duration>,
        isolation: Option<&Isolation>,
        bound: Option<&Bound>,
        extra_env: &[String],
    ) -> Result<oneshot::Receiver<Result<String, ModelError>>, ModelError> {
        // Before a folder is made for the child.
        if self.no_model().is_some() {
            return Err(ModelError::NoModel);
        }
        let program = argv
            .first()
            .ok_or_else(|| ModelError::Failed("no model command".into()))?;
        // The environment is cleared and the working folder is fresh and empty. With an
        // isolation, the child is refused the DB and the token file and may write only this
        // folder, its `HOME` and `TMPDIR` too. On Linux Landlock does it (`isolate.rs`): the
        // base layer was built at startup, and only this child's own layer is built here. On
        // macOS the command line starts the program under a sandbox profile
        // (`isolate_macos.rs`), which holds the network's bound too.
        let dir = match isolation {
            Some(i) => WorkDir::Isolated(
                i.for_child()
                    .map_err(|e| ModelError::Failed(format!("no isolation for {program}: {e}")))?,
            ),
            None => WorkDir::Plain(TempDir::new().map_err(|e| {
                ModelError::Failed(format!("no working folder for {program}: {e}"))
            })?),
        };
        let side = bound
            .map(|b| b.for_child())
            .transpose()
            .map_err(|e| ModelError::Failed(format!("no network bound for {program}: {e}")))?;
        let door = side.as_ref().map(|(ours, _)| door_of(ours));
        let line = command_line(&dir, argv, door.as_ref())
            .map_err(|e| ModelError::Failed(format!("no isolation for {program}: {e}")))?;
        let restrict = match &dir {
            WorkDir::Isolated(child) => child.restrict(),
            WorkDir::Plain(_) => None,
        };
        // Neither the isolation nor the bound judges what is open already (kureha#349).
        let handed = (isolation.is_some() || bound.is_some())
            .then(NoInherited::prepare)
            .transpose()
            .map_err(|e| ModelError::Failed(format!("no isolation for {program}: {e}")))?;
        let mut state = self.shared.state.lock().unwrap();
        if self.no_model().is_some() {
            return Err(ModelError::NoModel);
        }
        // From this look on the call runs: a stop that comes later waits for the lock, finds the
        // child and kills it. One that came since the work began starts none, whatever the gate is.
        if self
            .began
            .is_some_and(|began| self.shared.stopped_since(&state, began))
        {
            return Err(ModelError::Stopped);
        }
        if !state.open {
            return Err(ModelError::GateClosed);
        }
        let mut command = Command::new(&line[0]);
        let (ours, child_side) = match side {
            Some((ours, child_side)) => (Some(ours), Some(Arc::new(child_side))),
            None => (None, None),
        };
        if let Some(mut handed) = handed {
            let child_side = child_side.clone();
            // SAFETY: the hook makes plain system calls on memory made before the fork and
            // allocates nothing; both layers are held open by `dir`, and the child's end of the
            // pair by `child_side`, until `spawn` below returns.
            unsafe {
                command.pre_exec(move || {
                    if let Some(side) = &child_side {
                        side.enter()?;
                    }
                    if let Some(restrict) = restrict {
                        restrict.apply()?;
                    }
                    handed.apply()?;
                    if let Some(side) = &child_side {
                        side.seal()?;
                    }
                    Ok(())
                });
            }
        }
        command.env_clear();
        for name in self.env_allow.iter().chain(extra_env) {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        if isolation.is_some() {
            command.env("HOME", dir.path()).env("TMPDIR", dir.path());
        }
        if let Some(door) = &door {
            let url = super::egress::proxy_url(door.port, door.word.as_deref());
            for name in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
                command.env(name, &url);
            }
        }
        let mut child = command
            .args(&line[1..])
            .current_dir(dir.path())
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
        drop(child_side);
        // The child handed its relay socket over before its exec, which `spawn` waited for (on
        // macOS the bot had it already).
        let relay = match (bound, &ours, door) {
            (Some(bound), Some(ours), Some(door)) => match super::netns::take_listener(ours) {
                Ok(listener) => Some((bound, listener, door)),
                Err(e) => {
                    kill_group(pgid);
                    tokio::spawn(async move {
                        let _ = child.wait().await;
                    });
                    return Err(ModelError::Failed(format!(
                        "no network bound for {program}: {e}"
                    )));
                }
            },
            _ => None,
        };
        let refused_here: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
        let relay = relay.map(|(bound, listener, door)| {
            self.shared.relays.send_modify(|n| *n += 1);
            let alive = RelayAlive(self.clone());
            let children = self.clone();
            let here = refused_here.clone();
            let on_refused: super::egress::OnRefused = Arc::new(move |target: Option<String>| {
                {
                    let mut here = here.lock().unwrap();
                    if here.len() < MAX_REFUSED && !here.contains(&target) {
                        here.push(target.clone());
                    }
                }
                // Listed now; told to the person only if the call fails (kureha#172).
                children.list_refused(target);
            });
            let (hosts, dial) = (bound.hosts_shared(), bound.dial());
            tokio::spawn(async move {
                let _alive = alive;
                let _ = super::egress::serve_fd(listener, door, hosts, dial, on_refused).await;
            })
            .abort_handle()
        });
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
        self.shared.count.send_replace(state.entries.len());
        drop(state);

        let (tx, rx) = oneshot::channel();
        let guard = Guard {
            children: self.clone(),
            id,
            pgid,
            armed: true,
            relay,
            _dir: dir,
        };
        tokio::spawn(runner(
            guard,
            child,
            kill_rx,
            prompt,
            deadline,
            tx,
            refused_here,
        ));
        Ok(rx)
    }

    /// Closes the gate, asks every runner to kill its child's group, and waits at most `limit`
    /// until every child is reaped.
    pub async fn stop_all(&self, limit: Duration) -> Stopped {
        let (was_open, asked) = {
            let mut state = self.shared.state.lock().unwrap();
            let was_open = state.open;
            state.open = false;
            state.closings += 1;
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
        let mut count = self.shared.count.subscribe();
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
        let mut state = self.shared.state.lock().unwrap();
        state.entries.remove(&id);
        self.shared.count.send_replace(state.entries.len());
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
    /// The bounded child's relay task, aborted when the runner ends (kureha#155).
    relay: Option<tokio::task::AbortHandle>,
    /// Dropped last: the folder goes when the runner ends, after the child is reaped or killed.
    _dir: WorkDir,
}

/// A child's working folder: its own isolated one (kureha#160), or a plain fresh one.
enum WorkDir {
    Isolated(super::isolate::ChildIsolation),
    Plain(TempDir),
}

impl WorkDir {
    fn path(&self) -> &std::path::Path {
        match self {
            WorkDir::Isolated(child) => child.dir(),
            WorkDir::Plain(dir) => &dir.0,
        }
    }
}

/// A fresh empty folder under the temp folder, removed on drop.
struct TempDir(std::path::PathBuf);

/// The number of the next [`TempDir`].
static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

impl TempDir {
    /// What stands at a name (a folder left by a crashed bot whose pid was reused, or one of the
    /// person's) is left as it is, and the next number taken.
    fn new() -> std::io::Result<Self> {
        let path = super::workroot::first_free(&NEXT_DIR, |n| {
            let path =
                std::env::temp_dir().join(format!("kureha-model-{}-{n}", std::process::id()));
            std::fs::create_dir(&path).map(|()| path)
        })?;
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
        if let Some(relay) = &self.relay {
            relay.abort();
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
    refused: Arc<Mutex<Vec<Option<String>>>>,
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
            tell_refused_of(&guard.children, &refused);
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
            tell_refused_of(&guard.children, &refused);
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
    // A failure that followed a refusal of its relay names what was refused (kureha#155).
    let result = match result {
        Err(ModelError::Failed(why)) => {
            let refused = refused.lock().unwrap();
            if refused.is_empty() {
                Err(ModelError::Failed(why))
            } else {
                let named: Vec<&str> = refused
                    .iter()
                    .map(|t| t.as_deref().unwrap_or("an unreadable target"))
                    .collect();
                Err(ModelError::Failed(format!(
                    "{why}; the network bound refused: {}",
                    named.join(", ")
                )))
            }
        }
        other => other,
    };
    if result.is_err() {
        tell_refused_of(&guard.children, &refused);
    }
    let _ = tx.send(result);
}

/// A call that failed hands what its relay refused to the person's DMs (kureha#172); a call
/// that ended ok never does, whatever its child tried on the side.
fn tell_refused_of(children: &Children, refused: &Mutex<Vec<Option<String>>>) {
    let list = refused.lock().unwrap().clone();
    for target in list {
        children.tell_refused(target);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A child that names many hosts cannot grow the refused list (or the DMs it brings)
    /// without end: past [`MAX_REFUSED`] targets nothing new is listed.
    #[test]
    fn the_refused_list_is_bounded() {
        let children = Children::new();
        for i in 0..1000 {
            children.note_refused(Some(format!("h{i}.test")));
        }
        children.note_refused(None);
        let list = children.refused();
        assert_eq!(list.len(), MAX_REFUSED);
        assert_eq!(list[0], Some("h0.test".to_string()));
    }

    /// A folder of the person's at a name a child's working folder would take keeps its files
    /// (kureha#335), whether the call is refused for want of a model or starts a child.
    #[tokio::test]
    async fn a_folder_at_the_next_names_is_left_whole() {
        // Other tests of this process may take a few numbers meanwhile.
        let next = NEXT_DIR.load(std::sync::atomic::Ordering::Relaxed);
        let at = |n: u64| {
            let name = format!("kureha-model-{}-{}", std::process::id(), next + n);
            std::env::temp_dir().join(name)
        };
        let mine: Vec<_> = (0..20)
            .map(at)
            .filter(|dir| std::fs::create_dir(dir).is_ok())
            .collect();
        for dir in &mine {
            std::fs::write(dir.join("key"), "secret").unwrap();
        }
        let argv = ["/bin/echo".to_string(), "hi".to_string()];
        let without = Arc::new(Children::new());
        without.set_no_model(Why::Unset);
        let refused = without.run(&argv, String::new(), None);
        let with = Arc::new(Children::new());
        let answer = with.run(&argv, String::new(), None).unwrap().await;
        let left: Vec<_> = mine
            .iter()
            .map(|dir| std::fs::read_to_string(dir.join("key")).unwrap_or_default())
            .collect();
        for dir in &mine {
            let _ = std::fs::remove_dir_all(dir);
        }
        assert_eq!(refused.err(), Some(ModelError::NoModel));
        assert_eq!((without.spawned(), with.spawned()), (0, 1));
        assert_eq!(answer.unwrap(), Ok("hi".to_string()));
        assert!(!left.is_empty() && left.iter().all(|key| key == "secret"));
    }

    /// What a send press is held by (kureha#309): a close and a resume between two looks do not
    /// read as no change.
    #[test]
    fn a_resume_does_not_read_as_never_closed() {
        let children = Children::new();
        let before = children.open_since();
        children.set_open(false);
        assert_eq!(children.open_since(), None);
        children.set_open(true);
        assert!(children.open_since().is_some());
        assert_ne!(children.open_since(), before);
    }
}

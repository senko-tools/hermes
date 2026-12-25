//! Hermes' side of a running plugin: starting its process, talking to it, and ending it when it
//! hangs, floods Hermes with messages or goes away.

use std::collections::HashMap;
use std::io::{self, BufRead, Read, Write};
use std::path::Path;
use std::sync::mpsc as sync;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::folder::Plugin;
use crate::grants::Grants;
use crate::protocol::{FromPlugin, MAX_LINE, ToPlugin};

/// It has to answer a ping in this time.
const ANSWERS: Duration = Duration::from_secs(3);
/// And be ready in this one: a cold disk and a virus scanner take their time.
const READY: Duration = Duration::from_secs(15);
/// Messages in ten seconds; more is a flood.
const FLOOD: usize = 500;

#[derive(Debug)]
pub enum Event {
    Said(FromPlugin),
    /// The process is gone; why, unless Hermes ended it.
    Ended(Option<String>),
}

type Answer = oneshot::Sender<Result<Value, String>>;

#[derive(Default)]
struct State {
    calls: HashMap<u64, Answer>,
    next: u64,
    /// It has to say something until then.
    expected: Option<Instant>,
    /// Why it was ended.
    why: Option<String>,
    over: bool,
}

struct Shared {
    /// Whether it has to answer in time.
    watched: bool,
    state: Mutex<State>,
    changed: Condvar,
    child: Child,
}

enum Child {
    #[cfg(windows)]
    Locked(crate::lock::windows::Locked),
    Plain(Mutex<std::process::Child>),
}

impl Child {
    fn kill(&self) {
        match self {
            #[cfg(windows)]
            Child::Locked(locked) => locked.kill(),
            Child::Plain(child) => {
                let mut child = child.lock().unwrap_or_else(|e| e.into_inner());
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

impl Shared {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn end(&self, why: Option<&str>) {
        {
            let mut state = self.state();
            if state.over {
                return;
            }
            state.over = true;
            state.why = why.map(str::to_owned);
            state.calls.clear();
        }
        self.changed.notify_all();
        self.child.kill();
    }
}

/// A running plugin; dropping it ends its process.
pub struct Running {
    shared: Arc<Shared>,
    lines: sync::Sender<ToPlugin>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.shared.end(None);
    }
}

type Pipes = (Child, Box<dyn Write + Send>, Box<dyn Read + Send>);

fn plain(mut command: std::process::Command, errors: std::process::Stdio) -> io::Result<Pipes> {
    use std::process::Stdio;
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn()?;
    let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(io::Error::other("no pipes"));
    };
    Ok((
        Child::Plain(Mutex::new(child)),
        Box::new(input),
        Box::new(output),
    ))
}

/// Starts `exe` with `flags`, without any rights once it called [`crate::host::main`].
fn locked(exe: &Path, flags: &[&str]) -> io::Result<Pipes> {
    #[cfg(windows)]
    {
        let mut locked = crate::lock::windows::spawn(exe, flags)?;
        let (Some(input), Some(output)) = (locked.input.take(), locked.output.take()) else {
            return Err(io::Error::other("no pipes"));
        };
        Ok((Child::Locked(locked), Box::new(input), Box::new(output)))
    }
    #[cfg(not(windows))]
    {
        let mut command = std::process::Command::new(exe);
        command.args(flags).env_clear().current_dir("/");
        plain(command, std::process::Stdio::null())
    }
}

/// Starts a plugin. `hermes` is the program that knows [`crate::HOST_FLAG`]. A plugin with a
/// program of its own is started as it is, with every right the person has: the caller has
/// checked that this is wanted.
pub fn start(
    plugin: &Plugin,
    hermes: &Path,
    grants: &Grants,
) -> io::Result<(Running, mpsc::Receiver<Event>)> {
    let pipes = match &plugin.manifest.program {
        Some(program) => {
            let mut command = std::process::Command::new(plugin.dir.join(program));
            command.current_dir(&plugin.dir);
            plain(command, std::process::Stdio::null())?
        }
        None => locked(hermes, &[crate::HOST_FLAG])?,
    };
    let first = ToPlugin::Start {
        id: plugin.manifest.id.clone(),
        version: plugin.manifest.version.clone(),
        main: plugin.manifest.main.clone(),
        files: plugin.code(),
        allowed: grants
            .get(&plugin.manifest.id)
            .map(|g| g.permissions.clone())
            .unwrap_or_default(),
        settings: grants.settings(&plugin.manifest),
        storage: grants.storage(&plugin.manifest.id),
        bot: false,
    };
    run(pipes, first, true)
}

/// Starts the script of a bot in a locked process of `exe`, or `program`, which speaks the same
/// messages and has every right of whoever runs it; that one may take as long as it wants. `first` is a [`ToPlugin::Start`].
pub fn start_bot(
    exe: &Path,
    program: Option<std::process::Command>,
    first: ToPlugin,
) -> io::Result<(Running, mpsc::Receiver<Event>)> {
    let pipes = match program {
        // Whoever wrote it reads what it complains about where they started it.
        Some(program) => {
            return run(
                plain(program, std::process::Stdio::inherit())?,
                first,
                false,
            );
        }
        None => locked(exe, &[crate::HOST_FLAG])?,
    };
    run(pipes, first, true)
}

fn run(
    (child, mut input, output): Pipes,
    first: ToPlugin,
    watched: bool,
) -> io::Result<(Running, mpsc::Receiver<Event>)> {
    let shared = Arc::new(Shared {
        watched,
        state: Mutex::new(State {
            expected: watched.then(|| Instant::now() + READY),
            ..State::default()
        }),
        changed: Condvar::new(),
        child,
    });
    let (lines, to_write) = sync::channel::<ToPlugin>();
    let _ = lines.send(first);
    let (events, received) = mpsc::channel(FLOOD);
    let running = Running {
        shared: shared.clone(),
        lines,
    };
    let thread = |name: &str| std::thread::Builder::new().name(format!("plugin-{name}"));

    thread("write").spawn(move || {
        for message in to_write {
            let Ok(mut line) = serde_json::to_vec(&message) else {
                continue;
            };
            line.push(b'\n');
            if input.write_all(&line).and_then(|()| input.flush()).is_err() {
                return;
            }
        }
    })?;

    let watched = shared.clone();
    thread("watch").spawn(move || {
        let mut state = watched.state();
        loop {
            if state.over {
                return;
            }
            let wait = match state.expected {
                Some(at) => at.saturating_duration_since(Instant::now()),
                // Nothing to wait for: sleeps until something is asked.
                None => {
                    state = watched
                        .changed
                        .wait(state)
                        .unwrap_or_else(|e| e.into_inner());
                    continue;
                }
            };
            if wait.is_zero() {
                drop(state);
                watched.end(Some("it stopped answering"));
                return;
            }
            state = watched
                .changed
                .wait_timeout(state, wait)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    })?;

    thread("read").spawn(move || {
        let mut output = io::BufReader::new(output);
        let mut since = Instant::now();
        let mut count = 0;
        let mut line = Vec::new();
        let why = loop {
            line.clear();
            match output
                .by_ref()
                .take(MAX_LINE as u64 + 1)
                .read_until(b'\n', &mut line)
            {
                Ok(0) | Err(_) => break "it ended by itself",
                Ok(_) => {}
            }
            if line.len() > MAX_LINE {
                break "it said too much at once";
            }
            let Ok(message) = serde_json::from_slice::<FromPlugin>(&line) else {
                break "it said something Hermes doesn't understand";
            };
            if since.elapsed() > Duration::from_secs(10) {
                (since, count) = (Instant::now(), 0);
            }
            count += 1;
            if count > FLOOD {
                break "it flooded Hermes with messages";
            }
            match message {
                FromPlugin::Pong => {
                    shared.state().expected = None;
                    shared.changed.notify_all();
                }
                FromPlugin::Done { id, error, data } => {
                    if let Some(answer) = shared.state().calls.remove(&id) {
                        let _ = answer.send(error.map_or(Ok(data), Err));
                    }
                }
                message => {
                    if message == FromPlugin::Ready {
                        shared.state().expected = None;
                        shared.changed.notify_all();
                    }
                    if events.try_send(Event::Said(message)).is_err() {
                        break "it flooded Hermes with messages";
                    }
                }
            }
        };
        shared.end(Some(why));
        let why = shared.state().why.take();
        // Waits for room: this one must arrive.
        let _ = events.blocking_send(Event::Ended(why));
    })?;
    Ok((running, received))
}

/// Calls a running plugin; unlike [`Running`] it can be copied, and does not end it when dropped.
#[derive(Clone)]
pub struct Caller {
    shared: Arc<Shared>,
    lines: sync::Sender<ToPlugin>,
}

impl Caller {
    /// Asks the plugin to do something. The answer may take as long as what the plugin waits for;
    /// a plugin that hangs is ended, which answers too.
    pub fn call(
        &self,
        what: &str,
        data: Value,
        ms: u64,
    ) -> impl Future<Output = Result<Value, String>> + Send + use<> {
        let (answer, answered) = oneshot::channel();
        {
            let mut state = self.shared.state();
            if !state.over {
                state.next += 1;
                let id = state.next;
                state.calls.insert(id, answer);
                let _ = self.lines.send(ToPlugin::Call {
                    id,
                    what: what.to_owned(),
                    data,
                    ms,
                });
                if self.shared.watched && state.expected.is_none() {
                    state.expected = Some(Instant::now() + ANSWERS);
                    let _ = self.lines.send(ToPlugin::Ping);
                }
            }
        }
        self.shared.changed.notify_all();
        async move {
            answered
                .await
                .unwrap_or_else(|_| Err("it has ended".into()))
        }
    }
}

impl Running {
    pub fn caller(&self) -> Caller {
        Caller {
            shared: self.shared.clone(),
            lines: self.lines.clone(),
        }
    }

    /// [`Caller::call`].
    pub fn call(
        &self,
        what: &str,
        data: Value,
        ms: u64,
    ) -> impl Future<Output = Result<Value, String>> + Send + use<> {
        self.caller().call(what, data, ms)
    }

    /// The answer to something it asked for.
    pub fn reply(&self, request: u64, result: Result<Value, String>) {
        let (error, data) = match result {
            Ok(data) => (None, data),
            Err(error) => (Some(error), Value::Null),
        };
        let _ = self.lines.send(ToPlugin::Reply {
            request,
            error,
            data,
        });
    }

    pub fn stop(&self) {
        self.shared.end(None);
    }
}

/// For tests: what a locked-in process can still do, tried by [`probe`].
#[doc(hidden)]
pub fn probe_output(exe: &Path) -> io::Result<String> {
    let (child, input, mut output) = locked(exe, &["--probe"])?;
    let mut text = String::new();
    output.read_to_string(&mut text)?;
    drop(input);
    child.kill();
    Ok(text)
}

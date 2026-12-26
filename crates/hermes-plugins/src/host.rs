//! The process a plugin runs in: `hermes --plugin-host`. It gives up its rights ([`crate::lock`])
//! before it reads anything, then runs the plugin's Luau with nothing but `hermes` in it.
//! One thread runs all of it, so a plugin is never called while it works.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, Read as _, Write as _};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use mlua::chunk::ChunkMode;
use mlua::{Function, Lua, LuaSerdeExt as _, MultiValue, StdLib, Table, Thread, Value, VmState};

use crate::protocol::{FromPlugin, ToPlugin};

/// All a plugin may keep in memory.
const MEMORY: usize = 32 * 1024 * 1024;
/// How long its main file may work before it has to let go.
const START_MS: u64 = 1000;
/// How long a timer or an answer may keep it busy.
const TURN_MS: u64 = 50;
/// The most that counts between two looks at the clock. Luau looks all the time while it works, so
/// a longer gap is the computer doing something else.
const GAP: Duration = Duration::from_millis(5);

/// How long a script may go on working. A busy computer that pauses the process for a moment does
/// not use it up.
#[derive(Clone, Copy)]
struct Work {
    left: Duration,
    looked: Instant,
    /// Past this it ends in any case.
    end: Instant,
}

impl Work {
    fn start(ms: u64) -> Work {
        let (now, left) = (Instant::now(), Duration::from_millis(ms));
        Work {
            left,
            looked: now,
            end: now + left + Duration::from_secs(1),
        }
    }

    /// Takes off what it worked since the last look. Whether its time is up.
    fn is_over(&mut self, now: Instant) -> bool {
        let gap = now.saturating_duration_since(self.looked).min(GAP);
        self.left = self.left.saturating_sub(gap);
        self.looked = now;
        self.left.is_zero() || now > self.end
    }
}

/// Timers, and requests without an answer, at a time.
const MAX_WAITING: usize = 100;

pub fn main() -> ExitCode {
    if let Err(err) = crate::lock::down() {
        // Without the lock it does not run at all: the person was told that it is locked in.
        send(&FromPlugin::Failed {
            error: format!("could not lock itself in: {err}"),
        });
        return ExitCode::FAILURE;
    }
    let (lines, incoming) = mpsc::channel();
    std::thread::spawn(move || {
        let mut input = std::io::stdin().lock();
        loop {
            let mut line = Vec::new();
            // The first message holds every file and may be longer than what follows.
            match input
                .by_ref()
                .take(64 * 1024 * 1024)
                .read_until(b'\n', &mut line)
            {
                Ok(0) | Err(_) => return,
                Ok(_) => {
                    let Ok(message) = serde_json::from_slice::<ToPlugin>(&line) else {
                        return;
                    };
                    if lines.send(message).is_err() {
                        return;
                    }
                }
            }
        }
    });
    let Ok(start @ ToPlugin::Start { .. }) = incoming.recv() else {
        return ExitCode::FAILURE;
    };
    let mut host = match Host::new(start, Rc::new(send)) {
        Ok(host) => host,
        Err(err) => {
            send(&FromPlugin::Failed { error: words(&err) });
            return ExitCode::FAILURE;
        }
    };
    host.run_main();
    loop {
        let message = match host.next_timer() {
            Some(at) => incoming.recv_timeout(at.saturating_duration_since(Instant::now())),
            None => incoming.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match message {
            Ok(message) => host.handle(message),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return ExitCode::SUCCESS,
        }
        host.run_timers();
    }
}

fn send(message: &FromPlugin) {
    let Ok(mut line) = serde_json::to_vec(message) else {
        return;
    };
    line.push(b'\n');
    let mut out = std::io::stdout().lock();
    if out.write_all(&line).and_then(|()| out.flush()).is_err() {
        // Hermes is gone.
        std::process::exit(0);
    }
}

type Emit = Rc<dyn Fn(&FromPlugin)>;

/// What a coroutine was started for.
#[derive(Clone, Copy, PartialEq)]
enum Job {
    Main,
    Call(u64),
    Timer,
}

struct Timer {
    at: Instant,
    every: Option<Duration>,
    run: Function,
}

struct Host {
    lua: Lua,
    emit: Emit,
    dispatch: Function,
    main: String,
    load: Function,
    /// When the code running now has to be done.
    work: Rc<Cell<Work>>,
    waiting: HashMap<u64, (Thread, Job)>,
    timers: Rc<RefCell<Vec<Timer>>>,
}

/// An error for the plugin's author, without the inner workings.
fn words(err: &mlua::Error) -> String {
    let text = match err {
        mlua::Error::CallbackError { cause, .. } => words(cause),
        mlua::Error::RuntimeError(text) => text.clone(),
        other => other.to_string(),
    };
    let text = text.split("\nstack traceback").next().unwrap_or_default();
    text.chars().take(2000).collect()
}

impl Host {
    fn new(start: ToPlugin, emit: Emit) -> mlua::Result<Host> {
        let ToPlugin::Start {
            id,
            version,
            main,
            files,
            allowed,
            settings,
            storage,
            bot,
        } = start
        else {
            return Err(mlua::Error::runtime("the first message is the plugin"));
        };
        let libs = StdLib::COROUTINE
            | StdLib::TABLE
            | StdLib::STRING
            | StdLib::UTF8
            | StdLib::BIT
            | StdLib::MATH
            | StdLib::BUFFER
            | StdLib::OS;
        let lua = Lua::new_with(libs, mlua::LuaOptions::new())?;
        lua.set_memory_limit(MEMORY)?;
        let work = Rc::new(Cell::new(Work::start(START_MS)));
        let left = work.clone();
        lua.set_interrupt(move |_| {
            // Also inside `pcall`: past its time, everything it goes on with fails the same way.
            let mut now = left.get();
            let over = now.is_over(Instant::now());
            left.set(now);
            if over {
                return Err(mlua::Error::runtime(
                    "it worked for too long and was stopped",
                ));
            }
            Ok(VmState::Continue)
        });
        let globals = lua.globals();
        // Could load compiled code, which nothing checks; files come through `require` below.
        for name in [
            "loadstring",
            "load",
            "require",
            "collectgarbage",
            "newproxy",
        ] {
            globals.raw_set(name, Value::Nil)?;
        }
        let out = emit.clone();
        globals.raw_set(
            "print",
            lua.create_function(move |lua, args: MultiValue| {
                let to_text: Function = lua.globals().get("tostring")?;
                let mut parts = Vec::new();
                for arg in args {
                    parts.push(to_text.call::<mlua::LuaString>(arg)?.to_string_lossy());
                }
                out(&FromPlugin::Log {
                    text: parts.join(" ").chars().take(4000).collect(),
                });
                Ok(())
            })?,
        )?;

        let table = lua.create_table()?;
        table.raw_set("id", id)?;
        table.raw_set("version", version)?;
        table.raw_set("settings", to_lua(&lua, &settings)?)?;
        table.raw_set("storage", to_lua(&lua, &storage)?)?;
        let out = emit.clone();
        let emit_fn = lua.create_function(move |lua, message: Value| {
            let message: serde_json::Value = lua.from_value(message)?;
            let message: FromPlugin = serde_json::from_value(message)
                .map_err(|err| mlua::Error::runtime(format!("that does not fit: {err}")))?;
            if matches!(message, FromPlugin::Bot { .. }) && !bot {
                return Err(mlua::Error::runtime("only bots can do this"));
            }
            if let Some(needed) = message.needs()
                && !allowed.contains(&needed)
            {
                return Err(mlua::Error::runtime(format!(
                    "it needs the permission \"{}\"; ask for it in metadata.json",
                    needed.name()
                )));
            }
            out(&message);
            Ok(())
        })?;
        let timers: Rc<RefCell<Vec<Timer>>> = Rc::default();
        let list = timers.clone();
        let after =
            lua.create_function(move |_, (seconds, run, again): (f64, Function, bool)| {
                // Not a number is refused as well.
                if !(0.0..=1e9).contains(&seconds) {
                    return Err(mlua::Error::runtime("the time is in seconds, 0 or more"));
                }
                let mut list = list.borrow_mut();
                if list.len() >= MAX_WAITING {
                    return Err(mlua::Error::runtime("it has too many timers already"));
                }
                let wait = Duration::from_secs_f64(seconds.max(if again { 1.0 } else { 0.05 }));
                list.push(Timer {
                    at: Instant::now() + wait,
                    every: again.then_some(wait),
                    run,
                });
                Ok(())
            })?;
        let json = lua.create_table()?;
        json.raw_set(
            "encode",
            lua.create_function(|lua, value: Value| {
                let value: serde_json::Value = lua.from_value(value)?;
                Ok(value.to_string())
            })?,
        )?;
        json.raw_set(
            "decode",
            lua.create_function(|lua, text: mlua::LuaString| {
                let value = serde_json::from_slice(&text.as_bytes())
                    .map_err(|err| mlua::Error::runtime(format!("not JSON: {err}")))?;
                to_lua(lua, &value)
            })?,
        )?;
        let (hermes, dispatch): (Table, Function) = lua
            .load(if bot {
                include_str!("bot.luau")
            } else {
                include_str!("prelude.luau")
            })
            .set_name("=hermes")
            .set_mode(ChunkMode::Text)
            .call((emit_fn, table, after, json))?;
        globals.raw_set(if bot { "bot" } else { "hermes" }, hermes)?;
        let load = loader(&lua, files)?;
        globals.raw_set("require", load.clone())?;
        // From here on what is global can't be changed, so files don't get in each other's way.
        lua.sandbox(true)?;
        Ok(Host {
            lua,
            emit,
            dispatch,
            main,
            load,
            work,
            waiting: HashMap::new(),
            timers,
        })
    }

    fn run_main(&mut self) {
        let main = self.main.clone();
        self.start(self.load.clone(), main, Job::Main, START_MS);
    }

    fn handle(&mut self, message: ToPlugin) {
        match message {
            ToPlugin::Start { .. } => {}
            ToPlugin::Ping => (self.emit)(&FromPlugin::Pong),
            ToPlugin::Call { id, what, data, ms } => match to_lua(&self.lua, &data) {
                Ok(data) => self.start(self.dispatch.clone(), (what, data), Job::Call(id), ms),
                Err(err) => self.over(Job::Call(id), Err(err)),
            },
            ToPlugin::Reply {
                request,
                error,
                data,
            } => {
                let Some((thread, job)) = self.waiting.remove(&request) else {
                    return;
                };
                match to_lua(&self.lua, &data) {
                    Ok(data) => self.go_on(thread, (error, data), job, TURN_MS),
                    Err(err) => self.over(job, Err(err)),
                }
            }
        }
    }

    fn next_timer(&self) -> Option<Instant> {
        self.timers.borrow().iter().map(|t| t.at).min()
    }

    fn run_timers(&mut self) {
        let now = Instant::now();
        let mut due = Vec::new();
        self.timers.borrow_mut().retain_mut(|timer| {
            if timer.at > now {
                return true;
            }
            due.push(timer.run.clone());
            // From now, so that one that is late does not have to catch up.
            timer.every.is_some_and(|every| {
                timer.at = now + every;
                true
            })
        });
        for run in due {
            self.start(run, (), Job::Timer, TURN_MS);
        }
    }

    fn start(&mut self, run: Function, args: impl mlua::IntoLuaMulti, job: Job, ms: u64) {
        match self.lua.create_thread(run) {
            Ok(thread) => self.go_on(thread, args, job, ms),
            Err(err) => self.over(job, Err(err)),
        }
    }

    /// Runs a coroutine until it is done or waits for Hermes.
    fn go_on(&mut self, thread: Thread, args: impl mlua::IntoLuaMulti, job: Job, ms: u64) {
        self.work.set(Work::start(ms));
        let result = thread.resume::<Value>(args);
        // What Hermes' own side does between two turns is not the plugin's time.
        self.work.set(Work::start(3_600_000));
        match result {
            Ok(value) if thread.is_resumable() => {
                let request = match value {
                    Value::Integer(n) => u64::try_from(n).ok(),
                    Value::Number(n) if n >= 1.0 => Some(n as u64),
                    _ => None,
                };
                match request {
                    Some(n) if self.waiting.len() < MAX_WAITING => {
                        self.waiting.insert(n, (thread, job));
                    }
                    Some(_) => self.over(
                        job,
                        Err(mlua::Error::runtime("it waits for too many answers")),
                    ),
                    None => self.over(
                        job,
                        Err(mlua::Error::runtime("only hermes functions can wait here")),
                    ),
                }
            }
            result => self.over(job, result),
        }
    }

    fn over(&self, job: Job, result: mlua::Result<Value>) {
        let result = result.and_then(|value| match job {
            Job::Call(_) => self.lua.from_value::<serde_json::Value>(value),
            _ => Ok(serde_json::Value::Null),
        });
        let message = match (job, result) {
            (Job::Main, Ok(_)) => FromPlugin::Ready,
            (Job::Timer, Ok(_)) => return,
            (Job::Call(id), Ok(data)) => FromPlugin::Done {
                id,
                error: None,
                data,
            },
            (Job::Call(id), Err(err)) => FromPlugin::Done {
                id,
                error: Some(words(&err)),
                data: serde_json::Value::Null,
            },
            (_, Err(err)) => FromPlugin::Failed { error: words(&err) },
        };
        (self.emit)(&message);
    }
}

/// JSON as Luau values; `null` is `nil`.
fn to_lua(lua: &Lua, value: &serde_json::Value) -> mlua::Result<Value> {
    let options = mlua::serde::ser::Options::new()
        .serialize_none_to_null(false)
        .serialize_unit_to_null(false)
        .set_array_metatable(false);
    lua.to_value_with(value, options)
}

/// `require("name")`: another Luau file of the plugin, run once.
fn loader(lua: &Lua, files: BTreeMap<String, String>) -> mlua::Result<Function> {
    let done: RefCell<HashMap<String, Option<Value>>> = RefCell::default();
    lua.create_function(move |lua, name: String| {
        let name = name.trim_start_matches("./");
        let path = [
            name.to_owned(),
            format!("{name}.luau"),
            format!("{name}.lua"),
        ]
        .into_iter()
        .find(|path| files.contains_key(path))
        .ok_or_else(|| mlua::Error::runtime(format!("there is no file {name}")))?;
        match done.borrow().get(&path) {
            Some(Some(value)) => return Ok(value.clone()),
            Some(None) => {
                return Err(mlua::Error::runtime(format!("{path} needs itself")));
            }
            None => {}
        }
        done.borrow_mut().insert(path.clone(), None);
        // Each file has its own globals, on top of the shared ones.
        let env = lua.create_table()?;
        let meta = lua.create_table()?;
        meta.raw_set("__index", lua.globals())?;
        env.set_metatable(Some(meta))?;
        let value = lua
            .load(files[&path].as_str())
            .set_name(format!("={path}"))
            .set_mode(ChunkMode::Text)
            .set_environment(env)
            .call::<Value>(());
        match value {
            Ok(value) => {
                done.borrow_mut().insert(path, Some(value.clone()));
                Ok(value)
            }
            Err(err) => {
                done.borrow_mut().remove(&path);
                Err(err)
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::Permission;
    use serde_json::json;

    type Said = Rc<RefCell<Vec<FromPlugin>>>;

    fn host(files: &[(&str, &str)]) -> (Host, Said) {
        let said: Said = Rc::default();
        let out = said.clone();
        let start = ToPlugin::Start {
            id: "org.example.test".into(),
            version: "1".into(),
            main: "main.luau".into(),
            files: files
                .iter()
                .map(|(name, text)| (name.to_string(), text.to_string()))
                .collect(),
            allowed: [
                Permission::Commands,
                Permission::ComposerTransform,
                Permission::UiPanel,
                Permission::Network,
            ]
            .into(),
            settings: json!({"word": "be right back"}),
            storage: json!({}),
            bot: false,
        };
        let mut host =
            Host::new(start, Rc::new(move |m| out.borrow_mut().push(m.clone()))).unwrap();
        host.run_main();
        (host, said)
    }

    fn call(host: &mut Host, what: &str, data: serde_json::Value) {
        host.handle(ToPlugin::Call {
            id: 7,
            what: what.into(),
            data,
            ms: 100,
        });
    }

    fn last(said: &Said) -> FromPlugin {
        said.borrow().last().cloned().unwrap()
    }

    #[test]
    fn changes_a_message_as_the_guide_shows() {
        let (mut host, said) = host(&[(
            "main.luau",
            r#"hermes.composer.on_send(function(draft)
                draft.text = draft.text:gsub("brb", hermes.settings.get("word"))
                return draft
            end)"#,
        )]);
        assert_eq!(*said.borrow(), [FromPlugin::OnSend, FromPlugin::Ready]);
        call(&mut host, "send", json!({"text": "brb!"}));
        let FromPlugin::Done { error, data, .. } = last(&said) else {
            panic!()
        };
        assert_eq!((error, data), (None, json!({"text": "be right back!"})));
    }

    #[test]
    fn files_have_their_own_globals_and_load_once() {
        let (_, said) = host(&[
            (
                "main.luau",
                "count = 5 print(require('./lib/a'), require('lib/a.luau'), count)",
            ),
            (
                "lib/a.luau",
                "count = (count or 0) + 1 print('once') return count",
            ),
        ]);
        let said = said.borrow();
        assert_eq!(
            said[0],
            FromPlugin::Log {
                text: "once".into()
            }
        );
        assert_eq!(
            said[1],
            FromPlugin::Log {
                text: "1 1 5".into()
            }
        );
        assert_eq!(said[2], FromPlugin::Ready);
    }

    #[test]
    fn nothing_dangerous_is_there() {
        let (_, said) = host(&[(
            "main.luau",
            r#"print(io, package, loadstring, load, dofile, os.execute, os.getenv, os.remove, debug)
               print(pcall(function() string.format = nil end))
               print(pcall(function() hermes.notify = nil end))
               print(pcall(require, "../../secret"))
               print(pcall(hermes.open, "https://example.com"))"#,
        )]);
        let said = said.borrow();
        assert_eq!(
            said[0],
            FromPlugin::Log {
                text: ["nil"; 9].join(" ")
            }
        );
        for message in &said[1..5] {
            assert!(
                matches!(message, FromPlugin::Log { text } if text.starts_with("false")),
                "{message:?}"
            );
        }
    }

    #[test]
    fn a_pause_of_the_computer_is_not_work() {
        let mut work = Work::start(50);
        let begun = work.looked;
        let ms = Duration::from_millis;
        assert!(!work.is_over(begun + ms(300)), "paused, not working");
        assert!((1..=44).all(|n| !work.is_over(begun + ms(300 + n))));
        assert!(work.is_over(begun + ms(345)), "50 ms of work");
        assert!(Work::start(50).is_over(begun + ms(2000)), "never this long");
    }

    #[test]
    fn endless_work_and_too_much_memory_end() {
        for body in [
            "while true do end",
            "while true do pcall(function() while true do end end) end",
            "local t = {} while true do t[#t + 1] = string.rep('x', 100000) .. #t end",
            "local function f() return f() end f()",
            "local s = string.rep('a', 100000) for i = 1, 1e9 do s:find('.-.-.-b') end",
        ] {
            let code = format!("hermes.commands.add {{ name = 'x', run = function() {body} end }}");
            let (mut host, said) = host(&[("main.luau", &code)]);
            let began = Instant::now();
            call(&mut host, "command", json!({"name": "x"}));
            assert!(
                matches!(last(&said), FromPlugin::Done { error: Some(_), .. }),
                "{body}: {:?}",
                last(&said)
            );
            assert!(began.elapsed() < Duration::from_secs(2), "{body}");
            // And it still works afterwards.
            call(&mut host, "message", json!({}));
            assert!(matches!(last(&said), FromPlugin::Done { error: None, .. }));
        }
    }

    #[test]
    fn asking_waits_for_the_answer() {
        let (mut host, said) = host(&[(
            "main.luau",
            r#"hermes.commands.add { name = "x", run = function()
                local ok, why = pcall(hermes.fetch, "https://a.example/")
                print(ok, why)
                return hermes.fetch("https://b.example/").body
            end }"#,
        )]);
        call(&mut host, "command", json!({"name": "x"}));
        let FromPlugin::Fetch { request, .. } = last(&said) else {
            panic!("{:?}", last(&said))
        };
        host.handle(ToPlugin::Reply {
            request,
            error: Some("no".into()),
            data: json!(null),
        });
        host.handle(ToPlugin::Reply {
            request: request + 1,
            error: None,
            data: json!({"body": "hi"}),
        });
        assert!(
            matches!(last(&said), FromPlugin::Done { error: None, data, .. } if data == "hi"),
            "{said:?}"
        );
    }

    #[test]
    fn a_panel_is_drawn_again_after_a_press() {
        let (mut host, said) = host(&[(
            "main.luau",
            r#"local n = 0
            hermes.ui.panel { id = "p", title = "Count", render = function()
                return hermes.ui.column {
                    hermes.ui.text { text = `{n}`, style = "title" },
                    hermes.ui.button { label = "More", run = function() n += 1 end },
                }
            end }"#,
        )]);
        call(&mut host, "action", json!({"panel": "p", "id": "p.2"}));
        let said = said.borrow();
        let FromPlugin::Panel {
            content: Some(crate::protocol::Node::Column { children }),
            ..
        } = &said[said.len() - 2]
        else {
            panic!("{said:?}")
        };
        assert!(matches!(&children[0], crate::protocol::Node::Text { text, .. } if text == "1"));
    }

    #[test]
    fn a_bot_answers_a_command() {
        let said: Said = Rc::default();
        let out = said.clone();
        let code = r#"bot.command {
            name = "roll", description = "Rolls",
            options = { { name = "sides", kind = "number" } },
            run = function(call)
                local message = call.reply("Rolling")
                message.edit(`{call.options.sides} for {call.user.name}`)
                return "done"
            end,
        }
        print(hermes == nil)"#;
        let start = ToPlugin::Start {
            id: "7".into(),
            version: String::new(),
            main: "main.luau".into(),
            files: [("main.luau".to_owned(), code.to_owned())].into(),
            allowed: [Permission::Network, Permission::Storage].into(),
            settings: json!({}),
            storage: json!({}),
            bot: true,
        };
        let mut host =
            Host::new(start, Rc::new(move |m| out.borrow_mut().push(m.clone()))).unwrap();
        host.run_main();
        assert!(
            matches!(&said.borrow()[0], FromPlugin::Bot { what, data, .. }
            if what == "command" && data["options"][0]["name"] == "sides")
        );
        assert!(matches!(&said.borrow()[1], FromPlugin::Log { text } if text == "true"));
        let sent = json!({"name": "roll", "at": "c1", "options": {"sides": 6},
                          "user": {"id": "1", "name": "Ada"}});
        call(&mut host, "command", sent);
        let mut expect = |what: &str, text: &str, answer: serde_json::Value| {
            let FromPlugin::Bot {
                request: Some(request),
                what: did,
                data,
            } = last(&said)
            else {
                panic!("{:?}", last(&said))
            };
            assert_eq!(
                (did.as_str(), &data["text"], &data["at"]),
                (what, &json!(text), &json!("c1"))
            );
            host.handle(ToPlugin::Reply {
                request,
                error: None,
                data: answer,
            });
        };
        expect("post", "Rolling", json!({"id": "55"}));
        expect("edit", "6 for Ada", json!(null));
        expect("post", "done", json!({"id": "56"}));
        assert!(
            matches!(last(&said), FromPlugin::Done { error: None, .. }),
            "{said:?}"
        );
    }

    #[test]
    fn a_plugin_is_no_bot() {
        let (_, said) = host(&[("main.luau", "print(bot == nil)")]);
        assert!(matches!(&said.borrow()[0], FromPlugin::Log { text } if text == "true"));
    }

    #[test]
    fn timers_run() {
        let (mut host, said) =
            host(&[("main.luau", "hermes.after(0, function() print('now') end)")]);
        std::thread::sleep(Duration::from_millis(60));
        host.run_timers();
        assert_eq!(last(&said), FromPlugin::Log { text: "now".into() });
        assert!(host.next_timer().is_none());
    }
}

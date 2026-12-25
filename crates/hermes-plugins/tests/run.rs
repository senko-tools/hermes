//! Real plugin processes, well-behaved and hostile ones.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hermes_plugins::folder::{self, Plugin};
use hermes_plugins::grants::Grants;
use hermes_plugins::protocol::FromPlugin;
use hermes_plugins::run::{self, Event};
use serde_json::json;

const EXE: &str = env!("CARGO_BIN_EXE_plugin-host-test");

/// Gone when dropped.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("hermes-plugin-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }

    fn write(&self, name: &str, text: impl AsRef<[u8]>) {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const METADATA: &str = r#"{"id": "org.example.a", "name": "A", "version": "1", "api": 1,
    "permissions": {"commands": {}}}"#;

fn allowed(plugin: &Plugin) -> Grants {
    let mut grants = Grants::default();
    grants.allow(plugin).unwrap();
    grants
}

fn plugin(dir: &Dir, main: &str) -> Plugin {
    dir.write("metadata.json", METADATA);
    dir.write("main.luau", main);
    folder::read(&dir.0).unwrap()
}

#[tokio::test]
async fn a_plugin_runs_answers_and_ends() {
    let dir = Dir::new("runs");
    let plugin = plugin(
        &dir,
        "hermes.commands.add { name = 'hi', run = function(args) return 'hi ' .. args end }",
    );
    let (running, mut events) = run::start(&plugin, Path::new(EXE), &allowed(&plugin)).unwrap();
    let first = events.recv().await;
    assert!(
        matches!(&first, Some(Event::Said(FromPlugin::Command { name, .. })) if name == "hi"),
        "{first:?}"
    );
    assert!(matches!(
        events.recv().await,
        Some(Event::Said(FromPlugin::Ready))
    ));
    let answer = running
        .call("command", json!({"name": "hi", "args": "you"}), 50)
        .await;
    assert_eq!(answer, Ok(json!("hi you")));
    drop(running);
    assert!(matches!(events.recv().await, Some(Event::Ended(None))));
}

#[tokio::test]
async fn hostile_plugins_are_stopped() {
    // A call may take a minute here, so only the watch can end it.
    let busy = Dir::new("busy");
    let hangs = plugin(
        &busy,
        "hermes.commands.add { name = 'x', run = function() while true do end end }",
    );
    let (running, mut events) = run::start(&hangs, Path::new(EXE), &allowed(&hangs)).unwrap();
    until_ready(&mut events).await;
    let began = Instant::now();
    let answer = running.call("command", json!({"name": "x"}), 60_000).await;
    assert!(answer.is_err());
    assert!(
        began.elapsed() < Duration::from_secs(8),
        "{:?}",
        began.elapsed()
    );
    assert!(
        matches!(events.recv().await, Some(Event::Ended(Some(why))) if why == "it stopped answering")
    );

    let flood = Dir::new("flood");
    let plugin = plugin(&flood, "for i = 1, 100000 do print(i) end");
    let (_running, mut events) = run::start(&plugin, Path::new(EXE), &allowed(&plugin)).unwrap();
    let began = Instant::now();
    let why = loop {
        match events.recv().await {
            Some(Event::Ended(why)) => break why,
            Some(_) => {}
            None => panic!("no end"),
        }
    };
    assert_eq!(why.as_deref(), Some("it flooded Hermes with messages"));
    assert!(began.elapsed() < Duration::from_secs(20));
}

#[test]
fn a_locked_in_process_can_do_nothing() {
    let secret = PathBuf::from(format!("{EXE}.secret"));
    std::fs::write(&secret, "secret").unwrap();
    // As it is in the person's own folders: nobody else is allowed in.
    #[cfg(windows)]
    {
        let user = std::env::var("USERNAME").unwrap();
        let done = std::process::Command::new("icacls")
            .arg(&secret)
            .args(["/inheritance:r", "/grant:r", &format!("{user}:F")])
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    }
    let said = run::probe_output(Path::new(EXE)).unwrap();
    let after = std::fs::read_to_string(&secret).unwrap();
    std::fs::remove_file(&secret).unwrap();
    for line in ["read false", "write false", "spawn false", "thread true"] {
        assert!(said.contains(line), "{line} is missing in:\n{said}");
    }
    #[cfg(target_os = "linux")]
    assert!(said.contains("listen false"), "{said}");
    assert_eq!(after, "secret");
}

#[test]
fn any_change_gives_another_fingerprint() {
    let dir = Dir::new("changes");
    let before = plugin(&dir, "print(1)").fingerprint;
    assert_eq!(folder::read(&dir.0).unwrap().fingerprint, before);
    dir.write("icon.png", [1, 2, 3]);
    let with_icon = folder::read(&dir.0).unwrap().fingerprint;
    assert_ne!(with_icon, before);
    dir.write("main.luau", "print(2)");
    assert_ne!(folder::read(&dir.0).unwrap().fingerprint, with_icon);
}

#[test]
fn strange_folders_are_refused() {
    let all = Dir::new("strange");
    all.write("none/readme.txt", "");
    all.write(
        "binary/metadata.json",
        METADATA.replace("example.a", "example.b"),
    );
    all.write("binary/main.luau", b"\x00\x01compiled");
    all.write(
        "missing/metadata.json",
        METADATA.replace("example.a", "example.c"),
    );
    all.write(
        "outside/metadata.json",
        METADATA
            .replace("example.a", "example.d")
            .replace("\"api\"", "\"main\": \"../binary/main.luau\", \"api\""),
    );
    for name in ["twin1", "twin2"] {
        all.write(&format!("{name}/metadata.json"), METADATA);
        all.write(&format!("{name}/main.luau"), "");
    }
    all.write("target/x.txt", "");
    all.write(
        "link/metadata.json",
        METADATA.replace("example.a", "example.e"),
    );
    all.write("link/main.luau", "");
    let (target, link) = (all.0.join("target"), all.0.join("link").join("files"));
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &link).unwrap();
    // A junction needs no rights, unlike a symbolic link.
    #[cfg(windows)]
    assert!(
        std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &target])
            .output()
            .unwrap()
            .status
            .success()
    );
    let found = folder::find(&all.0);
    assert_eq!(found.len(), 8);
    for one in found {
        let why = one.plugin.expect_err("refused");
        println!("{}: {why}", one.dir.display());
    }
    // So that removing the folder does not follow it.
    let _ = std::fs::remove_dir(&link);
}

/// What a plugin says until it is ready.
async fn until_ready(events: &mut tokio::sync::mpsc::Receiver<Event>) -> Vec<FromPlugin> {
    let mut said = Vec::new();
    loop {
        match events.recv().await {
            Some(Event::Said(FromPlugin::Ready)) => return said,
            Some(Event::Said(FromPlugin::Failed { error })) => panic!("{error}"),
            Some(Event::Said(message)) => said.push(message),
            other => panic!("{other:?} after {said:?}"),
        }
    }
}

#[tokio::test]
async fn the_starter_and_the_examples_work() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let examples = here.join("../../examples/plugins");
    let start = |dir: PathBuf| {
        let plugin = folder::read(&dir).unwrap();
        run::start(&plugin, Path::new(EXE), &allowed(&plugin)).unwrap()
    };

    let (starter, mut events) = start(here.join("template"));
    until_ready(&mut events).await;
    let sent = starter.call("send", json!({"text": "ok brb, not brbs"}), 200);
    assert_eq!(
        sent.await,
        Ok(json!({"text": "ok be right back, not brbs"}))
    );
    let rolled = starter.call("command", json!({"name": "roll", "args": "1"}), 50);
    assert_eq!(rolled.await, Ok(json!("rolled 1 of 1")));

    let (tools, mut events) = start(examples.join("text-tools"));
    until_ready(&mut events).await;
    let text = "see https://a.example/x?id=3&utm_source=y#top and https://b.example/?si=1";
    let sent = tools.call("send", json!({"text": text}), 200);
    assert_eq!(
        sent.await,
        Ok(json!({"text": "see https://a.example/x?id=3#top and https://b.example/"}))
    );
    let message = json!({"id": "Count words", "message": {"text": "one two three", "author": "a"}});
    tools.call("menu", message, 50).await.unwrap();
    let count = events.recv().await;
    assert!(
        matches!(&count, Some(Event::Said(FromPlugin::Notify { text })) if text == "3 words"),
        "{count:?}"
    );

    let (timer, mut events) = start(examples.join("timer"));
    let said = until_ready(&mut events).await;
    assert!(
        said.iter()
            .any(|m| matches!(m, FromPlugin::Panel { content: Some(c), .. } if c.fits()))
    );
    timer
        .call("command", json!({"name": "timer", "args": "5"}), 50)
        .await
        .unwrap();
    let saved = events.recv().await;
    assert!(
        matches!(&saved, Some(Event::Said(FromPlugin::Store { data })) if data["minutes"] == 5),
        "{saved:?}"
    );

    let (weather, mut events) = start(examples.join("weather"));
    until_ready(&mut events).await;
    let answer = weather.call("command", json!({"name": "weather", "args": "Åbo"}), 50);
    for body in [
        json!({"results": [{"name": "Turku", "latitude": 60.45, "longitude": 22.27}]}),
        json!({"current": {"temperature_2m": -3.5, "wind_speed_10m": 9},
               "current_units": {"temperature_2m": "°C", "wind_speed_10m": "km/h"}}),
    ] {
        let Some(Event::Said(FromPlugin::Fetch { request, url, .. })) = events.recv().await else {
            panic!("it asks for something");
        };
        assert!(url.is_ascii() && url.starts_with("https://"), "{url}");
        weather.reply(
            request,
            Ok(json!({"ok": true, "status": 200, "body": body.to_string()})),
        );
    }
    assert_eq!(answer.await, Ok(json!("Turku: -3.5 °C, wind 9 km/h")));
}

/// `HERMES_EXE=<path to hermes>` tries the real program, which links far more than the test's.
#[tokio::test]
async fn the_real_program_runs_plugins_too() {
    let Some(exe) = std::env::var_os("HERMES_EXE") else {
        return;
    };
    let dir = Dir::new("real");
    let plugin = plugin(
        &dir,
        "hermes.commands.add { name = 'hi', run = function() return 'hi' end }",
    );
    let began = Instant::now();
    let (running, mut events) = run::start(&plugin, Path::new(&exe), &allowed(&plugin)).unwrap();
    until_ready(&mut events).await;
    println!("ready after {:?}", began.elapsed());
    let answer = running.call("command", json!({"name": "hi"}), 50).await;
    assert_eq!(answer, Ok(json!("hi")));
}

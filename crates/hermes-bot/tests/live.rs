//! A bot as people run it: a real server, apps, `hermes-bot`'s runner and the script in its
//! locked process.

#[path = "../../hermes-client-core/tests/common/mod.rs"]
mod common;

use std::path::PathBuf;
use std::time::Duration;

use hermes_bot::folder::{self, Folder};
use hermes_bot::run;
use hermes_client_core::bot_key::BotKey;
use hermes_client_core::bots::{self, AsideState};
use hermes_client_core::proto::id::Id;

use hermes_client_core::proto::permissions::Permissions;
use hermes_client_core::{Core, Store};

use common::{TestServer, WAIT, channel_pair, eventually, join, say, start_with, wait_for_window};

const SCRIPT: &str = r#"
bot.command {
	name = "add", description = "Adds",
	options = {
		{ name = "a", kind = "number", required = true },
		{ name = "b", kind = "number", required = true },
	},
	run = function(call)
		bot.storage.set("uses", (bot.storage.get("uses") or 0) + 1)
		return `{call.options.a} + {call.options.b} = {call.options.a + call.options.b}, {call.user.name}`
	end,
}
bot.command {
	name = "secret", description = "Only for you",
	run = function(call) call.whisper("only you: " .. bot.storage.get("uses")) end,
}
bot.command {
	name = "slow", description = "Edits its answer",
	run = function(call)
		local message = call.reply("working")
		message.edit("finished")
	end,
}
bot.command {
	name = "later", description = "Answers after a while",
	run = function(call) bot.after(3, function() call.reply("after the key changed") end) end,
}
bot.command { name = "broken", run = function() error("oops") end }
bot.command { name = "hang", run = function() while true do end end }
bot.command {
	name = "reach", options = { { name = "url", required = true } },
	run = function(call)
		local ok, why = pcall(bot.fetch, call.options.url)
		call.whisper(if ok then "reached" else why)
	end,
}
bot.on_message(function(message) return `You said: {message.text}` end)
"#;

struct Kitchen {
    server: TestServer,
    alice: Core,
    a: String,
    channel: Id,
    space: Id,
    invite: String,
    bot: Id,
    dir: PathBuf,
    line: String,
    _events: hermes_client_core::CoreEvents,
}

fn options() -> run::Options {
    run::Options {
        exe: env!("CARGO_BIN_EXE_hermes-bot").into(),
    }
}

/// Alice's server with her bot in it, and the bot's folder.
async fn kitchen(name: &str) -> Kitchen {
    kitchen_with(name, SCRIPT).await
}

async fn kitchen_with(name: &str, script: &str) -> Kitchen {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("warn")
        .with_test_writer()
        .try_init();
    let server = start_with(name, true).await;
    let (alice, events, a, space, channel, invite) = channel_pair(&server).await;
    say(&alice, &a, channel, "before the bot").await;
    let (made, line) = alice.create_bot(&a, "abacus").await.unwrap();
    let bot = made.user.id;
    alice
        .put_space_bot(&a, space, bot, Permissions::SEND_MESSAGES)
        .await
        .unwrap();
    let dir = server.dir.join("bot");
    let folder = folder::new(&dir).unwrap();
    std::fs::write(dir.join("main.luau"), script).unwrap();
    folder.write_key(&line).unwrap();
    Kitchen {
        server,
        alice,
        a,
        channel,
        space,
        invite,
        bot,
        dir,
        line: line.to_string(),
        _events: events,
    }
}

impl Kitchen {
    fn run(&self) -> tokio::task::JoinHandle<Result<(), String>> {
        let folder = Folder::read(&self.dir).unwrap();
        let key = folder.key().unwrap();
        tokio::spawn(run::run(folder, key, options()))
    }

    async fn known(&self, core: &Core, inst: &str) {
        eventually(core, "the bot's commands", |s| {
            s.instance(inst)
                .is_some_and(|s| s.bot(self.bot).is_some_and(|b| !b.commands.is_empty()))
        })
        .await;
    }

    async fn ask(&self, core: &Core, inst: &str, channel: Id, typed: &str) -> Result<(), String> {
        let (bot, name, options) = {
            let store = core.store();
            let s = store.instance(inst).unwrap();
            let (name, rest) = typed[1..].split_once(' ').unwrap_or((&typed[1..], ""));
            let (bot, command) = bots::find_command(s, channel, name)?.ok_or("no such command")?;
            let options = bots::parse_options(command, rest)?;
            (bot.user.id, command.name.clone(), options)
        };
        core.use_command(inst, channel, bot, &name, options, typed)
            .await
            .map_err(|e| e.to_string())
    }
}

fn whispered<'a>(s: &'a Store, inst: &str, channel: Id) -> Vec<&'a str> {
    let all = s.instance(inst).and_then(|s| s.asides.get(&channel));
    all.into_iter()
        .flatten()
        .filter_map(|a| match &a.state {
            AsideState::Answered(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

async fn hears(core: &Core, inst: &str, channel: Id, part: &str) {
    eventually(core, part, |s| {
        whispered(s, inst, channel).iter().any(|t| t.contains(part))
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bot_answers_in_an_encrypted_channel() {
    let k = kitchen("bot-answers").await;
    let (bob, mut _events, b) = join(&k.server, &k.invite).await;
    // Bob has the channel's key.
    wait_for_window(&bob, &b, k.channel, "before the bot").await;

    let _running = k.run();
    k.known(&bob, &b).await;
    k.known(&k.alice, &k.a).await;

    k.ask(&bob, &b, k.channel, "/add 2 3.5").await.unwrap();
    // Both read it; the server and the bot never had the channel's key.
    for (core, inst) in [(&bob, &b), (&k.alice, &k.a)] {
        wait_for_window(core, inst, k.channel, "2 + 3.5 = 5.5, bob").await;
    }
    eventually(&bob, "the wait to be over", |s| {
        s.instance(&b)
            .unwrap()
            .asides
            .get(&k.channel)
            .is_none_or(Vec::is_empty)
    })
    .await;

    k.ask(&bob, &b, k.channel, "/secret").await.unwrap();
    hears(&bob, &b, k.channel, "only you: 1").await;
    assert!(whispered(&k.alice.store(), &k.a, k.channel).is_empty());

    k.ask(&bob, &b, k.channel, "/slow@abacus").await.unwrap();
    wait_for_window(&k.alice, &k.a, k.channel, "finished").await;

    k.ask(&bob, &b, k.channel, "/broken").await.unwrap();
    hears(&bob, &b, k.channel, "Something went wrong").await;
    k.ask(&bob, &b, k.channel, "/hang").await.unwrap();
    // It goes on after a command that hangs.
    k.ask(&bob, &b, k.channel, "/add 1 1").await.unwrap();
    wait_for_window(&bob, &b, k.channel, "1 + 1 = 2, bob").await;

    // The key changes between the command and the answer: Bob's app passes on the new letterbox.
    k.ask(&bob, &b, k.channel, "/later").await.unwrap();
    k.alice.restart_channel_key(&k.a, k.channel).await.unwrap();
    wait_for_window(&k.alice, &k.a, k.channel, "after the key changed").await;

    // A bot that may not write there answers whoever asked, and only them.
    k.alice
        .put_space_bot(&k.a, k.space, k.bot, Permissions::empty())
        .await
        .unwrap();
    k.ask(&bob, &b, k.channel, "/add 40 2").await.unwrap();
    hears(&bob, &b, k.channel, "40 + 2 = 42, bob").await;
    k.ask(&bob, &b, k.channel, "/slow").await.unwrap();
    hears(&bob, &b, k.channel, "finished").await;
    assert!(!common::reads(
        &k.alice,
        &k.a,
        k.channel,
        "40 + 2 = 42, bob"
    ));

    assert!(k.ask(&bob, &b, k.channel, "/nothing").await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bot_reaches_only_what_its_folder_names() {
    let k = kitchen("bot-reach").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let near = listener.local_addr().unwrap();
    let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other = other.local_addr().unwrap();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buffer = [0; 1024];
            let _ = stream.read(&mut buffer).await;
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nhi")
                .await;
        }
    });
    let settings = serde_json::json!({ "home_network": [near.to_string()] });
    std::fs::write(k.dir.join("bot.json"), settings.to_string()).unwrap();
    let _running = k.run();
    k.known(&k.alice, &k.a).await;
    let ask = async |url: String| {
        k.ask(&k.alice, &k.a, k.channel, &format!("/reach {url}"))
            .await
            .unwrap();
    };
    ask(format!("http://{near}/")).await;
    hears(&k.alice, &k.a, k.channel, "reached").await;
    for url in [format!("http://{other}/"), "file:///etc/passwd".into()] {
        ask(url).await;
    }
    eventually(&k.alice, "two refusals", |s| {
        let said = whispered(s, &k.a, k.channel);
        said.iter().filter(|t| t.contains("allowed")).count() == 2
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bot_talks_in_direct_messages_and_ends_with_its_key() {
    let k = kitchen("bot-dm").await;
    let running = k.run();
    k.known(&k.alice, &k.a).await;
    let dm = k
        .alice
        .rest(&k.a)
        .unwrap()
        .create_dm(vec![k.bot])
        .await
        .unwrap()
        .id;
    eventually(&k.alice, "the conversation", |s| {
        s.instance(&k.a).is_some_and(|s| s.dms.contains_key(&dm))
    })
    .await;
    say(&k.alice, &k.a, dm, "hi there").await;
    wait_for_window(&k.alice, &k.a, dm, "You said: hi there").await;
    k.ask(&k.alice, &k.a, dm, "/add 20 22").await.unwrap();
    wait_for_window(&k.alice, &k.a, dm, "20 + 22 = 42, alice").await;

    // A new key: the program with the old one stops, and says why.
    let line = k.alice.new_bot_key(&k.a, k.bot).await.unwrap();
    let ended = tokio::time::timeout(WAIT, running).await.unwrap().unwrap();
    assert!(ended.unwrap_err().contains("key"));
    assert_ne!(*line, k.line);
    let offline = k.ask(&k.alice, &k.a, dm, "/add 1 2").await.unwrap_err();
    assert!(offline.contains("not running"), "{offline}");
    Folder::read(&k.dir).unwrap().write_key(&line).unwrap();
    let _running = k.run();
    let deadline = tokio::time::Instant::now() + WAIT;
    while k.ask(&k.alice, &k.a, dm, "/add 1 2").await.is_err() {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    wait_for_window(&k.alice, &k.a, dm, "1 + 2 = 3, alice").await;
}

/// The bots in `examples/bots`, which the guide tells people to start from.
#[tokio::test(flavor = "multi_thread")]
async fn the_example_bots_work() {
    let example = |name: &str| {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/bots");
        Folder::read(&dir.join(name)).unwrap()
    };
    let (dice, reminders, monitor) = (example("dice"), example("reminders"), example("monitor"));
    assert_eq!(monitor.settings.home_network.len(), 1);

    let k = kitchen_with("bot-dice", &dice.code["main.luau"]).await;
    let running = k.run();
    k.known(&k.alice, &k.a).await;
    let say = async |typed: &str| k.ask(&k.alice, &k.a, k.channel, typed).await.unwrap();
    say("/roll 3d2").await;
    eventually(&k.alice, "three dice", |s| {
        let window = s.instance(&k.a).unwrap().window(k.channel).unwrap();
        let rolled = |t: &str| t.starts_with("alice rolled") && t.contains(" + ");
        window.messages.iter().any(|m| rolled(&m.content))
    })
    .await;
    say("/roll a lot").await;
    hears(&k.alice, &k.a, k.channel, "Write it like").await;
    say("/stats").await;
    hears(&k.alice, &k.a, k.channel, "so far: 3").await;
    running.abort();

    // The same bot with another script: its commands are replaced.
    let next = async |folder: &Folder, command: &'static str| {
        std::fs::write(k.dir.join("main.luau"), &folder.code["main.luau"]).unwrap();
        let running = k.run().abort_handle();
        eventually(&k.alice, command, |s| {
            let bot = s.instance(&k.a).unwrap().bot(k.bot).unwrap();
            bot.commands.len() == 1 && bot.commands[0].name == command
        })
        .await;
        running
    };
    let running = next(&reminders, "remind").await;
    say("/remind soon tea").await;
    hears(&k.alice, &k.a, k.channel, "Write the time like").await;
    say("/remind 1s tea is ready").await;
    hears(&k.alice, &k.a, k.channel, "in 1s").await;
    wait_for_window(&k.alice, &k.a, k.channel, "alice: tea is ready").await;
    running.abort();

    // It may reach nothing here, which it says, and does not break on.
    let _running = next(&monitor, "status").await;
    say("/status").await;
    let said = "Website: **no answer**\nMedia server: **no answer**";
    wait_for_window(&k.alice, &k.a, k.channel, said).await;
}

/// The server hands out a key of its own for the bot, to read what people ask it: the app does
/// not send anything, because the bot's owner never stood for that key.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_the_owner_does_not_stand_for_gets_nothing() {
    let k = kitchen("bot-forged").await;
    let _running = k.run();
    k.known(&k.alice, &k.a).await;
    let key = BotKey::parse(&k.line).unwrap();
    let fake = hermes_client_core::e2ee::Identity::generate();
    let mallory = hermes_client_core::e2ee::Identity::generate();
    let mut device = fake.registration(key.bot);
    device.account = false;
    let owner = k.alice.store().instance(&k.a).unwrap().me_id().unwrap();
    device.vouch = Some(mallory.vouch_for_bot(owner, key.bot, fake.device_id()));
    let req = hermes_client_core::proto::bots::SetBotKeyRequest { device };
    k.alice
        .rest(&k.a)
        .unwrap()
        .set_bot_key(k.bot, &req)
        .await
        .unwrap();
    let err = k.ask(&k.alice, &k.a, k.channel, "/add 1 2").await;
    assert!(err.unwrap_err().contains("not confirmed by its owner"));
}

#[test]
fn a_new_bot_is_whole_and_starts_from_the_example() {
    let dir = std::env::temp_dir().join(format!("hermes-bot-new-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let made = folder::new(&dir).unwrap();
    made.has_main().unwrap();
    assert!(made.key().unwrap_err().contains("no key yet"));
    assert!(made.write_key("nonsense").is_err());
    assert!(folder::new(&dir).is_err(), "never written over");
    std::fs::write(dir.join("bot.json"), r#"{"website": []}"#).unwrap();
    assert!(Folder::read(&dir).unwrap_err().contains("website"));
    let _ = std::fs::remove_dir_all(&dir);
}

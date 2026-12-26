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
use hermes_client_core::proto::bots::{Control, Hears};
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
        program: Vec::new(),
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
        .put_space_bot(&a, space, bot, Permissions::SEND_MESSAGES, Hears::default())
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

    /// The newest message of the bot that says `part`, and what is under it.
    fn under(&self, core: &Core, inst: &str, part: &str) -> (Id, Vec<Control>) {
        let store = core.store();
        let window = store.instance(inst).unwrap().window(self.channel).unwrap();
        let found = (window.messages.iter().rev())
            .find(|m| m.author.id == self.bot && m.content.contains(part));
        found.map(|m| (m.id, m.controls.clone())).unwrap()
    }

    async fn allow(&self, permissions: Permissions, joins: bool, moderation: bool) {
        let hears = Hears { joins, moderation };
        self.alice
            .put_space_bot(&self.a, self.space, self.bot, permissions, hears)
            .await
            .unwrap();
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
            let options = bots::options_for(s, channel, command, rest)?;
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

/// Waits for a message that has `part` in it.
async fn part_of(core: &Core, inst: &str, channel: Id, part: &str) {
    eventually(core, part, |s| {
        let window = s.instance(inst).and_then(|s| s.window(channel));
        window.is_some_and(|w| w.messages.iter().any(|m| m.content.contains(part)))
    })
    .await;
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
            .is_none_or(|all| all.iter().all(|a| !a.shows()))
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
        .put_space_bot(&k.a, k.space, k.bot, Permissions::empty(), Hears::default())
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
    let two = async || {
        eventually(&k.alice, "two refusals", |s| {
            let said = whispered(s, &k.a, k.channel);
            said.iter().filter(|t| t.contains("allowed")).count() == 2
        })
        .await;
    };
    // Failed once (2026-12-25) and never again: it says what there was instead.
    if tokio::time::timeout(WAIT - Duration::from_secs(2), two())
        .await
        .is_err()
    {
        let store = k.alice.store();
        panic!("{:?}", store.instance(&k.a).unwrap().asides);
    }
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
    part_of(&k.alice, &k.a, k.channel, " tea is ready").await;
    running.abort();

    // It may reach nothing here, which it says, and does not break on.
    let _running = next(&monitor, "status").await;
    say("/status").await;
    let said = "Website: **no answer**\nMedia server: **no answer**";
    wait_for_window(&k.alice, &k.a, k.channel, said).await;
}

const PRESSES: &str = r#"
bot.command {
	name = "ask", description = "Asks",
	run = function(call)
		call.reply("0 votes", { buttons = {
			{ id = "vote:7", label = "Vote", style = "primary" },
			{ id = "quiet", label = "Quiet", run = function() end },
			{ id = "which", label = "Which", choices = { "red", "blue" }, run = function(press)
				return `You took {press.choice}`
			end },
			{ label = "Look", url = "https://example.org/" },
		} })
	end,
}
bot.on_press("vote", function(press)
	bot.storage.set("votes", (bot.storage.get("votes") or 0) + 1)
	press.message.edit(`{bot.storage.get("votes")} votes for {press.value}, {press.user.name} last`)
end)
bot.command {
	name = "bad",
	run = function(call)
		local ok, why = pcall(call.reply, "x", { buttons = { { label = "x", url = "file:///x" } } })
		call.whisper(tostring(why))
	end,
}
bot.on_mention(function(message)
	return `heard "{message.text}" from {message.user.mention}`
end)
bot.command {
	name = "own",
	run = function(call)
		local where = bot.channels()[1]
		local made = bot.post(`{where.server.name}/{where.name}`, "by myself")
		bot.message(made.channel, made.id).edit("by myself, changed")
		local ok, why = pcall(bot.post, "nowhere", "x")
		call.whisper(`{ok}: {why}`)
	end,
}
bot.command { name = "touchy", needs = "ban_members", run = function() return "touched" end }
"#;

#[tokio::test(flavor = "multi_thread")]
async fn buttons_mentions_and_own_posts() {
    let k = kitchen_with("bot-presses", PRESSES).await;
    let (bob, mut _events, b) = join(&k.server, &k.invite).await;
    wait_for_window(&bob, &b, k.channel, "before the bot").await;
    let _running = k.run();
    k.known(&bob, &b).await;

    k.ask(&bob, &b, k.channel, "/ask").await.unwrap();
    wait_for_window(&bob, &b, k.channel, "0 votes").await;
    wait_for_window(&k.alice, &k.a, k.channel, "0 votes").await;
    let (message, controls) = k.under(&k.alice, &k.a, "0 votes");
    assert_eq!(controls.len(), 4);
    k.alice
        .press_bot(&k.a, k.channel, message, "vote:7", None)
        .await
        .unwrap();
    wait_for_window(&bob, &b, k.channel, "1 votes for 7, alice last").await;
    // Changed without them, its buttons are gone.
    assert_eq!(k.under(&bob, &b, "1 votes").1, []);
    assert!(
        bob.press_bot(&b, k.channel, message, "vote:7", None)
            .await
            .is_err()
    );

    k.ask(&bob, &b, k.channel, "/ask").await.unwrap();
    wait_for_window(&bob, &b, k.channel, "0 votes").await;
    let (message, _) = k.under(&bob, &b, "0 votes");
    let press = async |id: &str, choice: Option<&str>| {
        bob.press_bot(&b, k.channel, message, id, choice.map(str::to_owned))
            .await
    };
    press("which", Some("blue")).await.unwrap();
    hears(&bob, &b, k.channel, "You took blue").await;
    assert!(whispered(&k.alice.store(), &k.a, k.channel).is_empty());
    assert!(press("which", Some("green")).await.is_err());
    // One that only does something says that it is done.
    press("quiet", None).await.unwrap();
    eventually(&bob, "the press to be over", |s| {
        !s.instance(&b)
            .unwrap()
            .is_pressed(k.channel, message, "quiet")
    })
    .await;

    k.ask(&bob, &b, k.channel, "/bad").await.unwrap();
    hears(&bob, &b, k.channel, "a link starts with https://").await;

    // Only the message that names it comes to the bot.
    say(&bob, &b, k.channel, "nothing for a bot").await;
    say(&bob, &b, k.channel, &format!("<@{}> hello there", k.bot)).await;
    part_of(&k.alice, &k.a, k.channel, "heard \"hello there\" from <@").await;
    {
        let store = bob.store();
        let window = store.instance(&b).unwrap().window(k.channel).unwrap();
        assert!(
            window
                .messages
                .iter()
                .all(|m| !m.content.contains("heard \"nothing"))
        );
    }

    // By itself, also after the channel's key changed.
    k.ask(&k.alice, &k.a, k.channel, "/own").await.unwrap();
    wait_for_window(&bob, &b, k.channel, "by myself, changed").await;
    hears(&k.alice, &k.a, k.channel, "false: ").await;
    k.alice.restart_channel_key(&k.a, k.channel).await.unwrap();
    say(&k.alice, &k.a, k.channel, "a new key").await;

    // Bob may not ban, so the bot does nothing for him that needs it.
    k.ask(&bob, &b, k.channel, "/touchy").await.unwrap();
    hears(&bob, &b, k.channel, "it needs ban_members").await;
    k.ask(&k.alice, &k.a, k.channel, "/touchy").await.unwrap();
    wait_for_window(&bob, &b, k.channel, "touched").await;
}

/// The program for scripts, with a server that names a letterbox of its own.
#[tokio::test(flavor = "multi_thread")]
async fn one_message_from_a_script() {
    let k = kitchen("bot-send").await;
    let send = async |channel: &str, text: &str| {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_hermes-bot"));
        command.args(["send", channel, text, "--bot"]).arg(&k.dir);
        let out = tokio::task::spawn_blocking(move || command.output())
            .await
            .unwrap()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        if out.status.success() {
            Ok(())
        } else {
            Err(said)
        }
    };
    send("#general", "Backup done").await.unwrap();
    wait_for_window(&k.alice, &k.a, k.channel, "Backup done").await;
    send(&k.channel.to_string(), "Second").await.unwrap();
    wait_for_window(&k.alice, &k.a, k.channel, "Second").await;
    let why = send("nowhere", "x").await.unwrap_err();
    assert!(why.contains("may not write in a channel called"), "{why}");

    let key = BotKey::parse(&k.line).unwrap();
    let link = hermes_bot::link::Link::new(&key, &k.dir.join("data")).unwrap();
    link.channel("general").await.unwrap();
    let place = link.whereabouts().await.unwrap();
    let mut signed = place.spaces[0].channels[0].letterbox.clone().unwrap();
    let real = signed.letterbox.key.clone();
    // Not what the member's device signed.
    let mallory = hermes_client_core::e2ee::letterbox(&[7; 32], k.channel, signed.letterbox.epoch);
    signed.letterbox = mallory;
    let rest = k.alice.rest(&k.a).unwrap();
    rest.put_letterbox(k.channel, &signed).await.unwrap();
    let why = link.channel("general").await.unwrap_err();
    assert!(why.contains("not confirmed by a member"), "{why}");
    assert!(send("general", "secret").await.is_err());
    // Nor what a member's device did sign, once the bot knows another one for this key.
    let mallory = hermes_client_core::e2ee::Identity::generate();
    signed = hermes_client_core::e2ee::sign_letterbox(
        &mallory,
        signed.user_id,
        k.channel,
        signed.letterbox.epoch,
        &[7; 32],
    );
    link.devices_changed(signed.user_id, vec![mallory.public(signed.user_id)]);
    rest.put_letterbox(k.channel, &signed).await.unwrap();
    let why = link.channel("general").await.unwrap_err();
    assert!(why.contains("another key than before"), "{why}");
    let mut signed = place.spaces[0].channels[0].letterbox.clone().unwrap();
    signed.letterbox.key = real;
    rest.put_letterbox(k.channel, &signed).await.unwrap();
    send("general", "Third").await.unwrap();
    wait_for_window(&k.alice, &k.a, k.channel, "Third").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_helper_greets_and_moderates_for_those_who_may() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/bots/helper");
    let helper = Folder::read(&dir).unwrap();
    let k = kitchen_with("bot-helper", &helper.code["main.luau"]).await;
    let all = Permissions::SEND_MESSAGES | Permissions::KICK_MEMBERS | Permissions::BAN_MEMBERS;
    k.allow(all, true, true).await;
    let _running = k.run();
    k.known(&k.alice, &k.a).await;
    k.ask(&k.alice, &k.a, k.channel, "/welcome-here")
        .await
        .unwrap();
    hears(&k.alice, &k.a, k.channel, "greeted here").await;
    let (bob, mut _events, b) = join(&k.server, &k.invite).await;
    part_of(&k.alice, &k.a, k.channel, "Welcome, <@").await;
    wait_for_window(&bob, &b, k.channel, "before the bot").await;
    k.known(&bob, &b).await;

    k.ask(&bob, &b, k.channel, "/ban @alice").await.unwrap();
    hears(&bob, &b, k.channel, "it needs ban_members").await;
    let nobody = k.ask(&k.alice, &k.a, k.channel, "/ban @nobody").await;
    assert!(nobody.unwrap_err().contains("someone here"));
    k.ask(&k.alice, &k.a, k.channel, "/ban @bob too loud")
        .await
        .unwrap();
    part_of(&k.alice, &k.a, k.channel, "Ban bob (").await;
    part_of(&bob, &b, k.channel, "Ban bob (").await;
    let (message, controls) = k.under(&bob, &b, "Ban bob");
    let Control::Button { id, .. } = &controls[0] else {
        panic!("{controls:?}");
    };
    bob.press_bot(&b, k.channel, message, id, None)
        .await
        .unwrap();
    hears(&bob, &b, k.channel, "Only someone who may ban").await;
    k.alice
        .press_bot(&k.a, k.channel, message, id, None)
        .await
        .unwrap();
    wait_for_window(&k.alice, &k.a, k.channel, "Banned, as alice said.").await;
    eventually(&bob, "the server to be gone", |s| {
        !s.instance(&b).unwrap().spaces.contains_key(&k.space)
    })
    .await;
}

/// The same messages, spoken by a program in another language.
#[tokio::test(flavor = "multi_thread")]
async fn a_bot_in_python() {
    let python = ["python3", "python"].into_iter().find(|name| {
        let version = std::process::Command::new(name).arg("--version").output();
        version.is_ok_and(|v| v.status.success())
    });
    let Some(python) = python else {
        eprintln!("skipped: there is no Python here");
        return;
    };
    let k = kitchen("bot-python").await;
    let example = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/bots/python");
    std::fs::copy(example.join("bot.py"), k.dir.join("bot.py")).unwrap();
    let folder = Folder::read(&k.dir).unwrap();
    let key = folder.key().unwrap();
    let options = run::Options {
        program: vec![python.into(), "bot.py".into()],
        ..options()
    };
    let _running = tokio::spawn(run::run(folder, key, options));
    k.known(&k.alice, &k.a).await;
    k.ask(&k.alice, &k.a, k.channel, "/count zwei Füchse")
        .await
        .unwrap();
    wait_for_window(&k.alice, &k.a, k.channel, "2 words, 11 characters").await;
    let (message, _) = k.under(&k.alice, &k.a, "2 words");
    k.alice
        .press_bot(&k.a, k.channel, message, "again", None)
        .await
        .unwrap();
    hears(&k.alice, &k.a, k.channel, "You're welcome, alice!").await;
    say(&k.alice, &k.a, k.channel, &format!("<@{}> hello", k.bot)).await;
    wait_for_window(&k.alice, &k.a, k.channel, "You said: hello").await;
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

/// A device that just appeared under the owner's name stands for a new key of the bot. The server
/// could have made both up, so nothing goes to it until I say that the device is the owner's.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_device_of_the_owner_has_to_be_confirmed() {
    let k = kitchen("bot-owner-device").await;
    let running = k.run();
    let (bob, _events, b) = join(&k.server, &k.invite).await;
    wait_for_window(&bob, &b, k.channel, "before the bot").await;
    k.known(&bob, &b).await;
    k.ask(&bob, &b, k.channel, "/add 1 2").await.unwrap();
    running.abort();

    let (laptop, _le, l) = common::new_device(&k.server, "alice").await;
    laptop.new_bot_key(&l, k.bot).await.unwrap();
    let owner = k.alice.store().instance(&k.a).unwrap().me_id().unwrap();
    let ask = async || k.ask(&bob, &b, k.channel, "/add 1 2").await;
    // Until bob's app has heard of the new key it seals for the old one, which nobody runs.
    let mut err = ask().await.unwrap_err();
    for _ in 0..50 {
        // And until the laptop has announced its own key, nobody stands for the bot's.
        if !err.contains("not running") && !err.contains("not confirmed by its owner") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        err = ask().await.unwrap_err();
    }
    assert!(
        err.contains("new device that you have not confirmed"),
        "{err}"
    );
    bob.acknowledge_user(&b, owner);
    // Nobody runs it with the new key here; the message was sealed for it and passed on.
    let err = ask().await.unwrap_err();
    assert!(err.contains("not running"), "{err}");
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

const READER: &str = r#"
bot.command { name = "here", run = function() end }
bot.on_read(function(message)
	if message.edited then
		return `edited to {message.text}`
	end
	local where = if message.thread_of then "in a thread" else "here"
	return `{message.user.name} wrote {message.text} {where}`
end)
bot.on_deleted(function(message) bot.post(message.channel, "something is gone") end)
"#;

fn says(core: &Core, inst: &str, channel: Id, part: &str) -> bool {
    let store = core.store();
    let window = store.instance(inst).and_then(|s| s.window(channel));
    window.is_some_and(|w| w.messages.iter().any(|m| m.content.contains(part)))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bot_reads_a_channel_from_when_it_was_let_in() {
    let k = kitchen_with("bot-reads", READER).await;
    let (bob, mut _events, b) = join(&k.server, &k.invite).await;
    wait_for_window(&bob, &b, k.channel, "before the bot").await;
    let _running = k.run();
    k.known(&bob, &b).await;
    say(&bob, &b, k.channel, "still private").await;
    // Not for Bob to decide.
    let refused = bob.let_bot_read(&b, k.channel, k.bot).await;
    assert!(refused.is_err(), "{refused:?}");
    k.alice.let_bot_read(&k.a, k.channel, k.bot).await.unwrap();
    for (core, inst) in [(&k.alice, &k.a), (&bob, &b)] {
        eventually(core, "that a bot reads", |s| {
            let readers = s.instance(inst).unwrap().readers(k.channel);
            readers.iter().any(|r| r.user.id == k.bot)
        })
        .await;
    }
    say(&bob, &b, k.channel, "hello").await;
    wait_for_window(&k.alice, &k.a, k.channel, "bob wrote hello here").await;
    // Whoever makes the next key, the bot has it too: it holds the proof that it was let in.
    k.alice.restart_channel_key(&k.a, k.channel).await.unwrap();
    say(&bob, &b, k.channel, "still there?").await;
    wait_for_window(&k.alice, &k.a, k.channel, "bob wrote still there? here").await;
    assert!(!says(&k.alice, &k.a, k.channel, "wrote still private"));
    assert!(!says(&k.alice, &k.a, k.channel, "wrote before the bot"));

    // Taken back, a new key starts at once, and nothing reaches the bot.
    k.alice
        .stop_bot_reading(&k.a, k.channel, k.bot)
        .await
        .unwrap();
    say(&bob, &b, k.channel, "between us").await;
    wait_for_window(&k.alice, &k.a, k.channel, "between us").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!says(&k.alice, &k.a, k.channel, "wrote between us"));
}

/// A server that says a bot reads a channel gets it no key: whoever makes the next one wants to
/// see that somebody who holds the current one let it in.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_can_not_let_a_bot_read() {
    let k = kitchen_with("bot-reads-hostile", READER).await;
    let _running = k.run();
    k.known(&k.alice, &k.a).await;
    k.alice.let_bot_read(&k.a, k.channel, k.bot).await.unwrap();
    say(&k.alice, &k.a, k.channel, "one").await;
    wait_for_window(&k.alice, &k.a, k.channel, "alice wrote one here").await;
    let state = &k.server;
    state
        ._server
        .sql(format!(
            "UPDATE channel_keys SET proof = 'made up' WHERE user_id = {}",
            k.bot
        ))
        .await;
    k.alice.restart_channel_key(&k.a, k.channel).await.unwrap();
    say(&k.alice, &k.a, k.channel, "two").await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(!says(&k.alice, &k.a, k.channel, "wrote two"));
    // Nor does an app hand it older keys because the server says it asks for them.
    let request = hermes_client_core::proto::e2ee::KeyRequest {
        channel_id: k.channel,
        user_id: k.bot,
        device: "whatever".into(),
        held: Vec::new(),
        asked_at: 0,
    };
    let refused = k.alice.approve_key_request(&k.a, &request).await;
    assert!(refused.unwrap_err().to_string().contains("let in"));
    // Alice can let it in again.
    k.alice.let_bot_read(&k.a, k.channel, k.bot).await.unwrap();
    say(&k.alice, &k.a, k.channel, "three").await;
    wait_for_window(&k.alice, &k.a, k.channel, "alice wrote three here").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_filter_takes_words_out() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/bots/filter");
    let filter = Folder::read(&dir).unwrap();
    let k = kitchen_with("bot-filter", &filter.code["main.luau"]).await;
    let all = Permissions::SEND_MESSAGES | Permissions::MANAGE_MESSAGES;
    k.allow(all, false, false).await;
    let _running = k.run();
    k.known(&k.alice, &k.a).await;
    k.alice.let_bot_read(&k.a, k.channel, k.bot).await.unwrap();
    k.ask(&k.alice, &k.a, k.channel, "/filter-add Durian")
        .await
        .unwrap();
    hears(&k.alice, &k.a, k.channel, "durian").await;
    let (bob, mut _events, b) = join(&k.server, &k.invite).await;
    bob.open_channel(&b, k.channel).await.unwrap();
    wait_for_window(&bob, &b, k.channel, "before the bot").await;
    say(&bob, &b, k.channel, "endurians are fine").await;
    let love = common::draft("I love DURIAN!");
    bob.send_message(&b, k.channel, love).unwrap();
    part_of(&k.alice, &k.a, k.channel, "not welcome here").await;
    eventually(&k.alice, "the word to be gone", |s| {
        let window = s.instance(&k.a).unwrap().window(k.channel).unwrap();
        let there = |part: &str| window.messages.iter().any(|m| m.content.contains(part));
        !there("DURIAN") && there("endurians")
    })
    .await;
}

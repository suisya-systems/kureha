//! What the person does in the DM goes by the id that Discord gave it, as a stop and a resume do: an act
//! from after the resume counts. Here the look-ups, the requests and the decisions; `act_ids.rs` has the
//! rest.
//!
//! Driven through `Bot::handle_message` and `Bot::handle`, with stand-ins for Discord, the model and who
//! takes a request. The outside program is a shell script that prints what `tests/fixtures/desk/` holds.

#[path = "common/decisions.rs"]
mod decisions;

use decisions::{DM, PERSON, RUBBISH, Rig, WAKE, dm, rig, settle};
use jiff::tz::{self, TimeZone};
use kureha::bot::desk::{Caller, Limits, Settings};
use kureha::bot::job::Jobs;
use kureha::bot::request::{NotStarted, Outcome, Receiver, Waiting, Words};
use kureha::bot::{Incoming, InteractionRef};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;

const ASK: &str = "灯台の高さは来年から何で測るか";

const NO_CARD: &str = "停止したので、カードを作っていません。頼むときは、もう一度送ってください。";
const STOPPED: &str = "停止したためです。再開したあとで押せば渡せます。";
const NO_REQUEST: &str =
    "⚪ 停止したので、やめました ・ 何も渡していません。頼むときは、もう一度書いてください。";
const NOT_AGAIN: &str =
    "渡し直していません。前に渡した分が届いたかは、まだ分かりません。机 の画面で確かめてください。";
const NO_DECISION: &str =
    "停止したので、決めごとは何も残していません。残すときは、もう一度書いてください。";

// ---- the order of the acts

/// The stop is made at second 10 and the resume at second 20. An act is from before both, or from between
/// the two; each is taken in after them.
const EARLIER: [(&str, u64); 2] = [("before", 9), ("between", 15)];
const AFTER: u64 = 30;

/// The id that Discord gives what is made `second` seconds after some moment.
fn id(second: u64) -> u64 {
    (1_000_000_000 + second * 1_000) << 22
}

async fn say(r: &Rig, id: u64, text: &str) {
    r.bot.handle_message(id, dm(text)).await.unwrap();
    settle(3).await;
}

async fn press(r: &Rig, id: u64, custom_id: &str) {
    let press = Incoming::Button {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id,
            token: format!("t{id}"),
        },
        custom_id: custom_id.into(),
    };
    r.bot.handle(press).await.unwrap();
    settle(3).await;
}

async fn stopped_and_resumed(r: &Rig) {
    say(r, id(10), "停止").await;
    assert!(!r.bot.children().is_open());
    say(r, id(20), "再開").await;
    assert!(r.bot.children().is_open());
}

/// How many messages of the DM hold `words`, as they are now.
fn told(r: &Rig, words: &str) -> usize {
    r.texts().iter().filter(|t| t.contains(words)).count()
}

/// Ends with the test.
struct Loop(JoinHandle<()>);

impl Drop for Loop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

// ---- a look-up

/// A bot with the outside program, and the file in which that notes each verb it is called with.
fn with_desk(name: &str) -> (Rig, PathBuf, Loop) {
    let r = rig(name);
    let dir = r.path.with_file_name("desk");
    std::fs::create_dir_all(&dir).unwrap();
    for (verb, answer) in [
        ("who", include_str!("fixtures/desk/who.json")),
        ("ask", include_str!("fixtures/desk/ask-waiting.json")),
        ("show", include_str!("fixtures/desk/show-waiting.json")),
    ] {
        std::fs::write(dir.join(verb), answer).unwrap();
    }
    let script = format!(
        "#!/bin/sh\ncd '{}' || exit 9\necho \"$1\" >> runs\ncat > /dev/null\ncat \"$1\"\n",
        dir.display()
    );
    // Written under another name: no other test's child holds the command open for writing.
    let (new, command) = (dir.join("new"), dir.join("desk"));
    std::fs::write(&new, script).unwrap();
    std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(new, &command).unwrap();
    // The folder that the captures name.
    r.sql(
        "INSERT INTO desk_folder (account, path, at)
         VALUES (1, '/home/example/.local/share/shirabe', '2026-01-01T00:00:00Z')",
    );
    let settings = Settings::On {
        command: vec![command.display().to_string()],
        limits: Limits {
            job_minutes: 20,
            job_cost_micros: 1_000_000,
            wait_hours: 24,
            month_cost_micros: 30_000_000,
            currency: "USD".to_string(),
            stop_work_minutes: 30,
            stop_hours: 26,
        },
    };
    let zone = TimeZone::fixed(tz::offset(9));
    // The deadline of a call: only a hang reaches it.
    let caller = Caller::within(r.log.clone(), Duration::from_secs(120));
    let jobs = Jobs::new(&r.path, settings, zone, caller, r.log.clone()).unwrap();
    let now = decisions::NOW;
    let jobs = Arc::new(jobs.with_clock(move || now.parse().unwrap()));
    r.bot.set_look_ups(jobs);
    let looper = r.bot.clone();
    let task = tokio::spawn(async move { looper.look_up_loop().await });
    (r, dir.join("runs"), Loop(task))
}

#[tokio::test(start_paused = true)]
async fn a_message_for_a_look_up_goes_by_its_id() {
    for (case, at) in EARLIER {
        let (r, _, _looper) = with_desk(&format!("look-{case}"));
        stopped_and_resumed(&r).await;
        let cards = || r.rows("SELECT state FROM job");

        say(&r, id(at), &format!("調べて：{ASK}")).await;
        settle(WAKE).await;
        assert_eq!(cards(), Vec::<String>::new(), "{case}");
        assert_eq!(told(&r, NO_CARD), 1, "{case}");
        say(&r, id(AFTER), &format!("調べて：{ASK}")).await;
        assert_eq!(cards(), ["offered"], "{case}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_press_that_hands_a_look_up_over_goes_by_its_id() {
    for (case, at) in EARLIER {
        let (r, runs, _looper) = with_desk(&format!("hand-{case}"));
        say(&r, id(1), &format!("調べて：{ASK}")).await;
        let take = r.button("この内容で渡す");
        stopped_and_resumed(&r).await;
        let handed = || {
            let runs = std::fs::read_to_string(&runs).unwrap_or_default();
            runs.lines().filter(|l| *l == "ask").count()
        };

        press(&r, id(at), &take).await;
        assert_eq!(handed(), 0, "{case}");
        assert_eq!(told(&r, STOPPED), 1, "{case}");
        press(&r, id(AFTER), &take).await;
        assert_eq!(handed(), 1, "{case}");
    }
}

// ---- a request

/// Who takes the requests here: keeps the text of each hand-over.
#[derive(Default)]
struct Desk(Mutex<Vec<String>>);

struct Hands(Outcome);

impl Waiting for Hands {
    fn finish(self: Box<Self>) -> Outcome {
        self.0
    }
}

impl Receiver for Desk {
    fn words(&self) -> Words {
        Words {
            word: "Desk".to_string(),
            name: "机".to_string(),
            then: "机 の係が読みます。".to_string(),
            care: "名前や鍵が入っていないか見てください。".to_string(),
        }
    }
    fn start(
        &self,
        _: &str,
        text: &str,
        may: &mut dyn FnMut() -> bool,
    ) -> Result<Box<dyn Waiting>, NotStarted> {
        if !may() {
            return Err(NotStarted::Stopped);
        }
        self.0.lock().unwrap().push(text.to_string());
        Ok(Box::new(Hands(Outcome::Held)))
    }
}

fn with_receiver(name: &str) -> (Rig, Arc<Desk>, Loop) {
    let (r, desk) = (rig(name), Arc::new(Desk::default()));
    r.bot.set_receiver(Some(desk.clone() as Arc<dyn Receiver>));
    let looper = r.bot.clone();
    let task = tokio::spawn(async move { looper.request_loop().await });
    (r, desk, Loop(task))
}

#[tokio::test(start_paused = true)]
async fn a_message_for_new_work_goes_by_its_id() {
    for (case, at) in EARLIER {
        let (r, _, _looper) = with_receiver(&format!("request-{case}"));
        stopped_and_resumed(&r).await;
        let cards = || r.rows("SELECT state FROM request");

        say(&r, id(at), &format!("Desk：{ASK}")).await;
        assert_eq!(cards(), Vec::<String>::new(), "{case}");
        assert_eq!(told(&r, NO_REQUEST), 1, "{case}");
        say(&r, id(AFTER), &format!("Desk：{ASK}")).await;
        assert_eq!(cards(), ["offered"], "{case}");
    }
}

/// Takes a text once under one key, and never says whether it arrived.
#[derive(Default)]
struct Silent(Desk);

impl Receiver for Silent {
    fn words(&self) -> Words {
        self.0.words()
    }
    fn start(
        &self,
        key: &str,
        text: &str,
        may: &mut dyn FnMut() -> bool,
    ) -> Result<Box<dyn Waiting>, NotStarted> {
        self.0.start(key, text, may)?;
        Ok(Box::new(Hands(Outcome::Unknown)))
    }
    fn takes_once(&self) -> bool {
        true
    }
    fn start_again(
        &self,
        key: &str,
        text: &str,
        may: &mut dyn FnMut() -> bool,
    ) -> Result<Box<dyn Waiting>, NotStarted> {
        self.start(key, text, may)
    }
}

#[tokio::test(start_paused = true)]
async fn a_press_that_hands_a_request_over_once_more_goes_by_its_id() {
    for (case, at) in EARLIER {
        let (r, silent) = (rig(&format!("again-{case}")), Arc::new(Silent::default()));
        r.bot
            .set_receiver(Some(silent.clone() as Arc<dyn Receiver>));
        let looper = r.bot.clone();
        let _looper = Loop(tokio::spawn(async move { looper.request_loop().await }));
        let handed = || silent.0.0.lock().unwrap().len();
        say(&r, id(1), &format!("Desk：{ASK}")).await;
        press(&r, id(2), &r.button("この内容で頼む")).await;
        settle(WAKE).await;
        assert_eq!(handed(), 1, "{case}");
        let messages = r.messages();
        let mut buttons = messages.iter().flat_map(|m| &m.buttons);
        let again = buttons.find(|b| b.1.starts_with("kureha:request:again:"));
        let again = again.expect("no button").1.clone();
        stopped_and_resumed(&r).await;

        press(&r, id(at), &again).await;
        assert_eq!(handed(), 1, "{case}");
        let replies = r.discord.replies.lock().unwrap().clone();
        assert_eq!(replies, [NOT_AGAIN], "{case}");
        press(&r, id(AFTER), &again).await;
        assert_eq!(handed(), 2, "{case}");
    }
}

// ---- a decision

#[tokio::test(start_paused = true)]
async fn a_message_with_a_decision_goes_by_its_id() {
    for (case, at) in EARLIER {
        let r = rig(&format!("decision-{case}"));
        let answers = || r.model.answers.lock().unwrap();
        answers().extend([RUBBISH.to_string(), RUBBISH.to_string()]);
        stopped_and_resumed(&r).await;

        say(&r, id(at), "決めた：それでいこう").await;
        assert!(r.prompts().is_empty(), "{case}");
        r.nothing_kept();
        assert_eq!(told(&r, NO_DECISION), 1, "{case}");
        say(&r, id(AFTER), "決めた：それでいこう").await;
        assert_eq!(r.states(), ["1 draft"], "{case}");
    }
}

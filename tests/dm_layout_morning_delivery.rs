//! kureha#273: what is kept of a laid-out morning list once Discord takes it, also when a mail is
//! forgotten at that moment, and which read of makiba a returned entry's words come from.
//!
//! The bot runs on tokio's paused clock. All mail and all entries here are made up.

use jiff::civil::Time;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing, Source, forget,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 7;
const DM: u64 = 1007;
const SUBJECT: &str = "春の旅行";

fn conn(path: &Path) -> Connection {
    let c = Connection::open(path).unwrap();
    c.busy_timeout(Duration::from_secs(10)).unwrap();
    c
}

fn forget_mail(path: &Path) {
    forget::forget(&mut conn(path), 1, "mail", "<r>", Timestamp::now()).unwrap();
}

/// Takes layouts. While it takes the send or the edit that `forgets` names, the mail of the
/// database there is forgotten.
#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<String>>,
    edited: Mutex<usize>,
    forgets: Mutex<Option<(&'static str, PathBuf)>>,
}

impl StandIn {
    fn forget_at(&self, step: &str) {
        let mut forgets = self.forgets.lock().unwrap();
        if forgets.as_ref().is_some_and(|(at, _)| *at == step) {
            forget_mail(&forgets.take().unwrap().1);
        }
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.send_laid_note(channel, msg).await.map(drop)
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        let text = msg.components.to_string();
        if text.contains("朝の一覧") {
            self.forget_at("send");
        }
        let mut sent = self.sent.lock().unwrap();
        sent.push(text);
        Ok(Some(sent.len() as u64))
    }
    async fn edit_laid(&self, _: u64, _: u64, msg: Laid) -> Result<(), LaidError> {
        let list = msg.components.to_string().contains("朝の一覧");
        self.forget_at(if list { "edit" } else { "edit before" });
        *self.edited.lock().unwrap() += 1;
        Ok(())
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
}

/// Answers every question with no proposal.
struct NoProposal;
impl Model for NoProposal {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok("[]".into())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Ticking(tokio::time::Instant);
impl Clock for Ticking {
    fn now(&self) -> Timestamp {
        let base: Timestamp = "2026-12-24T08:00:00Z".parse().unwrap();
        base + SignedDuration::try_from(self.0.elapsed()).unwrap()
    }
}

/// makiba's screen: each read takes the next of `reads`, the last one again and again.
struct Screen(Mutex<Vec<Vec<Value>>>);

impl Source for Screen {
    fn read(&self) -> Result<String, kureha::Error> {
        let mut reads = self.0.lock().unwrap();
        let entries = match reads.len() {
            1 => reads[0].clone(),
            _ => reads.remove(0),
        };
        Ok(json!({"interface": 3, "model": {"answers": {"entries": entries}}}).to_string())
    }
}

fn entry(version: &str, question: &str) -> Value {
    json!({
        "id": 1, "version": version, "task_id": "task-1", "project": "p", "age_s": 60,
        "recommended_answer": "yes", "heading": null,
        "plain": {"question": question, "if_yes": null, "if_no": null, "recommend": null,
                  "why": null, "background": null},
    })
}

struct Rig {
    path: PathBuf,
    discord: Arc<StandIn>,
    screen: Arc<Screen>,
    bot: Bot<StandIn, NoProposal>,
}

fn rig(name: &str, reads: Vec<Vec<Value>>) -> Rig {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("dm-delivery-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    let discord = Arc::new(StandIn::default());
    let bot = Bot::with_events(
        Config {
            person: PERSON,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        discord.clone(),
        NoProposal,
        Arc::new(Quiet),
        Arc::new(EventLog::open(&path).unwrap()),
    );
    bot.set_clock(Arc::new(Ticking(tokio::time::Instant::now())));
    bot.set_time_zone(TimeZone::UTC);
    bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
    Rig {
        path,
        discord,
        screen: Arc::new(Screen(Mutex::new(reads))),
        bot,
    }
}

impl Rig {
    async fn announce(&self) {
        let mut c = conn(&self.path);
        self.bot
            .announce_pending(&self.screen, &mut c)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
    }

    /// One mail that needs a reply.
    fn mail(&self) {
        let detail = json!({"thread": "t", "from": "bob@example.com", "subject": SUBJECT,
                            "date": "2026-12-22T10:00:00Z"});
        let c = conn(&self.path);
        c.execute(
            "INSERT INTO source_observation
                 (account, source, source_ref, version, body, detail, observed_at)
             VALUES (1, 'mail', '<r>', 'v1', 'hello', ?1, '2026-12-22T10:00:00Z')",
            [detail.to_string()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                                 created_at)
             VALUES (1, 'needs_reply', ?1, ?2, 'open', 'ai', '2026-12-22T10:00:00Z')",
            params![SUBJECT, c.last_insert_rowid()],
        )
        .unwrap();
    }

    async fn morning(&self) {
        let (bot, screen) = (self.bot.clone(), self.screen.clone());
        let running = tokio::spawn(async move { bot.morning_loop(screen).await });
        tokio::time::sleep(Duration::from_secs(70 * 60)).await;
        running.abort();
    }

    /// The words kept of the messages Discord took, that hold `text`.
    fn kept(&self, text: &str) -> i64 {
        conn(&self.path)
            .query_row(
                "SELECT count(*) FROM notice_message WHERE instr(coalesce(shown, ''), ?1) > 0",
                [text],
                |r| r.get(0),
            )
            .unwrap()
    }
}

#[tokio::test(start_paused = true)]
async fn the_words_of_a_list_without_buttons_are_kept_for_the_page() {
    let rig = rig("mail-alone", vec![vec![]]);
    rig.mail();
    rig.morning().await;
    assert_eq!(rig.kept("朝の一覧"), 1);
    assert_eq!(rig.kept(SUBJECT), 1);
}

#[tokio::test(start_paused = true)]
async fn a_mail_forgotten_while_discord_takes_the_list_is_not_kept() {
    let rig = rig("send", vec![vec![]]);
    rig.mail();
    *rig.discord.forgets.lock().unwrap() = Some(("send", rig.path.clone()));
    rig.morning().await;
    assert!(rig.discord.forgets.lock().unwrap().is_none(), "forgotten");
    let sent = rig.discord.sent.lock().unwrap().clone();
    assert!(sent.iter().any(|t| t.contains(SUBJECT)), "{sent:?}");
    assert_eq!(rig.kept(SUBJECT), 0);
}

#[tokio::test(start_paused = true)]
async fn a_mail_forgotten_while_discord_takes_the_edit_is_not_kept() {
    let rig = rig("edit", vec![vec![entry("v1", "並べますか？")]]);
    rig.announce().await;
    rig.mail();
    rig.morning().await;
    assert_eq!(rig.kept(SUBJECT), 1);
    *rig.discord.forgets.lock().unwrap() = Some(("edit", rig.path.clone()));
    *rig.screen.0.lock().unwrap() = vec![vec![]];
    rig.announce().await;
    assert!(rig.discord.forgets.lock().unwrap().is_none(), "forgotten");
    assert_eq!(*rig.discord.edited.lock().unwrap(), 2);
    assert_eq!(rig.kept(SUBJECT), 0);
}

/// The list was read to be edited, and the mail is forgotten during the edit before it.
#[tokio::test(start_paused = true)]
async fn a_list_emptied_during_an_earlier_edit_is_not_edited() {
    let rig = rig("edit-before", vec![vec![entry("v1", "並べますか？")]]);
    rig.announce().await;
    rig.mail();
    rig.morning().await;
    *rig.discord.forgets.lock().unwrap() = Some(("edit before", rig.path.clone()));
    *rig.screen.0.lock().unwrap() = vec![vec![]];
    rig.announce().await;
    assert!(rig.discord.forgets.lock().unwrap().is_none(), "forgotten");
    assert_eq!(*rig.discord.edited.lock().unwrap(), 1);
    assert_eq!(rig.kept(SUBJECT), 0);
}

/// The read again after the model's answer is the later one: it no longer states the question.
#[tokio::test(start_paused = true)]
async fn a_returned_entry_takes_its_words_from_the_latest_read() {
    let reads = vec![
        vec![entry("v1", "古い質問ですか？")],
        vec![entry("v2", "新しい質問ですか？")],
    ];
    let rig = rig("reread", reads);
    rig.announce().await;
    rig.bot
        .handle(Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: InteractionRef {
                id: 90,
                token: "t".into(),
            },
            custom_id: "kureha:later:1h:1".into(),
        })
        .await
        .unwrap();
    let bot = rig.bot.clone();
    let running = tokio::spawn(async move { bot.promise_loop().await });
    tokio::time::sleep(Duration::from_secs(65 * 60)).await;
    running.abort();
    let sent = rig.discord.sent.lock().unwrap().clone();
    let returned: Vec<_> = sent.iter().filter(|t| t.contains("後回しにした")).collect();
    assert_eq!(returned.len(), 1, "{sent:?}");
    assert!(!returned[0].contains("古い質問"), "{returned:?}");
    assert!(
        returned[0].contains("もう makiba に出ていません"),
        "{returned:?}"
    );
}

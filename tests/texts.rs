//! kureha#14: every fixed text the bot shows the person is in Japanese and comes from the one
//! table in `kureha::bot::text`. A stand-in Discord records everything the bot sends, edits,
//! responds or follows up with; each path that sends a fixed text is walked, and every recorded
//! text and button label must be a table entry (or the model's own answer, which is exempt by
//! exact match).

use kureha::bot::text::{self, Text};
use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Log, Model, ModelError, Outgoing,
    STOP_ID, Source,
};
use kureha::{Error, store};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

const PERSON: u64 = 1;
const CHANNEL: u64 = 10;

/// Everything shown to the person: the text, and the label of each button.
type Shown = Arc<Mutex<Vec<(String, Vec<String>)>>>;

struct Recorder(Shown);

impl Recorder {
    fn note(&self, msg: &Outgoing) {
        self.0.lock().unwrap().push((
            msg.text.clone(),
            msg.buttons.iter().map(|b| b.label.clone()).collect(),
        ));
    }
}

impl Discord for Recorder {
    async fn send(&self, _channel: u64, msg: Outgoing) -> Result<(), String> {
        self.note(&msg);
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn send_note(&self, _channel: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        self.note(&msg);
        Ok(Some(7))
    }
    async fn edit(&self, _channel: u64, _id: u64, msg: Outgoing) -> Result<(), String> {
        self.note(&msg);
        Ok(())
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.note(&msg);
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.note(&msg);
        Ok(())
    }
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);

impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

/// Answers by prompt: `fast` at once, `slow` once released, `fail` with a failure whose reason
/// is English process detail, `hold` never.
struct Scripted(Arc<Notify>);

impl Model for Scripted {
    async fn ask(&self, _children: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        match prompt.as_str() {
            "fast" => Ok("echo: fast".to_string()),
            "slow" => {
                self.0.notified().await;
                Ok("answer: slow".to_string())
            }
            "fail" => Err(ModelError::Failed(
                "the model exited with exit status: 1".into(),
            )),
            _ => std::future::pending().await,
        }
    }
}

struct Rig {
    bot: Bot<Recorder, Scripted>,
    shown: Shown,
    log: Arc<Lines>,
    release: Arc<Notify>,
}

fn rig() -> Rig {
    let shown: Shown = Arc::default();
    let log = Arc::new(Lines::default());
    let release = Arc::new(Notify::new());
    let bot = Bot::new(
        Config {
            person: PERSON,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        Arc::new(Recorder(shown.clone())),
        Scripted(release.clone()),
        log.clone(),
    );
    Rig {
        bot,
        shown,
        log,
        release,
    }
}

fn dm(text: &str) -> Incoming {
    Incoming::Message {
        author: PERSON,
        guild: None,
        channel: CHANNEL,
        text: text.to_string(),
    }
}

fn press(id: u64, custom_id: &str) -> Incoming {
    Incoming::Button {
        author: PERSON,
        guild: None,
        channel: CHANNEL,
        interaction: InteractionRef {
            id,
            token: "tok".to_string(),
        },
        custom_id: custom_id.to_string(),
    }
}

/// Lets every task run until all are idle (the clock is paused, so sleeps cost nothing).
async fn settle() {
    tokio::time::sleep(Duration::from_secs(10)).await;
}

fn has_japanese(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c, '\u{3040}'..='\u{30ff}' | '\u{4e00}'..='\u{9fff}'))
}

/// A sent text is a whole table entry, or a message of lines that each are (the pending list).
fn from_table(text: &str) -> bool {
    text::is_from_table(text)
        || (text.contains('\n')
            && text
                .lines()
                .filter(|l| !l.is_empty())
                .all(text::is_from_table))
}

/// Every shown text is from the table or exactly one of the model's answers; every label too.
fn assert_all_from_table(shown: &Shown, model_answers: &[&str]) {
    let shown = shown.lock().unwrap();
    assert!(!shown.is_empty(), "nothing was shown");
    for (text, labels) in shown.iter() {
        assert!(
            model_answers.contains(&text.as_str()) || from_table(text),
            "not from the table and not the model's answer: {text:?}"
        );
        for label in labels {
            assert!(
                from_table(label) && has_japanese(label),
                "button label not from the table: {label:?}"
            );
        }
    }
}

fn texts(shown: &Shown) -> Vec<String> {
    shown
        .lock()
        .unwrap()
        .iter()
        .map(|(t, _)| t.clone())
        .collect()
}

#[test]
fn the_table_holds_japanese_for_every_entry_and_every_text() {
    let table = text::table();
    assert!(!table.is_empty());
    let mut names = std::collections::BTreeSet::new();
    for entry in table {
        assert!(names.insert(entry.name), "duplicate entry {}", entry.name);
        assert!(
            has_japanese(entry.ja),
            "entry {} has no Japanese text: {:?}",
            entry.name,
            entry.ja
        );
    }
    // Every named text renders from an entry, with its holes filled and none left over.
    let all = [
        Text::Working,
        Text::Closed,
        Text::UnknownButton,
        Text::OldButton,
        Text::StopLabel,
        Text::AlreadyStopped,
        Text::Stopped {
            cancelled: 2,
            asked: 1,
        },
        Text::StoppedLeft {
            cancelled: 2,
            asked: 1,
            left: 1,
        },
        Text::NoteDone,
        Text::NoteFailed,
        Text::NoteStopped,
        Text::ModelFailed,
        Text::PendingHead { new: 3 },
        Text::PendingHeadUnordered { new: 3 },
        Text::PendingMore { n: 4 },
        Text::PendingFooter,
    ];
    for t in &all {
        let ja = t.render();
        assert!(has_japanese(&ja), "{t:?} renders {ja:?}");
        assert!(!ja.contains('{') && !ja.contains('}'), "{ja}");
        assert!(text::is_from_table(&ja), "{ja}");
    }
}

#[test]
fn the_stop_replies_say_their_counts_in_japanese() {
    assert_eq!(
        Text::Stopped {
            cancelled: 2,
            asked: 1
        }
        .render(),
        "停止しました。ゲートを閉じました。待機中の送信を2件取り消し、モデルのプロセス1件に停止を依頼しました。再び開くには「resume」か「再開」と送ってください。"
    );
    assert_eq!(
        Text::StoppedLeft {
            cancelled: 2,
            asked: 1,
            left: 1
        }
        .render(),
        "停止しました。ゲートを閉じました。待機中の送信を2件取り消し、モデルのプロセス1件に停止を依頼しました。1件は時間内に確認できませんでした。再び開くには「resume」か「再開」と送ってください。"
    );
}

#[test]
fn the_check_fails_for_an_english_text() {
    for english in ["Stopped.", "Already stopped.", "unknown button", "Done."] {
        assert!(!from_table(english), "{english}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_slow_dm_gets_the_defer_note_then_the_answer_then_the_ended_note() {
    let r = rig();
    let work = r.bot.handle(dm("slow"));
    settle().await;
    r.release.notify_one();
    work.await.unwrap();
    settle().await;
    let shown = r.shown.lock().unwrap().clone();
    // The note with its stop button, the answer, the note edited without a button.
    assert_eq!(shown[0].0, Text::Working.render());
    assert_eq!(shown[0].1, vec![Text::StopLabel.render()]);
    assert_eq!(shown[0].1, vec!["停止".to_string()]);
    assert!(shown.iter().any(|(t, _)| t == "answer: slow"));
    assert!(
        shown
            .iter()
            .any(|(t, b)| t == "完了しました。" && b.is_empty())
    );
    drop(shown);
    assert_all_from_table(&r.shown, &["answer: slow"]);
}

#[tokio::test(start_paused = true)]
async fn a_fast_dm_is_answered_with_the_models_own_text_only() {
    let r = rig();
    r.bot.handle(dm("fast")).await.unwrap();
    settle().await;
    assert_eq!(texts(&r.shown), vec!["echo: fast".to_string()]);
    assert_all_from_table(&r.shown, &["echo: fast"]);
}

#[tokio::test(start_paused = true)]
async fn stop_by_word_and_a_second_stop_reply_in_japanese() {
    let r = rig();
    let _work = r.bot.handle(dm("hold"));
    settle().await; // the defer note is out
    r.bot.handle(dm("stop")).await.unwrap();
    settle().await;
    r.bot.handle(dm("stop")).await.unwrap();
    settle().await;
    let all = texts(&r.shown);
    assert!(
        all.iter().any(|t| t == "停止しました。"),
        "the note is edited: {all:?}"
    );
    assert!(
        all.iter()
            .any(|t| t.starts_with("停止しました。ゲートを閉じました。")),
        "{all:?}"
    );
    assert!(all.iter().any(|t| t == "すでに停止しています。"), "{all:?}");
    assert_all_from_table(&r.shown, &[]);
}

#[tokio::test(start_paused = true)]
async fn stop_by_button_replies_in_japanese() {
    let r = rig();
    let _work = r.bot.handle(dm("hold"));
    settle().await;
    r.bot.handle(press(77, STOP_ID)).await.unwrap();
    settle().await;
    let all = texts(&r.shown);
    assert!(
        all.iter()
            .any(|t| t.starts_with("停止しました。ゲートを閉じました。")),
        "{all:?}"
    );
    assert_all_from_table(&r.shown, &[]);
}

#[tokio::test(start_paused = true)]
async fn a_dm_at_a_closed_gate_and_an_unknown_button_reply_in_japanese() {
    let r = rig();
    r.bot.handle(dm("stop")).await.unwrap();
    settle().await;
    r.bot.handle(dm("fast")).await.unwrap();
    r.bot.handle(press(78, "no:such")).await.unwrap();
    settle().await;
    let all = texts(&r.shown);
    assert!(all.iter().any(|t| *t == Text::Closed.render()), "{all:?}");
    assert!(all.iter().any(|t| t == "不明なボタンです"), "{all:?}");
    assert_all_from_table(&r.shown, &[]);
}

#[tokio::test(start_paused = true)]
async fn a_failing_model_shows_japanese_and_keeps_its_reason_in_the_log() {
    let r = rig();
    r.bot.handle(dm("fail")).await.unwrap();
    settle().await;
    let all = texts(&r.shown);
    assert_eq!(
        all,
        vec!["モデルの処理に失敗しました。詳細は kureha のログにあります。".to_string()]
    );
    let log = r.log.0.lock().unwrap().clone();
    assert!(
        log.iter()
            .any(|l| l.contains("model failed: the model exited with exit status: 1")),
        "{log:?}"
    );
    assert!(all.iter().all(|t| !t.contains("exit status")));
    assert_all_from_table(&r.shown, &[]);
}

/// A source with a fixed screen text.
struct Pending(String);
impl Source for Pending {
    fn read(&self) -> Result<String, Error> {
        Ok(self.0.clone())
    }
}

fn screen(count: i64) -> String {
    let list: Vec<String> = (1..=count)
        .map(|id| {
            format!(
                r#"{{"id": {id}, "version": "v{id}", "task_id": "r1-{}", "project": "a", "age_s": 60, "recommended_answer": "yes", "issue": {{"repo": "o/a", "number": {}}}}}"#,
                10 + id,
                10 + id
            )
        })
        .collect();
    format!(
        r#"{{"interface": 3, "model": {{"answers": {{"entries": [{}]}},
            "ready": {{"not_ready": [
              {{"ref": "a#30", "kind": "held", "blocked_by": [{{"repo": "o/a", "issue": 11, "open": true, "alone": true}}]}}
            ]}}}}}}"#,
        list.join(",")
    )
}

#[tokio::test]
async fn the_pending_list_dm_is_all_table_text() {
    for count in [2, 60] {
        let r = rig();
        let mut conn = store::open(std::path::Path::new(":memory:")).unwrap();
        let source = Arc::new(Pending(screen(count)));
        assert_eq!(
            r.bot.announce_pending(&source, &mut conn).await.unwrap(),
            count as usize
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        let all = texts(&r.shown);
        assert_eq!(all.len(), 1, "{all:?}");
        assert_all_from_table(&r.shown, &[]);
        let dm = &all[0];
        assert!(
            dm.starts_with(&format!("makiba に新しい判断待ちが{count}件あります。")),
            "{dm}"
        );
        assert!(
            dm.ends_with("あなた自身のシェルでの `makiba answer` で行います。"),
            "{dm}"
        );
        if count == 2 {
            assert!(
                dm.contains(
                    "1. 回答 #1 a r1-11   依頼: 1分前   影響: 1   単独で着手可能にする数: 1"
                ),
                "{dm}"
            );
        } else {
            assert!(dm.contains("…ほか"), "{dm}");
        }
    }
}

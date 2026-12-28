//! kureha#361: the program that fetches the mail says in a small file (`KUREHA_MAIL_STATUS`) when it
//! last fetched well and why it fails. The person is told once when that time stands still, also
//! when the program itself stopped, and once when the file gives no good fetch; good fetches that
//! bring no mail are no fault.
//!
//! Time is paused, and each wait is on a mark (a read of the mail folder in the record, a DM the
//! stand-in took or refused); the time cap only catches a hang. All samples are made up.

use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use kureha::bot::awaited::Settings;
use kureha::bot::{Bot, Children, Clock, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Outgoing, connector, mail_fetch};
use kureha::store::{self, EventLog};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(60);
const STALE: &str = "メールを、しばらく取ってこられていません";
const NEVER: &str = "メールを取ってこられた記録が、まだありません";
const UNREAD: &str = "メールを取ってこられているか、10分以上確かめられていません";
const KNOWN: &str = "メールを取ってこられた記録を、確かめられました";

/// Each word of the file with the sentence the person reads for it; the empty one is no word.
const WHY: [(&str, &str); 7] = [
    (
        "",
        "理由は分かっていません。メールを取ってくるプログラムが止まっていないか、確認してください。",
    ),
    (
        "signed_out",
        "メールのアカウントにログインできませんでした。パスワードを変えたあとなどに起きます。メールを取ってくるプログラムの、ログインの設定を確認してください。",
    ),
    (
        "permission",
        "メールを取ってくるプログラムに許可されている範囲が、必要な範囲と合っていません。足りない場合も、多すぎる場合もあります。許可の設定を確認してください。",
    ),
    (
        "limit",
        "メールの量か、取ってくる回数が、上限を超えました。しばらく待っても続くときは、取ってくるメールの範囲を狭めるか、取ってくる間隔を長くしてください。",
    ),
    (
        "unreachable",
        "メールのサービスにつながりませんでした。この端末がネットワークにつながっているか、確認してください。つながっているときは、サービス側の障害かもしれないので、しばらく待ってください。",
    ),
    (
        "format",
        "受け取った内容が決まった形と違うため、読み取れませんでした。メールを取ってくるプログラムに新しいバージョンがないか、確認してください。",
    ),
    (
        "other",
        "メールを取ってくるのに失敗しました。くわしい理由は kureha には届いていません。メールを取ってくるプログラムのログを確認してください。",
    ),
];

fn why(word: &str) -> &'static str {
    WHY.iter().find(|(w, _)| *w == word).unwrap().1
}

#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<String>>,
    refuse: AtomicBool,
    refused: AtomicUsize,
}

impl StandIn {
    fn all(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }

    fn holding(&self, text: &str) -> Vec<String> {
        self.all()
            .into_iter()
            .filter(|t| t.contains(text))
            .collect()
    }
}

impl Discord for StandIn {
    async fn send(&self, _channel: u64, msg: Outgoing) -> Result<(), String> {
        if self.refuse.load(Ordering::SeqCst) {
            self.refused.fetch_add(1, Ordering::SeqCst);
            return Err("refused".into());
        }
        self.sent.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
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

struct NoModel;
impl Model for NoModel {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Err(ModelError::Failed("not used".into()))
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct At(Mutex<Timestamp>);
impl Clock for At {
    fn now(&self) -> Timestamp {
        *self.0.lock().unwrap()
    }
}

fn t0() -> Timestamp {
    "2026-12-20T09:00:00Z".parse().unwrap()
}

fn after(minutes: i64) -> Timestamp {
    t0() + SignedDuration::from_mins(minutes)
}

/// The record, an empty mail folder and the place of the status file, fresh.
struct World {
    db: PathBuf,
    folder: PathBuf,
    status: PathBuf,
}

impl World {
    fn new(name: &str) -> Self {
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("mail-fetch-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        let folder = root.join("inbox");
        for sub in ["cur", "new"] {
            std::fs::create_dir_all(folder.join(sub)).unwrap();
        }
        World {
            db: root.join("kureha.db"),
            folder,
            status: root.join("mail.json"),
        }
    }

    /// What the fetching program writes: its last good fetch and its word, empty for none.
    fn says(&self, last_good: Option<Timestamp>, word: &str) {
        let failing = (!word.is_empty()).then_some(word);
        let file = serde_json::json!({
            "interface": 1,
            "last_good": last_good.map(|t| t.to_string()),
            "failing": failing,
        });
        std::fs::write(&self.status, file.to_string()).unwrap();
    }

    fn start(&self, now: Timestamp) -> Running {
        self.start_with(now, true, true)
    }

    /// A bot over the record with its mail timer, with or without the mail folder and the status
    /// file.
    fn start_with(&self, now: Timestamp, folder: bool, status: bool) -> Running {
        let discord = Arc::new(StandIn::default());
        let bot = Bot::with_events(
            Config {
                person: 1,
                defer_after: Duration::from_secs(3),
                stop_limit: Duration::from_secs(5),
            },
            discord.clone(),
            NoModel,
            Arc::new(Quiet),
            Arc::new(EventLog::open(&self.db).unwrap()),
        );
        let clock = Arc::new(At(Mutex::new(now)));
        bot.set_clock(clock.clone());
        bot.set_time_zone(TimeZone::UTC);
        bot.set_mail_interval(EVERY);
        bot.set_awaited(Settings {
            mail_dir: folder.then(|| self.folder.clone()),
            self_addrs: Vec::new(),
            days: 3,
        });
        bot.set_mail_status(status.then(|| self.status.clone()));
        let looper = bot.clone();
        let mail = tokio::spawn(async move { looper.mail_loop().await });
        Running {
            discord,
            clock,
            bot,
            mail,
            db: self.db.clone(),
        }
    }
}

struct Running {
    discord: Arc<StandIn>,
    clock: Arc<At>,
    bot: Bot<StandIn, NoModel>,
    mail: tokio::task::JoinHandle<()>,
    db: PathBuf,
}

impl Running {
    /// Moves the clock to `now` and waits for the timer to have read the folder there, and for what
    /// it said after that read.
    async fn look_at(&self, now: Timestamp) {
        *self.clock.0.lock().unwrap() = now;
        until("a read of the folder", || {
            let conn = store::open(&self.db).unwrap();
            let read = connector::read_back(&conn, 1, "mail").unwrap();
            read.and_then(|r| r.last_read_at) == Some(now)
        })
        .await;
        tokio::time::sleep(EVERY * 3).await;
    }

    /// Lets the ten minutes pass after which a source that does not read is told.
    async fn past_the_limit(&self) {
        tokio::time::sleep(Duration::from_secs(12 * 60)).await;
    }
}

fn block_on<F: Future>(f: F) -> F::Output {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    let out = rt.block_on(f);
    rt.shutdown_background();
    out
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(EVERY).await;
    }
}

fn fetch_row(db: &Path) -> Option<connector::Read> {
    let conn = store::open(db).unwrap();
    connector::read_back(&conn, 1, mail_fetch::CONNECTOR).unwrap()
}

#[test]
fn good_fetches_that_bring_no_mail_tell_nothing() {
    let world = World::new("quiet");
    block_on(async {
        world.says(Some(t0()), "");
        let bot = world.start(t0());
        bot.look_at(t0()).await;
        for hours in [23, 25, 49] {
            let now = after(hours * 60);
            world.says(Some(now), "");
            bot.look_at(now).await;
        }
        assert_eq!(bot.discord.all(), Vec::<String>::new());
    });
}

#[test]
fn a_time_that_stands_still_is_told_once_a_spell_also_over_a_restart() {
    let world = World::new("still");
    block_on(async {
        world.says(Some(t0()), "");
        let bot = world.start(t0());
        bot.look_at(after(59)).await;
        assert!(bot.discord.all().is_empty());
        bot.look_at(after(61)).await;
        bot.look_at(after(90)).await;
        let sent = bot.discord.all();
        assert_eq!(sent.len(), 1, "{sent:?}");
        for part in [
            "🔴 取ってこられていません ・ メール",
            STALE,
            "最後に取ってこられたのは **12月20日 09:00** です。その後に届いたメールは、kureha にはまだ見えていないかもしれません。",
            why(""),
        ] {
            assert!(sent[0].contains(part), "{part} is not in {sent:?}");
        }
    });
    block_on(async {
        let bot = world.start(after(120));
        bot.look_at(after(120)).await;
        assert!(bot.discord.all().is_empty(), "told again after a restart");

        // A good fetch ends the spell with no DM; the next spell is told.
        world.says(Some(after(130)), "");
        bot.look_at(after(130)).await;
        assert!(bot.discord.all().is_empty());
        bot.look_at(after(200)).await;
        let sent = bot.discord.all();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].contains("12月20日 11:10"), "{sent:?}");
    });
}

#[test]
fn each_word_has_its_sentence() {
    for (word, sentence) in WHY {
        // The last good fetch stands still.
        let world = World::new(&format!("word-{word}"));
        block_on(async {
            world.says(Some(t0()), word);
            let bot = world.start(t0());
            bot.look_at(after(61)).await;
            let told = bot.discord.holding(STALE);
            assert_eq!(told.len(), 1, "{word}: {:?}", bot.discord.all());
            assert!(told[0].contains(sentence), "{word}: {told:?}");
        });
        // No fetch went well yet.
        let world = World::new(&format!("never-{word}"));
        block_on(async {
            world.says(None, word);
            let bot = world.start(t0());
            bot.look_at(t0()).await;
            assert!(bot.discord.all().is_empty(), "{word}: told at once");
            bot.past_the_limit().await;
            let sent = bot.discord.all();
            assert_eq!(sent.len(), 1, "{word}: {sent:?}");
            for part in [
                "🔴 取ってこられていません ・ メール",
                NEVER,
                "10分以上待ちましたが、一度も記録されていません。",
                sentence,
                "確かめられたら、お知らせします。",
            ] {
                assert!(sent[0].contains(part), "{word}: {part} is not in {sent:?}");
            }
        });
    }
}

/// Discord takes nothing while the first word holds; what is told once it does is the word of then.
async fn told_as_it_is_now(world: &World, last_good: Option<Timestamp>, title: &str) {
    world.says(last_good, "unreachable");
    let bot = world.start(t0());
    bot.discord.refuse.store(true, Ordering::SeqCst);
    bot.look_at(after(61)).await;
    bot.past_the_limit().await;
    let discord = bot.discord.clone();
    until("a refused DM", || {
        discord.refused.load(Ordering::SeqCst) > 0
    })
    .await;

    world.says(last_good, "signed_out");
    bot.look_at(after(70)).await;
    bot.discord.refuse.store(false, Ordering::SeqCst);
    until("the DM", || !discord.holding(title).is_empty()).await;
    // Longer than the longest wait of a retry.
    tokio::time::sleep(Duration::from_secs(60 * 60)).await;
    let sent = bot.discord.all();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains(why("signed_out")), "{sent:?}");
}

#[test]
fn a_word_that_changes_while_the_dm_waits_is_told_as_it_is_now() {
    let world = World::new("changed");
    block_on(told_as_it_is_now(&world, Some(t0()), STALE));
    let world = World::new("changed-never");
    block_on(told_as_it_is_now(&world, None, NEVER));
}

#[test]
fn a_waiting_dm_whose_word_changed_is_not_sent_even_when_it_comes_first() {
    let world = World::new("changed-first");
    block_on(async {
        world.says(Some(t0()), "unreachable");
        let bot = world.start(t0());
        bot.discord.refuse.store(true, Ordering::SeqCst);
        bot.look_at(after(61)).await;
        let discord = bot.discord.clone();
        until("a refused DM", || {
            discord.refused.load(Ordering::SeqCst) > 0
        })
        .await;

        // The record gets the new word, and no look has queued a DM for it yet: the old one is
        // alone in the queue when Discord takes DMs again.
        bot.mail.abort();
        let conn = store::open(&world.db).unwrap();
        connector::record_read(&conn, 1, mail_fetch::CONNECTOR, Some("signed_out"), t0()).unwrap();
        bot.discord.refuse.store(false, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(60 * 60)).await;
        assert!(bot.discord.all().is_empty(), "{:?}", bot.discord.all());

        // It was not marked as told: the next look tells the word of now.
        bot.bot.tell_stale().await;
        until("the DM", || !discord.all().is_empty()).await;
        let sent = bot.discord.all();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].contains(why("signed_out")), "{sent:?}");
    });
}

#[test]
fn a_file_that_gives_no_time_is_told_once_and_once_more_when_it_does() {
    let missing = "メールを取ってくるプログラムが残すはずの記録が、見つからないか、開けません。プログラムが動いているかと、設定ファイルの KUREHA_MAIL_STATUS に書いた場所が合っているかを、確認してください。";
    let content = "メールを取ってくるプログラムが残した記録の中身を、読み取れません。記録の書き方が、kureha の README の説明と合っているか、確認してください。";
    let ahead = "メールを取ってくるプログラムが残した記録の時刻が、いまより先になっています。この端末の時計が合っているか、確認してください。";
    let long = format!(
        r#"{{"interface":1,"last_good":"2026-12-20T09:00:00Z","failing":null,"x":"{}"}}"#,
        "x".repeat(70_000)
    );
    let cases: [(&str, Option<&str>, &str); 8] = [
        ("missing", None, missing),
        ("broken", Some("{"), content),
        (
            "interface",
            Some(r#"{"interface":2,"last_good":"2026-12-20T09:00:00Z","failing":null}"#),
            content,
        ),
        (
            "no-time",
            Some(r#"{"interface":1,"last_good":"yesterday","failing":null}"#),
            content,
        ),
        ("no-key", Some(r#"{"interface":1,"failing":null}"#), content),
        (
            "word",
            Some(r#"{"interface":1,"last_good":"2026-12-20T09:00:00Z","failing":"made up"}"#),
            content,
        ),
        ("long", Some(&long), content),
        (
            "ahead",
            Some(r#"{"interface":1,"last_good":"2026-12-20T09:06:00Z","failing":null}"#),
            ahead,
        ),
    ];
    for (name, file, sentence) in cases {
        let world = World::new(&format!("no-time-{name}"));
        block_on(async {
            if let Some(file) = file {
                std::fs::write(&world.status, file).unwrap();
            }
            let bot = world.start(t0());
            bot.look_at(t0()).await;
            assert!(bot.discord.all().is_empty(), "{name}: told at once");
            bot.past_the_limit().await;
            bot.past_the_limit().await;
            let sent = bot.discord.all();
            assert_eq!(sent.len(), 1, "{name}: {sent:?}");
            for part in [
                "🔴 読めていません ・ メール",
                UNREAD,
                "メールが止まっていても、気づけない状態です。",
                sentence,
                "確かめられたら、お知らせします。",
            ] {
                assert!(sent[0].contains(part), "{name}: {part} is not in {sent:?}");
            }
            assert!(!sent[0].contains("makiba"), "{name}: {sent:?}");

            // It names a good fetch now, one from before the outage: that is what is said.
            world.says(Some(after(-10)), "");
            bot.look_at(after(20)).await;
            bot.look_at(after(21)).await;
            let sent = bot.discord.all();
            assert_eq!(sent.len(), 2, "{name}: {sent:?}");
            for part in [
                "🟢 確かめられました ・ メール",
                KNOWN,
                "最後に取ってこられたのは **12月20日 08:50** です。",
            ] {
                assert!(sent[1].contains(part), "{name}: {part} is not in {sent:?}");
            }
            assert!(!sent[1].contains("makiba"), "{name}: {sent:?}");
        });
    }
}

#[test]
fn a_time_a_little_ahead_is_a_good_fetch() {
    let world = World::new("a-little-ahead");
    block_on(async {
        world.says(Some(after(4)), "");
        let bot = world.start(t0());
        bot.look_at(t0()).await;
        bot.past_the_limit().await;
        assert!(bot.discord.all().is_empty(), "{:?}", bot.discord.all());
        let row = fetch_row(&world.db).unwrap();
        assert_eq!(row.last_read_at, Some(after(4)));
    });
}

#[test]
fn a_setting_taken_away_leaves_nothing_to_tell() {
    // Alone: the mail folder is still read.
    let world = World::new("taken-away");
    block_on(async {
        world.says(Some(t0()), "signed_out");
        let bot = world.start(t0());
        bot.look_at(t0()).await;
        assert!(fetch_row(&world.db).is_some());
    });
    block_on(async {
        let bot = world.start_with(after(120), true, false);
        bot.look_at(after(120)).await;
        assert!(fetch_row(&world.db).is_none());
        assert!(bot.discord.all().is_empty(), "{:?}", bot.discord.all());
    });
    // With the mail folder, or the mail folder alone: no mail is connected, and the loop ends.
    for (name, status) in [("both", false), ("folder", true)] {
        let world = World::new(&format!("taken-away-{name}"));
        block_on(async {
            world.says(Some(t0()), "signed_out");
            let bot = world.start(t0());
            bot.look_at(t0()).await;
            assert!(fetch_row(&world.db).is_some(), "{name}");
        });
        block_on(async {
            let bot = world.start_with(after(120), false, status);
            bot.mail.await.unwrap();
            assert!(fetch_row(&world.db).is_none(), "{name}");
            // The mail folder's own row stays as it is today; of the file nothing is told.
            bot.bot.tell_stale().await;
            tokio::time::sleep(EVERY).await;
            assert!(bot.discord.holding(STALE).is_empty(), "{name}");
        });
    }
}

#[test]
fn a_file_with_no_mail_folder_is_said_at_the_start() {
    let status = Path::new("/made-up/mail.json");
    let line = mail_fetch::unused(Some(status), false).unwrap();
    assert_eq!(
        line,
        "KUREHA_MAIL_STATUS は使いません。メールフォルダ（KUREHA_MAIL_DIR）が設定されていないためです"
    );
    assert_eq!(mail_fetch::unused(Some(status), true), None);
    assert_eq!(mail_fetch::unused(None, false), None);
}

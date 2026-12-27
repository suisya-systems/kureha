//! kureha#281: the approval page shows each character the DM counts as hidden (kureha#274) as a
//! mark with its code, and no act approves a draft that holds one unseen. A joiner or a variant
//! selector is approved from a form that showed the mark; any other is approved nowhere. All mail
//! here is made up.

use jiff::Timestamp;
use kureha::bot::approval::{self, Tokens};
use kureha::bot::page::Response;
use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 7;
const HOST: &str = "127.0.0.1:4000";
const ANN: &str = "ann@example.com";
const HIDDEN: &str = "見えない文字";
const NOT_APPROVED: &str = "承認しませんでした";

/// Bodies whose hidden characters the page may let stay: a joiner, a variant selector.
const MAY_STAY: [(&str, &str); 4] = [
    ("می\u{200c}خواهم", "میU+200Cخواهم"),
    ("क्\u{200d}ष です", "क्U+200Dष です"),
    ("葛\u{e0100}城 様", "葛U+E0100城 様"),
    ("❤\u{fe0e} です", "❤U+FE0E です"),
];
/// Bodies with a character that is approved nowhere, and its code.
const BARRED: [(&str, &str, &str); 10] = [
    ("まず\u{202e}次に", "まずU+202E次に", "U+202E"),
    ("まず\u{200b}次に", "まずU+200B次に", "U+200B"),
    ("まず\u{7}次に", "まずU+0007次に", "U+0007"),
    ("まず\u{e0041}次に", "まずU+E0041次に", "U+E0041"),
    ("まず\u{2067}次に", "まずU+2067次に", "U+2067"),
    // kureha#426.
    ("まず\u{1107f}次に", "まずU+1107F次に", "U+1107F"),
    ("まず\u{13430}次に", "まずU+13430次に", "U+13430"),
    ("まず\u{13440}次に", "まずU+13440次に", "U+13440"),
    ("まず\u{16fe4}次に", "まずU+16FE4次に", "U+16FE4"),
    ("まず\u{1d159}次に", "まずU+1D159次に", "U+1D159"),
];

fn now() -> Timestamp {
    "2026-12-20T09:00:00Z".parse().unwrap()
}

struct Record {
    path: PathBuf,
    draft: i64,
}

impl Record {
    /// A record with one mail of `subject`, its open matter and a draft `body` to `to`.
    fn new(name: &str, subject: &str, to: &str, body: &str) -> Record {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("hidden-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kureha.db");
        let c = store::open(&path).unwrap();
        c.execute(
            "INSERT INTO source_observation
                 (account, source, source_ref, version, body, detail, observed_at)
             VALUES (1, 'mail', '<m1@example.com>', 'v1', 'Can we meet?', ?1, ?2)",
            params![detail(subject), now().to_string()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO matter (account, kind, summary, state, written_by, created_at,
                                 source_observation_id)
             VALUES (1, 'needs_reply', 'reply to ann', 'open', 'ai', ?1, ?2)",
            params![now().to_string(), c.last_insert_rowid()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
             VALUES (1, ?1, ?2, ?3, 'v1', ?4)",
            params![
                c.last_insert_rowid(),
                body,
                json!([to]).to_string(),
                now().to_string()
            ],
        )
        .unwrap();
        let draft = c.last_insert_rowid();
        Record { path, draft }
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.path).unwrap()
    }

    /// The approved bodies.
    fn approved(&self) -> Vec<String> {
        let c = self.conn();
        let mut s = c.prepare("SELECT body FROM approval ORDER BY id").unwrap();
        let rows = s.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    fn page(&self, tokens: &Tokens) -> String {
        let request = format!(
            "GET /?t={} HTTP/1.1\r\nHost: {HOST}\r\n\r\n",
            tokens.issue()
        );
        let r = approval::respond(&self.path, tokens, true, &request, now());
        assert_eq!(r.status, 200, "{}", r.body);
        r.body
    }

    fn post(&self, tokens: &Tokens, fields: &[(String, String)]) -> Response {
        let form: Vec<String> = fields
            .iter()
            .map(|(k, v)| format!("{k}={}", encode(v)))
            .collect();
        let form = form.join("&");
        let request = format!(
            "POST /approve HTTP/1.1\r\nHost: {HOST}\r\nOrigin: http://{HOST}\r\n\
             Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{form}",
            form.len()
        );
        approval::respond(&self.path, tokens, true, &request, now())
    }

    /// Requires that `r` approved nothing and says that hidden characters are why.
    fn refused(&self, r: &Response) {
        assert_eq!(r.status, 409, "{}", r.body);
        let said = lead(&r.body);
        assert!(said.contains(HIDDEN), "{said}");
        assert_eq!(self.approved(), Vec::<String>::new());
    }
}

fn detail(subject: &str) -> String {
    json!({
        "thread": "t1", "from": ANN, "subject": subject, "date": "2026-12-20T09:00:00Z"
    })
    .to_string()
}

/// As a browser submits a value, its line breaks as CRLF.
fn encode(value: &str) -> String {
    let mut out = String::new();
    for b in value.replace('\n', "\r\n").bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn marker(kind: &str) -> String {
    format!("data-kind=\"{kind}\"")
}

/// Every hidden field of the form of `kind`, as a browser posts them.
fn fields(page: &str, kind: &str) -> Vec<(String, String)> {
    let form = page.split_once(&marker(kind)).expect("the form").1;
    let form = form.split_once("</form>").unwrap().0;
    let value = |input: &str, name: &str| {
        let rest = input.split_once(&format!("{name}=\"")).unwrap().1;
        rest.split('"').next().unwrap().to_string()
    };
    form.split("<input ")
        .skip(1)
        .map(|input| (value(input, "name"), value(input, "value")))
        .collect()
}

/// The fields a form of before kureha#281 had.
fn older(fields: Vec<(String, String)>) -> Vec<(String, String)> {
    let all = fields.into_iter();
    all.filter(|(k, _)| k == "id" || k == "n").collect()
}

fn with_body(mut fields: Vec<(String, String)>, body: &str) -> Vec<(String, String)> {
    fields.push(("body".into(), body.into()));
    fields
}

/// What is read on the page outside the text fields.
fn read(page: &str) -> String {
    let mut out = String::new();
    for (i, part) in page.split("<textarea").enumerate() {
        let part = match i {
            0 => part,
            _ => part.split_once("</textarea>").unwrap().1,
        };
        for piece in part.split('<') {
            out.push_str(piece.split_once('>').map_or(piece, |(_, text)| text));
        }
    }
    out
}

/// What the first text field of the page holds, as a browser has it.
fn field(page: &str) -> String {
    let area = page.split_once("<textarea").expect("a text field").1;
    let area = area.split_once('>').unwrap().1;
    let area = area.split_once("</textarea>").unwrap().0;
    area.strip_prefix('\n').unwrap_or(area).to_string()
}

/// The first line of the page's answer to a form.
fn lead(page: &str) -> String {
    let body = page.split_once("</h1>").unwrap().1;
    read(body.split_once("</p>").unwrap().0)
}

// ---- a stand-in Discord

#[derive(Default)]
struct StandIn {
    answers: Mutex<Vec<String>>,
    states: Mutex<Vec<String>>,
    sent: Mutex<Vec<Outgoing>>,
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push(msg);
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.answers.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.answers.lock().unwrap().push(msg.text);
        Ok(())
    }
    /// Keeps the frame's first line, its state, and the plain words.
    async fn answer_deferred(&self, _: &InteractionRef, msg: Laid) -> Result<(), LaidError> {
        let frame = &msg.components[0]["components"][0]["content"];
        let state = frame.as_str().unwrap().lines().next().unwrap();
        self.states.lock().unwrap().push(state.to_string());
        self.answers.lock().unwrap().push(msg.plain.text);
        Ok(())
    }
}

struct NoModel;
impl Model for NoModel {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        panic!("an approval asks no model");
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

fn bot(path: &Path) -> (Bot<StandIn, NoModel>, Arc<StandIn>) {
    let discord = Arc::new(StandIn::default());
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), NoModel, Arc::new(Quiet), events);
    (bot, discord)
}

/// The approve button of a DM that Discord took before kureha#274: what it showed is recorded, and
/// is still the draft.
fn older_button(record: &Record) -> Incoming {
    let c = record.conn();
    c.execute(
        "INSERT INTO approval_shown (account, draft_id, kind, body, recipients, source_version, at)
         SELECT account, id, 'offered', body, recipients, source_version, written_at FROM draft",
        [],
    )
    .unwrap();
    let shown = json!({ "shown": c.last_insert_rowid() }).to_string();
    store::append(
        &c,
        now(),
        "approval_offered",
        &record.draft.to_string(),
        &shown,
    )
    .unwrap();
    let event = c.last_insert_rowid();
    Incoming::Button {
        author: PERSON,
        guild: None,
        channel: 1000 + PERSON,
        interaction: InteractionRef {
            id: 77,
            token: "tok".into(),
        },
        custom_id: format!("kureha:approve:{}:{event}", record.draft),
    }
}

/// Presses the button of an older DM. Returns the answer.
async fn press_older(record: &Record) -> String {
    let (bot, discord) = bot(&record.path);
    bot.handle(older_button(record)).await.unwrap();
    let answers = discord.answers.lock().unwrap().clone();
    assert_eq!(answers.len(), 1, "{answers:?}");
    answers[0].clone()
}

// ---- an older DM's button

#[tokio::test]
async fn a_button_of_an_older_dm_approves_no_draft_with_a_hidden_character() {
    let bodies = MAY_STAY.iter().map(|(body, _)| *body);
    let bodies = bodies.chain(BARRED.iter().map(|(body, ..)| *body));
    let mut cases: Vec<(&str, &str, &str)> = bodies.map(|b| ("春", ANN, b)).collect();
    cases.push(("春\u{200d}の旅", ANN, "伺います。"));
    cases.push(("春", "ann@example.com\u{202e}", "伺います。"));
    for (i, (subject, to, body)) in cases.into_iter().enumerate() {
        let record = Record::new(&format!("button-{i}"), subject, to, body);
        let answer = press_older(&record).await;
        assert_eq!(record.approved(), Vec::<String>::new(), "{body:?}");
        assert!(answer.contains(HIDDEN), "{answer}");
        assert!(answer.contains(NOT_APPROVED), "{answer}");
    }
    // A draft with none is still approved by it.
    let clean = "伺います。 👨\u{200d}👩\u{200d}👧";
    let record = Record::new("button-clean", "春", ANN, clean);
    press_older(&record).await;
    assert_eq!(record.approved(), [clean]);
}

#[tokio::test]
async fn the_dm_of_a_draft_with_a_hidden_character_leads_to_the_page() {
    let record = Record::new("dm", "春", ANN, "葛\u{e0100}城 様");
    let (bot, discord) = bot(&record.path);
    assert!(approval::offer(&bot, record.draft).await.unwrap());
    let start = std::time::Instant::now();
    while discord.sent.lock().unwrap().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(10), "no DM");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let dm = discord.sent.lock().unwrap()[0].clone();
    assert!(dm.text.contains(HIDDEN), "{}", dm.text);
    assert!(!dm.text.contains("見分けられません"), "{}", dm.text);
}

#[tokio::test]
async fn a_press_taken_before_says_whether_the_draft_is_still_approved() {
    let record = Record::new("again", "春", ANN, "伺います。");
    let press = older_button(&record);
    let (bot, discord) = bot(&record.path);
    let states = || std::mem::take(&mut *discord.states.lock().unwrap());
    bot.handle(press.clone()).await.unwrap();
    bot.handle(press.clone()).await.unwrap();
    assert_eq!(states(), ["-# 🟢 承認済み", "-# 🟢 承認済み"]);
    record
        .conn()
        .execute("UPDATE approval SET revoked_at = ?1", [now().to_string()])
        .unwrap();
    bot.handle(press).await.unwrap();
    assert_eq!(states(), ["-# 🟠 承認していません"]);
    assert_eq!(record.approved().len(), 1);
}

// ---- a form drawn before this change

#[test]
fn an_older_form_approves_no_draft_with_a_hidden_character() {
    for (i, (body, _)) in MAY_STAY.into_iter().enumerate() {
        let record = Record::new(&format!("older-{i}"), "春", ANN, body);
        let tokens = Tokens::new();
        let page = record.page(&tokens);
        record.refused(&record.post(&tokens, &older(fields(&page, "as-is"))));
        let edit = older(fields(&page, "edit"));
        record.refused(&record.post(&tokens, &with_body(edit, &format!("{body}!"))));
    }
    for (i, (body, ..)) in BARRED.into_iter().enumerate() {
        let record = Record::new(&format!("older-barred-{i}"), "春", ANN, body);
        let tokens = Tokens::new();
        let edit = older(fields(&record.page(&tokens), "edit"));
        record.refused(&record.post(&tokens, &with_body(edit, body)));
    }
    let record = Record::new("older-subject", "春\u{200d}の旅", ANN, "伺います。");
    let tokens = Tokens::new();
    let as_is = older(fields(&record.page(&tokens), "as-is"));
    record.refused(&record.post(&tokens, &as_is));
}

// ---- the page as it is

#[test]
fn a_joiner_or_a_variant_selector_is_marked_and_approved_as_it_is() {
    for (i, (text, drawn)) in MAY_STAY.into_iter().enumerate() {
        let to = format!("{text} <{ANN}>");
        let record = Record::new(&format!("stay-{i}"), text, &to, text);
        let tokens = Tokens::new();
        let page = record.page(&tokens);
        let seen = read(&page);
        // The subject, the recipients and the body.
        assert_eq!(seen.matches(drawn).count(), 3, "{seen}");
        assert!(!seen.contains(text), "{seen}");
        let r = record.post(&tokens, &fields(&page, "as-is"));
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(record.approved(), [text]);
    }
}

#[test]
fn any_other_hidden_character_is_marked_and_not_approved_as_it_is() {
    for (i, (body, drawn, code)) in BARRED.into_iter().enumerate() {
        let record = Record::new(&format!("barred-{i}"), "春", ANN, body);
        let page = record.page(&Tokens::new());
        let seen = read(&page);
        assert!(seen.contains(drawn), "{seen}");
        assert!(!seen.contains(body), "{seen}");
        assert!(!page.contains(&marker("as-is")), "{page}");
        // Beside the mark, the reason names it.
        assert!(seen.matches(code).count() > 1, "{seen}");
        assert!(seen.contains("このままでは承認できません"), "{seen}");
    }
}

#[test]
fn a_draft_that_hides_nothing_has_no_mark() {
    let body = "伺います。\n\t👨\u{200d}👩\u{200d}👧 ❤\u{fe0f} U+200D";
    let record = Record::new("none", "春", ANN, body);
    let tokens = Tokens::new();
    let page = record.page(&tokens);
    assert!(read(&page).contains(body) && !page.contains("<mark"));
    let as_is = fields(&page, "as-is");
    // Its form says that it is one which shows the marks there are.
    assert!(as_is.len() > older(as_is.clone()).len(), "{as_is:?}");
    assert_eq!(record.post(&tokens, &as_is).status, 200, "{page}");
    assert_eq!(record.approved(), [body]);
}

// ---- edited

#[test]
fn an_edited_body_is_approved_only_without_the_other_kind() {
    for (i, (body, _, code)) in BARRED.into_iter().enumerate() {
        let record = Record::new(&format!("edited-{i}"), "春", ANN, body);
        let tokens = Tokens::new();
        let edit = fields(&record.page(&tokens), "edit");
        let r = record.post(&tokens, &with_body(edit, &format!("{body}!")));
        record.refused(&r);
        assert!(lead(&r.body).contains(code), "{}", lead(&r.body));
        // The person's own text is still in the field, and its marks beside it.
        assert_eq!(field(&r.body), format!("{body}!"));
        let marked = format!("まず{code}次に!");
        assert!(read(&r.body).contains(&marked), "{}", read(&r.body));
        // Without the character it is approved.
        let edit = fields(&r.body, "edit");
        let r = record.post(&tokens, &with_body(edit, "まず次に!"));
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(record.approved(), ["まず次に!"]);
    }
}

#[test]
fn an_edited_body_with_a_joiner_is_approved_once_its_marks_were_shown() {
    // Half of a joined emoji is deleted: the joiner that is left was marked nowhere.
    let family = "👨\u{200d}👩\u{200d}👧 で伺います。";
    let record = Record::new("look-again", "春", ANN, family);
    let tokens = Tokens::new();
    let page = record.page(&tokens);
    assert!(!page.contains("<mark"), "{page}");
    let half = "👨\u{200d} で伺います。\nでは。";
    let r = record.post(&tokens, &with_body(fields(&page, "edit"), half));
    record.refused(&r);
    assert!(lead(&r.body).contains("U+200D"), "{}", lead(&r.body));
    assert_eq!(field(&r.body), half);
    let seen = read(&r.body);
    assert!(seen.contains("👨U+200D で伺います。\nでは。"), "{seen}");

    // A further edit is a text whose marks were not shown.
    let further = "葛\u{e0100}城 様 👨\u{200d} で伺います。";
    let r = record.post(&tokens, &with_body(fields(&r.body, "edit"), further));
    record.refused(&r);
    assert_eq!(field(&r.body), further);
    let seen = read(&r.body);
    assert!(
        seen.contains("葛U+E0100城 様 👨U+200D で伺います。"),
        "{seen}"
    );

    // Left as it is, it is approved, and the page goes on showing its marks.
    let r = record.post(&tokens, &with_body(fields(&r.body, "edit"), further));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(record.approved(), [further]);
    let seen = read(&r.body);
    assert!(seen.contains("葛U+E0100城 様"), "{seen}");
    assert_eq!(field(&r.body), further);
}

#[test]
fn an_edited_body_of_hidden_characters_alone_is_not_approved() {
    // Joiners and selectors alone are an empty body, however often it is sent.
    let record = Record::new("edited-joiners", "春", ANN, "伺います。");
    let tokens = Tokens::new();
    let mut page = record.page(&tokens);
    for _ in 0..2 {
        let edit = with_body(fields(&page, "edit"), " \u{200d}\n\u{e0100}");
        let r = record.post(&tokens, &edit);
        assert_eq!(r.status, 400, "{}", r.body);
        assert_eq!(record.approved(), Vec::<String>::new());
        page = r.body;
    }
    let record = Record::new("edited-blank", "春", ANN, "伺います。");
    let tokens = Tokens::new();
    let edit = fields(&record.page(&tokens), "edit");
    let r = record.post(&tokens, &with_body(edit, "\u{2028}"));
    record.refused(&r);
    assert!(lead(&r.body).contains("U+2028"), "{}", lead(&r.body));
    let edit = fields(&r.body, "edit");
    assert_eq!(record.post(&tokens, &with_body(edit, " \n")).status, 400);
    assert_eq!(record.approved(), Vec::<String>::new());
}

#[test]
fn a_lone_carriage_return_goes_out_as_the_line_break_the_person_saw() {
    let record = Record::new("lone-cr", "春", ANN, "一行目\r二行目");
    let tokens = Tokens::new();
    let page = record.page(&tokens);
    assert!(read(&page).contains("一行目U+000D二行目"), "{page}");
    assert!(!page.contains(&marker("as-is")), "{page}");
    // A browser holds it as a line break, and posts it as one.
    let edit = with_body(fields(&page, "edit"), "一行目\n二行目");
    assert_eq!(record.post(&tokens, &edit).status, 200);
    assert_eq!(record.approved(), ["一行目\n二行目"]);
}

// ---- where the page can change nothing

#[test]
fn a_subject_or_recipient_with_the_other_kind_leaves_no_approval() {
    let cases = [
        ("subject", "春\u{202e}の旅", ANN, "春U+202Eの旅"),
        (
            "to",
            "春",
            "ann@example.com\u{202e}",
            "ann@example.comU+202E",
        ),
    ];
    for (name, subject, to, drawn) in cases {
        let record = Record::new(&format!("fixed-{name}"), subject, to, "伺います。");
        let page = record.page(&Tokens::new());
        let seen = read(&page);
        assert!(seen.contains(drawn), "{seen}");
        assert!(!page.contains("<form"), "{page}");
        assert!(seen.contains("伺います。"), "{seen}");
        assert!(seen.contains("この画面では直せない"), "{seen}");
    }
}

#[test]
fn a_subject_filled_after_the_page_was_drawn_is_not_approved_unseen() {
    // A mail read again gets a missing subject under the same version (`mail.rs`).
    for (i, later) in ["春\u{202e}の旅", "春\u{200d}の旅"].into_iter().enumerate() {
        let record = Record::new(&format!("later-{i}"), "", ANN, "伺います。");
        let fill = "UPDATE source_observation SET detail = json_set(detail, '$.subject', ?1)";
        let c = record.conn();
        c.execute(fill, [None::<String>]).unwrap();
        let tokens = Tokens::new();
        let page = record.page(&tokens);
        c.execute(fill, [later]).unwrap();
        record.refused(&record.post(&tokens, &fields(&page, "as-is")));
        let edit = with_body(fields(&page, "edit"), "伺います！");
        let r = record.post(&tokens, &edit);
        record.refused(&r);
        // What the person wrote is still there, in a field or, where no form is left, to be read.
        let kept = match r.body.contains("<textarea") {
            true => field(&r.body),
            false => read(&r.body),
        };
        assert!(kept.contains("伺います！"), "{kept}");
    }
}

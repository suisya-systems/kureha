//! kureha#144: a mail body is decoded before it is handed to a model, and only text parts are
//! handed.
//!
//! Each sample below is a whole message as the mail connector stores it (headers, blank line,
//! body). They are written for these tests, not taken from anyone's mail. The needs-reply pass
//! (kureha#139) and the draft executor (kureha#100) both hand the decoded text: MIME parts split,
//! quoted-printable and base64 undone, the part's charset turned into text. An attachment or a
//! part that is not text is never handed, nor its name; a part that cannot be decoded is a fixed
//! marker, never its bytes; a newest message with nothing decodable is not asked about. The
//! length cut applies to the decoded text.

use jiff::Timestamp;
use kureha::bot::draft::{self, Provider};
use kureha::bot::needs_reply::{self, Report, Settings};
use kureha::bot::{Children, Model, ModelError};
use kureha::store::EventLog;
use rusqlite::{Connection, params};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const ME: &str = "me@example.com";
const BOB: &str = "bob@example.com";
const ATTACHMENT: &str = "[attachment left out]";
const UNDECODABLE: &str = "[undecodable part left out]";
const YES: &str = r#"{"needs_reply": true}"#;

fn now() -> Timestamp {
    "2026-12-20T09:00:00Z".parse().unwrap()
}

fn log(name: &str) -> EventLog {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("mail-body-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    EventLog::open(&d.join("kureha.db")).unwrap()
}

fn settings() -> Settings {
    Settings {
        self_addrs: vec![ME.to_string()],
        model: Some("m1".to_string()),
    }
}

fn block_on<F: Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

/// A whole message from Bob as the connector stores it: the given MIME headers, then the body.
fn message(mime: &str, body: &str) -> String {
    format!("From: {BOB}\nTo: {ME}\nSubject: Plans\nMIME-Version: 1.0\n{mime}\n\n{body}")
}

/// One mail row from Bob in `thread`, its headers in `detail`.
fn put(c: &Connection, source_ref: &str, thread: &str, date: &str, raw: &str) -> i64 {
    let detail =
        serde_json::json!({ "thread": thread, "from": BOB, "date": date, "subject": "Plans" });
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, ?2, ?3, ?4, ?5)",
        params![
            source_ref,
            format!("v-{source_ref}"),
            raw,
            detail.to_string(),
            date
        ],
    )
    .unwrap();
    c.last_insert_rowid()
}

/// One needs-reply pass; the model answers `YES` and keeps the prompts.
fn pass(log: &EventLog) -> (Report, Vec<String>) {
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let kept = prompts.clone();
    let report = block_on(needs_reply::judge_new_mail(
        log,
        &settings(),
        now(),
        move |p| {
            kept.lock().unwrap().push(p);
            std::future::ready(Ok::<_, ModelError>(YES.to_string()))
        },
    ))
    .unwrap();
    let asked = prompts.lock().unwrap().clone();
    (report, asked)
}

/// The `"text"` of each message of a needs-reply prompt, oldest first.
fn texts(prompt: &str) -> Vec<String> {
    let start = prompt.rfind("\n[").expect("the thread is a JSON array") + 1;
    serde_json::from_str::<Vec<serde_json::Value>>(prompt[start..].trim())
        .unwrap()
        .into_iter()
        .map(|m| m["text"].as_str().unwrap().to_string())
        .collect()
}

/// The one text handed for a thread of one message from Bob holding `raw`, and the prompt.
fn hand_one(name: &str, raw: &str) -> (String, String) {
    let log = log(name);
    log.with_conn(|c| put(c, "r1", "t1", "2026-12-19T09:00:00Z", raw));
    let (report, prompts) = pass(&log);
    assert_eq!(report.asked, 1, "{name}");
    assert_eq!(prompts.len(), 1, "{name}");
    let texts = texts(&prompts[0]);
    assert_eq!(texts.len(), 1, "{name}");
    (texts[0].clone(), prompts[0].clone())
}

fn handed_ids(log: &EventLog) -> Vec<i64> {
    log.with_conn(|c| {
        let mut s = c
            .prepare("SELECT source_id FROM handover ORDER BY id")
            .unwrap();
        s.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    })
}

/// (ref, detail) of every `needs_reply_judged` event.
fn judged(log: &EventLog) -> Vec<(String, String)> {
    log.with_conn(|c| {
        let mut s = c
            .prepare("SELECT \"ref\", detail FROM event WHERE kind = ?1 ORDER BY id")
            .unwrap();
        s.query_map([needs_reply::JUDGED], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    })
}

fn matter_count(log: &EventLog) -> i64 {
    log.with_conn(|c| {
        c.query_row("SELECT count(*) FROM matter", [], |r| r.get(0))
            .unwrap()
    })
}

const MULTIPART_WITH_ATTACHMENTS: &str = "This is a multi-part message in MIME format.
--b1
Content-Type: text/plain; charset=utf-8
Content-Transfer-Encoding: 7bit

Please check the attached report and reply by Friday.
--b1
Content-Type: application/pdf; name=\"report-q4.pdf\"
Content-Transfer-Encoding: base64
Content-Disposition: attachment; filename=\"report-q4.pdf\"

JVBERi0xLjQgc2VjcmV0LXBkZi1ieXRlcw==
--b1
Content-Type: text/plain; charset=utf-8
Content-Disposition: attachment; filename=\"notes.txt\"

ATTACHED-NOTES-TEXT
--b1
Content-Type: text/plain; charset=utf-8
Content-Disposition: inline; filename*0*=utf-8''long-name-; filename*1*=part-two.txt

CONTINUED-NAME-TEXT
--b1--
epilogue-text
";

#[test]
fn multipart_with_an_attachment_hands_only_its_text() {
    let raw = message(
        "Content-Type: multipart/mixed; boundary=\"b1\"",
        MULTIPART_WITH_ATTACHMENTS,
    );
    let (text, prompt) = hand_one("multipart", &raw);
    assert_eq!(
        text,
        format!(
            "Please check the attached report and reply by Friday.\n\n\
             {ATTACHMENT}\n\n{ATTACHMENT}\n\n{ATTACHMENT}"
        )
    );
    for absent in [
        "JVBERi0",
        "secret-pdf",
        "report-q4",
        "application/pdf",
        "notes.txt",
        "ATTACHED-NOTES-TEXT",
        "CONTINUED-NAME-TEXT",
        "long-name",
        "part-two",
        "multi-part message",
        "epilogue-text",
        "--b1",
        "Content-",
    ] {
        assert!(!prompt.contains(absent), "{absent} was handed: {prompt}");
    }
}

#[test]
fn quoted_printable_is_decoded() {
    let body = "=E3=81=8A=E8=BF=94=E4=BA=8B=E3=82=92=E3=81=8A=E5=BE=85=E3=81=A1=E3=81=97=E3=
=81=A6=E3=81=84=E3=81=BE=E3=81=99=E3=80=82=E6=9D=A5=E9=80=B1=E3=81=AE=E6=89=
=93=E3=81=A1=E5=90=88=E3=82=8F=E3=81=9B=E3=81=AE=E4=BB=B6=E3=80=81=E3=81=94=
=E9=83=BD=E5=90=88=E3=81=AF=E3=81=84=E3=81=8B=E3=81=8C=E3=81=A7=E3=81=97=E3=
=82=87=E3=81=86=E3=81=8B=E3=80=82
See you =
soon.
";
    let raw = message(
        "Content-Type: text/plain; charset=UTF-8\nContent-Transfer-Encoding: quoted-printable",
        body,
    );
    let (text, prompt) = hand_one("qp", &raw);
    assert_eq!(
        text,
        "お返事をお待ちしています。来週の打ち合わせの件、ご都合はいかがでしょうか。\nSee you soon."
    );
    assert!(!prompt.contains("=E3"), "{prompt}");
}

#[test]
fn base64_text_is_decoded() {
    let raw = message(
        "Content-Type: text/plain; charset=\"utf-8\"\nContent-Transfer-Encoding: base64",
        "6YeR5puc5pel44Gn44KI44KN44GX44GE44Gn\n44GZ44GL77yfCueUsOS4rQ==\n",
    );
    let (text, prompt) = hand_one("base64", &raw);
    assert_eq!(text, "金曜日でよろしいですか？\n田中");
    assert!(!prompt.contains("6YeR5puc"), "{prompt}");
}

#[test]
fn iso_2022_jp_is_decoded() {
    let raw = message(
        "Content-Type: text/plain; charset=ISO-2022-JP\nContent-Transfer-Encoding: 7bit",
        "\x1b$B2q5D$NF|Dx$r65$($F$/$@$5$$!#\x1b(B\nBob\n",
    );
    let (text, prompt) = hand_one("iso-2022-jp", &raw);
    assert_eq!(text, "会議の日程を教えてください。\nBob");
    assert!(!prompt.contains("2q5D"), "{prompt}");
}

#[test]
fn shift_jis_and_euc_jp_are_decoded() {
    let log = log("sjis-eucjp");
    let sjis = message(
        "Content-Type: text/plain; charset=Shift_JIS\nContent-Transfer-Encoding: base64",
        "ie+LY4LMk/qS9oLwi7OCpoLEgq2CvoKzgqKBQg==\n",
    );
    let euc = message(
        "Content-Type: text/plain; charset=euc-jp\nContent-Transfer-Encoding: quoted-printable",
        "=B2=F1=B5=C4=A4=CE=C6=FC=C4=F8=A4=F2=B6=B5=A4=A8=A4=C6=A4=AF=A4=C0=A4=B5=A4=\n\
         =A4=A1=A3\n",
    );
    log.with_conn(|c| {
        put(c, "r1", "t1", "2026-12-18T09:00:00Z", &sjis);
        put(c, "r2", "t1", "2026-12-19T09:00:00Z", &euc);
    });
    let (_, prompts) = pass(&log);
    assert_eq!(prompts.len(), 1);
    assert_eq!(
        texts(&prompts[0]),
        vec![
            "会議の日程を教えてください。".to_string(),
            "会議の日程を教えてください。".to_string(),
        ]
    );
}

#[test]
fn html_only_is_reduced_and_an_alternative_prefers_plain() {
    let html = message(
        "Content-Type: text/html; charset=utf-8",
        "<html><head><title>HEAD-TITLE</title><style>p { color: red; }</style></head>\
         <body><p>Hello&nbsp;Ann,</p><p>Can you   confirm &amp; reply?<br>Thanks</p>\
         <script>var hidden = 1;</script><!-- a comment --></body></html>\n",
    );
    let (text, prompt) = hand_one("html", &html);
    assert_eq!(text, "Hello Ann,\nCan you confirm & reply?\nThanks");
    for absent in ["HEAD-TITLE", "color", "hidden", "a comment", "<p>", "&amp;"] {
        assert!(!prompt.contains(absent), "{absent} was handed: {prompt}");
    }

    let alternative = message(
        "Content-Type: multipart/alternative; boundary=alt",
        "--alt
Content-Type: text/plain; charset=utf-8

PLAIN-VERSION
--alt
Content-Type: text/html; charset=utf-8

<p>HTML-VERSION</p>
--alt--
",
    );
    let (text, prompt) = hand_one("alternative", &alternative);
    assert_eq!(text, "PLAIN-VERSION");
    assert!(!prompt.contains("HTML-VERSION"), "{prompt}");

    // A plain alternative that cannot be decoded does not hide a readable html one.
    let log = log("alternative-unreadable-plain");
    let raw = message(
        "Content-Type: multipart/alternative; boundary=alt",
        "--alt
Content-Type: text/plain; charset=x-unknown-charset

UNREADABLE-PLAIN
--alt
Content-Type: text/html; charset=utf-8

<p>Readable html</p>
--alt--
",
    );
    let row = log.with_conn(|c| put(c, "r1", "t1", "2026-12-19T09:00:00Z", &raw));
    let (report, prompts) = pass(&log);
    assert_eq!(report.asked, 1);
    assert_eq!(texts(&prompts[0]), vec!["Readable html".to_string()]);
    assert!(!prompts[0].contains("UNREADABLE-PLAIN"), "{}", prompts[0]);
    assert_eq!(handed_ids(&log), vec![row]);
    let judged = judged(&log);
    assert_eq!(judged.len(), 1);
    assert!(judged[0].1.contains("outcome=yes"), "{judged:?}");
}

#[test]
fn an_undecodable_part_is_a_marker() {
    let log = log("undecodable-part");
    let older = message(
        "Content-Type: multipart/mixed; boundary=\"m\"",
        "--m
Content-Type: text/plain; charset=x-unknown-charset

RAW-UNKNOWN-CHARSET
--m
Content-Type: text/plain; charset=utf-8
Content-Transfer-Encoding: base64

!!!not*base64!!!
--m
Content-Type: text/plain; charset=shift_jis
Content-Transfer-Encoding: 8bit

LOST-\u{fffd}\u{fffd}
--m
Content-Type: text/plain; charset=utf-8

Readable part.
--m--
",
    );
    let newer = message("Content-Type: text/plain; charset=us-ascii", "Any news?\n");
    let (a, b) = log.with_conn(|c| {
        (
            put(c, "r1", "t1", "2026-12-18T09:00:00Z", &older),
            put(c, "r2", "t1", "2026-12-19T09:00:00Z", &newer),
        )
    });
    let (report, prompts) = pass(&log);
    assert_eq!(report.asked, 1);
    assert_eq!(
        texts(&prompts[0]),
        vec![
            format!("{UNDECODABLE}\n\n{UNDECODABLE}\n\n{UNDECODABLE}\n\nReadable part."),
            "Any news?".to_string(),
        ]
    );
    for absent in ["RAW-UNKNOWN-CHARSET", "not*base64", "LOST-", "\u{fffd}"] {
        assert!(
            !prompts[0].contains(absent),
            "{absent} was handed: {}",
            prompts[0]
        );
    }
    assert_eq!(handed_ids(&log), vec![a, b]);
}

#[test]
fn a_newest_message_with_nothing_decodable_is_not_asked() {
    let log = log("nothing-decodable");
    let readable = message("Content-Type: text/plain", "Lunch on Friday?\n");
    let unreadable = message(
        "Content-Type: text/plain; charset=x-unknown-charset",
        "RAW-UNKNOWN-CHARSET\n",
    );
    let newest = log.with_conn(|c| {
        put(c, "r1", "t1", "2026-12-18T09:00:00Z", &readable);
        put(c, "r2", "t1", "2026-12-19T09:00:00Z", &unreadable)
    });
    let (report, prompts) = pass(&log);
    assert!(prompts.is_empty(), "{prompts:?}");
    assert_eq!(report.asked, 0);
    assert_eq!(report.matters, 0);
    assert!(handed_ids(&log).is_empty());
    assert_eq!(matter_count(&log), 0);
    assert_eq!(
        judged(&log),
        vec![(
            format!("mail-row@{newest}"),
            "thread=t1 outcome=undecodable handed=".to_string()
        )]
    );
    // Not asked again.
    let (report, prompts) = pass(&log);
    assert!(prompts.is_empty(), "{prompts:?}");
    assert_eq!(report.asked, 0);
    assert_eq!(judged(&log).len(), 1);
    assert!(handed_ids(&log).is_empty());
}

#[test]
fn the_cut_applies_to_the_decoded_text() {
    // "44GC" is the base64 of one "あ" (three bytes); 5000 of them, 19 to a line.
    let line = "44GC".repeat(19);
    let mut body = String::new();
    let mut left = 5000;
    while left > 0 {
        let n = left.min(19);
        body.push_str(&line[..n * 4]);
        body.push('\n');
        left -= n;
    }
    let raw = message(
        "Content-Type: text/plain; charset=utf-8\nContent-Transfer-Encoding: base64",
        &body,
    );
    let (text, _) = hand_one("cut", &raw);
    assert_eq!(needs_reply::TEXT_CHARS, 4000);
    assert_eq!(text, "あ".repeat(4000));
}

/// A model that answers with a fixed draft and keeps the prompts it was asked.
struct Scripted {
    prompts: Arc<Mutex<Vec<String>>>,
}

impl Model for Scripted {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.prompts.lock().unwrap().push(prompt);
        Ok(r#"{"body": "ok"}"#.to_string())
    }
}

#[tokio::test]
async fn the_draft_executor_hands_decoded_text() {
    let l = log("draft");
    let raw = message(
        "Content-Type: text/plain; charset=iso-2022-jp\nContent-Transfer-Encoding: base64",
        "GyRCJDQzTkcnJC8kQCQ1JCQbKEI=\n",
    );
    let m = l.with_conn(|c| {
        let row = put(c, "r1", "t1", "2026-12-19T09:00:00Z", &raw);
        c.execute(
            "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                                 created_at)
             VALUES (1, 'needs_reply', 'Plans', ?1, 'open', 'ai', '2026-12-20T00:00:00Z')",
            [row],
        )
        .unwrap();
        c.last_insert_rowid()
    });
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let model = Scripted {
        prompts: prompts.clone(),
    };
    let provider = Provider {
        name: "stand-in",
        model: Some("m1"),
    };
    draft::write(
        &l,
        &model,
        &Arc::new(Children::new()),
        1,
        m,
        provider,
        now(),
    )
    .await
    .unwrap();
    let prompt = prompts.lock().unwrap()[0].clone();
    let start = prompt.rfind("\n[").expect("the thread is a JSON array") + 1;
    let thread: Vec<serde_json::Value> = serde_json::from_str(prompt[start..].trim()).unwrap();
    assert_eq!(thread.len(), 1);
    assert_eq!(thread[0]["text"], "ご確認ください");
    for absent in ["GyRCJDQz", "Content-Type", "From:", "Subject:", BOB] {
        assert!(!prompt.contains(absent), "{absent} was handed: {prompt}");
    }
}

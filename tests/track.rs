//! kureha#106: the amount the person edited is the track record of each kind. The row is written
//! by the approval act and nothing else (no model output can write one), and `kureha week`
//! prints, per kind, how many were approved and the edit amount: counts only, no mail text.

use jiff::Timestamp;
use kureha::bot::approval::{self, Tokens};
use kureha::bot::draft::{self, Provider, Refused};
use kureha::bot::track;
use kureha::bot::{Children, Model, ModelError};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

const BODY: &str = "Thank you, Tuesday at 10 works for me.";
const SUBJECT: &str = "Quarterly lunch plans";
const PROVIDER: Provider = Provider {
    name: "stand-in",
    model: Some("m1"),
};

fn now() -> Timestamp {
    "2026-12-20T09:00:00Z".parse().unwrap()
}

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("track-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

/// One made-up mail, its matter; returns the matter id.
fn matter(path: &Path, source_ref: &str) -> i64 {
    let c = Connection::open(path).unwrap();
    let detail = serde_json::json!({
        "thread": format!("t-{source_ref}"), "from": "alice@example.com", "subject": SUBJECT,
        "date": "2026-12-19T09:00:00Z"
    })
    .to_string();
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, 'v1', 'Can we meet Tuesday?', ?2, ?3)",
        params![source_ref, detail, now().to_string()],
    )
    .unwrap();
    let row = c.last_insert_rowid();
    c.execute(
        "INSERT INTO matter (account, kind, summary, state, written_by, created_at,
                             source_observation_id)
         VALUES (1, 'needs_reply', 'reply to alice', 'open', 'ai', ?1, ?2)",
        params![now().to_string(), row],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn draft(path: &Path, matter: i64, body: &str) -> i64 {
    let c = Connection::open(path).unwrap();
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, ?2, '[\"alice@example.com\"]', 'v1', ?3)",
        params![matter, body, now().to_string()],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn track_rows(path: &Path) -> Vec<(i64, i64, i64, String, String)> {
    let c = Connection::open(path).unwrap();
    let mut s = c
        .prepare("SELECT draft_id, edited, edit_amount, stage, by FROM track_record ORDER BY id")
        .unwrap();
    s.query_map([], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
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

fn nonce(page: &str, id: i64, kind: &str) -> String {
    let marker = format!("data-kind=\"{kind}\" data-draft=\"{id}\"");
    let at = page.find(&marker).expect("the form");
    let rest = &page[at..];
    let n = rest.find("name=\"n\" value=\"").expect("a nonce") + "name=\"n\" value=\"".len();
    rest[n..].split('"').next().unwrap().to_string()
}

/// Approves draft `d` on the page, as it is (`edited` None) or with a body the person edited.
fn approve_on_page(path: &Path, d: i64, edited: Option<&str>) {
    let tokens = Tokens::new();
    let get = format!(
        "GET /?t={} HTTP/1.1\r\nHost: 127.0.0.1:4000\r\n\r\n",
        tokens.issue()
    );
    let page = approval::respond(path, &tokens, true, &get, now());
    assert_eq!(page.status, 200, "{}", page.body);
    let form = match edited {
        Some(b) => format!(
            "id={d}&n={}&body={}",
            nonce(&page.body, d, "edit"),
            encode(b)
        ),
        None => format!("id={d}&n={}", nonce(&page.body, d, "as-is")),
    };
    let request = format!(
        "POST /approve HTTP/1.1\r\nHost: 127.0.0.1:4000\r\nOrigin: http://127.0.0.1:4000\r\n\
         Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{form}",
        form.len()
    );
    let r = approval::respond(path, &tokens, true, &request, now());
    assert_eq!(r.status, 200, "{}", r.body);
}

// ---- the declared test ----

/// A model that answers with a fixed text.
struct Scripted(String);

impl Model for Scripted {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok(self.0.clone())
    }
}

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            rs_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[tokio::test]
async fn model_output_cannot_write_a_track_row() {
    let path = db("model");
    let m = matter(&path, "<m1@example.com>");
    let log = EventLog::open(&path).unwrap();

    // An executor's answer that carries a track row, an edit amount, a kind or an approval is
    // refused whole; one that is only a body stores a draft. Neither writes a track row.
    for answer in [
        r#"{"body": "hi", "track_record": {"kind": "k", "edit_amount": 0}}"#,
        r#"{"body": "hi", "edit_amount": 0}"#,
        r#"{"body": "hi", "edited": false}"#,
        r#"{"body": "hi", "approved": true}"#,
    ] {
        let model = Scripted(answer.to_string());
        let r = draft::write(
            &log,
            &model,
            &Arc::new(Children::new()),
            1,
            m,
            PROVIDER,
            now(),
        )
        .await;
        assert!(matches!(r, Err(Refused::Unreadable(_))), "{answer}: {r:?}");
    }
    let model = Scripted(serde_json::json!({ "body": BODY }).to_string());
    draft::write(
        &log,
        &model,
        &Arc::new(Children::new()),
        1,
        m,
        PROVIDER,
        now(),
    )
    .await
    .unwrap();
    assert!(track_rows(&path).is_empty());

    // The only code that writes the table is the track module, called from the approval act.
    let mut files = Vec::new();
    rs_files(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        let name = f.file_name().unwrap().to_str().unwrap();
        if name != "track.rs" {
            assert!(
                !text.to_lowercase().contains("into track_record"),
                "{f:?} writes the track record"
            );
        }
        if name != "approval.rs" && name != "track.rs" {
            assert!(!text.contains("track::record"), "{f:?} calls track::record");
        }
    }
}

// ---- the approval act writes the row ----

#[test]
fn an_approval_writes_a_row_with_the_amount_edited() {
    let path = db("rows");
    let m1 = matter(&path, "<m1@example.com>");
    let d1 = draft(&path, m1, BODY);
    let m2 = matter(&path, "<m2@example.com>");
    let d2 = draft(&path, m2, BODY);

    // As it is: an edited-0 row. With an edit: the characters changed.
    approve_on_page(&path, d1, None);
    let edited = "Thank you, Tuesday at 11 works for me.";
    approve_on_page(&path, d2, Some(edited));
    assert_eq!(track::edit_amount(BODY, edited), 1);
    assert_eq!(
        track_rows(&path),
        [
            (d1, 0, 0, "show_only".to_string(), "screen".to_string()),
            (d2, 1, 1, "show_only".to_string(), "screen".to_string()),
        ]
    );
}

#[test]
fn a_refused_approval_writes_no_row() {
    let path = db("refused");
    let m = matter(&path, "<m1@example.com>");
    let d = draft(&path, m, BODY);
    let tokens = Tokens::new();
    let get = format!(
        "GET /?t={} HTTP/1.1\r\nHost: 127.0.0.1:4000\r\n\r\n",
        tokens.issue()
    );
    let page = approval::respond(&path, &tokens, true, &get, now());
    // The body is emptied: refused, and no row.
    let form = format!("id={d}&n={}&body=", nonce(&page.body, d, "edit"));
    let request = format!(
        "POST /approve HTTP/1.1\r\nHost: 127.0.0.1:4000\r\nOrigin: http://127.0.0.1:4000\r\n\
         Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{form}",
        form.len()
    );
    let r = approval::respond(&path, &tokens, true, &request, now());
    assert_eq!(r.status, 400);
    assert!(track_rows(&path).is_empty());
}

// ---- kureha week ----

// `kureha week` only reads the DB and exits at once, so waiting for it with `output` is bounded.
#[allow(clippy::disallowed_methods)]
#[test]
fn week_prints_approved_and_edit_amount_per_kind_and_no_mail() {
    let path = db("week");
    for (i, edit) in [None, Some("Thank you, Tuesday at 11 works for me."), None]
        .into_iter()
        .enumerate()
    {
        let m = matter(&path, &format!("<w{i}@example.com>"));
        let d = draft(&path, m, BODY);
        approve_on_page(&path, d, edit);
    }
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
            .arg("week")
            .args(args)
            .args(["--until", "2026-12-21T00:00:00Z"])
            .env("KUREHA_DB", &path)
            .env("KUREHA_MODEL", "[\"false\"]")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let text = run(&[]);
    assert!(
        text.contains(
            "track\tMail/Reply/1/OriginalParty/no-attachment/no-link\t\
             approved=3\tedited=1\tedit_amount=1\n"
        ),
        "{text}"
    );
    let json: serde_json::Value = serde_json::from_str(&run(&["--json"])).unwrap();
    assert_eq!(
        json["track"],
        serde_json::json!([{
            "kind": "Mail/Reply/1/OriginalParty/no-attachment/no-link",
            "approved": 3, "edited": 1, "edit_amount": 1
        }])
    );
    // Counts and amounts only: nothing of the mail.
    for out in [text, json.to_string()] {
        for word in ["alice", "example.com", "Tuesday", "Quarterly", "Thank"] {
            assert!(!out.contains(word), "{word} in {out}");
        }
    }
}

#[test]
fn a_week_with_no_approval_prints_as_before() {
    let path = db("none");
    let conn = store::open(&path).unwrap();
    let w = kureha::week::compute(
        &store::events(&conn, None).unwrap(),
        "2026-12-21T00:00:00Z".parse().unwrap(),
    );
    assert!(track::per_kind(&conn, &w).unwrap().is_empty());
    assert_eq!(track::render(&[]), "");
}

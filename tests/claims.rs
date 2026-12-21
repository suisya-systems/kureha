//! kureha#177: the executor writes a claims table with its draft (claim, value, the mail the value
//! comes from), stored with the draft, and the gate refuses a draft whose claim is not in the mail
//! it names or whose body holds a numeral that no claim holds. The check comes into use through
//! the same admission as every other, on past drafts that have a claims table. All mail here is
//! made up.

use jiff::{SignedDuration, Timestamp};
use kureha::bot::draft::{self, Provider};
use kureha::bot::forget;
use kureha::bot::gate::{self, Dispatched, Submitted, dispatch_due, shown, submit};
use kureha::bot::sender::DryRunSender;
use kureha::bot::{Children, Model, ModelError};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

const ANN: &str = "ann@example.com";
const KIND: &str = "Mail/Reply/1/OriginalParty/no-attachment/no-link";
const CHECK: &str = "検査「数字の出どころ」";

/// `minutes` after the start of these tests' day.
fn at(minutes: i64) -> Timestamp {
    "2026-12-21T10:00:00Z".parse::<Timestamp>().unwrap() + SignedDuration::from_mins(minutes)
}

struct Scripted(String);

impl Model for Scripted {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok(self.0.clone())
    }
}

/// The record, and a second connection to it for the gate's calls.
struct Rig {
    log: EventLog,
    c: Connection,
    minute: i64,
}

fn rig(name: &str) -> Rig {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("claims-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    Rig {
        log: EventLog::open(&path).unwrap(),
        c: Connection::open(&path).unwrap(),
        minute: 0,
    }
}

fn claim(claim: &str, value: &str, message: &str) -> Value {
    json!({ "claim": claim, "value": value, "message": message })
}

impl Rig {
    fn count(&self, sql: &str) -> i64 {
        self.c.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// Mail `name` of thread `thread`, with text `text`; its row.
    fn mail(&self, name: &str, thread: &str, text: &str) -> i64 {
        let detail = json!({ "thread": thread, "from": ANN, "subject": "予定" });
        self.c
            .execute(
                "INSERT INTO source_observation
                     (account, source, source_ref, version, body, detail, observed_at)
                 VALUES (1, 'mail', ?1, 'v1', ?2, ?3, '2026-12-21T07:00:00Z')",
                params![
                    name,
                    format!("Content-Type: text/plain; charset=utf-8\n\n{text}\n"),
                    detail.to_string()
                ],
            )
            .unwrap();
        self.c.last_insert_rowid()
    }

    fn matter(&self, row: i64) -> i64 {
        self.c
            .execute(
                "INSERT INTO matter (account, kind, summary, source_observation_id, state,
                                     written_by, created_at)
                 VALUES (1, 'needs_reply', '予定', ?1, 'open', 'ai', '2026-12-21T08:00:00Z')",
                [row],
            )
            .unwrap();
        self.c.last_insert_rowid()
    }

    /// One executor run for `matter`, whose model answers `answer`.
    async fn write(&self, matter: i64, answer: Value) -> Result<i64, draft::Refused> {
        let provider = Provider {
            name: "stand-in",
            model: Some("m1"),
        };
        let model = Scripted(answer.to_string());
        let children = Arc::new(Children::new());
        draft::write(&self.log, &model, &children, 1, matter, provider, at(0)).await
    }

    /// A draft `body` with `claims`, answering the one mail `name` with text `text`.
    async fn draft(&self, name: &str, text: &str, body: &str, claims: Value) -> i64 {
        let matter = self.matter(self.mail(name, name, text));
        self.write(matter, json!({ "body": body, "claims": claims }))
            .await
            .expect("a draft with a claims table is stored")
    }

    /// The person's approval of `draft` with `body` (its own when `None`), bound the way
    /// `approval.rs` binds it.
    fn approve(&self, draft: i64, body: Option<&str>) -> i64 {
        let when = "2026-12-21T09:40:00Z";
        self.c
            .execute(
                "INSERT INTO approval (account, draft_id, body, recipients, source_version, by, at)
                 SELECT 1, id, coalesce(?2, body), recipients, source_version, 'screen', ?3
                 FROM draft WHERE id = ?1",
                params![draft, body, when],
            )
            .unwrap();
        let approval = self.c.last_insert_rowid();
        self.c
            .execute(
                "INSERT INTO approval_shown (account, draft_id, kind, body, recipients,
                                             source_version, at)
                 SELECT 1, id, 'bound', body, recipients, source_version, ?2
                 FROM draft WHERE id = ?1",
                params![draft, when],
            )
            .unwrap();
        store::append(
            &self.c,
            when.parse().unwrap(),
            "approval_bound",
            &approval.to_string(),
            &json!({ "shown": self.c.last_insert_rowid() }).to_string(),
        )
        .unwrap();
        assert!(kureha::bot::approval::live(&self.c, approval).unwrap());
        approval
    }

    /// Approves `draft` as it is and sends it: a real past draft.
    fn went(&mut self, draft: i64) {
        self.went_as(draft, None);
    }

    /// The same, with the person's edit `body`.
    fn went_as(&mut self, draft: i64, body: Option<&str>) {
        self.minute += 10;
        let approval = self.approve(draft, body);
        let Submitted::Queued { number, .. } = submit(&self.c, approval, at(self.minute)).unwrap()
        else {
            panic!("not queued");
        };
        shown(&self.c, number, at(self.minute)).unwrap();
        assert_eq!(
            dispatch_due(&self.c, &DryRunSender, at(self.minute + 5)).unwrap(),
            vec![Dispatched::Delivered(number)]
        );
    }

    /// A sent draft with a claimed number: the check is in use from here on.
    async fn past(&mut self) {
        let d = self
            .draft(
                "past",
                "3 名でいかがですか。",
                "3 名で伺います。",
                json!([claim("人数", "3 名", "past")]),
            )
            .await;
        self.went(d);
    }

    /// The warning the gate shows for `draft`, approved with `body`; `None` when it is queued.
    fn warning(&self, draft: i64, body: Option<&str>) -> Option<String> {
        let approval = self.approve(draft, body);
        match submit(&self.c, approval, at(100)).unwrap() {
            Submitted::Queued { .. } => None,
            Submitted::Warned(msg) => Some(msg.text),
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn a_numeral_not_in_the_claims_table_is_refused() {
    let mut r = rig("numeral");
    r.past().await;
    let text = "金額は 12,000 円、期日は 3 月 5 日です。";
    let table = json!([claim("金額", "12,000 円", "m1")]);

    // `3` and `5` are in the mail, and no claim says so.
    let d = r
        .draft(
            "m1",
            text,
            "１２０００円を 3 月 5 日に払います。",
            table.clone(),
        )
        .await;
    let warning = r.warning(d, None).expect("refused");
    assert!(warning.contains(CHECK), "{warning}");
    assert!(
        warning.contains("本文の「3」は、出どころの表にありません。"),
        "{warning}"
    );
    assert_eq!(
        r.count("SELECT count(*) FROM event WHERE kind = 'check_refused'"),
        1
    );

    // Every numeral claimed: it goes, whatever the width and the thousands' comma.
    let d = r
        .draft(
            "m2",
            text,
            "１２０００円を 3 月 5 日に払います。",
            json!([
                claim("金額", "12,000 円", "m2"),
                claim("期日", "3 月 5 日", "m2")
            ]),
        )
        .await;
    assert_eq!(r.warning(d, None), None);

    // No table at all: every numeral is refused, and a body with none goes.
    let d = r.draft("m3", text, "5 日に払います。", json!([])).await;
    assert!(r.warning(d, None).expect("refused").contains("「5」"));
    let d = r.draft("m4", text, "承知しました。", json!([])).await;
    assert_eq!(r.warning(d, None), None);

    // At a higher step the refusal is hard.
    r.c.execute(
        "INSERT INTO kind_stage (account, kind, stage, since) VALUES (1, ?1, 'delegated', ?2)",
        params![KIND, at(0).to_string()],
    )
    .unwrap();
    let d = r
        .draft("m5", text, "12000 円を 5 日に払います。", table)
        .await;
    let a = r.approve(d, None);
    let refused = submit(&r.c, a, at(100)).unwrap();
    assert!(
        matches!(refused, Submitted::Refused(gate::Refused::Check)),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_claim_whose_value_is_not_in_the_mail_it_names_is_refused() {
    let mut r = rig("source");
    r.past().await;
    r.mail("other", "t", "14 時からです。");
    let row = r.mail("own", "t", "12,000 円です。");
    let elsewhere = "は、出どころとされたメールにありません。";
    let unknown = "は、どのメールから取ったのか分かりません。";
    for (body, value, message, why) in [
        // In the other mail of the thread, not in the one named.
        ("14 時に伺います。", "14 時", "own", elsewhere),
        // Only a part of the mail's number.
        ("2,000 円です。", "2,000 円", "own", elsewhere),
        ("12 円です。", "12", "own", elsewhere),
        // Nothing.
        ("承知しました。", "", "own", elsewhere),
        // A mail the executor was not handed.
        ("3 名で伺います。", "3 名", "past", unknown),
        ("14 時に伺います。", "14 時", "nowhere", unknown),
    ] {
        let d = r
            .write(
                r.matter(row),
                json!({ "body": body, "claims": [claim("値", value, message)] }),
            )
            .await
            .unwrap();
        let warning = r.warning(d, None).expect("refused");
        assert!(warning.contains(CHECK), "{warning}");
        assert!(
            warning.contains(&format!("「値」の「{value}」{why}")),
            "{warning}"
        );
    }
    let d = r
        .write(
            r.matter(row),
            json!({ "body": "14 時に伺います。", "claims": [claim("時刻", "14 時", "other")] }),
        )
        .await
        .unwrap();
    assert_eq!(r.warning(d, None), None);
}

#[tokio::test]
async fn a_numeral_the_person_added_is_theirs() {
    let mut r = rig("person");
    r.past().await;
    let text = "3 月 5 日はいかがですか。";
    let table = json!([claim("日", "3 月 5 日", "m1")]);
    let d = r
        .draft("m1", text, "3 月 5 日に伺います。", table.clone())
        .await;
    assert_eq!(r.warning(d, Some("3 月 5 日の 14 時に伺います。")), None);

    // What the executor wrote without a claim stays refused after an edit.
    let d = r
        .draft(
            "m2",
            text,
            "9 名で伺います。",
            json!([claim("日", "5 日", "m2")]),
        )
        .await;
    let warning = r
        .warning(d, Some("9 名で 14 時に伺います。"))
        .expect("refused");
    assert!(warning.contains("本文の「9」は"), "{warning}");
}

#[tokio::test]
async fn a_draft_without_a_claims_table_does_not_put_the_check_out_of_use() {
    let mut r = rig("before");
    // Sent before there was a claims table.
    let old = r.draft("old", "14 時です。", "14 時に。", json!([])).await;
    r.went(old);
    // The check is in use nowhere yet, so a number without a claim goes.
    let d = r.draft("m1", "8 時です。", "8 時に。", json!([])).await;
    assert_eq!(r.warning(d, None), None);

    // The first number of this one changes to its second when each digit goes up by one.
    let d = r
        .draft(
            "m2",
            "10 時から 21 時です。",
            "10 時から 21 時に。",
            json!([
                claim("始まり", "10 時", "m2"),
                claim("終わり", "21 時", "m2")
            ]),
        )
        .await;
    r.went(d);
    let d = r.draft("m3", "8 時です。", "8 時に。", json!([])).await;
    assert!(r.warning(d, None).expect("in use").contains(CHECK));

    // The same with a second number that the person added.
    let table = json!([claim("始まり", "10 時", "m4")]);
    let d = r.draft("m4", "10 時からです。", "10 時に。", table).await;
    r.went_as(d, Some("10 時に。21 時まで。"));
    let d = r.draft("m5", "8 時です。", "8 時に。", json!([])).await;
    assert!(r.warning(d, None).expect("in use").contains(CHECK));
}

#[tokio::test]
async fn the_claims_are_stored_with_the_draft_and_forgotten_with_it() {
    let mut r = rig("stored");
    let row = r.mail("m1", "t", "14 時です。");
    let m = r.matter(row);
    // Any other field refuses the answer whole.
    for claims in [
        json!([{ "claim": "時刻", "value": "14 時", "message": "m1", "sure": true }]),
        json!([{ "claim": "時刻", "value": "14 時" }]),
        json!([["時刻", "14 時", "m1"]]),
        json!([["時刻", "14 時", "m1", "x"]]),
        json!("14"),
    ] {
        let answer = json!({ "body": "14 時に。", "claims": claims });
        let refused = r.write(m, answer).await;
        assert!(
            matches!(refused, Err(draft::Refused::Unreadable(_))),
            "{refused:?}"
        );
    }
    assert_eq!(r.count("SELECT count(*) FROM draft"), 0);
    assert_eq!(r.count("SELECT count(*) FROM draft_claim"), 0);

    let answer = json!({ "body": "14 時に。", "claims": [claim("時刻", "14 時", "m1")] });
    let d = r.write(m, answer).await.unwrap();
    let stored: (i64, i64, String, String, i64) =
        r.c.query_row(
            "SELECT account, draft_id, claim, value, source_observation_id FROM draft_claim",
            [],
            |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?, x.get(4)?)),
        )
        .unwrap();
    assert_eq!(stored, (1, d, "時刻".into(), "14 時".into(), row));

    forget::forget(&mut r.c, 1, "mail", "m1", at(1)).unwrap();
    assert_eq!(r.count("SELECT count(*) FROM draft_claim"), 0);
}

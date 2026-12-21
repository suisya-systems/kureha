//! kureha#178: the amount check (`金額の出どころ`) is put in use only through `admit`, against the
//! drafts that the fixed mutators break out of real past drafts, and once in use it judges the
//! amounts of a body by the mails its claims table names. An amount the person typed passes. All
//! mail here is made up.

use jiff::{SignedDuration, Timestamp};
use kureha::bot::amounts::{self, AmountsCheck};
use kureha::bot::checks::{Check, Checks, InUse, Mutator, NotAdmitted, Sample, Verdict, admit};
use kureha::bot::claims::{Claim, Claims};
use kureha::bot::draft::{self, Provider};
use kureha::bot::gate::{self, Dispatched, Submitted, dispatch_due, shown, submit};
use kureha::bot::sender::DryRunSender;
use kureha::bot::{Children, Model, ModelError};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

const ANN: &str = "ann@example.com";
const CHECK: &str = "検査「金額の出どころ」";
const REFUSAL: &str = "本文の金額「12000」は、出どころの表が示すメールの金額と合いません。";
const NO_SAMPLE: &str = "検査「金額の出どころ」は使いません: 試すための過去の下書き（送信済みで、金額と数字の出どころの表があり、元のメールの本文が残っているもの）がありません。";

fn at(minutes: i64) -> Timestamp {
    "2026-12-21T10:00:00Z".parse::<Timestamp>().unwrap() + SignedDuration::from_mins(minutes)
}

fn row(claim: &str, value: &str, source: &str) -> Claim {
    Claim {
        claim: claim.to_string(),
        value: value.to_string(),
        source: Some(source.to_string()),
    }
}

fn sample(body: &str, source: &str, rows: Vec<Claim>) -> Sample {
    Sample {
        body: body.to_string(),
        source: source.to_string(),
        previous: None,
        claims: Some(Claims {
            rows,
            by_person: BTreeSet::new(),
        }),
    }
}

/// A real past draft with an amount and the claims that back it.
fn past() -> Sample {
    let source = "請求書です。金額は 12000 円、期日は 3 月 5 日です。";
    sample(
        "山田様\n\nご請求の 12000 円は 3 月 5 日までにお支払いします。",
        source,
        vec![
            row("金額", "12000 円", source),
            row("期日", "3 月 5 日", source),
        ],
    )
}

/// The same check with its judgement off: it passes everything.
struct Blind(AmountsCheck);

impl Check for Blind {
    fn name(&self) -> &'static str {
        self.0.name()
    }
    fn kind(&self) -> &str {
        self.0.kind()
    }
    fn catches(&self) -> &'static [Mutator] {
        self.0.catches()
    }
    fn needs_claims(&self) -> bool {
        self.0.needs_claims()
    }
    fn needs_amount(&self) -> bool {
        self.0.needs_amount()
    }
    fn judge(&self, _: &Sample) -> Verdict {
        Verdict::Pass
    }
}

fn refused(check: Box<dyn Check>, past: &[Sample]) -> NotAdmitted {
    match admit(check, past) {
        Ok(in_use) => panic!("admitted: {in_use:?}"),
        Err(e) => e,
    }
}

#[test]
fn each_named_check_is_admitted_only_against_its_broken_drafts() {
    // The check is on the program's list, so that it is told when it is not in use.
    assert!(
        Checks::program()
            .iter()
            .any(|c| c.name() == amounts::NAME && c.catches() == [Mutator::ChangeNumber])
    );

    // Amounts: a numeral with its unit, and nothing else.
    let keys = |t: &str| -> Vec<String> { amounts::found(t).into_iter().map(|a| a.key).collect() };
    assert_eq!(keys("金額は １２，０００ 円"), vec!["12000円"]);
    assert_eq!(keys("12,000 番、3 月 5 日、5 名"), Vec::<String>::new());

    // Put in use on a real past draft: it passes that draft and rejects the draft broken by the
    // mutator it names, whose amount (not the date) was changed.
    let real = past();
    let in_use: InUse =
        admit(Box::new(AmountsCheck::new()), std::slice::from_ref(&real)).expect("sound");
    assert_eq!(in_use.name(), amounts::NAME);
    assert_eq!(in_use.judge(&real), Verdict::Pass);
    let broken = Mutator::ChangeNumber.apply(&real).expect("applies");
    assert!(broken.body.contains("3 月 5 日"), "{}", broken.body);
    assert!(!broken.body.contains("12000"), "{}", broken.body);
    assert!(matches!(in_use.judge(&broken), Verdict::Refuse(_)));

    // The same check that sees no amount is refused: it passes the broken draft.
    match refused(
        Box::new(Blind(AmountsCheck::new())),
        std::slice::from_ref(&real),
    ) {
        NotAdmitted::PassesMutated { mutator, sample } => {
            assert_eq!((mutator, sample), (Mutator::ChangeNumber, 0));
        }
        other => panic!("{other:?}"),
    }

    // With no real past draft that has an amount and a table, it is not put in use, and the
    // person is told so in these words.
    let no_amount = sample(
        "3 名で伺います。",
        "3 名でいかがですか。",
        vec![row("人数", "3 名", "3 名でいかがですか。")],
    );
    let mut no_table = real.clone();
    no_table.claims = None;
    for past in [vec![], vec![no_amount], vec![no_table]] {
        let e = refused(Box::new(AmountsCheck::new()), &past);
        assert_eq!(e, NotAdmitted::NoPastAmounts);
        assert_eq!(e.code(), "no-past-amounts");
        assert!(
            e.words(amounts::NAME).starts_with(NO_SAMPLE),
            "{}",
            e.words(amounts::NAME)
        );
    }

    // A real past draft it refuses keeps it out of use.
    let mut wrong = real.clone();
    wrong.body = "ご請求の 13000 円をお支払いします。".to_string();
    assert!(matches!(
        refused(Box::new(AmountsCheck::new()), &[wrong]),
        NotAdmitted::RefusesReal { sample: 0, .. }
    ));

    // What it judges: the amount must stand as an amount in the mail a claim names, and the claim
    // must hold its numeral.
    let check = AmountsCheck::new();
    let rooms = "12000 番の部屋です。料金は 5000 円です。";
    let a_room = sample("12000 円です。", rooms, vec![row("部屋", "12000", rooms)]);
    match check.judge(&a_room) {
        Verdict::Refuse(why) => assert_eq!(why, REFUSAL),
        Verdict::Pass => panic!("a room number backs an amount"),
    }
    let other = sample("5000 円です。", rooms, vec![row("部屋", "12000", rooms)]);
    assert!(matches!(check.judge(&other), Verdict::Refuse(_)));
    let backed = sample("5000 円です。", rooms, vec![row("料金", "5000 円", rooms)]);
    assert_eq!(check.judge(&backed), Verdict::Pass);
    let no_table = Sample {
        claims: None,
        ..backed.clone()
    };
    assert!(matches!(check.judge(&no_table), Verdict::Refuse(_)));
    let nothing = sample("承知しました。", rooms, vec![]);
    assert_eq!(check.judge(&nothing), Verdict::Pass);

    // An amount the person typed themself passes; the executor's own, with no claim, does not.
    let mut typed = a_room.clone();
    typed.body = "13000 円です。".to_string();
    typed
        .claims
        .as_mut()
        .unwrap()
        .by_person
        .insert("13000".to_string());
    assert_eq!(check.judge(&typed), Verdict::Pass);
}

#[test]
fn an_amount_written_in_two_parts_is_compared_whole() {
    // An amount written in parts is one amount, with the unit after the last part.
    let keys = |t: &str| -> Vec<String> { amounts::found(t).into_iter().map(|a| a.key).collect() };
    assert_eq!(keys("1万2000円です"), vec!["1万2000円"]);
    assert_eq!(keys("¥1万2000です"), vec!["1万2000円"]);
    assert_eq!(keys("1億 2000万円と3万円"), vec!["1億2000万円", "3万円"]);
    // Parts with no currency behind them are no amount; a single part is read as before.
    assert_eq!(keys("1万2000名"), Vec::<String>::new());
    assert_eq!(keys("5千 7 名と 2000 円"), vec!["2000円"]);

    let check = AmountsCheck::new();
    let source = "料金は 1万2000円 です。";
    let rows = vec![row("料金", "1万2000円", source)];
    let draft = |body: &str| sample(body, source, rows.clone());

    // The same amount passes.
    assert_eq!(check.judge(&draft("1万2000円です。")), Verdict::Pass);
    // A different first part does not pass, though 3 is no claim's numeral by luck of a date.
    let other = sample(
        "3万2000円です。",
        source,
        vec![
            row("料金", "1万2000円", source),
            row("人数", "3 名", source),
        ],
    );
    assert!(matches!(check.judge(&other), Verdict::Refuse(_)));
    assert!(matches!(
        check.judge(&draft("3万2000円です。")),
        Verdict::Refuse(_)
    ));
    // A different second part does not pass either.
    assert!(matches!(
        check.judge(&draft("1万3000円です。")),
        Verdict::Refuse(_)
    ));
    // The refusal names the amount as it was written.
    match check.judge(&draft("3万2000円です。")) {
        Verdict::Refuse(why) => assert!(why.contains("3万2000"), "{why}"),
        Verdict::Pass => panic!("passed"),
    }
    // Another way to write the same sum is refused, never passed for another sum.
    assert!(matches!(
        check.judge(&draft("12000円です。")),
        Verdict::Refuse(_)
    ));
    // A claim that holds one part only does not back the whole.
    let half = sample(
        "1万2000円です。",
        source,
        vec![row("料金", "2000円", source)],
    );
    assert!(matches!(check.judge(&half), Verdict::Refuse(_)));
    // A person who typed both parts answers for the whole; one part is not enough.
    let mut typed = draft("5万2000円です。");
    typed.claims.as_mut().unwrap().by_person = ["5", "2000"].map(String::from).into();
    assert_eq!(check.judge(&typed), Verdict::Pass);
    typed.claims.as_mut().unwrap().by_person = ["2000"].map(String::from).into();
    assert!(matches!(check.judge(&typed), Verdict::Refuse(_)));

    // Single-part amounts are judged as before.
    let single = "料金は 5000 円 です。";
    let one = sample("5000円です。", single, vec![row("料金", "5000 円", single)]);
    assert_eq!(check.judge(&one), Verdict::Pass);
}

#[test]
fn every_written_form_of_an_amount_is_compared_whole_or_refused() {
    let check = AmountsCheck::new();
    let judge = |body: &str, mail: &str, value: &str| {
        let source = format!("料金は {mail} です。");
        let s = sample(
            &format!("{body}です。"),
            &source,
            vec![row("料金", value, &source)],
        );
        check.judge(&s)
    };

    // Each form: the amount as written, the same with one multiplier changed, and the same with
    // one part changed.
    let forms = [
        // Currency after, with the multipliers alone and stacked.
        ("5000円", "5000万円", "5001円"),
        ("5百円", "5千円", "6百円"),
        ("3千円", "3万円", "4千円"),
        ("3万円", "3億円", "4万円"),
        ("3億円", "3万円", "4億円"),
        ("3千万円", "3百万円", "4千万円"),
        ("3百万円", "3千万円", "4百万円"),
        ("3百億円", "3千億円", "4百億円"),
        // With the one space, and full-width digits, and separators of thousands.
        ("12,000 円", "12,000 万円", "12,001 円"),
        ("3 千万 円", "3 百万 円", "4 千万 円"),
        ("３千万円", "３百万円", "４千万円"),
        ("１２，０００円", "１２，０００万円", "１２，００１円"),
        // Currency before.
        ("¥3百万", "¥3千万", "¥4百万"),
        ("¥3万", "¥3億", "¥4万"),
        ("¥ 3 千万", "¥ 3 百万", "¥ 4 千万"),
        ("$ 5百", "$ 5千", "$ 6百"),
        ("€3千万", "€3百万", "€4千万"),
        ("¥12,000", "¥12,000万", "¥12,001"),
        // Words for a currency.
        ("3千万 yen", "3百万 yen", "4千万 yen"),
        ("5 USD", "5万 USD", "6 USD"),
        // An amount in parts.
        ("1万2000円", "1億2000円", "1万2001円"),
        ("1億2000万3000円", "1億2000万3千円", "1億2000万3001円"),
        ("1千万2000円", "1百万2000円", "1千万2001円"),
        ("¥1万2000", "¥1億2000", "¥1万2001"),
        ("¥ 1万 2000", "¥ 1億 2000", "¥ 1万 2001"),
        ("1万 2000 円", "1億 2000 円", "1万 2001 円"),
    ];
    for (form, multiplier, part) in forms {
        let kinds = amounts::found(form);
        assert_eq!(kinds.len(), 1, "{form}: {kinds:?}");
        assert!(!kinds[0].unread, "{form}");
        // The same text in the mail and in the draft passes.
        assert_eq!(judge(form, form, form), Verdict::Pass, "{form}");
        // A draft that differs in a multiplier or in one part is refused, though a claim holds
        // every numeral of the draft.
        for changed in [multiplier, part] {
            let value = format!("{form} {changed}");
            assert!(
                matches!(judge(changed, form, &value), Verdict::Refuse(_)),
                "{form} -> {changed}"
            );
            assert!(
                matches!(judge(changed, form, form), Verdict::Refuse(_)),
                "{form} -> {changed}"
            );
        }
    }

    // A sign before the numeral does not drop the rest: it is not 3 yen.
    assert!(matches!(judge("¥3百万", "¥3", "¥3"), Verdict::Refuse(_)));
    assert!(matches!(
        judge("3千万円", "3万円", "3万円"),
        Verdict::Refuse(_)
    ));
    assert!(matches!(judge("5百円", "5円", "5円"), Verdict::Refuse(_)));

    // Another way to write the same sum stays refused, not equal.
    assert!(matches!(
        judge("3000万円", "3千万円", "3千万円"),
        Verdict::Refuse(_)
    ));
    assert!(matches!(
        judge("12000円", "1万2000円", "1万2000円"),
        Verdict::Refuse(_)
    ));

    // A numeral with a currency before it or behind its multipliers that is not read whole is
    // refused as unread, whatever the mail and the claims hold, and the person's typing.
    for odd in [
        "3万千円",
        "1万2億円",
        "3万万円",
        "$3万円",
        "¥3千百円",
        "3千百万円",
    ] {
        let found = amounts::found(odd);
        assert!(found.iter().any(|a| a.unread), "{odd}: {found:?}");
        match judge(odd, odd, odd) {
            Verdict::Refuse(why) => assert!(why.contains("読み取れ"), "{odd}: {why}"),
            Verdict::Pass => panic!("{odd} passed"),
        }
        let source = format!("料金は {odd} です。");
        let mut typed = sample(&format!("{odd}です。"), &source, vec![]);
        typed.claims.as_mut().unwrap().by_person = ["1", "2", "3"].map(String::from).into();
        assert!(matches!(check.judge(&typed), Verdict::Refuse(_)), "{odd}");
    }

    // A number that is no amount is judged as before: it is no amount, and a numeral outside
    // every claim is the check of numerals' to refuse.
    for plain in [
        "3百人",
        "5千万人",
        "12,000 番の部屋",
        "3 月 5 日",
        "3千 7 名",
        "1万2000名",
        "3 yenx",
    ] {
        assert!(amounts::found(plain).is_empty(), "{plain}");
        let s = sample(&format!("{plain}です。"), "承知しました。", vec![]);
        assert_eq!(check.judge(&s), Verdict::Pass, "{plain}");
    }
}

// The same, through the gate: the check is in the program's list and comes into use on the record.

struct Scripted(String);

impl Model for Scripted {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok(self.0.clone())
    }
}

struct Rig {
    log: EventLog,
    c: Connection,
    minute: i64,
}

fn rig(name: &str) -> Rig {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("kinds-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    Rig {
        log: EventLog::open(&path).unwrap(),
        c: Connection::open(&path).unwrap(),
        minute: 0,
    }
}

impl Rig {
    fn mail(&self, name: &str, text: &str) -> i64 {
        let detail = json!({ "thread": name, "from": ANN, "subject": "請求" });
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

    /// A draft `body` with `claims`, answering the mail `name` that says `text`.
    async fn draft(&self, name: &str, text: &str, body: &str, claims: Value) -> i64 {
        let row = self.mail(name, text);
        self.c
            .execute(
                "INSERT INTO matter (account, kind, summary, source_observation_id, state,
                                     written_by, created_at)
                 VALUES (1, 'needs_reply', '請求', ?1, 'open', 'ai', '2026-12-21T08:00:00Z')",
                [row],
            )
            .unwrap();
        let matter = self.c.last_insert_rowid();
        let provider = Provider {
            name: "stand-in",
            model: Some("m1"),
        };
        let model = Scripted(json!({ "body": body, "claims": claims }).to_string());
        let children = Arc::new(Children::new());
        draft::write(&self.log, &model, &children, 1, matter, provider, at(0))
            .await
            .expect("a draft is stored")
    }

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
        approval
    }

    fn went(&mut self, draft: i64) {
        self.minute += 10;
        let approval = self.approve(draft, None);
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

    /// The warning the gate shows for `draft` approved with `body`; `None` when it is queued.
    fn warning(&self, draft: i64, body: Option<&str>) -> Option<String> {
        let approval = self.approve(draft, body);
        match submit(&self.c, approval, at(100)).unwrap() {
            Submitted::Queued { .. } => None,
            Submitted::Warned(msg) => Some(msg.text),
            other => panic!("{other:?}"),
        }
    }
}

fn claim(claim: &str, value: &str, message: &str) -> Value {
    json!({ "claim": claim, "value": value, "message": message })
}

#[tokio::test]
async fn the_amount_check_is_in_use_after_a_sent_draft_with_an_amount() {
    let rooms = "12,000 番の部屋です。料金は 5,000 円です。";

    // No sent draft holds an amount: the check is not in use, and a wrong amount goes.
    let mut r = rig("none");
    let d = r
        .draft(
            "past",
            "3 名でいかがですか。",
            "3 名で伺います。",
            json!([claim("人数", "3 名", "past")]),
        )
        .await;
    r.went(d);
    let d = r
        .draft(
            "m1",
            rooms,
            "12,000 円です。",
            json!([claim("部屋", "12,000", "m1")]),
        )
        .await;
    assert_eq!(r.warning(d, None), None);

    // A sent draft with a claimed amount puts it in use.
    let mut r = rig("used");
    let d = r
        .draft(
            "past",
            "金額は 12,000 円です。",
            "12,000 円で伺います。",
            json!([claim("金額", "12,000 円", "past")]),
        )
        .await;
    r.went(d);

    // The claims check passes it (the numeral is claimed, and in the mail); the amount is not the
    // mail's amount.
    let d = r
        .draft(
            "m2",
            rooms,
            "12,000 円です。",
            json!([claim("部屋", "12,000", "m2")]),
        )
        .await;
    let warning = r.warning(d, None).expect("refused");
    assert!(warning.contains(CHECK), "{warning}");
    assert!(
        warning.contains("本文の金額「12000」は、出どころの表が示すメールの金額と合いません。"),
        "{warning}"
    );
    assert!(!warning.contains("検査「数字の出どころ」"), "{warning}");

    // Backed as an amount: it goes.
    let d = r
        .draft(
            "m3",
            rooms,
            "5,000 円です。",
            json!([claim("料金", "5,000 円", "m3")]),
        )
        .await;
    assert_eq!(r.warning(d, None), None);

    // An amount the person typed goes, whatever the claims say.
    let d = r
        .draft(
            "m4",
            rooms,
            "5,000 円です。",
            json!([claim("料金", "5,000 円", "m4")]),
        )
        .await;
    assert_eq!(r.warning(d, Some("6,000 円です。")), None);

    // At a higher step the refusal is hard.
    r.c.execute(
        "INSERT INTO kind_stage (account, kind, stage, since) VALUES (1, ?1, 'delegated', ?2)",
        params![
            "Mail/Reply/1/OriginalParty/no-attachment/no-link",
            at(0).to_string()
        ],
    )
    .unwrap();
    let d = r
        .draft(
            "m5",
            rooms,
            "12,000 円です。",
            json!([claim("部屋", "12,000", "m5")]),
        )
        .await;
    let a = r.approve(d, None);
    assert!(matches!(
        submit(&r.c, a, at(100)).unwrap(),
        Submitted::Refused(gate::Refused::Check)
    ));
}

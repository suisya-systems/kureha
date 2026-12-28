//! kureha#355, slice 1: a decision can be forgotten, and one made from a talk goes with that talk. A
//! forget of the talk that would take a confirmed decision along deletes nothing until the person has
//! seen its number and title and says so.
//!
//! The forget is the built program, so another process than the bot. No network; everything is made up.

#[path = "common/decisions.rs"]
mod decisions;

use decisions::*;
use std::sync::atomic::Ordering;

/// After every message here, which are recorded at the machine's own time.
const LATE: &str = "2100-01-01T00:00:00Z";
/// Between the messages that [`age`] moves back and the others.
const EARLY: &str = "2021-01-01T00:00:00Z";

const NOT_YET: &str = "まだ何も消していません。会話も、そのままです。";
const CHANGED: &str = "前に見せたときと、消える決めごとが変わっています。";

fn left(state: &str) -> String {
    format!("決めごと 1：{state}\n{LEFT}")
}
const SHORT_FORGOTTEN: &str = "忘れました。文は kureha の記録から消しました。";
const SHORT_DECLINED: &str = "残していません。文は kureha の記録から消しました。";

/// Moves message `id` back to 2020, in the record and in what points to it.
fn age(r: &Rig, id: i64) {
    let at = format!("2020-01-0{id}T00:00:00Z");
    r.sql(&format!(
        "UPDATE utterance SET at = '{at}' WHERE id = {id};
         UPDATE decision_source SET at = '{at}' WHERE ref = {id};"
    ));
}

fn none() -> Vec<String> {
    Vec::new()
}

fn no_word(r: &Rig, words: &[&str]) {
    for words in words {
        assert_eq!(holding(&r.path, words), none(), "{words}");
    }
}

fn said(r: &Rig) -> Vec<String> {
    r.rows("SELECT body FROM utterance ORDER BY id")
}

/// The code in the command that the answer `text` says to type.
fn code(text: &str) -> String {
    let (_, rest) = text.split_once("--and-those ").expect(text);
    rest.split_whitespace().next().unwrap().to_string()
}

fn before(r: &Rig, time: &str) -> (bool, String) {
    kureha(&r.path, &["forget", "--before", time])
}

fn and_those(r: &Rig, time: &str, code: &str) -> (bool, String) {
    let args = ["forget", "--before", time, "--and-those", code];
    kureha(&r.path, &args)
}

// ---- one decision

#[tokio::test(start_paused = true)]
async fn a_forgotten_decision_leaves_the_record_and_its_card() {
    let r = rig("one");
    r.confirmed().await;
    r.decide(PROGRAM, "決めた：それで").await;
    let (ok, text) = kureha(&r.path, &["forget", "--decision", "1"]);
    assert!(ok);
    assert!(
        text.contains("- 決めごと 1（確認済み）：ごみ出しの日\n"),
        "{text}"
    );
    // What it does not reach is said.
    for place in [
        "もとになった会話",
        "バックアップ",
        "モデル提供元",
        "Discord",
    ] {
        assert!(text.contains(place), "{text}");
    }
    no_word(&r, &RUBBISH_WORDS);
    settle(WAKE).await;
    let all = r.messages();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].text, bare_card(1, FORGOTTEN));
    assert_eq!(all[0].buttons, []);
    // The other one is as it was, and the talk too.
    assert_eq!(
        r.states(),
        ["2 draft"],
        "the row went once its card was empty"
    );
    assert_eq!(
        r.rows("SELECT DISTINCT decision_id FROM decision_source"),
        ["2"]
    );
    assert_eq!(said(&r).len(), 2);

    for id in ["1", "9"] {
        let (ok, text) = kureha(&r.path, &["forget", "--decision", id]);
        assert!(ok && text.contains("何も消していません"), "{text}");
    }
    assert!(!kureha(&r.path, &["forget", "--decision", "all"]).0);
    assert_eq!(r.states(), ["2 draft"]);
}

#[tokio::test(start_paused = true)]
async fn a_forget_and_a_press_come_in_one_order() {
    let r = rig("order");
    r.decide(RUBBISH, "決めた：それで").await;
    let keep = r.button(KEEP);
    kureha(&r.path, &["forget", "--decision", "1"]);
    // Before the card was edited.
    let said = r.press(&keep).await.unwrap();
    assert!(said.contains("kureha の記録にありません"), "{said}");
    settle(WAKE).await;
    assert_eq!(r.states(), none());
    no_word(&r, &RUBBISH_WORDS);

    // Pressed first: the confirmed one is forgotten.
    r.confirmed().await;
    assert_eq!(r.states(), ["2 confirmed"]);
    let (_, text) = kureha(&r.path, &["forget", "--decision", "2"]);
    assert!(text.contains("決めごと 2（確認済み）"), "{text}");
    settle(WAKE).await;
    assert_eq!(r.states(), none());
}

#[tokio::test(start_paused = true)]
async fn a_draft_whose_card_never_went_out_goes_without_a_word() {
    let mut r = still("never-sent");
    r.decide(RUBBISH, "決めた：それで").await;
    kureha(&r.path, &["forget", "--decision", "1"]);
    r.begin();
    settle(WAKE).await;
    assert_eq!((r.texts(), r.states()), (none(), none()));
}

// ---- a card that cannot be reached

#[tokio::test(start_paused = true)]
async fn a_card_refused_in_both_forms_is_told_once_and_the_row_goes() {
    let r = rig("refused");
    r.confirmed().await;
    r.discord.refuse_edits.store(2, Ordering::SeqCst);
    kureha(&r.path, &["forget", "--decision", "1"]);
    settle(3 * WAKE).await;
    assert_eq!(r.texts()[1..], [left(SHORT_FORGOTTEN)]);
    assert_eq!(r.states(), none());
}

#[tokio::test(start_paused = true)]
async fn a_card_that_cannot_be_edited_for_a_day_is_told_once_across_a_restart() {
    let mut r = rig("failing");
    r.confirmed().await;
    r.discord.fail_edits.store(true, Ordering::SeqCst);
    kureha(&r.path, &["forget", "--decision", "1"]);
    settle(WAKE).await;
    assert!(r.discord.edits.load(Ordering::SeqCst) > 1);
    // The day began with the first failure, not with the restart.
    r.wall.set("2026-12-26T20:00:00Z");
    r = r.restart().await;
    settle(WAKE).await;
    r.wall.set("2026-12-27T05:04:59Z");
    settle(3600).await;
    assert_eq!(
        (r.texts().len(), r.states()),
        (1, vec!["1 forgotten".to_string()])
    );
    r.wall.set("2026-12-27T05:05:00Z");
    settle(3700).await;
    assert_eq!(r.texts()[1..], [left(SHORT_FORGOTTEN)]);
    assert_eq!(r.states(), none());
}

#[tokio::test(start_paused = true)]
async fn an_edit_that_works_again_within_the_day_tells_nothing() {
    let r = rig("mended");
    r.confirmed().await;
    r.discord.fail_edits.store(true, Ordering::SeqCst);
    kureha(&r.path, &["forget", "--decision", "1"]);
    settle(WAKE).await;
    r.discord.fail_edits.store(false, Ordering::SeqCst);
    settle(3700).await;
    assert_eq!(r.texts(), [bare_card(1, FORGOTTEN)]);
    assert_eq!(r.states(), none());
}

#[tokio::test(start_paused = true)]
async fn a_card_whose_message_is_not_known_is_told_of() {
    // The answer to the send is lost; the card is there. Forgotten, then declined on that card.
    for (n, declines) in [false, true].into_iter().enumerate() {
        let r = rig(&format!("adrift-{n}"));
        r.discord.lose_sends.store(1, Ordering::SeqCst);
        r.decide(RUBBISH, "決めた：それで").await;
        assert_eq!(r.texts(), [rubbish_card(1)]);
        let expected = match declines {
            true => {
                assert_eq!(r.press(&r.button(DROP)).await, None);
                left(SHORT_DECLINED)
            }
            false => {
                kureha(&r.path, &["forget", "--decision", "1"]);
                left(SHORT_FORGOTTEN)
            }
        };
        settle(3 * WAKE).await;
        assert_eq!(r.texts()[1..], [expected]);
        no_word(&r, &RUBBISH_WORDS);
        let rows = if declines {
            vec!["1 declined".to_string()]
        } else {
            none()
        };
        assert_eq!(r.states(), rows);
    }
}

// ---- the talk

#[tokio::test(start_paused = true)]
async fn a_forget_of_the_talk_shows_the_confirmed_decisions_and_deletes_nothing() {
    let r = rig("asks");
    r.sql(
        "INSERT INTO utterance (at, who, body, stopped)
         VALUES ('2026-12-26T05:00:00Z', 'person', '火曜はどうかな', 0);",
    );
    // What the same command deletes in other tables stays too.
    r.sql(
        "INSERT INTO request (account, receiver, key, text, taken_out, state, why, state_at, run,
                              made_at, name, channel, message_id, form, drawn, told_at)
         VALUES (1, '机', 'k', '一覧を短く', 0, 'held', '', '2026-12-26T05:00:00Z', '',
                 '2026-12-26T05:00:00Z', 'n', 1001, NULL, 'laid', '', NULL);",
    );
    r.confirmed().await;
    r.decide(PROGRAM, "決めた：それで").await;
    let tables = [
        "utterance",
        "decision",
        "decision_source",
        "request",
        "event",
    ];
    let all = || tables.map(|t| r.rows(&format!("SELECT * FROM {t}")));
    let was = all();

    let (ok, text) = before(&r, LATE);
    assert!(!ok, "a script sees that nothing was forgotten");
    assert_eq!(all(), was);
    assert!(text.starts_with(NOT_YET), "{text}");
    assert!(
        text.contains("- 決めごと 1（確認済み）：ごみ出しの日\n"),
        "{text}"
    );
    // The draft goes without a question: it is counted, not asked about.
    assert!(text.contains("下書き 1件も消えます"), "{text}");
    assert!(!text.contains("ログの時刻"), "{text}");
    let next = format!(
        "  kureha forget --before {LATE} --and-those {}\n",
        code(&text)
    );
    assert!(text.ends_with(&next), "{text}");
    // Seen again it is the same, and a word that is not its code goes no further.
    assert_eq!(before(&r, LATE), (false, text.clone()));
    for wrong in ["", "yes", &code(&text)[1..]] {
        assert_eq!(
            and_those(&r, LATE, wrong),
            (false, format!("{CHANGED}\n{text}"))
        );
    }
    assert_eq!(all(), was);

    let (ok, text) = and_those(&r, LATE, &code(&text));
    assert!(ok, "{text}");
    assert_eq!(said(&r), none());
    no_word(&r, &RUBBISH_WORDS);
    no_word(&r, &PROGRAM_WORDS);
    no_word(&r, &["一覧を短く"]);
    let gone = "決めごと 2件も消しました：\n- 決めごと 1（確認済み）：ごみ出しの日\n\
                - 決めごと 2（未確認）：ログの時刻\n";
    assert!(text.contains(gone), "{text}");
    settle(WAKE).await;
    assert_eq!(
        r.texts(),
        [bare_card(1, FORGOTTEN), bare_card(2, FORGOTTEN)]
    );
    assert_eq!(r.states(), none());
}

#[tokio::test(start_paused = true)]
async fn a_set_that_changed_since_it_was_shown_is_shown_again() {
    let r = rig("changed");
    r.confirmed().await;
    r.decide(PROGRAM, "決めた：それで").await;
    let first = code(&before(&r, LATE).1);

    // The draft was confirmed since.
    r.press(&r.button(KEEP)).await;
    let (ok, text) = and_those(&r, LATE, &first);
    assert!(!ok && text.starts_with(CHANGED), "{text}");
    for line in [
        "- 決めごと 1（確認済み）：ごみ出しの日",
        "- 決めごと 2（確認済み）：ログの時刻",
    ] {
        assert!(text.contains(line), "{text}");
    }
    let second = code(&text);
    assert_ne!(first, second);
    assert_eq!(r.states(), ["1 confirmed", "2 confirmed"]);

    // One was forgotten since.
    kureha(&r.path, &["forget", "--decision", "1"]);
    let (ok, text) = and_those(&r, LATE, &second);
    assert!(!ok && text.starts_with(CHANGED), "{text}");
    assert!(
        !text.contains("決めごと 1") && text.contains("決めごと 2"),
        "{text}"
    );
    // The code is for one time: another reaches another talk.
    let third = code(&text);
    let (ok, text) = and_those(&r, "2099-01-01T00:00:00Z", &third);
    assert!(!ok && text.starts_with(CHANGED), "{text}");

    // None is left.
    kureha(&r.path, &["forget", "--decision", "2"]);
    let (ok, text) = and_those(&r, LATE, &third);
    assert!(!ok && text.starts_with(CHANGED), "{text}");
    assert!(
        text.ends_with(&format!("  kureha forget --before {LATE}\n")),
        "{text}"
    );
    assert_eq!(said(&r).len(), 2, "the talk is still there");
    assert!(before(&r, LATE).0);
    assert_eq!(said(&r), none());
}

#[tokio::test(start_paused = true)]
async fn drafts_alone_go_without_a_question_and_are_named() {
    let r = rig("drafts");
    r.decide(RUBBISH, "決めた：それで").await;
    r.decide(PROGRAM, "決めた：それで").await;
    age(&r, 1);
    // The second was handed the first message too, one turn of several.
    let (ok, text) = before(&r, EARLY);
    assert!(ok, "{text}");
    let gone = "決めごと 2件も消しました：\n- 決めごと 1（未確認）：ごみ出しの日\n\
                - 決めごと 2（未確認）：ログの時刻\n";
    assert!(text.contains(gone), "{text}");
    assert_eq!(said(&r), ["決めた：それで"]);
    settle(WAKE).await;
    assert_eq!(r.states(), none());
}

#[tokio::test(start_paused = true)]
async fn a_talk_that_no_decision_was_made_from_goes_as_before() {
    let r = rig("others");
    r.say("おはよう").await;
    r.sql("UPDATE utterance SET at = '2020-01-01T00:00:00Z';");
    // No earlier turn is handed.
    r.bot.set_history(0, 0);
    r.confirmed().await;
    let (ok, text) = before(&r, EARLY);
    assert!(ok && !text.contains("決めごと"), "{text}");
    assert_eq!(said(&r), ["決めた：それでいこう"]);
    assert_eq!(r.states(), ["1 confirmed"]);
    assert_eq!(r.texts().last(), Some(&rubbish_body(1, CONFIRMED)));
}

#[tokio::test(start_paused = true)]
async fn a_talk_forgotten_during_the_call_keeps_nothing() {
    // Also when a new message got the forgotten one's id, with the same words.
    for (n, again) in [false, true].into_iter().enumerate() {
        let r = rig(&format!("during-{n}"));
        let path = r.path.clone();
        *r.model.during.lock().unwrap() = Some(Box::new(move || {
            assert!(kureha(&path, &["forget", "--before", LATE]).0);
            if again {
                let conn = rusqlite::Connection::open(&path).unwrap();
                conn.execute_batch(
                    "INSERT INTO utterance (id, at, who, body, stopped)
                     VALUES (1, '2026-12-26T05:05:00Z', 'person', '決めた：それで', 0);",
                )
                .unwrap();
            }
        }));
        r.decide(RUBBISH, "決めた：それで").await;
        settle(WAKE).await;
        r.nothing_kept();
        no_word(&r, &RUBBISH_WORDS);
        let texts = r.texts();
        assert_eq!(texts.len(), 1);
        assert!(texts[0].contains("何も残していません"), "{texts:?}");
    }
}

//! kureha#355: what the diff review asked about the decisions, beside the declared tests in
//! `tests/decision_card.rs` and `tests/decision_forget.rs`.

#[path = "common/decisions.rs"]
mod decisions;

use decisions::*;
use std::sync::atomic::Ordering;

/// The message and what is handed over are written together or not at all: said again, it is handed
/// once.
#[tokio::test(start_paused = true)]
async fn a_message_whose_handover_is_not_written_is_not_part_of_the_talk() {
    let r = rig("together");
    r.say("火曜はどうかな").await;
    let tables = ["utterance", "handover"].map(|t| format!("SELECT * FROM {t}"));
    let all = || tables.clone().map(|sql| r.rows(&sql));
    let was = all();
    r.sql(
        "CREATE TRIGGER fails BEFORE INSERT ON handover
         BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;",
    );
    r.decide(RUBBISH, "決めた：最初の言い方").await;
    assert_eq!(all(), was);
    r.sql("DROP TRIGGER fails;");
    r.say("決めた：次の言い方").await;
    let prompt = r.prompts().pop().unwrap();
    assert!(prompt.contains("次の言い方") && !prompt.contains("最初の言い方"));
    assert_eq!(r.states(), ["1 draft"]);
}

/// The 24 hours are those of the edit that takes the words off, not of an earlier one's.
#[tokio::test(start_paused = true)]
async fn a_failed_edit_of_the_state_before_does_not_begin_the_day() {
    let r = rig("stale-edit");
    r.decide(RUBBISH, "決めた：それで").await;
    r.discord.fail_edits.store(true, Ordering::SeqCst);
    r.press(&r.button(KEEP)).await;
    let failing = r.discord.edits.load(Ordering::SeqCst);
    assert!(failing > 0);
    // The clock is read between the failure of an edit and its write.
    let path = r.path.clone();
    *r.wall.act.lock().unwrap() = Some(Box::new(move || {
        assert!(kureha(&path, &["forget", "--decision", "1"]).0);
    }));
    for _ in 0..4 * WAKE {
        settle(1).await;
        if r.wall.act.lock().unwrap().is_none() {
            break;
        }
    }
    settle(1).await;
    assert_eq!(r.discord.edits.load(Ordering::SeqCst), failing + 1);
    let row = "SELECT state, failed_since FROM decision";
    assert_eq!(r.rows(row), ["forgotten -"]);
    settle(2 * WAKE).await;
    assert_eq!(r.rows(row), [format!("forgotten {NOW}")]);
}

/// A refusal that cannot be written down leaves the draft as one never sent, and is told truly later:
/// no card is there.
#[tokio::test(start_paused = true)]
async fn a_refusal_that_cannot_be_written_is_met_again_and_told_once() {
    let r = rig("refusal-unwritten");
    r.sql(
        "CREATE TRIGGER fails BEFORE UPDATE OF state ON decision
         BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;",
    );
    r.discord.refuse_sends.store(2, Ordering::SeqCst);
    r.decide(RUBBISH, "決めた：それで").await;
    assert_eq!(r.texts(), Vec::<String>::new());
    assert_eq!(r.rows("SELECT state, adrift FROM decision"), ["draft 0"]);
    r.sql("DROP TRIGGER fails;");
    let r = r.restart().await;
    settle(3 * WAKE).await;
    let texts = r.texts();
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(texts[0].starts_with("決めごとのカードを Discord が受け付けなかったため"));
    assert_eq!(r.states(), ["1 declined"]);
}

/// The loop looks at the gate once more after it waited for the record.
#[tokio::test(start_paused = true)]
async fn a_stop_while_the_record_is_waited_for_holds_the_card_back() {
    let mut r = still("stop-in-between");
    r.decide(RUBBISH, "決めた：それで").await;
    // Another process writes: the loop can read, and waits before it writes.
    let other = rusqlite::Connection::open(&r.path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE;").unwrap();
    r.begin();
    let wait = || std::thread::sleep(std::time::Duration::from_millis(300));
    tokio::task::spawn_blocking(wait).await.unwrap();
    r.bot.children().set_open(false);
    other.execute_batch("ROLLBACK;").unwrap();
    settle(2 * WAKE).await;
    assert_eq!(r.texts(), Vec::<String>::new());
    assert_eq!(r.rows("SELECT state, adrift FROM decision"), ["draft 0"]);
    r.bot.children().set_open(true);
    settle(WAKE).await;
    assert_eq!(r.texts(), [rubbish_card(1)]);
}

/// A card given up on is told of only while it may still show the words.
#[tokio::test(start_paused = true)]
async fn a_card_emptied_after_all_is_not_told_of() {
    let r = rig("emptied-after-all");
    r.decide(RUBBISH, "決めた：それで").await;
    let keep = r.button(KEEP);
    r.say("stop").await;
    r.discord.refuse_edits.store(2, Ordering::SeqCst);
    r.press(&keep).await;
    settle(WAKE).await;
    assert_eq!(
        r.rows("SELECT state, owed FROM decision"),
        ["confirmed left"]
    );
    assert!(kureha(&r.path, &["forget", "--decision", "1"]).0);
    settle(WAKE).await;
    r.say("resume").await;
    settle(WAKE).await;
    assert_eq!(r.states(), Vec::<String>::new());
    let texts = r.texts();
    assert!(!texts.iter().any(|t| t.contains(LEFT)), "{texts:?}");
}

#[tokio::test(start_paused = true)]
async fn an_answer_with_no_names_for_its_parts_is_refused() {
    let r = rig("positions");
    r.decide(r#"["題", "決めたこと", "", [], null]"#, "決めた：それで")
        .await;
    r.nothing_kept();
}

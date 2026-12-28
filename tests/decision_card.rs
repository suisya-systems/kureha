//! kureha#355, slice 1: a DM that begins with `決めた：` becomes a draft the AI wrote, a card shows all of
//! it, and only the person's press makes it a confirmed decision, with a pointer to the message.
//!
//! Driven through `Bot::handle`, `Bot::decision_loop`, the record and the built program, with
//! stand-ins for Discord, the model and the clock. A write that fails is a trigger in the database.

#[path = "common/decisions.rs"]
mod decisions;

use decisions::*;
use std::sync::atomic::Ordering;

const UNWRITTEN: &str = "記録に書けなかったため、決めごとは何も残していません。もう一度書いてください。詳細は kureha のログにあります。";
const UNUSABLE: &str = "AI の下書きが決まった形になっていなかったため、使いませんでした。決めごとは何も残していません。もう一度書いてください。";
const FAILED: &str = "AI が下書きを作れませんでした。決めごとは何も残していません。もう一度書いてください。詳細は kureha のログにあります。";
const STOPPED: &str =
    "停止したので、決めごとは何も残していません。残すときは、もう一度書いてください。";
const REFUSED: &str = "決めごとのカードを Discord が受け付けなかったため、確認してもらえません。何も残していません。言い方を変えて、もう一度書いてください。";
const DROPPED: &str = "決めごと 1 は、もう「残さない」にしてあります。文は残っていません。";

// ---- the draft and its card

#[tokio::test(start_paused = true)]
async fn the_word_leads_to_one_card_that_shows_every_part() {
    let r = rig("shows");
    r.decide(RUBBISH, "決めた：それでいこう").await;
    assert_eq!(r.prompts().len(), 1, "one model call");
    assert!(r.prompts()[0].contains("それでいこう"));
    let all = r.messages();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].text, rubbish_card(1));
    let labels: Vec<&str> = all[0].buttons.iter().map(|b| &*b.0).collect();
    assert_eq!(labels, [KEEP, DROP]);

    r.decide(PROGRAM, "決定: 時刻はそれで").await;
    let bare = format!(
        "-# {DRAFT}\n## 決めごと 2：ログの時刻\n**決めたこと**\n> ログの時刻は世界標準時で書く\n\
         **理由**\n理由は書かれていません。\n**決めた日** 2026-12-26\n\
         **いつまで** 終わりの日はありません\n**探すときの言葉** ありません\n-# {LOOK}"
    );
    assert_eq!(r.messages()[1].text, bare);
    // Not pressed: a draft, for as long as it takes.
    settle(90).await;
    assert_eq!(r.states(), ["1 draft", "2 draft"]);
    assert_eq!(r.messages().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn words_that_look_like_markup_are_shown_as_words() {
    let r = rig("markup");
    let answer = r##"{"title": "**太字**", "what": "# 見出し\n[a](https://example.com) <@1>",
                     "why": "", "words": ["`code`"], "until": null}"##;
    r.decide(answer, "決めた：それで").await;
    let card = &r.messages()[0].text;
    assert!(card.contains(r"## 決めごと 1：\*\*太字\*\*"), "{card}");
    let what = "> \\# 見出し\n> \\[a\\]\\(https\\://example.com\\) \\<@1\\>";
    assert!(card.contains(what), "{card}");
    assert!(card.contains(r"\`code\`"), "{card}");
}

#[tokio::test(start_paused = true)]
async fn the_longest_parts_are_shown_whole() {
    let r = rig("longest");
    let part = |c: &str, n: usize| c.repeat(n);
    let words: Vec<String> = (0..10).map(|_| part("*", 30)).collect();
    let answer = serde_json::json!({
        "title": part("*", 80), "what": part("*", 500), "why": part("*", 500), "words": words,
        "until": "2027-03-31",
    });
    r.decide(&answer.to_string(), "決めた：それで").await;
    let card = &r.messages()[0].text;
    assert_eq!(card.matches(r"\*").count(), 80 + 500 + 500 + 300);
    assert!(!card.contains('…'), "{card}");
}

#[tokio::test(start_paused = true)]
async fn the_day_is_the_persons_own_as_the_message_arrived() {
    for (n, (now, day)) in [
        ("2026-12-26T14:59:59Z", "2026-12-26"),
        ("2026-12-26T15:00:00Z", "2026-12-27"),
    ]
    .into_iter()
    .enumerate()
    {
        let r = rig(&format!("day-{n}"));
        r.wall.set(now);
        // The answer comes on the next day.
        let wall = r.wall.clone();
        *r.model.during.lock().unwrap() = Some(Box::new(move || wall.set("2026-12-27T20:00:00Z")));
        r.decide(PROGRAM, "決めた：それで").await;
        assert_eq!(r.rows("SELECT decided_on FROM decision"), [day]);
        assert!(r.prompts()[0].contains(day), "the model is told the day");
        let line = format!("**決めた日** {day}");
        assert!(r.messages()[0].text.contains(&line));
    }
}

#[tokio::test(start_paused = true)]
async fn an_answer_in_any_other_form_keeps_nothing_and_the_dm_says_so() {
    let with = |key: &str, value: serde_json::Value| {
        let mut answer: serde_json::Value = serde_json::from_str(RUBBISH).unwrap();
        answer[key] = value;
        answer.to_string()
    };
    let mut lacks: serde_json::Value = serde_json::from_str(RUBBISH).unwrap();
    lacks.as_object_mut().unwrap().remove("until");
    let word = "あ".repeat(31);
    let answers = [
        // The AI has no way to say that it is confirmed.
        with("state", "confirmed".into()),
        with("confirmed_at", "2026-12-26T05:05:00Z".into()),
        lacks.to_string(),
        with("title", "".into()),
        with("title", "あ".repeat(81).into()),
        with("title", "二行の\n題".into()),
        with("what", " \n ".into()),
        with("what", "あ".repeat(501).into()),
        with("what", "見え\u{200b}ない".into()),
        with("what", "向き\u{202e}が変わる".into()),
        with("why", "あ".repeat(501).into()),
        with("words", serde_json::json!(["ごみ", word])),
        with("words", serde_json::json!(["ごみ", ""])),
        with("words", serde_json::json!(vec!["ごみ"; 11])),
        // The day before.
        with("until", "2026-12-25".into()),
        with("until", "2027-02-30".into()),
        with("until", "2027-03-31T00:00:00".into()),
        with("until", "来月".into()),
        "はい、残しました。".to_string(),
        format!("{RUBBISH} {RUBBISH}"),
    ];
    let r = rig("form");
    for (n, answer) in answers.iter().enumerate() {
        r.decide(answer, "決めた：それで").await;
        let texts = r.texts();
        assert_eq!(texts.len(), n + 1, "{answer}");
        assert_eq!(texts[n], UNUSABLE, "{answer}");
    }
    r.nothing_kept();
    // The last day itself is not over.
    r.decide(&with("until", "2026-12-26".into()), "決めた：それで")
        .await;
    assert_eq!(r.states(), ["1 draft"]);
}

#[tokio::test(start_paused = true)]
async fn a_model_that_gives_no_answer_keeps_nothing() {
    let r = rig("no-answer");
    r.model.hangs.store(true, Ordering::SeqCst);
    r.say("決めた：それで").await;
    settle(60).await;
    assert_eq!(r.texts(), [FAILED]);
    r.nothing_kept();
}

// ---- the press

#[tokio::test(start_paused = true)]
async fn only_the_press_confirms_and_a_second_one_changes_nothing() {
    let r = rig("press");
    r.decide(RUBBISH, "決めた：それで").await;
    let (keep, drop) = (r.button(KEEP), r.button(DROP));
    let row = "SELECT state, confirmed_at, title, what, why, words, until_day, made_at, drafted_by
               FROM decision";
    let by = concat!("kureha/", env!("CARGO_PKG_VERSION"));
    let rest = format!(
        "ごみ出しの日 燃えるごみは火曜の朝に出す 月曜の夜は猫が荒らす [\"ごみ\",\"回収\"] 2027-03-31 {NOW} {by}"
    );
    assert_eq!(r.rows(row), [format!("draft - {rest}")]);

    r.wall.set("2026-12-26T06:00:00Z");
    assert_eq!(r.press(&keep).await, None, "the card says it");
    let confirmed = [format!("confirmed 2026-12-26T06:00:00Z {rest}")];
    assert_eq!(r.rows(row), confirmed, "the text is as it was shown");
    let all = r.messages();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].text, rubbish_body(1, CONFIRMED));
    assert_eq!(all[0].buttons, []);

    r.wall.set("2026-12-26T07:00:00Z");
    for id in [&keep, &drop] {
        let said = r.press(id).await.unwrap();
        assert!(
            said.starts_with("決めごと 1 は、もう確認済みです。"),
            "{said}"
        );
    }
    assert_eq!(r.rows(row), confirmed);
    let events = r.rows("SELECT \"ref\", detail FROM event WHERE kind = 'decision' ORDER BY id");
    assert_eq!(events, ["decision@1 draft", "decision@1 confirmed"]);
}

#[tokio::test(start_paused = true)]
async fn not_kept_leaves_no_word_of_it() {
    let r = rig("dropped");
    r.decide(RUBBISH, "決めた：それで").await;
    let (keep, drop) = (r.button(KEEP), r.button(DROP));
    assert_eq!(r.press(&drop).await, None);
    assert_eq!(r.states(), ["1 declined"]);
    for words in RUBBISH_WORDS {
        assert_eq!(holding(&r.path, words), Vec::<String>::new(), "{words}");
    }
    assert_eq!(
        r.rows("SELECT * FROM decision_source"),
        Vec::<String>::new()
    );
    let all = r.messages();
    assert_eq!((all.len(), &*all[0].text), (1, &*bare_card(1, DECLINED)));
    assert_eq!(all[0].buttons, []);
    assert_eq!(r.press(&keep).await.as_deref(), Some(DROPPED));
    assert_eq!(r.states(), ["1 declined"]);
}

#[tokio::test(start_paused = true)]
async fn only_the_newest_card_of_the_same_decision_has_a_button_that_counts() {
    let r = rig("newest");
    // The answer to the first send is lost, so the card comes twice.
    r.discord.lose_sends.store(1, Ordering::SeqCst);
    r.decide(RUBBISH, "決めた：それで").await;
    let first = r.button(KEEP);
    settle(WAKE).await;
    assert_eq!(r.texts(), [rubbish_card(1), rubbish_card(1)]);
    let newest = r.button(KEEP);
    assert_ne!(first, newest);
    let said = r.press(&first).await.unwrap();
    assert!(said.starts_with("このボタンはもう使えません。"), "{said}");
    assert_eq!(r.states(), ["1 draft"]);
    // A number from a record that was put back since: another decision's button.
    let other = newest.replace(newest.rsplit(':').next().unwrap(), "0123.4567");
    let said = r.press(&other).await.unwrap();
    assert!(said.contains("kureha の記録にありません"), "{said}");
    assert_eq!(r.states(), ["1 draft"]);
    assert_eq!(r.press(&newest).await, None);
    assert_eq!(r.states(), ["1 confirmed"]);
}

#[tokio::test(start_paused = true)]
async fn a_press_that_cannot_be_written_can_be_made_again() {
    let r = rig("press-unwritten");
    r.decide(RUBBISH, "決めた：それで").await;
    let keep = r.button(KEEP);
    r.sql(
        "CREATE TRIGGER fails BEFORE UPDATE ON decision
         BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;",
    );
    let said = r.press(&keep).await.unwrap();
    assert!(said.contains("もう一度押してください"), "{said}");
    r.sql("DROP TRIGGER fails;");
    assert_eq!(r.states(), ["1 draft"]);
    assert_eq!(r.press(&keep).await, None);
    assert_eq!(r.states(), ["1 confirmed"]);
}

// ---- a stop

#[tokio::test(start_paused = true)]
async fn a_stop_during_the_call_keeps_nothing_also_after_a_resume() {
    let r = rig("stop-during");
    r.model.hangs.store(true, Ordering::SeqCst);
    let asked = r.bot.handle(dm("決めた：それで"));
    settle(2).await;
    assert_eq!(r.prompts().len(), 1);
    r.say("stop").await;
    r.say("resume").await;
    assert!(asked.is_finished());
    settle(90).await;
    r.nothing_kept();
}

#[tokio::test(start_paused = true)]
async fn a_stop_between_the_answer_and_the_write_keeps_nothing_also_after_a_resume() {
    let r = rig("stop-between");
    let (wall, act) = (r.wall.clone(), r.closes_and_opens());
    // At the first look at the clock after the answer.
    *r.model.during.lock().unwrap() = Some(Box::new(move || *wall.act.lock().unwrap() = Some(act)));
    r.decide(RUBBISH, "決めた：それで").await;
    assert!(r.wall.act.lock().unwrap().is_none(), "it stopped");
    assert_eq!(r.texts(), [STOPPED]);
    r.nothing_kept();
}

#[tokio::test(start_paused = true)]
async fn a_draft_written_before_a_stop_waits_and_its_card_comes_after_the_resume() {
    let mut r = still("stop-after");
    r.decide(RUBBISH, "決めた：それで").await;
    assert_eq!(r.states(), ["1 draft"]);
    r.say("stop").await;
    r.begin();
    settle(WAKE).await;
    assert!(!r.texts().contains(&rubbish_card(1)));
    r.say("resume").await;
    settle(WAKE).await;
    let cards = r.texts().into_iter().filter(|t| *t == rubbish_card(1));
    assert_eq!(cards.count(), 1);
    assert_eq!(r.states(), ["1 draft"]);
}

#[tokio::test(start_paused = true)]
async fn a_card_outlives_a_stop_and_a_press_counts_meanwhile() {
    let r = rig("stopped-press");
    r.decide(RUBBISH, "決めた：それで").await;
    let keep = r.button(KEEP);
    r.say("stop").await;
    assert_eq!(r.press(&keep).await, None);
    assert_eq!(r.states(), ["1 confirmed"]);
    assert_eq!(r.messages()[0].text, rubbish_body(1, CONFIRMED));
    assert_eq!(r.prompts().len(), 1, "no model is asked");
    // A new one is not taken while stopped.
    r.decide(PROGRAM, "決めた：それで").await;
    assert_eq!((r.prompts().len(), r.states().len()), (1, 1));
}

// ---- what is recorded

#[tokio::test(start_paused = true)]
async fn what_cannot_be_recorded_is_not_asked_of_the_model() {
    // The message itself, then what is handed to the provider: of the message, or of a turn before it.
    let fails = [
        ("utterance", "1"),
        ("handover", "1"),
        ("handover", "NEW.source_id = 1"),
    ];
    for (n, (table, when)) in fails.into_iter().enumerate() {
        let r = rig(&format!("unrecorded-{n}"));
        r.sql(
            "INSERT INTO utterance (at, who, body, stopped)
             VALUES ('2026-12-26T05:00:00Z', 'person', '火曜はどうかな', 0);",
        );
        r.sql(&format!(
            "CREATE TRIGGER fails BEFORE INSERT ON {table} WHEN {when}
             BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;"
        ));
        r.decide(RUBBISH, "決めた：それで").await;
        assert_eq!(r.prompts(), Vec::<String>::new(), "{table} {when}");
        assert_eq!(r.texts(), [UNWRITTEN], "{table} {when}");
        r.nothing_kept();
    }
}

#[tokio::test(start_paused = true)]
async fn the_source_names_each_turn_handed_by_id_and_time_and_copies_no_words() {
    let r = rig("source");
    r.sql(
        "INSERT INTO utterance (at, who, body, stopped) VALUES
             ('2026-12-26T05:00:00Z', 'person', '火曜はどうかな', 0),
             ('2026-12-26T05:00:01Z', 'kureha', 'よいと思います', 0),
             ('2026-12-26T05:00:02Z', 'kureha', '', 1);",
    );
    r.decide(RUBBISH, "決めた：それで").await;
    let prompt = &r.prompts()[0];
    for words in ["火曜はどうかな", "よいと思います", "それで"] {
        assert!(prompt.contains(words), "{prompt}");
    }
    let sources = "SELECT decision_id, kind, ref, at, main FROM decision_source ORDER BY ref";
    let at = r.rows("SELECT at FROM utterance WHERE id = 4").remove(0);
    let expected = [
        "1 utterance 1 2026-12-26T05:00:00Z 0".to_string(),
        "1 utterance 2 2026-12-26T05:00:01Z 0".to_string(),
        format!("1 utterance 4 {at} 1"),
    ];
    assert_eq!(r.rows(sources), expected);
    assert_eq!(holding(&r.path, "決めた：それで"), ["utterance.body"]);
}

#[tokio::test(start_paused = true)]
async fn no_event_and_no_log_line_holds_the_words() {
    let r = rig("quiet");
    // With what makes it speak: a refused edit and a refused draft.
    r.decide(RUBBISH, "決めた：それで").await;
    r.discord.refuse_edits.store(1, Ordering::SeqCst);
    r.press(&r.button(KEEP)).await;
    settle(WAKE).await;
    r.decide(&RUBBISH.replace("2027", "2025"), "決めた：それで")
        .await;
    for words in RUBBISH_WORDS {
        let mut places = holding(&r.path, words);
        places.retain(|p| !p.starts_with("decision."));
        assert_eq!(places, Vec::<String>::new(), "{words}");
        let log = r.log.0.lock().unwrap().join("\n");
        assert!(!log.contains(words), "{log}");
    }
}

// ---- what Discord does not take

#[tokio::test(start_paused = true)]
async fn a_first_card_refused_for_good_ends_the_draft_with_that_one_notice() {
    let r = rig("refused");
    r.discord.refuse_sends.store(1, Ordering::SeqCst);
    r.decide(RUBBISH, "決めた：それで").await;
    settle(3 * WAKE).await;
    assert_eq!(r.texts(), [REFUSED]);
    assert_eq!(r.states(), ["1 declined"]);
    for words in RUBBISH_WORDS {
        assert_eq!(holding(&r.path, words), Vec::<String>::new(), "{words}");
    }
    // Nor after a restart.
    let r = r.restart().await;
    settle(WAKE).await;
    assert_eq!(r.texts(), [REFUSED]);
}

#[tokio::test(start_paused = true)]
async fn the_notice_of_a_refused_card_is_not_lost_with_a_restart() {
    let mut r = still("refused-restart");
    r.decide(RUBBISH, "決めた：それで").await;
    r.discord.refuse_sends.store(1, Ordering::SeqCst);
    // Refused while a stop holds back every new message.
    let gate = r.bot.children().clone();
    r.begin();
    settle(1).await;
    gate.set_open(false);
    settle(WAKE).await;
    gate.set_open(true);
    let r = r.restart().await;
    settle(WAKE).await;
    assert_eq!(r.texts(), [REFUSED]);
    assert_eq!(r.states(), ["1 declined"]);
}

#[tokio::test(start_paused = true)]
async fn a_card_that_fails_for_the_moment_comes_later() {
    let r = rig("later");
    r.discord.fail_sends.store(2, Ordering::SeqCst);
    r.decide(RUBBISH, "決めた：それで").await;
    assert_eq!(r.texts(), Vec::<String>::new());
    settle(4 * WAKE).await;
    assert_eq!(r.texts(), [rubbish_card(1)]);
    assert_eq!(r.press(&r.button(KEEP)).await, None);
    assert_eq!(r.states(), ["1 confirmed"]);
}

#[tokio::test(start_paused = true)]
async fn a_refused_edit_leaves_it_confirmed_and_is_made_in_the_least_form() {
    let r = rig("least");
    r.decide(RUBBISH, "決めた：それで").await;
    r.discord.refuse_edits.store(1, Ordering::SeqCst);
    r.press(&r.button(KEEP)).await;
    settle(WAKE).await;
    assert_eq!(r.states(), ["1 confirmed"]);
    let all = r.messages();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].text, "決めごと 1：確認済みです。");
    assert_eq!(all[0].buttons, []);
}

#[tokio::test(start_paused = true)]
async fn a_restart_loses_no_card_and_no_press() {
    let mut r = still("restart");
    // Never sent by the run that wrote it.
    r.decide(RUBBISH, "決めた：それで").await;
    assert_eq!(r.texts(), Vec::<String>::new());
    r = r.restart().await;
    assert_eq!(r.texts(), [rubbish_card(1)]);
    let keep = r.button(KEEP);
    r = r.restart().await;
    settle(WAKE).await;
    assert_eq!(r.texts(), [rubbish_card(1)], "it is not sent again");
    assert_eq!(r.press(&keep).await, None);
    assert_eq!(r.states(), ["1 confirmed"]);
    assert_eq!(r.texts(), [rubbish_body(1, CONFIRMED)]);
}

// ---- the word

#[tokio::test(start_paused = true)]
async fn the_word_comes_before_a_reminder_and_only_at_the_beginning() {
    let r = rig("word");
    r.decide(RUBBISH, "決めた：明日の9時に言って").await;
    assert_eq!(r.texts(), [rubbish_card(1)]);
    assert_eq!(r.rows("SELECT * FROM reminder"), Vec::<String>::new());

    for (n, text) in ["昨日、決めた：これ", "決めたことある？", "決定した"]
        .into_iter()
        .enumerate()
    {
        r.say(text).await;
        assert_eq!(r.messages()[n + 1].text, "an answer", "{text}");
    }
    assert_eq!(r.states(), ["1 draft"]);
    let prompts = r.prompts().len();
    r.say("決めた： ").await;
    assert_eq!(r.prompts().len(), prompts, "nothing to draft from");
    assert!(r.texts()[4].contains("決めたことが書かれていません"));
    assert_eq!(
        r.rows("SELECT id FROM utterance WHERE body = '決めた： '"),
        Vec::<String>::new()
    );
}

// ---- the list

#[tokio::test(start_paused = true)]
async fn the_list_names_both_states_from_the_record_alone() {
    let r = rig("list");
    let none = (true, "決めごとは、まだありません。\n".to_string());
    assert_eq!(kureha(&r.path, &["decisions"]), none);
    r.confirmed().await;
    r.decide(PROGRAM, "決めた：それで").await;
    r.decide(PROGRAM, "決めた：それで").await;
    r.press(&r.button(DROP)).await;
    // The times of the two messages, 14:01 and 14:02 there.
    for (id, minute) in [(1, 1), (2, 2)] {
        r.sql(&format!(
            "UPDATE decision_source SET at = '2026-12-26T05:0{minute}:00Z'
             WHERE decision_id = {id} AND main = 1;"
        ));
    }
    let expected = "決めごと 1\t確認済み\tごみ出しの日\t決めた日 2026-12-26\t2027-03-31 まで\tもと 2026-12-26 14:01 の DM\n\
                    決めごと 2\t未確認\tログの時刻\t決めた日 2026-12-26\t終わりの日なし\tもと 2026-12-26 14:02 の DM\n";
    assert_eq!(
        kureha(&r.path, &["decisions"]),
        (true, expected.to_string())
    );
}

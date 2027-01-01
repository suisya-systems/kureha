//! kureha#453, what the review of its change found of a forget: the calls that were handed a decision's
//! words through an answer that went before the decision are still counted, and one forget that reaches a
//! confirmed decision, a reminder and a waiting morning list deletes nothing before it is given the code,
//! and all of it, with a word on each, after.
//!
//! No makiba, no network, a scripted model; every text is made up.

#[path = "common/decisions.rs"]
mod decisions;

use decisions::*;
use jiff::{Timestamp, ToSpan};

const BAG: &str =
    r#"{"title": "ごみ袋", "what": "ごみ袋は棚に置く", "why": "", "words": [], "until": null}"#;
const BIN: &str = r#"{"title": "ごみ出しの日", "what": "燃えるごみは火曜の朝に出す", "why": "", "words": [], "until": null}"#;
const BOTH: &str = "火曜の朝、棚です\n{W} decision {\"used\":[1,2]}";
const UNRELATED: &str = "火曜の朝\n{W} decision {\"used\":\"unrelated\"}";

/// Not every call that is counted was handed the words themselves.
const MAY: &str = "決めごとの内容が入っていたかもしれない分も、数に入っています。";

fn code(text: &str) -> String {
    let (_, rest) = text.split_once("--and-those ").expect(text);
    rest.split_whitespace().next().unwrap().to_string()
}

/// The lines of `text` that say how many calls were handed the words.
fn calls(text: &str) -> Vec<String> {
    let lines = text.lines().filter(|l| l.starts_with("- model-command"));
    lines.map(str::to_string).collect()
}

/// Decision 1 confirmed and 2 a draft, an answer that rests on both, and a call that was handed that
/// answer alone. An answer's row takes the machine's own time: every call is after it, and all on one day.
async fn two_calls(name: &str) -> (Rig, String) {
    let r = rig(name);
    let day = (Timestamp::now() + 48.hours()).to_string()[..10].to_string();
    let clock = |minutes: i64| r.wall.set(&format!("{day}T03:0{minutes}:00Z"));
    clock(0);
    r.bot.set_history(0, 0);
    r.decide(BIN, "決めた：それで").await;
    assert_eq!(r.press(&r.button(KEEP)).await, None);
    r.decide(BAG, "決めた：それで").await;
    clock(1);
    r.decide(BOTH, "ごみ袋とごみ出しの日は?").await;
    clock(2);
    r.bot.set_history(1, 4000);
    r.decide(UNRELATED, "うん").await;
    let lists = r.rows("SELECT decisions FROM decision_handed ORDER BY id");
    assert_eq!(lists, ["[1,2]", "[1,2]"]);
    (r, format!("- model-command、{day} から {day} まで、2回"))
}

#[tokio::test(start_paused = true)]
async fn a_call_is_counted_also_when_its_answer_went_before_the_decision() {
    for gone in ["not", "with the other", "with the talk"] {
        let (r, two) = two_calls(&format!("carried-{}", gone.replace(' ', "-"))).await;
        match gone {
            "with the other" => {
                assert_eq!(r.press(&r.button(DROP)).await, None);
                assert_eq!(r.states(), ["1 confirmed", "2 declined"]);
            }
            "with the talk" => {
                // The answers alone are from before the time.
                r.sql(
                    "UPDATE utterance SET at = '2000-01-01T00:00:00Z' WHERE who = 'kureha';
                     UPDATE decision_handed SET at = '2000-01-01T00:00:00Z';",
                );
                let (ok, text) = kureha(&r.path, &["forget", "--before", "2000-01-02T00:00:00Z"]);
                assert!(ok, "{text}");
                assert_eq!(r.states(), ["1 confirmed", "2 draft"]);
            }
            _ => {}
        }
        let answers = r.rows("SELECT id FROM utterance WHERE who = 'kureha'");
        assert_eq!(answers.is_empty(), gone != "not");
        let (ok, text) = forget_decision(&r.path, "1");
        assert!(ok, "{text}");
        assert_eq!(calls(&text), [two], "{gone}\n{text}");
    }
}

/// Decision 2 was drafted from an answer that rests on 1, and a call was handed 2 alone.
#[tokio::test(start_paused = true)]
async fn a_call_is_counted_also_when_the_words_came_through_a_later_decision() {
    for keep in [false, true] {
        let r = rig(&format!("through-{keep}"));
        r.wall.set(&(Timestamp::now() + 48.hours()).to_string());
        r.bot.set_history(0, 0);
        r.decide(BIN, "決めた：それで").await;
        assert_eq!(r.press(&r.button(KEEP)).await, None);
        r.decide("火曜の朝\n{W} decision {\"used\":[1]}", "ごみ出しの日は?")
            .await;
        r.bot.set_history(1, 4000);
        r.decide(BAG, "決めた：それで").await;
        let press = r.button(if keep { KEEP } else { DROP });
        r.bot.set_history(0, 0);
        r.wall.set(&(Timestamp::now() + 49.hours()).to_string());
        r.decide("棚です\n{W} decision {\"used\":[2]}", "棚に置く袋は?")
            .await;
        let lists = r.rows("SELECT decisions FROM decision_handed ORDER BY id");
        assert_eq!(lists, ["[1]", "[1,2]"]);
        assert!(!r.prompts().last().unwrap().contains("火曜の朝"));
        assert_eq!(r.press(&press).await, None);

        let forget = ["forget", "--decision", "1"];
        let text = match keep {
            true => {
                let (ok, text) = kureha(&r.path, &forget);
                assert!(!ok, "{text}");
                let code = code(&text);
                kureha(&r.path, &[&forget[..], &["--keep-those", &code]].concat()).1
            }
            false => {
                let (ok, text) = forget_decision(&r.path, "1");
                assert!(ok, "{text}");
                text
            }
        };
        // The first question, the draft and the second question.
        let calls = calls(&text);
        assert!(calls.len() == 1 && calls[0].ends_with("、3回"), "{text}");
        assert!(text.contains(&format!("{}\n{MAY}\n", calls[0])), "{text}");
    }
}

#[tokio::test(start_paused = true)]
async fn one_forget_of_a_decision_a_reminder_and_a_list_asks_first_and_then_takes_all() {
    let r = rig("all-three");
    r.confirmed().await;
    r.sql(
        "UPDATE decision_source SET at = '2000-01-01T00:00:00Z';
         UPDATE utterance SET at = '2000-01-01T00:00:00Z';
         INSERT INTO reminder (id, account, name, body, state, choices, due_at, late, made_at) VALUES
             (1, 1, 'n1', 'WORDS', 'told', '', '2000-01-01T09:00:00Z', 0, '2000-01-01T00:00:00Z');
         INSERT INTO notice (id, state, body, created_at) VALUES
             (900, 'queued', 'a list with WORDS', '2000-01-01T10:00:00Z');
         INSERT INTO list_slot (slot, notice_id) VALUES ('2000-01-01 10:00', 900);
         INSERT INTO reminder_listed (account, notice_id, reminder_id, alone) VALUES (1, 900, 1, 1);",
    );
    let tables = [
        "utterance",
        "decision",
        "decision_source",
        "reminder",
        "reminder_listed",
        "notice",
        "list_slot",
        "event",
    ];
    let all = || tables.map(|t| r.rows(&format!("SELECT * FROM {t}")));
    let was = all();
    let before = ["forget", "--before", "2000-01-02T00:00:00Z"];
    let (ok, text) = kureha(&r.path, &before);
    assert!(!ok && text.contains("まだ何も消していません。"), "{text}");
    assert_eq!(all(), was);

    let code = code(&text);
    let (ok, text) = kureha(&r.path, &[&before[..], &["--and-those", &code]].concat());
    assert!(ok, "{text}");
    for said in [
        "お知らせ 1件も削除しました。",
        "送信中の朝の一覧があれば、それだけは届くことがあります。",
        MAY,
        "- 決めごと 1（確認済み）：ごみ出しの日",
    ] {
        assert!(text.lines().any(|l| l == said), "{said}\n{text}");
    }
    for words in RUBBISH_WORDS.iter().chain(&["WORDS"]) {
        assert_eq!(holding(&r.path, words), Vec::<String>::new(), "{words}");
    }
    // The list is not sent, and its time is free for one without them.
    assert_eq!(
        r.rows("SELECT state FROM notice WHERE id = 900"),
        ["dropped"]
    );
    let slots = r.rows("SELECT slot FROM list_slot WHERE notice_id = 900");
    assert_eq!(slots, Vec::<String>::new());
}

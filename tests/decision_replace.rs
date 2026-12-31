//! kureha#455: a new decision replaces an old one, by the person's press. The call that drafts a decision is
//! handed the few confirmed ones that the search finds and may name one; the card then shows both whole and
//! has three buttons; only the press writes the replacement, while the old one is as the card showed it. An
//! answer gives the new one and says what it replaced.
//!
//! No makiba, no network, a scripted model; every decision is made up: a household's and a program's.

#[path = "common/decisions.rs"]
mod decisions;

use decisions::*;
use kureha::bot::{Incoming, InteractionRef};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;

const SWAP: &str = "置き換える";
const BOTH: &str = "両方残す";
const BEFORE: &str = "🟢 前からある、確認済みの決めごと";
const UNUSABLE: &str = "AI の下書きが決まった形になっていなかったため、使いませんでした。決めごとは何も残していません。もう一度書いてください。";
const OTHER_GONE: &str = "下書きに使った決めごとが記録から消されたため、決めごとは何も残していません。もう一度書いてください。";
const UNWRITTEN: &str = "記録に書けなかったため、何も変えていません。もう一度押してください。";
const CHANGED: &str = "前に見せたときと、消える決めごとが変わっています。\n";
const STATE: &str = "-# 決めごとの記録から";
const UNRELATED: &str = "{W} decision {\"used\":\"unrelated\"}";
/// In the note of an answer's prompt, about older talk.
const OLDER_TALK: &str = "What the conversation below says about it from before may be the replaced \
                          decision: where the two differ, this list holds";

/// 14:05 four days after [`NOW`].
const LATER: &str = "2026-12-30T05:05:00Z";
const DAY: &str = "2026-12-26";
const LATER_DAY: &str = "2026-12-30";

/// One thing that is decided twice.
struct Topic {
    name: &'static str,
    title: &'static str,
    /// What, and why.
    old: (&'static str, &'static str),
    new: (&'static str, &'static str),
    words: &'static [&'static str],
    /// What the person says, and asks in the words of the old one.
    say: &'static str,
    ask: &'static str,
}

const HOUSE: Topic = Topic {
    name: "house",
    title: "ごみ出しの日",
    old: ("燃えるごみは火曜の朝に出す", "月曜の夜は猫が荒らす"),
    new: ("燃えるごみは水曜の朝に出す", "収集の曜日が変わった"),
    words: &["ごみ", "回収"],
    say: "決めた：ごみは水曜の朝に出す",
    ask: "ごみは火曜の朝だっけ",
};
const CODE: Topic = Topic {
    name: "code",
    title: "ログの時刻",
    old: ("ログの時刻は世界標準時で書く", ""),
    new: ("ログの時刻は東京の時刻で書く", "読むのは東京の人だけ"),
    words: &[],
    say: "決めた：ログの時刻は東京で",
    ask: "ログの時刻は世界標準時?",
};

/// The first moment at which `ready` holds as the clock is read.
fn when(r: &Rig, ready: impl Fn() -> bool + Send + 'static, act: Act) {
    fn arm(wall: Arc<Wall>, ready: Box<dyn Fn() -> bool + Send>, act: Act) {
        let next = wall.clone();
        *wall.act.lock().unwrap() = Some(Box::new(move || match ready() {
            true => act(),
            false => arm(next, ready, act),
        }));
    }
    arm(r.wall.clone(), Box::new(ready), act);
}

fn draft(
    title: &str,
    (what, why): (&str, &str),
    words: &[&str],
    until: Option<&str>,
    replaces: Value,
) -> String {
    json!({"title": title, "what": what, "why": why, "words": words, "until": until,
           "replaces": replaces})
    .to_string()
}

impl Topic {
    fn first(&self) -> String {
        draft(self.title, self.old, self.words, None, Value::Null)
    }

    fn second(&self, replaces: i64) -> String {
        draft(self.title, self.new, self.words, None, replaces.into())
    }

    /// The parts of a decision about it on a card, under the line `state`.
    fn body(
        &self,
        id: i64,
        state: &str,
        (what, why): (&str, &str),
        day: &str,
        until: &str,
    ) -> String {
        let why = match why {
            "" => "理由は書かれていません。".to_string(),
            why => format!("> {why}"),
        };
        let words = match self.words {
            [] => "ありません".to_string(),
            words => words.join("、"),
        };
        format!(
            "-# {state}\n## 決めごと {id}：{}\n**決めたこと**\n> {what}\n**理由**\n{why}\n\
             **決めた日** {day}\n**いつまで** {until}\n**探すときの言葉** {words}",
            self.title
        )
    }

    fn old_body(&self, id: i64, state: &str) -> String {
        self.body(id, state, self.old, DAY, NO_END)
    }

    fn new_body(&self, id: i64, state: &str) -> String {
        self.body(id, state, self.new, LATER_DAY, NO_END)
    }

    /// The card of the new decision `id`, which asks about the old one, 1.
    fn both(&self, id: i64) -> String {
        format!(
            "{}\n-# {LOOK}{}{}",
            self.new_body(id, DRAFT),
            self.old_body(1, BEFORE),
            question(id, 1)
        )
    }
}

const NO_END: &str = "終わりの日はありません";

fn question(id: i64, old: i64) -> String {
    format!(
        "決めごと {id} は、決めごと {old} の代わりですか。\n\
         - 「置き換える」：決めごと {id} を残します。決めごと {old} は、もう使いません。\n\
         - 「両方残す」：決めごと {id} を残します。決めごと {old} も、そのまま使います。\n\
         - 「残さない」：決めごと {id} は残しません。決めごと {old} は、そのまま使います。"
    )
}

fn by(new: i64) -> String {
    format!("⚪ 置き換え済み ・ 決めごと {new} に置き換えました")
}

fn anew(id: i64) -> Option<String> {
    Some(format!(
        "カードを出したあとで決めごとの状態が変わったため、決めごと {id} のカードを作り直しました。まだ何も変えていません。カードを見て、もう一度選んでください。"
    ))
}

fn labels(m: &Shown) -> Vec<&str> {
    m.buttons.iter().map(|b| b.0.as_str()).collect()
}

fn none() -> Vec<String> {
    Vec::new()
}

/// The numbers a prompt was handed, in order.
fn handed(prompt: &str) -> Vec<i64> {
    let numbers = prompt.lines().filter_map(|l| {
        let (n, _) = l.strip_prefix("{\"number\":")?.split_once(',')?;
        n.parse().ok()
    });
    numbers.collect()
}

fn used(ids: &[i64]) -> String {
    format!("{{W}} decision {}", json!({ "used": ids }))
}

fn code(text: &str) -> String {
    let (_, rest) = text.split_once("--and-those ").expect(text);
    rest.split_whitespace().next().unwrap().to_string()
}

const LINKS: &str =
    "SELECT new_id, old_id, pressed_at IS NOT NULL FROM decision_replace ORDER BY 1";

impl Rig {
    /// Has the first decision of `topic` kept, on the day of [`NOW`], and goes on to [`LATER`].
    async fn has_old(&self, topic: &Topic) {
        self.bot.set_history(0, 0);
        self.decide(&topic.first(), "決めた：それで").await;
        assert_eq!(self.press(&self.button(KEEP)).await, None);
        self.wall.set(LATER);
    }

    /// The same, and the second one drafted as number 2, in the place of the first.
    async fn asks(&self, topic: &Topic) {
        self.has_old(topic).await;
        self.decide(&topic.second(1), topic.say).await;
    }

    /// The same, and pressed.
    async fn replaced(&self, topic: &Topic) {
        self.asks(topic).await;
        assert_eq!(self.press(&self.on(2, SWAP)).await, None);
        assert_eq!(self.states(), ["1 replaced", "2 confirmed"]);
        self.said_then();
    }

    /// Dates the message of each decision 14:05 on the day it was decided.
    fn said_then(&self) {
        self.sql(
            "UPDATE decision_source SET at = (SELECT decided_on || 'T05:05:00Z' FROM decision d
                                              WHERE d.id = decision_id)
             WHERE main = 1",
        );
    }

    /// The button `label` on message `n`, counted from 1.
    fn on(&self, n: usize, label: &str) -> String {
        let messages = self.messages();
        let message = messages.get(n - 1);
        let found = message.and_then(|m| m.buttons.iter().find(|b| b.0 == label));
        let found = found.unwrap_or_else(|| panic!("no {label} on {n}: {messages:#?}"));
        found.1.clone()
    }

    fn text(&self, n: usize) -> String {
        self.texts()[n - 1].clone()
    }

    fn links(&self) -> Vec<String> {
        self.rows(LINKS)
    }

    /// The decisions named as a source of decision `id`.
    fn sources(&self, id: i64) -> Vec<String> {
        self.rows(&format!(
            "SELECT ref FROM decision_source WHERE decision_id = {id} AND kind = 'decision' ORDER BY ref"
        ))
    }

    fn last_prompt(&self) -> String {
        self.prompts().pop().unwrap()
    }

    /// The frames beneath the answer to `text`, which ends with `end`.
    async fn beneath(&self, end: &str, text: &str) -> Vec<String> {
        let before = self.messages().len();
        self.decide(&format!("はい\n{end}"), text).await;
        let mut sent = self.texts().split_off(before);
        assert_eq!(sent.remove(0).trim_end(), "はい");
        sent
    }

    fn forget(&self, args: &[&str]) -> (bool, String) {
        kureha(&self.path, &[&["forget"], args].concat())
    }

    /// Forgets decision `id` and keeps what may hold its words.
    fn forget_alone(&self, id: &str) {
        let (ok, asked) = self.forget(&["--decision", id]);
        assert!(!ok, "{asked}");
        let (ok, text) = self.forget(&["--decision", id, "--keep-those", &code(&asked)]);
        assert!(ok, "{text}");
    }

    /// The state of each decision in `kureha decisions`.
    fn listed(&self) -> Vec<String> {
        let (ok, text) = kureha(&self.path, &["decisions"]);
        assert!(ok);
        let state = |l: &str| l.split('\t').take(2).collect::<Vec<_>>().join(" ");
        text.lines().map(state).collect()
    }
}

// ---- 1. the draft call and the card

#[tokio::test(start_paused = true)]
async fn the_card_shows_both_whole_with_three_buttons_and_nothing_is_replaced_yet() {
    for topic in [HOUSE, CODE] {
        let r = rig(&format!("card-{}", topic.name));
        r.asks(&topic).await;
        let prompt = r.last_prompt();
        assert_eq!(handed(&prompt), [1]);
        for part in [topic.old.0, topic.old.1, "\"replaces\""] {
            assert!(prompt.contains(part), "{part}: {prompt}");
        }
        assert_eq!(r.messages().len(), 2);
        assert_eq!(r.text(2), topic.both(2));
        assert_eq!(labels(&r.messages()[1]), [SWAP, BOTH, DROP]);
        settle(2 * WAKE).await;
        assert_eq!(r.states(), ["1 confirmed", "2 draft"]);
        assert_eq!(r.links(), ["2 1 0"]);
        assert_eq!(r.listed(), ["決めごと 1 確認済み", "決めごと 2 未確認"]);
        assert_eq!(r.text(1), topic.old_body(1, CONFIRMED));
    }
}

#[tokio::test(start_paused = true)]
async fn a_new_one_with_a_last_day_says_that_the_old_one_does_not_come_back() {
    let r = rig("ends");
    r.has_old(&HOUSE).await;
    let until = Some("2027-01-31");
    let ends = draft(HOUSE.title, HOUSE.new, HOUSE.words, until, 1.into());
    r.decide(&ends, HOUSE.say).await;
    let line = "決めごと 2 は 2027-01-31 で終わります。置き換えると、そのあとも決めごと 1 には戻りません。";
    let end = format!("{}\n{line}", question(2, 1));
    assert!(r.text(2).ends_with(&end), "{}", r.text(2));
}

#[tokio::test(start_paused = true)]
async fn only_a_number_that_was_handed_makes_the_card_ask() {
    let r = rig("numbers");
    r.asks(&HOUSE).await;
    assert_eq!(r.links(), ["2 1 0"]);
    let of = |replaces: Value| draft(HOUSE.title, HOUSE.new, HOUSE.words, None, replaces);
    // The draft 2 is in the record, and was not handed.
    for wrong in [2.into(), 9.into(), "1".into(), json!([1]), json!(1.5)] {
        let before = r.messages().len();
        r.decide(&of(wrong), HOUSE.say).await;
        assert_eq!(r.texts()[before..], [UNUSABLE]);
    }
    assert_eq!(r.states(), ["1 confirmed", "2 draft"]);
    assert_eq!(r.links(), ["2 1 0"]);

    // Null, and left out: the card of a decision that stands alone.
    let mut left_out: Value = serde_json::from_str(&of(Value::Null)).unwrap();
    left_out.as_object_mut().unwrap().remove("replaces");
    for (id, answer) in [(3, of(Value::Null)), (4, left_out.to_string())] {
        r.decide(&answer, HOUSE.say).await;
        let messages = r.messages();
        let last = messages.last().unwrap();
        let alone = format!("{}\n-# {LOOK}", HOUSE.new_body(id, DRAFT));
        assert_eq!(last.text, alone);
        assert_eq!(labels(last), [KEEP, DROP]);
    }
    assert_eq!(r.links(), ["2 1 0"]);
}

#[tokio::test(start_paused = true)]
async fn the_draft_is_handed_those_in_force_alone_and_no_more_than_the_settings_allow() {
    let r = rig("handed");
    r.replaced(&HOUSE).await;
    let gomi = |what: &str, until| draft("ごみ", (what, ""), &[], until, Value::Null);
    let plan = [
        (gomi("ごみ袋は棚に置く", None), true),
        (gomi("ごみ箱は毎週洗う", None), false),
        (gomi("ごみの券は駅で買う", Some("2026-12-30")), true),
        (gomi("ごみの網は春に替える", None), true),
        (
            draft("宿", ("前に決めた宿にする", ""), &[], None, Value::Null),
            true,
        ),
    ];
    for (answer, keep) in plan {
        r.decide(&answer, "決めた：それで").await;
        if keep {
            assert_eq!(r.press(&r.button(KEEP)).await, None);
        }
    }
    let states = ["1 replaced", "2 confirmed", "3 confirmed", "4 draft"];
    assert_eq!(r.states()[..4], states);
    // 5 ends with this day, and is over on the next.
    for (now, limits, expected) in [
        (LATER, (10, 4000), vec![2, 3, 5, 6]),
        ("2026-12-31T05:05:00Z", (10, 4000), vec![2, 3, 6]),
        ("2026-12-31T05:05:00Z", (2, 4000), vec![]),
        ("2026-12-31T05:05:00Z", (1, 4000), vec![]),
    ] {
        r.wall.set(now);
        r.bot.set_decision_limits(limits.0, limits.1);
        let answer = gomi("ごみの話", None);
        r.decide(&answer, "決めた：ごみのこと").await;
        let mut ids = handed(&r.last_prompt());
        assert!(ids.len() <= limits.0);
        ids.sort();
        match expected.is_empty() {
            true => assert_eq!(ids.len(), limits.0),
            false => assert_eq!(ids, expected),
        }
        let last = r.rows("SELECT max(id) FROM decision")[0].parse().unwrap();
        // 2 was drafted with 1 at hand, so that its words may be in 2.
        let mut from: Vec<i64> = ids.clone();
        from.extend(ids.contains(&2).then_some(1));
        from.sort();
        let from: Vec<String> = from.iter().map(i64::to_string).collect();
        assert_eq!(r.sources(last), from);
        let handovers = format!(
            "SELECT count(*) FROM handover WHERE source_table = 'decision'
             AND at = (SELECT max(at) FROM handover) AND source_id IN ({})",
            from.join(",")
        );
        assert_eq!(r.rows(&handovers), [from.len().to_string()]);
    }
    // The opening word is no word to search by, in an earlier message neither.
    r.bot.set_history(10, 4000);
    r.bot.set_decision_limits(10, 4000);
    let car = draft("洗車", ("洗車は月に一度", ""), &[], None, Value::Null);
    r.decide(&car, "決めた：洗車").await;
    assert!(!handed(&r.last_prompt()).contains(&7));
}

// ---- 2. the press that replaces

#[tokio::test(start_paused = true)]
async fn the_press_keeps_the_new_one_in_the_place_of_the_old() {
    for topic in [HOUSE, CODE] {
        let r = rig(&format!("swap-{}", topic.name));
        r.replaced(&topic).await;
        assert_eq!(r.links(), ["2 1 1"]);
        let new = format!(
            "{}\n-# 決めごと 1 を置き換えました。",
            topic.new_body(2, CONFIRMED)
        );
        assert_eq!(r.texts(), [topic.old_body(1, &by(2)), new]);
        assert!(r.messages().iter().all(|m| m.buttons.is_empty()));
        let listed = [
            "決めごと 1 置き換え済み（決めごと 2）",
            "決めごと 2 確認済み（決めごと 1 を置き換え）",
        ];
        assert_eq!(r.listed(), listed);
        let events =
            "SELECT ref, detail FROM event WHERE kind = 'decision' ORDER BY id DESC LIMIT 2";
        let mut events = r.rows(events);
        events.sort();
        assert_eq!(events, ["decision@1 replaced", "decision@2 confirmed"]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_replacement_is_written_whole_or_not_at_all_and_can_be_pressed_again() {
    let r = rig("whole");
    r.asks(&HOUSE).await;
    let press = r.on(2, SWAP);
    for of in [
        "UPDATE OF state ON decision WHEN NEW.state = 'replaced'",
        "UPDATE OF state ON decision WHEN NEW.state = 'confirmed'",
        "UPDATE OF pressed_at ON decision_replace",
    ] {
        r.sql(&format!(
            "CREATE TRIGGER fails BEFORE {of} BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;"
        ));
        assert_eq!(r.press(&press).await.as_deref(), Some(UNWRITTEN), "{of}");
        r.sql("DROP TRIGGER fails;");
        assert_eq!(r.states(), ["1 confirmed", "2 draft"]);
        assert_eq!(r.links(), ["2 1 0"]);
        assert_eq!(r.text(2), HOUSE.both(2));
    }
    // After a restart, and at a closed gate: it hands nothing out.
    let r = r.restart().await;
    r.say("stop").await;
    assert_eq!(r.press(&press).await, None);
    assert_eq!(r.states(), ["1 replaced", "2 confirmed"]);
    let said = r.press(&press).await.unwrap();
    assert!(
        said.starts_with("決めごと 2 は、もう確認済みです。"),
        "{said}"
    );
}

// ---- 3. the other two

#[tokio::test(start_paused = true)]
async fn keeping_both_or_the_old_one_alone_leaves_the_old_one_as_it_is() {
    for topic in [HOUSE, CODE] {
        let row = "SELECT * FROM decision WHERE id = 1";
        for (label, state) in [(BOTH, "2 confirmed"), (DROP, "2 declined")] {
            let r = rig(&format!("other-{}-{}", topic.name, &state[2..]));
            r.asks(&topic).await;
            let was = r.rows(row);
            assert_eq!(r.press(&r.on(2, label)).await, None);
            assert_eq!(r.states(), ["1 confirmed", state]);
            assert_eq!(r.rows(row), was);
            assert_eq!(r.links(), none());
            let card = match label {
                BOTH => topic.new_body(2, CONFIRMED),
                _ => bare_card(2, DECLINED),
            };
            assert_eq!(r.texts(), [topic.old_body(1, CONFIRMED), card]);
            if label == BOTH {
                assert_eq!(r.listed(), ["決めごと 1 確認済み", "決めごと 2 確認済み"]);
            }
        }
    }
}

// ---- 4. the old one is not as the card showed it

#[tokio::test(start_paused = true)]
async fn a_second_draft_about_the_same_old_one_replaces_nothing_until_its_card_is_made_anew() {
    for label in [SWAP, BOTH] {
        let r = rig(&format!("two-{}", label == SWAP));
        r.asks(&HOUSE).await;
        for _ in 0..2 {
            r.decide(&HOUSE.second(1), HOUSE.say).await;
        }
        assert_eq!(r.links(), ["2 1 0", "3 1 0", "4 1 0"]);
        assert_eq!(r.press(&r.on(2, SWAP)).await, None);
        // The drafts that ask about it are not what replaced it.
        assert_eq!(r.listed()[0], "決めごと 1 置き換え済み（決めごと 2）");
        let states = ["1 replaced", "2 confirmed", "3 draft", "4 draft"];
        assert_eq!(r.states(), states);

        let before = r.on(3, label);
        assert_eq!(r.press(&before).await, anew(3));
        assert_eq!(r.states(), states);
        assert_eq!(r.links(), ["2 1 1", "3 2 0", "4 1 0"]);
        let card = format!(
            "{}\n-# {LOOK}{}{}",
            HOUSE.new_body(3, DRAFT),
            HOUSE.new_body(2, BEFORE),
            question(3, 2)
        );
        assert_eq!(r.text(3), card);
        // Its words are on this card now.
        assert_eq!(r.sources(3), ["1", "2"]);
        let said = r.press(&before).await.unwrap();
        assert!(said.starts_with("このボタンはもう使えません。"), "{said}");
        assert_eq!(r.states(), states);

        assert_eq!(r.press(&r.on(3, label)).await, None);
        let second = match label {
            SWAP => "2 replaced",
            _ => "2 confirmed",
        };
        assert_eq!(r.states(), ["1 replaced", second, "3 confirmed", "4 draft"]);
    }
}

#[tokio::test(start_paused = true)]
async fn with_what_replaced_the_old_one_forgotten_the_card_asks_nothing_any_more() {
    let r = rig("first-forgotten");
    r.asks(&HOUSE).await;
    r.decide(&HOUSE.second(1), HOUSE.say).await;
    assert_eq!(r.press(&r.on(2, SWAP)).await, None);
    let (ok, text) = r.forget(&["--decision", "2"]);
    assert!(ok, "{text}");
    assert_eq!(r.press(&r.on(3, SWAP)).await, anew(3));
    let alone = format!("{}\n-# {LOOK}", HOUSE.new_body(3, DRAFT));
    assert_eq!(r.text(3), alone);
    assert_eq!(labels(&r.messages()[2]), [KEEP, DROP]);
    assert_eq!(r.press(&r.on(3, KEEP)).await, None);
    assert_eq!(r.states(), ["1 replaced", "3 confirmed"]);
}

#[tokio::test(start_paused = true)]
async fn a_card_held_past_a_last_day_replaces_nothing() {
    let last = Some("2026-12-31");
    for (n, (old, new)) in [(last, None), (None, last)].into_iter().enumerate() {
        let r = rig(&format!("past-{n}"));
        r.bot.set_history(0, 0);
        let first = draft(HOUSE.title, HOUSE.old, HOUSE.words, old, Value::Null);
        r.decide(&first, "決めた：それで").await;
        r.press(&r.button(KEEP)).await;
        r.wall.set(LATER);
        let second = draft(HOUSE.title, HOUSE.new, HOUSE.words, new, 1.into());
        r.decide(&second, HOUSE.say).await;
        let press = r.on(2, SWAP);
        // The first moment after that day.
        r.wall.set("2026-12-31T15:00:00Z");
        assert_eq!(r.press(&press).await, anew(2));
        assert_eq!(r.states(), ["1 confirmed", "2 draft"]);
        assert_eq!(r.links(), none());
        assert_eq!(labels(&r.messages()[1]), [KEEP, DROP]);
        assert!(!r.text(2).contains(HOUSE.old.0), "{}", r.text(2));
    }
}

#[tokio::test(start_paused = true)]
async fn a_press_on_the_last_day_counts_though_it_is_taken_after_midnight() {
    let r = rig("midnight");
    r.bot.set_history(0, 0);
    let last = Some("2026-12-31");
    let first = draft(CODE.title, CODE.old, CODE.words, last, Value::Null);
    r.decide(&first, "決めた：それで").await;
    r.press(&r.button(KEEP)).await;
    r.wall.set("2026-12-31T14:59:59Z");
    r.decide(&CODE.second(1), CODE.say).await;
    let press = Incoming::Button {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id: 990,
            token: "t990".to_string(),
        },
        custom_id: r.on(2, SWAP),
    };
    let task = r.bot.handle(press);
    r.wall.set("2026-12-31T15:00:01Z");
    task.await.unwrap();
    settle(3).await;
    assert_eq!(r.states(), ["1 replaced", "2 confirmed"]);
}

/// The answer to an edit is of the card as it was: made anew since, the draft is not ended by it.
#[tokio::test(start_paused = true)]
async fn a_refusal_of_the_card_before_ends_no_draft() {
    let r = rig("late-refusal");
    r.asks(&HOUSE).await;
    r.decide(&HOUSE.second(1), HOUSE.say).await;
    assert_eq!(r.press(&r.on(2, SWAP)).await, None);
    let press = r.on(3, SWAP);
    r.discord.refuse_edits.store(1, Ordering::SeqCst);
    let (discord, path) = (r.discord.clone(), r.path.clone());
    let refused = move || discord.refuse_edits.load(Ordering::SeqCst) == 0;
    let again = Box::new(move || {
        let conn = kureha::store::open(&path).unwrap();
        conn.execute_batch(
            "UPDATE decision SET name = substr(name, 1, instr(name, '.')) || 'anew', drawn = ''
             WHERE id = 3",
        )
        .unwrap();
    });
    when(&r, refused, again);
    assert_eq!(r.press(&press).await, anew(3));
    settle(2 * WAKE).await;
    assert!(r.wall.act.lock().unwrap().is_none(), "it was made anew");
    assert_eq!(r.states(), ["1 replaced", "2 confirmed", "3 draft"]);
    assert!(r.on(3, SWAP).ends_with(".anew"));
    assert_eq!(r.press(&r.on(3, SWAP)).await, None);
    assert_eq!(r.states(), ["1 replaced", "2 replaced", "3 confirmed"]);

    // With no such luck it ends, and no card keeps its words.
    r.decide(&HOUSE.second(3), HOUSE.say).await;
    r.decide(&HOUSE.second(3), HOUSE.say).await;
    assert_eq!(r.press(&r.on(4, SWAP)).await, None);
    r.discord.refuse_edits.store(1, Ordering::SeqCst);
    assert_eq!(r.press(&r.on(5, SWAP)).await, anew(5));
    settle(WAKE).await;
    assert_eq!(r.states()[4], "5 declined");
    assert_eq!(r.text(5), bare_card(5, DECLINED));
    assert_eq!(r.messages().len(), 6);
    let told = "決めごとのカードを Discord が受け付けなかったため";
    assert!(r.text(6).starts_with(told), "{}", r.text(6));
}

// ---- 5. the answer

/// Decision `id` beneath an answer.
fn named(topic: &Topic, id: i64, day: &str, state: &str) -> String {
    format!(
        "決めごと {id}：{}\n決めた日 {day} ・ もと {day} 14:05 の DM ・ {state}",
        topic.title
    )
}

#[tokio::test(start_paused = true)]
async fn an_answer_gives_the_new_one_and_says_what_it_replaced() {
    for topic in [HOUSE, CODE] {
        let r = rig(&format!("answer-{}", topic.name));
        r.replaced(&topic).await;
        let frame = r.beneath(&used(&[2]), topic.ask).await;
        let new = named(&topic, 2, LATER_DAY, "🟢 確認済み");
        let line = "決めごと 1（決めた日 2026-12-26）を置き換えました";
        assert_eq!(frame, [format!("{STATE}\n{new}\n{line}")]);
        let prompt = r.last_prompt();
        assert_eq!(handed(&prompt), [2]);
        assert!(prompt.contains(topic.new.0), "{prompt}");
        assert!(!prompt.contains(topic.old.0), "{prompt}");
        let fact = "\"replaces\":{\"number\":1,\"decided_on\":\"2026-12-26\"}";
        assert!(prompt.contains(fact), "{prompt}");
        assert!(!prompt.contains("no_longer_holds"), "{prompt}");

        // The new one is forgotten: the old one does not come back.
        let (ok, text) = r.forget(&["--decision", "2"]);
        assert!(ok, "{text}");
        let stays = "決めごと 1 は、置き換え済みのままです。また使うときは、もう一度「決めた：」で書いてください。\n";
        assert!(text.contains(stays), "{text}");
        settle(WAKE).await;
        assert_eq!(r.states(), ["1 replaced"]);
        let listed = ["決めごと 1 置き換え済み（決めごと 2 は忘れました）"];
        assert_eq!(r.listed(), listed);
        let frame = r.beneath(&used(&[1]), topic.ask).await;
        let old = named(&topic, 1, DAY, "⚪ 置き換え済み（いまは使いません）");
        assert_eq!(frame, [format!("{STATE}\n{old}")]);
        let prompt = r.last_prompt();
        assert_eq!(handed(&prompt), [1]);
        assert!(prompt.contains("\"no_longer_holds\":true"), "{prompt}");
    }
}

/// 1 replaced by 2, and 2 by 3.
async fn three(name: &str) -> Rig {
    let r = rig(name);
    r.replaced(&HOUSE).await;
    let third = ("燃えるごみは木曜の朝に出す", "また変わった");
    let third = draft(HOUSE.title, third, HOUSE.words, None, 2.into());
    r.decide(&third, "決めた：ごみは木曜の朝に出す").await;
    r
}

#[tokio::test(start_paused = true)]
async fn one_in_the_middle_is_out_of_force_and_replaced_another() {
    let r = three("both-facts").await;
    assert_eq!(r.press(&r.on(3, SWAP)).await, None);
    r.said_then();
    r.beneath(UNRELATED, HOUSE.ask).await;
    assert_eq!(handed(&r.last_prompt()), [3]);
    let (ok, text) = r.forget(&["--decision", "3"]);
    assert!(ok, "{text}");
    let frame = r.beneath(&used(&[2]), HOUSE.ask).await;
    let state = "⚪ 置き換え済み（いまは使いません）";
    let line = "決めごと 1（決めた日 2026-12-26）を置き換えました";
    let two = named(&HOUSE, 2, LATER_DAY, state);
    assert_eq!(frame, [format!("{STATE}\n{two}\n{line}")]);
    let prompt = r.last_prompt();
    assert_eq!(handed(&prompt), [2]);
    let facts =
        "\"replaces\":{\"number\":1,\"decided_on\":\"2026-12-26\"},\"no_longer_holds\":true";
    assert!(prompt.contains(facts), "{prompt}");
}

#[tokio::test(start_paused = true)]
async fn after_a_forget_in_the_middle_nothing_says_a_replacement_that_was_not_pressed() {
    let r = three("middle").await;
    // The cards still wait for their edit as it is forgotten.
    r.discord.fail_edits.store(true, Ordering::SeqCst);
    assert_eq!(r.press(&r.on(3, SWAP)).await, None);
    r.forget_alone("2");
    r.discord.fail_edits.store(false, Ordering::SeqCst);
    settle(3700).await;
    assert_eq!(r.states(), ["1 replaced", "3 confirmed"]);
    assert_eq!(r.links(), ["2 1 1"]);
    assert_eq!(r.text(1), HOUSE.old_body(1, &by(2)));
    assert!(!r.text(3).contains("置き換え"), "{}", r.text(3));
    let listed = [
        "決めごと 1 置き換え済み（決めごと 2 は忘れました）",
        "決めごと 3 確認済み",
    ];
    assert_eq!(r.listed(), listed);
}

#[tokio::test(start_paused = true)]
async fn the_prompt_says_that_older_talk_may_be_the_replaced_one() {
    let r = rig("older-talk");
    r.has_old(&HOUSE).await;
    r.decide(&format!("火曜の朝です\n{}", used(&[1])), HOUSE.ask)
        .await;
    assert!(!r.last_prompt().contains(OLDER_TALK));
    r.decide(&HOUSE.second(1), HOUSE.say).await;
    assert_eq!(r.press(&r.button(SWAP)).await, None);
    r.bot.set_history(10, 4000);
    r.beneath(&used(&[2]), HOUSE.ask).await;
    let prompt = r.last_prompt();
    assert!(prompt.contains("kureha: 火曜の朝です"), "{prompt}");
    let at = |part: &str| prompt.find(part).expect(part);
    assert!(at(OLDER_TALK) < at("kureha: 火曜の朝です"));
}

#[tokio::test(start_paused = true)]
async fn one_replaced_while_the_answer_is_written_is_shown_as_replaced() {
    let r = rig("meanwhile");
    r.asks(&HOUSE).await;
    r.said_then();
    let path = r.path.clone();
    // As the press writes it: the model's answer is not there yet.
    *r.model.during.lock().unwrap() = Some(Box::new(move || {
        let conn = kureha::store::open(&path).unwrap();
        conn.execute_batch(
            "BEGIN;
             UPDATE decision SET state = 'confirmed', confirmed_at = made_at WHERE id = 2;
             UPDATE decision SET state = 'replaced' WHERE id = 1;
             UPDATE decision_replace SET pressed_at = '2026-12-30T05:06:00Z' WHERE new_id = 2;
             COMMIT;",
        )
        .unwrap();
    }));
    let frame = r.beneath(&used(&[1]), HOUSE.ask).await;
    let state = "⚪ 置き換え済み（いまは決めごと 2 を使います）";
    let old = named(&HOUSE, 1, DAY, state);
    assert_eq!(frame, [format!("{STATE}\n{old}")]);
}

// ---- 6. the forget

#[tokio::test(start_paused = true)]
async fn a_draft_is_not_kept_when_one_that_it_was_handed_was_forgotten_meanwhile() {
    let r = rig("during");
    r.has_old(&HOUSE).await;
    // The same with none named: its words were in the call.
    for answer in [
        HOUSE.second(1),
        draft(HOUSE.title, HOUSE.new, HOUSE.words, None, Value::Null),
    ] {
        let path = r.path.clone();
        *r.model.during.lock().unwrap() = Some(Box::new(move || {
            let forgets = ["forget", "--decision"];
            let conn = rusqlite::Connection::open(&path).unwrap();
            let newest = "SELECT CAST(max(id) AS TEXT) FROM decision";
            let id: String = conn.query_row(newest, [], |r| r.get(0)).unwrap();
            assert!(kureha(&path, &[&forgets[..], &[&id]].concat()).0);
        }));
        let before = r.messages().len();
        r.decide(&answer, HOUSE.say).await;
        assert_eq!(r.texts()[before..], [OTHER_GONE]);
        settle(WAKE).await;
        r.nothing_kept();
        assert_eq!(r.links(), none());
        r.decide(&HOUSE.first(), "決めた：それで").await;
        assert_eq!(r.press(&r.button(KEEP)).await, None);
    }
}

#[tokio::test(start_paused = true)]
async fn a_forget_of_the_old_one_names_the_new_one_and_goes_on_with_the_code_alone() {
    for topic in [HOUSE, CODE] {
        for choice in ["--and-those", "--keep-those"] {
            let r = rig(&format!("forget-{}{choice}", topic.name));
            r.replaced(&topic).await;
            assert_eq!(r.sources(2), ["1"]);
            let (ok, asked) = r.forget(&["--decision", "1"]);
            let first = code(&asked);
            let nothing = "まだ何も消していません。\n";
            assert!(!ok && asked.starts_with(nothing), "{asked}");
            let new = format!("- 決めごと 2（確認済み）：{}\n", topic.title);
            assert!(asked.contains(&new), "{asked}");
            assert_eq!(r.states(), ["1 replaced", "2 confirmed"]);
            assert_eq!(r.links(), ["2 1 1"]);

            // Another one was drafted with it at hand since, and kept beside it.
            let other = draft(topic.title, ("別の話", ""), &[], None, 2.into());
            r.decide(&other, topic.say).await;
            assert_eq!(r.sources(3), ["1", "2"]);
            assert_eq!(r.press(&r.on(3, BOTH)).await, None);
            let (ok, asked) = r.forget(&["--decision", "1", choice, &first]);
            let second = code(&asked);
            assert!(!ok && asked.starts_with(CHANGED), "{asked}");
            assert!(asked.contains(&new) && first != second, "{asked}");
            assert_eq!(r.states().len(), 3);

            let (ok, text) = r.forget(&["--decision", "1", choice, &second]);
            assert!(ok, "{text}");
            settle(WAKE).await;
            assert_eq!(r.links(), none());
            assert_eq!(holding(&r.path, topic.old.0), none());
            assert_eq!(r.text(1), bare_card(1, FORGOTTEN));
            assert_eq!(r.messages().len(), 3, "no DM is owed: {:?}", r.texts());
            if choice == "--and-those" {
                assert_eq!(r.states(), none());
                assert_eq!(r.text(2), bare_card(2, FORGOTTEN));
                continue;
            }
            assert_eq!(r.states(), ["2 confirmed", "3 confirmed"]);
            assert_eq!(r.listed(), ["決めごと 2 確認済み", "決めごと 3 確認済み"]);
            r.beneath(UNRELATED, topic.ask).await;
            assert!(!r.last_prompt().contains("\"replaces\":"));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_draft_that_shows_the_forgotten_one_goes_without_a_question() {
    let r = rig("draft-goes");
    r.asks(&HOUSE).await;
    let (ok, text) = r.forget(&["--decision", "1"]);
    assert!(ok, "{text}");
    settle(WAKE).await;
    assert_eq!(r.states(), none());
    assert_eq!(r.links(), none());
    let bare = [1, 2].map(|id| bare_card(id, FORGOTTEN));
    assert_eq!(r.texts(), bare);
}

// ---- 7. what does not fit, and what kureha cannot change

#[tokio::test(start_paused = true)]
async fn two_that_do_not_fit_on_one_card_get_two_buttons_and_the_reason() {
    // Escaped, each is two characters: too many. A rare one is four bytes: too many of these. The longest
    // there is in everyday Japanese fits.
    for (n, (c, rare, fits)) in [("*", 0, false), ("あ", 120, false), ("あ", 0, true)]
        .into_iter()
        .enumerate()
    {
        let r = rig(&format!("long-{n}"));
        r.bot.set_history(0, 0);
        let part = format!("{}{}", "𠮷".repeat(rare), c.repeat(500 - rare));
        let word = c.repeat(30);
        let words = [word.as_str(); 10];
        let title = format!("ごみ{}", c.repeat(78));
        let until = Some("2027-01-31");
        let of = |replaces| draft(&title, (&part, &part), &words, until, replaces);
        r.decide(&of(Value::Null), "決めた：それで").await;
        assert_eq!(r.press(&r.button(KEEP)).await, None);
        r.decide(&of(1.into()), "決めた：ごみのこと").await;
        let card = r.messages()[1].clone();
        let why = "決めごと 1 の代わりかもしれませんが、両方を1枚に出せないため、置き換えは選べません。「残す」を押すと、両方が残ります。";
        assert_eq!(card.text.contains(why), !fits, "{}", card.text);
        if fits {
            assert_eq!(labels(&card), [SWAP, BOTH, DROP]);
            continue;
        }
        assert_eq!(labels(&card), [KEEP, DROP]);
        if rare > 0 {
            // Not for the characters: both sides are within what one message may hold.
            assert!(2 * card.text.encode_utf16().count() < 4000);
        }
        // No press can replace what was not shown.
        let swap = r.on(2, KEEP).replace(":keep:", ":swap:");
        assert!(r.press(&swap).await.is_some());
        assert_eq!(r.states(), ["1 confirmed", "2 draft"]);
        assert_eq!(r.press(&r.on(2, KEEP)).await, None);
        assert_eq!(r.states(), ["1 confirmed", "2 confirmed"]);
        assert_eq!(r.links(), none());
    }
}

/// The DM on the new one's card, which may show the old one's words still.
fn left() -> String {
    format!("決めごと 2：確認済みです。\n{LEFT}")
}

#[tokio::test(start_paused = true)]
async fn a_card_that_is_not_known_is_told_of_when_the_old_one_is_forgotten() {
    let r = rig("left-lost");
    r.has_old(&HOUSE).await;
    r.discord.lose_sends.store(1, Ordering::SeqCst);
    r.decide(&HOUSE.second(1), HOUSE.say).await;
    settle(WAKE).await;
    assert_eq!(r.texts()[1..], [HOUSE.both(2), HOUSE.both(2)]);
    assert_eq!(r.press(&r.on(3, SWAP)).await, None);
    r.say("stop").await;
    let count = r.messages().len();
    r.forget_alone("1");
    settle(WAKE).await;
    assert_eq!(r.messages().len(), count);
    let r = r.restart().await;
    r.say("resume").await;
    settle(2 * WAKE).await;
    let told = r.texts().into_iter().filter(|t| *t == left());
    assert_eq!(told.count(), 1, "{:?}", r.texts());
    assert_eq!(r.states(), ["2 confirmed"]);
}

#[tokio::test(start_paused = true)]
async fn a_card_whose_edit_keeps_failing_is_told_of_and_changed_all_the_same() {
    let r = rig("left-failing");
    r.asks(&HOUSE).await;
    r.discord.fail_edits.store(true, Ordering::SeqCst);
    assert_eq!(r.press(&r.on(2, SWAP)).await, None);
    r.forget_alone("1");
    let r = r.restart().await;
    settle(2 * WAKE).await;
    // While it fails, and once.
    assert_eq!(r.text(2), HOUSE.both(2));
    assert_eq!(r.texts()[2..], [left()]);
    r.discord.fail_edits.store(false, Ordering::SeqCst);
    settle(3700).await;
    assert_eq!(r.text(2), HOUSE.new_body(2, CONFIRMED));
    assert_eq!(r.text(1), bare_card(1, FORGOTTEN));
    assert_eq!(r.messages().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_card_that_discord_refused_to_change_is_told_of_again_at_the_forget() {
    let r = rig("left-refused");
    r.asks(&HOUSE).await;
    // Both cards, in both forms.
    r.discord.refuse_edits.store(4, Ordering::SeqCst);
    assert_eq!(r.press(&r.on(2, SWAP)).await, None);
    settle(2 * WAKE).await;
    assert_eq!(r.text(2), HOUSE.both(2));
    let one = format!("決めごと 1：置き換え済みです。\n{LEFT}");
    assert_eq!(r.texts()[2..], [one, left()]);
    let r = r.restart().await;
    r.forget_alone("1");
    settle(2 * WAKE).await;
    assert_eq!(r.texts()[4..], [left()]);
    assert_eq!(r.states(), ["2 confirmed"]);
}

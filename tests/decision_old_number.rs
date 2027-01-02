//! kureha#482: after an older copy of the record was put back, the number of a decision can be another
//! one's. `kureha forget --decision` shows which decision has the number now, and deletes it only with the
//! code that it shows with it.
//!
//! The forget is the built program. No makiba, no network, a scripted model; every decision is made up.

#[path = "common/decisions.rs"]
mod decisions;

use decisions::*;

const CHANGED: &str = "前に見せたときと、消える決めごとが変わっています。\n";
const NUMBERS: &str = "いまの番号は `kureha decisions` で見られます。";
const DECIDED: &str = "決めた：それで";

/// [`RUBBISH`] with another rule.
const OTHER_DAY: &str = r#"{"title": "ごみ出しの日", "what": "燃えるごみは木曜の朝に出す\n袋は透明",
    "why": "月曜の夜は猫が荒らす", "words": ["ごみ", "回収"], "until": "2027-03-31"}"#;
/// Drafted after [`BAG_SAID`], so with [`RUBBISH`] at hand.
const BAG: &str =
    r#"{"title": "ごみ袋", "what": "ごみ袋は棚に置く", "why": "", "words": [], "until": null}"#;
const NET: &str =
    r#"{"title": "ごみの網", "what": "網をかける", "why": "", "words": [], "until": null}"#;
const BAG_SAID: &str = "決めた：ごみ出しの日のごみの話、それで";

// What the question says of each.
const TUESDAY: &str = "- 決めごと 1（確認済み）：ごみ出しの日\n  決めたこと：\n  > 燃えるごみは火曜の朝に出す\n  決めた日 2026-12-26、2027-03-31 まで、もと 2026-12-26 14:05 の DM\n";
const THURSDAY: &str = "- 決めごと 1（確認済み）：ごみ出しの日\n  決めたこと：\n  > 燃えるごみは木曜の朝に出す\n  > 袋は透明\n  決めた日 2026-12-26、2027-03-31 まで、もと 2026-12-26 14:05 の DM\n";
const LOG_KEPT: &str = "- 決めごと 1（確認済み）：ログの時刻\n  決めたこと：\n  > ログの時刻は世界標準時で書く\n  決めた日 2026-12-26、終わりの日なし、もと 2026-12-26 14:05 の DM\n";
const LOG_DRAFT: &str = "- 決めごと 1（未確認）：ログの時刻\n  決めたこと：\n  > ログの時刻は世界標準時で書く\n  決めた日 2026-12-26、終わりの日なし、もと 2026-12-26 14:05 の DM\n";

/// Has the model draft `answer`, and presses for it where `kept`.
async fn add(r: &Rig, answer: &str, said: &str, kept: bool) {
    // No turn but the one that is said, so that nothing else ties two decisions.
    r.bot.set_history(0, 0);
    r.decide(answer, said).await;
    if kept {
        assert_eq!(r.press(&r.button(KEEP)).await, None);
    }
    // A turn's row takes the machine's own time; the question says the minute.
    r.sql(&format!(
        "UPDATE decision_source SET at = '{NOW}' WHERE main = 1;"
    ));
}

/// Every row of every table.
fn all(r: &Rig) -> Vec<Vec<String>> {
    let tables = r.rows("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name");
    let table = |t: &String| r.rows(&format!("SELECT * FROM {t}"));
    tables.iter().map(table).collect()
}

/// Every word and time of each decision, but not its name.
fn alike(r: &Rig) -> Vec<String> {
    r.rows(
        "SELECT id, title, what, why, words, decided_on, until_day, state, made_at, confirmed_at
         FROM decision ORDER BY id",
    )
}

fn head(shown: &str) -> String {
    format!(
        "まだ何も消していません。\n決めごと 1 は、いまの記録では次のものです：\n{shown}\
         古い記録に戻したあとは、前に見た番号が別の決めごとのものになっていることがあります。消したいものかどうか、題と決めたことを確かめてください。\n"
    )
}

/// The question for decision 1 alone, with the lines on `drafts`.
fn question(shown: &str, drafts: &str, code: &str) -> String {
    format!(
        "{}{drafts}この決めごとを消すときは、次のように打ってください：\n  \
         kureha forget --decision 1 --this {code}\n\
         違うときは、何も打たなくてかまいません。{NUMBERS}\n",
        head(shown)
    )
}

/// The question where the confirmed decision 2, [`BAG`], would go too.
fn question_of_two(code: &str) -> String {
    format!(
        "{}決めごと 1 を見て書いた kureha の答えも消します。そのあとの会話から残した、確認済みの決めごとが 1件あります：\n\
         - 決めごと 2（確認済み）：ごみ袋\n\
         決めごと 1 の内容が、この中に入っているかもしれません。\n\
         これらも一緒に消すときは、次のように打ってください：\n  \
         kureha forget --decision 1 --and-those {code}\n\
         これらを残して、決めごと 1 と答えだけを消すときは、次のように打ってください：\n  \
         kureha forget --decision 1 --keep-those {code}\n\
         違うときは、何も打たなくてかまいません。{NUMBERS}\n",
        head(TUESDAY)
    )
}

/// Types `args` after `kureha forget --decision 1`, which is to delete nothing and to ask: the question.
fn asks(r: &Rig, args: &[&str]) -> String {
    let was = all(r);
    let (text, err, code) = ran(&r.path, &[&["forget", "--decision", "1"], args].concat());
    assert_eq!(
        (err.as_str(), code),
        ("kureha: まだ何も消していません。\n", 1),
        "{text}"
    );
    assert_eq!(all(r), was, "{text}");
    text
}

/// The code of the command with `word` in `text`.
fn code(text: &str, word: &str) -> String {
    let code = given(text, word).last().unwrap().to_string();
    let plain = |c: char| c.is_ascii_digit() || ('a'..='f').contains(&c);
    assert!(code.len() == 10 && code.chars().all(plain), "{code}");
    code
}

#[tokio::test(start_paused = true)]
async fn an_old_number_shows_the_decision_that_has_it_now_and_deletes_nothing() {
    for (n, (answer, kept, shown)) in [
        (PROGRAM, true, LOG_KEPT),
        (PROGRAM, false, LOG_DRAFT),
        (OTHER_DAY, true, THURSDAY),
    ]
    .into_iter()
    .enumerate()
    {
        let r = rig(&format!("old-{n}"));
        let copy = r.copy();
        add(&r, RUBBISH, DECIDED, true).await;
        let first = asks(&r, &[]);
        let old = code(&first, "--this");
        assert_eq!(first, question(TUESDAY, "", &old));

        let r = r.put_back(&copy).await;
        assert_eq!(r.states(), Vec::<String>::new());
        add(&r, answer, DECIDED, kept).await;
        let text = asks(&r, &[]);
        let new = code(&text, "--this");
        assert_ne!(old, new);
        assert_eq!(text, question(shown, "", &new));
        // The whole old command.
        let again = asks(&r, &["--this", &old]);
        assert_eq!(again, format!("{CHANGED}{text}"));
    }
}

#[tokio::test(start_paused = true)]
async fn an_old_code_is_not_of_a_decision_that_is_alike_in_every_word_and_time() {
    let r = rig("alike");
    let copy = r.copy();
    add(&r, RUBBISH, DECIDED, true).await;
    let (old, was) = (code(&asks(&r, &[]), "--this"), alike(&r));
    let r = r.put_back(&copy).await;
    add(&r, RUBBISH, DECIDED, true).await;
    assert_eq!(alike(&r), was);
    let text = asks(&r, &["--this", &old]);
    let new = code(&text, "--this");
    assert_eq!(text, format!("{CHANGED}{}", question(TUESDAY, "", &new)));

    // The same of one that would go too.
    let r = rig("alike-along");
    add(&r, RUBBISH, DECIDED, true).await;
    let copy = r.copy();
    add(&r, BAG, BAG_SAID, true).await;
    let (old, was) = (code(&asks(&r, &[]), "--and-those"), alike(&r));
    let r = r.put_back(&copy).await;
    add(&r, BAG, BAG_SAID, true).await;
    assert_eq!(alike(&r), was);
    for word in ["--and-those", "--keep-those"] {
        let text = asks(&r, &[word, &old]);
        let new = code(&text, word);
        assert_eq!(text, format!("{CHANGED}{}", question_of_two(&new)));
    }
}

#[tokio::test(start_paused = true)]
async fn the_printed_command_deletes_the_decision_that_was_shown_and_no_other() {
    let r = rig("right");
    add(&r, RUBBISH, DECIDED, true).await;
    add(&r, PROGRAM, "決めた：時刻の話", true).await;
    let text = asks(&r, &[]);
    assert_eq!(
        text,
        question(TUESDAY, "", &code(&text, "--this")),
        "the other one does not go"
    );
    let (done, err, code) = ran(&r.path, &given(&text, "--this"));
    assert_eq!((err.as_str(), code), ("", 0), "{done}");
    let gone = "決めごとを消しました：\n- 決めごと 1（確認済み）：ごみ出しの日\n";
    assert!(done.starts_with(gone), "{done}");
    settle(WAKE).await;
    assert_eq!(r.states(), ["2 confirmed"]);
}

#[tokio::test(start_paused = true)]
async fn a_decision_that_was_in_the_copy_keeps_its_code() {
    let r = rig("in-the-copy");
    add(&r, RUBBISH, DECIDED, true).await;
    let text = asks(&r, &[]);
    let copy = r.copy();
    add(&r, PROGRAM, "決めた：時刻の話", true).await;
    let r = r.put_back(&copy).await;
    assert_eq!(r.states(), ["1 confirmed"]);
    let (done, _, code) = ran(&r.path, &given(&text, "--this"));
    assert_eq!(code, 0, "{done}");
    settle(WAKE).await;
    assert_eq!(r.states(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn a_number_that_is_not_there_deletes_nothing_and_says_so() {
    let r = rig("not-there");
    add(&r, RUBBISH, DECIDED, true).await;
    let old = code(&asks(&r, &[]), "--this");
    let was = all(&r);
    for more in [&[][..], &["--this", &old], &["--and-those", &old]] {
        let typed = [&["forget", "--decision", "99"], more].concat();
        let words = format!(
            "決めごと 99 の文は、記録にありません。何も消していません。\n\
             古い記録に戻したあとは、前に見た番号の決めごとが、いまの記録にないことがあります。{NUMBERS}\n"
        );
        assert_eq!(ran(&r.path, &typed), (words, String::new(), 0));
        let typed = [&["forget", "--decision", "all"], more].concat();
        let words = "kureha: --decision \"all\"：番号ではありません。何も消していません。\n";
        let expected = (String::new(), words.to_string(), 1);
        assert_eq!(ran(&r.path, &typed), expected);
    }
    assert_eq!(all(&r), was);
}

#[tokio::test(start_paused = true)]
async fn only_the_right_code_with_a_word_that_was_offered_deletes() {
    for offered in ["--this", "--and-those", "--keep-those"] {
        let r = rig(&format!("offered{offered}"));
        add(&r, RUBBISH, DECIDED, true).await;
        let others: &[&str] = match offered {
            "--this" => &["--and-those", "--keep-those"],
            _ => {
                add(&r, BAG, BAG_SAID, true).await;
                &["--this"]
            }
        };
        let text = asks(&r, &[]);
        let right = code(&text, offered);
        let whole = match offered {
            "--this" => question(TUESDAY, "", &right),
            _ => question_of_two(&right),
        };
        assert_eq!(text, whole);
        let again = format!("{CHANGED}{whole}");
        for wrong in ["", "yes", &right[1..], "0000000000"] {
            assert_eq!(asks(&r, &[offered, wrong]), again, "{wrong:?}");
        }
        for other in others {
            assert_eq!(asks(&r, &[other, &right]), again, "{other}");
        }
        let (done, _, ended) = ran(&r.path, &given(&text, offered));
        assert_eq!(ended, 0, "{done}");
        settle(WAKE).await;
        let left: &[&str] = match offered {
            "--keep-those" => &["2 confirmed"],
            _ => &[],
        };
        assert_eq!(r.states(), left);
    }
}

#[tokio::test(start_paused = true)]
async fn a_draft_that_goes_too_is_named_and_is_of_the_code() {
    let r = rig("drafts");
    add(&r, RUBBISH, DECIDED, true).await;
    let copy = r.copy();
    let alone = code(&asks(&r, &[]), "--this");
    let named = |title: &str| {
        format!(
            "ほかに、まだ確認していない決めごとの下書き 1件も消えます：\n- 決めごと 2（未確認）：{title}\n"
        )
    };

    add(&r, BAG, BAG_SAID, false).await;
    let text = asks(&r, &["--this", &alone]);
    let with_bag = code(&text, "--this");
    let whole = question(TUESDAY, &named("ごみ袋"), &with_bag);
    assert_eq!(text, format!("{CHANGED}{whole}"));

    let r = r.put_back(&copy).await;
    add(&r, NET, BAG_SAID, false).await;
    let text = asks(&r, &["--this", &with_bag]);
    let with_net = code(&text, "--this");
    let whole = question(TUESDAY, &named("ごみの網"), &with_net);
    assert_eq!(text, format!("{CHANGED}{whole}"));

    let (done, _, ended) = ran(&r.path, &given(&text, "--this"));
    assert_eq!(ended, 0, "{done}");
    settle(WAKE).await;
    assert_eq!(r.states(), Vec::<String>::new());
}

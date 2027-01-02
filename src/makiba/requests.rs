//! What makiba says became of the requests handed to it (kureha#381): `model.requests[]` of
//! `makiba screen model`, and the words of the DMs that tell it. This file alone knows the names of its
//! fields, that an answer is an Issue, and the address of one.
//!
//! A row has `key`, `state` (`waiting`: makiba holds it; `taken`: its secretary got it; `ended`),
//! `received_at`, `issues` (`owner/repo#30`, of an ended one) and `words` (the secretary's reason, of one
//! that came to no Issue). It leaves the list some time after its end.
//!
//! The list is read strictly, unlike the entries' words: "no Issue" and "the answer is gone" are said on
//! the strength of it. A row that is not in this shape is [`Seen::Unread`].

use crate::bot::request_news::{Answer, Listed, Named, Seen};
use jiff::Timestamp;
use serde_json::Value;
use std::collections::HashMap;
use std::collections::hash_map::Entry;

/// The name of the receiver whose requests the list holds (`bot::to_makiba`).
const WHO: &str = "makiba";

const ISSUES: &str = "Issue になりました：";
const ISSUES_FOOT: &str =
    "作業を始めるには、これまでどおり、あなたの承認が要ります。この DM では承認できません。";
const NO_ISSUE: &str = "Issue にはなりませんでした。理由（makiba の秘書の言葉）：";
const CUT: &str = "理由が長いため、途中までです。続きは makiba の秘書に聞いてください。";
const NO_REASON: &str = "理由は書かれていません。makiba の秘書に聞いてください。";
const GONE: &str = "返事の内容は、makiba の一覧にもうありません。Issue になったかは、makiba の秘書に聞いてください。";

fn more(n: usize) -> String {
    format!("ほか {n} 件あります。makiba の秘書に聞いてください。")
}

fn late(minutes: u64) -> String {
    format!(
        "makiba は預かっていますが、{minutes}分以上たっても、秘書（AI）に渡っていません。makiba が動いているか確かめてください。同じことを新しく頼み直すと、二重になります。"
    )
}

/// The requests in `output`, a good one of `makiba screen model`; `None` when it has no such list.
pub(crate) fn read(output: &str) -> Option<Listed> {
    let output: Value = serde_json::from_str(output).ok()?;
    let rows = output["model"]["requests"].as_array()?;
    let (mut seen, mut whole) = (HashMap::new(), true);
    for row in rows {
        let Some(key) = row["key"].as_str() else {
            whole = false;
            continue;
        };
        match seen.entry(key.to_string()) {
            Entry::Vacant(free) => {
                free.insert(state(row).unwrap_or(Seen::Unread));
            }
            // Which of two rows is right cannot be told.
            Entry::Occupied(mut there) => {
                there.insert(Seen::Unread);
            }
        }
    }
    Some(Listed {
        who: WHO,
        seen,
        whole,
        late,
        gone: GONE,
    })
}

fn state(row: &Value) -> Option<Seen> {
    let issues = row["issues"].as_array()?.iter();
    let issues: Vec<&str> = issues.map(Value::as_str).collect::<Option<_>>()?;
    Some(match row["state"].as_str()? {
        "waiting" => Seen::Waiting(time(&row["received_at"])),
        "taken" => Seen::Taken,
        "ended" if issues.is_empty() => Seen::Ended(Answer::Reason {
            head: NO_ISSUE,
            reason: match &row["words"] {
                Value::Null => None,
                words => Some(words.as_str()?.to_string()),
            },
            cut: CUT,
            none: NO_REASON,
        }),
        "ended" => Seen::Ended(Answer::Named {
            head: ISSUES,
            named: issues.into_iter().map(named).collect(),
            more,
            foot: ISSUES_FOOT,
        }),
        _ => return None,
    })
}

fn time(at: &Value) -> Option<Timestamp> {
    at.as_str()?.parse().ok()
}

fn named(issue: &str) -> Named {
    Named {
        name: issue.to_string(),
        at: address(issue),
    }
}

/// The page of `owner/repo#30`; `None` for anything that is not exactly of this form.
fn address(issue: &str) -> Option<String> {
    let (repository, number) = issue.split_once('#')?;
    let (owner, name) = repository.split_once('/')?;
    let plain = |part: &str, also: &str| {
        let of = |c: char| c.is_ascii_alphanumeric() || also.contains(c);
        (1..=100).contains(&part.len()) && part.chars().all(of)
    };
    let counts = number.bytes().all(|b| b.is_ascii_digit()) && !number.starts_with('0');
    (plain(owner, "-") && plain(name, "-._") && name != "." && name != "..")
        .then_some(())
        .filter(|()| counts && (1..=18).contains(&number.len()))
        .map(|()| format!("https://github.com/{owner}/{name}/issues/{number}"))
}

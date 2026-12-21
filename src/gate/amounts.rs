//! The check of the amounts in a draft's body against the mails its claims table names
//! (kureha#178).
//!
//! The check of `claims.rs` asks that a numeral of the body stand in some claim's value. An amount
//! is asked for more: it must stand as an amount in the mail a claim names (`12,000 円` there, not
//! a room number `12,000`), and the claim must hold its numeral. The claims table and the mails
//! come from kureha#177's `draft_claim`; this module names no source of its own.
//!
//! An amount is a numeral with a unit: `円`, `ドル`, `ユーロ`, `yen`, `JPY`, `USD`, `EUR` after it
//! (with `万`, `千` or `億` between), or `¥`, `$`, `€` before it, one space allowed. `1万2000円` is
//! read as `1万` and `2000円`, of which only the second is an amount: a limit.
//!
//! The texts shown to the person are this module's own, in the person's language (Japanese).

use super::checks::{Check, Mutator, Sample, Verdict};
use super::claims::{Located, located, numerals};
use super::methods;
use std::collections::BTreeSet;

/// The one account there is (`account` table).
const ACCOUNT: i64 = 1;

/// The check's name. A changed rule takes a new one.
pub const NAME: &str = "金額の出どころ";

/// An amount of a text: where its numeral starts (a byte offset), its numeral, and the numeral
/// with its unit (`12000円`), which is what two amounts are compared by.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Amount {
    pub at: usize,
    pub numeral: String,
    pub key: String,
}

/// The ASCII words that stand for a currency, and the sign each stands for.
const WORDS: [(&str, char); 5] = [
    ("yen", '円'),
    ("jpy", '円'),
    ("usd", '$'),
    ("eur", '€'),
    ("dollars", '$'),
];

/// The currency written from `at` on, and the end of it.
fn currency_after(text: &[char], at: usize) -> Option<(char, usize)> {
    let starts = |s: &str| {
        let n = s.chars().count();
        text.len() >= at + n
            && text[at..at + n]
                .iter()
                .zip(s.chars())
                .all(|(a, b)| a.to_ascii_lowercase() == b)
    };
    match text.get(at)? {
        '円' => return Some(('円', at + 1)),
        'ド' if starts("ドル") => return Some(('$', at + 2)),
        'ユ' if starts("ユーロ") => return Some(('€', at + 3)),
        _ => {}
    }
    for (word, sign) in WORDS {
        let end = at + word.len();
        if starts(word) && !text.get(end).is_some_and(|c| c.is_ascii_alphabetic()) {
            return Some((sign, end));
        }
    }
    None
}

/// The unit that follows the numeral ending at `to`, as the text it adds to the key.
fn unit_after(text: &[char], to: usize) -> Option<String> {
    let (mult, at) = multiplier(text, to);
    let (sign, _) = currency_after(text, at)?;
    Some(format!("{mult}{sign}"))
}

/// The multiplier (`万`, `千`, `億`) after the numeral ending at `to`, one space allowed, as text
/// (empty when there is none), and the place after it.
fn multiplier(text: &[char], to: usize) -> (String, usize) {
    let at = to + usize::from(text.get(to) == Some(&' '));
    match text.get(at) {
        Some(c) if matches!(c, '万' | '千' | '億') => (c.to_string(), at + 1),
        _ => (String::new(), to + usize::from(text.get(to) == Some(&' '))),
    }
}

/// The unit that stands before the numeral starting at `from`.
fn unit_before(text: &[char], from: usize) -> Option<String> {
    let mut at = from;
    if at > 0 && text[at - 1] == ' ' {
        at -= 1;
    }
    match text.get(at.checked_sub(1)?)? {
        '¥' | '￥' => Some("円".to_string()),
        '$' => Some("$".to_string()),
        '€' => Some("€".to_string()),
        _ => None,
    }
}

/// The amounts of `text`, in the order they stand.
pub fn found(text: &str) -> Vec<Amount> {
    let (chars, numbers) = located(text);
    numbers
        .into_iter()
        .filter_map(|n: Located| {
            // `¥3万` is 3万円, not 3円.
            let unit = unit_after(&chars, n.to).or_else(|| {
                let sign = unit_before(&chars, n.from)?;
                Some(format!("{}{sign}", multiplier(&chars, n.to).0))
            })?;
            Some(Amount {
                at: n.at,
                key: format!("{}{unit}", n.value),
                numeral: n.value,
            })
        })
        .collect()
}

/// Refuses a draft with an amount that no mail its claims name holds as an amount.
pub struct AmountsCheck {
    kind: String,
}

impl AmountsCheck {
    /// For the one kind of send a draft is written for: a mail reply to the thread's own party.
    pub fn new() -> Self {
        AmountsCheck {
            kind: methods::draft_kind(ACCOUNT, &[]),
        }
    }
}

impl Default for AmountsCheck {
    fn default() -> Self {
        Self::new()
    }
}

impl Check for AmountsCheck {
    fn name(&self) -> &'static str {
        NAME
    }

    fn kind(&self) -> &str {
        &self.kind
    }

    fn catches(&self) -> &'static [Mutator] {
        &[Mutator::ChangeNumber]
    }

    fn needs_claims(&self) -> bool {
        true
    }

    fn needs_amount(&self) -> bool {
        true
    }

    fn judge(&self, draft: &Sample) -> Verdict {
        // A draft with no table on record has a table that holds nothing.
        let claims = draft.claims.clone().unwrap_or_default();
        // For each claim's mail, the amounts it holds; for its value, the numerals.
        let rows: Vec<(BTreeSet<String>, BTreeSet<String>)> = claims
            .rows
            .iter()
            .filter_map(|row| {
                let source = row.source.as_ref()?;
                let keys = found(source).into_iter().map(|a| a.key).collect();
                Some((keys, numerals(&row.value)))
            })
            .collect();
        for amount in found(&draft.body) {
            // An amount the person typed themself is theirs to answer for (kureha#177).
            if claims.by_person.contains(&amount.numeral) {
                continue;
            }
            let backed = rows.iter().any(|(keys, values)| {
                keys.contains(&amount.key) && values.contains(&amount.numeral)
            });
            if !backed {
                return Verdict::Refuse(format!(
                    "本文の金額「{}」は、出どころの表が示すメールの金額と合いません。",
                    amount.numeral
                ));
            }
        }
        Verdict::Pass
    }
}

#[cfg(test)]
mod tests {
    use super::found;

    #[test]
    fn an_amount_is_a_numeral_with_its_unit() {
        let keys = |t: &str| -> Vec<String> { found(t).into_iter().map(|a| a.key).collect() };
        assert_eq!(keys("金額は 12,000 円です"), vec!["12000円"]);
        assert_eq!(
            keys("３万円と¥500と＄3 と 4 USD"),
            vec!["3万円", "500円", "3$", "4$"]
        );
        assert_eq!(
            keys("12,000 番の部屋、3 月 5 日、5 名"),
            Vec::<String>::new()
        );
        assert_eq!(keys("3 yenx"), Vec::<String>::new());
        assert_eq!(
            keys("¥3万と¥3と¥3 万と¥3 千"),
            vec!["3万円", "3円", "3万円", "3千円"]
        );
    }

    #[test]
    fn a_multiplier_is_not_dropped_from_an_amount() {
        use crate::bot::checks::{Check, Sample, Verdict};
        use crate::bot::claims::{Claim, Claims};
        let source = "料金は ¥3 です。";
        let sample = |body: &str| Sample {
            body: body.to_string(),
            source: source.to_string(),
            previous: None,
            claims: Some(Claims {
                rows: vec![Claim {
                    claim: "料金".to_string(),
                    value: "¥3".to_string(),
                    source: Some(source.to_string()),
                }],
                by_person: Default::default(),
            }),
        };
        let check = super::AmountsCheck::new();
        assert_eq!(check.judge(&sample("¥3 です。")), Verdict::Pass);
        for body in ["¥3万です。", "¥3 万です。", "3 万円です。"] {
            assert!(
                matches!(check.judge(&sample(body)), Verdict::Refuse(_)),
                "{body}"
            );
        }
    }
}

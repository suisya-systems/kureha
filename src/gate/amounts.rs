//! The check of the amounts in a draft's body against the mails its claims table names
//! (kureha#178).
//!
//! The check of `claims.rs` asks that a numeral of the body stand in some claim's value. An amount
//! is asked for more: it must stand as an amount in the mail a claim names (`12,000 円` there, not
//! a room number `12,000`), and the claim must hold its numeral. The claims table and the mails
//! come from kureha#177's `draft_claim`; this module names no source of its own.
//!
//! An amount is a numeral with a unit: `円`, `ドル`, `ユーロ`, `yen`, `JPY`, `USD`, `EUR` after it
//! (with `百`, `千`, `万` or `億` between, alone or stacked as `千万`), or `¥`, `$`, `€` before it,
//! one space allowed. An amount in parts (`1万2000円`, `¥1億2000万`) is one amount: its key is the
//! parts as written with the unit, and it is backed only when every part is in the claim's value.
//! Another way to write the same sum (`12000円` for `1万2000円`) has another key and is refused,
//! never passed for a sum it is not; the check does not do the sum.
//!
//! A numeral with a currency beside it that is not read whole is `unread`, and a draft with one is
//! refused: multipliers that are no way to write one (`万千`), parts that do not fall (`1万2億`),
//! or a sign before and another currency after (`$3万円`). `3千百万円`, a right way to write
//! 31,000,000 yen, is refused as unread on purpose, also when the person typed it: `千` before `百`
//! is no stacked form this reader knows, and the draft is never passed on a cut part. Written in
//! digits (`31,000,000円`) it is read.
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
    /// The numeral as written; for an amount in parts (`1万2000円`), the parts with their
    /// multipliers (`1万2000`).
    pub numeral: String,
    /// The numerals that stand in it, one for each part.
    pub parts: Vec<String>,
    pub key: String,
    /// Whether a currency stands with the numeral but the way it is written is not read whole.
    pub unread: bool,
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

/// The place after the one space that may stand at `at`.
fn after_space(text: &[char], at: usize) -> usize {
    at + usize::from(text.get(at) == Some(&' '))
}

/// The multipliers written after one numeral: as text (empty when there are none), the place
/// after them, and the power of ten they stand for (`None` when they are not a way to write one:
/// `万千`, `万万`).
struct Group {
    mult: String,
    end: usize,
    power: Option<u32>,
}

/// Written multipliers of a number that are read as no multiplier, but are not dropped either.
const OTHER_MULTIPLIERS: [char; 6] = ['十', '拾', '兆', '京', '萬', '陌'];

/// The power of ten of one multiplier.
fn power_of(c: char) -> Option<u32> {
    match c {
        '百' => Some(2),
        '千' => Some(3),
        '万' => Some(4),
        '億' => Some(8),
        _ => None,
    }
}

/// The multipliers (`百`, `千`, `万`, `億`, alone or `千万`) after the numeral ending at `to`, one
/// space allowed before each.
fn group(text: &[char], to: usize) -> Group {
    let mut mult = Vec::new();
    let mut end = to;
    loop {
        let at = after_space(text, end);
        match text.get(at) {
            // A multiplier this reader cannot do the sum of (`十`, `兆`) is taken into the group
            // too, so that the amount is unread and not cut short before it.
            Some(c) if power_of(*c).is_some() || OTHER_MULTIPLIERS.contains(c) => {
                mult.push(*c);
                end = at + 1;
            }
            _ => break,
        }
    }
    // `百` or `千` before `万` or `億` is the one stacked way to write a multiplier.
    let power = match mult.as_slice() {
        [] => Some(0),
        [c] => power_of(*c),
        [a @ ('百' | '千'), b @ ('万' | '億')] => {
            power_of(*a).zip(power_of(*b)).map(|(a, b)| a + b)
        }
        _ => None,
    };
    Group {
        mult: mult.into_iter().collect(),
        end,
        power,
    }
}

/// The sign of the currency that stands before the numeral starting at `from`.
fn unit_before(text: &[char], from: usize) -> Option<char> {
    let at = if from > 0 && text[from - 1] == ' ' {
        from - 1
    } else {
        from
    };
    match text.get(at.checked_sub(1)?)? {
        '¥' | '￥' => Some('円'),
        '$' => Some('$'),
        '€' => Some('€'),
        _ => None,
    }
}

/// The amounts of `text`, in the order they stand.
pub fn found(text: &str) -> Vec<Amount> {
    let (chars, numbers) = located(text);
    let mut out = Vec::new();
    let mut i = 0;
    while i < numbers.len() {
        // The longest run of numerals each joined to the next by multipliers (`1万` `2000`).
        let groups: Vec<Group> = numbers[i..].iter().map(|n| group(&chars, n.to)).collect();
        let mut last = 0;
        while last + 1 < groups.len() {
            let next = after_space(&chars, groups[last].end);
            if groups[last].mult.is_empty() || numbers[i + last + 1].from != next {
                break;
            }
            last += 1;
        }
        // A run with no currency beside it is not one amount: its first numeral is read alone.
        let (last, unit) = match amount_unit(&chars, &numbers[i..], &groups, last) {
            Some(unit) => (last, unit),
            None => match amount_unit(&chars, &numbers[i..], &groups, 0) {
                Some(unit) => (0, unit),
                None => {
                    i += 1;
                    continue;
                }
            },
        };
        let mut numeral = String::new();
        for (n, g) in numbers[i..=i + last].iter().zip(&groups) {
            numeral.push_str(&n.value);
            numeral.push_str(&g.mult);
        }
        out.push(Amount {
            at: numbers[i].at,
            key: format!("{numeral}{}", unit.0),
            parts: numbers[i..=i + last]
                .iter()
                .map(|n| n.value.clone())
                .collect(),
            numeral,
            unread: !unit.1,
        });
        i += last + 1;
    }
    out
}

/// The currency of the amount that starts with `numbers[0]` and ends with `numbers[last]`: the
/// one after its multipliers (`1万2000円`), or the sign before it (`¥3万` is 3万円, not 3円); and
/// whether the way it is written is read whole: the multipliers are ways to write one and fall
/// from part to part, and a sign before and a currency after are the same.
fn amount_unit(
    chars: &[char],
    numbers: &[Located],
    groups: &[Group],
    last: usize,
) -> Option<(char, bool)> {
    let after = currency_after(chars, after_space(chars, groups[last].end)).map(|(sign, _)| sign);
    let before = unit_before(chars, numbers[0].from);
    let sign = after.or(before)?;
    let ways = groups[..=last].iter().all(|g| g.power.is_some());
    let falls = groups[..=last].windows(2).all(|w| w[0].power > w[1].power);
    Some((sign, ways && falls && before.is_none_or(|b| b == sign)))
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
                // An amount not read whole backs nothing.
                let keys = found(source)
                    .into_iter()
                    .filter(|a| !a.unread)
                    .map(|a| a.key)
                    .collect();
                Some((keys, numerals(&row.value)))
            })
            .collect();
        for amount in found(&draft.body) {
            // An amount that is not read whole is never cut to the part that was read, nor
            // passed over, not even when the person typed it.
            if amount.unread {
                return Verdict::Refuse(format!(
                    "本文の金額「{}」は、書かれたとおりには読み取れませんでした（メールと合わないという意味ではありません）。12,000円のように数字で書くと、読み取れます。",
                    amount.numeral
                ));
            }
            // An amount the person typed themself is theirs to answer for (kureha#177).
            if amount.parts.iter().all(|p| claims.by_person.contains(p)) {
                continue;
            }
            let backed = rows.iter().any(|(keys, values)| {
                keys.contains(&amount.key) && amount.parts.iter().all(|p| values.contains(p))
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
    fn a_multiplier_this_reader_cannot_sum_makes_the_amount_unread() {
        for odd in ["¥3百十万円", "3百十万円", "¥3兆円", "3千兆円", "3 十万 円"] {
            let found = found(odd);
            assert_eq!(found.len(), 1, "{odd}: {found:?}");
            assert!(found[0].unread, "{odd}: {found:?}");
        }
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

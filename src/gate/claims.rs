//! The check of a draft's numerals against the claims table its executor wrote (kureha#177).
//!
//! Numbers inside prose cannot be matched to sources from the prose alone. So the executor writes,
//! with the body, one row per claim: the claim, the value and the mail the value comes from
//! (`draft.rs` stores them in `draft_claim`). [`ClaimsCheck`] refuses a draft when a claim's value
//! is not in the mail the claim names, or when the body holds a numeral that is in no claim's
//! value and that the person did not write into the draft themself.
//!
//! What counts as one numeral is [`numerals`]. A number written in kanji (`三万円`) is not one:
//! the same characters stand in ordinary words (`一度`, `十分`). The prompt asks the executor for
//! digits.
//!
//! The texts shown to the person are this module's own, in the person's language (Japanese).

use super::checks::{Check, Mutator, Sample, Verdict};
use super::methods;
use std::collections::BTreeSet;

/// The one account there is (`account` table).
const ACCOUNT: i64 = 1;

/// The check's name. A changed rule takes a new one.
pub const NAME: &str = "数字の出どころ";

/// One row of a draft's claims table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claim {
    pub claim: String,
    pub value: String,
    /// The text of the mail the row names; `None` when it names none the executor was handed.
    pub source: Option<String>,
}

/// The claims table of a draft, with what the person added to the draft.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Claims {
    pub rows: Vec<Claim>,
    /// The numerals of the body to send that the executor's body does not hold: the person's own.
    pub by_person: BTreeSet<String>,
}

impl Claims {
    /// Every numeral the body may hold.
    pub fn known(&self) -> BTreeSet<String> {
        let mut out = self.by_person.clone();
        for row in &self.rows {
            out.extend(numerals(&row.value));
        }
        out
    }
}

/// Full-width forms as ASCII, and each run of white space as one space.
fn normal(text: &str) -> Vec<char> {
    normal_at(text).into_iter().map(|(c, _)| c).collect()
}

/// [`normal`], each char with the byte offset in `text` of the char it stands for.
fn normal_at(text: &str) -> Vec<(char, usize)> {
    let base = text.len() - text.trim_start().len();
    let mut out: Vec<(char, usize)> = Vec::new();
    for (i, c) in text.trim().char_indices() {
        let c = match c {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            c if c.is_whitespace() => ' ',
            c => c,
        };
        if c != ' ' || out.last().map(|(l, _)| *l) != Some(' ') {
            out.push((c, base + i));
        }
    }
    out
}

/// A numeral of a text: its place in the normal text, the byte offset in the text of its first
/// char, and its one form (see [`numerals`]).
pub(super) struct Located {
    pub from: usize,
    pub to: usize,
    pub at: usize,
    pub value: String,
}

/// The normal text, and where each of its numerals stands.
pub(super) fn located(text: &str) -> (Vec<char>, Vec<Located>) {
    let pairs = normal_at(text);
    let chars: Vec<char> = pairs.iter().map(|(c, _)| *c).collect();
    let found = spans(&chars)
        .into_iter()
        .map(|(from, to)| {
            let n: String = chars[from..to].iter().filter(|c| **c != ',').collect();
            let value = match n.strip_prefix('0') {
                Some(one) if one.len() == 1 => one.to_string(),
                _ => n,
            };
            Located {
                from,
                to,
                at: pairs[from].1,
                value,
            }
        })
        .collect();
    (chars, found)
}

/// The end of the run of digits that starts at `at`.
fn digits(text: &[char], at: usize) -> usize {
    let run = text[at..].iter().take_while(|c| c.is_ascii_digit());
    at + run.count()
}

/// The end of the numeral that starts at the digit `at`: a run of digits, with its groups of
/// thousands (`1,200`) and one decimal part (`1.5`; not `2026.12.25`, which is three numerals).
fn end_of(text: &[char], at: usize) -> usize {
    let is = |i: usize, c: char| text.get(i) == Some(&c);
    let mut end = digits(text, at);
    if end - at <= 3 {
        while is(end, ',') && digits(text, end + 1) == end + 4 {
            end += 4;
        }
    }
    let after_dot = at >= 2 && is(at - 1, '.') && text[at - 2].is_ascii_digit();
    if is(end, '.') && !after_dot {
        let part = digits(text, end + 1);
        let more = is(part, '.') && digits(text, part + 1) > part + 1;
        if part > end + 1 && !more {
            end = part;
        }
    }
    end
}

/// Where each numeral of a normal text stands.
fn spans(text: &[char]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let end = if text[at].is_ascii_digit() {
            end_of(text, at)
        } else {
            at + 1
        };
        // Any other numeral character (`①`, `Ⅳ`, `½`) is one by itself.
        if text[at].is_numeric() {
            out.push((at, end));
        }
        at = end;
    }
    out
}

/// The numerals of `text`, each in one form: ASCII digits, no comma between thousands, and no zero
/// before a single digit (`09:05` holds `9` and `5`).
pub fn numerals(text: &str) -> BTreeSet<String> {
    located(text).1.into_iter().map(|n| n.value).collect()
}

/// Whether `value` stands in `source`, never as a part of a longer numeral.
fn holds(source: &str, value: &str) -> bool {
    let (source, value) = (normal(source), normal(value));
    if value.is_empty() {
        return false;
    }
    let numerals = spans(&source);
    source.windows(value.len()).enumerate().any(|(from, w)| {
        let to = from + value.len();
        let cuts = |at: usize| numerals.iter().any(|(a, b)| *a < at && at < *b);
        w == value && !cuts(from) && !cuts(to)
    })
}

/// Refuses a draft whose claims are not in the mails they name, or whose body holds a numeral that
/// is in no claim.
pub struct ClaimsCheck {
    kind: String,
}

impl ClaimsCheck {
    /// For the one kind of send a draft is written for: a mail reply to the thread's own party.
    pub fn new() -> Self {
        ClaimsCheck {
            kind: methods::draft_kind(ACCOUNT, &[]),
        }
    }
}

impl Default for ClaimsCheck {
    fn default() -> Self {
        Self::new()
    }
}

impl Check for ClaimsCheck {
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

    fn judge(&self, draft: &Sample) -> Verdict {
        // A draft with no table on record has a table that holds nothing.
        let claims = draft.claims.clone().unwrap_or_default();
        for row in &claims.rows {
            let (claim, value) = (&row.claim, &row.value);
            match &row.source {
                None => {
                    return Verdict::Refuse(format!(
                        "「{claim}」の「{value}」は、どのメールから取ったのか分かりません。"
                    ));
                }
                Some(source) if !holds(source, value) => {
                    return Verdict::Refuse(format!(
                        "「{claim}」の「{value}」は、出どころとされたメールにありません。"
                    ));
                }
                Some(_) => {}
            }
        }
        let known = claims.known();
        match numerals(&draft.body).iter().find(|n| !known.contains(*n)) {
            Some(n) => Verdict::Refuse(format!("本文の「{n}」は、出どころの表にありません。")),
            None => Verdict::Pass,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{holds, numerals};

    #[test]
    fn a_numeral_is_read_whole_and_in_one_form() {
        for (text, want) in [
            ("金額は１２，０００円です", vec!["12000"]),
            (
                "1,200 と 12,25 と 2026,100",
                vec!["100", "12", "1200", "2026", "25"],
            ),
            ("3 月 5 日 09:05", vec!["3", "5", "9"]),
            ("1.5 倍", vec!["1.5"]),
            ("2026.12.25", vec!["12", "2026", "25"]),
            ("①と Ⅳ", vec!["Ⅳ", "①"]),
            ("第 007 号", vec!["007"]),
            ("一度、十分に", vec![]),
        ] {
            let got: Vec<String> = numerals(text).into_iter().collect();
            assert_eq!(got, want, "{text}");
        }
    }

    #[test]
    fn a_value_never_matches_inside_a_longer_numeral() {
        assert!(holds("合計 12,000 円\nです", "12,000 円 です"));
        assert!(holds("合計 １２，０００円", "12,000円"));
        for value in ["2,000", "12", "000", "", " "] {
            assert!(!holds("合計 12,000 円", value), "{value}");
        }
        assert!(!holds("3.5 件", "3"));
    }
}

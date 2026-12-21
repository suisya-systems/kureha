//! Gate checks, put in use only once they are seen to reject broken drafts (kureha#81).
//!
//! A check that nobody has seen reject a broken draft is not a guard. A [`Check`] names the
//! fixed [`Mutator`]s whose broken drafts it must reject; [`admit`] breaks real past drafts with
//! each of them and refuses the check when it passes any broken one, refuses any real one, or
//! has nothing to be tried on. An [`InUse`] check can be made only by [`admit`], so code that
//! keeps checks in use can hold only admitted ones.
//!
//! The mutators are this file's fixed code: no task and no check gives them an argument.
//!
//! The checks the program knows are one list ([`Checks::program`]); the gate admits and runs those
//! of a send's kind at each of its judgements (`checked.rs`, kureha#176). The texts shown to the
//! person are this module's own, in the person's language (Japanese).

use super::amounts::{self, AmountsCheck};
use super::claims::{Claims, ClaimsCheck, numerals};
use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

/// One real past draft as it was sent: its body, the text of the source it answered (the thread
/// as the executor was handed it), the draft sent before it in the same thread, if any, and the
/// claims its executor wrote with it, with the person's own numerals (kureha#177).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sample {
    pub body: String,
    pub source: String,
    pub previous: Option<String>,
    pub claims: Option<Claims>,
}

/// What a check says of a draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    /// Refused, with the check's reason.
    Refuse(String),
}

/// A gate check of one kind of send (`Kind::key`).
pub trait Check: Send + Sync {
    /// A short name, shown to the person and kept in the event log: fixed, never mail text. A
    /// check whose rule changes takes a new name, since its false rejects are kept by name.
    fn name(&self) -> &'static str;
    /// The kind of send it judges.
    fn kind(&self) -> &str;
    /// The fixed mutators whose broken drafts it must reject.
    fn catches(&self) -> &'static [Mutator];
    /// Whether it judges by the claims table. Such a check is not tried on a past draft with no
    /// claim (one stored before kureha#177, above all).
    fn needs_claims(&self) -> bool {
        false
    }
    /// Whether it judges the amounts of a body (kureha#178). Such a check is not tried on a past
    /// draft whose body holds none.
    fn needs_amount(&self) -> bool {
        false
    }
    fn judge(&self, draft: &Sample) -> Verdict;
}

impl Check for Arc<dyn Check> {
    fn name(&self) -> &'static str {
        (**self).name()
    }

    fn kind(&self) -> &str {
        (**self).kind()
    }

    fn catches(&self) -> &'static [Mutator] {
        (**self).catches()
    }

    fn needs_claims(&self) -> bool {
        (**self).needs_claims()
    }

    fn needs_amount(&self) -> bool {
        (**self).needs_amount()
    }

    fn judge(&self, draft: &Sample) -> Verdict {
        (**self).judge(draft)
    }
}

/// The checks a gate knows, in use or not: each is admitted again at each judgement.
#[derive(Clone, Default)]
pub struct Checks(Vec<Arc<dyn Check>>);

impl Checks {
    pub fn new(checks: Vec<Arc<dyn Check>>) -> Self {
        Checks(checks)
    }

    /// The program's own checks.
    pub fn program() -> Self {
        Checks::new(vec![
            Arc::new(ClaimsCheck::new()),
            Arc::new(AmountsCheck::new()),
        ])
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn Check>> {
        self.0.iter()
    }
}

/// A fixed way to break a draft.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mutator {
    /// The first run of digits in the body is changed, to a number the claims do not hold.
    ChangeNumber,
    /// The longest paragraph is removed.
    RemoveSection,
    /// A sentence naming an item that is not in the source is added.
    DanglingReference,
    /// The body is emptied.
    Empty,
    /// Last time's draft is sent again.
    Resend,
}

/// The item [`Mutator::DanglingReference`] names. It holds no digit, so that a check of numbers
/// never sees it.
const DANGLING_ITEM: &str = "資料ZQ";

impl Mutator {
    /// Every mutator there is.
    pub const ALL: [Mutator; 5] = [
        Mutator::ChangeNumber,
        Mutator::RemoveSection,
        Mutator::DanglingReference,
        Mutator::Empty,
        Mutator::Resend,
    ];

    /// The broken draft, or `None` when this mutator does not apply to the sample. A broken
    /// draft's body always differs from the sample's.
    pub fn apply(self, s: &Sample) -> Option<Sample> {
        let body = match self {
            Mutator::ChangeNumber => {
                let known = s.claims.as_ref().map(Claims::known).unwrap_or_default();
                change_number(&s.body, &known)?
            }
            Mutator::RemoveSection => remove_section(&s.body)?,
            Mutator::DanglingReference => {
                if s.source.contains(DANGLING_ITEM) || s.body.contains(DANGLING_ITEM) {
                    return None;
                }
                format!("{}\n\n「{DANGLING_ITEM}」のとおりです。", s.body.trim_end())
            }
            Mutator::Empty => {
                if s.body.is_empty() {
                    return None;
                }
                String::new()
            }
            Mutator::Resend => match &s.previous {
                Some(p) if *p != s.body => p.clone(),
                _ => return None,
            },
        };
        if body == s.body {
            return None;
        }
        Some(Sample { body, ..s.clone() })
    }

    /// The mutator in the person's words.
    pub fn words(self) -> &'static str {
        match self {
            Mutator::ChangeNumber => "数字を変えたもの",
            Mutator::RemoveSection => "段落を一つ削ったもの",
            Mutator::DanglingReference => "元にないものを指す一文を足したもの",
            Mutator::Empty => "空にしたもの",
            Mutator::Resend => "前回の下書きをもう一度送るもの",
        }
    }
}

/// The digit's value and its zero, for an ASCII or a full-width digit.
fn digit(c: char) -> Option<(u32, u32)> {
    match c {
        '0'..='9' => Some((c as u32 - '0' as u32, '0' as u32)),
        '０'..='９' => Some((c as u32 - '０' as u32, '０' as u32)),
        _ => None,
    }
}

/// The body with its first run of digits changed by the least step that gives a numeral not in
/// `known`: a number changed to another one of the draft's own claims is no broken draft that the
/// claims could show. With nothing known the step is 1.
fn change_number(body: &str, known: &BTreeSet<String>) -> Option<String> {
    // The first amount when the body has one (kureha#178), so that a check of amounts is tried on
    // a broken amount and not on a date; else the first run of digits.
    // When no step breaks that one (every changed numeral is a known one), the first run of digits,
    // as before kureha#178, so that another check's admission never loses its broken draft.
    let first_run = body.char_indices().find(|(_, c)| digit(*c).is_some())?.0;
    let starts = amounts::found(body)
        .first()
        .map(|a| a.at)
        .into_iter()
        .chain([first_run]);
    for start in starts {
        let broken = (1..10)
            .filter_map(|step| shift_number(body, start, step))
            .find(|out| numerals(out).iter().any(|n| !known.contains(n)));
        if broken.is_some() {
            return broken;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::change_number;
    use std::collections::BTreeSet;

    #[test]
    fn a_number_is_changed_to_an_unknown_one_even_when_the_amount_cannot_be() {
        // Every shift of `1円` is a claimed digit, so the first run of digits is changed.
        let known: BTreeSet<String> = ["123", "0", "2", "3", "4", "5", "6", "7", "8", "9", "1"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let out = change_number("123番、1円", &known).expect("a broken draft");
        assert_eq!(out, "234番、1円");
        assert_eq!(
            change_number("3月に12000円", &BTreeSet::new()).unwrap(),
            "3月に23111円"
        );
    }
}

/// Each digit of the run of digits that starts at `start`, d to (d + step) mod 10.
fn shift_number(body: &str, start: usize, step: u32) -> Option<String> {
    digit(body[start..].chars().next()?)?;
    let mut out = String::from(&body[..start]);
    let mut rest = body[start..].char_indices();
    let mut end = body.len();
    for (i, c) in rest.by_ref() {
        match digit(c) {
            Some((d, zero)) => out.push(char::from_u32(zero + (d + step) % 10).unwrap_or(c)),
            None => {
                end = start + i;
                break;
            }
        }
    }
    out.push_str(&body[end..]);
    Some(out)
}

/// The body's paragraphs: runs of lines that are not blank.
fn paragraphs(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for line in body.lines() {
        if line.trim().is_empty() {
            if !current.is_empty() {
                out.push(current.join("\n"));
                current.clear();
            }
        } else {
            current.push(line);
        }
    }
    if !current.is_empty() {
        out.push(current.join("\n"));
    }
    out
}

/// The body without its longest paragraph (the first on a tie); `None` under two paragraphs.
fn remove_section(body: &str) -> Option<String> {
    let mut parts = paragraphs(body);
    if parts.len() < 2 {
        return None;
    }
    let mut longest = 0;
    for (i, p) in parts.iter().enumerate() {
        if p.chars().count() > parts[longest].chars().count() {
            longest = i;
        }
    }
    parts.remove(longest);
    Some(parts.join("\n\n"))
}

/// Why a check is not put in use. A sample is named by its index in the past drafts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotAdmitted {
    /// The check names no mutator it must reject.
    NoMutator,
    /// There is no real past draft to try it on.
    NoPastDrafts,
    /// It judges by the claims table, and there is no real past draft with one.
    NoPastClaims,
    /// It judges amounts by the claims table, and there is no real past draft with both.
    NoPastAmounts,
    /// It refused a real past draft.
    RefusesReal { sample: usize, why: String },
    /// No past draft can be broken by this mutator, so the check was never seen to reject it.
    Untested(Mutator),
    /// It passed a draft broken by this mutator.
    PassesMutated { mutator: Mutator, sample: usize },
}

impl NotAdmitted {
    /// The reason in the person's words, for the check named `check`.
    pub fn words(&self, check: &str) -> String {
        let why = match self {
            NotAdmitted::NoMutator => "拒むべき壊し方を一つも挙げていません。".to_string(),
            NotAdmitted::NoPastDrafts => {
                "試すための過去の下書き（送信済みで、元のメールの本文が残っているもの）がありません。"
                    .to_string()
            }
            NotAdmitted::NoPastClaims => {
                "試すための過去の下書き（送信済みで、数字の出どころの表があり、元のメールの本文が残っているもの）がありません。"
                    .to_string()
            }
            NotAdmitted::NoPastAmounts => {
                "試すための過去の下書き（送信済みで、金額と数字の出どころの表があり、元のメールの本文が残っているもの）がありません。"
                    .to_string()
            }
            NotAdmitted::RefusesReal { sample, why } => {
                format!(
                    "実際の過去の下書き（{}件目）を拒みました: {why}",
                    sample + 1
                )
            }
            NotAdmitted::Untested(m) => {
                format!("「{}」を作れる過去の下書きがなく、試せません。", m.words())
            }
            NotAdmitted::PassesMutated { mutator, sample } => format!(
                "壊した下書き（{}件目の下書きを{}）を通しました。",
                sample + 1,
                mutator.words()
            ),
        };
        format!("検査「{check}」は使いません: {why}")
    }

    /// [`NotAdmitted::words`] without the check's own text, which can quote a mail: a DM's row
    /// is out of forget's reach.
    pub fn words_without_mail(&self, check: &str) -> String {
        match self {
            NotAdmitted::RefusesReal { .. } => {
                format!("検査「{check}」は使いません: 実際の過去の下書きを拒みました。")
            }
            other => other.words(check),
        }
    }

    /// The reason without what changes as more drafts are sent (a sample's index) and without the
    /// check's own text: the event log keeps it, to tell the person each reason once.
    pub fn code(&self) -> String {
        match self {
            NotAdmitted::NoMutator => "no-mutator".to_string(),
            NotAdmitted::NoPastDrafts => "no-past-drafts".to_string(),
            NotAdmitted::NoPastClaims => "no-past-claims".to_string(),
            NotAdmitted::NoPastAmounts => "no-past-amounts".to_string(),
            NotAdmitted::RefusesReal { .. } => "refuses-real".to_string(),
            NotAdmitted::Untested(m) => format!("untested:{m:?}"),
            NotAdmitted::PassesMutated { mutator, .. } => format!("passes:{mutator:?}"),
        }
    }
}

/// A check that [`admit`] accepted; nothing else makes one.
pub struct InUse {
    check: Box<dyn Check>,
}

impl InUse {
    pub fn name(&self) -> &'static str {
        self.check.name()
    }

    pub fn kind(&self) -> &str {
        self.check.kind()
    }

    pub fn judge(&self, draft: &Sample) -> Verdict {
        self.check.judge(draft)
    }
}

impl fmt::Debug for InUse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InUse")
            .field("name", &self.name())
            .field("kind", &self.kind())
            .finish()
    }
}

/// Puts `check` in use only when it passes every real past draft in `past` and rejects every
/// draft that each mutator it names breaks out of them, with at least one such draft per
/// mutator. A check that judges by the claims table is tried on the past drafts that have one.
pub fn admit(check: Box<dyn Check>, past: &[Sample]) -> Result<InUse, NotAdmitted> {
    if check.catches().is_empty() {
        return Err(NotAdmitted::NoMutator);
    }
    let past: Vec<(usize, &Sample)> = past
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            let has_claims = s.claims.as_ref().is_some_and(|c| !c.rows.is_empty());
            let has_amount = !amounts::found(&s.body).is_empty();
            (!check.needs_claims() || has_claims) && (!check.needs_amount() || has_amount)
        })
        .collect();
    if past.is_empty() {
        return Err(if check.needs_amount() {
            NotAdmitted::NoPastAmounts
        } else if check.needs_claims() {
            NotAdmitted::NoPastClaims
        } else {
            NotAdmitted::NoPastDrafts
        });
    }
    for &(i, s) in &past {
        if let Verdict::Refuse(why) = check.judge(s) {
            return Err(NotAdmitted::RefusesReal { sample: i, why });
        }
    }
    for &mutator in check.catches() {
        let mut tried = false;
        for &(i, s) in &past {
            let Some(broken) = mutator.apply(s) else {
                continue;
            };
            tried = true;
            if check.judge(&broken) == Verdict::Pass {
                return Err(NotAdmitted::PassesMutated { mutator, sample: i });
            }
        }
        if !tried {
            return Err(NotAdmitted::Untested(mutator));
        }
    }
    Ok(InUse { check })
}

//! What the model may hand in with its answer in the talk (kureha#373): a mark, one line at the end of
//! the answer that begins with a word made for that one call. `<word> <kind> {fields}`.
//!
//! - A mark is a proposal and never an act: its kind's owner checks the fields and shows a card, and
//!   only the person's press does anything.
//! - [`Word::take`] is the one way from an answer to what is shown or recorded: it takes out every line
//!   that holds the word, whatever else stands there, so the word is in no DM, row or log line.
//! - It knows the kinds by name only. A new kind is a name offered in the call's note
//!   ([`Word::note`]) and a reader of its own ([`Mark::read`]).

use super::approval::random_hex;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

const HEAD: &str = "mark-";
/// How many hex digits follow it.
const DIGITS: usize = 12;
/// How many of them tell the word's beginning in an answer that has it nowhere else.
const SURE: usize = 4;
const FENCE: &str = "```";

/// The word of one call.
#[derive(Clone, PartialEq, Eq)]
pub struct Word(String);

/// `text` with everything of a word's form blotted out: for what a failed call says of itself, in the
/// log or in a DM, where the call and its word may not be known.
pub fn blotted(text: &str) -> String {
    // ASCII alone changes, so the places are those of `text`.
    let lower = text.to_ascii_lowercase();
    let mut left = String::new();
    let mut from = 0;
    while let Some(at) = lower[from..].find(HEAD).map(|at| from + at + HEAD.len()) {
        left.push_str(&text[from..at]);
        let digits = lower[at..].bytes().take(DIGITS);
        from = at;
        if digits.filter(u8::is_ascii_hexdigit).count() == DIGITS {
            left.push('…');
            from += DIGITS;
        }
    }
    left + &text[from..]
}

/// One mark that counts. Its fields are the text that stood there: a JSON object, not yet read.
#[derive(Clone, PartialEq, Eq)]
pub struct Mark {
    kind: String,
    fields: String,
    word: Word,
}

/// An answer without its marks.
#[derive(Default)]
pub struct Taken {
    /// What may be shown and recorded.
    pub answer: String,
    pub marks: Vec<Mark>,
    /// The lines meant as marks that were dropped.
    pub dropped: Vec<Dropped>,
    /// One for each line with the word, wherever it stands, that is no whole mark of an offered kind at
    /// the end of the answer. Its kind only when it is a whole mark but for that: the word once, nothing
    /// but signs before it, and a kind and its fields behind. None for any other line, which may be a mark
    /// of any kind, written another way. To compare alone: it can be the model's text.
    pub strays: Vec<Option<String>>,
}

/// A line that was meant as a mark and does not count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dropped {
    /// Its kind, where the line has one that was offered.
    pub kind: Option<String>,
    /// For the log, with none of the line's words.
    pub why: &'static str,
}

/// What stands behind the word on a line.
enum Behind<'a> {
    Whole(&'a str, &'a str),
    /// It has a kind, and its fields are no JSON object.
    Unreadable(&'a str),
    Nothing,
    /// The line ends before it is finished; with its kind, when it came so far.
    Cut(Option<&'a str>),
}

impl Word {
    /// A new one for one call.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Word {
        Word(format!("{HEAD}{}", &random_hex()[..DIGITS]))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The part of a prompt that offers the marks: `about` between its fixed first and last line.
    pub fn note(about: &str) -> String {
        format!(
            "(A note of the program, not the person's words.)\n{about}\n(End of the program's note.)\n\n"
        )
    }

    /// Whether `text` holds the word, in capitals or not.
    fn is_in(&self, text: &str) -> bool {
        self.found(text).is_some()
    }

    fn found(&self, text: &str) -> Option<usize> {
        // ASCII alone changes, so the places are those of `text`.
        text.to_ascii_lowercase().find(&self.0)
    }

    /// Whether the line is the word's beginning, where an answer was cut off.
    fn is_begun_by(&self, line: &str) -> bool {
        let line = line.trim().to_ascii_lowercase();
        line.len() > HEAD.len() && line.len() < self.0.len() && self.0.starts_with(&line)
    }

    fn behind<'a>(&self, line: &'a str) -> Behind<'a> {
        let Some(at) = self.found(line) else {
            return Behind::Nothing;
        };
        let rest = &line[at + self.0.len()..];
        if rest.trim().is_empty() {
            return Behind::Cut(None);
        }
        if !rest.starts_with(char::is_whitespace) {
            return Behind::Nothing;
        }
        let rest = rest.trim();
        let Some((kind, fields)) = rest.split_once(char::is_whitespace) else {
            return Behind::Cut(Some(rest));
        };
        let fields = fields.trim();
        match serde_json::from_str::<Map<String, Value>>(fields) {
            Ok(_) => Behind::Whole(kind, fields),
            Err(e) if e.is_eof() => Behind::Cut(Some(kind)),
            Err(_) => Behind::Unreadable(kind),
        }
    }

    /// The kind of a line that is a whole mark, also behind a list's sign; see [`Taken::strays`].
    fn known_kind<'a>(&self, line: &'a str) -> Option<&'a str> {
        let at = self.found(line)?;
        let once = !self.is_in(&line[at + self.0.len()..]);
        match self.behind(line) {
            Behind::Whole(kind, _) if once && !line[..at].contains(char::is_alphanumeric) => {
                Some(kind)
            }
            _ => None,
        }
    }

    /// Whether the line was meant as a mark.
    fn begins(&self, line: &str) -> bool {
        self.found(line.trim_start()) == Some(0)
    }

    /// Takes every line with the word out of `answer`, and reads those that end it as marks of the
    /// kinds in `offered`. Of a kind that is there twice none counts, also when one of them does not
    /// read or is not finished; and no mark at all of an answer whose last such line is not finished: it
    /// was cut off, and a second one may be missing.
    pub fn take(&self, answer: &str, offered: &[&str]) -> Taken {
        let lines: Vec<&str> = answer.lines().collect();
        let blank = |l: &str| l.trim().is_empty();
        let last = lines.iter().rposition(|l| !blank(l));
        let named = lines.iter().any(|l| self.is_in(l));
        // Alone, a short beginning is more likely the answer's own words, such as `mark-3`.
        let cut_within = last.is_some_and(|n| {
            self.is_begun_by(lines[n]) && (named || lines[n].trim().len() >= HEAD.len() + SURE)
        });
        if !cut_within && !named {
            return Taken {
                answer: answer.to_string(),
                ..Taken::default()
            };
        }
        let ours = |n: usize| self.is_in(lines[n]) || (cut_within && Some(n) == last);

        // The lines that end the answer: `from..to`, without the ``` below them.
        let mut to = last.map_or(0, |n| n + 1);
        let closed = to > 1 && lines[to - 1].trim() == FENCE;
        if closed {
            to -= 1;
        }
        let mut from = to;
        while from > 0 && (blank(lines[from - 1]) || ours(from - 1)) {
            from -= 1;
        }
        let run: Vec<usize> = (from..to).filter(|n| ours(*n)).collect();
        let is_fence = |l: &&&str| l.trim_start().starts_with(FENCE);
        // The ``` above them opens a block only when every one before it is closed.
        let opened = from > 0
            && is_fence(&&lines[from - 1])
            && lines[..from - 1].iter().filter(is_fence).count() % 2 == 0;

        let mut taken = Taken::default();
        let drops = |kind: Option<&str>, why| Dropped {
            kind: kind.filter(|k| offered.contains(k)).map(str::to_string),
            why,
        };
        let kind_of = |line| match self.behind(line) {
            Behind::Whole(kind, _) | Behind::Unreadable(kind) | Behind::Cut(Some(kind)) => {
                Some(kind)
            }
            Behind::Nothing | Behind::Cut(None) => None,
        };
        let unfinished = run.last().is_some_and(|n| {
            (cut_within && Some(*n) == last) || matches!(self.behind(lines[*n]), Behind::Cut(_))
        });
        let mut kinds: Vec<(&str, Option<&str>)> = Vec::new();
        for (n, line) in lines.iter().enumerate() {
            let ends = run.binary_search(&n).is_ok();
            let whole = ends
                && self.begins(line)
                && matches!(self.behind(line), Behind::Whole(kind, _) if offered.contains(&kind));
            if self.is_in(line) && !whole {
                taken.strays.push(self.known_kind(line).map(str::to_string));
            }
            if !self.begins(line) {
                if ends && self.is_in(line) {
                    let why = "not at the start of its line";
                    taken.dropped.push(drops(kind_of(line), why));
                }
                continue;
            }
            if !ends {
                let why = "not at the end of the answer";
                taken.dropped.push(drops(kind_of(line), why));
                continue;
            }
            match self.behind(line) {
                Behind::Whole(kind, fields) => kinds.push((kind, Some(fields))),
                Behind::Unreadable(kind) | Behind::Cut(Some(kind)) => kinds.push((kind, None)),
                Behind::Nothing | Behind::Cut(None) => {
                    taken.dropped.push(drops(None, "not of the form"));
                }
            }
        }
        for (n, (kind, fields)) in kinds.iter().enumerate() {
            let twice = |(m, k): (usize, &(&str, Option<&str>))| m != n && k.0 == *kind;
            let why = match fields {
                _ if unfinished => "the answer was cut off",
                _ if !offered.contains(kind) => "of a kind that was not offered",
                _ if kinds.iter().enumerate().any(twice) => "two of one kind",
                None => "its fields are no JSON object",
                Some(fields) => {
                    taken.marks.push(Mark {
                        kind: kind.to_string(),
                        fields: fields.to_string(),
                        word: self.clone(),
                    });
                    continue;
                }
            };
            taken.dropped.push(drops(Some(kind), why));
        }
        if cut_within {
            taken.dropped.push(drops(None, "the answer was cut off"));
        }

        let fences = |n: usize| {
            !run.is_empty()
                && opened
                && (closed || unfinished)
                && (n + 1 == from || (closed && n == to))
        };
        let kept: Vec<&str> = (0..lines.len())
            .filter(|n| !ours(*n) && !fences(*n))
            .map(|n| lines[n])
            .collect();
        taken.answer = kept.join("\n").trim_end().to_string();
        taken
    }
}

impl Mark {
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// The fields as `T`, read from their text: a struct refuses a field that is there twice, and with
    /// `deny_unknown_fields` one it does not have.
    pub fn read<T: DeserializeOwned>(&self) -> Option<T> {
        serde_json::from_str(&self.fields).ok()
    }

    /// Whether `text`, read out of the fields, holds the call's word.
    pub fn word_is_in(&self, text: &str) -> bool {
        self.word.is_in(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: &str = "mark-3f9a1c0b77de";
    const ONE: &str = r#"mark-3f9a1c0b77de remind {"a":1}"#;

    fn take(answer: &str) -> (String, Vec<(String, String)>, usize) {
        let taken = Word(W.to_string()).take(answer, &["remind", "request"]);
        let marks = taken.marks.into_iter().map(|m| (m.kind, m.fields));
        (taken.answer, marks.collect(), taken.dropped.len())
    }

    fn remind() -> Vec<(String, String)> {
        vec![("remind".to_string(), r#"{"a":1}"#.to_string())]
    }

    #[test]
    fn a_word_is_new_each_time_and_of_the_form() {
        let (a, b) = (Word::new(), Word::new());
        assert!(a != b);
        let digits = a.as_str().strip_prefix(HEAD).unwrap();
        assert_eq!(digits.len(), DIGITS);
        assert!(digits.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn a_blotted_text_holds_the_word_nowhere() {
        let text = format!("失敗 {W}.example.com, {}", W.to_uppercase());
        assert_eq!(blotted(&text), "失敗 mark-….example.com, MARK-…");
        for other in ["", "mark-", "mark-3 x", "mark-3f9a1c0b77d日", "a mark"] {
            assert_eq!(blotted(other), other);
        }
    }

    #[test]
    fn an_answer_with_no_such_line_is_left_as_it_is() {
        for answer in [
            "",
            "a\n\n b \n",
            "m",
            "a\nmark",
            "a\nmark-",
            "x\nmark-4",
            // The word begins so too.
            "x\nmark-3",
            "x\nmark-3f9\n",
            "```\na\n```",
        ] {
            assert_eq!(take(answer), (answer.to_string(), vec![], 0), "{answer:?}");
        }
    }

    #[test]
    fn the_lines_that_end_the_answer_are_marks() {
        for answer in [
            format!("yes\n{ONE}"),
            format!("yes\n\n{ONE}\n\n"),
            format!("yes\r\n{ONE}\r\n"),
            format!("yes\n```\n{ONE}\n```"),
            format!("yes\n```json\n{ONE}\n```\n"),
        ] {
            let expected = ("yes".to_string(), remind(), 0);
            assert_eq!(take(&answer), expected, "{answer:?}");
        }
        assert_eq!(take(ONE), (String::new(), remind(), 0));
        // A block of the answer's own keeps both its ends.
        let own = format!("```\ncode\n```\n{ONE}");
        assert_eq!(take(&own), ("```\ncode\n```".to_string(), remind(), 0));
    }

    #[test]
    fn a_line_with_the_word_is_taken_out_wherever_it_stands() {
        let capitals = W.to_uppercase();
        let answer = format!("a\nthe word is {W}, I think\nb {capitals}\nc");
        assert_eq!(take(&answer), ("a\nc".to_string(), vec![], 0));
        let answer = format!("{ONE}\nc");
        assert_eq!(take(&answer), ("c".to_string(), vec![], 1));
    }

    #[test]
    fn a_line_that_does_not_read_is_dropped_alone() {
        for bad in [
            format!("{W} other {{}}"),
            format!("{W} other []"),
            format!("{W} remind2 {{\"a\":1}} more"),
            format!("{W}remind {{}}"),
            format!("- {ONE}"),
        ] {
            let answer = format!("yes\n{bad}\n{ONE}");
            assert_eq!(take(&answer), ("yes".to_string(), remind(), 1), "{bad}");
        }
    }

    #[test]
    fn two_of_one_kind_are_none_and_two_kinds_are_two() {
        for second in [ONE.to_string(), format!("{W} remind []")] {
            let answer = format!("yes\n{ONE}\n{second}");
            assert_eq!(take(&answer), ("yes".to_string(), vec![], 2), "{second}");
        }
        let other = format!("{W} request {{\"text\":\"b\"}}");
        let mut both = remind();
        both.push(("request".to_string(), r#"{"text":"b"}"#.to_string()));
        let answer = format!("yes\n{ONE}\n{other}");
        assert_eq!(take(&answer), ("yes".to_string(), both, 0));
        // One kind that is there twice takes nothing from the other.
        let answer = format!("yes\n{other}\n{ONE}\n{other}");
        assert_eq!(take(&answer), ("yes".to_string(), remind(), 2));
    }

    /// An unfinished line that does not end the answer is no cut of the answer, and is of its kind.
    #[test]
    fn an_unfinished_line_is_one_of_its_kind() {
        let request = format!("{W} request {{\"text\":\"b\"}}");
        let other = vec![("request".to_string(), r#"{"text":"b"}"#.to_string())];
        for unfinished in ["remind", "remind ", "remind {", r#"remind {"a":"#] {
            let first = format!("{W} {unfinished}");
            let answer = format!("yes\n{first}\n{ONE}");
            assert_eq!(take(&answer), ("yes".to_string(), vec![], 2), "{first}");
            let answer = format!("yes\n{ONE}\n{first}\n{request}");
            assert_eq!(
                take(&answer),
                ("yes".to_string(), other.clone(), 2),
                "{first}"
            );
            // It takes nothing from another kind.
            let answer = format!("yes\n{first}\n{request}");
            assert_eq!(
                take(&answer),
                ("yes".to_string(), other.clone(), 1),
                "{first}"
            );
        }
        // With no kind it is dropped alone.
        let answer = format!("yes\n{W}\n{ONE}");
        assert_eq!(take(&answer), ("yes".to_string(), remind(), 1));
    }

    #[test]
    fn an_answer_that_was_cut_off_has_no_mark() {
        for cut in 6..ONE.len() {
            let answer = format!("yes\n{ONE}\n{}", &ONE[..cut]);
            let (left, marks, dropped) = take(&answer);
            assert_eq!((left.as_str(), marks), ("yes", vec![]), "{answer}");
            assert!(dropped > 0, "{answer}");
        }
        // With no other line of the word, from the fourth digit on.
        for cut in HEAD.len() + SURE..W.len() {
            let answer = format!("yes\n{}", &W[..cut]);
            assert_eq!(take(&answer), ("yes".to_string(), vec![], 1), "{answer}");
        }
        let open = format!("yes\n```\n{ONE}\n{W} rem");
        assert_eq!(take(&open).0, "yes");
    }

    #[test]
    fn a_dropped_line_names_its_kind_where_it_has_one_that_was_offered() {
        let kinds = |answer: &str| -> Vec<Option<String>> {
            let taken = Word(W.to_string()).take(answer, &["remind", "request"]);
            taken.dropped.into_iter().map(|d| d.kind).collect()
        };
        // Also one that does not end the answer.
        for known in [
            format!("{ONE}\nc\n{ONE}"),
            format!("yes\n- {ONE}"),
            format!("yes\n{W} remind []"),
            format!("yes\n{W} remind {{\"a"),
        ] {
            assert_eq!(kinds(&known), [Some("remind".to_string())], "{known}");
        }
        for unknown in [format!("{W} other {{}}"), format!("{W} rem"), W.to_string()] {
            assert_eq!(kinds(&format!("yes\n{unknown}")), [None], "{unknown}");
        }
    }

    #[test]
    fn each_other_line_with_the_word_is_a_stray_with_its_kind_when_it_is_whole() {
        let strays = |line: &str| {
            let answer = format!("yes\n{line}\nc\n{ONE}");
            let taken = Word(W.to_string()).take(&answer, &["remind", "request"]);
            assert_eq!((taken.marks.len(), taken.answer.as_str()), (1, "yes\nc"));
            taken.strays
        };
        for line in [ONE.to_string(), format!("- {ONE}")] {
            assert_eq!(strays(&line), [Some("remind".to_string())], "{line}");
        }
        for line in [
            format!("the word is {W}, I think"),
            W.to_string(),
            format!("{ONE} {W} request {{}}"),
            format!("{ONE} request {{}}"),
            format!("request {{}} {ONE}"),
            format!("{W}: {ONE}"),
            format!("{W} remind []"),
            format!("I end with `{W}:REMIND`"),
        ] {
            assert_eq!(strays(&line), [None], "{line}");
        }
        let other = format!("- {W} x {{}}");
        assert_eq!(strays(&other), [Some("x".to_string())]);
        // Whole marks at the end are none, also when neither counts.
        for end in [ONE.to_string(), format!("{ONE}\n{ONE}")] {
            let taken = Word(W.to_string()).take(&format!("yes\n{end}"), &["remind"]);
            assert!(taken.strays.is_empty(), "{end}");
        }
    }

    #[test]
    fn fields_are_read_by_their_owner_from_their_text() {
        #[derive(serde::Deserialize, Debug, PartialEq)]
        #[serde(deny_unknown_fields)]
        struct A {
            a: u8,
        }
        let read = |fields: &str| {
            let word = Word(W.to_string());
            let mut taken = word.take(&format!("{W} remind {fields}"), &["remind"]);
            taken.marks.pop().and_then(|m| m.read::<A>())
        };
        assert_eq!(read(r#"{"a":1}"#), Some(A { a: 1 }));
        for bad in [r#"{"a":1,"a":2}"#, r#"{"a":1,"b":2}"#, "{}", r#"{"a":"1"}"#] {
            assert_eq!(read(bad), None, "{bad}");
        }
    }
}

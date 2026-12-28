//! Reads a request to be reminded out of the person's own words (kureha#359), by a fixed grammar and
//! with no model: `金曜の夕方に、振り込みのこと言って`. A sentence is TIME, MATTER, ASK or MATTER, TIME,
//! ASK, and [`read`] says which case holds. Only a plain request, one that can mean nothing but "tell
//! me then", is [`Read::Clear`]: a time that is read whole, and a matter of one phrase with its mark.
//! Any other request whose time is read whole gets a card, which remembers nothing by itself. Where a
//! part of the time may stand unread beside it, no time is offered: [`Read::NotTaken`].
//!
//! What the program itself takes as the person's request is decided here alone. `Bot::handle` is the
//! one caller, after `filter`: no mail, no text of makiba's and no answer of a model comes here. What
//! is [`Read::Talk`] or [`Read::NotTaken`] here the model may still propose with its answer
//! (`remind.rs`, kureha#373).

use super::config::TimeWords;
use jiff::civil::{Date, DateTime, Time, Weekday};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, ToSpan};

/// A longer sentence is not read as a request.
const LONGEST: usize = 300;

/// A time to tell something at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Due {
    pub(super) at: Timestamp,
    /// The date and clock time as the person reads them; `None` for a distance (`30分後`).
    pub(super) local: Option<DateTime>,
}

/// What a card asks about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Proposal {
    /// The matter, as the person wrote it.
    pub(super) body: String,
    /// One to four times, all to come, the earliest first.
    pub(super) times: Vec<Due>,
    /// The time the person named, when it is over.
    pub(super) past: Option<DateTime>,
}

/// What a request lacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Missing {
    /// There are no words to remind of.
    Words,
    /// The date does not exist.
    Date,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Read {
    /// To be remembered at once.
    Clear(String, Due),
    /// To be asked about.
    Card(Proposal),
    /// The same, and it can be a question to answer now.
    Both(Proposal),
    Ask(Missing),
    /// It asks to be told later, in a way that is not read.
    NotTaken,
    Talk,
}

// ---- the asking

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verb {
    /// It means nothing but a reminder.
    Strong,
    /// `知らせて`, `通知して`: they take the matter with `を`.
    Notify,
    /// `言って`, `教えて`, `声かけて`.
    Say,
}

const STEMS: &[(&str, Verb)] = &[
    ("リマインドし", Verb::Strong),
    ("リマインダーし", Verb::Strong),
    ("思い出させ", Verb::Strong),
    ("通知し", Verb::Notify),
    ("知らせ", Verb::Notify),
    ("しらせ", Verb::Notify),
    ("教え", Verb::Say),
    ("おしえ", Verb::Say),
    ("言っ", Verb::Say),
    ("声をかけ", Verb::Say),
    ("声かけ", Verb::Say),
];

/// What joins a stem and a tail: `言って`, `言っといて`, `言っておいて`.
const JOINTS: &[&str] = &["て", "といて", "ておいて"];

const TAILS: &[&str] = &[
    "",
    "ね",
    "よ",
    "ください",
    "くださいね",
    "下さい",
    "下さいね",
    "ほしい",
    "ほしいです",
    "欲しい",
    "欲しいです",
    "くれる",
    "くれますか",
    "くれませんか",
    "もらえる",
    "もらえますか",
    "もらえませんか",
];

const NOUNS: &[(&str, Verb)] = &[
    ("リマインド", Verb::Strong),
    ("リマインダー", Verb::Strong),
    ("通知", Verb::Notify),
];

const PLEASE: &[&str] = &[
    "お願いします",
    "お願い",
    "お願いね",
    "おねがいします",
    "おねがい",
];

/// The asking `text` ends with, and the characters before it. `bare` takes a strong noun with
/// nothing behind it too (`明日9:00に振込をリマインド`).
fn asking(text: &str, bare: bool) -> Option<(usize, Verb)> {
    let mut heads: Vec<(&str, Verb)> = Vec::new();
    for tail in TAILS {
        for joint in JOINTS {
            let head = text.strip_suffix(tail).and_then(|h| h.strip_suffix(joint));
            let stems = STEMS
                .iter()
                .filter_map(|(stem, verb)| Some((head?.strip_suffix(stem)?, *verb)));
            heads.extend(stems);
        }
    }
    for (noun, verb) in NOUNS {
        let asked = PLEASE.iter().filter_map(|please| {
            let head = text.strip_suffix(please)?;
            head.strip_suffix('を').unwrap_or(head).strip_suffix(noun)
        });
        heads.extend(asked.map(|head| (head, *verb)));
        let alone = text.strip_suffix(noun);
        let alone = alone.filter(|_| bare && *verb == Verb::Strong);
        heads.extend(alone.map(|head| (head, *verb)));
    }
    // The longest asking.
    let (head, verb) = heads.into_iter().min_by_key(|(head, _)| head.len())?;
    Some((head.chars().count(), verb))
}

/// `line` as it is compared, character for character: wide digits and signs as the narrow ones.
fn narrow(line: &str) -> String {
    line.chars()
        .map(|c| match c {
            '０'..='９' => char::from(b'0' + (c as u32 - '０' as u32) as u8),
            '：' => ':',
            '／' => '/',
            '，' => '、',
            '\u{3000}' | '\t' => ' ',
            c => c,
        })
        .collect()
}

fn without_end(line: &str) -> &str {
    line.trim_end_matches([
        '。', '．', '.', '！', '!', '？', '?', '〜', '～', '…', ' ', '\u{3000}',
    ])
}

/// Whether `text` may be a request at all, by its end alone. Asked before the clock is read.
pub(super) fn may_be(text: &str) -> bool {
    let last = text.trim().lines().next_back().unwrap_or_default();
    asking(without_end(&narrow(last)), true).is_some()
        || asking(without_end(&narrow(unquoted(last))), true).is_some()
}

/// `text` without the marks of a quotation around it.
fn unquoted(text: &str) -> &str {
    let text = text.trim().trim_start_matches(['>', ' ']);
    ["「」", "『』", "\"\"", "“”", "''"]
        .iter()
        .find_map(|marks| {
            let (open, close) = (marks.chars().next()?, marks.chars().next_back()?);
            text.strip_prefix(open)?.strip_suffix(close)
        })
        .unwrap_or(text)
}

// ---- the time

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Morning,
    Noon,
    Evening,
    Night,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Day {
    Plus(i64),
    Dated(i8, i8),
    OfMonth(i8),
    /// The next one of that name.
    Named(Weekday),
    ThisWeek(Weekday),
    NextWeek(Weekday),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Clock {
    Exact(Time),
    /// An hour from 1 to 11 that says neither morning nor evening, and its minute.
    Bare(i8, i8),
    Word(Part),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum When {
    After(SignedDuration),
    /// `あとで`.
    Later,
    At(Option<Day>, Option<Clock>),
}

/// One time in a sentence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum What {
    Time(When),
    /// A date that does not exist.
    NoDate,
    /// A time that is said in a way that is not read (`朝2時`, `10分前`).
    Unread,
    /// Words of time that are not known (`週末`, `来月`), with what hangs on them. They do not make
    /// an everyday sentence a request.
    Unknown,
}

#[derive(Debug, Clone, Copy)]
struct Found {
    start: usize,
    end: usize,
    what: What,
}

/// Words of time that are not known, a space between two.
const UNKNOWN: &str = "再来週 再来月 再来年 来月 来年 今月 今年 先週 先月 昨日 きのう 一昨日 \
    おととい 週末 月末 年末 年始 深夜 夜中 早朝 未明 明け方 今朝 昨夜 昨晩 朝晩 一晩 翌日 翌朝 翌晩 翌週 毎日 毎朝 毎晩 毎週 \
    毎月 毎年 今日中 明日中 しあさって 明々後日 明明後日 やのあさって";

/// Those that name a part of the day.
const HOURS: &str = "深夜 夜中 早朝 未明 明け方";

const SIGNS: &str = "一二三四五六七八九十";

const DAYS: &[(&str, i64)] = &[
    ("今日", 0),
    ("きょう", 0),
    ("明日", 1),
    ("あした", 1),
    ("明後日", 2),
    ("あさって", 2),
];

const PARTS: &[(&str, Part)] = &[
    ("お昼", Part::Noon),
    ("朝", Part::Morning),
    ("昼", Part::Noon),
    ("夕方", Part::Evening),
    ("夜", Part::Night),
    ("晩", Part::Night),
];

/// What makes another word of `朝`, `昼`, `夜` or `晩` when it follows: `朝ごはん`, `夜勤`, `夜中`.
const COMPOUNDS: &str = "ご御食会礼刊練市晩顔飯休寝間勤景更酌餐年中明半";

struct Chars<'a>(&'a [char]);

impl Chars<'_> {
    fn starts(&self, at: usize, word: &str) -> Option<usize> {
        let mut end = at;
        for c in word.chars() {
            if self.0.get(end) != Some(&c) {
                return None;
            }
            end += 1;
        }
        Some(end)
    }

    fn first<T: Copy>(&self, at: usize, words: &[(&str, T)]) -> Option<(usize, T)> {
        words
            .iter()
            .find_map(|(word, what)| Some((self.starts(at, word)?, *what)))
    }

    /// The number at `at`, at most four digits.
    fn number(&self, at: usize) -> Option<(usize, i64)> {
        let digits = self.0.get(at..)?.iter().take_while(|c| c.is_ascii_digit());
        let digits: String = digits.collect();
        let n = digits.parse().ok().filter(|_| digits.len() <= 4)?;
        Some((at + digits.len(), n))
    }

    fn weekday(&self, at: usize) -> Option<(usize, Weekday)> {
        let day = match self.0.get(at)? {
            '月' => Weekday::Monday,
            '火' => Weekday::Tuesday,
            '水' => Weekday::Wednesday,
            '木' => Weekday::Thursday,
            '金' => Weekday::Friday,
            '土' => Weekday::Saturday,
            '日' => Weekday::Sunday,
            _ => return None,
        };
        let end = self.starts(at + 1, "曜")?;
        Some((self.starts(end, "日").unwrap_or(end), day))
    }

    /// `18:00`, `7時`, `7時半`, `7時15分`: the hour and the minute as they stand, and whether the
    /// form says all 24 hours. The inner `None` is an hour or a minute there is not.
    #[allow(clippy::type_complexity)]
    fn hour(&self, at: usize) -> Option<(usize, Option<(i8, i8, bool)>)> {
        let (end, h) = self.number(at)?;
        if let Some(end) = self.starts(end, ":") {
            let Some((stop, m)) = self.number(end) else {
                return Some((end, None));
            };
            let ok = stop - end == 2 && h < 24 && m < 60;
            return Some((stop, ok.then_some((h as i8, m as i8, true))));
        }
        let end = self.starts(end, "時")?;
        if self.starts(end, "間").is_some() {
            return None;
        }
        let (end, m) = if let Some(half) = self.starts(end, "半") {
            (half, 30)
        } else if let Some((digits, m)) = self.number(end)
            && let Some(minutes) = self.starts(digits, "分")
        {
            (minutes, m)
        } else {
            (end, 0)
        };
        let ok = h < 24 && m < 60;
        Some((end, ok.then_some((h as i8, m as i8, false))))
    }

    /// The clock time at `at`. The inner `None` is one that is not read.
    fn clock(&self, at: usize) -> Option<(usize, Option<Clock>)> {
        let exact = |h: i8, m: i8| Time::new(h, m, 0, 0).ok().map(Clock::Exact);
        if let Some(end) = self.starts(at, "正午") {
            return Some((end, exact(12, 0)));
        }
        for (word, add) in [("午前", 0), ("午後", 12)] {
            if let Some(from) = self.starts(at, word) {
                let Some((end, read)) = self.hour(from) else {
                    return Some((from, None));
                };
                let read = read.filter(|(h, ..)| *h < 12);
                return Some((end, read.and_then(|(h, m, _)| exact(h + add, m))));
            }
        }
        if let Some((from, part)) = self.first(at, PARTS) {
            if let Some((end, read)) = self.hour(from) {
                let read = read.and_then(|(h, m, _)| Some((within(part, h)?, m)));
                return Some((end, read.and_then(|(h, m)| exact(h, m))));
            }
            let next = self.0.get(from);
            if part != Part::Evening && next.is_some_and(|c| COMPOUNDS.contains(*c)) {
                return None;
            }
            return Some((from, Some(Clock::Word(part))));
        }
        let (end, read) = self.hour(at)?;
        let clock = read.and_then(|(h, m, whole)| match h {
            1..=11 if !whole => Some(Clock::Bare(h, m)),
            _ => exact(h, m),
        });
        Some((end, clock))
    }

    /// The day at `at`; the inner `None` is a date there is not.
    fn day(&self, at: usize) -> Option<(usize, Option<Day>)> {
        for (word, day) in [
            ("今週", Day::ThisWeek as fn(Weekday) -> Day),
            ("来週", Day::NextWeek),
        ] {
            if let Some(end) = self.starts(at, word) {
                let from = self.starts(end, "の").unwrap_or(end);
                let (end, name) = self.weekday(from)?;
                return Some((end, Some(day(name))));
            }
        }
        if let Some((end, n)) = self.first(at, DAYS) {
            return Some((end, Some(Day::Plus(n))));
        }
        if let Some((end, name)) = self.weekday(at) {
            return Some((end, Some(Day::Named(name))));
        }
        let (end, n) = self.number(at)?;
        if let Some(end) = self.starts(end, "日後") {
            return Some((end, Some(Day::Plus(n))));
        }
        if let Some(end) = self.starts(end, "週間後") {
            return Some((end, Some(Day::Plus(n * 7))));
        }
        let month_day = |month: i64, day: i64| {
            // A leap year: whether the date is there in the year meant is asked later.
            let (month, day) = (i8::try_from(month).ok()?, i8::try_from(day).ok()?);
            Date::new(2028, month, day).ok()?;
            Some(Day::Dated(month, day))
        };
        if let Some(from) = self.starts(end, "/") {
            let (end, day) = self.number(from)?;
            return Some((end, month_day(n, day)));
        }
        if let Some(from) = self.starts(end, "月") {
            let (end, day) = self.number(from)?;
            return Some((self.starts(end, "日")?, month_day(n, day)));
        }
        let end = self.starts(end, "日")?;
        if self.starts(end, "間").is_some() || self.starts(end, "前").is_some() {
            return None;
        }
        let day = (1..=31).contains(&n).then_some(Day::OfMonth(n as i8));
        Some((end, day))
    }

    /// The distance at `at`, or one that is not read.
    fn distance(&self, at: usize) -> Option<(usize, What)> {
        let (end, n) = self.number(at)?;
        let after = |d| What::Time(When::After(d));
        for (word, what) in [
            ("分後", after(SignedDuration::from_mins(n))),
            ("時間後", after(SignedDuration::from_hours(n))),
            ("分前", What::Unread),
            ("時間前", What::Unread),
            ("時間半後", What::Unread),
            ("日前", What::Unread),
            ("か月後", What::Unknown),
            ("ヶ月後", What::Unknown),
            ("カ月後", What::Unknown),
            ("年後", What::Unknown),
        ] {
            if let Some(end) = self.starts(end, word) {
                let nothing = n == 0 && matches!(what, What::Time(_));
                return Some((end, if nothing { What::Unread } else { what }));
            }
        }
        let hours = self.starts(end, "時間")?;
        let (minutes, _) = self.number(hours)?;
        Some((self.starts(minutes, "分後")?, What::Unread))
    }

    /// What hangs on a day: its clock time, behind `の`, a comma, a space or nothing.
    fn clock_of_day(&self, end: usize) -> Option<(usize, Option<Clock>)> {
        let joints = ["の", "、", " ", ""];
        joints
            .iter()
            .find_map(|joint| self.clock(self.starts(end, joint)?))
    }

    fn unknown(&self, at: usize) -> Option<usize> {
        let word = UNKNOWN.split(' ').find_map(|word| self.starts(at, word));
        let week = || {
            let mut weeks = ["来週", "今週"].into_iter();
            let end = weeks.find_map(|word| self.starts(at, word))?;
            self.day(at).is_none().then_some(end)
        };
        // An hour in signs is not read, and is no reason to answer that it was not.
        let signs = || {
            let sign = |c: &&char| SIGNS.contains(**c);
            let n = self.0.get(at..)?.iter().take_while(sign).count();
            let hour = self.starts(at + n, "時").filter(|_| n > 0)?;
            self.starts(hour, "間").is_none().then_some(hour)
        };
        let mut end = word.or_else(week).or_else(signs)?;
        // `来月の3日`, `毎週月曜 9:00`, `昨日の夕方`: the rest is of that day too.
        loop {
            let next = ["の", " ", ""].iter().find_map(|joint| {
                let from = self.starts(end, joint)?;
                let day = self.day(from).map(|(end, _)| end);
                day.or_else(|| self.clock(from).map(|(end, _)| end))
            });
            match next {
                Some(next) => end = next,
                None => return Some(end),
            }
        }
    }

    /// The end of a date with its year (`2028年1月1日`, `2028/1/1`). It is not read, and its month
    /// and day alone would be another date.
    fn with_year(&self, at: usize) -> Option<usize> {
        let (year, _) = self.number(at)?;
        let signs = ["/", "-"].iter().find_map(|sign| {
            let (month, _) = self.number(self.starts(year, sign)?)?;
            Some(self.number(self.starts(month, sign)?)?.0)
        });
        let words = || {
            let from = self.starts(year, "年")?;
            let mut joints = ["の", "、", " ", ""].iter();
            joints.find_map(|joint| Some(self.day(self.starts(from, joint)?)?.0))
        };
        let end = signs.or_else(words)?;
        Some(self.clock_of_day(end).map_or(end, |(end, _)| end))
    }

    /// The time that begins at `at`.
    fn time(&self, at: usize) -> Option<(usize, What)> {
        let before = at.checked_sub(1).map(|i| self.0[i]);
        let here = *self.0.get(at)?;
        if here.is_ascii_digit()
            && before.is_some_and(|c| c.is_ascii_digit() || matches!(c, ':' | '/' | '.' | '-'))
        {
            return None;
        }
        if let Some(end) = self.unknown(at) {
            return Some((end, What::Unknown));
        }
        if let Some(end) = self.with_year(at) {
            return Some((end, What::Unread));
        }
        for word in ["あとで", "後で"] {
            if let Some(end) = self.starts(at, word) {
                // `会議の後で`, `食べたあとで`: after something else.
                let alone = before.is_none_or(|c| matches!(c, '、' | ' ' | 'を' | 'と' | 'て'));
                let what = if alone {
                    What::Time(When::Later)
                } else {
                    What::Unknown
                };
                return Some((end, what));
            }
        }
        for (word, day, part) in [
            ("今夜", 0, Part::Night),
            ("今晩", 0, Part::Night),
            ("明朝", 1, Part::Morning),
            ("明晩", 1, Part::Night),
        ] {
            if let Some(end) = self.starts(at, word) {
                let from = self.starts(end, "の").unwrap_or(end);
                let then = |clock| What::Time(When::At(Some(Day::Plus(day)), Some(clock)));
                return Some(match self.hour(from) {
                    Some((end, read)) => {
                        let time =
                            read.and_then(|(h, m, _)| Time::new(within(part, h)?, m, 0, 0).ok());
                        let what = time.map_or(What::Unread, |t| then(Clock::Exact(t)));
                        // `明朝9:00前`
                        match self.starts(end, "前") {
                            Some(end) => (end, What::Unread),
                            None => (end, what),
                        }
                    }
                    None => (end, then(Clock::Word(part))),
                });
            }
        }
        if let Some(found) = self.distance(at) {
            return Some(found);
        }
        let (end, what) = match self.day(at) {
            Some((end, None)) => {
                let end = self.clock_of_day(end).map_or(end, |(end, _)| end);
                (end, What::NoDate)
            }
            Some((end, Some(day))) => match self.clock_of_day(end) {
                None => (end, What::Time(When::At(Some(day), None))),
                Some((end, None)) => (end, What::Unread),
                Some((end, clock)) => (end, What::Time(When::At(Some(day), clock))),
            },
            None => match self.clock(at)? {
                (end, None) => (end, What::Unread),
                (end, clock) => (end, What::Time(When::At(None, clock))),
            },
        };
        // `9:00前`: another time than the one that stands there.
        if self.starts(end, "前").is_some() {
            return Some((end + 1, What::Unread));
        }
        Some((end, what))
    }

    fn times(&self) -> Vec<Found> {
        let (mut found, mut at) = (Vec::new(), 0);
        while at < self.0.len() {
            match self.time(at) {
                Some((end, what)) => {
                    found.push(Found {
                        start: at,
                        end,
                        what,
                    });
                    at = end;
                }
                None => at += 1,
            }
        }
        found
    }
}

/// The hour of the day that `h` is behind the word of `part`.
fn within(part: Part, h: i8) -> Option<i8> {
    match (part, h) {
        (Part::Morning, 4..=11) | (Part::Noon, 11..=12) => Some(h),
        (Part::Noon, 1..=3) | (Part::Evening, 3..=7) | (Part::Night, 6..=11) => Some(h + 12),
        _ => None,
    }
}

// ---- which times are meant

struct Meant {
    /// All to come, the earliest first.
    times: Vec<Due>,
    /// It can mean one time only.
    settled: bool,
    past: Option<DateTime>,
}

/// The dates `day` can mean, seen from `now`; `None` when there is no such date.
fn dates(day: Day, now: DateTime) -> Option<Vec<Date>> {
    let today = now.date();
    let plus = |n: i64| today.checked_add(n.days()).ok();
    let since_monday = i64::from(today.weekday().to_monday_zero_offset());
    let of_week = |name: Weekday| i64::from(name.to_monday_zero_offset()) - since_monday;
    let days: Vec<Option<Date>> = match day {
        // In the small hours the day that is meant may be the one after the coming sleep.
        Day::Plus(1) if now.hour() < 4 => vec![plus(0), plus(1)],
        Day::Plus(n) => vec![plus(n)],
        Day::Dated(m, d) => {
            let of = |year| Date::new(year, m, d).ok();
            vec![of(today.year()).or_else(|| of(today.year() + 1))]
        }
        Day::OfMonth(d) => vec![of_month(d, today)],
        Day::Named(name) if name == today.weekday() => vec![plus(0), plus(7)],
        Day::Named(name) => vec![plus(of_week(name).rem_euclid(7))],
        Day::ThisWeek(name) => vec![plus(of_week(name))],
        // On a Sunday the next week begins tomorrow, or today for some.
        Day::NextWeek(name) if since_monday == 6 && name != Weekday::Sunday => {
            vec![plus(of_week(name) + 7), plus(of_week(name) + 14)]
        }
        Day::NextWeek(name) => vec![plus(of_week(name) + 7)],
    };
    days.into_iter().collect()
}

/// The first date from `from` on that is the `d`th of its month.
fn of_month(d: i8, from: Date) -> Option<Date> {
    (0..3).find_map(|n| {
        let month = from.first_of_month().checked_add(n.months()).ok()?;
        let date = Date::new(month.year(), month.month(), d).ok()?;
        (date >= from).then_some(date)
    })
}

/// The date that is meant when `date` is over.
fn next(day: Option<Day>, date: Date) -> Option<Date> {
    match day {
        Some(Day::Dated(m, d)) => Date::new(date.year() + 1, m, d).ok(),
        Some(Day::OfMonth(d)) => of_month(d, date.tomorrow().ok()?),
        Some(Day::Named(_) | Day::ThisWeek(_) | Day::NextWeek(_)) => {
            date.checked_add(7.days()).ok()
        }
        _ => date.tomorrow().ok(),
    }
}

/// `None` when there is no such date.
fn meant(when: When, now: Timestamp, zone: &TimeZone, words: &TimeWords) -> Option<Meant> {
    let here = zone.to_datetime(now);
    let due = |local: DateTime| {
        // A time that daylight saving skips or repeats is read as `later.rs` reads 9:00.
        let at = zone.to_timestamp(local).ok()?;
        Some(Due {
            at,
            local: Some(local),
        })
    };
    let after = |d: SignedDuration| {
        let at = now.checked_add(d).ok()?;
        Some(Due { at, local: None })
    };
    let (day, clock) = match when {
        When::After(d) => {
            return Some(Meant {
                times: vec![after(d)?],
                settled: true,
                past: None,
            });
        }
        When::Later => {
            let morning = here.date().tomorrow().ok()?.to_datetime(words.morning);
            let mut times = vec![after(SignedDuration::from_hours(1))?, due(morning)?];
            times.sort_by_key(|d| d.at);
            return Some(Meant {
                times,
                settled: false,
                past: None,
            });
        }
        When::At(day, clock) => (day, clock),
    };
    let dates = match day {
        Some(day) => dates(day, here)?,
        None => vec![here.date()],
    };
    let clocks = match clock {
        None => vec![words.morning, words.evening],
        Some(Clock::Exact(t)) => vec![t],
        Some(Clock::Bare(h, m)) => vec![
            Time::new(h, m, 0, 0).ok()?,
            Time::new(h + 12, m, 0, 0).ok()?,
        ],
        Some(Clock::Word(part)) => vec![match part {
            Part::Morning => words.morning,
            Part::Noon => words.noon,
            Part::Evening => words.evening,
            Part::Night => words.night,
        }],
    };
    let pairs = |dates: &[Date]| {
        let of = |d: &Date| clocks.iter().map(|t| d.to_datetime(*t)).collect::<Vec<_>>();
        let mut all: Vec<Due> = dates.iter().flat_map(of).filter_map(due).collect();
        all.sort_by_key(|d| d.at);
        all
    };
    let all = pairs(&dates);
    let to_come =
        |all: &[Due]| -> Vec<Due> { all.iter().filter(|d| d.at > now).copied().collect() };
    let times = to_come(&all);
    // `夕方に` alone means the next one, today's or tomorrow's.
    let any_day = day.is_none() && matches!(clock, Some(Clock::Word(_)));
    if !times.is_empty() {
        return Some(Meant {
            settled: all.len() == 1 && !any_day,
            times,
            past: None,
        });
    }
    let nexts: Vec<Date> = dates.iter().filter_map(|d| next(day, *d)).collect();
    let past = all.first().filter(|_| all.len() == 1 && !any_day);
    Some(Meant {
        times: to_come(&pairs(&nexts)),
        settled: false,
        past: past.and_then(|d| d.local),
    })
}

// ---- the matter

/// How the matter is marked as something to be told of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    /// `のこと`, `の件`.
    Topic,
    /// `って`, `と`.
    Said,
    /// `を`.
    Object,
    None,
}

const MARKS: &[(&str, Mark)] = &[
    ("のことを", Mark::Topic),
    ("のこと", Mark::Topic),
    ("の件を", Mark::Topic),
    ("の件", Mark::Topic),
    ("って", Mark::Said),
    ("と", Mark::Said),
    ("を", Mark::Object),
];

const GAPS: [char; 3] = ['、', ' ', '\u{3000}'];

/// The words of `raw` without their mark.
fn matter(raw: &str) -> (&str, Mark) {
    let raw = raw.trim_matches(GAPS);
    let marked = MARKS
        .iter()
        .find_map(|(mark, what)| Some((raw.strip_suffix(mark)?, *what)));
    let (body, mark) = marked.unwrap_or((raw, Mark::None));
    (body.trim_matches(GAPS), mark)
}

fn is_word(c: char) -> bool {
    let kanji = matches!(c, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '々');
    kanji || matches!(c, '\u{30a1}'..='\u{30fa}')
}

/// Whether `body` holds a verb or a noun that a time before it may belong to: `始まる会議`, `締切`.
fn takes_a_time(body: &str) -> bool {
    let nouns = ["開始", "開催", "締切", "到着", "出発", "予定", "集合"];
    let chars: Vec<char> = body.chars().collect();
    nouns.iter().any(|n| body.starts_with(n))
        || chars
            .windows(2)
            .any(|w| "うくぐすつぬぶむるただい".contains(w[0]) && is_word(w[1]))
}

/// Signs and words that a date can hold beside what is read as a time.
const DATE_SIGNS: &str = "一二三四五六七八九十年月日週曜旬旦末毎隔翌昨盆祝";
const DATE_WORDS: [&str; 5] = ["次の", "クリスマス", "イブ", "連休", "あす"];
/// Names of a day that are not read. At the head of a matter one can be the day of the time behind
/// it: `あすの会議を9:00に`.
const DAY_NAMES: &str = "あす 本日 元旦 元日 正月 大晦日 クリスマス イブ 次の 昨 翌 祝日 平日";

/// Whether `body`, which stands beside a time, may hold a part of that time that was not read:
/// `振込を2028年12月` before `28日9:00`, `振込を第2` before `金曜9:00`.
fn may_date(body: &str) -> bool {
    let sign = |c: char| c.is_numeric() || DATE_SIGNS.contains(c);
    // A weekday by its sign alone, as in `（金）`: not a part of a word such as `入金` or `お金`.
    let mut words = body.split(['（', '）', '(', ')', '、', ' ', '\u{3000}', 'の', 'を']);
    let weekday = words.any(|w| matches!(w, "火" | "水" | "木" | "金" | "土"));
    weekday || body.contains(sign) || DATE_WORDS.iter().any(|w| body.contains(w))
}

/// Whether `body` ends in a number of a unit of time, which a `と` joins to the time behind it:
/// `振込を1時間` before `と30分後`.
fn ends_in_a_time(body: &str) -> bool {
    let units = [
        "時間", "時", "分", "週間", "日", "か月", "ヶ月", "カ月", "月", "年",
    ];
    let digit = |c: char| c.is_numeric() || SIGNS.contains(c);
    let mut numbers = units.iter().filter_map(|unit| body.strip_suffix(unit));
    numbers.any(|n| n.ends_with(digit))
}

/// Whether a matter with no mark is one phrase: what follows an `を` or a `のこと` within it is not
/// of the matter (`振込を元旦` before `18:00`, `薬を早めに` behind `明日の朝`), but for a verb
/// (`薬を飲む`).
fn one_phrase(body: &str) -> bool {
    let ends = |c: char| "うくぐすつぬぶむる".contains(c);
    let verb = |tail: &str| tail.contains(is_word) && tail.ends_with(ends);
    let object = body.rsplit_once('を').is_none_or(|(_, tail)| verb(tail));
    object && !body.contains("のこと") && !body.contains("の件")
}

/// Words of an event or another time that a time beside them can hang on: `会議が終わったら薬`.
const EVENTS: &str = "たら だら 次第 後 あと まで から なら 今度 今回 次回";

/// Whether the matter `body` is one phrase with nothing in it that a time beside it can belong to.
/// Only such a matter is remembered at once.
fn is_plain(body: &str) -> bool {
    let event = EVENTS.split(' ').any(|e| body.contains(e));
    !event && !body.contains('は') && !parted(body) && !may_date(body) && one_phrase(body)
}

/// Whether `body` has the `は`, but for the one of `ごはん`, that sets words apart from the rest.
fn has_topic(body: &str) -> bool {
    body.replace("ごはん", "").contains('は')
}

/// Whether `body` holds more than one phrase: `元旦は薬`, `病院に電話`.
fn parted(body: &str) -> bool {
    has_topic(body) || body.contains('に') || body.contains(GAPS)
}

/// Whether a matter with no time that is read names one: `昼休みに薬`, `大晦日に振込`.
fn names_a_time(body: &str) -> bool {
    let words = "たら だら 次第 後に 後、 あとに まで 前に 休みに 明けに";
    may_date(body) || words.split(' ').any(|w| body.contains(w))
}

/// Whether `body`, which stands behind a time, begins with the rest of that time: `PM に`, and
/// behind a time that is not exact also `七時に`.
fn begins_with_a_time(body: &str, exact: bool) -> bool {
    let head = body.split(['に', 'は', '、', ' ', '\u{3000}']).next();
    let head = head.unwrap_or(body);
    let letters: String = head.chars().filter(|c| c.is_alphanumeric()).collect();
    let half = matches!(letters.to_ascii_lowercase().as_str(), "am" | "pm");
    half || (!exact && ends_in_a_time(head.strip_suffix('半').unwrap_or(head)))
}

/// Whether `body` can be a question.
fn asks(body: &str) -> bool {
    let words = ["何", "いつ", "どこ", "誰", "どう", "なぜ", "いくら"];
    words.iter().any(|w| body.contains(w)) || body.ends_with('か')
}

/// Words behind a time that make it less than exact, a longer one before the one it begins with.
const LOOSE: &str = "には までに までごろに ごろ 頃に 頃 ころ から 以降に 以降 過ぎに 過ぎ くらいに くらい ぐらいに ぐらい";

/// What stands behind a time that opens the sentence or stands within it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Behind {
    /// `に` alone.
    At,
    /// A comma or a space, also behind `に`.
    Gap,
    /// `の`: the time is the matter's own.
    Of,
    Nothing,
}

fn behind(rest: &str) -> (Behind, bool, &str) {
    let loose = LOOSE.split(' ').find_map(|word| rest.strip_prefix(word));
    let (rest, loose) = (loose.unwrap_or(rest), loose.is_some());
    if let Some(rest) = rest.strip_prefix('の') {
        return (Behind::Of, loose, rest);
    }
    let (at, rest) = match rest.strip_prefix('に') {
        Some(rest) => (Behind::At, rest),
        None => (Behind::Nothing, rest),
    };
    if rest.starts_with(GAPS) {
        return (Behind::Gap, loose, rest);
    }
    (at, loose, rest)
}

/// Which case `text`, a whole message of the person's, is.
pub(super) fn read(text: &str, now: Timestamp, zone: &TimeZone, words: &TimeWords) -> Read {
    let text = text.trim();
    let last = text.lines().next_back().unwrap_or_default();
    if text.lines().count() > 1 {
        // A pasted mail can end in any everyday word.
        let strong = asking(without_end(&narrow(last)), false).is_some_and(|a| a.1 == Verb::Strong);
        return if strong { Read::NotTaken } else { Read::Talk };
    }
    let line = unquoted(text);
    let whole = line.len() == text.len() && text.chars().count() <= LONGEST;
    let narrowed = narrow(line);
    let Some((ask, verb)) = asking(without_end(&narrowed), true) else {
        return Read::Talk;
    };
    let strong = verb == Verb::Strong;
    let chars: Vec<char> = narrowed.chars().take(ask).collect();
    let sentence = Chars(&chars);
    let found = sentence.times();
    let times: Vec<Found> = found
        .iter()
        .filter(|f| f.what != What::Unknown)
        .copied()
        .collect();
    // The words as they were written: `narrow` keeps each character's place.
    let written: Vec<char> = line.chars().take(ask).collect();
    let part = |from: usize, to: usize| written[from..to].iter().collect::<String>();

    let Some(time) = times.last().copied() else {
        // `リマインド` alone at the end of a sentence with no time is a word, not a request.
        if !strong || asking(without_end(&narrowed), false).is_none() {
            return Read::Talk;
        }
        if !whole || !found.is_empty() {
            return Read::NotTaken;
        }
        let before = part(0, ask);
        let (body, _) = matter(&before);
        if !body.chars().any(char::is_alphanumeric) {
            return Read::Ask(Missing::Words);
        }
        if names_a_time(body) {
            return Read::NotTaken;
        }
        return match meant(When::Later, now, zone, words) {
            Some(meant) => Read::Card(proposal(body, meant)),
            None => Read::NotTaken,
        };
    };
    let rest = part(time.end, ask);
    // `9:00ごろリマインドして`: only the asking stands behind the time there too.
    let about = LOOSE.split(' ').find_map(|word| rest.strip_prefix(word));
    let direct = matches!(about.unwrap_or(&rest).trim_matches(GAPS), "" | "に");
    let day_alone = |f: &Found| matches!(f.what, What::Time(When::At(Some(_), None)));
    if !strong && times.iter().all(day_alone) && rest.starts_with('の') {
        // `明日の天気を教えて`: or every question about a day would get a card.
        return Read::Talk;
    }
    let unread = times.iter().any(|f| f.what == What::Unread);
    if !whole || unread || (times.len() > 1 && !direct) {
        return Read::NotTaken;
    }

    let (behind, loose, after) = behind(&rest);
    let opens = time.start == 0;
    let raw = if direct {
        part(0, time.start)
    } else if opens {
        after.to_string()
    } else {
        part(0, ask)
    };
    let (mut body, mut mark) = matter(&raw);
    let said: String = chars[time.start..time.end].iter().collect();
    let days = said.contains("日後") || said.contains("週間後");
    let distance = days || matches!(time.what, What::Time(When::After(_)));
    if direct && mark == Mark::Said && distance {
        // `会議が終わって30分後に`: no mark there.
        (body, mark) = (raw.trim_matches(GAPS), Mark::None);
    }
    if direct && mark == Mark::None {
        body = body.strip_suffix('は').unwrap_or(body).trim_matches(GAPS);
    }
    if !direct {
        // `明日9:00は振込を`
        body = body.strip_prefix('は').unwrap_or(body);
    }
    let own = !direct && behind == Behind::Of;
    let marked = matches!(mark, Mark::Topic | Mark::Said);
    // With `に` the time can belong to a verb of the matter; a marked matter is still to be told.
    let taken = !direct && opens && behind == Behind::At && takes_a_time(body);
    let question = !strong && (asks(body) || own || (taken && !marked));
    let when = match time.what {
        What::Time(when) => when,
        _ if question => return Read::NotTaken,
        _ => return Read::Ask(Missing::Date),
    };
    if !body.chars().any(char::is_alphanumeric) {
        return Read::Ask(Missing::Words);
    }
    let Some(meant) = meant(when, now, zone, words) else {
        return if question {
            Read::NotTaken
        } else {
            Read::Ask(Missing::Date)
        };
    };
    if meant.times.is_empty() {
        return Read::NotTaken;
    }
    // Whether a part of the time may stand unread beside it (`whole`), which offers no time at all,
    // and whether the sentence can mean nothing but this matter at this time (`belongs`).
    let (day, clock) = match when {
        When::At(day, clock) => (day, clock),
        _ => (None, None),
    };
    // A day that no word beside it changes; a distance has none, for it may count from an event.
    let named = matches!(
        day,
        Some(Day::Plus(_) | Day::ThisWeek(_) | Day::NextWeek(_))
    ) && !days;
    let lead = part(0, time.start);
    let earlier = found.iter().any(|f| f.end <= time.start);
    let signs = earlier || may_date(&lead);
    let (whole, belongs) = if direct && matches!(mark, Mark::Topic | Mark::Object) {
        // `元旦は薬を7:00に`, and `あすの会議を9:00に`: the day of the clock time stands ahead, or
        // the month of a day (`来月の振込を28日9:00に`).
        let ahead = earlier || DAY_NAMES.split(' ').any(|name| body.starts_with(name));
        let alone = matches!(when, When::At(None | Some(Day::OfMonth(_)), _));
        let torn = (parted(body) && signs) || (mark == Mark::Object && alone && ahead);
        let plain = is_plain(body) && !earlier && !body.contains(['て', 'で']);
        (named || !torn, plain && !loose)
    } else if direct {
        // With no mark, or with `は`: one phrase alone, `会議終了` before `30分後に`.
        let one = !has_topic(body) && !body.contains('を') && !body.contains(GAPS);
        (one && !signs, false)
    } else {
        let exact = matches!(clock, Some(Clock::Exact(_)));
        // `明日の朝、七時に`: an hour in signs behind the time can be the one that is meant.
        let hour = |f: &Found| f.start >= time.end && SIGNS.contains(chars[f.start]);
        let (tail, _) = matter(after);
        let dated = |tail: &str| {
            let head = tail.split_once(['に', 'は', '、', ' ', '\u{3000}']);
            head.is_some_and(|(head, _)| may_date(head))
        };
        // `明日の早朝6:00に`: an unknown time right behind the one that is read, or a part of the
        // day anywhere behind it. `明日の昼休みに`: words that name the time within the day.
        let next = |f: &Found| {
            let between = chars.get(time.end..f.start);
            let near = between.is_some_and(|b| matches!(b, [] | ['の' | ' ']));
            let mut hours = HOURS.split(' ');
            let hour = hours.any(|h| sentence.starts(f.start, h).is_some());
            near || (hour && f.start >= time.end)
        };
        let unread = found.iter().any(|f| f.what == What::Unknown && next(f));
        let within_day = behind == Behind::Of && !exact && (!opens || parted(tail));
        let more = unread
            || within_day
            || (!exact && found.iter().any(hour))
            || begins_with_a_time(tail, exact)
            || (matches!(when, When::At(None, _)) && dated(tail));
        let later = found.iter().any(|f| f.start >= time.end);
        let plain = is_plain(body) && !later && !loose && !taken && mark != Mark::None;
        let lead = lead.trim_matches(GAPS);
        let ahead = if distance {
            !has_topic(lead) && !lead.contains('を') && !lead.contains(GAPS)
        } else {
            named || matches!(day, Some(Day::Dated(..)))
        };
        let joined = matches!(behind, Behind::At | Behind::Gap);
        let whole = !more && (opens || (ahead && !signs));
        (whole, opens && plain && joined)
    };
    if !whole {
        return Read::NotTaken;
    }
    let to_tell = match mark {
        Mark::Topic => true,
        // `田中さんに遅れるって言って` can mean telling somebody else.
        Mark::Said => !body.contains('に'),
        Mark::Object => verb != Verb::Say,
        Mark::None => strong,
    };
    if question {
        Read::Both(proposal(body, meant))
    } else if belongs && to_tell && meant.settled && times.len() == 1 {
        Read::Clear(body.to_string(), meant.times[0])
    } else {
        Read::Card(proposal(body, meant))
    }
}

fn proposal(body: &str, meant: Meant) -> Proposal {
    Proposal {
        body: body.to_string(),
        times: meant.times,
        past: meant.past,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::tz;

    /// Saturday 2026-12-26, 10:00.
    const NOW: &str = "2026-12-26T10:00";

    fn read_at(now: &str, text: &str) -> Read {
        let zone = TimeZone::fixed(tz::offset(9));
        let now = zone.to_timestamp(now.parse().unwrap()).unwrap();
        assert!(may_be(text) || read(text, now, &zone, &TimeWords::default()) == Read::Talk);
        read(text, now, &zone, &TimeWords::default())
    }

    /// The case, the words and the times, a distance as its minutes.
    fn said(now: &str, text: &str) -> String {
        let zone = TimeZone::fixed(tz::offset(9));
        let start = zone.to_timestamp(now.parse().unwrap()).unwrap();
        let time = |d: &Due| match d.local {
            Some(local) => local.strftime("%m-%d %H:%M").to_string(),
            None => format!("+{}m", d.at.duration_since(start).as_mins()),
        };
        let card = |name: &str, p: &Proposal| {
            let times: Vec<String> = p.times.iter().map(time).collect();
            let past = if p.past.is_some() { " past" } else { "" };
            format!("{name}{past} [{}] {}", p.body, times.join(", "))
        };
        match read_at(now, text) {
            Read::Clear(body, due) => format!("clear [{body}] {}", time(&due)),
            Read::Card(p) => card("card", &p),
            Read::Both(p) => card("both", &p),
            Read::Ask(Missing::Words) => "no words".into(),
            Read::Ask(Missing::Date) => "no date".into(),
            Read::NotTaken => "not taken".into(),
            Read::Talk => "talk".into(),
        }
    }

    fn check(now: &str, table: &[(&str, &str)]) {
        for (text, expected) in table {
            assert_eq!(said(now, text), *expected, "{text}");
        }
    }

    #[test]
    fn the_owners_example_and_its_variants() {
        let friday = "clear [振り込み] 01-01 17:00";
        check(
            NOW,
            &[
                ("金曜の夕方に、振り込みのこと言って", friday),
                ("金曜の夕方に振り込みのこと言って", friday),
                ("金曜の夕方、振り込みのこと言って", friday),
                ("金曜の夕方 振り込みのこと言って", friday),
                ("金曜の夕方　振り込みのこと言って", friday),
                ("金曜の夕方に、振り込みの件言って", friday),
                ("金曜の夕方に、振り込みの件を言って", friday),
                ("金曜の夕方に、振り込みのことを教えて", friday),
                ("金曜の夕方に、振り込みのこと知らせて", friday),
                ("金曜日の夕方に、振り込みのこと言ってください。", friday),
                ("金曜の夕方に、振り込みのこと言ってくれる？", friday),
                ("金曜の夕方に、振り込みのこと言っといてね", friday),
                ("振り込みのこと、金曜の夕方に言って", friday),
                ("金曜の夕方に振り込みを知らせて", friday),
                (
                    "金曜の夕方に薬飲んでって言って",
                    "clear [薬飲んで] 01-01 17:00",
                ),
                (
                    "金曜の夕方振り込みのこと言って",
                    "card [振り込み] 01-01 17:00",
                ),
                (
                    "金曜の夕方に振り込みを教えて",
                    "card [振り込み] 01-01 17:00",
                ),
                (
                    "金曜の夕方に振り込みを言って",
                    "card [振り込み] 01-01 17:00",
                ),
                (
                    "金曜の夕方に田中さんに遅れるって言って",
                    "card [田中さんに遅れる] 01-01 17:00",
                ),
                (
                    "金曜に、振り込みのこと言って",
                    "card [振り込み] 01-01 09:00, 01-01 17:00",
                ),
                (
                    "夕方に、振り込みのこと言って",
                    "card [振り込み] 12-26 17:00",
                ),
                (
                    "金曜の夕方の振り込みのこと教えて",
                    "both [振り込み] 01-01 17:00",
                ),
                (
                    "明日9:00の会議の場所を教えて",
                    "both [会議の場所] 12-27 09:00",
                ),
                ("金曜の夕方に言って", "no words"),
            ],
        );
    }

    #[test]
    fn what_shows_nothing() {
        for text in [
            "明日の天気を教えて",
            "明日の会議のこと教えて",
            "金曜の夕方に、振り込みのことよろしく",
            "金曜の夕方に、振り込みのこと教えてもらえると助かる",
            "金曜の夕方に振り込みしなきゃ",
            "振り込みのこと言って",
            "週末に、振り込みのこと言って",
            "来月の頭に、振り込みのこと言って",
            "来月の3日に、振り込みのこと言って",
            "昨日の夕方の振り込みのこと言って",
            "言って、金曜の夕方に振り込みのこと",
            "お世話になります。\n明日9:00に振り込みのこと言って",
            "明日9:00に振り込みのこと教えてくれた？",
            "明日9:00に振り込みのこと言わないで",
            "リマインドって何？",
            "昨日のリマインド",
            "",
            "言って",
        ] {
            assert_eq!(said(NOW, text), "talk", "{text}");
        }
    }

    #[test]
    fn a_strong_word_and_what_the_time_belongs_to() {
        check(
            NOW,
            &[
                ("明日9:00に振込をリマインドして", "clear [振込] 12-27 09:00"),
                (
                    "明日9:00に振込リマインドお願いします",
                    "card [振込] 12-27 09:00",
                ),
                ("明日9:00に振込をリマインド", "clear [振込] 12-27 09:00"),
                (
                    "明日９：００に振込を思い出させて",
                    "clear [振込] 12-27 09:00",
                ),
                (
                    "明日9:00に始まる会議をリマインドして",
                    "card [始まる会議] 12-27 09:00",
                ),
                (
                    "明日9:00に締切の書類をリマインドして",
                    "card [締切の書類] 12-27 09:00",
                ),
                (
                    "明日9:00に始まる会議の場所を教えて",
                    "both [始まる会議の場所] 12-27 09:00",
                ),
                ("明日9:00に買い物のこと言って", "card [買い物] 12-27 09:00"),
                (
                    "明日10:00の会議を今日18:00にリマインドして",
                    "card [明日10:00の会議] 12-26 18:00",
                ),
                ("明日10:00の会議と18:00の会議をリマインドして", "not taken"),
                (
                    "明日9:00に何をするか教えて",
                    "both [何をするか] 12-27 09:00",
                ),
                ("明日9:00までに振込のこと言って", "card [振込] 12-27 09:00"),
                ("明日9:00前に振込をリマインドして", "not taken"),
                ("会議の10分前にリマインドして", "not taken"),
                ("振込をリマインドして", "card [振込] +60m, 12-27 09:00"),
                ("あとで振込のこと言って", "card [振込] +60m, 12-27 09:00"),
                ("リマインドして", "no words"),
                ("週末に振込をリマインドして", "not taken"),
                ("毎朝9:00に薬をリマインドして", "not taken"),
                ("「明日9:00に振込をリマインドして」", "not taken"),
                ("> 明日9:00に振込をリマインドして", "not taken"),
                (
                    "お世話になります。\n明日9:00に振込をリマインドして",
                    "not taken",
                ),
            ],
        );
        let long = format!("明日9:00に、{}のこと言って", "あ".repeat(300));
        assert_eq!(said(NOW, &long), "not taken");
    }

    #[test]
    fn clock_times() {
        let of = |time: &str| said(NOW, &format!("明日{time}に、振込のこと言って"));
        for (time, at) in [
            ("18:00", "18:00"),
            ("の12時", "12:00"),
            ("23時15分", "23:15"),
            ("0時", "00:00"),
            ("正午", "12:00"),
            ("午前0時", "00:00"),
            ("午前11時半", "11:30"),
            ("午後0時", "12:00"),
            ("午後11時", "23:00"),
            ("の朝4時", "04:00"),
            ("の朝11時", "11:00"),
            ("の昼11時", "11:00"),
            ("の昼12時半", "12:30"),
            ("の昼3時", "15:00"),
            ("の夕方3時", "15:00"),
            ("の夕方7時", "19:00"),
            ("の夜6時", "18:00"),
            ("の夜11時", "23:00"),
            ("の朝", "09:00"),
            ("のお昼", "12:00"),
            ("の夕方", "17:00"),
            ("の夜", "20:00"),
        ] {
            assert_eq!(of(time), format!("clear [振込] 12-27 {at}"), "{time}");
        }
        for time in ["の朝2時", "の夜3時", "25:00", "18:75", "午後13時", "24時"] {
            assert_eq!(of(time), "not taken", "{time}");
        }
        assert_eq!(of("7時"), "card [振込] 12-27 07:00, 12-27 19:00");
        assert_eq!(of("の7時半"), "card [振込] 12-27 07:30, 12-27 19:30");
        check(
            NOW,
            &[
                ("30分後に振込のこと言って", "clear [振込] +30m"),
                ("2時間後に、振込のこと言って", "clear [振込] +120m"),
                ("18:00に振込のこと言って", "clear [振込] 12-26 18:00"),
                ("今夜、振込のこと言って", "clear [振込] 12-26 20:00"),
                ("今夜8時半に振込のこと言って", "clear [振込] 12-26 20:30"),
                ("今日7時に振込のこと言って", "card [振込] 12-26 19:00"),
                ("明日の朝ごはんのこと言って", "talk"),
            ],
        );
    }

    #[test]
    fn days() {
        let of = |now: &str, day: &str| said(now, &format!("{day}9:00に、振込のこと言って"));
        for (day, at) in [
            ("あさって", "12-28"),
            ("3日後の", "12-29"),
            ("2週間後の", "01-09"),
            ("12月28日", "12-28"),
            ("12/28 ", "12-28"),
            ("28日の", "12-28"),
            ("5日の", "01-05"),
            ("31日の", "12-31"),
            ("月曜の", "12-28"),
            ("来週の月曜", "12-28"),
            ("来週日曜日の", "01-03"),
            ("今週の日曜", "12-27"),
        ] {
            assert_eq!(of(NOW, day), format!("clear [振込] {at} 09:00"), "{day}");
        }
        // Days that people mean differently.
        let morning = "2026-12-26T08:00";
        assert_eq!(of(morning, "土曜"), "card [振込] 12-26 09:00, 01-02 09:00");
        let night = "2026-12-27T01:00";
        assert_eq!(of(night, "明日"), "card [振込] 12-27 09:00, 12-28 09:00");
        let sunday = "2026-12-27T10:00";
        assert_eq!(
            of(sunday, "来週の月曜"),
            "card [振込] 12-28 09:00, 01-04 09:00"
        );
        assert_eq!(of(sunday, "来週の日曜"), "clear [振込] 01-03 09:00");
        assert_eq!(of(NOW, "2月30日"), "no date");
        assert_eq!(of(NOW, "2月29日"), "no date");
        assert_eq!(of(NOW, "32日"), "no date");
        assert_eq!(said(NOW, "2月30日9:00の会議の場所を教えて"), "not taken");
        // Four times at the most.
        assert_eq!(
            said("2026-12-26T06:00", "土曜7時に、振込のこと言って"),
            "card [振込] 12-26 07:00, 12-26 19:00, 01-02 07:00, 01-02 19:00"
        );
    }

    /// Saturday 2026-12-26 at each of these clock times: what a clock time means turns on them.
    const CLOCKS: [&str; 5] = ["01:00", "06:00", "10:00", "18:30", "23:30"];

    /// The times that `right` means at `clock` of that Saturday, and whether that is one time only.
    /// A part is `HH:MM` (the next one), `+DAYS HH:MM`, `MM-DD HH:MM` or `+MINUTESm`.
    fn right_times(clock: &str, right: &str) -> (Vec<String>, bool) {
        let mut times = Vec::new();
        let mut one = !right.contains('|');
        for part in right.split('|').filter(|p| !p.is_empty()) {
            let Some((day, at)) = part.split_once(' ') else {
                if part.starts_with('+') {
                    times.push(part.to_string());
                } else {
                    // Today's when it is to come; else a card asks about tomorrow's.
                    let today = part > clock;
                    one &= today;
                    times.push(format!("12-{} {part}", if today { 26 } else { 27 }));
                }
                continue;
            };
            match day.strip_prefix('+').map(|n| n.parse::<i64>().unwrap()) {
                Some(n) => {
                    // Before 4:00 `明日` can mean the day after the coming sleep.
                    if n == 1 && clock < "04:00" {
                        one = false;
                        times.push(format!("12-26 {at}"));
                    }
                    let date = Date::new(2026, 12, 26).unwrap() + n.days();
                    times.push(format!("{} {at}", date.strftime("%m-%d")));
                }
                None => times.push(part.to_string()),
            }
        }
        (times, one)
    }

    /// Each time that is remembered or offered in `said`'s answer.
    fn offered(class: &str) -> Vec<&str> {
        let kept = ["clear", "card", "both"];
        let times = kept.iter().any(|k| class.starts_with(k));
        let times = class.rsplit_once("] ").filter(|_| times);
        times.map_or(Vec::new(), |(_, times)| times.split(", ").collect())
    }

    /// Ordinary ways to say a time, each with its outcome when it opens a request and with the times
    /// it can mean. `once` is remembered at once where it means one time to come, `card` is asked
    /// about, `no` offers nothing. At every clock time and in any place of the sentence, no other
    /// time is remembered or offered.
    #[test]
    fn ordinary_ways_to_say_a_time() {
        let table = [
            // The hour, in digits, wide digits and signs.
            ("18:00", "once", "18:00"),
            ("１８：００", "once", "18:00"),
            ("18時", "once", "18:00"),
            ("１８時", "once", "18:00"),
            ("18時半", "once", "18:30"),
            ("9:00", "once", "09:00"),
            ("6時", "card", "06:00|18:00"),
            ("６時", "card", "06:00|18:00"),
            ("六時", "no", ""),
            ("十八時", "no", ""),
            ("正午", "once", "12:00"),
            ("明日9:00", "once", "+1 09:00"),
            ("明日の9:30", "once", "+1 09:30"),
            ("明日9時", "card", "+1 09:00|+1 21:00"),
            ("明日の9時半", "card", "+1 09:30|+1 21:30"),
            ("明日の六時", "no", ""),
            ("明日の25時", "no", ""),
            // Not quite that time.
            ("明日9時前", "no", ""),
            ("明日9時5分前", "no", ""),
            ("明日9時過ぎ", "card", "+1 09:00|+1 21:00"),
            ("明日9:00過ぎ", "card", "+1 09:00"),
            ("明日9:00ごろ", "card", "+1 09:00"),
            ("明日9:00頃", "card", "+1 09:00"),
            ("明日9:00までに", "card", "+1 09:00"),
            ("明日9:00には", "card", "+1 09:00"),
            ("明日9:00以降", "card", "+1 09:00"),
            // The half and the part of the day, with an hour and without, before and behind it.
            ("午後6時", "once", "18:00"),
            ("明日の午前9時", "once", "+1 09:00"),
            ("明日の午後3時半", "once", "+1 15:30"),
            ("明日の午前", "no", ""),
            ("明日の午前中", "no", ""),
            ("明日の午後", "no", ""),
            ("明日11:00 PM", "no", ""),
            ("明日11:00PM", "no", ""),
            ("明日PM 11:00", "no", ""),
            ("朝", "card", "09:00"),
            ("明日の朝", "once", "+1 09:00"),
            ("明日の朝には", "card", "+1 09:00"),
            ("朝7時", "once", "07:00"),
            ("明日の朝7時", "once", "+1 07:00"),
            ("明日朝7時", "once", "+1 07:00"),
            ("明日の朝9時半", "once", "+1 09:30"),
            ("明日の朝の9時", "no", ""),
            ("明日の朝七時", "no", ""),
            ("明日の朝、七時", "no", ""),
            ("明日9時、朝", "no", ""),
            ("明日の昼", "once", "+1 12:00"),
            ("明日の昼1時", "once", "+1 13:00"),
            ("明日の昼の1時", "no", ""),
            ("明日のお昼過ぎ", "card", "+1 12:00"),
            ("明日の昼前", "no", ""),
            ("明日の夕方", "once", "+1 17:00"),
            ("明日の夕方5時", "once", "+1 17:00"),
            ("明日の夕方、5時", "no", ""),
            // A part of the day that is not read, behind a day that is.
            ("明日の早朝6:00", "no", ""),
            ("明日の早朝", "no", ""),
            ("明日早朝6時", "no", ""),
            ("明日、早朝6:00", "no", ""),
            ("明日の深夜1:00", "no", ""),
            ("明日の夜中", "no", ""),
            ("明日の明け方5時", "no", ""),
            ("今日の深夜", "no", ""),
            ("月曜の早朝6:00", "no", ""),
            ("28日の未明", "no", ""),
            ("12月28日 早朝6:00", "no", ""),
            ("2日後の早朝6:00", "no", ""),
            ("明日の昼休み", "no", ""),
            ("明日の始業前", "no", ""),
            ("明日の夕食後", "no", ""),
            ("月曜の放課後", "no", ""),
            ("夜8時", "once", "20:00"),
            ("夜の8時", "no", ""),
            ("晩8時", "once", "20:00"),
            ("明日の夜12時", "no", ""),
            ("明日の夜遅く", "card", "+1 20:00"),
            ("明日の夜、遅く", "card", "+1 20:00"),
            ("明日の晩", "once", "+1 20:00"),
            ("明日の晩8時", "once", "+1 20:00"),
            ("今夜", "once", "20:00"),
            ("今夜9時", "once", "21:00"),
            ("今夜1時", "no", ""),
            ("今晩", "once", "20:00"),
            ("今晩8時", "once", "20:00"),
            // Days.
            ("今日", "card", "09:00|17:00"),
            ("今日の夕方", "once", "17:00"),
            ("今日中", "no", ""),
            ("本日18:00", "no", ""),
            ("明日", "card", "+1 09:00|+1 17:00"),
            ("あす18:00", "no", ""),
            ("あす7時", "no", ""),
            ("明朝", "once", "+1 09:00"),
            ("明朝7時", "once", "+1 07:00"),
            ("明朝9:00", "once", "+1 09:00"),
            ("明晩", "once", "+1 20:00"),
            ("明晩8時", "once", "+1 20:00"),
            ("翌朝7時", "no", ""),
            ("翌晩8時", "no", ""),
            ("今朝7時", "no", ""),
            ("昨晩8時", "no", ""),
            ("昨夜8時", "no", ""),
            ("前日の18:00", "no", ""),
            ("当日9:00", "no", ""),
            ("明日中", "no", ""),
            ("明後日の9:00", "once", "+2 09:00"),
            ("明後日の朝", "once", "+2 09:00"),
            ("あさって9:00", "once", "+2 09:00"),
            ("しあさっての9:00", "no", ""),
            ("来週9:00", "no", ""),
            ("来週月曜", "card", "12-28 09:00|12-28 17:00"),
            ("来週の月曜9:00", "once", "12-28 09:00"),
            ("再来週の月曜9:00", "no", ""),
            ("月曜9:00", "once", "12-28 09:00"),
            ("月曜の朝", "once", "12-28 09:00"),
            ("次の月曜9:00", "no", ""),
            ("今度の月曜9:00", "no", ""),
            ("隔週の月曜9:00", "no", ""),
            ("第2金曜9:00", "no", ""),
            ("週末", "no", ""),
            ("月末の9:00", "no", ""),
            ("毎朝9:00", "no", ""),
            ("元旦 7:00", "no", ""),
            ("元旦の7:00", "no", ""),
            ("大晦日18:00", "no", ""),
            ("大晦日", "no", ""),
            ("平日の18:00", "no", ""),
            // Dates.
            ("12月28日9:00", "once", "12-28 09:00"),
            ("１２月２８日の朝", "once", "12-28 09:00"),
            ("12/28 9:00", "once", "12-28 09:00"),
            // Over in this year: the next one is asked about.
            ("1月5日9:00", "card", "01-05 09:00"),
            ("1/5 9:00", "card", "01-05 09:00"),
            ("5日の9:00", "once", "01-05 09:00"),
            ("一月五日18:00", "no", ""),
            ("2027年1月5日9:00", "no", ""),
            ("2027/1/5 9:00", "no", ""),
            ("来月の5日9:00", "no", ""),
            ("1月5日（火）9:00", "no", ""),
            // Distances.
            ("30分後", "once", "+30m"),
            ("３０分後", "once", "+30m"),
            ("1時間後", "once", "+60m"),
            ("今から30分後", "card", "+30m"),
            ("1時間半後", "no", ""),
            ("1時間30分後", "no", ""),
            ("1時間と30分後", "no", ""),
            ("1、2時間後", "no", ""),
            ("三十分後", "no", ""),
            ("30分以内", "no", ""),
            ("2日後", "card", "12-28 09:00|12-28 17:00"),
            ("2日後の朝", "once", "12-28 09:00"),
            ("1週間後の9:00", "once", "01-02 09:00"),
            ("あとで", "card", "+60m|12-27 09:00"),
            // Two times.
            ("9時か10時", "no", ""),
            ("9:00から10:00", "no", ""),
            ("明日かあさっての9:00", "no", ""),
            ("明日9:00とあさって10:00", "no", ""),
        ];
        let mut wrong = Vec::new();
        for (clock, (time, outcome, right)) in CLOCKS
            .iter()
            .flat_map(|clock| table.iter().map(move |row| (clock, *row)))
        {
            let now = format!("2026-12-26T{clock}");
            let (all, one) = right_times(clock, right);
            let texts = [
                format!("{time}、振込をリマインドして"),
                format!("{time}に、振込のこと言って"),
                format!("{time}に振込をリマインドして"),
                format!("{time} 振込をリマインドして"),
                format!("振込を{time}にリマインドして"),
                format!("振込 {time}にリマインドして"),
                format!("振込は{time}にリマインドして"),
                format!("振込を {time} リマインドして"),
                format!("振込のこと、{time}に言って"),
                format!("{time}は振込をリマインドして"),
            ];
            for (n, text) in texts.iter().enumerate() {
                let class = said(&now, text);
                let other = offered(&class).iter().any(|t| !all.iter().any(|r| r == t));
                let early = class.starts_with("clear") && !(outcome == "once" && one);
                let name = class.split([' ', '[']).next().unwrap_or_default();
                let first = match outcome {
                    "once" if one => name == "clear",
                    "no" => !matches!(name, "clear" | "card" | "both"),
                    _ => name == "card",
                };
                if other || early || (n == 0 && !first) {
                    wrong.push(format!("{clock} {text}: {class}, not {outcome} {all:?}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{}: {wrong:#?}", wrong.len());
    }

    /// The sentences shown to the person for their yes, each with what they were told of it.
    #[test]
    fn the_sentences_the_person_said_yes_to() {
        check(
            NOW,
            &[
                (
                    "金曜の夕方に、振り込みのこと言って",
                    "clear [振り込み] 01-01 17:00",
                ),
                ("振込を明日9:00にリマインドして", "clear [振込] 12-27 09:00"),
                ("薬を明朝7時にリマインドして", "clear [薬] 12-27 07:00"),
                ("30分後に、電話のこと言って", "clear [電話] +30m"),
                ("薬は明朝7時にリマインドして", "card [薬] 12-27 07:00"),
                (
                    "薬は来週月曜にリマインドして",
                    "card [薬] 12-28 09:00, 12-28 17:00",
                ),
                ("薬は7時にリマインドして", "card [薬] 12-26 19:00"),
                ("薬は30分後にリマインドして", "card [薬] +30m"),
                ("振込 明日9:00にリマインドして", "card [振込] 12-27 09:00"),
                ("会議終了30分後にリマインドして", "card [会議終了] +30m"),
                ("薬を元旦 7:00にリマインドして", "not taken"),
                ("明日の朝、七時に薬をリマインドして", "not taken"),
                ("振込を2028年1月1日9:00にリマインドして", "not taken"),
            ],
        );
        check(
            "2026-12-26T06:00",
            &[
                ("薬は明朝7時にリマインドして", "card [薬] 12-27 07:00"),
                (
                    "薬は7時にリマインドして",
                    "card [薬] 12-26 07:00, 12-26 19:00",
                ),
            ],
        );
    }

    /// A day at the head of the sentence that is not read with the time behind the matter.
    #[test]
    fn a_day_ahead_of_the_matter_is_never_lost() {
        for clock in CLOCKS {
            let now = format!("2026-12-26T{clock}");
            for day in [
                "元旦",
                "あす",
                "本日",
                "大晦日",
                "クリスマス",
                "明日",
                "月曜",
                "28日",
                "来週",
                "昨日",
                "第2金曜",
            ] {
                for text in [
                    format!("{day}は7:00にリマインドして"),
                    format!("{day}は7:00に薬をリマインドして"),
                    format!("{day}は薬を7:00にリマインドして"),
                    format!("{day}に薬を7:00にリマインドして"),
                    format!("{day}、薬を7:00にリマインドして"),
                    format!("{day} 薬のこと、7:00に言って"),
                    format!("{day}の薬を7:00にリマインドして"),
                    format!("薬は{day}の朝の7:00にリマインドして"),
                ] {
                    let class = said(&now, &text);
                    let times = offered(&class);
                    assert!(times.is_empty(), "{clock} {text}: {class}");
                }
            }
        }
        check(
            NOW,
            &[
                // Within `のこと` the day is the matter's own, and the button shows the date.
                (
                    "明日の会議のこと、18:00に言って",
                    "card [明日の会議] 12-26 18:00",
                ),
                // A time with its own day is read whole.
                (
                    "明日の会議を今日18:00にリマインドして",
                    "card [明日の会議] 12-26 18:00",
                ),
                (
                    "病院に電話を18:00にリマインドして",
                    "card [病院に電話] 12-26 18:00",
                ),
                (
                    "会議が終わったら薬を30分後にリマインドして",
                    "card [会議が終わったら薬] +30m",
                ),
                ("振込を18:00ごろリマインドして", "card [振込] 12-26 18:00"),
                ("お金を18:00にリマインドして", "clear [お金] 12-26 18:00"),
                // No time that is read, but words that name one.
                ("昼休みに薬をリマインドして", "not taken"),
                ("夕食後に薬をリマインドして", "not taken"),
                ("会議が終わったら薬をリマインドして", "not taken"),
                ("明日の夜明けに薬をリマインドして", "not taken"),
                (
                    "病院に電話をリマインドして",
                    "card [病院に電話] +60m, 12-27 09:00",
                ),
                (
                    "晩ごはん 明日18:00にリマインドして",
                    "card [晩ごはん] 12-27 18:00",
                ),
                (
                    "明日の晩ごはんをリマインドして",
                    "card [晩ごはん] 12-27 09:00, 12-27 17:00",
                ),
            ],
        );
    }

    /// A time that counts from an event is not known here: never remembered at once, whatever the
    /// unit, the words that join the two, and the place of the matter.
    #[test]
    fn a_time_that_counts_from_an_event_is_never_plain() {
        let times = [
            ("30分後", "+30m"),
            ("2時間後", "+120m"),
            ("2日後の9:00", "12-28 09:00"),
            ("2日後の朝", "12-28 09:00"),
            ("2週間後の9:00", "01-09 09:00"),
            ("1週間後の夕方", "01-02 17:00"),
        ];
        let events = [
            "会議",
            "会議 ",
            "会議、",
            "会議の",
            "会議終了",
            "会議終了の",
            "会議から",
            "会議の終了から",
            "会議して",
            "会議してから",
            "会議が終わって",
            "会議が済んで",
            "会議したら",
            "会議が済んだら",
            "会議すると",
            "会議が終わると",
            "会議後",
            "会議の後",
            "会議したあと",
            "会議終了次第",
        ];
        // Here the time itself is known, and the event is waited for.
        let waited = [
            "会議したら",
            "会議が済んだら",
            "会議してから",
            "会議後に",
            "会議の後に",
            "会議したあとに",
            "会議終了次第",
        ];
        let mut texts = Vec::new();
        for (time, at) in times {
            let mut of_time = Vec::new();
            for event in events {
                of_time.extend([
                    format!("{event}{time}にリマインドして"),
                    format!("{event}{time}に薬をリマインドして"),
                    format!("{event}{time}に、薬のこと言って"),
                    format!("薬を{event}{time}にリマインドして"),
                    format!("薬を、{event}{time}に知らせて"),
                    format!("薬のこと、{event}{time}に言って"),
                    format!("薬のことを{event}{time}にリマインドして"),
                    format!("薬の件、{event}{time}にリマインドして"),
                    format!("薬 {event}{time}にリマインドして"),
                    format!("{event}、薬を{time}にリマインドして"),
                ]);
            }
            for event in waited {
                of_time.extend([
                    format!("{time}、{event}薬をリマインドして"),
                    format!("{time}に{event}、薬のこと言って"),
                    format!("{time} {event} 薬をリマインドして"),
                    format!("{event}薬を{time}にリマインドして"),
                ]);
            }
            texts.extend(of_time.into_iter().map(|text| (text, at)));
        }
        let before = "退院後 退院したら 退院してから 退院後の 退院次第";
        for event in before.split(' ') {
            for text in [
                format!("{event}月曜9:00にリマインドして"),
                format!("薬を{event}月曜9:00にリマインドして"),
            ] {
                texts.push((text, "12-28 09:00"));
            }
        }
        let mut wrong = Vec::new();
        for clock in CLOCKS {
            for (text, at) in &texts {
                let class = said(&format!("2026-12-26T{clock}"), text);
                if class.starts_with("clear") || offered(&class).iter().any(|t| t != at) {
                    wrong.push(format!("{clock} {text}: {class}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{}: {wrong:#?}", wrong.len());
        // An event right before a distance gets a card, with the time from now.
        for (text, card) in [
            ("会議 30分後にリマインドして", "card [会議] +30m"),
            ("会議終了30分後にリマインドして", "card [会議終了] +30m"),
            ("会議が終わって30分後に言って", "card [会議が終わって] +30m"),
            (
                "退院から2日後の朝にリマインドして",
                "card [退院から] 12-28 09:00",
            ),
            (
                "30分後、会議が終わったら薬をリマインドして",
                "card [会議が終わったら薬] +30m",
            ),
        ] {
            assert_eq!(said(NOW, text), card, "{text}");
        }
        // With its own mark, or behind a distance from now, the matter is the event's name.
        let plain = |text: &String| said(NOW, text).starts_with("clear");
        for (time, _) in times {
            for text in [
                format!("会議終了を{time}にリマインドして"),
                format!("会議終了のこと、{time}に言って"),
                format!("{time}に会議終了をリマインドして"),
                format!("{time}に、会議終了のこと言って"),
            ] {
                assert!(plain(&text), "{text}: {}", said(NOW, &text));
            }
        }
    }

    /// Words before a time that change which one is meant: never remembered at once.
    #[test]
    fn a_part_of_a_time_that_is_not_read_is_never_plain() {
        check(
            NOW,
            &[
                ("振込を2028年1月1日9:00にリマインドして", "not taken"),
                ("振込を2028年の1月1日 9:00にリマインドして", "not taken"),
                ("2028年1月1日9:00に、振込のこと言って", "not taken"),
                ("令和10年1月1日9:00に、振込のこと言って", "not taken"),
                ("振込を2028/1/1 9:00にリマインドして", "not taken"),
                ("振込を2028-01-01 9:00にリマインドして", "not taken"),
                ("振込を来年1月1日9:00にリマインドして", "not taken"),
                ("振込を第2金曜9:00にリマインドして", "not taken"),
                ("振込を来月、3日9:00にリマインドして", "not taken"),
                ("来月の振込を28日9:00にリマインドして", "not taken"),
                // A year or an unknown word in the matter itself.
                (
                    "2028年の予算を明日9:00にリマインドして",
                    "card [2028年の予算] 12-27 09:00",
                ),
                (
                    "明日9:00に来月の予算のこと言って",
                    "card [来月の予算] 12-27 09:00",
                ),
                (
                    "来月の予算のこと、明日9:00に言って",
                    "card [来月の予算] 12-27 09:00",
                ),
                ("振込を2028年12月 28日9:00にリマインドして", "not taken"),
                ("2028年12月 28日9:00に、振込のこと言って", "not taken"),
                (
                    "振込を２０２８年１２月　２８日9:00にリマインドして",
                    "not taken",
                ),
                ("振込を十二月 28日9:00にリマインドして", "not taken"),
                ("振込を次の 金曜9:00にリマインドして", "not taken"),
                ("振込を（金） 9:00にリマインドして", "not taken"),
                ("振込を元旦 11:00にリマインドして", "not taken"),
                // A `と` that joins two parts of a distance or a date marks no matter.
                ("振込を1時間と30分後にリマインドして", "not taken"),
                ("振込を一日と 2時間後にリマインドして", "not taken"),
                // A distance that can count from something else than now.
                ("薬を飲むと30分後にリマインドして", "not taken"),
                ("会議の30分後にリマインドして", "card [会議の] +30m"),
                ("振込を会議の30分後にリマインドして", "not taken"),
                ("起きたら30分後にリマインドして", "card [起きたら] +30m"),
                ("服薬2時間後にリマインドして", "card [服薬] +120m"),
                (
                    "退院2週間後の9:00にリマインドして",
                    "card [退院] 01-09 09:00",
                ),
                (
                    "退院して3日後の9:00にリマインドして",
                    "card [退院して] 12-29 09:00",
                ),
                ("会議を30分後にリマインドして", "clear [会議] +30m"),
                ("振込のこと、2日後の朝に言って", "clear [振込] 12-28 09:00"),
                (
                    "2日後の朝に振込をリマインドして",
                    "clear [振込] 12-28 09:00",
                ),
                (
                    "振込 5日の午後3時にリマインドして",
                    "card [振込] 01-05 15:00",
                ),
                // Behind the time, words that change it, and others that look like them.
                (
                    "明日の夜、寝る前に薬をリマインドして",
                    "card [寝る前に薬] 12-27 20:00",
                ),
                (
                    "明日の朝、薬を早めにリマインドして",
                    "card [薬を早めに] 12-27 09:00",
                ),
                (
                    "明日9:00に病院に電話をリマインドして",
                    "card [病院に電話] 12-27 09:00",
                ),
                (
                    "明日9:00に、家の前に荷物のこと言って",
                    "card [家の前に荷物] 12-27 09:00",
                ),
                (
                    "明日9:00に12月分の振込をリマインドして",
                    "card [12月分の振込] 12-27 09:00",
                ),
                // An hour in signs behind a part of the day.
                ("明日の夕方 五時半に、薬のこと言って", "not taken"),
                ("明日の朝、一覧をリマインドして", "card [一覧] 12-27 09:00"),
                // Days whose name ends in the name of another one.
                ("振込をしあさって18時にリマインドして", "not taken"),
                ("しあさっての18時に振込をリマインドして", "not taken"),
                (
                    "振込をあさって18時にリマインドして",
                    "clear [振込] 12-28 18:00",
                ),
                // With no mark a matter of one phrase gets a card.
                ("振込明日9:00にリマインドして", "card [振込] 12-27 09:00"),
                ("入金 明日9:00にリマインドして", "card [入金] 12-27 09:00"),
                ("薬を飲む 明日9:00にリマインドして", "not taken"),
                // With a mark the signs are the matter's own.
                (
                    "12月分の振込を明日9:00にリマインドして",
                    "card [12月分の振込] 12-27 09:00",
                ),
            ],
        );
    }

    #[test]
    fn a_time_that_is_over_is_proposed_for_the_next_day_or_year() {
        check(
            NOW,
            &[
                (
                    "今日9:00に振込をリマインドして",
                    "card past [振込] 12-27 09:00",
                ),
                (
                    "10:00に振込をリマインドして",
                    "card past [振込] 12-27 10:00",
                ),
                (
                    "12月20日9:00に振込のこと言って",
                    "card past [振込] 12-20 09:00",
                ),
                ("朝に、振込のこと言って", "card [振込] 12-27 09:00"),
            ],
        );
        let Read::Card(p) = read_at(NOW, "12月20日9:00に振込のこと言って") else {
            panic!("no card");
        };
        assert_eq!(p.times[0].local.unwrap().year(), 2027);
        let late = "2026-12-26T21:00";
        check(
            late,
            &[
                ("今夜、振込のこと言って", "card past [振込] 12-27 20:00"),
                (
                    "今日、振込のこと言って",
                    "card [振込] 12-27 09:00, 12-27 17:00",
                ),
                (
                    "7時に、振込のこと言って",
                    "card [振込] 12-27 07:00, 12-27 19:00",
                ),
            ],
        );
    }

    /// Nothing but the person's own message is ever read as a request.
    #[test]
    fn the_reader_has_one_caller() {
        fn count(dir: &std::path::Path, into: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    count(&path, into);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    let calls = text.matches(concat!("remind_read::", "read(")).count();
                    into.extend(vec![path.display().to_string(); calls]);
                }
            }
        }
        let mut calls = Vec::new();
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        count(&src, &mut calls);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(calls[0].ends_with("bot/remind.rs"), "{calls:?}");
    }
}

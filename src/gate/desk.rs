//! The outside program that looks into questions ("the desk", `docs/outside-job.md`): its settings,
//! its command and its answers (kureha#318).
//!
//! This file alone builds and starts the desk's command. It writes no table: what an answer does to
//! a job is for `job.rs`, which keeps the jobs and alone calls [`Caller`].
//!
//! - A text goes out by [`Caller::ask`] alone, on stdin, never as an argument.
//! - The command is given `PATH`, `HOME` and `LANG` and none of kureha's settings.
//! - What does not read is never guessed at: an answer in another form, or one that contradicts
//!   itself, is [`Unread`], and to an `ask` it is [`Asked::Unknown`].
//! - The settings have no value here, not as a default and not as an example: the first values
//!   stand in `README.md` alone. No text of this file repeats a value that does not read.

use super::Log;
use super::money::{format_micros, parse_micros};
use super::stdin_run::{self, Ended, Finished, NotStarted, Running};
use jiff::{SignedDuration, Timestamp};
use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::ffi::OsString;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

// ---- the settings ----

/// The desk's command, a JSON array of words.
pub const COMMAND: &str = "KUREHA_DESK";
pub const JOB_MINUTES: &str = "KUREHA_DESK_JOB_MINUTES";
pub const JOB_COST: &str = "KUREHA_DESK_JOB_COST";
pub const WAIT_HOURS: &str = "KUREHA_DESK_WAIT_HOURS";
pub const MONTH_COST: &str = "KUREHA_DESK_MONTH_COST";
pub const CURRENCY: &str = "KUREHA_DESK_CURRENCY";
pub const STOP_WORK_MINUTES: &str = "KUREHA_DESK_STOP_WORK_MINUTES";
pub const STOP_HOURS: &str = "KUREHA_DESK_STOP_HOURS";

/// The seven limits, all read and fitting each other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    pub job_minutes: i64,
    pub job_cost_micros: i64,
    pub wait_hours: i64,
    pub month_cost_micros: i64,
    pub currency: String,
    pub stop_work_minutes: i64,
    pub stop_hours: i64,
}

/// The settings of one start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settings {
    /// `KUREHA_DESK` is not set: nothing else is asked for.
    Unset,
    On {
        command: Vec<String>,
        limits: Limits,
    },
    /// Look-ups are off for this run, for every cause named.
    Off {
        /// The command, where that setting reads: a job under way is still followed by it.
        command: Option<Vec<String>>,
        causes: Vec<Cause>,
    },
}

/// A setting that turns look-ups off, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cause {
    pub setting: &'static str,
    pub why: Wrong,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wrong {
    Unset,
    Unreadable,
    Zero,
    Negative,
    /// Too large to reckon with.
    TooLarge,
    /// Not above the settings it must be above, all of which read. `read` holds the numbers.
    NotAbove {
        others: &'static [&'static str],
        read: String,
    },
}

/// The settings as `get` gives them; one set to nothing is not set.
pub fn read(get: &dyn Fn(&str) -> Option<OsString>, now: Timestamp) -> Settings {
    let Some(raw) = get(COMMAND).filter(|v| !v.is_empty()) else {
        return Settings::Unset;
    };
    let mut causes = Vec::new();
    let mut keep = |setting, came: Result<i64, Wrong>| match came {
        Ok(n) => Some(n),
        Err(why) => {
            causes.push(Cause { setting, why });
            None
        }
    };
    let command = words(&raw);
    if command.is_none() {
        keep(COMMAND, Err(Wrong::Unreadable));
    }
    let text = |setting| text(get, setting);
    let count = |setting, seconds| whole(&text(setting)?, seconds, now);
    let amount = |setting| amount(&text(setting)?);
    let job_minutes = keep(JOB_MINUTES, count(JOB_MINUTES, 60));
    let job_cost = keep(JOB_COST, amount(JOB_COST));
    let wait_hours = keep(WAIT_HOURS, count(WAIT_HOURS, 3600));
    let month_cost = keep(MONTH_COST, amount(MONTH_COST));
    let currency = match text(CURRENCY) {
        Ok(c) if is_currency(&c) => Some(c),
        Ok(_) => {
            keep(CURRENCY, Err(Wrong::Unreadable));
            None
        }
        Err(why) => {
            keep(CURRENCY, Err(why));
            None
        }
    };
    let stop_work_minutes = keep(STOP_WORK_MINUTES, count(STOP_WORK_MINUTES, 60));
    let stop_hours = keep(STOP_HOURS, count(STOP_HOURS, 3600));
    // Each number was multiplied into seconds and added to the time above, so none overflows here.
    if let (Some(stop), Some(job)) = (stop_work_minutes, job_minutes)
        && stop <= job
    {
        let others = &[JOB_MINUTES];
        let read = format!("{stop} 分と {job} 分");
        keep(STOP_WORK_MINUTES, Err(Wrong::NotAbove { others, read }));
    }
    if let (Some(stop), Some(wait), Some(job)) = (stop_hours, wait_hours, job_minutes)
        && stop * 60 <= wait * 60 + job
    {
        let others = &[WAIT_HOURS, JOB_MINUTES];
        let read = format!("{stop} 時間と、{wait} 時間に {job} 分を足した長さ");
        keep(STOP_HOURS, Err(Wrong::NotAbove { others, read }));
    }
    let limits = (|| {
        Some(Limits {
            job_minutes: job_minutes?,
            job_cost_micros: job_cost?,
            wait_hours: wait_hours?,
            month_cost_micros: month_cost?,
            currency: currency?,
            stop_work_minutes: stop_work_minutes?,
            stop_hours: stop_hours?,
        })
    })();
    match (command, limits) {
        (Some(command), Some(limits)) if causes.is_empty() => Settings::On { command, limits },
        (command, _) => Settings::Off { command, causes },
    }
}

/// The text of `setting`, without the white space around it.
fn text(get: &dyn Fn(&str) -> Option<OsString>, setting: &str) -> Result<String, Wrong> {
    let raw = get(setting).filter(|v| !v.to_string_lossy().trim().is_empty());
    let raw = raw.ok_or(Wrong::Unset)?;
    let text = raw.to_str().ok_or(Wrong::Unreadable)?;
    Ok(text.trim().to_string())
}

/// The amount of a month, in micros, and its currency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Month {
    pub cost_micros: i64,
    pub currency: String,
}

/// The month's amount where it and the currency are in order, whatever the other settings are, also
/// with `KUREHA_DESK` unreadable or not set. It is only shown (kureha#320): it turns nothing on.
pub fn month(get: &dyn Fn(&str) -> Option<OsString>) -> Option<Month> {
    Some(Month {
        cost_micros: amount(&text(get, MONTH_COST).ok()?).ok()?,
        currency: text(get, CURRENCY).ok().filter(|c| is_currency(c))?,
    })
}

/// [`month`] of this start, from the environment.
pub fn month_at_start() -> Option<Month> {
    month(&|name| std::env::var_os(name))
}

/// `KUREHA_DESK` as words that can name a program.
fn words(raw: &OsString) -> Option<Vec<String>> {
    let words: Vec<String> = serde_json::from_str(raw.to_str()?).ok()?;
    let runs = words.first().is_some_and(|w| !w.is_empty());
    (runs && !words.iter().any(|w| w.contains('\0'))).then_some(words)
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn zero(s: &str) -> bool {
    s.bytes().all(|b| matches!(b, b'0' | b'.'))
}

/// A whole number above zero of units of `seconds`.
fn whole(text: &str, seconds: i64, now: Timestamp) -> Result<i64, Wrong> {
    match text.strip_prefix('-') {
        Some(rest) if digits(rest) => return Err(Wrong::Negative),
        _ if !digits(text) => return Err(Wrong::Unreadable),
        _ if zero(text) => return Err(Wrong::Zero),
        _ => {}
    }
    let n = text.parse::<i64>().map_err(|_| Wrong::TooLarge)?;
    let span = n.checked_mul(seconds).ok_or(Wrong::TooLarge)?;
    now.checked_add(SignedDuration::from_secs(span))
        .map_err(|_| Wrong::TooLarge)?;
    Ok(n)
}

/// An amount above zero, in micros.
fn amount(text: &str) -> Result<i64, Wrong> {
    match text.strip_prefix('-') {
        Some(rest) if is_amount(rest, 1) => return Err(Wrong::Negative),
        _ if !is_amount(text, 1) => return Err(Wrong::Unreadable),
        _ if zero(text) => return Err(Wrong::Zero),
        _ => {}
    }
    parse_micros(text).ok_or(Wrong::TooLarge)
}

/// Digits, then a point and `least` to 6 decimals; where `least` is 1 the decimals may be left out.
fn is_amount(text: &str, least: usize) -> bool {
    match text.split_once('.') {
        None => least == 1 && digits(text),
        Some((whole, decimals)) => {
            digits(whole) && digits(decimals) && (least..=6).contains(&decimals.len())
        }
    }
}

fn is_currency(text: &str) -> bool {
    text.len() == 3 && text.bytes().all(|b| b.is_ascii_uppercase())
}

impl Cause {
    /// What is wrong and how the setting is written. `numbers` says whether the numbers of a pair
    /// that does not fit may stand in it; a value that does not read never does.
    pub fn told(&self, numbers: bool) -> String {
        let name = self.setting;
        let form = match name {
            COMMAND => "コマンドとその引数を並べた、文字列の JSON 配列で書きます",
            JOB_MINUTES | STOP_WORK_MINUTES => "分を、正の整数で書きます",
            WAIT_HOURS | STOP_HOURS => "時間を、正の整数で書きます",
            JOB_COST | MONTH_COST => "金額を、小数点以下 6 桁までの正の数で書きます",
            _ => "通貨を、アルファベットの大文字 3 字で書きます",
        };
        match &self.why {
            Wrong::Unset => format!("{name} がありません（{form}）"),
            Wrong::Unreadable => format!("{name} が読めません（{form}）"),
            Wrong::Zero => format!("{name} がゼロです（{form}）"),
            Wrong::Negative => format!("{name} が負の数です（{form}）"),
            Wrong::TooLarge => format!("{name} が大きすぎて計算できません（{form}）"),
            Wrong::NotAbove { others, read } => {
                let sum = if others.len() > 1 {
                    "を足した長さ"
                } else {
                    ""
                };
                let now = if numbers {
                    format!("（いまは {read}）")
                } else {
                    String::new()
                };
                let others = others.join(" と ");
                format!("{name} が {others} {sum}より長くありません{now}")
            }
        }
    }
}

/// Every cause in one line.
pub fn told(causes: &[Cause], numbers: bool) -> String {
    let each: Vec<String> = causes.iter().map(|c| c.told(numbers)).collect();
    each.join("、")
}

/// The settings of this start, from the environment. A wrong one is said in one line of the log and
/// stops nothing but look-ups.
pub fn at_start(log: &dyn Log) -> Settings {
    let settings = read(&|name| std::env::var_os(name), Timestamp::now());
    if let Settings::Off { causes, .. } = &settings {
        log.line(&format!(
            "調べものは、この起動では使えません（ほかの機能はそのまま動きます）：{}",
            told(causes, false)
        ));
    }
    settings
}

// ---- the answers ----

/// The answer did not come, is in another form, contradicts itself or is another desk's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unread;

/// What `who` prints: the desk's name, its folder and its own ceilings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Who {
    pub desk: String,
    pub folder: String,
    pub most: Most,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Most {
    pub minutes: i64,
    pub cost_micros: i64,
    pub currency: String,
    pub wait_hours: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Waiting,
    Working,
    Question,
    Done,
    Failed,
    Cancelled,
    Forgotten,
    /// The desk does not know the key.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Time,
    Cost,
    ProviderLimit,
    Interrupted,
    NoAnswer,
    Error,
}

/// Why the desk took nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Limit,
    Busy,
    Key,
    Question,
    Desk,
}

/// A question of the desk to the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub id: String,
    pub text: String,
}

/// A job as the desk tells it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub state: State,
    pub taken: bool,
    /// The id of the question whose answer was taken.
    pub answered: Option<String>,
    pub worked_seconds: i64,
    pub cost_micros: i64,
    pub cost_final: bool,
    pub runner_seen_at: Option<i64>,
    /// With [`State::Question`] alone.
    pub question: Option<Question>,
    /// With [`State::Done`] alone.
    pub page: Option<String>,
    /// With [`State::Failed`] alone.
    pub reason: Option<Reason>,
}

/// What a desk printed: who it is, and one of the three forms.
struct Printed {
    desk: String,
    folder: String,
    form: Form,
}

enum Form {
    Most(Most),
    Job(Job),
    Refused(Refusal),
}

/// A JSON value in which no object, at any depth, gives a field twice. `Value` alone keeps the last
/// one and says nothing, so an answer with two different `taken` would read.
struct Once(Value);

impl<'de> Deserialize<'de> for Once {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Once, D::Error> {
        struct Reads;
        impl<'de> Visitor<'de> for Reads {
            type Value = Value;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON with each field given once")
            }
            fn visit_unit<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }
            fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_str<E>(self, v: &str) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
                let mut all = Vec::new();
                while let Some(Once(v)) = seq.next_element()? {
                    all.push(v);
                }
                Ok(Value::Array(all))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
                let mut all = Map::new();
                while let Some((name, Once(v))) = map.next_entry::<String, Once>()? {
                    if all.insert(name, v).is_some() {
                        return Err(A::Error::custom("a field is given twice"));
                    }
                }
                Ok(Value::Object(all))
            }
        }
        from.deserialize_any(Reads).map(Once)
    }
}

/// The interface of the desk kureha reads.
const INTERFACE: u64 = 1;

fn printed(out: &[u8]) -> Option<Printed> {
    let Once(all) = serde_json::from_slice(out).ok()?;
    let all = all.as_object()?;
    if all.get("interface")?.as_u64()? != INTERFACE {
        return None;
    }
    let desk = all.get("desk")?.as_str().filter(|d| is_name(d))?;
    // The folder goes back as an argument, which no NUL can stand in.
    let folder = all.get("folder")?.as_str();
    let folder = folder.filter(|f| f.starts_with('/') && !f.contains('\0'))?;
    let form = match (all.get("most"), all.get("job"), all.get("refused")) {
        (Some(v), None, None) => Form::Most(most(v.as_object()?)?),
        (None, Some(v), None) => Form::Job(job(v.as_object()?)?),
        (None, None, Some(v)) => Form::Refused(match v.as_str()? {
            "limit" => Refusal::Limit,
            "busy" => Refusal::Busy,
            "key" => Refusal::Key,
            "question" => Refusal::Question,
            "desk" => Refusal::Desk,
            _ => return None,
        }),
        _ => return None,
    };
    Some(Printed {
        desk: desk.to_string(),
        folder: folder.to_string(),
        form,
    })
}

/// The form of a desk's name and of a key: 128 bits in lower-case hexadecimal.
fn is_name(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// An amount of the desk: a text with 2 to 6 decimals, never negative.
fn cost(of: &Map<String, Value>) -> Option<i64> {
    let text = of.get("cost")?.as_str().filter(|c| is_amount(c, 2))?;
    parse_micros(text)
}

fn most(of: &Map<String, Value>) -> Option<Most> {
    let count = |name| of.get(name)?.as_i64().filter(|n| *n >= 1);
    Some(Most {
        minutes: count("minutes")?,
        cost_micros: cost(of)?,
        currency: of
            .get("currency")?
            .as_str()
            .filter(|c| is_currency(c))?
            .to_string(),
        wait_hours: count("wait_hours")?,
    })
}

/// The id of a question, a text or a whole number.
fn id(value: &Value) -> Option<String> {
    match value {
        Value::String(id) if !id.is_empty() => Some(id.clone()),
        Value::Number(id) => id.as_u64().map(|id| id.to_string()),
        _ => None,
    }
}

fn job(of: &Map<String, Value>) -> Option<Job> {
    let state = match of.get("state")?.as_str()? {
        "waiting" => State::Waiting,
        "working" => State::Working,
        "question" => State::Question,
        "done" => State::Done,
        "failed" => State::Failed,
        "cancelled" => State::Cancelled,
        "forgotten" => State::Forgotten,
        "none" => State::None,
        _ => return None,
    };
    // A `none` says that nothing is known of the key: with one of these it says otherwise. `Job`
    // keeps none of them for it, so [`fits`] cannot see them.
    let given = |name| of.get(name).is_some_and(|v| !v.is_null());
    if state == State::None && ["question", "page", "reason"].into_iter().any(given) {
        return None;
    }
    let reason = match of.get("reason").filter(|r| !r.is_null()) {
        None => None,
        Some(r) => Some(match r.as_str()? {
            "time" => Reason::Time,
            "cost" => Reason::Cost,
            "provider_limit" => Reason::ProviderLimit,
            "interrupted" => Reason::Interrupted,
            "no_answer" => Reason::NoAnswer,
            "error" => Reason::Error,
            _ => return None,
        }),
    };
    let not_below_zero = |v: &Value| v.as_i64().filter(|n| *n >= 0);
    let job = Job {
        state,
        taken: of.get("taken")?.as_bool()?,
        answered: match of.get("answered")? {
            Value::Null => None,
            answered => Some(id(answered)?),
        },
        worked_seconds: not_below_zero(of.get("worked_seconds")?)?,
        cost_micros: cost(of)?,
        cost_final: of.get("cost_final")?.as_bool()?,
        runner_seen_at: match of.get("runner_seen_at")? {
            Value::Null => None,
            seen => Some(not_below_zero(seen)?),
        },
        question: match state {
            State::Question => {
                let question = of.get("question")?;
                Some(Question {
                    id: id(question.get("id")?)?,
                    text: question.get("text")?.as_str()?.to_string(),
                })
            }
            _ => None,
        },
        page: match state {
            State::Done => Some(of.get("page")?.as_str()?.to_string()),
            _ => None,
        },
        reason: match state {
            State::Failed => Some(reason?),
            _ => None,
        },
    };
    fits(&job).then_some(job)
}

/// Whether the fields say what section 4 of the design says of the state. One that does not could
/// close a job, or its cost, that is still open.
fn fits(job: &Job) -> bool {
    // What a job that was never taken cannot have.
    let nothing = job.answered.is_none() && job.worked_seconds == 0 && job.cost_micros == 0;
    match job.state {
        State::Waiting | State::Working | State::Question => job.taken && !job.cost_final,
        State::Done | State::Failed => job.taken,
        State::Cancelled | State::Forgotten => job.taken || (nothing && job.cost_final),
        State::None => !job.taken && !job.cost_final && nothing,
    }
}

// ---- the calls ----

/// The deadline of one call.
const DEADLINE: Duration = Duration::from_secs(30);
/// The bytes read of each output.
const MOST: usize = 256 * 1024;

/// What an `ask` hands over beside the text: the values of the job's card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    pub desk: String,
    /// As `who` printed it, byte for byte.
    pub folder: String,
    pub key: String,
    pub minutes: i64,
    pub cost_micros: i64,
    pub currency: String,
    pub wait_hours: i64,
}

/// What became of an `ask` whose command started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    /// This call took nothing, for certain.
    Refused(Refusal),
    Taken(Job),
    /// The text may have arrived. Never asked again.
    Unknown,
}

/// The commands about a job that carry no text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Show,
    Cancel,
    Forget,
}

impl Verb {
    fn word(self) -> &'static str {
        match self {
            Verb::Show => "show",
            Verb::Cancel => "cancel",
            Verb::Forget => "forget",
        }
    }
}

/// Word of a job from the desk that has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reached {
    pub job: Job,
    /// Where the desk is now: one that was moved has another folder.
    pub folder: String,
    /// The command that brought it.
    pub command: Vec<String>,
}

/// Starts the desk's command.
pub struct Caller {
    log: Arc<dyn Log>,
    deadline: Duration,
}

/// An `ask` that is running.
pub struct Asking {
    run: Running,
    desk: String,
    folder: String,
    log: Arc<dyn Log>,
}

impl Caller {
    pub fn new(log: Arc<dyn Log>) -> Caller {
        Caller::within(log, DEADLINE)
    }

    /// One whose calls have another deadline, for the tests.
    pub fn within(log: Arc<dyn Log>, deadline: Duration) -> Caller {
        Caller { log, deadline }
    }

    fn start(
        &self,
        command: &[String],
        args: &[&str],
        text: Vec<u8>,
        may: &mut dyn FnMut() -> bool,
    ) -> Result<Running, NotStarted> {
        let Some((program, words)) = command.split_first() else {
            return Err(NotStarted::Failed(std::io::ErrorKind::InvalidInput.into()));
        };
        let mut run = Command::new(program);
        run.args(words).args(args).env_clear();
        for name in ["PATH", "HOME", "LANG"] {
            if let Some(value) = std::env::var_os(name) {
                run.env(name, value);
            }
        }
        stdin_run::start(&mut run, text, Instant::now() + self.deadline, MOST, may)
    }

    /// One command without a text: what it printed, and what the log is told when it did not read.
    fn call(&self, command: &[String], verb: &str, args: &[&str]) -> Result<Printed, Unread> {
        let mut all = vec![verb];
        all.extend(args);
        match self.start(command, &all, Vec::new(), &mut || true) {
            Ok(run) => ended(run, verb, &*self.log).1.ok_or(Unread),
            Err(_) => {
                self.log
                    .line(&format!("調べもの係の {verb} を起動できません"));
                Err(Unread)
            }
        }
    }

    /// The desk's name, folder and ceilings.
    pub fn who(&self, command: &[String]) -> Result<Who, Unread> {
        let Printed { desk, folder, form } = self.call(command, "who", &[])?;
        match form {
            Form::Most(most) => Ok(Who { desk, folder, most }),
            Form::Job(_) | Form::Refused(_) => Err(Unread),
        }
    }

    /// Hands `text` to the desk with the limits of `order`. An error means that nothing went out:
    /// `may`, asked immediately before each attempt, said no, or the command did not start.
    pub fn ask(
        &self,
        command: &[String],
        order: &Order,
        text: Vec<u8>,
        may: &mut dyn FnMut() -> bool,
    ) -> Result<Asking, NotStarted> {
        let minutes = order.minutes.to_string();
        let cost = format_micros(order.cost_micros);
        let wait_hours = order.wait_hours.to_string();
        let args = [
            "ask",
            "--desk",
            &order.desk,
            "--folder",
            &order.folder,
            "--key",
            &order.key,
            "--minutes",
            &minutes,
            "--cost",
            &cost,
            "--currency",
            &order.currency,
            "--wait-hours",
            &wait_hours,
        ];
        Ok(Asking {
            run: self.start(command, &args, text, may)?,
            desk: order.desk.clone(),
            folder: order.folder.clone(),
            log: self.log.clone(),
        })
    }

    /// Asks the desk `desk` about the job `key`, by the command that is `set` now where there is
    /// one, and by the job's own (`row`) when that brings no word of the job. The same command is
    /// not run twice.
    pub fn reach(
        &self,
        set: Option<&[String]>,
        row: &[String],
        desk: &str,
        key: &str,
        verb: Verb,
    ) -> Result<Reached, Unread> {
        let by = |command: &[String]| {
            let args = ["--desk", desk, "--key", key];
            let printed = self.call(command, verb.word(), &args)?;
            match printed.form {
                Form::Job(job) if printed.desk == desk => Ok(Reached {
                    job,
                    folder: printed.folder,
                    command: command.to_vec(),
                }),
                _ => Err(Unread),
            }
        };
        match set {
            Some(set) => by(set).or_else(|unread| if set == row { Err(unread) } else { by(row) }),
            None => by(row),
        }
    }
}

impl Asking {
    /// Waits for the end of the `ask`, at most its deadline.
    pub fn finish(self) -> Asked {
        let (wrote, printed) = ended(self.run, "ask", &*self.log);
        let Some(printed) = printed else {
            return Asked::Unknown;
        };
        let its_own = printed.desk == self.desk;
        match printed.form {
            Form::Refused(why) if its_own || why == Refusal::Desk => Asked::Refused(why),
            Form::Job(job) if its_own && printed.folder == self.folder && wrote && job.taken => {
                Asked::Taken(job)
            }
            _ => Asked::Unknown,
        }
    }
}

/// Waits for `run`: whether its whole stdin was written, and what it printed, where it ended with
/// exit code 0 and that reads. The log is told the verb and how it ended, never what it printed.
fn ended(run: Running, verb: &str, log: &dyn Log) -> (bool, Option<Printed>) {
    let how = match run.finish() {
        Ok(Finished::Ended(Ended {
            status, out, wrote, ..
        })) => {
            if status.success() {
                let printed = printed(&out);
                if printed.is_some() {
                    return (wrote, printed);
                }
                "答えが読めません".to_string()
            } else {
                match status.code() {
                    Some(code) => format!("終了コード {code}"),
                    None => "シグナルで終わりました".to_string(),
                }
            }
        }
        Ok(Finished::TooMuch) => "出力が多すぎるため止めました".to_string(),
        Ok(Finished::TimedOut) => "時間内に終わらないため止めました".to_string(),
        Err(_) => "終わりを確かめられません".to_string(),
    };
    log.line(&format!("調べもの係の {verb} が失敗しました：{how}"));
    (false, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_that_was_never_taken_has_no_answer_and_no_worked_time() {
        let reads = |state: &str, answered: &str, worked: u32| {
            let desk = "0".repeat(32);
            let text = format!(
                r#"{{"interface": 1, "desk": "{desk}", "folder": "/made-up", "job": {{
                    "state": "{state}", "taken": false, "answered": {answered},
                    "worked_seconds": {worked}, "cost": "0.00", "cost_final": true,
                    "runner_seen_at": null}}}}"#
            );
            printed(text.as_bytes()).is_some()
        };
        for state in ["cancelled", "forgotten"] {
            assert!(reads(state, "null", 0), "{state}");
            assert!(!reads(state, r#""q1""#, 0), "{state}");
            assert!(!reads(state, "null", 1), "{state}");
        }
    }

    #[test]
    fn a_field_given_twice_does_not_read_at_any_depth() {
        const D: &str = "0123456789abcdef0123456789abcdef";
        // Each `more` stands behind the fields of its object: of the answer, the job, the question.
        let reads = |answer: &str, job: &str, question: &str| {
            let text = format!(
                r#"{{"interface": 1, "desk": "{D}", "folder": "/made-up", "job": {{
                    "state": "question", "taken": true, "answered": null, "worked_seconds": 1,
                    "cost": "0.25", "cost_final": false, "runner_seen_at": 15,
                    "question": {{"id": "q1", "text": "Which?"{question}}}{job}}}{answer}}}"#
            );
            printed(text.as_bytes()).is_some()
        };
        assert!(reads("", "", ""));
        // Fields kureha does not know are passed over, whatever they hold.
        assert!(reads(r#", "new": [null, -1, 1.5, {"a": true}]"#, "", ""));
        let other = format!(r#", "desk": "{}""#, "f".repeat(32));
        assert!(!reads(&other, "", ""));
        assert!(!reads(r#", "interface": 1"#, "", ""));
        assert!(!reads("", r#", "taken": false"#, ""));
        assert!(!reads("", r#", "cost_final": true"#, ""));
        assert!(!reads("", "", r#", "text": "Another?""#));
        assert!(!reads(r#", "new": [{"a": 1, "a": 2}]"#, "", ""));
        // The same name in another spelling of JSON.
        assert!(!reads("", r#", "t\u0061ken": false"#, ""));
    }
}

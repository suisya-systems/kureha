//! The money caps on model calls (kureha#99).
//!
//! The program holds a daily and a monthly cap on money, and adds up the cost of each model call
//! in the `spend` table. [`Priced`] wraps the model: before a call starts it works out the call's
//! cost from the setting that prices the model, and the call does not run when
//!
//! - the cost cannot be worked out beforehand (no model name, a model with no price, a price in
//!   another currency than the caps', no currency, or a cap not set), or
//! - the spend so far plus the cost would pass the day's or the month's cap.
//!
//! The cost is written as a `spend` row in the same transaction that checks the caps, before the
//! child starts: calls in flight together cannot pass a cap, and a call killed with the program
//! still counts. A day and a month are the local calendar day and month.
//!
//! When a call is refused for a cap the person is told once per cap and period: a `notice` row
//! (sent by the announcer like any queued notice) and a `money_cap_told` event whose reference
//! (`day@2026-12-20`, `month@2026-12`) is what "once" is checked against, in one transaction.
//!
//! Amounts are millionths of a unit (`*_micros`), in the currency of the caps. The settings are
//! environment variables read at start: `KUREHA_MONEY_CURRENCY`, `KUREHA_MONEY_CAP_DAY`,
//! `KUREHA_MONEY_CAP_MONTH` (decimal amounts such as `5.00`), `KUREHA_MODEL_NAME` and
//! `KUREHA_MODEL_PRICES` (a JSON object: model name to `{"currency": "USD", "per_call": "0.02"}`).
//! With a command as the model there is no usage figure, so a price is per call.

use super::layout::said;
use super::{Children, Model, ModelError};
use crate::{Error, store};
use jiff::{Timestamp, tz::TimeZone};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

/// The one account there is (see `docs/design-concept.md`: every row carries its account).
const ACCOUNT: i64 = 1;

/// What the `spend` row says the money went to.
const PROVIDER: &str = "model-command";

/// The event kind of the person being told a cap was reached; its reference is the cap and period.
pub const TOLD: &str = "money_cap_told";

/// The event kind of a call refused, with the reason in its detail.
pub const REFUSED: &str = "money_call_refused";

/// What one call of a model costs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Price {
    pub currency: String,
    pub per_call_micros: i64,
}

/// What the caps and the prices are.
#[derive(Debug, Clone)]
pub struct Settings {
    /// The model's name, as the prices know it.
    pub model: Option<String>,
    pub prices: BTreeMap<String, Price>,
    /// The currency of the caps; a price in another currency cannot be compared with them.
    pub currency: Option<String>,
    pub day_cap_micros: Option<i64>,
    pub month_cap_micros: Option<i64>,
    pub zone: TimeZone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Period {
    Day,
    Month,
}

impl Period {
    fn name(self) -> &'static str {
        match self {
            Period::Day => "day",
            Period::Month => "month",
        }
    }
}

/// The fixed texts of this module, in the person's language.
enum Words {
    DayReached { cap: String },
    MonthReached { cap: String },
}

impl Words {
    fn render(&self) -> String {
        match self {
            Words::DayReached { cap } => format!(
                "今日のモデル利用額が上限（{cap}）に達する見込みのため、モデルの呼び出しを止めました。明日になれば再開します。"
            ),
            Words::MonthReached { cap } => format!(
                "今月のモデル利用額が上限（{cap}）に達する見込みのため、モデルの呼び出しを止めました。来月になれば再開します。"
            ),
        }
    }
}

/// Why a call did not run.
#[derive(Debug)]
enum Refusal {
    /// The cost could not be worked out beforehand; the text is for the log, in English.
    Unknown(String),
    /// The call would pass this cap.
    Cap(Period),
    /// The record could not be read or written, so nothing is known about the spend.
    Record(String),
}

impl Refusal {
    fn reason(&self) -> String {
        match self {
            Refusal::Unknown(why) => format!("the cost of the call is unknown: {why}"),
            Refusal::Cap(p) => format!("the call would pass the {} money cap", p.name()),
            Refusal::Record(e) => format!("the spend could not be recorded: {e}"),
        }
    }
}

/// A model that runs only within the money caps.
pub struct Priced<M> {
    inner: M,
    settings: Settings,
    conn: Mutex<Connection>,
}

impl<M: Model> Priced<M> {
    /// Wraps `inner`, with the record at `db`. The caps are written to the `money_cap` table, so
    /// the record shows what was held.
    pub fn new(inner: M, db: &Path, settings: Settings) -> Result<Self, Error> {
        let conn = store::open(db)?;
        for (period, cap) in [
            (Period::Day, settings.day_cap_micros),
            (Period::Month, settings.month_cap_micros),
        ] {
            // A cap no longer set leaves no row, so the record shows what is held.
            match (cap, &settings.currency) {
                (Some(cap), Some(currency)) => {
                    conn.execute(
                        "INSERT INTO money_cap (account, period, cap_micros, currency)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT (account, period)
                         DO UPDATE SET cap_micros = ?3, currency = ?4",
                        params![ACCOUNT, period.name(), cap, currency],
                    )?;
                }
                _ => {
                    conn.execute(
                        "DELETE FROM money_cap WHERE account = ?1 AND period = ?2",
                        params![ACCOUNT, period.name()],
                    )?;
                }
            }
        }
        Ok(Priced {
            inner,
            settings,
            conn: Mutex::new(conn),
        })
    }

    /// As [`Priced::new`], with the settings read from the environment (see the module's text).
    pub fn from_env(inner: M, db: &Path) -> Result<Self, Error> {
        Self::new(inner, db, settings_from_env()?)
    }

    /// Works out the call's cost and, within the caps, writes it down; or says why not.
    fn reserve(&self, now: Timestamp) -> Result<(), Refusal> {
        let s = &self.settings;
        let cost = self.cost()?;
        let currency = s.currency.clone().expect("a priced call has a currency");
        let (Some(day_cap), Some(month_cap)) = (s.day_cap_micros, s.month_cap_micros) else {
            return Err(Refusal::Unknown("a money cap is not set".into()));
        };
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| Refusal::Record(e.to_string()))?;
        let record = |e: Error| Refusal::Record(e.to_string());
        let (day_start, day_key) = day_of(&s.zone, now).map_err(record)?;
        let (month_start, month_key) = month_of(&s.zone, now).map_err(record)?;
        let spent = spend_since(&tx, &currency, month_start).map_err(record)?;
        let month_spent: i64 = spent.iter().map(|(_, a)| a).sum();
        let day_spent: i64 = spent
            .iter()
            .filter(|(at, _)| *at >= day_start)
            .map(|(_, a)| a)
            .sum();
        let over = if day_spent.saturating_add(cost) > day_cap {
            Some((Period::Day, day_cap, day_key))
        } else if month_spent.saturating_add(cost) > month_cap {
            Some((Period::Month, month_cap, month_key))
        } else {
            None
        };
        if let Some((period, cap, key)) = over {
            tell_once(&tx, now, period, &key, cap, &currency).map_err(record)?;
            tx.commit().map_err(|e| Refusal::Record(e.to_string()))?;
            return Err(Refusal::Cap(period));
        }
        tx.execute(
            "INSERT INTO spend (account, at, provider, model, amount_micros, currency)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![ACCOUNT, now.to_string(), PROVIDER, s.model, cost, currency],
        )
        .map_err(|e| Refusal::Record(e.to_string()))?;
        tx.commit().map_err(|e| Refusal::Record(e.to_string()))
    }

    /// The cost of one call, in the caps' currency, or why it is not known.
    fn cost(&self) -> Result<i64, Refusal> {
        let s = &self.settings;
        let name = s
            .model
            .as_deref()
            .ok_or_else(|| Refusal::Unknown("KUREHA_MODEL_NAME is not set".into()))?;
        let price = s
            .prices
            .get(name)
            .ok_or_else(|| Refusal::Unknown(format!("no price for the model {name:?}")))?;
        let currency = s
            .currency
            .as_deref()
            .ok_or_else(|| Refusal::Unknown("KUREHA_MONEY_CURRENCY is not set".into()))?;
        if price.currency != currency {
            return Err(Refusal::Unknown(format!(
                "the price of {name:?} is in {}, the caps are in {currency}",
                price.currency
            )));
        }
        Ok(price.per_call_micros)
    }

    fn check(&self, children: &Children) -> Result<(), ModelError> {
        // Before the caps and the `spend` row: such a call costs nothing and tells of no cap.
        if children.no_model().is_some() {
            return Err(ModelError::NoModel);
        }
        match self.reserve(Timestamp::now()) {
            Ok(()) => Ok(()),
            Err(refusal) => {
                let reason = refusal.reason();
                if !matches!(refusal, Refusal::Record(_))
                    && let Ok(conn) = self.conn.lock()
                {
                    let _ = store::append(&conn, Timestamp::now(), REFUSED, "", &reason);
                }
                Err(ModelError::Failed(reason))
            }
        }
    }
}

impl<M: Model> Model for Priced<M> {
    async fn ask(
        &self,
        children: &std::sync::Arc<Children>,
        prompt: String,
    ) -> Result<String, ModelError> {
        self.check(children)?;
        self.inner.ask(children, prompt).await
    }

    async fn ask_within(
        &self,
        children: &std::sync::Arc<Children>,
        prompt: String,
        deadline: Duration,
    ) -> Result<String, ModelError> {
        self.check(children)?;
        self.inner.ask_within(children, prompt, deadline).await
    }
}

/// Queues the notice that `period`'s cap was reached, unless the person was told for this period.
fn tell_once(
    conn: &Connection,
    now: Timestamp,
    period: Period,
    key: &str,
    cap: i64,
    currency: &str,
) -> Result<(), Error> {
    let prefix = format!("{}@{key}#", period.name());
    let told: Option<i64> = conn
        .query_row(
            "SELECT id FROM event WHERE kind = ?1 AND substr(\"ref\", 1, ?2) = ?3",
            params![TOLD, prefix.len() as i64, prefix],
            |r| r.get(0),
        )
        .optional()?;
    if told.is_some() {
        return Ok(());
    }
    let cap = format!("{} {currency}", format_micros(cap));
    let words = match period {
        Period::Day => Words::DayReached { cap },
        Period::Month => Words::MonthReached { cap },
    };
    conn.execute(
        "INSERT INTO notice (state, body, created_at) VALUES ('queued', ?1, ?2)",
        params![words.render(), now.to_string()],
    )?;
    // The reference ends in the notice's id, as the partner's notices do: the announcer's replay
    // at start leaves such a notice to the loop below (`store::queued_notices`).
    let reference = format!("{prefix}{}", conn.last_insert_rowid());
    store::append(conn, now, TOLD, &reference, "")
}

/// How long the loop sleeps between two looks for a notice to send.
const MAX_WAIT: Duration = Duration::from_secs(30);

impl<D: super::Discord, M: Model> super::Bot<D, M> {
    /// Sends the cap notices [`Priced`] queued, as they come, until the task is dropped. The
    /// announcer's replay reads the queue only at start and leaves these to this loop, so each is
    /// handed to the sender once; the sender's own retries deal with a refusal, and a notice
    /// still `queued` at the next start is handed over again then.
    pub async fn money_loop(&self, db: std::path::PathBuf) {
        if self.inner.events.is_none() {
            return;
        }
        let conn = match store::open(&db) {
            Ok(conn) => conn,
            Err(e) => {
                self.inner
                    .log
                    .line(&format!("money notices: could not open the record: {e}"));
                return;
            }
        };
        let mut handed = std::collections::HashSet::new();
        loop {
            if self.inner.children.is_open() {
                match queued_cap_notices(&conn) {
                    Ok(queued) => {
                        let fresh: Vec<_> = queued
                            .into_iter()
                            .filter(|q| !handed.contains(&q.id))
                            .collect();
                        if !fresh.is_empty()
                            && let Some(channel) = self.dm_channel().await
                        {
                            for q in fresh {
                                let notice = super::outbox::Notice {
                                    kind: super::NoticeKind::MoneyCap,
                                    id: Some(q.id),
                                    reference: store::notice_ref(q.created_at),
                                };
                                if !self
                                    .enqueue_or_drop(
                                        channel,
                                        said::money_cap(super::Outgoing::composed(q.body)),
                                        notice,
                                    )
                                    .await
                                {
                                    break;
                                }
                                handed.insert(q.id);
                            }
                        }
                    }
                    Err(e) => self
                        .inner
                        .log
                        .line(&format!("money notices could not be read: {e}")),
                }
            }
            tokio::time::sleep(MAX_WAIT).await;
        }
    }
}

/// The cap notices still `queued`, oldest first.
fn queued_cap_notices(conn: &Connection) -> Result<Vec<store::QueuedNotice>, Error> {
    let mut stmt = conn.prepare(
        "SELECT id, body, created_at FROM notice WHERE state = 'queued'
         AND id IN (SELECT CAST(substr(\"ref\", instr(\"ref\", '#') + 1) AS INTEGER) FROM event
                    WHERE kind = ?1)
         ORDER BY id",
    )?;
    let rows: Vec<(i64, String, String)> = stmt
        .query_map(params![TOLD], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (id, body, created_at) in rows {
        let created_at = created_at
            .parse()
            .map_err(|e: jiff::Error| Error::Command(format!("stored time {created_at:?}: {e}")))?;
        out.push(store::QueuedNotice {
            id,
            body,
            created_at,
        });
    }
    Ok(out)
}

/// The start of the local day `now` is in, and its date as the reference's key.
fn day_of(zone: &TimeZone, now: Timestamp) -> Result<(Timestamp, String), Error> {
    let date = zone.to_datetime(now).date();
    let start = zone
        .to_timestamp(date.at(0, 0, 0, 0))
        .map_err(|e| Error::Command(format!("the start of the day: {e}")))?;
    Ok((start, date.to_string()))
}

/// The start of the local month `now` is in, and `YYYY-MM` as the reference's key.
pub(super) fn month_of(zone: &TimeZone, now: Timestamp) -> Result<(Timestamp, String), Error> {
    let date = zone.to_datetime(now).date();
    let first = date.first_of_month();
    let start = zone
        .to_timestamp(first.at(0, 0, 0, 0))
        .map_err(|e| Error::Command(format!("the start of the month: {e}")))?;
    Ok((start, format!("{:04}-{:02}", date.year(), date.month())))
}

/// Each spend row of `currency` at or after `since`: its time and amount.
fn spend_since(
    conn: &Connection,
    currency: &str,
    since: Timestamp,
) -> Result<Vec<(Timestamp, i64)>, Error> {
    let rows: Vec<(String, i64)> = conn
        .prepare("SELECT at, amount_micros FROM spend WHERE account = ?1 AND currency = ?2")?
        .query_map(params![ACCOUNT, currency], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (at, amount) in rows {
        let at: Timestamp = at
            .parse()
            .map_err(|e: jiff::Error| Error::Command(format!("stored time {at:?}: {e}")))?;
        if at >= since {
            out.push((at, amount));
        }
    }
    Ok(out)
}

/// Reads a decimal amount of whole units (`5`, `0.02`, at most six decimals) as micros.
pub fn parse_micros(text: &str) -> Option<i64> {
    let (whole, frac) = text.trim().split_once('.').unwrap_or((text.trim(), ""));
    let digits = |s: &str| s.chars().all(|c| c.is_ascii_digit());
    if whole.is_empty() || !digits(whole) || !digits(frac) || frac.len() > 6 {
        return None;
    }
    let frac = format!("{frac:0<6}");
    whole
        .parse::<i64>()
        .ok()?
        .checked_mul(1_000_000)?
        .checked_add(frac.parse::<i64>().ok()?)
}

/// An amount of micros as units, at least two decimals (`1.50`, `0.025`).
pub fn format_micros(micros: i64) -> String {
    let text = format!("{}.{:06}", micros / 1_000_000, micros % 1_000_000);
    let trimmed = text.trim_end_matches('0');
    let at = trimmed.find('.').expect("a dot is always written") + 1;
    format!("{trimmed:0<width$}", width = at + 2)
}

/// A money setting as it is read: trimmed, and not set when nothing is left.
fn trimmed(value: Option<OsString>) -> Option<String> {
    value
        .map(|v| v.to_string_lossy().trim().to_string())
        .filter(|v| !v.is_empty())
}

/// `KUREHA_MODEL_PRICES` read; `None` when it does not read.
fn parse_prices(raw: &str) -> Option<BTreeMap<String, Price>> {
    let map: BTreeMap<String, BTreeMap<String, String>> = serde_json::from_str(raw).ok()?;
    map.into_iter()
        .map(|(name, fields)| {
            let currency = fields.get("currency").filter(|c| !c.is_empty())?.clone();
            let per_call_micros = fields.get("per_call").and_then(|p| parse_micros(p))?;
            let price = Price {
                currency,
                per_call_micros,
            };
            Some((name, price))
        })
        .collect()
}

/// A money setting for want of which the model is never called (kureha#235).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lack {
    /// What is wrong, in the person's language (Japanese).
    pub what: String,
    /// What to write.
    pub write: String,
    /// `what` and `write` naming settings only, with no value of any (kureha#248).
    pub bare_what: String,
    pub bare_write: String,
    /// Nothing is given for the setting: it is not a value that does not read (kureha#251).
    pub unset: bool,
}

/// Every money setting of those `get` gives that is missing or does not read, and a model with no
/// price in the caps' currency (what [`Priced`] refuses a call for, and what stops `kureha bot`).
pub fn lacks(get: impl Fn(&str) -> Option<OsString>) -> Vec<Lack> {
    let var = |name: &str| trimmed(get(name));
    let mut out = Vec::new();
    // Neither text holds a value of the settings.
    let mut lack = |unset: bool, what: String, write: String| {
        out.push(Lack {
            bare_what: what.clone(),
            bare_write: write.clone(),
            what,
            write,
            unset,
        })
    };
    let currency = var("KUREHA_MONEY_CURRENCY");
    if currency.is_none() {
        lack(
            true,
            "KUREHA_MONEY_CURRENCY が未設定".into(),
            "KUREHA_MONEY_CURRENCY=USD（上限の通貨）".into(),
        );
    }
    for (name, example) in [
        ("KUREHA_MONEY_CAP_DAY", "1.00"),
        ("KUREHA_MONEY_CAP_MONTH", "20.00"),
    ] {
        let value = var(name);
        let unset = value.is_none();
        let wrong = match value {
            None => "未設定",
            Some(v) if parse_micros(&v).is_none() => "金額として読めません",
            Some(_) => continue,
        };
        lack(
            unset,
            format!("{name} が{wrong}"),
            format!("{name}={example}（小数は6桁まで）"),
        );
    }
    let model = var("KUREHA_MODEL_NAME");
    if model.is_none() {
        lack(
            true,
            "KUREHA_MODEL_NAME が未設定".into(),
            "KUREHA_MODEL_NAME=<モデル名>".into(),
        );
    }
    let name = model.as_deref().unwrap_or("<モデル名>");
    let price = format!(
        "KUREHA_MODEL_PRICES={{\"{name}\":{{\"currency\":\"{}\",\"per_call\":\"0.02\"}}}}（1回の呼び出しの値段）",
        currency.as_deref().unwrap_or("USD")
    );
    // What is wrong with the prices, with the values and without.
    let wrong = match var("KUREHA_MODEL_PRICES").map(|raw| parse_prices(&raw)) {
        None => Some((
            "KUREHA_MODEL_PRICES が未設定".to_string(),
            "KUREHA_MODEL_PRICES が未設定",
        )),
        Some(None) => Some((
            "KUREHA_MODEL_PRICES が読めません".to_string(),
            "KUREHA_MODEL_PRICES が読めません",
        )),
        Some(Some(prices)) => {
            model
                .as_ref()
                .and_then(|model| match (prices.get(model), &currency) {
                    (None, _) => Some((
                        format!("KUREHA_MODEL_PRICES にモデル {model} の値段がありません"),
                        "KUREHA_MODEL_PRICES に KUREHA_MODEL_NAME のモデルの値段がありません",
                    )),
                    (Some(p), Some(c)) if p.currency != *c => Some((
                        format!("モデル {model} の値段は {}、上限は {c} です", p.currency),
                        "KUREHA_MODEL_PRICES の値段の通貨が KUREHA_MONEY_CURRENCY と違います",
                    )),
                    _ => None,
                })
        }
    };
    if let Some((what, bare_what)) = wrong {
        out.push(Lack {
            unset: var("KUREHA_MODEL_PRICES").is_none(),
            what,
            write: price,
            bare_what: bare_what.to_string(),
            bare_write: "KUREHA_MODEL_PRICES={\"<モデル名>\":{\"currency\":\"<通貨>\",\"per_call\":\"0.02\"}}（1回の呼び出しの値段）".to_string(),
        });
    }
    out
}

fn settings_from_env() -> Result<Settings, Error> {
    let var = |name: &str| trimmed(std::env::var_os(name));
    let amount = |name: &str| -> Result<Option<i64>, Error> {
        var(name)
            .map(|v| {
                parse_micros(&v).ok_or_else(|| {
                    Error::Config(format!(
                        "{name} is not an amount such as 5.00 (at most 6 decimals)"
                    ))
                })
            })
            .transpose()
    };
    let prices = match var("KUREHA_MODEL_PRICES") {
        None => BTreeMap::new(),
        Some(raw) => parse_prices(&raw).ok_or_else(|| {
            Error::Config(
                "KUREHA_MODEL_PRICES is not a JSON object of model name to \
                 {\"currency\": \"USD\", \"per_call\": \"0.02\"}"
                    .into(),
            )
        })?,
    };
    Ok(Settings {
        model: var("KUREHA_MODEL_NAME"),
        prices,
        currency: var("KUREHA_MONEY_CURRENCY"),
        day_cap_micros: amount("KUREHA_MONEY_CAP_DAY")?,
        month_cap_micros: amount("KUREHA_MONEY_CAP_MONTH")?,
        zone: super::config::time_zone()?,
    })
}

/// The spend of the local day and month `now` is in, and the caps held, as printed text, from the
/// record alone.
pub fn report(conn: &Connection, zone: &TimeZone, now: Timestamp) -> Result<String, Error> {
    let (day_start, day_key) = day_of(zone, now)?;
    let (month_start, month_key) = month_of(zone, now)?;
    let currencies: Vec<String> = conn
        .prepare(
            "SELECT currency FROM spend WHERE account = ?1
             UNION SELECT currency FROM money_cap WHERE account = ?1 ORDER BY 1",
        )?
        .query_map(params![ACCOUNT], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut out = String::new();
    for (period, key, start) in [
        (Period::Day, day_key, day_start),
        (Period::Month, month_key, month_start),
    ] {
        if currencies.is_empty() {
            out.push_str(&format!(
                "{} {key}: nothing spent, no cap set\n",
                period.name()
            ));
        }
        for currency in &currencies {
            let spent: i64 = spend_since(conn, currency, start)?
                .iter()
                .map(|(_, a)| a)
                .sum();
            let cap: Option<i64> = conn
                .query_row(
                    "SELECT cap_micros FROM money_cap
                     WHERE account = ?1 AND period = ?2 AND currency = ?3",
                    params![ACCOUNT, period.name(), currency],
                    |r| r.get(0),
                )
                .optional()?;
            let cap = cap.map_or("no cap set".to_string(), |c| {
                format!("cap {}", format_micros(c))
            });
            out.push_str(&format!(
                "{} {key}: spent {} {currency} ({cap})\n",
                period.name(),
                format_micros(spent)
            ));
        }
    }
    Ok(out)
}

/// Prints the spend of the day and the month from the record at `db` (`kureha spend`).
pub fn print_spend(db: &Path) -> Result<(), Error> {
    let conn = store::open(db)?;
    let text = report(&conn, &super::config::time_zone()?, Timestamp::now())?;
    std::io::Write::write_all(&mut std::io::stdout().lock(), text.as_bytes())?;
    Ok(())
}

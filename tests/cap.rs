//! kureha#99: the program holds a daily and a monthly money cap, adds up the cost of each model
//! call in the record, and a call whose cost is unknown, or that would pass a cap, does not run.

use jiff::{Timestamp, tz::TimeZone};
use kureha::bot::money::{self, Price, Priced, Settings};
use kureha::bot::{Children, Model, ModelError};
use kureha::store;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Counted(Arc<AtomicUsize>);

impl Model for Counted {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok("ok".to_string())
    }
}

fn db(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kureha-money-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    dir.join("kureha.db")
}

/// A model "m" that costs 0.02 USD a call, with the caps given in whole units.
fn settings(day: &str, month: &str) -> Settings {
    let mut prices = BTreeMap::new();
    prices.insert(
        "m".to_string(),
        Price {
            currency: "USD".into(),
            per_call_micros: money::parse_micros("0.02").unwrap(),
        },
    );
    Settings {
        model: Some("m".into()),
        prices,
        currency: Some("USD".into()),
        day_cap_micros: money::parse_micros(day),
        month_cap_micros: money::parse_micros(month),
        zone: TimeZone::UTC,
    }
}

fn rows(path: &std::path::Path, sql: &str) -> i64 {
    store::open(path)
        .unwrap()
        .query_row(sql, [], |r| r.get(0))
        .unwrap()
}

#[tokio::test]
async fn unknown_cost_call_is_refused() {
    let children = Arc::new(Children::default());
    // A model with no price, no model name, and a price in another currency than the caps'.
    let mut other = settings("1", "10");
    other.prices.get_mut("m").unwrap().currency = "EUR".into();
    let mut unnamed = settings("1", "10");
    unnamed.model = None;
    let mut unpriced = settings("1", "10");
    unpriced.model = Some("not-priced".into());
    for (name, s) in [
        ("other", other),
        ("unnamed", unnamed),
        ("unpriced", unpriced),
    ] {
        let path = db(name);
        let ran = Arc::new(AtomicUsize::new(0));
        let model = Priced::new(Counted(ran.clone()), &path, s).unwrap();
        let got = model.ask(&children, "hi".into()).await;
        assert!(matches!(got, Err(ModelError::Failed(_))), "{name}: {got:?}");
        assert_eq!(ran.load(Ordering::SeqCst), 0, "{name}: the model ran");
        assert_eq!(rows(&path, "SELECT COUNT(*) FROM spend"), 0, "{name}");
        assert_eq!(
            rows(
                &path,
                &format!(
                    "SELECT COUNT(*) FROM event WHERE kind = '{}'",
                    money::REFUSED
                )
            ),
            1,
            "{name}"
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}

#[tokio::test]
async fn a_cap_not_set_is_an_unknown_bound_and_the_call_does_not_run() {
    let path = db("nocap");
    let ran = Arc::new(AtomicUsize::new(0));
    let mut s = settings("1", "10");
    s.month_cap_micros = None;
    let model = Priced::new(Counted(ran.clone()), &path, s).unwrap();
    assert!(
        model
            .ask(&Arc::new(Children::default()), "hi".into())
            .await
            .is_err()
    );
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[tokio::test]
async fn a_call_that_would_pass_the_day_cap_does_not_run_and_the_person_is_told_once() {
    let path = db("day");
    let ran = Arc::new(AtomicUsize::new(0));
    let children = Arc::new(Children::default());
    // 0.05 a day: two calls of 0.02 fit, the third would make 0.06.
    let model = Priced::new(Counted(ran.clone()), &path, settings("0.05", "10")).unwrap();
    for _ in 0..2 {
        assert_eq!(
            model.ask(&children, "hi".into()).await,
            Ok("ok".to_string())
        );
    }
    for _ in 0..3 {
        assert!(matches!(
            model.ask(&children, "hi".into()).await,
            Err(ModelError::Failed(_))
        ));
    }
    assert_eq!(ran.load(Ordering::SeqCst), 2);
    assert_eq!(rows(&path, "SELECT SUM(amount_micros) FROM spend"), 40_000);
    // One notice, queued for the announcer, in the person's language and naming the cap.
    assert_eq!(
        rows(&path, "SELECT COUNT(*) FROM notice WHERE state = 'queued'"),
        1
    );
    assert_eq!(
        rows(
            &path,
            &format!("SELECT COUNT(*) FROM event WHERE kind = '{}'", money::TOLD)
        ),
        1
    );
    let conn = store::open(&path).unwrap();
    let body: String = conn
        .query_row("SELECT body FROM notice", [], |r| r.get(0))
        .unwrap();
    assert!(body.contains("0.05 USD"), "{body}");
    assert!(
        body.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c)),
        "{body}"
    );
    // The cap is held across a restart: the record is what is added up.
    let again = Priced::new(Counted(ran.clone()), &path, settings("0.05", "10")).unwrap();
    assert!(again.ask(&children, "hi".into()).await.is_err());
    assert_eq!(rows(&path, "SELECT COUNT(*) FROM notice"), 1);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[tokio::test]
async fn a_call_that_would_pass_the_month_cap_does_not_run_and_the_month_is_told_once() {
    let path = db("month");
    let ran = Arc::new(AtomicUsize::new(0));
    let children = Arc::new(Children::default());
    let model = Priced::new(Counted(ran.clone()), &path, settings("10", "0.03")).unwrap();
    assert!(model.ask(&children, "hi".into()).await.is_ok());
    for _ in 0..2 {
        assert!(model.ask(&children, "hi".into()).await.is_err());
    }
    assert_eq!(ran.load(Ordering::SeqCst), 1);
    assert_eq!(
        rows(
            &path,
            &format!(
                "SELECT COUNT(*) FROM event WHERE kind = '{}' AND \"ref\" LIKE 'month@%'",
                money::TOLD
            )
        ),
        1
    );
    assert_eq!(
        rows(&path, "SELECT COUNT(*) FROM notice WHERE state = 'queued'"),
        1
    );
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[tokio::test]
async fn the_spend_of_the_day_and_the_month_is_printed_from_the_record() {
    let path = db("report");
    let children = Arc::new(Children::default());
    let ran = Arc::new(AtomicUsize::new(0));
    let model = Priced::new(Counted(ran), &path, settings("1", "10")).unwrap();
    model.ask(&children, "hi".into()).await.unwrap();
    model.ask(&children, "hi".into()).await.unwrap();
    let conn = store::open(&path).unwrap();
    let text = money::report(&conn, &TimeZone::UTC, Timestamp::now()).unwrap();
    assert!(text.contains("spent 0.04 USD (cap 1.00)"), "{text}");
    assert!(text.contains("spent 0.04 USD (cap 10.00)"), "{text}");
    assert!(text.lines().next().unwrap().starts_with("day "), "{text}");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn amounts_are_read_and_written_as_decimals() {
    assert_eq!(money::parse_micros("5"), Some(5_000_000));
    assert_eq!(money::parse_micros("0.000001"), Some(1));
    assert_eq!(money::parse_micros("0.0000001"), None);
    assert_eq!(money::parse_micros("-1"), None);
    assert_eq!(money::parse_micros(""), None);
    assert_eq!(money::format_micros(1_500_000), "1.50");
    assert_eq!(money::format_micros(25_000), "0.025");
}

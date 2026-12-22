//! kureha#248: what the Linux `service` line says of the money, model-variable and mail settings
//! names the settings and holds no value of the file.

#![cfg(target_os = "linux")]

use std::path::PathBuf;
use std::process::Command;

/// The `service` line and the whole output of `kureha doctor` with `settings` as the file.
fn judged(name: &str, settings: &str) -> (String, String) {
    let d: PathBuf =
        std::env::temp_dir().join(format!("kureha-docvalues-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join(".config/kureha")).unwrap();
    std::fs::write(d.join(".config/kureha/env"), settings).unwrap();
    // A test fixture: it runs the built kureha binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .arg("doctor")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &d)
        .env("KUREHA_DB", d.join("state/kureha.db"))
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&d);
    let out = String::from_utf8_lossy(&out.stdout).into_owned();
    let line = out
        .lines()
        .find(|l| l.split_whitespace().nth(1) == Some("service:"))
        .unwrap_or_else(|| panic!("{out}"))
        .to_string();
    (line, out)
}

const CAPS: &str = "KUREHA_MONEY_CURRENCY=CAPvalue248\nKUREHA_MONEY_CAP_DAY=1.00\n\
                    KUREHA_MONEY_CAP_MONTH=20.00\nKUREHA_MODEL_NAME=model-value248\n";

#[test]
fn a_price_in_another_currency_and_an_unreadable_folder_are_named_without_values() {
    let (line, out) = judged(
        "currency",
        &format!(
            "{CAPS}KUREHA_MODEL_PRICES='{{\"model-value248\":{{\"currency\":\"PRICEvalue248\",\
             \"per_call\":\"0.02\"}}}}'\n\
             KUREHA_MAIL_DIR=/nowhere/mail-value248\nKUREHA_MAIL_SELF=me-value248@example.com\n\
             KUREHA_MODEL_ENV=UNSET_value248\n"
        ),
    );
    assert!(!out.contains("value248"), "{out}");
    for name in [
        "KUREHA_MODEL_PRICES",
        "KUREHA_MONEY_CURRENCY",
        "KUREHA_MAIL_DIR",
        "KUREHA_MODEL_ENV",
    ] {
        assert!(line.contains(name), "{name}: {line}");
    }
}

#[test]
fn a_file_only_systemd_reads_is_a_warning_not_a_lack() {
    let (line, out) = judged("forms", "KUREHA_MODEL=[\"a-value248\", \\\n\"b\"]\n");
    assert!(line.starts_with("WARN service:"), "{line}");
    assert!(!out.contains("value248"), "{out}");
}

#[test]
fn a_model_without_a_price_is_named_without_values() {
    let (line, out) = judged(
        "price",
        &format!(
            "{CAPS}KUREHA_MODEL_PRICES='{{\"other-value248\":{{\"currency\":\"CAPvalue248\",\
             \"per_call\":\"0.02\"}}}}'\n"
        ),
    );
    assert!(!out.contains("value248"), "{out}");
    for name in [
        "KUREHA_MODEL_PRICES",
        "KUREHA_MODEL_NAME",
        "KUREHA_MAIL_DIR",
    ] {
        assert!(line.contains(name), "{name}: {line}");
    }
}

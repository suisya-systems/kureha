//! kureha#222: the `service` line judges as the service would, not as the shell that runs
//! `kureha doctor`: the model command's tools, the token's place and a relative `PATH`.

use kureha::doctor;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Set on the child process of [`the_shells_token_and_folder_count_for_nothing`].
const CHILD: &str = "KUREHA_TEST_SERVICE_DIR";

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("kureha-svcdoc-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn file(path: &Path, content: &str, mode: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// A home with a token, `bin` with `makiba` and the model programs.
fn setup(d: &Path) {
    file(&d.join("home/.config/kureha/discord-token"), "t\n", 0o600);
    for name in ["makiba", "claude", "wrapper"] {
        file(&d.join("bin").join(name), "#!/bin/sh\n", 0o755);
    }
}

#[test]
fn a_model_command_the_bot_would_refuse_is_not_ok() {
    let d = tmp("tools");
    setup(&d);
    let env = d.join("env");
    // What the model calls and the mail need besides (kureha#235).
    std::fs::create_dir_all(d.join("mail/cur")).unwrap();
    let week = format!(
        "KUREHA_MONEY_CURRENCY=USD\nKUREHA_MONEY_CAP_DAY=1.00\nKUREHA_MONEY_CAP_MONTH=20.00\n\
         KUREHA_MODEL_NAME=m1\n\
         KUREHA_MODEL_PRICES='{{\"m1\":{{\"currency\":\"USD\",\"per_call\":\"0.02\"}}}}'\n\
         KUREHA_MAIL_DIR={}\nKUREHA_MAIL_SELF=me@example.com\n",
        d.join("mail").display()
    );
    let line = |model: &str, more: &str| {
        let text = format!(
            "KUREHA_PERSON_ID=1\nPATH={}\nKUREHA_MODEL={model}\n{week}{more}",
            d.join("bin").display()
        );
        std::fs::write(&env, text).unwrap();
        doctor::service(Some(d.join("home").into()), &env).line()
    };

    let on = line(r#"["claude","-p"]"#, "");
    assert!(on.starts_with("FAIL service:"), "{on}");
    assert!(on.contains("kureha bot を起動しません"), "{on}");

    let unsure = line(r#"["wrapper"]"#, "");
    assert!(unsure.starts_with("WARN service:"), "{unsure}");
    assert!(unsure.contains("KUREHA_MODEL_NO_TOOLS"), "{unsure}");

    let declared = line(r#"["wrapper"]"#, "KUREHA_MODEL_NO_TOOLS=other, wrapper\n");
    assert!(declared.starts_with("ok   service:"), "{declared}");
    let off = line(r#"["claude","-p","--tools","","--strict-mcp-config"]"#, "");
    assert!(off.starts_with("ok   service:"), "{off}");
}

#[test]
fn the_shells_token_and_folder_count_for_nothing() {
    if let Some(d) = std::env::var_os(CHILD) {
        let d = PathBuf::from(d);
        let env = d.join("env");
        let line = || doctor::service(Some(d.join("home").into()), &env).line();
        let model = r#"KUREHA_MODEL=["claude","-p","--tools","","--strict-mcp-config"]"#;

        // The shell has a good token by both names; the service's home has none.
        std::fs::write(
            &env,
            format!(
                "KUREHA_PERSON_ID=1\n{model}\nPATH={}\n",
                d.join("bin").display()
            ),
        )
        .unwrap();
        let got = line();
        assert!(got.starts_with("FAIL service:"), "{got}");
        assert!(
            got.contains(
                &d.join("home/.config/kureha/discord-token")
                    .display()
                    .to_string()
            ),
            "{got}"
        );

        // A service runs in `/`, so `bin` is `/bin`, not the folder beside this process.
        std::fs::write(
            &env,
            format!("KUREHA_PERSON_ID=1\n{model}\nPATH=bin\nKUREHA_MAKIBA=on\n"),
        )
        .unwrap();
        let got = line();
        assert!(got.contains("PATH にある makiba"), "{got}");
        return;
    }
    let d = tmp("shell");
    setup(&d);
    std::fs::remove_file(d.join("home/.config/kureha/discord-token")).unwrap();
    let shell = d.join("shell/kureha/discord-token");
    file(&shell, "t\n", 0o600);
    // A test fixture: it runs this test binary for one test that only reads files (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "the_shells_token_and_folder_count_for_nothing",
            "--nocapture",
        ])
        .env(CHILD, &d)
        .env("KUREHA_DISCORD_TOKEN_FILE", &shell)
        .env("XDG_CONFIG_HOME", d.join("shell"))
        .current_dir(&d)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("1 passed"),
        "{said}{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

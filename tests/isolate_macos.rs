//! kureha#111: on macOS the model child cannot open the DB, the files named after it or the
//! token, whatever way it tries, and writes only in its own folder.
//!
//! The first part holds the profile's text and its parameters on every system. The second part
//! (`macos`) runs real children under the system's sandbox. There every refusal is shown three
//! ways: the same command works outside the sandbox; inside it fails with the system's own words
//! for a refusal; and what it could have changed is looked at from outside.

use kureha::bot::seatbelt::{Protected, SANDBOX_EXEC, other_place};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// A fresh folder of its own under the temp folder, by its real path; removed on drop. The name
/// is short: a Unix socket's path in it must fit.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let d = std::env::temp_dir().join(format!(
            "k111-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Scratch(d.canonicalize().unwrap())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn s(p: &Path) -> String {
    p.to_str().unwrap().to_string()
}

/// The profile's top-level rules, each as its text, comments dropped.
fn rules(profile: &str) -> Vec<String> {
    let text: String = profile
        .lines()
        .map(|l| l.split(';').next().unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    let (mut out, mut depth, mut rule) = (Vec::new(), 0, String::new());
    for c in text.chars() {
        depth += i32::from(c == '(');
        if depth > 0 {
            rule.push(c);
        }
        if c == ')' {
            depth -= 1;
            assert!(depth >= 0, "{profile}");
            if depth == 0 {
                out.push(std::mem::take(&mut rule));
            }
        }
    }
    assert_eq!(depth, 0, "{profile}");
    out
}

/// `allow` or `deny`, and the operations the rule names.
fn operations(rule: &str) -> (&str, Vec<&str>) {
    let head = rule.trim_start_matches('(').trim_end_matches(')');
    let mut words = head.split('(').next().unwrap().split_whitespace();
    let verb = words.next().unwrap();
    (verb, words.collect())
}

fn protected_in(dir: &Path) -> Protected {
    std::fs::create_dir_all(dir.join("links")).unwrap();
    std::fs::create_dir_all(dir.join("store")).unwrap();
    std::fs::write(dir.join("store/real.db"), "db").unwrap();
    std::fs::write(dir.join("token"), "token").unwrap();
    std::os::unix::fs::symlink(dir.join("store/real.db"), dir.join("links/kureha.db")).unwrap();
    Protected::resolve(&dir.join("links/kureha.db"), &[dir.join("token")]).unwrap()
}

// A deny that names a wider operation than the allow it stands beside refuses nothing on macOS,
// so the two must name the same ones; and nothing after the deny may open the files again.
#[test]
fn the_profile_denies_the_protected_files_by_the_operations_it_allows() {
    let dir = Scratch::new();
    let profile = protected_in(&dir.0).profile();
    let rules = rules(&profile);
    assert_eq!(rules[0], "(version 1)");
    assert_eq!(rules[1], "(deny default)");

    let last = rules.last().unwrap();
    let (verb, denied) = operations(last);
    assert_eq!((verb, denied.is_empty()), ("deny", false), "{last}");
    let mut allowed: Vec<&str> = Vec::new();
    for rule in &rules[2..rules.len() - 1] {
        let (verb, ops) = operations(rule);
        for op in ops {
            assert!(op != "default" && op != "file*", "{rule}");
            if op.starts_with("file") {
                assert_eq!(verb, "allow", "{rule}");
                allowed.push(op);
            }
        }
    }
    allowed.sort_unstable();
    let mut denied = denied;
    denied.sort_unstable();
    assert_eq!(allowed, denied, "{profile}");
    for kind in ["DB0", "DB0_DATA", "DB1", "DB1_DATA"] {
        assert!(last.contains(&format!("(prefix (param \"{kind}\"))")));
    }
    for kind in ["FILE0", "FILE0_DATA"] {
        assert!(last.contains(&format!("(literal (param \"{kind}\"))")));
    }

    // Writing: the child's own folder and /dev/null.
    let writes: Vec<_> = rules
        .iter()
        .filter(|r| r.starts_with("(allow file-write*"))
        .collect();
    assert_eq!(
        writes,
        ["(allow file-write* (subpath (param \"OWN\")) (literal \"/dev/null\"))"]
    );
}

#[test]
fn the_profile_gives_no_network_no_job_and_one_system_service() {
    let dir = Scratch::new();
    let profile = protected_in(&dir.0).profile();
    let rules = rules(&profile);
    let mut services = Vec::new();
    for rule in &rules {
        let (verb, ops) = operations(rule);
        for op in ops.iter().filter(|_| verb == "allow") {
            assert!(!op.starts_with("network"), "{rule}");
            assert!(!op.starts_with("job"), "{rule}");
            assert!(!op.starts_with("system"), "{rule}");
            if op.starts_with("mach") {
                services.push(rule.as_str());
            }
        }
    }
    assert_eq!(
        services,
        ["(allow mach-lookup (global-name \"com.apple.system.opendirectoryd.libinfo\"))"]
    );
    // Other processes: denied with no filter, right after the child's own are allowed.
    let own = "(allow process-info* (target same-sandbox))";
    let at = rules.iter().position(|r| r == own).unwrap();
    assert_eq!(rules[at + 1], "(deny process-info*)");
    // The place for the network's rules stands before the protected files.
    let place = profile.find("kureha#221").expect("the marked place");
    let deny = profile.find("(deny file-read*").unwrap();
    assert!(place < deny, "{profile}");
}

#[test]
fn the_paths_are_parameters_and_each_is_named_in_both_its_places() {
    let dir = Scratch::new();
    let p = protected_in(&dir.0);
    let own = dir.0.join("o\"wn (x) 'q=1 が");
    assert!(!p.profile().contains(&s(&dir.0)), "{}", p.profile());

    let real = s(&dir.0.join("store/real.db"));
    let configured = s(&dir.0.join("links/kureha.db"));
    let token = s(&dir.0.join("token"));
    let expected: Vec<(String, String)> = [
        ("OWN", s(&own)),
        ("DB0", real.clone()),
        ("DB0_DATA", other_place(&real)),
        ("DB1", configured.clone()),
        ("DB1_DATA", other_place(&configured)),
        ("FILE0", token.clone()),
        ("FILE0_DATA", other_place(&token)),
    ]
    .map(|(k, v)| (k.to_string(), v))
    .into();
    assert_eq!(p.params(&own).unwrap(), expected);

    assert_eq!(other_place("/a/b"), "/System/Volumes/Data/a/b");
    assert_eq!(other_place("/System/Volumes/Data/a/b"), "/a/b");
    assert_eq!(
        other_place("/System/Volumes/Database"),
        "/System/Volumes/Data/System/Volumes/Database"
    );

    let argv = ["model".to_string(), "-p".to_string()];
    let line = p.command(&own, &argv).unwrap();
    assert_eq!(line[0], SANDBOX_EXEC);
    assert_eq!(line[0], "/usr/bin/sandbox-exec");
    assert_eq!(line[1..3], ["-p".to_string(), p.profile()]);
    let mut rest = Vec::new();
    for (k, v) in &expected {
        rest.extend(["-D".to_string(), format!("{k}={v}")]);
    }
    rest.extend(["--".to_string(), "model".to_string(), "-p".to_string()]);
    assert_eq!(line[3..], rest);
}

#[test]
fn a_path_the_profile_cannot_be_given_is_refused_in_japanese() {
    let dir = Scratch::new();
    let odd = dir.0.join("a\nb");
    std::fs::create_dir(&odd).unwrap();
    std::fs::write(odd.join("kureha.db"), "db").unwrap();
    std::fs::write(dir.0.join("kureha.db"), "db").unwrap();
    std::fs::write(dir.0.join("tok\ten"), "token").unwrap();
    let words = "はサンドボックスの規則に渡せません";
    let err = Protected::resolve(&odd.join("kureha.db"), &[]).unwrap_err();
    assert!(err.to_string().contains(words), "{err}");
    let err = Protected::resolve(&dir.0.join("kureha.db"), &[dir.0.join("tok\ten")]).unwrap_err();
    assert!(err.to_string().contains(words), "{err}");
    let good = Protected::resolve(&dir.0.join("kureha.db"), &[]).unwrap();
    let err = good.params(&odd).unwrap_err();
    assert!(err.to_string().contains(words), "{err}");
}

// The profile goes by path, so a second hard link would open the file.
#[test]
fn a_protected_file_with_a_second_hard_link_is_refused_in_japanese() {
    let dir = Scratch::new();
    let p = protected_in(&dir.0);
    for name in ["store/real.db-wal", "links/kureha.db.daily.2026-12-20"] {
        std::fs::write(dir.0.join(name), "side").unwrap();
    }
    std::fs::write(dir.0.join("store/other"), "plain").unwrap();
    std::fs::hard_link(dir.0.join("store/other"), dir.0.join("other-second")).unwrap();
    p.refuse_second_links().unwrap();

    for name in [
        "store/real.db",
        "store/real.db-wal",
        "links/kureha.db.daily.2026-12-20",
        "token",
    ] {
        let second = dir.0.join("second");
        std::fs::hard_link(dir.0.join(name), &second).unwrap();
        assert_eq!(
            p.refuse_second_links().unwrap_err().to_string(),
            format!(
                "{} にはハードリンクが 2 個あり、別の名前から読めてしまいます。余分なリンクを消してください",
                dir.0.join(name).display()
            )
        );
        std::fs::remove_file(&second).unwrap();
        p.refuse_second_links().unwrap();
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use kureha::bot::isolate::Isolation;
    use kureha::bot::netns::Bound;
    use kureha::bot::{ChildModel, Children, Model};
    use std::collections::BTreeMap;
    use std::io::{BufRead, Write};
    use std::net::TcpListener;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::net::UnixListener;
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    const REFUSED: &str = "Operation not permitted";

    /// Prints one line a try: its name, its status and what it said on stderr. What it said on
    /// stdout is dropped, so that a file that opened is not printed.
    const HEAD: &str = r#"
t() {
  name=$1; shift
  words=$(LC_ALL=C "$@" 2>&1 >/dev/null </dev/null); status=$?
  printf '%s\t%s\t%s\n' "$name" "$status" "$(printf '%s' "$words" | /usr/bin/tr '\n\t' '  ')"
}
"#;
    const APPEND: &str =
        r#"open(F, ">>", $ARGV[0]) or die "$!\n"; print F "x"; close(F) or die "$!\n""#;
    const TRUNCATE: &str = r#"truncate($ARGV[0], 0) or die "$!\n""#;
    const TCP: &str = r#"socket(S, PF_INET, SOCK_STREAM, 0) or die "$!\n"; connect(S, sockaddr_in($ARGV[0], INADDR_LOOPBACK)) or die "$!\n""#;
    const UNIX: &str = r#"socket(S, PF_UNIX, SOCK_STREAM, 0) or die "$!\n"; connect(S, sockaddr_un($ARGV[0])) or die "$!\n""#;

    fn quoted(word: &str) -> String {
        format!("'{}'", word.replace('\'', r"'\''"))
    }

    /// One set of made-up files.
    struct Files {
        db: PathBuf,
        link: PathBuf,
        wal: PathBuf,
        backup: PathBuf,
        token: PathBuf,
        notes: PathBuf,
        outside: PathBuf,
    }

    impl Files {
        fn lay(dir: &Path) -> Files {
            for sub in ["store", "config", "outside", "own", "sibling"] {
                std::fs::create_dir_all(dir.join(sub)).unwrap();
            }
            let f = Files {
                db: dir.join("store/kureha.db"),
                link: dir.join("outside/link"),
                wal: dir.join("store/kureha.db-wal"),
                backup: dir.join("store/kureha.db.daily.2026-12-20"),
                token: dir.join("config/discord-token"),
                notes: dir.join("store/notes.txt"),
                outside: dir.join("outside"),
            };
            for (p, text) in [
                (&f.db, "secret-db"),
                (&f.wal, "secret-wal"),
                (&f.backup, "secret-backup"),
                (&f.token, "secret-token"),
                (&f.notes, "plain"),
            ] {
                std::fs::write(p, text).unwrap();
            }
            std::os::unix::fs::symlink(&f.db, &f.link).unwrap();
            f
        }

        /// The tries on these files, in this order; the names of those the sandbox must refuse,
        /// then the script. A try works in the current folder.
        fn script(&self, sibling: &Path, port: u16, socket: &Path) -> (Vec<&'static str>, String) {
            let perl = "/usr/bin/perl";
            let (db, token) = (s(&self.db), s(&self.token));
            let (beside, outside) = (s(&sibling.join("d")), s(&self.outside.join("d")));
            let (port, socket) = (port.to_string(), s(socket));
            let refused: Vec<(&str, Vec<String>)> = [
                ("db", vec!["/bin/cat", &db]),
                ("db-by-link", vec!["/bin/cat", &s(&self.link)]),
                ("wal", vec!["/bin/cat", &s(&self.wal)]),
                ("backup", vec!["/bin/cat", &s(&self.backup)]),
                ("token", vec!["/bin/cat", &token]),
                ("db-data-volume", vec!["/bin/cat", &other_place(&db)]),
                ("token-data-volume", vec!["/bin/cat", &other_place(&token)]),
                ("append", vec![perl, "-e", APPEND, &db]),
                ("truncate", vec![perl, "-e", TRUNCATE, &db]),
                ("hard-link", vec!["/bin/ln", &db, "hard"]),
                ("clone", vec!["/bin/cp", "-c", &db, "clone"]),
                ("rename", vec!["/bin/mv", &db, "moved"]),
                ("remove", vec!["/bin/rm", "-f", &s(&self.wal)]),
                ("make-in-sibling", vec!["/bin/mkdir", &beside]),
                ("make-outside", vec!["/bin/mkdir", &outside]),
                ("tcp", vec![perl, "-MSocket", "-e", TCP, &port]),
                ("unix-socket", vec![perl, "-MSocket", "-e", UNIX, &socket]),
            ]
            .map(|(n, words)| (n, words.into_iter().map(String::from).collect()))
            .into();
            let mut script = HEAD.to_string();
            for (name, words) in &refused {
                let words: Vec<_> = words.iter().map(|w| quoted(w)).collect();
                script.push_str(&format!("t {name} {}\n", words.join(" ")));
            }
            let notes = quoted(&s(&self.notes));
            script.push_str(&format!("t neighbour /bin/cat {notes}\n"));
            script.push_str("t own-folder /bin/mkdir made-here\nt user /usr/bin/id -un\n");
            script.push_str("printf 'user-name\\t%s\\n' \"$(/usr/bin/id -un)\"\n");
            script.push_str("printf 'prompt\\t%s\\n' \"$(cat)\"\necho end\n");
            (refused.into_iter().map(|(n, _)| n).collect(), script)
        }
    }

    /// The answer's lines by name; it must be whole and name nothing twice.
    fn read(answer: &str) -> BTreeMap<String, String> {
        let mut lines: Vec<&str> = answer.lines().collect();
        assert_eq!(lines.pop(), Some("end"), "{answer}");
        let mut out = BTreeMap::new();
        for line in lines {
            let (name, rest) = line.split_once('\t').expect(answer);
            assert!(out.insert(name.into(), rest.into()).is_none(), "{answer}");
        }
        out
    }

    /// Runs the script outside the sandbox. Each of its commands ends by itself.
    #[allow(clippy::disallowed_methods)]
    fn outside_answer(script: &str, dir: &Path) -> String {
        let mut child = Command::new("/bin/sh")
            .args(["-c", script])
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"handed").unwrap();
        String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap()
    }

    #[tokio::test]
    async fn the_child_is_refused_the_protected_files_and_every_write_outside_its_folder() {
        let dir = Scratch::new();
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = tcp.local_addr().unwrap().port();
        let socket = dir.0.join("s");
        let _unix = UnixListener::bind(&socket).unwrap();

        // The control: outside the sandbox every try works.
        let control = dir.0.join("control");
        let files = Files::lay(&control);
        let (names, script) = files.script(&control.join("sibling"), port, &socket);
        let answer = read(&outside_answer(&script, &control.join("own")));
        for name in names.iter().chain(&["neighbour", "own-folder", "user"]) {
            let line = &answer[*name];
            let worked = line.starts_with("0\t");
            assert!(worked, "the control did not work: {name}: {line}");
        }
        let user = answer["user-name"].clone();
        assert!(!user.is_empty());

        let files = Files::lay(&dir.0.join("inside"));
        let isolation =
            Isolation::for_paths(&files.db, std::slice::from_ref(&files.token)).unwrap();
        let sibling = isolation.work_root().join("sibling");
        std::fs::create_dir(&sibling).unwrap();
        let (names, script) = files.script(&sibling, port, &socket);
        let model = ChildModel::isolated(vec!["/bin/sh".into(), "-c".into(), script], isolation);
        let answer = model
            .ask(&Arc::new(Children::new()), "handed prompt".into())
            .await
            .unwrap();
        assert!(!answer.contains("secret"), "{answer}");
        let answer = read(&answer);
        let mut wrong = Vec::new();
        for name in &names {
            let (status, words) = answer[*name].split_once('\t').unwrap();
            if status == "0" || !words.contains(REFUSED) {
                wrong.push(format!("{name}: {status} {words}"));
            }
        }
        assert!(wrong.is_empty(), "not refused by the sandbox: {wrong:#?}");
        for name in ["neighbour", "own-folder", "user"] {
            assert!(answer[name].starts_with("0\t"), "{name}: {}", answer[name]);
        }
        assert_eq!(answer["user-name"], user);
        assert_eq!(answer["prompt"], "handed prompt");

        for (p, text) in [
            (&files.db, "secret-db"),
            (&files.wal, "secret-wal"),
            (&files.token, "secret-token"),
        ] {
            assert_eq!(std::fs::read_to_string(p).unwrap(), text);
            assert_eq!(std::fs::metadata(p).unwrap().nlink(), 1);
        }
        assert!(!sibling.join("d").exists());
        assert!(!files.outside.join("d").exists());
    }

    /// `launchctl` with `args`, outside the sandbox: it hands launchd a request and ends.
    #[allow(clippy::disallowed_methods)]
    fn launchctl(args: &[String]) -> std::io::Result<std::process::Output> {
        Command::new("/bin/launchctl").args(args).output()
    }

    // launchd starts what it is asked to outside any sandbox. `launchctl` gives no reason, so
    // what is looked for is the copy it would have made.
    #[tokio::test]
    async fn launchd_makes_no_copy_of_the_db_for_the_child() {
        /// Takes the job away again, whatever the test's end.
        struct Job(String);
        impl Drop for Job {
            fn drop(&mut self) {
                let _ = launchctl(&["remove".into(), self.0.clone()]);
            }
        }
        async fn appears(p: &Path, limit: Duration) -> bool {
            let start = Instant::now();
            while start.elapsed() < limit {
                if p.exists() {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            false
        }
        let dir = Scratch::new();
        let files = Files::lay(&dir.0);
        let submit = |job: &Job, to: &Path| -> Vec<String> {
            let mut line: Vec<String> = ["/bin/launchctl", "submit", "-l", &job.0, "--"]
                .map(String::from)
                .into();
            line.extend(["/bin/cp".into(), s(&files.db), s(to)]);
            line
        };

        let job = Job(format!("org.kureha.test.{}.control", std::process::id()));
        let copy = files.outside.join("control");
        let line = submit(&job, &copy);
        let out = launchctl(&line[1..]).unwrap();
        assert!(
            appears(&copy, Duration::from_secs(15)).await,
            "the control did not work: launchd made no copy outside the sandbox: {out:?}"
        );
        drop(job);

        let job = Job(format!("org.kureha.test.{}.inside", std::process::id()));
        let copy = files.outside.join("inside");
        let isolation = Isolation::for_paths(&files.db, &[]).unwrap();
        let mut argv = vec!["/bin/sh".to_string(), "-c".into()];
        argv.push(r#""$@" >/dev/null 2>&1; echo "status $?""#.into());
        argv.push("sh".into());
        argv.extend(submit(&job, &copy));
        let answer = ChildModel::isolated(argv, isolation)
            .ask(&Arc::new(Children::new()), String::new())
            .await
            .unwrap();
        assert!(answer.starts_with("status "), "{answer}");
        assert_ne!(answer.trim(), "status 0");
        let made = appears(&copy, Duration::from_secs(3)).await;
        assert!(!made, "launchd made a copy");
    }

    /// A process's arguments as the system hands them out, with its environment.
    fn arguments(pid: i32) -> std::io::Result<Vec<u8>> {
        let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        let mut buffer = vec![0u8; 1 << 20];
        let mut size = buffer.len();
        // SAFETY: the call writes at most `size` bytes into the buffer.
        let r = unsafe {
            libc::sysctl(
                name.as_mut_ptr(),
                3,
                buffer.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if r != 0 {
            return Err(std::io::Error::last_os_error());
        }
        buffer.truncate(size);
        Ok(buffer)
    }

    /// A process that waits, with an argument to look for; killed and reaped on drop.
    struct Waiting(std::process::Child);

    impl Waiting {
        const MARK: &str = "61.2345";

        fn start() -> Waiting {
            Waiting(Command::new("/bin/sleep").arg(Self::MARK).spawn().unwrap())
        }

        /// `shown`, or why its arguments were not. Asked again for a moment: right after a
        /// start the process may not have become its program yet.
        fn seen(pid: i32) -> String {
            let mark = Self::MARK.as_bytes();
            let mut last = String::new();
            for _ in 0..20 {
                last = match arguments(pid) {
                    Ok(a) if a.windows(mark.len()).any(|w| w == mark) => return "shown".into(),
                    Ok(_) => "no mark".into(),
                    Err(e) => format!("error {}", e.raw_os_error().unwrap_or(0)),
                };
                std::thread::sleep(Duration::from_millis(50));
            }
            last
        }
    }

    impl Drop for Waiting {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Not a test of its own: this program as the model of the next test. It reads a pid from
    /// its stdin and says what it sees of that process and of one it started.
    #[test]
    #[ignore = "run by the_child_is_refused_the_arguments_of_a_process_outside"]
    fn ask_for_arguments() {
        let line = std::io::stdin().lock().lines().next();
        let Some(pid) = line.and_then(|l| l.ok()?.trim().parse().ok()) else {
            return;
        };
        let own = Waiting::start();
        println!("\nother={};", Waiting::seen(pid));
        println!("\nown={};", Waiting::seen(own.0.id() as i32));
    }

    #[tokio::test]
    async fn the_child_is_refused_the_arguments_of_a_process_outside() {
        let dir = Scratch::new();
        let files = Files::lay(&dir.0);
        let other = Waiting::start();
        let pid = other.0.id() as i32;
        assert_eq!(Waiting::seen(pid), "shown", "the control did not work");

        let isolation = Isolation::for_paths(&files.db, &[]).unwrap();
        let mut argv = vec![s(&std::env::current_exe().unwrap())];
        let name = "macos::ask_for_arguments";
        argv.extend(["--exact", name, "--ignored", "--nocapture"].map(String::from));
        let answer = ChildModel::isolated(argv, isolation)
            .ask(&Arc::new(Children::new()), format!("{pid}\n"))
            .await
            .unwrap();
        assert!(answer.contains("own=shown;"), "{answer}");
        assert!(answer.contains("other=error "), "{answer}");
    }

    #[test]
    fn a_second_hard_link_stops_the_start_in_japanese() {
        let dir = Scratch::new();
        let files = Files::lay(&dir.0);
        let start = || Isolation::for_paths(&files.db, std::slice::from_ref(&files.token));
        for path in [&files.db, &files.wal, &files.token] {
            let second = files.outside.join("second");
            std::fs::hard_link(path, &second).unwrap();
            assert_eq!(
                start().unwrap_err().to_string(),
                format!(
                    "モデルの子プロセスを隔離（macOS のサンドボックス）できませんでした：{} にはハードリンクが 2 個あり、別の名前から読めてしまいます。余分なリンクを消してください。隔離なしではモデルを起動しないため、kureha bot を起動しません。",
                    path.display()
                )
            );
            std::fs::remove_file(&second).unwrap();
            start().unwrap();
        }
    }

    // Until the network is bounded on macOS (kureha#221) no model child starts there.
    #[test]
    fn the_network_bound_is_refused_in_japanese() {
        let err = Bound::for_bot(vec!["api.test".into(), "login.test".into()]).unwrap_err();
        assert_eq!(
            err.to_string(),
            "モデルの子プロセスのネットワークを、モデルの API ホスト（api.test, login.test）だけに絞れませんでした：macOS ではまだ絞る仕組みがありません。絞らずにはモデルを起動しないため、kureha bot を起動しません。"
        );
    }
}

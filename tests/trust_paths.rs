//! `.github/trust-paths` (kureha#300) is read by makiba. A line whose file was renamed or removed
//! guards nothing, and a line in another form makes the whole list unreadable; neither shows by
//! itself (kureha#301). `.github/design-hold` (kureha#398) is written in the same form and is checked
//! alike (kureha#404). Which files are listed is for the person to decide. This says one thing about
//! it: a source file that could take heavy work into kureha is on the trust list (kureha#312). It
//! reads words, so it is there against forgetting, not against hiding.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

const LIST: &str = ".github/trust-paths";
const HOLD: &str = ".github/design-hold";

/// Whether the line is written as a path from the repository's root. Stricter than a file system:
/// only the characters the repository's own names need.
fn is_path(line: &str) -> bool {
    line.strip_suffix('/')
        .unwrap_or(line)
        .split('/')
        .all(|part| {
            !matches!(part, "" | "." | "..")
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        })
}

fn holds_a_file(dir: &Path) -> bool {
    fs::read_dir(dir).unwrap().any(|entry| {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        kind.is_file() || (kind.is_dir() && holds_a_file(&entry.path()))
    })
}

/// What is wrong with a line that is not a comment.
fn fault(line: &str, root: &Path) -> Option<&'static str> {
    if !is_path(line) {
        return Some("is neither a comment nor a path");
    }
    let path = root.join(line);
    match (line.ends_with('/'), path.is_dir()) {
        (true, false) => Some("names a folder that does not exist"),
        (true, true) if !holds_a_file(&path) => Some("names a folder with nothing in it"),
        (false, true) => Some("names a folder without a closing \"/\""),
        (false, false) if !path.is_file() => Some("names a file that does not exist"),
        _ => None,
    }
}

/// One message for each bad line of `list`, its paths taken from `root`. `name` is the list's file,
/// for the messages.
fn faults(name: &str, list: &str, root: &Path) -> Vec<String> {
    let mut seen = HashSet::new();
    // Not `lines()`, which would hide a carriage return.
    list.split_terminator('\n')
        .enumerate()
        .filter(|(_, line)| !line.starts_with('#'))
        .filter_map(|(at, line)| {
            let what = if seen.insert(line) {
                fault(line, root)?
            } else {
                "is there twice"
            };
            Some(format!("{name}:{}: {line:?} {what}", at + 1))
        })
        .collect()
}

/// Fails with every bad line of the repository's list `name`.
fn assert_no_faults(name: &str) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let list = fs::read_to_string(root.join(name)).unwrap();
    let faults = faults(name, &list, root);
    assert!(faults.is_empty(), "\n{}", faults.join("\n"));
}

#[test]
fn every_line_of_the_trust_list_reads_and_names_what_exists() {
    assert_no_faults(LIST);
}

#[test]
fn every_line_of_the_hold_list_reads_and_names_what_exists() {
    assert_no_faults(HOLD);
}

#[test]
fn each_kind_of_bad_line_is_named() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("trust_paths");
    fs::create_dir_all(root.join("full/inner")).unwrap();
    fs::create_dir_all(root.join("hollow/inner")).unwrap();
    fs::write(root.join("full/inner/file"), "").unwrap();
    fs::write(root.join("file"), "").unwrap();

    let good = "# a comment\n#\nfile\nfull/\nfull/inner/file\n";
    assert_eq!(faults(LIST, good, &root), Vec::<String>::new());

    let unreadable = "is neither a comment nor a path";
    for (line, what) in [
        ("", unreadable),
        ("  ", unreadable),
        (" # indented", unreadable),
        ("file ", unreadable),
        ("file\r", unreadable),
        ("file # why", unreadable),
        ("/file", unreadable),
        ("./file", unreadable),
        ("full/../file", unreadable),
        ("full//", unreadable),
        ("full/*", unreadable),
        ("gone", "names a file that does not exist"),
        ("gone/", "names a folder that does not exist"),
        ("file/", "names a folder that does not exist"),
        ("full", "names a folder without a closing \"/\""),
        ("hollow/", "names a folder with nothing in it"),
    ] {
        assert_eq!(
            faults(LIST, &format!("# first\n{line}\n"), &root),
            [format!("{LIST}:2: {line:?} {what}")]
        );
    }
    assert_eq!(
        faults(LIST, "file\nfull/\nfile\n", &root),
        [format!("{LIST}:3: \"file\" is there twice")]
    );
}

/// What a source file names when it starts a program, starts a model child of its own, or opens a
/// connection in a way `tests/sender.rs` does not look for (kureha#312).
const OUTSIDE: &[&str] = &[
    // A program.
    "Command::new",
    "process::Command",
    "read_command(",
    "libc::fork",
    "libc::exec",
    "libc::posix_spawn",
    "libc::system",
    "libc::popen",
    // Any of the calls of libc named here can come by an import of several names.
    "libc::{",
    "libc::*",
    // A model child beside the one the start makes.
    "ChildModel",
    "Children::",
    "children.run(",
    "children().run(",
    "children.clone().run(",
    "children().clone().run(",
    "children).run(",
    "children()).run(",
    // A connection.
    "api_dial",
    "TcpSocket",
    "UnixStream",
    "UnixDatagram",
    "libc::socket",
    "libc::connect",
];

/// Whether `list` names `path`, or a folder that holds it.
fn listed(list: &str, path: &str) -> bool {
    list.lines()
        .any(|line| line == path || (line.ends_with('/') && path.starts_with(line)))
}

/// `text` without its comments, its lines kept. It does not know strings: a `//` or `/*` in one is
/// taken for a comment too.
fn without_comments(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = ["//", "/*"].iter().filter_map(|c| rest.find(c)).min() {
        let (code, comment) = rest.split_at(at);
        let end = if comment.starts_with("//") {
            comment.find('\n')
        } else {
            comment.find("*/").map(|end| end + 2)
        };
        let (comment, after) = comment.split_at(end.unwrap_or(comment.len()));
        out.push_str(code);
        out.extend(comment.matches('\n'));
        rest = after;
    }
    out + rest
}

/// The lines of `text` where one of [`OUTSIDE`] begins, however the code is broken over lines, when
/// `list` does not name its file `path`. Lines that are only a `//` comment are left out; any other
/// comment counts, since telling it from a string takes more than this.
fn unseen(list: &str, path: &str, text: &str) -> Vec<String> {
    if listed(list, path) {
        return Vec::new();
    }
    let mut named = BTreeMap::new();
    // As it is too, since a string that looks like a comment takes code away with it.
    for text in [text, &without_comments(text)] {
        // The code without its white space, and the line each byte of it is from.
        let mut code = String::new();
        let mut from = Vec::new();
        for (at, line) in text.lines().enumerate() {
            if !line.trim_start().starts_with("//") {
                code.extend(line.split_whitespace());
                from.resize(code.len(), at + 1);
            }
        }
        for word in OUTSIDE {
            for (at, _) in code.match_indices(word) {
                named.entry(from[at]).or_insert(word);
            }
        }
    }
    named
        .iter()
        .map(|(line, word)| format!("{path}:{line}: names `{word}`"))
        .collect()
}

fn sources(root: &Path, dir: &Path, into: &mut Vec<(String, String)>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(root, &path, into);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let name = path.strip_prefix(root).unwrap().to_str().unwrap();
            into.push((name.to_string(), fs::read_to_string(&path).unwrap()));
        }
    }
}

/// Heavy work is done outside kureha (AGENTS.md, "The design concept"), so the person looks at each
/// file that could take it in.
#[test]
fn a_source_file_that_starts_a_program_or_connects_is_on_the_trust_list() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let list = fs::read_to_string(root.join(LIST)).unwrap();
    let mut files = Vec::new();
    sources(root, &root.join("src"), &mut files);
    let found = |list: &str| -> Vec<String> {
        files
            .iter()
            .flat_map(|(path, text)| unseen(list, path, text))
            .collect()
    };
    // The search finds what it looks for where it is.
    let all = found("").join("\n");
    for path in [
        "src/bot/model.rs",
        "src/gate/desk.rs",
        "src/makiba/screen.rs",
    ] {
        assert!(all.contains(path), "{path} was not read:\n{all}");
    }

    let unseen = found(&list);
    assert!(
        unseen.is_empty(),
        "\n{}\n{LIST} does not name these files. Work that takes long or needs an outside program is \
         asked of an outside system (AGENTS.md, \"The design concept\"). What kureha itself must \
         start or reach belongs in a file the list names, such as one under src/gate/.",
        unseen.join("\n")
    );
}

#[test]
fn each_kind_of_outside_work_is_named_and_everyday_code_is_not() {
    let list = "# src/new.rs\nsrc/listed.rs\nsrc/gate/\n";
    for line in [
        "    Command::new(\"pandoc\").spawn()",
        "use std::process::Command as Run;",
        "    let pid = unsafe { libc::fork() };",
        "    unsafe { libc::execv(path, argv) };",
        "    unsafe { libc::posix_spawn(pid, path, a, b, argv, envp) };",
        "    unsafe { libc::system(line) };",
        "    unsafe { libc::popen(line, mode) };",
        "use libc::{execvp, fork};",
        "use libc::*;",
        "    go(\"http://x\", Command::new(\"pandoc\"))",
        "    screen::read_command(\"pandoc\", deadline)",
        "    ChildModel::new(argv).ask(children, prompt)",
        "    Children::run(bot.children(), &argv, prompt, None)",
        "    Arc::new(Children::new()).run(&argv, prompt, None)",
        "    Arc::new(Children::default()).run(&argv, prompt, None)",
        "    children.run(&argv, prompt, None)",
        "    bot.children().run(&argv, prompt, None)",
        "    bot.children().clone().run(&argv, prompt, None)",
        "    children.clone().run(&argv, prompt, None)",
        "    Arc::clone(bot.children()).run(&argv, prompt, None)",
        "    Arc::clone(&children).run(&argv, prompt, None)",
        "    bot.children()\n        .run(&argv, prompt, None)",
        "    bot.children() // the model\n        .run(&argv, prompt, None)",
        "    bot.children() /* the\n    model */ .run(&argv, prompt, None)",
        "    egress::api_dial()(host).await",
        "    net::TcpSocket::new_v4()",
        "use std::os::unix::net::UnixStream;",
        "    std::os::unix::net::UnixDatagram::unbound()?.connect(path)",
        "    libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0)",
        "    libc::connect(s, to, len)",
    ] {
        let text = format!("// first\n{line}\n");
        let faults = unseen(list, "src/new.rs", &text);
        assert_eq!(faults.len(), 1, "{line}: {faults:?}");
        assert!(faults[0].starts_with("src/new.rs:2: "), "{}", faults[0]);
        assert_eq!(unseen(list, "src/gate.rs", &text).len(), 1, "{line}");
        // The person looks at a listed file anyway.
        for seen in ["src/listed.rs", "src/gate/new.rs"] {
            assert_eq!(unseen(list, seen, &text), Vec::<String>::new(), "{line}");
        }
    }
    for line in [
        "// Command::new is for src/screen.rs",
        "    /// Asks the [`ChildModel`].",
        "    let name = format!(\"kureha-{}.db\", std::process::id());",
        "use std::process::ExitCode;",
        "    return Err(Error::Command(\"it does not read\".into()));",
        "    model.ask_within(children, prompt, LIMIT)",
        "    bot.children().is_open()",
    ] {
        let faults = unseen(list, "src/new.rs", line);
        assert_eq!(faults, Vec::<String>::new(), "{line}");
    }
}

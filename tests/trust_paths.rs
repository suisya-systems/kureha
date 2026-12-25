//! `.github/trust-paths` (kureha#300) is read by makiba. A line whose file was renamed or removed
//! guards nothing, and a line in another form makes the whole list unreadable; neither shows by
//! itself (kureha#301). This says nothing about which files are listed: the person decides that.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

const LIST: &str = ".github/trust-paths";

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

/// One message for each bad line of `list`, its paths taken from `root`.
fn faults(list: &str, root: &Path) -> Vec<String> {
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
            Some(format!("{LIST}:{}: {line:?} {what}", at + 1))
        })
        .collect()
}

#[test]
fn every_line_of_the_trust_list_reads_and_names_what_exists() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let list = fs::read_to_string(root.join(LIST)).unwrap();
    let faults = faults(&list, root);
    assert!(faults.is_empty(), "\n{}", faults.join("\n"));
}

#[test]
fn each_kind_of_bad_line_is_named() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("trust_paths");
    fs::create_dir_all(root.join("full/inner")).unwrap();
    fs::create_dir_all(root.join("hollow/inner")).unwrap();
    fs::write(root.join("full/inner/file"), "").unwrap();
    fs::write(root.join("file"), "").unwrap();

    let good = "# a comment\n#\nfile\nfull/\nfull/inner/file\n";
    assert_eq!(faults(good, &root), Vec::<String>::new());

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
            faults(&format!("# first\n{line}\n"), &root),
            [format!("{LIST}:2: {line:?} {what}")]
        );
    }
    assert_eq!(
        faults("file\nfull/\nfile\n", &root),
        [format!("{LIST}:3: \"file\" is there twice")]
    );
}

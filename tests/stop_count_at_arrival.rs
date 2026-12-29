//! What handles an arriving message holds it to the stops that `handle` counted as it arrived
//! (kureha#470). A look at the stops can wait while a model process starts, so a count taken later
//! misses a stop and a resume made meanwhile, and a message from before the stop goes on. This reads
//! every file of `src/` and says:
//!
//! - [`COUNT`] is named in `handle`, once, and otherwise only where nothing but a button press gets:
//!   in the block of a match arm of `Incoming::Button` alone, or after a
//!   `let Incoming::Button .. else`. A press counts for itself.
//! - [`LOOK`], the count behind it, is only compared, never kept, outside [`COUNT`].
//! - The count of the gate's closings, [`CLOSINGS`], is read only in the places of [`COUNTERS`].
//! - [`TIMER`], the count of a timer's own work, is named only where that work begins, in the places
//!   of [`TIMERS`]: a message's work there would take a count later than its arrival (kureha#483).
//! - No function is handed a [`TYPE`] or a [`BEGAN`] under a name that starts with `_`, and no pattern
//!   drops one with `stops: _`.
//! - No file that takes the count lets an unused value pass ([`SILENCERS`]).
//!
//! **A reader that is handed the count and does not use it is held by Clippy, not by this test**:
//! CI runs it with `-D warnings`, and the compiler's `unused_variables` knows which name is read,
//! also where another binding takes the same name, which words alone do not tell. The last two
//! rules above keep that warning from being switched off unseen.
//!
//! A new reader of a message is covered as it is: none is named here. A new timer that asks the model
//! goes into [`TIMERS`]. It reads words and braces, not types, so it is there against a slip or a
//! merge, not against hiding.

use std::collections::BTreeMap;
use std::path::Path;

const COUNT: &str = "stops_on_arrival";
const LOOK: &str = "stops_now";
const CLOSINGS: &str = "open_since";
const TYPE: &str = "StopCount";
const TIMER: &str = "timer_began";
/// What a model call is held to: the count of a message or of a timer's work.
const BEGAN: &str = "Began";
/// Where the closings are read: the file and the function.
const COUNTERS: &[(&str, &str)] = &[
    ("src/bot/answer.rs", LOOK),
    ("src/bot/mod.rs", TIMER),
    ("src/gate/gate.rs", "held_now"),
];
/// Where a timer's work that asks the model begins.
const TIMERS: &[(&str, &str)] = &[
    ("src/bot/about_you_ask.rs", "about_you_pass"),
    ("src/bot/draft.rs", "draft_matters"),
    ("src/bot/methods.rs", "method_pass"),
    ("src/bot/needs_reply.rs", "judge_mail"),
    ("src/bot/notice.rs", "notice_loop"),
    ("src/bot/notify.rs", "announce_pending"),
];
/// The lints that, allowed, would let an unused count pass.
const SILENCERS: &[&str] = &["unused_variables", "unused", "warnings"];
/// The one function that counts for a message, and the file it is in.
const HANDLE: (&str, &str) = ("src/bot/mod.rs", "handle");

#[derive(Debug)]
enum Tree {
    /// An identifier or punctuation, with its line. Literals and comments are left out.
    Word(String, usize),
    /// What `(`, `[` or `{` holds.
    Group(char, Vec<Tree>),
}

fn word(tree: Option<&Tree>) -> &str {
    match tree {
        Some(Tree::Word(w, _)) => w,
        _ => "",
    }
}

fn group(tree: Option<&Tree>, open: char) -> Option<&[Tree]> {
    match tree {
        Some(Tree::Group(o, inside)) if *o == open => Some(inside),
        _ => None,
    }
}

/// The words of Rust source, in the tree its brackets make.
fn trees(text: &str) -> Vec<Tree> {
    let s: Vec<char> = text.chars().collect();
    let at = |i: usize| s.get(i).copied().unwrap_or('\0');
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    let mut stack: Vec<(char, Vec<Tree>)> = vec![(' ', Vec::new())];
    let (mut i, mut line) = (0, 1);
    while i < s.len() {
        let start = i;
        let c = s[i];
        // Where a raw string's `#`s begin, if one starts here.
        let raw = match (c, at(i + 1)) {
            ('r', '"' | '#') => Some(i + 1),
            ('b' | 'c', 'r') if matches!(at(i + 2), '"' | '#') => Some(i + 2),
            _ => None,
        };
        let raw = raw.and_then(|from| {
            let hashes = s[from..].iter().take_while(|c| **c == '#').count();
            (at(from + hashes) == '"').then_some((from + hashes + 1, hashes))
        });
        if c == '/' && at(i + 1) == '/' {
            while i < s.len() && s[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && at(i + 1) == '*' {
            let mut depth = 0;
            loop {
                match (at(i), at(i + 1)) {
                    ('/', '*') => (depth, i) = (depth + 1, i + 2),
                    ('*', '/') => (depth, i) = (depth - 1, i + 2),
                    _ => i += 1,
                }
                if depth == 0 || i >= s.len() {
                    break;
                }
            }
        } else if let Some((from, hashes)) = raw {
            i = from;
            while i < s.len() && !(s[i] == '"' && (1..=hashes).all(|n| at(i + n) == '#')) {
                i += 1;
            }
            i += 1 + hashes;
        } else if c == '"' {
            i += 1;
            while i < s.len() && s[i] != '"' {
                i += if s[i] == '\\' { 2 } else { 1 };
            }
            i += 1;
        } else if c == '\'' {
            if at(i + 1) == '\\' {
                i += 3;
                while i < s.len() && s[i] != '\'' {
                    i += 1;
                }
                i += 1;
            } else if at(i + 2) == '\'' {
                i += 3;
            } else {
                // A lifetime: its name is read as a word.
                i += 1;
            }
        } else if "([{".contains(c) {
            stack.push((c, Vec::new()));
            i += 1;
        } else if ")]}".contains(c) {
            let (open, inside) = stack.pop().unwrap();
            stack.last_mut().unwrap().1.push(Tree::Group(open, inside));
            i += 1;
        } else if c.is_whitespace() {
            i += 1;
        } else {
            let two: String = [c, at(i + 1)].iter().collect();
            if ident(c) {
                while ident(at(i)) {
                    i += 1;
                }
            } else if ["::", "=>", "->", "==", "!=", "<=", ">="].contains(&two.as_str()) {
                i += 2;
            } else {
                i += 1;
            }
            let w = s[start..i].iter().collect();
            stack.last_mut().unwrap().1.push(Tree::Word(w, line));
        }
        line += s[start..i.min(s.len())]
            .iter()
            .filter(|c| **c == '\n')
            .count();
    }
    assert_eq!(stack.len(), 1, "the brackets do not close");
    stack.pop().unwrap().1
}

/// Whether `Incoming::Button { .. }` or `Incoming::Button(..)` starts at `i`.
fn button_pattern(list: &[Tree], i: usize) -> bool {
    word(list.get(i)) == "Incoming"
        && word(list.get(i + 1)) == "::"
        && word(list.get(i + 2)) == "Button"
        && matches!(list.get(i + 3), Some(Tree::Group(..)))
}

/// Whether any word of `list` is `name`.
fn names(list: &[Tree], name: &str) -> bool {
    list.iter().any(|t| match t {
        Tree::Word(w, _) => w == name,
        Tree::Group(_, inside) => names(inside, name),
    })
}

/// The lines of `list` where an `allow` or an `expect` names one of [`SILENCERS`].
fn silenced(list: &[Tree], into: &mut Vec<usize>) {
    for (i, t) in list.iter().enumerate() {
        match t {
            Tree::Group(_, inside) => silenced(inside, into),
            Tree::Word(w, line) if w == "allow" || w == "expect" => {
                // `.expect(..)` is a call, not an attribute.
                let called = i > 0 && word(list.get(i - 1)) == ".";
                let lints = group(list.get(i + 1), '(');
                if !called && lints.is_some_and(|l| SILENCERS.iter().any(|s| names(l, s))) {
                    into.push(*line);
                }
            }
            Tree::Word(..) => {}
        }
    }
}

/// `list` cut at the commas that stand in no `<..>`.
fn at_commas(list: &[Tree]) -> Vec<&[Tree]> {
    let (mut parts, mut from, mut angles) = (Vec::new(), 0, 0i32);
    for (i, t) in list.iter().enumerate() {
        match word(Some(t)) {
            "<" => angles += 1,
            ">" => angles -= 1,
            "," if angles == 0 => {
                parts.push(&list[from..i]);
                from = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&list[from..]);
    parts
}

#[derive(Clone, Copy)]
struct Place<'a> {
    file: &'a str,
    function: &'a str,
    /// Nothing but a button press gets here.
    button: bool,
}

#[derive(Default)]
struct Found {
    faults: Vec<String>,
    in_handle: usize,
}

/// The function that starts at `list[i]`, which is `fn`: its parameters and body, and where the body
/// ends in `list`. `None` for a declaration with no body and for the type `fn(..)`.
fn function(list: &[Tree], i: usize) -> Option<(&[Tree], &[Tree], usize)> {
    let mut angles = 0i32;
    let mut at = i + 2;
    let parameters = loop {
        match list.get(at)? {
            Tree::Group('(', inside) if angles == 0 => break inside,
            t => match word(Some(t)) {
                "<" => angles += 1,
                ">" => angles -= 1,
                _ => {}
            },
        }
        at += 1;
    };
    loop {
        at += 1;
        match list.get(at)? {
            Tree::Group('{', body) => return Some((parameters, body, at)),
            t if word(Some(t)) == ";" => return None,
            _ => {}
        }
    }
}

fn walk(list: &[Tree], mut place: Place, found: &mut Found) {
    let mut i = 0;
    // Up to where the arm of a button pattern goes, in this list.
    let mut arm_ends = 0;
    // A `let Incoming::Button .. else` was begun: what follows its `;` is a press's alone.
    let mut let_else = false;
    while i < list.len() {
        // Tests are no reader.
        if word(list.get(i)) == "#"
            && group(list.get(i + 1), '[').is_some_and(|a| {
                word(a.first()) == "cfg"
                    && group(a.get(1), '(').is_some_and(|c| c.len() == 1 && names(c, "test"))
            })
        {
            while i < list.len() && group(list.get(i), '{').is_none() && word(list.get(i)) != ";" {
                i += 1;
            }
            i += 1;
            continue;
        }
        let before = if i == 0 { None } else { list.get(i - 1) };
        match &list[i] {
            Tree::Group(_, inside) => {
                let button = place.button || i < arm_ends;
                walk(inside, Place { button, ..place }, found);
            }
            Tree::Word(w, line) => match w.as_str() {
                "fn" => {
                    let name = word(list.get(i + 1));
                    if let Some((parameters, body, end)) = function(list, i) {
                        for p in at_commas(parameters) {
                            if !names(p, TYPE) && !names(p, BEGAN) {
                                continue;
                            }
                            let colon = p.iter().position(|t| word(Some(t)) == ":");
                            let bound = word(p[..colon.unwrap_or(0)].last());
                            // Such a name keeps the compiler from saying it is not used.
                            if bound.starts_with('_') {
                                found.faults.push(format!(
                                    "{}:{line}: `{name}` is handed the stop count as `{bound}`",
                                    place.file
                                ));
                            }
                        }
                        let inner = Place {
                            file: place.file,
                            function: name,
                            button: false,
                        };
                        // A parameter's own pattern can drop the count too.
                        walk(parameters, inner, found);
                        walk(body, inner, found);
                        i = end;
                    } else {
                        // Its name is no use of it.
                        i += 1;
                    }
                }
                // A statement of its own, with no other pattern beside it: the `let` of an `if` or
                // a `while` says nothing of what comes after it.
                "let"
                    if button_pattern(list, i + 1)
                        && word(list.get(i + 5)) == "="
                        && (matches!(word(before), "" | ";") || group(before, '{').is_some()) =>
                {
                    let rest = &list[i..];
                    let end = rest.iter().position(|t| word(Some(t)) == ";");
                    let_else = rest[..end.unwrap_or(rest.len())]
                        .iter()
                        .any(|t| word(Some(t)) == "else");
                }
                ";" if let_else => place.button = true,
                // The pattern of an arm, with no other beside it.
                "Incoming"
                    if button_pattern(list, i)
                        && word(list.get(i + 4)) == "=>"
                        && word(before) != "|"
                        // Only a block's end is plain to see: an arm with no braces is not taken
                        // for a press's.
                        && group(list.get(i + 5), '{').is_some() =>
                {
                    arm_ends = i + 6;
                }
                "stops" if word(list.get(i + 1)) == ":" && word(list.get(i + 2)) == "_" => {
                    found.faults.push(format!(
                        "{}:{line}: a pattern drops the stop count with `stops: _`",
                        place.file
                    ));
                }
                COUNT => {
                    if (place.file, place.function) == HANDLE {
                        found.in_handle += 1;
                    } else if !(place.button || i < arm_ends) {
                        found.faults.push(format!(
                            "{}:{line}: `{}` counts the stops afresh with `{COUNT}`: a message is \
                             held to the count that `handle` passes",
                            place.file, place.function
                        ));
                    }
                }
                LOOK if place.function != COUNT => {
                    let compared = |t| matches!(word(t), "==" | "!=");
                    let called = group(list.get(i + 1), '(').is_some();
                    if !(called && (compared(before) || compared(list.get(i + 2)))) {
                        found.faults.push(format!(
                            "{}:{line}: `{}` takes a count with `{LOOK}` other than to compare it",
                            place.file, place.function
                        ));
                    }
                }
                CLOSINGS if !COUNTERS.contains(&(place.file, place.function)) => {
                    found.faults.push(format!(
                        "{}:{line}: `{}` reads `{CLOSINGS}`, a count of its own",
                        place.file, place.function
                    ));
                }
                TIMER if !TIMERS.contains(&(place.file, place.function)) => {
                    found.faults.push(format!(
                        "{}:{line}: `{}` begins with `{TIMER}`, which is for the start of a timer's \
                         work alone: a message's work is held to the count that `handle` passes",
                        place.file, place.function
                    ));
                }
                _ => {}
            },
        }
        i += 1;
    }
}

/// What is wrong in `files` (path from the repository's root, and text).
fn faults(files: &BTreeMap<String, String>) -> Vec<String> {
    let mut found = Found::default();
    for (file, text) in files {
        let place = Place {
            file,
            function: "",
            button: false,
        };
        let trees = trees(text);
        walk(&trees, place, &mut found);
        // Where the count is taken, and the crate's root, which speaks for all of it.
        let takes = [TYPE, COUNT, BEGAN, TIMER];
        if file == "src/lib.rs" || takes.iter().any(|name| names(&trees, name)) {
            let mut lines = Vec::new();
            silenced(&trees, &mut lines);
            for line in lines {
                found.faults.push(format!(
                    "{file}:{line}: an unused count is let pass here, which Clippy is to refuse"
                ));
            }
        }
    }
    if found.in_handle != 1 {
        found.faults.push(format!(
            "{}: `{}` names `{COUNT}` {} times, not once",
            HANDLE.0, HANDLE.1, found.in_handle
        ));
    }
    found.faults
}

fn read(root: &Path, dir: &Path, into: &mut BTreeMap<String, String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            read(root, &path, into);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let name = path.strip_prefix(root).unwrap().to_str().unwrap();
            into.insert(name.to_string(), std::fs::read_to_string(&path).unwrap());
        }
    }
}

#[test]
fn a_message_is_held_to_the_count_handle_made() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = BTreeMap::new();
    read(root, &root.join("src"), &mut files);

    let faults = faults(&files);
    assert!(faults.is_empty(), "\n{}", faults.join("\n"));
}

// ---- the check itself, on made-up source

const MOD: &str = "
    impl Bot {
        pub fn handle(&self, ev: Incoming) {
            let talk = answer::stops_on_arrival(&inner);
        }
    }
";

const READER: &str = r#"
    pub(super) fn at_arrival(ev: &Incoming, stops: Option<StopCount>) -> Option<Arrived> {
        match ev {
            Incoming::Message { text, .. } => Some(Arrived::Message { stops }),
            Incoming::Button { custom_id, .. } => {
                Some(Arrived::Press { stops: answer::stops_on_arrival(inner) })
            }
            Incoming::Form { .. } => None,
        }
    }
"#;

fn found(reader: &str) -> Vec<String> {
    let files = [("src/bot/mod.rs", MOD), ("src/gate/new.rs", reader)];
    faults(&files.map(|(p, t)| (p.to_string(), t.to_string())).into())
}

/// The faults once `from` in [`READER`] is `to`.
fn changed(from: &str, to: &str) -> String {
    assert!(READER.contains(from), "{from}");
    found(&READER.replacen(from, to, 1)).join("\n")
}

#[test]
fn a_reader_that_passes_the_count_on_is_let_be() {
    assert_eq!(found(READER), Vec::<String>::new());
}

#[test]
fn a_message_that_is_counted_afresh_is_found() {
    let said = changed(
        "Message { stops }",
        "Message { stops: answer::stops_on_arrival(inner) }",
    );
    assert!(
        said.contains("src/gate/new.rs:4: `at_arrival` counts"),
        "{said}"
    );
}

#[test]
fn an_arm_that_a_message_shares_with_a_press_is_no_press() {
    let said = changed(
        "Incoming::Button {",
        "Incoming::Message { .. } | Incoming::Button {",
    );
    assert!(said.contains("counts the stops afresh"), "{said}");
}

#[test]
fn a_count_that_the_compiler_would_not_miss_is_found() {
    for name in ["_", "_stops"] {
        let said = changed(
            "stops: Option<StopCount>",
            &format!("{name}: Option<StopCount>"),
        );
        let says = format!("is handed the stop count as `{name}`");
        assert!(said.contains(&says), "{said}");
    }
    let said = found("fn run(a: Arrived) { let Arrived::Message { stops: _ } = a; }").join("\n");
    assert!(said.contains("drops the stop count"), "{said}");
    let said = found("fn run(Arrived { stops: _, what }: Arrived) { take(what); }").join("\n");
    assert!(said.contains("drops the stop count"), "{said}");
}

#[test]
fn switching_the_warning_off_is_found() {
    for attribute in [
        "#[allow(unused_variables)]",
        "#[expect(unused)]",
        "#![allow(dead_code, warnings)]",
        "#[cfg_attr(unix, allow(unused))]",
    ] {
        let said = found(&format!("{attribute}{READER}")).join("\n");
        assert!(said.contains("is let pass here"), "{attribute}: {said}");
        let root = [("src/lib.rs", attribute), ("src/bot/mod.rs", MOD)];
        let said = faults(&root.map(|(p, t)| (p.to_string(), t.to_string())).into());
        assert_eq!(said.len(), 1, "{attribute}: {said:?}");
    }
    let other = "#[allow(dead_code)] fn f(stops: Option<StopCount>) { x.expect(warnings); }";
    assert_eq!(found(other), Vec::<String>::new());
}

#[test]
fn a_count_after_the_button_is_known_is_let_be_and_before_it_is_not() {
    let press = "fn at_press(ev: &Incoming) {
        let Incoming::Button { custom_id, .. } = ev else { return None; };
        stops_on_arrival(inner)
    }";
    assert_eq!(found(press), Vec::<String>::new());
    let early = "fn at_press(ev: &Incoming) {
        stops_on_arrival(inner);
        let Incoming::Button { custom_id, .. } = ev else { return None; };
    }";
    assert_eq!(found(early).len(), 1);
}

#[test]
fn only_a_let_else_and_the_arm_itself_are_a_press() {
    for source in [
        "fn f(ev: &Incoming) {
            if let Incoming::Button { .. } = ev { press() } else { message() };
            stops_on_arrival(inner);
        }",
        "fn f(ev: &Incoming) {
            let Incoming::Button { .. } | Incoming::Message { .. } = ev else { return; };
            stops_on_arrival(inner);
        }",
        "fn f(ev: &Incoming) {
            match ev {
                Incoming::Button { .. } => if a { b } else { c }
                Incoming::Message { .. } => stops_on_arrival(inner),
            }
        }",
        "fn f(ev: &Incoming) {
            match ev {
                Incoming::Button { .. } => if a { b } else { c }
                Incoming::Message { .. } if stops_on_arrival(inner).is_some() => {}
            }
        }",
    ] {
        assert_eq!(found(source).len(), 1, "{source}");
    }
}

#[test]
fn another_way_to_a_count_is_found() {
    for (source, says) in [
        (
            "use answer::stops_on_arrival as again;",
            "counts the stops afresh",
        ),
        (
            "fn f() { let s = stops_now(inner); }",
            "other than to compare",
        ),
        (
            "fn f() { let c = inner.children.open_since(); }",
            "a count of its own",
        ),
    ] {
        let said = found(source).join("\n");
        assert!(said.contains(says), "{source}: {said}");
    }
    let compared = "fn f() { if stops_now(inner) != then {} }";
    assert_eq!(found(compared), Vec::<String>::new());
}

#[test]
fn a_timers_count_is_let_be_only_where_a_timers_work_begins() {
    let begins = |function: &str| {
        format!("fn {function}(&self) {{ let began = self.inner.timer_began(); ask(began); }}")
    };
    let at = |file: &str, text: String| {
        let files = [(file, text), ("src/bot/mod.rs", MOD.to_string())];
        faults(&files.map(|(p, t)| (p.to_string(), t)).into())
    };
    for (file, function) in TIMERS {
        assert_eq!(at(file, begins(function)), Vec::<String>::new());
        // The same name elsewhere is another function.
        assert_eq!(at("src/gate/new.rs", begins(function)).len(), 1);
    }
    // What a message comes to, and what a timer's work goes through later.
    for (file, function) in [
        ("src/gate/decision.rs", "message"),
        ("src/bot/notify.rs", "why_now"),
    ] {
        let said = at(file, begins(function)).join("\n");
        assert!(said.contains("the start of a timer's work alone"), "{said}");
    }
    let closings = "fn stops_now() { let c = inner.children.open_since(); }";
    let own = at("src/bot/answer.rs", closings.to_string());
    assert_eq!(own, Vec::<String>::new());
    assert_eq!(at("src/gate/new.rs", closings.to_string()).len(), 1);
}

#[test]
fn a_beginning_that_the_compiler_would_not_miss_is_found() {
    let said = found("fn run(text: String, _began: Option<Began>) { ask(text); }").join("\n");
    let says = "is handed the stop count as `_began`";
    assert!(said.contains(says), "{said}");
    let read = "fn run(text: String, began: Option<Began>) { ask(began, text); }";
    assert_eq!(found(read), Vec::<String>::new());
}

#[test]
fn handle_counts_once() {
    let twice = MOD.replace("&inner);", "&inner); answer::stops_on_arrival(&inner);");
    let files = [("src/bot/mod.rs".to_string(), twice)].into();
    let said = faults(&files).join("\n");
    assert!(said.contains("2 times, not once"), "{said}");
}

#[test]
fn comments_texts_and_tests_are_not_read() {
    let source = r##"
        // stops_on_arrival(inner)
        /* stops_on_arrival /* nested */ */
        fn f<'a>(x: &'a str) { let t = ("stops_on_arrival \" {", r#"}" stops_now"#, '{', '\''); }
        #[cfg(test)]
        mod tests { fn g() { stops_on_arrival(inner); } }
    "##;
    assert_eq!(found(source), Vec::<String>::new());
}

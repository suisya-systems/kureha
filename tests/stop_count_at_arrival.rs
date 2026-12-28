//! What handles an arriving message holds it to the stops that `handle` counted as it arrived
//! (kureha#470). A look at the stops can wait while a model process starts, so a count taken later
//! misses a stop and a resume made meanwhile, and a message from before the stop goes on. This reads
//! every file of `src/` and says:
//!
//! - [`COUNT`] is named in `handle`, once, and otherwise only where nothing but a button press gets:
//!   in the block of a match arm of `Incoming::Button` alone, or after a
//!   `let Incoming::Button .. else`. A press counts for itself.
//! - [`LOOK`], the count behind it, is only compared, never kept, outside [`COUNT`].
//! - The count of the gate's closings, [`CLOSINGS`], is read only where a count is made.
//! - A function that is handed a [`TYPE`] uses it and binds its name to nothing else in a match
//!   arm, a closure or a `for`, and no pattern drops one with `stops: _`.
//!
//! A new reader is covered as it is: no file and no reader is named here. It reads words and braces,
//! not types, so it is there against a slip or a merge, not against hiding.

use std::collections::BTreeMap;
use std::path::Path;

const COUNT: &str = "stops_on_arrival";
const LOOK: &str = "stops_now";
const CLOSINGS: &str = "open_since";
const TYPE: &str = "StopCount";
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

/// Whether `body` reads the value bound to `name` before the function. A field, a method or the
/// last part of a path by that name is no read of it, and after a `let` that binds the name again only that `let`'s own value still reads it.
fn reads(list: &[Tree], name: &str) -> bool {
    matched(list, name) || (!binds_again(list, name) && mentions(list, name))
}

/// Whether a `match` in `list` is on the value of `name`: then the count is read, whatever its arms
/// call what they take out of it.
fn matched(list: &[Tree], name: &str) -> bool {
    list.iter().enumerate().any(|(i, t)| match t {
        Tree::Group(_, inside) => matched(inside, name),
        Tree::Word(w, _) if w == "match" => {
            let rest = &list[i + 1..];
            let arms = rest.iter().position(|t| group(Some(t), '{').is_some());
            mentions(&rest[..arms.unwrap_or(0)], name)
        }
        _ => false,
    })
}

/// Whether a match arm, a closure or a `for` in `list` binds `name` to something else. What reads
/// the name there is not told from what reads the count, so none of it may.
fn binds_again(list: &[Tree], name: &str) -> bool {
    list.iter().enumerate().any(|(i, t)| {
        let before = word(i.checked_sub(1).and_then(|at| list.get(at)));
        let after = word(list.get(i + 1));
        match t {
            Tree::Group(_, inside) => binds_again(inside, name),
            Tree::Word(w, _) if w == "=>" => names(pattern(&list[..i]), name),
            Tree::Word(w, _) if w == name => {
                (before == "for" && after == "in")
                    || (before == "|" && matches!(after, "|" | "," | ":"))
            }
            _ => false,
        }
    })
}

/// The pattern of the arm whose `=>` follows `before`, without its guard.
fn pattern(before: &[Tree]) -> &[Tree] {
    let mut from = before.len();
    while from > 0 {
        let arm_before = from >= 2
            && group(before.get(from - 1), '{').is_some()
            && word(before.get(from - 2)) == "=>";
        if arm_before || matches!(word(before.get(from - 1)), "," | "=>") {
            break;
        }
        from -= 1;
    }
    let pattern = &before[from..];
    let guard = pattern.iter().position(|t| word(Some(t)) == "if");
    &pattern[..guard.unwrap_or(pattern.len())]
}

fn mentions(list: &[Tree], name: &str) -> bool {
    let mut i = 0;
    while i < list.len() {
        match &list[i] {
            Tree::Group(_, inside) if mentions(inside, name) => return true,
            Tree::Word(w, _) if w == name && word(list.get(i + 1)) != ":" => {
                let before = |n| word(i.checked_sub(n).and_then(|at| list.get(at)));
                // `..name` is a read: a range's end, or what a struct is made from.
                let member = before(1) == "::" || (before(1) == "." && before(2) != ".");
                if !member {
                    return true;
                }
            }
            Tree::Word(w, _) if w == "let" => {
                let rest = &list[i + 1..];
                if let Some(equals) = rest.iter().position(|t| word(Some(t)) == "=")
                    && names(&rest[..equals], name)
                {
                    let value = &rest[equals + 1..];
                    let end = value.iter().position(|t| word(Some(t)) == ";");
                    return mentions(&value[..end.unwrap_or(value.len())], name);
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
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
                            if !names(p, TYPE) {
                                continue;
                            }
                            let colon = p.iter().position(|t| word(Some(t)) == ":");
                            let bound = word(p[..colon.unwrap_or(0)].last());
                            if bound.starts_with('_') || !reads(body, bound) {
                                found.faults.push(format!(
                                    "{}:{line}: `{name}` is handed the stop count `{bound}` and \
                                     does not use it",
                                    place.file
                                ));
                            }
                        }
                        let inner = Place {
                            file: place.file,
                            function: name,
                            button: false,
                        };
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
                        && word(before) != "|" =>
                {
                    // Only a block's end is plain to see: an arm with no braces is not taken for
                    // a press's.
                    if group(list.get(i + 5), '{').is_some() {
                        arm_ends = i + 6;
                    }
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
                CLOSINGS if ![LOOK, "held_now"].contains(&place.function) => {
                    found.faults.push(format!(
                        "{}:{line}: `{}` reads `{CLOSINGS}`, a count of its own",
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
        walk(&trees(text), place, &mut found);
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
    // The count it was handed is then left lying.
    assert!(said.contains("does not use it"), "{said}");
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
fn a_reader_that_ignores_the_count_is_found() {
    let said = changed("Message { stops }", "Message { stops: None }");
    assert!(said.contains("is handed the stop count `stops`"), "{said}");
    let said = changed("stops: Option<StopCount>", "_: Option<StopCount>");
    assert!(said.contains("is handed the stop count `_`"), "{said}");
    let said = found("fn run(a: Arrived) { let Arrived::Message { stops: _ } = a; }").join("\n");
    assert!(said.contains("drops the stop count"), "{said}");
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
fn another_binding_of_the_same_name_is_no_read_of_the_count() {
    for body in [
        "match other { Some(stops) => take(stops), None => {} }",
        "match other { Held { stops } => take(stops) }",
        "other.map(|stops| take(stops));",
        "for stops in others { take(stops) }",
    ] {
        let source = format!("fn f(stops: Option<StopCount>) {{ {body} }}");
        let said = found(&source).join("\n");
        assert!(said.contains("does not use it"), "{source}: {said}");
    }
    let guard = "fn f(stops: Option<StopCount>) { match other { Some(n) if n == stops => {} } }";
    assert_eq!(found(guard), Vec::<String>::new());
}

#[test]
fn a_member_of_the_same_name_is_no_read_of_the_count() {
    let source = "fn f(stops: Option<StopCount>) { inner.stops.asked(); other::stops(); }";
    let said = found(source).join("\n");
    assert!(said.contains("does not use it"), "{said}");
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

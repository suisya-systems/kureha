//! kureha#156: reads `KUREHA_MODEL` and says whether the model child runs with its web fetch,
//! web search and shell tools off (the condition of the accepted risk R-NET of kureha#140).
//!
//! It reads the argument list only; nothing is run. kureha appends no flag of its own to the
//! command, so the list is all it can read. It knows one program, the Claude Code CLI run with
//! `-p`, and a small set of its flags; a flag it does not know, a program it does not know, or a
//! setting that could add tools from outside the list (MCP servers read from the child's own
//! home) is [`Verdict::CannotTell`], never [`Verdict::Off`].

/// The tools the accepted risk is about, by the names the CLI gives them.
const TOOLS: [&str; 3] = ["Bash", "WebFetch", "WebSearch"];

/// What kureha could read of the setting.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The three tool kinds are off; `setting` names the flag that does it.
    Off { setting: String },
    /// Something is read for certain to leave them on or not turn them off.
    On { why: String },
    /// kureha cannot read it with certainty.
    CannotTell { why: String },
}

fn cannot(why: impl Into<String>) -> Verdict {
    Verdict::CannotTell { why: why.into() }
}

/// Reads the model command `argv` (program first, not empty).
pub fn classify(argv: &[String]) -> Verdict {
    let program = &argv[0];
    let name = program.rsplit('/').next().unwrap_or(program);
    if name != "claude" {
        return cannot(format!(
            "{program} is not a program kureha knows (it knows `claude -p`; a wrapper script or \
             another program may turn tools on again)"
        ));
    }
    let mut print = false;
    let mut strict_mcp = false;
    // `--tools` value as given, and the `--disallowedTools` names.
    let mut tools: Option<String> = None;
    let mut denied: Vec<String> = Vec::new();
    // How many of `--tools` and `--disallowedTools` the command has: more than one is not read.
    let mut tool_flags = 0;
    let mut i = 1;
    while i < argv.len() {
        let arg = argv[i].as_str();
        i += 1;
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (arg, None),
        };
        // The value of a flag that takes one: inline, or the next word.
        let value = |i: &mut usize| match &inline {
            Some(v) => Some(v.clone()),
            None => {
                let v = argv.get(*i).cloned();
                if v.is_some() {
                    *i += 1;
                }
                v
            }
        };
        match flag {
            "-p" | "--print" | "--strict-mcp-config" | "--no-session-persistence" | "--verbose"
                if inline.is_some() =>
            {
                return cannot(format!(
                    "{arg}: kureha does not read a value given to {flag}"
                ));
            }
            "--tools" | "--disallowedTools" | "--disallowed-tools" if tool_flags > 0 => {
                return cannot(format!(
                    "{flag} comes after another tool setting: kureha does not read how the \
                     settings combine"
                ));
            }
            "-p" | "--print" => print = true,
            "--strict-mcp-config" => strict_mcp = true,
            "--no-session-persistence" | "--verbose" => {}
            "--model"
            | "--output-format"
            | "--max-turns"
            | "--system-prompt"
            | "--append-system-prompt" => {
                if value(&mut i).is_none() {
                    return cannot(format!("{flag} has no value"));
                }
            }
            "--tools" => {
                tool_flags += 1;
                match value(&mut i) {
                    Some(v) => tools = Some(v),
                    None => return cannot("--tools has no value"),
                }
            }
            "--disallowedTools" | "--disallowed-tools" => {
                tool_flags += 1;
                if let Some(v) = &inline {
                    denied.extend(
                        v.split([',', ' '])
                            .filter(|s| !s.is_empty())
                            .map(String::from),
                    );
                }
                while inline.is_none() && i < argv.len() && !argv[i].starts_with('-') {
                    denied.extend(
                        argv[i]
                            .split([',', ' '])
                            .filter(|s| !s.is_empty())
                            .map(String::from),
                    );
                    i += 1;
                }
            }
            other => {
                return cannot(format!(
                    "kureha does not know the word {other} of the command"
                ));
            }
        }
    }
    if !print {
        return cannot("the command has no -p: kureha cannot tell how it takes the prompt");
    }
    let built_in_off = match tools.as_deref() {
        Some("") => Some("--tools \"\"".to_string()),
        Some(list) => {
            let names: Vec<&str> = list.split([',', ' ']).filter(|s| !s.is_empty()).collect();
            if let Some(on) = TOOLS.iter().find(|t| {
                names
                    .iter()
                    .any(|n| n == *t || n.starts_with(&format!("{t}(")))
            }) {
                return Verdict::On {
                    why: format!("--tools {list} names {on}"),
                };
            }
            return cannot(format!(
                "--tools {list} names tools kureha does not know to be harmless (only the empty \
                 list is read as off)"
            ));
        }
        None => {
            let missing: Vec<&str> = TOOLS
                .iter()
                .copied()
                .filter(|t| !denied.iter().any(|d| d == t))
                .collect();
            if missing.is_empty() {
                Some(format!("--disallowedTools {}", TOOLS.join(" ")))
            } else {
                return Verdict::On {
                    why: format!(
                        "{} is not turned off by --tools or --disallowedTools",
                        missing.join(", ")
                    ),
                };
            }
        }
    };
    if !strict_mcp {
        return cannot(
            "MCP servers from the child's own home folder can add tools; --strict-mcp-config is \
             not in the command",
        );
    }
    Verdict::Off {
        setting: format!("{} --strict-mcp-config", built_in_off.unwrap_or_default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(words: &[&str]) -> Verdict {
        classify(&words.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn equals_forms_and_paths_are_read() {
        assert!(matches!(
            v(&["/usr/bin/claude", "-p", "--tools=", "--strict-mcp-config"]),
            Verdict::Off { .. }
        ));
        assert!(matches!(
            v(&[
                "claude",
                "-p",
                "--disallowedTools=Bash,WebFetch,WebSearch",
                "--strict-mcp-config"
            ]),
            Verdict::Off { .. }
        ));
    }

    #[test]
    fn a_narrowed_deny_is_not_a_deny() {
        assert!(matches!(
            v(&[
                "claude",
                "-p",
                "--disallowedTools",
                "Bash(rm:*)",
                "WebFetch",
                "WebSearch",
                "--strict-mcp-config"
            ]),
            Verdict::On { .. }
        ));
    }

    #[test]
    fn a_value_on_a_bare_flag_is_not_read() {
        assert!(matches!(
            v(&["claude", "-p", "--tools", "", "--strict-mcp-config=false"]),
            Verdict::CannotTell { .. }
        ));
    }

    #[test]
    fn repeated_tool_settings_are_not_read() {
        for words in [
            ["--tools", "Bash", "--tools", ""],
            ["--tools", "", "--tools", "Bash"],
            ["--disallowedTools", "Bash", "--disallowedTools", "WebFetch"],
            ["--tools", "", "--disallowedTools", "Bash"],
        ] {
            let mut argv = vec!["claude", "-p", "--strict-mcp-config"];
            argv.extend(words);
            assert!(matches!(v(&argv), Verdict::CannotTell { .. }), "{words:?}");
        }
    }

    #[test]
    fn a_tools_list_naming_a_shell_is_on() {
        assert!(matches!(
            v(&[
                "claude",
                "-p",
                "--tools",
                "Read,Bash",
                "--strict-mcp-config"
            ]),
            Verdict::On { .. }
        ));
    }
}

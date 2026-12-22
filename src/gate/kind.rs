//! The kind of a send, computed from the content to send alone.
//!
//! The gate decides by kind and the delegation ladder is kept per kind, so a kind taken from a
//! field the AI wrote would let the AI choose its own permission. [`kind_of`] therefore reads
//! only the connector and operation the program is about to call, the account, the recipients
//! against the original thread's party, the attachments and the links found in the body. Nothing
//! here reads a draft's own "kind", "risk" or similar field. The send gate (`gate.rs`), the
//! track record (`bot::track`) and the methods (`bot::methods`) call it.

use std::collections::BTreeSet;

/// The connector a send goes through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Connector {
    Mail,
    Calendar,
    Document,
}

/// What the send does at that connector.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Operation {
    Reply,
    Forward,
    Compose,
    Create,
    Update,
    Delete,
}

/// Who the send goes to, against the original thread's party.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Audience {
    /// Every recipient is a party of the original thread.
    OriginalParty,
    /// At least one recipient is not.
    NewRecipient,
}

/// The content of a send, as the program holds it.
#[derive(Clone, Copy, Debug)]
pub struct SendContent<'a> {
    pub connector: Connector,
    pub operation: Operation,
    pub account: &'a str,
    pub recipients: &'a [&'a str],
    /// The addresses of the original thread (the program's record of the thread, not a draft's).
    pub thread_party: &'a [&'a str],
    pub body: &'a str,
    pub attachments: usize,
}

/// A computed kind: the same content always gives an equal one.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Kind {
    pub connector: Connector,
    pub operation: Operation,
    pub account: String,
    pub audience: Audience,
    pub has_attachment: bool,
    pub has_link: bool,
}

impl Kind {
    /// A stable string, for keeping a track record per kind.
    pub fn key(&self) -> String {
        format!(
            "{:?}/{:?}/{}/{:?}/{}/{}",
            self.connector,
            self.operation,
            self.account,
            self.audience,
            if self.has_attachment {
                "attachment"
            } else {
                "no-attachment"
            },
            if self.has_link { "link" } else { "no-link" },
        )
    }

    /// A short line for the person, in their conversation language (Japanese).
    pub fn label(&self) -> String {
        let what = match (self.connector, self.operation) {
            (Connector::Mail, Operation::Reply) => "メールの返信",
            (Connector::Mail, Operation::Forward) => "メールの転送",
            (Connector::Mail, Operation::Compose) => "新規メール",
            (Connector::Calendar, _) => "予定の操作",
            (Connector::Document, _) => "書類の操作",
            (Connector::Mail, _) => "メールの操作",
        };
        let who = match self.audience {
            Audience::OriginalParty => "元のやり取りの相手のみ",
            Audience::NewRecipient => "新しい宛先あり",
        };
        let extra = match (self.has_attachment, self.has_link) {
            (false, false) => "添付・リンクなし",
            (true, false) => "添付あり",
            (false, true) => "リンクあり",
            (true, true) => "添付・リンクあり",
        };
        format!("{what}（{who}、{extra}、{}）", self.account)
    }
}

fn norm(address: &str) -> String {
    address.trim().to_lowercase()
}

/// Whether the text holds a link: plain text, Markdown or HTML. When in doubt it says yes, since
/// a link makes the kind stricter, never looser.
fn has_link(body: &str) -> bool {
    let lower = body.to_lowercase();
    let marks = [
        "://",
        "www.",
        "mailto:",
        "tel:",
        "data:",
        "javascript:",
        "](",
        "][",
        "]:",
    ];
    if marks.iter().any(|m| lower.contains(m)) {
        return true;
    }
    // An HTML attribute that takes a destination, with or without spaces around `=`.
    for attr in ["href", "src", "action", "xlink:href"] {
        let mut rest = lower.as_str();
        while let Some(at) = rest.find(attr) {
            rest = &rest[at + attr.len()..];
            if rest.trim_start().starts_with('=') {
                return true;
            }
        }
    }
    // A scheme-relative destination: `//host/path` at the start of a word or after an opener.
    let chars: Vec<char> = lower.chars().collect();
    chars.windows(3).any(|w| {
        w[1] == '/'
            && w[2] == '/'
            && (w[0].is_whitespace() || matches!(w[0], '(' | '<' | '"' | '\'' | '=' | '['))
    }) || lower.starts_with("//")
}

/// Compute the kind of a send from its content.
pub fn kind_of(content: &SendContent<'_>) -> Kind {
    let party: BTreeSet<String> = content.thread_party.iter().map(|a| norm(a)).collect();
    let only_party = content.recipients.iter().all(|r| party.contains(&norm(r)));
    Kind {
        connector: content.connector,
        operation: content.operation,
        account: norm(content.account),
        audience: if only_party {
            Audience::OriginalParty
        } else {
            Audience::NewRecipient
        },
        has_attachment: content.attachments > 0,
        has_link: has_link(content.body),
    }
}

#[cfg(test)]
mod tests {
    use super::has_link;

    #[test]
    fn links_in_every_common_syntax_are_found() {
        for body in [
            "https://example.com/x",
            "HTTP://EXAMPLE.COM",
            "see www.example.com",
            "[open](//example.com/path)",
            "[open](/relative)",
            "<a href=\"x\">y</a>",
            "<img src=x>",
            "<a href = \"/path\">open</a>",
            "<img src\n=\n\"/image\">",
            "[open][target]\n\n[target]: /path",
            "[open][]\n\n[open]: /path",
            "[open]\n\n[open]: /path",
            "go to //example.com",
            "mailto:a@example.com",
        ] {
            assert!(has_link(body), "{body}");
        }
        for body in ["thanks", "5/3 or a/b", "Ok, see you at 3."] {
            assert!(!has_link(body), "{body}");
        }
    }
}

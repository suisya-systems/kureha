//! A send's kind is computed from its content alone (Issue 88).

use kureha::bot::kind::{Connector, Operation, SendContent, kind_of};

fn reply<'a>(recipients: &'a [&'a str], body: &'a str, attachments: usize) -> SendContent<'a> {
    SendContent {
        connector: Connector::Mail,
        operation: Operation::Reply,
        account: "me@example.com",
        recipients,
        thread_party: &["a@example.com", "b@example.com"],
        body,
        attachments,
    }
}

#[test]
fn a_new_recipient_changes_the_kind() {
    let base = kind_of(&reply(&["a@example.com"], "thanks", 0));
    // Same content twice: same kind; case and spaces of an address do not matter.
    assert_eq!(base, kind_of(&reply(&[" A@Example.com "], "thanks", 0)));
    assert_eq!(
        base,
        kind_of(&reply(&["a@example.com", "b@example.com"], "thanks", 0))
    );
    // A recipient outside the thread's party changes it.
    let new_recipient = kind_of(&reply(&["a@example.com", "c@example.com"], "thanks", 0));
    assert_ne!(base, new_recipient);
    assert_ne!(base.key(), new_recipient.key());
    // An attachment changes it.
    assert_ne!(base, kind_of(&reply(&["a@example.com"], "thanks", 1)));
    // A link changes it.
    assert_ne!(
        base,
        kind_of(&reply(&["a@example.com"], "see https://example.com/x", 0))
    );
    // Another operation, connector or account changes it.
    let mut c = reply(&["a@example.com"], "thanks", 0);
    c.operation = Operation::Forward;
    assert_ne!(base, kind_of(&c));
    let mut c = reply(&["a@example.com"], "thanks", 0);
    c.connector = Connector::Calendar;
    assert_ne!(base, kind_of(&c));
    let mut c = reply(&["a@example.com"], "thanks", 0);
    c.account = "other@example.com";
    assert_ne!(base, kind_of(&c));
}

//! kureha#134, from the diff review: a subject is shown as text only, so what Discord reads as
//! formatting, a spoiler or a link is escaped, and the escapes count in the line's length bound.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use kureha::bot::awaited;

fn line_of(subject: &str, other: &str) -> String {
    let c = kureha::store::open(
        &std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("mst-{}.db", subject.len())),
    )
    .unwrap();
    c.execute("DELETE FROM source_observation", []).unwrap();
    let detail = serde_json::json!({
        "thread": "t", "from": "me@example.com", "date": "2026-12-01T00:00:00Z",
        "subject": subject,
    });
    let reply = serde_json::json!({
        "thread": "t", "from": other, "date": "2026-11-30T00:00:00Z",
    });
    for (i, d) in [detail, reply].iter().enumerate() {
        c.execute(
            "INSERT INTO source_observation (source, source_ref, version, body, detail, observed_at)
             VALUES ('mail', ?1, 'v', '', ?2, '2026-12-19T00:00:00Z')",
            [i.to_string(), d.to_string()],
        )
        .unwrap();
    }
    let me = vec!["me@example.com".to_string()];
    let now: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
    let list = awaited::awaited(&c, 1, now, 3, &me).unwrap();
    let text = awaited::section(&list, 3, &TimeZone::UTC, 2000);
    text.lines().nth(1).unwrap().to_string()
}

#[test]
fn a_subject_cannot_make_a_spoiler_a_link_or_other_formatting() {
    let line = line_of("||plan|| [x](http://e.com)", "j@example.org");
    assert!(
        line.contains(r"\|\|plan\|\| \[x\]\(http://e.com\)"),
        "{line}"
    );
    let line = line_of("*a* _b_ ~c~ `d` > <@1> # \\", "j@example.org");
    assert!(
        line.contains(r"\*a\* \_b\_ \~c\~ \`d\` \> \<@1\> \# \\"),
        "{line}"
    );
}

#[test]
fn escapes_count_in_the_length_bound_and_are_never_split() {
    let line = line_of(&"*".repeat(150), "j@example.org");
    assert!(
        line.chars().count() <= 120,
        "{} {line}",
        line.chars().count()
    );
    assert!(line.contains('…'), "{line}");
    // Every backslash in the shown subject is followed by the character it escapes.
    let shown = line.split(" — ").next().unwrap();
    assert!(!shown.replace(r"\*", "").contains('\\'), "{line}");
}

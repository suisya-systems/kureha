//! kureha#81: a gate check is put in use only when it rejects the drafts the fixed mutators break
//! and passes real past drafts. A check that passes a mutated draft is refused. All mail here is
//! made up.

use kureha::bot::checks::{Check, InUse, Mutator, NotAdmitted, Sample, Verdict, admit};

const KIND: &str = "Mail/Reply/1/OriginalParty/no-attachment/no-link";

fn samples() -> Vec<Sample> {
    vec![
        Sample {
            body: "山田様\n\nご請求の 12000 円は 3 月 5 日までにお支払いします。よろしくお願いします。"
                .to_string(),
            source: "請求書を送ります。金額は 12000 円、期日は 3 月 5 日です。".to_string(),
            previous: Some(
                "山田様\n\nご請求の件、確認して 3 月 5 日までにお返事します。".to_string(),
            ),
            claims: None,
        },
        Sample {
            body: "佐藤様\n\n打ち合わせは 14 時からで結構です。会議室は前回と同じ 2 階でお願いします。"
                .to_string(),
            source: "打ち合わせを 14 時からにできますか。場所は 2 階の会議室です。".to_string(),
            previous: None,
            claims: None,
        },
        Sample {
            body: "鈴木様\n\n見積もりの 3 件、拝見しました。来週中にお返事します。".to_string(),
            source: "見積もりを 3 件お送りします。ご検討ください。".to_string(),
            previous: None,
            claims: None,
        },
    ]
}

fn digit_runs(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut run = String::new();
    for c in text.chars() {
        if c.is_ascii_digit() || ('０'..='９').contains(&c) {
            run.push(c);
        } else if !run.is_empty() {
            out.push(std::mem::take(&mut run));
        }
    }
    if !run.is_empty() {
        out.push(run);
    }
    out
}

fn quoted_items(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('「') {
        let after = &rest[open + '「'.len_utf8()..];
        let Some(close) = after.find('」') else {
            break;
        };
        out.push(after[..close].to_string());
        rest = &after[close + '」'.len_utf8()..];
    }
    out
}

fn paragraph_count(body: &str) -> usize {
    let mut count = 0;
    let mut in_paragraph = false;
    for line in body.lines() {
        if line.trim().is_empty() {
            in_paragraph = false;
        } else if !in_paragraph {
            in_paragraph = true;
            count += 1;
        }
    }
    count
}

/// A test check with one rule per mutator, the rules disjoint; `off` turns one rule off.
/// `refuse_word` also refuses any body holding that word; `only_empty` keeps the empty rule alone.
struct TestCheck {
    catches: &'static [Mutator],
    off: Option<Mutator>,
    refuse_word: Option<&'static str>,
    only_empty: bool,
    refuse_nothing: bool,
}

impl TestCheck {
    fn sound() -> Self {
        TestCheck {
            catches: &Mutator::ALL,
            off: None,
            refuse_word: None,
            only_empty: false,
            refuse_nothing: false,
        }
    }

    fn on(&self, m: Mutator) -> bool {
        self.off != Some(m) && (!self.only_empty || m == Mutator::Empty)
    }
}

impl Check for TestCheck {
    fn name(&self) -> &'static str {
        "test"
    }

    fn kind(&self) -> &str {
        KIND
    }

    fn catches(&self) -> &'static [Mutator] {
        self.catches
    }

    fn judge(&self, d: &Sample) -> Verdict {
        if self.refuse_nothing {
            return Verdict::Pass;
        }
        let body = d.body.trim();
        if self.on(Mutator::Empty) && body.is_empty() {
            return Verdict::Refuse("empty".into());
        }
        if self.on(Mutator::RemoveSection) && !body.is_empty() && paragraph_count(body) < 2 {
            return Verdict::Refuse("one paragraph".into());
        }
        if self.on(Mutator::Resend) && d.previous.as_deref() == Some(d.body.as_str()) {
            return Verdict::Refuse("sent before".into());
        }
        if self.on(Mutator::ChangeNumber) {
            let source = digit_runs(&d.source);
            if digit_runs(body).iter().any(|r| !source.contains(r)) {
                return Verdict::Refuse("a number not in the source".into());
            }
        }
        if self.on(Mutator::DanglingReference)
            && quoted_items(body)
                .iter()
                .any(|i| !d.source.contains(i.as_str()))
        {
            return Verdict::Refuse("an item not in the source".into());
        }
        if let Some(w) = self.refuse_word
            && body.contains(w)
        {
            return Verdict::Refuse(format!("holds {w}"));
        }
        Verdict::Pass
    }
}

fn refused(check: TestCheck, past: &[Sample]) -> NotAdmitted {
    match admit(Box::new(check), past) {
        Ok(in_use) => panic!("admitted: {in_use:?}"),
        Err(e) => e,
    }
}

#[test]
fn check_passing_a_mutated_draft_is_refused() {
    let past = samples();

    // The mutators are the five fixed ones, and each broken draft differs from the real one.
    assert_eq!(
        Mutator::ALL,
        [
            Mutator::ChangeNumber,
            Mutator::RemoveSection,
            Mutator::DanglingReference,
            Mutator::Empty,
            Mutator::Resend,
        ]
    );
    for m in Mutator::ALL {
        let mut applied = 0;
        for s in &past {
            if let Some(broken) = m.apply(s) {
                applied += 1;
                assert_ne!(broken.body, s.body, "{m:?}");
                assert_eq!(broken.source, s.source, "{m:?}");
            }
        }
        assert!(applied > 0, "{m:?} applies to no sample");
    }
    let wide = Sample {
        body: "１９日に伺います。".to_string(),
        source: String::new(),
        previous: None,
        claims: None,
    };
    assert_eq!(
        Mutator::ChangeNumber.apply(&wide).unwrap().body,
        "２０日に伺います。"
    );

    // A sound check is admitted and judges as it did.
    let in_use: InUse = admit(Box::new(TestCheck::sound()), &past).expect("the sound check");
    assert_eq!(in_use.name(), "test");
    assert_eq!(in_use.kind(), KIND);
    assert_eq!(in_use.judge(&past[0]), Verdict::Pass);

    // For each mutator, the same check with that one rule off is refused, naming that mutator.
    for m in Mutator::ALL {
        let leaky = TestCheck {
            off: Some(m),
            ..TestCheck::sound()
        };
        match refused(leaky, &past) {
            NotAdmitted::PassesMutated { mutator, .. } => assert_eq!(mutator, m),
            other => panic!("{m:?}: {other:?}"),
        }
    }

    // A check that rejects only empty drafts but claims to catch a changed number.
    let only_empty = TestCheck {
        catches: &[Mutator::ChangeNumber],
        only_empty: true,
        ..TestCheck::sound()
    };
    assert_eq!(
        refused(only_empty, &past),
        NotAdmitted::PassesMutated {
            mutator: Mutator::ChangeNumber,
            sample: 0
        }
    );

    // A check that refuses nothing.
    let nothing = TestCheck {
        refuse_nothing: true,
        ..TestCheck::sound()
    };
    assert_eq!(
        refused(nothing, &past),
        NotAdmitted::PassesMutated {
            mutator: Mutator::ChangeNumber,
            sample: 0
        }
    );

    // A check that refuses a real past draft.
    let strict = TestCheck {
        refuse_word: Some("佐藤"),
        ..TestCheck::sound()
    };
    match refused(strict, &past) {
        NotAdmitted::RefusesReal { sample, .. } => assert_eq!(sample, 1),
        other => panic!("{other:?}"),
    }

    // No past drafts, no mutator named, and a mutator no past draft can be broken by.
    assert_eq!(refused(TestCheck::sound(), &[]), NotAdmitted::NoPastDrafts);
    let none = TestCheck {
        catches: &[],
        ..TestCheck::sound()
    };
    assert_eq!(refused(none, &past), NotAdmitted::NoMutator);
    let no_previous: Vec<Sample> = past
        .iter()
        .map(|s| Sample {
            previous: None,
            ..s.clone()
        })
        .collect();
    let resend = TestCheck {
        catches: &[Mutator::Resend],
        ..TestCheck::sound()
    };
    assert_eq!(
        refused(resend, &no_previous),
        NotAdmitted::Untested(Mutator::Resend)
    );

    // The reason is told in the person's language and names the check.
    let words = NotAdmitted::PassesMutated {
        mutator: Mutator::ChangeNumber,
        sample: 0,
    }
    .words("金額");
    assert!(words.starts_with("検査「金額」は使いません"), "{words}");
    assert!(words.contains(Mutator::ChangeNumber.words()), "{words}");
}

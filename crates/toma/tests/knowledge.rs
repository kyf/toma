use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use toma::*;
use toma_mock::Scripted;

const PURPOSE: &str = "study";
fn scope() -> Scope {
    Scope::new("private-academy", "private-student", "private-session").unwrap()
}
fn citation(id: &str) -> Citation {
    Citation {
        source: "lesson".into(),
        version: "v1".into(),
        fragment: id.into(),
    }
}
fn allow() -> KnowledgeBase {
    KnowledgeBase::new(|_, _, _| true)
}

#[test]
fn filter_by_exact_binding_then_authorize_before_ranking_or_budgeting() -> Result<()> {
    let s = scope();
    let checked = Arc::new(AtomicUsize::new(0));
    let count = checked.clone();
    let mut kb = KnowledgeBase::new(move |who, purpose, c| {
        assert_eq!(who, &scope());
        assert_eq!(purpose, PURPOSE);
        assert_ne!(c.fragment, "outside");
        count.fetch_add(1, Ordering::SeqCst);
        c.fragment != "locked"
    });
    let mut others = vec![s.clone(), s.clone(), s.clone()];
    others[0].tenant = "other".into();
    others[1].subject = "other".into();
    others[2].session = "other".into();
    for other in &others {
        kb.insert(other, PURPOSE, citation("outside"), "ice water gas")?;
    }
    kb.insert(&s, "instructor", citation("outside"), "ice water gas")?;
    kb.insert(&s, PURPOSE, citation("locked"), "ice water gas")?;
    kb.insert(&s, PURPOSE, citation("public"), "ice")?;
    kb.insert(&s, PURPOSE, citation("unmatched"), "rocks")?;
    let result = kb.search(&s, PURPOSE, "ice water gas", 1, 20)?;
    assert_eq!(checked.load(Ordering::SeqCst), 3);
    for other in &others {
        assert!(matches!(result.read(other, PURPOSE), Err(Error::Denied)));
        assert!(matches!(
            result.verify(other, PURPOSE, &[citation("public")]),
            Err(Error::Denied)
        ));
    }
    assert!(matches!(result.read(&s, "instructor"), Err(Error::Denied)));
    assert_eq!(checked.load(Ordering::SeqCst), 3);
    let rows = result.read(&s, PURPOSE)?;
    assert_eq!(
        serde_json::to_value(rows).unwrap(),
        json!([{"citation":citation("public"),"text":"ice"}])
    );
    Ok(())
}

#[test]
fn immutable_text_and_distinct_versions_are_resolved_from_the_original_search() -> Result<()> {
    let mut kb = allow();
    let s = scope();
    let old = citation("water");
    let updated = Citation {
        version: "v2".into(),
        ..old.clone()
    };
    kb.insert(&s, PURPOSE, old.clone(), "vapor")?;
    kb.insert(&s, PURPOSE, old.clone(), "vapor")?;
    assert_eq!(
        kb.insert(&s, PURPOSE, old.clone(), "ice"),
        Err(Error::Conflict)
    );
    let result = kb.search(&s, PURPOSE, "vapor", 4, 64)?;
    kb.insert(&s, PURPOSE, updated.clone(), "vapor or ice")?;
    let latest = kb.search(&s, PURPOSE, "ice", 4, 64)?;
    assert_eq!(result.read(&s, PURPOSE)?.len(), 1);
    assert_eq!(
        result.verify(&s, PURPOSE, std::slice::from_ref(&old))?[0].text,
        "vapor"
    );
    assert_eq!(
        latest.verify(&s, PURPOSE, std::slice::from_ref(&updated))?[0].text,
        "vapor or ice"
    );
    assert!(matches!(
        result.verify(&s, PURPOSE, &[updated]),
        Err(Error::InvalidOutput)
    ));
    assert!(matches!(
        latest.verify(&s, PURPOSE, &[old]),
        Err(Error::InvalidOutput)
    ));
    Ok(())
}

#[test]
fn distinct_terms_and_citation_tiebreak_give_stable_bounded_utf8_results() -> Result<()> {
    let s = scope();
    for order in [["b", "a", "c"], ["a", "c", "b"]] {
        let mut kb = allow();
        for id in order {
            let text = if id == "c" { "Ice 水" } else { "水" };
            kb.insert(&s, PURPOSE, citation(id), text)?;
        }
        let result = kb.search(&s, PURPOSE, "水 水 ICE ice", 3, 32)?;
        let hits = result.read(&s, PURPOSE)?;
        assert_eq!(
            hits.iter()
                .map(|p| p.citation.fragment.as_str())
                .collect::<Vec<_>>(),
            ["c", "a", "b"]
        );
        let narrow = kb.search(&s, PURPOSE, "水 ice", 3, 6)?;
        let hits = narrow.read(&s, PURPOSE)?;
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].citation.fragment, "a");
        assert_eq!(hits[1].citation.fragment, "b");
        assert!(
            kb.search(&s, PURPOSE, "水", 1, 2)?
                .read(&s, PURPOSE)?
                .is_empty()
        );
        assert!(matches!(
            narrow.verify(&s, PURPOSE, &[citation("c")]),
            Err(Error::InvalidOutput)
        ));
    }
    Ok(())
}

#[test]
fn invalid_identifiers_empty_queries_and_unbounded_requests_are_rejected() -> Result<()> {
    let s = scope();
    let mut kb = allow();
    for id in ["", " ", "bad\nkey", &"x".repeat(257)] {
        assert_eq!(
            kb.insert(&s, PURPOSE, citation(id), "valid"),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            kb.insert(&s, id, citation("ok"), "valid"),
            Err(Error::InvalidInput)
        );
        let mut malformed = s.clone();
        malformed.subject = id.into();
        assert!(matches!(
            kb.search(&malformed, PURPOSE, "x", 1, 3),
            Err(Error::InvalidInput)
        ));
    }
    for text in ["", "   ", &"x".repeat(8193)] {
        assert_eq!(
            kb.insert(&s, PURPOSE, citation("ok"), text),
            Err(Error::InvalidInput)
        );
    }
    for (q, n, bytes) in [
        ("x", 0, 1),
        ("x", 33, 1),
        ("x", 1, 0),
        ("x", 1, 65537),
        ("  ", 1, 1),
        ("a b c d e f g h i j k l m n o p q", 1, 1),
        (&"x".repeat(513), 1, 1),
    ] {
        assert!(matches!(
            kb.search(&s, PURPOSE, q, n, bytes),
            Err(Error::InvalidInput)
        ));
    }
    kb.insert(&s, PURPOSE, citation("ok"), &"x".repeat(8192))?;
    assert_eq!(
        kb.search(&s, PURPOSE, "x", 32, 65536)?
            .read(&s, PURPOSE)?
            .len(),
        1
    );
    Ok(())
}

#[test]
fn revoking_even_an_uncited_candidate_invalidates_the_original_evidence() -> Result<()> {
    let allowed = Arc::new(AtomicBool::new(true));
    let permission = allowed.clone();
    let mut kb = KnowledgeBase::new(move |_, _, c| {
        c.fragment == "public" || permission.load(Ordering::SeqCst)
    });
    let s = scope();
    kb.insert(&s, PURPOSE, citation("public"), "water")?;
    kb.insert(&s, PURPOSE, citation("limited"), "water cycle")?;
    let result = kb.search(&s, PURPOSE, "water", 3, 32)?;
    assert_eq!(result.read(&s, PURPOSE)?.len(), 2);
    allowed.store(false, Ordering::SeqCst);
    assert!(matches!(result.read(&s, PURPOSE), Err(Error::Denied)));
    assert!(matches!(
        result.verify(&s, PURPOSE, &[citation("public")]),
        Err(Error::Denied)
    ));
    let fresh = kb.search(&s, PURPOSE, "water", 3, 32)?;
    assert_eq!(fresh.read(&s, PURPOSE)?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn runtime_output_contract_rejects_forged_duplicate_or_unselected_evidence() -> Result<()> {
    let s = scope();
    let mut kb = allow();
    for fragment in ["a", "b", "c"] {
        kb.insert(
            &s,
            PURPOSE,
            citation(fragment),
            &format!("water-{fragment}"),
        )?;
    }
    let results = Arc::new(kb.search(&s, PURPOSE, "water", 2, 32)?);
    let agent = Agent::builder("teacher").output("evidence").build()?;
    let a = citation("a");
    let b = citation("b");
    let mut injected = json!(a);
    injected["text"] = json!("invented");
    for (proposed, valid) in [
        (json!([]), false),
        (json!([a, a]), false),
        (json!([a, citation("c")]), false),
        (
            json!([Citation {
                source: "other".into(),
                ..a.clone()
            }]),
            false,
        ),
        (
            json!([Citation {
                version: "v2".into(),
                ..a.clone()
            }]),
            false,
        ),
        (json!([injected]), false),
        (json!([b, a]), true),
    ] {
        let bound = results.clone();
        let rt = Runtime::new(Scripted(vec![Reply::Final(proposed.clone())]))
            .output::<Vec<Citation>, _>("evidence", move |who, refs| {
                bound.verify(who, PURPOSE, refs).is_ok()
            })?;
        let report = rt.run(&agent, &s, "water").await;
        if valid {
            assert_eq!(report.output, Ok(proposed));
            let refs = results.verify(&s, PURPOSE, &[b.clone(), a.clone()])?;
            assert_eq!(refs[0].text, "water-b");
            assert_eq!(refs[1].text, "water-a");
        } else {
            assert_eq!(report.output, Err(Error::InvalidOutput));
        }
    }
    Ok(())
}

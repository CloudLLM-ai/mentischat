//! `docs/INVARIANTS.md` names the promises an agent relies on and the test
//! that guards each. This fails when a named test does not exist, when a
//! promise has no guard, or when the promises are not numbered from 1, so a
//! guard cannot be renamed or deleted without the document saying so.
//!
//! A guard names a top-level Rust or Tokio test, or a cell in a `cells!` table
//! (the journeys in `tests/journeys.rs` are generated that way).

use std::path::{Path, PathBuf};

const DOC: &str = "docs/INVARIANTS.md";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// One promise in the document: its number, its sentence, its guards.
#[derive(Debug, PartialEq, Eq)]
struct Promise {
    number: usize,
    text: String,
    guards: Vec<Guard>,
}

/// A guard: the file under `tests/` and the test's name.
#[derive(Debug, PartialEq, Eq)]
struct Guard {
    file: String,
    name: String,
}

/// The promises of a document: a `## N. sentence` heading and the guards
/// written under it up to the next heading.
fn promises(doc: &str) -> Vec<Promise> {
    let mut found: Vec<Promise> = Vec::new();
    for line in doc.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            let numbered = heading
                .split_once(". ")
                .and_then(|(n, text)| n.parse::<usize>().ok().map(|n| (n, text.to_string())));
            if let Some((number, text)) = numbered {
                found.push(Promise {
                    number,
                    text,
                    guards: Vec::new(),
                });
            }
        } else if let Some(current) = found.last_mut() {
            current.guards.extend(guards_in(line));
        }
    }
    found
}

/// Every `tests/FILE.rs::NAME` written in backticks on `line`.
fn guards_in(line: &str) -> Vec<Guard> {
    line.split('`')
        .skip(1)
        .step_by(2)
        .filter_map(|code| {
            let rest = code.strip_prefix("tests/")?;
            let (file, name) = rest.split_once("::")?;
            file.ends_with(".rs").then(|| Guard {
                file: file.to_string(),
                name: name.to_string(),
            })
        })
        .collect()
}

/// Parse the same grammar as the journey matrix. Parsing Rust items prevents
/// comments, strings or an ordinary helper from silently replacing a test.
fn cells(input: syn::parse::ParseStream<'_>) -> syn::Result<Vec<syn::Ident>> {
    input.parse::<syn::Ident>()?;
    let rows;
    syn::braced!(rows in input);
    let mut names = Vec::new();
    while !rows.is_empty() {
        names.push(rows.parse()?);
        rows.parse::<syn::Token![=>]>()?;
        rows.parse::<syn::Ident>()?;
        if !rows.is_empty() {
            rows.parse::<syn::Token![,]>()?;
        }
    }
    Ok(names)
}

fn defines(source: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let file = syn::parse_file(source).expect("valid Rust test source");
    file.items.iter().any(|item| match item {
        syn::Item::Fn(f) if f.sig.ident == name => {
            f.attrs.iter().any(|attr| {
                let path = attr.path();
                path.is_ident("test")
                    || (path.segments.len() == 2
                        && path.segments[0].ident == "tokio"
                        && path.segments[1].ident == "test")
            }) && !f.attrs.iter().any(|attr| attr.path().is_ident("ignore"))
        }
        syn::Item::Macro(m) if m.mac.path.is_ident("cells") => m
            .mac
            .parse_body_with(cells)
            .expect("journey matrix")
            .iter()
            .any(|ident| ident == name),
        _ => false,
    })
}

/// What is wrong with `doc`, one line each, judged against the test files
/// under `tests_dir`.
fn problems(doc: &str, tests_dir: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    let promises = promises(doc);
    if promises.is_empty() {
        problems.push("the document lists no promises".to_string());
    }
    for (index, promise) in promises.iter().enumerate() {
        if promise.number != index + 1 {
            problems.push(format!(
                "promise {} is numbered {}: the promises run 1, 2, 3 in order",
                index + 1,
                promise.number
            ));
        }
        if promise.guards.is_empty() {
            problems.push(format!("promise {} has no guarding test", promise.number));
        }
        for guard in &promise.guards {
            match std::fs::read_to_string(tests_dir.join(&guard.file)) {
                Err(_) => problems.push(format!(
                    "promise {}: tests/{} does not exist (guard {})",
                    promise.number, guard.file, guard.name
                )),
                Ok(source) if !defines(&source, &guard.name) => problems.push(format!(
                    "promise {}: tests/{} has no test {}",
                    promise.number, guard.file, guard.name
                )),
                Ok(_) => {}
            }
        }
    }
    problems
}

/// The document is judged against the real tests: every promise has a guard
/// and every guard exists.
#[test]
fn every_promise_names_tests_that_exist() {
    let doc = std::fs::read_to_string(root().join(DOC)).expect("docs/INVARIANTS.md");
    let problems = problems(&doc, &root().join("tests"));
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The seven promises of the first version are all there, so a promise cannot
/// be dropped by deleting its section.
#[test]
fn the_seven_promises_are_listed() {
    let doc = std::fs::read_to_string(root().join(DOC)).expect("docs/INVARIANTS.md");
    let found = promises(&doc);
    assert!(
        found.len() >= 7,
        "{} promises listed, at least 7 expected",
        found.len()
    );
    assert!(found.iter().all(|p| !p.text.is_empty()));
}

/// The check itself: a missing test, a missing file, a promise with no guard
/// and a gap in the numbering are each reported.
#[test]
fn a_missing_guard_is_reported() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("sample.rs"),
        "#[test]\nfn it_exists() {}\ncells!(journey {\n    a_cell => Rest,\n});\n",
    )
    .expect("write");
    let doc = "\
## 1. A promise with a real guard.
- `tests/sample.rs::it_exists`
- `tests/sample.rs::a_cell`
## 2. A promise whose test was renamed.
- `tests/sample.rs::it_was_renamed`
## 4. A promise numbered out of order, with a missing file.
- `tests/gone.rs::anything`
## 5. A promise with no guard.
";
    let problems = problems(doc, dir.path());
    assert_eq!(problems.len(), 5, "{problems:#?}");
    assert!(problems[0].contains("has no test it_was_renamed"));
    assert!(problems[1].contains("is numbered 4"));
    assert!(problems[2].contains("tests/gone.rs does not exist"));
    assert!(problems[3].contains("is numbered 5"));
    assert!(problems[4].contains("promise 5 has no guarding test"));
}

/// A name inside a longer name is not the test.
#[test]
fn a_name_must_be_a_whole_word() {
    assert!(defines("#[test] fn the_test() {}", "the_test"));
    assert!(!defines("#[test] fn the_test_two() {}", "the_test"));
    assert!(!defines("#[test] fn other_the_test() {}", "the_test"));
    assert!(!defines("// the_test is mentioned here", "the_test"));
    assert!(defines("cells!(wake { the_test => Stream, });", "the_test"));
}

#[test]
fn comments_helpers_and_ignored_tests_cannot_guard_a_promise() {
    let source = r#"
        // #[test] fn removed() {}
        fn helper() {}
        #[test] #[ignore] fn skipped() {}
        fn example() { let _ = "fn mentioned()"; }
        cells!(wake { actual => Rest, });
    "#;
    for name in ["removed", "helper", "skipped", "mentioned", ""] {
        assert!(!defines(source, name), "{name:?} is not a runnable test");
    }
    assert!(defines(source, "actual"));
}

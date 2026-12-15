//! The dashboard page must escape the daemon-supplied `wake` value before it
//! reaches `innerHTML`, so a hostile or compromised daemon cannot inject markup.

/// `wakeLabel` returns `esc(p.wake)`, never the raw interpolated value.
#[test]
fn test_wake_label_escapes_the_wake_value() {
    let page = include_str!("../src/dashboard_static/index.html");
    let body = page
        .split("function wakeLabel(p) {")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("wakeLabel is present");
    assert!(body.contains("esc(p.wake)"), "wake must be escaped: {body}");
    assert!(
        !body.contains("${p.wake}"),
        "raw wake interpolation: {body}"
    );
}

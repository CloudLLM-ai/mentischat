//! The documented ways to start a remote listener must start one.
//!
//! From 0.7.9 the daemon refuses to start a remote listener without
//! `MENTISCHAT_PUBLIC_HOST` (see `config::PUBLIC_HOST_REQUIRED`). An example
//! that sets `MENTISCHAT_REMOTE_ADDR` without it fails when copied as written,
//! so every such example in the README and the systemd settings file names it
//! too.

/// The README's fenced code blocks that set `MENTISCHAT_REMOTE_ADDR=`.
fn readme_blocks_with_remote_addr(readme: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Option<String> = None;
    for line in readme.lines() {
        if line.trim_start().starts_with("```") {
            match current.take() {
                Some(block) => blocks.push(block),
                None => current = Some(String::new()),
            }
        } else if let Some(block) = current.as_mut() {
            block.push_str(line);
            block.push('\n');
        }
    }
    blocks
        .into_iter()
        .filter(|b| b.contains("MENTISCHAT_REMOTE_ADDR="))
        .collect()
}

#[test]
fn test_readme_remote_listener_examples_set_the_public_host() {
    let readme = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/README.md"))
        .expect("README.md");
    let blocks = readme_blocks_with_remote_addr(&readme);
    assert!(
        !blocks.is_empty(),
        "the README shows how to start a remote listener"
    );
    for block in blocks {
        assert!(
            block.contains("MENTISCHAT_PUBLIC_HOST="),
            "this README example starts a remote listener without MENTISCHAT_PUBLIC_HOST, \
             which the daemon refuses:\n{block}"
        );
    }
}

#[test]
fn test_systemd_settings_example_sets_the_public_host() {
    let example = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/systemd/mentischat.env.example"
    ))
    .expect("systemd/mentischat.env.example");
    let set = |name: &str| {
        example
            .lines()
            .any(|l| l.trim_start().starts_with(&format!("{name}=")))
    };
    assert!(
        set("MENTISCHAT_REMOTE_ADDR"),
        "the example serves remote agents"
    );
    assert!(
        set("MENTISCHAT_PUBLIC_HOST"),
        "systemd/mentischat.env.example turns on the remote listener without \
         MENTISCHAT_PUBLIC_HOST, which the daemon refuses"
    );
}

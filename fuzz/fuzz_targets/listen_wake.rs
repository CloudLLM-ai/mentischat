//! The listener's two inputs it did not produce: the text of a `/notify`
//! frame and the keys of pulled messages. `parse_wake` reads any text without
//! panicking, and whatever it accepts survives being rendered the way the
//! daemon renders a frame (`mail_frame`) and read again. The `DedupWindow`
//! agrees with a plain reference over any sequence of keys and never holds
//! more than its capacity. `message_key` is total over any JSON.
#![no_main]

use std::collections::VecDeque;

use libfuzzer_sys::fuzz_target;
use mentischat::bus::MailDigest;
use mentischat::client::listen::{message_key, parse_wake, DedupWindow};
use mentischat::notify::mail_frame;
use serde_json::Value;

fuzz_target!(|data: &[u8]| {
    let Some((&cap, rest)) = data.split_first() else {
        return;
    };
    let Ok(text) = std::str::from_utf8(rest) else {
        return;
    };

    if let Some(wake) = parse_wake(text) {
        // Only counts representable on this daemon can be rendered.
        if let Ok(unread) = usize::try_from(wake.unread) {
            let digest = MailDigest {
                unread,
                from: wake.from.clone(),
                rooms: wake.rooms.clone(),
                newest: wake.newest,
            };
            assert_eq!(parse_wake(&mail_frame(&digest)), Some(wake));
        }
    }

    if let Ok(value) = serde_json::from_str::<Value>(text) {
        let _ = message_key(&value);
    }

    let capacity = usize::from(cap % 8) + 1;
    let mut window = DedupWindow::new(capacity);
    let mut model: VecDeque<&str> = VecDeque::new();
    for key in text.lines() {
        let expect_fresh = !model.contains(&key);
        assert_eq!(window.fresh(key), expect_fresh, "key {key:?}");
        if expect_fresh {
            if model.len() == capacity {
                model.pop_front();
            }
            model.push_back(key);
        }
        assert!(window.len() <= capacity);
        assert_eq!(window.len(), model.len());
    }
});

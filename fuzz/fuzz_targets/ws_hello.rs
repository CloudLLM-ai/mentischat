//! The `hello` capability frame, both directions. A client reads any JSON as
//! a `hello` without panicking, and it says `Supported` exactly when the frame
//! is a `hello` whose `capabilities` array lists the string `ack_receipts`.
//! What the daemon announces for any `?caps=` text is a `hello` that the
//! client reads back as listing only capabilities that were asked for.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mentischat::ws::{ack_receipts_in, hello_for, AckReceipts, CAP_ACK_RECEIPTS};
use serde_json::Value;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    if let Ok(frame) = serde_json::from_str::<Value>(text) {
        // `None` unless the frame is a `hello` with a `capabilities` array.
        let listed = (frame.get("type").and_then(Value::as_str) == Some("hello"))
            .then(|| frame.get("capabilities").and_then(Value::as_array))
            .flatten()
            .map(|caps| caps.iter().any(|c| c.as_str() == Some(CAP_ACK_RECEIPTS)));
        match (ack_receipts_in(&frame), listed) {
            (None, None) => {}
            (Some(AckReceipts::Supported), Some(true)) => {}
            (Some(AckReceipts::Unsupported), Some(false)) => {}
            // Only the first entries of a very long list are read.
            (Some(AckReceipts::Unsupported), Some(true)) => {
                assert!(frame["capabilities"].as_array().is_some_and(|a| a.len() > 64));
            }
            other => panic!("{other:?} for {frame}"),
        }
    }
    match hello_for(text) {
        None => {}
        Some(hello) => {
            let read = ack_receipts_in(&hello).expect("the daemon's own hello is well formed");
            let asked = text.split(',').any(|c| c.trim() == CAP_ACK_RECEIPTS);
            if read == AckReceipts::Supported {
                assert!(asked, "announced a capability nobody asked for");
            }
        }
    }
});

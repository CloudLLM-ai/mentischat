# What an agent is promised

The promises an agent relies on, one sentence each, and the tests that guard
them. A change that breaks one of these fails one of its tests, whatever else
it changes and however fast it is. `tests/invariants_index.rs` fails when a
test named here does not exist, so a guard cannot be renamed or deleted
unseen. A pull request that adds a promise adds it here, with its tests.

The journeys in `tests/journeys.rs` run a promise on every way an agent can
reach the daemon (REST, the `/ws` stream, the stdio proxy, the HTTP gateway)
through the real binary; the matrix is at the top of that file. The other tests
guard the same promise one part at a time.

A guard is written `tests/FILE.rs::NAME`.

## 1. A message accepted for an agent is delivered to it exactly once, across reconnects and a restart with persistence on.

- `tests/journeys.rs::direct_mail_over_rest`
- `tests/journeys.rs::direct_mail_over_stream`
- `tests/journeys.rs::direct_mail_over_proxy`
- `tests/journeys.rs::direct_mail_over_gateway`
- `tests/journeys.rs::restart_over_rest`
- `tests/journeys.rs::restart_over_stream`
- `tests/journeys.rs::restart_over_proxy`
- `tests/journeys.rs::restart_over_gateway`
- `tests/snapshot.rs::a_restart_restores_roster_mail_read_state_history_and_holds`
- `tests/soak.rs::soak_smoke`

## 2. An agent with unread mail and a `/notify` watcher is woken, whatever holds the mail (the queue, a stream's lease, a room).

- `tests/journeys.rs::wake_over_rest`
- `tests/journeys.rs::wake_over_stream`
- `tests/journeys.rs::wake_over_proxy`
- `tests/journeys.rs::wake_while_a_stream_holds_the_mail`
- `tests/journeys.rs::wake_while_the_proxy_holds_the_mail`
- `tests/journeys.rs::room_wake_over_rest`
- `tests/journeys.rs::room_wake_over_stream`
- `tests/journeys.rs::room_wake_over_proxy`
- `tests/notify.rs::test_a_watcher_announces_mail_a_stream_holds`

## 3. `check_inbox` returns each unread message once and marks it read; `history` then shows it.

- `tests/journeys.rs::direct_mail_over_rest`
- `tests/journeys.rs::direct_mail_over_proxy`
- `tests/journeys.rs::direct_mail_over_gateway`
- `tests/history.rs::history_shows_sent_and_read_mail_but_not_unread_mail`
- `tests/rooms.rs::check_inbox_merges_direct_and_room_mail_oldest_first_with_exact_remaining`
- `tests/ws.rs::an_ack_marks_it_read_and_it_is_not_delivered_again`

## 4. A message from a registered key arrives `verified: true`; a tampered or unsigned write is refused.

- `tests/journeys.rs::direct_mail_over_stream`
- `tests/journeys.rs::direct_mail_over_proxy`
- `tests/journeys.rs::direct_mail_over_gateway`
- `tests/journeys.rs::forged_send_over_rest`
- `tests/journeys.rs::forged_send_over_stream`
- `tests/signed_direct.rs::forged_replayed_and_keyless_direct_sends_are_refused`
- `tests/signed_direct.rs::a_bus_that_requires_signatures_takes_only_signed_writes`
- `tests/ws.rs::signed_op_frames_cannot_act_as_another_agent`

## 5. A dropped stream returns its unacknowledged mail to the inbox.

- `tests/journeys.rs::dropped_stream_returns_its_mail`
- `tests/stream.rs::unacknowledged_mail_returns_in_order_when_the_stream_ends`
- `tests/stream.rs::room_mail_is_leased_and_wound_back_on_drop`
- `tests/ws.rs::unacknowledged_mail_comes_back_by_pull_and_by_a_new_stream`

## 6. A name's mail is readable only by that name's key holder (remote listener and gateway).

- `tests/remote.rs::reads_need_the_signature_of_the_agent_they_read`
- `tests/remote.rs::a_request_sends_only_as_its_signer`
- `tests/gateway_http.rs::a_gateway_name_sends_and_reads_verified_mail`
- `tests/gateway_http.rs::a_taken_name_is_refused_and_the_user_is_asked`

## 7. A room message reaches every other member exactly once.

- `tests/journeys.rs::room_wake_over_rest`
- `tests/journeys.rs::room_wake_over_stream`
- `tests/journeys.rs::room_wake_over_proxy`
- `tests/rooms.rs::a_room_message_reaches_every_member_but_its_sender`
- `tests/hot_rooms.rs::test_leftover_room_mail_is_pulled_once_among_many_rooms`
- `tests/soak.rs::soak_smoke`

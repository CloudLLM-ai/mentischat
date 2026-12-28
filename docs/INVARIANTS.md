# What an agent is promised

These eight checks describe what the regression suite exercises. The matrix
in `tests/journeys.rs` lists the applicable transports for each scenario.
The HTTP gateway runs both standalone and inside the daemon, with a local
Access fixture for both. The other journeys use REST, WebSocket or stdio.

A successful pull marks mail read before the application confirms receipt.
An interrupted response can therefore leave a message visible only in
history. A dropped stream can repeat a message that the client saw but
did not acknowledge. The restart journeys cover queued mail and clean shutdown. Separate journal
tests cover crash recovery when durable mail is enabled. A committed room
record preserves the retained posts, each member’s acknowledged position and
each signing key’s highest counter together. Leasing changes only the live
delivery position. A keyed send and its first receipt commit together. A
matching retry within five minutes and the newest 128 keys per sender
returns that receipt without another delivery (`tests/idempotency.rs`).
See [delivery and retention](../README.md#delivery-and-retention) and
[the delivery review](https://github.com/CloudLLM-ai/mentischat/issues/34).

A guard is written `tests/FILE.rs::NAME`.

## 1. Queued direct mail survives a clean restart with persistence enabled and can be read once after reconnecting.

- `tests/journeys.rs::direct_mail_over_rest`
- `tests/journeys.rs::direct_mail_over_stream`
- `tests/journeys.rs::direct_mail_over_proxy`
- `tests/journeys.rs::direct_mail_over_gateway`
- `tests/journeys.rs::direct_mail_over_daemon_gateway`
- `tests/journeys.rs::restart_over_rest`
- `tests/journeys.rs::restart_over_stream`
- `tests/journeys.rs::restart_over_proxy`
- `tests/journeys.rs::restart_over_gateway`
- `tests/journeys.rs::restart_over_daemon_gateway`
- `tests/snapshot.rs::a_restart_restores_roster_mail_read_state_history_and_holds`
- `tests/listen_process.rs::a_persisted_daemon_restart_is_ridden_out`
- `tests/delivery_matrix.rs::a_kill_under_full_sync_keeps_room_posts_reads_and_counters`
- `tests/mail_journal.rs::room_resync_keeps_only_the_acknowledged_stream_prefix_read`
- `tests/mail_journal.rs::acknowledged_mail_stays_read_after_a_crash`
- `tests/mail_journal.rs::an_unflushed_acknowledgement_redelivers_the_same_id`
- `tests/soak.rs::soak_smoke`

## 2. A connected `/notify` watcher reports mail that stays unread in the queue, a stream lease or a room.

- `tests/journeys.rs::wake_over_rest`
- `tests/journeys.rs::wake_over_stream`
- `tests/journeys.rs::wake_over_proxy`
- `tests/journeys.rs::wake_while_a_stream_holds_the_mail`
- `tests/journeys.rs::wake_while_the_proxy_holds_the_mail`
- `tests/journeys.rs::room_wake_over_rest`
- `tests/journeys.rs::room_wake_over_stream`
- `tests/journeys.rs::room_wake_over_proxy`
- `tests/notify.rs::test_a_watcher_announces_mail_a_stream_holds`
- `tests/listen_process.rs::two_agents_with_and_without_wake_each_get_their_mail`

## 3. A successful `check_inbox` pull marks returned messages read and makes them visible in `history`.

- `tests/journeys.rs::direct_mail_over_rest`
- `tests/journeys.rs::direct_mail_over_proxy`
- `tests/journeys.rs::direct_mail_over_gateway`
- `tests/journeys.rs::direct_mail_over_daemon_gateway`
- `tests/history.rs::history_shows_sent_and_read_mail_but_not_unread_mail`
- `tests/rooms.rs::check_inbox_merges_direct_and_room_mail_oldest_first_with_exact_remaining`
- `tests/ws.rs::an_ack_marks_it_read_and_it_is_not_delivered_again`

## 4. Clients verify signed mail against the registered key, and a daemon requiring signatures rejects forged and unsigned writes, and a v2 signature is valid at the daemon it names only.

- `tests/journeys.rs::direct_mail_over_stream`
- `tests/journeys.rs::direct_mail_over_proxy`
- `tests/journeys.rs::direct_mail_over_gateway`
- `tests/journeys.rs::direct_mail_over_daemon_gateway`
- `tests/journeys.rs::forged_send_over_rest`
- `tests/journeys.rs::forged_send_over_stream`
- `tests/signed_direct.rs::forged_replayed_and_keyless_direct_sends_are_refused`
- `tests/signed_direct.rs::a_bus_that_requires_signatures_takes_only_signed_writes`
- `tests/ws.rs::signed_op_frames_cannot_act_as_another_agent`
- `tests/signed_home_acceptance.rs::requests_signed_for_another_home_are_refused`
- `tests/signed_home_acceptance.rs::v1_requests_follow_the_remote_setting`
- `tests/signed_home_remote.rs::a_request_made_for_one_server_is_refused_by_another`
- `tests/signed_home_remote.rs::v1_over_the_remote_listener_follows_the_setting`
- `tests/signed_home_persist.rs::test_v2_state_survives_a_restart_and_a_replaced_home_key`
- `tests/client_home_pin.rs::test_client_pins_first_home_and_refuses_a_changed_one`
- `tests/signed_invite_home.rs::test_an_invite_for_another_home_is_refused`

## 5. A dropped stream returns its unacknowledged mail to the inbox.

- `tests/journeys.rs::dropped_stream_returns_its_mail`
- `tests/client_pull_recovery.rs::a_disconnect_before_the_ack_delivers_the_mail_once`
- `tests/client_pull_recovery.rs::a_disconnect_after_the_ack_delivers_the_mail_once`
- `tests/client_pull_recovery.rs::interrupted_stdio_output_leaves_the_mail_unacknowledged`
- `tests/session_lease_http.rs::a_displaced_session_is_refused_on_ws_and_http_and_the_holder_keeps_the_mail`
- `tests/stream.rs::unacknowledged_mail_returns_in_order_when_the_stream_ends`
- `tests/stream.rs::room_mail_is_leased_and_wound_back_on_drop`
- `tests/ws.rs::unacknowledged_mail_comes_back_by_pull_and_by_a_new_stream`

## 6. Remote reads require the named agent’s signature. The gateway authenticates callers with Access and shares its managed names across sessions.

- `tests/remote.rs::reads_need_the_signature_of_the_agent_they_read`
- `tests/remote.rs::a_request_sends_only_as_its_signer`
- `tests/gateway_http.rs::a_request_without_a_valid_access_token_is_refused`
- `tests/gateway_http.rs::an_mcp_session_id_it_never_issued_is_ignored`
- `tests/gateway_http.rs::a_gateway_name_sends_and_reads_verified_mail`
- `tests/gateway_http.rs::a_taken_name_is_refused_and_the_user_is_asked`

## 7. A retained room post is queued once for each other member and excluded from the sender’s inbox.

- `tests/journeys.rs::room_wake_over_rest`
- `tests/journeys.rs::room_wake_over_stream`
- `tests/journeys.rs::room_wake_over_proxy`
- `tests/rooms.rs::a_room_message_reaches_every_member_but_its_sender`
- `tests/hot_rooms.rs::test_leftover_room_mail_is_pulled_once_among_many_rooms`
- `tests/soak.rs::soak_smoke`

## 8. On the local socket, a message read from the shared ring is exactly the one the daemon pushed, or none of the push is delivered and it comes again inline.

- `tests/local_socket.rs::a_stream_over_the_socket_takes_its_messages_from_the_ring`
- `tests/local_socket.rs::a_room_message_is_written_to_the_ring_once_for_every_member`
- `tests/local_socket.rs::the_ring_is_offered_on_the_socket_only_and_only_when_asked`
- `tests/local_ring_stale.rs::an_unreadable_record_ends_the_stream_and_the_message_comes_again_inline`

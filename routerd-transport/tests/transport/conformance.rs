//! I7: the same tests over the local socket and over mutual TLS.
//!
//! A test takes the transport as an argument and cannot tell which one it is, so there is
//! one set of expected results. What only one transport has is in `socket` and `remote`.

use crate::setup::{is_ordinary_user, Kind};

macro_rules! conformance {
    ($($module:ident::$name:ident),* $(,)?) => {
        mod local {
            use super::*;

            $(#[tokio::test]
            async fn $name() {
                if is_ordinary_user(concat!("conformance::local::", stringify!($name))) {
                    crate::$module::$name(Kind::Local).await;
                }
            })*
        }

        mod remote {
            use super::*;

            $(#[tokio::test]
            async fn $name() {
                crate::$module::$name(Kind::Remote).await;
            })*
        }
    };
}

conformance! {
    change::a_change_is_confirmed_over_a_second_connection,
    session::an_unauthorized_core_is_refused_before_the_handshake,
    session::core_can_do_what_the_policy_grants_and_nothing_else,
    session::a_request_for_a_stale_generation_changes_nothing,
    session::peers_without_a_common_version_say_so,
    session::a_core_with_another_id_in_the_handshake_is_refused,
    session::a_core_that_breaks_the_contract_learns_why,
    session::many_requests_and_long_answers_do_not_block_each_other,
    session::a_peer_that_does_not_read_is_dropped,
    session::a_peer_that_reads_very_slowly_is_dropped,
    session::an_idle_session_lives_on_ping_and_a_dead_one_ends,
    session::a_close_reaches_the_peer_after_what_was_queued,
}

use core::prelude::v1::test;

use super::*;

#[test]
fn a_thread_shows_what_its_terminal_or_agent_started() {
    let ports =
        |thread: &str| -> Vec<u64> { of_thread(&fixture(), thread).iter().map(port).collect() };
    assert_eq!(ports("thread-1"), [5173, 8080]);
    assert_eq!(ports("thread-2"), [9000]);
    assert!(ports("thread-3").is_empty());
}

#[test]
fn more_servers_come_a_page_at_a_time_and_then_fold() {
    assert_eq!(next_count(4, 9), 8);
    assert_eq!(next_count(8, 9), 12);
    assert_eq!(next_count(12, 9), 4);
}

#[test]
fn only_a_server_on_this_computer_shares_its_localhost() {
    assert!(is_local("http://127.0.0.1:3773"));
    assert!(is_local("http://localhost:3773/"));
    assert!(!is_local("https://studio.example.test:443"));
}

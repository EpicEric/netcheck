// Built on other systems only for the tests
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

mod link;

use std::time::Duration;

use super::{args, Os};
use crate::state::Link;

pub struct Macos;

impl Os for Macos {
    async fn link() -> Link {
        link::read().await
    }

    fn trace(target: &str, max_hops: u8) -> (&'static str, Vec<String>) {
        let max_hops = max_hops.to_string();
        (
            "traceroute",
            args(["-n", "-q", "1", "-w", "1", "-m", &max_hops, target]),
        )
    }

    fn ping(target: &str, timeout: Duration) -> Vec<String> {
        let wait = timeout.as_millis().to_string();
        args(["-c", "1", "-W", &wait, target])
    }

    fn ping_unfragmented(target: &str, size: u16) -> Vec<String> {
        args([
            "-c",
            "1",
            "-W",
            "1000",
            "-D",
            "-s",
            &size.to_string(),
            target,
        ])
    }
}

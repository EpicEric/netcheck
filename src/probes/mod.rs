pub mod connect;
pub mod dns;
pub mod extra;
pub mod hops;
pub mod link;
pub mod ping;
pub mod speed;

use std::time::Instant;

// Missing tools and failed runs are the same to the callers: unknown
pub async fn command<S: AsRef<std::ffi::OsStr>>(program: &str, args: &[S]) -> Option<String> {
    let output = tokio::process::Command::new(program)
        .args(args)
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn elapsed_ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

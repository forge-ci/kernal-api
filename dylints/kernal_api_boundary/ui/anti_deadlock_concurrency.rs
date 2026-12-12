// edition:2021
// aux-build:kernal_api.rs
// aux-build:rayon.rs

#![allow(unused)]

extern crate kernal_api;
extern crate rayon;

use kernal_api::async_engine::{CompletionLatch, Runtime};
use std::sync::Barrier;
use std::time::Duration;

fn bad_barrier() -> Barrier {
    let b = Barrier::new(2);
    let _ = b.wait();
    b
}

fn bad_rayon(pool: &rayon::ThreadPool) {
    pool.spawn(|| {});
    rayon::spawn(|| {});
}

fn bad_discarded_wait(runtime: &Runtime) {
    let _ = runtime.run_within(Duration::from_secs(1));
}

async fn bad_blocking_latch_in_async(latch: &CompletionLatch) {
    let res = latch.wait_blocking_within(Duration::from_secs(1));
    let _ = res;
}

fn good_handled_wait(runtime: &Runtime, latch: &CompletionLatch) {
    let outcome = runtime.run_within(Duration::from_secs(1));
    let _handled = outcome;
    if latch.wait_blocking_within(Duration::from_secs(1)).is_err() {}
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;

    fn allowed_in_tests() {
        let b = Barrier::new(2);
        let _ = b.wait();
    }
}

fn main() {}

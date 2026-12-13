// edition:2021

// A stand-in for the facade's wait surface, with the real module, type and
// function names the unbounded-wait lint resolves.
#![allow(unused)]

use std::time::Duration;

pub struct PlatformChild;

impl PlatformChild {
    pub fn wait(&mut self) {}
    pub fn wait_within(&mut self, _timeout: Duration) {}
}

pub mod async_engine {
    use std::time::Duration;

    pub use self::latch::CompletionLatch;
    pub use self::mutex::{Mutex, MutexGuard};

    pub async fn yield_now() {}

    pub struct Task<T>(pub Option<T>);

    impl<T: Unpin> std::future::Future for Task<T> {
        type Output = T;
        fn poll(
            mut self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<T> {
            std::task::Poll::Ready(self.0.take().unwrap())
        }
    }

    impl<T> Task<T> {
        pub async fn join_within(self, _timeout: Duration) -> Option<T> {
            self.0
        }
    }

    pub fn launch_blocking<F: FnOnce()>(work: F) {
        work()
    }

    pub struct Runtime;

    impl Runtime {
        pub fn run(&self) {}
        pub fn run_within(&self, _timeout: Duration) {}
    }

    pub struct Semaphore;

    impl Semaphore {
        pub fn acquire(&self) {}
        pub fn acquire_within(&self, _timeout: Duration) {}
        pub fn available_permits(&self) -> usize {
            0
        }
    }

    pub mod latch {
        use std::time::Duration;

        pub struct CompletionLatch;

        impl CompletionLatch {
            pub fn new(_parties: usize) -> Self {
                Self
            }
            pub fn complete(&self) {}
            pub async fn wait_within(&self, _timeout: Duration) -> Result<(), ()> {
                Ok(())
            }
            pub fn wait_blocking_within(&self, _timeout: Duration) -> Result<(), ()> {
                Ok(())
            }
        }
    }

    pub mod mutex {
        use std::time::Duration;

        pub struct Mutex<T>(pub T);

        pub struct MutexGuard<'a, T>(pub &'a T);

        impl<T> Drop for MutexGuard<'_, T> {
            fn drop(&mut self) {}
        }

        impl<T> Mutex<T> {
            pub fn new(value: T) -> Self {
                Mutex(value)
            }
            pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
                Some(MutexGuard(&self.0))
            }
            pub fn lock(&self) {}
            pub fn lock_within(&self, _timeout: Duration) {}
            pub fn blocking_lock_within(&self, _timeout: Duration) {}
        }
    }
}

pub mod crash {
    // Same type and method name as the async engine's, in another module:
    // not a wait.
    pub struct Runtime;

    impl Runtime {
        pub fn run(&self) {}
    }
}

pub mod platform {
    pub mod fs {
        use std::time::Duration;

        pub fn lock_exclusive() {}
        pub fn lock_exclusive_for(_timeout: Duration) {}
    }
}

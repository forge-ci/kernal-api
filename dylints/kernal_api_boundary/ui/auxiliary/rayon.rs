// edition:2021
#![allow(unused)]

pub struct ThreadPool;

impl ThreadPool {
    pub fn spawn<F: FnOnce()>(&self, f: F) {
        f();
    }

    pub fn spawn_fifo<F: FnOnce()>(&self, f: F) {
        f();
    }
}

pub fn spawn<F: FnOnce()>(f: F) {
    f();
}

pub fn spawn_fifo<F: FnOnce()>(f: F) {
    f();
}

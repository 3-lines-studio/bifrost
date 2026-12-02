use std::sync::atomic::AtomicI64;

pub static COUNTER: AtomicI64 = AtomicI64::new(0);

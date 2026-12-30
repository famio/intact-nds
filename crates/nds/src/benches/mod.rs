//! How long parts of the console take on their own:
//! `BENCH=1 cargo test --release bench -- --ignored --nocapture --test-threads 1`.

mod cpu;
mod draw;
mod polygon;
mod sound;

/// Whether they are wanted, and not only every test there is.
fn wanted() -> bool {
    std::env::var_os("BENCH").is_some()
}

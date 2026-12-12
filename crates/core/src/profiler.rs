//! Performance instrumentation, for finding out where time goes and whether the interface
//! answers in the next frame.
//!
//! Functions worth timing carry `#[profiling::function]`, and stretches inside one are
//! named with `profiling::scope!`, from the [`profiling`](https://docs.rs/profiling) crate
//! that the UI toolkit and the graphics layer below it mark their own work with as well
//! (laying out and drawing a frame, the end of each frame). Without the `profile` feature
//! all of it expands to nothing: no code, no dependency, nothing to pay.
//!
//! With the feature (of the app or of the command line tool), everything marked is sent to
//! the [Tracy profiler](https://github.com/wolfpld/tracy), which shows it on a timeline per
//! thread and per frame:
//!
//! ```text
//! cargo run --profile profiling --features profile
//! ```
//!
//! and start Tracy (`tracy-profiler`), which finds the running app by itself. The version of
//! Tracy has to be the one `tracy-client-sys` in `Cargo.lock` was made for; its README has
//! the table. The `profiling` build profile is a release build that keeps the names of the
//! functions, which Tracy needs for what it samples between the marked stretches.
//!
//! What is collected stays on this machine: the app listens on the loopback interface only,
//! and sends nothing until a Tracy on the same machine connects. Until then it is kept in
//! memory, so a build with the feature is for measuring and not for handing out.
//!
//! Unit tests do not start the profiler, and a marked function panics without one: run the
//! tests without the feature.

/// Starts the profiler; to be called first thing in `main`. Does nothing without the
/// `profile` feature.
pub fn start() {
    #[cfg(feature = "profile")]
    tracy_client::Client::start();
}

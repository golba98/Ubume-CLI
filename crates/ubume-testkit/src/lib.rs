//! Test support for Ubume: goldens, snapshots, isolated environments, pseudo-terminals, cell
//! grids, fake provider tools and a loopback HTTP server.

mod fake_exe;
mod golden;
mod grid;
mod isolated;
mod keys;
mod loopback;
mod pty;
mod reference;
mod screen;
mod snapshot;

use std::path::PathBuf;

pub use fake_exe::{FAKE_STDIO_READER, FakeExecutable, make_executable, without_crash_dumps};
pub use golden::{Report, by_conversation, load_golden};
pub use grid::{Cell, CellColor, Grid};
pub use isolated::IsolatedEnv;
pub use keys::{KeyCase, KeyStep, rerun_keys};
pub use loopback::{LoopbackRequest, LoopbackResponse, LoopbackServer};
pub use pty::PtySession;
pub use reference::{BUILT_IN_REASONING, chromium, oracle_dir, reference_reasoning, skip, strict};
pub use screen::Screen;
pub use snapshot::{Snapshots, load_records};

/// The repository root. The path contains a space, so always pass it as one argument.
pub fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root resolves")
}

/// The checked-in goldens for one package, `golden/<package>/`.
pub fn golden_dir(package: &str) -> PathBuf {
    repo_root().join("golden").join(package)
}

/// Starts the reference app in a pseudo-terminal inside `env`, through its own launcher.
pub fn spawn_oracle(
    oracle: &std::path::Path,
    env: &IsolatedEnv,
    args: &[&str],
    columns: u16,
    rows: u16,
) -> PtySession {
    let node = env.root().join("bin/node");
    let launcher = oracle.join("bin/ubume.js");
    let mut argv = vec![launcher.to_str().expect("the reference path is UTF-8")];
    argv.extend_from_slice(args);
    PtySession::spawn_in(
        &node,
        &argv,
        &env.vars(),
        Some(&env.project()),
        columns,
        rows,
    )
}

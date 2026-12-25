//! `UBUME_LAYOUT_DEBUG=1` records the layout of every new terminal size. One test, because the
//! installed diagnostics are shared by the whole test binary.

mod app_support;

use app_support::{app, prepared, run_app};
use ubume_cli::runtime::event_loop::Application;
use ubume_core::perf;
use ubume_term::sys::Size;

#[test]
fn a_new_size_records_its_layout_only_when_asked() {
    for asked in [false, true] {
        let (_sandbox, mut host) = prepared();
        let log = format!("{}/render.jsonl", host.home);
        host.env.set("UBUME_RENDER_DEBUG", "1");
        host.env.set("UBUME_RENDER_DEBUG_FILE", &log);
        if asked {
            host.env.set("UBUME_LAYOUT_DEBUG", "1");
        }
        perf::uninstall();
        perf::install_from_host(&host);
        let mut app = app(&host, &[]);
        run_app(&mut app, |app, cx| {
            let size = Size {
                columns: 72,
                rows: 20,
            };
            app.resized(cx, Some(size));
        });
        perf::uninstall();
        let text = std::fs::read_to_string(&log).expect("a trace");
        let records: Vec<&str> = text
            .lines()
            .filter(|line| line.contains("advanceViewport"))
            .collect();
        assert_eq!(records.len(), usize::from(asked), "{text}");
        for record in records {
            let wanted = r#""cols":72,"rows":20,"contentWidth":71,"isCramped":false,"isResizing":false,"mode":"compact""#;
            assert!(record.contains(wanted), "{record}");
        }
    }
}

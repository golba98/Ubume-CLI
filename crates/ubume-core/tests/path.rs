//! Replays the path goldens dumped from the reference runtime by `parity/core/path.ts`.

use serde::Deserialize;
use ubume_core::path::{Flavor, Parsed, is_windows_style_path, posix, win32};
use ubume_testkit::{Report, load_golden};

/// Root, directory, base, extension and name, in that order.
type Parts = [String; 5];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FlavorGolden {
    sep: String,
    delimiter: String,
    /// Inputs of the single-path functions; the result lists below run parallel to it.
    paths: Vec<String>,
    normalize: Vec<String>,
    dirname: Vec<String>,
    basename: Vec<String>,
    extname: Vec<String>,
    is_absolute: Vec<bool>,
    parse: Vec<Parts>,
    /// Path, suffix, result.
    basename_suffix: Vec<(String, String, String)>,
    /// Parts, result.
    join: Vec<(Vec<String>, String)>,
    /// Current directory, parts, result.
    resolve: Vec<(String, Vec<String>, String)>,
    /// Current directory, from, to, result.
    relative: Vec<(String, String, String, String)>,
    /// Parts of the path, result.
    format: Vec<(Parts, String)>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    posix: FlavorGolden,
    win32: FlavorGolden,
    windows_style: Vec<(String, bool)>,
}

fn golden() -> Golden {
    load_golden("core", "path.json")
}

fn parsed(parts: &Parts) -> Parsed<'_> {
    let [root, dir, base, ext, name] = parts;
    Parsed {
        root,
        dir,
        base,
        ext,
        name,
    }
}

fn owned(parsed: Parsed<'_>) -> Parts {
    [
        parsed.root,
        parsed.dir,
        parsed.base,
        parsed.ext,
        parsed.name,
    ]
    .map(str::to_owned)
}

fn refs(parts: &[String]) -> Vec<&str> {
    parts.iter().map(String::as_str).collect()
}

fn replay(flavor: Flavor, golden: &FlavorGolden, name: &str) {
    let mut report = Report::default();
    let count = golden.paths.len();
    for (list, results) in [
        ("normalize", golden.normalize.len()),
        ("dirname", golden.dirname.len()),
        ("basename", golden.basename.len()),
        ("extname", golden.extname.len()),
        ("isAbsolute", golden.is_absolute.len()),
        ("parse", golden.parse.len()),
    ] {
        assert_eq!(
            results, count,
            "{name}: `{list}` does not run parallel to `paths`"
        );
    }

    report.check(|| "sep".to_owned(), flavor.sep(), golden.sep.as_str());
    report.check(
        || "delimiter".to_owned(),
        flavor.delimiter(),
        golden.delimiter.as_str(),
    );

    for (index, path) in golden.paths.iter().enumerate() {
        report.check(
            || format!("normalize({path:?})"),
            flavor.normalize(path),
            golden.normalize[index].clone(),
        );
        report.check(
            || format!("dirname({path:?})"),
            flavor.dirname(path),
            golden.dirname[index].as_str(),
        );
        report.check(
            || format!("basename({path:?})"),
            flavor.basename(path, None),
            golden.basename[index].as_str(),
        );
        report.check(
            || format!("extname({path:?})"),
            flavor.extname(path),
            golden.extname[index].as_str(),
        );
        report.check(
            || format!("isAbsolute({path:?})"),
            flavor.is_absolute(path),
            golden.is_absolute[index],
        );
        report.check(
            || format!("parse({path:?})"),
            owned(flavor.parse(path)),
            golden.parse[index].clone(),
        );
    }

    for (path, suffix, want) in &golden.basename_suffix {
        report.check(
            || format!("basename({path:?}, {suffix:?})"),
            flavor.basename(path, Some(suffix)),
            want.as_str(),
        );
    }
    for (parts, want) in &golden.join {
        report.check(
            || format!("join({parts:?})"),
            flavor.join(&refs(parts)),
            want.clone(),
        );
    }
    for (cwd, parts, want) in &golden.resolve {
        report.check(
            || format!("resolve({parts:?}) in {cwd:?}"),
            flavor.resolve(cwd, &refs(parts)),
            want.clone(),
        );
    }
    for (cwd, from, to, want) in &golden.relative {
        report.check(
            || format!("relative({from:?}, {to:?}) in {cwd:?}"),
            flavor.relative(cwd, from, to),
            want.clone(),
        );
    }
    for (parts, want) in &golden.format {
        report.check(
            || format!("format({parts:?})"),
            flavor.format(&parsed(parts)),
            want.clone(),
        );
    }
    report.finish(name);
}

#[test]
fn posix_paths_match_the_reference() {
    replay(Flavor::Posix, &golden().posix, "core/path posix");
}

#[test]
fn win32_paths_match_the_reference() {
    replay(Flavor::Win32, &golden().win32, "core/path win32");
}

#[test]
fn windows_style_paths_are_recognized_as_in_the_reference() {
    let mut report = Report::default();
    for (path, want) in golden().windows_style {
        report.check(
            || format!("isWindowsStylePath({path:?})"),
            is_windows_style_path(&path),
            want,
        );
    }
    report.finish("core/path isWindowsStylePath");
}

/// The modules are usable directly, and each flavor forwards to its own module.
#[test]
fn each_flavor_forwards_to_its_module() {
    let path = r"C:\dir/file.tar.gz";
    assert_eq!(posix::SEP, Flavor::Posix.sep());
    assert_eq!(win32::SEP, Flavor::Win32.sep());
    assert_eq!(posix::DELIMITER, Flavor::Posix.delimiter());
    assert_eq!(win32::DELIMITER, Flavor::Win32.delimiter());
    assert_eq!(posix::dirname(path), r"C:\dir");
    assert_eq!(win32::dirname(path), r"C:\dir");
    assert_eq!(posix::basename(path, Some(".gz")), "file.tar");
    assert_eq!(win32::normalize(path), r"C:\dir\file.tar.gz");
    assert_eq!(posix::normalize(path), path);
    assert_eq!(posix::parse(path), Flavor::Posix.parse(path));
    assert_eq!(win32::parse(path), Flavor::Win32.parse(path));
    assert_eq!(posix::parse(path).root, "");
    assert_eq!(win32::parse(path).root, r"C:\");
    assert_eq!(posix::resolve("/work", &["a", "../b"]), "/work/b");
    assert_eq!(win32::resolve(r"C:\work", &["a", "D:b"]), r"D:\a\b");
    assert_eq!(posix::relative("/work", "a/b", "a/c"), "../c");
    assert_eq!(win32::relative(r"C:\work", "a/b", "A/c"), r"..\c");
    assert_eq!(posix::join(&["a", "", "../b"]), "b");
    assert_eq!(
        win32::join(&["//server", "share", "x"]),
        r"\\server\share\x"
    );
    assert_eq!(posix::extname(path), ".gz");
    assert!(posix::is_absolute("/x") && !posix::is_absolute(r"C:\x"));
    assert!(win32::is_absolute(r"C:\x") && !win32::is_absolute("C:x"));
    assert_eq!(posix::format(&posix::parse("/a/b.c")), "/a/b.c");
    assert_eq!(win32::format(&win32::parse(path)), r"C:\dir\file.tar.gz");
}

const PIECES: [&str; 22] = [
    "", "/", "\\", "//", "\\\\", ".", "..", "a", "ab", "abc", "é", "€", "😀", "C:", "c:", ":",
    "x.y", ".x", " ", "ab€x", "\\\\s\\t", "D:\\",
];

/// A short text made of `PIECES`, chosen by a linear congruential generator.
fn scrambled(state: &mut u32) -> String {
    let mut step = || {
        *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (*state >> 16) as usize
    };
    let count = step() % 6;
    (0..count).map(|_| PIECES[step() % PIECES.len()]).collect()
}

/// The goldens only use absolute current directories. Every function still has to return
/// for any text: relative and empty directories, and lengths that end inside a scalar.
#[test]
fn arbitrary_text_never_panics() {
    let mut state = 0x9e37_79b9;
    for _ in 0..20_000 {
        let cwd = scrambled(&mut state);
        let first = scrambled(&mut state);
        let second = scrambled(&mut state);
        for flavor in [Flavor::Posix, Flavor::Win32] {
            let _ = flavor.normalize(&first);
            let _ = flavor.dirname(&first);
            let _ = flavor.extname(&first);
            let _ = flavor.is_absolute(&first);
            let _ = flavor.basename(&first, Some(&second));
            let _ = flavor.join(&[&first, &second]);
            let _ = flavor.resolve(&cwd, &[&first, &second]);
            let _ = flavor.relative(&cwd, &first, &second);
            let _ = flavor.format(&flavor.parse(&first));
        }
    }
}

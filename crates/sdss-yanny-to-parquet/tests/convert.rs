//! Tests of the conversion with the command-line tool.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use parquet::file::reader::{FileReader, SerializedFileReader};

/// Creates an empty directory for a test.
fn directory(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("yanny-{name}"));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

/// Creates a directory with a file `test.par`.
fn with_file(name: &str, contents: &str) -> PathBuf {
    let path = directory(name);
    fs::write(path.join("test.par"), contents).unwrap();
    path
}

/// Runs the tool in a directory.
fn run(directory: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sdss-yanny-to-parquet"))
        .current_dir(directory)
        .args(args)
        .output()
        .unwrap()
}

fn run_ok(directory: &Path, args: &[&str]) {
    let output = run(directory, args);
    assert!(output.status.success(), "{output:?}");
}

fn run_error(directory: &Path, args: &[&str]) -> String {
    let output = run(directory, args);
    assert!(!output.status.success(), "{output:?}");
    String::from_utf8(output.stderr).unwrap()
}

/// The names of the columns, and the rows as text.
fn read(path: &Path) -> (Vec<String>, Vec<String>) {
    let reader = SerializedFileReader::new(File::open(path).unwrap()).unwrap();
    let schema = reader.metadata().file_metadata().schema();
    let names = schema
        .get_fields()
        .iter()
        .map(|field| field.name().to_owned())
        .collect();
    let rows = reader
        .get_row_iter(None)
        .unwrap()
        .map(|row| row.unwrap().to_string())
        .collect();
    (names, rows)
}

fn files(directory: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

const TEST_FILE: &str = include_str!("data/test.par");
const ONE: &str = "MJD 5\ntypedef struct { int a; } T;\nT 1\nT 2\n";

#[test]
fn several_structures() {
    let dir = with_file("several", TEST_FILE);
    run_ok(&dir, &["test.par"]);
    assert_eq!(
        files(&dir),
        ["test.par", "test_fibermap.parquet", "test_old.parquet"]
    );

    let (names, rows) = read(&dir.join("test_fibermap.parquet"));
    let header = "mjd version temperature instruments note label";
    let columns = "id catalogid fibertype mag label names ra mjd"
        .split(' ')
        .map(|name| format!("fibermap_{name}"))
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(names.join(" "), format!("{header} {columns}"));
    let header = r##"{mjd: 61301, version: "1.6.1", temperature: 14.8, instruments: "BOSS APOGEE", note: "a # in a string", label: "header""##;
    assert_eq!(
        rows,
        [
            format!(
                r##"{header}, fibermap_id: 1, fibermap_catalogid: 27021603102309277, fibermap_fibertype: "APOGEE", fibermap_mag: [-9.99E2, 14.5, NaN], fibermap_label: "", fibermap_names: ["a", "b c"], fibermap_ra: 246.5340567559872, fibermap_mjd: 5}}"##
            ),
            format!(
                r##"{header}, fibermap_id: 2, fibermap_catalogid: -999, fibermap_fibertype: "BOSS", fibermap_mag: [1.0, 2.0, 3.0], fibermap_label: "#hashtag", fibermap_names: ["", ""], fibermap_ra: -5E-1, fibermap_mjd: 6}}"##
            ),
        ]
    );

    let (names, rows) = read(&dir.join("test_old.parquet"));
    assert_eq!(names[5..], ["label", "old_flag"]);
    assert_eq!(rows.len(), 3);
    assert!(rows[2].ends_with("old_flag: [5, 6]}"));
}

#[test]
fn one_structure() {
    let dir = with_file("one", ONE);
    run_ok(&dir, &["test.par"]);
    let (_, rows) = read(&dir.join("test.parquet"));
    assert_eq!(rows, ["{mjd: 5, t_a: 1}", "{mjd: 5, t_a: 2}"]);

    run_ok(
        &dir,
        &["test.par", "-o", "out.pq", "--header-as-strings"],
    );
    let (_, rows) = read(&dir.join("out.pq"));
    assert_eq!(rows[0], r#"{mjd: "5", t_a: 1}"#);
}

#[test]
fn select_structure() {
    let dir = with_file("select", TEST_FILE);
    run_ok(
        &dir,
        &["test.par", "--output", "out.parquet", "--structure", "OLD"],
    );
    assert_eq!(files(&dir), ["out.parquet", "test.par"]);
    assert_eq!(read(&dir.join("out.parquet")).1.len(), 3);

    let error = run_error(&dir, &["test.par", "--structure", "other"]);
    assert!(error.contains("FIBERMAP, Old"), "{error}");
}

#[test]
fn existing_output() {
    let dir = with_file("existing", ONE);
    fs::write(dir.join("test.parquet"), "old").unwrap();
    let error = run_error(&dir, &["test.par"]);
    assert!(error.contains("already exists"), "{error}");
    assert_eq!(
        fs::read(dir.join("test.parquet")).unwrap(),
        b"old"
    );

    run_ok(&dir, &["test.par", "--overwrite"]);
    assert_eq!(read(&dir.join("test.parquet")).1.len(), 2);

    let error = run_error(
        &dir,
        &["test.par", "-o", "test.par", "--overwrite"],
    );
    assert!(error.contains("is the input file"), "{error}");
    assert_eq!(
        fs::read_to_string(dir.join("test.par")).unwrap(),
        ONE
    );
}

#[test]
fn only_header() {
    let dir = with_file("header", "a 1\nb x\n");
    run_ok(&dir, &["test.par"]);
    assert_eq!(
        read(&dir.join("test.parquet")).1,
        [r#"{a: 1, b: "x"}"#]
    );
}

#[test]
fn no_rows() {
    let dir = with_file(
        "no-rows",
        "k 1\ntypedef struct { int a; float b[]; } T;\n",
    );
    run_ok(&dir, &["test.par"]);
    let (names, rows) = read(&dir.join("test.parquet"));
    assert_eq!(names, ["k", "t_a", "t_b"]);
    assert!(rows.is_empty());
}

#[test]
fn variable_length_arrays() {
    let dir = with_file(
        "variable",
        "typedef struct { int a[]; } T;\nT {}\nT {1 2}\nT {3}\nT {}\n",
    );
    run_ok(&dir, &["test.par"]);
    assert_eq!(
        read(&dir.join("test.parquet")).1,
        ["{t_a: []}", "{t_a: [1, 2]}", "{t_a: [3]}", "{t_a: []}"]
    );
}

#[test]
fn invalid_input() {
    let dir = with_file("invalid", &format!("{ONE}T x\n"));
    let error = run_error(&dir, &["test.par"]);
    assert!(error.contains("line 5"), "{error}");
    assert_eq!(files(&dir), ["test.par"]);

    fs::write(dir.join("test.par"), "# Nothing\n").unwrap();
    let error = run_error(&dir, &["test.par"]);
    assert!(
        error.contains("no header keywords or structures"),
        "{error}"
    );
}

#[test]
fn column_names() {
    let text = "MJD 5\ntypedef struct { int fiberId; } FiberMap;\nFIBERMAP 1\n";
    let dir = with_file("names", text);
    for (args, expected) in [
        (&[][..], ["mjd", "fibermap_fiberid"]),
        (&["--keep-case"], ["MJD", "FiberMap_fiberId"]),
        (&["--no-structure-name"], ["mjd", "fiberid"]),
        (
            &["--no-structure-name", "--keep-case"],
            ["MJD", "fiberId"],
        ),
    ] {
        run_ok(
            &dir,
            &[&["test.par", "--overwrite"], args].concat(),
        );
        assert_eq!(read(&dir.join("test.parquet")).0, expected);
    }
}

#[test]
fn repeated_names() {
    let dir = with_file(
        "repeated",
        "MJD 5\ntypedef struct { int mjd; } T;\nT 1\n",
    );
    let error = run_error(&dir, &["test.par", "--no-structure-name"]);
    assert!(
        error.contains("header keyword MJD and column mjd of T"),
        "{error}"
    );
    assert_eq!(files(&dir), ["test.par"]);
    // The names are different if the case is kept.
    run_ok(
        &dir,
        &["test.par", "--no-structure-name", "--keep-case"],
    );
    assert_eq!(read(&dir.join("test.parquet")).0, ["MJD", "mjd"]);

    // No file is written if any of the structures fails.
    let dir = with_file("repeated-several", TEST_FILE);
    run_error(&dir, &["test.par", "--no-structure-name"]);
    assert_eq!(files(&dir), ["test.par"]);
}

#[test]
fn many_files() {
    let dir = with_file("many", TEST_FILE);
    fs::write(dir.join("one.par"), ONE).unwrap();
    run_ok(&dir, &["test.par", "one.par"]);
    let parquet = ["one.parquet", "test_fibermap.parquet", "test_old.parquet"];
    assert!(parquet.iter().all(|name| dir.join(name).exists()));

    // The directory is created.
    let args = ["test.par", "one.par", "--output-dir", "a/b"];
    run_ok(&dir, &args);
    assert_eq!(files(&dir.join("a/b")), parquet);

    // A file that fails does not stop the others.
    fs::write(dir.join("bad.par"), "typedef struct {").unwrap();
    let error = run_error(
        &dir,
        &["bad.par", "none.par", "one.par", "-d", "c"],
    );
    assert!(
        error.contains("bad.par: failed to parse"),
        "{error}"
    );
    assert!(error.contains("2 of 3 files"), "{error}");
    assert_eq!(files(&dir.join("c")), ["one.parquet"]);
}

#[test]
fn many_files_invalid_options() {
    let dir = with_file("many-invalid", ONE);
    fs::create_dir(dir.join("other")).unwrap();
    fs::write(dir.join("other/test.par"), ONE).unwrap();
    let inputs = ["test.par", "other/test.par"];

    let error = run_error(&dir, &[&inputs[..], &["-o", "x"]].concat());
    assert!(
        error.contains("--output is only valid"),
        "{error}"
    );
    let error = run_error(&dir, &["test.par", "-o", "x", "-d", "y"]);
    assert!(error.contains("cannot be used with"), "{error}");
    let error = run_error(&dir, &[&inputs[..], &["-d", "y"]].concat());
    assert!(error.contains("several input files"), "{error}");
    assert_eq!(files(&dir), ["other", "test.par"]);
}

#[test]
fn files_of_other_inputs_are_not_overwritten() {
    let dir = with_file("clash", TEST_FILE);
    fs::write(dir.join("test_old.par"), ONE).unwrap();
    let error = run_error(&dir, &["test.par", "test_old.par", "--overwrite"]);
    assert!(
        error.contains("also the output of another"),
        "{error}"
    );
    let (names, _) = read(&dir.join("test_old.parquet"));
    assert_eq!(names.last().unwrap(), "old_flag");
}

#[test]
fn nulls() {
    let dir = with_file(
        "nulls",
        "a -999\nb -999.0\nc NA\nd\ne 1\n\
         typedef struct { short s; long l; float f[3]; char c[5]; char n[2][5]; int v[]; } T;\n\
         T -999 1 {-999.0 nan 1} NA {\"\" x} {}\n\
         T 1 -999 {-999 -999 -999} \"\" {NA NA} {-999 2}\n",
    );
    run_ok(&dir, &["test.par"]);
    let (_, rows) = read(&dir.join("test.parquet"));
    assert!(
        rows.iter().all(|row| !row.contains("null")),
        "{rows:?}"
    );

    let nulls = [
        "--null", "-999", "--null", "nan", "--null", "NA", "--null", "",
    ];
    let args = [&["test.par", "--overwrite"], &nulls[..]].concat();
    run_ok(&dir, &args);
    let header = "{a: null, b: null, c: null, d: null, e: 1";
    assert_eq!(
        read(&dir.join("test.parquet")).1,
        [
            format!(
                "{header}, t_s: null, t_l: 1, t_f: [null, null, 1.0], t_c: null, \
                 t_n: [null, \"x\"], t_v: []}}"
            ),
            format!(
                "{header}, t_s: 1, t_l: null, t_f: [null, null, null], t_c: null, \
                 t_n: [null, null], t_v: [null, 2]}}"
            ),
        ]
    );
}

#[test]
fn messages() {
    let dir = with_file("messages", ONE);
    let warnings = "k 1\nk 2\ntypedef enum { A } E;\ntypedef struct { E e; } T;\nT B\n";
    fs::write(dir.join("warnings.par"), warnings).unwrap();
    fs::write(dir.join("bad.par"), "typedef struct {").unwrap();
    // The exit status and the text in stderr. There is never anything in stdout.
    let messages = |args: &[&str]| {
        let output = run(&dir, &[args, &["--overwrite"]].concat());
        assert!(output.stdout.is_empty(), "{output:?}");
        (
            output.status.success(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };

    assert_eq!(messages(&["test.par"]), (true, String::new()));
    let (_, text) = messages(&["test.par", "--debug"]);
    assert!(
        text.contains("Wrote test.parquet (2 rows)"),
        "{text}"
    );

    let (success, text) = messages(&["test.par", "warnings.par"]);
    assert!(success);
    assert!(
        text.contains("warnings.par: keyword k is repeated"),
        "{text}"
    );
    assert!(
        text.contains("warnings.par: column e has 1 values"),
        "{text}"
    );
    assert_eq!(text.lines().count(), 2, "{text}");

    let quiet = |args: &[&str]| messages(&[args, &["--quiet"]].concat());
    assert_eq!(
        quiet(&["test.par", "warnings.par"]),
        (true, String::new())
    );
    assert_eq!(quiet(&["bad.par"]), (false, String::new()));
    assert_eq!(
        quiet(&["test.par", "bad.par"]),
        (false, String::new())
    );
    assert!(!messages(&["test.par", "--quiet", "--debug"]).0);
}

#[test]
fn file_list() {
    let dir = with_file("list", ONE);
    for name in ["a.par", "b c.par"] {
        fs::write(dir.join(name), ONE).unwrap();
    }
    let list = "# Comment\na.par\r\n\n  b c.par\n";
    fs::write(dir.join("list.txt"), list).unwrap();

    run_ok(&dir, &["--file-list", "list.txt", "-d", "out"]);
    assert_eq!(
        files(&dir.join("out")),
        ["a.parquet", "b c.parquet"]
    );

    // With files in the arguments.
    run_ok(
        &dir,
        &["test.par", "-l", "list.txt", "-d", "both"],
    );
    assert_eq!(
        files(&dir.join("both")),
        ["a.parquet", "b c.parquet", "test.parquet"]
    );

    // From the standard input.
    let mut child = Command::new(env!("CARGO_BIN_EXE_sdss-yanny-to-parquet"))
        .current_dir(&dir)
        .args(["-l", "-", "-d", "stdin"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(list.as_bytes()).unwrap();
    drop(stdin);
    assert!(child.wait().unwrap().success());
    assert_eq!(
        files(&dir.join("stdin")),
        ["a.parquet", "b c.parquet"]
    );

    let error = run_error(&dir, &["-l", "list.txt", "-o", "x.parquet"]);
    assert!(
        error.contains("--output is only valid"),
        "{error}"
    );
    let error = run_error(&dir, &["-l", "none.txt"]);
    assert!(
        error.contains("failed to read the list"),
        "{error}"
    );
    fs::write(dir.join("list.txt"), "# Nothing\n").unwrap();
    let error = run_error(&dir, &["-l", "list.txt"]);
    assert!(error.contains("no files to convert"), "{error}");
    let error = run_error(&dir, &[]);
    assert!(error.contains("required"), "{error}");
}

#[test]
fn jobs() {
    let dir = directory("jobs");
    let mut list = String::new();
    for index in 0..50 {
        let text = format!("k {index}\ntypedef struct {{ int a; }} T;\nT {index}\n");
        fs::write(dir.join(format!("{index}.par")), text).unwrap();
        list += &format!("{index}.par\n");
    }
    fs::write(dir.join("list"), &list).unwrap();
    run_ok(&dir, &["-l", "list", "-d", "out", "--jobs", "4"]);
    assert_eq!(files(&dir.join("out")).len(), 50);
    for index in 0..50 {
        assert_eq!(
            read(&dir.join(format!("out/{index}.parquet"))).1,
            [format!("{{k: {index}, t_a: {index}}}")]
        );
    }

    // All the failures are counted and the other files are converted.
    fs::write(dir.join("7.par"), "T {").unwrap();
    fs::write(dir.join("8.par"), "typedef").unwrap();
    fs::write(dir.join("list"), list + "none.par\n").unwrap();
    let error = run_error(&dir, &["-l", "list", "-d", "bad", "-j", "4"]);
    assert!(error.contains("2 of 51 files"), "{error}");
    assert_eq!(files(&dir.join("bad")).len(), 49);

    let error = run_error(&dir, &["-l", "list", "-j", "0"]);
    assert!(error.contains("--jobs"), "{error}");
}

#[test]
fn jobs_do_not_write_the_same_file() {
    let dir = with_file("jobs-clash", TEST_FILE);
    fs::write(dir.join("test_old.par"), ONE).unwrap();
    for _ in 0..20 {
        let args = ["test.par", "test_old.par", "--overwrite", "-j", "2"];
        let error = run_error(&dir, &args);
        assert!(
            error.contains("also the output of another"),
            "{error}"
        );
        assert!(error.contains("1 of 2 files"), "{error}");
    }
}

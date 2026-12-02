use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ruserbox_terminal::parser::{Event, Parser, Sequence, StringTerminator};
use ruserbox_terminal::{Dimensions, Terminal, TerminalEvent};

fn hex(output: &mut String, bytes: &[u8]) {
    for byte in bytes {
        write!(output, "{byte:02x}").unwrap();
    }
}

fn header(output: &mut String, sequence: Sequence<'_>) {
    let mut bytes = Vec::new();
    bytes.extend(sequence.private);
    for (index, parameter) in sequence.parameters.iter().enumerate() {
        if index > 0 {
            bytes.push(b';');
        }
        if let Some(value) = parameter.value {
            write!(&mut bytes, "{value}").unwrap();
        }
        for field in parameter.subparameters() {
            bytes.push(b':');
            if let Some(value) = field {
                write!(&mut bytes, "{value}").unwrap();
            }
        }
    }
    bytes.extend(sequence.intermediates);
    bytes.push(sequence.final_byte);
    hex(output, &bytes);
}

fn trace(output: &mut String, event: Event<'_>) {
    match event {
        Event::Print(ch) => write!(output, "print {:06x}", u32::from(ch)).unwrap(),
        Event::Execute(byte) => write!(output, "execute {byte:02x}").unwrap(),
        Event::Escape(sequence) => {
            output.push_str("escape ");
            header(output, sequence);
        }
        Event::Csi(sequence) => {
            output.push_str("csi ");
            header(output, sequence);
        }
        Event::Osc {
            payload,
            terminator,
        } => {
            output.push_str("osc ");
            hex(output, payload);
            output.push_str(match terminator {
                StringTerminator::Bell => " BEL",
                StringTerminator::St => " ST",
            });
        }
        Event::Dcs { sequence, payload } => {
            output.push_str("dcs ");
            header(output, sequence);
            output.push(' ');
            hex(output, payload);
        }
    }
    output.push('\n');
}

struct OracleDirectory(PathBuf);

impl OracleDirectory {
    fn binary(&self) -> PathBuf {
        self.0.join("foot-vt-oracle")
    }
}

impl Drop for OracleDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run_oracle(binary: &Path, args: &[&str], bytes: &[u8]) -> String {
    let mut child = Command::new(binary)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("run foot VT transition oracle");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(bytes)
        .expect("feed fixture to the foot oracle");
    let answer = child.wait_with_output().unwrap();
    assert!(answer.status.success());
    String::from_utf8(answer.stdout).unwrap()
}

fn build_oracle(case: &str) -> OracleDirectory {
    let archive = std::env::var_os("RUSERBOX_FOOT_ARCHIVE")
        .expect("set RUSERBOX_FOOT_ARCHIVE to foot_1.28.0.orig.tar.xz");
    let directory = std::env::temp_dir().join(format!(
        "ruserbox-foot-oracle-{case}-{}",
        std::process::id()
    ));
    std::fs::create_dir(&directory).expect("create the oracle build directory");
    let directory = OracleDirectory(directory);
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/foot/build_oracle.py");
    let build = Command::new("python3")
        .arg(script)
        .arg(archive)
        .arg(directory.binary())
        .status()
        .expect("build the pinned foot VT transition oracle");
    assert!(build.success());
    directory
}

#[test]
#[ignore = "requires RUSERBOX_FOOT_ARCHIVE, Python 3.11+, and a GNU-compatible C compiler"]
fn matches_pinned_foot_parser_transitions() {
    let oracle = build_oracle("parser");

    for bytes in [
        "ascii\x00\n\r\t\x08\x7f 中文 👩 \u{1f469}\u{200d}\u{1f527} e\u{301}".as_bytes(),
        b"\x1b7\x1b(0\x1b8\x1b[?25$p\x1b[3H\x1b[1;38:2::8:7:6m\x1b[;0H\x1b[5n",
        b"\x1b[1\x07;2H\x1b[1?2HA\x1b[ 1AB\x1bP1:2qdiscard\x1b\\C\x1b_hidden\x1b\\D",
        b"\x1b]2;hi\x07\x1b]2;hi\x1b\\\x1b]2;\xe7\xbb\x88\x08x\x1b\\\x1bP$qm\x1b\\",
        b"\x1bP=1s\x1b\\A\x1bP=2s\x1b\\\x1bP+q544e\x1b\\\x1bPq\x08a\x7f\x1b\\",
        b"\xe7A\xf0\x9f\x1b[6n\x9bB\x1b[1\x18C\x1b[1\x1aD",
    ] {
        let mut parser = Parser::default();
        let mut actual = String::new();
        parser.feed(bytes, |event| trace(&mut actual, event));
        let expected = run_oracle(&oracle.binary(), &[], bytes);
        assert_eq!(actual, expected, "input bytes {bytes:?}");
    }
}

#[test]
#[ignore = "requires RUSERBOX_FOOT_ARCHIVE, Python 3.11+, and a GNU-compatible C compiler"]
fn matches_pinned_foot_dec_special_graphics_substitution() {
    let oracle = build_oracle("graphics");
    let bytes: Vec<_> = (b' '..=b'~').collect();
    let mut terminal = Terminal::new(Dimensions::new(1, bytes.len()).unwrap());
    terminal.feed(b"\x1b(0", |_| {});
    terminal.feed(&bytes, |_| {});

    let mut actual = String::new();
    for cell in terminal.screen().row(0).unwrap() {
        assert_eq!(cell.width(), 1);
        let mut characters = cell.text().chars();
        let glyph = characters.next().expect("a glyph in each printed cell");
        assert_eq!(characters.next(), None);
        trace(&mut actual, Event::Print(glyph));
    }

    let expected = run_oracle(&oracle.binary(), &["--dec-special-graphics"], &bytes);
    assert_eq!(actual, expected);
}

#[test]
#[ignore = "requires RUSERBOX_FOOT_ARCHIVE, Python 3.11+, and a GNU-compatible C compiler"]
fn matches_pinned_foot_cursor_style_reports() {
    let oracle = build_oracle("cursor");
    let parameters = [0, 1, 2, 3, 4, 5, 6, 7, 0];
    let mut terminal = Terminal::new(Dimensions::new(1, 1).unwrap());
    let mut actual = Vec::new();

    for parameter in parameters {
        let command = format!("\x1b[{parameter} q\x1bP$q q\x1b\\");
        terminal.feed(command.as_bytes(), |event| {
            if let TerminalEvent::Reply(bytes) = event {
                actual.extend_from_slice(bytes);
            }
        });
    }

    let expected = run_oracle(&oracle.binary(), &["--cursor-style"], &parameters);
    assert_eq!(actual, expected.as_bytes());
}

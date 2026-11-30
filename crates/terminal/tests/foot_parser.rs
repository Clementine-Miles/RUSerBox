use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ruserbox_terminal::parser::{Event, Parser, Sequence, StringTerminator};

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

impl Drop for OracleDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run_oracle(binary: &Path, bytes: &[u8]) -> String {
    let mut child = Command::new(binary)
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

#[test]
#[ignore = "requires RUSERBOX_FOOT_ARCHIVE, Python 3.11+, and a GNU-compatible C compiler"]
fn matches_pinned_foot_parser_transitions() {
    let archive = std::env::var_os("RUSERBOX_FOOT_ARCHIVE")
        .expect("set RUSERBOX_FOOT_ARCHIVE to foot_1.28.0.orig.tar.xz");
    let directory =
        std::env::temp_dir().join(format!("ruserbox-foot-oracle-{}", std::process::id()));
    std::fs::create_dir(&directory).expect("create the oracle build directory");
    let directory = OracleDirectory(directory);
    let oracle = directory.0.join("foot-vt-oracle");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/foot/build_oracle.py");
    let build = Command::new("python3")
        .arg(script)
        .arg(archive)
        .arg(&oracle)
        .status()
        .expect("build the pinned foot VT transition oracle");
    assert!(build.success());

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
        let expected = run_oracle(&oracle, bytes);
        assert_eq!(actual, expected, "input bytes {bytes:?}");
    }
}

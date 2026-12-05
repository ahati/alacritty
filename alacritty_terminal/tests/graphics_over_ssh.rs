//! End-to-end tests: kitty graphics across a real SSH session.
//!
//! The protocol is purely in-band PTY bytes, so "works over SSH" means
//! the terminal state machine survives byte streams that crossed the
//! SSH-2 transport and arrived in irregular, delayed chunks. These tests
//! prove exactly that:
//!
//! ```text
//!   remote app (on a PTY: emit_graphics.py, or a real `kitten icat`)
//!     ↕  PTY, relayed in irregular slices with delays
//!   mock_sshd.py (paramiko: real SSH-2 transport, mocked auth)
//!     ↕  real SSH-2 connection (encryption, flow control)
//!   /usr/bin/ssh client (BatchMode pubkey auth, forced remote PTY)
//!     ↕  pipes
//!   these tests: feed the received bytes, re-chunked at random 1..=17
//!   byte boundaries, into the real Processor + Term, and write every
//!   reply the terminal produces back into ssh's stdin
//! ```
//!
//! The harness also answers `WindowSizeInfoRequest` (`CSI 14/16/18 t`),
//! which is what the real frontend's event loop does; `kitten icat`
//! refuses to run without the pixel reports.
//!
//! Scenario 1 drives the mock emitter (`tests/ssh_mock/emit_graphics.py`):
//! a file-medium probe that must fail over SSH, a chunked `o=z` direct
//! transmission, and a trickled three-frame animation.
//!
//! Scenario 2 drives the real `kitten icat` binary: over SSH its file
//! medium cannot reach the terminal, so icat's detection must fall back
//! to streaming, and the image must still decode and place.
//!
//! The scripts live in `tests/ssh_mock/`; see the module docs there.

use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

/// Terminal size used by the test terminal, matching the mock PTY.
const COLUMNS: usize = 80;
const LINES: usize = 24;

/// The cell size the harness reports for `CSI 14/16/18 t`, mirroring the
/// fork's own window-size unit test. A real terminal reports its font's
/// metrics; icat only needs consistent numbers.
const TEST_WINDOW_SIZE: WindowSize =
    WindowSize { num_lines: LINES as u16, num_cols: COLUMNS as u16, cell_width: 7, cell_height: 14 };

/// Session deadline: generous for slow CI, still bounded.
const DEADLINE: Duration = Duration::from_secs(60);

/// Encoded 8x6 red-blue PNG the icat test transfers from the "remote".
const TEST_PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAgAAAAGCAMAAADJ2y/JAAAAIGNIUk0AAHomAACAhAAA+gAAAIDoAAB1MAAA6mAAADqYAAAXcJy6UTwAAAASUExURf8AAMwAM5kAZmYAmTMAzAAA/+G8oIsAAAAHdElNRQfqDAUKJxE0x5g2AAAAHElEQVQI12NggAFGKGBgggIGZihgYIECBlYoAAAH8gB5ZggcCgAAAABJRU5ErkJggg==";

/// Records the events a terminal emits.
#[derive(Clone, Default)]
struct Recorder {
    events: Arc<Mutex<Vec<Event>>>,
    /// How many PTY writes were already handed to the remote side, so the
    /// session loop forwards each reply exactly once.
    forwarded: Arc<AtomicUsize>,
}

impl Recorder {
    /// Every PTY write the terminal requested, in order.
    fn pty_writes(&self) -> Vec<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                Event::PtyWrite(text) => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    /// The PTY writes produced since the last call, marking them as sent.
    ///
    /// Re-sending older replies would corrupt the remote client's response
    /// matching: clients like `kitten icat` count on one reply per query.
    fn take_new_pty_writes(&self) -> Vec<String> {
        let events = self.events.lock().unwrap();
        let mut writes: Vec<String> = events
            .iter()
            .filter_map(|event| match event {
                Event::PtyWrite(text) => Some(text.clone()),
                _ => None,
            })
            .collect();
        let total = writes.len();
        let skip = self.forwarded.load(Ordering::Relaxed).min(total);
        self.forwarded.store(total, Ordering::Relaxed);
        writes.drain(..skip);
        writes
    }

    /// The graphics protocol replies alone (`ESC _ G ...`).
    ///
    /// The harness also forwards window-size reports (`ESC [ 4 ; .. t`),
    /// which are PTY writes of a different protocol, and tests that pin
    /// exact graphics reply sequences do not want them mixed in.
    fn graphics_replies(&self) -> Vec<String> {
        self.pty_writes().into_iter().filter(|text| text.starts_with("\x1b_G")).collect()
    }
}

impl EventListener for Recorder {
    fn send_event(&self, event: Event) {
        match event {
            // The real event loop answers pixel/character size reports from
            // the display's metrics; emulate that with the test's numbers.
            Event::WindowSizeInfoRequest(format) => {
                let text = format(TEST_WINDOW_SIZE);
                self.events.lock().unwrap().push(Event::PtyWrite(text));
            },
            event => self.events.lock().unwrap().push(event),
        }
    }
}

/// Build a terminal together with its event recorder.
fn terminal() -> (Term<Recorder>, Recorder) {
    let recorder = Recorder::default();
    let size = TermSize::new(COLUMNS, LINES);
    let term = Term::new(Config::default(), &size, recorder.clone());
    (term, recorder)
}

/// Run the decodes the parser queued and apply their outcomes.
fn settle(term: &mut Term<Recorder>) {
    for job in term.take_graphics_jobs() {
        term.install_graphics(job.decode());
    }
}

/// The text currently on the visible grid.
fn visible_text(term: &Term<Recorder>) -> String {
    let mut text = String::new();
    for line in 0..LINES {
        let row = &term.grid()[Line(line as i32)];
        for column in 0..COLUMNS {
            text.push(row[Column(column)].c);
        }
        text.push('\n');
    }
    text
}

/// Tiny deterministic generator so the simulated packetization is stable.
struct Splitter(u64);

impl Splitter {
    fn next_size(&mut self) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        1 + (self.0 >> 33) as usize % 17
    }
}

/// Re-chunk a received slice the way TCP/SSH packetization would, then run
/// any decodes the parser queued.
fn received_bytes(
    splitter: &mut Splitter,
    term: &mut Term<Recorder>,
    parser: &mut Processor<StdSyncHandler>,
    bytes: &[u8],
) {
    let mut cursor = 0;
    while cursor < bytes.len() {
        let size = splitter.next_size().min(bytes.len() - cursor);
        parser.advance(term, &bytes[cursor..cursor + size]);
        settle(term);
        cursor += size;
    }
}

/// A running mock sshd plus the pieces the tests need to reach it.
struct MockSsh {
    child: Child,
    port: u16,
    key: PathBuf,
    stderr: Option<ChildStderr>,
}

impl Drop for MockSsh {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Generate a throwaway key and start the mock server, returning its port.
///
/// `hide_dir` models the remote filesystem: files the remote app creates
/// there are swept before terminal queries are relayed (see mock_sshd.py).
fn spawn_mock_ssh(tag: &str, hide_remote_fs: bool) -> MockSsh {
    let dir =
        std::env::temp_dir().join(format!("alacritty-ssh-mock-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir for the mock ssh key");

    let key = dir.join("mock_ed25519");
    let generated = Command::new("ssh-keygen")
        .args(["-t", "ed25519", "-N", "", "-q", "-f"])
        .arg(&key)
        .output()
        .expect("run ssh-keygen");
    assert!(
        generated.status.success(),
        "ssh-keygen failed: {}",
        String::from_utf8_lossy(&generated.stderr)
    );

    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let server_path = root.join("tests/ssh_mock/mock_sshd.py");
    let app = root.join("tests/ssh_mock/emit_graphics.py");

    let mut server = Command::new("python3");
    server.arg(&server_path).arg(&key).arg(&app);
    if hide_remote_fs {
        server.env("MOCK_SSH_HIDE_REMOTE_FS", "1");
    }
    let mut child = server
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn python3 (paramiko required)");

    // The server announces its port before accepting connections.
    let mut stdout = child.stdout.take().expect("mock sshd stdout");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut line = Vec::new();
    loop {
        let mut byte = [0u8];
        match stdout.read(&mut byte) {
            Ok(0) | Err(_) => panic!("mock sshd exited before announcing a port"),
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                line.push(byte[0]);
            }
        }
        assert!(Instant::now() < deadline, "mock sshd never announced a port");
    }
    let line = String::from_utf8_lossy(&line);
    let port: u16 = line
        .trim()
        .strip_prefix("PORT ")
        .and_then(|rest| rest.parse().ok())
        .unwrap_or_else(|| panic!("mock sshd announced nothing useful: {line:?}"));

    let stderr = child.stderr.take();
    MockSsh { child, port, key, stderr }
}

/// Surface the mock server's stderr if it misbehaves, without blocking it.
fn drain_mock_stderr(mock: &mut MockSsh) {
    if let Some(mut stderr) = mock.stderr.take() {
        std::thread::spawn(move || {
            let mut sink = Vec::new();
            let _ = stderr.read_to_end(&mut sink);
            let sink = String::from_utf8_lossy(&sink);
            if sink.contains("Traceback") || sink.contains("failed") {
                eprintln!("mock sshd stderr:\n{sink}");
            }
        });
    }
}

/// Build the ssh client for one remote command.
fn ssh_client(mock: &MockSsh, remote_command: &str) -> Command {
    let mut ssh = Command::new("ssh");
    ssh.arg("-p")
        .arg(mock.port.to_string())
        .arg("-i")
        .arg(&mock.key)
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "LogLevel=ERROR",
            "-tt",
        ])
        .arg("tester@127.0.0.1")
        .arg(remote_command);
    ssh.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    ssh
}

/// Everything that happens in one SSH session, from the terminal's view.
struct Session {
    term: Term<Recorder>,
    recorder: Recorder,
    status: std::process::ExitStatus,
    stderr: String,
}

/// Run `remote_command` over the mock SSH session into a real terminal.
fn drive_ssh_session(mock: &MockSsh, remote_command: &str) -> Session {
    let mut ssh =
        ssh_client(mock, remote_command).spawn().expect("spawn the ssh client");

    // Drain ssh's stderr in the background so it cannot block.
    let mut ssh_stderr = ssh.stderr.take().expect("ssh stderr");
    let stderr_thread = std::thread::spawn(move || {
        let mut sink = Vec::new();
        let _ = ssh_stderr.read_to_end(&mut sink);
        String::from_utf8_lossy(&sink).into_owned()
    });

    let (mut term, recorder) = terminal();
    let mut parser = Processor::<StdSyncHandler>::new();
    let mut stdout = ssh.stdout.take().expect("ssh stdout");
    let mut stdin = ssh.stdin.take().expect("ssh stdin");

    let deadline = Instant::now() + DEADLINE;
    let mut splitter = Splitter(0x2545_F491_4F6C_DD1D);
    let mut buffer = [0u8; 4096];

    loop {
        let read = match stdout.read(&mut buffer) {
            Ok(0) => break, // session closed
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => panic!("read from ssh failed: {error}"),
        };

        received_bytes(&mut splitter, &mut term, &mut parser, &buffer[..read]);

        // Forward each PTY write the terminal produced exactly once:
        // graphics replies and window-size reports alike.
        for reply in recorder.take_new_pty_writes() {
            if std::env::var_os("MOCK_SSH_LOG_UP").is_some() {
                eprintln!("FORWARDING: {reply:?}");
            }
            if let Err(error) = stdin.write_all(reply.as_bytes()) {
                eprintln!("FORWARD FAILED: {error}");
            }
        }
        if let Err(error) = stdin.flush() {
            eprintln!("FLUSH FAILED: {error}");
        }

        assert!(Instant::now() < deadline, "ssh session did not finish in time");
    }

    settle(&mut term);

    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        match ssh.try_wait().expect("wait for ssh") {
            Some(status) => break status,
            None => {
                assert!(Instant::now() < deadline, "ssh did not exit after EOF");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    };

    let stderr = stderr_thread.join().unwrap_or_default();
    Session { term, recorder, status, stderr }
}

#[test]
fn kitty_graphics_survive_an_ssh_session() {
    let mut mock = spawn_mock_ssh("emitter", false);
    drain_mock_stderr(&mut mock);

    let app = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ssh_mock/emit_graphics.py");
    let session = drive_ssh_session(&mock, &format!("python3 {}", app.display()));

    assert!(
        session.status.success(),
        "remote app failed: ssh exited with {}; stderr: {}",
        session.status,
        session.stderr
    );

    let replies = session.recorder.graphics_replies();
    assert_eq!(
        replies,
        vec![
            // The kitten-icat-style file probe fails: the file lives on the
            // remote filesystem, invisible to the terminal's machine.
            "\x1b_Gi=10;EBADF:Failed to read image file\x1b\\".to_owned(),
            // The chunked o=z direct transmission lands once, at the end.
            "\x1b_Gi=42;OK\x1b\\".to_owned(),
            // Animation frames acknowledge with the frame they landed on.
            "\x1b_Gi=7;OK\x1b\\".to_owned(),
            "\x1b_Gi=7,r=2;OK\x1b\\".to_owned(),
            "\x1b_Gi=7,r=3;OK\x1b\\".to_owned(),
        ],
        "terminal replies across ssh"
    );
    // `a=a` playback control is silent on success: nothing else arrived.
    assert_eq!(replies.len(), 5, "unexpected extra replies over ssh");

    // The chunked image and the animation's root frame were both placed.
    assert_eq!(session.term.graphics().placements().len(), 2, "placements over ssh");

    // Images get internal ids in transmit order: 42 first, then 7.
    let chunked = session.term.graphics().image(1).unwrap();
    assert_eq!(chunked.frames().len(), 1);
    assert_eq!(chunked.frames()[0].pixels.len(), 32, "4x2 RGBA decoded over ssh");
    let animation = session.term.graphics().image(2).unwrap();
    assert_eq!(animation.frames().len(), 3, "all animation frames arrived");
    let animation_bytes: usize = animation.frames().iter().map(|f| f.pixels.len()).sum();
    assert_eq!(animation_bytes, 12, "three 1x1 RGBA frames");

    // Ordinary terminal I/O flowed through the session too.
    let text = visible_text(&session.term);
    assert!(text.contains("PHASE2-DONE"), "chunked-transmission marker missing");
    assert!(text.contains("PHASE3-DONE"), "animation marker missing");
    assert!(
        text.contains("falling back to direct"),
        "the remote app's fallback note is missing"
    );

    let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!(
        "alacritty-ssh-mock-{}-emitter",
        std::process::id()
    )));
}

#[test]
fn kitten_icat_over_ssh() {
    // The image icat reads lives in a directory that models the remote
    // filesystem. The mock server sweeps shared-memory transfer objects
    // before relaying terminal queries, so neither icat's t=t probe file
    // nor its t=s probe object is ever visible to the terminal: the same
    // situation as a real SSH session, where the terminal cannot read
    // files that exist only on the remote host. (kitty backs both probe
    // media with /dev/shm objects named kitty-tty-graphics-protocol-* and
    // icat-*.)
    let remote_work = "/root/alacritty-icat-remote";
    std::fs::create_dir_all(remote_work).expect("create the mock remote work dir");
    let image = Path::new(remote_work).join("test.png");
    use base64::Engine as _;
    let png = base64::engine::general_purpose::STANDARD
        .decode(TEST_PNG_BASE64)
        .expect("decode the embedded test PNG");
    std::fs::write(&image, &png).expect("write the test image");

    let mut mock = spawn_mock_ssh("icat", true);
    drain_mock_stderr(&mut mock);

    // icat's own detection probes the terminal for the file medium
    // (`a=q,t=t`) and the shared-memory medium (`a=q,t=s`). Over SSH both
    // probes must fail, and icat must fall back to streaming the image.
    let session = drive_ssh_session(
        &mock,
        &format!(
            "/usr/bin/env TMPDIR={remote_work} /usr/bin/kitten icat --detection-timeout=2 {}",
            image.display()
        ),
    );

    assert!(
        session.status.success(),
        "kitten icat failed: ssh exited with {}; stderr: {}; writes: {:#?}; grid:\n{}",
        session.status,
        session.stderr,
        session.recorder.pty_writes(),
        visible_text(&session.term)
    );
    assert!(
        !session.stderr.contains("Error"),
        "icat reported an error: {}",
        session.stderr
    );

    // Both file-system media were rejected, exactly as over a real SSH
    // session where the image file exists on the remote disk alone.
    let replies = session.recorder.graphics_replies();
    let rejected = replies
        .iter()
        .filter(|reply| reply.contains("EBADF:Failed to read image file"))
        .count();
    assert!(
        rejected >= 2,
        "the file and shm probes were not both rejected: {replies:?}"
    );

    // The image arrived some other way and was decoded and placed.
    assert_eq!(
        session.term.graphics().placements().len(),
        1,
        "icat's image was not placed; replies: {replies:?}"
    );
    let placed = session
        .term
        .graphics()
        .image(1)
        .unwrap_or_else(|| panic!("icat's image missing; replies: {replies:?}"));
    let pixels = &placed.frames()[0].pixels;
    // The fork's PNG decoder preserves the source format: this opaque PNG
    // decodes to RGB (other PNGs decode to RGBA), so either width is fine.
    let decoded = pixels.len();
    assert!(
        decoded == 8 * 6 * 3 || decoded == 8 * 6 * 4,
        "the 8x6 PNG decoded to an unexpected pixel size: {decoded}"
    );

    let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!(
        "alacritty-ssh-mock-{}-icat",
        std::process::id()
    )));
    let _ = std::fs::remove_file(&image);
}

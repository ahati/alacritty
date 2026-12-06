//! Resize regression tests: where do image placements end up after a window
//! resize, relative to the text they were drawn over?
//!
//! Kitty semantics: an image is anchored to the cell it was placed at and must
//! stay glued to it as the grid scrolls. The same must hold across a resize —
//! otherwise the image "repositions itself erroneously" when the window is
//! resized after `kitten icat`.

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, GridCell};
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::Processor;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;

const COLUMNS: usize = 20;
const LINES: usize = 10;

#[derive(Clone, Default)]
struct Recorder;

impl EventListener for Recorder {
    fn send_event(&self, _event: Event) {}
}

fn terminal(history: usize) -> (Term<Recorder>, Recorder) {
    let recorder = Recorder::default();
    let config = Config { scrolling_history: history, ..Config::default() };
    let term = Term::new(config, &TermSize::new(COLUMNS, LINES), recorder.clone());
    (term, recorder)
}

fn feed(term: &mut Term<Recorder>, parser: &mut Processor, bytes: &[u8]) {
    parser.advance(term, bytes);
    for job in term.take_graphics_jobs() {
        term.install_graphics(job.decode());
    }
}

/// Transmit a 1x1-pixel image and display it at the cursor (`a=T`).
fn transmit(image_id: u32) -> Vec<u8> {
    let payload = BASE64.encode([255u8; 4]);
    format!("\x1b_Gf=32,s=1,v=1,a=T,i={image_id};{payload}\x1b\\").into_bytes()
}

/// Place a marker character at (row, col) (1-based) and put a 1x1 image on
/// exactly that cell.
fn place_marker_and_image(term: &mut Term<Recorder>, parser: &mut Processor, row: usize, col: usize) {
    feed(term, parser, format!("\x1b[{row};{col}HZ").as_bytes());
    feed(term, parser, b"\x1b[1D");
    feed(term, parser, &transmit(1));
}

/// Locate the marker character anywhere in the buffer (scrollback included).
fn find_marker(term: &Term<Recorder>, marker: char) -> Option<Point> {
    let grid = term.grid();
    let topmost = grid.topmost_line().0;
    for line in topmost..grid.screen_lines() as i32 {
        for column in 0..grid.columns() {
            if grid[Line(line)][Column(column)].c == marker {
                return Some(Point::new(Line(line), Column(column)));
            }
        }
    }
    None
}

fn anchor_of(term: &Term<Recorder>) -> Point {
    term.graphics().placements().first().map(|p| p.anchor).unwrap_or_else(|| {
        panic!("the image placement was dropped entirely")
    })
}

fn report(label: &str, term: &Term<Recorder>, marker: char) {
    let marker_pos = find_marker(term, marker);
    let anchor = anchor_of(term);
    println!(
        "{label}: marker '{marker}' at {marker_pos:?}, image anchor at {anchor:?}, \
         display_offset={}, history={}",
        term.grid().display_offset(),
        term.history_size(),
    );
}

/// Grow the window with NO scrollback: content must not shift relative to its
/// anchor, whichever way the grid implements it.
#[test]
fn grow_no_history_marker_vs_anchor() {
    let (mut term, _recorder) = terminal(0);
    let mut parser = Processor::new();

    place_marker_and_image(&mut term, &mut parser, 6, 6);
    report("before grow", &term, 'Z');
    assert_eq!(find_marker(&term, 'Z'), Some(anchor_of(&term)));

    term.resize(TermSize::new(COLUMNS, LINES + 10));
    report("after grow (no history)", &term, 'Z');
    let marker_pos = find_marker(&term, 'Z').expect("marker must survive");
    let anchor = anchor_of(&term);
    assert_eq!(marker_pos, anchor, "image must stay glued to its cell across a height resize");
}

/// Grow the window with real scrollback: history is pulled back into view.
#[test]
fn grow_with_history_marker_vs_anchor() {
    let (mut term, _recorder) = terminal(10_000);
    let mut parser = Processor::new();

    // Print 16 lines on a 10-row screen: 7 lines end up in real scrollback
    // and the cursor sits on the bottom screen row.
    feed(&mut term, &mut parser, b"\r\n".repeat(16).as_slice());
    place_marker_and_image(&mut term, &mut parser, 10, 2);

    report("before grow (history)", &term, 'Z');
    assert_eq!(find_marker(&term, 'Z'), Some(anchor_of(&term)));

    term.resize(TermSize::new(COLUMNS, LINES + 4));
    report("after grow (with history)", &term, 'Z');
    let marker_pos = find_marker(&term, 'Z').expect("marker must survive");
    let anchor = anchor_of(&term);
    assert_eq!(marker_pos, anchor, "image must stay glued to its cell across a height resize");
}

/// Shrink the window so far that the cursor is forced to scroll.
#[test]
fn shrink_forced_scroll_marker_vs_anchor() {
    let (mut term, _recorder) = terminal(10_000);
    let mut parser = Processor::new();

    // Cursor on the last screen row (row 10, 1-based), image + marker there.
    place_marker_and_image(&mut term, &mut parser, 10, 6);

    report("before shrink", &term, 'Z');
    assert_eq!(find_marker(&term, 'Z'), Some(anchor_of(&term)));

    term.resize(TermSize::new(COLUMNS, LINES - 3));
    report("after shrink (forced scroll)", &term, 'Z');
    let marker_pos = find_marker(&term, 'Z').expect("marker must survive");
    let anchor = anchor_of(&term);
    assert_eq!(marker_pos, anchor, "image must stay glued to its cell across a height resize");
}

/// Shrink the window without forcing a scroll.
#[test]
fn shrink_marker_vs_anchor() {
    let (mut term, _recorder) = terminal(10_000);
    let mut parser = Processor::new();

    place_marker_and_image(&mut term, &mut parser, 6, 6);
    report("before shrink", &term, 'Z');
    assert_eq!(find_marker(&term, 'Z'), Some(anchor_of(&term)));

    term.resize(TermSize::new(COLUMNS, LINES - 3));
    report("after shrink", &term, 'Z');
    let marker_pos = find_marker(&term, 'Z').expect("marker must survive");
    let anchor = anchor_of(&term);
    assert_eq!(marker_pos, anchor, "image must stay glued to its cell across a height resize");
}

/// Widen the window: the fork keeps placements across a column change.
#[test]
fn widen_marker_vs_anchor() {
    let (mut term, _recorder) = terminal(10_000);
    let mut parser = Processor::new();

    place_marker_and_image(&mut term, &mut parser, 6, 6);
    report("before widen", &term, 'Z');
    assert_eq!(find_marker(&term, 'Z'), Some(anchor_of(&term)));

    term.resize(TermSize::new(COLUMNS + 10, LINES));
    report("after widen", &term, 'Z');
    let marker_pos = find_marker(&term, 'Z').expect("marker must survive");
    let anchor = anchor_of(&term);
    assert_eq!(marker_pos, anchor, "image must stay glued to its cell across a width resize");
}

/// Narrow the window so a line ABOVE the image wraps, pushing the image's row
/// down one line (reflow moves lines; anchors must follow).
#[test]
fn narrow_reflow_marker_vs_anchor() {
    let (mut term, _recorder) = terminal(10_000);
    let mut parser = Processor::new();

    // Row 2 (1-based): 40 chars on a 20-col row wraps into rows 2-3.
    feed(&mut term, &mut parser, b"\x1b[2;1H");
    feed(&mut term, &mut parser, b"ABCDEFGHIJKLMNOPQRSTUVWX".repeat(2).as_slice());
    // Marker + image on row 5 (1-based), one full row below the wrapped text.
    place_marker_and_image(&mut term, &mut parser, 5, 5);

    report("before narrow", &term, 'Z');
    assert_eq!(
        find_marker(&term, 'Z'),
        Some(anchor_of(&term)),
        "setup: image must cover the marker"
    );

    term.resize(TermSize::new(10, LINES));
    report("after narrow (reflow)", &term, 'Z');
    let marker_pos = find_marker(&term, 'Z').expect("marker must survive");
    let anchor = anchor_of(&term);
    println!(
        "delta: marker line moved by {}, anchor line moved by {}",
        marker_pos.line.0 - 4,
        anchor.line.0 - 4,
    );
    assert_eq!(marker_pos, anchor, "image must stay glued to its cell across a reflow");
}

//! `lcdd bench`: measures serial throughput and per-command overhead of the display
//! in portrait and landscape, with two ways of writing a bitmap:
//!   split    = header in its own write(), payload in chunks of width*8 bytes (as Python does)
//!   combined = header + payload in one buffer, written at once
//!              (timing only: the device does not draw this data, docs/DESIGN.md §10.3)

use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::proto::{self, HEADER_LEN, Orientation, Rect};
use crate::serial::Port;

/// How a bitmap is written (see the module documentation).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Split,
    Combined,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Mode::Split => "split",
            Mode::Combined => "combined",
        }
    }
}

/// One measured test: `count` bitmaps of `w` x `h` pixels.
struct Case {
    name: &'static str,
    w: u16,
    h: u16,
    count: usize,
}

/// Bytes and time per operation of one case.
struct Sample {
    bytes_per_op: f64,
    secs_per_op: f64,
}

/// Runs the benchmark on `device` and prints the results to standard output.
pub fn run(device: &Path, brightness: u8) -> io::Result<()> {
    let mut port = Port::open(device)?;

    hello(&mut port)?;

    port.write_all(&proto::screen_on())?;
    // brightness is validated by the CLI parser
    port.write_all(&proto::brightness(brightness).expect("brightness 0..100"))?;

    for orientation in [Orientation::Portrait, Orientation::Landscape] {
        bench_orientation(&mut port, orientation)?;
    }

    // leave the display in portrait, black
    set_orientation(&mut port, Orientation::Portrait)?;
    fill(&mut port, Orientation::Portrait, proto::rgb565(0, 0, 0))?;
    port.drain()?;
    Ok(())
}

/// Measures every case in both write modes in orientation `o` and prints the results.
fn bench_orientation(port: &mut Port, o: Orientation) -> io::Result<()> {
    let (dw, dh) = o.size();
    set_orientation(port, o)?;
    fill(port, o, proto::rgb565(0, 0, 0))?;
    port.drain()?;

    let cases = [
        Case { name: "full frame", w: dw, h: dh, count: 6 },
        Case { name: "strip Wx32", w: dw, h: 32, count: 20 },
        Case { name: "strip Wx4", w: dw, h: 4, count: 100 },
        Case { name: "block 32x32", w: 32, h: 32, count: 150 },
        Case { name: "block 8x8", w: 8, h: 8, count: 400 },
        Case { name: "pixel 1x1", w: 1, h: 1, count: 1000 },
    ];

    println!();
    println!("== {o:?} {dw}x{dh} ==");
    println!(
        "{:<9} {:<12} {:>6} {:>10} {:>9} {:>10} {:>10}",
        "mode", "case", "ops", "bytes", "time s", "ms/op", "kB/s"
    );

    for mode in [Mode::Split, Mode::Combined] {
        let mut samples = Vec::new();
        for (i, case) in cases.iter().enumerate() {
            let (elapsed, bytes) = run_case(port, o, case, mode, i)?;
            let secs = elapsed.as_secs_f64();
            println!(
                "{:<9} {:<12} {:>6} {:>10} {:>9.3} {:>10.3} {:>10.1}",
                mode.name(),
                case.name,
                case.count,
                bytes,
                secs,
                secs * 1e3 / case.count as f64,
                bytes as f64 / secs / 1e3
            );
            samples
                .push(Sample { bytes_per_op: bytes as f64 / case.count as f64, secs_per_op: secs / case.count as f64 });
        }
        report_fit(mode, &samples);
    }
    Ok(())
}

/// Sends `case.count` bitmaps and returns (elapsed incl. final drain, bytes written).
fn run_case(port: &mut Port, o: Orientation, case: &Case, mode: Mode, seed: usize) -> io::Result<(Duration, usize)> {
    let (dw, dh) = o.size();
    let cols = usize::from(dw / case.w);
    let rows = usize::from(dh / case.h);

    // two alternating colors, payloads prepared before timing
    let palette = [
        [proto::rgb565(255, 0, 0), proto::rgb565(0, 255, 0), proto::rgb565(0, 0, 255)],
        [proto::rgb565(255, 255, 0), proto::rgb565(0, 255, 255), proto::rgb565(255, 0, 255)],
    ];
    let pixels = usize::from(case.w) * usize::from(case.h);
    let payloads: Vec<Vec<u8>> = palette.iter().map(|p| solid(p[seed % 3], pixels)).collect();

    let mut ops = Vec::with_capacity(case.count);
    for i in 0..case.count {
        let x = (i % cols) as u16 * case.w;
        let y = ((i / cols) % rows) as u16 * case.h;
        let rect = Rect::new(x, y, case.w, case.h, (dw, dh)).expect("rectangle inside the display");
        let payload = &payloads[(i / (cols * rows)) % 2];
        let buf = match mode {
            Mode::Split => Vec::new(),
            Mode::Combined => [&rect.bitmap_header()[..], payload].concat(),
        };
        ops.push((rect, buf));
    }

    port.drain()?;
    let start = Instant::now();
    let mut bytes = 0;
    for (i, (rect, combined)) in ops.iter().enumerate() {
        match mode {
            Mode::Split => {
                let payload = &payloads[(i / (cols * rows)) % 2];
                port.write_all(&rect.bitmap_header())?;
                port.write_chunked(payload, chunk_len(dw))?;
                bytes += HEADER_LEN + payload.len();
            }
            Mode::Combined => {
                port.write_all(combined)?;
                bytes += combined.len();
            }
        }
    }
    port.drain()?;
    Ok((start.elapsed(), bytes))
}

/// Least squares fit secs_per_op = a + b * bytes_per_op.
/// b = time per byte (1/throughput), a = fixed time per command, a/b = overhead in bytes.
fn report_fit(mode: Mode, s: &[Sample]) {
    let n = s.len() as f64;
    let mx = s.iter().map(|v| v.bytes_per_op).sum::<f64>() / n;
    let my = s.iter().map(|v| v.secs_per_op).sum::<f64>() / n;
    let sxx: f64 = s.iter().map(|v| (v.bytes_per_op - mx).powi(2)).sum();
    let sxy: f64 = s.iter().map(|v| (v.bytes_per_op - mx) * (v.secs_per_op - my)).sum();
    let b = sxy / sxx;
    let a = my - b * mx;
    println!(
        "{:<9} fit:    throughput {:.1} kB/s, per-command {:.3} ms, overhead {:.0} B",
        mode.name(),
        1.0 / b / 1e3,
        a * 1e3,
        a / b
    );

    // direct estimate: throughput from full frames (first case), fixed cost from 1x1 pixels (last case)
    let (full, px) = (&s[0], &s[s.len() - 1]);
    let secs_per_byte = full.secs_per_op / full.bytes_per_op;
    let cmd_secs = px.secs_per_op - px.bytes_per_op * secs_per_byte;
    println!(
        "{:<9} direct: throughput {:.1} kB/s, per-command {:.3} ms, overhead {:.0} B",
        mode.name(),
        1.0 / secs_per_byte / 1e3,
        cmd_secs * 1e3,
        cmd_secs / secs_per_byte
    );
}

/// HELLO: identifies the sub-revision; prints the reply and its latency.
pub(crate) fn hello(port: &mut Port) -> io::Result<()> {
    port.write_all(&proto::hello())?;
    let t0 = Instant::now();
    let mut reply = [0u8; HEADER_LEN];
    let n = port.read_timeout(&mut reply)?;
    let hello_ms = t0.elapsed().as_secs_f64() * 1e3;
    port.flush_input()?;
    let ident = proto::sub_revision(&reply[..n]).unwrap_or("unknown");
    println!("HELLO reply: {} ({n} B, {hello_ms:.1} ms) -> {ident}", hex(&reply[..n]));
    Ok(())
}

/// SET_ORIENTATION, then `tcdrain()`.
pub(crate) fn set_orientation(port: &mut Port, o: Orientation) -> io::Result<()> {
    port.write_all(&proto::set_orientation(o))?;
    port.drain()
}

/// A full frame of one color, split writes (`Mode::Split`).
pub(crate) fn fill(port: &mut Port, o: Orientation, color: u16) -> io::Result<()> {
    let (w, h) = o.size();
    let rect = Rect::new(0, 0, w, h, (w, h)).expect("full-screen rectangle");
    port.write_all(&rect.bitmap_header())?;
    port.write_chunked(&solid(color, rect.pixels()), chunk_len(w))
}

/// Payload chunk of the split mode for a display `width` pixels wide: 8 rows, as Python does.
fn chunk_len(width: u16) -> usize {
    usize::from(width) * 8
}

/// RGB565 payload of `pixels` pixels of one color.
fn solid(color: u16, pixels: usize) -> Vec<u8> {
    color.to_le_bytes().repeat(pixels)
}

/// Bytes as upper-case hex, separated by spaces.
fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
}

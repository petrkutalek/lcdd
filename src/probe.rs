//! `lcdd probe`: interactive checks of behavior the protocol source does not document.
//! The user watches the display and answers each question; a summary is printed at the end.
//!
//! Questions answered:
//!   1. Does SCREEN_OFF switch the backlight off completely?
//!   2. Does the device accept (and keep) a bitmap sent while the screen is off?
//!   3. Does brightness 0 % switch the backlight off, or only dim it?
//!   4. Is a bitmap drawn when its payload is written in one piece (header still separate)?
//!   5. Is a bitmap drawn when header and payload are written in one write()?
//!      Run last: if the device does not understand it, it may need a replug afterwards.

use std::io::{self, BufRead, Write};
use std::path::Path;

use crate::bench::{fill, hello, set_orientation};
use crate::proto::{self, Orientation, Rect};
use crate::serial::Port;

const BLUE: u16 = proto::rgb565(0, 0, 255);
const RED: u16 = proto::rgb565(255, 0, 0);
const BLACK: u16 = proto::rgb565(0, 0, 0);
const GREEN: u16 = proto::rgb565(0, 255, 0);
const YELLOW: u16 = proto::rgb565(255, 255, 0);

/// Runs the interactive checks on `device`; questions and the summary go to standard output.
pub fn run(device: &Path, brightness: u8) -> io::Result<()> {
    let mut port = Port::open(device)?;
    let mut input = io::stdin().lock();
    let mut answers: Vec<(&str, String)> = Vec::new();
    // brightness is validated by the CLI parser
    let level = proto::brightness(brightness).expect("brightness 0..100");

    hello(&mut port)?;

    // step 0: known visible state
    port.write_all(&proto::screen_on())?;
    port.write_all(&level)?;
    set_orientation(&mut port, Orientation::Portrait)?;
    fill(&mut port, Orientation::Portrait, BLUE)?;
    port.drain()?;
    answers.push(("display blue after start", ask(&mut input, "Step 0: the display should be BLUE. Is it? [y/n]")?));

    // step 1: SCREEN_OFF
    port.write_all(&proto::screen_off())?;
    port.drain()?;
    answers.push((
        "SCREEN_OFF result",
        ask(
            &mut input,
            "Step 1: SCREEN_OFF sent. Is the display [d]ark (backlight off), [l]it but black, or [u]nchanged blue?",
        )?,
    ));

    // step 2: bitmap while off, then SCREEN_ON
    fill(&mut port, Orientation::Portrait, RED)?;
    port.drain()?;
    answers.push((
        "while off, after red bitmap",
        ask(&mut input, "Step 2a: a RED frame was sent while off. Does the display still look off? [y/n]")?,
    ));
    port.write_all(&proto::screen_on())?;
    port.drain()?;
    answers.push((
        "after SCREEN_ON",
        ask(&mut input, "Step 2b: SCREEN_ON sent. Is the display [r]ed, [b]lue, [w]hite or [o]ther?")?,
    ));

    // step 3: brightness 0 %
    fill(&mut port, Orientation::Portrait, BLUE)?;
    port.write_all(&proto::brightness(0).expect("brightness 0..100"))?;
    port.drain()?;
    answers.push((
        "brightness 0 %",
        ask(&mut input, "Step 3: BLUE frame at brightness 0 %. Is the display [d]ark or [v]isible but dim?")?,
    ));

    port.write_all(&level)?;
    fill(&mut port, Orientation::Portrait, BLACK)?;
    port.drain()?;

    let (w, h) = Orientation::Portrait.size();
    let full = Rect::new(0, 0, w, h, (w, h)).expect("full-screen rectangle");

    // step 4: header separate, payload in one write()
    port.write_all(&full.bitmap_header())?;
    port.write_all(&YELLOW.to_le_bytes().repeat(full.pixels()))?;
    port.drain()?;
    answers.push((
        "payload in one write",
        ask(
            &mut input,
            "Step 4: YELLOW frame, header separate, payload in one write. Is the display [y]ellow, [b]lack or [o]ther?",
        )?,
    ));

    // step 5: header + payload in one write()
    let combined = [&full.bitmap_header()[..], &GREEN.to_le_bytes().repeat(full.pixels())].concat();
    port.write_all(&combined)?;
    port.drain()?;
    answers.push((
        "header+payload in one write",
        ask(
            &mut input,
            "Step 5: GREEN frame, header and payload in one write. \
             Is the display [g]reen, [y]ellow (unchanged) or [o]ther?",
        )?,
    ));

    // restore: black screen (may not work if step 5 confused the device; replug then)
    fill(&mut port, Orientation::Portrait, BLACK)?;
    port.drain()?;

    println!();
    println!("== probe summary ==");
    for (q, a) in &answers {
        println!("{q:<30} {a}");
    }
    Ok(())
}

/// Prints `question` and returns the answer, trimmed.
fn ask(input: &mut impl BufRead, question: &str) -> io::Result<String> {
    print!("{question} ");
    io::stdout().flush()?;
    let mut line = String::new();
    input.read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

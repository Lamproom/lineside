//! Runs tesseract over a picture and gives back its text.

use anyhow::{Result, anyhow, bail};
use lineside_core::frame::Image;
use lineside_core::ocr;
use std::io::Write;
use std::process::{Command, Stdio};

/// The error says tesseract could not be started at all (not installed),
/// rather than that it failed on one picture.
pub fn missing(e: &anyhow::Error) -> bool {
    e.to_string().starts_with(CANNOT_RUN)
}

const CANNOT_RUN: &str = "cannot run tesseract";

fn run_tesseract(img: &Image, idle: bool, extra_args: &[&str]) -> Result<String> {
    let gray = ocr::prep(img);
    let input = ocr::pgm(&gray);
    drop(gray);
    let mut cmd = if idle {
        let mut c = Command::new("nice");
        c.args(["-n", "19", "tesseract"]);
        c
    } else {
        Command::new("tesseract")
    };
    let mut child = cmd
        .args(["stdin", "stdout"])
        .args(extra_args)
        // One thread: a shot's text is not worth every core.
        .env("OMP_THREAD_LIMIT", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| anyhow!("{CANNOT_RUN} ({e}); install tesseract and tesseract-data-eng"))?;
    let mut stdin = child.stdin.take().expect("piped");
    // Written on a thread: tesseract may start answering before it has
    // read everything.
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let out = child.wait_with_output()?;
    let _ = writer.join();
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        let said = said
            .lines()
            .rfind(|l| !l.starts_with("Estimating resolution"))
            .unwrap_or("");
        bail!("tesseract failed: {}", said.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The text in `img`, tidied; empty when there is none. `idle` runs
/// tesseract at the lowest CPU priority, for reading the shelf in the
/// background.
pub fn read(img: Image, idle: bool) -> Result<String> {
    Ok(ocr::tidy(&run_tesseract(&img, idle, &[])?))
}

/// The tidied text and per-word bounding boxes in `img` (in original shot
/// pixels), via `tesseract stdin stdout tsv`. Fails when tesseract omits the
/// TSV header so callers never cache zero words silently.
pub fn read_words(img: &Image, idle: bool) -> Result<(String, Vec<ocr::Word>)> {
    let tsv = run_tesseract(img, idle, &["tsv"])?;
    ocr::parse_tsv_strict(&tsv, img.width, img.height)
        .ok_or_else(|| anyhow!("tesseract did not return TSV output"))
}

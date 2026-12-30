//! Runs tesseract over a picture and gives back its text.

use anyhow::{Result, anyhow, bail};
use lineside_core::frame::Image;
use lineside_core::ocr::{self, Gray, Strip, Word};
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The error says tesseract could not be started at all (not installed),
/// rather than that it failed on one picture.
pub fn missing(e: &anyhow::Error) -> bool {
    e.to_string().starts_with(CANNOT_RUN)
}

const CANNOT_RUN: &str = "cannot run tesseract";
/// The longest a shot waits to be read before it is withheld.
const LIMIT: Duration = Duration::from_secs(20);
/// The same in the background, where tesseract only gets spare CPU.
const IDLE_LIMIT: Duration = Duration::from_secs(300);
/// Strips read side by side, at most.
const MOST: usize = 8;

fn run_tesseract(input: Vec<u8>, idle: bool, args: &[&str], until: Instant) -> Result<String> {
    let mut cmd = Command::new("tesseract");
    cmd.args(["stdin", "stdout"])
        .args(args)
        // One thread each: the strips are what runs side by side.
        .env("OMP_THREAD_LIMIT", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if idle {
        // Not through `nice`, which starts whether tesseract is there or not.
        // SAFETY: setpriority is async-signal-safe and touches only the child.
        unsafe {
            cmd.pre_exec(|| {
                libc::setpriority(libc::PRIO_PROCESS, 0, 19);
                Ok(())
            });
        }
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| anyhow!("{CANNOT_RUN} ({e}); install tesseract and tesseract-data-eng"))?;
    // Each pipe on a thread: tesseract may start answering before it has
    // read everything, and one that hangs is given up below.
    let mut stdin = child.stdin.take().expect("piped");
    std::thread::spawn(move || stdin.write_all(&input));
    let mut stderr = child.stderr.take().expect("piped");
    let errors = std::thread::spawn(move || {
        let mut said = vec![];
        let _ = stderr.read_to_end(&mut said);
        said
    });
    let mut stdout = child.stdout.take().expect("piped");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut out = vec![];
        let _ = stdout.read_to_end(&mut out);
        let _ = tx.send(out);
    });
    let Ok(out) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) else {
        let _ = child.kill();
        let _ = child.wait();
        bail!("tesseract took too long");
    };
    if !child.wait()?.success() {
        let said = errors.join().unwrap_or_default();
        let said = String::from_utf8_lossy(&said);
        let said = said
            .lines()
            .rfind(|l| !l.starts_with("Estimating resolution"))
            .unwrap_or("");
        bail!("tesseract failed: {}", said.trim());
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// The text in `img`, tidied; empty when there is none.
pub fn read(img: Image) -> Result<String> {
    let g = ocr::gray(&img);
    let [strip] = &ocr::strips(&g, 1)[..] else {
        // Light and dark parts: no one reading has it all.
        return Ok(read_words(&img, false)?.0);
    };
    drop(img);
    // One strip and one way up: tesseract lays out its own text.
    let input = ocr::pgm(&ocr::prep(&g, strip));
    let text = run_tesseract(input, false, &[], Instant::now() + LIMIT)?;
    Ok(ocr::tidy(&text))
}

fn read_strip(g: &Gray, s: &Strip, idle: bool, until: Instant) -> Result<Vec<Word>> {
    let input = ocr::pgm(&ocr::prep(g, s));
    let tsv = run_tesseract(input, idle, &["tsv"], until)?;
    ocr::parse_tsv(&tsv, g.width, g.height, s)
        .ok_or_else(|| anyhow!("tesseract did not return TSV output"))
}

/// The tidied text and per-word bounding boxes in `img` (in original shot
/// pixels), read in strips: side by side while a shot waits, one at a time
/// at the lowest CPU priority when `idle`. Fails when any strip does, or
/// when tesseract omits the TSV header, so callers never cache too few
/// words silently.
pub fn read_words(img: &Image, idle: bool) -> Result<(String, Vec<Word>)> {
    let g = ocr::gray(img);
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    let most = (cores / 2).clamp(1, MOST);
    let strips = ocr::strips(&g, most as u32);
    let until = Instant::now() + if idle { IDLE_LIMIT } else { LIMIT };
    let workers = if idle { 1 } else { most.min(strips.len()) };
    let next = Mutex::new(0..strips.len());
    let read = Mutex::new(vec![]);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let Some(i) = next.lock().unwrap_or_else(|e| e.into_inner()).next() else {
                        return;
                    };
                    let words = read_strip(&g, &strips[i], idle, until);
                    read.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push((i, words));
                }
            });
        }
    });
    let mut read = read.into_inner().unwrap_or_else(|e| e.into_inner());
    read.sort_by_key(|(i, _)| *i);
    let read = read
        .into_iter()
        .map(|(i, words)| Ok((strips[i].clone(), words?)))
        .collect::<Result<Vec<_>>>()?;
    Ok(ocr::merge(&g, read))
}

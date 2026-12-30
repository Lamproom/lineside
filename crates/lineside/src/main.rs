//! `lineside`: the screenshot daemon, the CLI and the waybar module.

mod broker;
mod capture;
mod cli;
#[cfg(target_os = "linux")]
mod clipboard;
mod clock;
mod daemon;
mod ocr;
#[cfg(target_os = "linux")]
mod portal;
#[cfg(target_os = "linux")]
mod screencopy;
mod signals;
mod tidy;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `lineside ls | head` should end quietly. The daemon and the portal
    // keep Rust's ignored SIGPIPE: a peer that goes away must not kill them.
    if !matches!(args.first().map(String::as_str), Some("daemon" | "portal")) {
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        }
    }
    let code = match cli::run(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("lineside: {e:#}");
            1
        }
    };
    std::process::exit(code);
}

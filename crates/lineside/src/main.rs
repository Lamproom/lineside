//! `lineside`: the screenshot daemon, the CLI and the waybar module.

mod broker;
mod capture;
mod cli;
mod daemon;
mod ocr;
mod tidy;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `lineside ls | head` should end quietly. The daemon keeps Rust's
    // ignored SIGPIPE: a board or bar that goes away must not kill it.
    if !matches!(args.first().map(String::as_str), Some("daemon")) {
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

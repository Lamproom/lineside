//! `lineside-board`: Lineside's drawer and its picker. One GTK process draws
//! both, from the daemon's snapshots and picks: the drawer from the bar like
//! every Lamproom drawer, the picker over every monitor.

#![cfg_attr(not(target_os = "linux"), allow(unused))]

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("lineside-board is the Linux (Wayland layer-shell) drawer and picker");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
mod act;
#[cfg(target_os = "linux")]
mod annotate;
#[cfg(target_os = "linux")]
mod drawer;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod picker;
#[cfg(target_os = "linux")]
mod pin;

#[cfg(target_os = "linux")]
fn main() -> gtk::glib::ExitCode {
    linux::main()
}

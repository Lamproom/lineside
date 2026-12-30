//! Everything Lineside knows that is not a window or a socket thread: where
//! files live, the config, the desk the compositor describes, the picker's rules,
//! frames and PNGs, what a shot was of, the shelf index, the socket
//! protocol, the bar line, the share picker's answers and the text read
//! out of shots.

pub mod bar;
pub mod colour;
pub mod config;
pub mod frame;
pub mod geom;
pub mod keys;
pub mod mark;
pub mod meta;
pub mod model;
pub mod ocr;
pub mod paths;
pub mod pick;
pub mod protocol;
pub mod redact;
pub mod ruler;
pub mod share;
pub mod store;
pub mod tidy;
pub mod time;
pub mod transport;
pub mod waybar;

pub use bar_anchor::{Anchor, Edge};

/// This build: the version, and the commit it was built from when known.
pub fn version() -> String {
    match env!("LINESIDE_COMMIT") {
        "" => env!("CARGO_PKG_VERSION").into(),
        commit => format!("{} ({commit})", env!("CARGO_PKG_VERSION")),
    }
}

/// Unix time in milliseconds.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

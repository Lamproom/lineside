//! Native Wayland clipboard owner running on a background thread inside
//! `lineside daemon`, backed by `bar_anchor::clipboard::ClipboardOwner`.

use anyhow::{Result, anyhow};
use bar_anchor::clipboard::{ClipboardOwner, CopyPayload, probe_data_control};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Offered with everything the daemon copies, so it knows its own offers
/// from another app's when the compositor announces them.
const OWN_MIME: &str = "application/x-lineside";
/// How old a clipboard left by the last daemon may be: a restart takes
/// about two seconds, and one that was stopped is not to surprise you later.
const LEFT_FRESH: Duration = Duration::from_secs(60);

/// One clipboard payload owned by the daemon.
pub struct CopyItem {
    pub mime: String,
    pub data: Vec<u8>,
}

/// Last payload owned by the daemon alongside `others_count` when set.
type Owned = (u64, String, Arc<Vec<u8>>);

/// Writes a payload where the next daemon looks: its mime type on the first
/// line, then the bytes.
fn write_left(dir: &Path, mime: &str, data: &[u8]) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    lineside_core::paths::private_dir(dir)?;
    let part = dir.join(".left.part");
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&part)?;
    f.write_all(mime.as_bytes())?;
    f.write_all(b"\n")?;
    f.write_all(data)?;
    std::fs::rename(&part, dir.join("left"))?;
    Ok(())
}

/// Takes what [`write_left`] wrote, once, unless it is old.
fn take_left(dir: &Path) -> Option<CopyItem> {
    let file = dir.join("left");
    let age = std::fs::metadata(&file).ok()?.modified().ok()?.elapsed();
    let bytes = std::fs::read(&file);
    let _ = std::fs::remove_file(&file);
    let bytes = bytes.ok().filter(|_| age.is_ok_and(|a| a < LEFT_FRESH))?;
    let at = bytes.iter().position(|b| *b == b'\n')?;
    Some(CopyItem {
        mime: String::from_utf8(bytes[..at].to_vec()).ok()?,
        data: bytes[at + 1..].to_vec(),
    })
}

fn offered_mimes(mime: &str) -> Vec<&str> {
    if mime == "text/plain" {
        vec!["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"]
    } else {
        vec![mime]
    }
}

fn payload_from(item: &CopyItem) -> CopyPayload {
    let mut mimes: Vec<(String, Vec<u8>)> = offered_mimes(&item.mime)
        .into_iter()
        .map(|m| (m.to_string(), item.data.clone()))
        .collect();
    mimes.push((OWN_MIME.to_string(), Vec::new()));
    CopyPayload { mimes }
}

/// Clonable handle to the daemon's persistent Wayland clipboard owner thread.
#[derive(Clone)]
pub struct Clipboard {
    owner: Option<ClipboardOwner>,
    own: Arc<Mutex<Option<Owned>>>,
}

impl Clipboard {
    /// Starts the background clipboard-owner thread. It puts back what the
    /// last daemon left in `left`, unless something else was copied since.
    pub fn start(left: PathBuf) -> Clipboard {
        let owner = ClipboardOwner::start(Some(OWN_MIME.to_string()), false).ok();
        let own = Arc::new(Mutex::new(None));
        if let Some(item) = take_left(&left)
            && let Some(owner_bg) = owner.clone()
        {
            let own_bg = Arc::clone(&own);
            let _ = std::thread::Builder::new()
                .name("lineside-clip-restore".into())
                .spawn(move || {
                    std::thread::sleep(Duration::from_millis(150));
                    if owner_bg.others_count() == 0 && owner_bg.set(payload_from(&item)).is_ok() {
                        let seen_after = owner_bg.others_count();
                        *own_bg.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some((seen_after, item.mime, Arc::new(item.data)));
                    }
                });
        }
        Clipboard { owner, own }
    }

    /// How many copies other apps have made so far.
    pub fn others(&self) -> u64 {
        self.owner.as_ref().map_or(0, |o| o.others_count())
    }

    /// Leaves what the daemon has on the clipboard in `dir` for the next
    /// one: Wayland forgets a copy when its owner exits.
    pub fn leave(&self, dir: &Path) {
        let cur_others = self.others();
        if let Some((set_at, mime, data)) =
            self.own.lock().unwrap_or_else(|e| e.into_inner()).take()
            && cur_others == set_at
            && let Err(e) = write_left(dir, &mime, &data)
        {
            eprintln!("lineside: keeping the clipboard: {e:#}");
        }
    }

    /// Replaces the current Wayland selection with `item`.
    pub fn set(&self, item: CopyItem) -> Result<()> {
        let owner = self
            .owner
            .as_ref()
            .ok_or_else(|| anyhow!("clipboard owner unavailable"))?;
        owner.set(payload_from(&item)).map_err(|e| anyhow!(e))?;
        let seen_after = owner.others_count();
        *self.own.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((seen_after, item.mime, Arc::new(item.data)));
        Ok(())
    }
}

/// Reports which Wayland data-control protocol the compositor advertises, if any.
pub fn protocol() -> Option<&'static str> {
    probe_data_control().ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_plain_offers_charset_and_utf8_string() {
        assert_eq!(
            offered_mimes("text/plain"),
            vec!["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"]
        );
        assert_eq!(offered_mimes("image/png"), vec!["image/png"]);
    }

    #[test]
    fn what_a_daemon_leaves_is_taken_once_and_only_fresh() {
        let d = std::env::temp_dir().join(format!("lineside-left-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(take_left(&d).is_none());
        write_left(&d, "image/png", b"\x89PNG\nrest").unwrap();
        let item = take_left(&d).unwrap();
        assert_eq!(
            (item.mime.as_str(), &item.data[..]),
            ("image/png", &b"\x89PNG\nrest"[..])
        );
        assert!(take_left(&d).is_none(), "only once");
        write_left(&d, "text/plain", b"old").unwrap();
        let f = std::fs::File::options()
            .write(true)
            .open(d.join("left"))
            .unwrap();
        f.set_modified(std::time::SystemTime::now() - 2 * LEFT_FRESH)
            .unwrap();
        assert!(take_left(&d).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }
}

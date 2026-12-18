//! The shelf index: one SQLite row per shot, beside the PNGs it points at.
//! The PNGs are the truth; the index is what Lineside learned about them
//! when they were taken. A file that disappears leaves the index at the
//! next start, and a PNG put in the folder by something else joins it.

use crate::model::{Seen, Shot};
use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, params};
use std::path::{Path, PathBuf};

pub struct Store {
    conn: Connection,
    /// What a listing selects.
    columns: String,
}

/// Which shots a listing wants, newest first.
#[derive(Debug, Clone, Default)]
pub struct Query {
    /// Taken at or after (Unix ms).
    pub since: Option<u64>,
    /// The app's class or short name, any case, part of it.
    pub app: Option<String>,
    pub limit: usize,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS shots (
    id INTEGER PRIMARY KEY,
    path TEXT NOT NULL UNIQUE,
    at INTEGER NOT NULL,
    width INTEGER NOT NULL DEFAULT 0,
    height INTEGER NOT NULL DEFAULT 0,
    mode TEXT NOT NULL DEFAULT '',
    app TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    workspace TEXT NOT NULL DEFAULT '',
    monitor TEXT NOT NULL DEFAULT '',
    cwd TEXT,
    repo TEXT,
    git_commit TEXT,
    windows TEXT NOT NULL DEFAULT '[]',
    asked TEXT,
    marks TEXT NOT NULL DEFAULT '[]'
);
CREATE INDEX IF NOT EXISTS shots_at ON shots(at);
";

const COLUMNS: &str = "id, path, at, width, height, mode, app, title, workspace, monitor, cwd, repo, git_commit, windows, asked";

fn has_marks(conn: &Connection) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT count(*) FROM pragma_table_info('shots') WHERE name = 'marks'",
        [],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Shot> {
    let windows: String = r.get(13)?;
    let marks: String = r.get(15)?;
    Ok(Shot {
        id: r.get::<_, i64>(0)? as u64,
        path: r.get(1)?,
        at: r.get::<_, i64>(2)? as u64,
        width: r.get(3)?,
        height: r.get(4)?,
        mode: r.get(5)?,
        app: r.get(6)?,
        title: r.get(7)?,
        workspace: r.get(8)?,
        monitor: r.get(9)?,
        cwd: r.get(10)?,
        repo: r.get(11)?,
        commit: r.get(12)?,
        windows: serde_json::from_str::<Vec<Seen>>(&windows).unwrap_or_default(),
        asked: r.get(14)?,
        marks: serde_json::from_str(&marks).unwrap_or_default(),
    })
}

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(dir) = path.parent() {
            crate::paths::private_dir(dir)?;
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(3))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.execute_batch(SCHEMA)?;
        // An index from before 0.2 has no marks.
        if !has_marks(&conn)? {
            conn.execute_batch("ALTER TABLE shots ADD COLUMN marks TEXT NOT NULL DEFAULT '[]'")?;
        }
        Ok(Store {
            conn,
            columns: format!("{COLUMNS}, marks"),
        })
    }

    /// The index for reading, or `None` before the daemon ever ran.
    pub fn open_read(path: &Path) -> Result<Option<Store>> {
        if !path.exists() {
            return Ok(None);
        }
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("opening {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(3))?;
        // The CLI can be newer than the daemon that last opened it.
        let marks = if has_marks(&conn)? { "marks" } else { "'[]'" };
        Ok(Some(Store {
            conn,
            columns: format!("{COLUMNS}, {marks}"),
        }))
    }

    /// Adds a shot and returns its number.
    pub fn insert(&self, s: &Shot) -> Result<u64> {
        self.conn.execute(
            "INSERT INTO shots (path, at, width, height, mode, app, title, workspace, monitor, cwd, repo, git_commit, windows, asked, marks)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                s.path,
                s.at as i64,
                s.width,
                s.height,
                s.mode,
                s.app,
                s.title,
                s.workspace,
                s.monitor,
                s.cwd,
                s.repo,
                s.commit,
                serde_json::to_string(&s.windows)?,
                s.asked,
                serde_json::to_string(&s.marks)?,
            ],
        )?;
        Ok(self.conn.last_insert_rowid() as u64)
    }

    /// Records that a shot answered an ask.
    pub fn set_asked(&self, id: u64, asked: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE shots SET asked = ?1 WHERE id = ?2",
            params![asked, id as i64],
        )?;
        Ok(())
    }

    pub fn get(&self, id: u64) -> Result<Option<Shot>> {
        let mut st = self
            .conn
            .prepare_cached(&format!("SELECT {} FROM shots WHERE id = ?1", self.columns))?;
        let mut rows = st.query_map(params![id as i64], row)?;
        Ok(rows.next().transpose()?)
    }

    /// The `n`th newest shot: 1 is the last one taken.
    pub fn nth_latest(&self, n: usize) -> Result<Option<Shot>> {
        let mut st = self.conn.prepare_cached(&format!(
            "SELECT {} FROM shots ORDER BY at DESC, id DESC LIMIT 1 OFFSET ?1",
            self.columns
        ))?;
        let mut rows = st.query_map(params![n.saturating_sub(1) as i64], row)?;
        Ok(rows.next().transpose()?)
    }

    pub fn query(&self, q: &Query) -> Result<Vec<Shot>> {
        let mut sql = format!("SELECT {} FROM shots WHERE at >= ?1", self.columns);
        if q.app.is_some() {
            sql.push_str(" AND lower(app) LIKE ?2");
        }
        sql.push_str(" ORDER BY at DESC, id DESC LIMIT ");
        sql.push_str(&q.limit.max(1).to_string());
        let mut st = self.conn.prepare(&sql)?;
        let since = q.since.unwrap_or(0) as i64;
        let rows = match &q.app {
            Some(app) => {
                let like = format!("%{}%", app.to_lowercase());
                st.query_map(params![since, like], row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            }
            None => st
                .query_map(params![since], row)?
                .collect::<rusqlite::Result<Vec<_>>>()?,
        };
        Ok(rows)
    }

    pub fn count_since(&self, since: u64) -> Result<u32> {
        Ok(self.conn.query_row(
            "SELECT count(*) FROM shots WHERE at >= ?1",
            params![since as i64],
            |r| r.get(0),
        )?)
    }

    pub fn count(&self) -> Result<u64> {
        Ok(self
            .conn
            .query_row("SELECT count(*) FROM shots", [], |r| r.get::<_, i64>(0))? as u64)
    }

    /// Brings the index up to date with the folder: PNGs nobody recorded
    /// join it (oldest first, so numbers follow time), and rows whose file
    /// is gone leave. Returns how many joined and left.
    pub fn sync(&self, dir: &Path) -> Result<(usize, usize)> {
        let mut known: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut gone: Vec<i64> = vec![];
        {
            let mut st = self.conn.prepare("SELECT id, path FROM shots")?;
            let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            for r in rows {
                let (id, path) = r?;
                if Path::new(&path).exists() {
                    known.insert(path);
                } else {
                    gone.push(id);
                }
            }
        }
        for id in &gone {
            self.conn
                .execute("DELETE FROM shots WHERE id = ?1", params![id])?;
        }
        let mut found: Vec<(u64, PathBuf)> = vec![];
        walk(dir, 0, &mut |p| {
            let s = p.display().to_string();
            if !known.contains(&s) {
                let at = std::fs::metadata(p)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                found.push((at, p.to_path_buf()));
            }
        });
        found.sort();
        let tx = self.conn.unchecked_transaction()?;
        for (at, p) in &found {
            let (width, height) = crate::frame::png_size(p).unwrap_or((0, 0));
            self.insert(&Shot {
                path: p.display().to_string(),
                at: *at,
                width,
                height,
                mode: "file".into(),
                ..Default::default()
            })?;
        }
        tx.commit()?;
        Ok((found.len(), gone.len()))
    }
}

/// Every `.png` under `dir`, four folders deep at most, skipping hidden
/// folders and files still being written.
fn walk(dir: &Path, depth: u32, f: &mut dyn FnMut(&Path)) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() && depth < 4 {
            walk(&p, depth + 1, f);
        } else if ft.is_file() && name.to_lowercase().ends_with(".png") {
            f(&p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lineside-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn insert_list_and_number() {
        let d = tmp("insert");
        let s = Store::open(&d.join("shelf.db")).unwrap();
        for (i, app) in ["kitty", "godot", "kitty"].iter().enumerate() {
            let id = s
                .insert(&Shot {
                    path: d.join(format!("{i}.png")).display().to_string(),
                    at: 1000 + i as u64,
                    app: app.to_string(),
                    repo: Some("/r".into()),
                    windows: vec![Seen {
                        class: app.to_string(),
                        title: "t".into(),
                    }],
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(id, i as u64 + 1);
        }
        assert_eq!(s.nth_latest(1).unwrap().unwrap().id, 3);
        assert_eq!(s.nth_latest(3).unwrap().unwrap().id, 1);
        assert!(s.nth_latest(4).unwrap().is_none());
        let kitty = s
            .query(&Query {
                app: Some("KIT".into()),
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(kitty.iter().map(|s| s.id).collect::<Vec<_>>(), [3, 1]);
        let recent = s
            .query(&Query {
                since: Some(1001),
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(recent.len(), 2);
        assert_eq!(s.count_since(1002).unwrap(), 1);
        assert_eq!(s.count().unwrap(), 3);
        s.set_asked(2, "liner-notes").unwrap();
        let two = s.get(2).unwrap().unwrap();
        assert_eq!(two.asked.as_deref(), Some("liner-notes"));
        assert_eq!(two.windows[0].class, "godot");
        assert_eq!(two.repo.as_deref(), Some("/r"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_older_index_learns_about_marks() {
        let d = tmp("marks");
        let db = d.join("shelf.db");
        let old = SCHEMA.replace(",\n    marks TEXT NOT NULL DEFAULT '[]'", "");
        assert_ne!(old, SCHEMA);
        let c = Connection::open(&db).unwrap();
        c.execute_batch(&old).unwrap();
        c.execute("INSERT INTO shots (path, at) VALUES ('/a.png', 5)", [])
            .unwrap();
        drop(c);
        // Read as it is, then brought up to date by the daemon.
        let r = Store::open_read(&db).unwrap().unwrap();
        assert_eq!(r.nth_latest(1).unwrap().unwrap().marks, vec![]);
        let s = Store::open(&db).unwrap();
        assert_eq!(s.get(1).unwrap().unwrap().marks, vec![]);
        let marks = vec![crate::mark::Mark::circle((1, 2), (10, 20))];
        let id = s
            .insert(&Shot {
                path: "/b.png".into(),
                at: 6,
                marks: marks.clone(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(s.get(id).unwrap().unwrap().marks, marks);
        drop(s);
        // Opening it again changes nothing.
        let s = Store::open(&db).unwrap();
        assert_eq!(s.get(id).unwrap().unwrap().marks, marks);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn sync_with_the_folder() {
        let d = tmp("sync");
        let shots = d.join("Screenshots");
        std::fs::create_dir_all(shots.join("2026/12")).unwrap();
        std::fs::create_dir_all(shots.join(".hidden")).unwrap();
        let img = crate::frame::Image {
            width: 3,
            height: 2,
            rgb: vec![9; 18],
        };
        crate::frame::save_png(&img, &shots.join("swappy-1.png")).unwrap();
        crate::frame::save_png(&img, &shots.join("2026/12/17-0900-kitty.png")).unwrap();
        crate::frame::save_png(&img, &shots.join(".hidden/x.png")).unwrap();
        std::fs::write(shots.join("notes.txt"), "x").unwrap();
        let s = Store::open(&d.join("shelf.db")).unwrap();
        assert_eq!(s.sync(&shots).unwrap(), (2, 0));
        assert_eq!(s.sync(&shots).unwrap(), (0, 0));
        let one = s.get(1).unwrap().unwrap();
        assert_eq!((one.width, one.height, one.mode.as_str()), (3, 2, "file"));
        std::fs::remove_file(shots.join("swappy-1.png")).unwrap();
        assert_eq!(s.sync(&shots).unwrap(), (0, 1));
        assert_eq!(s.count().unwrap(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}

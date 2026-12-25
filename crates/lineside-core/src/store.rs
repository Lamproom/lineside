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
    /// The index has the `text` column (a daemon from before 0.5 never
    /// added it; the CLI may be newer).
    has_text: bool,
}

/// Which shots a listing wants, newest first.
#[derive(Debug, Clone, Default)]
pub struct Query {
    /// Taken at or after (Unix ms).
    pub since: Option<u64>,
    /// The app's class or short name, any case, part of it.
    pub app: Option<String>,
    /// Words that must each be in the shot's text, title or app, any case.
    pub text: Option<String>,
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
    marks TEXT NOT NULL DEFAULT '[]',
    pair INTEGER,
    keep INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS shots_at ON shots(at);
";

const COLUMNS: &str = "id, path, at, width, height, mode, app, title, workspace, monitor, cwd, repo, git_commit, windows, asked";

fn has_column(conn: &Connection, name: &str) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT count(*) FROM pragma_table_info('shots') WHERE name = ?1",
        params![name],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// `%word%` for LIKE, with LIKE's own characters taken literally.
fn like(word: &str) -> String {
    let mut s = String::from("%");
    for c in word.to_lowercase().chars() {
        if matches!(c, '%' | '_' | '\\') {
            s.push('\\');
        }
        s.push(c);
    }
    s.push('%');
    s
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
        pair: r.get::<_, Option<i64>>(16)?.map(|p| p as u64),
        keep: r.get::<_, i64>(17)? != 0,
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
        // An index from before 0.2 has no marks, one from before 0.5 no
        // text (NULL: not read yet), no pairs and no keep.
        if !has_column(&conn, "marks")? {
            conn.execute_batch("ALTER TABLE shots ADD COLUMN marks TEXT NOT NULL DEFAULT '[]'")?;
        }
        if !has_column(&conn, "pair")? {
            conn.execute_batch("ALTER TABLE shots ADD COLUMN pair INTEGER")?;
        }
        if !has_column(&conn, "text")? {
            conn.execute_batch("ALTER TABLE shots ADD COLUMN text TEXT")?;
        }
        if !has_column(&conn, "keep")? {
            conn.execute_batch("ALTER TABLE shots ADD COLUMN keep INTEGER NOT NULL DEFAULT 0")?;
        }
        Ok(Store {
            conn,
            columns: format!("{COLUMNS}, marks, pair, keep"),
            has_text: true,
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
        let marks = if has_column(&conn, "marks")? {
            "marks"
        } else {
            "'[]'"
        };
        let pair = if has_column(&conn, "pair")? {
            "pair"
        } else {
            "NULL"
        };
        let keep = if has_column(&conn, "keep")? {
            "keep"
        } else {
            "0"
        };
        let has_text = has_column(&conn, "text")?;
        Ok(Some(Store {
            conn,
            columns: format!("{COLUMNS}, {marks}, {pair}, {keep}"),
            has_text,
        }))
    }

    /// Adds a shot and returns its number.
    pub fn insert(&self, s: &Shot) -> Result<u64> {
        self.conn.execute(
            "INSERT INTO shots (path, at, width, height, mode, app, title, workspace, monitor, cwd, repo, git_commit, windows, asked, marks, pair)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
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
                s.pair.map(|p| p as i64),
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
        let mut sql = format!("SELECT {} FROM shots WHERE at >= ?", self.columns);
        let mut args: Vec<rusqlite::types::Value> = vec![(q.since.unwrap_or(0) as i64).into()];
        if let Some(app) = &q.app {
            sql.push_str(" AND lower(app) LIKE ?");
            args.push(format!("%{}%", app.to_lowercase()).into());
        }
        let text = if self.has_text {
            "lower(coalesce(text, '')) LIKE ? ESCAPE '\\' OR "
        } else {
            ""
        };
        for word in q.text.iter().flat_map(|t| t.split_whitespace()) {
            sql.push_str(&format!(
                " AND ({text}lower(title) LIKE ? ESCAPE '\\' OR lower(app) LIKE ? ESCAPE '\\')"
            ));
            let n = if self.has_text { 3 } else { 2 };
            for _ in 0..n {
                args.push(like(word).into());
            }
        }
        sql.push_str(" ORDER BY at DESC, id DESC LIMIT ");
        sql.push_str(&q.limit.max(1).to_string());
        let mut st = self.conn.prepare(&sql)?;
        let rows = st
            .query_map(rusqlite::params_from_iter(args), row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The newest shot whose text has not been read yet, with its path.
    pub fn unread_text(&self) -> Result<Option<(u64, String)>> {
        if !self.has_text {
            return Ok(None);
        }
        let mut st = self.conn.prepare_cached(
            "SELECT id, path FROM shots WHERE text IS NULL ORDER BY at DESC, id DESC LIMIT 1",
        )?;
        let mut rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)? as u64, r.get(1)?)))?;
        Ok(rows.next().transpose()?)
    }

    /// Records the text read out of a shot (empty: it has none).
    pub fn set_text(&self, id: u64, text: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE shots SET text = ?1 WHERE id = ?2",
            params![text, id as i64],
        )?;
        Ok(())
    }

    /// The text read out of a shot, `None` while it has not been read.
    pub fn text(&self, id: u64) -> Result<Option<String>> {
        if !self.has_text {
            return Ok(None);
        }
        Ok(self
            .conn
            .query_row(
                "SELECT text FROM shots WHERE id = ?1",
                params![id as i64],
                |r| r.get::<_, Option<String>>(0),
            )
            .unwrap_or(None))
    }

    /// Shots whose text is read, and all of them.
    pub fn read_count(&self) -> Result<(u64, u64)> {
        let all = self.count()?;
        if !self.has_text {
            return Ok((0, all));
        }
        let read: i64 = self.conn.query_row(
            "SELECT count(*) FROM shots WHERE text IS NOT NULL",
            [],
            |r| r.get(0),
        )?;
        Ok((read as u64, all))
    }

    /// Marks a shot to keep, or not; false when there is no such shot.
    pub fn set_keep(&self, id: u64, on: bool) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE shots SET keep = ?2 WHERE id = ?1",
            params![id as i64, on as i64],
        )?;
        Ok(n > 0)
    }

    /// Shots taken before `at` and not marked to keep, oldest first: what
    /// tidy rules look at.
    pub fn tidy_candidates(&self, at: u64) -> Result<Vec<Shot>> {
        let sql = format!(
            "SELECT {} FROM shots WHERE at < ?1 AND keep = 0 ORDER BY at, id",
            self.columns
        );
        let mut st = self.conn.prepare(&sql)?;
        let rows = st.query_map(params![at as i64], row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Takes a shot off the shelf (its file is already moved or gone).
    pub fn remove(&self, id: u64) -> Result<()> {
        self.conn
            .execute("DELETE FROM shots WHERE id = ?1", params![id as i64])?;
        Ok(())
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
    fn kept_shots_are_no_tidy_candidates() {
        let d = tmp("keep");
        let s = Store::open(&d.join("shelf.db")).unwrap();
        for at in [1000, 2000, 3000] {
            s.insert(&Shot {
                path: d.join(format!("{at}.png")).display().to_string(),
                at,
                ..Default::default()
            })
            .unwrap();
        }
        assert!(s.set_keep(1, true).unwrap());
        assert!(!s.set_keep(9, true).unwrap(), "no such shot");
        assert!(s.get(1).unwrap().unwrap().keep);
        let ids = |at| -> Vec<u64> {
            s.tidy_candidates(at)
                .unwrap()
                .iter()
                .map(|x| x.id)
                .collect()
        };
        assert_eq!(ids(2500), vec![2], "kept and too new pass");
        assert_eq!(ids(9000), vec![2, 3]);
        s.set_keep(1, false).unwrap();
        assert_eq!(ids(9000), vec![1, 2, 3]);
        s.remove(2).unwrap();
        assert_eq!(ids(9000), vec![1, 3]);
    }

    #[test]
    fn text_is_read_newest_first_and_searched() {
        let d = tmp("text");
        let s = Store::open(&d.join("shelf.db")).unwrap();
        for (i, (app, title)) in [
            ("kitty", "make test"),
            ("Slack", "general"),
            ("kitty", "nvim"),
        ]
        .iter()
        .enumerate()
        {
            s.insert(&Shot {
                path: d.join(format!("{i}.png")).display().to_string(),
                at: 1000 + i as u64,
                app: app.to_string(),
                title: title.to_string(),
                ..Default::default()
            })
            .unwrap();
        }
        assert_eq!(s.read_count().unwrap(), (0, 3));
        assert_eq!(s.text(3).unwrap(), None);
        // Newest first, so a new shot is read before the backlog.
        let (id, _) = s.unread_text().unwrap().unwrap();
        assert_eq!(id, 3);
        s.set_text(3, "error[E0308]: mismatched types\n100% done")
            .unwrap();
        assert_eq!(s.unread_text().unwrap().unwrap().0, 2);
        s.set_text(2, "").unwrap();
        s.set_text(1, "test result: ok. 12 passed").unwrap();
        assert!(s.unread_text().unwrap().is_none());
        assert_eq!(s.read_count().unwrap(), (3, 3));
        assert_eq!(s.text(2).unwrap().as_deref(), Some(""));

        let find = |text: &str| -> Vec<u64> {
            s.query(&Query {
                text: Some(text.into()),
                limit: 10,
                ..Default::default()
            })
            .unwrap()
            .iter()
            .map(|x| x.id)
            .collect()
        };
        assert_eq!(find("MISMATCHED"), [3]);
        // Every word, anywhere: the text, the title or the app.
        assert_eq!(find("passed make"), [1]);
        assert_eq!(find("kitty"), [3, 1]);
        assert_eq!(find("slack general"), [2]);
        assert!(find("passed nvim").is_empty());
        // LIKE's own characters are only themselves.
        assert_eq!(find("100%"), [3]);
        assert!(find("1_0").is_empty());
        assert_eq!(find("  "), [3, 2, 1]);

        // An index the daemon has not upgraded is still searched by title.
        drop(s);
        let conn = Connection::open(d.join("old.db")).unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute(
            "INSERT INTO shots (path, at, app, title) VALUES ('/x.png', 1, 'kitty', 'make test')",
            [],
        )
        .unwrap();
        drop(conn);
        let old = Store::open_read(&d.join("old.db")).unwrap().unwrap();
        let q = Query {
            text: Some("make".into()),
            limit: 5,
            ..Default::default()
        };
        assert_eq!(old.query(&q).unwrap().len(), 1);
        assert!(old.unread_text().unwrap().is_none());
        let _ = std::fs::remove_dir_all(&d);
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
        let old = SCHEMA.replace(
            ",\n    marks TEXT NOT NULL DEFAULT '[]',\n    pair INTEGER",
            "",
        );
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
                pair: Some(1),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(s.get(id).unwrap().unwrap().marks, marks);
        assert_eq!(s.get(id).unwrap().unwrap().pair, Some(1));
        assert_eq!(s.get(1).unwrap().unwrap().pair, None);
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

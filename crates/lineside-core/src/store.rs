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
    /// The index has the FTS5 `shots_fts` trigram table.
    has_fts: bool,
    /// The index has the `words` and `words_mtime` OCR box columns.
    has_words: bool,
    /// The index has the `redactions` column.
    has_redactions: bool,
}

/// Cached OCR words, their file mtime (ms), and persisted redaction boxes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanState {
    pub words: Option<Vec<crate::ocr::Word>>,
    pub mtime: u64,
    pub boxes: Vec<crate::redact::RedactBox>,
}

/// Filesystem diff computed without holding the database lock.
#[derive(Debug, Default)]
pub struct SyncPlan {
    gone: Vec<u64>,
    found: Vec<(u64, String, u32, u32)>,
}

impl SyncPlan {
    /// Shot IDs removed from disk during this scan.
    pub fn gone(&self) -> &[u64] {
        &self.gone
    }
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
    keep INTEGER NOT NULL DEFAULT 0,
    source TEXT,
    words TEXT,
    words_mtime INTEGER NOT NULL DEFAULT 0,
    redactions TEXT NOT NULL DEFAULT '[]'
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

fn has_table(conn: &Connection, name: &str) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![name],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

const FTS_SCHEMA: &str = "
CREATE VIRTUAL TABLE IF NOT EXISTS shots_fts USING fts5(
    title,
    app,
    text,
    content='shots',
    content_rowid='id',
    tokenize='trigram'
);
CREATE TRIGGER IF NOT EXISTS shots_ai AFTER INSERT ON shots BEGIN
    INSERT INTO shots_fts(rowid, title, app, text) VALUES (new.id, new.title, new.app, new.text);
END;
CREATE TRIGGER IF NOT EXISTS shots_ad AFTER DELETE ON shots BEGIN
    INSERT INTO shots_fts(shots_fts, rowid, title, app, text) VALUES ('delete', old.id, old.title, old.app, old.text);
END;
CREATE TRIGGER IF NOT EXISTS shots_au AFTER UPDATE OF title, app, text ON shots BEGIN
    INSERT INTO shots_fts(shots_fts, rowid, title, app, text) VALUES ('delete', old.id, old.title, old.app, old.text);
    INSERT INTO shots_fts(rowid, title, app, text) VALUES (new.id, new.title, new.app, new.text);
END;
";

/// The number the next shot gets: one past the highest ever given, which
/// `user_version` remembers after that shot is gone. A retake names its
/// before by number, and a thumbnail is cached by it.
fn next_id(conn: &Connection) -> Result<i64> {
    let used: i64 = conn.query_row("SELECT coalesce(max(id), 0) FROM shots", [], |r| r.get(0))?;
    let given: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    Ok(used.max(given) + 1)
}

/// Quotes a search term as an FTS5 literal phrase so punctuation and words
/// like `AND`/`OR`/`NOT` are searched as plain text.
fn fts_phrase(word: &str) -> String {
    format!("\"{}\"", word.replace('"', "\"\""))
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
    let redactions: String = r.get(19)?;
    let redacted = serde_json::from_str::<Vec<crate::redact::RedactBox>>(&redactions)
        .map(|v| v.len() as u32)
        .unwrap_or(0);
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
        from: r.get(18)?,
        redacted,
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
        if !has_column(&conn, "source")? {
            conn.execute_batch("ALTER TABLE shots ADD COLUMN source TEXT")?;
        }
        if !has_column(&conn, "words")? {
            conn.execute_batch("ALTER TABLE shots ADD COLUMN words TEXT")?;
        }
        if !has_column(&conn, "words_mtime")? {
            conn.execute_batch(
                "ALTER TABLE shots ADD COLUMN words_mtime INTEGER NOT NULL DEFAULT 0",
            )?;
        }
        if !has_column(&conn, "redactions")? {
            conn.execute_batch(
                "ALTER TABLE shots ADD COLUMN redactions TEXT NOT NULL DEFAULT '[]'",
            )?;
        }
        // Before 0.10 a shot met while tesseract was missing was put down as
        // read, with no text and no words. Those are read again.
        conn.execute_batch(
            "UPDATE shots SET text = NULL WHERE text = '' AND words IS NULL AND redactions = '[]';",
        )?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS shots_unread ON shots(at DESC, id DESC) WHERE text IS NULL;",
        )?;
        let tx = conn.unchecked_transaction()?;
        let had_fts = has_table(&tx, "shots_fts")?;
        tx.execute_batch(FTS_SCHEMA)?;
        if !had_fts {
            tx.execute_batch("INSERT INTO shots_fts(shots_fts) VALUES ('rebuild');")?;
        }
        tx.commit()?;
        Ok(Store {
            conn,
            columns: format!("{COLUMNS}, marks, pair, keep, source, redactions"),
            has_text: true,
            has_fts: true,
            has_words: true,
            has_redactions: true,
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
        let source = if has_column(&conn, "source")? {
            "source"
        } else {
            "NULL"
        };
        let has_redactions = has_column(&conn, "redactions")?;
        let redactions = if has_redactions { "redactions" } else { "'[]'" };
        let has_text = has_column(&conn, "text")?;
        let has_words = has_column(&conn, "words")? && has_column(&conn, "words_mtime")?;
        let has_fts = has_table(&conn, "shots_fts")?;
        Ok(Some(Store {
            conn,
            columns: format!("{COLUMNS}, {marks}, {pair}, {keep}, {source}, {redactions}"),
            has_text,
            has_fts,
            has_words,
            has_redactions,
        }))
    }

    /// Adds a shot and returns its number. A row still holding the path is a
    /// file deleted outside Lineside whose name was free to take again: it
    /// leaves, and its number is never given out twice.
    pub fn insert(&self, s: &Shot) -> Result<u64> {
        let tx = self.conn.unchecked_transaction()?;
        let id = next_id(&tx)?;
        tx.execute("DELETE FROM shots WHERE path = ?1", params![s.path])?;
        tx.execute(
            "INSERT INTO shots (id, path, at, width, height, mode, app, title, workspace, monitor, cwd, repo, git_commit, windows, asked, marks, pair, source)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            params![
                id,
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
                s.from,
            ],
        )?;
        tx.pragma_update(None, "user_version", id)?;
        tx.commit()?;
        Ok(id as u64)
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

    /// The newest captured shot (excluding `added` pictures) other than
    /// `exclude_id`, for keeping `last.png` on captures only.
    pub fn previous_capture(&self, exclude_id: u64) -> Result<Option<Shot>> {
        let mut st = self.conn.prepare_cached(&format!(
            "SELECT {} FROM shots WHERE id != ?1 AND mode != 'added' AND coalesce(source, '') NOT LIKE 'portal:%' ORDER BY at DESC, id DESC LIMIT 1",
            self.columns
        ))?;
        let mut rows = st.query_map(params![exclude_id as i64], row)?;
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
        let mut fts_terms: Vec<String> = vec![];
        let mut like_terms: Vec<&str> = vec![];
        for word in q.text.iter().flat_map(|t| t.split_whitespace()) {
            // FTS5 trigram only indexes 3+ char substrings; shorter terms fall back to LIKE.
            if self.has_fts && word.chars().count() >= 3 {
                fts_terms.push(fts_phrase(word));
            } else {
                like_terms.push(word);
            }
        }
        if !fts_terms.is_empty() {
            sql.push_str(" AND id IN (SELECT rowid FROM shots_fts WHERE shots_fts MATCH ?)");
            args.push(fts_terms.join(" ").into());
        }
        for word in like_terms {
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

    /// Cached OCR words, their file mtime (ms), and persisted redaction boxes.
    pub fn scan_state(&self, id: u64) -> Result<Option<ScanState>> {
        if !self.has_words || !self.has_redactions {
            return Ok(None);
        }
        let mut st = self
            .conn
            .prepare_cached("SELECT words, words_mtime, redactions FROM shots WHERE id = ?1")?;
        let mut rows = st.query_map(params![id as i64], |r| {
            let words: Option<String> = r.get(0)?;
            let mtime: i64 = r.get(1)?;
            let redactions: String = r.get(2)?;
            Ok((words, mtime.max(0) as u64, redactions))
        })?;
        let Some((words_raw, mtime, red_raw)) = rows.next().transpose()? else {
            return Ok(None);
        };
        let words = words_raw.and_then(|s| serde_json::from_str(&s).ok());
        let boxes = serde_json::from_str(&red_raw).unwrap_or_default();
        Ok(Some(ScanState {
            words,
            mtime,
            boxes,
        }))
    }

    /// Saves OCR text, word bounding boxes (with file mtime), and redaction
    /// boxes together.
    pub fn set_scan(
        &self,
        id: u64,
        text: &str,
        words: &[crate::ocr::Word],
        mtime_ms: u64,
        boxes: &[crate::redact::RedactBox],
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE shots SET text = ?1, words = ?2, words_mtime = ?3, redactions = ?4 WHERE id = ?5",
            params![
                text,
                serde_json::to_string(words)?,
                mtime_ms as i64,
                serde_json::to_string(boxes)?,
                id as i64,
            ],
        )?;
        Ok(())
    }

    /// Saves OCR text, word bounding boxes (with file mtime), redaction boxes,
    /// current pixel dimensions, and optionally clears stale vector marks in one
    /// statement.
    #[allow(clippy::too_many_arguments)]
    pub fn set_scan_full(
        &self,
        id: u64,
        width: u32,
        height: u32,
        clear_marks: bool,
        text: &str,
        words: &[crate::ocr::Word],
        mtime_ms: u64,
        boxes: &[crate::redact::RedactBox],
    ) -> Result<()> {
        let sql = if clear_marks {
            "UPDATE shots SET width = ?1, height = ?2, marks = '[]', text = ?3, words = ?4, words_mtime = ?5, redactions = ?6 WHERE id = ?7"
        } else {
            "UPDATE shots SET width = ?1, height = ?2, text = ?3, words = ?4, words_mtime = ?5, redactions = ?6 WHERE id = ?7"
        };
        self.conn.execute(
            sql,
            params![
                width,
                height,
                text,
                serde_json::to_string(words)?,
                mtime_ms as i64,
                serde_json::to_string(boxes)?,
                id as i64,
            ],
        )?;
        Ok(())
    }

    /// Updates a shot's persisted redaction boxes.
    pub fn set_redactions(&self, id: u64, boxes: &[crate::redact::RedactBox]) -> Result<()> {
        self.conn.execute(
            "UPDATE shots SET redactions = ?1 WHERE id = ?2",
            params![serde_json::to_string(boxes)?, id as i64],
        )?;
        Ok(())
    }

    /// Updates a shot's stored pixel dimensions after an edit (such as a crop).
    pub fn set_size(&self, id: u64, width: u32, height: u32) -> Result<()> {
        self.conn.execute(
            "UPDATE shots SET width = ?1, height = ?2 WHERE id = ?3",
            params![width, height, id as i64],
        )?;
        Ok(())
    }

    /// Invalidates stale marks and OCR metadata after a shot file was edited
    /// in place. When `clear_redactions` is false, existing `redactions` stay
    /// intact until a rescan succeeds so secret handling can still fail closed.
    pub fn mark_edited(
        &self,
        id: u64,
        width: u32,
        height: u32,
        clear_redactions: bool,
    ) -> Result<()> {
        let mut sets = vec!["width = ?1", "height = ?2", "marks = '[]'"];
        if self.has_text {
            sets.push("text = NULL");
        }
        if self.has_words {
            sets.push("words = NULL");
            sets.push("words_mtime = 0");
        }
        if clear_redactions && self.has_redactions {
            sets.push("redactions = '[]'");
        }
        let sql = format!("UPDATE shots SET {} WHERE id = ?3", sets.join(", "));
        self.conn.execute(&sql, params![width, height, id as i64])?;
        Ok(())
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
        let last = next_id(&self.conn)? - 1;
        self.conn.pragma_update(None, "user_version", last)?;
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

    /// Snapshot of `(id, path)` pairs currently in the index, for running
    /// [`scan_sync`] without holding the database lock.
    pub fn paths(&self) -> Result<Vec<(u64, String)>> {
        let mut st = self.conn.prepare("SELECT id, path FROM shots")?;
        let rows = st.query_map([], |r| {
            Ok((r.get::<_, i64>(0)? as u64, r.get::<_, String>(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// The highest number ever given to a shot.
    pub fn last_id(&self) -> Result<u64> {
        Ok((next_id(&self.conn)? - 1) as u64)
    }

    /// Applies a [`SyncPlan`] in a single transaction, using `INSERT OR IGNORE`
    /// so shots recorded while the folder was walked stay intact.
    pub fn apply_sync(&self, plan: &SyncPlan) -> Result<(usize, usize)> {
        if plan.gone.is_empty() && plan.found.is_empty() {
            return Ok((0, 0));
        }
        let tx = self.conn.unchecked_transaction()?;
        // Counted before the rows leave, so their numbers stay spent.
        let last = next_id(&tx)? - 1;
        tx.pragma_update(None, "user_version", last)?;
        let mut gone = 0usize;
        if !plan.gone.is_empty() {
            let mut del = tx.prepare("DELETE FROM shots WHERE id = ?1")?;
            for id in &plan.gone {
                gone += del.execute(params![*id as i64])?;
            }
        }
        let mut added = 0usize;
        if !plan.found.is_empty() {
            let mut ins = tx.prepare(
                "INSERT OR IGNORE INTO shots (id, path, at, width, height, mode, app, title, workspace, monitor, cwd, repo, git_commit, windows, asked, marks, pair)
                 VALUES (?5, ?1, ?2, ?3, ?4, 'file', '', '', '', '', NULL, NULL, NULL, '[]', NULL, '[]', NULL)",
            )?;
            let mut id = next_id(&tx)?;
            for (at, path, width, height) in &plan.found {
                let n = ins.execute(params![path, *at as i64, *width, *height, id])?;
                added += n;
                id += n as i64;
            }
            tx.pragma_update(None, "user_version", id - 1)?;
        }
        tx.commit()?;
        Ok((added, gone))
    }

    /// Brings the index up to date with the folder: PNGs nobody recorded
    /// join it (oldest first, so numbers follow time), and rows whose file
    /// is gone leave. Returns how many joined and left.
    pub fn sync(&self, dir: &Path) -> Result<(usize, usize)> {
        let rows = self.paths()?;
        let plan = scan_sync(rows, dir);
        self.apply_sync(&plan)
    }
}

/// Whether the shots folder can be believed when it says a shot is gone.
/// One that is missing or has nothing in it is more likely a drive that is
/// not mounted, and dropping its rows would lose every title and keep mark.
fn present(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut e| e.next().is_some())
}

/// Walks `dir` and checks existing rows without touching SQLite.
pub fn scan_sync(rows: Vec<(u64, String)>, dir: &Path) -> SyncPlan {
    let mut known: std::collections::HashSet<String> =
        std::collections::HashSet::with_capacity(rows.len());
    let mut gone: Vec<u64> = vec![];
    let here = present(dir);
    for (id, path) in rows {
        let p = Path::new(&path);
        if p.exists() {
            known.insert(path);
            continue;
        }
        // Outside it: from before the folder was moved in the config.
        let left = if p.starts_with(dir) {
            here
        } else {
            p.parent().is_some_and(present)
        };
        if left {
            gone.push(id);
        }
    }
    let mut raw: Vec<(u64, PathBuf)> = vec![];
    walk(dir, 0, &mut |p| {
        let s = p.display().to_string();
        if !known.contains(&s) {
            let at = std::fs::metadata(p)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            raw.push((at, p.to_path_buf()));
        }
    });
    raw.sort();
    let found = raw
        .into_iter()
        .map(|(at, p)| {
            let (width, height) = crate::frame::png_size(&p).unwrap_or((0, 0));
            (at, p.display().to_string(), width, height)
        })
        .collect();
    SyncPlan { gone, found }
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

    #[test]
    fn fts5_trigram_migrates_tracks_changes_and_matches_like() {
        let d = tmp("fts");
        let db = d.join("shelf.db");
        // Seed a pre-FTS5 database with rows already present.
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute_batch("ALTER TABLE shots ADD COLUMN text TEXT")
            .unwrap();
        conn.execute(
            "INSERT INTO shots (path, at, app, title, text) VALUES ('/1.png', 1000, 'kitty', 'make test', 'ok 100% passed')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO shots (path, at, app, title, text) VALUES ('/2.png', 2000, 'Slack', 'general', 'hello \"world\" NOT error')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO shots (path, at, app, title, text) VALUES ('/3.png', 3000, 'firefox', 'ab cd', 'hi')",
            [],
        )
        .unwrap();
        drop(conn);

        let s = Store::open(&db).unwrap();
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
        let like_find = |text: &str| -> Vec<u64> {
            let plain = Store {
                conn: Connection::open(&db).unwrap(),
                columns: s.columns.clone(),
                has_text: true,
                has_fts: false,
                has_words: true,
                has_redactions: true,
            };
            plain
                .query(&Query {
                    text: Some(text.into()),
                    limit: 10,
                    ..Default::default()
                })
                .unwrap()
                .iter()
                .map(|x| x.id)
                .collect()
        };
        for q in [
            "passed",
            "PASSED make",
            "100%",
            "1_0",
            "\"world\"",
            "NOT",
            "ab",
            "hi",
            "ok passed",
            "kitty",
            "slack general",
            "zzz",
        ] {
            assert_eq!(find(q), like_find(q), "parity mismatch for {q:?}");
        }
        // Triggers keep FTS5 aligned on insert, update, and delete.
        let id4 = s
            .insert(&Shot {
                path: "/4.png".into(),
                at: 4000,
                app: "godot".into(),
                title: "editor".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(find("godot"), vec![id4]);
        s.set_text(id4, "shader compile failed").unwrap();
        assert_eq!(find("shader"), vec![id4]);
        s.set_text(id4, "all green").unwrap();
        assert!(find("shader").is_empty());
        assert_eq!(find("green"), vec![id4]);
        s.remove(id4).unwrap();
        assert!(find("green").is_empty());
        assert!(find("godot").is_empty());
        // Partial index exists on unread rows.
        let idx: i64 = s
            .conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'index' AND name = 'shots_unread'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(idx, 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn split_sync_ignores_concurrent_inserts_and_deletes_missing() {
        let d = tmp("split-sync");
        let shots = d.join("shots");
        std::fs::create_dir_all(&shots).unwrap();
        let img = crate::frame::Image {
            width: 2,
            height: 2,
            rgb: vec![1; 12],
        };
        let keep = shots.join("keep.png");
        let race = shots.join("race.png");
        let gone = shots.join("gone.png");
        crate::frame::save_png(&img, &keep).unwrap();
        crate::frame::save_png(&img, &gone).unwrap();
        let s = Store::open(&d.join("shelf.db")).unwrap();
        assert_eq!(s.sync(&shots).unwrap(), (2, 0));

        // Simulate a file vanishing and another arriving before apply_sync.
        std::fs::remove_file(&gone).unwrap();
        crate::frame::save_png(&img, &race).unwrap();
        let plan = scan_sync(s.paths().unwrap(), &shots);
        // The daemon inserts `race.png` with rich metadata concurrently.
        let race_id = s
            .insert(&Shot {
                path: race.display().to_string(),
                at: 9999,
                app: "kitty".into(),
                mode: "region".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(s.apply_sync(&plan).unwrap(), (0, 1));
        assert_eq!(s.get(race_id).unwrap().unwrap().app, "kitty");
        assert_eq!(s.count().unwrap(), 2);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn source_round_trips_and_migrates() {
        let d = tmp("source");
        let db = d.join("shelf.db");
        let old = SCHEMA.replace(",\n    source TEXT", "");
        assert_ne!(old, SCHEMA);
        let c = Connection::open(&db).unwrap();
        c.execute_batch(&old).unwrap();
        c.execute("INSERT INTO shots (path, at) VALUES ('/old.png', 1)", [])
            .unwrap();
        drop(c);

        let r = Store::open_read(&db).unwrap().unwrap();
        assert_eq!(r.get(1).unwrap().unwrap().from, None);
        drop(r);

        let s = Store::open(&db).unwrap();
        assert_eq!(s.get(1).unwrap().unwrap().from, None);
        let id = s
            .insert(&Shot {
                path: "/added.png".into(),
                at: 2,
                mode: "added".into(),
                app: "switchyard".into(),
                title: "forge capture".into(),
                from: Some("yard:forge/123".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            s.get(id).unwrap().unwrap().from.as_deref(),
            Some("yard:forge/123")
        );
        let q = s
            .query(&Query {
                app: Some("switchyard".into()),
                limit: 5,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(q[0].from.as_deref(), Some("yard:forge/123"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn scan_and_redactions_round_trip_and_migrate() {
        let d = tmp("redactions");
        let db = d.join("shelf.db");
        let old = SCHEMA
            .replace(",\n    words TEXT", "")
            .replace(",\n    words_mtime INTEGER NOT NULL DEFAULT 0", "")
            .replace(",\n    redactions TEXT NOT NULL DEFAULT '[]'", "");
        assert_ne!(old, SCHEMA);
        let c = Connection::open(&db).unwrap();
        c.execute_batch(&old).unwrap();
        c.execute("INSERT INTO shots (path, at) VALUES ('/old.png', 1)", [])
            .unwrap();
        drop(c);

        let r = Store::open_read(&db).unwrap().unwrap();
        assert_eq!(r.get(1).unwrap().unwrap().redacted, 0);
        drop(r);

        let s = Store::open(&db).unwrap();
        let sc = s.scan_state(1).unwrap().unwrap();
        assert!(sc.words.is_none());
        assert_eq!(sc.mtime, 0);
        assert!(sc.boxes.is_empty());

        let w = vec![crate::ocr::Word {
            text: "ghp_1234567890abcdefghijklmnopqrstuvwx12".into(),
            x: 1,
            y: 2,
            w: 30,
            h: 10,
            block: 0,
            par: 0,
            line: 0,
        }];
        let b = vec![crate::redact::RedactBox {
            x: 1,
            y: 2,
            w: 30,
            h: 10,
        }];
        s.set_scan(1, "ghp_1234567890abcdefghijklmnopqrstuvwx12", &w, 42, &b)
            .unwrap();
        assert_eq!(s.get(1).unwrap().unwrap().redacted, 1);
        assert_eq!(
            s.scan_state(1).unwrap(),
            Some(ScanState {
                words: Some(w),
                mtime: 42,
                boxes: b.clone(),
            })
        );

        let mut b2 = b;
        b2.push(crate::redact::RedactBox {
            x: 50,
            y: 2,
            w: 20,
            h: 10,
        });
        s.set_redactions(1, &b2).unwrap();
        assert_eq!(s.get(1).unwrap().unwrap().redacted, 2);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Two shots in one minute share a name on niri, so a PNG deleted
    /// outside Lineside made the next shot fail on the row left behind.
    #[test]
    fn a_name_free_again_is_taken_and_numbers_are_not() {
        let d = tmp("reuse");
        let s = Store::open(&d.join("shelf.db")).unwrap();
        let shot = |name: &str| Shot {
            path: d.join(name).display().to_string(),
            at: 1000,
            ..Default::default()
        };
        assert_eq!(s.insert(&shot("a.png")).unwrap(), 1);
        assert_eq!(s.insert(&shot("a.png")).unwrap(), 2);
        assert!(s.get(1).unwrap().is_none());
        assert_eq!(s.count().unwrap(), 1);
        s.remove(2).unwrap();
        assert_eq!(s.insert(&shot("b.png")).unwrap(), 3);
        // The folder's own shots, and the numbers of those that leave it.
        let shots = d.join("shots");
        std::fs::create_dir_all(&shots).unwrap();
        for name in ["one.png", "two.png"] {
            std::fs::write(shots.join(name), b"x").unwrap();
        }
        s.remove(3).unwrap();
        assert_eq!(s.sync(&shots).unwrap(), (2, 0));
        assert!(s.get(5).unwrap().is_some());
        std::fs::remove_file(shots.join("two.png")).unwrap();
        std::fs::remove_file(shots.join("one.png")).unwrap();
        std::fs::write(shots.join("three.png"), b"x").unwrap();
        assert_eq!(s.sync(&shots).unwrap(), (1, 2));
        assert_eq!(s.nth_latest(1).unwrap().unwrap().id, 6);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Opening the drawer with the drive unmounted wiped every keep mark.
    #[test]
    fn a_folder_that_is_gone_takes_no_shots_with_it() {
        let d = tmp("unmounted");
        let shots = d.join("shots");
        let month = shots.join("2026/12");
        std::fs::create_dir_all(&month).unwrap();
        let s = Store::open(&d.join("shelf.db")).unwrap();
        let path = month.join("a.png");
        std::fs::write(&path, b"x").unwrap();
        let id = s
            .insert(&Shot {
                path: path.display().to_string(),
                at: 1000,
                title: "kept".into(),
                ..Default::default()
            })
            .unwrap();
        s.set_keep(id, true).unwrap();
        std::fs::rename(&shots, d.join("away")).unwrap();
        assert_eq!(s.sync(&shots).unwrap(), (0, 0));
        // An empty mount point is no better.
        std::fs::create_dir_all(&shots).unwrap();
        assert_eq!(s.sync(&shots).unwrap(), (0, 0));
        std::fs::remove_dir(&shots).unwrap();
        std::fs::rename(d.join("away"), &shots).unwrap();
        assert_eq!(s.sync(&shots).unwrap(), (0, 0));
        assert!(s.get(id).unwrap().unwrap().keep);
        // One deleted from a folder that is there does leave.
        std::fs::remove_file(&path).unwrap();
        assert_eq!(s.sync(&shots).unwrap(), (0, 1));
        let _ = std::fs::remove_dir_all(&d);
    }
}

//! Tidy rules: which old shots leave the shelf, and where to. The plan is
//! pure; the daemon carries it out (moves, trash, index).

use crate::config::{TidyAction, TidyRule};
use crate::model::Shot;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// One shot a rule takes off the shelf.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tidied {
    pub id: u64,
    pub path: String,
    pub app: String,
    pub at: u64,
    pub action: TidyAction,
    /// Where an archived shot goes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

/// What is wrong with the rules, one line each; a rule with a problem is
/// passed by.
pub fn problems(rules: &[TidyRule], shots_dir: &Path) -> Vec<String> {
    rules
        .iter()
        .enumerate()
        .filter_map(|(i, r)| problem(r, shots_dir).map(|p| format!("tidy rule {}: {p}", i + 1)))
        .collect()
}

fn problem(r: &TidyRule, shots_dir: &Path) -> Option<String> {
    if r.older_than_days == 0 {
        return Some("older_than_days must be at least 1".into());
    }
    match (r.action, &r.to) {
        (TidyAction::Archive, None) => Some("archive needs `to`, the folder shots move to".into()),
        (TidyAction::Archive, Some(to)) => {
            let to = crate::paths::expand(to);
            (to.starts_with(shots_dir) || shots_dir.starts_with(&to)).then(|| {
                format!(
                    "`to` ({}) must be outside the shots folder ({})",
                    crate::paths::tilde(&to),
                    crate::paths::tilde(shots_dir)
                )
            })
        }
        (TidyAction::Delete, Some(_)) => Some("delete takes no `to`".into()),
        (TidyAction::Delete, None) => None,
    }
}

fn matches(r: &TidyRule, s: &Shot, now: u64) -> bool {
    let app = r.app.trim();
    (app.is_empty() || app == "*" || app.eq_ignore_ascii_case(&s.app))
        && s.at < now.saturating_sub(r.older_than_days as u64 * DAY_MS)
}

/// The shots the rules take, oldest first; each by the first rule that
/// matches it. Shots marked to keep, and rules with a problem, are passed
/// by.
pub fn plan(rules: &[TidyRule], shots: &[Shot], now: u64, shots_dir: &Path) -> Vec<Tidied> {
    let good: Vec<&TidyRule> = rules
        .iter()
        .filter(|r| problem(r, shots_dir).is_none())
        .collect();
    shots
        .iter()
        .filter(|s| !s.keep)
        .filter_map(|s| {
            let r = good.iter().find(|r| matches(r, s, now))?;
            let to = match r.action {
                TidyAction::Archive => Some(
                    archive_path(
                        shots_dir,
                        &crate::paths::expand(r.to.as_deref()?),
                        Path::new(&s.path),
                    )
                    .display()
                    .to_string(),
                ),
                TidyAction::Delete => None,
            };
            Some(Tidied {
                id: s.id,
                path: s.path.clone(),
                app: s.app.clone(),
                at: s.at,
                action: r.action,
                to,
            })
        })
        .collect()
}

/// Where a shot goes in an archive: its place under the shots folder
/// (`YYYY/MM/...`), else just its name.
pub fn archive_path(shots_dir: &Path, to: &Path, shot: &Path) -> PathBuf {
    match shot.strip_prefix(shots_dir) {
        Ok(rel) => to.join(rel),
        Err(_) => to.join(shot.file_name().unwrap_or_default()),
    }
}

/// The oldest a shot can be and still be left alone by every rule: what to
/// ask the index for.
pub fn horizon(rules: &[TidyRule], now: u64) -> Option<u64> {
    rules
        .iter()
        .map(|r| now.saturating_sub(r.older_than_days as u64 * DAY_MS))
        .max()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(app: &str, days: u32, action: TidyAction, to: Option<&str>) -> TidyRule {
        TidyRule {
            app: app.into(),
            older_than_days: days,
            action,
            to: to.map(Into::into),
        }
    }

    fn shot(id: u64, app: &str, days_old: u64, keep: bool) -> Shot {
        Shot {
            id,
            app: app.into(),
            path: format!("/s/2026/12/{id}.png"),
            at: 400 * DAY_MS - days_old * DAY_MS,
            keep,
            ..Default::default()
        }
    }

    #[test]
    fn first_matching_rule_wins_and_kept_shots_stay() {
        let rules = [
            rule("slack", 30, TidyAction::Archive, Some("/a")),
            rule("", 365, TidyAction::Delete, None),
        ];
        let shots = [
            shot(1, "Slack", 40, false),
            shot(2, "Slack", 10, false),
            shot(3, "kitty", 380, false),
            shot(4, "kitty", 380, true),
            shot(5, "slack", 390, false),
        ];
        let p = plan(&rules, &shots, 400 * DAY_MS, Path::new("/s"));
        let got: Vec<(u64, TidyAction, Option<&str>)> = p
            .iter()
            .map(|t| (t.id, t.action, t.to.as_deref()))
            .collect();
        assert_eq!(
            got,
            vec![
                (1, TidyAction::Archive, Some("/a/2026/12/1.png")),
                (3, TidyAction::Delete, None),
                (5, TidyAction::Archive, Some("/a/2026/12/5.png")),
            ]
        );
    }

    #[test]
    fn bad_rules_are_named_and_passed_by() {
        let rules = [
            rule("", 30, TidyAction::Archive, None),
            rule("", 30, TidyAction::Archive, Some("/s/old")),
            rule("", 0, TidyAction::Delete, None),
            rule("", 30, TidyAction::Delete, Some("/a")),
        ];
        let p = problems(&rules, Path::new("/s"));
        assert_eq!(p.len(), 4, "{p:?}");
        assert!(p[1].contains("outside the shots folder"), "{p:?}");
        assert!(
            plan(
                &rules,
                &[shot(1, "x", 99, false)],
                400 * DAY_MS,
                Path::new("/s")
            )
            .is_empty()
        );
    }

    #[test]
    fn archive_keeps_the_dated_folders() {
        assert_eq!(
            archive_path(
                Path::new("/s"),
                Path::new("/a"),
                Path::new("/s/2026/12/x.png")
            ),
            PathBuf::from("/a/2026/12/x.png")
        );
        assert_eq!(
            archive_path(
                Path::new("/s"),
                Path::new("/a"),
                Path::new("/elsewhere/x.png")
            ),
            PathBuf::from("/a/x.png")
        );
    }

    #[test]
    fn the_horizon_is_the_youngest_rule() {
        let rules = [
            rule("", 365, TidyAction::Delete, None),
            rule("", 30, TidyAction::Delete, None),
        ];
        assert_eq!(horizon(&rules, 400 * DAY_MS), Some(370 * DAY_MS));
        assert_eq!(horizon(&[], 1), None);
    }
}

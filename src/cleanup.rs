//! Old work: what is kept twice goes at once, finished tasks after `keep_days`. Never anything that runs, nor a
//! folder with changes that aren't anywhere else.

use crate::app::App;
use crate::changes::Snapshot;
use crate::tasks::{ACTIVE, TaskRow};
use chrono::{DateTime, Duration, Utc};
use rusqlite::params;
use std::path::Path;
use std::sync::Arc;

/// A copy of the folder stays this long after its agent's last work, for the conversation's next question.
const COPY_HOURS: i64 = 2;

/// The CLI's raw output is in `events.jsonl` and `output.log` too, once a turn is over.
pub fn turn_over(app: &App, task: &str, n: i64) {
    let host = app.paths.task_dir(task).join(format!("turn-{n}")).join("host");
    for f in ["stdout.log", "stderr.log"] {
        let _ = std::fs::remove_file(host.join(f));
    }
}

fn age(t: &str, now: DateTime<Utc>) -> Duration {
    crate::db::parse_time(t).map_or(Duration::zero(), |t| now - t)
}

/// One pass; returns how many tasks it deleted.
pub fn sweep(app: &App, now: DateTime<Utc>) -> usize {
    let Ok(rows) = app.db.task_list(None, 1_000_000) else { return 0 };
    let active = |r: &TaskRow| ACTIVE.contains(&r.state.as_str());
    for r in rows.iter().filter(|r| !active(r)) {
        for t in app.db.turns(&r.id).unwrap_or_default() {
            turn_over(app, &r.id, t.n);
        }
    }
    copies(app, &rows, now);
    let days = app.config().relay.keep_days as i64;
    let gone = if days == 0 { 0 } else { expired(app, now, Duration::days(days)) };
    let _ = shrink(app);
    let _ = app.db.with(|c| c.execute("DELETE FROM keys WHERE revoked = 1 AND kind = 'task'", []));
    // A crash leaves an ask's folder behind.
    for e in std::fs::read_dir(app.paths.tasks()).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| now - DateTime::<Utc>::from(t) > Duration::days(1));
        if old && crate::named::is_ask(&name) && matches!(app.db.task_get(&name), Ok(None)) && !app.teams.lock().unwrap().contains_key(&name) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
    // Free pages back to the disk, when they are worth it.
    let _ = app.db.with(|c| {
        let n = |p: &str| c.query_row(&format!("PRAGMA {p}"), [], |r| r.get::<_, i64>(0));
        if n("freelist_count")? * n("page_size")? > 8 << 20 {
            c.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")?;
        }
        Ok(())
    });
    gone
}

/// Copies of the folder whose agents are long done and whose changes are all in the folder.
fn copies(app: &App, rows: &[TaskRow], now: DateTime<Utc>) {
    for r in rows {
        let (Some(wt), Some(repo), None) = (&r.worktree, &r.repo, &r.branch) else { continue };
        if ACTIVE.contains(&r.state.as_str()) || age(&r.updated, now) < Duration::hours(COPY_HOURS) {
            continue;
        }
        let wt = Path::new(wt);
        if (!wt.exists() || crate::copies::pending(wt).is_ok_and(|p| !p)) && crate::copies::remove(Path::new(repo), wt).is_ok() {
            // Without `task_set`: that would make it look just used.
            let _ = app.db.with(|c| c.execute("UPDATE tasks SET worktree = NULL, cwd = orig_cwd, session = NULL WHERE id = ?1", params![r.id]));
        }
    }
}

/// Jobs (a task with all it started) nobody touched for that long.
fn expired(app: &App, now: DateTime<Utc>, keep: Duration) -> usize {
    let rows = app.db.task_list(None, 1_000_000).unwrap_or_default();
    let known: std::collections::HashSet<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    let mut gone = 0;
    for top in rows.iter().filter(|r| r.parent.as_deref().is_none_or(|p| !known.contains(p))) {
        let mut all = vec![top];
        let mut i = 0;
        while i < all.len() {
            let id = &all[i].id;
            all.extend(rows.iter().filter(|r| r.parent.as_ref() == Some(id)));
            i += 1;
        }
        // Still running, used lately, or with work in a worktree that wasn't merged or discarded: it stays, whole.
        if all.iter().any(|r| ACTIVE.contains(&r.state.as_str()) || age(&r.updated, now) < keep || r.worktree.is_some()) {
            continue;
        }
        for r in all {
            let _ = app.db.task_delete(&r.id);
            let _ = app.db.team_delete(&r.id);
            let _ = std::fs::remove_dir_all(app.paths.task_dir(&r.id));
            crate::brought::forget(app, &r.id);
            gone += 1;
        }
    }
    gone
}

/// Outside git a turn has two lists of every file there. Of a task with one turn, only what differs says anything.
fn shrink(app: &App) -> anyhow::Result<()> {
    let big: Vec<(String, String, String)> = app.db.with(|c| {
        let mut s = c.prepare(
            "SELECT t.task_id, t.before, t.after FROM turns t JOIN tasks k ON k.id = t.task_id
             WHERE length(t.before) > 100000 AND t.after IS NOT NULL AND t.before LIKE '{\"kind\":\"files\"%'
             AND k.state NOT IN ('queued','running','needs_input') AND (SELECT count(*) FROM turns o WHERE o.task_id = t.task_id) = 1",
        )?;
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect()
    })?;
    for (task, before, after) in big {
        let (Ok(Snapshot::Files { root, files: mut a, capped }), Ok(Snapshot::Files { root: root2, files: mut b, capped: capped2 })) = (serde_json::from_str(&before), serde_json::from_str(&after)) else { continue };
        a.retain(|k, v| {
            let same = b.get(k) == Some(v);
            if same {
                b.remove(k);
            }
            !same
        });
        let text = |s: &Snapshot| serde_json::to_string(s);
        let (x, y) = (text(&Snapshot::Files { root, files: a, capped })?, text(&Snapshot::Files { root: root2, files: b, capped: capped2 })?);
        app.db.with(|c| c.execute("UPDATE turns SET before = ?1, after = ?2 WHERE task_id = ?3", params![x, y, task]))?;
    }
    Ok(())
}

/// Now, and every hour.
pub fn start(app: Arc<App>) {
    tokio::spawn(async move {
        loop {
            let a = app.clone();
            if let Ok(n @ 1..) = tokio::task::spawn_blocking(move || sweep(&a, Utc::now())).await {
                tracing::info!("deleted {n} old task(s) (keep_days in relay.toml)");
            }
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(3600)) => {}
                _ = app.shutdown.cancelled() => break,
            }
        }
    });
}

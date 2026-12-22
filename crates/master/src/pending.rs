//! What waits for the orchestrator's decision: pure rules over task state.

use chrono::{DateTime, Utc};
use cluster_protocol::TaskStatus;

use crate::db::{Db, TaskRow};
use crate::github::{CiOverall, CiStatus};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub task_id: i64,
    pub repo: String,
    pub title: String,
    pub action: &'static str,
    pub reason: String,
    pub since: DateTime<Utc>,
    pub pr: Option<i32>,
    pub head_sha: Option<String>,
}

fn one_line(s: &str, max: usize) -> String {
    let line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    line.chars().take(max).collect()
}

pub(crate) fn since(task: &TaskRow) -> DateTime<Utc> {
    task.finished_at.unwrap_or(task.updated_at)
}

pub fn classify(
    task: &TaskRow,
    question: Option<&str>,
    last_verdict: Option<&str>,
    ci: Option<&CiStatus>,
) -> Option<Pending> {
    let status = task.status();
    let pending = |action: &'static str, reason: String| Pending {
        task_id: task.id,
        repo: task.repo.clone(),
        title: task.title.clone(),
        action,
        reason,
        since: since(task),
        pr: task.pr_number,
        head_sha: task.head_sha.clone(),
    };
    match status {
        TaskStatus::NeedsInput => Some(pending(
            "answer_question",
            question.map(|q| one_line(q, 200)).unwrap_or_default(),
        )),
        TaskStatus::Review => {
            if let Some(ci) = ci.filter(|c| c.overall == CiOverall::Failure) {
                let names: Vec<&str> = ci
                    .checks
                    .iter()
                    .filter(|c| c.state == "failure")
                    .map(|c| c.name.as_str())
                    .take(3)
                    .collect();
                let reason = if names.is_empty() {
                    "CI упал".to_string()
                } else {
                    format!("CI упал: {}", names.join(", "))
                };
                return Some(pending("resolve_ci_failure", reason));
            }
            if task
                .report
                .as_ref()
                .and_then(|r| r.0.verify.as_ref())
                .is_some_and(|v| !v.passed)
            {
                return Some(pending(
                    "manual_review",
                    "проверка агента не прошла".to_string(),
                ));
            }
            if let Some(note) = task
                .review_note
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty())
            {
                return Some(pending("manual_review", one_line(note, 200)));
            }
            if last_verdict == Some("approve") {
                let mut reason = String::from("пред-ревью одобрило");
                if ci.is_some_and(|c| c.overall == CiOverall::Pending) {
                    reason.push_str(", CI ещё идёт");
                }
                return Some(pending("merge", reason));
            }
            Some(pending("manual_review", "пред-ревью не было".to_string()))
        }
        TaskStatus::Failed => {
            let reason = task
                .failure_reason
                .as_deref()
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .map(|r| one_line(r, 200))
                .unwrap_or_else(|| "причина неизвестна".to_string());
            Some(pending("decide_failed", reason))
        }
        _ => None,
    }
}

pub async fn waiting(db: &Db, repo: Option<&str>) -> sqlx::Result<Vec<TaskRow>> {
    crate::db::pending_tasks(db, repo, None).await
}

pub async fn waiting_filtered(
    db: &Db,
    repo: Option<&str>,
    batch_id: Option<&str>,
) -> sqlx::Result<Vec<TaskRow>> {
    crate::db::pending_tasks(db, repo, batch_id).await
}

pub(crate) fn wait_text(since: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = (now - since).num_seconds().max(0);
    if secs < 3600 {
        format!("{} мин", secs / 60)
    } else if secs < 2 * 86400 {
        format!("{} ч", secs / 3600)
    } else {
        format!("{} дн", secs / 86400)
    }
}

pub fn footer(tasks: &[TaskRow], skip: &[i64], now: DateTime<Utc>) -> Option<String> {
    let mut waiting: Vec<&TaskRow> = tasks
        .iter()
        .filter(|t| !skip.contains(&t.id))
        .filter(|t| now - since(t) >= chrono::Duration::minutes(10))
        .collect();
    waiting.sort_by_key(|t| since(t));
    let total = waiting.len();
    if total == 0 {
        return None;
    }
    let shown = &waiting[..total.min(5)];
    let mut groups: Vec<(&str, Vec<String>)> = Vec::new();
    for t in shown {
        let item = format!("#{} ({})", t.id, wait_text(since(t), now));
        if let Some((_, items)) = groups.iter_mut().find(|(repo, _)| *repo == t.repo.as_str()) {
            items.push(item);
        } else {
            groups.push((t.repo.as_str(), vec![item]));
        }
    }
    let parts: Vec<String> = groups
        .iter()
        .map(|(repo, items)| format!("{repo}: {}", items.join(", ")))
        .collect();
    let mut s = format!("⚠ Ждут решения: {}", parts.join("; "));
    if total > shown.len() {
        s.push_str(&format!("; и ещё {}", total - shown.len()));
    }
    s.push_str(". Подробно: get_pending_actions.");
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::CiCheck;
    use cluster_protocol::{Outcome, Report, VerifyResult};
    use sqlx::types::Json;

    fn task(status: &str) -> TaskRow {
        let now = DateTime::parse_from_rfc3339("2026-12-22T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        TaskRow {
            id: 1,
            title: "title".into(),
            repo: "Ametas/anime-digest".into(),
            base_branch: "main".into(),
            branch: "agent/task-1".into(),
            spec: String::new(),
            acceptance: Json(vec![]),
            verify_cmd: None,
            model: None,
            effort: None,
            timeout_sec: 60,
            priority: 0,
            status: status.into(),
            failure_reason: None,
            worker: None,
            attempt: 1,
            iteration: 1,
            lease_until: None,
            head_sha: None,
            pr_number: None,
            pr_url: None,
            merge_sha: None,
            report: None,
            created_at: now,
            updated_at: now,
            started_at: None,
            finished_at: None,
            sandbox: None,
            key_id: None,
            key_name: None,
            pinned_worker: None,
            review_enabled: true,
            verify_retry: false,
            review_note: None,
            activity: None,
            memory_mb: None,
            memory_request_mb: None,
            cpus_request: None,
            memory_peak_mb: None,
            resolution: None,
            resolution_note: None,
            resolution_commit: None,
            batch_id: None,
        }
    }

    fn report(verify_passed: Option<bool>) -> Json<Report> {
        Json(Report {
            task_id: 1,
            attempt: 1,
            iteration: 1,
            worker: "w".into(),
            outcome: Outcome::Pushed,
            head_sha: None,
            agent_summary: None,
            agent_exit_code: None,
            agent_log_tail: String::new(),
            files: vec![],
            diff: String::new(),
            diff_truncated: false,
            verify: verify_passed.map(|passed| VerifyResult {
                command: "c".into(),
                exit_code: Some(if passed { 0 } else { 1 }),
                passed,
                timed_out: false,
                output_tail: String::new(),
            }),
            error: None,
            duration_sec: 0,
            model: None,
            usage: None,
            base_sync: None,
            memory_peak_mb: None,
            token_stats: None,
            question: None,
        })
    }

    fn ci(overall: CiOverall, failed: &[&str]) -> CiStatus {
        CiStatus {
            overall,
            checks: failed
                .iter()
                .map(|name| CiCheck {
                    name: (*name).into(),
                    state: "failure".into(),
                    url: None,
                    job_id: None,
                    github_actions: false,
                })
                .collect(),
            hint: None,
        }
    }

    #[test]
    fn classify_needs_input_truncates_question_to_one_line() {
        let t = task("needs_input");
        let long = format!("first line\nsecond line {}", "x".repeat(300));
        let p = classify(&t, Some(&long), None, None).unwrap();
        assert_eq!(p.action, "answer_question");
        assert!(!p.reason.contains('\n'));
        assert_eq!(p.reason.chars().count(), 200);
        assert!(p.reason.starts_with("first line second line "));
    }

    #[test]
    fn classify_ci_failure_wins_over_approve_and_names_three_checks() {
        let mut t = task("review");
        t.review_note = Some("note".into());
        let ci = ci(CiOverall::Failure, &["a", "b", "c", "d"]);
        let p = classify(&t, None, Some("approve"), Some(&ci)).unwrap();
        assert_eq!(p.action, "resolve_ci_failure");
        assert_eq!(p.reason, "CI упал: a, b, c");
    }

    #[test]
    fn classify_failed_verification_wins_over_note() {
        let mut t = task("review");
        t.report = Some(report(Some(false)));
        t.review_note = Some("note".into());
        let p = classify(&t, None, Some("approve"), None).unwrap();
        assert_eq!(p.action, "manual_review");
        assert_eq!(p.reason, "проверка агента не прошла");
    }

    #[test]
    fn classify_review_note_is_manual_review() {
        let mut t = task("review");
        t.review_note = Some("ревьюер не одобрил после 2 кругов".into());
        let p = classify(&t, None, Some("approve"), None).unwrap();
        assert_eq!(p.action, "manual_review");
        assert_eq!(p.reason, "ревьюер не одобрил после 2 кругов");
    }

    #[test]
    fn classify_approve_merges_and_mentions_pending_ci() {
        let t = task("review");
        let p = classify(&t, None, Some("approve"), None).unwrap();
        assert_eq!(p.action, "merge");
        assert_eq!(p.reason, "пред-ревью одобрило");
        let pending = CiStatus {
            overall: CiOverall::Pending,
            checks: vec![],
            hint: None,
        };
        let p = classify(&t, None, Some("approve"), Some(&pending)).unwrap();
        assert_eq!(p.reason, "пред-ревью одобрило, CI ещё идёт");
    }

    #[test]
    fn classify_review_without_verdict_is_manual_review() {
        let t = task("review");
        let p = classify(&t, None, None, None).unwrap();
        assert_eq!(p.action, "manual_review");
        assert_eq!(p.reason, "пред-ревью не было");
    }

    #[test]
    fn classify_failed_uses_reason_or_unknown() {
        let mut t = task("failed");
        t.failure_reason = Some(format!("error: {}\nmore {}", "y".repeat(250), "z"));
        let p = classify(&t, None, None, None).unwrap();
        assert_eq!(p.action, "decide_failed");
        assert!(!p.reason.contains('\n'));
        assert_eq!(p.reason.chars().count(), 200);

        let t = task("failed");
        let p = classify(&t, None, None, None).unwrap();
        assert_eq!(p.reason, "причина неизвестна");
    }

    #[test]
    fn classify_ignores_other_statuses() {
        for status in ["queued", "running", "pre_review", "merged", "cancelled"] {
            assert!(classify(&task(status), Some("q"), Some("approve"), None).is_none());
        }
    }

    #[test]
    fn classify_uses_finished_at_or_updated_at() {
        let mut t = task("failed");
        let updated = DateTime::parse_from_rfc3339("2026-12-22T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let finished = DateTime::parse_from_rfc3339("2026-12-22T11:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        t.updated_at = updated;
        assert_eq!(classify(&t, None, None, None).unwrap().since, updated);
        t.finished_at = Some(finished);
        assert_eq!(classify(&t, None, None, None).unwrap().since, finished);
    }

    fn wait_task(id: i64, repo: &str, minutes: i64) -> TaskRow {
        let mut t = task("review");
        t.id = id;
        t.repo = repo.into();
        t.finished_at = Some(
            DateTime::parse_from_rfc3339("2026-12-22T12:00:00Z")
                .unwrap()
                .with_timezone(&Utc)
                - chrono::Duration::minutes(minutes),
        );
        t
    }

    #[test]
    fn footer_groups_limits_and_counts_rest() {
        let now = DateTime::parse_from_rfc3339("2026-12-22T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let tasks = vec![
            wait_task(29, "Ametas/anime-digest", 600),
            wait_task(30, "Ametas/anime-digest", 600),
            wait_task(52, "Ametas/mcp", 12),
            wait_task(1, "o/r1", 700),
            wait_task(2, "o/r2", 800),
            wait_task(3, "o/r3", 900),
            wait_task(4, "o/r4", 1000),
            wait_task(5, "o/r5", 1100),
        ];
        let text = footer(&tasks, &[], now).unwrap();
        assert_eq!(
            text,
            "⚠ Ждут решения: o/r5: #5 (18 ч); o/r4: #4 (16 ч); o/r3: #3 (15 ч); o/r2: #2 (13 ч); o/r1: #1 (11 ч); и ещё 3. Подробно: get_pending_actions."
        );
        let text = footer(&tasks[..3], &[], now).unwrap();
        assert_eq!(
            text,
            "⚠ Ждут решения: Ametas/anime-digest: #29 (10 ч), #30 (10 ч); Ametas/mcp: #52 (12 мин). Подробно: get_pending_actions."
        );
        let text = footer(&tasks[..3], &[29, 52], now).unwrap();
        assert_eq!(
            text,
            "⚠ Ждут решения: Ametas/anime-digest: #30 (10 ч). Подробно: get_pending_actions."
        );
    }

    #[test]
    fn footer_threshold_and_none() {
        let now = DateTime::parse_from_rfc3339("2026-12-22T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert!(footer(&[wait_task(1, "o/r", 9)], &[], now).is_none());
        assert!(footer(&[], &[], now).is_none());
        let mut t = wait_task(1, "o/r", 9);
        t.finished_at = None;
        t.updated_at = now - chrono::Duration::minutes(10);
        assert!(footer(&[t], &[], now).is_some());
        assert!(footer(&[wait_task(1, "o/r", 10)], &[1], now).is_none());
    }

    #[test]
    fn footer_duration_borders() {
        let now = DateTime::parse_from_rfc3339("2026-12-22T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let cases = [
            (59, "59 мин"),
            (60, "1 ч"),
            (47 * 60, "47 ч"),
            (48 * 60, "2 дн"),
        ];
        for (minutes, expected) in cases {
            let text = footer(&[wait_task(1, "o/r", minutes)], &[], now).unwrap();
            assert!(text.contains(&format!("#1 ({expected})")), "{text}");
        }
    }
}

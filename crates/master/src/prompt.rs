//! Builds the prompt the worker hands to the agent.

use crate::catalog::Sandbox;
use crate::db::{FeedbackRow, QuestionRow, TaskRow};

pub const BUILTIN_TEMPLATE: &str = include_str!("../prompts/developer.md");

pub fn render(
    template: &str,
    task: &TaskRow,
    feedback: &[FeedbackRow],
    questions: &[QuestionRow],
    sandbox: Option<&Sandbox>,
) -> String {
    let environment = match sandbox {
        Some(sb) => {
            let mut s = format!(
                "\n## Environment\n\nYou work in the \"{}\" sandbox",
                sb.name
            );
            if !sb.description.is_empty() {
                s.push_str(&format!(" ({})", sb.description));
            }
            s.push_str(".\n");
            if !sb.instructions.is_empty() {
                s.push_str(&format!("\n{}\n", sb.instructions.trim()));
            }
            s
        }
        None => String::new(),
    };
    let acceptance = if task.acceptance.0.is_empty() {
        String::new()
    } else {
        let items: String = task
            .acceptance
            .0
            .iter()
            .map(|a| format!("- {a}\n"))
            .collect();
        format!("\n## Acceptance criteria\n\n{items}")
    };
    let verify = match &task.verify_cmd {
        Some(cmd) => format!(
            "\n## Verification\n\nAfter you finish, the system runs `{cmd}` in this directory. Make sure it passes.\n"
        ),
        None => String::new(),
    };
    let feedback = if feedback.is_empty() {
        String::new()
    } else {
        let mut s = if task.head_sha.is_some() {
            format!(
                "\n## Review feedback\n\nThis is iteration {} of the task. The branch already contains the previous \
                 work. A reviewer looked at it and asked for the following changes; address all of them.\n",
                task.iteration
            )
        } else {
            // The earlier attempt never reached the remote (it failed before pushing).
            format!(
                "\n## Earlier attempts\n\nThis is iteration {} of the task. The earlier work was not saved, so the \
                 branch starts from the base branch again: do the whole task. Notes from the reviewer:\n",
                task.iteration
            )
        };
        for f in feedback {
            s.push_str(&format!(
                "\n### After iteration {}\n\n{}\n",
                f.iteration,
                f.feedback.trim()
            ));
        }
        s
    };
    let answers = {
        let answered: Vec<&QuestionRow> = questions.iter().filter(|q| q.answer.is_some()).collect();
        if answered.is_empty() {
            String::new()
        } else {
            let mut s = String::from("\n## Answers to your questions\n");
            for q in answered {
                let by = q.answered_by.as_deref().unwrap_or("orchestrator");
                let answer = q.answer.as_deref().unwrap_or("").trim();
                s.push_str(&format!(
                    "\n### Question (iteration {})\n{}\n\n**Answer ({by}):** {answer}\n",
                    q.iteration,
                    q.question.trim()
                ));
            }
            s.push_str("\nContinue the task using these answers.\n");
            s
        }
    };
    let left = 3 - questions.len() as i64;
    let questions_left = if left > 0 {
        format!("You may ask {left} more question(s).")
    } else {
        "You may not ask more questions: decide yourself and explain the choice in the report."
            .to_string()
    };
    template
        .replace("{{id}}", &task.id.to_string())
        .replace("{{title}}", &task.title)
        .replace("{{branch}}", &task.branch)
        .replace("{{base_branch}}", &task.base_branch)
        .replace("{{acceptance}}", &acceptance)
        .replace("{{verify}}", &verify)
        .replace("{{environment}}", &environment)
        .replace("{{feedback}}", &feedback)
        .replace("{{answers}}", &answers)
        .replace("{{questions_left}}", &questions_left)
        // Spec last, so placeholders inside user text are left alone.
        .replace("{{spec}}", task.spec.trim())
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use cluster_protocol::TaskStatus;
    use sqlx::types::Json;

    use super::{BUILTIN_TEMPLATE, render};
    use crate::db::{QuestionRow, TaskRow};

    fn task() -> TaskRow {
        let now = Utc::now();
        TaskRow {
            id: 1,
            title: "t".into(),
            repo: "o/r".into(),
            base_branch: "main".into(),
            branch: "agent/task-1".into(),
            spec: "spec".into(),
            acceptance: Json(vec![]),
            verify_cmd: None,
            model: None,
            effort: None,
            timeout_sec: 60,
            priority: 0,
            status: TaskStatus::Queued.as_str().into(),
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
            review_enabled: false,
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

    fn question(iteration: i32, question: &str, answer: Option<&str>) -> QuestionRow {
        let now = Utc::now();
        QuestionRow {
            id: iteration as i64,
            iteration,
            question: question.into(),
            answer: answer.map(str::to_string),
            answered_by: answer.map(|_| "orchestrator".to_string()),
            reviewer_note: None,
            created_at: now,
            answered_at: answer.map(|_| now),
        }
    }

    #[test]
    fn questions_left_counts_asked_questions() {
        let none = render(BUILTIN_TEMPLATE, &task(), &[], &[], None);
        assert!(none.contains("You may ask 3 more question(s)."));
        let one = render(
            BUILTIN_TEMPLATE,
            &task(),
            &[],
            &[question(1, "Which?", Some("A"))],
            None,
        );
        assert!(one.contains("You may ask 2 more question(s)."));
        let three = render(
            BUILTIN_TEMPLATE,
            &task(),
            &[],
            &[
                question(1, "q1", Some("a1")),
                question(2, "q2", Some("a2")),
                question(3, "q3", None),
            ],
            None,
        );
        assert!(three.contains(
            "You may not ask more questions: decide yourself and explain the choice in the report."
        ));
    }

    #[test]
    fn answers_section_lists_answered_questions_after_feedback() {
        let feedback = crate::db::FeedbackRow {
            iteration: 1,
            feedback: "fix it".into(),
            created_at: Utc::now(),
        };
        let text = render(
            BUILTIN_TEMPLATE,
            &task(),
            &[feedback],
            &[
                question(1, "Which option?", Some("Use A")),
                question(2, "Unanswered", None),
            ],
            None,
        );
        assert!(text.contains("## Answers to your questions"));
        assert!(text.contains(
            "### Question (iteration 1)\nWhich option?\n\n**Answer (orchestrator):** Use A"
        ));
        assert!(text.contains("Continue the task using these answers."));
        assert!(!text.contains("### Question (iteration 2)"));
        assert!(text.find("fix it").unwrap() < text.find("## Answers to your questions").unwrap());
    }
}

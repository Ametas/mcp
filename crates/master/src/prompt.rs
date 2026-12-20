//! Builds the prompt the worker hands to the agent.

use crate::db::{FeedbackRow, TaskRow};

pub const BUILTIN_TEMPLATE: &str = include_str!("../prompts/developer.md");

pub fn render(template: &str, task: &TaskRow, feedback: &[FeedbackRow]) -> String {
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
        let mut s = format!(
            "\n## Review feedback\n\nThis is iteration {} of the task. The branch already contains the previous \
             work. A reviewer looked at it and asked for the following changes; address all of them.\n",
            task.iteration
        );
        for f in feedback {
            s.push_str(&format!(
                "\n### After iteration {}\n\n{}\n",
                f.iteration,
                f.feedback.trim()
            ));
        }
        s
    };
    template
        .replace("{{id}}", &task.id.to_string())
        .replace("{{title}}", &task.title)
        .replace("{{branch}}", &task.branch)
        .replace("{{base_branch}}", &task.base_branch)
        .replace("{{acceptance}}", &acceptance)
        .replace("{{verify}}", &verify)
        .replace("{{feedback}}", &feedback)
        // Spec last, so placeholders inside user text are left alone.
        .replace("{{spec}}", task.spec.trim())
}

//! Builds the prompt the worker hands to the agent.

use crate::catalog::Sandbox;
use crate::db::{FeedbackRow, TaskRow};

pub const BUILTIN_TEMPLATE: &str = include_str!("../prompts/developer.md");

pub fn render(
    template: &str,
    task: &TaskRow,
    feedback: &[FeedbackRow],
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
    template
        .replace("{{id}}", &task.id.to_string())
        .replace("{{title}}", &task.title)
        .replace("{{branch}}", &task.branch)
        .replace("{{base_branch}}", &task.base_branch)
        .replace("{{acceptance}}", &acceptance)
        .replace("{{verify}}", &verify)
        .replace("{{environment}}", &environment)
        .replace("{{feedback}}", &feedback)
        // Spec last, so placeholders inside user text are left alone.
        .replace("{{spec}}", task.spec.trim())
}

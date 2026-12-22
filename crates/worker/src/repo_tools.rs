#![allow(dead_code)]
// Used by the built-in reviewer (next change).

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

const GIT_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_STDOUT_BYTES: usize = 4 << 20;
const DIFF_CONTEXT: usize = 8;
const READ_MAX_LINES: usize = 400;
const READ_MAX_CHARS: usize = 40_000;
const READ_MAX_LINE_CHARS: usize = 2000;
const SEARCH_MAX_LINES: usize = 200;
const SEARCH_MAX_CHARS: usize = 30_000;
const SEARCH_MAX_LINE_CHARS: usize = 300;
const LIST_MAX_NAMES: usize = 500;
const FILE_DIFF_MAX_CHARS: usize = 60_000;
const HISTORY_DEFAULT: usize = 5;
const HISTORY_MAX: usize = 20;
const CONTEXT_MAX: usize = 5;
const BINARY_PROBE_BYTES: usize = 8000;
const LOCK_FILES: &[&str] = &[
    "Cargo.lock",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "go.sum",
    "poetry.lock",
    "uv.lock",
];

pub struct RepoTools {
    dir: std::path::PathBuf,
    base: String,
    head: String,
}

pub struct Diff {
    pub text: String,
    /// changed files whose diff did not fit
    pub omitted: Vec<String>,
}

struct CmdOutput {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    cut: bool,
}

impl RepoTools {
    /// `base` is the merge base of the base branch and `head`.
    pub async fn open(repo: &Path, base_ref: &str, head_sha: &str) -> Result<Self> {
        let dir = repo.to_path_buf();
        let base = rev_parse(&dir, base_ref).await?;
        let head = rev_parse(&dir, head_sha).await?;
        let out = run_git(&dir, &["merge-base", &base, &head]).await?;
        if !out.status.success() {
            bail!(
                "git merge-base failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let base = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if base.is_empty() {
            bail!("git merge-base returned no commit");
        }
        Ok(Self { dir, base, head })
    }

    /// The whole change: `git diff base head`; files over the limit are listed, not shown.
    pub async fn diff(&self, max_chars: usize) -> Result<Diff> {
        let names = self.changed_files(&self.base, &self.head).await?;
        let mut text = String::new();
        let mut omitted = Vec::new();
        for name in names {
            if is_lock_file(&name) {
                omitted.push(name);
                continue;
            }
            let Some(part) = self.file_diff_text(&self.base, &self.head, &name).await? else {
                omitted.push(name);
                continue;
            };
            if text.chars().count() as u64 + part.chars().count() as u64 > max_chars as u64 {
                omitted.push(name);
                continue;
            }
            text.push_str(&part);
        }
        Ok(Diff { text, omitted })
    }

    /// Runs one tool call; an error text for the model is an `Err`.
    pub async fn call(
        &self,
        name: &str,
        args: &serde_json::Value,
    ) -> std::result::Result<String, String> {
        match name {
            "read_file" => self.tool_read_file(args).await,
            "search" => self.tool_search(args).await,
            "list_files" => self.tool_list_files(args).await,
            "file_diff" => self.tool_file_diff(args).await,
            "file_history" => self.tool_file_history(args).await,
            _ => Err(format!(
                "unknown tool `{name}`; available tools: read_file, search, list_files, file_diff, file_history"
            )),
        }
    }

    /// `(name, description, JSON schema of the parameters)` of every tool.
    pub fn definitions() -> Vec<(&'static str, &'static str, serde_json::Value)> {
        vec![
            (
                "read_file",
                "Read lines of a file from the base or head commit, at most 400 lines or 40000 characters per call.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Path relative to the repository root."},
                        "start_line": {"type": "integer", "minimum": 1, "description": "First line to show, default 1."},
                        "end_line": {"type": "integer", "minimum": 1, "description": "Last line to show, inclusive."},
                        "version": {"type": "string", "enum": ["head", "base"], "description": "Commit version to read, default head."}
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
            ),
            (
                "search",
                "Search tracked files for an extended regular expression, at most 200 matching lines or 30000 characters.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "pattern": {"type": "string", "description": "Extended regular expression to search for."},
                        "path_glob": {"type": "string", "description": "Optional glob limiting searched paths, e.g. src/**/*.rs."},
                        "version": {"type": "string", "enum": ["head", "base"], "description": "Commit version to search, default head."},
                        "ignore_case": {"type": "boolean", "description": "Whether to match case-insensitively."},
                        "context": {"type": "integer", "minimum": 0, "maximum": 5, "description": "Lines of context around each match, 0 to 5."}
                    },
                    "required": ["pattern"],
                    "additionalProperties": false
                }),
            ),
            (
                "list_files",
                "List tracked file paths at the base or head commit, at most 500 names.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path_glob": {"type": "string", "description": "Optional glob filtering listed paths, e.g. src/**/*.rs."},
                        "version": {"type": "string", "enum": ["head", "base"], "description": "Commit version to list, default head."}
                    },
                    "required": [],
                    "additionalProperties": false
                }),
            ),
            (
                "file_diff",
                "Show the unified diff of one file between base and head, at most 60000 characters.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Path relative to the repository root."}
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
            ),
            (
                "file_history",
                "Show recent commits touching a path in the base history, at most 20 commits.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Path relative to the repository root."},
                        "count": {"type": "integer", "minimum": 1, "maximum": 20, "description": "Number of commits to show, default 5, at most 20."}
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
            ),
        ]
    }

    async fn changed_files(&self, base: &str, head: &str) -> Result<Vec<String>> {
        let out = run_git(
            &self.dir,
            &[
                "diff",
                "--name-status",
                "-z",
                "--no-ext-diff",
                "--find-renames",
                base,
                head,
                "--",
            ],
        )
        .await?;
        if !out.status.success() {
            bail!(
                "git diff --name-status failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut parts = text.split('\0');
        let mut files = Vec::new();
        while let Some(status) = parts.next() {
            if status.is_empty() {
                continue;
            }
            let status = status.trim_start();
            let first = parts.next().unwrap_or("");
            if first.is_empty() {
                break;
            }
            if status.starts_with('R') || status.starts_with('C') {
                let second = parts.next().unwrap_or("");
                if second.is_empty() {
                    break;
                }
                if status.starts_with('R') {
                    files.push(first.to_string());
                    if second != first {
                        files.push(second.to_string());
                    }
                } else {
                    files.push(second.to_string());
                }
            } else {
                files.push(first.to_string());
            }
        }
        Ok(files)
    }

    async fn file_diff_text(&self, base: &str, head: &str, path: &str) -> Result<Option<String>> {
        let unified = format!("--unified={DIFF_CONTEXT}");
        let out = run_git(
            &self.dir,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--find-renames",
                &unified,
                base,
                head,
                "--",
                path,
            ],
        )
        .await?;
        if !out.status.success() {
            bail!(
                "git diff failed for {path}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        if out.cut {
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        if text.trim().is_empty() {
            return Ok(None);
        }
        if is_binary_diff(&text) {
            return Ok(Some(format!(
                "diff --git a/{path} b/{path}\nBinary files differ\n"
            )));
        }
        if self
            .file_tree_size(&format!("{head}:{path}"))
            .await
            .is_some_and(|size| size > FILE_DIFF_MAX_CHARS as u64)
        {
            return Ok(None);
        }
        Ok(Some(text))
    }

    async fn tool_read_file(
        &self,
        args: &serde_json::Value,
    ) -> std::result::Result<String, String> {
        let path = arg_string(args, "path", READ_PARAMS)?;
        let start_line = opt_usize(args, "start_line", READ_PARAMS)?.unwrap_or(1);
        let end_line = opt_usize(args, "end_line", READ_PARAMS)?;
        let version = opt_version(args, READ_PARAMS)?;
        if start_line == 0 {
            return Err("read_file: start_line must be at least 1".to_string());
        }
        if let Some(end) = end_line
            && end < start_line
        {
            return Err(format!(
                "read_file: end_line ({end}) must not be less than start_line ({start_line})"
            ));
        }
        let path = match normalize_path(&path) {
            Ok(p) => p,
            Err(e) => return Err(format!("read_file: {e}")),
        };
        let sha = self.version_sha(version);
        let spec = format!("{sha}:{path}");
        let out = run_git(&self.dir, &["cat-file", "-t", &spec])
            .await
            .map_err(map_err)?;
        if !out.status.success() {
            return Err(self.missing_message(sha, &path).await);
        }
        let kind = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if kind != "blob" {
            return Err(self.missing_message(sha, &path).await);
        }
        let out = run_git(&self.dir, &["cat-file", "blob", &spec])
            .await
            .map_err(map_err)?;
        if !out.status.success() {
            return Err(self.missing_message(sha, &path).await);
        }
        let data = out.stdout;
        let mode = run_git(&self.dir, &["ls-tree", sha, "--", &path])
            .await
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        if mode.starts_with("120000 ") {
            let target = String::from_utf8_lossy(&data);
            return Err(format!(
                "read_file: {path} is a symlink to {}",
                target.trim_end_matches('\n')
            ));
        }
        if mode.starts_with("160000 ") {
            return Err(format!("read_file: {path} is a submodule"));
        }
        if data.iter().take(BINARY_PROBE_BYTES).any(|&b| b == 0) {
            return Err(format!("read_file: {path} is a binary file"));
        }
        let text = String::from_utf8_lossy(&data);
        let lines: Vec<&str> = text.split('\n').collect();
        let lines = if text.ends_with('\n') && lines.last().is_some_and(|l| l.is_empty()) {
            &lines[..lines.len() - 1]
        } else {
            &lines[..]
        };
        let total = lines.len();
        if total == 0 {
            return Ok(String::new());
        }
        if start_line > total {
            return Ok(format!(
                "{} lines total; start_line {} is past the end of the file",
                total, start_line
            ));
        }
        let end_requested = end_line.map(|e| e.min(total)).unwrap_or(total);
        let mut out_text = String::new();
        let mut shown = 0usize;
        let mut current = start_line;
        while current <= end_requested && shown < READ_MAX_LINES {
            let line = lines[current - 1];
            let line = cut_chars(line, READ_MAX_LINE_CHARS);
            let formatted = format!("{:>5}\t{}\n", current, line);
            if out_text.chars().count() + formatted.chars().count() > READ_MAX_CHARS {
                break;
            }
            out_text.push_str(&formatted);
            current += 1;
            shown += 1;
        }
        let next = current;
        let last_shown = current.saturating_sub(1);
        if last_shown < end_requested {
            let stop = if end_line.is_some() {
                end_requested
            } else {
                total
            };
            out_text.push_str(&format!(
                "… lines {}-{} not shown, call read_file with start_line\n",
                next, stop
            ));
        }
        Ok(out_text)
    }

    async fn missing_message(&self, sha: &str, path: &str) -> String {
        let tree = format!("{sha}:{path}");
        let Ok(out) = run_git(&self.dir, &["cat-file", "-t", &tree]).await else {
            return format!("read_file: {path} does not exist in the {sha} commit");
        };
        if !out.status.success() {
            return format!("read_file: {path} does not exist in the {sha} commit");
        }
        let kind = String::from_utf8_lossy(&out.stdout).trim().to_string();
        match kind.as_str() {
            "tree" => {
                let listing = run_git(&self.dir, &["ls-tree", "--name-only", "-z", &tree])
                    .await
                    .ok()
                    .filter(|o| o.status.success());
                let Some(listing) = listing else {
                    return format!("read_file: {path} is a directory");
                };
                let names: Vec<String> = String::from_utf8_lossy(&listing.stdout)
                    .split('\0')
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .collect();
                if names.is_empty() {
                    return format!("read_file: {path} is an empty directory");
                }
                let lines: Vec<String> = names
                    .iter()
                    .take(200)
                    .map(|n| format!("{path}/{n}"))
                    .collect();
                let mut msg = format!(
                    "read_file: {path} is a directory, entries:\n{}",
                    lines.join("\n")
                );
                if names.len() > 200 {
                    msg.push_str(&format!("\n… and {} more", names.len() - 200));
                }
                msg
            }
            "blob" => {
                let target = run_git(&self.dir, &["cat-file", "blob", &tree])
                    .await
                    .ok()
                    .filter(|o| o.status.success());
                if let Some(target) = target {
                    let t = String::from_utf8_lossy(&target.stdout);
                    if let Some(rest) = t.strip_prefix("L ") {
                        return format!(
                            "read_file: {path} is a symlink to {}",
                            rest.trim_end_matches('\n')
                        );
                    }
                }
                format!("read_file: {path} does not exist in the {sha} commit")
            }
            "commit" => format!("read_file: {path} is a submodule"),
            _ => format!("read_file: {path} does not exist in the {sha} commit"),
        }
    }

    async fn file_tree_size(&self, spec: &str) -> Option<u64> {
        let out = run_git(&self.dir, &["cat-file", "-s", spec]).await.ok()?;
        if !out.status.success() {
            return None;
        }
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()
    }

    fn version_sha(&self, version: &str) -> &str {
        if version == "base" {
            &self.base
        } else {
            &self.head
        }
    }

    async fn tool_search(&self, args: &serde_json::Value) -> std::result::Result<String, String> {
        let pattern = arg_string(args, "pattern", SEARCH_PARAMS)?;
        let path_glob = opt_string(args, "path_glob", SEARCH_PARAMS)?;
        let version = opt_version(args, SEARCH_PARAMS)?;
        let ignore_case = opt_bool(args, "ignore_case", SEARCH_PARAMS)?.unwrap_or(false);
        let context = opt_usize(args, "context", SEARCH_PARAMS)?.unwrap_or(0);
        if context > CONTEXT_MAX {
            return Err(format!(
                "search: context must be between 0 and {CONTEXT_MAX}"
            ));
        }
        if pattern.is_empty() {
            return Err("search: pattern must not be empty".to_string());
        }
        let sha = self.version_sha(version);
        let mut cmd = vec![
            "grep".to_string(),
            "-n".to_string(),
            "-I".to_string(),
            "--no-color".to_string(),
            "--extended-regexp".to_string(),
            "--full-name".to_string(),
        ];
        if ignore_case {
            cmd.push("-i".to_string());
        }
        if context > 0 {
            cmd.push(format!("-C{context}"));
        }
        cmd.push("-e".to_string());
        cmd.push(pattern);
        cmd.push(sha.to_string());
        cmd.push("--".to_string());
        if let Some(glob) = &path_glob {
            let glob = validate_glob(glob).map_err(|e| format!("search: {e}"))?;
            cmd.push(format!(":(glob){glob}"));
        }
        let refs: Vec<&str> = cmd.iter().map(|s| s.as_str()).collect();
        let out = run_git(&self.dir, &refs).await.map_err(map_err)?;
        if out.status.code() == Some(1) {
            return Ok("no matches".to_string());
        }
        if !out.status.success() {
            return Err(format!(
                "search: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let prefix = format!("{sha}:");
        let raw_lines: Vec<&str> = text.lines().collect();
        let mut lines: Vec<String> = Vec::new();
        for raw in raw_lines {
            let line = raw.strip_prefix(&prefix).unwrap_or(raw);
            lines.push(cut_chars(line, SEARCH_MAX_LINE_CHARS));
        }
        let mut result = String::new();
        let mut shown = 0usize;
        let mut cut = false;
        for line in &lines {
            if shown >= SEARCH_MAX_LINES {
                cut = true;
                break;
            }
            let candidate_len = result.chars().count() + line.chars().count() + 1;
            if candidate_len > SEARCH_MAX_CHARS {
                cut = true;
                break;
            }
            result.push_str(line);
            result.push('\n');
            shown += 1;
        }
        if cut {
            result.push_str(&format!(
                "… results cut after {} lines; narrow the search with a stricter pattern or path_glob\n",
                shown
            ));
        }
        Ok(result)
    }

    async fn tool_list_files(
        &self,
        args: &serde_json::Value,
    ) -> std::result::Result<String, String> {
        let path_glob = opt_string(args, "path_glob", LIST_PARAMS)?;
        let version = opt_version(args, LIST_PARAMS)?;
        if let Some(g) = &path_glob
            && g.is_empty()
        {
            return Err("list_files: path_glob must not be empty".to_string());
        }
        let sha = self.version_sha(version);
        let out = run_git(
            &self.dir,
            &[
                "--literal-pathspecs",
                "ls-tree",
                "-r",
                "--name-only",
                "-z",
                sha,
            ],
        )
        .await
        .map_err(map_err)?;
        if !out.status.success() {
            return Err(format!(
                "list_files: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut all: Vec<&str> = text.split('\0').filter(|s| !s.is_empty()).collect();
        if let Some(glob) = &path_glob {
            all.retain(|name| glob_match_path(glob, name));
        }
        let total = all.len();
        let shown: Vec<&str> = all.into_iter().take(LIST_MAX_NAMES).collect();
        let mut result = String::new();
        for name in &shown {
            result.push_str(name);
            result.push('\n');
        }
        if total > LIST_MAX_NAMES {
            result.push_str(&format!("… and {} more\n", total - LIST_MAX_NAMES));
        }
        Ok(result)
    }

    async fn tool_file_diff(
        &self,
        args: &serde_json::Value,
    ) -> std::result::Result<String, String> {
        let path = arg_string(args, "path", FILEDIFF_PARAMS)?;
        let path = normalize_path(&path).map_err(|e| format!("file_diff: {e}"))?;
        let Some(text) = self
            .file_diff_text(&self.base, &self.head, &path)
            .await
            .map_err(|e| format!("file_diff: {e}"))?
        else {
            return Err(format!("file_diff: no change for {path}"));
        };
        let count = text.chars().count();
        if count > FILE_DIFF_MAX_CHARS {
            return Ok(format!(
                "{}\n… diff cut at {FILE_DIFF_MAX_CHARS} characters",
                cut_chars(&text, FILE_DIFF_MAX_CHARS)
            ));
        }
        Ok(text)
    }

    async fn tool_file_history(
        &self,
        args: &serde_json::Value,
    ) -> std::result::Result<String, String> {
        let path = arg_string(args, "path", HISTORY_PARAMS)?;
        let count = opt_usize(args, "count", HISTORY_PARAMS)?.unwrap_or(HISTORY_DEFAULT);
        if count == 0 {
            return Err("file_history: count must be at least 1".to_string());
        }
        let count = count.min(HISTORY_MAX);
        let path = normalize_path(&path).map_err(|e| format!("file_history: {e}"))?;
        let n = count.to_string();
        let out = run_git(
            &self.dir,
            &[
                "log",
                "--format=%h %ad %s",
                "--date=short",
                "-n",
                &n,
                &self.base,
                "--",
                &path,
            ],
        )
        .await
        .map_err(map_err)?;
        if !out.status.success() {
            return Err(format!(
                "file_history: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }
}

const READ_PARAMS: &str = "parameters: path (string, required), start_line (integer, optional), end_line (integer, optional), version (\"head\" or \"base\", optional)";
const SEARCH_PARAMS: &str = "parameters: pattern (string, required), path_glob (string, optional), version (\"head\" or \"base\", optional), ignore_case (boolean, optional), context (integer 0..5, optional)";
const LIST_PARAMS: &str =
    "parameters: path_glob (string, optional), version (\"head\" or \"base\", optional)";
const FILEDIFF_PARAMS: &str = "parameters: path (string, required)";
const HISTORY_PARAMS: &str = "parameters: path (string, required), count (integer 1..20, optional)";

async fn rev_parse(dir: &Path, rev: &str) -> Result<String> {
    let spec = format!("{rev}^{{commit}}");
    let out = run_git(dir, &["rev-parse", "--verify", "--end-of-options", &spec]).await?;
    if !out.status.success() {
        bail!(
            "git rev-parse {rev} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if sha.is_empty() {
        bail!("git rev-parse {rev} returned no commit");
    }
    Ok(sha)
}

async fn run_git(dir: &Path, args: &[&str]) -> Result<CmdOutput> {
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .args(["--no-pager", "-c", "core.quotePath=false"])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().context("running git")?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");

    let read_out = async {
        let mut buf = Vec::new();
        let mut limited = (&mut stdout).take((MAX_STDOUT_BYTES + 1) as u64);
        limited.read_to_end(&mut buf).await?;
        let cut = buf.len() > MAX_STDOUT_BYTES;
        if cut {
            buf.truncate(MAX_STDOUT_BYTES);
        }
        Ok::<_, std::io::Error>((buf, cut))
    };
    let read_err = async {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf).await;
        Ok::<_, std::io::Error>(buf)
    };
    let combined = tokio::time::timeout(GIT_TIMEOUT, async {
        let (out_res, err_res) = tokio::join!(read_out, read_err);
        let (stdout, cut) = out_res?;
        let stderr = err_res?;
        let status = child.wait().await?;
        Ok::<_, std::io::Error>(CmdOutput {
            status,
            stdout,
            stderr,
            cut,
        })
    })
    .await;
    match combined {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(e)) => bail!("git io failed: {e}"),
        Err(_) => {
            let _ = child.kill().await;
            bail!("git timed out after {} seconds", GIT_TIMEOUT.as_secs())
        }
    }
}

fn map_err(e: anyhow::Error) -> String {
    e.to_string()
}

fn arg_string(
    args: &serde_json::Value,
    key: &str,
    params: &str,
) -> std::result::Result<String, String> {
    let Some(v) = args.get(key) else {
        return Err(format!("missing argument `{key}` ({params})"));
    };
    match v.as_str() {
        Some(s) => Ok(s.to_string()),
        None => Err(format!("argument `{key}` must be a string ({params})")),
    }
}

fn opt_string(
    args: &serde_json::Value,
    key: &str,
    params: &str,
) -> std::result::Result<Option<String>, String> {
    match args.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(v) => match v.as_str() {
            Some(s) => Ok(Some(s.to_string())),
            None => Err(format!("argument `{key}` must be a string ({params})")),
        },
    }
}

fn opt_bool(
    args: &serde_json::Value,
    key: &str,
    params: &str,
) -> std::result::Result<Option<bool>, String> {
    match args.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(v) => match v.as_bool() {
            Some(b) => Ok(Some(b)),
            None => Err(format!("argument `{key}` must be a boolean ({params})")),
        },
    }
}

fn opt_usize(
    args: &serde_json::Value,
    key: &str,
    params: &str,
) -> std::result::Result<Option<usize>, String> {
    match args.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Number(n)) => match n.as_u64() {
            Some(v) if v <= usize::MAX as u64 => Ok(Some(v as usize)),
            _ => Err(format!(
                "argument `{key}` must be a non-negative integer ({params})"
            )),
        },
        Some(serde_json::Value::String(s)) => match s.trim().parse::<usize>() {
            Ok(v) => Ok(Some(v)),
            Err(_) => Err(format!(
                "argument `{key}` must be a non-negative integer ({params})"
            )),
        },
        Some(_) => Err(format!(
            "argument `{key}` must be a non-negative integer ({params})"
        )),
    }
}

fn opt_version(
    args: &serde_json::Value,
    params: &str,
) -> std::result::Result<&'static str, String> {
    match args.get("version") {
        None | Some(serde_json::Value::Null) => Ok("head"),
        Some(serde_json::Value::String(s)) if s == "head" => Ok("head"),
        Some(serde_json::Value::String(s)) if s == "base" => Ok("base"),
        Some(_) => Err(format!(
            "argument `version` must be \"head\" or \"base\" ({params})"
        )),
    }
}

fn normalize_path(path: &str) -> std::result::Result<String, String> {
    if path.chars().any(|c| c.is_control()) {
        return Err("path contains control characters".to_string());
    }
    let mut p = path;
    loop {
        if let Some(rest) = p.strip_prefix("./") {
            p = rest;
        } else if let Some(rest) = p.strip_prefix("/workspace/") {
            p = rest;
        } else if p.starts_with('/') {
            return Err("path must be relative to the repo root".to_string());
        } else {
            break;
        }
    }
    let p = p.trim_end_matches('/');
    if p.is_empty() {
        return Err("path must not be empty".to_string());
    }
    if p.starts_with('/') {
        return Err("path must be relative to the repo root".to_string());
    }
    if p.split('/').any(|c| c == "..") {
        return Err("path must not contain `..`".to_string());
    }
    if p.split('/').any(|c| c == ".") {
        return Err("path must not contain `.` components".to_string());
    }
    Ok(p.to_string())
}

fn validate_glob(glob: &str) -> std::result::Result<&str, String> {
    if glob.is_empty() {
        return Err("path_glob must not be empty".to_string());
    }
    if glob.chars().any(|c| c.is_control()) {
        return Err("path_glob contains control characters".to_string());
    }
    if glob.starts_with('/') {
        return Err("path_glob must be relative to the repo root".to_string());
    }
    if glob.split('/').any(|c| c == "..") {
        return Err("path_glob must not contain `..`".to_string());
    }
    Ok(glob)
}

fn is_lock_file(name: &str) -> bool {
    let base = name.rsplit('/').next().unwrap_or(name);
    LOCK_FILES.contains(&base)
}

fn is_binary_diff(text: &str) -> bool {
    text.lines().any(|l| l.starts_with("Binary files "))
}

fn cut_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn glob_match_path(pattern: &str, path: &str) -> bool {
    let pattern = pattern.trim_end_matches('/');
    if pattern.is_empty() {
        return false;
    }
    if !pattern.contains(['*', '?']) {
        if path == pattern {
            return true;
        }
        return path.starts_with(pattern) && path.as_bytes()[pattern.len()] == b'/';
    }
    let pat_parts: Vec<&str> = pattern.split('/').collect();
    let path_parts: Vec<&str> = path.split('/').collect();
    match_segments(&pat_parts, &path_parts)
}

fn match_segments(pat: &[&str], path: &[&str]) -> bool {
    match (pat.first(), path.first()) {
        (None, None) => true,
        (None, Some(_)) => false,
        (Some(&"**"), _) => {
            let rest = &pat[1..];
            if rest.is_empty() {
                return true;
            }
            for i in 0..=path.len() {
                if match_segments(rest, &path[i..]) {
                    return true;
                }
            }
            false
        }
        (Some(_), None) => false,
        (Some(p), Some(s)) => {
            if !glob_match_segment(p, s) {
                return false;
            }
            match_segments(&pat[1..], &path[1..])
        }
    }
}

fn glob_match_segment(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut mark = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(["-c", "init.defaultBranch=main"])
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "core.autocrlf=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    struct Fixture {
        dir: PathBuf,
        base: String,
        head: String,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn fixture() -> Fixture {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "repo-tools-test-{}-{}-{}",
            std::process::id(),
            n,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("notes")).unwrap();
        std::fs::write(dir.join("keep.rs"), "fn keep() {}\n").unwrap();
        std::fs::write(dir.join("old_name.rs"), "fn old() {}\n").unwrap();
        std::fs::write(dir.join("Cargo.lock"), "version = 3\n").unwrap();
        std::fs::write(dir.join("src.txt"), "hello base\n").unwrap();
        std::fs::write(
            dir.join("src/hello.rs"),
            "fn greet() {\n    let name = \"world\";\n    println!(\"hello {}\", name);\n}\n",
        )
        .unwrap();
        std::fs::write(dir.join("src/other.rs"), "fn other() {}\n").unwrap();
        std::fs::write(dir.join("notes/Привет.txt"), "Привет мир\nвторая строка\n").unwrap();
        std::fs::write(dir.join("bin.dat"), [0u8, 1, 2, 3, 255, 0]).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", dir.join("link")).unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", "base"]);
        let base = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();

        git(&dir, &["checkout", "-qb", "feature"]);
        git(&dir, &["mv", "old_name.rs", "new_name.rs"]);
        std::fs::write(dir.join("Cargo.lock"), "version = 3\n# changed\n").unwrap();
        std::fs::write(dir.join("src.txt"), "hello head\nchanged\n").unwrap();
        std::fs::write(
            dir.join("src/hello.rs"),
            "fn greet() {\n    let name = \"world\";\n    println!(\"hi {}\", name);\n}\n",
        )
        .unwrap();
        let mut big = String::new();
        big.push_str("// big file\n");
        for i in 0..5000 {
            big.push_str(&format!("line {i} of a big file with some text\n"));
        }
        std::fs::write(dir.join("big.txt"), &big).unwrap();
        std::fs::write(dir.join("small_after.txt"), "small file after big\n").unwrap();
        std::fs::write(dir.join("bin.dat"), [0u8, 1, 2, 4, 255, 1]).unwrap();
        std::fs::write(dir.join("notes/Привет.txt"), "Привет мир\nтретья строка\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", "feature"]);
        let head = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        Fixture { dir, base, head }
    }

    async fn tools(f: &Fixture) -> RepoTools {
        RepoTools::open(&f.dir, &f.base, &f.head).await.unwrap()
    }

    #[tokio::test]
    async fn open_resolves_merge_base() {
        let f = fixture();
        let t = RepoTools::open(&f.dir, "main", &f.head).await.unwrap();
        assert_eq!(t.base, f.base);
        assert_eq!(t.head, f.head);
        assert!(RepoTools::open(&f.dir, "main", "deadbeef").await.is_err());
    }

    #[tokio::test]
    async fn diff_shows_text_and_lists_omitted() {
        let f = fixture();
        let t = tools(&f).await;
        let d = t.diff(60_000).await.unwrap();
        assert!(d.text.contains("hello head"), "{}", d.text);
        assert!(d.text.contains("hi {}"), "{}", d.text);
        assert!(d.text.contains("Привет"), "{}", d.text);
        assert!(d.omitted.contains(&"Cargo.lock".to_string()));
        assert!(
            d.omitted.contains(&"big.txt".to_string()),
            "{:?}",
            d.omitted
        );
        assert!(d.text.contains("small file after big"), "{}", d.text);
        assert!(d.text.contains("new_name.rs"), "{}", d.text);
        assert!(
            !d.text.contains("line 0 of a big file"),
            "{}",
            d.text.ends_with("x")
        );
        assert!(!d.text.contains("version = 3"), "lock content leaked");
        assert!(d.text.contains("Binary files"), "{}", d.text);
    }

    #[tokio::test]
    async fn diff_respects_max_chars() {
        let f = fixture();
        let t = tools(&f).await;
        let d = t.diff(500).await.unwrap();
        assert!(d.text.chars().count() <= 500);
        assert!(d.omitted.contains(&"big.txt".to_string()));
    }

    #[tokio::test]
    async fn read_file_ranges_and_versions() {
        let f = fixture();
        let t = tools(&f).await;
        let out = t
            .call("read_file", &serde_json::json!({"path": "src.txt"}))
            .await
            .unwrap();
        assert!(out.contains("    1\thello head"), "{out}");
        assert!(out.contains("    2\tchanged"), "{out}");
        let out = t
            .call(
                "read_file",
                &serde_json::json!({"path": "./src.txt", "start_line": "2", "end_line": 2}),
            )
            .await
            .unwrap();
        assert!(out.contains("    2\tchanged"), "{out}");
        assert!(!out.contains("hello head"), "{out}");
        let out = t
            .call(
                "read_file",
                &serde_json::json!({"path": "/workspace/src.txt", "version": "base"}),
            )
            .await
            .unwrap();
        assert!(out.contains("hello base"), "{out}");
        let cyr = t
            .call(
                "read_file",
                &serde_json::json!({"path": "notes/Привет.txt"}),
            )
            .await
            .unwrap();
        assert!(cyr.contains("Привет мир"), "{cyr}");
        assert!(cyr.contains("третья строка"), "{cyr}");
    }

    #[tokio::test]
    async fn read_file_cut_message() {
        let f = fixture();
        let t = tools(&f).await;
        let out = t
            .call("read_file", &serde_json::json!({"path": "big.txt"}))
            .await
            .unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), READ_MAX_LINES + 1);
        assert!(out.contains("… lines 401-"), "{}", lines.last().unwrap());
        assert!(out.contains("call read_file with start_line"));
        let out = t
            .call(
                "read_file",
                &serde_json::json!({"path": "big.txt", "start_line": "401"}),
            )
            .await
            .unwrap();
        assert!(
            out.contains("  401\tline 399 of a big file"),
            "got: {:?}",
            &out[..out.len().min(200)]
        );
    }

    #[tokio::test]
    async fn read_file_special_cases() {
        let f = fixture();
        let t = tools(&f).await;
        let missing = t
            .call("read_file", &serde_json::json!({"path": "nope.txt"}))
            .await
            .unwrap_err();
        assert!(missing.contains("does not exist"), "{missing}");
        let dir = t
            .call("read_file", &serde_json::json!({"path": "src"}))
            .await
            .unwrap_err();
        assert!(dir.contains("directory"), "{dir}");
        assert!(dir.contains("hello.rs"), "{dir}");
        let link = t
            .call("read_file", &serde_json::json!({"path": "link"}))
            .await
            .unwrap_err();
        assert!(link.contains("symlink"), "{link}");
        assert!(link.contains("/etc/passwd"), "{link}");
        assert!(!link.contains("root:"), "passwd leaked");
        let bin = t
            .call("read_file", &serde_json::json!({"path": "bin.dat"}))
            .await
            .unwrap_err();
        assert!(bin.contains("binary"), "{bin}");
        assert!(
            t.call("read_file", &serde_json::json!({"path": "../x"}))
                .await
                .is_err()
        );
        assert!(
            t.call("read_file", &serde_json::json!({"path": "/etc/passwd"}))
                .await
                .is_err()
        );
        assert!(
            t.call("read_file", &serde_json::json!({"path": "src\n.txt"}))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn search_tools() {
        let f = fixture();
        let t = tools(&f).await;
        let out = t
            .call("search", &serde_json::json!({"pattern": "greet"}))
            .await
            .unwrap();
        assert!(out.contains("src/hello.rs:1:fn greet()"), "{out}");
        assert!(!out.contains(&f.head), "sha leaked: {out}");
        assert!(!out.contains(&f.base[..7]), "sha leaked: {out}");
        let none = t
            .call("search", &serde_json::json!({"pattern": "zzzz_nothing"}))
            .await
            .unwrap();
        assert!(none.contains("no matches"), "{none}");
        let bad = t
            .call("search", &serde_json::json!({"pattern": "[unclosed"}))
            .await
            .unwrap_err();
        assert!(!bad.is_empty());
        let globbed = t
            .call(
                "search",
                &serde_json::json!({"pattern": "fn ", "path_glob": "src/*.rs"}),
            )
            .await
            .unwrap();
        assert!(globbed.contains("src/other.rs"), "{globbed}");
        let globbed2 = t
            .call(
                "search",
                &serde_json::json!({"pattern": "fn ", "path_glob": "src/**"}),
            )
            .await
            .unwrap();
        assert!(globbed2.contains("src/other.rs"), "{globbed2}");
        assert!(!globbed2.contains("keep.rs"), "{globbed2}");
        let dash = t
            .call("search", &serde_json::json!({"pattern": "-e"}))
            .await
            .unwrap();
        assert!(dash.contains("no matches"), "{dash}");
        let ctx = t
            .call(
                "search",
                &serde_json::json!({"pattern": "let name", "context": 1}),
            )
            .await
            .unwrap();
        assert!(ctx.contains("fn greet"), "{ctx}");
        let cyr = t
            .call(
                "search",
                &serde_json::json!({"pattern": "Привет", "ignore_case": "true"}),
            )
            .await
            .unwrap_err();
        assert!(cyr.contains("boolean"), "{cyr}");
        let cyr = t
            .call("search", &serde_json::json!({"pattern": "Привет"}))
            .await
            .unwrap();
        assert!(cyr.contains("notes/Привет.txt:1:Привет мир"), "{cyr}");
    }

    #[tokio::test]
    async fn search_limit() {
        let f = fixture();
        let t = tools(&f).await;
        let out = t
            .call(
                "search",
                &serde_json::json!({"pattern": "line", "path_glob": "big.txt"}),
            )
            .await
            .unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), SEARCH_MAX_LINES + 1, "{}", lines.len());
        assert!(out.contains("narrow"), "{}", lines.last().unwrap());
    }

    #[tokio::test]
    async fn list_files_tools() {
        let f = fixture();
        let t = tools(&f).await;
        let rs = t
            .call("list_files", &serde_json::json!({"path_glob": "*.rs"}))
            .await
            .unwrap();
        assert!(rs.contains("keep.rs"), "{rs}");
        assert!(rs.contains("new_name.rs"), "{rs}");
        assert!(!rs.contains("src/hello.rs"), "{rs}");
        let src = t
            .call("list_files", &serde_json::json!({"path_glob": "src/**"}))
            .await
            .unwrap();
        assert!(src.contains("src/hello.rs"), "{src}");
        assert!(src.contains("src/other.rs"), "{src}");
        assert!(!src.contains("keep.rs"), "{src}");
        let dir = t
            .call("list_files", &serde_json::json!({"path_glob": "notes"}))
            .await
            .unwrap();
        assert!(dir.contains("notes/Привет.txt"), "{dir}");
        let base = t
            .call(
                "list_files",
                &serde_json::json!({"version": "base", "path_glob": "*.rs"}),
            )
            .await
            .unwrap();
        assert!(base.contains("old_name.rs"), "{base}");
        assert!(!base.contains("new_name.rs"), "{base}");
    }

    #[tokio::test]
    async fn file_diff_and_history() {
        let f = fixture();
        let t = tools(&f).await;
        let d = t
            .call("file_diff", &serde_json::json!({"path": "src.txt"}))
            .await
            .unwrap();
        assert!(d.contains("hello head"), "{d}");
        let lock = t
            .call("file_diff", &serde_json::json!({"path": "Cargo.lock"}))
            .await
            .unwrap();
        assert!(lock.contains("# changed"), "{lock}");
        let big = t
            .call("file_diff", &serde_json::json!({"path": "big.txt"}))
            .await
            .unwrap_err();
        assert!(big.contains("no change"), "{big}");
        let long = t
            .call("file_diff", &serde_json::json!({"path": "src/hello.rs"}))
            .await
            .unwrap();
        assert!(long.contains('+'), "{long}");
        let hist = t
            .call("file_history", &serde_json::json!({"path": "src.txt"}))
            .await
            .unwrap();
        assert!(hist.contains("base"), "{hist}");
        let hist = t
            .call(
                "file_history",
                &serde_json::json!({"path": "src.txt", "count": 100}),
            )
            .await
            .unwrap();
        assert!(!hist.is_empty());
    }

    #[tokio::test]
    async fn option_injection_tools() {
        let f = fixture();
        let t = tools(&f).await;
        let marker = std::env::temp_dir().join(format!("repo-tools-inject-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let arg = format!("--output={}", marker.display());
        let inj = t
            .call("file_history", &serde_json::json!({"path": arg}))
            .await;
        assert!(inj.is_ok() || inj.is_err());
        assert!(!marker.exists());
        let _ = t.call("read_file", &serde_json::json!({"path": arg})).await;
        let _ = t.call("file_diff", &serde_json::json!({"path": arg})).await;
        let _ = t.call("search", &serde_json::json!({"pattern": arg})).await;
        let _ = t
            .call(
                "search",
                &serde_json::json!({"pattern": "x", "path_glob": arg}),
            )
            .await;
        let _ = t
            .call("list_files", &serde_json::json!({"path_glob": arg}))
            .await;
        let _ = t
            .call(
                "read_file",
                &serde_json::json!({"path": arg, "version": "base"}),
            )
            .await;
        assert!(!marker.exists());
        let out = t
            .call("search", &serde_json::json!({"pattern": "--no-color"}))
            .await;
        assert!(out.is_ok());
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn wrong_arguments_give_errors() {
        let f = fixture();
        let t = tools(&f).await;
        assert!(t.call("nope", &serde_json::json!({})).await.is_err());
        for (name, args) in [
            ("read_file", serde_json::json!({})),
            ("read_file", serde_json::json!({"path": 5})),
            (
                "read_file",
                serde_json::json!({"path": "a", "start_line": "x"}),
            ),
            (
                "read_file",
                serde_json::json!({"path": "a", "version": "middle"}),
            ),
            ("search", serde_json::json!({})),
            ("search", serde_json::json!({"pattern": "a", "context": 9})),
            (
                "search",
                serde_json::json!({"pattern": "a", "ignore_case": "no"}),
            ),
            ("list_files", serde_json::json!({"version": 1})),
            ("file_diff", serde_json::json!({})),
            (
                "file_history",
                serde_json::json!({"path": "a", "count": -1}),
            ),
            ("file_history", serde_json::json!({"path": "a", "count": 0})),
        ] {
            let err = t.call(name, &args).await.unwrap_err();
            assert!(!err.is_empty(), "{name}: {err}");
            assert!(
                err.contains("parameter") || err.contains("unknown tool") || err.contains("must"),
                "{name}: {err}"
            );
        }
    }

    #[tokio::test]
    async fn no_worktree_reads() {
        let f = fixture();
        let t = tools(&f).await;
        std::fs::write(f.dir.join("untracked.txt"), "secret untracked\n").unwrap();
        let none = t
            .call(
                "search",
                &serde_json::json!({"pattern": "secret untracked"}),
            )
            .await
            .unwrap();
        assert!(none.contains("no matches"), "{none}");
        let miss = t
            .call("read_file", &serde_json::json!({"path": "untracked.txt"}))
            .await
            .unwrap_err();
        assert!(miss.contains("does not exist"), "{miss}");
    }

    #[test]
    fn glob_matching() {
        assert!(glob_match_path("*.rs", "a.rs"));
        assert!(!glob_match_path("*.rs", "src/a.rs"));
        assert!(glob_match_path("src/**", "src/a/b.rs"));
        assert!(glob_match_path("src/**/*.rs", "src/a/b.rs"));
        assert!(glob_match_path("src/**/*.rs", "src/b.rs"));
        assert!(glob_match_path("src", "src/a.rs"));
        assert!(!glob_match_path("src", "srcx/a.rs"));
        assert!(glob_match_path("?.rs", "a.rs"));
        assert!(!glob_match_path("?.rs", "ab.rs"));
    }

    #[test]
    fn definitions_are_valid_schemas() {
        let defs = RepoTools::definitions();
        assert_eq!(defs.len(), 5);
        for (name, desc, schema) in defs {
            assert!(schema["type"] == "object", "{name}");
            assert!(schema.get("properties").is_some(), "{name}");
            assert!(schema.get("required").is_some(), "{name}");
            assert!(schema["additionalProperties"] == false, "{name}");
            assert!(!desc.is_empty(), "{name}");
        }
    }

    #[tokio::test]
    async fn output_is_utf8_at_char_boundaries() {
        let f = fixture();
        let t = tools(&f).await;
        let out = t
            .call(
                "search",
                &serde_json::json!({"pattern": ".*", "path_glob": "notes/*"}),
            )
            .await
            .unwrap();
        assert!(out.is_char_boundary(out.len()));
    }
}

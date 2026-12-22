use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStdout, Command};

const GIT_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_STDOUT_BYTES: usize = 4 << 20;
const DIFF_CONTEXT: usize = 8;
const READ_MAX_LINES: usize = 400;
const READ_MAX_CHARS: usize = 40_000;
const READ_MAX_LINE_CHARS: usize = 2000;
const READ_MAX_LINE_BYTES: usize = READ_MAX_LINE_CHARS * 4 + 4;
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

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

pub struct RepoTools {
    attr: AttrTree,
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

/// A changed file; `old` is its path before a rename.
struct Changed {
    old: Option<String>,
    name: String,
}

struct Patch {
    text: String,
    cut: bool,
}

enum BlobOutcome {
    Binary,
    Lines {
        total: usize,
        lines: Vec<(usize, String)>,
        stopped_early: bool,
    },
}

struct AttrTree {
    root: PathBuf,
    /// The commit whose `.gitattributes` apply.
    head: String,
}

impl AttrTree {
    fn git_dir(&self) -> PathBuf {
        self.root.join("git")
    }

    fn work_tree(&self) -> PathBuf {
        self.root.join("wt")
    }
}

impl Drop for AttrTree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl AttrTree {
    fn create(git_dir: &Path, head: &str) -> Result<Self> {
        let n = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "opencode-repo-attrs-{}-{}-{}",
            std::process::id(),
            n,
            nanos
        ));
        std::fs::create_dir_all(&root).context("creating temporary git directory")?;
        let attr = Self {
            root,
            head: head.to_string(),
        };
        std::fs::create_dir_all(attr.git_dir().join("objects/info"))
            .context("creating temporary git directory")?;
        std::fs::create_dir_all(attr.git_dir().join("refs/heads"))
            .context("creating temporary git directory")?;
        std::fs::create_dir_all(attr.work_tree()).context("creating temporary work tree")?;
        let objects = git_dir.join("objects");
        std::fs::write(
            attr.git_dir().join("objects/info/alternates"),
            format!("{}\n", objects.display()),
        )
        .context("writing git alternates")?;
        std::fs::write(attr.git_dir().join("HEAD"), "ref: refs/heads/main\n")
            .context("writing temporary git HEAD")?;
        // The temporary repository only serves the commit objects through
        // `alternates`, so the checkout never decides how a change is shown.
        Ok(attr)
    }
}

impl RepoTools {
    /// `base` is the merge base of the base branch and `head`.
    pub async fn open(repo: &Path, base_ref: &str, head_sha: &str) -> Result<Self> {
        let base = rev_parse(repo, base_ref).await?;
        let head = rev_parse(repo, head_sha).await?;
        let out = run_git(repo, &["merge-base", &base, &head]).await?;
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
        let git_dir = absolute_git_dir(repo).await?;
        let attr = AttrTree::create(&git_dir, &head)?;
        Ok(Self { attr, base, head })
    }

    async fn git(&self, args: &[&str]) -> Result<CmdOutput> {
        let work_tree = self.attr.work_tree();
        run_git_in(&work_tree, Some(&self.attr), args).await
    }

    /// The whole change: `git diff base head`; files over the limit are listed, not shown.
    pub async fn diff(&self, max_chars: usize) -> Result<Diff> {
        let names = self.changed_files(&self.base, &self.head).await?;
        let mut text = String::new();
        let mut text_chars = 0u64;
        let mut omitted = Vec::new();
        for Changed { old, name } in names {
            if is_lock_file(&name) {
                omitted.push(name);
                continue;
            }
            let Some(patch) = self
                .file_diff_text(&self.base, &self.head, old.as_deref(), &name)
                .await?
            else {
                omitted.push(name);
                continue;
            };
            // A patch cut by the stdout cap is incomplete: list the file for
            // `file_diff` instead of showing a partial diff as if it were whole.
            if patch.cut {
                omitted.push(name);
                continue;
            }
            let part_chars = patch.text.chars().count() as u64;
            if text_chars + part_chars > max_chars as u64 {
                omitted.push(name);
                continue;
            }
            text_chars += part_chars;
            text.push_str(&patch.text);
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

    async fn changed_files(&self, base: &str, head: &str) -> Result<Vec<Changed>> {
        let out = self
            .git(&[
                "--literal-pathspecs",
                "diff",
                "--name-status",
                "-z",
                "--no-ext-diff",
                "--find-renames",
                base,
                head,
                "--",
            ])
            .await?;
        if out.cut {
            bail!("git diff --name-status output was truncated");
        }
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
                files.push(Changed {
                    old: status.starts_with('R').then(|| first.to_string()),
                    name: second.to_string(),
                });
            } else {
                files.push(Changed {
                    old: None,
                    name: first.to_string(),
                });
            }
        }
        Ok(files)
    }

    /// `old` is the path before a rename: with both paths git shows the rename and
    /// the changed lines instead of a whole new file.
    async fn file_diff_text(
        &self,
        base: &str,
        head: &str,
        old: Option<&str>,
        path: &str,
    ) -> Result<Option<Patch>> {
        let unified = format!("--unified={DIFF_CONTEXT}");
        let mut args = vec![
            "--literal-pathspecs",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--find-renames",
            &unified,
            base,
            head,
            "--",
        ];
        args.extend(old);
        args.push(path);
        let out = self.git(&args).await?;
        if !out.status.success() && !out.cut {
            bail!(
                "git diff failed for {path}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        if text.trim().is_empty() && !out.cut {
            return Ok(None);
        }
        if is_binary_diff(&text) {
            return Ok(Some(Patch {
                text: format!("diff --git a/{path} b/{path}\nBinary files differ\n"),
                cut: out.cut,
            }));
        }
        Ok(Some(Patch { text, cut: out.cut }))
    }

    async fn tool_read_file(
        &self,
        args: &serde_json::Value,
    ) -> std::result::Result<String, String> {
        ensure_object(args, "read_file", READ_PARAMS)?;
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
        let path = normalize_path(&path).map_err(|e| format!("read_file: {e}"))?;
        let sha = self.version_sha(version);
        let entry = self.ls_tree_entry(sha, &path).await.map_err(map_err)?;
        let Some((mode, kind, _oid)) = entry else {
            return Err(format!(
                "read_file: {path} does not exist in the {version} commit"
            ));
        };
        if kind == "tree" || mode == "040000" {
            return Err(self.directory_message(sha, &path).await);
        }
        if kind == "commit" || mode == "160000" {
            return Err(format!("read_file: {path} is a submodule"));
        }
        let spec = format!("{sha}:{path}");
        if mode == "120000" {
            let out = self
                .git(&["cat-file", "blob", &spec])
                .await
                .map_err(map_err)?;
            if !out.status.success() {
                return Err(format!(
                    "read_file: {path} does not exist in the {version} commit"
                ));
            }
            let target = String::from_utf8_lossy(&out.stdout);
            return Err(format!(
                "read_file: {path} is a symlink to {}",
                target.trim_end_matches('\n')
            ));
        }
        let outcome = self
            .read_blob_lines(&spec, start_line, end_line)
            .await
            .map_err(map_err)?;
        let BlobOutcome::Lines { total, lines, .. } = outcome else {
            return Err(format!("read_file: {path} is a binary file"));
        };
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
        // Format the requested lines, keeping the worst-case cut notice inside
        // the character budget.
        let mut kept: Vec<String> = Vec::new();
        let mut used = 0usize;
        let mut next_line = start_line;
        for (line_no, raw) in lines {
            if line_no < start_line {
                continue;
            }
            let line = cut_chars(&raw, READ_MAX_LINE_CHARS);
            let formatted_line = format!("{:>5}\t{}\n", line_no, line);
            let reserve = if line_no < end_requested {
                format!(
                    "… lines {}-{} not shown, call read_file with start_line\n",
                    line_no + 1,
                    end_requested
                )
                .chars()
                .count()
            } else {
                0
            };
            let len = formatted_line.chars().count();
            if used + len + reserve > READ_MAX_CHARS {
                break;
            }
            used += len;
            kept.push(formatted_line);
            next_line = line_no + 1;
        }
        let mut out_text: String = kept.concat();
        if next_line <= end_requested {
            out_text.push_str(&format!(
                "… lines {}-{} not shown, call read_file with start_line\n",
                next_line, end_requested
            ));
        }
        Ok(out_text)
    }

    async fn ls_tree_entry(
        &self,
        sha: &str,
        path: &str,
    ) -> Result<Option<(String, String, String)>> {
        let out = self
            .git(&["--literal-pathspecs", "ls-tree", "-z", sha, "--", path])
            .await?;
        if out.cut {
            bail!("git ls-tree output was truncated");
        }
        if !out.status.success() {
            bail!(
                "git ls-tree failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let Some(entry) = text.split('\0').find(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let Some((meta, entry_path)) = entry.split_once('\t') else {
            return Ok(None);
        };
        if entry_path != path {
            return Ok(None);
        }
        let mut parts = meta.split(' ');
        let mode = parts.next().unwrap_or("").to_string();
        let kind = parts.next().unwrap_or("").to_string();
        let oid = parts.next().unwrap_or("").to_string();
        Ok(Some((mode, kind, oid)))
    }

    async fn directory_message(&self, sha: &str, path: &str) -> String {
        let spec = format!("{sha}:{path}");
        let listing = self
            .git(&["ls-tree", "--name-only", "-z", &spec])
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
        if names.is_empty() && !listing.cut {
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
        } else if listing.cut {
            msg.push_str("\n… more entries not shown");
        }
        msg
    }

    async fn read_blob_lines(
        &self,
        spec: &str,
        start_line: usize,
        end_line: Option<usize>,
    ) -> Result<BlobOutcome> {
        let work_tree = self.attr.work_tree();
        let mut command = git_command_in(&work_tree, Some(&self.attr), &["cat-file", "blob", spec]);
        let mut child = command.spawn().context("running git")?;
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        let stderr_fut = async {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf).await;
            buf
        };
        let combined = tokio::time::timeout(GIT_TIMEOUT, async {
            let (stream_res, stderr) = tokio::join!(
                read_stdout_lines(&mut child, &mut stdout, start_line, end_line),
                stderr_fut
            );
            let outcome = stream_res?;
            let status = child.wait().await?;
            Ok::<_, std::io::Error>((outcome, status, stderr))
        })
        .await;
        match combined {
            Ok(Ok((outcome, status, stderr))) => match outcome {
                BlobOutcome::Binary => Ok(BlobOutcome::Binary),
                BlobOutcome::Lines {
                    total,
                    lines,
                    stopped_early,
                } => {
                    if !stopped_early && !status.success() {
                        bail!(
                            "git cat-file failed: {}",
                            String::from_utf8_lossy(&stderr).trim()
                        );
                    }
                    Ok(BlobOutcome::Lines {
                        total,
                        lines,
                        stopped_early,
                    })
                }
            },
            Ok(Err(e)) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                bail!("git io failed: {e}")
            }
            Err(_) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                bail!("git timed out after {} seconds", GIT_TIMEOUT.as_secs())
            }
        }
    }

    fn version_sha(&self, version: &str) -> &str {
        if version == "base" {
            &self.base
        } else {
            &self.head
        }
    }

    async fn tool_search(&self, args: &serde_json::Value) -> std::result::Result<String, String> {
        ensure_object(args, "search", SEARCH_PARAMS)?;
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
        let out = self.git(&refs).await.map_err(map_err)?;
        if !out.cut && out.status.code() == Some(1) {
            return Ok("no matches".to_string());
        }
        if !out.cut && !out.status.success() {
            return Err(format!(
                "search: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let prefix = format!("{sha}:");
        let mut raw_lines: Vec<&str> = text.lines().collect();
        // A cut prefix ends mid-record: it is only complete if it already has a
        // path, a line number and at least one character of text.
        if out.cut && !out.stdout.ends_with(b"\n") {
            let completes = raw_lines
                .last()
                .is_some_and(|line| grep_record_text(line.strip_prefix(&prefix).unwrap_or(line)));
            if !completes {
                raw_lines.pop();
            }
        }
        let mut selected: Vec<String> = Vec::new();
        let mut used = 0usize;
        let mut cut = out.cut;
        for raw in raw_lines {
            if selected.len() >= SEARCH_MAX_LINES {
                cut = true;
                break;
            }
            let line = raw.strip_prefix(&prefix).unwrap_or(raw);
            let line = cut_chars(line, SEARCH_MAX_LINE_CHARS);
            let len = line.chars().count() + 1;
            if used + len > SEARCH_MAX_CHARS {
                cut = true;
                break;
            }
            used += len;
            selected.push(line);
        }
        Ok(format_search_result(&selected, cut))
    }

    async fn tool_list_files(
        &self,
        args: &serde_json::Value,
    ) -> std::result::Result<String, String> {
        ensure_object(args, "list_files", LIST_PARAMS)?;
        let path_glob = opt_string(args, "path_glob", LIST_PARAMS)?;
        let version = opt_version(args, LIST_PARAMS)?;
        if let Some(g) = &path_glob
            && g.is_empty()
        {
            return Err("list_files: path_glob must not be empty".to_string());
        }
        let sha = self.version_sha(version);
        let out = self
            .git(&[
                "--literal-pathspecs",
                "ls-tree",
                "-r",
                "--name-only",
                "-z",
                sha,
            ])
            .await
            .map_err(map_err)?;
        if !out.cut && !out.status.success() {
            return Err(format!(
                "list_files: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut names: Vec<&str> = text.split('\0').filter(|s| !s.is_empty()).collect();
        if out.cut && !out.stdout.ends_with(b"\0") {
            names.pop();
        }
        if let Some(glob) = &path_glob {
            names.retain(|name| glob_match_path(glob, name));
        }
        let total = names.len();
        if total == 0 && !out.cut {
            return Ok("no files match\n".to_string());
        }
        let shown: Vec<&str> = names.into_iter().take(LIST_MAX_NAMES).collect();
        let mut result = String::new();
        for name in &shown {
            result.push_str(name);
            result.push('\n');
        }
        if total > LIST_MAX_NAMES {
            result.push_str(&format!("… and {} more\n", total - LIST_MAX_NAMES));
        }
        if out.cut {
            result.push_str("… list output truncated; narrow with path_glob\n");
        }
        Ok(result)
    }

    async fn tool_file_diff(
        &self,
        args: &serde_json::Value,
    ) -> std::result::Result<String, String> {
        ensure_object(args, "file_diff", FILEDIFF_PARAMS)?;
        let path = arg_string(args, "path", FILEDIFF_PARAMS)?;
        let path = normalize_path(&path).map_err(|e| format!("file_diff: {e}"))?;
        let old = self
            .changed_files(&self.base, &self.head)
            .await
            .map_err(|e| format!("file_diff: {e}"))?
            .into_iter()
            .find(|c| c.name == path)
            .and_then(|c| c.old);
        let Some(patch) = self
            .file_diff_text(&self.base, &self.head, old.as_deref(), &path)
            .await
            .map_err(|e| format!("file_diff: {e}"))?
        else {
            return Err(format!("file_diff: no change for {path}"));
        };
        let text = patch.text;
        let count = text.chars().count();
        if patch.cut || count > FILE_DIFF_MAX_CHARS {
            let notice = if patch.cut {
                format!(
                    "… diff cut at {FILE_DIFF_MAX_CHARS} characters (git output truncated); inspect the rest with read_file on the base and head versions, using start_line and end_line\n"
                )
            } else {
                format!(
                    "… diff cut at {FILE_DIFF_MAX_CHARS} characters; inspect the rest with read_file on the base and head versions, using start_line and end_line\n"
                )
            };
            let budget = FILE_DIFF_MAX_CHARS.saturating_sub(notice.chars().count() + 1);
            let body = cut_chars(&text, budget);
            let sep = if body.is_empty() || body.ends_with('\n') {
                ""
            } else {
                "\n"
            };
            let mut result = body;
            result.push_str(sep);
            result.push_str(&notice);
            return Ok(result);
        }
        Ok(text)
    }

    async fn tool_file_history(
        &self,
        args: &serde_json::Value,
    ) -> std::result::Result<String, String> {
        ensure_object(args, "file_history", HISTORY_PARAMS)?;
        let path = arg_string(args, "path", HISTORY_PARAMS)?;
        let count = opt_usize(args, "count", HISTORY_PARAMS)?.unwrap_or(HISTORY_DEFAULT);
        if count == 0 {
            return Err("file_history: count must be at least 1".to_string());
        }
        let count = count.min(HISTORY_MAX);
        let path = normalize_path(&path).map_err(|e| format!("file_history: {e}"))?;
        let n = count.to_string();
        let out = self
            .git(&[
                "--literal-pathspecs",
                "log",
                "--format=%h %ad %s",
                "--date=short",
                "-n",
                &n,
                &self.base,
                "--",
                &path,
            ])
            .await
            .map_err(map_err)?;
        if !out.cut && !out.status.success() {
            return Err(format!(
                "file_history: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let mut text = String::from_utf8_lossy(&out.stdout).to_string();
        if out.cut {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&format!(
                "… history output truncated at {MAX_STDOUT_BYTES} bytes; use a smaller count\n"
            ));
        }
        Ok(text)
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

async fn absolute_git_dir(repo: &Path) -> Result<PathBuf> {
    let out = run_git(repo, &["rev-parse", "--absolute-git-dir"]).await?;
    if !out.status.success() {
        bail!(
            "git rev-parse --absolute-git-dir failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let dir = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if dir.is_empty() {
        bail!("git rev-parse --absolute-git-dir returned no path");
    }
    Ok(PathBuf::from(dir))
}

fn git_command_in(dir: &Path, attr: Option<&AttrTree>, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .args([
            "--no-pager",
            "-c",
            "core.quotePath=false",
            "-c",
            "core.attributesFile=/dev/null",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("LC_ALL", "C")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(attr) = attr {
        command.env("GIT_DIR", attr.git_dir());
        command.env("GIT_WORK_TREE", attr.work_tree());
        // Files the reviewed commit marks `-diff` are only named. Git before
        // 2.43 ignores the variable and shows them as text.
        command.env("GIT_ATTR_SOURCE", &attr.head);
    }
    command
}

async fn run_git(dir: &Path, args: &[&str]) -> Result<CmdOutput> {
    run_git_in(dir, None, args).await
}

async fn run_git_in(dir: &Path, attr: Option<&AttrTree>, args: &[&str]) -> Result<CmdOutput> {
    let mut command = git_command_in(dir, attr, args);
    let mut child = command.spawn().context("running git")?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let stderr_fut = async {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf).await;
        buf
    };
    let combined = tokio::time::timeout(GIT_TIMEOUT, async {
        let (out_res, stderr) =
            tokio::join!(read_limited_stdout(&mut child, &mut stdout), stderr_fut);
        let (stdout, cut) = out_res?;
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
        Ok(Err(e)) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            bail!("git io failed: {e}")
        }
        Err(_) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            bail!("git timed out after {} seconds", GIT_TIMEOUT.as_secs())
        }
    }
}

/// Reads stdout up to `MAX_STDOUT_BYTES`; kills and reaps git as soon as the cap
/// is reached so it cannot block on a full pipe, and keeps the captured prefix.
async fn read_limited_stdout(
    child: &mut Child,
    stdout: &mut ChildStdout,
) -> std::io::Result<(Vec<u8>, bool)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = stdout.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        if buf.len() + n > MAX_STDOUT_BYTES {
            let take = MAX_STDOUT_BYTES - buf.len();
            buf.extend_from_slice(&chunk[..take]);
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Ok((buf, true));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok((buf, false))
}

async fn read_stdout_lines(
    child: &mut Child,
    stdout: &mut ChildStdout,
    start_line: usize,
    end_line: Option<usize>,
) -> std::io::Result<BlobOutcome> {
    let mut total = 0usize;
    let mut lines: Vec<(usize, String)> = Vec::new();
    let mut current: Vec<u8> = Vec::new();
    let mut current_has_bytes = false;
    let mut bytes_seen = 0usize;
    let mut binary = false;
    let mut stopped_early = false;
    let mut pending_stop = false;
    let mut collect_current =
        start_line <= 1 && end_line.is_none_or(|e| 1 <= e) && lines.len() < READ_MAX_LINES;
    let mut chunk = [0u8; 8192];
    'outer: loop {
        let n = stdout.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        let probe_remaining = BINARY_PROBE_BYTES.saturating_sub(bytes_seen);
        if probe_remaining > 0 {
            let check_len = n.min(probe_remaining);
            if chunk[..check_len].contains(&0) {
                binary = true;
                stopped_early = true;
                let _ = child.start_kill();
                break 'outer;
            }
        }
        bytes_seen = bytes_seen.saturating_add(n);
        for &b in &chunk[..n] {
            if b == b'\n' {
                total += 1;
                if collect_current {
                    lines.push((total, String::from_utf8_lossy(&current).to_string()));
                }
                current.clear();
                current_has_bytes = false;
                if let Some(end) = end_line
                    && total >= end
                {
                    pending_stop = true;
                }
                let next_line = total + 1;
                collect_current = !pending_stop
                    && next_line >= start_line
                    && end_line.is_none_or(|e| next_line <= e)
                    && lines.len() < READ_MAX_LINES;
            } else {
                current_has_bytes = true;
                if collect_current && current.len() < READ_MAX_LINE_BYTES {
                    current.push(b);
                }
            }
        }
        if pending_stop && bytes_seen >= BINARY_PROBE_BYTES {
            stopped_early = true;
            let _ = child.start_kill();
            break 'outer;
        }
    }
    if binary {
        return Ok(BlobOutcome::Binary);
    }
    if !stopped_early && current_has_bytes {
        total += 1;
        if collect_current {
            lines.push((total, String::from_utf8_lossy(&current).to_string()));
        }
    }
    Ok(BlobOutcome::Lines {
        total,
        lines,
        stopped_early,
    })
}

fn map_err(e: anyhow::Error) -> String {
    e.to_string()
}

fn ensure_object(
    args: &serde_json::Value,
    tool: &str,
    params: &str,
) -> std::result::Result<(), String> {
    if args.is_object() {
        Ok(())
    } else {
        Err(format!(
            "{tool}: arguments must be a JSON object ({params})"
        ))
    }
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
    match args.get(key).filter(|v| !v.is_null()) {
        None => Ok(None),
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
    match args.get(key).filter(|v| !v.is_null()) {
        None => Ok(None),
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
    match args.get(key).filter(|v| !v.is_null()) {
        None => Ok(None),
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
    match args.get("version").filter(|v| !v.is_null()) {
        None => Ok("head"),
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

/// Whether a `git grep -n` record (after stripping `<sha>:`) has text after
/// its `<path>:<line>:` prefix.
fn grep_record_text(record: &str) -> bool {
    let mut parts = record.splitn(3, ':');
    let (Some(path), Some(line), Some(text)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !path.is_empty()
        && !line.is_empty()
        && line.bytes().all(|b| b.is_ascii_digit())
        && !text.is_empty()
}

/// Builds a search result within the character budget: the notice is counted
/// against the limit, and lines are dropped from the end until it fits.
fn format_search_result(selected: &[String], cut: bool) -> String {
    let mut kept: Vec<&str> = selected.iter().map(String::as_str).collect();
    loop {
        let notice = if cut {
            format!(
                "… results cut after {} lines; narrow the search with a stricter pattern or path_glob\n",
                kept.len()
            )
        } else {
            String::new()
        };
        let body_len: usize = kept.iter().map(|l| l.chars().count() + 1).sum();
        if body_len + notice.chars().count() <= SEARCH_MAX_CHARS || kept.is_empty() {
            let mut result = String::new();
            for line in &kept {
                result.push_str(line);
                result.push('\n');
            }
            result.push_str(&notice);
            return result;
        }
        kept.pop();
    }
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
pub(crate) mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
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

    pub(crate) struct Fixture {
        pub(crate) dir: PathBuf,
        pub(crate) base: String,
        pub(crate) head: String,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    pub(crate) fn fixture_dir() -> PathBuf {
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
        dir
    }

    pub(crate) fn fixture() -> Fixture {
        let dir = fixture_dir();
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
        std::fs::write(dir.join("a[1].txt"), "bracket base\n").unwrap();
        let mut large_base = String::new();
        for i in 0..2000 {
            large_base.push_str(&format!("line {i} of the large edit file padding\n"));
        }
        std::fs::write(dir.join("large_edit.txt"), &large_base).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", dir.join("link")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", dir.join("link[1]")).unwrap();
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
        std::fs::write(dir.join("a[1].txt"), "bracket head\n").unwrap();
        let large_head = large_base.replace(
            "line 1000 of the large edit file padding",
            "edited line 1000 of the large edit file padding",
        );
        std::fs::write(dir.join("large_edit.txt"), large_head).unwrap();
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
        assert!(out.chars().count() <= SEARCH_MAX_CHARS);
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
            .unwrap();
        assert!(big.contains("line 0 of a big file"), "{big}");
        assert!(big.chars().count() <= FILE_DIFF_MAX_CHARS);
        assert!(big.contains("diff cut at"), "{big}");
        let large = t
            .call("file_diff", &serde_json::json!({"path": "large_edit.txt"}))
            .await
            .unwrap();
        assert!(large.contains("edited line 1000"), "{large}");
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
            ("list_files", serde_json::json!("not an object")),
            ("list_files", serde_json::Value::Null),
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
    async fn null_means_an_absent_argument() {
        let f = fixture();
        let t = tools(&f).await;
        let read = t
            .call(
                "read_file",
                &serde_json::json!({"path": "keep.rs", "start_line": null, "end_line": null, "version": null}),
            )
            .await
            .unwrap();
        assert!(!read.is_empty());
        let list = t
            .call("list_files", &serde_json::json!({"path_glob": null}))
            .await
            .unwrap();
        assert!(list.contains("keep.rs"), "{list}");
        let none = t
            .call(
                "list_files",
                &serde_json::json!({"path_glob": "nothing/**"}),
            )
            .await
            .unwrap();
        assert_eq!(none, "no files match\n");
    }

    #[tokio::test]
    async fn a_rename_is_shown_as_a_rename() {
        let f = fixture();
        let t = tools(&f).await;
        let one = t
            .call("file_diff", &serde_json::json!({"path": "new_name.rs"}))
            .await
            .unwrap();
        assert!(one.contains("rename from old_name.rs"), "{one}");
        let all = t.diff(60_000).await.unwrap().text;
        assert_eq!(all.matches("rename to new_name.rs").count(), 1, "{all}");
        assert!(!all.contains("--- a/old_name.rs\n+++ /dev/null"), "{all}");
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

    #[tokio::test]
    async fn diff_ignores_uncommitted_attributes() {
        let f = fixture();
        let t = tools(&f).await;
        std::fs::write(f.dir.join(".gitattributes"), "src.txt -diff\n").unwrap();
        let d = t.diff(60_000).await.unwrap();
        assert!(d.text.contains("hello head"), "{}", d.text);
        assert!(!d.text.contains("Binary files a/src.txt"), "{}", d.text);
        git(&f.dir, &["add", ".gitattributes"]);
        let d = t.diff(60_000).await.unwrap();
        assert!(d.text.contains("hello head"), "{}", d.text);
        assert!(!d.text.contains("Binary files a/src.txt"), "{}", d.text);
        let fd = t
            .call("file_diff", &serde_json::json!({"path": "src.txt"}))
            .await
            .unwrap();
        assert!(fd.contains("hello head"), "{fd}");
        assert!(!fd.contains("Binary files"), "{fd}");
    }

    #[tokio::test]
    async fn diff_uses_attributes_of_the_commit() {
        let version = git(&std::env::temp_dir(), &["--version"]);
        let mut parts = version
            .trim()
            .trim_start_matches("git version ")
            .split('.')
            .map(|p| p.parse::<u32>().unwrap_or(0));
        if (parts.next().unwrap_or(0), parts.next().unwrap_or(0)) < (2, 43) {
            return;
        }
        let mut f = fixture();
        std::fs::write(f.dir.join(".gitattributes"), "src.txt -diff\n").unwrap();
        git(&f.dir, &["add", ".gitattributes"]);
        git(&f.dir, &["commit", "-qm", "attributes"]);
        f.head = git(&f.dir, &["rev-parse", "HEAD"]).trim().to_string();
        let d = tools(&f).await.diff(60_000).await.unwrap();
        assert!(!d.text.contains("hello head"), "{}", d.text);
        assert!(d.text.contains("src.txt"), "{}", d.text);
    }

    #[tokio::test]
    async fn diff_ignores_global_attributes() {
        let f = fixture();
        // Point the host's global and per-user attribute files at `* -diff`
        // through the environment (git still reads HOME and the XDG config).
        let home = std::env::temp_dir().join(format!(
            "repo-tools-home-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let xdg_attrs = home.join("git/attributes");
        std::fs::create_dir_all(xdg_attrs.parent().unwrap()).unwrap();
        std::fs::write(&xdg_attrs, "* -diff\n").unwrap();
        let old_home = std::env::var_os("HOME");
        let old_xdg = std::env::var_os("XDG_CONFIG_HOME");
        // SAFETY: this test is the only one that reads these variables.
        unsafe {
            std::env::set_var("HOME", &home);
            std::env::set_var("XDG_CONFIG_HOME", &home);
        }
        let t = tools(&f).await;
        let d = t.diff(60_000).await.unwrap();
        let fd = t
            .call("file_diff", &serde_json::json!({"path": "src.txt"}))
            .await
            .unwrap();
        unsafe {
            match old_home {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
            match old_xdg {
                Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
                None => std::env::remove_var("XDG_CONFIG_HOME"),
            }
        }
        let _ = std::fs::remove_dir_all(&home);
        assert!(d.text.contains("hello head"), "{}", d.text);
        assert!(!d.text.contains("Binary files a/src.txt"), "{}", d.text);
        assert!(fd.contains("hello head"), "{fd}");
        assert!(!fd.contains("Binary files"), "{fd}");
    }

    #[tokio::test]
    async fn file_history_truncation_notice() {
        let dir = fixture_dir();
        git(&dir, &["init", "-q"]);
        // 25 commits, each touching src.txt and carrying a ~1 MiB subject, so
        // 20 history lines exceed the stdout cap.
        let long_subject = "subject ".repeat(140_000);
        for i in 0..25 {
            std::fs::write(dir.join("src.txt"), format!("line {i}\n")).unwrap();
            git(&dir, &["add", "-f", "src.txt"]);
            std::fs::write(dir.join("message.txt"), format!("{i} {long_subject}\n")).unwrap();
            let out = std::process::Command::new("git")
                .current_dir(&dir)
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "commit",
                    "-qF",
                    "message.txt",
                ])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let head = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        let t = RepoTools::open(&dir, &head, &head).await.unwrap();
        let hist = t
            .call(
                "file_history",
                &serde_json::json!({"path": "src.txt", "count": 20}),
            )
            .await
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            hist.contains("… history output truncated"),
            "len={} tail={:?}",
            hist.len(),
            &hist[hist.len().saturating_sub(120)..]
        );
        assert!(
            hist.contains("smaller count"),
            "{}",
            &hist[hist.len().saturating_sub(200)..]
        );
    }

    #[tokio::test]
    async fn diff_omits_patch_cut_by_stdout_cap() {
        let f = fixture();
        let mut huge = String::from("// huge diff\n");
        for i in 0..120_000 {
            huge.push_str(&format!(
                "line {i} with some padding to exceed the four megabyte stdout capture limit\n"
            ));
        }
        assert!(huge.len() > MAX_STDOUT_BYTES);
        std::fs::write(f.dir.join("huge_edit.txt"), huge).unwrap();
        std::fs::write(f.dir.join("zz_small_after.txt"), "small after huge\n").unwrap();
        git(&f.dir, &["add", "."]);
        git(&f.dir, &["commit", "-qm", "huge edit"]);
        let head = git(&f.dir, &["rev-parse", "HEAD"]).trim().to_string();
        let t = RepoTools::open(&f.dir, &f.base, &head).await.unwrap();
        let d = t.diff(5_000_000).await.unwrap();
        assert!(
            d.omitted.contains(&"huge_edit.txt".to_string()),
            "{:?}",
            d.omitted
        );
        assert!(!d.text.contains("huge_edit.txt"), "{}", d.text.len());
        assert!(d.text.contains("small after huge"), "{}", d.text.len());
    }

    #[tokio::test]
    async fn file_diff_patch_points_to_ranged_reads() {
        let f = fixture();
        let t = tools(&f).await;
        let big = t
            .call("file_diff", &serde_json::json!({"path": "big.txt"}))
            .await
            .unwrap();
        assert!(big.contains("read_file"), "{big}");
        assert!(big.contains("base"), "{big}");
        assert!(big.contains("head"), "{big}");
        assert!(big.chars().count() <= FILE_DIFF_MAX_CHARS);
    }

    #[tokio::test]
    async fn search_keeps_long_cut_line() {
        let f = fixture();
        let long = format!("needle {}\n", "x".repeat(5 * 1024 * 1024));
        std::fs::write(f.dir.join("oneline.txt"), long).unwrap();
        git(&f.dir, &["add", "oneline.txt"]);
        git(&f.dir, &["commit", "-qm", "one long line"]);
        let head = git(&f.dir, &["rev-parse", "HEAD"]).trim().to_string();
        let t = RepoTools::open(&f.dir, &f.base, &head).await.unwrap();
        let out = t
            .call(
                "search",
                &serde_json::json!({"pattern": "needle", "path_glob": "oneline.txt"}),
            )
            .await
            .unwrap();
        assert!(
            out.contains("oneline.txt:1:needle"),
            "{}",
            &out[..out.len().min(200)]
        );
        assert!(out.contains("narrow"), "{out}");
        assert!(out.chars().count() <= SEARCH_MAX_CHARS);
    }

    #[tokio::test]
    async fn search_worst_case_line_budget() {
        let f = fixture();
        let mut long = String::new();
        for i in 0..SEARCH_MAX_LINES + 5 {
            long.push_str(&format!(
                "{i} needle {}\n",
                "x".repeat(SEARCH_MAX_LINE_CHARS * 4)
            ));
        }
        std::fs::write(f.dir.join("cap.txt"), long).unwrap();
        git(&f.dir, &["add", "cap.txt"]);
        git(&f.dir, &["commit", "-qm", "cap"]);
        let head = git(&f.dir, &["rev-parse", "HEAD"]).trim().to_string();
        let t = RepoTools::open(&f.dir, &f.base, &head).await.unwrap();
        let out = t
            .call(
                "search",
                &serde_json::json!({"pattern": "needle", "path_glob": "cap.txt"}),
            )
            .await
            .unwrap();
        assert!(out.chars().count() <= SEARCH_MAX_CHARS);
        assert!(out.contains("narrow"), "{out}");
    }

    #[tokio::test]
    async fn literal_paths_and_modes() {
        let f = fixture();
        let t = tools(&f).await;
        let d = t
            .call("file_diff", &serde_json::json!({"path": "a[1].txt"}))
            .await
            .unwrap();
        assert!(d.contains("bracket head"), "{d}");
        let h = t
            .call("file_history", &serde_json::json!({"path": "a[1].txt"}))
            .await
            .unwrap();
        assert!(!h.is_empty(), "history for bracketed path was empty");
        let link = t
            .call("read_file", &serde_json::json!({"path": "link[1]"}))
            .await
            .unwrap_err();
        assert!(link.contains("symlink"), "{link}");
        assert!(link.contains("/etc/passwd"), "{link}");
        assert!(!link.contains("root:"), "passwd leaked");
    }

    #[tokio::test]
    async fn diff_includes_small_patch_in_large_file() {
        let f = fixture();
        let t = tools(&f).await;
        let d = t.diff(60_000).await.unwrap();
        assert!(d.text.contains("edited line 1000"), "{}", d.text);
        assert!(
            !d.omitted.contains(&"large_edit.txt".to_string()),
            "{:?}",
            d.omitted
        );
        let fd = t
            .call("file_diff", &serde_json::json!({"path": "large_edit.txt"}))
            .await
            .unwrap();
        assert!(fd.contains("edited line 1000"), "{fd}");
        assert!(fd.chars().count() <= FILE_DIFF_MAX_CHARS);
    }

    #[tokio::test]
    async fn read_file_notice_fits_budget() {
        let f = fixture();
        let long = "x".repeat(1993);
        let mut content = String::new();
        for _ in 0..25 {
            content.push_str(&long);
            content.push('\n');
        }
        std::fs::write(f.dir.join("long_lines.txt"), content).unwrap();
        git(&f.dir, &["add", "long_lines.txt"]);
        git(&f.dir, &["commit", "-qm", "long lines"]);
        let head = git(&f.dir, &["rev-parse", "HEAD"]).trim().to_string();
        let t = RepoTools::open(&f.dir, &f.base, &head).await.unwrap();
        let out = t
            .call("read_file", &serde_json::json!({"path": "long_lines.txt"}))
            .await
            .unwrap();
        assert!(
            out.chars().count() <= READ_MAX_CHARS,
            "{}",
            out.chars().count()
        );
        assert!(out.contains("call read_file with start_line"), "{out}");
        assert!(out.lines().last().unwrap().starts_with('…'), "{out}");
    }

    #[tokio::test]
    async fn read_file_large_blob_ranges() {
        let f = fixture();
        let mut huge = String::new();
        for i in 1..=60_000 {
            huge.push_str(&format!(
                "line {i:06} with some padding to exceed the four megabyte stdout capture limit\n"
            ));
        }
        assert!(huge.len() > MAX_STDOUT_BYTES);
        std::fs::write(f.dir.join("huge.txt"), huge).unwrap();
        git(&f.dir, &["add", "huge.txt"]);
        git(&f.dir, &["commit", "-qm", "huge"]);
        let head = git(&f.dir, &["rev-parse", "HEAD"]).trim().to_string();
        let t = RepoTools::open(&f.dir, &f.base, &head).await.unwrap();
        let out = t
            .call("read_file", &serde_json::json!({"path": "huge.txt"}))
            .await
            .unwrap();
        assert!(
            out.contains("line 000001"),
            "{}",
            &out[..out.len().min(200)]
        );
        assert!(out.chars().count() <= READ_MAX_CHARS);
        assert!(out.contains("call read_file with start_line"), "{out}");
        let late = t
            .call(
                "read_file",
                &serde_json::json!({"path": "huge.txt", "start_line": 59000}),
            )
            .await
            .unwrap();
        assert!(
            late.contains("59000\tline 059000"),
            "{}",
            &late[..late.len().min(200)]
        );
        assert!(late.chars().count() <= READ_MAX_CHARS);
        let early = t
            .call(
                "read_file",
                &serde_json::json!({"path": "huge.txt", "start_line": 1, "end_line": 2}),
            )
            .await
            .unwrap();
        assert!(early.contains("line 000001"), "{early}");
        assert!(early.contains("line 000002"), "{early}");
        assert!(!early.contains("line 000003"), "{early}");
    }
}

//! The handful of GitHub REST calls the master needs. Only the master holds a
//! token that can open and merge PRs; workers can merely push branches.

use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use serde_json::json;

#[derive(Clone)]
pub struct GitHub {
    http: reqwest::Client,
    api: String,
    token: String,
}

#[derive(Debug, Deserialize)]
pub struct PullRequest {
    pub number: i32,
    pub html_url: String,
}

#[derive(Debug, Deserialize)]
struct MergeResponse {
    sha: String,
}

impl GitHub {
    pub fn new(api: &str, token: &str) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent("ai-cluster-master")
            .timeout(std::time::Duration::from_secs(30))
            .build()?;
        Ok(Self {
            http,
            api: api.trim_end_matches('/').to_string(),
            token: token.to_string(),
        })
    }

    fn req(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{}", self.api, path))
            .bearer_auth(&self.token)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
    }

    async fn check(resp: reqwest::Response, what: &str) -> Result<reqwest::Response> {
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let body = resp.text().await.unwrap_or_default();
        let msg = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| {
                v.get("message")
                    .and_then(|m| m.as_str())
                    .map(str::to_string)
            })
            .unwrap_or(body);
        Err(anyhow!("GitHub {what}: {status}: {msg}"))
    }

    pub async fn create_pr(
        &self,
        repo: &str,
        head: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<PullRequest> {
        let resp = self
            .req(reqwest::Method::POST, &format!("/repos/{repo}/pulls"))
            .json(&json!({ "title": title, "head": head, "base": base, "body": body }))
            .send()
            .await
            .context("GitHub create PR")?;
        Ok(Self::check(resp, "create PR").await?.json().await?)
    }

    pub async fn comment(&self, repo: &str, number: i32, body: &str) -> Result<()> {
        let resp = self
            .req(
                reqwest::Method::POST,
                &format!("/repos/{repo}/issues/{number}/comments"),
            )
            .json(&json!({ "body": body }))
            .send()
            .await
            .context("GitHub comment")?;
        Self::check(resp, "comment").await?;
        Ok(())
    }

    /// Merges only if the PR head is still `sha`, i.e. exactly what was reviewed.
    pub async fn merge(
        &self,
        repo: &str,
        number: i32,
        sha: &str,
        method: &str,
        title: &str,
    ) -> Result<String> {
        let resp = self
            .req(
                reqwest::Method::PUT,
                &format!("/repos/{repo}/pulls/{number}/merge"),
            )
            .json(&json!({ "sha": sha, "merge_method": method, "commit_title": title }))
            .send()
            .await
            .context("GitHub merge")?;
        let m: MergeResponse = Self::check(resp, "merge").await?.json().await?;
        Ok(m.sha)
    }

    pub async fn close_pr(&self, repo: &str, number: i32) -> Result<()> {
        let resp = self
            .req(
                reqwest::Method::PATCH,
                &format!("/repos/{repo}/pulls/{number}"),
            )
            .json(&json!({ "state": "closed" }))
            .send()
            .await
            .context("GitHub close PR")?;
        Self::check(resp, "close PR").await?;
        Ok(())
    }

    pub async fn delete_branch(&self, repo: &str, branch: &str) -> Result<()> {
        let resp = self
            .req(
                reqwest::Method::DELETE,
                &format!("/repos/{repo}/git/refs/heads/{branch}"),
            )
            .send()
            .await
            .context("GitHub delete branch")?;
        Self::check(resp, "delete branch").await?;
        Ok(())
    }
}

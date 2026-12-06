use reqwest::{Client, StatusCode, Url};
use serde_json::json;

use crate::agent::problem;

use super::{ToolResult, field, invalid_response, json_response, rate_limited, request};

pub(super) struct WebSearch {
    client: Client,
    url: Url,
}

impl WebSearch {
    pub(super) fn new(
        client: Client,
        base: Url,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        Ok(Self {
            client,
            url: base.join("search")?,
        })
    }

    pub(super) async fn search(&self, query: &str, limit: usize) -> ToolResult {
        let query = query.trim();
        if query.is_empty() {
            return Err(problem(
                "invalid_tool_arguments",
                "Enter a web search query.",
            ));
        }
        let response = request(
            self.client
                .get(self.url.clone())
                .query(&[("q", query), ("format", "json")]),
        )
        .await?;
        let data = json_response(response).await?;
        let hits = data["results"].as_array().ok_or_else(invalid_response)?;
        let results: Vec<_> = hits.iter().filter_map(|hit| {
            let url = Url::parse(hit["url"].as_str()?).ok()?;
            if !matches!(url.scheme(), "http" | "https")
                || !url.username().is_empty() || url.password().is_some()
                || url.host().is_none() || url.as_str().len() > 768
            {
                return None;
            }
            Some(json!({"title":field(hit, "title", 160),"url":url.as_str(),"snippet":field(hit, "content", 350)}))
        }).take(limit).collect();
        Ok(
            json!({"results":results, "upstream_partial":data["unresponsive_engines"].as_array().is_some_and(|items| !items.is_empty())}),
        )
    }
}

pub(super) struct GitHub {
    client: Client,
    base: Url,
    token: Option<String>,
}

impl GitHub {
    pub(super) fn new(client: Client, base: Url, token: Option<String>) -> Self {
        Self {
            client,
            base,
            token,
        }
    }

    pub(super) async fn repository(&self, owner: &str, repo: &str) -> ToolResult {
        let data = self.lookup(owner, repo, None).await?;
        if !data["full_name"].is_string() {
            return Err(invalid_response());
        }
        Ok(json!({
            "name":field(&data, "full_name", 200),
            "url":field(&data, "html_url", 768),
            "description":field(&data, "description", 700),
            "default_branch":field(&data, "default_branch", 150),
            "archived":data["archived"].as_bool(),
            "private":data["private"].as_bool(),
            "stars":data["stargazers_count"].as_u64(),
            "open_issues":data["open_issues_count"].as_u64(),
        }))
    }

    pub(super) async fn issue(&self, owner: &str, repo: &str, number: u32) -> ToolResult {
        let data = self.lookup(owner, repo, Some(number)).await?;
        if data["number"].as_u64() != Some(u64::from(number)) {
            return Err(invalid_response());
        }
        if data["pull_request"].is_object() {
            return Err(problem(
                "integration_not_found",
                "That number identifies a pull request. Supply an issue number.",
            ));
        }
        let labels: Vec<_> = data["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .take(10)
            .filter_map(|label| field(label, "name", 80))
            .collect();
        Ok(json!({
            "number":number,
            "title":field(&data, "title", 300),
            "url":field(&data, "html_url", 768),
            "state":field(&data, "state", 40),
            "author":field(&data["user"], "login", 100),
            "body":field(&data, "body", 1500),
            "labels":labels,
        }))
    }

    async fn lookup(&self, owner: &str, repo: &str, issue: Option<u32>) -> ToolResult {
        if !slug(owner) || !slug(repo) {
            return Err(problem(
                "invalid_tool_arguments",
                "Supply a GitHub owner and repository name.",
            ));
        }
        let mut url = self.base.clone();
        {
            let mut path = url.path_segments_mut().map_err(|_| invalid_response())?;
            path.pop_if_empty().extend(["repos", owner, repo]);
            if let Some(number) = issue {
                path.extend(["issues", &number.to_string()]);
            }
        }
        let mut builder = self
            .client
            .get(url)
            .header("User-Agent", "burmalda-agent")
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(token) = &self.token {
            builder = builder.bearer_auth(token);
        }
        let response = request(builder).await?;
        if response.status() == StatusCode::FORBIDDEN
            && (response
                .headers()
                .get("x-ratelimit-remaining")
                .is_some_and(|value| value == "0")
                || response.headers().contains_key("retry-after"))
        {
            return Err(rate_limited());
        }
        json_response(response).await
    }
}

fn slug(text: &str) -> bool {
    !text.is_empty()
        && !matches!(text, "." | "..")
        && text
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'-' | b'.'))
}

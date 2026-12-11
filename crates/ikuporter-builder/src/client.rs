//! Small blocking HTTP client for the buildmaster API.

use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde::Serialize;

pub struct Client {
    base: String,
    token: Option<String>,
    agent: ureq::Agent,
}

impl Clone for Client {
    fn clone(&self) -> Self {
        Client {
            base: self.base.clone(),
            token: self.token.clone(),
            agent: self.agent.clone(),
        }
    }
}

impl Client {
    pub fn new(base: impl Into<String>, token: Option<String>) -> Self {
        Client {
            base: base.into().trim_end_matches('/').to_string(),
            token,
            agent: ureq::Agent::new_with_defaults(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    fn get(&self, path: &str) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
        let mut request = self.agent.get(self.url(path));
        if let Some(token) = &self.token {
            request = request.header("Authorization", &format!("Bearer {}", token));
        }
        request
    }

    fn post(&self, path: &str) -> ureq::RequestBuilder<ureq::typestate::WithBody> {
        let mut request = self.agent.post(self.url(path));
        if let Some(token) = &self.token {
            request = request.header("Authorization", &format!("Bearer {}", token));
        }
        request
    }

    fn put(&self, path: &str) -> ureq::RequestBuilder<ureq::typestate::WithBody> {
        let mut request = self.agent.put(self.url(path));
        if let Some(token) = &self.token {
            request = request.header("Authorization", &format!("Bearer {}", token));
        }
        request
    }

    pub fn post_json<B: Serialize, T: DeserializeOwned>(&self, path: &str, body: &B) -> Result<T> {
        let response = self
            .post(path)
            .send_json(body)
            .with_context(|| format!("POST {}", self.url(path)))?;
        let text = response
            .into_body()
            .read_to_string()
            .with_context(|| format!("reading POST {}", self.url(path)))?;
        serde_json::from_str(&text)
            .with_context(|| format!("parsing POST {} response: {}", self.url(path), text))
    }

    /// POST JSON and ignore the (possibly empty) response body.
    pub fn post_json_ok<B: Serialize>(&self, path: &str, body: &B) -> Result<()> {
        self.post(path)
            .send_json(body)
            .with_context(|| format!("POST {}", self.url(path)))?;
        Ok(())
    }

    pub fn put_bytes<T: DeserializeOwned>(&self, path: &str, bytes: &[u8]) -> Result<T> {
        let response = self
            .put(path)
            .header("Content-Type", "application/octet-stream")
            .send(bytes)
            .with_context(|| format!("PUT {}", self.url(path)))?;
        let text = response
            .into_body()
            .read_to_string()
            .with_context(|| format!("reading PUT {}", self.url(path)))?;
        serde_json::from_str(&text)
            .with_context(|| format!("parsing PUT {} response: {}", self.url(path), text))
    }

    pub fn get_bytes(&self, path: &str) -> Result<Vec<u8>> {
        let response = self
            .get(path)
            .call()
            .with_context(|| format!("GET {}", self.url(path)))?;
        response
            .into_body()
            .read_to_vec()
            .with_context(|| format!("reading GET {}", self.url(path)))
    }
}

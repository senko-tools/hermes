//! The internet for plugins: only `https`, only the websites a plugin was allowed, and never this
//! computer or the local network, also when a website's name points there or it redirects.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use reqwest::{Method, Url};

const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_BODY: usize = 256 << 10;
const MAX_ANSWER: usize = 512 << 10;

#[derive(Debug, Clone, Default)]
pub struct Request {
    pub url: String,
    /// Empty: GET.
    pub method: String,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub status: u16,
    pub content_type: String,
    pub body: String,
}

/// Whether `url` belongs to one of `sites`, each a website's full name.
pub fn allowed(url: &Url, sites: &BTreeSet<String>) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str().is_some_and(|host| sites.contains(host))
}

pub async fn fetch(request: Request, sites: BTreeSet<String>) -> Result<Answer, String> {
    let url = Url::parse(&request.url).map_err(|e| format!("{:?}: {e}", request.url))?;
    if !allowed(&url, &sites) {
        return Err(format!(
            "{} is not one of the websites it was allowed",
            url.host_str().unwrap_or(&request.url)
        ));
    }
    if request.body.len() > MAX_BODY {
        return Err("it sends at most 256 KB at a time".into());
    }
    let method = match request.method.to_ascii_uppercase().as_str() {
        "" | "GET" => Method::GET,
        "POST" => Method::POST,
        "PUT" => Method::PUT,
        "PATCH" => Method::PATCH,
        "DELETE" => Method::DELETE,
        other => return Err(format!("{other:?} is not a method it can use")),
    };
    let tls = crate::tls::client_config(crate::tls::Trust::Ca, true).map_err(|e| e.to_string())?;
    let client = reqwest::Client::builder()
        .use_preconfigured_tls((*tls).clone())
        .dns_resolver(crate::net::PublicResolver)
        // A proxy would look names up itself, past the check of where they point.
        .no_proxy()
        .timeout(TIMEOUT)
        .user_agent(concat!(
            "hermes-client/",
            env!("CARGO_PKG_VERSION"),
            " (plugin)"
        ))
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() > 5 {
                attempt.error("too many redirects")
            } else if allowed(attempt.url(), &sites) {
                attempt.follow()
            } else {
                attempt.error("it leads to a website the plugin was not allowed")
            }
        }))
        .build()
        .map_err(|e| e.to_string())?;
    let mut call = client.request(method, url).body(request.body);
    for (name, value) in &request.headers {
        // These say who asks and where to, which is not the plugin's to choose.
        if [
            "host",
            "content-length",
            "connection",
            "user-agent",
            "origin",
            "referer",
        ]
        .contains(&name.to_ascii_lowercase().as_str())
        {
            continue;
        }
        call = call.header(name, value);
    }
    let mut answer = call.send().await.map_err(|e| in_words(&e))?;
    let status = answer.status().as_u16();
    let content_type = answer
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let mut body = Vec::new();
    while let Some(chunk) = answer.chunk().await.map_err(|e| in_words(&e))? {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_ANSWER {
            return Err("the answer is larger than 512 KB".into());
        }
    }
    Ok(Answer {
        status,
        content_type,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

/// The innermost cause, which says the most.
fn in_words(err: &reqwest::Error) -> String {
    let mut cause: &dyn std::error::Error = err;
    while let Some(next) = cause.source() {
        cause = next;
    }
    cause.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_the_allowed_websites() {
        let sites = BTreeSet::from(["api.example.com".to_owned()]);
        let ok = |url: &str| allowed(&Url::parse(url).unwrap(), &sites);
        assert!(ok("https://api.example.com/a?b=c"));
        for bad in [
            "http://api.example.com/",
            "https://api.example.com:8443/",
            "https://example.com/",
            "https://x.api.example.com/",
            "https://api.example.com.evil.org/",
            "https://api.example.com@evil.org/",
            "https://me:secret@api.example.com/",
            "https://127.0.0.1/",
        ] {
            assert!(!ok(bad), "{bad}");
            let request = Request {
                url: bad.into(),
                ..Request::default()
            };
            assert!(fetch(request, sites.clone()).await.is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn a_name_that_points_home_is_refused() {
        // Allowed by name, but it is this computer.
        let sites = BTreeSet::from(["localhost".to_owned()]);
        let request = Request {
            url: "https://localhost/".into(),
            ..Request::default()
        };
        let err = fetch(request, sites).await.unwrap_err();
        assert!(err.contains("local network"), "{err}");
    }
}

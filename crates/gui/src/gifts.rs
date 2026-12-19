//! Gifts waiting for the account, read from the gift inventory site the way the official launcher's own page does.
use anyhow::{Context, Result, bail};
use reqwest::redirect::Policy;
use reqwest::{StatusCode, Url};

/// What the official launcher's browser calls itself.
pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; WOW64) AppleWebKit/537.36 (KHTML, like Gecko) Battle.net/2.54.2.18141 (retail) Chrome/108.0.5359.125 Safari/537.36";

/// The gift site of a region, or none where it does not exist.
pub(crate) fn host(region: &str) -> Option<String> {
    let r = region.to_lowercase();
    (!r.is_empty() && r != "cn").then(|| format!("{r}.gifts.battle.net"))
}

/// Pages of the login service, which take the session ticket in place of a password.
fn login_page(url: &Url) -> bool {
    url.scheme() == "https" && url.host_str().is_some_and(|h| h == "account.battle.net" || h.ends_with(".account.battle.net")) && url.path().starts_with("/login/")
}

/// How many gifts the account has, using the ticket of the live session.
pub(crate) async fn count(region: &str, ticket: &str) -> Result<usize> {
    let host = host(region).context("this region has no gift inventory")?;
    let client = reqwest::Client::builder().cookie_store(true).redirect(Policy::none()).user_agent(USER_AGENT).timeout(std::time::Duration::from_secs(20)).build()?;
    let mut url = Url::parse(&format!("https://{host}/oauth2/authorization/inventory"))?;
    let mut token = None;
    for _ in 0..20 {
        let resp = if login_page(&url) {
            // The page is asked for twice, as the official launcher does: once to say it signs in this way, then with the ticket.
            client.get(url.clone()).header("x-bnet-sso", "true").send().await?;
            client.get(url.clone()).header("x-bnet-sso", "true").header("x-bnet-sso-redirect", "true").header("x-token", ticket).send().await?
        } else {
            client.get(url.clone()).send().await?
        };
        if !resp.status().is_redirection() {
            break;
        }
        let next = resp.headers().get("location").and_then(|l| l.to_str().ok()).context("a redirect without a target")?;
        url = url.join(next)?;
        if url.host_str() == Some(host.as_str()) {
            token = url.query_pairs().find(|(k, _)| k == "token").map(|(_, v)| v.into_owned());
            if token.is_some() {
                break;
            }
        }
    }
    let token = token.context("the sign-in did not end at the gift site; is the session ticket stale?")?;
    let resp = client.get(format!("https://{host}/api/inventory")).bearer_auth(token).header("accept", "application/json").send().await?;
    if resp.status() != StatusCode::OK {
        bail!("the gift site answered {}", resp.status());
    }
    parse_count(&resp.text().await?)
}

fn parse_count(body: &str) -> Result<usize> {
    serde_json::from_str::<serde_json::Value>(body)?.as_array().map(Vec::len).context("the gift list has an unknown shape")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_length_is_the_count() {
        assert_eq!(parse_count("[]").unwrap(), 0);
        assert_eq!(parse_count(r#"[{"id":1},{"id":2}]"#).unwrap(), 2);
        assert!(parse_count(r#"{"items":[]}"#).is_err());
    }

    #[test]
    fn only_login_service_pages_get_the_ticket_and_cn_has_no_site() {
        let u = |s: &str| Url::parse(s).unwrap();
        assert!(login_page(&u("https://eu.account.battle.net/login/en-us/?ref=x")));
        assert!(!login_page(&u("https://eu.gifts.battle.net/login/oauth2/code/inventory")));
        assert!(!login_page(&u("https://account.battle.net.evil.example/login/x")));
        assert!(!login_page(&u("http://eu.account.battle.net/login/x")));
        assert_eq!(host("EU").as_deref(), Some("eu.gifts.battle.net"));
        assert_eq!(host("cn"), None);
    }
}


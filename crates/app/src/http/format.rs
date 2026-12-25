//! Text helpers of the request tab: durations, sizes, automatic headers. Body formatting
//! lives in `carapace_core::http::format`.

pub use carapace_core::http::format::{PRETTY_CAP, json_error_line};

/// "124 ms", "1.2 s" from a second.
pub fn duration(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else {
        format!("{:.1} s", ms as f64 / 1000.0)
    }
}

/// "512 B", "1.5 KB", "3.2 MB" (1024 based).
pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// The start of a long piece of text, for a one-line message.
pub fn shortened(text: &str) -> String {
    const MAX: usize = 60;
    match text.char_indices().nth(MAX) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// A header the send adds unless the request sets its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoHeader {
    pub name: String,
    /// `None` when only known at send time; `hint` says where it comes from.
    pub value: Option<String>,
    pub hint: Option<AutoHint>,
    /// An enabled header of the request has the same name and replaces this one.
    pub overridden: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoHint {
    Host,
    Length,
}

/// The headers the core adds at send time, in its order (`http::build`). `url` is the
/// resolved URL when the preview has one, `key_name` the resolved name of an API key.
/// Authorization and the key only ever show the mask.
pub fn automatic_headers(
    draft: &carapace_core::config::model::RequestDefinition,
    url: Option<&str>,
    key_name: Option<&str>,
) -> Vec<AutoHeader> {
    use carapace_core::config::model::{ApiKeyPlace, RequestAuth, RequestBody};
    let host = url.and_then(url_host).filter(|h| !h.is_empty());
    let mut list = vec![
        (
            "Host",
            host.clone(),
            host.is_none().then_some(AutoHint::Host),
        ),
        (
            "User-Agent",
            Some(carapace_core::http::USER_AGENT.to_owned()),
            None,
        ),
        ("Accept", Some("*/*".to_owned()), None),
        ("Accept-Encoding", Some("gzip, deflate".to_owned()), None),
    ];
    let mask = Some(carapace_core::http::MASK.to_owned());
    let mut key = None;
    match &draft.auth {
        RequestAuth::None => {}
        RequestAuth::Basic { .. } | RequestAuth::Bearer { .. } => {
            list.push(("Authorization", mask, None));
        }
        RequestAuth::ApiKey { place, value, .. } => {
            let name = key_name.filter(|n| {
                *place == ApiKeyPlace::Header
                    && value.is_some()
                    && carapace_core::vars::api_key_name(*place, n).is_ok()
            });
            if let Some(name) = name {
                key = Some(name.to_ascii_lowercase());
                list.push((name, mask, None));
            }
        }
    }
    let content_type = match &draft.body {
        RequestBody::None => None,
        RequestBody::Raw { content_type, .. } => Some(if content_type.trim().is_empty() {
            "text/plain".to_owned()
        } else {
            content_type.trim().to_owned()
        }),
        RequestBody::Json { .. } => Some("application/json".to_owned()),
        RequestBody::Form { .. } => Some("application/x-www-form-urlencoded".to_owned()),
        RequestBody::Multipart { .. } => Some("multipart/form-data".to_owned()),
    };
    if let Some(t) = content_type {
        list.push(("Content-Type", Some(t), None));
        list.push(("Content-Length", None, Some(AutoHint::Length)));
    }
    let own: Vec<String> = draft
        .headers
        .iter()
        .filter(|r| r.enabled)
        .map(|r| r.name.trim().to_ascii_lowercase())
        .collect();
    // The key also takes the place of an automatic header of its name, listed twice then.
    let key_row = key.as_ref().map(|_| 4);
    list.into_iter()
        .enumerate()
        .map(|(i, (name, value, hint))| {
            let lower = name.to_ascii_lowercase();
            AutoHeader {
                name: name.to_owned(),
                value,
                hint,
                overridden: name != "Content-Length"
                    && (own.contains(&lower)
                        || (key.as_ref() == Some(&lower) && key_row != Some(i))),
            }
        })
        .collect()
}

/// `host[:port]` of a URL, the port only when it is not the scheme's default.
fn url_host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    let default = if url.to_ascii_lowercase().starts_with("https") {
        ":443"
    } else {
        ":80"
    };
    Some(
        authority
            .strip_suffix(default)
            .unwrap_or(authority)
            .to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_and_sizes_read_naturally() {
        assert_eq!(duration(124), "124 ms");
        assert_eq!(duration(1250), "1.2 s");
        assert_eq!(size(512), "512 B");
        assert_eq!(size(1536), "1.5 KB");
        assert_eq!(size(3 * 1024 * 1024), "3.0 MB");
    }

    #[test]
    fn automatic_headers_follow_the_body_and_auth() {
        use carapace_core::config::model::{RequestAuth, RequestBody, RequestDefinition, Row};
        let mut d = RequestDefinition::default();
        let names = |d: &RequestDefinition, url| {
            automatic_headers(d, url, None)
                .into_iter()
                .map(|h| h.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(&d, None),
            ["Host", "User-Agent", "Accept", "Accept-Encoding"]
        );
        assert_eq!(
            automatic_headers(&d, Some("https://u@api.example:443/x"), None)[0]
                .value
                .as_deref(),
            Some("api.example")
        );
        assert_eq!(
            automatic_headers(&d, None, None)[0].hint,
            Some(AutoHint::Host)
        );
        d.body = RequestBody::Json { text: "{}".into() };
        d.auth = RequestAuth::Bearer { token: None };
        d.headers = vec![Row {
            name: "accept".into(),
            value: "x".into(),
            enabled: true,
        }];
        let all = automatic_headers(&d, Some("http://h:8080/"), None);
        assert_eq!(all[0].value.as_deref(), Some("h:8080"));
        assert!(all[2].overridden);
        assert_eq!(all[4].value.as_deref(), Some(carapace_core::http::MASK));
        assert_eq!(all[5].value.as_deref(), Some("application/json"));
        assert_eq!(all[6].hint, Some(AutoHint::Length));
    }

    #[test]
    fn an_api_key_header_is_listed_masked() {
        use carapace_core::config::model::{ApiKeyPlace, RequestAuth, RequestDefinition, Row};
        let mut d = RequestDefinition {
            auth: RequestAuth::ApiKey {
                place: ApiKeyPlace::Header,
                name: "X-API-Key".into(),
                value: Some("${key}".into()),
            },
            ..RequestDefinition::default()
        };
        let list = |d: &RequestDefinition, name| {
            automatic_headers(d, None, name)
                .into_iter()
                .map(|h| (h.name, h.overridden))
                .collect::<Vec<_>>()
        };
        let all = automatic_headers(&d, None, Some("X-API-Key"));
        assert_eq!(all[4].name, "X-API-Key");
        assert_eq!(all[4].value.as_deref(), Some(carapace_core::http::MASK));
        assert_eq!(list(&d, None).len(), 4, "its name does not resolve");
        assert_eq!(list(&d, Some("Host")).len(), 4, "refused when sending");
        let agent = list(&d, Some("user-agent"));
        assert_eq!(agent[1], ("User-Agent".into(), true));
        assert_eq!(agent[4], ("user-agent".into(), false));
        d.headers = vec![Row {
            name: "x-api-key".into(),
            value: "typed".into(),
            enabled: true,
        }];
        assert_eq!(list(&d, Some("X-API-Key"))[4], ("X-API-Key".into(), true));
    }
}

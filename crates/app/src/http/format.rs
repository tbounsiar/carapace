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

/// A header the send adds unless the request sets its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoHeader {
    pub name: &'static str,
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
/// resolved URL when the preview has one. Authorization only ever shows the mask.
pub fn automatic_headers(
    draft: &carapace_core::config::model::RequestDefinition,
    url: Option<&str>,
) -> Vec<AutoHeader> {
    use carapace_core::config::model::{RequestAuth, RequestBody};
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
    if !matches!(draft.auth, RequestAuth::None) {
        list.push((
            "Authorization",
            Some(carapace_core::http::MASK.to_owned()),
            None,
        ));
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
    list.into_iter()
        .map(|(name, value, hint)| AutoHeader {
            name,
            value,
            hint,
            overridden: name != "Content-Length" && own.contains(&name.to_ascii_lowercase()),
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
            automatic_headers(d, url)
                .into_iter()
                .map(|h| h.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(&d, None),
            ["Host", "User-Agent", "Accept", "Accept-Encoding"]
        );
        assert_eq!(
            automatic_headers(&d, Some("https://u@api.example:443/x"))[0]
                .value
                .as_deref(),
            Some("api.example")
        );
        assert_eq!(automatic_headers(&d, None)[0].hint, Some(AutoHint::Host));
        d.body = RequestBody::Json { text: "{}".into() };
        d.auth = RequestAuth::Bearer { token: None };
        d.headers = vec![Row {
            name: "accept".into(),
            value: "x".into(),
            enabled: true,
        }];
        let all = automatic_headers(&d, Some("http://h:8080/"));
        assert_eq!(all[0].value.as_deref(), Some("h:8080"));
        assert!(all[2].overridden);
        assert_eq!(all[4].value.as_deref(), Some(carapace_core::http::MASK));
        assert_eq!(all[5].value.as_deref(), Some("application/json"));
        assert_eq!(all[6].hint, Some(AutoHint::Length));
    }
}

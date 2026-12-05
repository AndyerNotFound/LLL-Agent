use super::{NetworkConfig, NetworkError, NetworkErrorKind, NetworkRequest, ProxyRoute};
use reqwest::{Method, Url};
use std::net::IpAddr;

pub(super) fn validate_url_shape(url: &Url) -> Result<(), NetworkError> {
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.port_or_known_default().map_or(true, |port| port == 0)
    {
        return Err(NetworkError::new(
            NetworkErrorKind::InvalidRequest,
            "URL must be HTTP(S), have a host/port, and contain no userinfo or fragment",
        ));
    }
    Ok(())
}

pub(super) fn canonical_trusted_host(host: &str) -> Result<String, NetworkError> {
    let invalid = || {
        NetworkError::new(
            NetworkErrorKind::InvalidConfiguration,
            "trusted HTTP hosts must be exact hostnames or IP literals, without ports or wildcards",
        )
    };
    if host.is_empty()
        || host.chars().any(|c| c.is_control() || c.is_whitespace())
        || host.contains(['/', '@', '?', '#', '*', '\\'])
    {
        return Err(invalid());
    }
    let host = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(ip.to_string());
    }
    if host.contains(':') {
        return Err(invalid());
    }
    let url = Url::parse(&format!("http://{host}/")).map_err(|_| invalid())?;
    host_key(&url).ok_or_else(invalid)
}

fn host_key(url: &Url) -> Option<String> {
    url.host_str().map(|host| {
        let host = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(host);
        host.parse::<IpAddr>().map_or_else(
            |_| host.trim_end_matches('.').to_ascii_lowercase(),
            |ip| ip.to_string(),
        )
    })
}

pub(super) fn validate_proxy(route: &ProxyRoute) -> Result<Option<Url>, NetworkError> {
    let ProxyRoute::Proxy {
        url,
        username,
        password,
    } = route
    else {
        return Ok(None);
    };
    let invalid = || {
        NetworkError::new(
            NetworkErrorKind::InvalidConfiguration,
            "invalid proxy configuration",
        )
    };
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(invalid());
    }
    let parsed = Url::parse(url).map_err(|_| invalid())?;
    if !matches!(parsed.scheme(), "http" | "https" | "socks5" | "socks5h")
        || parsed.host().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !matches!(parsed.path(), "" | "/")
        || parsed
            .port_or_known_default()
            .map_or(true, |port| port == 0)
        || password.is_some() && username.is_none()
        || username
            .as_ref()
            .is_some_and(|s| s.chars().any(char::is_control))
        || password
            .as_ref()
            .is_some_and(|s| s.chars().any(char::is_control))
    {
        return Err(invalid());
    }
    Ok(Some(parsed))
}

fn trusted(url: &Url, config: &NetworkConfig) -> bool {
    let Some(host) = host_key(url) else {
        return false;
    };
    if config
        .trusted_http_hosts
        .iter()
        .any(|entry| canonical_trusted_host(entry).is_ok_and(|entry| entry == host))
    {
        return true;
    }
    // Do not resolve a DNS name here. Binding trust to a transient DNS answer
    // would allow rebinding and cannot constrain remote SOCKS/HTTP proxy DNS.
    let Ok(ip) = host.parse::<IpAddr>() else {
        return false;
    };
    config.trusted_http_cidrs.iter().any(|network| {
        network.contains(&ip)
            || match ip {
                IpAddr::V6(v6) => v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| network.contains(&IpAddr::V4(v4))),
                IpAddr::V4(_) => false,
            }
    })
}

pub(super) fn validate_destination(
    url: &Url,
    config: &NetworkConfig,
    strict: bool,
    route: &ProxyRoute,
) -> Result<(), NetworkError> {
    validate_url_shape(url)?;
    if !strict {
        return Ok(());
    }
    if url.scheme() == "http" && !trusted(url, config) {
        return Err(NetworkError::new(
            NetworkErrorKind::Forbidden,
            "strict mode rejects untrusted plaintext HTTP",
        ));
    }
    if let Some(proxy) = validate_proxy(route)? {
        let credentials = matches!(
            route,
            ProxyRoute::Proxy {
                username: Some(_),
                ..
            }
        );
        if proxy.scheme() != "https"
            && (url.scheme() == "http" || credentials)
            && !trusted(&proxy, config)
        {
            return Err(NetworkError::new(
                NetworkErrorKind::Forbidden,
                "strict mode rejects plaintext data or proxy credentials through an untrusted proxy",
            ));
        }
    }
    Ok(())
}

pub(super) fn validate_request(request: &NetworkRequest) -> Result<(), NetworkError> {
    validate_url_shape(&request.url)?;
    if request.timeout.is_some_and(|timeout| timeout.is_zero())
        || request.method == Method::CONNECT
        || request.method == Method::TRACE
    {
        return Err(NetworkError::new(
            NetworkErrorKind::InvalidRequest,
            "unsupported method or zero request timeout",
        ));
    }
    if request.upload.is_some() && !request.body.is_empty() {
        return Err(NetworkError::new(
            NetworkErrorKind::InvalidRequest,
            "request mixes buffered and streaming bodies",
        ));
    }
    for name in request.headers.keys() {
        if matches!(
            name.as_str(),
            "host"
                | "content-length"
                | "transfer-encoding"
                | "connection"
                | "proxy-authorization"
                | "proxy-connection"
                | "upgrade"
                | "te"
                | "trailer"
        ) {
            return Err(NetworkError::new(
                NetworkErrorKind::InvalidRequest,
                "transport-owned header cannot be overridden",
            ));
        }
    }
    Ok(())
}

pub(super) fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host() == b.host()
        && a.port_or_known_default() == b.port_or_known_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(url: &str, config: &NetworkConfig) -> bool {
        validate_destination(&Url::parse(url).unwrap(), config, true, &ProxyRoute::Direct).is_ok()
    }

    #[test]
    fn trust_has_no_implicit_loopback_suffix_or_dns_membership() {
        let mut config = NetworkConfig::default();
        assert!(!allowed("http://127.0.0.1/", &config));
        assert!(allowed("https://example.com/", &config));
        config.trusted_http_hosts.push("LOCALHOST".into());
        assert!(allowed("http://localhost./", &config));
        assert!(!allowed("http://localhost.attacker.example/", &config));
        assert!(!allowed("http://evil-localhost/", &config));
        config
            .trusted_http_cidrs
            .push("127.0.0.0/8".parse().unwrap());
        assert!(allowed("http://127.0.0.1/", &config));
        assert!(allowed("http://[::ffff:127.0.0.1]/", &config));
        assert!(!allowed("http://127.0.0.1.nip.io/", &config));
    }

    #[test]
    fn trust_entries_and_proxy_urls_are_not_patterns_or_credentials() {
        for bad in [
            "*.example.com",
            "example.com:8080",
            "user@example.com",
            "example.com/path",
        ] {
            assert!(canonical_trusted_host(bad).is_err());
        }
        let route = ProxyRoute::Proxy {
            url: "http://user:secret@example.com:8080".into(),
            username: None,
            password: None,
        };
        assert!(validate_proxy(&route).is_err());
    }

    #[test]
    fn strict_mode_does_not_leak_credentials_to_a_plaintext_proxy() {
        let route = ProxyRoute::Proxy {
            url: "http://proxy.example:8080".into(),
            username: Some("user".into()),
            password: Some("secret".into()),
        };
        let mut config = NetworkConfig::default();
        let url = Url::parse("https://example.com/").unwrap();
        assert!(validate_destination(&url, &config, true, &route).is_err());
        config.trusted_http_hosts.push("proxy.example".into());
        assert!(validate_destination(&url, &config, true, &route).is_ok());
    }
}

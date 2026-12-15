//! The parts of Go's `net/url` (Go 1.26, module `go 1.25` defaults) that decide
//! which registry URLs the factory accepts and how query strings are built.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Ipv6Addr};

/// Go `url.Values`, with byte strings because unescaping may yield non-UTF-8.
pub(crate) type Query = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

/// Go's limit on the number of parsed query parameters.
const MAX_QUERY_PARAMS: usize = 10_000;

/// Returns the lower-cased scheme Go's `url.Parse` finds in `raw` (empty when
/// there is none), or the text of the error Go reports.
pub(crate) fn parse_scheme(raw: &str) -> Result<String, String> {
    let (url, fragment) = match raw.split_once('#') {
        Some((url, fragment)) => (url, fragment),
        None => (raw, ""),
    };
    let scheme = parse(url).map_err(|error| format!("parse {url:?}: {error}"))?;
    if !fragment.is_empty() {
        unescape(fragment.as_bytes(), Mode::Fragment)
            .map_err(|error| format!("parse {raw:?}: {error}"))?;
    }
    Ok(scheme)
}

/// Port of Go's `parse(rawURL, viaRequest=false)`, reduced to validation.
fn parse(raw: &str) -> Result<String, String> {
    if raw.bytes().any(|byte| byte < b' ' || byte == 0x7f) {
        return Err("net/url: invalid control character in URL".into());
    }
    if raw == "*" {
        return Ok(String::new());
    }
    let (scheme, rest) = split_scheme(raw)?;
    let scheme = scheme.to_ascii_lowercase();
    let rest = if rest.ends_with('?') && rest.matches('?').count() == 1 {
        &rest[..rest.len() - 1]
    } else {
        rest.split_once('?').map_or(rest, |(before, _)| before)
    };
    if !rest.starts_with('/') {
        if !scheme.is_empty() {
            // A rootless path after a scheme is opaque, e.g. "localhost:8080".
            return Ok(scheme);
        }
        let segment = rest.split_once('/').map_or(rest, |(first, _)| first);
        if segment.contains(':') {
            return Err("first path segment in URL cannot contain colon".into());
        }
    }
    let mut path = rest;
    if (!scheme.is_empty() || !rest.starts_with("///")) && rest.starts_with("//") {
        let authority = &rest[2..];
        let (authority, tail) = authority.split_at(authority.find('/').unwrap_or(authority.len()));
        parse_authority(authority)?;
        path = tail;
    }
    unescape(path.as_bytes(), Mode::Path)?;
    Ok(scheme)
}

/// Port of Go's `getScheme`.
fn split_scheme(raw: &str) -> Result<(&str, &str), String> {
    for (index, byte) in raw.bytes().enumerate() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' => {}
            b'0'..=b'9' | b'+' | b'-' | b'.' if index == 0 => return Ok(("", raw)),
            b'0'..=b'9' | b'+' | b'-' | b'.' => {}
            b':' if index == 0 => return Err("missing protocol scheme".into()),
            b':' => return Ok((&raw[..index], &raw[index + 1..])),
            _ => return Ok(("", raw)),
        }
    }
    Ok(("", raw))
}

fn parse_authority(authority: &str) -> Result<(), String> {
    let (userinfo, host) = match authority.rfind('@') {
        Some(at) => (Some(&authority[..at]), &authority[at + 1..]),
        None => (None, authority),
    };
    parse_host(host)?;
    if let Some(userinfo) = userinfo {
        if !valid_userinfo(userinfo) {
            return Err("net/url: invalid userinfo".into());
        }
        let (user, password) = userinfo.split_once(':').unwrap_or((userinfo, ""));
        unescape(user.as_bytes(), Mode::UserPassword)?;
        unescape(password.as_bytes(), Mode::UserPassword)?;
    }
    Ok(())
}

/// Port of Go's `parseHost`; with the `go 1.25` default of
/// `GODEBUG=urlstrictcolons=0` the port starts at the last colon.
fn parse_host(host: &str) -> Result<(), String> {
    match host.rfind('[') {
        Some(0) => {
            let close = host.rfind(']').ok_or("missing ']' in host")?;
            check_port(&host[close + 1..])?;
            let hostname = &host.as_bytes()[1..close];
            let unescaped = match hostname.windows(3).position(|window| window == b"%25") {
                Some(zone) => {
                    let mut address = unescape(&hostname[..zone], Mode::Host)?;
                    address.extend(unescape(&hostname[zone..], Mode::Zone)?);
                    address
                }
                None => unescape(hostname, Mode::Host)?,
            };
            parse_ip_literal(&unescaped)
        }
        Some(_) => Err("invalid IP-literal".into()),
        None => {
            if let Some(colon) = host.rfind(':') {
                check_port(&host[colon..])?;
            }
            unescape(host.as_bytes(), Mode::Host).map(drop)
        }
    }
}

/// Go's `validOptionalPort`: empty, or a colon followed by digits.
fn check_port(colon_port: &str) -> Result<(), String> {
    let valid = colon_port.is_empty()
        || colon_port
            .strip_prefix(':')
            .is_some_and(|digits| digits.bytes().all(|byte| byte.is_ascii_digit()));
    if valid {
        Ok(())
    } else {
        Err(format!("invalid port {colon_port:?} after host"))
    }
}

/// Go's `netip.ParseAddr` check of a bracketed host: IPv6 only, optional zone.
fn parse_ip_literal(host: &[u8]) -> Result<(), String> {
    let text = String::from_utf8_lossy(host);
    let invalid = |reason: &str| Err(format!("invalid host: ParseAddr({text:?}): {reason}"));
    let Ok(text) = std::str::from_utf8(host) else {
        return invalid("unable to parse IP");
    };
    // Like Go, the first '.', ':' or '%' decides how the text is parsed.
    match text.bytes().find(|byte| matches!(byte, b'.' | b':' | b'%')) {
        Some(b'.') if text.parse::<Ipv4Addr>().is_ok() => Err("invalid IP-literal".into()),
        Some(b':') => {
            let (address, zone) = text.split_once('%').unwrap_or((text, "-"));
            if zone.is_empty() {
                invalid("zone must be a non-empty string")
            } else if address.parse::<Ipv6Addr>().is_err() {
                invalid("unable to parse IP")
            } else {
                Ok(())
            }
        }
        Some(b'%') => invalid("missing IPv6 address"),
        _ => invalid("unable to parse IP"),
    }
}

fn valid_userinfo(userinfo: &str) -> bool {
    userinfo
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || "-._:~!$&'()*+,;=%@".contains(ch))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Path,
    Host,
    Zone,
    UserPassword,
    QueryComponent,
    Fragment,
}

/// Port of Go's `unescape`, including its host and zone character checks.
fn unescape(text: &[u8], mode: Mode) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        match text[index] {
            b'%' => {
                if index + 2 >= text.len()
                    || !text[index + 1].is_ascii_hexdigit()
                    || !text[index + 2].is_ascii_hexdigit()
                {
                    return Err(escape_error(&text[index..text.len().min(index + 3)]));
                }
                let escape = &text[index..index + 3];
                let high = hex_value(text[index + 1]);
                let byte = high << 4 | hex_value(text[index + 2]);
                // Hosts may only escape non-ASCII bytes, except "%25" (zones).
                if mode == Mode::Host && high < 8 && escape != b"%25" {
                    return Err(escape_error(escape));
                }
                if mode == Mode::Zone && escape != b"%25" && byte != b' ' && host_escapes(byte) {
                    return Err(escape_error(escape));
                }
                out.push(byte);
                index += 3;
            }
            b'+' if mode == Mode::QueryComponent => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                if matches!(mode, Mode::Host | Mode::Zone) && byte < 0x80 && host_escapes(byte) {
                    let text = char::from(byte);
                    return Err(format!(
                        "invalid character {:?} in host name",
                        text.to_string()
                    ));
                }
                out.push(byte);
                index += 1;
            }
        }
    }
    Ok(out)
}

fn escape_error(escape: &[u8]) -> String {
    format!("invalid URL escape {:?}", String::from_utf8_lossy(escape))
}

/// Go's `shouldEscape(c, encodeHost)` (identical for `encodeZone`).
fn host_escapes(byte: u8) -> bool {
    !(byte.is_ascii_alphanumeric() || b"!$&'()*+,;=:[]<>\"-_.~".contains(&byte))
}

fn hex_value(digit: u8) -> u8 {
    match digit {
        b'0'..=b'9' => digit - b'0',
        b'a'..=b'f' => digit - b'a' + 10,
        _ => digit - b'A' + 10,
    }
}

/// Go `url.QueryEscape`: keeps `[A-Za-z0-9-_.~]`, turns spaces into `+` and
/// percent-encodes everything else with upper-case hex.
pub(crate) fn query_escape(text: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(text.len());
    for &byte in text {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            b' ' => out.push('+'),
            _ => {
                out.push('%');
                out.push(char::from(HEX[usize::from(byte >> 4)]));
                out.push(char::from(HEX[usize::from(byte & 15)]));
            }
        }
    }
    out
}

/// Go `URL.Query`: parses a raw query, silently dropping malformed pairs.
pub(crate) fn parse_query(query: &str) -> Query {
    let mut values = Query::new();
    if query.matches('&').count() + 1 > MAX_QUERY_PARAMS {
        return values;
    }
    for pair in query.split('&') {
        if pair.is_empty() || pair.contains(';') {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let (Ok(key), Ok(value)) = (
            unescape(key.as_bytes(), Mode::QueryComponent),
            unescape(value.as_bytes(), Mode::QueryComponent),
        ) else {
            continue;
        };
        values.entry(key).or_default().push(value);
    }
    values
}

/// Go `url.Values.Encode`: `key=value` pairs sorted by key, joined by `&`.
pub(crate) fn encode_query(values: &Query) -> String {
    let mut out = String::new();
    for (key, list) in values {
        let key = query_escape(key);
        for value in list {
            if !out.is_empty() {
                out.push('&');
            }
            out.push_str(&key);
            out.push('=');
            out.push_str(&query_escape(value));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Outcomes of Go's `url.Parse` (Go 1.26.3, module `go 1.25.2`): the
    /// lower-cased scheme, or `None` for an error.
    const GO_PARSE: &[(&str, Option<&str>)] = &[
        ("http://localhost:8080", Some("http")),
        ("https://registry.example.com", Some("https")),
        ("https://registry.example.com/api/v1", Some("https")),
        ("HTTP://Example.COM:80/x?y#z", Some("http")),
        ("not a valid url ://", None),
        ("not a valid url", Some("")),
        ("localhost:8080", Some("localhost")),
        ("grpc://localhost:8080", Some("grpc")),
        ("", Some("")),
        ("*", Some("")),
        (":8080", None),
        ("1http://host", None),
        ("//host:8080/x", Some("")),
        ("http:host", Some("http")),
        ("http:/path", Some("http")),
        ("http://", Some("http")),
        ("http:///path", Some("http")),
        ("http://host:", Some("http")),
        ("http://host:port", None),
        ("http://host:80:90", Some("http")),
        ("http://exa mple.com", None),
        ("http://exa_mple.com", Some("http")),
        ("http://host%41.com", None),
        ("http://host%C3%A9.com", Some("http")),
        ("http://hóst.com", Some("http")),
        ("http://host/a%zzb", None),
        ("http://host/a%2", None),
        ("http://host/a b", Some("http")),
        ("http://host/#frag%zz", None),
        ("http://host/#", Some("http")),
        ("http://host/\u{1}", None),
        ("http://host/\u{7f}", None),
        ("http://[::1]:8080", Some("http")),
        ("http://[::1]", Some("http")),
        ("http://[::1]:", Some("http")),
        ("http://[::1]x", None),
        ("http://[::1", None),
        ("http://[]", None),
        ("http://[1.2.3.4]", None),
        ("http://[::ffff:1.2.3.4]", Some("http")),
        ("http://a[b]", None),
        ("http://[fe80::1%25en0]:8080", Some("http")),
        ("http://[fe80::1%en0]", None),
        ("http://[fe80::1%25]", None),
        ("http://[::1%25x]:80", Some("http")),
        ("http://[%25en0]", None),
        ("http://[zzz:%25]", None),
        ("http://[1.2.3.4%25x]", None),
        ("http://[%C3]", None),
        ("http://[v1.x]", None),
        ("http://user:p@ss@host/", Some("http")),
        ("http://us er@host/", None),
        ("http://user:pa%zz@host/", None),
        ("http://user@[::1]:80/", Some("http")),
        ("ftp://ftp.example.com/file", Some("ftp")),
        ("mailto:someone@example.com", Some("mailto")),
    ];

    #[test]
    fn scheme_and_errors_match_go() {
        for &(raw, expected) in GO_PARSE {
            let result = parse_scheme(raw);
            assert_eq!(result.as_deref().ok(), expected, "{raw:?}: {result:?}");
        }
    }

    #[test]
    fn error_texts_match_go() {
        let cases = [
            (
                "not a valid url ://",
                r#"parse "not a valid url ://": first path segment in URL cannot contain colon"#,
            ),
            (":8080", r#"parse ":8080": missing protocol scheme"#),
            (
                "http://host:port",
                r#"parse "http://host:port": invalid port ":port" after host"#,
            ),
            (
                "http://exa mple.com",
                r#"parse "http://exa mple.com": invalid character " " in host name"#,
            ),
            (
                "http://host/a%zzb",
                r#"parse "http://host/a%zzb": invalid URL escape "%zz""#,
            ),
            ("http://[::1", r#"parse "http://[::1": missing ']' in host"#),
            (
                "http://[1.2.3.4]",
                r#"parse "http://[1.2.3.4]": invalid IP-literal"#,
            ),
            (
                "http://us er@host/",
                r#"parse "http://us er@host/": net/url: invalid userinfo"#,
            ),
            (
                "http://host/#frag%zz",
                r#"parse "http://host/#frag%zz": invalid URL escape "%zz""#,
            ),
            (
                "http://[]",
                r#"parse "http://[]": invalid host: ParseAddr(""): unable to parse IP"#,
            ),
            (
                "http://[fe80::1%25]",
                r#"parse "http://[fe80::1%25]": invalid host: ParseAddr("fe80::1%"): zone must be a non-empty string"#,
            ),
            ("http://a[b]", r#"parse "http://a[b]": invalid IP-literal"#),
            (
                "http://host%41.com",
                r#"parse "http://host%41.com": invalid URL escape "%41""#,
            ),
            (
                "http://[::1]x",
                r#"parse "http://[::1]x": invalid port "x" after host"#,
            ),
            (
                "http://[%25en0]",
                r#"parse "http://[%25en0]": invalid host: ParseAddr("%en0"): missing IPv6 address"#,
            ),
            (
                "http://[zzz:%25]",
                r#"parse "http://[zzz:%25]": invalid host: ParseAddr("zzz:%"): zone must be a non-empty string"#,
            ),
        ];
        for (raw, expected) in cases {
            assert_eq!(parse_scheme(raw).unwrap_err(), expected);
        }
    }

    #[test]
    fn query_matches_go_values_encode() {
        let mut values = parse_query("x=1%2Fprovider&a+b=c%20d&bad=%zz&semi;colon=1&&flag");
        values
            .entry(b"name".to_vec())
            .or_default()
            .extend([b"temp".to_vec(), "a b&c=d/é~*".as_bytes().to_vec()]);
        values.insert(b"wait".to_vec(), vec![b"30s".to_vec()]);
        // Go: url.Values{...}.Encode() for the same operations.
        assert_eq!(
            encode_query(&values),
            "a+b=c+d&flag=&name=temp&name=a+b%26c%3Dd%2F%C3%A9~%2A&wait=30s&x=1%2Fprovider"
        );
        assert_eq!(encode_query(&Query::new()), "");
        assert_eq!(query_escape("500µs".as_bytes()), "500%C2%B5s");
    }
}

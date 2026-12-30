/// Extract a bare code or the code selected by a supported group invite URL.
pub(super) fn extract_invite_code(input: &str) -> Option<&str> {
    let input = input.trim();
    // Only the leading URL component names the route. A query or fragment
    // can contain a complete second URL.
    let url = input.split_once('#').map_or(input, |(url, _)| url);
    let (target, query) = url
        .split_once('?')
        .map_or((url, None), |(path, query)| (path, Some(query)));
    let (scheme, rest) = match target.split_once("://") {
        Some((scheme, rest)) => (Some(scheme), rest),
        None if query.is_none() => return code(input.strip_suffix('/').unwrap_or(input)),
        None => (None, target),
    };
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    if let Some(scheme) = scheme {
        if scheme.eq_ignore_ascii_case("whatsapp") {
            if !host.eq_ignore_ascii_case("chat") || !path.is_empty() {
                return None;
            }
            return query_code(query?);
        }
        if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
            return None;
        }
        if host.eq_ignore_ascii_case("chat.whatsapp.com") {
            let path = match path.split_once('/') {
                Some((prefix, tail)) if prefix.eq_ignore_ascii_case("invite") => tail,
                _ => path,
            };
            return code(path.strip_suffix('/').unwrap_or(path));
        }
    }
    if !host.eq_ignore_ascii_case("web.whatsapp.com") {
        return None;
    }
    let mut segments = path.strip_suffix('/').unwrap_or(path).split('/');
    if !segments.next_back()?.eq_ignore_ascii_case("accept") || !segments.all(is_word) {
        return None;
    }
    query_code(query?)
}

fn is_word(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn code(value: &str) -> Option<&str> {
    is_word(value).then_some(value)
}

fn query_code(query: &str) -> Option<&str> {
    let value = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| key.eq_ignore_ascii_case("code"))?
        .1;
    code(value.strip_suffix('/').unwrap_or(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_invite_code() {
        // Pattern 3: most common
        assert_eq!(
            extract_invite_code("https://chat.whatsapp.com/AbCdEfGh").unwrap(),
            "AbCdEfGh"
        );
        assert_eq!(
            extract_invite_code("http://chat.whatsapp.com/AbCdEfGh").unwrap(),
            "AbCdEfGh"
        );

        // With query params
        assert_eq!(
            extract_invite_code("https://chat.whatsapp.com/AbCdEfGh?fbclid=123&utm_source=x")
                .unwrap(),
            "AbCdEfGh"
        );

        // Trailing slash
        assert_eq!(
            extract_invite_code("https://chat.whatsapp.com/AbCdEfGh/").unwrap(),
            "AbCdEfGh"
        );

        // Pattern 2: /invite/ prefix
        assert_eq!(
            extract_invite_code("https://chat.whatsapp.com/invite/AbCdEfGh").unwrap(),
            "AbCdEfGh"
        );
        assert_eq!(
            extract_invite_code("https://chat.whatsapp.com/invite/AbCdEfGh?utm=test").unwrap(),
            "AbCdEfGh"
        );

        // Pattern 1: web.whatsapp.com/accept?code=
        assert_eq!(
            extract_invite_code("https://web.whatsapp.com/accept?code=AbCdEfGh").unwrap(),
            "AbCdEfGh"
        );
        assert_eq!(
            extract_invite_code("https://web.whatsapp.com/accept/?code=AbCdEfGh&other=1").unwrap(),
            "AbCdEfGh"
        );

        // Pattern 4: deep link
        assert_eq!(
            extract_invite_code("whatsapp://chat/?code=AbCdEfGh").unwrap(),
            "AbCdEfGh"
        );
        assert_eq!(
            extract_invite_code("whatsapp://chat?code=AbCdEfGh&extra=y").unwrap(),
            "AbCdEfGh"
        );

        // Bare code
        assert_eq!(extract_invite_code("AbCdEfGh").unwrap(), "AbCdEfGh");
        assert_eq!(extract_invite_code("AbCdEfGh/").unwrap(), "AbCdEfGh");

        // Whitespace
        assert_eq!(extract_invite_code("  AbCdEfGh  ").unwrap(), "AbCdEfGh");

        // Empty / malformed inputs return None
        assert!(extract_invite_code("").is_none());
        assert!(extract_invite_code("   ").is_none());
        assert!(extract_invite_code("https://chat.whatsapp.com/").is_none());
        assert!(extract_invite_code("https://chat.whatsapp.com/invite/").is_none());
        assert!(extract_invite_code("whatsapp://chat/?code=").is_none());
        assert!(extract_invite_code("whatsapp://chat/?code=&other=1").is_none());
    }

    #[test]
    fn invite_links_use_the_code_from_the_supported_url() {
        for (input, expected) in [
            ("HTTPS://CHAT.WHATSAPP.COM/AbCdEfGh", "AbCdEfGh"),
            ("Http://Chat.WhatsApp.Com/invite/AbCdEfGh/", "AbCdEfGh"),
            ("https://chat.whatsapp.com/AbCdEfGh#section", "AbCdEfGh"),
            (
                "https://chat.whatsapp.com/AbCdEfGh/?utm=test#section",
                "AbCdEfGh",
            ),
            ("https://chat.whatsapp.com/AbCdEfGh?code=Other", "AbCdEfGh"),
            (
                "https://chat.whatsapp.com/AbCdEfGh#section?code=Other",
                "AbCdEfGh",
            ),
            (
                "HTTPS://WEB.WHATSAPP.COM/accept/?code=AbCdEfGh#section",
                "AbCdEfGh",
            ),
            ("WHATSAPP://CHAT/?code=AbCdEfGh&other=1", "AbCdEfGh"),
            ("web.whatsapp.com/accept?code=AbCdEfGh", "AbCdEfGh"),
            ("WEB.WHATSAPP.COM/en_US/ACCEPT/?code=Ab_12", "Ab_12"),
            (
                "https://web.whatsapp.com/a/b/accept?next=https://example.com&code=AbCdEfGh",
                "AbCdEfGh",
            ),
            (
                "https://chat.whatsapp.com/INVITE/AbCdEfGh?next=https://example.com",
                "AbCdEfGh",
            ),
            (
                "web.whatsapp.com/accept?next=https://example.com&code=AbCdEfGh",
                "AbCdEfGh",
            ),
            (
                "web.whatsapp.com/accept/?code=AbCdEfGh&next=https://example.com",
                "AbCdEfGh",
            ),
            (
                "web.whatsapp.com/accept?code=AbCdEfGh#https://example.com",
                "AbCdEfGh",
            ),
        ] {
            assert_eq!(extract_invite_code(input), Some(expected), "{input}");
        }
    }

    #[test]
    fn invite_links_reject_unrecognized_or_empty_urls() {
        for input in [
            "https://example.com/accept?code=AbCdEfGh",
            "https://web.whatsapp.com.example.com/accept?code=AbCdEfGh",
            "https://chat.whatsapp.com@example.com/AbCdEfGh?code=Other",
            "ftp://chat.whatsapp.com/AbCdEfGh",
            "whatsapp://send/?code=AbCdEfGh",
            "https://chat.whatsapp.com/#section",
            "https://chat.whatsapp.com/?code=AbCdEfGh",
            "https://web.whatsapp.com/accept#section?code=AbCdEfGh",
            "https://web.whatsapp.com/accept#section",
            "https://web.whatsapp.com/settings?code=AbCdEfGh",
            "web.whatsapp.com/other?code=AbCdEfGh",
            "web.whatsapp.com/../accept?code=AbCdEfGh",
            "https://web.whatsapp.com//accept?code=AbCdEfGh",
            "web.whatsapp.com/accept?code=&code=Other",
            "https://web.whatsapp.com/accept/?code=A%2FB",
            "web.whatsapp.com/accept?redirect=https://example.com/?code=Other",
            "https://chat.whatsapp.com/invite/?code=Other",
            "web.whatsapp.com/notaccept?code=AbCdEfGh",
            "https://web.whatsapp.com/accept/extra?code=AbCdEfGh",
            "web.whatsapp.com?code=AbCdEfGh",
            "https://chat.whatsapp.com/invite/invalid/extra",
            "https://chat.whatsapp.com//AbCdEfGh",
            "whatsapp://chat/?code=https://example.com",
            "web.whatsapp.com/accept#?code=AbCdEfGh",
        ] {
            assert_eq!(extract_invite_code(input), None, "{input}");
        }
    }
}

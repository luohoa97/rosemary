//! What a web view shown as a host dialog may load.
//!
//! Adapted from Cordial's `webview_policy` (`cordial-shell`, GPL-3.0-or-later,
//! same author), which is itself derived from mocktail's
//! `webview_helper_policy.cc` (Copyright 2026 komaruworld, Apache-2.0). The
//! rules are theirs; this version is rewritten over a small URI splitter
//! instead of `glib::Uri`, because this crate links no GLib and the part that
//! has to be right should be testable without a display. Only the "may this be
//! loaded" rule is kept: the privileged-bridge rule has nothing to attach to
//! here, since a guest's script message handlers are its own.
//!
//! Cordial-specific: used only when `ROSEMARY_HOST` gives the engine a host
//! window to put dialogs over (`engine::Host`), where the page is Roblox's and
//! the dialog is the only thing between it and the user's session. The private
//! compositor path never calls this.
//!
//! A web view in a dialog may load:
//!
//! * `https`, a real host, the default port, and no userinfo. The userinfo
//!   clause is the one that looks like a detail: `https://www.roblox.com@evil.example/`
//!   has host `evil.example`, and a reader skimming the address sees Roblox.
//! * `about:blank` and `about:srcdoc`, optionally followed by a query or
//!   fragment. They fetch nothing and take the origin of whoever made them.
//!
//! Everything else is refused, `file:` among it: a dialog is shown to a person
//! who cannot tell what a local page can read.

/// What was decided about one address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub allowed: bool,
    /// For the log. `"invalid"` when the address did not parse.
    pub scheme: String,
    /// For the log. `"none"` when there was no host.
    pub host: String,
}

impl Verdict {
    /// The refusal every failure path returns, so that adding a field cannot
    /// leave one early return defaulting to permissive.
    fn refused() -> Self {
        Verdict {
            allowed: false,
            scheme: "invalid".into(),
            host: "none".into(),
        }
    }
}

/// The parts of an address the rules look at.
#[derive(Debug, PartialEq, Eq)]
struct Parts<'a> {
    scheme: &'a str,
    userinfo: bool,
    /// Lower-cased by the caller where compared; kept as written here.
    host: &'a str,
    port: Option<u32>,
}

/// Split `uri` as RFC 3986 does, refusing what WebKit and a reader could
/// disagree about: control characters, spaces and backslashes anywhere (WebKit
/// reads `\` as `/` in an `https` address), and `%` in a host.
fn split(uri: &str) -> Option<Parts<'_>> {
    if uri
        .bytes()
        .any(|b| b <= b' ' || b == 0x7f || b == b'\\' || !b.is_ascii())
    {
        return None;
    }
    let (scheme, rest) = uri.split_once(':')?;
    let mut chars = scheme.chars();
    if !chars.next()?.is_ascii_alphabetic()
        || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    let Some(rest) = rest.strip_prefix("//") else {
        return Some(Parts {
            scheme,
            userinfo: false,
            host: "",
            port: None,
        });
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((_, hostport)) => (true, hostport),
        None => (false, authority),
    };
    let (host, port) = if let Some(bracketed) = hostport.strip_prefix('[') {
        let (host, after) = bracketed.split_once(']')?;
        match after {
            "" => (host, None),
            _ => (host, Some(after.strip_prefix(':')?)),
        }
    } else {
        match hostport.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (hostport, None),
        }
    };
    if host.contains('%') {
        return None;
    }
    let port = match port {
        None => None,
        // An empty port is the scheme's default, as RFC 3986 allows.
        Some("") => None,
        Some(digits) if digits.len() <= 5 && digits.bytes().all(|b| b.is_ascii_digit()) => {
            Some(digits.parse().ok()?)
        }
        Some(_) => return None,
    };
    Some(Parts {
        scheme,
        userinfo,
        host,
        port,
    })
}

/// Whether `uri` is one of the inert `about:` documents a page makes for
/// itself.
fn inert_about(uri: &str) -> bool {
    ["about:blank", "about:srcdoc"].iter().any(|base| {
        uri.strip_prefix(base)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(['#', '?']))
    })
}

/// Decide whether a dialog's web view may load `uri`.
pub fn evaluate(uri: &str) -> Verdict {
    if inert_about(uri) {
        return Verdict {
            allowed: true,
            scheme: "about".into(),
            host: "none".into(),
        };
    }
    let Some(parts) = split(uri) else {
        return Verdict::refused();
    };
    // Each clause is a separate way to be dangerous, so they are listed
    // rather than folded together: not HTTPS at all; no host to judge; a
    // userinfo component making the address misread; a non-default port.
    let allowed = parts.scheme.eq_ignore_ascii_case("https")
        && !parts.host.is_empty()
        && !parts.userinfo
        && matches!(parts.port, None | Some(443));
    Verdict {
        allowed,
        scheme: parts.scheme.to_ascii_lowercase(),
        host: match parts.host.is_empty() {
            true => "none".into(),
            false => parts.host.to_ascii_lowercase(),
        },
    }
}

/// Whether a page at `opener` may open a window at `target`.
///
/// A window a page opens is the one place a dialog's page chooses where the
/// user's attention goes next, so it must stay on the page's own host: both
/// addresses pass [`evaluate`] and have the same host. A target of
/// `about:blank`, which is where `window.open()` starts before the page sets
/// an address, is allowed.
pub fn popup_allowed(opener: &str, target: &str) -> bool {
    let target = evaluate(target);
    if !target.allowed {
        return false;
    }
    if target.scheme == "about" {
        return true;
    }
    let opener = evaluate(opener);
    opener.allowed && opener.scheme != "about" && opener.host == target.host
}

/// What the dialog's title says: the host the page is on, never the page's own
/// title, so that someone in a payment flow can see who they are talking to.
/// Empty before there is a page.
pub fn title_for(uri: &str) -> String {
    let verdict = evaluate(uri);
    match verdict.host.as_str() {
        "none" => String::new(),
        // The same rule as Android's dialog, with the domain always asked for.
        host => cordial_webview_core::dialog_title(true, None, host),
    }
}

/// The path of `uri` for a log line: no query, no fragment, and any segment
/// that is not a short plain word replaced by `<id>`. An address can carry a
/// one-time ticket in its query, and a path segment can be an identifier
/// nobody wants in a log somebody pastes into an issue.
pub fn loggable_path(uri: &str) -> String {
    let Some(rest) = uri.split_once("//").map(|(_, rest)| rest) else {
        return "(unparseable)".into();
    };
    // An authority ends at the first of these, so a `/` after a `?` is the
    // query's.
    let Some(start) = rest
        .find(['/', '?', '#'])
        .filter(|i| rest.as_bytes()[*i] == b'/')
    else {
        return "/".into();
    };
    let path = &rest[start..];
    let path = &path[..path.find(['?', '#']).unwrap_or(path.len())];
    let word = |segment: &str| {
        segment.len() <= 32
            && segment
                .bytes()
                .all(|b| b.is_ascii_alphabetic() || b == b'-' || b == b'_')
    };
    let mut shown: Vec<&str> = Vec::new();
    for (index, segment) in path.split('/').enumerate() {
        if index >= 9 {
            shown.push("...");
            break;
        }
        shown.push(if segment.is_empty() || word(segment) {
            segment
        } else {
            "<id>"
        });
    }
    shown.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_roblox_page_may_load() {
        let v = evaluate("https://www.roblox.com/my/account");
        assert!(v.allowed);
        assert_eq!(
            (v.scheme.as_str(), v.host.as_str()),
            ("https", "www.roblox.com")
        );
    }

    #[test]
    fn plaintext_http_is_refused() {
        assert!(!evaluate("http://www.roblox.com/").allowed);
    }

    #[test]
    fn file_and_script_and_data_addresses_are_refused() {
        for uri in [
            "file:///etc/passwd",
            "file://localhost/etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<b>x",
            "blob:https://www.roblox.com/1234",
            "roblox-player://1+launchmode:app",
        ] {
            assert!(!evaluate(uri).allowed, "{uri}");
        }
    }

    /// The phishing shape: the host is `evil.example`, and the address reads
    /// as Roblox.
    #[test]
    fn a_userinfo_component_is_refused() {
        assert!(!evaluate("https://www.roblox.com@evil.example/pay").allowed);
        assert!(!evaluate("https://user:pass@www.roblox.com/").allowed);
        assert!(!evaluate("https://@www.roblox.com/").allowed);
    }

    #[test]
    fn a_non_default_port_is_refused_and_the_default_is_not() {
        assert!(!evaluate("https://www.roblox.com:8443/").allowed);
        assert!(!evaluate("https://www.roblox.com:80/").allowed);
        assert!(evaluate("https://www.roblox.com:443/").allowed);
        assert!(evaluate("https://www.roblox.com:/").allowed);
        assert!(!evaluate("https://www.roblox.com:44a/").allowed);
        assert!(!evaluate("https://www.roblox.com:443443/").allowed);
    }

    #[test]
    fn a_host_is_needed() {
        for uri in [
            "https://",
            "https:///path",
            "https:/www.roblox.com",
            "https:www.roblox.com",
        ] {
            assert!(!evaluate(uri).allowed, "{uri}");
        }
    }

    /// WebKit reads a backslash as a slash in an `https` address, so these
    /// have a different host to WebKit than to a splitter that does not.
    #[test]
    fn what_a_reader_and_webkit_might_split_differently_is_refused() {
        for uri in [
            "https://www.roblox.com\\@evil.example/",
            "https://evil.example\\.roblox.com/",
            "https://www.roblox.com/a b",
            "https://www.roblox.com/\u{7f}",
            "https://www.roblox.%65vil.example/",
            "https://www.rоblox.com/",
            "",
            "not a uri at all",
        ] {
            assert!(!evaluate(uri).allowed, "{uri:?}");
        }
    }

    #[test]
    fn the_scheme_and_host_comparisons_ignore_case() {
        let v = evaluate("HTTPS://WWW.ROBLOX.COM/");
        assert!(v.allowed);
        assert_eq!(v.host, "www.roblox.com");
    }

    #[test]
    fn the_inert_about_documents_may_carry_a_query_or_fragment() {
        for uri in [
            "about:blank",
            "about:srcdoc",
            "about:blank#x",
            "about:blank?x",
            "about:srcdoc#frame-1",
            "about:srcdoc?",
        ] {
            assert!(evaluate(uri).allowed, "{uri}");
        }
    }

    #[test]
    fn every_other_about_address_is_refused() {
        for uri in [
            "about:",
            "about:config",
            "about:blankx",
            "about:srcdocx",
            "about:srcdoc/../config",
            "about:blank/x",
            "about://blank",
            " about:blank",
        ] {
            assert!(!evaluate(uri).allowed, "{uri:?}");
        }
    }

    #[test]
    fn a_literal_address_host_is_split_from_its_port() {
        assert!(evaluate("https://[2001:db8::1]/").allowed);
        assert!(evaluate("https://[2001:db8::1]:443/").allowed);
        assert!(!evaluate("https://[2001:db8::1]:8443/").allowed);
        assert!(!evaluate("https://[2001:db8::1/").allowed);
    }

    #[test]
    fn the_authority_ends_at_the_first_path_query_or_fragment() {
        // The `@` is after the authority, so there is no userinfo.
        assert!(evaluate("https://www.roblox.com/a@b").allowed);
        assert!(evaluate("https://www.roblox.com?u=a@b").allowed);
        assert!(evaluate("https://www.roblox.com#a@b").allowed);
        assert_eq!(
            evaluate("https://www.roblox.com?x=1").host,
            "www.roblox.com"
        );
    }

    #[test]
    fn a_popup_stays_on_the_opening_pages_host() {
        let page = "https://www.roblox.com/home";
        assert!(popup_allowed(page, "https://www.roblox.com/checkout"));
        assert!(popup_allowed(page, "about:blank"));
        assert!(!popup_allowed(page, "https://evil.example/"));
        // A lookalike and a subdomain are other hosts.
        assert!(!popup_allowed(page, "https://notwww.roblox.com/"));
        assert!(!popup_allowed(page, "https://payments.roblox.com/"));
        assert!(!popup_allowed(page, "http://www.roblox.com/"));
        assert!(!popup_allowed(page, "file:///etc/passwd"));
        // Nothing opened by a page that is itself refused or inert.
        assert!(!popup_allowed("about:blank", "https://www.roblox.com/"));
        assert!(!popup_allowed("", "https://www.roblox.com/"));
    }

    #[test]
    fn the_title_is_the_host_and_never_the_page() {
        assert_eq!(title_for("https://www.Roblox.com/x"), "www.roblox.com");
        assert_eq!(title_for("about:blank"), "");
        assert_eq!(title_for(""), "");
        assert_eq!(
            title_for("https://www.roblox.com@evil.example/"),
            "evil.example"
        );
    }

    #[test]
    fn a_logged_path_keeps_words_and_drops_query_and_identifiers() {
        assert_eq!(
            loggable_path(
                "https://www.roblox.com/captcha/app/login?credentialsValue=somebody&x=1#frag"
            ),
            "/captcha/app/login"
        );
        assert_eq!(
            loggable_path("https://www.roblox.com/users/123456/profile"),
            "/users/<id>/profile"
        );
        assert_eq!(
            loggable_path("https://www.roblox.com/challenge/0f8fad5b-d9cb-469f-a165-70867728950e"),
            "/challenge/<id>"
        );
        assert_eq!(loggable_path("https://www.roblox.com"), "/");
        assert_eq!(loggable_path("https://www.roblox.com?ticket=abc"), "/");
        assert_eq!(loggable_path("not a uri"), "(unparseable)");
    }
}

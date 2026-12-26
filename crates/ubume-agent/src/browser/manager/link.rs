//! A link's address as `new URL(href, pageUrl)` reads it, for display, and a page's origin.
//! Only what display needs: the result is put through the shared address parser, and its query
//! and fragment are removed, so those of a relative link need no care.

use ubume_core::computer_use::browser::tools::safe_browser_url;

/// The schemes `new URL` reads in its special way: backslashes are slashes, and so on.
const SPECIAL: [&str; 5] = ["http", "https", "ws", "wss", "ftp"];

fn read(url: &str) -> Option<String> {
    Some(safe_browser_url(url)).filter(|url| url != "invalid URL")
}

/// The scheme an address starts with, and what follows its colon.
fn split_scheme(url: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = url.split_once(':')?;
    let mut chars = scheme.chars();
    let letter = chars.next().is_some_and(|c| c.is_ascii_alphabetic());
    (letter && chars.all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)))
        .then_some((scheme, rest))
}

/// What the element list shows as a link's address; `None` where it cannot be read.
pub fn link_address(page: &str, href: &str) -> Option<String> {
    let href: String = href
        .trim_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let (base_scheme, base_rest) = split_scheme(page)?;
    let special = SPECIAL.contains(&base_scheme);
    // `about:blank` and `data:` addresses have no folders; `chrome-error://…` has.
    let hierarchical = base_rest.starts_with('/');
    let mut relative = href.as_str();
    if let Some((scheme, rest)) = split_scheme(&href) {
        // `http:page`, without slashes, is relative on an `http` page.
        let same = special && scheme.eq_ignore_ascii_case(base_scheme);
        if !same || rest.starts_with(['/', '\\']) && rest[1..].starts_with(['/', '\\']) {
            return read(&href);
        }
        relative = rest;
    }
    if !hierarchical {
        // Such a page, `about:blank` say, takes only a fragment.
        return if relative.starts_with('#') {
            read(page)
        } else {
            None
        };
    }
    let page = page.split(['?', '#']).next().unwrap_or(page);
    let after = base_rest.trim_start_matches('/');
    let authority = after.split(['/', '?', '#']).next().unwrap_or(after);
    let origin = format!("{base_scheme}://{authority}");
    let path = page.get(origin.len()..).unwrap_or("");
    let cut = relative.find(['?', '#']).unwrap_or(relative.len());
    let before = if special {
        relative[..cut].replace('\\', "/")
    } else {
        relative[..cut].to_string()
    };
    let relative = format!("{before}{}", &relative[cut..]);
    read(
        &if relative.is_empty() || relative.starts_with(['?', '#']) {
            page.to_string()
        } else if relative.starts_with("//") {
            format!("{base_scheme}:{relative}")
        } else if relative.starts_with('/') {
            format!("{origin}{relative}")
        } else {
            let folder = path.rfind('/').map_or("/", |end| &path[..=end]);
            format!("{origin}{folder}{relative}")
        },
    )
}

/// `new URL(url).origin`.
pub(super) fn origin(url: &str) -> String {
    let url = url.strip_prefix("blob:").unwrap_or(url);
    let opaque = || "null".to_string();
    let Some(url) = read(url) else {
        return opaque();
    };
    let Some((scheme, rest)) = split_scheme(&url) else {
        return opaque();
    };
    if !SPECIAL.contains(&scheme) {
        return opaque();
    }
    let authority = rest.trim_start_matches('/');
    let authority = authority.split('/').next().unwrap_or(authority);
    format!("{scheme}://{authority}")
}

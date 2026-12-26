//! The script that looks into a page: finds, describes, checks and changes elements as
//! Playwright's injected script does.
//!
//! [`SOURCE`] is one JavaScript expression, a function `(options) => script`; the engine
//! evaluates it once in each frame's isolated world. It is the files below, in this order, as
//! the body of that function: they share one scope and have no module syntax. The parity
//! script reads this list from here.

pub const SOURCE: &str = concat!(
    "(options) => {\n",
    include_str!("dom.js"),
    include_str!("css_tokens.js"),
    include_str!("roles.js"),
    include_str!("names.js"),
    include_str!("snapshot.js"),
    include_str!("css.js"),
    include_str!("selectors.js"),
    include_str!("actions.js"),
    include_str!("screenshot.js"),
    include_str!("page.js"),
    "}",
);

#[cfg(test)]
mod tests {
    #[test]
    fn the_script_is_one_function_under_100_kb() {
        assert!(super::SOURCE.starts_with("(options) => {\n"));
        assert!(super::SOURCE.ends_with('}'));
        assert!(super::SOURCE.len() < 100 * 1024, "{}", super::SOURCE.len());
    }
}

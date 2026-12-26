//! The version of the running binary and the release channel it was started on.

use crate::config::settings::APP_VERSION;
use crate::env::Env;

/// The variable that selects the release channel.
pub const UBUME_CHANNEL_ENV: &str = "UBUME_CHANNEL";
/// The channel of a development checkout.
pub const LOCAL_DEV_CHANNEL: &str = "local-dev";

fn channel(env: &Env) -> &str {
    env.get_trimmed(UBUME_CHANNEL_ENV).unwrap_or("published")
}

/// Whether the app was started on the development channel.
pub fn is_local_dev_channel(env: &Env) -> bool {
    channel(env) == LOCAL_DEV_CHANNEL
}

/// The version compiled into this binary.
pub fn app_version() -> &'static str {
    APP_VERSION
}

/// `version`, marked as a local development build on the development channel.
pub fn format_ubume_version_label(version: &str, env: &Env) -> String {
    if is_local_dev_channel(env) {
        format!("{version}-dev local")
    } else {
        version.to_string()
    }
}

/// The brand line with the running version: `Ubume v0.1.18`.
pub fn format_ubume_brand_label(env: &Env) -> String {
    format!("Ubume v{}", format_ubume_version_label(app_version(), env))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::Platform;

    #[test]
    fn only_the_development_channel_is_labeled() {
        let published = Env::new(Platform::Linux);
        let blank = Env::from_pairs(Platform::Linux, [(UBUME_CHANNEL_ENV, "  ")]);
        let dev = Env::from_pairs(Platform::Linux, [(UBUME_CHANNEL_ENV, " local-dev ")]);
        let other = Env::from_pairs(Platform::Linux, [(UBUME_CHANNEL_ENV, "beta")]);
        assert!(!is_local_dev_channel(&published));
        assert!(!is_local_dev_channel(&blank));
        assert!(!is_local_dev_channel(&other));
        assert!(is_local_dev_channel(&dev));
        assert_eq!(format_ubume_version_label("1.2.3", &published), "1.2.3");
        assert_eq!(format_ubume_version_label("1.2.3", &dev), "1.2.3-dev local");
        assert_eq!(
            format_ubume_brand_label(&published),
            format!("Ubume v{APP_VERSION}")
        );
        assert_eq!(
            format_ubume_brand_label(&dev),
            format!("Ubume v{APP_VERSION}-dev local")
        );
    }
}

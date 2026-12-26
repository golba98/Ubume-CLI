//! The configuration API in one place: whole-file writes, launch arguments, the layered
//! runtime configuration, settings and their files, runtime policies, the TOML writer and
//! the project trust list. Everything here is defined in the sibling modules; this module
//! only gathers it, as the reference's `config/index.ts` does.
//!
//! The reference also names the build's version and commit here. The version is
//! [`APP_VERSION`]; the port has no separate build-commit value.

pub use super::atomic_file::{write_json_file_atomic, write_text_file_atomic};
pub use super::launch_args::*;
pub use super::layered_config::*;
pub use super::persistence::*;
pub use super::runtime_config::*;
pub use super::settings::*;
pub use super::toml_serialize::*;
pub use super::trust_store::{is_project_trusted, set_project_trust};

#[cfg(test)]
mod tests {
    #[test]
    fn the_facade_names_the_configuration_api() {
        let settings = super::get_default_settings();
        let file = super::serialize_settings(&settings);
        assert_eq!(super::format_toml_path(&["ubume", "mode"]), "ubume.mode");
        assert!(file.contains_key("update_check"));
        assert_eq!(super::default_runtime_config().mode, super::Mode::FullAuto);
    }
}

//! Files compiled into `cb`: engine defaults, the starter base template and the docs.

use include_dir::{include_dir, Dir};

pub static DEFAULTS: Dir = include_dir!("$CARGO_MANIFEST_DIR/../../defaults");
pub static STARTER: Dir = include_dir!("$CARGO_MANIFEST_DIR/../../templates/starter");
pub static DOCS: Dir = include_dir!("$CARGO_MANIFEST_DIR/../../docs");

pub fn default_text(path: &str) -> &'static str {
    DEFAULTS.get_file(path).and_then(|f| f.contents_utf8()).unwrap_or_else(|| panic!("engine default {path} is missing from the build"))
}

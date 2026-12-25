// Copyright (c) Lerna Contributors. All Rights Reserved
//! YAML input and output that follow PyYAML as OmegaConf configures it, so a config
//! reads and writes the same way here as it does with `omegaconf`.

mod emitter;
mod loader;
mod resolver;

pub use emitter::dump;
pub use loader::load;

use crate::config::{ConfigDict, ConfigValue};
use crate::omegaconf::errors::Result;

/// Load a YAML document as the content of a config, the way `OmegaConf.create` reads a
/// string: an empty document is an empty dict, and a lone string is a key with no value.
pub fn load_root(text: &str) -> Result<ConfigValue> {
    let key = match load(text)? {
        None | Some(ConfigValue::Null) => None,
        Some(ConfigValue::String(key) | ConfigValue::Interpolation(key)) => Some(key),
        Some(ConfigValue::Missing) => Some("???".to_string()),
        Some(value) => return Ok(value),
    };
    let mut dict = ConfigDict::new();
    if let Some(key) = key {
        dict.insert(key, ConfigValue::Null);
    }
    Ok(ConfigValue::Dict(dict))
}

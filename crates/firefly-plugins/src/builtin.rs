//! Embedded built-in plugins registry (populated in Tasks 7–9).

use crate::manifest::LoadedPlugin;

/// Host capability bridge API version exposed to plugins via `ctx.apiVersion`.
pub const HOST_API_VERSION: &str = "1.0";

/// Returns the list of built-in plugins embedded into the Firefly binary.
pub fn builtin_plugins() -> Vec<LoadedPlugin> {
    Vec::new()
}

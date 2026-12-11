//! Embedded shell scriptlets.
//!
//! Recipes are shell scripts, so the parts of the build that must run inside a
//! recipe are kept as `.sh` files next to this module and embedded into the
//! binary with `include_str!`. This keeps Rust source readable and makes the
//! shell code reviewable on its own.

use crate::recipe::Phase;

/// Common helpers injected in front of both the recipe action and the config
/// evaluator.
pub const COMMON: &str = include_str!("scriptlets/common.sh");

/// Fully assembled config/recipe evaluator script.
pub const CONFIG_EVALUATOR: &str = concat!(
    include_str!("scriptlets/common.sh"),
    "\n",
    include_str!("scriptlets/config_evaluator_tail.sh")
);

/// Fully assembled recipe action script.
pub const RECIPE_ACTION: &str = concat!(
    include_str!("scriptlets/common.sh"),
    "\n",
    include_str!("scriptlets/recipe_action_tail.sh")
);

pub const SETUP_CHROOT: &str = include_str!("scriptlets/setup_chroot.sh");
pub const CLEANUP_CHROOT: &str = include_str!("scriptlets/cleanup_chroot.sh");

/// Packages required to execute scriptlets inside a build chroot.
pub fn scriptlet_prerequirements(target_machine_triple_as_name: Option<&str>) -> Vec<String> {
    let prefix = target_machine_triple_as_name
        .map(|name| format!("{}_", name))
        .unwrap_or_default();
    [
        "coreutils".to_string(),
        "cmd:bash".to_string(),
        "cmd:find".to_string(),
        "cmd:grep".to_string(),
        format!("cmd:{}objcopy", prefix),
        format!("cmd:{}readelf", prefix),
        "cmd:sed".to_string(),
        format!("cmd:{}strip", prefix),
        "cmd:xres".to_string(),
    ]
    .into_iter()
    .collect()
}

/// The phases defined in a recipe, as the evaluator expects them.
pub fn recipe_phases_string() -> String {
    Phase::ALL
        .iter()
        .map(|p| p.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

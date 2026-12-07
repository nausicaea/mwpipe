//! mwpipe: install a Nexus Mods collection for OpenMW, then run delta_plugin, GOCoverify and Lumenaire.
//!
//! The binary is a thin wrapper around [`cli::main`]. The other modules are the steps and their helpers.

pub mod archives;
pub mod cli;
pub mod collection;
pub mod fomod;
pub mod install;
pub mod json;
pub mod modlist;
pub mod nexus;
pub mod openmw_cfg;
pub mod pipeline;
pub mod publish;
pub mod settings;
#[cfg(test)]
mod testutil;
pub mod textures;
pub mod tools;
pub mod util;

//! mwpipe: install a Nexus Mods collection for OpenMW, then run delta_plugin, GOCoverify and Lumenaire.
//!
//! The binary is a thin wrapper around [`cli::main`]. The other modules are the steps and their helpers.

mod archives;
pub mod cli;
mod collection;
mod fomod;
mod install;
mod json;
mod modlist;
mod nexus;
mod openmw_cfg;
mod pipeline;
mod publish;
mod settings;
#[cfg(test)]
mod testutil;
mod textures;
mod tools;
mod util;

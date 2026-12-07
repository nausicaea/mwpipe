//! mwpipe: install a Nexus Mods collection for OpenMW, then run delta_plugin, GOCoverify and Lumenaire.

mod archives;
mod cli;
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

fn main() {
    std::process::exit(cli::main(std::env::args_os()));
}

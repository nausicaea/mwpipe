//! The mwpipe command. See the library crate for the code.

fn main() {
    std::process::exit(mwpipe::cli::main(std::env::args_os()));
}

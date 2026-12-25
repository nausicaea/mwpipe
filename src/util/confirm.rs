//! Questions to the user before a command removes files.

use std::io::{self, BufRead, IsTerminal, Write};

use super::Result;
use crate::bail;

/// Ask the user a yes or no question on stderr. Only `y` or `yes` means yes. Without a terminal on stdin, stop.
pub fn confirm(question: &str) -> Result<bool> {
    let stdin = io::stdin();
    if !stdin.is_terminal() {
        bail!(
            "This command needs a confirmation, but there is no terminal: {question} mwpipe removed nothing. To confirm \
             it in advance, use --yes."
        );
    }
    ask(question, &mut stdin.lock(), &mut io::stderr())
}

fn ask(question: &str, input: &mut dyn BufRead, output: &mut dyn Write) -> Result<bool> {
    write!(output, "{} [y/N] ", super::printable(question))?;
    output.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    Ok(matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::short("y\n", true)]
    #[case::long_and_case(" YES \n", true)]
    #[case::no("n\n", false)]
    #[case::empty("\n", false)]
    #[case::end_of_input("", false)]
    #[case::other("ja\n", false)]
    fn only_yes_is_a_confirmation(#[case] answer: &str, #[case] expected: bool) {
        let mut output = Vec::new();
        assert_eq!(ask("Remove it?", &mut answer.as_bytes(), &mut output).unwrap(), expected);
        assert_eq!(output, b"Remove it? [y/N] ");
    }
}

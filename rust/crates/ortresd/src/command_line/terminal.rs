//! What a command says to the person at this terminal, and what they answer. Answers are read line by
//! line, as nothing here can read single keys.

use std::io::{IsTerminal as _, Write as _};

use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::home::Host;
use super::printable;

enum Lines {
    Unread,
    Read(UnboundedReceiver<String>),
}

pub struct Terminal {
    /// Whether somebody can answer.
    pub is_interactive: bool,
    pub has_color: bool,
    lines: Lines,
    #[cfg(test)]
    pub said: Option<Vec<String>>,
}

/// A thread of its own, as a read of stdin cannot be ended.
fn read_lines() -> UnboundedReceiver<String> {
    let (send, lines) = unbounded_channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines() {
            let Ok(line) = line else { return };
            if send.send(line).is_err() {
                return;
            }
        }
    });
    lines
}

impl Terminal {
    pub fn of_process(host: &Host) -> Self {
        let no_color = host.variable("NO_COLOR");
        let no_color = no_color.is_some_and(|value| !value.is_empty());
        let is_shown = std::io::stdout().is_terminal();
        Self {
            is_interactive: is_shown && std::io::stdin().is_terminal(),
            has_color: is_shown && !no_color,
            lines: Lines::Unread,
            #[cfg(test)]
            said: None,
        }
    }

    #[cfg(test)]
    pub fn answering(answers: Option<&[&str]>) -> Self {
        let (send, lines) = unbounded_channel();
        for answer in answers.unwrap_or_default() {
            let _ = send.send((*answer).to_owned());
        }
        Self {
            is_interactive: answers.is_some(),
            has_color: false,
            lines: Lines::Read(lines),
            said: Some(Vec::new()),
        }
    }

    /// Whether a test keeps it.
    fn keep(&mut self, text: &str) -> bool {
        #[cfg(test)]
        if let Some(said) = &mut self.said {
            said.push(text.to_owned());
            return true;
        }
        let _ = text;
        false
    }

    pub fn say(&mut self, text: &str) {
        if !self.keep(text) {
            println!("{text}");
        }
    }

    pub fn warn(&mut self, text: &str) {
        if !self.keep(text) {
            eprintln!("{text}");
        }
    }

    fn prompt(&mut self, text: &str) {
        if !self.keep(text) {
            print!("{text} ");
            let _ = std::io::stdout().flush();
        }
    }

    /// The next line. `None` once the input ends. What this returns can be dropped.
    pub async fn line(&mut self) -> Option<String> {
        if let Lines::Unread = self.lines {
            self.lines = Lines::Read(read_lines());
        }
        match &mut self.lines {
            Lines::Read(lines) => lines.recv().await,
            Lines::Unread => None,
        }
    }

    /// `usual` is for a line without an answer. An input that ended says no.
    pub async fn confirm(&mut self, question: &str, usual: bool) -> bool {
        let choices = if usual { "[Y/n]" } else { "[y/N]" };
        loop {
            self.prompt(&format!("{question} {choices}"));
            let Some(answer) = self.line().await else {
                return false;
            };
            match answer.trim().to_ascii_lowercase().as_str() {
                "" => return usual,
                "y" | "yes" => return true,
                "n" | "no" => return false,
                _ => {}
            }
        }
    }

    /// Each choice has a title, a description, and whether it is on. `None` leaves without one.
    pub async fn choose(
        &mut self,
        question: &str,
        choices: &[(&str, &str)],
        mut picked: Vec<bool>,
    ) -> Option<Vec<bool>> {
        loop {
            let mut lines = vec![question.to_owned()];
            for (index, (title, description)) in choices.iter().enumerate() {
                let mark = if picked[index] { "x" } else { " " };
                let number = index + 1;
                lines.push(format!("  {number}. [{mark}] {title:15}{description}"));
            }
            self.say(&lines.join("\n"));
            self.prompt("Type a number to switch it on or off, Enter to go on, or q to leave:");
            let answer = self.line().await?;
            let answer = answer.trim();
            if answer.is_empty() {
                return Some(picked);
            }
            if answer.eq_ignore_ascii_case("q") {
                return None;
            }
            let numbers = answer.split([',', ' ']).filter(|word| !word.is_empty());
            let numbers: Option<Vec<usize>> = numbers
                .map(|word| {
                    word.parse()
                        .ok()
                        .filter(|number| (1..=choices.len()).contains(number))
                })
                .collect();
            match numbers {
                Some(numbers) => numbers
                    .into_iter()
                    .for_each(|number| picked[number - 1] = !picked[number - 1]),
                None => self.warn(&format!("There is no choice {}.", printable(answer))),
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[tokio::test]
    async fn asks_until_an_answer_fits() {
        for (answers, usual, expected) in [
            (&["y"][..], false, true),
            (&["perhaps", " No "], true, false),
            (&[""], true, true),
            (&[""], false, false),
        ] {
            let mut terminal = Terminal::answering(Some(answers));
            assert_eq!(
                terminal.confirm("Go on?", usual).await,
                expected,
                "{answers:?}"
            );
        }
    }

    #[tokio::test]
    async fn switches_choices_until_told_to_go_on() {
        let choices = [("One", "The first."), ("Two", "The second.")];
        let cases: [(&[&str], Option<Vec<bool>>); 5] = [
            (&[""], Some(vec![true, false])),
            (&["2", ""], Some(vec![true, true])),
            (&["1, 2", "3", ""], Some(vec![false, true])),
            (&["1", "q"], None),
            (&["2 x", ""], Some(vec![true, false])),
        ];
        for (answers, expected) in cases {
            let mut terminal = Terminal::answering(Some(answers));
            let picked = terminal.choose("Which?", &choices, vec![true, false]).await;
            assert_eq!(picked, expected, "{answers:?}");
        }
    }
}

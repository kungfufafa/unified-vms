//! Questions to the tester. The console answers them in `main`, tests answer from a script.

use vms_security::SecretString;

use crate::evidence::Answer;
use crate::scrub::SafeText;

/// The tester's side of a run. `None` means the input ended: the run stops and saves nothing.
pub trait Ui {
    fn say(&mut self, text: &str);
    fn ask(&mut self, prompt: &str) -> Option<String>;
    /// Asks without showing what is typed.
    fn ask_secret(&mut self, prompt: &str) -> Option<SecretString>;
}

/// The input ended before the run had what it needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ended;

pub type Asked<T> = Result<T, Ended>;

pub fn text(ui: &mut dyn Ui, prompt: &str, default: Option<&str>) -> Asked<String> {
    loop {
        let shown = match default {
            Some(d) if !d.is_empty() => format!("{prompt} [{d}]: "),
            _ => format!("{prompt}: "),
        };
        let answer = ui.ask(&shown).ok_or(Ended)?;
        let answer = answer.trim();
        match (answer.is_empty(), default) {
            (false, _) => return Ok(answer.to_string()),
            (true, Some(d)) => return Ok(d.to_string()),
            (true, None) => ui.say("  An answer is needed."),
        }
    }
}

pub fn number(ui: &mut dyn Ui, prompt: &str, default: u32, range: (u32, u32)) -> Asked<u32> {
    loop {
        let answer = text(ui, prompt, Some(&default.to_string()))?;
        match answer.parse::<u32>() {
            Ok(n) if (range.0..=range.1).contains(&n) => return Ok(n),
            _ => ui.say(&format!("  Type a number from {} to {}.", range.0, range.1)),
        }
    }
}

pub fn minutes(ui: &mut dyn Ui, prompt: &str, default: f64) -> Asked<f64> {
    loop {
        let answer = text(ui, prompt, Some(&default.to_string()))?;
        match answer.replace(',', ".").parse::<f64>() {
            Ok(m) if (0.05..=600.0).contains(&m) => return Ok(m),
            _ => ui.say("  Type minutes from 0.05 to 600, for example 5 or 0.5."),
        }
    }
}

/// One of `options` by its number, from 1.
pub fn choice<T: Copy>(
    ui: &mut dyn Ui,
    prompt: &str,
    options: &[T],
    label: impl Fn(T) -> String,
) -> Asked<T> {
    if let [only] = options {
        return Ok(*only);
    }
    ui.say(prompt);
    for (n, option) in (1..).zip(options) {
        ui.say(&format!("  {n}. {}", label(*option)));
    }
    let n = number(ui, "Choose", 1, (1, options.len() as u32))?;
    Ok(options[n as usize - 1])
}

pub fn secret(ui: &mut dyn Ui, prompt: &str) -> Asked<SecretString> {
    loop {
        let answer = ui.ask_secret(&format!("{prompt}: ")).ok_or(Ended)?;
        if !answer.is_empty() {
            return Ok(answer);
        }
        ui.say("  An answer is needed.");
    }
}

pub fn answer(ui: &mut dyn Ui) -> Asked<Answer> {
    loop {
        let answer = text(ui, "Result: p = pass, f = fail, n = not run", None)?;
        match answer.to_ascii_lowercase().as_str() {
            "p" | "pass" => return Ok(Answer::Pass),
            "f" | "fail" => return Ok(Answer::Fail),
            "n" | "not run" => return Ok(Answer::NotRun),
            _ => ui.say("  Type p, f or n."),
        }
    }
}

/// An optional note, filtered. Says what the filter took out.
pub fn note(ui: &mut dyn Ui, known: &[&str]) -> Asked<Option<SafeText>> {
    let raw = text(
        ui,
        "Note, optional. Never type passwords, codes or serial numbers",
        Some(""),
    )?;
    if raw.trim().is_empty() {
        return Ok(None);
    }
    let note = SafeText::without(&raw, known);
    if note.as_str() != raw.trim() {
        ui.say(&format!("  Saved as: {}", note.as_str()));
    }
    Ok(Some(note))
}

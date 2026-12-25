//! Small, pipe-safe building blocks for human CLI reports. Style after padding.
use std::io::IsTerminal;

pub fn interactive() -> bool {
    std::io::stdout().is_terminal()
}

pub fn clean(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn style(code: &str, text: &str) -> String {
    let text = clean(text);
    if interactive()
        && std::env::var_os("NO_COLOR").is_none()
        && std::env::var("TERM").as_deref() != Ok("dumb")
    {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text
    }
}

pub fn title(text: &str) -> String {
    style("1", text)
}
pub fn dim(text: &str) -> String {
    style("2", text)
}
pub fn state(online: Option<bool>, draining: bool) -> String {
    match (online, draining) {
        (Some(true), true) => style("33", "● Draining"),
        (Some(true), false) => style("32", "● Online"),
        (Some(false), _) => style("33", "○ Offline"),
        (None, _) => dim("○ Unknown"),
    }
}

pub fn field(out: &mut String, label: &str, value: &str) {
    use std::fmt::Write;
    let _ = writeln!(out, "  {}  {}", dim(&format!("{label:<11}")), clean(value));
}

pub fn runtimes(native: bool, container: bool) -> &'static str {
    match (native, container) {
        (true, true) => "Native, container",
        (true, false) => "Native",
        (false, true) => "Container",
        (false, false) => "Not advertised",
    }
}

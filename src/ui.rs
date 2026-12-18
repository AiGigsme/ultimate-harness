//! Terminal presentation helpers. Colors are disabled automatically when piped,
//! when NO_COLOR is set, or when HARNESS_NO_COLOR=1.

use std::io::{self, IsTerminal, Write};

fn color_enabled() -> bool {
    if std::env::var_os("NO_COLOR").is_some()
        || std::env::var("HARNESS_NO_COLOR").ok().as_deref() == Some("1")
    {
        return false;
    }
    if std::env::var("TERM").ok().as_deref() == Some("dumb") {
        return false;
    }
    io::stdout().is_terminal()
}

fn wrap(code: &str, text: &str) -> String {
    if color_enabled() {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

pub fn bold(s: &str) -> String {
    wrap("1", s)
}
pub fn dim(s: &str) -> String {
    wrap("2", s)
}
pub fn red(s: &str) -> String {
    wrap("31", s)
}
pub fn green(s: &str) -> String {
    wrap("32", s)
}
pub fn yellow(s: &str) -> String {
    wrap("33", s)
}
pub fn blue(s: &str) -> String {
    wrap("34", s)
}
pub fn magenta(s: &str) -> String {
    wrap("35", s)
}
pub fn cyan(s: &str) -> String {
    wrap("36", s)
}
pub fn gray(s: &str) -> String {
    wrap("90", s)
}

pub fn header(title: &str) {
    println!("\n{} {}", cyan("◆"), bold(title));
}

pub fn info(msg: &str) {
    println!("  {} {}", blue("•"), msg);
}

pub fn ok(msg: &str) {
    println!("  {} {}", green("✓"), msg);
}

pub fn warn(msg: &str) {
    println!("  {} {}", yellow("!"), msg);
}

pub fn err(msg: &str) {
    eprintln!("  {} {}", red("✗"), msg);
}

pub fn step(n: usize, msg: &str) {
    println!("  {} {}", dim(&format!("[{n}]")), bold(msg));
}

pub fn line() {
    println!(
        "{}",
        dim("────────────────────────────────────────────────────────────")
    );
}

pub fn prompt_line(prompt: &str) -> Option<String> {
    print!("{prompt}");
    io::stdout().flush().ok();
    let mut buf = String::new();
    match io::stdin().read_line(&mut buf) {
        Ok(0) => None,
        Ok(_) => Some(buf.trim_end_matches(['\n', '\r']).to_string()),
        Err(_) => None,
    }
}

/// Ask a yes/no question on stdin. EOF and anything other than y/yes are "no".
pub fn confirm(question: &str) -> bool {
    print!("{} {} ", yellow("?"), bold(question));
    print!("{} ", dim("[y/N]"));
    io::stdout().flush().ok();
    let mut buf = String::new();
    match io::stdin().read_line(&mut buf) {
        Ok(0) | Err(_) => {
            println!();
            false
        }
        Ok(_) => {
            let a = buf.trim().to_ascii_lowercase();
            a == "y" || a == "yes"
        }
    }
}

pub fn badge(ok_value: bool, label: &str) -> String {
    if ok_value {
        green(&format!("✓ {label}"))
    } else {
        red(&format!("✗ {label}"))
    }
}

pub fn key_value(key: &str, value: &str) {
    println!("  {:<16} {}", dim(key), value);
}

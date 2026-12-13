pub const HELP: &str = "**Meep Commands**\n\n**Playback:**\n• `.play <query>` - Search YouTube and play the top result\n• `.skip` - Skip the current track\n• `.stop` - Stop and leave voice channel\n• `.pause` - Pause playback\n• `.resume` - Resume playback\n\n**Queue Management:**\n• `.queue` - Show current queue\n• `.clear` - Clear the queue\n• `.nowplaying` - Show current track\n\n**Settings:**\n• `.volume <0-100>` - Set volume\n• `.loop` - Enable loop (repeat current song)\n• `.unloop` - Disable loop\n\n**Utility:**\n• `.ping` - Check bot responsiveness\n• `.changelog` - Show bot version history\n• `.version` - Show bot's version";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const CHANGELOG_URL: &str =
    "https://raw.githubusercontent.com/ghcr96/meep_rust_rewrite/main/CHANGELOG.md";

#[derive(Debug, PartialEq, Eq)]
pub enum Command<'a> {
    Play(&'a str),
    Volume(i64),
    Simple(&'a str),
    Error(String),
}

pub fn parse(content: &str) -> Option<Command<'_>> {
    let content = content.strip_prefix('.')?;
    let split = content.find(char::is_whitespace).unwrap_or(content.len());
    let name = &content[..split];
    if name.is_empty() {
        return None;
    }
    let args = content[split..].trim();
    Some(match name {
        "play" if args.is_empty() => Command::Error("❌ Missing argument: `query`.".into()),
        "play" => Command::Play(args),
        "volume" if args.is_empty() => Command::Error("❌ Missing argument: `vol`.".into()),
        "volume" => match volume_argument(args) {
            Ok(value) => Command::Volume(value),
            Err(error) => Command::Error(format!("⚠️ Error: {error}")),
        },
        "queue" | "clear" | "skip" | "stop" | "pause" | "resume" | "loop" | "unloop"
        | "nowplaying" | "help" | "ping" | "version" | "changelog" | "checkupdate"
        | "updatenotify" | "noupdatenotify" => Command::Simple(name),
        _ => Command::Error("❌ Unknown command. Try `.help`.".into()),
    })
}

fn volume_argument(args: &str) -> Result<i64, String> {
    const QUOTES: [(char, char); 17] = [
        ('"', '"'),
        ('‘', '’'),
        ('‚', '‛'),
        ('“', '”'),
        ('„', '‟'),
        ('⹂', '⹂'),
        ('「', '」'),
        ('『', '』'),
        ('〝', '〞'),
        ('﹁', '﹂'),
        ('﹃', '﹄'),
        ('＂', '＂'),
        ('｢', '｣'),
        ('«', '»'),
        ('‹', '›'),
        ('《', '》'),
        ('〈', '〉'),
    ];
    const BAD_INT: &str = "Converting to \"int\" failed for parameter \"vol\".";

    let mut chars = args.chars().peekable();
    let first = chars.next().ok_or(BAD_INT)?;
    let closing = QUOTES
        .iter()
        .find_map(|&(open, close)| (open == first).then_some(close));
    let is_quote = |ch| {
        QUOTES
            .iter()
            .any(|&(open, close)| ch == open || ch == close)
    };
    let mut word = String::new();
    if closing.is_none() {
        word.push(first);
    }
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.peek().copied() {
                Some(next)
                    if closing
                        .map_or_else(|| is_quote(next), |close| next == first || next == close) =>
                {
                    word.push(next);
                    chars.next();
                    continue;
                }
                None => break,
                _ => {}
            }
        }
        if Some(ch) == closing {
            if let Some(next) = chars.next().filter(|ch| !ch.is_whitespace()) {
                return Err(format!(
                    "Expected space after closing quotation but received {next:?}"
                ));
            }
            return decimal_integer(&word).ok_or_else(|| BAD_INT.to_owned());
        }
        if closing.is_none() {
            if ch.is_whitespace() {
                break;
            }
            if is_quote(ch) {
                return Err(format!(
                    "Unexpected quote mark, {ch:?}, in non-quoted string"
                ));
            }
        }
        word.push(ch);
    }
    if let Some(close) = closing {
        return Err(format!("Expected closing {close}."));
    }
    decimal_integer(&word).ok_or_else(|| BAD_INT.to_owned())
}

fn decimal_integer(word: &str) -> Option<i64> {
    let word = word.trim();
    let (negative, digits) = match word.as_bytes().first()? {
        b'-' => (true, &word[1..]),
        b'+' => (false, &word[1..]),
        _ => (false, word),
    };
    let mut value = 0_i64;
    let mut previous_digit = false;
    for ch in digits.chars() {
        if ch == '_' && previous_digit {
            previous_digit = false;
            continue;
        }
        let digit = i64::from(decimal_digit(ch)?);
        // Preserve range-check behavior even for a Python integer too large for i64.
        value = value
            .saturating_mul(10)
            .saturating_add(if negative { -digit } else { digit });
        previous_digit = true;
    }
    previous_digit.then_some(value)
}

fn decimal_digit(ch: char) -> Option<u32> {
    if ch.is_ascii_digit() {
        return ch.to_digit(10);
    }
    static DECIMAL: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^\p{Nd}$").unwrap());
    let is_decimal = |ch: char| DECIMAL.is_match(ch.encode_utf8(&mut [0; 4]));
    if !is_decimal(ch) {
        return None;
    }
    // Unicode decimal digits are assigned consecutive code points in groups of ten.
    let mut first = ch as u32;
    while first
        .checked_sub(1)
        .and_then(char::from_u32)
        .is_some_and(is_decimal)
    {
        first -= 1;
    }
    Some((ch as u32 - first) % 10)
}

pub fn latest_version(text: &str) -> Option<String> {
    let pattern = regex::Regex::new(r"## \[([0-9]+\.[0-9]+\.[0-9]+)\]").unwrap();
    pattern.captures(text).map(|c| c[1].to_owned())
}

pub fn newer(latest: &str, current: &str) -> bool {
    let parse = |s: &str| {
        s.split('.')
            .map(|p| p.parse::<u64>().unwrap_or(0))
            .collect::<Vec<_>>()
    };
    parse(latest) > parse(current)
}

pub fn format_changelog(content: &str) -> String {
    let mut lines = Vec::new();
    for line in content.split('\n').skip(2) {
        if let Some(rest) = line.strip_prefix("## ") {
            if line.starts_with("## [") {
                lines.push(format!("**{}**", rest.trim()));
            }
        } else if let Some(rest) = line.strip_prefix("### ") {
            lines.push(format!("\n**{}**", rest.trim()));
        } else if line.starts_with("- **") {
            lines.push(format!("• {}", line[2..].trim()));
        } else if !line.trim().is_empty() && !line.starts_with('#') {
            lines.push(line.to_owned());
        }
    }
    let joined = lines.join("\n");
    let mut truncated: String = joined.chars().take(1900).collect();
    if joined.chars().count() > 1900 {
        truncated.push_str("\n\n*...view full changelog on GitHub*");
    }
    format!("**Meep Changelog**\n\n{truncated}")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_arguments() {
        assert_eq!(
            parse(".play  \"some song\"  "),
            Some(Command::Play("\"some song\""))
        );
        assert_eq!(parse(".volume -5 ignored"), Some(Command::Volume(-5)));
        assert_eq!(parse(".skip extra"), Some(Command::Simple("skip")));
        assert_eq!(parse("ordinary message"), None);
        assert_eq!(parse("."), None);
        assert_eq!(parse(".  play song"), None);
    }
    #[test]
    fn version_and_changelog() {
        assert_eq!(
            latest_version("# title\n\n## [1.10.0]"),
            Some("1.10.0".into())
        );
        assert!(newer("1.10.0", "1.5.1"));
        assert!(newer("2.10.0", VERSION));
        assert_eq!(
            format_changelog("# title\n\n## [1.5.1]\n### Fixed\n- **Thing**"),
            "**Meep Changelog**\n\n**[1.5.1]**\n\n**Fixed**\n• **Thing**"
        );
    }

    #[test]
    fn volume_uses_quoted_words_and_python_decimal_syntax() {
        for input in [".volume \"50\" ignored", ".volume 5_0", ".volume “ +５０ ”"] {
            assert_eq!(parse(input), Some(Command::Volume(50)), "{input}");
        }
        assert_eq!(
            parse(".volume 999999999999999999999"),
            Some(Command::Volume(i64::MAX))
        );
        assert!(matches!(parse(".volume 5__0"), Some(Command::Error(_))));
        assert_eq!(
            parse(".volume \"50"),
            Some(Command::Error("⚠️ Error: Expected closing \".".into()))
        );
    }
}

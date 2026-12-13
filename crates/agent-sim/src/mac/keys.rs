//! Keys as QEMU's qcodes, for a US layout (what the guest's keyboard is set to): text to key presses, and chords
//! such as `cmd+shift+t`.

use anyhow::{Result, bail};

/// The qcodes that type `c`: the key, after `shift` when the character needs it. None for characters a US keyboard
/// has no key for.
pub fn char_keys(c: char) -> Option<Vec<&'static str>> {
    const PLAIN: &[(char, &str)] = &[
        (' ', "spc"),
        ('\n', "ret"),
        ('\t', "tab"),
        ('-', "minus"),
        ('=', "equal"),
        ('[', "bracket_left"),
        (']', "bracket_right"),
        ('\\', "backslash"),
        (';', "semicolon"),
        ('\'', "apostrophe"),
        ('`', "grave_accent"),
        (',', "comma"),
        ('.', "dot"),
        ('/', "slash"),
    ];
    const SHIFTED: &[(char, &str)] = &[
        ('!', "1"),
        ('@', "2"),
        ('#', "3"),
        ('$', "4"),
        ('%', "5"),
        ('^', "6"),
        ('&', "7"),
        ('*', "8"),
        ('(', "9"),
        (')', "0"),
        ('_', "minus"),
        ('+', "equal"),
        ('{', "bracket_left"),
        ('}', "bracket_right"),
        ('|', "backslash"),
        (':', "semicolon"),
        ('"', "apostrophe"),
        ('~', "grave_accent"),
        ('<', "comma"),
        ('>', "dot"),
        ('?', "slash"),
    ];
    const LETTERS: [&str; 26] = [
        "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r",
        "s", "t", "u", "v", "w", "x", "y", "z",
    ];
    const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
    if c.is_ascii_lowercase() {
        return Some(vec![LETTERS[(c as u8 - b'a') as usize]]);
    }
    if c.is_ascii_uppercase() {
        return Some(vec!["shift", LETTERS[(c as u8 - b'A') as usize]]);
    }
    if c.is_ascii_digit() {
        return Some(vec![DIGITS[(c as u8 - b'0') as usize]]);
    }
    if let Some((_, k)) = PLAIN.iter().find(|(p, _)| *p == c) {
        return Some(vec![k]);
    }
    SHIFTED
        .iter()
        .find(|(p, _)| *p == c)
        .map(|(_, k)| vec!["shift", *k])
}

/// The key presses that type `text`, or an error naming the first character that has no key.
pub fn text_keys(text: &str) -> Result<Vec<Vec<&'static str>>> {
    text.chars()
        .map(|c| match char_keys(c) {
            Some(k) => Ok(k),
            None => bail!("{c:?} has no key on a US keyboard; type ASCII, or paste it over ssh"),
        })
        .collect()
}

/// A chord such as `cmd+shift+t`, `ret`, `esc`, `f2` or `ctrl+alt+delete` as qcodes, modifiers first.
pub fn chord(spec: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for part in spec.split('+').map(|p| p.trim().to_ascii_lowercase()) {
        let code = match part.as_str() {
            "cmd" | "command" | "meta" | "super" | "win" => "meta_l",
            "shift" => "shift",
            "ctrl" | "control" => "ctrl",
            "alt" | "opt" | "option" => "alt",
            "return" | "enter" | "ret" => "ret",
            "escape" | "esc" => "esc",
            "space" | "spc" => "spc",
            "backspace" | "delete" | "del" => "backspace",
            "forwarddelete" => "delete",
            "up" | "down" | "left" | "right" | "tab" | "home" | "end" | "pgup" | "pgdn" => {
                out.push(part.clone());
                continue;
            }
            "pageup" => "pgup",
            "pagedown" => "pgdn",
            p if p.len() > 1
                && p.starts_with('f')
                && p[1..].parse::<u8>().is_ok_and(|n| (1..=12).contains(&n)) =>
            {
                out.push(p.to_string());
                continue;
            }
            p if p.chars().count() == 1 => {
                let c = p.chars().next().unwrap_or(' ');
                match char_keys(c) {
                    Some(k) => {
                        out.extend(k.iter().map(|s| s.to_string()));
                        continue;
                    }
                    None => bail!("no key for {c:?}"),
                }
            }
            "" => bail!("empty key in {spec:?}"),
            other => bail!(
                "unknown key {other:?} (cmd, shift, ctrl, alt, ret, esc, tab, space, arrows, f1-f12, a letter)"
            ),
        };
        out.push(code.to_string());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_maps_to_us_keys() {
        let k = text_keys("aZ 9!/\n").unwrap();
        assert_eq!(
            k,
            vec![
                vec!["a"],
                vec!["shift", "z"],
                vec!["spc"],
                vec!["9"],
                vec!["shift", "1"],
                vec!["slash"],
                vec!["ret"]
            ]
        );
        assert!(text_keys("é").is_err());
    }

    #[test]
    fn chords_parse() {
        assert_eq!(chord("cmd+shift+t").unwrap(), ["meta_l", "shift", "t"]);
        assert_eq!(chord("Return").unwrap(), ["ret"]);
        assert_eq!(chord("f2").unwrap(), ["f2"]);
        assert_eq!(chord("cmd+space").unwrap(), ["meta_l", "spc"]);
        assert!(chord("hyper+x").is_err());
    }
}

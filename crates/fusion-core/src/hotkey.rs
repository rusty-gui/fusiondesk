//! Hotkey chord parsing: "Ctrl+Alt+A" -> (modifier mask, virtual-key code).
//! Pure logic, unit-tested on every platform; the Windows layer feeds the
//! result to RegisterHotKey, macOS/Linux layers map the same chord later.

pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;
/// RegisterHotKey flag: do not auto-repeat while held.
pub const MOD_NOREPEAT: u32 = 0x4000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chord {
    pub modifiers: u32,
    pub vk: u32,
}

pub fn parse_chord(s: &str) -> Result<Chord, String> {
    let mut modifiers = 0u32;
    let mut vk: Option<u32> = None;
    for part in s.split('+') {
        let p = part.trim();
        if p.is_empty() {
            return Err(format!("empty component in chord {s:?}"));
        }
        match p.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => modifiers |= MOD_CONTROL,
            "alt" => modifiers |= MOD_ALT,
            "shift" => modifiers |= MOD_SHIFT,
            "win" | "super" | "meta" | "cmd" => modifiers |= MOD_WIN,
            _ => {
                if vk.is_some() {
                    return Err(format!("multiple keys in chord {s:?}"));
                }
                vk = Some(key_to_vk(p).ok_or_else(|| format!("unknown key {p:?}"))?);
            }
        }
    }
    let vk = vk.ok_or_else(|| format!("no key in chord {s:?}"))?;
    if modifiers == 0 && !(0x70..=0x79).contains(&vk) {
        // A bare key as a global hotkey would hijack typing everywhere.
        return Err(format!("chord {s:?} needs at least one modifier"));
    }
    Ok(Chord { modifiers, vk })
}

fn key_to_vk(p: &str) -> Option<u32> {
    let upper = p.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    if bytes.len() == 1 {
        let c = bytes[0];
        if c.is_ascii_alphanumeric() {
            return Some(c as u32); // VK_A..VK_Z, VK_0..VK_9 share ASCII codes
        }
    }
    if let Some(n) = upper.strip_prefix('F') {
        if let Ok(n) = n.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Some(0x70 + n - 1); // VK_F1..
            }
        }
    }
    Some(match upper.as_str() {
        "SPACE" => 0x20,
        "ENTER" | "RETURN" => 0x0D,
        "ESC" | "ESCAPE" => 0x1B,
        "TAB" => 0x09,
        "BACKSPACE" => 0x08,
        "DELETE" | "DEL" => 0x2E,
        "INSERT" | "INS" => 0x2D,
        "HOME" => 0x24,
        "END" => 0x23,
        "PAGEUP" | "PGUP" => 0x21,
        "PAGEDOWN" | "PGDN" => 0x22,
        "LEFT" => 0x25,
        "UP" => 0x26,
        "RIGHT" => 0x27,
        "DOWN" => 0x28,
        "PRINTSCREEN" | "PRTSC" => 0x2C,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_catalogue_chords() {
        assert_eq!(
            parse_chord("Ctrl+Alt+A").unwrap(),
            Chord {
                modifiers: MOD_CONTROL | MOD_ALT,
                vk: 'A' as u32
            }
        );
        assert_eq!(parse_chord("Alt+D").unwrap().vk, 'D' as u32);
        assert_eq!(parse_chord("Alt+S").unwrap().modifiers, MOD_ALT);
        assert_eq!(parse_chord("ctrl+shift+f12").unwrap().vk, 0x7B);
        assert_eq!(parse_chord("Win+Space").unwrap().modifiers, MOD_WIN);
    }

    #[test]
    fn standalone_function_keys() {
        for n in 1..=10 {
            let c = parse_chord(&format!("F{n}")).unwrap();
            assert_eq!(c.vk, 0x6f + n);
            assert_eq!(c.modifiers, 0);
        }
        assert!(parse_chord("F11").is_err());
    }
    #[test]
    fn rejects_bare_and_bogus() {
        assert!(parse_chord("A").is_err());
        assert!(parse_chord("Ctrl+Alt").is_err());
        assert!(parse_chord("Ctrl+Nope").is_err());
        assert!(parse_chord("Ctrl+A+B").is_err());
        assert!(parse_chord("").is_err());
    }
}

//! Global hotkey parsing and Win32 RegisterHotKey / UnregisterHotKey RAII guard.

use tracing::{info, warn};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey, VK_ESCAPE, VK_RETURN, VK_SPACE, VK_TAB,
};

pub const LAUNCHER_HOTKEY_ID: i32 = 1;

/// Parsed hotkey specification ready for `RegisterHotKey`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeySpec {
    pub modifiers: HOT_KEY_MODIFIERS,
    pub vk: u32,
}

impl HotkeySpec {
    /// Parses human-readable specs like `"Alt+Space"`, `"Ctrl+Shift+K"`, or `"Win+P"`.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let mut modifiers = HOT_KEY_MODIFIERS(0);
        let mut key_part: Option<&str> = None;

        for raw_token in spec.split('+') {
            let token = raw_token.trim();
            if token.is_empty() {
                return Err(format!("empty token in hotkey '{spec}'"));
            }
            match token.to_ascii_lowercase().as_str() {
                "alt" => modifiers |= MOD_ALT,
                "ctrl" | "control" => modifiers |= MOD_CONTROL,
                "shift" => modifiers |= MOD_SHIFT,
                "win" | "super" | "meta" => modifiers |= MOD_WIN,
                _ => {
                    if key_part.is_some() {
                        return Err(format!("multiple non-modifier keys in hotkey '{spec}'"));
                    }
                    key_part = Some(token);
                }
            }
        }

        if modifiers.0 == 0 {
            return Err(format!(
                "global hotkey '{spec}' must include at least one modifier (Alt, Ctrl, Shift, Win)"
            ));
        }

        let key_str = key_part.ok_or_else(|| format!("missing key in hotkey '{spec}'"))?;
        let vk = parse_virtual_key(key_str)
            .ok_or_else(|| format!("unsupported key '{key_str}' in hotkey '{spec}'"))?;

        Ok(Self {
            modifiers: modifiers | MOD_NOREPEAT,
            vk,
        })
    }
}

fn parse_virtual_key(key: &str) -> Option<u32> {
    let lower = key.to_ascii_lowercase();
    match lower.as_str() {
        "space" => Some(VK_SPACE.0 as u32),
        "enter" | "return" => Some(VK_RETURN.0 as u32),
        "tab" => Some(VK_TAB.0 as u32),
        "esc" | "escape" => Some(VK_ESCAPE.0 as u32),
        _ if lower.len() == 1 => {
            let ch = lower.bytes().next()?;
            match ch {
                b'a'..=b'z' => Some((ch - b'a' + b'A') as u32),
                b'0'..=b'9' => Some(ch as u32),
                _ => None,
            }
        }
        _ if lower.starts_with('f') => {
            let num: u32 = lower[1..].parse().ok()?;
            if (1..=24).contains(&num) {
                Some(0x70 + (num - 1)) // VK_F1 = 0x70
            } else {
                None
            }
        }
        _ => None,
    }
}

/// RAII owner of a registered Win32 global hotkey.
pub struct RegisteredHotkey {
    hwnd: HWND,
    id: i32,
    spec_label: String,
    active: bool,
}

impl RegisteredHotkey {
    pub fn register(hwnd: HWND, id: i32, spec_label: &str) -> Result<Self, String> {
        let parsed = HotkeySpec::parse(spec_label)?;
        unsafe {
            RegisterHotKey(Some(hwnd), id, parsed.modifiers, parsed.vk).map_err(|err| {
                format!(
                    "RegisterHotKey failed for '{}' (is another app such as PowerToys Run using it?): {}",
                    spec_label, err
                )
            })?;
        }
        info!(hotkey = %spec_label, id, "Registered global hotkey");
        Ok(Self {
            hwnd,
            id,
            spec_label: spec_label.to_string(),
            active: true,
        })
    }

    pub fn label(&self) -> &str {
        &self.spec_label
    }

    pub fn unregister(&mut self) {
        if self.active {
            if let Err(err) = unsafe { UnregisterHotKey(Some(self.hwnd), self.id) } {
                warn!(hotkey = %self.spec_label, error = %err, "UnregisterHotKey failed");
            } else {
                info!(hotkey = %self.spec_label, "Unregistered global hotkey");
            }
            self.active = false;
        }
    }
}

impl Drop for RegisteredHotkey {
    fn drop(&mut self) {
        self.unregister();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_alt_space() {
        let spec = HotkeySpec::parse("Alt+Space").unwrap();
        assert_eq!(spec.vk, VK_SPACE.0 as u32);
        assert!(spec.modifiers.contains(MOD_ALT));
        assert!(spec.modifiers.contains(MOD_NOREPEAT));
    }

    #[test]
    fn parses_compound_and_function_keys() {
        let spec = HotkeySpec::parse("Ctrl + Shift + F12").unwrap();
        assert_eq!(spec.vk, 0x7B);
        assert!(
            spec.modifiers
                .contains(MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT)
        );
    }

    #[test]
    fn rejects_unmodified_or_invalid_hotkeys() {
        assert!(HotkeySpec::parse("Space").is_err());
        assert!(HotkeySpec::parse("Alt+").is_err());
        assert!(HotkeySpec::parse("Alt+Space+K").is_err());
        assert!(HotkeySpec::parse("Alt+UnknownKey").is_err());
    }
}

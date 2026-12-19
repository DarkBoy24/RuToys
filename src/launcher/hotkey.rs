//! Global hotkey parsing and Win32 RegisterHotKey / UnregisterHotKey RAII guard.

use tracing::{info, warn};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey, VK_ESCAPE, VK_RETURN, VK_SPACE, VK_TAB,
};

pub const LAUNCHER_HOTKEY_ID: i32 = 1;
/// Alternate hotkey ID used to register a replacement before releasing the old one.
const REPLACEMENT_HOTKEY_ID: i32 = 101;

/// Restores the default global activation hotkey.
pub const DEFAULT_HOTKEY: &str = "Alt+Shift+Space";

/// Returns a user-facing validation message for `spec`, or `Ok(())` when parseable.
pub fn validate_hotkey_spec(spec: &str) -> Result<(), String> {
    HotkeySpec::parse(spec).map(|_| ())
}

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

    /// Win32 hotkey identifier owned by this registration.
    pub fn id(&self) -> i32 {
        self.id
    }

    pub fn is_active(&self) -> bool {
        self.active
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

/// Owns the application's active global hotkey and safely applies replacements.
///
/// A changed hotkey is first registered under an alternate ID while the previous
/// hotkey remains active. Only after Win32 confirms the new registration is the
/// old one released, so a conflict or parse error leaves the working hotkey intact.
/// RAII cleanup is preserved through [`RegisteredHotkey`]'s `Drop` implementation.
pub struct HotkeyManager {
    hwnd: HWND,
    current: Option<RegisteredHotkey>,
    last_error: Option<String>,
}

impl HotkeyManager {
    pub fn new(hwnd: HWND) -> Self {
        Self {
            hwnd,
            current: None,
            last_error: None,
        }
    }

    /// Registers the initial hotkey. Failure is stored in `last_error` and leaves
    /// the manager without an active global hotkey (IPC wake still works).
    pub fn register_initial(&mut self, spec: &str) -> Result<(), String> {
        match RegisteredHotkey::register(self.hwnd, LAUNCHER_HOTKEY_ID, spec) {
            Ok(hk) => {
                self.current = Some(hk);
                self.last_error = None;
                Ok(())
            }
            Err(err) => {
                self.last_error = Some(err.clone());
                Err(err)
            }
        }
    }

    /// Validates and applies a new hotkey spec with rollback on failure.
    pub fn apply(&mut self, spec: &str) -> Result<(), String> {
        let trimmed = spec.trim();
        let parsed = match HotkeySpec::parse(trimmed) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.last_error = Some(err.clone());
                return Err(err);
            }
        };

        if let Some(current) = self.current.as_ref() {
            if let Ok(existing) = HotkeySpec::parse(current.label()) {
                if existing == parsed {
                    self.last_error = None;
                    return Ok(());
                }
            }
        }

        let replacement_id = if self.current.as_ref().map(|hk| hk.id()) == Some(REPLACEMENT_HOTKEY_ID)
        {
            LAUNCHER_HOTKEY_ID
        } else {
            REPLACEMENT_HOTKEY_ID
        };

        match RegisteredHotkey::register(self.hwnd, replacement_id, trimmed) {
            Ok(replacement) => {
                // Replacing the Option drops the previous registration (UnregisterHotKey).
                self.current = Some(replacement);
                self.last_error = None;
                Ok(())
            }
            Err(err) => {
                // The previous hotkey was never released and remains active.
                self.last_error = Some(err.clone());
                Err(err)
            }
        }
    }

    pub fn restore_default(&mut self) -> Result<(), String> {
        self.apply(DEFAULT_HOTKEY)
    }

    pub fn current_label(&self) -> Option<&str> {
        self.current.as_ref().map(RegisteredHotkey::label)
    }

    pub fn is_registered(&self) -> bool {
        self.current.is_some()
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Explicitly releases the current hotkey (idempotent; Drop also releases it).
    pub fn unregister(&mut self) {
        self.current = None;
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
